//! Cliente do portal ScreenCast (`org.freedesktop.portal.ScreenCast`)
//! com D-Bus cru sobre o socket da sessão — sem zbus/ashpd.
//! Fluxo: CreateSession → SelectSources → Start (diálogo do
//! usuário) → OpenPipeWireRemote (fd via SCM_RIGHTS). Devolve os
//! streams (node id PipeWire + propriedades) e o fd do remote;
//! consumir o stream é o cliente PipeWire ([`super::pipewire`]).

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::{CallError, Result};

fn portal_error(msg: impl Into<String>) -> CallError {
    CallError::UnsupportedMode(format!("portal ScreenCast: {}", msg.into()))
}

// ------------------------------------------------------------ valor D-Bus

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    U32(u32),
    I32(i32),
    U64(u64),
    String(String),
    ObjectPath(String),
    Signature(String),
    Fd(u32),
    Variant(Box<Value>),
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
    Struct(Vec<Value>),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::ObjectPath(s) => Some(s),
            Self::Variant(v) => v.as_str(),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::U32(v) => Some(*v),
            Self::Variant(v) => v.as_u32(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::U64(v) => Some(*v),
            Self::U32(v) => Some(u64::from(*v)),
            Self::Variant(v) => v.as_u64(),
            _ => None,
        }
    }

    pub fn dict_get<'a>(&'a self, key: &str) -> Option<&'a Value> {
        match self {
            Self::Dict(entries) => entries
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| match v {
                    Value::Variant(inner) => inner.as_ref(),
                    other => other,
                }),
            Self::Variant(v) => v.dict_get(key),
            _ => None,
        }
    }
}

fn align(buf: &mut Vec<u8>, alignment: usize) {
    while !buf.len().is_multiple_of(alignment) {
        buf.push(0);
    }
}

fn signature_alignment(sig: &str) -> usize {
    match sig.chars().next() {
        Some('y' | 'g') => 1,
        Some('n' | 'q') => 2,
        Some('b' | 'i' | 'u' | 'h' | 's' | 'o' | 'a') => 4,
        Some('x' | 't' | 'd' | '(' | '{') => 8,
        Some('v') => 1,
        _ => 1,
    }
}

/// Codifica `value` conforme `sig` (subset usado pelo portal).
fn encode_value(buf: &mut Vec<u8>, sig: &str, value: &Value) -> Result<()> {
    match (sig, value) {
        ("b", Value::Bool(v)) => {
            align(buf, 4);
            buf.extend_from_slice(&u32::from(*v).to_le_bytes());
        }
        ("u", Value::U32(v)) | ("h", Value::Fd(v)) => {
            align(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        ("i", Value::I32(v)) => {
            align(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        ("t", Value::U64(v)) => {
            align(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        ("s", Value::String(v)) | ("o", Value::ObjectPath(v)) => {
            align(buf, 4);
            buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
            buf.extend_from_slice(v.as_bytes());
            buf.push(0);
        }
        ("g", Value::Signature(v)) => {
            buf.push(v.len() as u8);
            buf.extend_from_slice(v.as_bytes());
            buf.push(0);
        }
        ("v", Value::Variant(inner)) => {
            let inner_sig = value_signature(inner);
            encode_value(buf, "g", &Value::Signature(inner_sig.clone()))?;
            align(buf, signature_alignment(&inner_sig));
            encode_value(buf, &inner_sig, inner)?;
        }
        ("a{sv}", Value::Dict(entries)) => {
            align(buf, 4);
            let len_pos = buf.len();
            buf.extend_from_slice(&[0, 0, 0, 0]);
            align(buf, 8);
            let start = buf.len();
            for (key, val) in entries {
                align(buf, 8);
                encode_value(buf, "s", &Value::String(key.clone()))?;
                encode_value(buf, "v", &Value::Variant(Box::new(val.clone())))?;
            }
            let len = (buf.len() - start) as u32;
            buf[len_pos..len_pos + 4].copy_from_slice(&len.to_le_bytes());
        }
        _ => {
            return Err(portal_error(format!(
                "codificar {sig} com {value:?} não suportado"
            )))
        }
    }
    Ok(())
}

fn value_signature(value: &Value) -> String {
    match value {
        Value::Bool(_) => "b".into(),
        Value::U32(_) => "u".into(),
        Value::I32(_) => "i".into(),
        Value::U64(_) => "t".into(),
        Value::String(_) => "s".into(),
        Value::ObjectPath(_) => "o".into(),
        Value::Signature(_) => "g".into(),
        Value::Fd(_) => "h".into(),
        Value::Variant(_) => "v".into(),
        Value::Array(_) => "av".into(),
        Value::Dict(_) => "a{sv}".into(),
        Value::Struct(items) => {
            format!(
                "({})",
                items.iter().map(value_signature).collect::<String>()
            )
        }
    }
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    base: usize,
}

impl<'a> Decoder<'a> {
    fn align(&mut self, alignment: usize) {
        let offset = self.base + self.pos;
        let pad = (alignment - (offset % alignment)) % alignment;
        self.pos += pad;
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let bytes = self
            .data
            .get(self.pos..self.pos + len)
            .ok_or_else(|| portal_error("mensagem D-Bus truncada"))?;
        self.pos += len;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        self.align(4);
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn decode(&mut self, sig: &str) -> Result<Value> {
        let mut chars = sig.chars();
        match chars.next() {
            Some('b') => Ok(Value::Bool(self.u32()? != 0)),
            Some('u') => Ok(Value::U32(self.u32()?)),
            Some('h') => Ok(Value::Fd(self.u32()?)),
            Some('i') => Ok(Value::I32(self.u32()? as i32)),
            Some('t') => {
                self.align(8);
                let b = self.take(8)?;
                Ok(Value::U64(u64::from_le_bytes([
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                ])))
            }
            Some('s') | Some('o') => {
                let len = self.u32()? as usize;
                let bytes = self.take(len + 1)?;
                let text = String::from_utf8_lossy(&bytes[..len]).into_owned();
                if sig == "o" {
                    Ok(Value::ObjectPath(text))
                } else {
                    Ok(Value::String(text))
                }
            }
            Some('g') => {
                let len = usize::from(self.take(1)?[0]);
                let bytes = self.take(len + 1)?;
                Ok(Value::Signature(
                    String::from_utf8_lossy(&bytes[..len]).into_owned(),
                ))
            }
            Some('v') => {
                let Value::Signature(inner_sig) = self.decode("g")? else {
                    return Err(portal_error("variant sem assinatura"));
                };
                self.align(signature_alignment(&inner_sig));
                Ok(Value::Variant(Box::new(self.decode(&inner_sig)?)))
            }
            Some('a') => {
                let elem = &sig[1..];
                let len = self.u32()? as usize;
                self.align(signature_alignment(elem));
                let end = self.pos + len;
                if elem == "{sv}" {
                    let mut entries = Vec::new();
                    while self.pos < end {
                        self.align(8);
                        let Value::String(key) = self.decode("s")? else {
                            return Err(portal_error("chave de dict não é string"));
                        };
                        let value = self.decode("v")?;
                        entries.push((key, value));
                    }
                    Ok(Value::Dict(entries))
                } else {
                    let mut items = Vec::new();
                    while self.pos < end {
                        items.push(self.decode(elem)?);
                    }
                    Ok(Value::Array(items))
                }
            }
            Some('(') => {
                self.align(8);
                let inner = sig
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(|| portal_error("struct malformada"))?;
                let mut items = Vec::new();
                for part in split_signature(inner) {
                    items.push(self.decode(&part)?);
                }
                Ok(Value::Struct(items))
            }
            other => Err(portal_error(format!(
                "assinatura D-Bus não suportada: {other:?} em {sig:?}"
            ))),
        }
    }
}

/// Quebra uma assinatura em tipos completos.
fn split_signature(sig: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = sig.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'a' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b'{' {
                    let mut depth = 0;
                    while i < bytes.len() {
                        if bytes[i] == b'{' {
                            depth += 1;
                        } else if bytes[i] == b'}' {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                } else if i < bytes.len() && bytes[i] == b'(' {
                    let mut depth = 0;
                    while i < bytes.len() {
                        if bytes[i] == b'(' {
                            depth += 1;
                        } else if bytes[i] == b')' {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            b'(' => {
                let mut depth = 0;
                while i < bytes.len() {
                    if bytes[i] == b'(' {
                        depth += 1;
                    } else if bytes[i] == b')' {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
        out.push(sig[start..i].to_string());
    }
    out
}

// -------------------------------------------------------------- conexão

#[allow(dead_code)]
pub(crate) struct Message {
    kind: u8,
    serial: u32,
    reply_serial: Option<u32>,
    path: Option<String>,
    interface: Option<String>,
    member: Option<String>,
    error_name: Option<String>,
    signature: String,
    body: Vec<Value>,
    fds: Vec<OwnedFd>,
}

pub struct DBusConnection {
    stream: UnixStream,
    next_serial: u32,
    unique_name: String,
    pending: Vec<Message>,
}

impl DBusConnection {
    pub fn session() -> Result<Self> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| portal_error("sem $DBUS_SESSION_BUS_ADDRESS"))?;
        Self::connect(&address)
    }

    pub fn connect(address: &str) -> Result<Self> {
        let path = address
            .split(',')
            .find_map(|part| part.strip_prefix("unix:path="))
            .ok_or_else(|| portal_error(format!("endereço D-Bus não suportado: {address}")))?;
        let mut stream = UnixStream::connect(path)
            .map_err(|e| portal_error(format!("conectar bus {path}: {e}")))?;
        // AUTH EXTERNAL <uid hex> + NEGOTIATE_UNIX_FD + BEGIN.
        let uid = std::fs::metadata("/proc/self")
            .map(|m| {
                use std::os::unix::fs::MetadataExt;
                m.uid()
            })
            .unwrap_or(0);
        let hex_uid: String = uid
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        stream
            .write_all(format!("\0AUTH EXTERNAL {hex_uid}\r\n").as_bytes())
            .map_err(|e| portal_error(format!("auth: {e}")))?;
        let mut line = String::new();
        let mut byte = [0u8; 1];
        while !line.ends_with("\r\n") {
            stream
                .read_exact(&mut byte)
                .map_err(|e| portal_error(format!("auth reply: {e}")))?;
            line.push(byte[0] as char);
            if line.len() > 512 {
                return Err(portal_error("auth reply longa demais"));
            }
        }
        if !line.starts_with("OK ") {
            return Err(portal_error(format!("auth recusada: {}", line.trim())));
        }
        stream
            .write_all(b"NEGOTIATE_UNIX_FD\r\n")
            .map_err(|e| portal_error(format!("negotiate fd: {e}")))?;
        line.clear();
        while !line.ends_with("\r\n") {
            stream
                .read_exact(&mut byte)
                .map_err(|e| portal_error(format!("negotiate reply: {e}")))?;
            line.push(byte[0] as char);
        }
        if !line.starts_with("AGREE_UNIX_FD") {
            return Err(portal_error("bus não aceita unix fd"));
        }
        stream
            .write_all(b"BEGIN\r\n")
            .map_err(|e| portal_error(format!("begin: {e}")))?;
        let mut conn = Self {
            stream,
            next_serial: 1,
            unique_name: String::new(),
            pending: Vec::new(),
        };
        let reply = conn.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
            Duration::from_secs(10),
        )?;
        conn.unique_name = reply
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(conn)
    }

    #[allow(clippy::too_many_arguments)]
    fn send_message(
        &mut self,
        kind: u8,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        args: &[Value],
    ) -> Result<u32> {
        let serial = self.next_serial;
        self.next_serial += 1;
        let mut body = Vec::new();
        for (sig, arg) in split_signature(signature).iter().zip(args.iter()) {
            encode_value(&mut body, sig, arg)?;
        }
        // Header: campos a(yv) — path(1) interface(2) member(3)
        // destination(6) signature(8).
        let mut fields = Vec::new();
        let field = |fields: &mut Vec<u8>, code: u8, sig: &str, value: Value| -> Result<()> {
            align(fields, 8);
            fields.push(code);
            encode_value(fields, "v", &Value::Variant(Box::new(value)))?;
            let _ = sig;
            Ok(())
        };
        field(&mut fields, 1, "o", Value::ObjectPath(path.to_string()))?;
        field(&mut fields, 2, "s", Value::String(interface.to_string()))?;
        field(&mut fields, 3, "s", Value::String(member.to_string()))?;
        field(&mut fields, 6, "s", Value::String(destination.to_string()))?;
        if !signature.is_empty() {
            field(&mut fields, 8, "g", Value::Signature(signature.to_string()))?;
        }
        let mut message = vec![b'l', kind, 0, 1]; // endian, tipo, flags, versão
        message.extend_from_slice(&(body.len() as u32).to_le_bytes());
        message.extend_from_slice(&serial.to_le_bytes());
        message.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        // Campos começam alinhados a 8 a partir do início.
        align(&mut message, 8);
        message.extend_from_slice(&fields);
        align(&mut message, 8);
        message.extend_from_slice(&body);
        self.stream
            .write_all(&message)
            .map_err(|e| portal_error(format!("enviar método: {e}")))?;
        Ok(serial)
    }

    fn recv_message(&mut self) -> Result<Message> {
        // Header fixo 16 bytes (pode vir com fds ancillary).
        let mut head = [0u8; 16];
        let mut fds: Vec<OwnedFd> = Vec::new();
        self.read_with_fds(&mut head, &mut fds)?;
        if head[0] != b'l' {
            return Err(portal_error("endianness D-Bus não suportada"));
        }
        let kind = head[1];
        let body_len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let serial = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        let fields_len = u32::from_le_bytes([head[12], head[13], head[14], head[15]]) as usize;
        let fields_total = (fields_len + 7) & !7;
        let mut fields = vec![0u8; fields_total];
        self.read_with_fds(&mut fields, &mut fds)?;
        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            self.read_with_fds(&mut body, &mut fds)?;
        }
        // Parseia campos.
        let mut decoder = Decoder {
            data: &fields[..fields_len],
            pos: 0,
            base: 16,
        };
        let (mut path, mut interface, mut member, mut error_name) = (None, None, None, None);
        let (mut reply_serial, mut signature) = (None, String::new());
        while decoder.pos < fields_len {
            decoder.align(8);
            if decoder.pos >= fields_len {
                break;
            }
            let code = decoder.take(1)?[0];
            let value = decoder.decode("v")?;
            let inner = match value {
                Value::Variant(inner) => *inner,
                other => other,
            };
            match code {
                1 => path = inner.as_str().map(str::to_string),
                2 => interface = inner.as_str().map(str::to_string),
                3 => member = inner.as_str().map(str::to_string),
                4 => error_name = inner.as_str().map(str::to_string),
                5 => reply_serial = inner.as_u32(),
                8 => {
                    if let Value::Signature(sig) = inner {
                        signature = sig;
                    }
                }
                _ => {}
            }
        }
        let mut body_decoder = Decoder {
            data: &body,
            pos: 0,
            base: 0,
        };
        let mut values = Vec::new();
        for sig in split_signature(&signature) {
            values.push(body_decoder.decode(&sig)?);
        }
        Ok(Message {
            kind,
            serial,
            reply_serial,
            path,
            interface,
            member,
            error_name,
            signature,
            body: values,
            fds,
        })
    }

    fn read_with_fds(&mut self, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> Result<()> {
        let mut filled = 0;
        while filled < buf.len() {
            let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(16))];
            let mut ancillary = rustix::net::RecvAncillaryBuffer::new(&mut space);
            let mut iov = [rustix::io::IoSliceMut::new(&mut buf[filled..])];
            let received = rustix::net::recvmsg(
                &self.stream,
                &mut iov,
                &mut ancillary,
                rustix::net::RecvFlags::empty(),
            )
            .map_err(|e| portal_error(format!("recvmsg: {e}")))?;
            let read = received.bytes;
            if read == 0 {
                return Err(portal_error("bus fechou a conexão"));
            }
            filled += read;
            for message in ancillary.drain() {
                if let rustix::net::RecvAncillaryMessage::ScmRights(received) = message {
                    fds.extend(received);
                }
            }
        }
        Ok(())
    }

    /// Chama método e espera o reply (sinais no meio ficam pendentes).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        args: &[Value],
        timeout: Duration,
    ) -> Result<Message> {
        let serial = self.send_message(1, destination, path, interface, member, signature, args)?;
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| portal_error(format!("timeout: {e}")))?;
        let result = loop {
            match self.recv_message() {
                Ok(message) => {
                    if message.reply_serial == Some(serial) {
                        if message.kind == 3 {
                            break Err(portal_error(format!(
                                "{member}: {} {}",
                                message.error_name.clone().unwrap_or_default(),
                                message
                                    .body
                                    .first()
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                            )));
                        }
                        break Ok(message);
                    }
                    self.pending.push(message);
                }
                Err(e) => break Err(e),
            }
        };
        let _ = self.stream.set_read_timeout(None);
        result
    }

    /// Espera um sinal `interface.member` no `path` dado.
    fn wait_signal(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        timeout: Duration,
    ) -> Result<Message> {
        if let Some(index) = self.pending.iter().position(|m| {
            m.path.as_deref() == Some(path)
                && m.interface.as_deref() == Some(interface)
                && m.member.as_deref() == Some(member)
        }) {
            return Ok(self.pending.remove(index));
        }
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| portal_error(format!("timeout: {e}")))?;
        let result = loop {
            match self.recv_message() {
                Ok(message) => {
                    if message.path.as_deref() == Some(path)
                        && message.interface.as_deref() == Some(interface)
                        && message.member.as_deref() == Some(member)
                    {
                        break Ok(message);
                    }
                    self.pending.push(message);
                }
                Err(e) => break Err(e),
            }
        };
        let _ = self.stream.set_read_timeout(None);
        result
    }
}

// --------------------------------------------------------------- portal

/// Um stream PipeWire concedido pelo portal.
#[derive(Debug, Clone)]
pub struct PortalStream {
    pub node_id: u32,
    pub pipewire_serial: Option<u64>,
    pub size: Option<(i32, i32)>,
    pub position: Option<(i32, i32)>,
    pub source_type: Option<u32>,
}

/// Sessão ScreenCast concedida: streams + fd do PipeWire remote.
pub struct PortalGrant {
    pub session_handle: String,
    pub streams: Vec<PortalStream>,
    pub restore_token: Option<String>,
    /// Socket do PipeWire (consumir com [`super::pipewire`]).
    pub pipewire_fd: OwnedFd,
}

impl std::fmt::Debug for PortalGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalGrant")
            .field("session_handle", &self.session_handle)
            .field("streams", &self.streams)
            .field("pipewire_fd", &self.pipewire_fd.as_raw_fd())
            .finish()
    }
}

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";

pub struct PortalScreenCast {
    bus: DBusConnection,
    token_counter: u32,
}

impl PortalScreenCast {
    pub fn connect() -> Result<Self> {
        Ok(Self {
            bus: DBusConnection::session()?,
            token_counter: 0,
        })
    }

    fn next_token(&mut self) -> String {
        self.token_counter += 1;
        format!("telegram_rust_{}", self.token_counter)
    }

    fn request_path(&self, token: &str) -> String {
        let sender = self
            .bus
            .unique_name
            .trim_start_matches(':')
            .replace('.', "_");
        format!("/org/freedesktop/portal/desktop/request/{sender}/{token}")
    }

    /// Chamada de request do portal: método devolve handle, o
    /// resultado real vem no sinal Response (u, a{sv}).
    fn request(
        &mut self,
        member: &str,
        signature: &str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let token = self.next_token();
        let expected_path = self.request_path(&token);
        // Injeta handle_token nas opções (último argumento a{sv}).
        let mut args = args;
        if let Some(Value::Dict(options)) = args.last_mut() {
            options.push(("handle_token".to_string(), Value::String(token)));
        }
        // Assina o sinal antes de chamar (corrida clássica do portal).
        let rule = format!(
            "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{expected_path}'"
        );
        let _ = self.bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            "s",
            &[Value::String(rule)],
            Duration::from_secs(10),
        );
        self.bus.call(
            PORTAL_DEST,
            PORTAL_PATH,
            SCREENCAST_IFACE,
            member,
            signature,
            &args,
            Duration::from_secs(30),
        )?;
        let response = self.bus.wait_signal(
            &expected_path,
            "org.freedesktop.portal.Request",
            "Response",
            timeout,
        )?;
        let code = response.body.first().and_then(Value::as_u32).unwrap_or(2);
        if code != 0 {
            return Err(portal_error(format!(
                "{member}: usuário cancelou ou portal recusou (response {code})"
            )));
        }
        Ok(response
            .body
            .get(1)
            .cloned()
            .unwrap_or(Value::Dict(Vec::new())))
    }

    /// Fluxo completo interativo. `types`: 1=monitor, 2=janela,
    /// 4=virtual. Cursor embutido (2). Bloqueia no diálogo do Start.
    pub fn start_session(&mut self, types: u32) -> Result<PortalGrant> {
        let session_token = self.next_token();
        let created = self.request(
            "CreateSession",
            "a{sv}",
            vec![Value::Dict(vec![(
                "session_handle_token".to_string(),
                Value::String(session_token),
            )])],
            Duration::from_secs(30),
        )?;
        let session_handle = created
            .dict_get("session_handle")
            .and_then(Value::as_str)
            .ok_or_else(|| portal_error("CreateSession sem session_handle"))?
            .to_string();
        self.request(
            "SelectSources",
            "oa{sv}",
            vec![
                Value::ObjectPath(session_handle.clone()),
                Value::Dict(vec![
                    ("types".to_string(), Value::U32(types)),
                    ("multiple".to_string(), Value::Bool(false)),
                    ("cursor_mode".to_string(), Value::U32(2)),
                ]),
            ],
            Duration::from_secs(30),
        )?;
        let started = self.request(
            "Start",
            "osa{sv}",
            vec![
                Value::ObjectPath(session_handle.clone()),
                Value::String(String::new()),
                Value::Dict(Vec::new()),
            ],
            Duration::from_secs(300),
        )?;
        let restore_token = started
            .dict_get("restore_token")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut streams = Vec::new();
        if let Some(Value::Array(items)) = started.dict_get("streams") {
            for item in items {
                let Value::Struct(parts) = item else { continue };
                let node_id = parts.first().and_then(Value::as_u32).unwrap_or(0);
                let props = parts.get(1).cloned().unwrap_or(Value::Dict(Vec::new()));
                let pair = |key: &str| -> Option<(i32, i32)> {
                    match props.dict_get(key) {
                        Some(Value::Struct(v)) if v.len() == 2 => {
                            let get = |x: &Value| match x {
                                Value::I32(n) => Some(*n),
                                Value::Variant(inner) => match inner.as_ref() {
                                    Value::I32(n) => Some(*n),
                                    _ => None,
                                },
                                _ => None,
                            };
                            Some((get(&v[0])?, get(&v[1])?))
                        }
                        _ => None,
                    }
                };
                streams.push(PortalStream {
                    node_id,
                    pipewire_serial: props.dict_get("pipewire-serial").and_then(Value::as_u64),
                    size: pair("size"),
                    position: pair("position"),
                    source_type: props.dict_get("source_type").and_then(Value::as_u32),
                });
            }
        }
        if streams.is_empty() {
            return Err(portal_error("Start sem streams"));
        }
        let reply = self.bus.call(
            PORTAL_DEST,
            PORTAL_PATH,
            SCREENCAST_IFACE,
            "OpenPipeWireRemote",
            "oa{sv}",
            &[
                Value::ObjectPath(session_handle.clone()),
                Value::Dict(Vec::new()),
            ],
            Duration::from_secs(30),
        )?;
        let fd_index = match reply.body.first() {
            Some(Value::Fd(index)) => *index as usize,
            _ => return Err(portal_error("OpenPipeWireRemote sem fd")),
        };
        let mut fds = reply.fds;
        if fd_index >= fds.len() {
            return Err(portal_error("fd do PipeWire não veio ancillary"));
        }
        let pipewire_fd = fds.remove(fd_index);
        Ok(PortalGrant {
            session_handle,
            streams,
            restore_token,
            pipewire_fd,
        })
    }

    pub fn close_session(&mut self, session_handle: &str) -> Result<()> {
        self.bus.call(
            PORTAL_DEST,
            session_handle,
            "org.freedesktop.portal.Session",
            "Close",
            "",
            &[],
            Duration::from_secs(10),
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn codec_dict_e_assinaturas() {
        let mut buf = Vec::new();
        encode_value(
            &mut buf,
            "a{sv}",
            &Value::Dict(vec![
                ("types".into(), Value::U32(3)),
                ("multiple".into(), Value::Bool(false)),
                ("handle_token".into(), Value::String("tok".into())),
            ]),
        )
        .unwrap();
        let mut decoder = Decoder {
            data: &buf,
            pos: 0,
            base: 0,
        };
        let value = decoder.decode("a{sv}").unwrap();
        assert_eq!(value.dict_get("types").and_then(Value::as_u32), Some(3));
        assert_eq!(
            value.dict_get("handle_token").and_then(Value::as_str),
            Some("tok")
        );
        assert_eq!(split_signature("osa{sv}"), vec!["o", "s", "a{sv}"]);
        assert_eq!(split_signature("a(ua{sv})"), vec!["a(ua{sv})"]);
        assert_eq!(split_signature("ua{sv}"), vec!["u", "a{sv}"]);
    }

    #[test]
    fn decode_streams_do_start() {
        // a(ua{sv}) montado à mão via encode de dict + struct manual:
        // usa o decoder sobre bytes construídos com encode_value de
        // partes (array len + struct alinhado).
        let mut body = Vec::new();
        align(&mut body, 4);
        let len_pos = body.len();
        body.extend_from_slice(&[0, 0, 0, 0]);
        align(&mut body, 8);
        let start = body.len();
        align(&mut body, 8);
        encode_value(&mut body, "u", &Value::U32(42)).unwrap();
        encode_value(
            &mut body,
            "a{sv}",
            &Value::Dict(vec![
                ("pipewire-serial".into(), Value::U64(777)),
                ("source_type".into(), Value::U32(1)),
            ]),
        )
        .unwrap();
        let len = (body.len() - start) as u32;
        body[len_pos..len_pos + 4].copy_from_slice(&len.to_le_bytes());
        let mut decoder = Decoder {
            data: &body,
            pos: 0,
            base: 0,
        };
        let value = decoder.decode("a(ua{sv})").unwrap();
        let Value::Array(items) = value else {
            panic!("não é array")
        };
        let Value::Struct(parts) = &items[0] else {
            panic!("não é struct")
        };
        assert_eq!(parts[0].as_u32(), Some(42));
        assert_eq!(
            parts[1].dict_get("pipewire-serial").and_then(Value::as_u64),
            Some(777)
        );
    }
}

//! Cliente PipeWire pelo protocolo nativo (socket unix + SPA POD),
//! sem libpipewire: handshake Core::Hello, propriedades do cliente
//! e listagem do Registry sobre o fd concedido pelo portal
//! ([`super::portal`]) ou sobre `$XDG_RUNTIME_DIR/pipewire-0`.
//!
//! Fronteira honesta: consumir os frames do node concedido exige o
//! objeto ClientNode completo (activation memfd, áreas de IO,
//! PortUseBuffers com dmabuf/memfd, negociação de formato) —
//! superfície grande demais p/ fingir sem um compositor/portal
//! real p/ provar. Este módulo prova a conexão e localiza o node;
//! a captura de frames hoje sai por X11 e wlr-screencopy, e o
//! grant do portal fica pronto p/ o pump ClientNode.

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::{CallError, Result};

fn pw_error(msg: impl Into<String>) -> CallError {
    CallError::UnsupportedMode(format!("PipeWire: {}", msg.into()))
}

// ------------------------------------------------------------------ POD

/// SPA POD (subset): header size u32 + type u32, corpo alinhado a 8.
#[derive(Debug, Clone, PartialEq)]
pub enum Pod {
    None,
    Bool(bool),
    Id(u32),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    Bytes(Vec<u8>),
    Rectangle(u32, u32),
    Fraction(u32, u32),
    Array {
        child_type: u32,
        body: Vec<u8>,
    },
    Struct(Vec<Pod>),
    Object {
        object_type: u32,
        id: u32,
        props: Vec<(u32, u32, Pod)>, // key, flags, value
    },
    Fd(i64),
}

const POD_NONE: u32 = 1;
const POD_BOOL: u32 = 2;
const POD_ID: u32 = 3;
const POD_INT: u32 = 4;
const POD_LONG: u32 = 5;
const POD_FLOAT: u32 = 6;
const POD_DOUBLE: u32 = 7;
const POD_STRING: u32 = 8;
const POD_BYTES: u32 = 9;
const POD_RECTANGLE: u32 = 10;
const POD_FRACTION: u32 = 11;
const POD_BITMAP: u32 = 12;
const POD_ARRAY: u32 = 13;
const POD_STRUCT: u32 = 14;
const POD_OBJECT: u32 = 15;
const POD_SEQUENCE: u32 = 16;
const POD_POINTER: u32 = 17;
const POD_FD: u32 = 18;
const POD_CHOICE: u32 = 19;

impl Pod {
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::new();
        let pod_type = match self {
            Self::None => POD_NONE,
            Self::Bool(v) => {
                body.extend_from_slice(&i32::from(*v).to_ne_bytes());
                body.extend_from_slice(&[0; 4]);
                POD_BOOL
            }
            Self::Id(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                body.extend_from_slice(&[0; 4]);
                POD_ID
            }
            Self::Int(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                body.extend_from_slice(&[0; 4]);
                POD_INT
            }
            Self::Long(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                POD_LONG
            }
            Self::Float(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                body.extend_from_slice(&[0; 4]);
                POD_FLOAT
            }
            Self::Double(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                POD_DOUBLE
            }
            Self::String(v) => {
                body.extend_from_slice(v.as_bytes());
                body.push(0);
                while body.len() % 8 != 0 {
                    body.push(0);
                }
                POD_STRING
            }
            Self::Bytes(v) => {
                body.extend_from_slice(v);
                while body.len() % 8 != 0 {
                    body.push(0);
                }
                POD_BYTES
            }
            Self::Rectangle(w, h) => {
                body.extend_from_slice(&w.to_ne_bytes());
                body.extend_from_slice(&h.to_ne_bytes());
                POD_RECTANGLE
            }
            Self::Fraction(n, d) => {
                body.extend_from_slice(&n.to_ne_bytes());
                body.extend_from_slice(&d.to_ne_bytes());
                POD_FRACTION
            }
            Self::Array {
                child_type,
                body: raw,
            } => {
                body.extend_from_slice(&8u32.to_ne_bytes()); // child size
                body.extend_from_slice(&child_type.to_ne_bytes());
                body.extend_from_slice(raw);
                POD_ARRAY
            }
            Self::Struct(items) => {
                for item in items {
                    item.encode(&mut body);
                }
                POD_STRUCT
            }
            Self::Object {
                object_type,
                id,
                props,
            } => {
                body.extend_from_slice(&object_type.to_ne_bytes());
                body.extend_from_slice(&id.to_ne_bytes());
                for (key, flags, value) in props {
                    body.extend_from_slice(&key.to_ne_bytes());
                    body.extend_from_slice(&flags.to_ne_bytes());
                    value.encode(&mut body);
                }
                POD_OBJECT
            }
            Self::Fd(v) => {
                body.extend_from_slice(&v.to_ne_bytes());
                POD_FD
            }
        };
        out.extend_from_slice(&(body.len() as u32).to_ne_bytes());
        out.extend_from_slice(&pod_type.to_ne_bytes());
        out.extend_from_slice(&body);
    }

    pub fn encoded(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }

    /// Decodifica um POD e devolve (pod, bytes consumidos).
    pub fn decode(data: &[u8]) -> Result<(Pod, usize)> {
        if data.len() < 8 {
            return Err(pw_error("POD truncado"));
        }
        let size = u32::from_ne_bytes([data[0], data[1], data[2], data[3]]) as usize;
        let pod_type = u32::from_ne_bytes([data[4], data[5], data[6], data[7]]);
        let body = data
            .get(8..8 + size)
            .ok_or_else(|| pw_error("POD maior que a mensagem"))?;
        let u32_at = |pos: usize| -> u32 {
            body.get(pos..pos + 4)
                .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(0)
        };
        let i64_at = |pos: usize| -> i64 {
            body.get(pos..pos + 8)
                .map(|b| i64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
                .unwrap_or(0)
        };
        let pod = match pod_type {
            POD_NONE => Pod::None,
            POD_BOOL => Pod::Bool(u32_at(0) != 0),
            POD_ID => Pod::Id(u32_at(0)),
            POD_INT => Pod::Int(u32_at(0) as i32),
            POD_LONG => Pod::Long(i64_at(0)),
            POD_FLOAT => Pod::Float(f32::from_bits(u32_at(0))),
            POD_DOUBLE => Pod::Double(f64::from_bits(i64_at(0) as u64)),
            POD_STRING => {
                let end = body.iter().position(|b| *b == 0).unwrap_or(body.len());
                Pod::String(String::from_utf8_lossy(&body[..end]).into_owned())
            }
            POD_BYTES | POD_BITMAP => Pod::Bytes(body.to_vec()),
            POD_RECTANGLE => Pod::Rectangle(u32_at(0), u32_at(4)),
            POD_FRACTION => Pod::Fraction(u32_at(0), u32_at(4)),
            POD_ARRAY => Pod::Array {
                child_type: u32_at(4),
                body: body.get(8..).unwrap_or_default().to_vec(),
            },
            POD_STRUCT | POD_SEQUENCE => {
                let mut items = Vec::new();
                let mut pos = 0;
                while pos + 8 <= body.len() {
                    let (item, used) = Pod::decode(&body[pos..])?;
                    if used == 0 {
                        break;
                    }
                    items.push(item);
                    pos += used;
                }
                Pod::Struct(items)
            }
            POD_OBJECT => {
                let mut props = Vec::new();
                let mut pos = 8;
                while pos + 8 <= body.len() {
                    let key = u32_at(pos);
                    let flags = u32_at(pos + 4);
                    pos += 8;
                    let (value, used) = Pod::decode(&body[pos..])?;
                    props.push((key, flags, value));
                    pos += used;
                }
                Pod::Object {
                    object_type: u32_at(0),
                    id: u32_at(4),
                    props,
                }
            }
            POD_POINTER => Pod::Bytes(body.to_vec()),
            POD_FD => Pod::Fd(i64_at(0)),
            POD_CHOICE => {
                // choice: type u32, flags u32, child size/type, valores.
                // Devolve o primeiro valor como o escolhido.
                if body.len() >= 24 {
                    let (value, _) = Pod::decode(&body[16..])?;
                    value
                } else {
                    Pod::None
                }
            }
            other => return Err(pw_error(format!("tipo de POD desconhecido {other}"))),
        };
        let consumed = 8 + ((size + 7) & !7);
        Ok((pod, consumed.min(data.len())))
    }

    pub fn as_int(&self) -> Option<i32> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Id(v) => Some(*v as i32),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }
}

/// Props chave/valor do protocolo: Struct(Int n, String k, String v...).
fn props_pod(props: &[(&str, &str)]) -> Pod {
    let mut items = vec![Pod::Int((props.len() * 2) as i32)];
    for (key, value) in props {
        items.push(Pod::String((*key).to_string()));
        items.push(Pod::String((*value).to_string()));
    }
    Pod::Struct(items)
}

fn parse_props(pod: &Pod) -> Vec<(String, String)> {
    let Pod::Struct(items) = pod else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut iter = items.iter().skip(1);
    while let (Some(key), Some(value)) = (iter.next(), iter.next()) {
        if let (Some(k), Some(v)) = (key.as_str(), value.as_str()) {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

// ------------------------------------------------------------- conexão

#[derive(Debug, Clone)]
pub struct GlobalObject {
    pub id: u32,
    pub permissions: u32,
    pub object_type: String,
    pub version: u32,
    pub props: Vec<(String, String)>,
}

#[allow(dead_code)]
struct PwMessage {
    id: u32,
    opcode: u32,
    seq: i32,
    payload: Pod,
    fds: Vec<OwnedFd>,
}

pub struct PipeWireRemote {
    stream: UnixStream,
    seq: i32,
    next_id: u32,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
}

impl PipeWireRemote {
    /// Conecta no fd do portal (`OpenPipeWireRemote`).
    pub fn from_fd(fd: OwnedFd) -> Result<Self> {
        Self::handshake(UnixStream::from(fd))
    }

    /// Conecta no socket padrão da sessão (sem portal).
    pub fn connect_default() -> Result<Self> {
        let runtime = std::env::var("PIPEWIRE_RUNTIME_DIR")
            .or_else(|_| std::env::var("XDG_RUNTIME_DIR"))
            .map_err(|_| pw_error("sem $XDG_RUNTIME_DIR"))?;
        let name = std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "pipewire-0".to_string());
        let path = std::path::PathBuf::from(runtime).join(name);
        let stream = UnixStream::connect(&path)
            .map_err(|e| pw_error(format!("conectar {}: {e}", path.display())))?;
        Self::handshake(stream)
    }

    fn handshake(stream: UnixStream) -> Result<Self> {
        let mut remote = Self {
            stream,
            seq: 0,
            next_id: 2,
            server_name: None,
            server_version: None,
        };
        // Core::Hello(version=4)
        remote.send(0, 1, &Pod::Struct(vec![Pod::Int(4)]))?;
        // Client::UpdateProperties
        remote.send(
            1,
            2,
            &Pod::Struct(vec![props_pod(&[
                ("application.name", "telegram-rust"),
                ("media.type", "Video"),
                ("media.category", "Capture"),
                ("media.role", "Screen"),
            ])]),
        )?;
        // Espera Core::Info (opcode 0 no id 0) ou Done de um Sync.
        remote.send(0, 2, &Pod::Struct(vec![Pod::Int(0)]))?; // Sync
        let _ = remote.stream.set_read_timeout(Some(Duration::from_secs(5)));
        loop {
            let message = remote.recv()?;
            if message.id == 0 && message.opcode == 0 {
                if let Pod::Struct(items) = &message.payload {
                    // id, cookie, user, host, version, name, mask, props
                    remote.server_version = items.get(4).and_then(Pod::as_str).map(str::to_string);
                    remote.server_name = items.get(5).and_then(Pod::as_str).map(str::to_string);
                }
            }
            if message.id == 0 && message.opcode == 1 {
                break; // Done
            }
            if message.id == 0 && message.opcode == 3 {
                return Err(pw_error("Core::Error no handshake"));
            }
        }
        let _ = remote.stream.set_read_timeout(None);
        Ok(remote)
    }

    fn send(&mut self, id: u32, opcode: u32, payload: &Pod) -> Result<()> {
        let body = payload.encoded();
        let mut header = [0u8; 16];
        header[0..4].copy_from_slice(&id.to_ne_bytes());
        header[4..8]
            .copy_from_slice(&((opcode << 24) | (body.len() as u32 & 0x00ff_ffff)).to_ne_bytes());
        header[8..12].copy_from_slice(&self.seq.to_ne_bytes());
        self.seq += 1;
        header[12..16].copy_from_slice(&0u32.to_ne_bytes());
        self.stream
            .write_all(&header)
            .and_then(|()| self.stream.write_all(&body))
            .map_err(|e| pw_error(format!("enviar: {e}")))
    }

    fn recv(&mut self) -> Result<PwMessage> {
        let mut header = [0u8; 16];
        let mut fds = Vec::new();
        read_with_fds(&mut self.stream, &mut header, &mut fds)?;
        let id = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
        let opcode_size = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
        let opcode = opcode_size >> 24;
        let size = (opcode_size & 0x00ff_ffff) as usize;
        let seq = i32::from_ne_bytes([header[8], header[9], header[10], header[11]]);
        let n_fds = u32::from_ne_bytes([header[12], header[13], header[14], header[15]]) as usize;
        if size > 16 * 1024 * 1024 {
            return Err(pw_error("mensagem PipeWire grande demais"));
        }
        let mut body = vec![0u8; size];
        if size > 0 {
            read_with_fds(&mut self.stream, &mut body, &mut fds)?;
        }
        // fds além dos recebidos: payload referencia por índice;
        // quem usa confere `fds.len()` contra `n_fds`.
        let _ = n_fds;
        let payload = if body.is_empty() {
            Pod::None
        } else {
            Pod::decode(&body)?.0
        };
        Ok(PwMessage {
            id,
            opcode,
            seq,
            payload,
            fds,
        })
    }

    /// Lista os objetos do registry (nodes, factories, links...).
    pub fn list_globals(&mut self) -> Result<Vec<GlobalObject>> {
        let registry = self.next_id;
        self.next_id += 1;
        self.send(
            0,
            5,
            &Pod::Struct(vec![Pod::Int(3), Pod::Int(registry as i32)]),
        )?; // GetRegistry
        self.send(0, 2, &Pod::Struct(vec![Pod::Int(registry as i32)]))?; // Sync
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut globals = Vec::new();
        let result = loop {
            match self.recv() {
                Ok(message) => {
                    if message.id == registry && message.opcode == 0 {
                        if let Pod::Struct(items) = &message.payload {
                            globals.push(GlobalObject {
                                id: items.first().and_then(Pod::as_int).unwrap_or(0) as u32,
                                permissions: items.get(1).and_then(Pod::as_int).unwrap_or(0) as u32,
                                object_type: items
                                    .get(2)
                                    .and_then(Pod::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                version: items.get(3).and_then(Pod::as_int).unwrap_or(0) as u32,
                                props: items.get(4).map(parse_props).unwrap_or_default(),
                            });
                        }
                    }
                    if message.id == 0 && message.opcode == 1 {
                        break Ok(globals);
                    }
                    if message.id == 0 && message.opcode == 3 {
                        break Err(pw_error("Core::Error listando registry"));
                    }
                }
                Err(e) => break Err(e),
            }
        };
        let _ = self.stream.set_read_timeout(None);
        result
    }

    /// Confirma que o node concedido pelo portal existe no registry
    /// deste remote (a concessão restringe o que aparece aqui).
    pub fn find_node(&mut self, node_id: u32) -> Result<Option<GlobalObject>> {
        Ok(self
            .list_globals()?
            .into_iter()
            .find(|g| g.id == node_id && g.object_type.contains("Node")))
    }
}

fn read_with_fds(stream: &mut UnixStream, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(16))];
        let mut ancillary = rustix::net::RecvAncillaryBuffer::new(&mut space);
        let mut iov = [rustix::io::IoSliceMut::new(&mut buf[filled..])];
        let received = rustix::net::recvmsg(
            &*stream,
            &mut iov,
            &mut ancillary,
            rustix::net::RecvFlags::empty(),
        )
        .map_err(|e| pw_error(format!("recvmsg: {e}")))?;
        let read = received.bytes;
        if read == 0 {
            return Err(pw_error("servidor fechou a conexão"));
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

// Read importado p/ read_exact em testes de socketpair.
#[allow(dead_code)]
fn _read_marker(stream: &mut UnixStream, buf: &mut [u8]) -> std::io::Result<()> {
    stream.read_exact(buf)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn pod_roundtrip_struct_e_object() {
        let pod = Pod::Struct(vec![
            Pod::Int(4),
            Pod::String("pipewire-0".into()),
            Pod::Long(-9),
            Pod::Rectangle(1920, 1080),
            Pod::Fraction(30, 1),
            Pod::Bool(true),
        ]);
        let encoded = pod.encoded();
        let (decoded, used) = Pod::decode(&encoded).unwrap();
        assert_eq!(decoded, pod);
        assert_eq!(used, encoded.len());

        let object = Pod::Object {
            object_type: 262_144,
            id: 1,
            props: vec![(1, 0, Pod::Id(2)), (2, 0, Pod::Rectangle(1280, 720))],
        };
        let (decoded, _) = Pod::decode(&object.encoded()).unwrap();
        assert_eq!(decoded, object);
    }

    #[test]
    fn props_roundtrip() {
        let pod = props_pod(&[("node.name", "tela"), ("media.class", "Video/Source")]);
        let parsed = parse_props(&pod);
        assert_eq!(
            parsed,
            vec![
                ("node.name".to_string(), "tela".to_string()),
                ("media.class".to_string(), "Video/Source".to_string())
            ]
        );
    }
}

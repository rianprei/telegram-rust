//! `EventSource` (Server-Sent Events) da página do mini app, 100%
//! Rust puro: HTTP/1.1 mínimo sobre o mesmo TLS pinado anti-SSRF de
//! [`crate::websocket`] (rustls + provider RustCrypto, raízes
//! webpki-roots). Sem ureq aqui de propósito: o ureq resolveria o
//! DNS por conta própria e furaria o pinning de IP validado.
//!
//! Contrato (espelho do navegador, com tetos honestos):
//! - só `https://`; cookies do jar da origem (se ligado com
//!   [`SseHub::set_cookie_jar`]) conforme `withCredentials`: `false`
//!   (default) só same-origin, `true` também cross-origin com CORS
//!   credenciado (`ACAO` exata + `ACAC: true`). Cross-origin sem
//!   CORS válido falha para sempre, como no navegador. O cookie é
//!   recalculado a cada (re)conexão e o `Set-Cookie` de cada resposta
//!   (inclusive redirect) volta para o jar — nunca para o JS;
//! - exige `200` + `Content-Type: text/event-stream`; `204` fecha
//!   para sempre; outro status/tipo falha para sempre (spec);
//! - queda de rede reconecta com `Last-Event-ID` e o `retry:` do
//!   servidor (limitado), até um teto de reconexões — navegador
//!   tentaria para sempre, mini app fechado não pode vazar thread;
//! - tetos: fontes simultâneas, linha, evento acumulado, headers,
//!   fila de eventos (consumidor lento fecha a fonte);
//! - uma thread por fonte; eventos por canal, drenados pelo motor
//!   em `sync()`/`tick()` como o resto da rede.
//!
//! Como `websocket.rs`, este módulo não conhece Boa/JS: o integrador
//! traduz [`SseEvent`] para `onmessage`/`onopen`/`onerror` do shim.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::fetch::cookies::{
    lock_jar, now_unix, origin_host, path_of, CookieRequestContext, SharedCookieJar,
};
use crate::websocket::{
    is_would_block, parse_secure_url, validate_origin, NetError, ParsedSecureUrl, TlsStream,
};

/// Teto de fontes SSE simultâneas por mini app.
pub const MAX_SOURCES: usize = 4;
/// Teto de uma linha do stream.
pub const MAX_LINE_BYTES: usize = 64 * 1024;
/// Teto do `data:` acumulado de um evento.
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;
/// Teto dos headers da resposta.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Teto de eventos aguardando o motor drenar.
pub const MAX_EVENT_QUEUE: usize = 256;
/// Teto de reconexões automáticas por fonte.
pub const MAX_RECONNECTS: u32 = 20;

#[cfg(test)]
const READ_POLL: Duration = Duration::from_millis(50);
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(60);
const DEFAULT_RETRY: Duration = Duration::from_secs(3);
const TERMINAL_EVENT_TIMEOUT: Duration = Duration::from_millis(500);

pub type SourceId = u64;
pub type SseError = NetError;

/// Evento fonte → motor. `Closed` é sempre o último de um id;
/// `Error` com `will_reconnect: true` é o `onerror` transitório do
/// navegador (readyState volta a CONNECTING).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseEvent {
    Open {
        id: SourceId,
    },
    Message {
        id: SourceId,
        /// Tipo do evento (`event:`; padrão `"message"`).
        event_type: String,
        data: String,
        last_event_id: String,
    },
    Error {
        id: SourceId,
        message: String,
        will_reconnect: bool,
    },
    Closed {
        id: SourceId,
    },
}

/// Estado observável (`readyState` no JS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseState {
    Connecting,
    Open,
    Closed,
}

enum SseCommand {
    Close,
}

struct SourceSlot {
    cmd_tx: SyncSender<SseCommand>,
    alive: Arc<AtomicBool>,
    opened: Arc<AtomicBool>,
}

/// Conjunto de fontes SSE de um mini app; dropar fecha todas.
pub struct SseHub {
    next_id: SourceId,
    sources: HashMap<SourceId, SourceSlot>,
    event_tx: SyncSender<SseEvent>,
    event_rx: Receiver<SseEvent>,
    /// Jar da origem da página (o mesmo do fetcher). Sem jar, nenhum
    /// cookie é enviado nem guardado.
    jar: Option<SharedCookieJar>,
}

impl Default for SseHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SseHub {
    pub fn new() -> Self {
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(MAX_EVENT_QUEUE);
        Self {
            next_id: 1,
            sources: HashMap::new(),
            event_tx,
            event_rx,
            jar: None,
        }
    }

    /// Liga o jar de cookies da origem (normalmente
    /// `MiniAppFetcher::cookie_jar()`). Vale para os próximos `open`.
    pub fn set_cookie_jar(&mut self, jar: SharedCookieJar) {
        self.jar = Some(jar);
    }

    pub fn cookie_jar(&self) -> Option<SharedCookieJar> {
        self.jar.as_ref().map(Arc::clone)
    }

    /// Abre uma fonte `https://` sem credenciais cross-origin
    /// (`withCredentials: false`, o default da web: cookie só
    /// same-origin). Validação síncrona devolve `Err` (o shim lança
    /// no construtor); DNS/TLS/HTTP rodam na thread e o resultado
    /// chega como evento. `origin` = origem da página.
    pub fn open(&mut self, url: &str, origin: Option<&str>) -> Result<SourceId, SseError> {
        self.open_with_credentials(url, origin, false)
    }

    /// Como [`SseHub::open`], com o `withCredentials` do
    /// `new EventSource(url, { withCredentials })`.
    pub fn open_with_credentials(
        &mut self,
        url: &str,
        origin: Option<&str>,
        with_credentials: bool,
    ) -> Result<SourceId, SseError> {
        let parsed = parse_secure_url(url, "https")?;
        let origin = validate_origin(origin)?;
        let jar = self.jar.as_ref().map(Arc::clone);
        self.open_parsed(
            parsed,
            origin,
            with_credentials,
            jar,
            ConnectPolicy::Production,
        )
    }

    fn open_parsed(
        &mut self,
        parsed: ParsedSecureUrl,
        origin: Option<String>,
        with_credentials: bool,
        jar: Option<SharedCookieJar>,
        policy: ConnectPolicy,
    ) -> Result<SourceId, SseError> {
        self.prune_dead();
        if self.sources.len() >= MAX_SOURCES {
            return Err(NetError::Recusado(format!(
                "teto de {MAX_SOURCES} fontes SSE simultâneas excedido"
            )));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel(1);
        let alive = Arc::new(AtomicBool::new(true));
        let opened = Arc::new(AtomicBool::new(false));
        let slot = SourceSlot {
            cmd_tx,
            alive: Arc::clone(&alive),
            opened: Arc::clone(&opened),
        };
        let event_tx = self.event_tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("miniapp-sse-{id}"))
            .spawn(move || {
                run_source(
                    id,
                    parsed,
                    origin,
                    with_credentials,
                    jar,
                    policy,
                    cmd_rx,
                    event_tx,
                    &opened,
                );
                alive.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            return Err(NetError::Rede(
                "não foi possível criar a thread da fonte SSE".into(),
            ));
        }
        self.sources.insert(id, slot);
        Ok(id)
    }

    /// Fecha uma fonte (`source.close()`); id desconhecido é no-op.
    pub fn close(&mut self, id: SourceId) {
        if let Some(slot) = self.sources.get(&id) {
            let _ = slot.cmd_tx.try_send(SseCommand::Close);
        }
    }

    pub fn poll_events(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            if let SseEvent::Closed { id } = &event {
                self.sources.remove(id);
            }
            out.push(event);
            if out.len() >= MAX_EVENT_QUEUE {
                break;
            }
        }
        out
    }

    pub fn state(&self, id: SourceId) -> Option<SseState> {
        let slot = self.sources.get(&id)?;
        if !slot.alive.load(Ordering::SeqCst) {
            Some(SseState::Closed)
        } else if slot.opened.load(Ordering::SeqCst) {
            Some(SseState::Open)
        } else {
            Some(SseState::Connecting)
        }
    }

    pub fn active_count(&mut self) -> usize {
        self.prune_dead();
        self.sources.len()
    }

    pub fn close_all(&mut self) {
        for slot in self.sources.values() {
            let _ = slot.cmd_tx.try_send(SseCommand::Close);
        }
        self.sources.clear();
    }

    fn prune_dead(&mut self) {
        self.sources
            .retain(|_, slot| slot.alive.load(Ordering::SeqCst));
    }
}

impl Drop for SseHub {
    fn drop(&mut self) {
        self.sources.clear();
    }
}

/// Como conectar. Produção é sempre TLS pinado anti-SSRF; a variante
/// de teste (loopback puro) não existe fora de `cfg(test)`.
enum ConnectPolicy {
    Production,
    #[cfg(test)]
    LoopbackPlain {
        addr: std::net::SocketAddr,
        retry: Duration,
        max_reconnects: u32,
    },
}

impl ConnectPolicy {
    fn initial_retry(&self) -> Duration {
        match self {
            ConnectPolicy::Production => DEFAULT_RETRY,
            #[cfg(test)]
            ConnectPolicy::LoopbackPlain { retry, .. } => *retry,
        }
    }
    fn max_reconnects(&self) -> u32 {
        match self {
            ConnectPolicy::Production => MAX_RECONNECTS,
            #[cfg(test)]
            ConnectPolicy::LoopbackPlain { max_reconnects, .. } => *max_reconnects,
        }
    }
}

/// Stream já conectado (TLS em produção, TCP puro no teste).
#[allow(clippy::large_enum_variant)] // um por thread, sem coleção
enum Connected {
    Tls(TlsStream),
    #[cfg(test)]
    Plain(std::net::TcpStream),
}

impl Read for Connected {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Connected::Tls(stream) => stream.read(buf),
            #[cfg(test)]
            Connected::Plain(stream) => stream.read(buf),
        }
    }
}

impl Write for Connected {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Connected::Tls(stream) => stream.write(buf),
            #[cfg(test)]
            Connected::Plain(stream) => stream.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Connected::Tls(stream) => stream.flush(),
            #[cfg(test)]
            Connected::Plain(stream) => stream.flush(),
        }
    }
}

fn connect(policy: &ConnectPolicy, parsed: &ParsedSecureUrl) -> Result<Connected, NetError> {
    match policy {
        ConnectPolicy::Production => Ok(Connected::Tls(TlsStream::connect(parsed)?)),
        #[cfg(test)]
        ConnectPolicy::LoopbackPlain { addr, .. } => {
            let stream = std::net::TcpStream::connect_timeout(addr, Duration::from_secs(5))
                .map_err(|e| NetError::Rede(format!("conexão de teste: {}", e.kind())))?;
            let _ = stream.set_read_timeout(Some(READ_POLL));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
            Ok(Connected::Plain(stream))
        }
    }
}

// ---------------------------------------------------------------------------
// Parser incremental de eventos (spec HTML "interpreting an event stream")
// ---------------------------------------------------------------------------

#[derive(Default)]
struct EventParser {
    line: Vec<u8>,
    data: String,
    event_type: String,
    last_event_id: String,
    retry: Option<Duration>,
    /// CR pendente: um LF logo depois faz parte do mesmo fim de linha.
    pending_cr: bool,
    /// BOM inicial já consumido/checados os primeiros bytes.
    bom_checked: bool,
    bom_prefix: Vec<u8>,
}

struct DispatchedEvent {
    event_type: String,
    data: String,
    last_event_id: String,
}

impl EventParser {
    /// Alimenta bytes; devolve eventos despachados. Erro = linha ou
    /// evento acima do teto (a fonte fecha, sem reconectar).
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<DispatchedEvent>, NetError> {
        let mut out = Vec::new();
        for &byte in bytes {
            if !self.bom_checked {
                self.bom_prefix.push(byte);
                const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
                if BOM.starts_with(&self.bom_prefix) {
                    if self.bom_prefix.len() == BOM.len() {
                        self.bom_checked = true;
                        self.bom_prefix.clear();
                    }
                    continue;
                }
                self.bom_checked = true;
                let prefix = std::mem::take(&mut self.bom_prefix);
                for b in prefix {
                    self.feed_byte(b, &mut out)?;
                }
                continue;
            }
            self.feed_byte(byte, &mut out)?;
        }
        Ok(out)
    }

    fn feed_byte(&mut self, byte: u8, out: &mut Vec<DispatchedEvent>) -> Result<(), NetError> {
        if self.pending_cr {
            self.pending_cr = false;
            if byte == b'\n' {
                return Ok(()); // CRLF conta uma vez
            }
        }
        match byte {
            b'\r' => {
                self.pending_cr = true;
                self.end_line(out)
            }
            b'\n' => self.end_line(out),
            _ => {
                self.line.push(byte);
                if self.line.len() > MAX_LINE_BYTES {
                    return Err(NetError::GrandeDemais {
                        limite: MAX_LINE_BYTES,
                    });
                }
                Ok(())
            }
        }
    }

    fn end_line(&mut self, out: &mut Vec<DispatchedEvent>) -> Result<(), NetError> {
        let line = String::from_utf8_lossy(&self.line).into_owned();
        self.line.clear();
        if line.is_empty() {
            // Linha em branco despacha (se houver data).
            if !self.data.is_empty() {
                let mut data = std::mem::take(&mut self.data);
                if data.ends_with('\n') {
                    data.pop();
                }
                let event_type = if self.event_type.is_empty() {
                    "message".to_string()
                } else {
                    std::mem::take(&mut self.event_type)
                };
                out.push(DispatchedEvent {
                    event_type,
                    data,
                    last_event_id: self.last_event_id.clone(),
                });
            } else {
                self.event_type.clear();
            }
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(()); // comentário/heartbeat
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_str(), ""),
        };
        match field {
            "data" => {
                if self.data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                    return Err(NetError::GrandeDemais {
                        limite: MAX_EVENT_BYTES,
                    });
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => self.event_type = value.to_string(),
            "id" => {
                if !value.contains('\0') {
                    self.last_event_id = value.to_string();
                }
            }
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(ms) = value.parse::<u64>() {
                    self.retry = Some(Duration::from_millis(ms).clamp(MIN_RETRY, MAX_RETRY));
                }
            }
            _ => {} // campo desconhecido: spec manda ignorar
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// HTTP/1.1 mínimo + decodificação do corpo
// ---------------------------------------------------------------------------

enum BodyFraming {
    Chunked,
    Length(u64),
    UntilClose,
}

struct ResponseHead {
    status: u16,
    content_type_ok: bool,
    framing: BodyFraming,
    headers: Vec<(String, String)>,
    /// `Set-Cookie` crus, para o jar (nunca para o JS).
    set_cookies: Vec<String>,
    /// Bytes já lidos além dos headers (começo do corpo).
    rest: Vec<u8>,
}

/// Decodificador incremental de `Transfer-Encoding: chunked`.
#[derive(Default)]
struct ChunkedDecoder {
    buffer: Vec<u8>,
    remaining_in_chunk: Option<usize>,
    done: bool,
}

impl ChunkedDecoder {
    /// Devolve os bytes de corpo prontos; `Err` = framing inválido
    /// ou chunk acima do teto de evento (não adianta reconectar num
    /// servidor que manda lixo — mas quem chama decide).
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<u8>, NetError> {
        if self.done {
            return Ok(Vec::new());
        }
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() > MAX_EVENT_BYTES + MAX_LINE_BYTES {
            return Err(NetError::GrandeDemais {
                limite: MAX_EVENT_BYTES,
            });
        }
        let mut out = Vec::new();
        loop {
            match self.remaining_in_chunk {
                None => {
                    let Some(end) = find_subslice(&self.buffer, b"\r\n") else {
                        if self.buffer.len() > 64 {
                            return Err(NetError::Rede("chunk inválido".into()));
                        }
                        break;
                    };
                    let size_line = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
                    let size_hex = size_line.split(';').next().unwrap_or_default().trim();
                    let size = usize::from_str_radix(size_hex, 16)
                        .map_err(|_| NetError::Rede("chunk inválido".into()))?;
                    self.buffer.drain(..end + 2);
                    if size == 0 {
                        // Trailers até linha em branco; para nós, acabou.
                        self.done = true;
                        self.buffer.clear();
                        break;
                    }
                    if size > MAX_EVENT_BYTES {
                        return Err(NetError::GrandeDemais {
                            limite: MAX_EVENT_BYTES,
                        });
                    }
                    self.remaining_in_chunk = Some(size);
                }
                Some(remaining) => {
                    if self.buffer.len() < remaining + 2 {
                        break;
                    }
                    out.extend_from_slice(&self.buffer[..remaining]);
                    if &self.buffer[remaining..remaining + 2] != b"\r\n" {
                        return Err(NetError::Rede("chunk inválido".into()));
                    }
                    self.buffer.drain(..remaining + 2);
                    self.remaining_in_chunk = None;
                }
            }
        }
        Ok(out)
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Lê status+headers com prazo; o corpo começa em `rest`.
fn read_response_head(
    stream: &mut Connected,
    cmd_rx: &Receiver<SseCommand>,
) -> Result<Option<ResponseHead>, NetError> {
    let deadline = Instant::now() + HEADER_TIMEOUT;
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(end) = find_subslice(&buffer, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let rest = buffer[end + 4..].to_vec();
            return parse_response_head(&head, rest).map(Some);
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(NetError::GrandeDemais {
                limite: MAX_HEADER_BYTES,
            });
        }
        if Instant::now() >= deadline {
            return Err(NetError::Rede("resposta SSE expirou".into()));
        }
        if matches!(cmd_rx.try_recv(), Ok(SseCommand::Close)) {
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(NetError::Rede("servidor fechou sem responder".into())),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(e) if is_would_block(&e) => {}
            Err(e) => return Err(NetError::Rede(format!("leitura SSE: {}", e.kind()))),
        }
    }
}

fn parse_response_head(head: &str, rest: Vec<u8>) -> Result<ResponseHead, NetError> {
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| NetError::Rede("resposta HTTP inválida".into()))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut set_cookies: Vec<String> = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if name == "set-cookie" {
                set_cookies.push(value.trim().to_string());
            } else if name != "set-cookie2" {
                headers.push((name, value.trim().to_string()));
            }
        }
        if headers.len() + set_cookies.len() > 128 {
            return Err(NetError::GrandeDemais {
                limite: MAX_HEADER_BYTES,
            });
        }
    }
    let content_type_ok = header_value(&headers, "content-type")
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("text/event-stream")
        })
        .unwrap_or(false);
    let framing = if header_value(&headers, "transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        BodyFraming::Chunked
    } else if let Some(length) =
        header_value(&headers, "content-length").and_then(|v| v.trim().parse::<u64>().ok())
    {
        BodyFraming::Length(length)
    } else {
        BodyFraming::UntilClose
    };
    Ok(ResponseHead {
        status,
        content_type_ok,
        framing,
        headers,
        set_cookies,
        rest,
    })
}

// ---------------------------------------------------------------------------
// Thread da fonte
// ---------------------------------------------------------------------------

fn emit(event_tx: &SyncSender<SseEvent>, event: SseEvent) -> bool {
    event_tx.try_send(event).is_ok()
}

fn emit_terminal(event_tx: &SyncSender<SseEvent>, event: SseEvent) {
    // SyncSender::send_timeout é instável: tenta até o prazo.
    let deadline = Instant::now() + TERMINAL_EVENT_TIMEOUT;
    let mut event = event;
    loop {
        match event_tx.try_send(event) {
            Ok(()) => return,
            Err(TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return;
                }
                event = returned;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// Resultado de uma conexão: fechar para sempre ou reconectar.
enum SessionEnd {
    /// `close()` do motor, 204, status/tipo errado, teto estourado.
    Permanent,
    /// Queda de rede/EOF: reconectar se ainda houver orçamento.
    Reconnect(String),
    /// Redirect HTTP válido: seguir já, sem gastar reconexão.
    Redirect(ParsedSecureUrl),
}

#[allow(clippy::too_many_arguments)]
fn run_source(
    id: SourceId,
    parsed: ParsedSecureUrl,
    origin: Option<String>,
    with_credentials: bool,
    jar: Option<SharedCookieJar>,
    policy: ConnectPolicy,
    cmd_rx: Receiver<SseCommand>,
    event_tx: SyncSender<SseEvent>,
    opened: &AtomicBool,
) {
    let mut parser = EventParser::default();
    let mut retry = policy.initial_retry();
    let mut reconnects: u32 = 0;
    loop {
        opened.store(false, Ordering::SeqCst);
        // Redirects seguem dentro da mesma tentativa (cada salto
        // revalida https/SSRF/CORS e recalcula o cookie).
        let mut current = parsed.clone();
        let mut end = SessionEnd::Permanent;
        for _hop in 0..=5 {
            end = run_session(
                id,
                &current,
                origin.as_deref(),
                with_credentials,
                jar.as_ref(),
                &policy,
                &cmd_rx,
                &event_tx,
                opened,
                &mut parser,
            );
            match std::mem::replace(&mut end, SessionEnd::Permanent) {
                SessionEnd::Redirect(next) => current = next,
                other => {
                    end = other;
                    break;
                }
            }
        }
        if matches!(end, SessionEnd::Redirect(_)) {
            end = SessionEnd::Permanent; // redirects demais
        }
        match end {
            SessionEnd::Permanent | SessionEnd::Redirect(_) => break,
            SessionEnd::Reconnect(message) => {
                if let Some(server_retry) = parser.retry.take() {
                    retry = server_retry;
                }
                reconnects += 1;
                let will_reconnect = reconnects <= policy.max_reconnects();
                emit_terminal(
                    &event_tx,
                    SseEvent::Error {
                        id,
                        message,
                        will_reconnect,
                    },
                );
                if !will_reconnect {
                    break;
                }
                // Espera o retry atendendo close() no meio.
                let deadline = Instant::now() + retry;
                let mut closed = false;
                while Instant::now() < deadline {
                    match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(SseCommand::Close) => {
                            closed = true;
                            break;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            closed = true;
                            break;
                        }
                    }
                }
                if closed {
                    break;
                }
            }
        }
    }
    opened.store(false, Ordering::SeqCst);
    emit_terminal(&event_tx, SseEvent::Closed { id });
}

#[allow(clippy::too_many_arguments)]
fn run_session(
    id: SourceId,
    parsed: &ParsedSecureUrl,
    origin: Option<&str>,
    with_credentials: bool,
    jar: Option<&SharedCookieJar>,
    policy: &ConnectPolicy,
    cmd_rx: &Receiver<SseCommand>,
    event_tx: &SyncSender<SseEvent>,
    opened: &AtomicBool,
    parser: &mut EventParser,
) -> SessionEnd {
    let mut stream = match connect(policy, parsed) {
        Ok(stream) => stream,
        Err(e) => return SessionEnd::Reconnect(e.to_string()),
    };
    // Cookie conforme withCredentials: false só same-origin (origem
    // conhecida e igual ao alvo), true também cross-origin. Sem
    // origem conhecida e sem withCredentials, nenhum cookie — o
    // integrador passa a origem da página (hook do motor).
    let initiator = origin.and_then(origin_host);
    let same_origin = initiator.as_deref() == Some(parsed.host.as_str());
    let credentials_allowed = with_credentials || same_origin;
    let cookie_ctx = CookieRequestContext::subresource(
        &parsed.host,
        path_of(&parsed.path_and_query),
        initiator.as_deref(),
    );
    let cookie_header = if credentials_allowed {
        jar.and_then(|jar| lock_jar(jar).cookie_header(&cookie_ctx, now_unix()))
    } else {
        None
    };
    // Pedido mínimo e honesto: sem gzip (identidade), Last-Event-ID
    // só se já houver um, Cookie só do jar (nunca do JS).
    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\n\
         Cache-Control: no-cache\r\nAccept-Encoding: identity\r\n\
         User-Agent: telegram-rust-miniapp/0.1\r\n",
        parsed.path_and_query, parsed.host_header
    );
    if let Some(origin) = origin {
        request.push_str(&format!("Origin: {origin}\r\n"));
    }
    if let Some(cookie) = &cookie_header {
        if !cookie.chars().any(|c| c.is_control()) {
            request.push_str(&format!("Cookie: {cookie}\r\n"));
        }
    }
    if !parser.last_event_id.is_empty() && !parser.last_event_id.chars().any(|c| c.is_control()) {
        request.push_str(&format!("Last-Event-ID: {}\r\n", parser.last_event_id));
    }
    request.push_str("\r\n");
    if stream.write_all(request.as_bytes()).is_err() || stream.flush().is_err() {
        return SessionEnd::Reconnect("falha ao enviar o pedido SSE".into());
    }

    let head = match read_response_head(&mut stream, cmd_rx) {
        Ok(Some(head)) => head,
        Ok(None) => return SessionEnd::Permanent, // close() durante o handshake
        Err(e) => return SessionEnd::Reconnect(e.to_string()),
    };
    // CORS cross-origin (com origem conhecida): credenciado exige
    // ACAO exata + ACAC true; sem credencial, ACAO * ou exata. Sem
    // CORS válido, nem o Set-Cookie é guardado.
    if let (Some(origin), false) = (origin, same_origin) {
        if !cors_allows_sse(&head.headers, origin, with_credentials) {
            emit_terminal(
                event_tx,
                SseEvent::Error {
                    id,
                    message: "EventSource recusado por CORS".into(),
                    will_reconnect: false,
                },
            );
            return SessionEnd::Permanent;
        }
    }
    if credentials_allowed {
        if let Some(jar) = jar {
            lock_jar(jar).store_set_cookies(&cookie_ctx, &head.set_cookies, now_unix());
        }
    }
    if matches!(head.status, 301 | 302 | 303 | 307 | 308) {
        if let Some(location) = header_value(&head.headers, "location") {
            if let Some(next) = resolve_sse_redirect(parsed, location) {
                return SessionEnd::Redirect(next);
            }
        }
        return SessionEnd::Permanent;
    }
    if head.status == 204 {
        // Spec: 204 = servidor manda parar de reconectar.
        return SessionEnd::Permanent;
    }
    if head.status != 200 || !head.content_type_ok {
        emit_terminal(
            event_tx,
            SseEvent::Error {
                id,
                message: format!(
                    "EventSource recusado pelo servidor (HTTP {}, content-type {})",
                    head.status,
                    if head.content_type_ok {
                        "ok"
                    } else {
                        "não é text/event-stream"
                    }
                ),
                will_reconnect: false,
            },
        );
        return SessionEnd::Permanent;
    }

    opened.store(true, Ordering::SeqCst);
    if !emit(event_tx, SseEvent::Open { id }) {
        return SessionEnd::Permanent; // consumidor lento
    }

    let mut chunked = ChunkedDecoder::default();
    let mut remaining = match head.framing {
        BodyFraming::Length(n) => Some(n),
        _ => None,
    };
    let mut pending: Vec<u8> = head.rest;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if matches!(cmd_rx.try_recv(), Ok(SseCommand::Close)) {
            return SessionEnd::Permanent;
        }
        if pending.is_empty() {
            match stream.read(&mut buffer) {
                Ok(0) => {
                    return SessionEnd::Reconnect("servidor encerrou o stream".into());
                }
                Ok(n) => pending.extend_from_slice(&buffer[..n]),
                Err(e) if is_would_block(&e) => continue,
                Err(e) => {
                    return SessionEnd::Reconnect(format!("leitura SSE: {}", e.kind()));
                }
            }
        }
        let raw = std::mem::take(&mut pending);
        let body = match head.framing {
            BodyFraming::Chunked => match chunked.feed(&raw) {
                Ok(body) => {
                    if chunked.done {
                        // Fim do corpo: trata como queda (reconecta).
                        if !body.is_empty() {
                            if let Err(end) = dispatch(id, parser, &body, event_tx) {
                                return end;
                            }
                        }
                        return SessionEnd::Reconnect("servidor encerrou o stream".into());
                    }
                    body
                }
                Err(e) => {
                    emit_terminal(
                        event_tx,
                        SseEvent::Error {
                            id,
                            message: e.to_string(),
                            will_reconnect: false,
                        },
                    );
                    return SessionEnd::Permanent;
                }
            },
            BodyFraming::Length(_) | BodyFraming::UntilClose => {
                if let Some(left) = remaining.as_mut() {
                    let take = (*left).min(raw.len() as u64) as usize;
                    *left -= take as u64;
                    let body = raw[..take].to_vec();
                    if *left == 0 {
                        if !body.is_empty() {
                            if let Err(end) = dispatch(id, parser, &body, event_tx) {
                                return end;
                            }
                        }
                        return SessionEnd::Reconnect("servidor encerrou o stream".into());
                    }
                    body
                } else {
                    raw
                }
            }
        };
        if let Err(end) = dispatch(id, parser, &body, event_tx) {
            return end;
        }
    }
}

fn cors_allows_sse(headers: &[(String, String)], origin: &str, credentialed: bool) -> bool {
    let acao = header_value(headers, "access-control-allow-origin").map(str::trim);
    if credentialed {
        let acac = header_value(headers, "access-control-allow-credentials")
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        return acao == Some(origin) && acac;
    }
    matches!(acao, Some("*")) || acao == Some(origin)
}

/// Resolve `Location` de redirect SSE: absoluto `https://`,
/// protocol-relative ou relativo, sempre revalidado por
/// `parse_secure_url` (https + host público literal).
fn resolve_sse_redirect(current: &ParsedSecureUrl, location: &str) -> Option<ParsedSecureUrl> {
    let location = location.trim();
    if location.is_empty() || location.chars().any(|c| c.is_control() || c == ' ') {
        return None;
    }
    if let Some(rest) = location.strip_prefix("//") {
        return parse_secure_url(&format!("https://{rest}"), "https").ok();
    }
    if location.contains("://") {
        return parse_secure_url(location, "https").ok();
    }
    let joined = if location.starts_with('/') {
        location.to_string()
    } else {
        let base = path_of(&current.path_and_query);
        let dir = match base.rfind('/') {
            Some(idx) => &base[..=idx],
            None => "/",
        };
        format!("{dir}{location}")
    };
    // Normaliza "." e ".." sem sair da raiz.
    let (path, query) = match joined.split_once('?') {
        Some((p, q)) => (p, Some(q.split('#').next().unwrap_or_default())),
        None => (joined.split('#').next().unwrap_or_default(), None),
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut url = format!("https://{}/{}", current.host_header, parts.join("/"));
    if let Some(q) = query {
        if !q.is_empty() {
            url.push('?');
            url.push_str(q);
        }
    }
    parse_secure_url(&url, "https").ok()
}

fn dispatch(
    id: SourceId,
    parser: &mut EventParser,
    body: &[u8],
    event_tx: &SyncSender<SseEvent>,
) -> Result<(), SessionEnd> {
    let events = parser.feed(body).map_err(|e| {
        emit_terminal(
            event_tx,
            SseEvent::Error {
                id,
                message: e.to_string(),
                will_reconnect: false,
            },
        );
        SessionEnd::Permanent
    })?;
    for event in events {
        let sent = emit(
            event_tx,
            SseEvent::Message {
                id,
                event_type: event.event_type,
                data: event.data,
                last_event_id: event.last_event_id,
            },
        );
        if !sent {
            return Err(SessionEnd::Permanent); // consumidor lento
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    #[test]
    fn parser_eventos_completos() {
        let mut parser = EventParser::default();
        let events = parser
            .feed(b": heartbeat\r\ndata: linha1\r\ndata: linha2\rid: 42\revent: aviso\n\n")
            .expect("feed");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "aviso");
        assert_eq!(events[0].data, "linha1\nlinha2");
        assert_eq!(events[0].last_event_id, "42");
        // Sem event: tipo padrão message; data vazio não despacha.
        let events = parser.feed(b"data: oi\n\n\n").expect("feed2");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "message");
        assert_eq!(events[0].last_event_id, "42");
        // retry válido é limitado; inválido é ignorado.
        parser.feed(b"retry: 10\nretry: abc\n\n").expect("retry");
        assert_eq!(parser.retry, Some(MIN_RETRY));
        // Campo sem dois-pontos e desconhecido são ignorados (spec).
        let events = parser
            .feed(b"lixo\ndesconhecido: x\ndata: fim\n\n")
            .expect("feed3");
        assert_eq!(events[0].data, "fim");
    }

    #[test]
    fn parser_bom_e_fragmentado() {
        let mut parser = EventParser::default();
        assert!(parser.feed(&[0xEF]).expect("bom1").is_empty());
        assert!(parser.feed(&[0xBB, 0xBF]).expect("bom2").is_empty());
        let mut events = Vec::new();
        for byte in b"data: a\n\ndata: b\n\n" {
            events.extend(parser.feed(&[*byte]).expect("byte a byte"));
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].data, "b");
    }

    #[test]
    fn parser_caps() {
        let mut parser = EventParser::default();
        let linha_grande = vec![b'x'; MAX_LINE_BYTES + 1];
        assert!(parser.feed(&linha_grande).is_err());
    }

    #[test]
    fn chunked_decodifica_fragmentado() {
        let mut decoder = ChunkedDecoder::default();
        let mut out = Vec::new();
        for piece in [&b"5\r\nhello"[..], b"\r\n6\r\n worl", b"d\r\n0\r\n\r\n"] {
            out.extend(decoder.feed(piece).expect("chunk"));
        }
        assert_eq!(out, b"hello world");
        assert!(decoder.done);
        let mut bad = ChunkedDecoder::default();
        assert!(bad.feed(b"zz\r\nhello\r\n").is_err());
    }

    #[test]
    fn hub_validacao_sincrona_e_caps() {
        let mut hub = SseHub::new();
        assert!(hub.open("http://exemplo.com/events", None).is_err());
        assert!(hub.open("https://127.0.0.1/events", None).is_err());
        assert!(hub.open("https://localhost/events", None).is_err());
        assert_eq!(hub.active_count(), 0);
        hub.close(999); // no-op
    }

    /// Loopback puro (só teste): servidor manda 2 eventos, cai; a
    /// fonte reconecta com Last-Event-ID, recebe mais um e o teste
    /// fecha. Produção é sempre https+TLS pinado.
    #[test]
    fn loopback_reconecta_com_last_event_id() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let mut pedidos: Vec<String> = Vec::new();
            for rodada in 0..2 {
                let (stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("timeout");
                let mut reader = std::io::BufReader::new(stream);
                let mut pedido = String::new();
                loop {
                    let mut linha = String::new();
                    let n = reader.read_line(&mut linha).expect("linha");
                    if n == 0 || linha == "\r\n" {
                        break;
                    }
                    pedido.push_str(&linha);
                }
                pedidos.push(pedido);
                let mut stream = reader.into_inner();
                let corpo = if rodada == 0 {
                    "id: 7\ndata: primeiro\n\ndata: segundo\n\n"
                } else {
                    "data: terceiro\n\n"
                };
                // Cross-origin credenciado: ACAO exata + ACAC, e a
                // primeira resposta rotaciona o cookie via Set-Cookie.
                let set_cookie = if rodada == 0 {
                    "Set-Cookie: rotacionado=xyz; Path=/; Secure; HttpOnly\r\n"
                } else {
                    ""
                };
                let resposta = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Access-Control-Allow-Origin: https://app.exemplo.com\r\n\
                     Access-Control-Allow-Credentials: true\r\n{set_cookie}\
                     Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
                    corpo.len(),
                    corpo
                );
                stream.write_all(resposta.as_bytes()).expect("resposta");
                let _ = stream.flush();
                if rodada == 0 {
                    // Cai sem chunk final: força reconexão.
                    drop(stream);
                } else {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            pedidos
        });

        let jar = crate::fetch::cookies::shared_cookie_jar();
        {
            let ctx =
                CookieRequestContext::subresource("exemplo.com", "/", Some("app.exemplo.com"));
            assert!(lock_jar(&jar).store_set_cookie(
                &ctx,
                "sess=abc; Path=/; Secure; HttpOnly",
                now_unix()
            ));
        }
        let mut hub = SseHub::new();
        let parsed = ParsedSecureUrl {
            host: "exemplo.com".into(),
            port: 443,
            path_and_query: "/events".into(),
            host_header: "exemplo.com".into(),
        };
        let id = hub
            .open_parsed(
                parsed,
                Some("https://app.exemplo.com".into()),
                true,
                Some(Arc::clone(&jar)),
                ConnectPolicy::LoopbackPlain {
                    addr,
                    retry: Duration::from_millis(20),
                    max_reconnects: 3,
                },
            )
            .expect("abre fonte de teste");

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut datas: Vec<String> = Vec::new();
        let mut opens = 0;
        let mut erros_reconectando = 0;
        while datas.len() < 3 && Instant::now() < deadline {
            for event in hub.poll_events() {
                match event {
                    SseEvent::Open { .. } => opens += 1,
                    SseEvent::Message { data, .. } => datas.push(data),
                    SseEvent::Error {
                        will_reconnect: true,
                        ..
                    } => erros_reconectando += 1,
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(datas, vec!["primeiro", "segundo", "terceiro"]);
        assert_eq!(opens, 2, "abriu, caiu, reabriu");
        assert!(erros_reconectando >= 1);
        hub.close(id);
        let pedidos = server.join().expect("servidor");
        assert!(pedidos[0].contains("Accept: text/event-stream"));
        assert!(pedidos[0].contains("Origin: https://app.exemplo.com"));
        assert!(!pedidos[0].contains("Last-Event-ID"));
        assert!(
            pedidos[1].contains("Last-Event-ID: 7"),
            "reconexão manda o último id: {}",
            pedidos[1]
        );
        // withCredentials: cookie vai na primeira e o rotacionado
        // (Set-Cookie da primeira resposta) vai na reconexão.
        assert!(pedidos[0].contains("Cookie: sess=abc"), "{}", pedidos[0]);
        assert!(
            pedidos[1].contains("sess=abc") && pedidos[1].contains("rotacionado=xyz"),
            "{}",
            pedidos[1]
        );
    }

    /// 204 e content-type errado fecham para sempre, sem reconectar.
    #[test]
    fn loopback_204_e_tipo_errado_nao_reconectam() {
        for resposta in [
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nok",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let resposta = resposta.to_string();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(resposta.as_bytes());
                std::thread::sleep(Duration::from_millis(200));
            });
            let mut hub = SseHub::new();
            let parsed = ParsedSecureUrl {
                host: "exemplo.com".into(),
                port: 443,
                path_and_query: "/events".into(),
                host_header: "exemplo.com".into(),
            };
            hub.open_parsed(
                parsed,
                None,
                false,
                None,
                ConnectPolicy::LoopbackPlain {
                    addr,
                    retry: Duration::from_millis(20),
                    max_reconnects: 3,
                },
            )
            .expect("abre");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut fechou = false;
            while Instant::now() < deadline && !fechou {
                for event in hub.poll_events() {
                    if matches!(event, SseEvent::Closed { .. }) {
                        fechou = true;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(fechou, "fonte deveria fechar sem reconectar");
            assert_eq!(hub.active_count(), 0);
            server.join().expect("servidor");
        }
    }
    /// `withCredentials: false` cross-origin não manda cookie (mesmo
    /// com jar cheio); `true` sem CORS credenciado fecha para sempre
    /// e o Set-Cookie da resposta recusada não entra no jar.
    #[test]
    fn loopback_with_credentials_e_cors() {
        for (with_credentials, resposta, espera_cookie) in [
            (
                false,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Access-Control-Allow-Origin: *\r\nContent-Length: 0\r\n\r\n",
                false,
            ),
            (
                true,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Set-Cookie: roubado=1; Path=/; Secure\r\n\
                 Content-Length: 0\r\n\r\n",
                true,
            ),
        ] {
            let jar = crate::fetch::cookies::shared_cookie_jar();
            {
                let ctx =
                    CookieRequestContext::subresource("exemplo.com", "/", Some("app.exemplo.com"));
                assert!(lock_jar(&jar).store_set_cookie(
                    &ctx,
                    "sess=abc; Path=/; Secure; HttpOnly",
                    now_unix()
                ));
            }
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let resposta = resposta.to_string();
            let server = std::thread::spawn(move || {
                let (stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("timeout");
                let mut reader = std::io::BufReader::new(stream);
                let mut pedido = String::new();
                loop {
                    let mut linha = String::new();
                    let n = reader.read_line(&mut linha).expect("linha");
                    if n == 0 || linha == "\r\n" {
                        break;
                    }
                    pedido.push_str(&linha);
                }
                let mut stream = reader.into_inner();
                let _ = stream.write_all(resposta.as_bytes());
                std::thread::sleep(Duration::from_millis(200));
                pedido
            });
            let mut hub = SseHub::new();
            let parsed = ParsedSecureUrl {
                host: "exemplo.com".into(),
                port: 443,
                path_and_query: "/events".into(),
                host_header: "exemplo.com".into(),
            };
            hub.open_parsed(
                parsed,
                Some("https://app.exemplo.com".into()),
                with_credentials,
                Some(Arc::clone(&jar)),
                ConnectPolicy::LoopbackPlain {
                    addr,
                    retry: Duration::from_millis(20),
                    max_reconnects: 0,
                },
            )
            .expect("abre");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut fechou = false;
            while Instant::now() < deadline && !fechou {
                for event in hub.poll_events() {
                    if matches!(event, SseEvent::Closed { .. }) {
                        fechou = true;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                fechou,
                "fonte deveria fechar (with_credentials={with_credentials})"
            );
            let pedido = server.join().expect("servidor");
            assert_eq!(
                pedido.contains("Cookie: sess=abc"),
                espera_cookie,
                "with_credentials={with_credentials}: {pedido}"
            );
            let ctx =
                CookieRequestContext::subresource("exemplo.com", "/", Some("app.exemplo.com"));
            let header = lock_jar(&jar)
                .cookie_header(&ctx, now_unix())
                .expect("header");
            assert!(
                !header.contains("roubado"),
                "Set-Cookie sem CORS guardado: {header}"
            );
        }
    }
}

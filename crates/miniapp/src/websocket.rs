//! WebSocket cliente da página do mini app (`new WebSocket(...)`),
//! 100% Rust puro: framing/handshake via `tungstenite` (sem feature
//! de TLS dele — nada de native-tls/OpenSSL) sobre TLS nosso
//! (rustls + provider RustCrypto, o mesmo de `fetch.rs`, raízes
//! webpki-roots).
//!
//! Salvaguardas (mesmo espírito de `fetch.rs`):
//! - só `wss://`, sem credenciais na URL, fragmento nunca vai à rede
//!   nem aparece em erro (a query pode carregar token: erros nunca
//!   incluem a URL);
//! - anti-SSRF de verdade: o host é resolvido, **todos** os IPs
//!   precisam ser públicos/globais (loopback, RFC1918, link-local,
//!   CGNAT, multicast, reservado, documentação, ULA, Teredo/6to4…
//!   recusados) e a conexão TCP vai para o IP já validado (pinning:
//!   sem janela de DNS-rebinding entre validar e conectar); SNI e
//!   verificação de certificado usam o hostname original;
//! - tetos: sockets simultâneos, tamanho de mensagem (entrada e
//!   saída), fila de envio, fila de eventos (consumidor lento fecha
//!   o socket em vez de acumular memória), subprotocolos;
//! - uma thread por socket; eventos chegam por canal e o motor
//!   drena em `sync()`/`tick()` (mesmo padrão do fetch assíncrono).
//! - cookies do jar da origem (se o integrador ligar com
//!   [`WsHub::set_cookie_jar`]): como no navegador, o handshake manda
//!   os cookies aplicáveis ao alvo (`SameSite` contra a origem da
//!   página — cross-site só `SameSite=None`) e guarda os `Set-Cookie`
//!   da resposta do upgrade, inclusive de um upgrade recusado. O
//!   header `Cookie:` nunca volta para o JS nem para log/erro.
//!   [`WsHub::open_with_credentials`] com `false` desliga por socket
//!   (política do host; o JS não tem essa opção).
//!
//! Este módulo **não** conhece Boa/JS: quem integra traduz
//! [`WsEvent`] para os callbacks do shim e os pedidos do shim para
//! [`WsHub::open`]/[`WsHub::send_text`]/[`WsHub::close`]. O shim JS
//! necessário está descrito no relatório de integração; em resumo:
//! fila `__ws_requests` drenada pelo motor (como `__net_take`) e
//! `__ws_dispatch(json)` para entregar eventos.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::{Message, WebSocket};

use crate::fetch::cookies::{
    lock_jar, now_unix, origin_host, path_of, CookieRequestContext, SharedCookieJar,
};

/// Teto de sockets WebSocket simultâneos por mini app.
pub const MAX_SOCKETS: usize = 8;
/// Teto de uma mensagem (texto ou binária), entrada e saída.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// Teto de mensagens aguardando envio por socket.
pub const MAX_SEND_QUEUE: usize = 64;
/// Teto de eventos aguardando o motor drenar (todos os sockets).
pub const MAX_EVENT_QUEUE: usize = 256;
/// Teto de subprotocolos pedidos num `new WebSocket(url, [...])`.
pub const MAX_PROTOCOLS: usize = 8;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll da thread do socket: leitura com timeout curto para também
/// atender comandos de envio/fechamento sem travar.
const READ_POLL: Duration = Duration::from_millis(50);
const WRITE_POLL: Duration = Duration::from_millis(100);
/// Prazo para o peer responder o close handshake antes de cortar.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Prazo para entregar evento terminal (Error/Close) numa fila cheia.
const TERMINAL_EVENT_TIMEOUT: Duration = Duration::from_millis(500);

pub type SocketId = u64;

/// Erro de rede do mini app (WS e SSE compartilham). Mensagens nunca
/// contêm URL/query (pode haver token ali).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// Fora do contrato (esquema, host privado/SSRF, protocolo…).
    /// No shim JS vira exceção síncrona do construtor quando detectado
    /// em [`WsHub::open`], ou evento `error`+`close` quando detectado
    /// na thread (DNS).
    Recusado(String),
    /// Falha de rede/TLS/handshake.
    Rede(String),
    /// Acima de um teto de tamanho.
    GrandeDemais { limite: usize },
    /// Fila de envio/eventos cheia (backpressure honesto).
    FilaCheia,
    /// Socket já fechado/fechando.
    Fechado,
    /// Id desconhecido (já fechado e drenado).
    NaoEncontrado,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Recusado(m) => write!(f, "conexão recusada: {m}"),
            NetError::Rede(m) => write!(f, "falha de rede no mini app: {m}"),
            NetError::GrandeDemais { limite } => {
                write!(f, "mensagem do mini app acima de {limite} bytes")
            }
            NetError::FilaCheia => write!(f, "fila de envio cheia"),
            NetError::Fechado => write!(f, "socket fechado"),
            NetError::NaoEncontrado => write!(f, "socket desconhecido"),
        }
    }
}

impl std::error::Error for NetError {}

pub type WsError = NetError;

/// Dados de uma mensagem recebida.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsData {
    Text(String),
    Binary(Vec<u8>),
}

/// Evento socket → motor. `Close` é sempre o último evento de um id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    Open {
        id: SocketId,
        /// Subprotocolo negociado (`socket.protocol` no JS).
        protocol: Option<String>,
    },
    Message {
        id: SocketId,
        data: WsData,
    },
    /// Erro (sempre seguido de `Close`, como no navegador).
    Error {
        id: SocketId,
        message: String,
    },
    Close {
        id: SocketId,
        /// Código RFC 6455; 1006 = fechamento anormal (sem frame).
        code: u16,
        reason: String,
        was_clean: bool,
    },
}

/// Estado observável de um socket (`readyState` no JS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsState {
    Connecting,
    Open,
    Closed,
}

enum WsCommand {
    Text(String),
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
}

struct SocketSlot {
    cmd_tx: SyncSender<WsCommand>,
    alive: Arc<AtomicBool>,
    opened: Arc<AtomicBool>,
    buffered: Arc<AtomicUsize>,
}

/// Conjunto de sockets de um mini app. O motor guarda um por página
/// e drena [`WsHub::poll_events`] a cada `sync()`/`tick()`; ao fechar
/// a página, dropar o hub fecha todos os sockets.
pub struct WsHub {
    next_id: SocketId,
    sockets: HashMap<SocketId, SocketSlot>,
    event_tx: SyncSender<WsEvent>,
    event_rx: Receiver<WsEvent>,
    /// Jar da origem da página (o mesmo do fetcher). Sem jar, nenhum
    /// cookie é enviado nem guardado — nunca um jar escondido.
    jar: Option<SharedCookieJar>,
}

impl Default for WsHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WsHub {
    pub fn new() -> Self {
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(MAX_EVENT_QUEUE);
        Self {
            next_id: 1,
            sockets: HashMap::new(),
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

    /// Abre um socket `wss://`. Validação síncrona (esquema, host
    /// literal privado, subprotocolos, origem, teto de sockets)
    /// devolve `Err` — o shim traduz para exceção do construtor.
    /// DNS/TCP/TLS/handshake rodam na thread do socket e o resultado
    /// chega como evento `Open` ou `Error`+`Close`.
    ///
    /// `origin` deve ser a origem da página (`https://host`), como o
    /// navegador manda; `None` omite o header (só para testes/host
    /// sem origem conhecida — servidores costumam exigir).
    pub fn open(
        &mut self,
        url: &str,
        protocols: &[String],
        origin: Option<&str>,
    ) -> Result<SocketId, WsError> {
        // Navegador sempre manda cookie no handshake WS.
        self.open_with_credentials(url, protocols, origin, true)
    }

    /// Como [`WsHub::open`], com política de credenciais do host:
    /// `with_credentials: false` não envia cookie nem guarda
    /// `Set-Cookie` neste socket.
    pub fn open_with_credentials(
        &mut self,
        url: &str,
        protocols: &[String],
        origin: Option<&str>,
        with_credentials: bool,
    ) -> Result<SocketId, WsError> {
        let parsed = parse_secure_url(url, "wss")?;
        let protocols = validate_protocols(protocols)?;
        let origin = validate_origin(origin)?;
        self.prune_dead();
        if self.sockets.len() >= MAX_SOCKETS {
            return Err(NetError::Recusado(format!(
                "teto de {MAX_SOCKETS} sockets simultâneos excedido"
            )));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel(MAX_SEND_QUEUE);
        let alive = Arc::new(AtomicBool::new(true));
        let opened = Arc::new(AtomicBool::new(false));
        let buffered = Arc::new(AtomicUsize::new(0));
        let slot = SocketSlot {
            cmd_tx,
            alive: Arc::clone(&alive),
            opened: Arc::clone(&opened),
            buffered: Arc::clone(&buffered),
        };
        let event_tx = self.event_tx.clone();
        let jar = if with_credentials {
            self.jar.as_ref().map(Arc::clone)
        } else {
            None
        };
        let spawned = std::thread::Builder::new()
            .name(format!("miniapp-ws-{id}"))
            .spawn(move || {
                run_socket(
                    id, parsed, protocols, origin, jar, cmd_rx, event_tx, &opened, &buffered,
                );
                alive.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            return Err(NetError::Rede(
                "não foi possível criar a thread do socket".into(),
            ));
        }
        self.sockets.insert(id, slot);
        Ok(id)
    }

    pub fn send_text(&mut self, id: SocketId, text: &str) -> Result<(), WsError> {
        if text.len() > MAX_MESSAGE_BYTES {
            return Err(NetError::GrandeDemais {
                limite: MAX_MESSAGE_BYTES,
            });
        }
        self.enqueue(id, WsCommand::Text(text.to_string()), text.len())
    }

    pub fn send_binary(&mut self, id: SocketId, data: &[u8]) -> Result<(), WsError> {
        if data.len() > MAX_MESSAGE_BYTES {
            return Err(NetError::GrandeDemais {
                limite: MAX_MESSAGE_BYTES,
            });
        }
        self.enqueue(id, WsCommand::Binary(data.to_vec()), data.len())
    }

    fn enqueue(&mut self, id: SocketId, cmd: WsCommand, bytes: usize) -> Result<(), WsError> {
        let slot = self.sockets.get(&id).ok_or(NetError::NaoEncontrado)?;
        if !slot.alive.load(Ordering::SeqCst) {
            self.sockets.remove(&id);
            return Err(NetError::Fechado);
        }
        slot.buffered.fetch_add(bytes, Ordering::SeqCst);
        match slot.cmd_tx.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                slot.buffered.fetch_sub(bytes, Ordering::SeqCst);
                Err(NetError::FilaCheia)
            }
            Err(TrySendError::Disconnected(_)) => {
                slot.buffered.fetch_sub(bytes, Ordering::SeqCst);
                self.sockets.remove(&id);
                Err(NetError::Fechado)
            }
        }
    }

    /// Fecha um socket (close handshake com código/motivo). Código
    /// válido no JS: 1000 ou 3000..=4999; motivo ≤ 123 bytes.
    /// Fechar id desconhecido/já fechado é no-op, como no navegador.
    pub fn close(&mut self, id: SocketId, code: u16, reason: &str) -> Result<(), WsError> {
        if code != 1000 && !(3000..=4999).contains(&code) {
            return Err(NetError::Recusado(format!(
                "código de fechamento inválido: {code}"
            )));
        }
        if reason.len() > 123 {
            return Err(NetError::Recusado(
                "motivo de fechamento acima de 123 bytes".into(),
            ));
        }
        if let Some(slot) = self.sockets.get(&id) {
            // Fila cheia: o socket fecha pelo drop do canal de qualquer
            // forma quando o hub/slot sair; não bloquear o motor.
            let _ = slot.cmd_tx.try_send(WsCommand::Close {
                code,
                reason: reason.to_string(),
            });
        }
        Ok(())
    }

    /// Drena os eventos pendentes sem bloquear. Sockets que emitiram
    /// `Close` saem do hub aqui.
    pub fn poll_events(&mut self) -> Vec<WsEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            if let WsEvent::Close { id, .. } = &event {
                self.sockets.remove(id);
            }
            out.push(event);
            if out.len() >= MAX_EVENT_QUEUE {
                break;
            }
        }
        out
    }

    pub fn state(&self, id: SocketId) -> Option<WsState> {
        let slot = self.sockets.get(&id)?;
        if !slot.alive.load(Ordering::SeqCst) {
            Some(WsState::Closed)
        } else if slot.opened.load(Ordering::SeqCst) {
            Some(WsState::Open)
        } else {
            Some(WsState::Connecting)
        }
    }

    /// Bytes enfileirados ainda não escritos (`bufferedAmount`).
    pub fn buffered_amount(&self, id: SocketId) -> usize {
        self.sockets
            .get(&id)
            .map(|s| s.buffered.load(Ordering::SeqCst))
            .unwrap_or(0)
    }

    pub fn active_count(&mut self) -> usize {
        self.prune_dead();
        self.sockets.len()
    }

    /// Fecha todos os sockets (página fechando). As threads terminam
    /// sozinhas; eventos finais podem ainda chegar via `poll_events`.
    pub fn close_all(&mut self) {
        for slot in self.sockets.values() {
            let _ = slot.cmd_tx.try_send(WsCommand::Close {
                code: 1000,
                reason: String::new(),
            });
        }
        self.sockets.clear();
    }

    fn prune_dead(&mut self) {
        self.sockets
            .retain(|_, slot| slot.alive.load(Ordering::SeqCst));
    }
}

impl Drop for WsHub {
    fn drop(&mut self) {
        // Dropar os cmd_tx encerra as threads (close 1000 best-effort
        // já tentado se o integrador chamou close_all antes).
        self.sockets.clear();
    }
}

// ---------------------------------------------------------------------------
// URL / origem / subprotocolos
// ---------------------------------------------------------------------------

/// URL segura já quebrada e validada (host literal privado recusado
/// aqui; hostname é conferido após o DNS, na thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSecureUrl {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) path_and_query: String,
    /// `host[:port]` para o header Host (porta só se não-default).
    pub(crate) host_header: String,
}

/// Quebra e valida `scheme://host[:porta]/path?query`. Só o esquema
/// pedido (`wss`/`https`), sem credenciais, sem controles/espaços,
/// host DNS ASCII ou IP literal público. Fragmento é descartado.
pub(crate) fn parse_secure_url(url: &str, scheme: &str) -> Result<ParsedSecureUrl, NetError> {
    let rest = url
        .strip_prefix(scheme)
        .and_then(|r| r.strip_prefix("://"))
        .ok_or_else(|| NetError::Recusado(format!("mini app só conecta via {scheme}://")))?;
    if rest.is_empty()
        || rest
            .chars()
            .any(|c| c.is_control() || c == ' ' || c == '\\')
    {
        return Err(NetError::Recusado("URL inválida".into()));
    }
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(NetError::Recusado("host ausente ou com credenciais".into()));
    }
    let (host_raw, port) = split_authority(authority)?;
    let host = validate_host(host_raw)?;
    let path_and_query = if path.starts_with('#') {
        "/".to_string()
    } else if let Some(q) = path.strip_prefix('?') {
        format!("/?{}", q.split('#').next().unwrap_or_default())
    } else {
        path.split('#').next().unwrap_or("/").to_string()
    };
    let host_header = if port == 443 {
        bracket_ipv6(&host)
    } else {
        format!("{}:{port}", bracket_ipv6(&host))
    };
    Ok(ParsedSecureUrl {
        host,
        port,
        path_and_query,
        host_header,
    })
}

fn bracket_ipv6(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn split_authority(authority: &str) -> Result<(&str, u16), NetError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| NetError::Recusado("host IPv6 inválido".into()))?;
        let host = &rest[..end];
        let tail = &rest[end + 1..];
        let port = if tail.is_empty() {
            443
        } else if let Some(p) = tail.strip_prefix(':') {
            parse_port(p)?
        } else {
            return Err(NetError::Recusado("autoridade inválida".into()));
        };
        return Ok((host, port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Ok((host, parse_port(port)?)),
        Some(_) => Err(NetError::Recusado("IPv6 literal exige colchetes".into())),
        None => Ok((authority, 443)),
    }
}

fn parse_port(raw: &str) -> Result<u16, NetError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NetError::Recusado("porta inválida".into()));
    }
    match raw.parse::<u32>() {
        Ok(p) if (1..=65535).contains(&p) => Ok(p as u16),
        _ => Err(NetError::Recusado("porta fora do intervalo".into())),
    }
}

/// Valida o host e devolve a forma normalizada (minúscula, sem ponto
/// final). IP literal precisa ser público; formas numéricas
/// ofuscadas (`2130706433`, `0x7f000001`, `0177.0.0.1`) são
/// recusadas em vez de interpretadas — navegador interpretaria, nós
/// preferimos recusar a virar SSRF.
fn validate_host(raw: &str) -> Result<String, NetError> {
    let host = raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 {
        return Err(NetError::Recusado("host inválido".into()));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(NetError::Recusado(
                "host privado/loopback não é permitido".into(),
            ));
        }
        return Ok(host);
    }
    if host.contains(':') {
        return Err(NetError::Recusado("host IPv6 inválido".into()));
    }
    // Nomes que por definição são locais/internos.
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host.ends_with(".lan")
        || host.ends_with(".intranet")
        || host.ends_with(".corp")
    {
        return Err(NetError::Recusado(
            "host privado/loopback não é permitido".into(),
        ));
    }
    let labels: Vec<&str> = host.split('.').collect();
    let all_numeric = labels
        .iter()
        .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
    if all_numeric || host.starts_with("0x") || labels.iter().any(|l| l.starts_with("0x")) {
        // Número solto / dotted inválido / hex: tentativa de ofuscar IP.
        return Err(NetError::Recusado("host numérico inválido".into()));
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(NetError::Recusado(
                "host inválido (IDNA/punycode exigido)".into(),
            ));
        }
    }
    Ok(host)
}

/// Origem da página para o header `Origin`: só `https://host[:porta]`.
pub(crate) fn validate_origin(origin: Option<&str>) -> Result<Option<String>, NetError> {
    match origin {
        None => Ok(None),
        Some(raw) => {
            let parsed = parse_secure_url(raw, "https")?;
            if parsed.path_and_query != "/" {
                return Err(NetError::Recusado("origem inválida".into()));
            }
            Ok(Some(format!("https://{}", parsed.host_header)))
        }
    }
}

fn validate_protocols(protocols: &[String]) -> Result<Vec<String>, NetError> {
    if protocols.len() > MAX_PROTOCOLS {
        return Err(NetError::Recusado(format!(
            "subprotocolos demais (máx. {MAX_PROTOCOLS})"
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for proto in protocols {
        // Token RFC 7230, sem separadores.
        let valid = !proto.is_empty()
            && proto.len() <= 128
            && proto.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#'
                            | b'$'
                            | b'%'
                            | b'&'
                            | b'\''
                            | b'*'
                            | b'+'
                            | b'-'
                            | b'.'
                            | b'^'
                            | b'_'
                            | b'`'
                            | b'|'
                            | b'~'
                    )
            });
        if !valid {
            return Err(NetError::Recusado("subprotocolo inválido".into()));
        }
        if out.contains(proto) {
            return Err(NetError::Recusado("subprotocolo duplicado".into()));
        }
        out.push(proto.clone());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Anti-SSRF: IP público + resolução pinada
// ---------------------------------------------------------------------------

/// `true` só para IP global unicast de verdade. Tudo o resto
/// (privado, loopback, link-local, CGNAT, multicast, reservado,
/// documentação, benchmarking, ULA, Teredo/6to4 que embutem IPv4…)
/// é recusado.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0                                  // 0.0.0.0/8 "esta rede"
        || a == 10                             // RFC1918
        || (a == 100 && (64..=127).contains(&b)) // CGNAT 100.64/10
        || a == 127                            // loopback
        || (a == 169 && b == 254)              // link-local (metadata!)
        || (a == 172 && (16..=31).contains(&b)) // RFC1918
        || (a == 192 && b == 0 && c == 0)      // 192.0.0.0/24 reservado
        || (a == 192 && b == 0 && c == 2)      // TEST-NET-1
        || (a == 192 && b == 88 && c == 99)    // 6to4 relay (deprecado)
        || (a == 192 && b == 168)              // RFC1918
        || (a == 198 && (b == 18 || b == 19))  // benchmarking 198.18/15
        || (a == 198 && b == 51 && c == 100)   // TEST-NET-2
        || (a == 203 && b == 0 && c == 113)    // TEST-NET-3
        || a >= 224) // multicast + reservado + broadcast
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    // Só global unicast 2000::/3 (exclui loopback, ULA fc00::/7,
    // link-local fe80::/10, multicast ff00::/8, unspecified, ::ffff:).
    if seg[0] & 0xe000 != 0x2000 {
        return false;
    }
    // Dentro de 2000::/3, os blocos especiais conhecidos:
    !(seg[0] == 0x2001 && seg[1] == 0x0db8        // documentação
        || seg[0] == 0x2001 && seg[1] == 0x0000    // Teredo (embute IPv4)
        || seg[0] == 0x2001 && seg[1] == 0x0002    // benchmarking
        || seg[0] == 0x2001 && (seg[1] & 0xfff0) == 0x0010 // ORCHID
        || seg[0] == 0x2002                        // 6to4 (embute IPv4)
        || (seg[0] & 0xfff0) == 0x3ff0) // documentação 3fff::/20
}

/// Resolve o host e exige que **todos** os endereços sejam públicos.
/// Devolve os endereços para conectar direto neles (pinning).
pub(crate) fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>, NetError> {
    let resolved: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| NetError::Rede("falha ao resolver o host".into()))?
        .collect();
    if resolved.is_empty() {
        return Err(NetError::Rede("host sem endereços".into()));
    }
    if resolved.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(NetError::Recusado(
            "host resolve para endereço privado/loopback".into(),
        ));
    }
    let mut out: Vec<SocketAddr> = Vec::new();
    for addr in resolved {
        if !out.contains(&addr) {
            out.push(addr);
        }
        if out.len() >= 8 {
            break;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// TLS (rustls + RustCrypto) sobre TCP pinado
// ---------------------------------------------------------------------------

fn tls_config() -> Result<Arc<rustls::ClientConfig>, NetError> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    let cached = CONFIG.get_or_init(|| {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // Provider explícito RustCrypto — o mesmo do fetch.rs; nunca
        // o default do rustls (aws-lc/ring não entram no binário).
        let mut config =
            rustls::ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(roots)
                .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    });
    match cached {
        Ok(config) => Ok(Arc::clone(config)),
        Err(message) => Err(NetError::Rede(format!("configuração TLS: {message}"))),
    }
}

/// Stream TLS com escrita segura para poll/timeout: o plaintext é
/// enfileirado aqui e drenado via `write_tls` (bytes de ciphertext
/// parcialmente escritos são rastreados pelo rustls), então um
/// `WouldBlock`/timeout no meio nunca duplica nem perde dados —
/// diferente de `StreamOwned::write`, que pode reportar erro depois
/// de já ter aceitado o plaintext.
pub(crate) struct TlsStream {
    conn: rustls::ClientConnection,
    sock: TcpStream,
    plain: Vec<u8>,
    plain_pos: usize,
    eof: bool,
    out: VecDeque<u8>,
}

impl TlsStream {
    pub(crate) fn connect(parsed: &ParsedSecureUrl) -> Result<Self, NetError> {
        let addrs = resolve_public(&parsed.host, parsed.port)?;
        let mut last_err: Option<io::Error> = None;
        let mut sock: Option<TcpStream> = None;
        for addr in &addrs {
            match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
                Ok(stream) => {
                    sock = Some(stream);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let sock = match sock {
            Some(stream) => stream,
            None => {
                let detail = last_err
                    .map(|e| e.kind().to_string())
                    .unwrap_or_else(|| "sem endereços".into());
                return Err(NetError::Rede(format!("conexão TCP falhou ({detail})")));
            }
        };
        let _ = sock.set_nodelay(true);
        let _ = sock.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let _ = sock.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
        let server_name = rustls::pki_types::ServerName::try_from(parsed.host.clone())
            .map_err(|_| NetError::Recusado("host inválido para TLS".into()))?;
        let conn = rustls::ClientConnection::new(tls_config()?, server_name)
            .map_err(|e| NetError::Rede(format!("TLS: {e}")))?;
        let mut stream = Self {
            conn,
            sock,
            plain: Vec::new(),
            plain_pos: 0,
            eof: false,
            out: VecDeque::new(),
        };
        stream.handshake()?;
        let _ = stream.sock.set_read_timeout(Some(READ_POLL));
        let _ = stream.sock.set_write_timeout(Some(WRITE_POLL));
        Ok(stream)
    }

    fn handshake(&mut self) -> Result<(), NetError> {
        while self.conn.is_handshaking() {
            if self.conn.wants_write() {
                self.conn
                    .write_tls(&mut self.sock)
                    .map_err(|e| NetError::Rede(format!("TLS handshake: {}", e.kind())))?;
            }
            if self.conn.wants_read() {
                match self.conn.read_tls(&mut self.sock) {
                    Ok(0) => return Err(NetError::Rede("TLS: servidor fechou".into())),
                    Ok(_) => {
                        self.conn
                            .process_new_packets()
                            .map_err(|e| NetError::Rede(format!("TLS: {e}")))?;
                    }
                    Err(e) => return Err(NetError::Rede(format!("TLS handshake: {}", e.kind()))),
                }
            }
        }
        Ok(())
    }

    /// Drena plaintext enfileirado para o socket. `WouldBlock` aqui é
    /// só "ainda não saiu tudo" — os bytes ficam na fila.
    fn drain_out(&mut self) -> io::Result<()> {
        while !self.out.is_empty() {
            let chunk: Vec<u8> = self.out.iter().take(16 * 1024).copied().collect();
            let accepted = self.conn.writer().write(&chunk)?;
            if accepted == 0 {
                break;
            }
            self.out.drain(..accepted);
        }
        while self.conn.wants_write() {
            match self.conn.write_tls(&mut self.sock) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if is_would_block(&e) => return Err(would_block()),
                Err(e) => return Err(e),
            }
        }
        if self.out.is_empty() {
            Ok(())
        } else {
            Err(would_block())
        }
    }

    /// Puxa plaintext novo do socket para `self.plain`.
    fn fill_plain(&mut self) -> io::Result<()> {
        loop {
            let mut buf = [0u8; 16 * 1024];
            match self.conn.reader().read(&mut buf) {
                Ok(0) => {}
                Ok(n) => {
                    self.plain.clear();
                    self.plain.extend_from_slice(&buf[..n]);
                    self.plain_pos = 0;
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
            if self.eof {
                return Ok(());
            }
            match self.conn.read_tls(&mut self.sock) {
                Ok(0) => self.eof = true,
                Ok(_) => {
                    self.conn
                        .process_new_packets()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                }
                Err(e) if is_would_block(&e) => return Err(would_block()),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.plain_pos >= self.plain.len() {
            self.fill_plain()?;
            if self.plain_pos >= self.plain.len() {
                return Ok(0); // EOF limpo (close_notify ou FIN)
            }
        }
        let available = &self.plain[self.plain_pos..];
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.plain_pos += n;
        Ok(n)
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Teto da fila: nosso loop escreve uma mensagem por vez, então
        // passar disso é bug/backpressure estourado — erro honesto.
        if self.out.len() + buf.len() > MAX_MESSAGE_BYTES + 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "fila de escrita TLS cheia",
            ));
        }
        self.out.extend(buf.iter().copied());
        // Tenta drenar já; WouldBlock não é erro aqui porque os bytes
        // foram aceitos na fila (flush reporta o que falta).
        match self.drain_out() {
            Ok(()) => Ok(buf.len()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(buf.len()),
            Err(e) => Err(e),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.drain_out()
    }
}

pub(crate) fn is_would_block(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

fn would_block() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "aguardando socket")
}

// ---------------------------------------------------------------------------
// Thread do socket
// ---------------------------------------------------------------------------

fn emit(event_tx: &SyncSender<WsEvent>, event: WsEvent) -> bool {
    // Mensagem/Open: fila cheia = consumidor não está drenando;
    // fechar o socket é o backpressure honesto (sem crescer memória).
    event_tx.try_send(event).is_ok()
}

fn emit_terminal(event_tx: &SyncSender<WsEvent>, event: WsEvent) {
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

#[allow(clippy::too_many_arguments)] // contexto da thread, uma vez por socket
fn run_socket(
    id: SocketId,
    parsed: ParsedSecureUrl,
    protocols: Vec<String>,
    origin: Option<String>,
    jar: Option<SharedCookieJar>,
    cmd_rx: Receiver<WsCommand>,
    event_tx: SyncSender<WsEvent>,
    opened: &AtomicBool,
    buffered: &AtomicUsize,
) {
    let stream = match TlsStream::connect(&parsed) {
        Ok(stream) => stream,
        Err(e) => {
            emit_terminal(
                &event_tx,
                WsEvent::Error {
                    id,
                    message: e.to_string(),
                },
            );
            emit_terminal(
                &event_tx,
                WsEvent::Close {
                    id,
                    code: 1006,
                    reason: e.to_string(),
                    was_clean: false,
                },
            );
            return;
        }
    };
    run_connected_socket(
        id,
        stream,
        &parsed,
        &protocols,
        origin.as_deref(),
        jar.as_ref(),
        cmd_rx,
        &event_tx,
        opened,
        buffered,
    );
}

/// Handshake + loop sobre um stream já conectado (TLS em produção;
/// TCP puro só no teste de loopback). É aqui que o cookie entra e
/// sai: header calculado na hora do handshake (não no `open`, para
/// enxergar cookie setado depois) e `Set-Cookie` da resposta —
/// aceita ou recusada — guardado no jar.
#[allow(clippy::too_many_arguments)]
fn run_connected_socket<S: Read + Write>(
    id: SocketId,
    stream: S,
    parsed: &ParsedSecureUrl,
    protocols: &[String],
    origin: Option<&str>,
    jar: Option<&SharedCookieJar>,
    cmd_rx: Receiver<WsCommand>,
    event_tx: &SyncSender<WsEvent>,
    opened: &AtomicBool,
    buffered: &AtomicUsize,
) {
    let fail = |message: String| {
        emit_terminal(
            event_tx,
            WsEvent::Error {
                id,
                message: message.clone(),
            },
        );
        emit_terminal(
            event_tx,
            WsEvent::Close {
                id,
                code: 1006,
                reason: message,
                was_clean: false,
            },
        );
    };
    let initiator = origin.and_then(origin_host);
    let cookie_ctx = CookieRequestContext::subresource(
        &parsed.host,
        path_of(&parsed.path_and_query),
        initiator.as_deref(),
    );
    let cookie_header = jar.and_then(|jar| lock_jar(jar).cookie_header(&cookie_ctx, now_unix()));
    // Handshake HTTP Upgrade com os headers do contrato. A base vem
    // do IntoClientRequest do tungstenite (Host/Connection/Upgrade/
    // Sec-WebSocket-Version/Key — um Request montado à mão NÃO ganha
    // esses headers e o servidor recusa); nós pomos User-Agent/
    // Origin/Protocol e o Cookie do jar (nunca vindo do JS).
    use tungstenite::client::IntoClientRequest;
    let uri: Result<tungstenite::http::Uri, _> =
        format!("wss://{}{}", parsed.host_header, parsed.path_and_query).parse();
    let request = uri
        .map_err(|_| ())
        .and_then(|uri| uri.into_client_request().map_err(|_| ()));
    let mut request = match request {
        Ok(request) => request,
        Err(()) => return fail("requisição WebSocket inválida".into()),
    };
    {
        let headers = request.headers_mut();
        headers.insert(
            "User-Agent",
            tungstenite::http::HeaderValue::from_static("telegram-rust-miniapp/0.1"),
        );
        if let Some(origin) = origin {
            if let Ok(value) = tungstenite::http::HeaderValue::from_str(origin) {
                headers.insert("Origin", value);
            }
        }
        if !protocols.is_empty() {
            if let Ok(value) = tungstenite::http::HeaderValue::from_str(&protocols.join(", ")) {
                headers.insert("Sec-WebSocket-Protocol", value);
            }
        }
        if let Some(cookie) = &cookie_header {
            if let Ok(value) = tungstenite::http::HeaderValue::from_str(cookie) {
                headers.insert("Cookie", value);
            }
        }
    }
    let config = WebSocketConfig::default()
        .read_buffer_size(64 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_MESSAGE_BYTES + 64 * 1024)
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    // Timeout de handshake: o socket já está em poll curto pós-TLS;
    // o handshake do tungstenite é bloqueante sobre esse poll, então
    // damos um prazo total via tentativas Interrupted.
    let (ws, response) = match handshake_with_deadline(request, stream, config) {
        Ok(pair) => pair,
        Err((message, set_cookies)) => {
            if let Some(jar) = jar {
                lock_jar(jar).store_set_cookies(&cookie_ctx, &set_cookies, now_unix());
            }
            return fail(message);
        }
    };
    if let Some(jar) = jar {
        let set_cookies = set_cookie_headers(response.headers());
        lock_jar(jar).store_set_cookies(&cookie_ctx, &set_cookies, now_unix());
    }
    let protocol = response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| protocols.iter().any(|p| p == v));
    opened.store(true, Ordering::SeqCst);
    if !emit(event_tx, WsEvent::Open { id, protocol }) {
        return;
    }
    run_loop(id, ws, cmd_rx, event_tx, buffered);
}

fn set_cookie_headers(headers: &tungstenite::http::HeaderMap) -> Vec<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_string))
        .collect()
}

/// Handshake do tungstenite com prazo: `Interrupted` carrega a
/// máquina de handshake para retomar (é assim que ele sinaliza
/// WouldBlock), então retomamos até o deadline. No erro HTTP, os
/// `Set-Cookie` da resposta voltam junto para o jar guardar.
type HandshakeOk<S> = (WebSocket<S>, tungstenite::http::Response<Option<Vec<u8>>>);

fn handshake_with_deadline<S: Read + Write>(
    request: tungstenite::http::Request<()>,
    stream: S,
    config: WebSocketConfig,
) -> Result<HandshakeOk<S>, (String, Vec<String>)> {
    use tungstenite::handshake::HandshakeError;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut attempt = tungstenite::client::client_with_config(request, stream, Some(config));
    loop {
        match attempt {
            Ok(pair) => return Ok(pair),
            Err(HandshakeError::Interrupted(machine)) => {
                if Instant::now() >= deadline {
                    return Err(("handshake WebSocket expirou".into(), Vec::new()));
                }
                attempt = machine.handshake();
            }
            Err(HandshakeError::Failure(e)) => {
                return Err(match e {
                    tungstenite::Error::Http(response) => (
                        format!("servidor recusou o upgrade (HTTP {})", response.status()),
                        set_cookie_headers(response.headers()),
                    ),
                    other => (format!("handshake WebSocket falhou: {other}"), Vec::new()),
                });
            }
        }
    }
}

/// Loop de um socket já aberto. Genérico sobre o stream para o teste
/// de framing em loopback usar TCP puro (produção é sempre TLS).
fn run_loop<S: Read + Write>(
    id: SocketId,
    mut ws: WebSocket<S>,
    cmd_rx: Receiver<WsCommand>,
    event_tx: &SyncSender<WsEvent>,
    buffered: &AtomicUsize,
) {
    let mut pending: VecDeque<Message> = VecDeque::new();
    let mut in_flight = false;
    let mut closing: Option<Instant> = None;
    let mut close_info: Option<(u16, String, bool)> = None;

    'outer: loop {
        // Comandos do motor.
        loop {
            match cmd_rx.try_recv() {
                Ok(WsCommand::Text(text)) => {
                    if closing.is_none() {
                        pending.push_back(Message::Text(text.into()));
                    } else {
                        buffered.fetch_sub(text.len(), Ordering::SeqCst);
                    }
                }
                Ok(WsCommand::Binary(data)) => {
                    if closing.is_none() {
                        pending.push_back(Message::Binary(data.into()));
                    } else {
                        buffered.fetch_sub(data.len(), Ordering::SeqCst);
                    }
                }
                Ok(WsCommand::Close { code, reason }) => {
                    if closing.is_none() {
                        closing = Some(Instant::now() + CLOSE_TIMEOUT);
                        let frame = CloseFrame {
                            code: tungstenite::protocol::frame::coding::CloseCode::from(code),
                            reason: reason.into(),
                        };
                        let _ = ws.close(Some(frame));
                        close_info = Some((code, String::new(), true));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // Hub dropado: fecha e sai.
                    if closing.is_none() {
                        closing = Some(Instant::now() + CLOSE_TIMEOUT);
                        let _ = ws.close(None);
                        close_info = Some((1000, String::new(), true));
                    }
                    break;
                }
            }
        }

        // Escreve no máximo uma mensagem por vez até o flush sair;
        // pong automático do tungstenite sai no mesmo flush.
        if !in_flight && closing.is_none() {
            if let Some(message) = pending.pop_front() {
                let bytes = message.len();
                match ws.write(message) {
                    Ok(()) => {
                        in_flight = true;
                        buffered.fetch_sub(bytes, Ordering::SeqCst);
                    }
                    Err(e) => {
                        buffered.fetch_sub(bytes, Ordering::SeqCst);
                        emit_terminal(
                            event_tx,
                            WsEvent::Error {
                                id,
                                message: format!("falha ao enviar: {e}"),
                            },
                        );
                        close_info = Some((1006, String::new(), false));
                        break 'outer;
                    }
                }
            }
        }
        match ws.flush() {
            Ok(()) => in_flight = false,
            Err(tungstenite::Error::Io(e)) if is_would_block(&e) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                if close_info.is_none() {
                    close_info = Some((1006, String::new(), false));
                }
                break 'outer;
            }
            Err(e) => {
                emit_terminal(
                    event_tx,
                    WsEvent::Error {
                        id,
                        message: format!("falha ao enviar: {e}"),
                    },
                );
                close_info = Some((1006, String::new(), false));
                break 'outer;
            }
        }

        if let Some(deadline) = closing {
            if Instant::now() >= deadline {
                break 'outer;
            }
        }

        // Leitura (poll curto do socket segura o ritmo do loop).
        match ws.read() {
            Ok(Message::Text(text)) => {
                if !emit(
                    event_tx,
                    WsEvent::Message {
                        id,
                        data: WsData::Text(text.to_string()),
                    },
                ) {
                    close_info = Some((1006, "consumidor lento".into(), false));
                    break 'outer;
                }
            }
            Ok(Message::Binary(data)) => {
                if !emit(
                    event_tx,
                    WsEvent::Message {
                        id,
                        data: WsData::Binary(data.to_vec()),
                    },
                ) {
                    close_info = Some((1006, "consumidor lento".into(), false));
                    break 'outer;
                }
            }
            Ok(Message::Close(frame)) => {
                // Peer fechou (ou respondeu nosso close): limpo se
                // veio frame de fechamento.
                let (code, reason) = match frame {
                    Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
                    None => (1005, String::new()),
                };
                let _ = ws.flush();
                close_info = Some((code, reason, true));
                break 'outer;
            }
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {
                // Ping: o tungstenite já enfileirou o pong; o flush do
                // próximo giro manda. Pong/Frame: nada a entregar.
            }
            Err(tungstenite::Error::Io(e)) if is_would_block(&e) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                if close_info.is_none() {
                    close_info = Some((1006, String::new(), false));
                }
                break 'outer;
            }
            Err(e) => {
                // Inclui mensagem acima do teto e UTF-8 inválido:
                // erro + fechamento anormal, como o navegador.
                emit_terminal(
                    event_tx,
                    WsEvent::Error {
                        id,
                        message: format!("erro no socket: {e}"),
                    },
                );
                close_info = Some((1006, String::new(), false));
                break 'outer;
            }
        }
    }

    let (code, reason, was_clean) = close_info.unwrap_or((1006, String::new(), false));
    emit_terminal(
        event_tx,
        WsEvent::Close {
            id,
            code,
            reason,
            was_clean,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn url_so_wss_sem_credenciais_fragmento_fora() {
        let parsed =
            parse_secure_url("wss://exemplo.com:8443/ws?token=abc#frag", "wss").expect("válida");
        assert_eq!(parsed.host, "exemplo.com");
        assert_eq!(parsed.port, 8443);
        assert_eq!(parsed.path_and_query, "/ws?token=abc");
        assert_eq!(parsed.host_header, "exemplo.com:8443");
        assert!(parse_secure_url("ws://exemplo.com/ws", "wss").is_err());
        assert!(parse_secure_url("https://exemplo.com/ws", "wss").is_err());
        assert!(parse_secure_url("wss://user:pass@exemplo.com/ws", "wss").is_err());
        assert!(parse_secure_url("wss://exemplo.com:0/ws", "wss").is_err());
        assert!(parse_secure_url("wss://exemplo.com:99999/ws", "wss").is_err());
        assert!(parse_secure_url("wss:///ws", "wss").is_err());
        let padrao = parse_secure_url("wss://EXEMPLO.com.", "wss").expect("default");
        assert_eq!(padrao.host, "exemplo.com");
        assert_eq!(padrao.port, 443);
        assert_eq!(padrao.path_and_query, "/");
        assert_eq!(padrao.host_header, "exemplo.com");
    }

    #[test]
    fn ssrf_host_literal_e_nomes_locais_recusados() {
        for url in [
            "wss://127.0.0.1/ws",
            "wss://127.1/ws",
            "wss://10.0.0.5/ws",
            "wss://172.16.0.1/ws",
            "wss://192.168.1.1/ws",
            "wss://169.254.169.254/latest/meta-data",
            "wss://100.64.0.1/ws",
            "wss://0.0.0.0/ws",
            "wss://[::1]/ws",
            "wss://[fe80::1]/ws",
            "wss://[fd00::1]/ws",
            "wss://[::ffff:127.0.0.1]/ws",
            "wss://localhost/ws",
            "wss://api.localhost/ws",
            "wss://servidor.local/ws",
            "wss://db.internal/ws",
            "wss://2130706433/ws",
            "wss://0x7f000001/ws",
            "wss://0177.0.0.1/ws",
            "wss://999.1.1.1/ws",
        ] {
            assert!(
                parse_secure_url(url, "wss").is_err(),
                "deveria recusar {url}"
            );
        }
        // IP público literal passa na validação síncrona.
        assert!(parse_secure_url("wss://8.8.8.8/ws", "wss").is_ok());
        assert!(parse_secure_url("wss://[2606:4700:4700::1111]/ws", "wss").is_ok());
    }

    #[test]
    fn ssrf_is_public_ip() {
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
        ] {
            assert!(is_public_ip(ip.parse().expect("ip")), "{ip} público");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.169.254",
            "100.100.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2002:7f00:1::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_public_ip(ip.parse().expect("ip")), "{ip} não-público");
        }
    }

    #[test]
    fn ssrf_resolve_localhost_recusa() {
        // localhost resolve para loopback via /etc/hosts: a guarda de
        // DNS tem que recusar mesmo se o nome passasse.
        assert!(resolve_public("localhost", 443).is_err());
        assert!(resolve_public("127.0.0.1", 443).is_err());
    }

    #[test]
    fn protocolos_e_origem_validados() {
        assert!(validate_protocols(&["chat".into(), "v2.json".into()]).is_ok());
        assert!(validate_protocols(&["com espaço".into()]).is_err());
        assert!(validate_protocols(&["dup".into(), "dup".into()]).is_err());
        assert!(validate_protocols(&vec!["a".into(); MAX_PROTOCOLS + 1]).is_err());
        assert_eq!(
            validate_origin(Some("https://app.exemplo.com")).expect("origem"),
            Some("https://app.exemplo.com".to_string())
        );
        assert!(validate_origin(Some("http://app.exemplo.com")).is_err());
        assert!(validate_origin(Some("https://app.exemplo.com/caminho")).is_err());
        assert_eq!(validate_origin(None).expect("sem origem"), None);
    }

    #[test]
    fn hub_caps_e_validacao_sincrona() {
        let mut hub = WsHub::new();
        // Esquema errado / SSRF literal: erro síncrono, sem thread.
        assert!(hub.open("ws://exemplo.com/ws", &[], None).is_err());
        assert!(hub.open("wss://127.0.0.1/ws", &[], None).is_err());
        assert_eq!(hub.active_count(), 0);
        // Mensagem acima do teto e id desconhecido.
        let grande = "x".repeat(MAX_MESSAGE_BYTES + 1);
        assert!(matches!(
            hub.send_text(999, &grande),
            Err(NetError::GrandeDemais { .. })
        ));
        assert!(matches!(
            hub.send_text(999, "oi"),
            Err(NetError::NaoEncontrado)
        ));
        // Código de fechamento fora do contrato JS.
        assert!(hub.close(999, 1006, "").is_err());
        assert!(hub.close(999, 1000, "").is_ok());
    }

    /// Framing de verdade em loopback (TCP puro só no teste; produção
    /// é sempre wss+TLS): eco texto/binário, ping→pong, close limpo.
    #[test]
    fn framing_loopback_eco_ping_close() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut ws = tungstenite::accept(stream).expect("accept ws");
            // Eco até o close; registra se o pong do nosso ping voltou.
            let mut viu_pong = false;
            ws.send(Message::Ping(vec![7u8].into())).expect("ping");
            loop {
                match ws.read() {
                    Ok(Message::Text(text)) => {
                        ws.send(Message::Text(format!("eco:{text}").into()))
                            .expect("eco texto");
                    }
                    Ok(Message::Binary(data)) => {
                        ws.send(Message::Binary(data)).expect("eco binário");
                    }
                    Ok(Message::Pong(_)) => viu_pong = true,
                    Ok(Message::Close(_frame)) => {
                        // O tungstenite já enfileirou a resposta ao
                        // close; flush é quem a manda.
                        let _ = ws.flush();
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            viu_pong
        });

        let stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(READ_POLL))
            .expect("poll leitura");
        stream
            .set_write_timeout(Some(WRITE_POLL))
            .expect("poll escrita");
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (ws, _resp) = tungstenite::client::client_with_config(
            format!("ws://{addr}/ws"),
            stream,
            Some(config),
        )
        .expect("handshake cliente");

        let (cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel(MAX_SEND_QUEUE);
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(MAX_EVENT_QUEUE);
        let buffered = Arc::new(AtomicUsize::new(0));
        let buffered_thread = Arc::clone(&buffered);
        let client = std::thread::spawn(move || {
            run_loop(1, ws, cmd_rx, &event_tx, &buffered_thread);
        });

        cmd_tx
            .send(WsCommand::Text("olá".into()))
            .expect("envia texto");
        cmd_tx
            .send(WsCommand::Binary(vec![1, 2, 3]))
            .expect("envia binário");
        let mut textos = Vec::new();
        let mut binarios = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while (textos.is_empty() || binarios.is_empty()) && Instant::now() < deadline {
            match event_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(WsEvent::Message {
                    data: WsData::Text(t),
                    ..
                }) => textos.push(t),
                Ok(WsEvent::Message {
                    data: WsData::Binary(b),
                    ..
                }) => binarios.push(b),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        assert_eq!(textos, vec!["eco:olá".to_string()]);
        assert_eq!(binarios, vec![vec![1u8, 2, 3]]);

        cmd_tx
            .send(WsCommand::Close {
                code: 1000,
                reason: "tchau".into(),
            })
            .expect("fecha");
        let mut fechou = None;
        while Instant::now() < deadline {
            match event_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(WsEvent::Close {
                    code, was_clean, ..
                }) => {
                    fechou = Some((code, was_clean));
                    break;
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        assert_eq!(fechou, Some((1000, true)));
        client.join().expect("thread cliente");
        assert!(server.join().expect("thread servidor"), "pong respondeu");
    }

    /// Mensagem entrante acima do teto derruba o socket com erro.
    #[test]
    fn mensagem_entrante_acima_do_teto_fecha() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut ws = tungstenite::accept(stream).expect("accept ws");
            let _ = ws.send(Message::Text("x".repeat(4096).into()));
            std::thread::sleep(Duration::from_millis(300));
        });
        let stream = TcpStream::connect(addr).expect("connect");
        stream.set_read_timeout(Some(READ_POLL)).expect("poll");
        let config = WebSocketConfig::default()
            .max_message_size(Some(1024))
            .max_frame_size(Some(1024));
        let (ws, _resp) = tungstenite::client::client_with_config(
            format!("ws://{addr}/ws"),
            stream,
            Some(config),
        )
        .expect("handshake");
        let (_cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel::<WsCommand>(1);
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(MAX_EVENT_QUEUE);
        let buffered = AtomicUsize::new(0);
        let client = std::thread::spawn(move || {
            run_loop(7, ws, cmd_rx, &event_tx, &buffered);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut viu_erro = false;
        let mut viu_close_1006 = false;
        while Instant::now() < deadline && !viu_close_1006 {
            match event_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(WsEvent::Error { .. }) => viu_erro = true,
                Ok(WsEvent::Close { code: 1006, .. }) => viu_close_1006 = true,
                Ok(_) => {}
                Err(_) => {}
            }
        }
        assert!(viu_erro && viu_close_1006);
        client.join().expect("cliente");
        server.join().expect("servidor");
    }
    /// Handshake em loopback (TCP puro só no teste): o Cookie do jar
    /// vai no upgrade (SameSite aplicado contra a origem) e o
    /// Set-Cookie da resposta volta para o jar, sem passar pelo JS.
    #[test]
    fn handshake_loopback_manda_e_guarda_cookie() {
        use crate::fetch::cookies::{shared_cookie_jar, CookieRequestContext};
        let jar = shared_cookie_jar();
        {
            let mut guard = lock_jar(&jar);
            let ctx =
                CookieRequestContext::subresource("api.exemplo.com", "/", Some("app.exemplo.com"));
            assert!(guard.store_set_cookie(&ctx, "sess=abc; Path=/; Secure; HttpOnly", now_unix()));
            assert!(guard.store_set_cookie(
                &ctx,
                "cross=1; Path=/; Secure; SameSite=None",
                now_unix()
            ));
        }
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut cookie_visto: Option<String> = None;
            let mut ws = tungstenite::accept_hdr(
                stream,
                |req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    cookie_visto = req
                        .headers()
                        .get("cookie")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    resp.headers_mut().insert(
                        "set-cookie",
                        tungstenite::http::HeaderValue::from_static(
                            "rotacionado=xyz; Path=/; Secure; HttpOnly",
                        ),
                    );
                    Ok(resp)
                },
            )
            .expect("accept hdr");
            // Espera o close do cliente.
            loop {
                match ws.read() {
                    Ok(Message::Close(_)) => {
                        let _ = ws.flush();
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            cookie_visto
        });

        let stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(READ_POLL))
            .expect("poll leitura");
        stream
            .set_write_timeout(Some(WRITE_POLL))
            .expect("poll escrita");
        let parsed = ParsedSecureUrl {
            host: "api.exemplo.com".into(),
            port: 443,
            path_and_query: "/ws".into(),
            host_header: "api.exemplo.com".into(),
        };
        let (cmd_tx, cmd_rx) = std::sync::mpsc::sync_channel(MAX_SEND_QUEUE);
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(MAX_EVENT_QUEUE);
        let opened = Arc::new(AtomicBool::new(false));
        let buffered = Arc::new(AtomicUsize::new(0));
        let jar_thread = Arc::clone(&jar);
        let opened_thread = Arc::clone(&opened);
        let buffered_thread = Arc::clone(&buffered);
        let client = std::thread::spawn(move || {
            run_connected_socket(
                3,
                stream,
                &parsed,
                &[],
                Some("https://app.exemplo.com"),
                Some(&jar_thread),
                cmd_rx,
                &event_tx,
                &opened_thread,
                &buffered_thread,
            );
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut abriu = false;
        while Instant::now() < deadline && !abriu {
            match event_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(WsEvent::Open { .. }) => abriu = true,
                Ok(_) => {}
                Err(_) => {}
            }
        }
        assert!(abriu, "socket deveria abrir");
        cmd_tx
            .send(WsCommand::Close {
                code: 1000,
                reason: String::new(),
            })
            .expect("fecha");
        client.join().expect("thread cliente");
        let cookie_visto = server.join().expect("thread servidor");
        // Same-site (app -> api, mesmo domínio registrável): Lax vai.
        assert_eq!(cookie_visto.as_deref(), Some("sess=abc; cross=1"));
        // Set-Cookie do upgrade guardado no jar.
        let ctx =
            CookieRequestContext::subresource("api.exemplo.com", "/", Some("app.exemplo.com"));
        let header = lock_jar(&jar)
            .cookie_header(&ctx, now_unix())
            .expect("header depois");
        assert!(header.contains("rotacionado=xyz"), "header: {header}");
    }
}

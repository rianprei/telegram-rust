//! Download da página do mini app e dos recursos do mesmo host.
//!
//! Salvaguardas (método bridge-anything aplicado à rede):
//! - só `https://` (mini app do Telegram é sempre HTTPS);
//! - teto de tamanho por recurso, total de recursos e orçamento
//!   total de bytes baixados por sessão (Unity/Godot baixam dezenas
//!   de MB: `.wasm`/`.data`/`.pck` cabem nos tetos atuais);
//! - recursos (CSS/JS/img) só do **mesmo host** da página — o motor
//!   não vira um navegador genérico nem um SSRF;
//! - a URL pode carregar `tgWebAppData` (initData) no fragmento:
//!   ela nunca é logada nem incluída em mensagens de erro.
//!
//! Streaming/spool: o corpo é lido em chunks de 64 KiB com teto
//! aplicado sobre os bytes **descomprimidos** (gzip bomb morre no
//! teto, sem alocar o corpo inteiro antes), deadline por requisição
//! e timeout de stall por leitura. Corpos grandes podem ir para
//! spool em disco ([`MiniAppFetcher::fetch_resource_spooled`] /
//! [`MiniAppFetcher::page_request_spooled`], arquivo temporário
//! `0600` apagado no `Drop`, orçamento de disco por sessão) ou ser
//! entregues chunk a chunk ([`MiniAppFetcher::page_request_streaming`])
//! p/ o motor alimentar `ReadableStream`/`compileStreaming` sem
//! materializar dezenas de MB em RAM de uma vez. Hook do motor:
//! trocar o caminho `arrayBuffer()` por streaming exige engine.rs
//! (outra frente); aqui a API já entrega os chunks validados
//! (CORS conferido nos headers **antes** do primeiro chunk).
//!
//! Cookies: o fetcher guarda um [`cookies::CookieJar`] **da origem
//! deste mini app** (compartilhável com WS/SSE via
//! [`MiniAppFetcher::cookie_jar`], nunca com outro mini app).
//! `Set-Cookie` é guardado no jar e **removido** dos headers que a
//! página enxerga; o header `Cookie:` só vai no socket, conforme o
//! [`CredentialsMode`] da requisição. JS não lê cookie `HttpOnly`
//! por caminho nenhum (ver `cookies.rs`).

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// HOOK de integração: quando o `lib.rs` declarar `pub mod cookies;`,
// apagar este `#[path]` e trocar `crate::fetch::cookies` por
// `crate::cookies` em websocket.rs/sse.rs. Até lá o módulo vive aqui
// para o jar ter uma identidade só entre fetch/WS/SSE.
#[path = "cookies.rs"]
pub mod cookies;

pub use cookies::{CookieJar, CredentialsMode, SharedCookieJar};

use cookies::{lock_jar, now_unix, path_of, CookieRequestContext};

/// Teto da página HTML (com inline scripts de loader).
pub const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
/// Teto de cada recurso same-host. Unity WebGL: `.wasm` 10–50 MiB,
/// `.data` pode passar de 100 MiB; Godot: `.pck` dezenas de MiB.
pub const MAX_RESOURCE_BYTES: usize = 128 * 1024 * 1024;
/// Teto de recursos baixados por mini app (asset bundles inclusos).
pub const MAX_RESOURCES: usize = 256;
/// Teto do corpo de uma requisição fetch/XHR da página (save/upload).
pub const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Teto da resposta de fetch/XHR da página (mesma ordem do recurso).
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024 * 1024;
/// Teto de requisições fetch/XHR por sessão do mini app.
pub const MAX_PAGE_REQUESTS: usize = 2000;
/// Orçamento total de bytes baixados por sessão do fetcher
/// (página + recursos + fetch/XHR, pós-descompressão). É o teto
/// que impede a página de baixar sem parar mesmo dentro dos
/// tetos por item.
pub const MAX_TOTAL_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
/// Orçamento do cache de recursos em RAM (soma dos itens).
pub const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
/// Item maior que isto não entra no cache em RAM (use spool).
pub const MAX_CACHE_ITEM_BYTES: usize = 64 * 1024 * 1024;
/// Acima disto o spool sai da RAM e vai p/ arquivo temporário.
pub const SPOOL_THRESHOLD_BYTES: usize = 8 * 1024 * 1024;
/// Orçamento de disco dos spools vivos de uma sessão.
pub const MAX_SPOOL_BYTES: usize = 512 * 1024 * 1024;
/// Deadline de leitura do corpo de uma requisição (download lento
/// de dezenas de MB cabe; stall morre no timeout por leitura).
pub const MAX_DOWNLOAD_DURATION: Duration = Duration::from_secs(600);
/// Chunk de leitura do corpo (streaming/spool/callback).
pub const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
/// Paralelismo máximo de [`MiniAppFetcher::fetch_resources_parallel`].
pub const MAX_PARALLEL_DOWNLOADS: usize = 8;

/// Requisição fetch/XHR da página (já validada na borda do motor).
///
/// O modo de credenciais não é campo aqui (o motor constrói esta
/// struct em três lugares): quem executa chama
/// [`MiniAppFetcher::page_request_with_credentials`] com o modo que o
/// JS pediu (`fetch(..., {credentials})` / `xhr.withCredentials`).
/// [`MiniAppFetcher::page_request`] usa `SameOrigin`, que é o default
/// da web — hook do motor documentado no relatório da frente.
#[derive(Debug, Clone)]
pub struct PageRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// Resposta entregue à página. Headers filtrados (sem set-cookie).
#[derive(Debug, Clone)]
pub struct PageResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// URL final (sem fragmento).
    pub url: String,
}

/// Corpo baixado com spool: RAM (pequeno ou vindo do cache
/// compartilhado) ou arquivo temporário (grande). O arquivo é
/// apagado no `Drop` e o orçamento de disco da sessão é devolvido.
pub struct SpooledBody {
    inner: Option<SpooledInner>,
}

enum SpooledInner {
    /// Corpo em RAM (abaixo do limiar de spool).
    Memory(Vec<u8>),
    /// Corpo compartilhado do cache (sem cópia).
    Shared(Arc<[u8]>),
    /// Corpo em arquivo temporário `0600` (apagado no `Drop`).
    File {
        path: PathBuf,
        len: u64,
        /// Contador de bytes de spool vivos da sessão.
        budget: Arc<AtomicUsize>,
    },
}

impl SpooledBody {
    fn memory(bytes: Vec<u8>) -> Self {
        Self {
            inner: Some(SpooledInner::Memory(bytes)),
        }
    }

    fn shared(bytes: Arc<[u8]>) -> Self {
        Self {
            inner: Some(SpooledInner::Shared(bytes)),
        }
    }

    fn file(path: PathBuf, len: u64, budget: Arc<AtomicUsize>) -> Self {
        Self {
            inner: Some(SpooledInner::File { path, len, budget }),
        }
    }

    /// Extrai o corpo se estiver em RAM (p/ entrar no cache).
    fn take_memory(&mut self) -> Option<Vec<u8>> {
        match self.inner.take() {
            Some(SpooledInner::Memory(bytes)) => Some(bytes),
            other => {
                self.inner = other;
                None
            }
        }
    }

    pub fn len(&self) -> u64 {
        match &self.inner {
            Some(SpooledInner::Memory(bytes)) => bytes.len() as u64,
            Some(SpooledInner::Shared(bytes)) => bytes.len() as u64,
            Some(SpooledInner::File { len, .. }) => *len,
            None => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// O corpo está em disco (não ocupou RAM proporcional ao tamanho).
    pub fn is_spooled(&self) -> bool {
        matches!(self.inner, Some(SpooledInner::File { .. }))
    }

    /// Leitor sequencial do corpo (arquivo ou RAM), p/ alimentar
    /// compilação/validação em streaming sem cópia integral.
    pub fn reader(&self) -> std::io::Result<Box<dyn Read + Send>> {
        match &self.inner {
            Some(SpooledInner::Memory(bytes)) => Ok(Box::new(std::io::Cursor::new(bytes.clone()))),
            Some(SpooledInner::Shared(bytes)) => Ok(Box::new(std::io::Cursor::new(bytes.to_vec()))),
            Some(SpooledInner::File { path, .. }) => Ok(Box::new(std::fs::File::open(path)?)),
            None => Ok(Box::new(std::io::Cursor::new(Vec::new()))),
        }
    }

    /// Materializa em RAM recusando acima de `max` (o chamador
    /// decide se o tamanho cabe; spool grande não vira `Vec` à toa).
    pub fn into_vec_capped(mut self, max: usize) -> Result<Vec<u8>, FetchError> {
        if self.len() > max as u64 {
            return Err(FetchError::GrandeDemais { limite: max });
        }
        match self.inner.take() {
            Some(SpooledInner::Memory(bytes)) => Ok(bytes),
            Some(SpooledInner::Shared(bytes)) => Ok(bytes.to_vec()),
            Some(SpooledInner::File { path, len, budget }) => {
                let mut out = Vec::with_capacity(len as usize);
                let result = std::fs::File::open(&path)
                    .and_then(|mut file| file.read_to_end(&mut out))
                    .map_err(|e| FetchError::Rede(format!("spool ilegível: {e}")));
                budget.fetch_sub(len as usize, Ordering::Relaxed);
                let _ = std::fs::remove_file(&path);
                result.map(|_| out)
            }
            None => Ok(Vec::new()),
        }
    }
}

impl Drop for SpooledBody {
    fn drop(&mut self) {
        if let Some(SpooledInner::File { path, len, budget }) = self.inner.take() {
            budget.fetch_sub(len as usize, Ordering::Relaxed);
            let _ = std::fs::remove_file(path);
        }
    }
}

impl std::fmt::Debug for SpooledBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SpooledBody(len={}, spooled={})",
            self.len(),
            self.is_spooled()
        )
    }
}

/// Resposta fetch/XHR com corpo em spool (headers sem set-cookie).
#[derive(Debug)]
pub struct SpooledPageResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: SpooledBody,
    /// URL final (sem fragmento).
    pub url: String,
}

/// Metadados de uma resposta entregue em streaming (o corpo foi
/// para o callback chunk a chunk; `bytes` é o total entregue).
#[derive(Debug, Clone)]
pub struct StreamedPageResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub url: String,
    pub bytes: u64,
}

const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "cookie2",
    "set-cookie",
    "content-length",
    "connection",
    "origin",
    "referer",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "via",
];

/// Valida método/headers/corpo de uma requisição da página.
/// Headers proibidos são removidos (como o navegador faz), não erro.
pub fn validate_page_request(req: &PageRequest) -> Result<PageRequest, FetchError> {
    let method = req.method.to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
    ) {
        return Err(FetchError::Recusado(format!(
            "método não permitido: {method}"
        )));
    }
    if req
        .body
        .as_ref()
        .is_some_and(|b| b.len() > MAX_REQUEST_BODY_BYTES)
    {
        return Err(FetchError::GrandeDemais {
            limite: MAX_REQUEST_BODY_BYTES,
        });
    }
    if matches!(method.as_str(), "GET" | "HEAD") && req.body.is_some() {
        return Err(FetchError::Recusado("GET/HEAD sem corpo".into()));
    }
    let mut headers = Vec::new();
    for (name, value) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if lower.is_empty()
            || lower.len() > 128
            || !lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(FetchError::Recusado("nome de header inválido".into()));
        }
        if value.len() > 8192 || value.chars().any(|c| c.is_control()) {
            return Err(FetchError::Recusado("valor de header inválido".into()));
        }
        if FORBIDDEN_HEADERS.contains(&lower.as_str())
            || lower.starts_with("sec-")
            || lower.starts_with("proxy-")
        {
            continue;
        }
        headers.push((lower, value.clone()));
    }
    if headers.len() > 64 {
        return Err(FetchError::Recusado("headers demais".into()));
    }
    Ok(PageRequest {
        method,
        url: req.url.clone(),
        headers,
        body: req.body.clone(),
    })
}

fn is_simple_request(req: &PageRequest) -> bool {
    if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") {
        return false;
    }
    req.headers.iter().all(|(name, value)| match name.as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let v = value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            matches!(
                v.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    })
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
fn cors_allows(headers: &[(String, String)], origin: &str) -> bool {
    cors_allows_mode(headers, origin, false)
}

/// CORS de verdade: requisição credenciada (cross-origin +
/// `credentials: "include"`) exige `Access-Control-Allow-Origin`
/// exata (nunca `*`) **e** `Access-Control-Allow-Credentials: true`.
fn cors_allows_mode(headers: &[(String, String)], origin: &str, credentialed: bool) -> bool {
    let acao = header_value(headers, "access-control-allow-origin").map(str::trim);
    if credentialed {
        let acac = header_value(headers, "access-control-allow-credentials")
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        return acao == Some(origin) && acac;
    }
    match acao {
        Some("*") => true,
        Some(v) => v == origin,
        None => false,
    }
}

#[derive(Debug)]
pub enum FetchError {
    /// URL fora do contrato (não-HTTPS, host ausente, outro host).
    Recusado(String),
    /// Falha de rede/HTTP (sem URL na mensagem: pode ter initData).
    Rede(String),
    /// Recurso acima do teto.
    GrandeDemais { limite: usize },
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Recusado(m) => write!(f, "fetch recusado: {m}"),
            FetchError::Rede(m) => write!(f, "falha de rede no mini app: {m}"),
            FetchError::GrandeDemais { limite } => {
                write!(f, "recurso do mini app acima de {limite} bytes")
            }
        }
    }
}

impl std::error::Error for FetchError {}

/// Partes de uma URL absoluta já validada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub host: String,
    /// Caminho + query, sem fragmento (o fragmento pode ter initData
    /// e nunca vai pra rede).
    pub path_and_query: String,
    /// Diretório base para resolver relativos (`/a/b/`).
    pub base_dir: String,
}

/// Valida e quebra uma URL de mini app. Só HTTPS com host.
pub fn parse_https_url(url: &str) -> Result<ParsedUrl, FetchError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| FetchError::Recusado("mini app só abre via https://".into()))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(FetchError::Recusado(
            "host ausente ou com credenciais".into(),
        ));
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return Err(FetchError::Recusado("host inválido".into()));
    }
    let path_and_query = path.split('#').next().unwrap_or("/").to_string();
    let base_dir = match path_and_query.rfind('/') {
        Some(i) => path_and_query[..=i].to_string(),
        None => "/".to_string(),
    };
    Ok(ParsedUrl {
        host,
        path_and_query,
        base_dir,
    })
}

/// Resolve um `href`/`src` da página contra a base, recusando outro
/// host e esquemas que não sejam https/relativo.
pub fn resolve_same_host(page: &ParsedUrl, href: &str) -> Result<String, FetchError> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return Err(FetchError::Recusado("referência vazia ou âncora".into()));
    }
    if let Some(rest) = href.strip_prefix("//") {
        // Protocol-relative: só se for o mesmo host.
        let parsed = parse_https_url(&format!("https://{rest}"))?;
        if parsed.host != page.host {
            return Err(FetchError::Recusado(
                "recurso de outro host não é baixado".into(),
            ));
        }
        return Ok(format!("https://{}{}", page.host, parsed.path_and_query));
    }
    if href.contains("://") || href.starts_with("data:") || href.starts_with("javascript:") {
        let parsed = parse_https_url(href)?;
        if parsed.host != page.host {
            return Err(FetchError::Recusado(
                "recurso de outro host não é baixado".into(),
            ));
        }
        return Ok(format!("https://{}{}", page.host, parsed.path_and_query));
    }
    // Relativo: normaliza "." e ".." sem sair da raiz.
    let joined = if let Some(abs) = href.strip_prefix('/') {
        format!("/{abs}")
    } else {
        format!("{}{href}", page.base_dir)
    };
    let (path, query) = match joined.split_once('?') {
        Some((p, q)) => (
            p.to_string(),
            Some(q.split('#').next().unwrap_or("").to_string()),
        ),
        None => (joined.split('#').next().unwrap_or("").to_string(), None),
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let mut out = format!("https://{}/{}", page.host, parts.join("/"));
    if let Some(q) = query {
        if !q.is_empty() {
            out.push('?');
            out.push_str(&q);
        }
    }
    Ok(out)
}

/// Validação de headers antes da leitura do corpo (CORS).
type HeaderValidator<'a> = Option<&'a dyn Fn(&[(String, String)]) -> Result<(), FetchError>>;
/// Resultado do núcleo fetch/XHR com sink.
type SinkResponse = (u16, String, Vec<(String, String)>, String, BodyOut);
/// Item baixado no lote paralelo: URL, índices, corpo.
type ParallelItem = (String, Vec<usize>, Option<Arc<[u8]>>);

/// Destino do corpo durante a leitura em chunks.
enum Sink<'a> {
    /// Acumula em RAM (caminho clássico `Vec<u8>`).
    Vec(Vec<u8>),
    /// RAM até o limiar, depois arquivo temporário.
    Spool(SpoolWriter),
    /// Entrega cada chunk ao chamador (streaming p/ o motor).
    Callback(&'a mut dyn FnMut(&[u8]) -> Result<(), FetchError>),
    /// Drena e descarta (corpo de redirect/preflight).
    Discard,
}

impl Sink<'_> {
    fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), FetchError> {
        match self {
            Sink::Vec(buf) => {
                buf.extend_from_slice(chunk);
                Ok(())
            }
            Sink::Spool(writer) => writer.write_chunk(chunk),
            Sink::Callback(callback) => callback(chunk),
            Sink::Discard => Ok(()),
        }
    }

    fn finish(self, streamed_bytes: u64) -> Result<BodyOut, FetchError> {
        match self {
            Sink::Vec(buf) => Ok(BodyOut::Vec(buf)),
            Sink::Spool(writer) => Ok(BodyOut::Spooled(writer.finish()?)),
            Sink::Callback(_) => Ok(BodyOut::Streamed(streamed_bytes)),
            Sink::Discard => Ok(BodyOut::Discarded),
        }
    }
}

/// Corpo já lido, conforme o sink usado.
enum BodyOut {
    Vec(Vec<u8>),
    Spooled(SpooledBody),
    Streamed(u64),
    Discarded,
}

impl BodyOut {
    fn into_vec(self) -> Vec<u8> {
        match self {
            BodyOut::Vec(buf) => buf,
            // Sink Vec é o único usado nos caminhos que pedem Vec;
            // os demais nunca chegam aqui (redirect é Discarded e
            // o chamador segue o salto antes de pedir o corpo).
            _ => Vec::new(),
        }
    }
}

/// Escritor de spool: RAM até [`SPOOL_THRESHOLD_BYTES`], depois
/// arquivo temporário `0600` com orçamento de sessão.
struct SpoolWriter {
    budget: Arc<AtomicUsize>,
    state: SpoolState,
    len: u64,
}

enum SpoolState {
    Memory(Vec<u8>),
    File {
        path: PathBuf,
        file: std::io::BufWriter<std::fs::File>,
    },
}

static SPOOL_COUNTER: AtomicU64 = AtomicU64::new(0);

impl SpoolWriter {
    fn new(budget: Arc<AtomicUsize>) -> Self {
        Self {
            budget,
            state: SpoolState::Memory(Vec::new()),
            len: 0,
        }
    }

    fn reserve_budget(&self, extra: usize) -> Result<(), FetchError> {
        let used = self.budget.fetch_add(extra, Ordering::Relaxed);
        if used.saturating_add(extra) > MAX_SPOOL_BYTES {
            self.budget.fetch_sub(extra, Ordering::Relaxed);
            return Err(FetchError::GrandeDemais {
                limite: MAX_SPOOL_BYTES,
            });
        }
        Ok(())
    }

    fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), FetchError> {
        self.len = self.len.saturating_add(chunk.len() as u64);
        let overflow = match &self.state {
            SpoolState::Memory(buf) => {
                buf.len().saturating_add(chunk.len()) > SPOOL_THRESHOLD_BYTES
            }
            SpoolState::File { .. } => false,
        };
        if overflow {
            // Transborda p/ disco: reserva o orçamento de tudo que
            // já veio + este chunk antes de criar o arquivo.
            let buffered = match std::mem::replace(&mut self.state, SpoolState::Memory(Vec::new()))
            {
                SpoolState::Memory(buf) => buf,
                SpoolState::File { .. } => Vec::new(),
            };
            self.reserve_budget(buffered.len().saturating_add(chunk.len()))?;
            let path = spool_temp_path();
            let file =
                create_spool_file(&path).map_err(|e| FetchError::Rede(format!("spool: {e}")))?;
            let mut writer = std::io::BufWriter::with_capacity(DOWNLOAD_CHUNK_BYTES, file);
            writer
                .write_all(&buffered)
                .and_then(|()| writer.write_all(chunk))
                .map_err(|e| FetchError::Rede(format!("spool: {e}")))?;
            self.state = SpoolState::File { path, file: writer };
            return Ok(());
        }
        match &mut self.state {
            SpoolState::Memory(buf) => {
                buf.extend_from_slice(chunk);
                Ok(())
            }
            SpoolState::File { file, .. } => {
                // Orçamento reservado antes do borrow do arquivo:
                // o contador é atômico e não depende do estado.
                self.budget.fetch_add(chunk.len(), Ordering::Relaxed);
                if self.budget.load(Ordering::Relaxed) > MAX_SPOOL_BYTES {
                    self.budget.fetch_sub(chunk.len(), Ordering::Relaxed);
                    return Err(FetchError::GrandeDemais {
                        limite: MAX_SPOOL_BYTES,
                    });
                }
                file.write_all(chunk)
                    .map_err(|e| FetchError::Rede(format!("spool: {e}")))
            }
        }
    }

    fn finish(mut self) -> Result<SpooledBody, FetchError> {
        // Neutraliza o Drop (arquivo/orçamento passam p/ o corpo).
        let state = std::mem::replace(&mut self.state, SpoolState::Memory(Vec::new()));
        let len = std::mem::take(&mut self.len);
        match state {
            SpoolState::Memory(buf) => Ok(SpooledBody::memory(buf)),
            SpoolState::File { path, mut file } => {
                file.flush()
                    .map_err(|e| FetchError::Rede(format!("spool: {e}")))?;
                drop(file);
                Ok(SpooledBody::file(path, len, Arc::clone(&self.budget)))
            }
        }
    }
}

impl Drop for SpoolWriter {
    fn drop(&mut self) {
        // Download abortado no meio: não deixa arquivo nem orçamento.
        if let SpoolState::File { path, .. } = &self.state {
            self.budget.fetch_sub(self.len as usize, Ordering::Relaxed);
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Diretório do spool: disco de verdade, não `temp_dir` (que em
/// Linux costuma ser tmpfs = RAM, derrotando o spool e estourando
/// com dezenas de MB). Override: `TELEGRAM_MINIAPP_SPOOL_DIR`.
fn spool_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TELEGRAM_MINIAPP_SPOOL_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME") {
        if !cache.is_empty() {
            return PathBuf::from(cache).join("telegram-rust/miniapp-spool");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".cache/telegram-rust/miniapp-spool");
        }
    }
    std::env::temp_dir()
}

fn spool_temp_path() -> PathBuf {
    let seq = SPOOL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = spool_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    dir.join(format!(
        "telegram-miniapp-spool-{}-{seq}.tmp",
        std::process::id()
    ))
}

fn create_spool_file(path: &PathBuf) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Lê o corpo em chunks aplicando, sobre os bytes descomprimidos:
/// teto por item, orçamento total da sessão e deadline. Aborta
/// assim que qualquer teto estoura (sem ler o resto).
#[allow(clippy::too_many_arguments)]
fn read_body_capped(
    reader: &mut dyn Read,
    limit: usize,
    content_length_hint: Option<u64>,
    sink: &mut Sink<'_>,
    total_downloaded: &AtomicU64,
) -> Result<u64, FetchError> {
    // Guarda comum: teto do item, orçamento da sessão, deadline.
    struct Guard<'a> {
        limit: usize,
        total: u64,
        deadline: Instant,
        since_check: u64,
        downloaded: &'a AtomicU64,
    }
    impl Guard<'_> {
        fn account(&mut self, read: usize) -> Result<(), FetchError> {
            self.total = self.total.saturating_add(read as u64);
            if self.total > self.limit as u64 {
                return Err(FetchError::GrandeDemais { limite: self.limit });
            }
            let session = self.downloaded.fetch_add(read as u64, Ordering::Relaxed);
            if session.saturating_add(read as u64) > MAX_TOTAL_DOWNLOAD_BYTES {
                return Err(FetchError::GrandeDemais {
                    limite: MAX_TOTAL_DOWNLOAD_BYTES as usize,
                });
            }
            self.since_check = self.since_check.saturating_add(read as u64);
            if self.since_check >= 8 * 1024 * 1024 {
                self.since_check = 0;
                if Instant::now() > self.deadline {
                    return Err(FetchError::Rede(
                        "download excedeu o deadline de leitura".into(),
                    ));
                }
            }
            Ok(())
        }
    }
    let mut guard = Guard {
        limit,
        total: 0,
        deadline: Instant::now() + MAX_DOWNLOAD_DURATION,
        since_check: 0,
        downloaded: total_downloaded,
    };
    if let Sink::Vec(buf) = sink {
        // Reserva pelo declarado (limitado ao teto): evita o pico
        // de 2x do crescimento por duplicação em dezenas de MB, e
        // lê direto na capacidade (sem cópia chunk->Vec).
        let hint = content_length_hint
            .map(|n| (n as usize).min(limit))
            .unwrap_or(0);
        if hint > buf.capacity() {
            buf.reserve(hint - buf.len());
        }
        loop {
            let start = buf.len();
            if buf.capacity() - start < DOWNLOAD_CHUNK_BYTES {
                buf.reserve(DOWNLOAD_CHUNK_BYTES);
            }
            buf.resize(start + DOWNLOAD_CHUNK_BYTES, 0);
            let read = match reader.read(&mut buf[start..]) {
                Ok(read) => read,
                Err(e) => {
                    buf.truncate(start);
                    return Err(FetchError::Rede(redact(&e.to_string())));
                }
            };
            buf.truncate(start + read);
            if read == 0 {
                break;
            }
            if let Err(error) = guard.account(read) {
                buf.truncate(start);
                return Err(error);
            }
        }
        return Ok(guard.total);
    }
    let mut chunk = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|e| FetchError::Rede(redact(&e.to_string())))?;
        if read == 0 {
            break;
        }
        guard.account(read)?;
        sink.write_chunk(&chunk[..read])?;
    }
    Ok(guard.total)
}

/// Resposta crua interna: headers sem `Set-Cookie` (vão só p/ o
/// jar) e o corpo conforme o sink.
struct RawResponse {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: BodyOut,
    set_cookies: Vec<String>,
}

fn cookie_header_for(
    jar: &SharedCookieJar,
    page_host: &str,
    url: &str,
    mode: CredentialsMode,
) -> Option<String> {
    let target = parse_https_url(url).ok()?;
    if !mode.allows(target.host == page_host) {
        return None;
    }
    let ctx = CookieRequestContext::subresource(
        &target.host,
        path_of(&target.path_and_query),
        Some(page_host),
    );
    lock_jar(jar).cookie_header(&ctx, now_unix())
}

fn store_response_cookies(
    jar: &SharedCookieJar,
    page_host: &str,
    url: &str,
    mode: CredentialsMode,
    set_cookies: &[String],
) {
    if set_cookies.is_empty() {
        return;
    }
    let Ok(target) = parse_https_url(url) else {
        return;
    };
    if !mode.allows(target.host == page_host) {
        return;
    }
    let ctx = CookieRequestContext::subresource(
        &target.host,
        path_of(&target.path_and_query),
        Some(page_host),
    );
    lock_jar(jar).store_set_cookies(&ctx, set_cookies, now_unix());
}

/// Cliente de fetch do mini app (página + recursos do mesmo host).
pub struct MiniAppFetcher {
    agent: ureq::Agent,
    page: ParsedUrl,
    baixados: usize,
    /// Cache de recursos compartilhado (hit não copia dezenas de MB).
    cache: HashMap<String, Arc<[u8]>>,
    /// Ordem de inserção p/ evicção FIFO sob orçamento.
    cache_order: VecDeque<String>,
    cache_bytes: usize,
    page_requests: usize,
    /// Bytes baixados na sessão (orçamento total, atômico p/ o
    /// download paralelo contar junto).
    downloaded_bytes: Arc<AtomicU64>,
    /// Bytes de spool vivos na sessão (orçamento de disco).
    spool_bytes: Arc<AtomicUsize>,
    /// Jar da origem deste mini app (sessão em memória).
    jar: SharedCookieJar,
}

impl MiniAppFetcher {
    pub fn new(page_url: &str) -> Result<Self, FetchError> {
        Self::with_cookie_jar(page_url, cookies::shared_cookie_jar())
    }

    /// Fetcher com jar já existente: o host mantém o jar vivo entre
    /// janelas **da mesma origem** (sessão sobrevive a fechar/abrir)
    /// e o compartilha com os hubs WS/SSE da página. Nunca reusar o
    /// jar de outra origem/bot.
    pub fn with_cookie_jar(page_url: &str, jar: SharedCookieJar) -> Result<Self, FetchError> {
        // Provider TLS Rust puro como padrão do processo (uma vez).
        let _ = rustls_rustcrypto::provider().install_default();
        let page = parse_https_url(page_url)?;
        // Redirect é manual: cada salto é revalidado (same-host/CORS),
        // senão um 302 pra outro host furava a regra. Status HTTP não é
        // erro (fetch resolve com 404; quem decide é a página).
        // Sem timeout global: dezenas de MB em link lento levam
        // minutos. Cada fase tem teto e a leitura tem stall +
        // deadline próprios (ver read_body_capped).
        let config = ureq::Agent::config_builder()
            .timeout_resolve(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_send_request(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        Ok(Self {
            agent: config.into(),
            page,
            baixados: 0,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cache_bytes: 0,
            page_requests: 0,
            downloaded_bytes: Arc::new(AtomicU64::new(0)),
            spool_bytes: Arc::new(AtomicUsize::new(0)),
            jar,
        })
    }

    /// Jar desta origem, para ligar nos hubs WS/SSE
    /// (`WsHub::set_cookie_jar` / `SseHub::set_cookie_jar`).
    pub fn cookie_jar(&self) -> SharedCookieJar {
        std::sync::Arc::clone(&self.jar)
    }

    /// `document.cookie` da página (só sem `HttpOnly`) e o setter
    /// correspondente — hook do motor para o shim JS. Cookie
    /// `HttpOnly` não aparece nem pode ser criado por aqui.
    pub fn document_cookie(&self) -> String {
        let ctx = CookieRequestContext::subresource(
            &self.page.host,
            path_of(&self.page.path_and_query),
            Some(&self.page.host),
        );
        lock_jar(&self.jar).document_cookie(&ctx, now_unix())
    }

    pub fn set_document_cookie(&self, header: &str) -> bool {
        let ctx = CookieRequestContext::subresource(
            &self.page.host,
            path_of(&self.page.path_and_query),
            Some(&self.page.host),
        );
        lock_jar(&self.jar).set_document_cookie(&ctx, header, now_unix())
    }

    /// Header `Cookie:` para `url` conforme o modo (uso interno da
    /// rede; nunca entregar ao JS/log).
    fn cookie_header_for(&self, url: &str, mode: CredentialsMode) -> Option<String> {
        cookie_header_for(&self.jar, &self.page.host, url, mode)
    }

    /// Guarda os `Set-Cookie` de uma resposta conforme o modo.
    fn store_response_cookies(&self, url: &str, mode: CredentialsMode, set_cookies: &[String]) {
        store_response_cookies(&self.jar, &self.page.host, url, mode, set_cookies);
    }

    /// Bytes já baixados nesta sessão (orçamento total).
    pub fn downloaded_bytes(&self) -> u64 {
        self.downloaded_bytes.load(Ordering::Relaxed)
    }

    pub fn page(&self) -> &ParsedUrl {
        &self.page
    }

    /// Baixa a página principal (HTML) como texto.
    pub fn fetch_page(&mut self) -> Result<String, FetchError> {
        let url = format!("https://{}{}", self.page.host, self.page.path_and_query);
        let bytes = self.get_capped(&url, MAX_PAGE_BYTES)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Baixa um recurso referenciado pela página (mesmo host).
    /// Devolve `None` para referência recusada (outro host, âncora…):
    /// a página degrada, não quebra.
    pub fn fetch_resource(&mut self, href: &str) -> Option<Vec<u8>> {
        self.fetch_resource_shared(href).map(|bytes| bytes.to_vec())
    }

    /// Como [`Self::fetch_resource`], mas o corpo é compartilhado
    /// com o cache (`Arc`): hit e miss não copiam dezenas de MB.
    /// Hook do motor: preferir esta no caminho de recursos grandes.
    pub fn fetch_resource_shared(&mut self, href: &str) -> Option<Arc<[u8]>> {
        let url = resolve_same_host(&self.page, href).ok()?;
        if let Some(hit) = self.cache.get(&url) {
            return Some(Arc::clone(hit));
        }
        if self.baixados >= MAX_RESOURCES {
            return None;
        }
        let bytes = self.get_capped(&url, MAX_RESOURCE_BYTES).ok()?;
        self.baixados += 1;
        let shared: Arc<[u8]> = Arc::from(bytes);
        self.cache_insert(url, Arc::clone(&shared));
        Some(shared)
    }

    /// Baixa um recurso same-host com spool em disco acima de
    /// [`SPOOL_THRESHOLD_BYTES`]: `.data`/`.pck` de dezenas de MB
    /// não ocupam RAM. Cache hit volta compartilhado, sem cópia.
    pub fn fetch_resource_spooled(&mut self, href: &str) -> Option<SpooledBody> {
        let url = resolve_same_host(&self.page, href).ok()?;
        if let Some(hit) = self.cache.get(&url) {
            return Some(SpooledBody::shared(Arc::clone(hit)));
        }
        if self.baixados >= MAX_RESOURCES {
            return None;
        }
        let mut sink = Sink::Spool(SpoolWriter::new(Arc::clone(&self.spool_bytes)));
        let body = self
            .get_capped_sink(&url, MAX_RESOURCE_BYTES, &mut sink)
            .ok()?;
        self.baixados += 1;
        match body {
            BodyOut::Spooled(mut spooled) => {
                if let Some(bytes) = spooled.take_memory() {
                    let shared: Arc<[u8]> = Arc::from(bytes);
                    self.cache_insert(url, Arc::clone(&shared));
                    Some(SpooledBody::shared(shared))
                } else {
                    Some(spooled)
                }
            }
            _ => None,
        }
    }

    /// Baixa vários recursos same-host em paralelo (loader Unity/
    /// Godot pede `.wasm` + `.data` + framework juntos; serial
    /// soma os tempos). Mesmas regras: same-host, tetos por item
    /// e orçamento total da sessão contando junto. Resultado na
    /// ordem dos `hrefs`; `None` p/ recusado/falha. Hook do
    /// motor: prefetch dos recursos do loader antes dos scripts.
    pub fn fetch_resources_parallel(
        &mut self,
        hrefs: &[&str],
        max_parallel: usize,
    ) -> Vec<Option<Arc<[u8]>>> {
        let mut results: Vec<Option<Arc<[u8]>>> = vec![None; hrefs.len()];
        // Resolve + cache + dedup antes de abrir thread.
        let mut pending: Vec<(String, Vec<usize>)> = Vec::new();
        for (index, href) in hrefs.iter().enumerate() {
            let Ok(url) = resolve_same_host(&self.page, href) else {
                continue;
            };
            if let Some(hit) = self.cache.get(&url) {
                results[index] = Some(Arc::clone(hit));
                continue;
            }
            match pending
                .iter_mut()
                .find(|(pending_url, _)| *pending_url == url)
            {
                Some((_, indices)) => indices.push(index),
                None => pending.push((url, vec![index])),
            }
        }
        let room = MAX_RESOURCES.saturating_sub(self.baixados);
        pending.truncate(room);
        if pending.is_empty() {
            return results;
        }
        let parallel = max_parallel.clamp(1, MAX_PARALLEL_DOWNLOADS);
        let downloaded = Arc::clone(&self.downloaded_bytes);
        let fetched: Vec<ParallelItem> = std::thread::scope(|scope| {
            let mut all = Vec::with_capacity(pending.len());
            // Lotes de `parallel`: no máximo esse tanto de
            // sockets abertos ao mesmo tempo.
            for chunk in pending.chunks(parallel) {
                let mut handles = Vec::with_capacity(chunk.len());
                for (url, indices) in chunk {
                    let agent = self.agent.clone();
                    let page = self.page.clone();
                    let jar = Arc::clone(&self.jar);
                    let downloaded = Arc::clone(&downloaded);
                    let url = url.clone();
                    let indices = indices.clone();
                    handles.push(scope.spawn(move || {
                        let bytes = download_same_host(
                            &agent,
                            &page,
                            &jar,
                            &url,
                            MAX_RESOURCE_BYTES,
                            &downloaded,
                        )
                        .ok()
                        .map(Arc::<[u8]>::from);
                        (url, indices, bytes)
                    }));
                }
                for handle in handles {
                    if let Ok(item) = handle.join() {
                        all.push(item);
                    }
                }
            }
            all
        });
        for (url, indices, bytes) in fetched {
            if let Some(bytes) = bytes {
                self.baixados += 1;
                self.cache_insert(url, Arc::clone(&bytes));
                for index in indices {
                    results[index] = Some(Arc::clone(&bytes));
                }
            }
        }
        results
    }

    fn cache_insert(&mut self, url: String, bytes: Arc<[u8]>) {
        if bytes.len() > MAX_CACHE_ITEM_BYTES {
            return;
        }
        if let Some(old) = self.cache.remove(&url) {
            self.cache_bytes = self.cache_bytes.saturating_sub(old.len());
            self.cache_order.retain(|key| key != &url);
        }
        while self.cache_bytes.saturating_add(bytes.len()) > MAX_CACHE_BYTES {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.cache.remove(&oldest) {
                self.cache_bytes = self.cache_bytes.saturating_sub(evicted.len());
            }
        }
        self.cache_bytes = self.cache_bytes.saturating_add(bytes.len());
        self.cache_order.push_back(url.clone());
        self.cache.insert(url, bytes);
    }

    /// Origem da página (`https://host`), para CORS/matchMedia.
    pub fn origin(&self) -> String {
        format!("https://{}", self.page.host)
    }

    /// Executa fetch/XHR da página com o modo default da web
    /// (`credentials: "same-origin"`).
    pub fn page_request(&mut self, req: &PageRequest) -> Result<PageResponse, FetchError> {
        self.page_request_with_credentials(req, CredentialsMode::SameOrigin)
    }

    /// Executa fetch/XHR da página.
    ///
    /// Regras honestas: só HTTPS; mesmo host livre; outro host só com
    /// CORS de verdade (preflight quando não-simples, `ACAO` conferido
    /// na resposta, redirect revalidado salto a salto); cookies do jar
    /// conforme `mode` — `omit` nunca envia nem guarda, `same-origin`
    /// só no host da página, `include` também cross-origin (aí o CORS
    /// precisa ser credenciado: `ACAO` exata + `ACAC: true`, `*` não
    /// vale); `Set-Cookie` de cada salto é guardado no jar e nunca
    /// aparece nos headers entregues à página; redirect para outro
    /// host derruba `Authorization`; tetos de corpo/resposta/total.
    pub fn page_request_with_credentials(
        &mut self,
        req: &PageRequest,
        mode: CredentialsMode,
    ) -> Result<PageResponse, FetchError> {
        let mut sink = Sink::Vec(Vec::new());
        let (status, status_text, headers, url, body) =
            self.page_request_sink(req, mode, &mut sink)?;
        Ok(PageResponse {
            status,
            status_text,
            headers,
            body: body.into_vec(),
            url,
        })
    }

    /// Como [`Self::page_request_with_credentials`], mas o corpo
    /// grande vai p/ spool em disco em vez de RAM.
    pub fn page_request_spooled(
        &mut self,
        req: &PageRequest,
        mode: CredentialsMode,
    ) -> Result<SpooledPageResponse, FetchError> {
        let mut sink = Sink::Spool(SpoolWriter::new(Arc::clone(&self.spool_bytes)));
        let (status, status_text, headers, url, body) =
            self.page_request_sink(req, mode, &mut sink)?;
        match body {
            BodyOut::Spooled(body) => Ok(SpooledPageResponse {
                status,
                status_text,
                headers,
                body,
                url,
            }),
            _ => Err(FetchError::Rede("spool não produziu corpo".into())),
        }
    }

    /// Como [`Self::page_request_with_credentials`], entregando o
    /// corpo chunk a chunk ao callback (CORS conferido nos headers
    /// antes do primeiro chunk; redirect não entrega nada). Erro
    /// do callback aborta o download. Hook do motor p/
    /// `ReadableStream`/`instantiateStreaming` de verdade.
    pub fn page_request_streaming(
        &mut self,
        req: &PageRequest,
        mode: CredentialsMode,
        callback: &mut dyn FnMut(&[u8]) -> Result<(), FetchError>,
    ) -> Result<StreamedPageResponse, FetchError> {
        let mut sink = Sink::Callback(callback);
        let (status, status_text, headers, url, body) =
            self.page_request_sink(req, mode, &mut sink)?;
        let bytes = match body {
            BodyOut::Streamed(bytes) => bytes,
            _ => 0,
        };
        Ok(StreamedPageResponse {
            status,
            status_text,
            headers,
            url,
            bytes,
        })
    }

    /// Núcleo fetch/XHR: redirect/CORS/cookies por salto, corpo no
    /// sink dado. Retorna (status, status_text, headers, url, corpo).
    fn page_request_sink(
        &mut self,
        req: &PageRequest,
        mode: CredentialsMode,
        sink: &mut Sink<'_>,
    ) -> Result<SinkResponse, FetchError> {
        if self.page_requests >= MAX_PAGE_REQUESTS {
            return Err(FetchError::Recusado(
                "teto de requisições da página excedido".into(),
            ));
        }
        let req = validate_page_request(req)?;
        self.page_requests += 1;
        let mut url = self.resolve_request_url(&req.url)?;
        let mut method = req.method.clone();
        let mut body = req.body.clone();
        let mut headers = req.headers.clone();
        for _hop in 0..=5 {
            let target = parse_https_url(&url)?;
            let cross_origin = target.host != self.page.host;
            let credentialed = cross_origin && mode == CredentialsMode::Include;
            if cross_origin
                && !is_simple_request(&PageRequest {
                    method: method.clone(),
                    url: url.clone(),
                    headers: headers.clone(),
                    body: body.clone(),
                })
            {
                self.cors_preflight(&url, &method, &headers, credentialed)?;
            }
            let cookie = self.cookie_header_for(&url, mode);
            // CORS da resposta conferido antes de entregar o corpo
            // ao sink (streaming não vaza chunk de origem recusada).
            let origin = self.origin();
            let validate = move |resp_headers: &[(String, String)]| -> Result<(), FetchError> {
                if cross_origin && !cors_allows_mode(resp_headers, &origin, credentialed) {
                    return Err(FetchError::Recusado(
                        "CORS: servidor não autorizou a origem do mini app".into(),
                    ));
                }
                Ok(())
            };
            let raw = self.send_once(
                &method,
                &url,
                &headers,
                body.as_deref(),
                cross_origin,
                cookie.as_deref(),
                MAX_RESPONSE_BYTES,
                sink,
                Some(&validate),
            )?;
            // Cookie de cada salto entra no jar (login via redirect
            // funciona); o header em si já saiu da resposta.
            self.store_response_cookies(&url, mode, &raw.set_cookies);
            if matches!(raw.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = header_value(&raw.headers, "location") {
                    let location = location.to_string();
                    let next = self.resolve_redirect(&url, &location)?;
                    if parse_https_url(&next)?.host != target.host {
                        // Credencial da página não atravessa de host.
                        headers.retain(|(name, _)| name != "authorization");
                    }
                    url = next;
                    if raw.status == 303
                        || ((raw.status == 301 || raw.status == 302) && method == "POST")
                    {
                        method = "GET".to_string();
                        body = None;
                    }
                    continue;
                }
            }
            return Ok((raw.status, raw.status_text, raw.headers, url, raw.body));
        }
        Err(FetchError::Recusado("redirects demais".into()))
    }

    fn resolve_request_url(&self, url: &str) -> Result<String, FetchError> {
        let url = url.trim();
        if url.contains("://") || url.starts_with("//") {
            // Absoluta: HTTPS qualquer host (CORS decide), fragmento fora.
            let absolute = if let Some(rest) = url.strip_prefix("//") {
                format!("https://{rest}")
            } else {
                url.to_string()
            };
            let parsed = parse_https_url(&absolute)?;
            // Host vem da URL original, não do same-host.
            let host = if let Some(rest) = url.strip_prefix("//") {
                rest.split(['/', '?', '#'])
                    .next()
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            } else {
                parsed.host.clone()
            };
            if host.is_empty() {
                return Err(FetchError::Recusado("host ausente".into()));
            }
            return Ok(format!("https://{host}{}", parsed.path_and_query));
        }
        resolve_same_host(&self.page, url)
    }

    fn resolve_redirect(&self, current: &str, location: &str) -> Result<String, FetchError> {
        let location = location.trim();
        if location.contains("://") || location.starts_with("//") {
            return self.resolve_request_url(location);
        }
        let current_parsed = parse_https_url(current)?;
        resolve_same_host(&current_parsed, location)
    }

    fn cors_preflight(
        &self,
        url: &str,
        method: &str,
        headers: &[(String, String)],
        credentialed: bool,
    ) -> Result<(), FetchError> {
        let requested: Vec<&str> = headers
            .iter()
            .map(|(n, _)| n.as_str())
            .filter(|n| !matches!(*n, "accept" | "accept-language" | "content-language"))
            .collect();
        let mut preflight_headers = vec![(
            "access-control-request-method".to_string(),
            method.to_string(),
        )];
        if !requested.is_empty() {
            preflight_headers.push((
                "access-control-request-headers".to_string(),
                requested.join(", "),
            ));
        }
        // Preflight nunca carrega cookie nem guarda Set-Cookie (spec).
        let mut sink = Sink::Discard;
        let raw = self.send_once(
            "OPTIONS",
            url,
            &preflight_headers,
            None,
            true,
            None,
            64 * 1024,
            &mut sink,
            None,
        )?;
        if !(200..300).contains(&raw.status)
            || !cors_allows_mode(&raw.headers, &self.origin(), credentialed)
        {
            return Err(FetchError::Recusado("CORS: preflight recusado".into()));
        }
        let methods = header_value(&raw.headers, "access-control-allow-methods")
            .unwrap_or_default()
            .to_ascii_uppercase();
        // "*" em allow-methods/headers não vale para credenciado.
        if (credentialed || methods != "*") && !methods.split(',').any(|m| m.trim() == method) {
            return Err(FetchError::Recusado("CORS: método não autorizado".into()));
        }
        let allowed = header_value(&raw.headers, "access-control-allow-headers")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (credentialed || allowed.trim() != "*")
            && !requested
                .iter()
                .all(|h| allowed.split(',').any(|a| a.trim() == *h))
        {
            return Err(FetchError::Recusado("CORS: header não autorizado".into()));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn send_once(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        cross_origin: bool,
        cookie_header: Option<&str>,
        limit: usize,
        sink: &mut Sink<'_>,
        validate_headers: HeaderValidator<'_>,
    ) -> Result<RawResponse, FetchError> {
        send_once_free(
            &self.agent,
            &self.origin(),
            &self.downloaded_bytes,
            method,
            url,
            headers,
            body,
            cross_origin,
            cookie_header,
            limit,
            sink,
            validate_headers,
        )
    }

    fn get_capped(&self, url: &str, limite: usize) -> Result<Vec<u8>, FetchError> {
        let mut sink = Sink::Vec(Vec::new());
        Ok(self.get_capped_sink(url, limite, &mut sink)?.into_vec())
    }

    fn get_capped_sink(
        &self,
        url: &str,
        limite: usize,
        sink: &mut Sink<'_>,
    ) -> Result<BodyOut, FetchError> {
        // Página/recurso: redirect só dentro do mesmo host.
        let mut current = url.to_string();
        for _hop in 0..=5 {
            let cookie = self.cookie_header_for(&current, CredentialsMode::Include);
            let raw = self.send_once(
                "GET",
                &current,
                &[],
                None,
                false,
                cookie.as_deref(),
                limite,
                sink,
                None,
            )?;
            self.store_response_cookies(&current, CredentialsMode::Include, &raw.set_cookies);
            if matches!(raw.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = header_value(&raw.headers, "location") {
                    let next = self.resolve_redirect(&current, location)?;
                    if parse_https_url(&next)?.host != self.page.host {
                        return Err(FetchError::Recusado(
                            "redirect para outro host não é seguido".into(),
                        ));
                    }
                    current = next;
                    continue;
                }
            }
            return Ok(raw.body);
        }
        Err(FetchError::Recusado("redirects demais".into()))
    }
}

/// Download same-host avulso (thread do lote paralelo): mesmas
/// regras de redirect/cookies/tetos do caminho serial.
fn download_same_host(
    agent: &ureq::Agent,
    page: &ParsedUrl,
    jar: &SharedCookieJar,
    url: &str,
    limite: usize,
    downloaded_bytes: &AtomicU64,
) -> Result<Vec<u8>, FetchError> {
    let origin = format!("https://{}", page.host);
    let mut current = url.to_string();
    for _hop in 0..=5 {
        let cookie = cookie_header_for(jar, &page.host, &current, CredentialsMode::Include);
        let mut sink = Sink::Vec(Vec::new());
        let raw = send_once_free(
            agent,
            &origin,
            downloaded_bytes,
            "GET",
            &current,
            &[],
            None,
            false,
            cookie.as_deref(),
            limite,
            &mut sink,
            None,
        )?;
        store_response_cookies(
            jar,
            &page.host,
            &current,
            CredentialsMode::Include,
            &raw.set_cookies,
        );
        if matches!(raw.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = header_value(&raw.headers, "location") {
                let location = location.trim();
                let next = if location.contains("://") || location.starts_with("//") {
                    let absolute = if let Some(rest) = location.strip_prefix("//") {
                        format!("https://{rest}")
                    } else {
                        location.to_string()
                    };
                    let parsed = parse_https_url(&absolute)?;
                    if parsed.host != page.host {
                        return Err(FetchError::Recusado(
                            "redirect para outro host não é seguido".into(),
                        ));
                    }
                    format!("https://{}{}", parsed.host, parsed.path_and_query)
                } else {
                    let current_parsed = parse_https_url(&current)?;
                    resolve_same_host(&current_parsed, location)?
                };
                current = next;
                continue;
            }
        }
        return Ok(raw.body.into_vec());
    }
    Err(FetchError::Recusado("redirects demais".into()))
}

/// Uma requisição HTTP: headers filtrados, corpo em chunks p/ o
/// sink com teto/deadline/orçamento. Corpo de redirect é drenado
/// e descartado sem tocar o sink; `validate_headers` (CORS) roda
/// antes da leitura do corpo final.
#[allow(clippy::too_many_arguments)]
fn send_once_free(
    agent: &ureq::Agent,
    origin: &str,
    downloaded_bytes: &AtomicU64,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    cross_origin: bool,
    cookie_header: Option<&str>,
    limit: usize,
    sink: &mut Sink<'_>,
    validate_headers: HeaderValidator<'_>,
) -> Result<RawResponse, FetchError> {
    let mut all_headers: Vec<(String, String)> = vec![(
        "user-agent".to_string(),
        "telegram-rust-miniapp/0.1".to_string(),
    )];
    if cross_origin {
        all_headers.push(("origin".to_string(), origin.to_string()));
    }
    if let Some(cookie) = cookie_header {
        all_headers.push(("cookie".to_string(), cookie.to_string()));
    }
    all_headers.extend(headers.iter().cloned());
    // WithBody/WithoutBody são tipos distintos no ureq: dois caminhos.
    macro_rules! with_headers {
        ($builder:expr) => {{
            let mut b = $builder;
            for (name, value) in &all_headers {
                b = b.header(name, value);
            }
            b
        }};
    }
    let mut resp = match method {
        "GET" => with_headers!(agent.get(url)).call(),
        "HEAD" => with_headers!(agent.head(url)).call(),
        "DELETE" => with_headers!(agent.delete(url)).call(),
        "OPTIONS" => with_headers!(agent.options(url)).call(),
        "POST" => match body {
            Some(bytes) => with_headers!(agent.post(url)).send(bytes),
            None => with_headers!(agent.post(url)).send_empty(),
        },
        "PUT" => match body {
            Some(bytes) => with_headers!(agent.put(url)).send(bytes),
            None => with_headers!(agent.put(url)).send_empty(),
        },
        "PATCH" => match body {
            Some(bytes) => with_headers!(agent.patch(url)).send(bytes),
            None => with_headers!(agent.patch(url)).send_empty(),
        },
        _ => return Err(FetchError::Recusado("método não permitido".into())),
    }
    .map_err(|e| FetchError::Rede(redact(&e.to_string())))?;
    let status = resp.status().as_u16();
    let status_text = resp
        .status()
        .canonical_reason()
        .unwrap_or_default()
        .to_string();
    let mut resp_headers = Vec::new();
    let mut set_cookies = Vec::new();
    for (name, value) in resp.headers() {
        let name = name.as_str().to_ascii_lowercase();
        // Set-Cookie vai para o jar, nunca para a página/JS.
        if name == "set-cookie" || name == "set-cookie2" {
            if name == "set-cookie" {
                if let Ok(value) = value.to_str() {
                    set_cookies.push(value.to_string());
                }
            }
            continue;
        }
        if let Ok(value) = value.to_str() {
            resp_headers.push((name, value.to_string()));
        }
    }
    let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308)
        && header_value(&resp_headers, "location").is_some();
    let content_length_hint = resp.body().content_length();
    let body = if is_redirect {
        // Drena limitado p/ reusar a conexão; sink intacto.
        let mut discard = Sink::Discard;
        let _ = read_body_capped(
            &mut resp.body_mut().as_reader(),
            1024 * 1024,
            None,
            &mut discard,
            downloaded_bytes,
        );
        BodyOut::Discarded
    } else {
        if let Some(validate) = validate_headers {
            validate(&resp_headers)?;
        }
        let streamed = read_body_capped(
            &mut resp.body_mut().as_reader(),
            limit,
            content_length_hint,
            sink,
            downloaded_bytes,
        )?;
        std::mem::replace(sink, Sink::Discard).finish(streamed)?
    };
    Ok(RawResponse {
        status,
        status_text,
        headers: resp_headers,
        body,
        set_cookies,
    })
}

/// Remove qualquer coisa parecida com query/fragmento de mensagens de
/// erro (initData viaja ali).
fn redact(msg: &str) -> String {
    let cut = msg.find(['?', '#']).unwrap_or(msg.len());
    msg[..cut].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_https_valida_e_fragmento_fora() {
        let p = parse_https_url("https://exemplo.com/app/index.html?x=1#tgWebAppData=segredo")
            .expect("válida");
        assert_eq!(p.host, "exemplo.com");
        assert_eq!(p.path_and_query, "/app/index.html?x=1");
        assert_eq!(p.base_dir, "/app/");
        assert!(!p.path_and_query.contains("segredo"));
    }

    #[test]
    fn recusa_http_e_credenciais() {
        assert!(parse_https_url("http://exemplo.com/").is_err());
        assert!(parse_https_url("https://user:pass@exemplo.com/").is_err());
        assert!(parse_https_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn page_request_validacao_e_headers_proibidos() {
        let req = PageRequest {
            method: "post".into(),
            url: "/api".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Cookie".into(), "segredo=1".into()),
                ("Host".into(), "evil.com".into()),
                ("Sec-Fetch-Mode".into(), "cors".into()),
            ],
            body: Some(b"{}".to_vec()),
        };
        let valid = validate_page_request(&req).expect("válida");
        assert_eq!(valid.method, "POST");
        assert_eq!(
            valid.headers.len(),
            1,
            "proibidos removidos: {:?}",
            valid.headers
        );
        assert!(!is_simple_request(&valid), "json exige preflight");
        let get_body = PageRequest {
            method: "GET".into(),
            url: "/".into(),
            headers: vec![],
            body: Some(vec![1]),
        };
        assert!(validate_page_request(&get_body).is_err());
        let bad_method = PageRequest {
            method: "TRACE".into(),
            url: "/".into(),
            headers: vec![],
            body: None,
        };
        assert!(validate_page_request(&bad_method).is_err());
        assert!(cors_allows(
            &[("access-control-allow-origin".into(), "*".into())],
            "https://app.exemplo.com"
        ));
        assert!(!cors_allows(
            &[(
                "access-control-allow-origin".into(),
                "https://outro.com".into()
            )],
            "https://app.exemplo.com"
        ));
        assert!(!cors_allows(&[], "https://app.exemplo.com"));
    }

    #[test]
    fn relativo_resolve_e_outro_host_recusa() {
        let page = parse_https_url("https://exemplo.com/app/index.html").expect("página");
        assert_eq!(
            resolve_same_host(&page, "style.css").expect("relativo"),
            "https://exemplo.com/app/style.css"
        );
        assert_eq!(
            resolve_same_host(&page, "../lib.js").expect("sobe"),
            "https://exemplo.com/lib.js"
        );
        assert!(resolve_same_host(&page, "https://outro.com/x.js").is_err());
        assert!(resolve_same_host(&page, "//outro.com/x.js").is_err());
        assert!(resolve_same_host(&page, "data:text/html,oi").is_err());
    }
    #[test]
    fn cors_credenciado_exige_acao_exata_e_acac() {
        let origin = "https://app.exemplo.com";
        let estrela = vec![
            ("access-control-allow-origin".into(), "*".into()),
            ("access-control-allow-credentials".into(), "true".into()),
        ];
        // Sem credenciais, "*" vale; credenciado, nunca.
        assert!(cors_allows_mode(&estrela, origin, false));
        assert!(!cors_allows_mode(&estrela, origin, true));
        let exata_sem_acac = vec![("access-control-allow-origin".into(), origin.into())];
        assert!(!cors_allows_mode(&exata_sem_acac, origin, true));
        let exata_com_acac = vec![
            ("access-control-allow-origin".into(), origin.into()),
            ("access-control-allow-credentials".into(), "true".into()),
        ];
        assert!(cors_allows_mode(&exata_com_acac, origin, true));
    }

    #[test]
    fn jar_do_fetcher_respeita_credentials_modes() {
        let fetcher = MiniAppFetcher::new("https://app.exemplo.com/index.html").expect("fetcher");
        // Login same-origin guarda; document.cookie não vê HttpOnly.
        fetcher.store_response_cookies(
            "https://app.exemplo.com/login",
            CredentialsMode::SameOrigin,
            &[
                "sess=abc; Path=/; Secure; HttpOnly".to_string(),
                "tema=dark; Path=/; Secure".to_string(),
            ],
        );
        assert_eq!(
            fetcher
                .cookie_header_for("https://app.exemplo.com/api", CredentialsMode::SameOrigin)
                .expect("same-origin manda"),
            "sess=abc; tema=dark"
        );
        // Omit nunca manda; cross-origin em same-origin nunca manda.
        assert!(fetcher
            .cookie_header_for("https://app.exemplo.com/api", CredentialsMode::Omit)
            .is_none());
        assert!(fetcher
            .cookie_header_for("https://api.outro.com/x", CredentialsMode::SameOrigin)
            .is_none());
        let doc = fetcher.document_cookie();
        assert!(
            doc.contains("tema=dark") && !doc.contains("sess"),
            "doc: {doc}"
        );
        // Cross-origin include: guarda e manda só com SameSite=None
        // (cross-site), e só para o domínio que setou.
        fetcher.store_response_cookies(
            "https://api.outro.com/login",
            CredentialsMode::Include,
            &[
                "cross=1; Path=/; Secure; SameSite=None; HttpOnly".to_string(),
                "lax=1; Path=/; Secure".to_string(),
            ],
        );
        assert_eq!(
            fetcher
                .cookie_header_for("https://api.outro.com/x", CredentialsMode::Include)
                .expect("include manda"),
            "cross=1"
        );
        assert!(fetcher
            .cookie_header_for("https://api.terceiro.com/x", CredentialsMode::Include)
            .is_none());
        // Omit não guarda Set-Cookie da resposta.
        fetcher.store_response_cookies(
            "https://app.exemplo.com/login",
            CredentialsMode::Omit,
            &["nao=1; Path=/; Secure".to_string()],
        );
        assert!(!fetcher
            .cookie_header_for("https://app.exemplo.com/api", CredentialsMode::Include)
            .expect("header")
            .contains("nao=1"));
        // Jar compartilhável com WS/SSE é o mesmo objeto.
        let jar = fetcher.cookie_jar();
        assert_eq!(lock_jar(&jar).len(now_unix()), 4);
    }

    #[test]
    fn tetos_cabem_unity_godot() {
        // Dezenas de MB por item, com orçamento total por cima.
        const _: () = assert!(MAX_RESOURCE_BYTES >= 64 * 1024 * 1024);
        const _: () = assert!(MAX_RESPONSE_BYTES >= 64 * 1024 * 1024);
        const _: () = assert!(MAX_TOTAL_DOWNLOAD_BYTES >= 4 * MAX_RESOURCE_BYTES as u64);
        const _: () = assert!(MAX_SPOOL_BYTES >= 2 * MAX_RESOURCE_BYTES);
        const _: () = assert!(SPOOL_THRESHOLD_BYTES < MAX_RESOURCE_BYTES);
    }

    #[test]
    fn leitura_em_chunks_aplica_teto_e_orcamento() {
        let data = vec![7u8; 3 * 1024 * 1024];
        let total = AtomicU64::new(0);
        let mut sink = Sink::Vec(Vec::new());
        let read = read_body_capped(
            &mut std::io::Cursor::new(data.clone()),
            MAX_RESOURCE_BYTES,
            Some(data.len() as u64),
            &mut sink,
            &total,
        )
        .expect("leitura");
        assert_eq!(read, data.len() as u64);
        assert_eq!(sink.finish(read).expect("finish").into_vec(), data);
        // Teto por item aborta sem entregar o corpo.
        let mut sink = Sink::Vec(Vec::new());
        let err = read_body_capped(
            &mut std::io::Cursor::new(vec![1u8; 2048]),
            1024,
            None,
            &mut sink,
            &AtomicU64::new(0),
        );
        assert!(matches!(
            err,
            Err(FetchError::GrandeDemais { limite: 1024 })
        ));
        // Orçamento da sessão aborta mesmo dentro do teto do item.
        let mut sink = Sink::Discard;
        let err = read_body_capped(
            &mut std::io::Cursor::new(vec![1u8; 4096]),
            MAX_RESOURCE_BYTES,
            None,
            &mut sink,
            &AtomicU64::new(MAX_TOTAL_DOWNLOAD_BYTES - 1024),
        );
        assert!(matches!(err, Err(FetchError::GrandeDemais { .. })));
        // Callback recebe chunks e pode abortar.
        let mut chunks = 0usize;
        let mut bytes = 0usize;
        let mut callback = |chunk: &[u8]| -> Result<(), FetchError> {
            chunks += 1;
            bytes += chunk.len();
            Ok(())
        };
        let mut sink = Sink::Callback(&mut callback);
        read_body_capped(
            &mut std::io::Cursor::new(vec![2u8; 200 * 1024]),
            MAX_RESOURCE_BYTES,
            None,
            &mut sink,
            &AtomicU64::new(0),
        )
        .expect("streaming");
        assert!(chunks >= 3, "chunks: {chunks}");
        assert_eq!(bytes, 200 * 1024);
    }

    #[test]
    fn spool_grande_vai_pra_disco_e_some_no_drop() {
        let budget = Arc::new(AtomicUsize::new(0));
        let mut writer = SpoolWriter::new(Arc::clone(&budget));
        let chunk = vec![9u8; 1024 * 1024];
        let total_chunks = (SPOOL_THRESHOLD_BYTES / chunk.len()) + 2;
        for _ in 0..total_chunks {
            writer.write_chunk(&chunk).expect("spool write");
        }
        let body = writer.finish().expect("spool finish");
        assert!(body.is_spooled());
        assert_eq!(body.len(), (total_chunks * chunk.len()) as u64);
        assert_eq!(budget.load(Ordering::Relaxed), body.len() as usize);
        let path = match &body.inner {
            Some(SpooledInner::File { path, .. }) => path.clone(),
            _ => panic!("esperado arquivo"),
        };
        assert!(path.exists());
        // Materializar acima do teto do chamador é recusado.
        assert!(body.into_vec_capped(1024).is_err());
        // O into_vec_capped consumiu e apagou (Drop), orçamento zerado.
        assert!(!path.exists());
        assert_eq!(budget.load(Ordering::Relaxed), 0);
        // Pequeno fica em RAM.
        let mut writer = SpoolWriter::new(Arc::clone(&budget));
        writer.write_chunk(b"oi").expect("pequeno");
        let body = writer.finish().expect("finish pequeno");
        assert!(!body.is_spooled());
        assert_eq!(body.into_vec_capped(16).expect("vec"), b"oi");
    }

    #[test]
    fn cache_evict_fifo_sob_orcamento() {
        let mut fetcher = MiniAppFetcher::new("https://app.exemplo.com/").expect("fetcher");
        let item = vec![1u8; 1024 * 1024];
        let count = MAX_CACHE_BYTES / item.len() + 4;
        for i in 0..count {
            fetcher.cache_insert(
                format!("https://app.exemplo.com/{i}.bin"),
                Arc::from(item.clone()),
            );
        }
        assert!(fetcher.cache_bytes <= MAX_CACHE_BYTES);
        assert!(
            !fetcher.cache.contains_key("https://app.exemplo.com/0.bin"),
            "mais antigo evictado"
        );
        assert!(fetcher
            .cache
            .contains_key(&format!("https://app.exemplo.com/{}.bin", count - 1)));
        // Item gigante não entra no cache em RAM.
        let before = fetcher.cache_bytes;
        fetcher.cache_insert(
            "https://app.exemplo.com/enorme.data".into(),
            Arc::from(vec![0u8; MAX_CACHE_ITEM_BYTES + 1]),
        );
        assert_eq!(fetcher.cache_bytes, before);
    }

    #[test]
    fn paralelo_recusa_sem_rede_e_usa_cache() {
        let mut fetcher = MiniAppFetcher::new("https://app.exemplo.com/app/").expect("fetcher");
        fetcher.cache_insert(
            "https://app.exemplo.com/app/game.wasm".into(),
            Arc::from(b"wasm".as_slice()),
        );
        let out = fetcher.fetch_resources_parallel(
            &[
                "game.wasm",
                "https://outro.com/x.wasm",
                "//outro.com/y.wasm",
                "#ancora",
            ],
            4,
        );
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].as_deref(), Some(b"wasm".as_slice()));
        assert!(out[1].is_none() && out[2].is_none() && out[3].is_none());
    }

    /// Bench: leitura chunked c/ reserva vs read_to_end c/ take.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_leitura_corpo() {
        let data = vec![3u8; 64 * 1024 * 1024];
        let started = std::time::Instant::now();
        let mut sink = Sink::Vec(Vec::new());
        read_body_capped(
            &mut std::io::Cursor::new(data.clone()),
            MAX_RESOURCE_BYTES,
            Some(data.len() as u64),
            &mut sink,
            &AtomicU64::new(0),
        )
        .expect("chunked");
        eprintln!("leitura_chunked_64mib: {:?}", started.elapsed());
        let started = std::time::Instant::now();
        let mut buf = Vec::new();
        std::io::Cursor::new(data)
            .take((MAX_RESOURCE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .expect("read_to_end");
        eprintln!("leitura_read_to_end_64mib: {:?}", started.elapsed());
    }
}

//! Busca de GIFs de verdade: painel sobre o bot inline oficial
//! `@gif` (`messages.getInlineBotResults` na conta logada, envio por
//! `messages.sendInlineBotResult` — o GIF chega como documento/
//! animação, igual ao cliente oficial).
//!
//! Aqui fica o que é puro/testável e o cache de thumbs:
//! - [`GifPanelState`]: debounce da digitação, geração anti-resposta-
//!   velha, paginação com dedup por id do resultado.
//! - Validação da URL da thumb (só https público, sem credencial,
//!   sem host privado/local) e download com teto de tamanho — a URL
//!   vem do bot, então é entrada não confiável.
//! - Cache em disco por hash da URL, com poda por quantidade/bytes.
//!
//! Quem chama o MTProto é o `surface_service`; quem pinta a grade é
//! a UI. Thumbs de resultado `botInlineMediaResult` (documento já no
//! Telegram) baixam pelo MTProto no service, não por aqui.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::surface_polls::{InlineResultItem, InlineResultsPage};

/// Bot inline oficial de GIFs.
pub const GIF_BOT_USERNAME: &str = "gif";
/// Espera após parar de digitar antes de buscar.
pub const GIF_DEBOUNCE_MS: u64 = 350;
/// Teto de uma thumb baixada.
pub const GIF_THUMB_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Teto do cache de thumbs em disco.
pub const GIF_CACHE_MAX_FILES: usize = 300;
pub const GIF_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Estado do painel de GIFs (UI guarda um; tempos em ms monotônicos
/// passados por quem chama, p/ testar sem relógio).
#[derive(Clone, Debug, Default)]
pub struct GifPanelState {
    pub query: String,
    pub generation: u64,
    pub loading: bool,
    pub loading_more: bool,
    pub page: Option<InlineResultsPage>,
    pub error: Option<String>,
    /// Query da página atual (p/ descartar resposta de busca velha).
    pub page_query: String,
    pending_since_ms: Option<u64>,
    searched_query: Option<String>,
}

impl GifPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Texto mudou: agenda busca com debounce. Devolve `false` se é
    /// a mesma query já buscada/agendada (não refaz à toa).
    pub fn set_query(&mut self, text: &str, now_ms: u64) -> bool {
        let text = text.trim().to_string();
        if text == self.query && (self.pending_since_ms.is_some() || self.page.is_some()) {
            return false;
        }
        self.query = text;
        self.pending_since_ms = Some(now_ms);
        self.error = None;
        true
    }

    /// Busca vencida pelo debounce: devolve (geração, query) e marca
    /// carregando. `None` = ainda digitando ou nada pendente.
    pub fn due_search(&mut self, now_ms: u64) -> Option<(u64, String)> {
        let since = self.pending_since_ms?;
        if now_ms.saturating_sub(since) < GIF_DEBOUNCE_MS {
            return None;
        }
        self.pending_since_ms = None;
        if self.searched_query.as_deref() == Some(self.query.as_str()) && self.page.is_some() {
            return None;
        }
        self.generation += 1;
        self.loading = true;
        self.loading_more = false;
        Some((self.generation, self.query.clone()))
    }

    /// Força busca imediata (abrir o painel / Enter / retry).
    pub fn search_now(&mut self) -> (u64, String) {
        self.pending_since_ms = None;
        self.searched_query = None;
        self.generation += 1;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        (self.generation, self.query.clone())
    }

    pub fn can_load_more(&self) -> bool {
        !self.loading
            && !self.loading_more
            && self
                .page
                .as_ref()
                .is_some_and(|p| p.next_offset.as_deref().is_some_and(|o| !o.is_empty()))
    }

    /// Próxima página: devolve (geração, query, offset).
    pub fn load_more(&mut self) -> Option<(u64, String, String)> {
        if !self.can_load_more() {
            return None;
        }
        let offset = self.page.as_ref()?.next_offset.clone()?;
        self.generation += 1;
        self.loading_more = true;
        Some((self.generation, self.query.clone(), offset))
    }

    /// Resposta chegou. `append` = página seguinte da mesma query.
    /// Resposta de geração/query velha é descartada (`false`).
    pub fn on_results(
        &mut self,
        generation: u64,
        query: &str,
        mut page: InlineResultsPage,
        append: bool,
    ) -> bool {
        if generation != self.generation || query != self.query {
            return false;
        }
        self.loading = false;
        self.loading_more = false;
        self.error = None;
        self.searched_query = Some(query.to_string());
        self.page_query = query.to_string();
        if append {
            if let Some(current) = &mut self.page {
                let seen: std::collections::HashSet<String> =
                    current.items.iter().map(|i| i.id.clone()).collect();
                current
                    .items
                    .extend(page.items.drain(..).filter(|i| !seen.contains(&i.id)));
                current.query_id = page.query_id;
                current.next_offset = page.next_offset;
                return true;
            }
        }
        self.page = Some(page);
        true
    }

    pub fn on_error(&mut self, generation: u64, message: String) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading = false;
        self.loading_more = false;
        self.error = Some(message);
        // Permite retry da mesma query.
        self.searched_query = None;
        true
    }

    pub fn items(&self) -> &[InlineResultItem] {
        self.page
            .as_ref()
            .map(|p| p.items.as_slice())
            .unwrap_or(&[])
    }
}

// ---------------------------------------------------------------------
// Thumb: validação de URL, download com teto, cache em disco
// ---------------------------------------------------------------------

fn host_is_private(host: &str) -> bool {
    let host = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".local") || host.ends_with(".internal") {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1])
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    // Nome sem ponto não é host público.
    !host.contains('.')
}

/// Valida a URL da thumb vinda do bot: só https, host público, sem
/// credencial embutida, porta 443 (ou nenhuma). Não resolve DNS —
/// rebinding continua possível em tese; o download tem teto/timeout
/// e só aceita imagem, e a URL vem do @gif oficial.
pub fn validate_thumb_url(url: &str) -> Result<(), String> {
    if url.len() > 2048 {
        return Err("URL da thumb longa demais".into());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or("thumb precisa ser https")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("URL da thumb inválida".into());
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        // IPv6 literal: [::1] ou [::1]:443
        let (host, tail) = stripped.split_once(']').ok_or("URL da thumb inválida")?;
        let port = tail.strip_prefix(':').map(str::to_string);
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (host.to_string(), Some(port.to_string()))
            }
            _ => (authority.to_string(), None),
        }
    };
    if let Some(port) = port {
        if port != "443" {
            return Err("thumb fora da porta 443".into());
        }
    }
    if host_is_private(&host) {
        return Err("thumb em host não público".into());
    }
    Ok(())
}

/// Chave do cache: SHA-256 da URL (hex, 32 chars bastam p/ nome).
pub fn thumb_cache_key(url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    digest[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

pub fn thumb_extension(mime: Option<&str>, url: &str) -> &'static str {
    match mime {
        Some("image/jpeg") => "jpg",
        Some("image/png") => "png",
        Some("image/webp") => "webp",
        Some("image/gif") => "gif",
        _ => {
            let lower = url.to_ascii_lowercase();
            if lower.contains(".png") {
                "png"
            } else if lower.contains(".webp") {
                "webp"
            } else if lower.contains(".gif") {
                "gif"
            } else {
                "jpg"
            }
        }
    }
}

pub fn thumb_cache_path(dir: &Path, url: &str, mime: Option<&str>) -> PathBuf {
    dir.join(format!(
        "{}.{}",
        thumb_cache_key(url),
        thumb_extension(mime, url)
    ))
}

/// Thumb já em cache (qualquer extensão conhecida, arquivo não vazio).
pub fn thumb_cached(dir: &Path, url: &str) -> Option<PathBuf> {
    for ext in ["jpg", "png", "webp", "gif"] {
        let path = dir.join(format!("{}.{ext}", thumb_cache_key(url)));
        if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Some(path);
        }
    }
    None
}

/// Poda o cache: apaga os mais antigos até caber nos tetos.
pub fn prune_thumb_cache(dir: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    let mut count = files.len();
    for (_, len, path) in files {
        if count <= max_files && total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            count -= 1;
            total = total.saturating_sub(len);
        }
    }
}

/// Baixa a thumb (https validado a cada redirect, teto de bytes,
/// timeouts curtos). Bloqueante: chamar fora da thread da UI.
pub fn fetch_thumb(url: &str) -> Result<Vec<u8>, String> {
    validate_thumb_url(url)?;
    let _ = rustls_rustcrypto::provider().install_default();
    let config = ureq::Agent::config_builder()
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_send_request(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = config.into();
    let mut current = url.to_string();
    for _hop in 0..=3 {
        validate_thumb_url(&current)?;
        let mut resp = agent
            .get(&current)
            .header("user-agent", "telegram-rust/0.1")
            .header("accept", "image/*")
            .call()
            .map_err(|e| format!("baixar thumb: {e}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("redirect sem destino")?
                .to_string();
            current = resolve_redirect(&current, &location)?;
            continue;
        }
        if status != 200 {
            return Err(format!("baixar thumb: HTTP {status}"));
        }
        if let Some(content_type) = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
        {
            let mime = content_type.split(';').next().unwrap_or_default().trim();
            if !mime.starts_with("image/") && mime != "application/octet-stream" {
                return Err(format!("thumb não é imagem ({mime})"));
            }
        }
        let mut body = Vec::new();
        resp.body_mut()
            .as_reader()
            .take((GIF_THUMB_MAX_BYTES + 1) as u64)
            .read_to_end(&mut body)
            .map_err(|e| format!("ler thumb: {e}"))?;
        if body.len() > GIF_THUMB_MAX_BYTES {
            return Err("thumb maior que o teto".into());
        }
        if body.is_empty() {
            return Err("thumb vazia".into());
        }
        return Ok(body);
    }
    Err("redirects demais na thumb".into())
}

fn resolve_redirect(current: &str, location: &str) -> Result<String, String> {
    let location = location.trim();
    if location.starts_with("https://") {
        validate_thumb_url(location)?;
        return Ok(location.to_string());
    }
    if let Some(rest) = location.strip_prefix("//") {
        let url = format!("https://{rest}");
        validate_thumb_url(&url)?;
        return Ok(url);
    }
    if location.starts_with('/') {
        let rest = current.strip_prefix("https://").ok_or("URL inválida")?;
        let authority = rest.split('/').next().unwrap_or_default();
        let url = format!("https://{authority}{location}");
        validate_thumb_url(&url)?;
        return Ok(url);
    }
    Err("redirect relativo não suportado".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> InlineResultItem {
        InlineResultItem {
            id: id.into(),
            title: id.into(),
            description: None,
            thumb_url: Some(format!("https://example.com/{id}.jpg")),
            kind: "gif".into(),
            url: None,
            content_url: None,
            content_mime: None,
            thumb_mime: None,
            width: 0,
            height: 0,
            document_id: None,
            animated: true,
        }
    }

    fn page(query_id: i64, next: Option<&str>, ids: &[&str]) -> InlineResultsPage {
        InlineResultsPage {
            query_id,
            next_offset: next.map(str::to_string),
            gallery: true,
            items: ids.iter().map(|id| item(id)).collect(),
        }
    }

    #[test]
    fn debounce_geracao_e_paginacao() {
        let mut state = GifPanelState::new();
        assert!(state.set_query("gatos", 1000));
        assert_eq!(state.due_search(1100), None, "ainda no debounce");
        let (gen, query) = state.due_search(1400).expect("busca vencida");
        assert_eq!(query, "gatos");
        assert!(state.loading);
        // Resposta de geração velha é descartada.
        assert!(!state.on_results(gen - 1, "gatos", page(1, Some("o2"), &["a"]), false));
        assert!(state.on_results(gen, "gatos", page(1, Some("o2"), &["a", "b"]), false));
        assert!(!state.loading);
        // Mesma query de novo não refaz.
        assert!(!state.set_query("gatos", 2000));
        // Paginação dedup por id e troca query_id/next_offset.
        let (gen2, query2, offset) = state.load_more().expect("tem próxima página");
        assert_eq!((query2.as_str(), offset.as_str()), ("gatos", "o2"));
        assert!(state.on_results(gen2, "gatos", page(2, None, &["b", "c"]), true));
        let ids: Vec<&str> = state.items().iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert!(!state.can_load_more());
        // Query nova invalida resposta anterior.
        let (gen3, _) = {
            state.set_query("cachorros", 3000);
            state.due_search(3400).expect("nova busca")
        };
        assert!(!state.on_results(gen3, "gatos", page(3, None, &["x"]), false));
        assert!(state.on_error(gen3, "rede".into()));
        assert_eq!(state.error.as_deref(), Some("rede"));
        // Retry da mesma query funciona depois do erro.
        let (_, retry_query) = state.search_now();
        assert_eq!(retry_query, "cachorros");
    }

    #[test]
    fn valida_url_da_thumb() {
        assert!(validate_thumb_url("https://media.example.com/a.jpg").is_ok());
        assert!(validate_thumb_url("https://media.example.com:443/a.jpg?x=1").is_ok());
        for bad in [
            "http://media.example.com/a.jpg",
            "https://localhost/a.jpg",
            "https://127.0.0.1/a.jpg",
            "https://10.0.0.5/a.jpg",
            "https://192.168.1.1/a.jpg",
            "https://[::1]/a.jpg",
            "https://user:pass@media.example.com/a.jpg",
            "https://media.example.com:8443/a.jpg",
            "https://intranet/a.jpg",
            "https://host.local/a.jpg",
            "file:///etc/passwd",
        ] {
            assert!(validate_thumb_url(bad).is_err(), "deveria recusar {bad}");
        }
    }

    #[test]
    fn cache_key_caminho_e_poda() {
        let dir = std::env::temp_dir().join(format!("tg-gif-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let url = "https://example.com/thumb.jpg";
        assert_eq!(thumb_cache_key(url).len(), 32);
        assert_eq!(thumb_cache_key(url), thumb_cache_key(url));
        assert!(thumb_cached(&dir, url).is_none());
        let path = thumb_cache_path(&dir, url, Some("image/jpeg"));
        std::fs::write(&path, b"jpeg").unwrap();
        assert_eq!(thumb_cached(&dir, url), Some(path));
        assert_eq!(thumb_extension(Some("image/webp"), url), "webp");
        assert_eq!(thumb_extension(None, "https://x.com/a.gif?y=1"), "gif");
        // Poda por quantidade: 3 arquivos, teto 1.
        for i in 0..3 {
            std::fs::write(dir.join(format!("extra{i}.jpg")), vec![0u8; 10]).unwrap();
        }
        prune_thumb_cache(&dir, 1, u64::MAX);
        let remaining = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(remaining, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

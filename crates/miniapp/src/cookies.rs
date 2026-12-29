//! Cookie jar seguro do mini app (RFC 6265bis, subset honesto).
//!
//! Um jar **por origem do mini app**: quem integra cria um jar por
//! página/bot e o compartilha só entre fetch/XHR, WebSocket e
//! EventSource **daquela** página (ver `fetch::MiniAppFetcher::
//! cookie_jar`). Nunca compartilhar o mesmo jar entre mini apps de
//! origens diferentes — é isso que isola a sessão de um bot da do
//! outro, mesmo quando os dois falam com o mesmo domínio.
//!
//! Regras implementadas:
//! - `Set-Cookie` com `Domain` (host-only por padrão; `Domain` precisa
//!   ser sufixo do host, não pode ser sufixo público), `Path`
//!   (default-path da RFC), `Secure`, `HttpOnly`, `SameSite`
//!   (default `Lax`; `None` exige `Secure`), `Max-Age` (precedência
//!   sobre `Expires`, `<= 0` apaga), `Expires` (IMF-fixdate e
//!   variantes), teto de expiração de 400 dias e `Partitioned`
//!   (CHIPS: exige `Secure`+`SameSite=None`, chave = site iniciador);
//! - prefixos `__Secure-`/`__Host-` validados;
//! - contexto inseguro não cria cookie `Secure` nem sobrescreve um
//!   existente (anti cookie-tossing); neste cliente todo transporte
//!   é `https`/`wss`, mas a regra fica no jar, não no chamador;
//! - envio só para host que casa domínio+path, `Secure` só em
//!   transporte seguro, `SameSite` aplicado contra o site iniciador
//!   (fetch/XHR/WS/SSE nunca são navegação top-level: `Lax`/`Strict`
//!   não vão em cross-site; a exceção `Lax`+GET top-level existe no
//!   contexto só para um futuro uso de navegação);
//! - host local/privado (localhost, `.local`, IP não-público) não
//!   guarda nem recebe cookie — o anti-SSRF de `websocket.rs`
//!   continua valendo, isto é defesa em profundidade;
//! - tetos de tamanho/quantidade com despejo do mais antigo.
//!
//! **Nada vaza para o JS**: não há getter de valores. O único caminho
//! de leitura é [`CookieJar::document_cookie`], que devolve só
//! cookies **sem** `HttpOnly` (o `document.cookie` da web), e o
//! header de rede de [`CookieJar::cookie_header`], que é para o
//! socket — nunca para log, erro ou shim. `Debug` redige valores.
//! Não há serialização: o jar vive em memória na sessão do mini app
//! (o host pode manter o [`SharedCookieJar`] vivo entre janelas da
//! mesma origem; persistir em disco exigiria o storage cifrado, hook
//! futuro — nunca gravar cookie em claro).
//!
//! Limite declarado: sem a Public Suffix List completa. Há uma lista
//! embutida dos sufixos multi-rótulo e privados mais comuns
//! (`com.br`, `co.uk`, `github.io`, `pages.dev`…); um `Domain=` num
//! sufixo público fora da lista seria aceito. O risco é limitado pelo
//! jar por origem e por `Domain` precisar ser sufixo do host que
//! respondeu.
//!
//! Integração (hook): declarar `pub mod cookies;` no `lib.rs` e
//! trocar o `#[path]` temporário em `fetch.rs` por `crate::cookies`.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Teto de um header `Set-Cookie` aceito.
pub const MAX_SET_COOKIE_BYTES: usize = 8 * 1024;
/// Teto de `nome=valor`.
pub const MAX_COOKIE_PAIR_BYTES: usize = 4096;
/// Teto de cookies no jar inteiro.
pub const MAX_COOKIES_TOTAL: usize = 300;
/// Teto de cookies por domínio (valor do atributo/host-only).
pub const MAX_COOKIES_PER_DOMAIN: usize = 50;
/// Teto de vida de um cookie persistente (400 dias, como o Chrome).
pub const MAX_COOKIE_LIFETIME_SECS: i64 = 400 * 24 * 60 * 60;

/// `SameSite` do cookie. Default moderno: `Lax`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

/// Modo de credenciais do fetch/XHR (`credentials` / `withCredentials`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialsMode {
    /// Nunca envia nem guarda cookie.
    Omit,
    /// Só same-origin (default do fetch e do XHR sem `withCredentials`).
    #[default]
    SameOrigin,
    /// Envia/guarda também cross-origin (CORS credenciado decide).
    Include,
}

impl CredentialsMode {
    /// Valor do JS (`"omit" | "same-origin" | "include"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "omit" => Some(Self::Omit),
            "same-origin" => Some(Self::SameOrigin),
            "include" => Some(Self::Include),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Omit => "omit",
            Self::SameOrigin => "same-origin",
            Self::Include => "include",
        }
    }

    /// Este modo permite cookie para um alvo same/cross-origin?
    /// Vale para enviar **e** para guardar `Set-Cookie` da resposta.
    pub fn allows(&self, same_origin: bool) -> bool {
        match self {
            Self::Omit => false,
            Self::SameOrigin => same_origin,
            Self::Include => true,
        }
    }
}

/// Contexto de uma requisição/resposta para o jar decidir.
/// `initiator_host` é o host da página do mini app; `None` (host não
/// passou a origem) é tratado como cross-site — conservador.
#[derive(Debug, Clone, Copy)]
pub struct CookieRequestContext<'a> {
    pub target_host: &'a str,
    /// Path do alvo, sem query (`/app/api`).
    pub target_path: &'a str,
    /// `https`/`wss` = `true`. Neste cliente é sempre `true`.
    pub secure_transport: bool,
    pub initiator_host: Option<&'a str>,
    /// Só navegação top-level de verdade (fetch/WS/SSE: `false`).
    pub top_level_navigation: bool,
    /// GET/HEAD (exceção `Lax` em navegação top-level).
    pub method_is_safe: bool,
}

impl<'a> CookieRequestContext<'a> {
    /// Subresource/fetch/WS/SSE a partir da página `initiator_host`.
    pub fn subresource(
        target_host: &'a str,
        target_path: &'a str,
        initiator_host: Option<&'a str>,
    ) -> Self {
        Self {
            target_host,
            target_path,
            secure_transport: true,
            initiator_host,
            top_level_navigation: false,
            method_is_safe: true,
        }
    }

    /// Same-site entre iniciador e alvo (domínio registrável igual).
    pub fn same_site(&self) -> bool {
        match self.initiator_host {
            Some(initiator) => same_site(initiator, self.target_host),
            None => false,
        }
    }
}

struct Cookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    /// `None` = cookie de sessão (morre com o jar).
    expires_at: Option<i64>,
    /// CHIPS: site iniciador (domínio registrável) da partição.
    partition: Option<String>,
    /// Ordem de criação (desempate do header e despejo).
    creation_seq: u64,
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Valor nunca em Debug/log.
        f.debug_struct("Cookie")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .finish_non_exhaustive()
    }
}

/// Jar de cookies de uma origem de mini app. Ver o cabeçalho do módulo.
#[derive(Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
    next_seq: u64,
}

impl std::fmt::Debug for CookieJar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CookieJar({} cookies)", self.cookies.len())
    }
}

/// Jar compartilhado entre fetch/WS/SSE da mesma página (threads).
pub type SharedCookieJar = Arc<Mutex<CookieJar>>;

pub fn shared_cookie_jar() -> SharedCookieJar {
    Arc::new(Mutex::new(CookieJar::new()))
}

/// Trava o jar tolerando poison (uma thread que panica não pode
/// derrubar a rede da página inteira).
pub(crate) fn lock_jar(jar: &SharedCookieJar) -> MutexGuard<'_, CookieJar> {
    match jar.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Agora em segundos Unix (relógio do sistema; testes injetam `now`).
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&mut self, now: i64) -> usize {
        self.purge_expired(now);
        self.cookies.len()
    }

    pub fn is_empty(&mut self, now: i64) -> bool {
        self.len(now) == 0
    }

    pub fn clear_all(&mut self) {
        self.cookies.clear();
    }

    /// Apaga só cookies de sessão (fechar o mini app).
    pub fn clear_session_cookies(&mut self) {
        self.cookies.retain(|c| c.expires_at.is_some());
    }

    /// Apaga tudo de um domínio (logout/limpeza pedida pelo host).
    pub fn clear_for_domain(&mut self, domain: &str) {
        let domain = domain.trim_start_matches('.').to_ascii_lowercase();
        self.cookies
            .retain(|c| c.domain != domain && !c.domain.ends_with(&format!(".{domain}")));
    }

    pub fn purge_expired(&mut self, now: i64) {
        self.cookies
            .retain(|c| c.expires_at.map(|exp| exp > now).unwrap_or(true));
    }

    /// Guarda um `Set-Cookie` vindo da rede. `false` = recusado
    /// (inválido, domínio que não casa, prefixo violado, expirado —
    /// neste último caso apaga o cookie existente de mesmo nome).
    pub fn store_set_cookie(
        &mut self,
        ctx: &CookieRequestContext<'_>,
        header: &str,
        now: i64,
    ) -> bool {
        self.store(ctx, header, now, false)
    }

    /// Guarda todos os `Set-Cookie` de uma resposta; devolve quantos
    /// foram aceitos (apagar via expiração não conta).
    pub fn store_set_cookies(
        &mut self,
        ctx: &CookieRequestContext<'_>,
        headers: &[String],
        now: i64,
    ) -> usize {
        headers
            .iter()
            .filter(|h| self.store_set_cookie(ctx, h, now))
            .count()
    }

    /// `document.cookie = "..."` do JS: mesma validação, mas a API
    /// não-HTTP não pode criar `HttpOnly` (atributo presente recusa o
    /// cookie, RFC 6265bis) e o iniciador é a própria página.
    pub fn set_document_cookie(
        &mut self,
        ctx: &CookieRequestContext<'_>,
        header: &str,
        now: i64,
    ) -> bool {
        self.store(ctx, header, now, true)
    }

    fn store(
        &mut self,
        ctx: &CookieRequestContext<'_>,
        header: &str,
        now: i64,
        from_document: bool,
    ) -> bool {
        if header.len() > MAX_SET_COOKIE_BYTES || !host_allows_cookies(ctx.target_host) {
            return false;
        }
        let Some(parsed) = parse_set_cookie(header) else {
            return false;
        };
        if from_document && parsed.http_only {
            return false;
        }
        let host = ctx.target_host.trim_end_matches('.').to_ascii_lowercase();
        // Domínio: host-only por padrão; Domain precisa casar o host.
        let (domain, host_only) = match &parsed.domain {
            None => (host.clone(), true),
            Some(raw) => {
                let domain = raw.trim_start_matches('.').to_ascii_lowercase();
                if domain.is_empty()
                    || is_ip_literal(&host)
                    || !domain_matches(&host, &domain)
                    || is_public_suffix(&domain)
                {
                    return false;
                }
                (domain, false)
            }
        };
        let path = match &parsed.path {
            Some(p) if p.starts_with('/') && !p.chars().any(|c| c.is_control()) => p.clone(),
            _ => default_path(ctx.target_path),
        };
        // Prefixos e combinações obrigatórias.
        let lower_name = parsed.name.to_ascii_lowercase();
        if lower_name.starts_with("__secure-") && !(parsed.secure && ctx.secure_transport) {
            return false;
        }
        if lower_name.starts_with("__host-")
            && !(parsed.secure && ctx.secure_transport && parsed.domain.is_none() && path == "/")
        {
            return false;
        }
        if parsed.same_site == SameSite::None && !parsed.secure {
            return false;
        }
        let partition = if parsed.partitioned {
            if !(parsed.secure && parsed.same_site == SameSite::None) {
                return false;
            }
            // Sem iniciador conhecido não há partição honesta.
            match ctx.initiator_host {
                Some(initiator) => Some(registrable_domain(initiator)),
                None => return false,
            }
        } else {
            None
        };
        // Contexto inseguro não cria Secure nem sobrescreve Secure.
        if !ctx.secure_transport && parsed.secure {
            return false;
        }
        self.purge_expired(now);
        let existing = self.cookies.iter().position(|c| {
            c.name == parsed.name
                && c.domain == domain
                && c.path == path
                && c.partition == partition
        });
        if !ctx.secure_transport {
            if let Some(idx) = existing {
                if self.cookies[idx].secure {
                    return false;
                }
            }
        }
        // Expiração: Max-Age vence Expires; passado apaga e não guarda.
        let expires_at = match parsed.max_age {
            Some(max_age) => Some(now.saturating_add(max_age)),
            None => parsed.expires,
        };
        if let Some(exp) = expires_at {
            if exp <= now {
                if let Some(idx) = existing {
                    self.cookies.remove(idx);
                }
                return false;
            }
        }
        let expires_at =
            expires_at.map(|exp| exp.min(now.saturating_add(MAX_COOKIE_LIFETIME_SECS)));
        let creation_seq = match existing {
            Some(idx) => {
                let seq = self.cookies[idx].creation_seq;
                self.cookies.remove(idx);
                seq
            }
            None => {
                self.next_seq = self.next_seq.wrapping_add(1);
                self.next_seq
            }
        };
        self.cookies.push(Cookie {
            name: parsed.name,
            value: parsed.value,
            domain: domain.clone(),
            host_only,
            path,
            secure: parsed.secure,
            http_only: parsed.http_only,
            same_site: parsed.same_site,
            expires_at,
            partition,
            creation_seq,
        });
        self.enforce_caps(&domain);
        true
    }

    fn enforce_caps(&mut self, domain: &str) {
        // Por domínio, depois total: despeja o mais antigo (nunca o
        // recém-chegado, que é o último da lista).
        while self.cookies.iter().filter(|c| c.domain == domain).count() > MAX_COOKIES_PER_DOMAIN {
            let Some(idx) = self
                .cookies
                .iter()
                .enumerate()
                .filter(|(_, c)| c.domain == domain)
                .min_by_key(|(_, c)| c.creation_seq)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.cookies.remove(idx);
        }
        while self.cookies.len() > MAX_COOKIES_TOTAL {
            let Some(idx) = self
                .cookies
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.creation_seq)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.cookies.remove(idx);
        }
    }

    /// Header `Cookie:` para o socket. **Nunca** entregar ao JS nem
    /// logar. `None` = nenhum cookie aplicável (não mandar o header).
    pub fn cookie_header(&mut self, ctx: &CookieRequestContext<'_>, now: i64) -> Option<String> {
        let pairs = self.matching(ctx, now, true);
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    /// `document.cookie` da página: só cookies sem `HttpOnly`, no
    /// contexto da própria página (same-site por definição).
    pub fn document_cookie(&mut self, ctx: &CookieRequestContext<'_>, now: i64) -> String {
        self.matching(ctx, now, false).join("; ")
    }

    fn matching(
        &mut self,
        ctx: &CookieRequestContext<'_>,
        now: i64,
        for_network: bool,
    ) -> Vec<String> {
        self.purge_expired(now);
        if !host_allows_cookies(ctx.target_host) {
            return Vec::new();
        }
        let host = ctx.target_host.trim_end_matches('.').to_ascii_lowercase();
        let request_path = if ctx.target_path.is_empty() {
            "/"
        } else {
            ctx.target_path
        };
        let same_site = ctx.same_site();
        let initiator_site = ctx.initiator_host.map(registrable_domain);
        let mut hits: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| {
                if !for_network && c.http_only {
                    return false;
                }
                let domain_ok = if c.host_only {
                    host == c.domain
                } else {
                    domain_matches(&host, &c.domain)
                };
                if !domain_ok || !path_matches(request_path, &c.path) {
                    return false;
                }
                if c.secure && !ctx.secure_transport {
                    return false;
                }
                if let Some(partition) = &c.partition {
                    if initiator_site.as_deref() != Some(partition.as_str()) {
                        return false;
                    }
                }
                if !same_site {
                    match c.same_site {
                        SameSite::Strict => return false,
                        SameSite::Lax => {
                            if !(ctx.top_level_navigation && ctx.method_is_safe) {
                                return false;
                            }
                        }
                        SameSite::None => {}
                    }
                }
                true
            })
            .collect();
        // RFC: path mais longo primeiro; empate, criação mais antiga.
        hits.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then(a.creation_seq.cmp(&b.creation_seq))
        });
        hits.iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Parse de Set-Cookie
// ---------------------------------------------------------------------------

struct ParsedSetCookie {
    name: String,
    value: String,
    domain: Option<String>,
    path: Option<String>,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    max_age: Option<i64>,
    expires: Option<i64>,
    partitioned: bool,
}

fn parse_set_cookie(header: &str) -> Option<ParsedSetCookie> {
    let mut parts = header.split(';');
    let first = parts.next()?.trim();
    let (name, value) = first.split_once('=')?;
    let name = name.trim();
    let mut value = value.trim();
    if name.is_empty()
        || name.len() + value.len() + 1 > MAX_COOKIE_PAIR_BYTES
        || !name.bytes().all(is_token_byte)
    {
        return None;
    }
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value = &value[1..value.len() - 1];
    }
    // Valor: sem controles, espaço ou ';' (o split já tirou o ';').
    if value
        .chars()
        .any(|c| c.is_control() || c == ' ' || c == '"' || c == '\\' || c == ',')
    {
        return None;
    }
    let mut parsed = ParsedSetCookie {
        name: name.to_string(),
        value: value.to_string(),
        domain: None,
        path: None,
        secure: false,
        http_only: false,
        same_site: SameSite::Lax,
        max_age: None,
        expires: None,
        partitioned: false,
    };
    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (key, val) = match attr.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), Some(v.trim())),
            None => (attr.to_ascii_lowercase(), None),
        };
        match (key.as_str(), val) {
            ("domain", Some(v)) if !v.is_empty() => parsed.domain = Some(v.to_string()),
            ("path", Some(v)) => parsed.path = Some(v.to_string()),
            ("secure", _) => parsed.secure = true,
            ("httponly", _) => parsed.http_only = true,
            ("partitioned", _) => parsed.partitioned = true,
            ("samesite", Some(v)) => {
                parsed.same_site = match v.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "lax" => SameSite::Lax,
                    "none" => SameSite::None,
                    // Valor inválido: ignora o atributo (fica o default).
                    _ => SameSite::Lax,
                };
            }
            ("max-age", Some(v)) => {
                if let Ok(max_age) = v.parse::<i64>() {
                    parsed.max_age = Some(max_age);
                }
            }
            ("expires", Some(v)) => {
                if let Some(exp) = parse_cookie_date(v) {
                    parsed.expires = Some(exp);
                }
            }
            _ => {} // atributo desconhecido: ignora (RFC)
        }
    }
    Some(parsed)
}

fn is_token_byte(b: u8) -> bool {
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
}

/// Data de cookie (RFC 6265 §5.1.1): aceita IMF-fixdate, RFC 850 e
/// asctime pelo algoritmo de tokens da RFC. Devolve segundos Unix.
pub fn parse_cookie_date(raw: &str) -> Option<i64> {
    let mut day: Option<i64> = None;
    let mut month: Option<i64> = None;
    let mut year: Option<i64> = None;
    let mut time: Option<(i64, i64, i64)> = None;
    // Delimitadores da RFC 6265 §5.1.1: tudo que não é alfanumérico
    // nem ':' (o ':' fica para o token de hora).
    for token in raw.split(|c: char| !c.is_ascii_alphanumeric() && c != ':') {
        if token.is_empty() {
            continue;
        }
        if time.is_none() {
            if let Some(parsed) = parse_time_token(token) {
                time = Some(parsed);
                continue;
            }
        }
        if day.is_none() {
            if let Ok(d) = token.parse::<i64>() {
                if (1..=31).contains(&d) && token.len() <= 2 {
                    day = Some(d);
                    continue;
                }
            }
        }
        if month.is_none() {
            if let Some(m) = month_number(token) {
                month = Some(m);
                continue;
            }
        }
        if year.is_none() {
            if let Ok(y) = token.parse::<i64>() {
                if token.len() == 2 {
                    year = Some(if y >= 70 { 1900 + y } else { 2000 + y });
                    continue;
                }
                if token.len() == 4 {
                    year = Some(y);
                    continue;
                }
            }
        }
    }
    let (day, month, year, (hh, mm, ss)) = (day?, month?, year?, time?);
    if !(1601..=9999).contains(&year) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss.min(59))
}

fn parse_time_token(token: &str) -> Option<(i64, i64, i64)> {
    let mut it = token.split(':');
    let hh: i64 = it.next()?.parse().ok()?;
    let mm: i64 = it.next()?.parse().ok()?;
    let ss: i64 = it.next()?.parse().ok()?;
    if it.next().is_some() || hh < 0 || mm < 0 || ss < 0 {
        return None;
    }
    Some((hh, mm, ss))
}

fn month_number(token: &str) -> Option<i64> {
    let prefix: String = token
        .chars()
        .take(3)
        .collect::<String>()
        .to_ascii_lowercase();
    match prefix.as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Dias desde 1970-01-01 (algoritmo civil de Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// Domínio / site / path
// ---------------------------------------------------------------------------

fn is_ip_literal(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

/// Host pode ter cookie? Local/privado nunca (defesa em profundidade;
/// o anti-SSRF de rede continua sendo de `websocket.rs`).
pub fn host_allows_cookies(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return crate::websocket::is_public_ip(ip);
    }
    !(host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host.ends_with(".lan")
        || host.ends_with(".intranet")
        || host.ends_with(".corp"))
        && host.contains('.')
}

/// `host` casa o domínio do cookie (igual ou subdomínio).
pub fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .map(|prefix| prefix.ends_with('.'))
            .unwrap_or(false)
}

/// Sufixos públicos multi-rótulo e privados mais comuns (sem PSL
/// completa — limite declarado no cabeçalho).
const MULTI_LABEL_SUFFIXES: &[&str] = &[
    "ac.uk",
    "appspot.com",
    "blogspot.com",
    "co.jp",
    "co.kr",
    "co.nz",
    "co.uk",
    "co.za",
    "com.ar",
    "com.au",
    "com.br",
    "com.cn",
    "com.co",
    "com.mx",
    "com.pe",
    "com.pl",
    "com.ru",
    "com.tr",
    "com.tw",
    "com.ua",
    "com.ve",
    "firebaseapp.com",
    "github.io",
    "gitlab.io",
    "gov.br",
    "herokuapp.com",
    "net.br",
    "netlify.app",
    "org.br",
    "org.uk",
    "pages.dev",
    "s3.amazonaws.com",
    "vercel.app",
    "web.app",
    "wordpress.com",
    "workers.dev",
];

pub fn is_public_suffix(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() < 2
        || labels.iter().any(|l| l.is_empty())
        || MULTI_LABEL_SUFFIXES.contains(&domain)
}

/// Domínio registrável (eTLD+1 aproximado) para cálculo de site.
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if is_ip_literal(&host) {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() <= 2 {
        return host;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTI_LABEL_SUFFIXES.contains(&last_two.as_str()) {
        format!("{}.{}", labels[labels.len() - 3], last_two)
    } else {
        last_two
    }
}

/// Same-site: mesmo domínio registrável (IP só igual a si mesmo).
pub fn same_site(a: &str, b: &str) -> bool {
    registrable_domain(a) == registrable_domain(b)
}

/// Default-path da RFC 6265 a partir do path da requisição.
pub fn default_path(request_path: &str) -> String {
    if !request_path.starts_with('/') {
        return "/".to_string();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => request_path[..idx].to_string(),
    }
}

/// Path-match da RFC 6265.
pub fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/')
        || request_path
            .as_bytes()
            .get(cookie_path.len())
            .map(|b| *b == b'/')
            .unwrap_or(false)
}

/// Host de uma origem `https://host[:porta]` (sem path). `None` se
/// não for exatamente isso.
pub fn origin_host(origin: &str) -> Option<String> {
    let rest = origin.strip_prefix("https://")?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return None;
    }
    let host = rest.split(':').next().unwrap_or_default();
    if host.is_empty() {
        None
    } else {
        Some(host.trim_end_matches('.').to_ascii_lowercase())
    }
}

/// Path sem query de um `path?query`.
pub fn path_of(path_and_query: &str) -> &str {
    let path = path_and_query.split('?').next().unwrap_or("/");
    if path.is_empty() {
        "/"
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000; // 2027-01-15 aprox.

    fn ctx<'a>(
        host: &'a str,
        path: &'a str,
        initiator: Option<&'a str>,
    ) -> CookieRequestContext<'a> {
        CookieRequestContext::subresource(host, path, initiator)
    }

    #[test]
    fn host_only_domain_e_path() {
        let mut jar = CookieJar::new();
        // Host-only: só o host exato recebe.
        assert!(jar.store_set_cookie(
            &ctx("app.exemplo.com", "/conta/login", Some("app.exemplo.com")),
            "sess=abc; Path=/; HttpOnly; Secure",
            NOW
        ));
        assert_eq!(
            jar.cookie_header(
                &ctx("app.exemplo.com", "/api", Some("app.exemplo.com")),
                NOW
            ),
            Some("sess=abc".to_string())
        );
        assert_eq!(
            jar.cookie_header(
                &ctx("outro.exemplo.com", "/api", Some("outro.exemplo.com")),
                NOW
            ),
            None
        );
        // Domain=exemplo.com: subdomínios recebem; Domain alheio não.
        assert!(jar.store_set_cookie(
            &ctx("app.exemplo.com", "/", Some("app.exemplo.com")),
            "tema=dark; Domain=.exemplo.com; Path=/",
            NOW
        ));
        assert!(!jar.store_set_cookie(
            &ctx("app.exemplo.com", "/", Some("app.exemplo.com")),
            "roubo=1; Domain=outro.com; Path=/",
            NOW
        ));
        assert!(!jar.store_set_cookie(
            &ctx("app.exemplo.com", "/", Some("app.exemplo.com")),
            "roubo=1; Domain=com; Path=/",
            NOW
        ));
        assert!(!jar.store_set_cookie(
            &ctx("x.github.io", "/", Some("x.github.io")),
            "roubo=1; Domain=github.io; Path=/",
            NOW
        ));
        let header = jar
            .cookie_header(
                &ctx("outro.exemplo.com", "/", Some("outro.exemplo.com")),
                NOW,
            )
            .expect("header");
        assert_eq!(header, "tema=dark");
        // Path: /conta não vai para /api nem /contabilidade.
        assert!(jar.store_set_cookie(
            &ctx("app.exemplo.com", "/conta/login", Some("app.exemplo.com")),
            "escopo=1",
            NOW
        ));
        assert!(jar
            .cookie_header(
                &ctx("app.exemplo.com", "/conta/dados", Some("app.exemplo.com")),
                NOW
            )
            .expect("path ok")
            .contains("escopo=1"));
        assert!(!jar
            .cookie_header(
                &ctx("app.exemplo.com", "/contabilidade", Some("app.exemplo.com")),
                NOW
            )
            .expect("path fora")
            .contains("escopo=1"));
    }

    #[test]
    fn samesite_secure_httponly_e_document() {
        let mut jar = CookieJar::new();
        for header in [
            "lax=1; Path=/; Secure",
            "strict=1; Path=/; Secure; SameSite=Strict",
            "none=1; Path=/; Secure; SameSite=None",
            "segredo=1; Path=/; Secure; HttpOnly; SameSite=None",
        ] {
            assert!(jar.store_set_cookie(
                &ctx("api.exemplo.com", "/", Some("api.exemplo.com")),
                header,
                NOW
            ));
        }
        // Cross-site (fetch/WS/SSE): só SameSite=None vai.
        let cross = jar
            .cookie_header(&ctx("api.exemplo.com", "/", Some("outro-site.com")), NOW)
            .expect("cross");
        assert!(cross.contains("none=1") && cross.contains("segredo=1"));
        assert!(!cross.contains("lax=1") && !cross.contains("strict=1"));
        // Same-site (subdomínio): tudo vai.
        let same = jar
            .cookie_header(&ctx("api.exemplo.com", "/", Some("app.exemplo.com")), NOW)
            .expect("same");
        for name in ["lax=1", "strict=1", "none=1", "segredo=1"] {
            assert!(same.contains(name), "{name} em {same}");
        }
        // Sem iniciador conhecido: conservador (cross-site).
        let anon = jar
            .cookie_header(&ctx("api.exemplo.com", "/", None), NOW)
            .expect("anon");
        assert!(!anon.contains("lax=1"));
        // document.cookie: HttpOnly nunca aparece.
        let doc = jar.document_cookie(&ctx("api.exemplo.com", "/", Some("api.exemplo.com")), NOW);
        assert!(!doc.contains("segredo"), "HttpOnly vazou: {doc}");
        assert!(doc.contains("lax=1"));
        // SameSite=None sem Secure é recusado.
        assert!(!jar.store_set_cookie(
            &ctx("api.exemplo.com", "/", Some("api.exemplo.com")),
            "inseguro=1; Path=/; SameSite=None",
            NOW
        ));
        // Secure não vai em transporte inseguro.
        let mut insecure = ctx("api.exemplo.com", "/", Some("api.exemplo.com"));
        insecure.secure_transport = false;
        assert_eq!(jar.cookie_header(&insecure, NOW), None);
    }

    #[test]
    fn expiracao_max_age_e_apagar() {
        let mut jar = CookieJar::new();
        let c = ctx("exemplo.com", "/", Some("exemplo.com"));
        assert!(jar.store_set_cookie(&c, "a=1; Path=/; Max-Age=60", NOW));
        assert!(jar.cookie_header(&c, NOW + 59).is_some());
        assert!(jar.cookie_header(&c, NOW + 60).is_none());
        // Max-Age vence Expires no passado.
        assert!(jar.store_set_cookie(
            &c,
            "b=1; Path=/; Max-Age=3600; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            NOW
        ));
        assert!(jar.cookie_header(&c, NOW).expect("b").contains("b=1"));
        // Max-Age=0 apaga o existente.
        assert!(!jar.store_set_cookie(&c, "b=; Path=/; Max-Age=0", NOW));
        assert!(!jar
            .cookie_header(&c, NOW)
            .map(|h| h.contains("b="))
            .unwrap_or(false));
        // Expires futuro (IMF-fixdate) e teto de 400 dias.
        assert!(jar.store_set_cookie(
            &c,
            "c=1; Path=/; Expires=Wed, 21 Oct 2099 07:28:00 GMT",
            NOW
        ));
        assert!(jar
            .cookie_header(&c, NOW + MAX_COOKIE_LIFETIME_SECS - 1)
            .expect("c vivo")
            .contains("c=1"));
        assert!(jar
            .cookie_header(&c, NOW + MAX_COOKIE_LIFETIME_SECS + 1)
            .is_none());
        // Sessão morre no clear_session, persistente fica.
        assert!(jar.store_set_cookie(&c, "sessao=1; Path=/", NOW));
        assert!(jar.store_set_cookie(&c, "fixo=1; Path=/; Max-Age=99999", NOW));
        jar.clear_session_cookies();
        let header = jar.cookie_header(&c, NOW).expect("fixo");
        assert!(header.contains("fixo=1") && !header.contains("sessao=1"));
    }

    #[test]
    fn prefixos_tossing_e_document_httponly() {
        let mut jar = CookieJar::new();
        let c = ctx("exemplo.com", "/", Some("exemplo.com"));
        assert!(jar.store_set_cookie(&c, "__Host-sess=1; Path=/; Secure", NOW));
        assert!(!jar.store_set_cookie(&c, "__Host-ruim=1; Path=/app; Secure", NOW));
        assert!(!jar.store_set_cookie(
            &c,
            "__Host-ruim=1; Path=/; Secure; Domain=exemplo.com",
            NOW
        ));
        assert!(!jar.store_set_cookie(&c, "__Secure-ruim=1; Path=/", NOW));
        assert!(jar.store_set_cookie(&c, "__Secure-ok=1; Path=/; Secure", NOW));
        // Contexto inseguro não sobrescreve cookie Secure (tossing).
        let mut insecure = c;
        insecure.secure_transport = false;
        assert!(!jar.store_set_cookie(&insecure, "__Secure-ok=roubado; Path=/", NOW));
        assert!(jar
            .cookie_header(&c, NOW)
            .expect("intacto")
            .contains("__Secure-ok=1"));
        // document.cookie não cria HttpOnly.
        assert!(!jar.set_document_cookie(&c, "js=1; Path=/; HttpOnly", NOW));
        assert!(jar.set_document_cookie(&c, "js=1; Path=/", NOW));
        assert!(jar.document_cookie(&c, NOW).contains("js=1"));
    }

    #[test]
    fn partitioned_e_caps_e_hosts_locais() {
        let mut jar = CookieJar::new();
        let alvo = "tracker.exemplo.net";
        assert!(jar.store_set_cookie(
            &ctx(alvo, "/", Some("loja.com.br")),
            "p=1; Path=/; Secure; SameSite=None; Partitioned",
            NOW
        ));
        // Mesma partição (mesmo site iniciador): vai. Outra: não.
        assert!(jar
            .cookie_header(&ctx(alvo, "/", Some("www.loja.com.br")), NOW)
            .expect("partição certa")
            .contains("p=1"));
        assert!(jar
            .cookie_header(&ctx(alvo, "/", Some("outra.com")), NOW)
            .is_none());
        // Partitioned sem None/Secure recusa.
        assert!(!jar.store_set_cookie(
            &ctx(alvo, "/", Some("loja.com.br")),
            "p2=1; Path=/; Secure; Partitioned",
            NOW
        ));
        // Host local/privado não guarda nem recebe.
        for host in [
            "localhost",
            "api.local",
            "127.0.0.1",
            "192.168.0.1",
            "169.254.169.254",
        ] {
            assert!(!jar.store_set_cookie(&ctx(host, "/", Some(host)), "x=1; Path=/", NOW));
            assert!(jar
                .cookie_header(&ctx(host, "/", Some(host)), NOW)
                .is_none());
        }
        // Caps por domínio despejam o mais antigo.
        let mut jar = CookieJar::new();
        let c = ctx("exemplo.com", "/", Some("exemplo.com"));
        for i in 0..(MAX_COOKIES_PER_DOMAIN + 5) {
            assert!(jar.store_set_cookie(&c, &format!("c{i}={i}; Path=/"), NOW));
        }
        assert_eq!(jar.len(NOW), MAX_COOKIES_PER_DOMAIN);
        let header = jar.cookie_header(&c, NOW).expect("header");
        assert!(!header.contains("c0="));
        assert!(header.contains(&format!("c{}=", MAX_COOKIES_PER_DOMAIN + 4)));
        // Nome/valor inválidos recusados sem panic.
        for bad in ["", "sem-igual", "a b=1", "a=1 2", "=1", "a=1; Domain="] {
            let _ = jar.store_set_cookie(&c, bad, NOW);
        }
        assert!(!jar.store_set_cookie(&c, "a b=1; Path=/", NOW));
    }

    #[test]
    fn datas_e_site() {
        assert_eq!(
            parse_cookie_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(parse_cookie_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        // RFC 850 com ano de 2 dígitos.
        assert_eq!(
            parse_cookie_date("Wednesday, 21-Oct-15 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(parse_cookie_date("lixo"), None);
        assert_eq!(parse_cookie_date("Wed, 99 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(registrable_domain("www.loja.com.br"), "loja.com.br");
        assert_eq!(registrable_domain("app.exemplo.com"), "exemplo.com");
        assert!(same_site("app.exemplo.com", "api.exemplo.com"));
        assert!(!same_site("exemplo.com", "exemplo.com.br"));
        assert!(!same_site("a.github.io", "b.github.io"));
        assert_eq!(
            origin_host("https://app.exemplo.com:8443").as_deref(),
            Some("app.exemplo.com")
        );
        assert_eq!(origin_host("https://app.exemplo.com/caminho"), None);
        assert_eq!(
            CredentialsMode::parse("include"),
            Some(CredentialsMode::Include)
        );
        assert_eq!(CredentialsMode::parse("talvez"), None);
        assert!(!CredentialsMode::Omit.allows(true));
        assert!(CredentialsMode::SameOrigin.allows(true));
        assert!(!CredentialsMode::SameOrigin.allows(false));
        assert!(CredentialsMode::Include.allows(false));
        // Debug nunca mostra valor.
        let mut jar = CookieJar::new();
        let c = ctx("exemplo.com", "/", Some("exemplo.com"));
        assert!(jar.store_set_cookie(&c, "token=super-secreto; Path=/; HttpOnly", NOW));
        assert!(!format!("{jar:?}").contains("super-secreto"));
        assert!(!format!("{:?}", jar.cookies[0]).contains("super-secreto"));
    }
}

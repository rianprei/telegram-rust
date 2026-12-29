//! Login por QR de verdade (MTProto `auth.exportLoginToken` /
//! `auth.importLoginToken`), sem conta real nos testes.
//!
//! Fluxo (documentação pública do protocolo QR do Telegram):
//! 1. `exportLoginToken(api_id, api_hash, except_ids=[])` devolve
//!    `auth.loginToken{expires, token}` — o QR codifica
//!    `tg://login?token=<base64url sem padding do token>`.
//! 2. Aceite é detectado por polling de `exportLoginToken` (a sessão
//!    ainda não autorizada não tem stream de updates confiável no
//!    grammers; `updateLoginToken` exigiria esse stream). Enquanto
//!    ninguém aceita, o servidor devolve um `loginToken` (o mesmo ou
//!    um renovado perto do `expires`); ao aceitar, devolve
//!    `loginTokenSuccess` ou `loginTokenMigrateTo{dc_id, token}`.
//! 3. `loginTokenMigrateTo`: chamar `importLoginToken(token)` **no DC
//!    indicado**; a resposta é de novo um `auth.LoginToken`
//!    (sucesso, novo token ou outra migração, com teto).
//! 4. Conta com 2FA: export/import pode falhar com
//!    `SESSION_PASSWORD_NEEDED`; aí o fluxo cai na etapa de senha já
//!    existente (`account.getPassword` + `auth.checkPassword` via
//!    `PasswordToken` do grammers).
//!
//! Este módulo é puro/testável: builders TL, parsing da resposta,
//! máquina de polling/refresh/backoff e a matriz do QR (crate
//! `qrcode`, Rust puro, sem C). Quem faz rede é o `service`.

use std::time::Duration;

use grammers_client::tl;

/// Intervalo base do polling de aceite.
pub const QR_POLL_INTERVAL: Duration = Duration::from_millis(3_000);
/// Renova o token um pouco antes do `expires` do servidor.
pub const QR_REFRESH_MARGIN_SECS: i64 = 2;
/// Teto de migrações de DC encadeadas num único aceite.
pub const QR_MAX_MIGRATIONS: u32 = 3;
/// Teto de erros transitórios seguidos antes de desistir (a UI pode
/// reiniciar). Flood-wait não conta: só agenda o próximo poll.
pub const QR_MAX_CONSECUTIVE_ERRORS: u32 = 8;

/// `auth.exportLoginToken` cru. `except_ids` são contas já logadas
/// que não devem ser oferecidas no aceite (sessão nova = vazio).
pub fn build_export_login_token(
    api_id: i32,
    api_hash: impl Into<String>,
    except_ids: Vec<i64>,
) -> tl::functions::auth::ExportLoginToken {
    tl::functions::auth::ExportLoginToken {
        api_id,
        api_hash: api_hash.into(),
        except_ids,
    }
}

/// `auth.importLoginToken` cru (chamar no DC do `loginTokenMigrateTo`).
pub fn build_import_login_token(token: Vec<u8>) -> tl::functions::auth::ImportLoginToken {
    tl::functions::auth::ImportLoginToken { token }
}

/// Base64url sem padding (alfabeto `-_`), como o `tg://login` espera.
pub fn base64url_no_pad(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

/// URL que o QR codifica. O token é segredo de login: nunca logar.
pub fn qr_login_url(token: &[u8]) -> String {
    format!("tg://login?token={}", base64url_no_pad(token))
}

/// Matriz de módulos do QR pronta p/ a UI pintar (sem quiet zone;
/// quem pinta adiciona a margem branca).
#[derive(Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    /// Linha a linha, `true` = módulo escuro. `len == size * size`.
    pub modules: Vec<bool>,
}

impl std::fmt::Debug for QrMatrix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A matriz codifica o token: Debug não despeja os módulos.
        write!(f, "QrMatrix {{ size: {} }}", self.size)
    }
}

impl QrMatrix {
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.size
            && y < self.size
            && self
                .modules
                .get(y * self.size + x)
                .copied()
                .unwrap_or(false)
    }
}

/// Codifica a URL `tg://login?...` em QR (correção M, igual ao
/// cliente oficial). Erro só se a URL não couber num QR.
pub fn encode_qr(url: &str) -> Result<QrMatrix, String> {
    let code = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| format!("gerar QR: {e}"))?;
    let size = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect::<Vec<_>>();
    if modules.len() != size * size {
        return Err("gerar QR: matriz inconsistente".into());
    }
    Ok(QrMatrix { size, modules })
}

/// Quem acabou de logar (do `auth.Authorization` do sucesso).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrAuthorizedUser {
    pub user_id: i64,
    pub access_hash: Option<i64>,
    pub bot: bool,
    pub name: String,
}

/// Um passo interpretado de `auth.LoginToken`.
#[derive(Clone, PartialEq, Eq)]
pub enum QrLoginStep {
    /// Token p/ mostrar no QR (novo ou renovado).
    Token { expires: i32, token: Vec<u8> },
    /// Aceito, mas a conta mora noutro DC: importar lá.
    MigrateTo { dc_id: i32, token: Vec<u8> },
    /// Logado.
    Success(QrAuthorizedUser),
    /// Servidor pede cadastro no app oficial (não acontece p/ conta
    /// existente escaneando; tratado como erro honesto).
    SignUpRequired,
}

impl std::fmt::Debug for QrLoginStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Token { expires, .. } => {
                write!(f, "Token {{ expires: {expires}, token: <redacted> }}")
            }
            Self::MigrateTo { dc_id, .. } => {
                write!(f, "MigrateTo {{ dc_id: {dc_id}, token: <redacted> }}")
            }
            Self::Success(user) => write!(f, "Success({user:?})"),
            Self::SignUpRequired => write!(f, "SignUpRequired"),
        }
    }
}

fn user_from_tl(user: &tl::enums::User) -> QrAuthorizedUser {
    match user {
        tl::enums::User::User(u) => {
            let name = [u.first_name.as_deref(), u.last_name.as_deref()]
                .into_iter()
                .flatten()
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            QrAuthorizedUser {
                user_id: u.id,
                access_hash: u.access_hash,
                bot: u.bot,
                name: if name.is_empty() {
                    u.username.clone().unwrap_or_default()
                } else {
                    name
                },
            }
        }
        tl::enums::User::Empty(u) => QrAuthorizedUser {
            user_id: u.id,
            access_hash: None,
            bot: false,
            name: String::new(),
        },
    }
}

/// `auth.LoginToken` cru → passo do fluxo. Puro.
pub fn step_from_tl(result: tl::enums::auth::LoginToken) -> QrLoginStep {
    match result {
        tl::enums::auth::LoginToken::Token(t) => QrLoginStep::Token {
            expires: t.expires,
            token: t.token,
        },
        tl::enums::auth::LoginToken::MigrateTo(m) => QrLoginStep::MigrateTo {
            dc_id: m.dc_id,
            token: m.token,
        },
        tl::enums::auth::LoginToken::Success(s) => match s.authorization {
            tl::enums::auth::Authorization::Authorization(a) => {
                QrLoginStep::Success(user_from_tl(&a.user))
            }
            tl::enums::auth::Authorization::SignUpRequired(_) => QrLoginStep::SignUpRequired,
        },
    }
}

/// Classificação de erro RPC do export/import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrRpcError {
    /// Conta com 2FA: cair na etapa de senha.
    PasswordNeeded,
    /// `FLOOD_WAIT_<n>`: esperar `n` segundos e seguir o polling.
    FloodWait(u64),
    /// Token vencido/inválido: exportar um novo já.
    TokenExpired,
    /// Qualquer outro: backoff com teto de tentativas.
    Other,
}

/// Classifica pelo nome RPC (e valor, p/ flood). Puro.
pub fn classify_rpc_error(name: &str, value: Option<i64>) -> QrRpcError {
    if name == "SESSION_PASSWORD_NEEDED" {
        return QrRpcError::PasswordNeeded;
    }
    if let Some(rest) = name.strip_prefix("FLOOD_WAIT") {
        let secs = rest
            .trim_start_matches('_')
            .parse::<u64>()
            .ok()
            .or_else(|| value.and_then(|v| u64::try_from(v).ok()))
            .unwrap_or(30);
        return QrRpcError::FloodWait(secs.clamp(1, 3600));
    }
    if matches!(
        name,
        "AUTH_TOKEN_EXPIRED" | "AUTH_TOKEN_INVALID" | "LOGIN_TOKEN_EXPIRED"
    ) {
        return QrRpcError::TokenExpired;
    }
    QrRpcError::Other
}

/// Máquina de polling/refresh. Tempos em unix (segundos) p/ testar
/// sem relógio real; o service traduz p/ `Instant`.
#[derive(Clone, Debug, Default)]
pub struct QrPollState {
    token: Vec<u8>,
    expires: i64,
    pub consecutive_errors: u32,
    pub migrations: u32,
}

impl QrPollState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_token(&self) -> bool {
        !self.token.is_empty()
    }

    pub fn expires(&self) -> i64 {
        self.expires
    }

    /// Registra um `loginToken` recebido. Devolve `true` se a UI
    /// precisa repintar o QR (token mudou ou é o primeiro).
    pub fn on_token(&mut self, token: Vec<u8>, expires: i32) -> bool {
        let changed = token != self.token;
        self.token = token;
        self.expires = i64::from(expires);
        self.consecutive_errors = 0;
        changed
    }

    /// Quando fazer o próximo export: o polling de aceite, mas nunca
    /// depois do refresh do token (expires - margem). Sem token ou
    /// já vencido = agora.
    pub fn next_poll_delay(&self, now_unix: i64) -> Duration {
        if !self.has_token() {
            return Duration::ZERO;
        }
        let refresh_in = self.expires - QR_REFRESH_MARGIN_SECS - now_unix;
        if refresh_in <= 0 {
            return Duration::ZERO;
        }
        QR_POLL_INTERVAL.min(Duration::from_secs(refresh_in as u64))
    }

    /// Token atual vencido (ou na margem de refresh)?
    pub fn needs_refresh(&self, now_unix: i64) -> bool {
        !self.has_token() || now_unix >= self.expires - QR_REFRESH_MARGIN_SECS
    }

    /// Erro transitório: devolve o backoff, ou `None` se estourou o
    /// teto e o polling deve parar com erro p/ a UI.
    pub fn on_transient_error(&mut self) -> Option<Duration> {
        self.consecutive_errors += 1;
        if self.consecutive_errors > QR_MAX_CONSECUTIVE_ERRORS {
            return None;
        }
        // 3s, 6s, 12s, ... teto 30s.
        let secs = (3u64 << (self.consecutive_errors - 1).min(4)).min(30);
        Some(Duration::from_secs(secs))
    }

    /// Migração de DC: `false` se estourou o teto (loop do servidor).
    pub fn on_migration(&mut self) -> bool {
        self.migrations += 1;
        self.migrations <= QR_MAX_MIGRATIONS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_sem_padding() {
        assert_eq!(base64url_no_pad(b""), "");
        assert_eq!(base64url_no_pad(b"f"), "Zg");
        assert_eq!(base64url_no_pad(b"fo"), "Zm8");
        assert_eq!(base64url_no_pad(b"foo"), "Zm9v");
        // Bytes que no base64 comum viram +/ viram -_ aqui.
        assert_eq!(base64url_no_pad(&[0xfb, 0xff]), "-_8");
        assert_eq!(qr_login_url(b"foo"), "tg://login?token=Zm9v");
    }

    #[test]
    fn builders_tl() {
        let export = build_export_login_token(12345, "hash-fake", vec![7]);
        assert_eq!(export.api_id, 12345);
        assert_eq!(export.api_hash, "hash-fake");
        assert_eq!(export.except_ids, vec![7]);
        let import = build_import_login_token(vec![1, 2, 3]);
        assert_eq!(import.token, vec![1, 2, 3]);
    }

    fn fixture_user() -> tl::enums::User {
        // User mínimo via serde? Não: monta o struct cru com defaults
        // campo a campo a partir de um Empty não dá. Usamos o caminho
        // realista: Authorization com UserEmpty p/ o passo, e nome via
        // fixture completa abaixo só onde importa.
        tl::enums::User::Empty(tl::types::UserEmpty { id: 4242 })
    }

    #[test]
    fn passos_do_login_token() {
        assert_eq!(
            step_from_tl(tl::enums::auth::LoginToken::Token(
                tl::types::auth::LoginToken {
                    expires: 1_700_000_030,
                    token: vec![9, 9],
                }
            )),
            QrLoginStep::Token {
                expires: 1_700_000_030,
                token: vec![9, 9]
            }
        );
        assert_eq!(
            step_from_tl(tl::enums::auth::LoginToken::MigrateTo(
                tl::types::auth::LoginTokenMigrateTo {
                    dc_id: 4,
                    token: vec![1]
                }
            )),
            QrLoginStep::MigrateTo {
                dc_id: 4,
                token: vec![1]
            }
        );
        let success = step_from_tl(tl::enums::auth::LoginToken::Success(
            tl::types::auth::LoginTokenSuccess {
                authorization: tl::enums::auth::Authorization::Authorization(
                    tl::types::auth::Authorization {
                        setup_password_required: false,
                        otherwise_relogin_days: None,
                        tmp_sessions: None,
                        future_auth_token: None,
                        user: fixture_user(),
                    },
                ),
            },
        ));
        assert_eq!(
            success,
            QrLoginStep::Success(QrAuthorizedUser {
                user_id: 4242,
                access_hash: None,
                bot: false,
                name: String::new(),
            })
        );
    }

    #[test]
    fn classifica_erros_rpc() {
        assert_eq!(
            classify_rpc_error("SESSION_PASSWORD_NEEDED", None),
            QrRpcError::PasswordNeeded
        );
        assert_eq!(
            classify_rpc_error("FLOOD_WAIT_17", None),
            QrRpcError::FloodWait(17)
        );
        assert_eq!(
            classify_rpc_error("FLOOD_WAIT", Some(9)),
            QrRpcError::FloodWait(9)
        );
        assert_eq!(
            classify_rpc_error("AUTH_TOKEN_EXPIRED", None),
            QrRpcError::TokenExpired
        );
        assert_eq!(
            classify_rpc_error("API_ID_INVALID", None),
            QrRpcError::Other
        );
    }

    #[test]
    fn polling_refresh_e_backoff() {
        let mut state = QrPollState::new();
        assert_eq!(state.next_poll_delay(1000), Duration::ZERO);
        assert!(state.needs_refresh(1000));
        // Primeiro token repinta; mesmo token no poll seguinte, não.
        assert!(state.on_token(vec![1, 2], 1030));
        assert!(!state.on_token(vec![1, 2], 1030));
        assert!(state.on_token(vec![3, 4], 1060));
        // Poll de aceite a cada 3s, refresh na margem do expires.
        assert_eq!(state.next_poll_delay(1000), QR_POLL_INTERVAL);
        assert_eq!(state.next_poll_delay(1057), Duration::from_secs(1));
        assert_eq!(state.next_poll_delay(1058), Duration::ZERO);
        assert!(state.needs_refresh(1058));
        assert!(!state.needs_refresh(1050));
        // Backoff dobra até o teto e desiste após o limite.
        let mut delays = Vec::new();
        while let Some(d) = state.on_transient_error() {
            delays.push(d.as_secs());
        }
        assert_eq!(delays, vec![3, 6, 12, 24, 30, 30, 30, 30]);
        // Token novo zera o contador de erros.
        state.on_token(vec![5], 2000);
        assert_eq!(state.consecutive_errors, 0);
        // Migrações têm teto.
        let mut mig = QrPollState::new();
        assert!(mig.on_migration());
        assert!(mig.on_migration());
        assert!(mig.on_migration());
        assert!(!mig.on_migration());
    }

    #[test]
    fn matriz_qr_da_url_de_login() {
        let url = qr_login_url(&[7u8; 32]);
        let matrix = encode_qr(&url).expect("QR da URL de login");
        assert!(matrix.size >= 21 && (matrix.size - 17).is_multiple_of(4));
        assert_eq!(matrix.modules.len(), matrix.size * matrix.size);
        // Finder pattern do canto superior esquerdo: borda escura,
        // anel claro, centro 3x3 escuro.
        assert!(matrix.is_dark(0, 0) && matrix.is_dark(6, 0) && matrix.is_dark(0, 6));
        assert!(!matrix.is_dark(1, 1));
        assert!(matrix.is_dark(3, 3));
        // Fora da matriz = claro (quiet zone de quem pinta).
        assert!(!matrix.is_dark(matrix.size, 0));
        // Debug não vaza módulos/token.
        assert_eq!(
            format!("{matrix:?}"),
            format!("QrMatrix {{ size: {} }}", matrix.size)
        );
    }
}

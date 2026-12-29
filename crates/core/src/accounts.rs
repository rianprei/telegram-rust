//! Múltiplas contas: registro local de perfis + sessão por conta.
//!
//! O registro vive em `accounts.json` dentro do `data_dir()` (0600,
//! escrita atômica via [`crate::config::write_private`], como a sessão
//! e o config). Ele guarda só metadados de apresentação — `id`,
//! `label` e um `phone_hint` mascarado — nunca telefone completo,
//! código, senha ou auth key. A auth key de cada conta continua no
//! arquivo de sessão dela: `session-<id>.json` no mesmo diretório,
//! aberto pelo [`crate::session::FileSession`] como sempre.
//!
//! Migração: instalações antigas têm uma sessão única `session.json`.
//! Ao abrir um store sem nenhuma conta registrada e com esse arquivo
//! presente, ele é renomeado para `session-principal.json` e vira a
//! conta `principal` (ativa). Nada é sobrescrito: se o destino já
//! existir, a abertura falha com erro explícito e os dois arquivos
//! ficam intactos para o usuário resolver.
//!
//! Este módulo não é declarado em `lib.rs` ainda; a integração é
//! `pub mod accounts;` (e, se quiser, reexportar os tipos).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{data_dir, write_private};

/// Arquivo do registro de contas dentro do diretório de dados.
pub const ACCOUNTS_FILE: &str = "accounts.json";
/// Nome da sessão única das versões anteriores (pré-múltiplas-contas).
pub const LEGACY_SESSION_FILE: &str = "session.json";
/// Id da conta criada pela migração da sessão única.
pub const PRINCIPAL_ID: &str = "principal";
/// Rótulo inicial da conta migrada.
pub const PRINCIPAL_LABEL: &str = "Principal";

const STORE_VERSION: u32 = 1;
const MAX_LABEL_CHARS: usize = 64;
const MAX_ID_CHARS: usize = 48;

/// Uma conta conhecida localmente. `id` é a chave estável (entra no
/// nome do arquivo de sessão); `label` é só apresentação e pode mudar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfile {
    pub id: String,
    pub label: String,
    /// Telefone mascarado para a UI distinguir contas (ex.: `•••4321`).
    /// Nunca o número completo — ver [`phone_hint_from`].
    #[serde(default)]
    pub phone_hint: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    accounts: Vec<AccountProfile>,
    #[serde(default)]
    active_id: Option<String>,
}

fn default_version() -> u32 {
    STORE_VERSION
}

#[derive(Debug)]
pub enum AccountError {
    Io(std::io::Error),
    Json(serde_json::Error),
    /// Conta não registrada neste store.
    NotFound(String),
    /// Id fora do formato seguro (`[a-z0-9-]`, sem começar/terminar
    /// com `-`). Ids entram em nome de arquivo, então nada de `/`,
    /// `..` ou maiúsculas.
    InvalidId(String),
    DuplicateId(String),
    /// Rótulo vazio ou longo demais.
    InvalidLabel,
    /// `accounts.json` legível mas inconsistente (id duplicado,
    /// ativa inexistente, versão futura...). Nada é apagado.
    InvalidStore(String),
    /// Migração bloqueada: já existe `session-principal.json` ao lado
    /// do `session.json` legado. Nenhum dos dois foi tocado.
    LegacyConflict(PathBuf),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io das contas: {e}"),
            Self::Json(e) => write!(f, "json das contas: {e}"),
            Self::NotFound(id) => write!(f, "conta desconhecida: {id}"),
            Self::InvalidId(id) => write!(f, "id de conta inválido: {id:?}"),
            Self::DuplicateId(id) => write!(f, "já existe uma conta com id {id}"),
            Self::InvalidLabel => {
                write!(
                    f,
                    "rótulo da conta vazio ou com mais de {MAX_LABEL_CHARS} caracteres"
                )
            }
            Self::InvalidStore(msg) => write!(f, "registro de contas inconsistente: {msg}"),
            Self::LegacyConflict(path) => write!(
                f,
                "migração da sessão única bloqueada: {} já existe; nada foi movido",
                path.display()
            ),
        }
    }
}

impl std::error::Error for AccountError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Json(e) => Some(e),
            _ => None,
        }
    }
}

/// Nome do arquivo de sessão de uma conta: `session-<id>.json`.
/// Função pura; quem chama com id vindo de fora deve validar antes
/// (os métodos do [`AccountStore`] já validam).
pub fn session_file_name(id: &str) -> String {
    format!("session-{id}.json")
}

/// Mascara um telefone para exibição: só os 4 últimos dígitos
/// (`•••4321`). Retorna `None` se houver menos de 4 dígitos.
/// Use isto ao registrar a conta — o número completo não deve ser
/// persistido no `accounts.json`.
pub fn phone_hint_from(phone: &str) -> Option<String> {
    let digits: Vec<char> = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let last4: String = digits[digits.len() - 4..].iter().collect();
    Some(format!("•••{last4}"))
}

/// Um `phone_hint` já mascarado passa como está; um número completo
/// (muitos dígitos, sem máscara) é mascarado aqui por segurança,
/// para o registro nunca guardar o telefone inteiro por engano.
fn sanitize_phone_hint(hint: Option<&str>) -> Option<String> {
    let hint = hint?.trim();
    if hint.is_empty() {
        return None;
    }
    let masked = hint
        .chars()
        .any(|c| matches!(c, '•' | '*' | '…' | 'x' | 'X'));
    let digits = hint.chars().filter(|c| c.is_ascii_digit()).count();
    if !masked && digits > 7 {
        return phone_hint_from(hint);
    }
    Some(hint.to_string())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn validate_label(label: &str) -> Result<String, AccountError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > MAX_LABEL_CHARS {
        return Err(AccountError::InvalidLabel);
    }
    Ok(label.to_string())
}

/// Slug legível a partir do rótulo (`Trabalho Ágil!` → `trabalho-agil`),
/// para o id e o nome do arquivo de sessão serem reconhecíveis.
fn slugify(label: &str) -> String {
    let mut slug = String::new();
    for ch in label.chars() {
        let mapped = match ch {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => Some('a'),
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some('e'),
            'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => Some('i'),
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => Some('o'),
            'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => Some('u'),
            'ç' | 'Ç' => Some('c'),
            'ñ' | 'Ñ' => Some('n'),
            c if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
            _ => None,
        };
        match mapped {
            Some(c) => slug.push(c),
            None => {
                if !slug.is_empty() && !slug.ends_with('-') {
                    slug.push('-');
                }
            }
        }
        if slug.chars().count() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "conta".to_string()
    } else {
        slug
    }
}

/// Registro de contas de um diretório de dados. Toda mutação é
/// persistida na hora (0600, atômica); se a gravação falhar, o
/// estado em memória não muda. Não é `Sync` por dentro: quem usa
/// (o serviço) é dono único, como o resto do estado dele.
pub struct AccountStore {
    dir: PathBuf,
    accounts: Vec<AccountProfile>,
    active_id: Option<String>,
}

impl AccountStore {
    /// Abre o store do `data_dir()` padrão, migrando a sessão única
    /// legada se for o caso.
    pub fn open_default() -> Result<Self, AccountError> {
        Self::open(data_dir())
    }

    /// Abre o store de `dir` (testes usam diretório temporário).
    /// Sem `accounts.json` e sem sessão legada, começa vazio e não
    /// grava nada até a primeira mutação. Arquivo corrompido ou
    /// inconsistente é erro explícito, nunca apagado em silêncio —
    /// mesma regra do `FileSession`.
    pub fn open(dir: PathBuf) -> Result<Self, AccountError> {
        let store_path = dir.join(ACCOUNTS_FILE);
        let (accounts, active_id) = if store_path.exists() {
            let text = std::fs::read_to_string(&store_path).map_err(AccountError::Io)?;
            let stored: Stored = serde_json::from_str(&text).map_err(AccountError::Json)?;
            Self::validate_stored(stored)?
        } else {
            (Vec::new(), None)
        };
        let mut store = Self {
            dir,
            accounts,
            active_id,
        };
        store.migrate_legacy()?;
        Ok(store)
    }

    fn validate_stored(
        stored: Stored,
    ) -> Result<(Vec<AccountProfile>, Option<String>), AccountError> {
        if stored.version > STORE_VERSION {
            return Err(AccountError::InvalidStore(format!(
                "versão {} é mais nova que a suportada ({STORE_VERSION})",
                stored.version
            )));
        }
        let mut seen: Vec<&str> = Vec::new();
        for account in &stored.accounts {
            if !valid_id(&account.id) {
                return Err(AccountError::InvalidId(account.id.clone()));
            }
            if seen.contains(&account.id.as_str()) {
                return Err(AccountError::InvalidStore(format!(
                    "id duplicado: {}",
                    account.id
                )));
            }
            seen.push(&account.id);
            validate_label(&account.label).map_err(|_| {
                AccountError::InvalidStore(format!("rótulo inválido: {}", account.id))
            })?;
        }
        if let Some(active) = &stored.active_id {
            if !seen.contains(&active.as_str()) {
                return Err(AccountError::InvalidStore(format!(
                    "conta ativa inexistente: {active}"
                )));
            }
        }
        Ok((stored.accounts, stored.active_id))
    }

    /// `session.json` legado + nenhuma conta registrada → conta
    /// `principal`. Com contas já registradas o arquivo legado não é
    /// tocado (pode ser resíduo de outra instalação; apagar ou
    /// adotar sem o usuário saber seria pior).
    fn migrate_legacy(&mut self) -> Result<(), AccountError> {
        if !self.accounts.is_empty() {
            return Ok(());
        }
        let legacy = self.dir.join(LEGACY_SESSION_FILE);
        if !legacy.exists() {
            return Ok(());
        }
        let target = self.dir.join(session_file_name(PRINCIPAL_ID));
        if target.exists() {
            return Err(AccountError::LegacyConflict(target));
        }
        std::fs::rename(&legacy, &target).map_err(AccountError::Io)?;
        let profile = AccountProfile {
            id: PRINCIPAL_ID.to_string(),
            label: PRINCIPAL_LABEL.to_string(),
            phone_hint: None,
        };
        if let Err(e) = self.commit(vec![profile], Some(PRINCIPAL_ID.to_string())) {
            // Desfaz o rename para a próxima abertura tentar de novo
            // do mesmo estado, em vez de deixar a sessão órfã.
            let _ = std::fs::rename(&target, &legacy);
            return Err(e);
        }
        Ok(())
    }

    fn commit(
        &mut self,
        accounts: Vec<AccountProfile>,
        active_id: Option<String>,
    ) -> Result<(), AccountError> {
        let stored = Stored {
            version: STORE_VERSION,
            accounts: accounts.clone(),
            active_id: active_id.clone(),
        };
        let text = serde_json::to_string_pretty(&stored).map_err(AccountError::Json)?;
        write_private(&self.store_path(), text.as_bytes()).map_err(AccountError::Io)?;
        self.accounts = accounts;
        self.active_id = active_id;
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn store_path(&self) -> PathBuf {
        self.dir.join(ACCOUNTS_FILE)
    }

    pub fn accounts(&self) -> &[AccountProfile] {
        &self.accounts
    }

    pub fn get(&self, id: &str) -> Option<&AccountProfile> {
        self.accounts.iter().find(|a| a.id == id)
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn active(&self) -> Option<&AccountProfile> {
        self.active_id.as_deref().and_then(|id| self.get(id))
    }

    /// Caminho da sessão da conta: `<dir>/session-<id>.json`.
    /// Erro se a conta não estiver registrada — registre a conta
    /// antes do login para o `FileSession` nascer já no arquivo dela.
    pub fn session_path(&self, id: &str) -> Result<PathBuf, AccountError> {
        if self.get(id).is_none() {
            return Err(AccountError::NotFound(id.to_string()));
        }
        Ok(self.dir.join(session_file_name(id)))
    }

    pub fn active_session_path(&self) -> Option<PathBuf> {
        self.active_id
            .as_deref()
            .map(|id| self.dir.join(session_file_name(id)))
    }

    /// Registra uma conta nova com id derivado do rótulo
    /// (`trabalho`, `trabalho-2`, ...). Não troca a conta ativa,
    /// exceto quando ainda não há nenhuma ativa (primeira conta).
    pub fn add(
        &mut self,
        label: &str,
        phone_hint: Option<&str>,
    ) -> Result<AccountProfile, AccountError> {
        let label = validate_label(label)?;
        let base = slugify(&label);
        let mut id = base.clone();
        let mut suffix = 2u32;
        while self.get(&id).is_some() {
            id = format!("{base}-{suffix}");
            suffix += 1;
        }
        self.add_with_id(&id, &label, phone_hint)
    }

    /// Registra uma conta com id explícito (validado: entra em nome
    /// de arquivo). Mesma regra de ativação do [`Self::add`].
    pub fn add_with_id(
        &mut self,
        id: &str,
        label: &str,
        phone_hint: Option<&str>,
    ) -> Result<AccountProfile, AccountError> {
        if !valid_id(id) {
            return Err(AccountError::InvalidId(id.to_string()));
        }
        if self.get(id).is_some() {
            return Err(AccountError::DuplicateId(id.to_string()));
        }
        let profile = AccountProfile {
            id: id.to_string(),
            label: validate_label(label)?,
            phone_hint: sanitize_phone_hint(phone_hint),
        };
        let mut accounts = self.accounts.clone();
        accounts.push(profile.clone());
        let active_id = match &self.active_id {
            Some(active) => Some(active.clone()),
            None => Some(profile.id.clone()),
        };
        self.commit(accounts, active_id)?;
        Ok(profile)
    }

    /// Troca a conta ativa. Só muda o registro: desconectar a sessão
    /// atual e conectar a nova é trabalho do serviço.
    pub fn set_active(&mut self, id: &str) -> Result<(), AccountError> {
        if self.get(id).is_none() {
            return Err(AccountError::NotFound(id.to_string()));
        }
        if self.active_id.as_deref() == Some(id) {
            return Ok(());
        }
        self.commit(self.accounts.clone(), Some(id.to_string()))
    }

    pub fn rename(&mut self, id: &str, label: &str) -> Result<(), AccountError> {
        let label = validate_label(label)?;
        let mut accounts = self.accounts.clone();
        let account = accounts
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| AccountError::NotFound(id.to_string()))?;
        account.label = label;
        self.commit(accounts, self.active_id.clone())
    }

    /// Atualiza o `phone_hint` (ex.: depois do login, com
    /// [`phone_hint_from`]). `None` limpa.
    pub fn set_phone_hint(
        &mut self,
        id: &str,
        phone_hint: Option<&str>,
    ) -> Result<(), AccountError> {
        let mut accounts = self.accounts.clone();
        let account = accounts
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| AccountError::NotFound(id.to_string()))?;
        account.phone_hint = sanitize_phone_hint(phone_hint);
        self.commit(accounts, self.active_id.clone())
    }

    /// Remove a conta do registro. Se era a ativa, a ativa passa a
    /// ser a primeira restante (ou nenhuma). Com `delete_session`,
    /// apaga também `session-<id>.json` — é o logout destrutivo
    /// daquela conta, então quem chama confirma antes. O registro é
    /// gravado antes de apagar o arquivo: se apagar falhar, o erro
    /// sobe e o arquivo órfão pode ser removido à mão, mas nenhuma
    /// conta listada fica sem sessão por acidente.
    pub fn remove(
        &mut self,
        id: &str,
        delete_session: bool,
    ) -> Result<AccountProfile, AccountError> {
        let removed = self
            .get(id)
            .cloned()
            .ok_or_else(|| AccountError::NotFound(id.to_string()))?;
        let accounts: Vec<AccountProfile> = self
            .accounts
            .iter()
            .filter(|a| a.id != id)
            .cloned()
            .collect();
        let active_id = if self.active_id.as_deref() == Some(id) {
            accounts.first().map(|a| a.id.clone())
        } else {
            self.active_id.clone()
        };
        self.commit(accounts, active_id)?;
        if delete_session {
            let path = self.dir.join(session_file_name(id));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(AccountError::Io(e)),
            }
            // Temporário de escrita atômica, se tiver sobrado.
            let _ = std::fs::remove_file(path.with_extension("tmp"));
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Diretório temporário exclusivo por teste; nunca toca o
    /// `data_dir()` real.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "tg-rust-accounts-test-{}-{name}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("cria tempdir");
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn adiciona_troca_e_persiste() {
        let tmp = TempDir::new("add");
        let mut store = AccountStore::open(tmp.path()).expect("abre vazio");
        assert!(store.accounts().is_empty());
        assert!(store.active().is_none());
        // Abrir vazio não grava nada.
        assert!(!tmp.path().join(ACCOUNTS_FILE).exists());

        let principal = store.add("Principal", None).expect("adiciona");
        assert_eq!(principal.id, "principal");
        // Primeira conta vira ativa.
        assert_eq!(store.active_id(), Some("principal"));

        let trabalho = store
            .add("Trabalho Ágil!", Some("+55 11 98765-4321"))
            .expect("adiciona 2");
        assert_eq!(trabalho.id, "trabalho-agil");
        // Número completo nunca é persistido: vira máscara.
        assert_eq!(trabalho.phone_hint.as_deref(), Some("•••4321"));
        // Adicionar não rouba a ativa.
        assert_eq!(store.active_id(), Some("principal"));

        store.set_active("trabalho-agil").expect("troca ativa");
        assert_eq!(
            store.active_session_path(),
            Some(tmp.path().join("session-trabalho-agil.json"))
        );
        assert_eq!(
            store.session_path("principal").expect("path"),
            tmp.path().join("session-principal.json")
        );
        assert!(matches!(
            store.session_path("fantasma"),
            Err(AccountError::NotFound(_))
        ));
        assert!(matches!(
            store.set_active("fantasma"),
            Err(AccountError::NotFound(_))
        ));

        // Reabre do disco: lista, ativa e hint sobrevivem.
        let reopened = AccountStore::open(tmp.path()).expect("reabre");
        assert_eq!(reopened.accounts().len(), 2);
        assert_eq!(reopened.active_id(), Some("trabalho-agil"));
        assert_eq!(
            reopened
                .get("trabalho-agil")
                .and_then(|a| a.phone_hint.as_deref()),
            Some("•••4321")
        );
        let raw = std::fs::read_to_string(tmp.path().join(ACCOUNTS_FILE)).expect("lê json");
        assert!(!raw.contains("98765"), "telefone completo vazou: {raw}");
    }

    #[cfg(unix)]
    #[test]
    fn registro_gravado_com_0600() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("mode");
        let mut store = AccountStore::open(tmp.path()).expect("abre");
        store.add("Principal", None).expect("adiciona");
        let mode = std::fs::metadata(tmp.path().join(ACCOUNTS_FILE))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn ids_unicos_e_validacao() {
        let tmp = TempDir::new("ids");
        let mut store = AccountStore::open(tmp.path()).expect("abre");
        assert_eq!(store.add("Conta", None).expect("1").id, "conta");
        assert_eq!(store.add("Conta", None).expect("2").id, "conta-2");
        assert_eq!(store.add("!!!", None).expect("3").id, "conta-3");
        assert!(matches!(
            store.add("   ", None),
            Err(AccountError::InvalidLabel)
        ));
        assert!(matches!(
            store.add_with_id("../evil", "Evil", None),
            Err(AccountError::InvalidId(_))
        ));
        assert!(matches!(
            store.add_with_id("Maiuscula", "X", None),
            Err(AccountError::InvalidId(_))
        ));
        assert!(matches!(
            store.add_with_id("conta", "Dup", None),
            Err(AccountError::DuplicateId(_))
        ));
    }

    #[test]
    fn remove_ativa_cai_para_primeira_e_apaga_sessao() {
        let tmp = TempDir::new("remove");
        let mut store = AccountStore::open(tmp.path()).expect("abre");
        store.add("Um", None).expect("um");
        store.add("Dois", None).expect("dois");
        store.set_active("dois").expect("ativa dois");
        std::fs::write(tmp.path().join("session-dois.json"), "{}").expect("sessão fake");
        std::fs::write(tmp.path().join("session-um.json"), "{}").expect("sessão fake");

        let removed = store.remove("dois", true).expect("remove");
        assert_eq!(removed.id, "dois");
        assert_eq!(store.active_id(), Some("um"));
        assert!(!tmp.path().join("session-dois.json").exists());
        assert!(tmp.path().join("session-um.json").exists());

        // Remover sem apagar mantém o arquivo de sessão.
        store.remove("um", false).expect("remove um");
        assert!(store.accounts().is_empty());
        assert!(store.active().is_none());
        assert!(tmp.path().join("session-um.json").exists());
        assert!(matches!(
            store.remove("um", false),
            Err(AccountError::NotFound(_))
        ));
    }

    #[test]
    fn migra_sessao_unica_para_principal() {
        let tmp = TempDir::new("migra");
        std::fs::write(tmp.path().join(LEGACY_SESSION_FILE), "{\"auth\":1}")
            .expect("sessão legada");

        let store = AccountStore::open(tmp.path()).expect("abre e migra");
        assert_eq!(store.accounts().len(), 1);
        assert_eq!(store.active_id(), Some(PRINCIPAL_ID));
        assert_eq!(
            store.active().map(|a| a.label.as_str()),
            Some(PRINCIPAL_LABEL)
        );
        assert!(!tmp.path().join(LEGACY_SESSION_FILE).exists());
        let migrated = tmp.path().join("session-principal.json");
        assert_eq!(
            std::fs::read_to_string(&migrated).expect("lê migrada"),
            "{\"auth\":1}"
        );

        // Reabrir é idempotente: não duplica nem renomeia de novo.
        let reopened = AccountStore::open(tmp.path()).expect("reabre");
        assert_eq!(reopened.accounts().len(), 1);
        assert_eq!(reopened.active_id(), Some(PRINCIPAL_ID));
    }

    #[test]
    fn migracao_com_destino_existente_nao_toca_em_nada() {
        let tmp = TempDir::new("conflito");
        std::fs::write(tmp.path().join(LEGACY_SESSION_FILE), "legada").expect("legada");
        std::fs::write(tmp.path().join("session-principal.json"), "nova").expect("destino");

        let result = AccountStore::open(tmp.path());
        assert!(matches!(result, Err(AccountError::LegacyConflict(_))));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(LEGACY_SESSION_FILE)).expect("legada intacta"),
            "legada"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("session-principal.json"))
                .expect("destino intacto"),
            "nova"
        );
    }

    #[test]
    fn legado_com_contas_registradas_e_ignorado() {
        let tmp = TempDir::new("legado-ignorado");
        let mut store = AccountStore::open(tmp.path()).expect("abre");
        store.add("Principal", None).expect("registra");
        drop(store);
        std::fs::write(tmp.path().join(LEGACY_SESSION_FILE), "residuo").expect("resíduo");

        let reopened = AccountStore::open(tmp.path()).expect("reabre");
        assert_eq!(reopened.accounts().len(), 1);
        assert!(tmp.path().join(LEGACY_SESSION_FILE).exists());
    }

    #[test]
    fn registro_corrompido_e_erro_explicito() {
        let tmp = TempDir::new("corrompido");
        std::fs::write(tmp.path().join(ACCOUNTS_FILE), "{nao-json").expect("corrompe");
        assert!(matches!(
            AccountStore::open(tmp.path()),
            Err(AccountError::Json(_))
        ));
        // Arquivo intacto para inspeção manual.
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(ACCOUNTS_FILE)).expect("intacto"),
            "{nao-json"
        );
    }

    #[test]
    fn registro_com_id_perigoso_e_rejeitado() {
        let tmp = TempDir::new("perigoso");
        std::fs::write(
            tmp.path().join(ACCOUNTS_FILE),
            r#"{"version":1,"accounts":[{"id":"../evil","label":"Evil"}],"active_id":"../evil"}"#,
        )
        .expect("grava");
        assert!(matches!(
            AccountStore::open(tmp.path()),
            Err(AccountError::InvalidId(_))
        ));
    }

    #[test]
    fn phone_hint_mascara() {
        assert_eq!(
            phone_hint_from("+55 11 98765-4321").as_deref(),
            Some("•••4321")
        );
        assert_eq!(phone_hint_from("4321").as_deref(), Some("•••4321"));
        assert_eq!(phone_hint_from("123"), None);
        assert_eq!(phone_hint_from(""), None);
        // Hint já mascarado passa como está.
        assert_eq!(
            sanitize_phone_hint(Some("+55 ••• 4321")).as_deref(),
            Some("+55 ••• 4321")
        );
        assert_eq!(sanitize_phone_hint(Some("  ")), None);
        assert_eq!(sanitize_phone_hint(None), None);
    }

    #[test]
    fn renomeia_e_atualiza_hint() {
        let tmp = TempDir::new("rename");
        let mut store = AccountStore::open(tmp.path()).expect("abre");
        store.add("Principal", None).expect("adiciona");
        store.rename("principal", "Pessoal").expect("renomeia");
        store
            .set_phone_hint("principal", phone_hint_from("+5511987654321").as_deref())
            .expect("hint");
        let reopened = AccountStore::open(tmp.path()).expect("reabre");
        let account = reopened.get("principal").expect("conta");
        assert_eq!(account.label, "Pessoal");
        assert_eq!(account.phone_hint.as_deref(), Some("•••4321"));
        // Id (e arquivo de sessão) não muda com o rótulo.
        assert_eq!(
            reopened.session_path("principal").expect("path"),
            tmp.path().join("session-principal.json")
        );
    }
}

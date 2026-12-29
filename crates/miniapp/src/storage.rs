//! Persistência local do Cloud/Device/SecureStorage da WebApp.
//!
//! **Diferença declarada**: no cliente oficial o CloudStorage sincroniza
//! com os servidores do Telegram (por usuário+bot, entre dispositivos).
//! Este cliente não tem rota TL exposta para isso no core, então aqui é
//! **local**: arquivo cifrado com ChaCha20-Poly1305 (Rust puro) quando o
//! host configura caminho+chave via `MiniApp::load_with_options`, ou
//! memória da sessão quando não configura. Não sincroniza, não aparece
//! em outro dispositivo, e o SecureStorage **não** é keychain do SO —
//! é o mesmo arquivo cifrado, namespace separado. A página não tem
//! acesso a arquivo: só às operações validadas da ponte.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};

use crate::bridge::{StorageNamespace, StorageOperation};

/// Teto oficial de itens por namespace (CloudStorage: 1024).
pub const MAX_STORAGE_ITEMS: usize = 1024;
/// Teto total do arquivo cifrado (anti-abuso de disco).
pub const MAX_STORAGE_FILE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StorageOutcome {
    pub values: Option<BTreeMap<String, Option<String>>>,
    pub keys: Option<Vec<String>>,
}

type Namespaces = BTreeMap<String, BTreeMap<String, String>>;

/// Store de storage da WebApp (memória ou arquivo cifrado).
pub struct WebAppStorage {
    data: Namespaces,
    path: Option<PathBuf>,
    cipher: Option<ChaCha20Poly1305>,
    write_counter: u64,
}

impl Default for WebAppStorage {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl WebAppStorage {
    pub fn in_memory() -> Self {
        WebAppStorage {
            data: BTreeMap::new(),
            path: None,
            cipher: None,
            write_counter: 0,
        }
    }

    /// Abre (ou cria na primeira escrita) o arquivo cifrado. `key_material`
    /// é segredo do host (nunca da página, nunca logado); a chave real é
    /// SHA-256 com separação de domínio. Arquivo corrompido/chave errada
    /// é erro — nunca sobrescreve em silêncio.
    pub fn open_encrypted(path: PathBuf, key_material: &[u8]) -> Result<Self, String> {
        if key_material.is_empty() {
            return Err("storage: material de chave vazio".to_string());
        }
        let mut hasher = Sha256::new();
        hasher.update(b"telegram-rust-miniapp-storage-v1\0");
        hasher.update(key_material);
        let key_bytes: [u8; 32] = hasher.finalize().into();
        let cipher = ChaCha20Poly1305::new_from_slice(&key_bytes)
            .map_err(|_| "storage: chave inválida".to_string())?;
        let mut store = WebAppStorage {
            data: BTreeMap::new(),
            path: Some(path),
            cipher: Some(cipher),
            write_counter: 0,
        };
        store.load_from_disk()?;
        Ok(store)
    }

    pub fn is_persistent(&self) -> bool {
        self.path.is_some()
    }

    fn load_from_disk(&mut self) -> Result<(), String> {
        let (Some(path), Some(cipher)) = (&self.path, &self.cipher) else {
            return Ok(());
        };
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("storage: ler arquivo: {e}")),
        };
        if raw.len() > MAX_STORAGE_FILE_BYTES {
            return Err("storage: arquivo acima do teto".to_string());
        }
        // Formato: magic(8) || nonce(12) || ciphertext(Poly1305).
        if raw.len() < 8 + 12 + 16 || &raw[..8] != b"TGMINIS1" {
            return Err("storage: arquivo em formato desconhecido".to_string());
        }
        let nonce =
            Nonce::try_from(&raw[8..20]).map_err(|_| "storage: nonce inválido".to_string())?;
        let plain = cipher
            .decrypt(&nonce, &raw[20..])
            .map_err(|_| "storage: decifragem falhou (chave errada ou arquivo corrompido)")?;
        self.data = serde_json::from_slice(&plain)
            .map_err(|_| "storage: conteúdo decifrado inválido".to_string())?;
        Ok(())
    }

    fn persist(&mut self) -> Result<(), String> {
        let (Some(path), Some(cipher)) = (self.path.clone(), &self.cipher) else {
            return Ok(());
        };
        let plain =
            serde_json::to_vec(&self.data).map_err(|e| format!("storage: serializar: {e}"))?;
        if plain.len() > MAX_STORAGE_FILE_BYTES {
            return Err("storage: conteúdo acima do teto".to_string());
        }
        self.write_counter += 1;
        let nonce_bytes = random_nonce(self.write_counter);
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = cipher
            .encrypt(&nonce, plain.as_slice())
            .map_err(|_| "storage: cifragem falhou".to_string())?;
        let mut out = Vec::with_capacity(20 + ciphertext.len());
        out.extend_from_slice(b"TGMINIS1");
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("storage: criar diretório: {e}"))?;
            }
        }
        // Escrita atômica: tmp no mesmo diretório + rename, 0600 no Unix.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &out).map_err(|e| format!("storage: escrever: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path).map_err(|e| format!("storage: renomear: {e}"))?;
        Ok(())
    }

    /// Executa uma operação já validada pela ponte.
    pub fn execute(
        &mut self,
        namespace: StorageNamespace,
        operation: &StorageOperation,
    ) -> Result<StorageOutcome, String> {
        let ns = namespace.as_str().to_string();
        match operation {
            StorageOperation::Get { keys } => {
                let map = self.data.get(&ns);
                let values = keys
                    .iter()
                    .map(|k| (k.clone(), map.and_then(|m| m.get(k).cloned())))
                    .collect();
                Ok(StorageOutcome {
                    values: Some(values),
                    keys: None,
                })
            }
            StorageOperation::Keys => Ok(StorageOutcome {
                values: None,
                keys: Some(
                    self.data
                        .get(&ns)
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default(),
                ),
            }),
            StorageOperation::Set { items } => {
                let map = self.data.entry(ns).or_default();
                let new_keys = items.iter().filter(|(k, _)| !map.contains_key(k)).count();
                if map.len() + new_keys > MAX_STORAGE_ITEMS {
                    return Err(format!(
                        "storage: limite de {MAX_STORAGE_ITEMS} itens excedido"
                    ));
                }
                for (k, v) in items {
                    map.insert(k.clone(), v.clone());
                }
                self.persist()?;
                Ok(StorageOutcome::default())
            }
            StorageOperation::Remove { keys } => {
                if let Some(map) = self.data.get_mut(&ns) {
                    for k in keys {
                        map.remove(k);
                    }
                }
                self.persist()?;
                Ok(StorageOutcome::default())
            }
            StorageOperation::Clear => {
                self.data.remove(&ns);
                self.persist()?;
                Ok(StorageOutcome::default())
            }
        }
    }

    /// Snapshot de um namespace (ex.: `localStorage` na carga).
    pub fn snapshot(&self, namespace: &str) -> BTreeMap<String, String> {
        self.data.get(namespace).cloned().unwrap_or_default()
    }

    /// Escrita direta de namespace interno (localStorage), com tetos.
    pub fn set_internal(&mut self, namespace: &str, key: &str, value: Option<&str>) {
        let map = self.data.entry(namespace.to_string()).or_default();
        match value {
            Some(v) => {
                if map.len() < MAX_STORAGE_ITEMS || map.contains_key(key) {
                    map.insert(
                        key.chars().take(512).collect(),
                        v.chars().take(64 * 1024).collect(),
                    );
                }
            }
            None => {
                map.remove(key);
            }
        }
        let _ = self.persist();
    }

    pub fn clear_internal(&mut self, namespace: &str) {
        self.data.remove(namespace);
        let _ = self.persist();
    }
}

fn random_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut nonce).is_ok() {
            return nonce;
        }
    }
    // Fallback (sem /dev/urandom): contador + tempo; único por escrita
    // dentro do processo. Declarado: mais fraco que aleatório do SO.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = Sha256::new();
    hasher.update(counter.to_be_bytes());
    hasher.update(now.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    nonce.copy_from_slice(&hasher.finalize()[..12]);
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(key: &str, value: &str) -> StorageOperation {
        StorageOperation::Set {
            items: vec![(key.to_string(), value.to_string())],
        }
    }

    #[test]
    fn memoria_crud_e_namespaces_isolados() {
        let mut store = WebAppStorage::in_memory();
        store
            .execute(StorageNamespace::Cloud, &set("tema", "escuro"))
            .expect("set");
        let out = store
            .execute(
                StorageNamespace::Cloud,
                &StorageOperation::Get {
                    keys: vec!["tema".into(), "ausente".into()],
                },
            )
            .expect("get");
        let values = out.values.expect("values");
        assert_eq!(values["tema"].as_deref(), Some("escuro"));
        assert_eq!(values["ausente"], None);
        // Device não enxerga Cloud.
        let out = store
            .execute(StorageNamespace::Device, &StorageOperation::Keys)
            .expect("keys");
        assert_eq!(out.keys, Some(vec![]));
        store
            .execute(
                StorageNamespace::Cloud,
                &StorageOperation::Remove {
                    keys: vec!["tema".into()],
                },
            )
            .expect("remove");
        let out = store
            .execute(StorageNamespace::Cloud, &StorageOperation::Keys)
            .expect("keys");
        assert_eq!(out.keys, Some(vec![]));
    }

    #[test]
    fn arquivo_cifrado_persiste_e_chave_errada_recusa() {
        let dir = std::env::temp_dir().join(format!("tgmini-storage-{}", std::process::id()));
        let path = dir.join("cloud.enc");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut store =
                WebAppStorage::open_encrypted(path.clone(), b"segredo-do-host").expect("abre");
            store
                .execute(StorageNamespace::Cloud, &set("pontos", "42"))
                .expect("set");
        }
        let raw = std::fs::read(&path).expect("arquivo");
        assert!(!raw.windows(6).any(|w| w == b"pontos"), "plaintext vazou");
        let mut store =
            WebAppStorage::open_encrypted(path.clone(), b"segredo-do-host").expect("reabre");
        let out = store
            .execute(
                StorageNamespace::Cloud,
                &StorageOperation::Get {
                    keys: vec!["pontos".into()],
                },
            )
            .expect("get");
        assert_eq!(out.values.expect("values")["pontos"].as_deref(), Some("42"));
        assert!(WebAppStorage::open_encrypted(path, b"outra-chave").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

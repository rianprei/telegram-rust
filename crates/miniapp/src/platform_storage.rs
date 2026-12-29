//! DeviceStorage/SecureStorage locais com quotas e eventos
//! oficiais (a persistência cifrada em si continua no
//! `storage.rs`; aqui é a regra do protocolo).
//!
//! ## Fontes primárias (conferidas 2026-12-25)
//! - `https://core.telegram.org/bots/webapps` (Bot API 9.0+):
//!   DeviceStorage local, até **5 MB por usuário/bot**, métodos
//!   `setItem/getItem/removeItem/clear`; SecureStorage em
//!   Keychain (iOS)/Keystore (Android), até **10 itens**, mais
//!   `restoreItem` e o terceiro argumento `can_restore` do
//!   `getItem` quando a chave não existe mas pode ser restaurada.
//! - `https://core.telegram.org/api/web-events`: eventos
//!   `web_app_device_storage_save_key {req_id, key, value|null}`,
//!   `…_get_key`, `…_clear` (idem `secure_storage_*` +
//!   `…_restore_key`); respostas `device_storage_key_saved /
//!   key_received {req_id, value} / cleared / failed {req_id,
//!   error}` e `secure_storage_key_saved / key_received {req_id,
//!   value, can_restore?} / key_restored / cleared / failed`.
//! - `https://telegram.org/js/telegram-web-app.js`: o callback
//!   recebe `(err, res)` / `(err, res, can_restore)`; `res=true`
//!   em save/clear, valor em get/restore, `err` = string do host
//!   ou `"UNKNOWN_ERROR"`.
//!
//! Diferenças declaradas deste cliente: SecureStorage aqui **não**
//! é Keychain/Keystore do SO (é o arquivo cifrado do `storage.rs`,
//! namespace separado) até o host Android ligar o Keystore; a
//! regra de 10 itens e o fluxo `can_restore` já valem. Chave:
//! a oficial não documenta charset p/ Device/Secure; impomos
//! 1–256 chars sem controle (nosso teto, declarado) — a ponte hoje
//! aplica a regra do Cloud (128 `[A-Za-z0-9_-]`) a todos, mais
//! restritiva que o oficial nestes dois namespaces (hook abaixo).
//!
//! ## Hooks exatos (não editados nesta frente)
//! 1. `crates/miniapp/src/bridge.rs`: bootstrap ganha
//!    `SecureStorage.restoreItem` (hoje ausente) e o callback de
//!    `getItem` secure passa `can_restore`; `parse_storage` usa
//!    [`validate_local_key`] p/ device/secure em vez da regra cloud.
//! 2. `crates/miniapp/src/engine.rs`: antes de `storage.execute`,
//!    device passa por [`DeviceStorageQuota::check_set`] com o
//!    snapshot do namespace e secure por [`secure_check_set`];
//!    erro vira `StorageResult { error: Some("QUOTA_EXCEEDED") }`.
//! 3. `crates/app` Android: SecureStorage de verdade via Keystore
//!    (chave AES-GCM por bot+usuário) substituindo o namespace do
//!    arquivo; `can_restore` = existe tombstone/backup local.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::platform::PlatformEvent;

/// DeviceStorage: 5 MB por usuário/bot (oficial).
pub const DEVICE_MAX_BYTES: usize = 5 * 1024 * 1024;
/// SecureStorage: 10 itens por usuário/bot (oficial).
pub const SECURE_MAX_ITEMS: usize = 10;
/// Teto nosso de chave local (oficial não documenta).
pub const MAX_LOCAL_KEY_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalStorageError {
    InvalidKey,
    QuotaExceeded,
    NotFound,
    RestoreDeclined,
}

impl LocalStorageError {
    /// String de erro p/ o callback da página (host oficial manda
    /// string; usamos nomes estáveis).
    pub fn as_str(&self) -> &'static str {
        match self {
            LocalStorageError::InvalidKey => "INVALID_KEY",
            LocalStorageError::QuotaExceeded => "QUOTA_EXCEEDED",
            LocalStorageError::NotFound => "NOT_FOUND",
            LocalStorageError::RestoreDeclined => "RESTORE_DECLINED",
        }
    }
}
impl std::fmt::Display for LocalStorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
impl std::error::Error for LocalStorageError {}
pub type LocalResult<T> = Result<T, LocalStorageError>;

pub fn validate_local_key(key: &str) -> LocalResult<()> {
    let n = key.chars().count();
    if n == 0 || n > MAX_LOCAL_KEY_CHARS || key.chars().any(|c| c.is_control()) {
        return Err(LocalStorageError::InvalidKey);
    }
    Ok(())
}

/// Contabilidade de bytes do DeviceStorage (chave+valor).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceStorageQuota {
    pub used_bytes: usize,
}

impl DeviceStorageQuota {
    pub fn from_map(map: &BTreeMap<String, String>) -> Self {
        DeviceStorageQuota {
            used_bytes: map.iter().map(|(k, v)| k.len() + v.len()).sum(),
        }
    }

    /// Novo total se `key` passar a valer `new_value` (`None` =
    /// remover), ou erro de quota.
    pub fn check_set(
        &self,
        map: &BTreeMap<String, String>,
        key: &str,
        new_value: Option<&str>,
    ) -> LocalResult<usize> {
        validate_local_key(key)?;
        let old_cost = map.get(key).map(|v| key.len() + v.len()).unwrap_or(0);
        let new_cost = new_value.map(|v| key.len() + v.len()).unwrap_or(0);
        let total = self
            .used_bytes
            .saturating_sub(old_cost)
            .saturating_add(new_cost);
        if total > DEVICE_MAX_BYTES {
            return Err(LocalStorageError::QuotaExceeded);
        }
        Ok(total)
    }
}

/// SecureStorage: no máximo 10 itens vivos.
pub fn secure_check_set(current_items: usize, key_already_exists: bool) -> LocalResult<()> {
    if !key_already_exists && current_items >= SECURE_MAX_ITEMS {
        return Err(LocalStorageError::QuotaExceeded);
    }
    Ok(())
}

/// Loja local completa (device ou secure) com eventos oficiais.
/// A persistência é do chamador (snapshot entra/sai); `tombstones`
/// modela o `can_restore` do secure (chave que já existiu neste
/// aparelho e pode voltar com consentimento do usuário).
#[derive(Debug, Clone, Default)]
pub struct LocalStorageStore {
    pub items: BTreeMap<String, String>,
    pub tombstones: BTreeSet<String>,
    pub secure: bool,
}

impl LocalStorageStore {
    pub fn device(items: BTreeMap<String, String>) -> Self {
        LocalStorageStore {
            items,
            tombstones: BTreeSet::new(),
            secure: false,
        }
    }
    pub fn secure(items: BTreeMap<String, String>, tombstones: BTreeSet<String>) -> Self {
        LocalStorageStore {
            items,
            tombstones,
            secure: true,
        }
    }

    fn prefix(&self) -> &'static str {
        if self.secure {
            "secure_storage"
        } else {
            "device_storage"
        }
    }
    fn event(&self, suffix: &str, payload: Value) -> PlatformEvent {
        // Nomes oficiais são literais; montamos sem vazar memória
        // escolhendo entre os literais conhecidos.
        let name = match (self.secure, suffix) {
            (false, "key_saved") => "device_storage_key_saved",
            (false, "key_received") => "device_storage_key_received",
            (false, "cleared") => "device_storage_cleared",
            (false, _) => "device_storage_failed",
            (true, "key_saved") => "secure_storage_key_saved",
            (true, "key_received") => "secure_storage_key_received",
            (true, "key_restored") => "secure_storage_key_restored",
            (true, "cleared") => "secure_storage_cleared",
            (true, _) => "secure_storage_failed",
        };
        let _ = self.prefix();
        PlatformEvent { name, payload }
    }
    fn failed(&self, req_id: &str, e: &LocalStorageError) -> PlatformEvent {
        self.event("failed", json!({ "req_id": req_id, "error": e.as_str() }))
    }

    /// `web_app_*_storage_save_key {req_id, key, value|null}`.
    pub fn save_key(&mut self, req_id: &str, key: &str, value: Option<&str>) -> PlatformEvent {
        match self.save_key_inner(key, value) {
            Ok(()) => self.event("key_saved", json!({ "req_id": req_id })),
            Err(e) => self.failed(req_id, &e),
        }
    }

    fn save_key_inner(&mut self, key: &str, value: Option<&str>) -> LocalResult<()> {
        validate_local_key(key)?;
        match value {
            Some(v) => {
                if self.secure {
                    secure_check_set(self.items.len(), self.items.contains_key(key))?;
                } else {
                    DeviceStorageQuota::from_map(&self.items).check_set(
                        &self.items,
                        key,
                        Some(v),
                    )?;
                }
                self.items.insert(key.to_string(), v.to_string());
                self.tombstones.remove(key);
                Ok(())
            }
            None => {
                if self.items.remove(key).is_some() && self.secure {
                    // Secure: removida aqui pode ser restaurada depois
                    // (can_restore) — tombstone, não o valor.
                    self.tombstones.insert(key.to_string());
                }
                Ok(())
            }
        }
    }

    /// `web_app_*_storage_get_key {req_id, key}`. Secure ausente com
    /// tombstone ⇒ `value:null, can_restore:true` (oficial).
    pub fn get_key(&self, req_id: &str, key: &str) -> PlatformEvent {
        if let Err(e) = validate_local_key(key) {
            return self.failed(req_id, &e);
        }
        match self.items.get(key) {
            Some(v) => self.event("key_received", json!({ "req_id": req_id, "value": v })),
            None => {
                let mut payload = json!({ "req_id": req_id, "value": null });
                if self.secure && self.tombstones.contains(key) {
                    payload["can_restore"] = json!(true);
                }
                self.event("key_received", payload)
            }
        }
    }

    /// `web_app_secure_storage_restore_key`: só com consentimento do
    /// usuário e valor recuperável fornecido pelo host (Keystore/
    /// backup). Sem consentimento ⇒ falha, nunca restaura calado.
    pub fn restore_key(
        &mut self,
        req_id: &str,
        key: &str,
        user_consented: bool,
        recovered_value: Option<&str>,
    ) -> PlatformEvent {
        if !self.secure {
            return self.failed(req_id, &LocalStorageError::NotFound);
        }
        if let Err(e) = validate_local_key(key) {
            return self.failed(req_id, &e);
        }
        if !user_consented {
            return self.failed(req_id, &LocalStorageError::RestoreDeclined);
        }
        match recovered_value {
            Some(v) if self.tombstones.contains(key) => {
                if let Err(e) = secure_check_set(self.items.len(), false) {
                    return self.failed(req_id, &e);
                }
                self.items.insert(key.to_string(), v.to_string());
                self.tombstones.remove(key);
                self.event("key_restored", json!({ "req_id": req_id, "value": v }))
            }
            _ => self.failed(req_id, &LocalStorageError::NotFound),
        }
    }

    /// `web_app_*_storage_clear {req_id}`.
    pub fn clear(&mut self, req_id: &str) -> PlatformEvent {
        if self.secure {
            for key in self.items.keys() {
                self.tombstones.insert(key.clone());
            }
        }
        self.items.clear();
        self.event("cleared", json!({ "req_id": req_id }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_quota_5mb_e_eventos() {
        let mut store = LocalStorageStore::device(BTreeMap::new());
        let ev = store.save_key("r1", "tema", Some("escuro"));
        assert_eq!(ev.name, "device_storage_key_saved");
        assert_eq!(ev.payload["req_id"], "r1");
        let ev = store.get_key("r2", "tema");
        assert_eq!(ev.name, "device_storage_key_received");
        assert_eq!(ev.payload["value"], "escuro");
        let ev = store.get_key("r3", "ausente");
        assert!(ev.payload["value"].is_null());
        assert!(ev.payload.get("can_restore").is_none());
        // Quota: valor que estoura 5 MB falha sem gravar.
        let big = "x".repeat(DEVICE_MAX_BYTES);
        let ev = store.save_key("r4", "grande", Some(&big));
        assert_eq!(ev.name, "device_storage_failed");
        assert_eq!(ev.payload["error"], "QUOTA_EXCEEDED");
        assert!(!store.items.contains_key("grande"));
        // Remover via value:null e clear.
        let ev = store.save_key("r5", "tema", None);
        assert_eq!(ev.name, "device_storage_key_saved");
        assert!(store.items.is_empty());
        assert_eq!(store.clear("r6").name, "device_storage_cleared");
        // Chave inválida.
        assert_eq!(
            store.save_key("r7", "com\ncontrole", Some("v")).payload["error"],
            "INVALID_KEY"
        );
    }

    #[test]
    fn secure_10_itens_can_restore_e_restore() {
        let mut store = LocalStorageStore::secure(BTreeMap::new(), BTreeSet::new());
        for i in 0..SECURE_MAX_ITEMS {
            let ev = store.save_key("r", &format!("k{i}"), Some("v"));
            assert_eq!(ev.name, "secure_storage_key_saved");
        }
        let ev = store.save_key("r", "decimo-primeiro", Some("v"));
        assert_eq!(ev.name, "secure_storage_failed");
        assert_eq!(ev.payload["error"], "QUOTA_EXCEEDED");
        // Atualizar existente cabe.
        assert_eq!(
            store.save_key("r", "k0", Some("novo")).name,
            "secure_storage_key_saved"
        );
        // Remove => can_restore no get.
        store.save_key("r", "k0", None);
        let ev = store.get_key("r", "k0");
        assert!(ev.payload["value"].is_null());
        assert_eq!(ev.payload["can_restore"], true);
        // Restore sem consentimento falha; com, volta.
        let ev = store.restore_key("r", "k0", false, Some("novo"));
        assert_eq!(ev.payload["error"], "RESTORE_DECLINED");
        let ev = store.restore_key("r", "k0", true, Some("novo"));
        assert_eq!(ev.name, "secure_storage_key_restored");
        assert_eq!(ev.payload["value"], "novo");
        let ev = store.get_key("r", "k0");
        assert_eq!(ev.payload["value"], "novo");
        // Device não restaura.
        let mut device = LocalStorageStore::device(BTreeMap::new());
        assert_eq!(
            device.restore_key("r", "k", true, Some("v")).name,
            "device_storage_failed"
        );
    }
}

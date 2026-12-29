//! CloudStorage **sincronizado de verdade** (servidores do Telegram),
//! mais a validação/quota de Device/SecureStorage e o
//! `invokeCustomMethod` genérico.
//!
//! ## Fontes primárias (conferidas 2026-12-25)
//! - `https://core.telegram.org/bots/webapps` — CloudStorage: até 1024
//!   itens/usuário/bot, chave 1–128 `[A-Za-z0-9_-]`, valor 0–4096 chars
//!   (Bot API 6.9+). DeviceStorage: local, até 5 MB/usuário/bot (9.0+).
//!   SecureStorage: Keychain (iOS)/Keystore (Android), até 10 itens (9.0+).
//! - `https://telegram.org/js/telegram-web-app.js` (biblioteca oficial) —
//!   CloudStorage **não** tem evento `web_app_*` próprio: cada operação é
//!   um `invokeCustomMethod` com método customizado do servidor:
//!   `setItem → saveStorageValue {key, value}` (uma chave por chamada),
//!   `getItems → getStorageValues {keys}`, `removeItems →
//!   deleteStorageValues {keys}`, `getKeys → getStorageKeys {}`.
//!   Device/SecureStorage, ao contrário, são eventos locais
//!   `web_app_device_storage_*` / `web_app_secure_storage_*` com `req_id`.
//! - `https://core.telegram.org/api/web-events` —
//!   `web_app_invoke_custom_method {req_id, method, params}` deve virar
//!   `bots.invokeWebViewCustomMethod` e a resposta volta como evento
//!   `custom_method_invoked {req_id, result|error}`.
//! - `https://core.telegram.org/method/bots.invokeWebViewCustomMethod` —
//!   `bots.invokeWebViewCustomMethod#87fc5e7 bot:InputUser
//!   custom_method:string params:DataJSON = DataJSON`; erros possíveis
//!   `BOT_INVALID`, `DATA_JSON_INVALID`, `METHOD_INVALID`. O grammers
//!   0.12 (layer 233) já gera esse tipo — nada de TL manual aqui.
//! - Bot API HTTP (`core.telegram.org/bots/api`) **não** expõe
//!   CloudStorage: não existe método HTTP p/ ler/escrever o storage; a
//!   única rota do cliente é o `invokeWebViewCustomMethod` acima, na
//!   sessão MTProto do usuário, com o `InputUser` do bot dono do mini app.
//!
//! ## O que este módulo faz / não faz
//! Faz: validação oficial, planejamento das chamadas (chunking),
//! construção do pedido TL pronto p/ `client.invoke(...)`, parsing
//! tolerante do `DataJSON` de resposta, fila offline com retry/backoff
//! e reconciliação cache-local × servidor. Não faz: rede (quem chama é
//! o `service.rs`, ver hooks), nem inventa versionamento — o protocolo
//! não tem revisão/ETag, então conflito é **última escrita vence** e
//! leitura sempre pode sobrescrever o cache local (declarado).
//!
//! ## Hooks exatos (não editados nesta frente)
//! 1. `crates/core/src/service.rs`: novo
//!    `Command::CloudStorage { chat_id, op: cloud_sync::CloudOp, req_id }`
//!    e `Event::CloudStorageResult { req_id, outcome: Result<CloudOutcome, String> }`;
//!    no handler: `let peer = lookup_peer(...)?; let bot =
//!    tl::enums::InputUser::from(&peer); for call in
//!    cloud_sync::plan_calls(&op)? { let req =
//!    cloud_sync::build_tl_request(bot.clone(), &call); let res =
//!    client.invoke(&req).await; ... cloud_sync::parse_result(...) }`
//!    (mesmo padrão do `SendWebViewData` já existente). Idem
//!    `Command::InvokeCustomMethod { chat_id, req_id, method, params_json }`
//!    validado por [`generic_call`].
//! 2. `crates/miniapp/src/engine.rs` (~linha 1058): em
//!    `BridgeAction::Storage { namespace: Cloud, .. }`, em vez de
//!    `self.storage.execute(...)` local, enfileirar p/ o host (novo
//!    canal em `LoadOptions`) e responder `BridgeEvent::StorageResult`
//!    quando o `Event::CloudStorageResult` voltar; Device/Secure
//!    continuam locais, mas com as quotas de [`DeviceQuota`] /
//!    [`SecureQuota`] aplicadas antes do `execute`.
//! 3. `crates/miniapp/src/bridge.rs`: `invokeCustomMethod(method,
//!    params, callback)` no bootstrap + `BridgeAction::InvokeCustomMethod`
//!    (hoje ausente — página que chama recebe método desconhecido).
//! 4. `crates/app/src/miniapp_ui.rs`: ligar o canal do item 2 ao
//!    `Command::CloudStorage` com o `chat_id` da janela; o arquivo
//!    cifrado local vira só cache offline ([`reconcile`]), não a fonte.

use std::collections::BTreeMap;

use grammers_client::tl;
use serde_json::{json, Map, Value};

/// Teto oficial CloudStorage: itens por usuário/bot.
pub const CLOUD_MAX_ITEMS: usize = 1024;
/// Chave CloudStorage: 1–128 chars.
pub const CLOUD_MAX_KEY_CHARS: usize = 128;
/// Valor CloudStorage: 0–4096 chars.
pub const CLOUD_MAX_VALUE_CHARS: usize = 4096;
/// Chaves por chamada `get/deleteStorageValues` planejada aqui. A
/// biblioteca oficial manda o array inteiro; o teto do servidor não é
/// documentado, então fatiamos no mesmo limite que a ponte já impõe
/// (100) — declarado, não é limite oficial.
pub const CLOUD_KEYS_PER_CALL: usize = 100;
/// DeviceStorage: 5 MB por usuário/bot (oficial).
pub const DEVICE_MAX_BYTES: usize = 5 * 1024 * 1024;
/// SecureStorage: 10 itens por usuário/bot (oficial).
pub const SECURE_MAX_ITEMS: usize = 10;
/// Teto nosso p/ `params` de `invokeCustomMethod` (anti-abuso; o
/// servidor responde `DATA_JSON_INVALID` p/ JSON inválido).
pub const MAX_CUSTOM_PARAMS_BYTES: usize = 64 * 1024;
/// Nome de método customizado: teto nosso (oficial não documenta).
pub const MAX_CUSTOM_METHOD_CHARS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudError {
    InvalidKey(String),
    ValueTooLong { chars: usize },
    TooManyKeys { count: usize },
    EmptyKeys,
    InvalidMethod(String),
    ParamsTooLarge { bytes: usize },
    ParamsNotObject,
    BadResult(String),
    QuotaExceeded(String),
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CloudError::InvalidKey(k) => write!(f, "chave de storage inválida: {k:?}"),
            CloudError::ValueTooLong { chars } => {
                write!(f, "valor com {chars} chars (máx {CLOUD_MAX_VALUE_CHARS})")
            }
            CloudError::TooManyKeys { count } => {
                write!(f, "{count} chaves (máx {CLOUD_MAX_ITEMS})")
            }
            CloudError::EmptyKeys => write!(f, "nenhuma chave"),
            CloudError::InvalidMethod(m) => write!(f, "método customizado inválido: {m:?}"),
            CloudError::ParamsTooLarge { bytes } => {
                write!(
                    f,
                    "params com {bytes} bytes (máx {MAX_CUSTOM_PARAMS_BYTES})"
                )
            }
            CloudError::ParamsNotObject => write!(f, "params deve ser objeto JSON"),
            CloudError::BadResult(m) => write!(f, "resposta do servidor ilegível: {m}"),
            CloudError::QuotaExceeded(m) => write!(f, "quota excedida: {m}"),
        }
    }
}
impl std::error::Error for CloudError {}

pub type CloudResult<T> = Result<T, CloudError>;

/// Validação oficial da chave CloudStorage.
pub fn validate_cloud_key(key: &str) -> CloudResult<()> {
    let n = key.chars().count();
    if n == 0
        || n > CLOUD_MAX_KEY_CHARS
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(CloudError::InvalidKey(key.to_string()));
    }
    Ok(())
}

pub fn validate_cloud_value(value: &str) -> CloudResult<()> {
    let chars = value.chars().count();
    if chars > CLOUD_MAX_VALUE_CHARS {
        return Err(CloudError::ValueTooLong { chars });
    }
    Ok(())
}

fn validate_keys(keys: &[String]) -> CloudResult<()> {
    if keys.is_empty() {
        return Err(CloudError::EmptyKeys);
    }
    if keys.len() > CLOUD_MAX_ITEMS {
        return Err(CloudError::TooManyKeys { count: keys.len() });
    }
    for k in keys {
        validate_cloud_key(k)?;
    }
    Ok(())
}

/// Operação CloudStorage já no vocabulário da ponte (get/set/remove/keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudOp {
    Get { keys: Vec<String> },
    Set { items: Vec<(String, String)> },
    Remove { keys: Vec<String> },
    Keys,
}

/// Uma chamada `bots.invokeWebViewCustomMethod` planejada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvokeCall {
    pub custom_method: &'static str,
    pub params_json: String,
}

/// Planeja as chamadas oficiais p/ uma operação. `Set` vira **uma
/// chamada por item** (`saveStorageValue` é unitário na biblioteca
/// oficial — não existe batch de escrita no protocolo).
pub fn plan_calls(op: &CloudOp) -> CloudResult<Vec<InvokeCall>> {
    match op {
        CloudOp::Set { items } => {
            if items.is_empty() {
                return Err(CloudError::EmptyKeys);
            }
            if items.len() > CLOUD_MAX_ITEMS {
                return Err(CloudError::TooManyKeys { count: items.len() });
            }
            let mut calls = Vec::with_capacity(items.len());
            for (key, value) in items {
                validate_cloud_key(key)?;
                validate_cloud_value(value)?;
                calls.push(InvokeCall {
                    custom_method: "saveStorageValue",
                    params_json: json!({ "key": key, "value": value }).to_string(),
                });
            }
            Ok(calls)
        }
        CloudOp::Get { keys } => {
            validate_keys(keys)?;
            Ok(keys
                .chunks(CLOUD_KEYS_PER_CALL)
                .map(|chunk| InvokeCall {
                    custom_method: "getStorageValues",
                    params_json: json!({ "keys": chunk }).to_string(),
                })
                .collect())
        }
        CloudOp::Remove { keys } => {
            validate_keys(keys)?;
            Ok(keys
                .chunks(CLOUD_KEYS_PER_CALL)
                .map(|chunk| InvokeCall {
                    custom_method: "deleteStorageValues",
                    params_json: json!({ "keys": chunk }).to_string(),
                })
                .collect())
        }
        CloudOp::Keys => Ok(vec![InvokeCall {
            custom_method: "getStorageKeys",
            params_json: "{}".to_string(),
        }]),
    }
}

/// Pedido TL pronto p/ `client.invoke(&req)` no service.
pub fn build_tl_request(
    bot: tl::enums::InputUser,
    call: &InvokeCall,
) -> tl::functions::bots::InvokeWebViewCustomMethod {
    tl::functions::bots::InvokeWebViewCustomMethod {
        bot,
        custom_method: call.custom_method.to_string(),
        params: tl::enums::DataJson::Json(tl::types::DataJson {
            data: call.params_json.clone(),
        }),
    }
}

/// Resultado agregado de uma operação (todas as chamadas).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloudOutcome {
    /// Get: chave → valor (`None` = ausente no servidor).
    pub values: Option<BTreeMap<String, Option<String>>>,
    /// Keys: lista do servidor.
    pub keys: Option<Vec<String>>,
}

/// Extrai o JSON cru de um `DataJSON` de resposta.
pub fn data_json_text(result: &tl::enums::DataJson) -> &str {
    match result {
        tl::enums::DataJson::Json(d) => &d.data,
    }
}

/// Interpreta a resposta de **uma** chamada. Formas aceitas (a
/// biblioteca oficial só repassa o `result` ao callback, então somos
/// tolerantes sem inventar dado):
/// - `getStorageValues`: objeto `{chave: valor}`; chave pedida ausente
///   ou `""`/`null` ⇒ `None` (a oficial devolve `res[key]`, que pode
///   ser `undefined`; SDKs documentam ausente como `""`).
/// - `getStorageKeys`: array de strings (ou `{keys: [...]}`).
/// - `save/deleteStorageValues`: qualquer JSON válido = sucesso
///   (bool/objeto/null); erro de verdade vem como RPC error, não aqui.
pub fn parse_call_result(
    custom_method: &str,
    requested_keys: &[String],
    result_json: &str,
) -> CloudResult<CloudOutcome> {
    let trimmed = result_json.trim();
    let value: Value = if trimmed.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(trimmed)
            .map_err(|e| CloudError::BadResult(format!("{custom_method}: {e}")))?
    };
    match custom_method {
        "getStorageValues" => {
            let obj: &Map<String, Value> = match &value {
                Value::Object(m) => m,
                Value::Null => {
                    // Servidor sem nada: todas ausentes, sem inventar.
                    let values = requested_keys.iter().map(|k| (k.clone(), None)).collect();
                    return Ok(CloudOutcome {
                        values: Some(values),
                        keys: None,
                    });
                }
                _ => {
                    return Err(CloudError::BadResult(
                        "getStorageValues: esperado objeto".into(),
                    ))
                }
            };
            let mut values = BTreeMap::new();
            for key in requested_keys {
                let v = match obj.get(key) {
                    Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                    Some(Value::String(_)) | Some(Value::Null) | None => None,
                    Some(other) => Some(other.to_string()),
                };
                values.insert(key.clone(), v);
            }
            Ok(CloudOutcome {
                values: Some(values),
                keys: None,
            })
        }
        "getStorageKeys" => {
            let arr = match &value {
                Value::Array(a) => Some(a.clone()),
                Value::Object(m) => match m.get("keys") {
                    Some(Value::Array(a)) => Some(a.clone()),
                    _ => None,
                },
                Value::Null => Some(Vec::new()),
                _ => None,
            };
            let arr =
                arr.ok_or_else(|| CloudError::BadResult("getStorageKeys: esperado array".into()))?;
            let mut keys = Vec::with_capacity(arr.len());
            for item in &arr {
                match item {
                    Value::String(s) => keys.push(s.clone()),
                    _ => {
                        return Err(CloudError::BadResult(
                            "getStorageKeys: item não-string".into(),
                        ))
                    }
                }
            }
            if keys.len() > CLOUD_MAX_ITEMS {
                return Err(CloudError::BadResult(format!(
                    "getStorageKeys: {} chaves acima do teto oficial",
                    keys.len()
                )));
            }
            Ok(CloudOutcome {
                values: None,
                keys: Some(keys),
            })
        }
        "saveStorageValue" | "deleteStorageValues" => Ok(CloudOutcome::default()),
        other => Err(CloudError::BadResult(format!(
            "método de storage desconhecido: {other}"
        ))),
    }
}

/// Funde resultados parciais (chamadas fatiadas) num outcome só.
pub fn merge_outcomes(into: &mut CloudOutcome, part: CloudOutcome) {
    if let Some(values) = part.values {
        into.values.get_or_insert_with(BTreeMap::new).extend(values);
    }
    if let Some(keys) = part.keys {
        into.keys.get_or_insert_with(Vec::new).extend(keys);
    }
}

/// Chamada genérica com nome possuído (página → servidor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericInvokeCall {
    pub method: String,
    pub params_json: String,
}

impl GenericInvokeCall {
    pub fn build_tl_request(
        &self,
        bot: tl::enums::InputUser,
    ) -> tl::functions::bots::InvokeWebViewCustomMethod {
        tl::functions::bots::InvokeWebViewCustomMethod {
            bot,
            custom_method: self.method.clone(),
            params: tl::enums::DataJson::Json(tl::types::DataJson {
                data: self.params_json.clone(),
            }),
        }
    }
}

/// Valida e monta a chamada genérica (caminho certo p/ página).
pub fn generic_call(method: &str, params_json: &str) -> CloudResult<GenericInvokeCall> {
    let n = method.chars().count();
    if n == 0
        || n > MAX_CUSTOM_METHOD_CHARS
        || !method
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err(CloudError::InvalidMethod(method.to_string()));
    }
    if params_json.len() > MAX_CUSTOM_PARAMS_BYTES {
        return Err(CloudError::ParamsTooLarge {
            bytes: params_json.len(),
        });
    }
    let parsed: Value = serde_json::from_str(params_json)
        .map_err(|e| CloudError::BadResult(format!("params JSON inválido: {e}")))?;
    if !parsed.is_object() {
        return Err(CloudError::ParamsNotObject);
    }
    Ok(GenericInvokeCall {
        method: method.to_string(),
        params_json: parsed.to_string(),
    })
}

// ---------------------------------------------------------------------
// Fila offline + retry (sync real sem perder escrita)
// ---------------------------------------------------------------------

/// Escrita pendente de confirmação do servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWrite {
    pub seq: u64,
    pub op: CloudOp,
    pub attempts: u32,
    /// Instante (ms, relógio do host) da próxima tentativa.
    pub next_retry_ms: u64,
}

/// Backoff exponencial com teto: 1s, 2s, 4s … 60s. Sem jitter aqui
/// (host pode somar); determinístico p/ teste.
pub fn retry_delay_ms(attempts: u32) -> u64 {
    let shift = attempts.min(6);
    (1000u64 << shift).min(60_000)
}

/// Fila de escritas CloudStorage aguardando rede/confirmação.
/// Leituras não entram (leitura offline = cache local declarado).
/// Escrita repetida na mesma chave coalesce (última vence, como no
/// servidor) p/ não gastar RPC à toa.
#[derive(Debug, Default)]
pub struct CloudWriteQueue {
    pending: Vec<PendingWrite>,
    next_seq: u64,
}

impl CloudWriteQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&mut self, op: CloudOp) -> CloudResult<u64> {
        // Valida já na entrada: fila nunca guarda lixo p/ falhar depois.
        let _ = plan_calls(&op)?;
        if let CloudOp::Set { items } = &op {
            for (key, _) in items {
                self.pending.retain(|p| match &p.op {
                    CloudOp::Set { items: old } => {
                        !(old.len() == 1 && old.first().map(|(k, _)| k) == Some(key))
                    }
                    _ => true,
                });
            }
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        self.pending.push(PendingWrite {
            seq,
            op,
            attempts: 0,
            next_retry_ms: 0,
        });
        Ok(seq)
    }

    /// Próximas escritas vencidas (não remove; confirme com `ack`).
    pub fn due(&self, now_ms: u64) -> Vec<PendingWrite> {
        self.pending
            .iter()
            .filter(|p| p.next_retry_ms <= now_ms)
            .cloned()
            .collect()
    }

    pub fn ack(&mut self, seq: u64) {
        self.pending.retain(|p| p.seq != seq);
    }

    /// Falhou: agenda retry com backoff. Devolve o atraso aplicado.
    pub fn fail(&mut self, seq: u64, now_ms: u64) -> Option<u64> {
        let entry = self.pending.iter_mut().find(|p| p.seq == seq)?;
        entry.attempts = entry.attempts.saturating_add(1);
        let delay = retry_delay_ms(entry.attempts);
        entry.next_retry_ms = now_ms.saturating_add(delay);
        Some(delay)
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Reconcilia cache local com o estado do servidor após um
/// `getStorageKeys` + `getStorageValues`: servidor vence sempre
/// (sem versionamento no protocolo); chave local ausente no servidor
/// e **sem escrita pendente** é removida do cache (foi apagada em
/// outro dispositivo); com escrita pendente, fica até o ack.
pub fn reconcile(
    local: &BTreeMap<String, String>,
    remote: &BTreeMap<String, Option<String>>,
    pending_keys: &[String],
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (key, value) in remote {
        if let Some(v) = value {
            out.insert(key.clone(), v.clone());
        }
    }
    for (key, value) in local {
        if pending_keys.iter().any(|k| k == key) && !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------
// Quotas Device/Secure (locais, oficiais)
// ---------------------------------------------------------------------

/// Contabilidade do DeviceStorage: soma chave+valor em bytes ≤ 5 MB.
/// A chave/valor em si não tem teto documentado além do total; a
/// ponte hoje aplica os limites do Cloud a todos os namespaces —
/// hook: relaxar p/ Device usando só esta quota (declarado).
#[derive(Debug, Default, Clone)]
pub struct DeviceQuota {
    pub used_bytes: usize,
}

impl DeviceQuota {
    pub fn from_items<'a>(items: impl Iterator<Item = (&'a str, &'a str)>) -> Self {
        let used = items.map(|(k, v)| k.len() + v.len()).sum();
        DeviceQuota { used_bytes: used }
    }

    /// Cabe trocar `key` (valor atual `old`, se houver) por `new_value`?
    pub fn check_set(&self, key: &str, old: Option<&str>, new_value: &str) -> CloudResult<usize> {
        let old_cost = old.map(|v| key.len() + v.len()).unwrap_or(0);
        let new_cost = key.len() + new_value.len();
        let total = self
            .used_bytes
            .saturating_sub(old_cost)
            .saturating_add(new_cost);
        if total > DEVICE_MAX_BYTES {
            return Err(CloudError::QuotaExceeded(format!(
                "DeviceStorage {total} bytes > {DEVICE_MAX_BYTES} (5 MB)"
            )));
        }
        Ok(total)
    }
}

/// SecureStorage: no máximo 10 itens; `can_restore` é estado do host
/// (Keychain/Keystore), aqui só a regra de contagem.
pub fn secure_check_set(current_items: usize, key_already_exists: bool) -> CloudResult<()> {
    if !key_already_exists && current_items >= SECURE_MAX_ITEMS {
        return Err(CloudError::QuotaExceeded(format!(
            "SecureStorage já tem {current_items} itens (máx {SECURE_MAX_ITEMS})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("k{i}")).collect()
    }

    #[test]
    fn plano_oficial_por_operacao() {
        let set = plan_calls(&CloudOp::Set {
            items: vec![
                ("pontos".into(), "42".into()),
                ("tema".into(), "escuro".into()),
            ],
        })
        .expect("set");
        // saveStorageValue é unitário: 2 itens = 2 chamadas.
        assert_eq!(set.len(), 2);
        assert_eq!(set[0].custom_method, "saveStorageValue");
        assert_eq!(set[0].params_json, r#"{"key":"pontos","value":"42"}"#);

        let get = plan_calls(&CloudOp::Get { keys: keys(250) }).expect("get");
        assert_eq!(get.len(), 3); // 100+100+50
        assert!(get.iter().all(|c| c.custom_method == "getStorageValues"));

        let del = plan_calls(&CloudOp::Remove { keys: keys(3) }).expect("del");
        assert_eq!(del[0].custom_method, "deleteStorageValues");

        let ks = plan_calls(&CloudOp::Keys).expect("keys");
        assert_eq!(ks[0].custom_method, "getStorageKeys");
        assert_eq!(ks[0].params_json, "{}");
    }

    #[test]
    fn validacao_oficial_chave_valor() {
        assert!(validate_cloud_key("a_B-9").is_ok());
        assert!(validate_cloud_key("").is_err());
        assert!(validate_cloud_key("com ponto").is_err());
        assert!(validate_cloud_key(&"a".repeat(129)).is_err());
        assert!(validate_cloud_value(&"v".repeat(4096)).is_ok());
        assert!(validate_cloud_value(&"v".repeat(4097)).is_err());
        assert!(plan_calls(&CloudOp::Get { keys: vec![] }).is_err());
        assert!(plan_calls(&CloudOp::Get { keys: keys(1025) }).is_err());
    }

    #[test]
    fn tl_request_construtor_oficial() {
        let call = InvokeCall {
            custom_method: "saveStorageValue",
            params_json: r#"{"key":"a","value":"1"}"#.into(),
        };
        let req = build_tl_request(tl::enums::InputUser::UserSelf, &call);
        assert_eq!(req.custom_method, "saveStorageValue");
        assert_eq!(data_json_text(&req.params), r#"{"key":"a","value":"1"}"#);
        // 0x87fc5e7 = bots.invokeWebViewCustomMethod (schema oficial).
        use grammers_client::tl::Identifiable as _;
        assert_eq!(
            tl::functions::bots::InvokeWebViewCustomMethod::CONSTRUCTOR_ID,
            0x087f_c5e7
        );
    }

    #[test]
    fn parse_resultados_servidor() {
        let req = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let out = parse_call_result(
            "getStorageValues",
            &req,
            r#"{"a":"1","b":"","extra":"ignora"}"#,
        )
        .expect("get");
        let values = out.values.expect("values");
        assert_eq!(values["a"].as_deref(), Some("1"));
        assert_eq!(values["b"], None);
        assert_eq!(values["c"], None);

        let out = parse_call_result("getStorageKeys", &[], r#"["a","b"]"#).expect("keys");
        assert_eq!(out.keys, Some(vec!["a".into(), "b".into()]));
        let out = parse_call_result("getStorageKeys", &[], r#"{"keys":["x"]}"#).expect("keys2");
        assert_eq!(out.keys, Some(vec!["x".into()]));
        assert!(parse_call_result("getStorageKeys", &[], r#"[1]"#).is_err());
        assert!(parse_call_result("saveStorageValue", &[], "true").is_ok());
        assert!(parse_call_result("getStorageValues", &req, "lixo").is_err());
    }

    #[test]
    fn invoke_custom_method_generico_validado() {
        let call = generic_call("getRequestedContact", "{}").expect("ok");
        assert_eq!(call.method, "getRequestedContact");
        assert!(generic_call("com espaço", "{}").is_err());
        assert!(generic_call("ok", "[1,2]").is_err());
        assert!(generic_call("ok", "não-json").is_err());
        let big = format!("{{\"x\":\"{}\"}}", "a".repeat(MAX_CUSTOM_PARAMS_BYTES));
        assert!(generic_call("ok", &big).is_err());
    }

    #[test]
    fn fila_offline_coalesce_retry_ack() {
        let mut q = CloudWriteQueue::new();
        let s1 = q
            .enqueue(CloudOp::Set {
                items: vec![("pontos".into(), "1".into())],
            })
            .expect("e1");
        let s2 = q
            .enqueue(CloudOp::Set {
                items: vec![("pontos".into(), "2".into())],
            })
            .expect("e2");
        assert_ne!(s1, s2);
        assert_eq!(q.len(), 1, "mesma chave coalesce: última vence");
        assert_eq!(q.due(0).len(), 1);
        let delay = q.fail(s2, 10_000).expect("fail");
        assert_eq!(delay, 2000);
        assert!(q.due(10_000).is_empty());
        assert_eq!(q.due(12_000).len(), 1);
        q.ack(s2);
        assert!(q.is_empty());
        assert_eq!(retry_delay_ms(0), 1000);
        assert_eq!(retry_delay_ms(99), 60_000);
    }

    #[test]
    fn reconciliacao_servidor_vence() {
        let local: BTreeMap<String, String> = [
            ("a".into(), "velho".into()),
            ("apagada".into(), "x".into()),
            ("pendente".into(), "y".into()),
        ]
        .into_iter()
        .collect();
        let remote: BTreeMap<String, Option<String>> = [
            ("a".into(), Some("novo".into())),
            ("b".into(), Some("do outro aparelho".into())),
        ]
        .into_iter()
        .collect();
        let out = reconcile(&local, &remote, &["pendente".to_string()]);
        assert_eq!(out["a"], "novo");
        assert_eq!(out["b"], "do outro aparelho");
        assert!(!out.contains_key("apagada"));
        assert_eq!(out["pendente"], "y");
    }

    #[test]
    fn quotas_device_e_secure() {
        let quota = DeviceQuota::from_items([("k", "v")].into_iter());
        assert_eq!(quota.used_bytes, 2);
        assert!(quota.check_set("k", Some("v"), "valor maior").is_ok());
        let cheia = DeviceQuota {
            used_bytes: DEVICE_MAX_BYTES,
        };
        assert!(cheia.check_set("nova", None, "x").is_err());
        assert!(secure_check_set(9, false).is_ok());
        assert!(secure_check_set(10, false).is_err());
        assert!(secure_check_set(10, true).is_ok());
    }
}

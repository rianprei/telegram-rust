//! Ponte `Telegram.WebApp` (Mini Apps) sobre o runtime JS Boa.
//!
//! Contrato completo: `crates/miniapp/docs/WEBAPP-BRIDGE-CONTRACT.md`.
//!
//! Método (bridge-anything): contrato explícito primeiro; toda chamada JS→Rust
//! passa por UMA função host (`__tg_bridge(json)`) que valida tipos, tamanhos,
//! URLs e cores antes de enfileirar uma [`BridgeAction`]; entrada inválida é
//! recusada com exceção JS (nunca enfileirada, nunca panic). Eventos Rust→JS
//! entram por `__tg_dispatch(json)`. Sandbox: o Boa roda sem filesystem/rede —
//! só intrinsics ECMAScript + a função host; nenhum outro global é registrado.
//!
//! Dependências esperadas no `Cargo.toml` do crate (coordenador):
//! `boa_engine = "0.20"`, `serde_json = "1"`.
//!
//! API Boa 0.20.0 confirmada no código do registry local:
//! `ContextBuilder::new().job_queue(..).build()`,
//! `Context::set_runtime_limits(RuntimeLimits)`,
//! `Context::eval(Source::from_bytes(..))`,
//! `Context::register_global_builtin_callable(JsString, usize, NativeFunction)`,
//! `NativeFunction::from_copy_closure_with_captures(closure, captures: Trace)`,
//! `Context::run_jobs()`, `JsValue::as_string()`, `JsString::to_std_string_lossy()`,
//! `JsNativeError::typ().with_message(..)`.
//!
//! Limite de execução (anti-congelamento): `RuntimeLimits` do Boa mata
//! loop infinito/recursão/stack com erro `RuntimeLimit` NÃO capturável
//! por `try/catch` JS. O Boa não tem teto de microtasks, então a fila
//! de jobs é própria ([`BoundedJobQueue`]): `Promise.then` recursivo
//! também morre em vez de travar o cliente.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread::{self, Thread};

use boa_engine::builtins::promise::PromiseState;
use boa_engine::context::ContextBuilder;
use boa_engine::job::{FutureJob, JobQueue, NativeJob};
use boa_engine::module::{Module, ModuleLoader};
use boa_engine::vm::RuntimeLimits;
use boa_engine::{
    js_string, Context, Finalize, JsNativeError, JsValue, NativeFunction, Source, Trace,
};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Limites (salvaguardas)
// ---------------------------------------------------------------------------

/// `sendData`: limite oficial do Telegram (4096 bytes).
pub const MAX_SEND_DATA_BYTES: usize = 4096;
/// Mensagem JSON inteira JS→Rust (sendData + overhead de envelope).
pub const MAX_BRIDGE_MESSAGE_BYTES: usize = 128 * 1024;
/// Script da página avaliado de uma vez.
pub const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
/// Fila de ações pendentes; além disso a chamada é recusada (anti-flood).
pub const MAX_PENDING_ACTIONS: usize = 10_000;
/// URL máxima aceita em openLink/openTelegramLink.
pub const MAX_URL_BYTES: usize = 2048;
/// Texto do MainButton (limite prático do cliente oficial).
pub const MAX_MAIN_BUTTON_TEXT_CHARS: usize = 64;
/// Iterações de loop por frame JS antes do erro `RuntimeLimit`
/// (não capturável). Sem limite (`u64::MAX`, default do Boa) um
/// `while(true){}` congela o cliente para sempre. 10M é folga enorme
/// pra mini-app de UI (listas/formulários são milhares de iterações)
/// e mata o loop vazio em fração de segundo em release.
pub const MAX_LOOP_ITERATIONS: u64 = 10_000_000;
/// Profundidade máxima de recursão JS (default do Boa, explícito aqui
/// pra não depender de mudança de default upstream).
pub const MAX_RECURSION_DEPTH: usize = 512;
/// Tamanho máximo da pilha de valores da VM (default do Boa, explícito).
pub const MAX_JS_STACK_SIZE: usize = 10_240;
/// Microtasks (jobs de Promise) executadas por drenagem
/// (`eval`/`dispatch`). O Boa não limita isso: sem teto,
/// `function f(){ Promise.resolve().then(f) }` trava em `run_jobs`.
pub const MAX_MICROTASKS_PER_DRAIN: usize = 100_000;
/// Microtasks pendentes na fila; além disso o job é descartado
/// (anti-flood de memória via loop enfileirando promises).
pub const MAX_PENDING_MICROTASKS: usize = 100_000;

// ---------------------------------------------------------------------------
// Erros
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// JSON malformado ou envelope sem `method` string.
    Malformed(String),
    /// Método fora do contrato.
    UnknownMethod(String),
    /// Campo ausente ou de tipo errado.
    InvalidField {
        method: &'static str,
        field: &'static str,
    },
    /// Valor fora do domínio permitido (enum, cor, URL, tamanho...).
    Rejected {
        method: &'static str,
        reason: String,
    },
    /// Script acima de [`MAX_SCRIPT_BYTES`].
    ScriptTooLarge { bytes: usize },
    /// Erro de execução JS (mensagem do Boa; sem dados sensíveis).
    Js(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BridgeError::Malformed(m) => write!(f, "bridge: mensagem malformada: {m}"),
            BridgeError::UnknownMethod(m) => write!(f, "bridge: método desconhecido: {m}"),
            BridgeError::InvalidField { method, field } => {
                write!(f, "bridge: {method}: campo inválido/ausente: {field}")
            }
            BridgeError::Rejected { method, reason } => {
                write!(f, "bridge: {method} recusado: {reason}")
            }
            BridgeError::ScriptTooLarge { bytes } => {
                write!(f, "bridge: script de {bytes} bytes acima do limite")
            }
            BridgeError::Js(m) => write!(f, "bridge: erro JS: {m}"),
        }
    }
}

impl std::error::Error for BridgeError {}

// ---------------------------------------------------------------------------
// Tipos do contrato
// ---------------------------------------------------------------------------

/// `themeParams` do Telegram. Cores `#rrggbb`; campos ausentes = `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeParams {
    pub bg_color: Option<String>,
    pub text_color: Option<String>,
    pub hint_color: Option<String>,
    pub link_color: Option<String>,
    pub button_color: Option<String>,
    pub button_text_color: Option<String>,
    pub secondary_bg_color: Option<String>,
    pub header_bg_color: Option<String>,
    pub accent_text_color: Option<String>,
    pub section_bg_color: Option<String>,
    pub section_header_text_color: Option<String>,
    pub subtitle_text_color: Option<String>,
    pub destructive_text_color: Option<String>,
}

impl ThemeParams {
    /// Valida todas as cores presentes; recusa a primeira inválida.
    pub fn validate(&self) -> Result<(), BridgeError> {
        let fields: [(&str, &Option<String>); 13] = [
            ("bg_color", &self.bg_color),
            ("text_color", &self.text_color),
            ("hint_color", &self.hint_color),
            ("link_color", &self.link_color),
            ("button_color", &self.button_color),
            ("button_text_color", &self.button_text_color),
            ("secondary_bg_color", &self.secondary_bg_color),
            ("header_bg_color", &self.header_bg_color),
            ("accent_text_color", &self.accent_text_color),
            ("section_bg_color", &self.section_bg_color),
            ("section_header_text_color", &self.section_header_text_color),
            ("subtitle_text_color", &self.subtitle_text_color),
            ("destructive_text_color", &self.destructive_text_color),
        ];
        for (name, value) in fields {
            if let Some(c) = value {
                if !is_hex_color(c) {
                    return Err(BridgeError::Rejected {
                        method: "themeParams",
                        reason: format!("{name} não é cor #rrggbb"),
                    });
                }
            }
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        let fields: [(&str, &Option<String>); 13] = [
            ("bg_color", &self.bg_color),
            ("text_color", &self.text_color),
            ("hint_color", &self.hint_color),
            ("link_color", &self.link_color),
            ("button_color", &self.button_color),
            ("button_text_color", &self.button_text_color),
            ("secondary_bg_color", &self.secondary_bg_color),
            ("header_bg_color", &self.header_bg_color),
            ("accent_text_color", &self.accent_text_color),
            ("section_bg_color", &self.section_bg_color),
            ("section_header_text_color", &self.section_header_text_color),
            ("subtitle_text_color", &self.subtitle_text_color),
            ("destructive_text_color", &self.destructive_text_color),
        ];
        for (name, value) in fields {
            if let Some(c) = value {
                map.insert(name.to_string(), Value::String(c.clone()));
            }
        }
        Value::Object(map)
    }
}

/// Dados de inicialização entregues à página.
///
/// `init_data` é credencial assinada: NUNCA logar. O `Debug` é redigido.
#[derive(Clone)]
pub struct WebAppInit {
    /// Query string assinada (`WebApp.initData`). Nunca logada.
    pub init_data: String,
    /// `WebApp.initDataUnsafe` já parseado (não confiável p/ auth).
    pub init_data_unsafe: Value,
    /// Ex.: "android", "ios", "tdesktop", "web", "unknown".
    pub platform: String,
    /// Versão da Bot API suportada, ex.: "7.10".
    pub version: String,
    /// "light" ou "dark".
    pub color_scheme: String,
    pub theme_params: ThemeParams,
    pub viewport_height: f64,
    pub viewport_stable_height: f64,
    pub is_expanded: bool,
}

impl fmt::Debug for WebAppInit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebAppInit")
            .field("init_data", &"<redacted>")
            .field("init_data_unsafe", &"<redacted>")
            .field("platform", &self.platform)
            .field("version", &self.version)
            .field("color_scheme", &self.color_scheme)
            .field("theme_params", &self.theme_params)
            .field("viewport_height", &self.viewport_height)
            .field("viewport_stable_height", &self.viewport_stable_height)
            .field("is_expanded", &self.is_expanded)
            .finish()
    }
}

impl Default for WebAppInit {
    fn default() -> Self {
        WebAppInit {
            init_data: String::new(),
            init_data_unsafe: json!({}),
            platform: "unknown".to_string(),
            version: "7.10".to_string(),
            color_scheme: "light".to_string(),
            theme_params: ThemeParams::default(),
            viewport_height: 0.0,
            viewport_stable_height: 0.0,
            is_expanded: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainButtonState {
    pub text: String,
    pub color: Option<String>,
    pub text_color: Option<String>,
    pub is_visible: bool,
    pub is_active: bool,
    pub is_progress_visible: bool,
}

impl Default for MainButtonState {
    fn default() -> Self {
        MainButtonState {
            text: "CONTINUE".to_string(),
            color: None,
            text_color: None,
            is_visible: false,
            is_active: true,
            is_progress_visible: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackButtonState {
    pub is_visible: bool,
}

/// `SecondaryButton` (Bot API 7.10+): igual ao MainButton, com posição.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondaryButtonState {
    pub text: String,
    pub color: Option<String>,
    pub text_color: Option<String>,
    pub is_visible: bool,
    pub is_active: bool,
    pub is_progress_visible: bool,
    /// "left" | "right" | "top" | "bottom" (validado).
    pub position: String,
}
impl Default for SecondaryButtonState {
    fn default() -> Self {
        SecondaryButtonState {
            text: "CANCEL".to_string(),
            color: None,
            text_color: None,
            is_visible: false,
            is_active: true,
            is_progress_visible: false,
            position: "left".to_string(),
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SettingsButtonState {
    pub is_visible: bool,
}

/// Namespace de storage da WebApp. NENHUM sincroniza com os servidores
/// do Telegram neste cliente (ver contrato): o motor persiste local
/// cifrado quando o host configura; sem host, memória da sessão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageNamespace {
    Cloud,
    Device,
    Secure,
}
impl StorageNamespace {
    pub fn as_str(&self) -> &'static str {
        match self {
            StorageNamespace::Cloud => "cloud",
            StorageNamespace::Device => "device",
            StorageNamespace::Secure => "secure",
        }
    }
}
/// Operação de storage já validada (chaves/valores nos limites oficiais).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageOperation {
    Get { keys: Vec<String> },
    Set { items: Vec<(String, String)> },
    Remove { keys: Vec<String> },
    Keys,
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapticImpact {
    Light,
    Medium,
    Heavy,
    Rigid,
    Soft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapticNotification {
    Error,
    Success,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupButton {
    pub id: String,
    /// "default" | "ok" | "close" | "cancel" | "destructive"
    pub kind: String,
    pub text: Option<String>,
}

/// Ação JS→Rust já validada. O app consome via [`MiniAppRuntime::take_actions`].
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeAction {
    Ready,
    Expand,
    Close,
    /// Validado: ≤ [`MAX_SEND_DATA_BYTES`] bytes.
    SendData(String),
    /// Validado: http/https apenas.
    OpenLink {
        url: String,
        try_instant_view: bool,
    },
    /// Validado: `https://t.me/...` ou `tg://...`.
    OpenTelegramLink {
        url: String,
    },
    ShowAlert {
        message: String,
        callback_id: Option<u64>,
    },
    ShowConfirm {
        message: String,
        callback_id: Option<u64>,
    },
    ShowPopup {
        title: Option<String>,
        message: String,
        buttons: Vec<PopupButton>,
        callback_id: Option<u64>,
    },
    HapticImpact(HapticImpact),
    HapticNotification(HapticNotification),
    HapticSelectionChanged,
    SetMainButton(MainButtonState),
    SetBackButton(BackButtonState),
    /// `#rrggbb` ou palavra-chave oficial ("bg_color"/"secondary_bg_color").
    SetHeaderColor(String),
    SetBackgroundColor(String),
    SetBottomBarColor(String),
    EnableClosingConfirmation,
    DisableClosingConfirmation,
    EnableVerticalSwipes,
    DisableVerticalSwipes,
    RequestWriteAccess {
        callback_id: Option<u64>,
    },
    RequestContact {
        callback_id: Option<u64>,
    },
    /// `switchInlineQuery(query, chat_types)` — chat_types ⊂ users/bots/groups/channels.
    SwitchInlineQuery {
        query: String,
        chat_types: Vec<String>,
    },
    /// `openInvoice(url, callback)` — url https validada.
    OpenInvoice {
        url: String,
        callback_id: Option<u64>,
    },
    /// `readTextFromClipboard(callback)`.
    ReadTextFromClipboard {
        callback_id: Option<u64>,
    },
    SetSecondaryButton(SecondaryButtonState),
    SetSettingsButton(SettingsButtonState),
    RequestFullscreen,
    ExitFullscreen,
    LockOrientation,
    UnlockOrientation,
    /// Cloud/Device/SecureStorage: o motor executa e responde com
    /// [`BridgeEvent::StorageResult`] (não vai pro host da UI).
    Storage {
        namespace: StorageNamespace,
        operation: StorageOperation,
        callback_id: Option<u64>,
    },
    /// `invokeCustomMethod(method, params, cb)`: o motor enfileira
    /// p/ o host (Command do app p/ o servidor do bot); a resposta
    /// volta em [`BridgeEvent::CustomMethodInvoked`].
    InvokeCustomMethod {
        method: String,
        params: Value,
        callback_id: Option<u64>,
    },
    /// BiometricManager: o motor valida com a máquina de
    /// `platform.rs` e enfileira p/ o host quando há hardware.
    BiometryInit {
        callback_id: Option<u64>,
    },
    BiometryRequestAccess {
        reason: Option<String>,
        callback_id: Option<u64>,
    },
    BiometryAuthenticate {
        reason: Option<String>,
        callback_id: Option<u64>,
    },
    BiometryUpdateToken {
        token: String,
        callback_id: Option<u64>,
    },
    BiometryOpenSettings,
    /// `SecureStorage.restoreItem(key, cb)`: o motor enfileira o
    /// pedido p/ o host (consentimento + valor recuperável do
    /// Keystore/backup); sem tombstone, erro imediato.
    SecureStorageRestore {
        key: String,
        callback_id: Option<u64>,
    },
    /// Sensores (8.0+): `kind` = accelerometer/gyroscope/
    /// device_orientation; refresh já limitado a 20..=1000 ms.
    SensorStart {
        kind: String,
        refresh_rate: Option<u32>,
        need_absolute: bool,
        callback_id: Option<u64>,
    },
    SensorStop {
        kind: String,
        callback_id: Option<u64>,
    },
}

/// Evento Rust→JS. Serializado e entregue via `__tg_dispatch(json)`.
#[allow(clippy::large_enum_variant)] // eventos raros; API direta vale mais
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    MainButtonClicked,
    BackButtonClicked,
    SettingsButtonClicked,
    ViewportChanged {
        height: f64,
        stable_height: f64,
        is_expanded: bool,
        is_state_stable: bool,
    },
    ThemeChanged {
        color_scheme: String,
        theme_params: ThemeParams,
    },
    /// Resposta a showAlert/showConfirm/showPopup (callback_id da ação).
    PopupClosed {
        callback_id: Option<u64>,
        button_id: Option<String>,
    },
    /// Resposta a showConfirm: `confirmed` vira o argumento do callback.
    ConfirmClosed {
        callback_id: Option<u64>,
        confirmed: bool,
    },
    AlertClosed {
        callback_id: Option<u64>,
    },
    InvoiceClosed {
        url: String,
        status: String,
        callback_id: Option<u64>,
    },
    WriteAccessRequested {
        callback_id: Option<u64>,
        status: String,
    },
    ContactRequested {
        callback_id: Option<u64>,
        status: String,
    },
    ClipboardTextReceived {
        callback_id: Option<u64>,
        data: Option<String>,
    },
    Activated,
    Deactivated,
    SecondaryButtonClicked,
    FullscreenChanged {
        is_fullscreen: bool,
    },
    /// `error`: "UNSUPPORTED" | "ALREADY_FULLSCREEN" | "NOT_FULLSCREEN"…
    FullscreenFailed {
        error: String,
    },
    StorageResult {
        callback_id: Option<u64>,
        error: Option<String>,
        /// Para get/getItems: mapa chave->valor (ausente = não existe).
        values: Option<std::collections::BTreeMap<String, Option<String>>>,
        /// Para getKeys.
        keys: Option<Vec<String>>,
        /// SecureStorage.getItem: chave ausente mas restaurável.
        can_restore: Option<bool>,
    },
    /// Resposta de `invokeCustomMethod`: callback(error, result).
    CustomMethodInvoked {
        callback_id: Option<u64>,
        error: Option<String>,
        result: Option<Value>,
    },
    /// Evento de plataforma com nome/payload oficiais
    /// (`platform::PlatformEvent`): biometria e sensores. O
    /// `callback_id` resolve o callback pendente da operação.
    Platform {
        name: String,
        payload: Value,
        callback_id: Option<u64>,
    },
    SafeAreaChanged {
        top: f64,
        bottom: f64,
        left: f64,
        right: f64,
    },
    ContentSafeAreaChanged {
        top: f64,
        bottom: f64,
        left: f64,
        right: f64,
    },
}

impl BridgeEvent {
    fn to_json(&self) -> Value {
        match self {
            BridgeEvent::MainButtonClicked => json!({"event": "mainButtonClicked"}),
            BridgeEvent::BackButtonClicked => json!({"event": "backButtonClicked"}),
            BridgeEvent::SettingsButtonClicked => json!({"event": "settingsButtonClicked"}),
            BridgeEvent::ViewportChanged {
                height,
                stable_height,
                is_expanded,
                is_state_stable,
            } => {
                json!({"event": "viewportChanged", "height": height,
                       "stable_height": stable_height, "is_expanded": is_expanded,
                       "is_state_stable": is_state_stable})
            }
            BridgeEvent::ThemeChanged {
                color_scheme,
                theme_params,
            } => {
                json!({"event": "themeChanged", "color_scheme": color_scheme,
                       "theme_params": theme_params.to_json()})
            }
            BridgeEvent::PopupClosed {
                callback_id,
                button_id,
            } => {
                json!({"event": "popupClosed", "callback_id": callback_id, "button_id": button_id})
            }
            BridgeEvent::ConfirmClosed {
                callback_id,
                confirmed,
            } => {
                json!({"event": "confirmClosed", "callback_id": callback_id, "confirmed": confirmed})
            }
            BridgeEvent::AlertClosed { callback_id } => {
                json!({"event": "alertClosed", "callback_id": callback_id})
            }
            BridgeEvent::InvoiceClosed {
                url,
                status,
                callback_id,
            } => {
                json!({"event": "invoiceClosed", "url": url, "status": status,
                       "callback_id": callback_id})
            }
            BridgeEvent::WriteAccessRequested {
                callback_id,
                status,
            } => {
                json!({"event": "writeAccessRequested", "callback_id": callback_id, "status": status})
            }
            BridgeEvent::ContactRequested {
                callback_id,
                status,
            } => {
                json!({"event": "contactRequested", "callback_id": callback_id, "status": status})
            }
            BridgeEvent::ClipboardTextReceived { callback_id, data } => {
                json!({"event": "clipboardTextReceived", "callback_id": callback_id, "data": data})
            }
            BridgeEvent::Activated => json!({"event": "activated"}),
            BridgeEvent::Deactivated => json!({"event": "deactivated"}),
            BridgeEvent::SecondaryButtonClicked => json!({"event": "secondaryButtonClicked"}),
            BridgeEvent::FullscreenChanged { is_fullscreen } => {
                json!({"event": "fullscreenChanged", "is_fullscreen": is_fullscreen})
            }
            BridgeEvent::FullscreenFailed { error } => {
                json!({"event": "fullscreenFailed", "error": error})
            }
            BridgeEvent::StorageResult {
                callback_id,
                error,
                values,
                keys,
                can_restore,
            } => {
                json!({"event": "storageResult", "callback_id": callback_id,
                       "error": error, "values": values, "keys": keys,
                       "can_restore": can_restore})
            }
            BridgeEvent::CustomMethodInvoked {
                callback_id,
                error,
                result,
            } => {
                json!({"event": "customMethodInvoked",
                       "callback_id": callback_id, "error": error,
                       "result": result})
            }
            BridgeEvent::Platform {
                name,
                payload,
                callback_id,
            } => {
                json!({"event": "platform", "name": name,
                       "payload": payload, "callback_id": callback_id})
            }
            BridgeEvent::SafeAreaChanged {
                top,
                bottom,
                left,
                right,
            } => {
                json!({"event": "safeAreaChanged", "top": top, "bottom": bottom,
                       "left": left, "right": right})
            }
            BridgeEvent::ContentSafeAreaChanged {
                top,
                bottom,
                left,
                right,
            } => {
                json!({"event": "contentSafeAreaChanged", "top": top, "bottom": bottom,
                       "left": left, "right": right})
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Validação (salvaguardas do contrato)
// ---------------------------------------------------------------------------

/// `#rrggbb` exato (formato oficial do Telegram).
pub fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn validate_theme_color(method: &'static str, s: &str) -> Result<String, BridgeError> {
    if is_hex_color(s) || s == "bg_color" || s == "secondary_bg_color" {
        Ok(s.to_string())
    } else {
        Err(BridgeError::Rejected {
            method,
            reason: "cor deve ser #rrggbb, bg_color ou secondary_bg_color".to_string(),
        })
    }
}

/// URL http/https com host não-vazio, sem espaços/controles. Recusa
/// `javascript:`, `data:`, `file:` etc. por construção (allowlist de scheme).
pub fn validate_http_url(method: &'static str, url: &str) -> Result<String, BridgeError> {
    let reject = |reason: &str| BridgeError::Rejected {
        method,
        reason: reason.to_string(),
    };
    if url.len() > MAX_URL_BYTES {
        return Err(reject("url acima do limite"));
    }
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return Err(reject("url com espaço/controle"));
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| reject("scheme não permitido (só http/https)"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || !host.contains('.') && host != "localhost" {
        return Err(reject("host inválido"));
    }
    Ok(url.to_string())
}

/// `https://t.me/...` ou `tg://...` apenas.
pub fn validate_telegram_url(method: &'static str, url: &str) -> Result<String, BridgeError> {
    let reject = |reason: &str| BridgeError::Rejected {
        method,
        reason: reason.to_string(),
    };
    if url.len() > MAX_URL_BYTES || url.chars().any(|c| c.is_control() || c == ' ') {
        return Err(reject("url inválida"));
    }
    if url.starts_with("tg://") && url.len() > "tg://".len() {
        return Ok(url.to_string());
    }
    if url.starts_with("https://t.me/") && url.len() > "https://t.me/".len() {
        return Ok(url.to_string());
    }
    Err(reject("só https://t.me/... ou tg://..."))
}

fn req_str<'a>(
    method: &'static str,
    obj: &'a Value,
    field: &'static str,
) -> Result<&'a str, BridgeError> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or(BridgeError::InvalidField { method, field })
}

fn opt_str<'a>(
    method: &'static str,
    obj: &'a Value,
    field: &'static str,
) -> Result<Option<&'a str>, BridgeError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or(BridgeError::InvalidField { method, field }),
    }
}

fn opt_bool(
    method: &'static str,
    obj: &Value,
    field: &'static str,
) -> Result<Option<bool>, BridgeError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or(BridgeError::InvalidField { method, field }),
    }
}

fn opt_callback_id(method: &'static str, obj: &Value) -> Result<Option<u64>, BridgeError> {
    match obj.get("callback_id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or(BridgeError::InvalidField {
            method,
            field: "callback_id",
        }),
    }
}

fn bounded_text(
    method: &'static str,
    field: &'static str,
    s: &str,
    max_chars: usize,
) -> Result<String, BridgeError> {
    if s.chars().count() > max_chars {
        return Err(BridgeError::Rejected {
            method,
            reason: format!("{field} acima de {max_chars} caracteres"),
        });
    }
    Ok(s.to_string())
}

/// Limites oficiais do CloudStorage: chave 1–128 chars `[A-Za-z0-9_-]`,
/// valor até 4096 chars, até 1024 itens (teto do store, no motor).
pub const MAX_STORAGE_KEY_CHARS: usize = 128;
pub const MAX_STORAGE_VALUE_CHARS: usize = 4096;
pub const MAX_STORAGE_KEYS_PER_CALL: usize = 100;

fn validate_storage_key(method: &'static str, key: &str) -> Result<String, BridgeError> {
    let n = key.chars().count();
    if n == 0
        || n > MAX_STORAGE_KEY_CHARS
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(BridgeError::Rejected {
            method,
            reason: "chave de storage inválida (1-128 chars [A-Za-z0-9_-])".to_string(),
        });
    }
    Ok(key.to_string())
}
fn validate_key_for(
    method: &'static str,
    namespace: StorageNamespace,
    key: &str,
) -> Result<String, BridgeError> {
    match namespace {
        // Cloud: regra oficial 1-128 [A-Za-z0-9_-].
        StorageNamespace::Cloud => validate_storage_key(method, key),
        // Device/Secure: regra local de platform_storage
        // (1-256 chars sem controle).
        _ => crate::platform_storage::validate_local_key(key)
            .map(|()| key.to_string())
            .map_err(|e| BridgeError::Rejected {
                method,
                reason: format!("chave de storage inválida: {e}"),
            }),
    }
}
fn storage_keys(
    method: &'static str,
    namespace: StorageNamespace,
    p: &Value,
) -> Result<Vec<String>, BridgeError> {
    let arr = p
        .get("keys")
        .and_then(Value::as_array)
        .ok_or(BridgeError::InvalidField {
            method,
            field: "keys",
        })?;
    if arr.is_empty() || arr.len() > MAX_STORAGE_KEYS_PER_CALL {
        return Err(BridgeError::Rejected {
            method,
            reason: "keys deve ter 1..=100 itens".to_string(),
        });
    }
    arr.iter()
        .map(|v| {
            let k = v.as_str().ok_or(BridgeError::InvalidField {
                method,
                field: "keys",
            })?;
            validate_key_for(method, namespace, k)
        })
        .collect()
}
fn parse_storage(method: &'static str, p: &Value) -> Result<BridgeAction, BridgeError> {
    let namespace = match req_str(method, p, "namespace")? {
        "cloud" => StorageNamespace::Cloud,
        "device" => StorageNamespace::Device,
        "secure" => StorageNamespace::Secure,
        _ => {
            return Err(BridgeError::Rejected {
                method,
                reason: "namespace de storage desconhecido".to_string(),
            })
        }
    };
    let operation = match req_str(method, p, "operation")? {
        "get" => StorageOperation::Get {
            keys: storage_keys(method, namespace, p)?,
        },
        "remove" => StorageOperation::Remove {
            keys: storage_keys(method, namespace, p)?,
        },
        "restore" => {
            if namespace != StorageNamespace::Secure {
                return Err(BridgeError::Rejected {
                    method,
                    reason: "restoreItem só existe no SecureStorage".to_string(),
                });
            }
            return Ok(BridgeAction::SecureStorageRestore {
                key: validate_key_for(method, namespace, req_str(method, p, "key")?)?,
                callback_id: opt_callback_id(method, p)?,
            });
        }
        "keys" => StorageOperation::Keys,
        "clear" => StorageOperation::Clear,
        "set" => {
            let obj =
                p.get("items")
                    .and_then(Value::as_object)
                    .ok_or(BridgeError::InvalidField {
                        method,
                        field: "items",
                    })?;
            if obj.is_empty() || obj.len() > MAX_STORAGE_KEYS_PER_CALL {
                return Err(BridgeError::Rejected {
                    method,
                    reason: "items deve ter 1..=100 itens".to_string(),
                });
            }
            let mut items = Vec::with_capacity(obj.len());
            // Cloud: 4096 chars oficiais. Device/Secure: teto nosso
            // maior (a quota de bytes/itens é do motor).
            let value_cap = match namespace {
                StorageNamespace::Cloud => MAX_STORAGE_VALUE_CHARS,
                _ => 64 * 1024,
            };
            for (k, v) in obj {
                let key = validate_key_for(method, namespace, k)?;
                let value = v.as_str().ok_or(BridgeError::InvalidField {
                    method,
                    field: "items",
                })?;
                if value.chars().count() > value_cap {
                    return Err(BridgeError::Rejected {
                        method,
                        reason: format!("valor de storage acima de {value_cap} caracteres"),
                    });
                }
                items.push((key, value.to_string()));
            }
            StorageOperation::Set { items }
        }
        _ => {
            return Err(BridgeError::Rejected {
                method,
                reason: "operação de storage desconhecida".to_string(),
            })
        }
    };
    Ok(BridgeAction::Storage {
        namespace,
        operation,
        callback_id: opt_callback_id(method, p)?,
    })
}
type ButtonStateParts = (String, Option<String>, Option<String>, bool, bool, bool);
fn parse_button_state(method: &'static str, p: &Value) -> Result<ButtonStateParts, BridgeError> {
    let mut text = "CONTINUE".to_string();
    if let Some(t) = opt_str(method, p, "text")? {
        text = bounded_text(method, "text", t, MAX_MAIN_BUTTON_TEXT_CHARS)?;
    }
    let color = match opt_str(method, p, "color")? {
        Some(c) if is_hex_color(c) => Some(c.to_string()),
        Some(_) => {
            return Err(BridgeError::Rejected {
                method,
                reason: "color não é #rrggbb".to_string(),
            })
        }
        None => None,
    };
    let text_color = match opt_str(method, p, "text_color")? {
        Some(c) if is_hex_color(c) => Some(c.to_string()),
        Some(_) => {
            return Err(BridgeError::Rejected {
                method,
                reason: "text_color não é #rrggbb".to_string(),
            })
        }
        None => None,
    };
    Ok((
        text,
        color,
        text_color,
        opt_bool(method, p, "is_visible")?.unwrap_or(false),
        opt_bool(method, p, "is_active")?.unwrap_or(true),
        opt_bool(method, p, "is_progress_visible")?.unwrap_or(false),
    ))
}

fn opt_reason(method: &'static str, p: &Value) -> Result<Option<String>, BridgeError> {
    let raw = opt_str(method, p, "reason")?;
    crate::platform::validate_reason(raw).map_err(|e| BridgeError::Rejected {
        method,
        reason: e.to_string(),
    })
}

/// Parse + validação de uma mensagem `__tg_bridge(json)`. É o único caminho
/// JS→Rust: o que não passa aqui não vira ação.
pub fn parse_bridge_message(raw: &str) -> Result<BridgeAction, BridgeError> {
    if raw.len() > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(BridgeError::Rejected {
            method: "bridge",
            reason: "mensagem acima do limite".to_string(),
        });
    }
    let v: Value = serde_json::from_str(raw).map_err(|e| BridgeError::Malformed(e.to_string()))?;
    let method = v
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| BridgeError::Malformed("sem campo method string".to_string()))?
        .to_string();
    let p = v.get("params").cloned().unwrap_or_else(|| json!({}));
    if !p.is_object() {
        return Err(BridgeError::Malformed("params não é objeto".to_string()));
    }

    match method.as_str() {
        "ready" => Ok(BridgeAction::Ready),
        "expand" => Ok(BridgeAction::Expand),
        "close" => Ok(BridgeAction::Close),
        "sendData" => {
            let data = req_str("sendData", &p, "data")?;
            if data.len() > MAX_SEND_DATA_BYTES {
                return Err(BridgeError::Rejected {
                    method: "sendData",
                    reason: format!("{} bytes > {MAX_SEND_DATA_BYTES}", data.len()),
                });
            }
            Ok(BridgeAction::SendData(data.to_string()))
        }
        "openLink" => {
            let url = validate_http_url("openLink", req_str("openLink", &p, "url")?)?;
            let iv = opt_bool("openLink", &p, "try_instant_view")?.unwrap_or(false);
            Ok(BridgeAction::OpenLink {
                url,
                try_instant_view: iv,
            })
        }
        "openTelegramLink" => {
            let url =
                validate_telegram_url("openTelegramLink", req_str("openTelegramLink", &p, "url")?)?;
            Ok(BridgeAction::OpenTelegramLink { url })
        }
        "showAlert" => Ok(BridgeAction::ShowAlert {
            message: bounded_text(
                "showAlert",
                "message",
                req_str("showAlert", &p, "message")?,
                256,
            )?,
            callback_id: opt_callback_id("showAlert", &p)?,
        }),
        "showConfirm" => Ok(BridgeAction::ShowConfirm {
            message: bounded_text(
                "showConfirm",
                "message",
                req_str("showConfirm", &p, "message")?,
                256,
            )?,
            callback_id: opt_callback_id("showConfirm", &p)?,
        }),
        "showPopup" => {
            let title = match opt_str("showPopup", &p, "title")? {
                Some(t) => Some(bounded_text("showPopup", "title", t, 64)?),
                None => None,
            };
            let message = bounded_text(
                "showPopup",
                "message",
                req_str("showPopup", &p, "message")?,
                256,
            )?;
            let raw_buttons =
                p.get("buttons")
                    .and_then(Value::as_array)
                    .ok_or(BridgeError::InvalidField {
                        method: "showPopup",
                        field: "buttons",
                    })?;
            if raw_buttons.is_empty() || raw_buttons.len() > 3 {
                return Err(BridgeError::Rejected {
                    method: "showPopup",
                    reason: "buttons deve ter 1..=3 itens".to_string(),
                });
            }
            let mut buttons = Vec::with_capacity(raw_buttons.len());
            for b in raw_buttons {
                let id = bounded_text(
                    "showPopup",
                    "buttons[].id",
                    b.get("id").and_then(Value::as_str).unwrap_or(""),
                    64,
                )?;
                let kind = b.get("type").and_then(Value::as_str).unwrap_or("default");
                if !matches!(kind, "default" | "ok" | "close" | "cancel" | "destructive") {
                    return Err(BridgeError::Rejected {
                        method: "showPopup",
                        reason: format!("tipo de botão inválido: {kind}"),
                    });
                }
                let text = match b.get("text").and_then(Value::as_str) {
                    Some(t) => Some(bounded_text("showPopup", "buttons[].text", t, 64)?),
                    None => None,
                };
                if matches!(kind, "default" | "destructive")
                    && text.as_deref().unwrap_or("").is_empty()
                {
                    return Err(BridgeError::Rejected {
                        method: "showPopup",
                        reason: "botão default/destructive exige text".to_string(),
                    });
                }
                buttons.push(PopupButton {
                    id,
                    kind: kind.to_string(),
                    text,
                });
            }
            Ok(BridgeAction::ShowPopup {
                title,
                message,
                buttons,
                callback_id: opt_callback_id("showPopup", &p)?,
            })
        }
        "hapticImpact" => {
            let style = req_str("hapticImpact", &p, "style")?;
            let impact = match style {
                "light" => HapticImpact::Light,
                "medium" => HapticImpact::Medium,
                "heavy" => HapticImpact::Heavy,
                "rigid" => HapticImpact::Rigid,
                "soft" => HapticImpact::Soft,
                other => {
                    return Err(BridgeError::Rejected {
                        method: "hapticImpact",
                        reason: format!("style inválido: {other}"),
                    })
                }
            };
            Ok(BridgeAction::HapticImpact(impact))
        }
        "hapticNotification" => {
            let kind = req_str("hapticNotification", &p, "type")?;
            let n = match kind {
                "error" => HapticNotification::Error,
                "success" => HapticNotification::Success,
                "warning" => HapticNotification::Warning,
                other => {
                    return Err(BridgeError::Rejected {
                        method: "hapticNotification",
                        reason: format!("type inválido: {other}"),
                    })
                }
            };
            Ok(BridgeAction::HapticNotification(n))
        }
        "hapticSelection" => Ok(BridgeAction::HapticSelectionChanged),
        "setMainButton" => {
            let mut st = MainButtonState::default();
            if let Some(t) = opt_str("setMainButton", &p, "text")? {
                st.text = bounded_text("setMainButton", "text", t, MAX_MAIN_BUTTON_TEXT_CHARS)?;
            }
            if let Some(c) = opt_str("setMainButton", &p, "color")? {
                if !is_hex_color(c) {
                    return Err(BridgeError::Rejected {
                        method: "setMainButton",
                        reason: "color não é #rrggbb".to_string(),
                    });
                }
                st.color = Some(c.to_string());
            }
            if let Some(c) = opt_str("setMainButton", &p, "text_color")? {
                if !is_hex_color(c) {
                    return Err(BridgeError::Rejected {
                        method: "setMainButton",
                        reason: "text_color não é #rrggbb".to_string(),
                    });
                }
                st.text_color = Some(c.to_string());
            }
            st.is_visible = opt_bool("setMainButton", &p, "is_visible")?.unwrap_or(false);
            st.is_active = opt_bool("setMainButton", &p, "is_active")?.unwrap_or(true);
            st.is_progress_visible =
                opt_bool("setMainButton", &p, "is_progress_visible")?.unwrap_or(false);
            Ok(BridgeAction::SetMainButton(st))
        }
        "setBackButton" => Ok(BridgeAction::SetBackButton(BackButtonState {
            is_visible: opt_bool("setBackButton", &p, "is_visible")?.unwrap_or(false),
        })),
        "setHeaderColor" => Ok(BridgeAction::SetHeaderColor(validate_theme_color(
            "setHeaderColor",
            req_str("setHeaderColor", &p, "color")?,
        )?)),
        "setBackgroundColor" => Ok(BridgeAction::SetBackgroundColor(validate_theme_color(
            "setBackgroundColor",
            req_str("setBackgroundColor", &p, "color")?,
        )?)),
        "setBottomBarColor" => Ok(BridgeAction::SetBottomBarColor(validate_theme_color(
            "setBottomBarColor",
            req_str("setBottomBarColor", &p, "color")?,
        )?)),
        "enableClosingConfirmation" => Ok(BridgeAction::EnableClosingConfirmation),
        "disableClosingConfirmation" => Ok(BridgeAction::DisableClosingConfirmation),
        "enableVerticalSwipes" => Ok(BridgeAction::EnableVerticalSwipes),
        "disableVerticalSwipes" => Ok(BridgeAction::DisableVerticalSwipes),
        "requestWriteAccess" => Ok(BridgeAction::RequestWriteAccess {
            callback_id: opt_callback_id("requestWriteAccess", &p)?,
        }),
        "requestContact" => Ok(BridgeAction::RequestContact {
            callback_id: opt_callback_id("requestContact", &p)?,
        }),
        "switchInlineQuery" => {
            let query = bounded_text(
                "switchInlineQuery",
                "query",
                req_str("switchInlineQuery", &p, "query")?,
                256,
            )?;
            let mut chat_types = Vec::new();
            if let Some(arr) = p.get("chat_types") {
                let arr = arr.as_array().ok_or(BridgeError::InvalidField {
                    method: "switchInlineQuery",
                    field: "chat_types",
                })?;
                for item in arr {
                    let s = item.as_str().ok_or(BridgeError::InvalidField {
                        method: "switchInlineQuery",
                        field: "chat_types",
                    })?;
                    if !matches!(s, "users" | "bots" | "groups" | "channels") {
                        return Err(BridgeError::Rejected {
                            method: "switchInlineQuery",
                            reason: format!("chat_type inválido: {s}"),
                        });
                    }
                    chat_types.push(s.to_string());
                }
            }
            Ok(BridgeAction::SwitchInlineQuery { query, chat_types })
        }
        "openInvoice" => {
            let url = validate_http_url("openInvoice", req_str("openInvoice", &p, "url")?)?;
            if !url.starts_with("https://") {
                return Err(BridgeError::Rejected {
                    method: "openInvoice",
                    reason: "invoice exige https".to_string(),
                });
            }
            Ok(BridgeAction::OpenInvoice {
                url,
                callback_id: opt_callback_id("openInvoice", &p)?,
            })
        }
        "readTextFromClipboard" => Ok(BridgeAction::ReadTextFromClipboard {
            callback_id: opt_callback_id("readTextFromClipboard", &p)?,
        }),
        "setSecondaryButton" => {
            let (text, color, text_color, is_visible, is_active, is_progress_visible) =
                parse_button_state("setSecondaryButton", &p)?;
            let position = opt_str("setSecondaryButton", &p, "position")?
                .unwrap_or("left")
                .to_string();
            if !matches!(position.as_str(), "left" | "right" | "top" | "bottom") {
                return Err(BridgeError::Rejected {
                    method: "setSecondaryButton",
                    reason: "position deve ser left/right/top/bottom".to_string(),
                });
            }
            Ok(BridgeAction::SetSecondaryButton(SecondaryButtonState {
                text,
                color,
                text_color,
                is_visible,
                is_active,
                is_progress_visible,
                position,
            }))
        }
        "setSettingsButton" => Ok(BridgeAction::SetSettingsButton(SettingsButtonState {
            is_visible: opt_bool("setSettingsButton", &p, "is_visible")?.unwrap_or(false),
        })),
        "requestFullscreen" => Ok(BridgeAction::RequestFullscreen),
        "exitFullscreen" => Ok(BridgeAction::ExitFullscreen),
        "lockOrientation" => Ok(BridgeAction::LockOrientation),
        "unlockOrientation" => Ok(BridgeAction::UnlockOrientation),
        "storage" => parse_storage("storage", &p),
        "invokeCustomMethod" => {
            let method_name = bounded_text(
                "invokeCustomMethod",
                "method",
                req_str("invokeCustomMethod", &p, "method")?,
                128,
            )?;
            if method_name.is_empty()
                || !method_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
            {
                return Err(BridgeError::Rejected {
                    method: "invokeCustomMethod",
                    reason: "method inválido".to_string(),
                });
            }
            let params = p.get("params").cloned().unwrap_or(Value::Null);
            if !params.is_object() && !params.is_null() {
                return Err(BridgeError::InvalidField {
                    method: "invokeCustomMethod",
                    field: "params",
                });
            }
            Ok(BridgeAction::InvokeCustomMethod {
                method: method_name,
                params,
                callback_id: opt_callback_id("invokeCustomMethod", &p)?,
            })
        }
        "biometryInit" => Ok(BridgeAction::BiometryInit {
            callback_id: opt_callback_id("biometryInit", &p)?,
        }),
        "biometryRequestAccess" => Ok(BridgeAction::BiometryRequestAccess {
            reason: opt_reason("biometryRequestAccess", &p)?,
            callback_id: opt_callback_id("biometryRequestAccess", &p)?,
        }),
        "biometryAuthenticate" => Ok(BridgeAction::BiometryAuthenticate {
            reason: opt_reason("biometryAuthenticate", &p)?,
            callback_id: opt_callback_id("biometryAuthenticate", &p)?,
        }),
        "biometryUpdateToken" => {
            let token = req_str("biometryUpdateToken", &p, "token")?;
            crate::platform::validate_token(token).map_err(|e| BridgeError::Rejected {
                method: "biometryUpdateToken",
                reason: e.to_string(),
            })?;
            Ok(BridgeAction::BiometryUpdateToken {
                token: token.to_string(),
                callback_id: opt_callback_id("biometryUpdateToken", &p)?,
            })
        }
        "biometryOpenSettings" => Ok(BridgeAction::BiometryOpenSettings),
        "sensorStart" => {
            let kind = req_str("sensorStart", &p, "kind")?.to_string();
            if !matches!(
                kind.as_str(),
                "accelerometer" | "gyroscope" | "device_orientation"
            ) {
                return Err(BridgeError::Rejected {
                    method: "sensorStart",
                    reason: "kind de sensor inválido".to_string(),
                });
            }
            let refresh_rate = match p.get("refresh_rate") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_u64().filter(|ms| (20..=1000).contains(ms)).ok_or(
                    BridgeError::InvalidField {
                        method: "sensorStart",
                        field: "refresh_rate",
                    },
                )? as u32),
            };
            Ok(BridgeAction::SensorStart {
                kind,
                refresh_rate,
                need_absolute: opt_bool("sensorStart", &p, "need_absolute")?.unwrap_or(false),
                callback_id: opt_callback_id("sensorStart", &p)?,
            })
        }
        "sensorStop" => {
            let kind = req_str("sensorStop", &p, "kind")?.to_string();
            if !matches!(
                kind.as_str(),
                "accelerometer" | "gyroscope" | "device_orientation"
            ) {
                return Err(BridgeError::Rejected {
                    method: "sensorStop",
                    reason: "kind de sensor inválido".to_string(),
                });
            }
            Ok(BridgeAction::SensorStop {
                kind,
                callback_id: opt_callback_id("sensorStop", &p)?,
            })
        }
        other => Err(BridgeError::UnknownMethod(other.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Bootstrap JS: define window.Telegram.WebApp
// ---------------------------------------------------------------------------

const BOOTSTRAP_TEMPLATE: &str = r##"
(function () {
  "use strict";
  var cfg = __TG_CONFIG_JSON__;
  var handlers = {};   // eventName -> [fn]
  var callbacks = {};  // callback_id -> fn
  var nextCallbackId = 1;

  function call(method, params) {
    // Único canal JS->Rust. O host valida e pode lançar (recusa).
    __tg_bridge(JSON.stringify({ method: method, params: params || {} }));
  }
  function withCallback(fn) {
    if (typeof fn !== "function") return null;
    var id = nextCallbackId++;
    callbacks[id] = fn;
    return id;
  }
  function fireCallback(id, arg) {
    if (id === null || id === undefined) return;
    var fn = callbacks[id];
    delete callbacks[id];
    if (fn) fn(arg);
  }
  function emit(name, arg) {
    var list = handlers[name] || [];
    list.slice().forEach(function (fn) { fn(arg); });
  }

  var mainButton = {
    text: "CONTINUE", color: cfg.theme_params.button_color || "#2481cc",
    textColor: cfg.theme_params.button_text_color || "#ffffff",
    isVisible: false, isActive: true, isProgressVisible: false,
    _sync: function () {
      call("setMainButton", {
        text: this.text, color: this.color, text_color: this.textColor,
        is_visible: this.isVisible, is_active: this.isActive,
        is_progress_visible: this.isProgressVisible
      });
    },
    setText: function (t) { this.text = String(t); this._sync(); return this; },
    show: function () { this.isVisible = true; this._sync(); return this; },
    hide: function () { this.isVisible = false; this._sync(); return this; },
    enable: function () { this.isActive = true; this._sync(); return this; },
    disable: function () { this.isActive = false; this._sync(); return this; },
    showProgress: function (leaveActive) {
      this.isProgressVisible = true; if (!leaveActive) this.isActive = false;
      this._sync(); return this;
    },
    hideProgress: function () {
      this.isProgressVisible = false; this.isActive = true; this._sync(); return this;
    },
    onClick: function (fn) { webApp.onEvent("mainButtonClicked", fn); return this; },
    offClick: function (fn) { webApp.offEvent("mainButtonClicked", fn); return this; },
    setParams: function (params) {
      params = params || {};
      if (params.text !== undefined) this.text = String(params.text);
      if (params.color !== undefined) this.color = String(params.color);
      if (params.text_color !== undefined) this.textColor = String(params.text_color);
      if (params.is_visible !== undefined) this.isVisible = !!params.is_visible;
      if (params.is_active !== undefined) this.isActive = !!params.is_active;
      this._sync(); return this;
    }
  };

  var backButton = {
    isVisible: false,
    _sync: function () { call("setBackButton", { is_visible: this.isVisible }); },
    show: function () { this.isVisible = true; this._sync(); return this; },
    hide: function () { this.isVisible = false; this._sync(); return this; },
    onClick: function (fn) { webApp.onEvent("backButtonClicked", fn); return this; },
    offClick: function (fn) { webApp.offEvent("backButtonClicked", fn); return this; }
  };


  function makeButton(defaultText, syncMethod, eventName, extra) {
    var btn = {
      text: defaultText, color: cfg.theme_params.button_color || "#2481cc",
      textColor: cfg.theme_params.button_text_color || "#ffffff",
      isVisible: false, isActive: true, isProgressVisible: false,
      _sync: function () {
        var params = { text: this.text, color: this.color, text_color: this.textColor,
          is_visible: this.isVisible, is_active: this.isActive,
          is_progress_visible: this.isProgressVisible };
        if (extra) extra(this, params);
        call(syncMethod, params);
      },
      setText: function (t) { this.text = String(t); this._sync(); return this; },
      show: function () { this.isVisible = true; this._sync(); return this; },
      hide: function () { this.isVisible = false; this._sync(); return this; },
      enable: function () { this.isActive = true; this._sync(); return this; },
      disable: function () { this.isActive = false; this._sync(); return this; },
      showProgress: function (leaveActive) {
        this.isProgressVisible = true; if (!leaveActive) this.isActive = false;
        this._sync(); return this;
      },
      hideProgress: function () {
        this.isProgressVisible = false; this.isActive = true; this._sync(); return this;
      },
      onClick: function (fn) { webApp.onEvent(eventName, fn); return this; },
      offClick: function (fn) { webApp.offEvent(eventName, fn); return this; },
      setParams: function (params) {
        params = params || {};
        if (params.text !== undefined) this.text = String(params.text);
        if (params.color !== undefined) this.color = String(params.color);
        if (params.text_color !== undefined) this.textColor = String(params.text_color);
        if (params.is_visible !== undefined) this.isVisible = !!params.is_visible;
        if (params.is_active !== undefined) this.isActive = !!params.is_active;
        if (params.position !== undefined && "position" in this)
          this.position = String(params.position);
        this._sync(); return this;
      }
    };
    return btn;
  }
  var secondaryButton = makeButton("CANCEL", "setSecondaryButton",
    "secondaryButtonClicked", function (btn, params) { params.position = btn.position; });
  secondaryButton.position = "left";
  var settingsButton = {
    isVisible: false,
    _sync: function () { call("setSettingsButton", { is_visible: this.isVisible }); },
    show: function () { this.isVisible = true; this._sync(); return this; },
    hide: function () { this.isVisible = false; this._sync(); return this; },
    onClick: function (fn) { webApp.onEvent("settingsButtonClicked", fn); return this; },
    offClick: function (fn) { webApp.offEvent("settingsButtonClicked", fn); return this; }
  };
  // Storage: callback(error, valor). O motor responde via storageResult;
  // callbacks de storage têm assinatura própria (error primeiro).
  var storageCallbacks = {};
  var customMethodCallbacks = {};
  function storageCall(namespace, operation, extra, cb, singleKey) {
    var id = null;
    if (typeof cb === "function") {
      id = nextCallbackId++;
      storageCallbacks[id] = { cb: cb, singleKey: singleKey || null,
        operation: operation };
    }
    var params = { namespace: namespace, operation: operation, callback_id: id };
    Object.keys(extra || {}).forEach(function (k) { params[k] = extra[k]; });
    try { call("storage", params); }
    catch (e) {
      if (id !== null) { delete storageCallbacks[id]; cb(String(e && e.message || e)); }
      else throw e;
    }
  }
  function makeStorage(namespace, allowClear) {
    var store = {
      setItem: function (key, value, cb) {
        var items = {}; items[String(key)] = String(value);
        storageCall(namespace, "set", { items: items }, cb); return this;
      },
      getItem: function (key, cb) {
        storageCall(namespace, "get", { keys: [String(key)] }, cb, String(key));
        return this;
      },
      removeItem: function (key, cb) {
        storageCall(namespace, "remove", { keys: [String(key)] }, cb); return this;
      },
      getKeys: function (cb) { storageCall(namespace, "keys", {}, cb); return this; },
      setItems: function (items, cb) {
        var out = {};
        Object.keys(items || {}).forEach(function (k) { out[k] = String(items[k]); });
        storageCall(namespace, "set", { items: out }, cb); return this;
      },
      getItems: function (keys, cb) {
        storageCall(namespace, "get", { keys: (keys || []).map(String) }, cb);
        return this;
      },
      removeItems: function (keys, cb) {
        storageCall(namespace, "remove", { keys: (keys || []).map(String) }, cb);
        return this;
      }
    };
    if (allowClear) store.clear = function (cb) {
      storageCall(namespace, "clear", {}, cb); return this;
    };
    if (namespace === "secure") store.restoreItem = function (key, cb) {
      storageCall(namespace, "restore", { key: String(key) }, cb, String(key));
      return this;
    };
    return store;
  }
  // Biometria/sensores reais via ponte: o motor valida com as
  // máquinas de platform.rs, consulta/enfileira p/ o host e
  // responde por evento "platform" (nome/payload oficiais).
  // Sem hardware o callback recebe false — nunca sucesso fingido.
  var platformCallbacks = {}; // callback_id -> fn
  function platformCall(method, params, cb) {
    var id = null;
    if (typeof cb === "function") {
      id = nextCallbackId++;
      platformCallbacks[id] = cb;
    }
    params = params || {};
    params.callback_id = id;
    try { call(method, params); }
    catch (e) {
      if (id !== null) { delete platformCallbacks[id]; cb(false); }
      else throw e;
    }
  }
  var biometricManager = {
    isInited: false, isBiometricAvailable: false, biometricType: "unknown",
    isAccessRequested: false, isAccessGranted: false, isBiometricTokenSaved: false,
    deviceId: "",
    init: function (cb) {
      platformCall("biometryInit", {}, function () { if (cb) cb(); });
      return this;
    },
    requestAccess: function (params, cb) {
      if (typeof params === "function") { cb = params; params = {}; }
      platformCall("biometryRequestAccess",
        { reason: params && params.reason ? String(params.reason) : null }, cb);
      return this;
    },
    authenticate: function (params, cb) {
      if (typeof params === "function") { cb = params; params = {}; }
      platformCall("biometryAuthenticate",
        { reason: params && params.reason ? String(params.reason) : null }, cb);
      return this;
    },
    updateToken: function (token, cb) {
      platformCall("biometryUpdateToken", { token: String(token) }, cb);
      return this;
    },
    openSettings: function () { call("biometryOpenSettings", {}); return this; }
  };
  function makeSensor(kind, fields) {
    var sensor = { isStarted: false, _kind: kind };
    fields.forEach(function (f) { sensor[f] = null; });
    sensor.start = function (params, cb) {
      if (typeof params === "function") { cb = params; params = {}; }
      params = params || {};
      var refresh = params.refresh_rate;
      platformCall("sensorStart", {
        kind: kind,
        refresh_rate: (typeof refresh === "number" &&
          refresh >= 20 && refresh <= 1000) ? Math.floor(refresh) : null,
        need_absolute: !!params.need_absolute
      }, cb);
      return this;
    };
    sensor.stop = function (cb) {
      platformCall("sensorStop", { kind: kind }, cb);
      return this;
    };
    return sensor;
  }
  var locationManager = {
    isInited: false, isLocationAvailable: false,
    isAccessRequested: false, isAccessGranted: false,
    init: function (cb) { this.isInited = true; if (cb) cb(); return this; },
    getLocation: function (cb) { if (cb) cb(null); return this; },
    openSettings: function () { return this; }
  };

  var webApp = {
    initData: cfg.init_data,
    initDataUnsafe: cfg.init_data_unsafe,
    version: cfg.version,
    platform: cfg.platform,
    colorScheme: cfg.color_scheme,
    themeParams: cfg.theme_params,
    isExpanded: cfg.is_expanded,
    viewportHeight: cfg.viewport_height,
    viewportStableHeight: cfg.viewport_stable_height,
    headerColor: cfg.theme_params.header_bg_color || cfg.theme_params.bg_color || "#ffffff",
    backgroundColor: cfg.theme_params.bg_color || "#ffffff",
    bottomBarColor: cfg.theme_params.secondary_bg_color || "#ffffff",
    isClosingConfirmationEnabled: false,
    isVerticalSwipesEnabled: true,
    MainButton: mainButton,
    SecondaryButton: secondaryButton,
    BackButton: backButton,
    SettingsButton: settingsButton,
    CloudStorage: makeStorage("cloud", false),
    DeviceStorage: makeStorage("device", true),
    SecureStorage: makeStorage("secure", true),
    BiometricManager: biometricManager,
    Accelerometer: makeSensor("accelerometer", ["x", "y", "z"]),
    Gyroscope: makeSensor("gyroscope", ["x", "y", "z"]),
    DeviceOrientation: makeSensor("device_orientation",
      ["absolute", "alpha", "beta", "gamma"]),
    LocationManager: locationManager,
    isFullscreen: false,
    isOrientationLocked: false,
    safeAreaInset: { top: 0, bottom: 0, left: 0, right: 0 },
    contentSafeAreaInset: { top: 0, bottom: 0, left: 0, right: 0 },
    HapticFeedback: {
      impactOccurred: function (style) { call("hapticImpact", { style: String(style) }); },
      notificationOccurred: function (type) { call("hapticNotification", { type: String(type) }); },
      selectionChanged: function () { call("hapticSelection", {}); }
    },
    isVersionAtLeast: function (v) {
      var a = String(cfg.version).split("."), b = String(v).split(".");
      for (var i = 0; i < Math.max(a.length, b.length); i++) {
        var x = parseInt(a[i] || "0", 10), y = parseInt(b[i] || "0", 10);
        if (x !== y) return x > y;
      }
      return true;
    },
    ready: function () { call("ready", {}); },
    expand: function () { call("expand", {}); },
    close: function () { call("close", {}); },
    sendData: function (data) { call("sendData", { data: String(data) }); },
    openLink: function (url, options) {
      call("openLink", { url: String(url),
        try_instant_view: !!(options && options.try_instant_view) });
    },
    openTelegramLink: function (url) { call("openTelegramLink", { url: String(url) }); },
    showAlert: function (message, cb) {
      call("showAlert", { message: String(message), callback_id: withCallback(cb) });
    },
    showConfirm: function (message, cb) {
      call("showConfirm", { message: String(message), callback_id: withCallback(cb) });
    },
    showPopup: function (params, cb) {
      params = params || {};
      call("showPopup", {
        title: params.title !== undefined ? String(params.title) : null,
        message: String(params.message || ""),
        buttons: (params.buttons || []).map(function (b) {
          return { id: String(b.id || ""), type: String(b.type || "default"),
                   text: b.text !== undefined ? String(b.text) : null };
        }),
        callback_id: withCallback(cb)
      });
    },
    setHeaderColor: function (color) {
      this.headerColor = String(color); call("setHeaderColor", { color: String(color) });
    },
    setBackgroundColor: function (color) {
      this.backgroundColor = String(color);
      call("setBackgroundColor", { color: String(color) });
    },
    setBottomBarColor: function (color) {
      this.bottomBarColor = String(color);
      call("setBottomBarColor", { color: String(color) });
    },
    enableClosingConfirmation: function () {
      this.isClosingConfirmationEnabled = true; call("enableClosingConfirmation", {});
    },
    disableClosingConfirmation: function () {
      this.isClosingConfirmationEnabled = false; call("disableClosingConfirmation", {});
    },
    enableVerticalSwipes: function () {
      this.isVerticalSwipesEnabled = true; call("enableVerticalSwipes", {});
    },
    disableVerticalSwipes: function () {
      this.isVerticalSwipesEnabled = false; call("disableVerticalSwipes", {});
    },
    requestWriteAccess: function (cb) {
      call("requestWriteAccess", { callback_id: withCallback(cb) });
    },
    requestContact: function (cb) {
      call("requestContact", { callback_id: withCallback(cb) });
    },
    switchInlineQuery: function (query, chatTypes) {
      call("switchInlineQuery", { query: String(query || ""),
        chat_types: (chatTypes || []).map(String) });
    },
    openInvoice: function (url, cb) {
      call("openInvoice", { url: String(url), callback_id: withCallback(cb) });
    },
    readTextFromClipboard: function (cb) {
      call("readTextFromClipboard", { callback_id: withCallback(cb) });
    },
    invokeCustomMethod: function (method, params, cb) {
      if (typeof params === "function") { cb = params; params = {}; }
      var id = null;
      if (typeof cb === "function") {
        id = nextCallbackId++;
        customMethodCallbacks[id] = cb;
      }
      try {
        call("invokeCustomMethod", { method: String(method),
          params: params || {}, callback_id: id });
      } catch (e) {
        if (id !== null) {
          delete customMethodCallbacks[id];
          cb(String(e && e.message || e));
        } else throw e;
      }
    },
    requestFullscreen: function () { call("requestFullscreen", {}); },
    exitFullscreen: function () { call("exitFullscreen", {}); },
    lockOrientation: function () {
      this.isOrientationLocked = true; call("lockOrientation", {});
    },
    unlockOrientation: function () {
      this.isOrientationLocked = false; call("unlockOrientation", {});
    },
    // Sem suporte real neste cliente: callback de falha honesto,
    // nunca sucesso fingido (ver matriz no contrato).
    addToHomeScreen: function () {},
    checkHomeScreenStatus: function (cb) { if (cb) cb("unsupported"); },
    shareMessage: function (msgId, cb) { if (cb) cb(false); },
    shareToStory: function (mediaUrl, params, cb) {
      if (typeof params === "function") cb = params;
      if (cb) cb(false);
    },
    downloadFile: function (params, cb) { if (cb) cb(false); },
    openStory: function () { throw new Error("openStory não suportado neste cliente"); },
    onEvent: function (eventType, handler) {
      if (typeof handler !== "function") return;
      (handlers[eventType] = handlers[eventType] || []).push(handler);
    },
    offEvent: function (eventType, handler) {
      var list = handlers[eventType] || [];
      handlers[eventType] = list.filter(function (fn) { return fn !== handler; });
    }
  };

  function sensorOf(kind) {
    if (kind === "accelerometer") return webApp.Accelerometer;
    if (kind === "gyroscope") return webApp.Gyroscope;
    return webApp.DeviceOrientation;
  }
  function firePlatformCallback(id, ok, token) {
    if (id === null || id === undefined) return;
    var fn = platformCallbacks[id];
    delete platformCallbacks[id];
    if (fn) fn(ok, token === undefined ? null : token);
  }
  // Eventos oficiais de biometria/sensores (platform.rs): atualiza
  // o estado JS, resolve o callback pendente e emite o evento
  // WebApp correspondente.
  function handlePlatformEvent(msg) {
    var name = msg.name, payload = msg.payload || {};
    var cbId = msg.callback_id;
    if (name === "biometry_info_received") {
      biometricManager.isInited = true;
      biometricManager.isBiometricAvailable = !!payload.available;
      biometricManager.biometricType = payload.type || "unknown";
      biometricManager.isAccessRequested = !!payload.access_requested;
      biometricManager.isAccessGranted = !!payload.access_granted;
      biometricManager.isBiometricTokenSaved = !!payload.token_saved;
      biometricManager.deviceId = payload.device_id || "";
      firePlatformCallback(cbId, biometricManager.isAccessGranted);
      emit("biometricManagerUpdated");
    } else if (name === "biometry_auth_requested") {
      var authorized = payload.status === "authorized";
      firePlatformCallback(cbId, authorized,
        authorized ? (payload.token || "") : null);
      emit("biometricAuthRequested", { isAuthenticated: authorized,
        biometricToken: authorized ? (payload.token || "") : null });
    } else if (name === "biometry_token_updated") {
      var updated = payload.status === "updated" ||
        payload.status === "removed";
      if (payload.status === "updated")
        biometricManager.isBiometricTokenSaved = true;
      if (payload.status === "removed")
        biometricManager.isBiometricTokenSaved = false;
      firePlatformCallback(cbId, updated);
      emit("biometricTokenUpdated", { isUpdated: updated });
    } else if (/_started$/.test(name) || /_stopped$/.test(name) ||
               /_failed$/.test(name) || /_changed$/.test(name)) {
      var kind = name.replace(/_(started|stopped|failed|changed)$/, "");
      var sensor = sensorOf(kind);
      var camel = kind === "device_orientation" ? "deviceOrientation" : kind;
      if (/_started$/.test(name)) {
        sensor.isStarted = true;
        firePlatformCallback(cbId, true);
        emit(camel + "Started");
      } else if (/_stopped$/.test(name)) {
        sensor.isStarted = false;
        firePlatformCallback(cbId, true);
        emit(camel + "Stopped");
      } else if (/_failed$/.test(name)) {
        sensor.isStarted = false;
        firePlatformCallback(cbId, false);
        emit(camel + "Failed", { error: payload.error || "UNSUPPORTED" });
      } else {
        Object.keys(payload).forEach(function (k) { sensor[k] = payload[k]; });
        emit(camel + "Changed");
      }
    }
  }

  // Canal Rust->JS. Não é API pública da página.
  globalThis.__tg_dispatch = function (raw) {
    var msg = JSON.parse(raw);
    switch (msg.event) {
      case "mainButtonClicked": emit("mainButtonClicked"); break;
      case "backButtonClicked": emit("backButtonClicked"); break;
      case "settingsButtonClicked": emit("settingsButtonClicked"); break;
      case "viewportChanged":
        webApp.viewportHeight = msg.height;
        webApp.viewportStableHeight = msg.stable_height;
        webApp.isExpanded = msg.is_expanded;
        emit("viewportChanged", { isStateStable: msg.is_state_stable });
        break;
      case "themeChanged":
        webApp.colorScheme = msg.color_scheme;
        webApp.themeParams = msg.theme_params;
        emit("themeChanged");
        break;
      case "popupClosed":
        fireCallback(msg.callback_id, msg.button_id);
        emit("popupClosed", { button_id: msg.button_id });
        break;
      case "confirmClosed": fireCallback(msg.callback_id, msg.confirmed); break;
      case "alertClosed": fireCallback(msg.callback_id); break;
      case "invoiceClosed":
        fireCallback(msg.callback_id, msg.status);
        emit("invoiceClosed", { url: msg.url, status: msg.status });
        break;
      case "writeAccessRequested":
        fireCallback(msg.callback_id, msg.status === "allowed");
        emit("writeAccessRequested", { status: msg.status });
        break;
      case "contactRequested":
        fireCallback(msg.callback_id, msg.status === "sent");
        emit("contactRequested", { status: msg.status });
        break;
      case "clipboardTextReceived":
        fireCallback(msg.callback_id, msg.data);
        emit("clipboardTextReceived", { data: msg.data });
        break;
      case "secondaryButtonClicked": emit("secondaryButtonClicked"); break;
      case "fullscreenChanged":
        webApp.isFullscreen = !!msg.is_fullscreen;
        emit("fullscreenChanged"); break;
      case "fullscreenFailed":
        emit("fullscreenFailed", { error: msg.error }); break;
      case "storageResult": {
        var entry = storageCallbacks[msg.callback_id];
        delete storageCallbacks[msg.callback_id];
        if (entry) {
          if (msg.error) entry.cb(msg.error);
          else if (entry.operation === "keys") entry.cb(null, msg.keys || []);
          else if (entry.singleKey !== null)
            entry.cb(null, (msg.values && entry.singleKey in msg.values)
              ? msg.values[entry.singleKey] : null,
              msg.can_restore === true ? true : undefined);
          else if (entry.operation === "get") entry.cb(null, msg.values || {});
          else entry.cb(null, true);
        }
        break;
      }
      case "customMethodInvoked": {
        var cmCb = customMethodCallbacks[msg.callback_id];
        delete customMethodCallbacks[msg.callback_id];
        if (cmCb) cmCb(msg.error || null, msg.result === undefined ? null : msg.result);
        emit("customMethodInvoked", { error: msg.error || null,
          result: msg.result === undefined ? null : msg.result });
        break;
      }
      case "platform": handlePlatformEvent(msg); break;
      case "safeAreaChanged":
        webApp.safeAreaInset = { top: msg.top, bottom: msg.bottom,
          left: msg.left, right: msg.right };
        emit("safeAreaChanged"); break;
      case "contentSafeAreaChanged":
        webApp.contentSafeAreaInset = { top: msg.top, bottom: msg.bottom,
          left: msg.left, right: msg.right };
        emit("contentSafeAreaChanged"); break;
      case "activated": emit("activated"); break;
      case "deactivated": emit("deactivated"); break;
    }
  };

  globalThis.Telegram = { WebApp: webApp };
  if (typeof window !== "undefined") { window.Telegram = globalThis.Telegram; }
})();
"##;

fn version_at_least(version: &str, floor: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    let (a, b) = (parse(version), parse(floor));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    true
}

/// Gera o JS de bootstrap com a config embutida como JSON.
/// `init_data` vai para a página (é o destino dela) — não logue o resultado.
pub fn bootstrap_js(init: &WebAppInit) -> String {
    // Piso 8.0: fullscreen/SecondaryButton/storage implementados aqui;
    // páginas que gateiam por isVersionAtLeast precisam ver a verdade
    // do que o motor suporta, mesmo se o host passar versão menor.
    let version = if version_at_least(&init.version, "8.0") {
        init.version.clone()
    } else {
        "8.0".to_string()
    };
    let cfg = json!({
        "init_data": init.init_data,
        "init_data_unsafe": init.init_data_unsafe,
        "platform": init.platform,
        "version": version,
        "color_scheme": init.color_scheme,
        "theme_params": init.theme_params.to_json(),
        "viewport_height": init.viewport_height,
        "viewport_stable_height": init.viewport_stable_height,
        "is_expanded": init.is_expanded,
    });
    // U+2028/U+2029 são válidos em JSON mas quebram literais JS antigos.
    let cfg_str = cfg
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    BOOTSTRAP_TEMPLATE.replacen("__TG_CONFIG_JSON__", &cfg_str, 1)
}

// ---------------------------------------------------------------------------
// Runtime Boa
// ---------------------------------------------------------------------------

/// Fila compartilhada de ações validadas. Não contém objetos GC do Boa,
/// só dados Rust — `trace` vazio é correto (e evita dep direta em `boa_gc`,
/// que o derive exigiria).
struct ActionQueue(Rc<RefCell<Vec<BridgeAction>>>);

impl Finalize for ActionQueue {}

// SAFETY: ActionQueue não guarda nenhum `Gc`/objeto do Boa; nada a marcar.
unsafe impl Trace for ActionQueue {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

/// Fila de microtasks com teto (substitui a `SimpleJobQueue` do Boa,
/// que drena sem limite). Estourar o teto descarta os jobs restantes
/// e registra o erro pra `eval`/`dispatch` reportarem — nunca trava.
struct BoundedJobQueue {
    jobs: RefCell<VecDeque<NativeJob>>,
    limit_error: RefCell<Option<String>>,
    /// Teto por drenagem (campo pra teste poder baixar sem rodar 100k jobs).
    max_per_drain: Cell<usize>,
}

impl BoundedJobQueue {
    fn new() -> Self {
        BoundedJobQueue {
            jobs: RefCell::default(),
            limit_error: RefCell::default(),
            max_per_drain: Cell::new(MAX_MICROTASKS_PER_DRAIN),
        }
    }

    fn note_limit(&self, message: String) {
        let mut slot = self.limit_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(message);
        }
    }

    /// Erro de limite acumulado desde a última drenagem, se houver.
    fn take_limit_error(&self) -> Option<String> {
        self.limit_error.borrow_mut().take()
    }
}

impl JobQueue for BoundedJobQueue {
    fn enqueue_promise_job(&self, job: NativeJob, _context: &mut Context) {
        let mut jobs = self.jobs.borrow_mut();
        if jobs.len() >= MAX_PENDING_MICROTASKS {
            drop(jobs);
            self.note_limit(format!(
                "limite de microtasks pendentes ({MAX_PENDING_MICROTASKS}) excedido"
            ));
            return;
        }
        jobs.push_back(job);
    }

    fn run_jobs(&self, context: &mut Context) {
        for _ in 0..self.max_per_drain.get() {
            let Some(job) = self.jobs.borrow_mut().pop_front() else {
                return;
            };
            // catch_unwind é obrigatório: loop infinito dentro de
            // `Promise.then` faz o Boa 0.20 tentar converter o erro
            // RuntimeLimit em objeto opaco (rejeição) e PANICAR
            // ("cannot be converted to an opaque type") — sem isto o
            // limite derrubaria o processo host em vez de só matar
            // o script.
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.call(context)));
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    // Paridade com a SimpleJobQueue: erro de job limpa
                    // a fila e para a drenagem. Só erro de limite
                    // sobe pro host; rejeição comum de promise
                    // continua silenciosa como antes.
                    self.jobs.borrow_mut().clear();
                    if e.as_native().is_some_and(|n| n.is_runtime_limit()) {
                        self.note_limit(e.to_string());
                    }
                    return;
                }
                Err(payload) => {
                    self.jobs.borrow_mut().clear();
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic sem mensagem".to_string());
                    self.note_limit(format!(
                        "limite de execução excedido em microtask (panic do Boa capturado: {msg})"
                    ));
                    return;
                }
            }
        }
        if !self.jobs.borrow().is_empty() {
            self.jobs.borrow_mut().clear();
            self.note_limit(format!(
                "limite de microtasks por drenagem ({}) excedido",
                self.max_per_drain.get()
            ));
        }
    }

    fn enqueue_future_job(&self, future: FutureJob, context: &mut Context) {
        // Mesmo comportamento da SimpleJobQueue (bloqueia até o future
        // resolver); só o host enfileira future jobs, nunca a página.
        let job = block_on(future);
        self.enqueue_promise_job(job, context);
    }
}

/// `block_on` mínimo (park/unpark), sem dependência nova.
fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = Box::pin(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = TaskContext::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}

/// Runtime JS de uma mini-app: um `Context` Boa + fila de ações.
/// Single-thread (Boa não é `Send`); um runtime por mini-app aberta.
pub struct MiniAppRuntime {
    context: Context,
    actions: Rc<RefCell<Vec<BridgeAction>>>,
    job_queue: Rc<BoundedJobQueue>,
    // Último campo de propósito: cai depois do `context` e força a
    // coleta do GC do Boa. Sem isso, ciclos JS de cada mini-app
    // fechada ficavam retidos no heap thread-local do boa_gc
    // (~11 MB por abertura, medido na rodada de otimização).
    _gc_guard: GcGuard,
}

/// Coleta o heap do Boa ao cair (ver campo em [`MiniAppRuntime`]).
struct GcGuard;

impl Drop for GcGuard {
    fn drop(&mut self) {
        boa_engine::gc::force_collect();
    }
}

/// Loader que recusa todo import: o default do Boa
/// (`SimpleModuleLoader`) lê do filesystem com raiz no cwd, o que
/// página não-confiável nunca pode enxergar. O motor injeta o
/// loader same-host de verdade via
/// [`MiniAppRuntime::new_with_module_loader`].
struct DenyModuleLoader;

impl ModuleLoader for DenyModuleLoader {
    fn load_imported_module(
        &self,
        _referrer: boa_engine::module::Referrer,
        specifier: boa_engine::JsString,
        finish_load: Box<dyn FnOnce(boa_engine::JsResult<Module>, &mut Context)>,
        context: &mut Context,
    ) {
        let spec = specifier.to_std_string_lossy();
        finish_load(
            Err(boa_engine::JsError::from(
                JsNativeError::typ()
                    .with_message(format!("import '{spec}': módulos não configurados")),
            )),
            context,
        );
    }
}

impl MiniAppRuntime {
    /// Cria o contexto, registra SÓ `__tg_bridge` como host function e
    /// injeta o bootstrap (`window.Telegram.WebApp`). Imports de
    /// módulo são recusados (sem filesystem); ver
    /// [`MiniAppRuntime::new_with_module_loader`].
    pub fn new(init: &WebAppInit) -> Result<Self, BridgeError> {
        Self::new_with_module_loader(init, Rc::new(DenyModuleLoader))
    }

    /// Como [`MiniAppRuntime::new`], com o `ModuleLoader` do motor
    /// (same-host via fetch do host; nunca filesystem).
    pub fn new_with_module_loader<M: ModuleLoader + 'static>(
        init: &WebAppInit,
        module_loader: Rc<M>,
    ) -> Result<Self, BridgeError> {
        init.theme_params.validate()?;
        if init.color_scheme != "light" && init.color_scheme != "dark" {
            return Err(BridgeError::Rejected {
                method: "init",
                reason: "color_scheme deve ser light ou dark".to_string(),
            });
        }
        let actions: Rc<RefCell<Vec<BridgeAction>>> = Rc::new(RefCell::new(Vec::new()));
        let job_queue = Rc::new(BoundedJobQueue::new());
        let mut context = ContextBuilder::new()
            .job_queue(Rc::clone(&job_queue))
            .module_loader(module_loader)
            .build()
            .map_err(|e| BridgeError::Js(e.to_string()))?;
        // Limite de execução: sem isto o default do Boa é loop sem
        // teto (`u64::MAX`) e `while(true){}` congela o cliente.
        let mut limits = RuntimeLimits::default();
        limits.set_loop_iteration_limit(MAX_LOOP_ITERATIONS);
        limits.set_recursion_limit(MAX_RECURSION_DEPTH);
        limits.set_stack_size_limit(MAX_JS_STACK_SIZE);
        context.set_runtime_limits(limits);

        let host = NativeFunction::from_copy_closure_with_captures(
            |_this, args, queue: &ActionQueue, _ctx| {
                let raw = args
                    .first()
                    .and_then(JsValue::as_string)
                    .map(|s| s.to_std_string_lossy())
                    .ok_or_else(|| {
                        JsNativeError::typ().with_message("__tg_bridge espera string JSON")
                    })?;
                let action = parse_bridge_message(&raw)
                    .map_err(|e| JsNativeError::typ().with_message(e.to_string()))?;
                let mut q = queue.0.borrow_mut();
                if q.len() >= MAX_PENDING_ACTIONS {
                    return Err(JsNativeError::typ()
                        .with_message("bridge: fila de ações cheia")
                        .into());
                }
                q.push(action);
                Ok(JsValue::undefined())
            },
            ActionQueue(Rc::clone(&actions)),
        );
        context
            .register_global_builtin_callable(js_string!("__tg_bridge"), 1, host)
            .map_err(|e| BridgeError::Js(e.to_string()))?;

        let bootstrap = bootstrap_js(init);
        context
            .eval(Source::from_bytes(bootstrap.as_bytes()))
            .map_err(|e| BridgeError::Js(e.to_string()))?;

        Ok(MiniAppRuntime {
            context,
            actions,
            job_queue,
            _gc_guard: GcGuard,
        })
    }

    /// Drena microtasks com teto; erro de limite vira [`BridgeError::Js`].
    fn run_jobs_bounded(&mut self) -> Result<(), BridgeError> {
        self.context.run_jobs();
        match self.job_queue.take_limit_error() {
            Some(message) => Err(BridgeError::Js(message)),
            None => Ok(()),
        }
    }

    /// Avalia um script da página (limite [`MAX_SCRIPT_BYTES`]) e drena jobs
    /// (promises) ao final. Retorna o valor como string de exibição, se houver.
    pub fn eval(&mut self, script: &str) -> Result<Option<String>, BridgeError> {
        if script.len() > MAX_SCRIPT_BYTES {
            return Err(BridgeError::ScriptTooLarge {
                bytes: script.len(),
            });
        }
        let value = self
            .context
            .eval(Source::from_bytes(script.as_bytes()))
            .map_err(|e| BridgeError::Js(e.to_string()))?;
        self.run_jobs_bounded()?;
        if value.is_undefined() || value.is_null() {
            Ok(None)
        } else {
            Ok(Some(value.display().to_string()))
        }
    }

    /// Avalia um `<script type="module">` da página: parse +
    /// load/link/evaluate pelo loader same-host do motor (imports
    /// relativos/absolutos da mesma origem; bare/cross-origin
    /// recusados pelo loader). Rejeição imediata (parse/link ou
    /// top-level await já resolvido) vira erro; promessa pendente
    /// (import assíncrono) segue nos jobs dos próximos ticks.
    pub fn eval_module(&mut self, code: &str, href: &str) -> Result<(), BridgeError> {
        if code.len() > MAX_SCRIPT_BYTES {
            return Err(BridgeError::ScriptTooLarge { bytes: code.len() });
        }
        let source = Source::from_bytes(code.as_bytes()).with_path(std::path::Path::new(href));
        let module = Module::parse(source, None, &mut self.context)
            .map_err(|e| BridgeError::Js(e.to_string()))?;
        let promise = module.load_link_evaluate(&mut self.context);
        self.run_jobs_bounded()?;
        match promise.state() {
            PromiseState::Rejected(reason) => {
                Err(BridgeError::Js(format!("módulo {href}: {reason:?}")))
            }
            _ => Ok(()),
        }
    }

    /// Entrega um evento Rust→JS via `__tg_dispatch(json)`.
    pub fn dispatch(&mut self, event: &BridgeEvent) -> Result<(), BridgeError> {
        // JSON como literal string JS: serde_json escapa aspas/barras.
        let payload = event.to_json().to_string();
        let literal = Value::String(payload).to_string();
        let code = format!("__tg_dispatch({literal})");
        self.context
            .eval(Source::from_bytes(code.as_bytes()))
            .map_err(|e| BridgeError::Js(e.to_string()))?;
        self.run_jobs_bounded()?;
        Ok(())
    }

    /// Contexto Boa cru p/ o motor instalar os globais do motor
    /// mini-app (`install_structured_clone`, `install_indexed_db`,
    /// `install_worker_globals`) antes dos scripts da página. Não é
    /// superfície da página: quem chama é só o `engine.rs`.
    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
    }

    /// Drena microtasks com o teto do runtime (após entregar um
    /// evento de Worker fora do `eval`, por exemplo).
    pub fn run_jobs(&mut self) -> Result<(), BridgeError> {
        self.run_jobs_bounded()
    }

    /// Entrega um evento de Worker à página (`deliver_event` do
    /// módulo worker) e drena as microtasks resultantes.
    pub fn deliver_worker_event(
        &mut self,
        id: crate::worker::WorkerId,
        event: &crate::worker::WorkerEvent,
    ) -> Result<(), BridgeError> {
        crate::worker::deliver_event(&mut self.context, id, event).map_err(BridgeError::Js)?;
        self.run_jobs_bounded()
    }

    /// Drena as ações validadas pendentes (ordem de chamada).
    pub fn take_actions(&self) -> Vec<BridgeAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn pending_actions(&self) -> usize {
        self.actions.borrow().len()
    }
}

// ---------------------------------------------------------------------------
// Testes (evidência do contrato)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(method: &str, params: Value) -> String {
        json!({"method": method, "params": params}).to_string()
    }

    #[test]
    fn send_data_no_limite_e_acima() {
        let ok = "a".repeat(MAX_SEND_DATA_BYTES);
        assert!(matches!(
            parse_bridge_message(&msg("sendData", json!({"data": ok}))),
            Ok(BridgeAction::SendData(_))
        ));
        let big = "a".repeat(MAX_SEND_DATA_BYTES + 1);
        assert!(matches!(
            parse_bridge_message(&msg("sendData", json!({"data": big}))),
            Err(BridgeError::Rejected {
                method: "sendData",
                ..
            })
        ));
        // Multibyte conta bytes, não chars.
        let mb = "é".repeat(2049); // 4098 bytes
        assert!(parse_bridge_message(&msg("sendData", json!({"data": mb}))).is_err());
    }

    #[test]
    fn open_link_recusa_schemes_perigosos() {
        for url in [
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "file:///etc/passwd",
            "https://",
            "https://exa mple.com",
            "//evil.example.com",
        ] {
            assert!(
                parse_bridge_message(&msg("openLink", json!({"url": url}))).is_err(),
                "deveria recusar {url}"
            );
        }
        assert!(matches!(
            parse_bridge_message(&msg(
                "openLink",
                json!({"url": "https://example.com/x", "try_instant_view": true})
            )),
            Ok(BridgeAction::OpenLink {
                try_instant_view: true,
                ..
            })
        ));
    }

    #[test]
    fn telegram_link_allowlist() {
        assert!(parse_bridge_message(&msg(
            "openTelegramLink",
            json!({"url": "https://t.me/durov"})
        ))
        .is_ok());
        assert!(parse_bridge_message(&msg(
            "openTelegramLink",
            json!({"url": "tg://resolve?domain=durov"})
        ))
        .is_ok());
        assert!(parse_bridge_message(&msg(
            "openTelegramLink",
            json!({"url": "https://t.me.evil.com/durov"})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "openTelegramLink",
            json!({"url": "https://example.com"})
        ))
        .is_err());
    }

    #[test]
    fn cores_invalidas_recusadas() {
        for color in ["red", "#fff", "#gggggg", "2481cc", "#2481cc00", ""] {
            assert!(
                parse_bridge_message(&msg("setHeaderColor", json!({"color": color}))).is_err(),
                "deveria recusar {color}"
            );
        }
        for color in ["#2481cc", "bg_color", "secondary_bg_color"] {
            assert!(parse_bridge_message(&msg("setHeaderColor", json!({"color": color}))).is_ok());
        }
    }

    #[test]
    fn popup_validacao() {
        assert!(parse_bridge_message(&msg(
            "showPopup",
            json!({"message": "oi", "buttons": [{"id": "ok", "type": "ok"}]})
        ))
        .is_ok());
        // 4 botões, tipo inválido, default sem texto, mensagem longa.
        assert!(parse_bridge_message(&msg(
            "showPopup",
            json!({"message": "oi", "buttons": [
                {"type": "ok"}, {"type": "ok"}, {"type": "ok"}, {"type": "ok"}]})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "showPopup",
            json!({"message": "oi", "buttons": [{"type": "evil", "text": "x"}]})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "showPopup",
            json!({"message": "oi", "buttons": [{"type": "default"}]})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "showPopup",
            json!({"message": "x".repeat(257), "buttons": [{"type": "ok"}]})
        ))
        .is_err());
    }

    #[test]
    fn haptic_e_metodo_desconhecido() {
        assert!(matches!(
            parse_bridge_message(&msg("hapticImpact", json!({"style": "heavy"}))),
            Ok(BridgeAction::HapticImpact(HapticImpact::Heavy))
        ));
        assert!(parse_bridge_message(&msg("hapticImpact", json!({"style": "boom"}))).is_err());
        assert!(matches!(
            parse_bridge_message(&msg("eval", json!({}))),
            Err(BridgeError::UnknownMethod(_))
        ));
        assert!(matches!(
            parse_bridge_message("não é json"),
            Err(BridgeError::Malformed(_))
        ));
        assert!(parse_bridge_message(&msg("sendData", json!({"data": 42}))).is_err());
    }

    #[test]
    fn debug_redige_init_data() {
        let init = WebAppInit {
            init_data: "hash=segredo123".to_string(),
            ..WebAppInit::default()
        };
        let dbg = format!("{init:?}");
        assert!(!dbg.contains("segredo123"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn bootstrap_contem_metodos() {
        let js = bootstrap_js(&WebAppInit::default());
        for needle in [
            "Telegram",
            "WebApp",
            "ready",
            "expand",
            "close",
            "sendData",
            "MainButton",
            "BackButton",
            "HapticFeedback",
            "impactOccurred",
            "notificationOccurred",
            "selectionChanged",
            "showAlert",
            "showConfirm",
            "showPopup",
            "openLink",
            "openTelegramLink",
            "setHeaderColor",
            "setBackgroundColor",
            "onEvent",
            "offEvent",
            "isVersionAtLeast",
            "viewportHeight",
            "isExpanded",
            "__tg_bridge",
            "__tg_dispatch",
            "setText",
            "setParams",
            "onClick",
        ] {
            assert!(js.contains(needle), "bootstrap sem {needle}");
        }
    }

    #[test]
    fn boa_fixture_main_button_e_send_data() {
        let init = WebAppInit {
            platform: "tdesktop".to_string(),
            version: "7.10".to_string(),
            ..WebAppInit::default()
        };
        let mut rt = MiniAppRuntime::new(&init).expect("runtime");
        rt.eval(
            r#"
            const wa = Telegram.WebApp;
            wa.ready();
            wa.MainButton.setText("Pagar").show();
            wa.MainButton.onClick(() => wa.sendData(JSON.stringify({ok: true})));
            wa.HapticFeedback.impactOccurred("medium");
            if (!wa.isVersionAtLeast("7.0")) throw new Error("versão");
            if (wa.platform !== "tdesktop") throw new Error("platform");
            "#,
        )
        .expect("eval fixture");
        let actions = rt.take_actions();
        assert!(matches!(actions[0], BridgeAction::Ready));
        assert!(matches!(
            &actions[1],
            BridgeAction::SetMainButton(st) if st.text == "Pagar" && !st.is_visible
        ));
        assert!(matches!(
            &actions[2],
            BridgeAction::SetMainButton(st) if st.text == "Pagar" && st.is_visible
        ));
        assert!(matches!(
            actions[3],
            BridgeAction::HapticImpact(HapticImpact::Medium)
        ));

        // Clique no MainButton dispara o handler -> sendData enfileirado.
        rt.dispatch(&BridgeEvent::MainButtonClicked)
            .expect("dispatch");
        let actions = rt.take_actions();
        assert_eq!(
            actions,
            vec![BridgeAction::SendData("{\"ok\":true}".to_string())]
        );
    }

    #[test]
    fn boa_recusa_send_data_grande_e_url_perigosa() {
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        // A recusa vira exceção JS; a ação NÃO é enfileirada.
        assert!(rt
            .eval("Telegram.WebApp.sendData('a'.repeat(5000))")
            .is_err());
        assert!(rt
            .eval("Telegram.WebApp.openLink('javascript:alert(1)')")
            .is_err());
        assert!(rt.eval("Telegram.WebApp.setHeaderColor('red')").is_err());
        assert_eq!(rt.pending_actions(), 0);
    }

    #[test]
    fn boa_popup_callback_e_eventos() {
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        rt.eval(
            r#"
            globalThis.__resultado = null;
            Telegram.WebApp.showPopup(
              { title: "T", message: "M",
                buttons: [{id: "sim", type: "default", text: "Sim"},
                          {id: "nao", type: "cancel"}] },
              (id) => { globalThis.__resultado = id; }
            );
            Telegram.WebApp.onEvent("themeChanged", () => {
              globalThis.__tema = Telegram.WebApp.colorScheme;
            });
            "#,
        )
        .expect("eval");
        let actions = rt.take_actions();
        let callback_id = match &actions[0] {
            BridgeAction::ShowPopup {
                callback_id,
                buttons,
                ..
            } => {
                assert_eq!(buttons.len(), 2);
                *callback_id
            }
            other => panic!("esperava ShowPopup, veio {other:?}"),
        };
        rt.dispatch(&BridgeEvent::PopupClosed {
            callback_id,
            button_id: Some("sim".to_string()),
        })
        .expect("dispatch popup");
        assert_eq!(
            rt.eval("globalThis.__resultado").expect("ler").as_deref(),
            Some("\"sim\"")
        );

        rt.dispatch(&BridgeEvent::ThemeChanged {
            color_scheme: "dark".to_string(),
            theme_params: ThemeParams {
                bg_color: Some("#000000".to_string()),
                ..ThemeParams::default()
            },
        })
        .expect("dispatch tema");
        assert_eq!(
            rt.eval("globalThis.__tema").expect("ler").as_deref(),
            Some("\"dark\"")
        );
    }

    #[test]
    fn boa_sem_acesso_a_filesystem_ou_rede() {
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        // Sandbox: nenhum global de host além da ponte.
        let probe = rt
            .eval("[typeof require, typeof process, typeof fetch, typeof XMLHttpRequest].join(',')")
            .expect("probe");
        assert_eq!(
            probe.as_deref(),
            Some("\"undefined,undefined,undefined,undefined\"")
        );
    }

    #[test]
    fn script_acima_do_limite_recusado() {
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        let big = " ".repeat(MAX_SCRIPT_BYTES + 1);
        assert!(matches!(
            rt.eval(&big),
            Err(BridgeError::ScriptTooLarge { .. })
        ));
    }

    #[test]
    fn loop_infinito_morre_com_erro_e_runtime_sobrevive() {
        use std::time::{Duration, Instant};
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        // Limites de produção ligados no Context (não é só a constante).
        let limits = rt.context.runtime_limits();
        assert_eq!(limits.loop_iteration_limit(), MAX_LOOP_ITERATIONS);
        assert_eq!(limits.recursion_limit(), MAX_RECURSION_DEPTH);
        assert_eq!(limits.stack_size_limit(), MAX_JS_STACK_SIZE);
        // Debug do Boa é ~150x mais lento que release: baixar o teto
        // só neste teste pra suíte não levar minutos. Em release o
        // teste roda com o teto de produção (10M morre em ~0,35s).
        #[cfg(debug_assertions)]
        rt.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(200_000);

        let start = Instant::now();
        let err = rt.eval("while (true) {}").expect_err("loop tem que morrer");
        let elapsed = start.elapsed();
        assert!(
            matches!(&err, BridgeError::Js(m) if m.contains("loop iteration limit")),
            "erro inesperado: {err:?}"
        );
        // Timeout do teste: em release é fração de segundo; debug é
        // bem mais lento, mas nunca pode congelar.
        assert!(
            elapsed < Duration::from_secs(10),
            "loop demorou {elapsed:?} pra morrer"
        );

        // try/catch JS não captura RuntimeLimit: não dá pra ressuscitar.
        assert!(rt
            .eval("try { while (true) {} } catch (e) { 'capturou' }")
            .is_err());
        // Recursão infinita também morre com erro, não stack overflow.
        assert!(rt.eval("function f() { return f(); } f()").is_err());
        // Runtime continua utilizável depois dos estouros.
        assert_eq!(
            rt.eval("1 + 2").expect("eval depois do limite").as_deref(),
            Some("3")
        );
        // Loop legítimo grande (abaixo do teto) passa.
        assert_eq!(
            rt.eval("let s = 0; for (let i = 0; i < 100000; i++) s += i; s")
                .expect("loop legítimo")
                .as_deref(),
            Some("4999950000")
        );
    }

    #[test]
    fn microtask_recursiva_morre_no_teto_da_fila() {
        use std::time::{Duration, Instant};
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        // Baixa o teto só neste runtime pra teste não rodar 100k jobs;
        // o teto de produção é MAX_MICROTASKS_PER_DRAIN.
        rt.job_queue.max_per_drain.set(1_000);
        #[cfg(debug_assertions)]
        rt.context
            .runtime_limits_mut()
            .set_loop_iteration_limit(200_000);
        let start = Instant::now();
        let err = rt
            .eval("function f() { Promise.resolve().then(f); } f();")
            .expect_err("microtask recursiva tem que morrer");
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(
            matches!(&err, BridgeError::Js(m) if m.contains("microtasks")),
            "erro inesperado: {err:?}"
        );
        // Loop infinito dentro de microtask também sobe como erro.
        assert!(rt
            .eval("Promise.resolve().then(() => { while (true) {} });")
            .is_err());
        // Promise legítima continua resolvendo.
        rt.eval(
            "globalThis.__p = null; Promise.resolve(41).then(v => { globalThis.__p = v + 1; });",
        )
        .expect("promise legítima");
        assert_eq!(
            rt.eval("globalThis.__p").expect("ler").as_deref(),
            Some("42")
        );
    }

    #[test]
    fn secondary_settings_fullscreen_e_storage_validacao() {
        assert!(matches!(
            parse_bridge_message(&msg("setSecondaryButton", json!({
                "text": "Cancelar", "is_visible": true, "position": "right"}))),
            Ok(BridgeAction::SetSecondaryButton(st))
                if st.text == "Cancelar" && st.is_visible && st.position == "right"
        ));
        assert!(
            parse_bridge_message(&msg("setSecondaryButton", json!({"position": "diagonal"})))
                .is_err()
        );
        assert!(matches!(
            parse_bridge_message(&msg("requestFullscreen", json!({}))),
            Ok(BridgeAction::RequestFullscreen)
        ));
        assert!(matches!(
            parse_bridge_message(&msg(
                "storage",
                json!({
                "namespace": "cloud", "operation": "set",
                "items": {"pontos": "42"}, "callback_id": 7})
            )),
            Ok(BridgeAction::Storage {
                namespace: StorageNamespace::Cloud,
                ..
            })
        ));
        // Chave com espaço, valor gigante, namespace inventado: recusa.
        assert!(parse_bridge_message(&msg(
            "storage",
            json!({
            "namespace": "cloud", "operation": "get", "keys": ["chave ruim"]})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "storage",
            json!({
            "namespace": "cloud", "operation": "set",
            "items": {"k": "x".repeat(4097)}})
        ))
        .is_err());
        assert!(parse_bridge_message(&msg(
            "storage",
            json!({
            "namespace": "vault", "operation": "keys"})
        ))
        .is_err());
    }

    #[test]
    fn boa_secondary_storage_e_stubs_honestos() {
        let mut rt = MiniAppRuntime::new(&WebAppInit::default()).expect("runtime");
        rt.eval(
            r#"
            const wa = Telegram.WebApp;
            wa.SecondaryButton.setText("Voltar").show();
            wa.SettingsButton.show();
            wa.CloudStorage.setItem("pontos", "42", (err) => {
              globalThis.__cloudErr = err;
            });
            globalThis.__bio = wa.BiometricManager.isBiometricAvailable;
            wa.BiometricManager.authenticate({reason: "x"}, (ok) => {
              globalThis.__bioAuth = ok;
            });
            wa.Accelerometer.start((ok) => { globalThis.__accel = ok; });
            globalThis.__fs = wa.isFullscreen;
            wa.requestFullscreen();
        "#,
        )
        .expect("eval");
        let actions = rt.take_actions();
        assert!(actions.iter().any(|a| matches!(a,
            BridgeAction::SetSecondaryButton(st) if st.text == "Voltar" && st.is_visible)));
        assert!(actions.iter().any(|a| matches!(a,
            BridgeAction::SetSettingsButton(st) if st.is_visible)));
        assert!(actions
            .iter()
            .any(|a| matches!(a, BridgeAction::RequestFullscreen)));
        let callback_id = actions
            .iter()
            .find_map(|a| match a {
                BridgeAction::Storage { callback_id, .. } => *callback_id,
                _ => None,
            })
            .expect("storage callback");
        rt.dispatch(&BridgeEvent::StorageResult {
            callback_id: Some(callback_id),
            error: None,
            values: None,
            keys: None,
            can_restore: None,
        })
        .expect("dispatch storage");
        rt.dispatch(&BridgeEvent::FullscreenChanged {
            is_fullscreen: true,
        })
        .expect("dispatch fs");
        // Biometria/sensor sem hardware: o motor responde com os
        // eventos oficiais de falha (callback false, sem fingir).
        let bio_cb = actions.iter().find_map(|a| match a {
            BridgeAction::BiometryAuthenticate { callback_id, .. } => *callback_id,
            _ => None,
        });
        let sensor_cb = actions.iter().find_map(|a| match a {
            BridgeAction::SensorStart { callback_id, .. } => *callback_id,
            _ => None,
        });
        rt.dispatch(&BridgeEvent::Platform {
            name: "biometry_auth_requested".into(),
            payload: json!({"status": "failed"}),
            callback_id: bio_cb,
        })
        .expect("dispatch bio");
        rt.dispatch(&BridgeEvent::Platform {
            name: "accelerometer_failed".into(),
            payload: json!({"error": "UNSUPPORTED"}),
            callback_id: sensor_cb,
        })
        .expect("dispatch sensor");
        assert_eq!(rt.eval("globalThis.__cloudErr").expect("ler"), None);
        assert_eq!(
            rt.eval("globalThis.__bio").expect("ler").as_deref(),
            Some("false")
        );
        assert_eq!(
            rt.eval("globalThis.__bioAuth").expect("ler").as_deref(),
            Some("false")
        );
        assert_eq!(
            rt.eval("globalThis.__accel").expect("ler").as_deref(),
            Some("false")
        );
        assert_eq!(
            rt.eval("Telegram.WebApp.isFullscreen")
                .expect("ler")
                .as_deref(),
            Some("true")
        );
        assert!(
            rt.eval("Telegram.WebApp.isVersionAtLeast('8.0')")
                .expect("versão")
                .as_deref()
                == Some("true")
        );
    }
}

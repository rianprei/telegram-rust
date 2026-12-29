//! Integração de plataforma Android (JNI/NDK) do telegram-rust.
//!
//! Mora em `crates/android-app` porque é a crate da `cdylib`
//! Android: o `main.rs` do app é incluído nela como módulo, então
//! no Android o código do app enxerga `crate::platform::*` sem
//! depender de crate nova (no desktop o app é crate separada e
//! este módulo não existe lá — proteger o uso com
//! `#[cfg(target_os = "android")]`). Para quem não pode depender
//! desta crate, há também uma C ABI mínima no fim do módulo
//! (`tg_android_*`, símbolos exportados da `.so`).
//!
//! O que está ligado de verdade (Android, via JNI `jni` 0.22 +
//! NDK `ndk-sys` reexportado pelo `android-activity`):
//!
//! - **Permissões**: `RECORD_AUDIO` (perigosa/runtime),
//!   `VIBRATE` e `USE_BIOMETRIC` (normais, concedidas na
//!   instalação se declaradas). Estado, rationale, pedido em
//!   runtime e evento [`PlatformEvent::PermissionChanged`]
//!   detectado por polling estrangulado em [`drain_events`]
//!   (o `NativeActivity` não tem `onRequestPermissionsResult`
//!   sobrescrevível sem subclasse Java da Activity).
//! - **Sensores** (NDK `ASensorManager`, thread própria com
//!   `ALooper`): acelerômetro, giroscópio e orientação
//!   (rotation vector → alpha/beta/gamma; game rotation vector
//!   como fallback com `absolute=false`). Sem `SensorEventListener`
//!   Java: o NDK entrega o mesmo dado sem classe Java nossa.
//! - **Vibrador/haptics** (JNI `Vibrator`/`VibratorManager` +
//!   `VibrationEffect`): one-shot, waveform com amplitudes,
//!   efeitos predefinidos (API 29+) e o mapeamento dos haptics
//!   do mini-app (impact/notification/selection).
//! - **Biometria + Keystore** (`BiometricPrompt` do framework,
//!   API 28+): token cifrado com chave AES-GCM do AndroidKeyStore
//!   com `setUserAuthenticationRequired(true)`. O callback do
//!   prompt é uma classe abstrata Java — impossível de
//!   implementar em Rust puro — então existe um shim Java mínimo
//!   (`android/java/dev/rian/telegramrust/PlatformBridge.java`,
//!   compilado p/ `classes.dex` pelo `build-apk.sh`) só para
//!   prompt/Keystore/marshal p/ UI thread; estado, eventos e
//!   persistência do blob cifrado são Rust.
//! - **Clipboard** (JNI `ClipboardManager`/`ClipData`): leitura
//!   (só com o app em primeiro plano/foco — Android 10+ nega em
//!   background e o sistema mostra toast de acesso) e escrita.
//! - **Áudio de chamada**: a feature `audio` do
//!   `telegram-callmedia` já está ligada no Android
//!   (AAudio direto, sem cpal/JNI); [`audio`] reexporta a borda
//!   e adiciona o gate de permissão antes da captura (sem
//!   `RECORD_AUDIO` o AAudio entrega silêncio, não erro).
//!
//! Inicialização: `android_on_create` (hook opcional do
//! `android-activity`, chamado na thread Java principal antes do
//! `android_main`) captura `JavaVM` + referência global da
//! Activity + a classe do shim (classloader do app). Nada aqui
//! precisa ser chamado pelo app para inicializar; sem aparelho
//! (desktop/testes) toda a fachada devolve
//! [`PlatformError::Unsupported`] — nunca finge sucesso.
//!
//! Eventos: fila limitada (512, descarta o mais antigo) drenada
//! com [`drain_events`]; sensores também guardam o último
//! snapshot por tipo ([`sensor_snapshot`]), que é o caminho
//! recomendado p/ UI (evento a 50 Hz × 3 sensores enche a fila
//! se ninguém drenar). [`PlatformEvent::to_json`] usa os nomes
//! de evento do Telegram WebApp onde eles existem
//! (`accelerometerChanged`, `biometricAuthRequested`, ...).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use telegram_miniapp::bridge::BridgeAction;
use telegram_miniapp::clipboard::{
    ClipboardError, ClipboardHost, ClipboardPermission, ClipboardReadError, VibrationHost,
    MAX_CLIPBOARD_BYTES,
};

#[cfg(target_os = "android")]
pub(crate) mod android;

// ---------------------------------------------------------------------------
// Erro
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    /// Fora do Android, API abaixo do mínimo ou hardware ausente.
    Unsupported(String),
    /// `android_on_create` ainda não rodou (ou Activity destruída).
    NotInitialized,
    /// Permissão perigosa ainda não concedida; pedido disparado
    /// ou a disparar por quem chama.
    PermissionRequired(Permission),
    /// Entrada inválida do chamador (padrão de vibração, texto...).
    InvalidInput(String),
    /// Outra operação assíncrona do mesmo tipo em andamento
    /// (ex.: prompt biométrico já aberto).
    Busy(String),
    /// Falha JNI/exceção Java (mensagem sem dados do usuário).
    Jni(String),
    /// Falha de I/O local (blob do token biométrico).
    Io(String),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(m) => write!(f, "plataforma não suportada: {m}"),
            Self::NotInitialized => write!(f, "plataforma Android não inicializada"),
            Self::PermissionRequired(p) => {
                write!(f, "permissão {} ainda não concedida", p.android_name())
            }
            Self::InvalidInput(m) => write!(f, "entrada inválida: {m}"),
            Self::Busy(m) => write!(f, "ocupado: {m}"),
            Self::Jni(m) => write!(f, "falha JNI: {m}"),
            Self::Io(m) => write!(f, "falha de I/O: {m}"),
        }
    }
}

impl std::error::Error for PlatformError {}

pub type PlatformResult<T> = Result<T, PlatformError>;

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for PlatformError {
    fn from(e: jni::errors::Error) -> Self {
        Self::Jni(e.to_string())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// ---------------------------------------------------------------------------
// Permissões
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Captura AAudio (chamada/story/mini-app). Perigosa: runtime.
    RecordAudio,
    /// Vibrador/haptics. Normal: concedida na instalação.
    Vibrate,
    /// BiometricPrompt. Normal: concedida na instalação (API 28+;
    /// o manifest declara `USE_FINGERPRINT` até a API 27).
    UseBiometric,
}

impl Permission {
    pub const ALL: [Permission; 3] = [
        Permission::RecordAudio,
        Permission::Vibrate,
        Permission::UseBiometric,
    ];

    pub fn android_name(self) -> &'static str {
        match self {
            Self::RecordAudio => "android.permission.RECORD_AUDIO",
            Self::Vibrate => "android.permission.VIBRATE",
            Self::UseBiometric => "android.permission.USE_BIOMETRIC",
        }
    }

    /// Só `RECORD_AUDIO` exige concessão em runtime; as outras
    /// são normais e o estado reflete só a declaração no manifest.
    pub fn is_runtime(self) -> bool {
        matches!(self, Self::RecordAudio)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    /// Negada (ainda pode pedir de novo; ver rationale).
    Denied,
    /// Não declarada no manifest: pedir em runtime não adianta.
    NotDeclared,
}

// ---------------------------------------------------------------------------
// Haptics
// ---------------------------------------------------------------------------

/// Espelho de `telegram_miniapp::bridge::HapticImpact`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HapticImpact {
    Light,
    Medium,
    Heavy,
    Rigid,
    Soft,
}

/// Espelho de `telegram_miniapp::bridge::HapticNotification`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HapticNotification {
    Error,
    Success,
    Warning,
}

/// Teto do padrão de vibração (mesmos limites do mini-app).
pub const MAX_VIBRATE_SEGMENTS: usize = 32;
pub const MAX_VIBRATE_SEGMENT_MS: u64 = 10_000;
pub const MAX_VIBRATE_TOTAL_MS: u64 = 30_000;
/// Amplitude padrão do sistema (`VibrationEffect.DEFAULT_AMPLITUDE`).
pub const DEFAULT_AMPLITUDE: i32 = -1;

/// Valida/normaliza padrão `navigator.vibrate`/waveform:
/// segmentos e total limitados; vazio ou tudo zero = cancelar.
pub fn validate_vibrate_pattern(pattern_ms: &[u64]) -> PlatformResult<Vec<u64>> {
    if pattern_ms.len() > MAX_VIBRATE_SEGMENTS {
        return Err(PlatformError::InvalidInput(format!(
            "padrão de vibração com mais de {MAX_VIBRATE_SEGMENTS} segmentos"
        )));
    }
    if pattern_ms.iter().all(|&ms| ms == 0) {
        return Ok(Vec::new());
    }
    let mut total: u64 = 0;
    let mut out = Vec::with_capacity(pattern_ms.len());
    for &ms in pattern_ms {
        let clamped = ms.min(MAX_VIBRATE_SEGMENT_MS);
        total = total.saturating_add(clamped);
        if total > MAX_VIBRATE_TOTAL_MS {
            return Err(PlatformError::InvalidInput(format!(
                "padrão de vibração acima de {MAX_VIBRATE_TOTAL_MS} ms no total"
            )));
        }
        out.push(clamped);
    }
    Ok(out)
}

/// (timings, amplitudes) de cada impact. Amplitudes 1..=255;
/// em aparelho sem controle de amplitude o sistema ignora.
pub fn impact_waveform(style: HapticImpact) -> (Vec<u64>, Vec<i32>) {
    match style {
        HapticImpact::Light => (vec![0, 10], vec![0, 90]),
        HapticImpact::Medium => (vec![0, 20], vec![0, 160]),
        HapticImpact::Heavy => (vec![0, 35], vec![0, 255]),
        HapticImpact::Rigid => (vec![0, 15], vec![0, 255]),
        HapticImpact::Soft => (vec![0, 25], vec![0, 60]),
    }
}

/// (timings, amplitudes) de cada notification.
pub fn notification_waveform(kind: HapticNotification) -> (Vec<u64>, Vec<i32>) {
    match kind {
        HapticNotification::Success => (vec![0, 15, 60, 25], vec![0, 140, 0, 200]),
        HapticNotification::Warning => (vec![0, 25, 80, 25], vec![0, 200, 0, 200]),
        HapticNotification::Error => (vec![0, 30, 50, 30, 50, 40], vec![0, 255, 0, 255, 0, 255]),
    }
}

// ---------------------------------------------------------------------------
// Sensores
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorKind {
    Accelerometer,
    Gyroscope,
    DeviceOrientation,
}

impl SensorKind {
    pub const ALL: [SensorKind; 3] = [
        SensorKind::Accelerometer,
        SensorKind::Gyroscope,
        SensorKind::DeviceOrientation,
    ];

    fn index(self) -> usize {
        match self {
            Self::Accelerometer => 0,
            Self::Gyroscope => 1,
            Self::DeviceOrientation => 2,
        }
    }

    /// Prefixo dos eventos Telegram WebApp (`accelerometerChanged`...).
    fn telegram_prefix(self) -> &'static str {
        match self {
            Self::Accelerometer => "accelerometer",
            Self::Gyroscope => "gyroscope",
            Self::DeviceOrientation => "deviceOrientation",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SensorInfo {
    pub kind: SensorKind,
    pub name: String,
    pub vendor: String,
    pub resolution: f32,
    pub min_delay_us: i32,
}

/// Uma leitura. Acelerômetro em m/s², giroscópio em rad/s,
/// orientação em graus (alpha 0..360, beta -180..180,
/// gamma -90..90, como no `DeviceOrientation` do Telegram).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SensorSample {
    Accelerometer {
        x: f32,
        y: f32,
        z: f32,
        timestamp_ns: i64,
    },
    Gyroscope {
        x: f32,
        y: f32,
        z: f32,
        timestamp_ns: i64,
    },
    DeviceOrientation {
        absolute: bool,
        alpha: f64,
        beta: f64,
        gamma: f64,
        timestamp_ns: i64,
    },
}

impl SensorSample {
    pub fn kind(&self) -> SensorKind {
        match self {
            Self::Accelerometer { .. } => SensorKind::Accelerometer,
            Self::Gyroscope { .. } => SensorKind::Gyroscope,
            Self::DeviceOrientation { .. } => SensorKind::DeviceOrientation,
        }
    }
}

/// Rotation vector (quaternion x,y,z,w do `ASENSOR_TYPE_ROTATION_VECTOR`)
/// → (alpha, beta, gamma) em graus, mesma convenção do
/// `SensorManager.getOrientation` + normalização do Telegram.
/// `w == 0` com x/y/z não-nulos = vetor de 3 componentes: w é
/// derivado de `sqrt(1-x²-y²-z²)`.
pub fn rotation_vector_to_orientation(v: [f32; 4]) -> (f64, f64, f64) {
    let (x, y, z) = (f64::from(v[0]), f64::from(v[1]), f64::from(v[2]));
    let mut w = f64::from(v[3]);
    if w == 0.0 {
        let rest = 1.0 - x * x - y * y - z * z;
        w = if rest > 0.0 { rest.sqrt() } else { 0.0 };
    }
    // Matriz de rotação (device -> mundo), só os elementos que
    // getOrientation usa: R[0][1], R[1][1], R[2][0], R[2][1], R[2][2].
    let r01 = 2.0 * (x * y - z * w);
    let r11 = 1.0 - 2.0 * (x * x + z * z);
    let r20 = 2.0 * (x * z - y * w);
    let r21 = 2.0 * (y * z + x * w);
    let r22 = 1.0 - 2.0 * (x * x + y * y);
    let azimuth = r01.atan2(r11).to_degrees();
    let pitch = (-r21).clamp(-1.0, 1.0).asin().to_degrees();
    let roll = (-r20).atan2(r22).to_degrees();
    let alpha = if azimuth < 0.0 {
        azimuth + 360.0
    } else {
        azimuth
    };
    (alpha, pitch, roll)
}

/// `refresh_rate` do Telegram (ms): faixa oficial 20..=1000,
/// default 1000. Fora da faixa é clamp, não erro (o JS manda
/// qualquer número).
pub fn clamp_refresh_rate_ms(refresh_rate_ms: Option<u32>) -> u32 {
    refresh_rate_ms.unwrap_or(1000).clamp(20, 1000)
}

// ---------------------------------------------------------------------------
// Biometria
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BiometricAvailability {
    Available,
    NoHardware,
    HardwareUnavailable,
    NoneEnrolled,
    SecurityUpdateRequired,
    /// API < 28 (sem `BiometricPrompt` do framework).
    UnsupportedApi,
    Unknown(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BiometricType {
    Fingerprint,
    Face,
    Iris,
    Multiple,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BiometricStatus {
    pub availability: BiometricAvailability,
    pub biometric_type: BiometricType,
    /// Há token cifrado salvo (chave Keystore + blob em disco).
    pub token_saved: bool,
}

impl BiometricStatus {
    pub fn is_available(&self) -> bool {
        matches!(self.availability, BiometricAvailability::Available)
    }
}

/// Textos do prompt (título é obrigatório no Android).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiometricPromptText {
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub negative_button: String,
}

impl Default for BiometricPromptText {
    fn default() -> Self {
        Self {
            title: "Telegram Rust".to_string(),
            subtitle: None,
            description: None,
            negative_button: "Cancelar".to_string(),
        }
    }
}

impl BiometricPromptText {
    pub fn with_reason(reason: &str) -> Self {
        Self {
            description: if reason.is_empty() {
                None
            } else {
                Some(reason.to_string())
            },
            ..Self::default()
        }
    }

    fn validate(&self) -> PlatformResult<()> {
        if self.title.trim().is_empty() || self.negative_button.trim().is_empty() {
            return Err(PlatformError::InvalidInput(
                "prompt biométrico exige título e botão negativo não-vazios".into(),
            ));
        }
        Ok(())
    }
}

/// Erro de autenticação biométrica (`BiometricPrompt` error code
/// do Android, ou código nosso negativo p/ Keystore invalidada).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BiometricError {
    pub code: i32,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Eventos
// ---------------------------------------------------------------------------

/// Evento assíncrono da plataforma. `Debug` redige o token
/// biométrico (o valor só vai p/ quem pediu, via campo/`to_json`).
#[derive(Clone, PartialEq)]
pub enum PlatformEvent {
    PermissionChanged {
        permission: Permission,
        state: PermissionState,
    },
    SensorStarted {
        kind: SensorKind,
    },
    SensorStopped {
        kind: SensorKind,
    },
    SensorChanged {
        sample: SensorSample,
    },
    SensorFailed {
        kind: SensorKind,
        message: String,
    },
    /// `biometricManagerUpdated`: disponibilidade/token mudaram.
    BiometricStatusChanged {
        status: BiometricStatus,
    },
    /// Resposta de [`biometric_authenticate`]: `token` é o token
    /// decifrado (se havia um salvo), `None` em auth sem token.
    BiometricAuthResult {
        request_id: u64,
        token: Option<String>,
        error: Option<BiometricError>,
    },
    /// Resposta de [`biometric_update_token`].
    BiometricTokenSaved {
        request_id: u64,
        error: Option<BiometricError>,
    },
    /// Tentativa rejeitada mas o prompt continua aberto
    /// (`onAuthenticationFailed`).
    BiometricAttemptFailed {
        request_id: u64,
    },
}

impl fmt::Debug for PlatformEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BiometricAuthResult {
                request_id,
                token,
                error,
            } => f
                .debug_struct("BiometricAuthResult")
                .field("request_id", request_id)
                .field(
                    "token",
                    &token.as_ref().map(|t| format!("<{} bytes>", t.len())),
                )
                .field("error", error)
                .finish(),
            Self::PermissionChanged { .. }
            | Self::SensorStarted { .. }
            | Self::SensorStopped { .. }
            | Self::SensorChanged { .. }
            | Self::SensorFailed { .. }
            | Self::BiometricStatusChanged { .. }
            | Self::BiometricTokenSaved { .. }
            | Self::BiometricAttemptFailed { .. } => match self {
                Self::PermissionChanged { permission, state } => f
                    .debug_struct("PermissionChanged")
                    .field("permission", permission)
                    .field("state", state)
                    .finish(),
                Self::SensorStarted { kind } => {
                    f.debug_struct("SensorStarted").field("kind", kind).finish()
                }
                Self::SensorStopped { kind } => {
                    f.debug_struct("SensorStopped").field("kind", kind).finish()
                }
                Self::SensorChanged { sample } => f
                    .debug_struct("SensorChanged")
                    .field("sample", sample)
                    .finish(),
                Self::SensorFailed { kind, message } => f
                    .debug_struct("SensorFailed")
                    .field("kind", kind)
                    .field("message", message)
                    .finish(),
                Self::BiometricStatusChanged { status } => f
                    .debug_struct("BiometricStatusChanged")
                    .field("status", status)
                    .finish(),
                Self::BiometricTokenSaved { request_id, error } => f
                    .debug_struct("BiometricTokenSaved")
                    .field("request_id", request_id)
                    .field("error", error)
                    .finish(),
                Self::BiometricAttemptFailed { request_id } => f
                    .debug_struct("BiometricAttemptFailed")
                    .field("request_id", request_id)
                    .finish(),
                Self::BiometricAuthResult { .. } => f.debug_struct("BiometricAuthResult").finish(),
            },
        }
    }
}

impl PlatformEvent {
    /// JSON com os nomes de evento do Telegram WebApp onde eles
    /// existem; os demais usam nome próprio estável.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::PermissionChanged { permission, state } => json!({
                "event": "permissionChanged",
                "permission": permission.android_name(),
                "state": state,
            }),
            Self::SensorStarted { kind } => {
                json!({"event": format!("{}Started", kind.telegram_prefix())})
            }
            Self::SensorStopped { kind } => {
                json!({"event": format!("{}Stopped", kind.telegram_prefix())})
            }
            Self::SensorFailed { kind, message } => json!({
                "event": format!("{}Failed", kind.telegram_prefix()),
                "error": message,
            }),
            Self::SensorChanged { sample } => match sample {
                SensorSample::Accelerometer { x, y, z, .. } => json!({
                    "event": "accelerometerChanged", "x": x, "y": y, "z": z,
                }),
                SensorSample::Gyroscope { x, y, z, .. } => json!({
                    "event": "gyroscopeChanged", "x": x, "y": y, "z": z,
                }),
                SensorSample::DeviceOrientation {
                    absolute,
                    alpha,
                    beta,
                    gamma,
                    ..
                } => json!({
                    "event": "deviceOrientationChanged",
                    "absolute": absolute, "alpha": alpha, "beta": beta, "gamma": gamma,
                }),
            },
            Self::BiometricStatusChanged { status } => json!({
                "event": "biometricManagerUpdated",
                "is_biometric_available": status.is_available(),
                "biometric_type": status.biometric_type,
                "is_biometric_token_saved": status.token_saved,
            }),
            Self::BiometricAuthResult {
                request_id,
                token,
                error,
            } => json!({
                "event": "biometricAuthRequested",
                "request_id": request_id,
                "is_authenticated": error.is_none(),
                "biometric_token": token,
                "error": error,
            }),
            Self::BiometricTokenSaved { request_id, error } => json!({
                "event": "biometricTokenUpdated",
                "request_id": request_id,
                "is_updated": error.is_none(),
                "error": error,
            }),
            Self::BiometricAttemptFailed { request_id } => json!({
                "event": "biometricAttemptFailed",
                "request_id": request_id,
            }),
        }
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const MAX_EVENTS: usize = 512;
static EVENTS: Mutex<VecDeque<PlatformEvent>> = Mutex::new(VecDeque::new());
static SNAPSHOTS: Mutex<[Option<SensorSample>; 3]> = Mutex::new([None, None, None]);

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn push_event(event: PlatformEvent) {
    if let PlatformEvent::SensorChanged { sample } = &event {
        lock(&SNAPSHOTS)[sample.kind().index()] = Some(*sample);
    }
    let mut queue = lock(&EVENTS);
    if queue.len() >= MAX_EVENTS {
        queue.pop_front();
    }
    queue.push_back(event);
}

/// Drena os eventos pendentes. No Android também detecta mudança
/// de permissão (polling estrangulado a 500 ms) e enfileira
/// [`PlatformEvent::PermissionChanged`] antes de drenar.
pub fn drain_events() -> Vec<PlatformEvent> {
    #[cfg(target_os = "android")]
    android::poll_permission_changes();
    lock(&EVENTS).drain(..).collect()
}

pub fn pending_event_count() -> usize {
    lock(&EVENTS).len()
}

/// Última leitura do sensor (sem drenar a fila).
pub fn sensor_snapshot(kind: SensorKind) -> Option<SensorSample> {
    lock(&SNAPSHOTS)[kind.index()]
}

// ---------------------------------------------------------------------------
// Fachada (Android real; fora dele, Unsupported honesto)
// ---------------------------------------------------------------------------

/// `android_on_create` já capturou JavaVM/Activity?
pub fn is_initialized() -> bool {
    #[cfg(target_os = "android")]
    {
        android::is_initialized()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// `Build.VERSION.SDK_INT` do aparelho.
pub fn sdk_int() -> Option<i32> {
    #[cfg(target_os = "android")]
    {
        android::sdk_int()
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

#[cfg(target_os = "android")]
fn permission_state_impl(permission: Permission) -> PlatformResult<PermissionState> {
    android::permission_state_impl(permission)
}
#[cfg(not(target_os = "android"))]
fn permission_state_impl(permission: Permission) -> PlatformResult<PermissionState> {
    let _ = (permission,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn should_show_rationale_impl(permission: Permission) -> PlatformResult<bool> {
    android::should_show_rationale_impl(permission)
}
#[cfg(not(target_os = "android"))]
fn should_show_rationale_impl(permission: Permission) -> PlatformResult<bool> {
    let _ = (permission,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn request_permissions_impl(
    permissions: &[Permission],
) -> PlatformResult<Vec<(Permission, PermissionState)>> {
    android::request_permissions_impl(permissions)
}
#[cfg(not(target_os = "android"))]
fn request_permissions_impl(
    permissions: &[Permission],
) -> PlatformResult<Vec<(Permission, PermissionState)>> {
    let _ = (permissions,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn has_vibrator_impl() -> PlatformResult<bool> {
    android::has_vibrator_impl()
}
#[cfg(not(target_os = "android"))]
fn has_vibrator_impl() -> PlatformResult<bool> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn has_amplitude_control_impl() -> PlatformResult<bool> {
    android::has_amplitude_control_impl()
}
#[cfg(not(target_os = "android"))]
fn has_amplitude_control_impl() -> PlatformResult<bool> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn vibrate_waveform_impl(
    timings_ms: &[u64],
    amplitudes: Option<&[i32]>,
    repeat: i32,
) -> PlatformResult<()> {
    android::vibrate_waveform_impl(timings_ms, amplitudes, repeat)
}
#[cfg(not(target_os = "android"))]
fn vibrate_waveform_impl(
    timings_ms: &[u64],
    amplitudes: Option<&[i32]>,
    repeat: i32,
) -> PlatformResult<()> {
    let _ = (timings_ms, amplitudes, repeat);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn cancel_vibration_impl() -> PlatformResult<()> {
    android::cancel_vibration_impl()
}
#[cfg(not(target_os = "android"))]
fn cancel_vibration_impl() -> PlatformResult<()> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn clipboard_read_text_impl() -> PlatformResult<Option<String>> {
    android::clipboard_read_text_impl()
}
#[cfg(not(target_os = "android"))]
fn clipboard_read_text_impl() -> PlatformResult<Option<String>> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn clipboard_write_text_impl(label: &str, text: &str) -> PlatformResult<()> {
    android::clipboard_write_text_impl(label, text)
}
#[cfg(not(target_os = "android"))]
fn clipboard_write_text_impl(label: &str, text: &str) -> PlatformResult<()> {
    let _ = (label, text);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn clipboard_has_text_impl() -> PlatformResult<bool> {
    android::clipboard_has_text_impl()
}
#[cfg(not(target_os = "android"))]
fn clipboard_has_text_impl() -> PlatformResult<bool> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn sensor_info_impl(kind: SensorKind) -> PlatformResult<Option<SensorInfo>> {
    android::sensor_info_impl(kind)
}
#[cfg(not(target_os = "android"))]
fn sensor_info_impl(kind: SensorKind) -> PlatformResult<Option<SensorInfo>> {
    let _ = (kind,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn start_sensor_impl(kind: SensorKind, refresh_rate_ms: u32) -> PlatformResult<()> {
    android::start_sensor_impl(kind, refresh_rate_ms)
}
#[cfg(not(target_os = "android"))]
fn start_sensor_impl(kind: SensorKind, refresh_rate_ms: u32) -> PlatformResult<()> {
    let _ = (kind, refresh_rate_ms);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn stop_sensor_impl(kind: SensorKind) -> PlatformResult<()> {
    android::stop_sensor_impl(kind)
}
#[cfg(not(target_os = "android"))]
fn stop_sensor_impl(kind: SensorKind) -> PlatformResult<()> {
    let _ = (kind,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn biometric_status_impl() -> PlatformResult<BiometricStatus> {
    android::biometric_status_impl()
}
#[cfg(not(target_os = "android"))]
fn biometric_status_impl() -> PlatformResult<BiometricStatus> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn biometric_authenticate_impl(prompt: &BiometricPromptText) -> PlatformResult<u64> {
    android::biometric_authenticate_impl(prompt)
}
#[cfg(not(target_os = "android"))]
fn biometric_authenticate_impl(prompt: &BiometricPromptText) -> PlatformResult<u64> {
    let _ = (prompt,);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn biometric_update_token_impl(token: &str, prompt: &BiometricPromptText) -> PlatformResult<u64> {
    android::biometric_update_token_impl(token, prompt)
}
#[cfg(not(target_os = "android"))]
fn biometric_update_token_impl(token: &str, prompt: &BiometricPromptText) -> PlatformResult<u64> {
    let _ = (token, prompt);
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn biometric_cancel_impl() -> PlatformResult<()> {
    android::biometric_cancel_impl()
}
#[cfg(not(target_os = "android"))]
fn biometric_cancel_impl() -> PlatformResult<()> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

#[cfg(target_os = "android")]
fn biometric_delete_token_impl() -> PlatformResult<()> {
    android::biometric_delete_token_impl()
}
#[cfg(not(target_os = "android"))]
fn biometric_delete_token_impl() -> PlatformResult<()> {
    Err(PlatformError::Unsupported(
        "plataforma Android indisponível nesta build".into(),
    ))
}

pub fn permission_state(permission: Permission) -> PlatformResult<PermissionState> {
    permission_state_impl(permission)
}

/// O Android recomenda explicar antes de pedir de novo?
pub fn should_show_permission_rationale(permission: Permission) -> PlatformResult<bool> {
    should_show_rationale_impl(permission)
}

/// Dispara o diálogo do sistema p/ as permissões perigosas ainda
/// não concedidas (na UI thread, via shim) e devolve o estado
/// atual de cada uma. O resultado do diálogo chega como
/// [`PlatformEvent::PermissionChanged`] num [`drain_events`]
/// seguinte — não há callback síncrono no `NativeActivity`.
pub fn request_permissions(
    permissions: &[Permission],
) -> PlatformResult<Vec<(Permission, PermissionState)>> {
    request_permissions_impl(permissions)
}

/// Gate da captura AAudio: concedida → `Ok`; senão dispara o
/// pedido e devolve [`PlatformError::PermissionRequired`] p/ o
/// chamador não abrir captura muda achando que gravou.
pub fn ensure_record_audio() -> PlatformResult<()> {
    match permission_state(Permission::RecordAudio)? {
        PermissionState::Granted => Ok(()),
        PermissionState::NotDeclared => Err(PlatformError::Unsupported(
            "RECORD_AUDIO não declarada no manifest".into(),
        )),
        PermissionState::Denied => {
            let _ = request_permissions(&[Permission::RecordAudio]);
            Err(PlatformError::PermissionRequired(Permission::RecordAudio))
        }
    }
}

pub fn has_vibrator() -> PlatformResult<bool> {
    has_vibrator_impl()
}

pub fn has_amplitude_control() -> PlatformResult<bool> {
    has_amplitude_control_impl()
}

/// Waveform completo (`VibrationEffect.createWaveform`).
/// `timings_ms` alterna espera/vibra a partir do índice 0;
/// `amplitudes` (0..=255 ou [`DEFAULT_AMPLITUDE`]), se presente,
/// tem o mesmo tamanho; `repeat` é o índice de repetição ou -1.
pub fn vibrate_waveform(
    timings_ms: &[u64],
    amplitudes: Option<&[i32]>,
    repeat: i32,
) -> PlatformResult<()> {
    let timings = validate_vibrate_pattern(timings_ms)?;
    if timings.is_empty() {
        return cancel_vibration();
    }
    if let Some(amps) = amplitudes {
        if amps.len() != timings.len() {
            return Err(PlatformError::InvalidInput(
                "amplitudes e timings com tamanhos diferentes".into(),
            ));
        }
        if amps
            .iter()
            .any(|&a| a != DEFAULT_AMPLITUDE && !(0..=255).contains(&a))
        {
            return Err(PlatformError::InvalidInput(
                "amplitude fora de 0..=255".into(),
            ));
        }
    }
    if repeat < -1 || (repeat >= 0 && repeat as usize >= timings.len()) {
        return Err(PlatformError::InvalidInput(
            "índice de repetição fora do padrão".into(),
        ));
    }
    vibrate_waveform_impl(&timings, amplitudes, repeat)
}

/// `navigator.vibrate(pattern)`: padrão espera/vibra implícito —
/// aqui `pattern_ms` é a lista de durações de vibração com pausas
/// iguais entre elas? Não: segue a spec web, onde os índices
/// pares vibram e os ímpares são pausa, começando vibrando.
/// Padrão vazio/`[0]` cancela. Devolve se o hardware aceitou.
pub fn vibrate_pattern(pattern_ms: &[u64]) -> PlatformResult<()> {
    let pattern = validate_vibrate_pattern(pattern_ms)?;
    if pattern.is_empty() {
        return cancel_vibration();
    }
    // Waveform Android começa com espera: prefixa 0.
    let mut timings = Vec::with_capacity(pattern.len() + 1);
    timings.push(0);
    timings.extend_from_slice(&pattern);
    vibrate_waveform_impl(&timings, None, -1)
}

pub fn vibrate_oneshot(duration_ms: u64, amplitude: Option<i32>) -> PlatformResult<()> {
    if duration_ms == 0 {
        return cancel_vibration();
    }
    let duration = duration_ms.min(MAX_VIBRATE_SEGMENT_MS);
    let amp = amplitude.unwrap_or(DEFAULT_AMPLITUDE);
    vibrate_waveform(&[0, duration], Some(&[0, amp]), -1)
}

pub fn cancel_vibration() -> PlatformResult<()> {
    cancel_vibration_impl()
}

pub fn haptic_impact(style: HapticImpact) -> PlatformResult<()> {
    let (timings, amplitudes) = impact_waveform(style);
    vibrate_waveform(&timings, Some(&amplitudes), -1)
}

pub fn haptic_notification(kind: HapticNotification) -> PlatformResult<()> {
    let (timings, amplitudes) = notification_waveform(kind);
    vibrate_waveform(&timings, Some(&amplitudes), -1)
}

pub fn haptic_selection() -> PlatformResult<()> {
    vibrate_waveform(&[0, 8], Some(&[0, 70]), -1)
}

/// Texto atual do clipboard, `None` se vazio/sem texto. Em
/// background o Android nega a leitura (devolve vazio p/ o app):
/// trate `None` como "sem texto acessível agora", nunca como
/// prova de clipboard vazio fora de foco.
pub fn clipboard_read_text() -> PlatformResult<Option<String>> {
    clipboard_read_text_impl()
}

pub fn clipboard_write_text(label: &str, text: &str) -> PlatformResult<()> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(PlatformError::InvalidInput(format!(
            "texto acima de {MAX_CLIPBOARD_BYTES} bytes para o clipboard"
        )));
    }
    clipboard_write_text_impl(label, text)
}

pub fn clipboard_has_text() -> PlatformResult<bool> {
    clipboard_has_text_impl()
}

/// `None` = sensor ausente neste aparelho.
pub fn sensor_info(kind: SensorKind) -> PlatformResult<Option<SensorInfo>> {
    sensor_info_impl(kind)
}

/// Liga o sensor (thread NDK própria). Leituras chegam como
/// [`PlatformEvent::SensorChanged`] e em [`sensor_snapshot`].
/// Ligar de novo só atualiza a taxa.
pub fn start_sensor(kind: SensorKind, refresh_rate_ms: Option<u32>) -> PlatformResult<()> {
    start_sensor_impl(kind, clamp_refresh_rate_ms(refresh_rate_ms))
}

pub fn stop_sensor(kind: SensorKind) -> PlatformResult<()> {
    stop_sensor_impl(kind)
}

pub fn stop_all_sensors() -> PlatformResult<()> {
    let mut first_err: Option<PlatformError> = None;
    for kind in SensorKind::ALL {
        if let Err(e) = stop_sensor(kind) {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub fn biometric_status() -> PlatformResult<BiometricStatus> {
    biometric_status_impl()
}

/// Abre o `BiometricPrompt`. Se há token salvo, ele é decifrado
/// com a chave Keystore liberada pelo prompt e entregue em
/// [`PlatformEvent::BiometricAuthResult`]; sem token, é auth
/// pura (ainda amarrada à chave: cifra um desafio e descarta).
/// Devolve o `request_id` que correlaciona o evento.
pub fn biometric_authenticate(prompt: &BiometricPromptText) -> PlatformResult<u64> {
    prompt.validate()?;
    biometric_authenticate_impl(prompt)
}

/// Cifra e salva `token` atrás do prompt biométrico
/// (`BiometricManager.updateToken` do Telegram). O blob cifrado
/// fica no diretório privado do app; a chave nunca sai do
/// Keystore. Resultado em [`PlatformEvent::BiometricTokenSaved`].
pub fn biometric_update_token(token: &str, prompt: &BiometricPromptText) -> PlatformResult<u64> {
    prompt.validate()?;
    if token.len() > 4096 {
        return Err(PlatformError::InvalidInput(
            "token biométrico acima de 4096 bytes".into(),
        ));
    }
    biometric_update_token_impl(token, prompt)
}

pub fn biometric_cancel() -> PlatformResult<()> {
    biometric_cancel_impl()
}

/// Apaga chave Keystore + blob salvo (logout/reset).
pub fn biometric_delete_token() -> PlatformResult<()> {
    biometric_delete_token_impl()
}

// ---------------------------------------------------------------------------
// Áudio de chamada (AAudio via telegram-callmedia, feature `audio`)
// ---------------------------------------------------------------------------

/// Borda de áudio do SO reexportada p/ o app não precisar de
/// dependência direta nova no Android: desktop cpal, Android
/// AAudio direto (feature `audio` do `telegram-callmedia` ligada
/// nos dois alvos no `Cargo.toml` desta crate).
pub mod audio {
    pub use telegram_callmedia::audio_cpal::{
        default_output_sample_rate, start_playback, start_playback_kind, start_render_playback,
        CpalCapture, CpalPlayback, PlaybackKind, RenderFn, RenderPlayback,
    };

    use super::{ensure_record_audio, PlatformError, PlatformResult};

    /// Captura com gate de `RECORD_AUDIO`: sem concessão, dispara
    /// o pedido em runtime e falha limpo em vez de abrir um
    /// stream AAudio mudo. Com concessão, é o `start_capture`
    /// do callmedia (48 kHz mono f32 via `SampleRing`).
    pub fn start_capture_gated() -> PlatformResult<CpalCapture> {
        ensure_record_audio()?;
        telegram_callmedia::audio_cpal::start_capture()
            .map_err(|e| PlatformError::Jni(format!("AAudio/cpal: {e}")))
    }
}

// ---------------------------------------------------------------------------
// Adaptadores p/ o mini-app (sem editar crates/miniapp)
// ---------------------------------------------------------------------------

impl From<telegram_miniapp::bridge::HapticImpact> for HapticImpact {
    fn from(v: telegram_miniapp::bridge::HapticImpact) -> Self {
        use telegram_miniapp::bridge::HapticImpact as M;
        match v {
            M::Light => Self::Light,
            M::Medium => Self::Medium,
            M::Heavy => Self::Heavy,
            M::Rigid => Self::Rigid,
            M::Soft => Self::Soft,
        }
    }
}

impl From<telegram_miniapp::bridge::HapticNotification> for HapticNotification {
    fn from(v: telegram_miniapp::bridge::HapticNotification) -> Self {
        use telegram_miniapp::bridge::HapticNotification as M;
        match v {
            M::Error => Self::Error,
            M::Success => Self::Success,
            M::Warning => Self::Warning,
        }
    }
}

/// Executa as ações de haptic do bridge do mini-app no vibrador
/// real. `None` = ação não é de haptic (o host segue o fluxo
/// dele); `Some(Err)` = sem vibrador/permissão — o host decide,
/// nada é fingido. Fiação no app (quando ele for editado):
///
/// ```ignore
/// // em crates/app, no match de BridgeAction:
/// A::HapticImpact(_) | A::HapticNotification(_) | A::HapticSelectionChanged => {
///     #[cfg(target_os = "android")]
///     { let _ = crate::platform::handle_haptic_action(&action); }
/// }
/// ```
pub fn handle_haptic_action(action: &BridgeAction) -> Option<PlatformResult<()>> {
    match action {
        BridgeAction::HapticImpact(style) => Some(haptic_impact((*style).into())),
        BridgeAction::HapticNotification(kind) => Some(haptic_notification((*kind).into())),
        BridgeAction::HapticSelectionChanged => Some(haptic_selection()),
        _ => None,
    }
}

/// Resposta pronta p/ `BridgeAction::ReadTextFromClipboard`:
/// lê o `ClipboardManager` e monta o evento que o motor entrega
/// ao JS (`clipboardTextReceived`, `data: None` se vazio/negado).
pub fn clipboard_bridge_event(callback_id: Option<u64>) -> telegram_miniapp::bridge::BridgeEvent {
    let data = clipboard_read_text().ok().flatten();
    telegram_miniapp::bridge::BridgeEvent::ClipboardTextReceived { callback_id, data }
}

/// Host de clipboard do mini-app (`navigator.clipboard`) sobre o
/// `ClipboardManager` Android. Leitura é síncrona no
/// `begin_read` (JNI direto) e entregue no `poll_read`, como o
/// contrato do `ClipboardQueue::pump_host` espera. Permissão
/// `Prompt`: quem decide por origem é o host do app; aqui o
/// Android ainda exige foreground/foco na leitura.
#[derive(Default)]
pub struct AndroidClipboardHost {
    ready: HashMap<u64, Result<String, ClipboardReadError>>,
}

impl AndroidClipboardHost {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ClipboardHost for AndroidClipboardHost {
    fn write_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        clipboard_write_text("Telegram Rust", text).map_err(|e| match e {
            PlatformError::InvalidInput(_) => ClipboardError::GrandeDemais {
                limite: MAX_CLIPBOARD_BYTES,
            },
            other => ClipboardError::NaoSuportado(other.to_string()),
        })
    }

    fn read_permission(&self) -> ClipboardPermission {
        ClipboardPermission::Prompt
    }

    fn begin_read(&mut self, id: u64) -> Result<(), ClipboardReadError> {
        let result = match clipboard_read_text() {
            Ok(Some(text)) => Ok(text),
            // Vazio ou leitura negada em background: o Android não
            // distingue; devolver "" fingiria clipboard vazio com
            // foco. Erro honesto de permissão.
            Ok(None) => Err(ClipboardReadError::PermissaoNegada(
                "clipboard vazio ou leitura negada fora de foco".into(),
            )),
            Err(e) => Err(ClipboardReadError::Host(e.to_string())),
        };
        self.ready.insert(id, result);
        Ok(())
    }

    fn poll_read(&mut self, id: u64) -> Option<Result<String, ClipboardReadError>> {
        self.ready.remove(&id)
    }

    fn cancel_read(&mut self, id: u64) {
        self.ready.remove(&id);
    }
}

/// Host de vibração do mini-app (`navigator.vibrate`) sobre o
/// vibrador real: `true` só se o hardware aceitou o padrão.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidVibrationHost;

impl VibrationHost for AndroidVibrationHost {
    fn vibrate(&mut self, pattern_ms: &[u64]) -> bool {
        vibrate_pattern(pattern_ms).is_ok()
    }

    fn is_supported(&self) -> bool {
        matches!(has_vibrator(), Ok(true))
    }
}

// ---------------------------------------------------------------------------
// C ABI mínima (p/ quem não pode depender desta crate)
// ---------------------------------------------------------------------------

/// Drena os eventos e devolve um JSON array (string C alocada;
/// liberar com [`tg_android_free_string`]). `null` em erro.
/// # Safety
/// O ponteiro devolvido é válido até `tg_android_free_string`.
#[no_mangle]
pub extern "C" fn tg_android_drain_events_json() -> *mut std::ffi::c_char {
    let events: Vec<serde_json::Value> = drain_events().iter().map(|e| e.to_json()).collect();
    match serde_json::to_string(&events) {
        Ok(json) => match std::ffi::CString::new(json) {
            Ok(c) => c.into_raw(),
            Err(_) => std::ptr::null_mut(),
        },
        Err(_) => std::ptr::null_mut(),
    }
}

/// Libera string de [`tg_android_drain_events_json`].
/// # Safety
/// `ptr` deve vir de `tg_android_drain_events_json` (ou ser null)
/// e não pode ser liberado duas vezes.
#[no_mangle]
pub unsafe extern "C" fn tg_android_free_string(ptr: *mut std::ffi::c_char) {
    if !ptr.is_null() {
        // SAFETY: contrato acima; retoma a posse do CString.
        drop(unsafe { std::ffi::CString::from_raw(ptr) });
    }
}

/// 1 = `RECORD_AUDIO` concedida; 0 = pedido disparado/negada;
/// -1 = erro/não inicializado/fora do Android.
#[no_mangle]
pub extern "C" fn tg_android_ensure_record_audio() -> i32 {
    match ensure_record_audio() {
        Ok(()) => 1,
        Err(PlatformError::PermissionRequired(_)) => 0,
        Err(_) => -1,
    }
}

/// 0 = vibrou; -1 = erro/sem vibrador.
#[no_mangle]
pub extern "C" fn tg_android_vibrate_oneshot(duration_ms: u64) -> i32 {
    match vibrate_oneshot(duration_ms, None) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Escreve texto UTF-8 no clipboard. 0 = ok; -1 = erro.
/// # Safety
/// `text` deve ser string C UTF-8 válida ou null.
#[no_mangle]
pub unsafe extern "C" fn tg_android_clipboard_write_text(text: *const std::ffi::c_char) -> i32 {
    if text.is_null() {
        return -1;
    }
    // SAFETY: contrato acima.
    let text = unsafe { std::ffi::CStr::from_ptr(text) };
    match text.to_str() {
        Ok(text) => match clipboard_write_text("Telegram Rust", text) {
            Ok(()) => 0,
            Err(_) => -1,
        },
        Err(_) => -1,
    }
}

// ---------------------------------------------------------------------------
// Testes da lógica pura (rodam no host; Android real sem aparelho
// nesta VM — ver android/README.md)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn padrao_vibracao_limites_e_cancelar() {
        assert_eq!(validate_vibrate_pattern(&[]).unwrap(), Vec::<u64>::new());
        assert_eq!(validate_vibrate_pattern(&[0]).unwrap(), Vec::<u64>::new());
        assert_eq!(
            validate_vibrate_pattern(&[100, 50, 100]).unwrap(),
            vec![100, 50, 100]
        );
        assert_eq!(
            validate_vibrate_pattern(&[99_000]).unwrap(),
            vec![MAX_VIBRATE_SEGMENT_MS]
        );
        assert!(validate_vibrate_pattern(&[10_000, 10_000, 10_000, 1]).is_err());
        assert!(validate_vibrate_pattern(&vec![1; MAX_VIBRATE_SEGMENTS + 1]).is_err());
    }

    #[test]
    fn orientacao_identidade_e_quarto_de_volta() {
        let (alpha, beta, gamma) = rotation_vector_to_orientation([0.0, 0.0, 0.0, 1.0]);
        assert!(alpha.abs() < 1e-9 && beta.abs() < 1e-9 && gamma.abs() < 1e-9);
        // Rotação de -90° em torno de Z (azimute 90° = leste):
        // quaternion (0,0,sin(-45°),cos(-45°)).
        let s = (-45f64).to_radians().sin() as f32;
        let c = (-45f64).to_radians().cos() as f32;
        let (alpha, beta, gamma) = rotation_vector_to_orientation([0.0, 0.0, s, c]);
        assert!((alpha - 90.0).abs() < 1e-4, "alpha={alpha}");
        assert!(beta.abs() < 1e-4 && gamma.abs() < 1e-4);
        // Vetor de 3 componentes (w derivado) = mesmo resultado.
        let (alpha3, _, _) = rotation_vector_to_orientation([0.0, 0.0, s, 0.0]);
        assert!((alpha3 - 90.0).abs() < 1e-4, "alpha3={alpha3}");
    }

    #[test]
    fn refresh_rate_clamp_faixa_telegram() {
        assert_eq!(clamp_refresh_rate_ms(None), 1000);
        assert_eq!(clamp_refresh_rate_ms(Some(0)), 20);
        assert_eq!(clamp_refresh_rate_ms(Some(100)), 100);
        assert_eq!(clamp_refresh_rate_ms(Some(60_000)), 1000);
    }

    #[test]
    fn evento_json_nomes_telegram_e_debug_redige_token() {
        let ev = PlatformEvent::SensorChanged {
            sample: SensorSample::DeviceOrientation {
                absolute: true,
                alpha: 10.0,
                beta: -5.0,
                gamma: 2.0,
                timestamp_ns: 1,
            },
        };
        let json = ev.to_json();
        assert_eq!(json["event"], "deviceOrientationChanged");
        assert_eq!(json["absolute"], true);

        let ev = PlatformEvent::BiometricAuthResult {
            request_id: 7,
            token: Some("segredo-do-token".into()),
            error: None,
        };
        assert!(!format!("{ev:?}").contains("segredo-do-token"));
        assert_eq!(ev.to_json()["biometric_token"], "segredo-do-token");
        assert_eq!(ev.to_json()["event"], "biometricAuthRequested");
    }

    #[test]
    fn haptic_waveforms_bem_formados() {
        for style in [
            HapticImpact::Light,
            HapticImpact::Medium,
            HapticImpact::Heavy,
            HapticImpact::Rigid,
            HapticImpact::Soft,
        ] {
            let (timings, amps) = impact_waveform(style);
            assert_eq!(timings.len(), amps.len());
            assert!(validate_vibrate_pattern(&timings).is_ok());
        }
        for kind in [
            HapticNotification::Error,
            HapticNotification::Success,
            HapticNotification::Warning,
        ] {
            let (timings, amps) = notification_waveform(kind);
            assert_eq!(timings.len(), amps.len());
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn fora_do_android_unsupported_honesto() {
        assert!(!is_initialized());
        assert!(matches!(
            permission_state(Permission::RecordAudio),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(matches!(
            haptic_selection(),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(matches!(
            clipboard_read_text(),
            Err(PlatformError::Unsupported(_))
        ));
        // Ação que não é haptic não é consumida.
        assert!(handle_haptic_action(&BridgeAction::Ready).is_none());
        let mut host = AndroidVibrationHost;
        assert!(!host.is_supported());
        assert!(!host.vibrate(&[100]));
    }
}

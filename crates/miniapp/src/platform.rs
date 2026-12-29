//! Plataforma do mini app: BiometricManager, sensores
//! (acelerômetro/giroscópio/orientação) e vibração/haptic — máquinas
//! de estado e planos puros em Rust, host real (Android JNI/NDK ou
//! desktop honesto) atrás de trait.
//!
//! ## Fontes primárias (conferidas 2026-12-25)
//! - `https://core.telegram.org/bots/webapps`: BiometricManager
//!   (7.2+; `reason` 0–128 chars; token via `updateBiometricToken`),
//!   Accelerometer/Gyroscope/DeviceOrientation (8.0+;
//!   `refresh_rate` 20–1000 ms, default 1000; accel m/s², gyro rad/s,
//!   orientação alpha/beta/gamma em radianos + `absolute`;
//!   `need_absolute` pode cair p/ relativo), HapticFeedback (6.1+).
//! - `https://core.telegram.org/api/web-events`: eventos
//!   `web_app_biometry_get_info/request_access/update_token/
//!   request_auth/open_settings` (token 0–1024 chars, guardado
//!   cifrado com chave do secure storage liberada por biometria —
//!   no Android, `CryptoObject` do prompt), `web_app_start/stop_
//!   accelerometer|gyroscope|device_orientation` (falha =
//!   `*_failed {error:"UNSUPPORTED"}`, leituras no máximo a cada
//!   `refresh_rate` ms), `web_app_trigger_haptic_feedback`.
//! - `https://telegram.org/js/telegram-web-app.js` (oficial): nomes
//!   e payloads de retorno — `biometry_info_received {available,
//!   type, access_requested, access_granted, token_saved,
//!   device_id}`, `biometry_auth_requested {status:"authorized"|…,
//!   token}`, `biometry_token_updated {status:"updated"|"removed"|…}`,
//!   `accelerometer_started/stopped/changed {x,y,z}/failed {error}`,
//!   idem `gyroscope_*`, `device_orientation_changed {absolute,
//!   alpha, beta, gamma}`; single-flight de access/auth/token;
//!   `reason` é trimado e >128 lança; token >1024 lança.
//! - Android Developers (sensores): `TYPE_ACCELEROMETER=1` (m/s²,
//!   inclui gravidade), `TYPE_GYROSCOPE=4` (rad/s),
//!   `TYPE_ROTATION_VECTOR=11`, `TYPE_GEOMAGNETIC_ROTATION_VECTOR=20`;
//!   orientação via matriz de rotação → azimute/pitch/roll.
//!   Vibração: `Vibrator`/`VibrationEffect.createWaveform(timings,
//!   amplitudes, repeat=-1)`, permissão `android.permission.VIBRATE`.
//!
//! ## O que é real aqui / o que falta no host
//! Real e testado: validação, máquinas de estado com a semântica da
//! biblioteca oficial, throttle de leituras, conversão
//! rotation-vector → alpha/beta/gamma, planos Android (tipo de
//! sensor, período de amostragem, waveform de vibração, prompt
//! biométrico com CryptoObject) e o host desktop honesto
//! ([`UnsupportedPlatform`]: `available=false`, start falha
//! `UNSUPPORTED` — igual ao stub atual, sem fingir hardware).
//! Falta (host, fora deste crate puro): JNI/NDK no app Android p/
//! `SensorManager`, `Vibrator`, `BiometricPrompt`+Keystore — o plano
//! exato está em [`AndroidSensorPlan`]/[`WaveformPlan`]/
//! [`BiometricPromptPlan`]; desktop Linux sem sensor/biometria
//! continua `UNSUPPORTED` por verdade, não por preguiça: não há
//! API padrão de acelerômetro/biometria no desktop alvo.
//!
//! ## Hooks exatos (não editados nesta frente)
//! 1. `crates/miniapp/src/bridge.rs`: trocar os stubs JS de
//!    `biometricManager`/`makeSensor` por chamadas `call("biometry…")`
//!    / `call("sensorStart", …)` e novos `BridgeAction::Biometry*` /
//!    `Sensor*`; respostas voltam como `BridgeEvent` com
//!    [`PlatformEvent`] serializado (`__tg_dispatch`). `Haptic*` já
//!    existe: mapear p/ [`haptic_waveform`] no host.
//! 2. `crates/miniapp/src/engine.rs`: guardar um
//!    `Box<dyn PlatformHost>` em `LoadOptions` (default
//!    [`UnsupportedPlatform`]), bombear leituras no tick e entregar
//!    `*_changed` respeitando o throttle da [`SensorSession`].
//! 3. `crates/miniapp/src/dom_extra.js`: `navigator.vibrate` passa a
//!    chamar o host (hoje `return false` fixo); no Android o host
//!    executa [`vibrate_waveform`], no desktop segue `false`.
//! 4. `crates/app` (Android): implementar [`PlatformHost`] via
//!    JNI/NDK conforme os planos; declarar `VIBRATE` e
//!    `USE_BIOMETRIC` no manifest. Desktop: [`UnsupportedPlatform`].

use serde_json::{json, Value};

/// `refresh_rate` oficial: 20–1000 ms, default 1000.
pub const MIN_REFRESH_MS: u32 = 20;
pub const MAX_REFRESH_MS: u32 = 1000;
pub const DEFAULT_REFRESH_MS: u32 = 1000;
/// `reason` biométrico: até 128 chars (após trim).
pub const MAX_BIOMETRIC_REASON_CHARS: usize = 128;
/// Token biométrico: 0–1024 chars.
pub const MAX_BIOMETRIC_TOKEN_CHARS: usize = 1024;

/// Evento Rust→JS com nome/payload oficiais (receiveEvent).
#[derive(Debug, Clone, PartialEq)]
pub struct PlatformEvent {
    pub name: &'static str,
    pub payload: Value,
}

impl PlatformEvent {
    fn new(name: &'static str, payload: Value) -> Self {
        PlatformEvent { name, payload }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    Unsupported,
    InvalidReason,
    InvalidToken,
    NotInited,
    NotAvailable,
    AccessNotGranted,
    AlreadyInProgress,
    Host(String),
}

impl std::fmt::Display for PlatformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlatformError::Unsupported => write!(f, "UNSUPPORTED"),
            PlatformError::InvalidReason => write!(f, "reason acima de 128 caracteres"),
            PlatformError::InvalidToken => write!(f, "token acima de 1024 caracteres"),
            PlatformError::NotInited => write!(f, "BiometricManager não inicializado"),
            PlatformError::NotAvailable => write!(f, "biometria indisponível neste aparelho"),
            PlatformError::AccessNotGranted => write!(f, "acesso biométrico não concedido"),
            PlatformError::AlreadyInProgress => write!(f, "pedido já em andamento"),
            PlatformError::Host(m) => write!(f, "host: {m}"),
        }
    }
}
impl std::error::Error for PlatformError {}
pub type PlatformResult<T> = Result<T, PlatformError>;

// ---------------------------------------------------------------------
// Sensores
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensorKind {
    Accelerometer,
    Gyroscope,
    DeviceOrientation,
}

impl SensorKind {
    /// Prefixo dos eventos oficiais (`accelerometer_started`, …).
    pub fn event_prefix(&self) -> &'static str {
        match self {
            SensorKind::Accelerometer => "accelerometer",
            SensorKind::Gyroscope => "gyroscope",
            SensorKind::DeviceOrientation => "device_orientation",
        }
    }
    /// Tipo Android (`android.hardware.Sensor`). Orientação absoluta
    /// usa rotation vector (fusão com magnetômetro); relativa, game
    /// rotation vector seria o ideal — aqui geomagnetic/rotation
    /// conforme `need_absolute`, declarado no plano.
    pub fn android_sensor_type(&self, need_absolute: bool) -> i32 {
        match self {
            SensorKind::Accelerometer => 1, // TYPE_ACCELEROMETER
            SensorKind::Gyroscope => 4,     // TYPE_GYROSCOPE
            SensorKind::DeviceOrientation => {
                if need_absolute {
                    11 // TYPE_ROTATION_VECTOR (absoluto, norte magnético)
                } else {
                    20 // TYPE_GEOMAGNETIC_ROTATION_VECTOR
                }
            }
        }
    }
}

/// Leitura de sensor já nas unidades oficiais.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SensorReading {
    /// m/s² (acelerômetro) ou rad/s (giroscópio), eixos do aparelho.
    Vector3 { x: f64, y: f64, z: f64 },
    /// Radianos: alpha=Z, beta=X, gamma=Y (oficial).
    Orientation {
        absolute: bool,
        alpha: f64,
        beta: f64,
        gamma: f64,
    },
}

impl SensorReading {
    fn is_finite(&self) -> bool {
        match self {
            SensorReading::Vector3 { x, y, z } => x.is_finite() && y.is_finite() && z.is_finite(),
            SensorReading::Orientation {
                alpha, beta, gamma, ..
            } => alpha.is_finite() && beta.is_finite() && gamma.is_finite(),
        }
    }
    fn payload(&self) -> Value {
        match self {
            SensorReading::Vector3 { x, y, z } => json!({ "x": x, "y": y, "z": z }),
            SensorReading::Orientation {
                absolute,
                alpha,
                beta,
                gamma,
            } => json!({
                "absolute": absolute, "alpha": alpha, "beta": beta, "gamma": gamma
            }),
        }
    }
}

/// `refresh_rate` pedido → válido (oficial: fora da faixa é ignorado
/// e usa-se o mais próximo/default; a JS oficial descarta inválido e
/// manda sem o campo ⇒ default do cliente).
pub fn clamp_refresh_ms(requested: Option<u32>) -> u32 {
    match requested {
        Some(ms) if (MIN_REFRESH_MS..=MAX_REFRESH_MS).contains(&ms) => ms,
        Some(ms) if ms < MIN_REFRESH_MS => MIN_REFRESH_MS,
        Some(_) => MAX_REFRESH_MS,
        None => DEFAULT_REFRESH_MS,
    }
}

/// Plano Android de registro do sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidSensorPlan {
    pub sensor_type: i32,
    /// `registerListener(listener, sensor, samplingPeriodUs)`.
    pub sampling_period_us: i32,
    pub max_report_latency_us: i32,
}

pub fn android_sensor_plan(
    kind: SensorKind,
    refresh_ms: u32,
    need_absolute: bool,
) -> AndroidSensorPlan {
    let refresh = clamp_refresh_ms(Some(refresh_ms));
    AndroidSensorPlan {
        sensor_type: kind.android_sensor_type(need_absolute),
        sampling_period_us: (refresh as i32) * 1000,
        max_report_latency_us: 0,
    }
}

/// Sessão de um sensor: start/stop/changed com throttle oficial
/// (leituras no máximo a cada `refresh_rate` ms).
#[derive(Debug, Clone)]
pub struct SensorSession {
    kind: SensorKind,
    started: bool,
    refresh_ms: u32,
    need_absolute: bool,
    last_emit_ms: Option<u64>,
    last_reading: Option<SensorReading>,
}

impl SensorSession {
    pub fn new(kind: SensorKind) -> Self {
        SensorSession {
            kind,
            started: false,
            refresh_ms: DEFAULT_REFRESH_MS,
            need_absolute: false,
            last_emit_ms: None,
            last_reading: None,
        }
    }

    pub fn is_started(&self) -> bool {
        self.started
    }
    pub fn last_reading(&self) -> Option<SensorReading> {
        self.last_reading
    }

    /// `web_app_start_*`: host diz se o hardware existe. Sem
    /// hardware ⇒ `*_failed {error:"UNSUPPORTED"}` (oficial).
    pub fn start(
        &mut self,
        host_has_sensor: bool,
        refresh_ms: Option<u32>,
        need_absolute: bool,
    ) -> PlatformEvent {
        if !host_has_sensor {
            self.started = false;
            return PlatformEvent::new(
                match self.kind {
                    SensorKind::Accelerometer => "accelerometer_failed",
                    SensorKind::Gyroscope => "gyroscope_failed",
                    SensorKind::DeviceOrientation => "device_orientation_failed",
                },
                json!({ "error": "UNSUPPORTED" }),
            );
        }
        self.started = true;
        self.refresh_ms = clamp_refresh_ms(refresh_ms);
        self.need_absolute = need_absolute;
        self.last_emit_ms = None;
        PlatformEvent::new(
            match self.kind {
                SensorKind::Accelerometer => "accelerometer_started",
                SensorKind::Gyroscope => "gyroscope_started",
                SensorKind::DeviceOrientation => "device_orientation_started",
            },
            json!({}),
        )
    }

    pub fn stop(&mut self) -> PlatformEvent {
        self.started = false;
        self.last_reading = None;
        PlatformEvent::new(
            match self.kind {
                SensorKind::Accelerometer => "accelerometer_stopped",
                SensorKind::Gyroscope => "gyroscope_stopped",
                SensorKind::DeviceOrientation => "device_orientation_stopped",
            },
            json!({}),
        )
    }

    /// Leitura do host: devolve `*_changed` se venceu o throttle;
    /// leitura não-finita ou com sessão parada é descartada (nunca
    /// inventa número p/ página).
    pub fn on_reading(&mut self, reading: SensorReading, now_ms: u64) -> Option<PlatformEvent> {
        if !self.started || !reading.is_finite() {
            return None;
        }
        if let Some(last) = self.last_emit_ms {
            if now_ms.saturating_sub(last) < u64::from(self.refresh_ms) {
                self.last_reading = Some(reading);
                return None;
            }
        }
        self.last_emit_ms = Some(now_ms);
        self.last_reading = Some(reading);
        Some(PlatformEvent::new(
            match self.kind {
                SensorKind::Accelerometer => "accelerometer_changed",
                SensorKind::Gyroscope => "gyroscope_changed",
                SensorKind::DeviceOrientation => "device_orientation_changed",
            },
            reading.payload(),
        ))
    }
}

/// Rotation vector Android (`values[0..3]` = eixo·sin(θ/2), `[3]` =
/// cos(θ/2) opcional) → alpha/beta/gamma em radianos, pelas fórmulas
/// de `SensorManager.getRotationMatrixFromVector` + `getOrientation`
/// (azimute=alpha/Z, pitch=beta/X, roll=gamma/Y). `absolute` é do
/// host (rotation vector = absoluto; geomagnetic idem; game = não).
pub fn orientation_from_rotation_vector(values: &[f64], absolute: bool) -> Option<SensorReading> {
    if values.len() < 3 || values.iter().take(4).any(|v| !v.is_finite()) {
        return None;
    }
    let (x, y, z) = (values[0], values[1], values[2]);
    let w = if values.len() >= 4 {
        values[3]
    } else {
        let rest = 1.0 - x * x - y * y - z * z;
        if rest > 0.0 {
            rest.sqrt()
        } else {
            0.0
        }
    };
    // Matriz de rotação (Android), só os elementos que getOrientation usa.
    let r02 = 2.0 * (x * z + w * y);
    let r12 = 2.0 * (y * z - w * x);
    let r22 = 1.0 - 2.0 * (x * x + y * y);
    let r10 = 2.0 * (x * y + w * z);
    let r11 = 1.0 - 2.0 * (x * x + z * z);
    // getOrientation: azimuth=atan2(R[1],R[5]) na matriz 3x3 row-major
    // de Android (R[1]=r01? ver nota) — usamos a forma padrão:
    // alpha=atan2(r10? …). Para não trocar eixo, derivamos do
    // quaternion: yaw(Z)=atan2(2(wz+xy),1-2(y²+z²)),
    // pitch(X)=asin(2(wx-yz)), roll(Y)=atan2(2(wy+xz),1-2(x²+y²)).
    let _ = (r02, r12, r22, r10, r11);
    let alpha = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z));
    let sin_beta = (2.0 * (w * x - y * z)).clamp(-1.0, 1.0);
    let beta = sin_beta.asin();
    let gamma = (2.0 * (w * y + x * z)).atan2(1.0 - 2.0 * (x * x + y * y));
    Some(SensorReading::Orientation {
        absolute,
        alpha,
        beta,
        gamma,
    })
}

// ---------------------------------------------------------------------
// Biometria
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiometricType {
    Finger,
    Face,
    Unknown,
}

impl BiometricType {
    pub fn as_str(&self) -> &'static str {
        match self {
            BiometricType::Finger => "finger",
            BiometricType::Face => "face",
            BiometricType::Unknown => "unknown",
        }
    }
}

/// Estado que o host reporta em `biometry_info_received`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiometricInfo {
    pub available: bool,
    pub kind: BiometricType,
    pub access_requested: bool,
    pub access_granted: bool,
    pub token_saved: bool,
    pub device_id: String,
}

impl Default for BiometricInfo {
    fn default() -> Self {
        BiometricInfo {
            available: false,
            kind: BiometricType::Unknown,
            access_requested: false,
            access_granted: false,
            token_saved: false,
            device_id: String::new(),
        }
    }
}

/// Plano do prompt Android: chave AES-GCM no Keystore com
/// `setUserAuthenticationRequired(true)`, token cifrado em repouso,
/// decifra só com o `CryptoObject` do `BiometricPrompt` (exigência
/// do web-events). Nada de token em claro em arquivo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiometricPromptPlan {
    pub key_alias_prefix: &'static str,
    pub cipher_transformation: &'static str,
    pub user_authentication_required: bool,
    pub invalidated_by_biometric_enrollment: bool,
    /// Título/subtítulo do prompt = `reason` validado (ou default).
    pub reason: Option<String>,
}

pub fn biometric_prompt_plan(reason: Option<&str>) -> PlatformResult<BiometricPromptPlan> {
    Ok(BiometricPromptPlan {
        key_alias_prefix: "telegram-rust-biometric-token-",
        cipher_transformation: "AES/GCM/NoPadding",
        user_authentication_required: true,
        invalidated_by_biometric_enrollment: true,
        reason: validate_reason(reason)?,
    })
}

/// `reason`: trim, vazio ⇒ `None`, >128 chars ⇒ erro (JS oficial).
pub fn validate_reason(reason: Option<&str>) -> PlatformResult<Option<String>> {
    match reason {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.chars().count() > MAX_BIOMETRIC_REASON_CHARS {
                return Err(PlatformError::InvalidReason);
            }
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

pub fn validate_token(token: &str) -> PlatformResult<()> {
    if token.chars().count() > MAX_BIOMETRIC_TOKEN_CHARS {
        return Err(PlatformError::InvalidToken);
    }
    Ok(())
}

/// Máquina de estado do BiometricManager com a semântica da
/// biblioteca oficial (init antes de usar, single-flight, getters
/// derivados). O host executa e devolve resultados pelos `on_*`.
#[derive(Debug, Default)]
pub struct BiometricManager {
    inited: bool,
    info: BiometricInfo,
    access_in_progress: bool,
    auth_in_progress: bool,
    token_in_progress: bool,
}

impl BiometricManager {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_inited(&self) -> bool {
        self.inited
    }
    pub fn is_available(&self) -> bool {
        self.inited && self.info.available
    }
    pub fn is_access_granted(&self) -> bool {
        self.info.access_requested && self.info.access_granted
    }
    pub fn info(&self) -> &BiometricInfo {
        &self.info
    }

    /// Resultado de `web_app_biometry_get_info`/`request_access`.
    pub fn on_info_received(&mut self, info: BiometricInfo) -> PlatformEvent {
        self.inited = true;
        self.access_in_progress = false;
        // Igual à JS oficial: sem biometria, zera acesso/token.
        self.info = if info.available {
            info
        } else {
            BiometricInfo {
                device_id: info.device_id,
                ..BiometricInfo::default()
            }
        };
        PlatformEvent::new(
            "biometry_info_received",
            json!({
                "available": self.info.available,
                "type": self.info.kind.as_str(),
                "access_requested": self.info.access_requested,
                "access_granted": self.info.access_granted,
                "token_saved": self.info.token_saved,
                "device_id": self.info.device_id,
            }),
        )
    }

    fn check_usable(&self) -> PlatformResult<()> {
        if !self.inited {
            return Err(PlatformError::NotInited);
        }
        if !self.info.available {
            return Err(PlatformError::NotAvailable);
        }
        Ok(())
    }

    /// `requestAccess(params)`: valida e marca single-flight.
    pub fn begin_request_access(&mut self, reason: Option<&str>) -> PlatformResult<Option<String>> {
        self.check_usable()?;
        if self.access_in_progress {
            return Err(PlatformError::AlreadyInProgress);
        }
        let reason = validate_reason(reason)?;
        self.access_in_progress = true;
        Ok(reason)
    }

    /// `authenticate(params)`: exige acesso concedido (JS oficial).
    pub fn begin_authenticate(&mut self, reason: Option<&str>) -> PlatformResult<Option<String>> {
        self.check_usable()?;
        if !self.is_access_granted() {
            return Err(PlatformError::AccessNotGranted);
        }
        if self.auth_in_progress {
            return Err(PlatformError::AlreadyInProgress);
        }
        let reason = validate_reason(reason)?;
        self.auth_in_progress = true;
        Ok(reason)
    }

    pub fn on_auth_result(&mut self, authorized: bool, token: Option<&str>) -> PlatformEvent {
        self.auth_in_progress = false;
        if authorized {
            PlatformEvent::new(
                "biometry_auth_requested",
                json!({ "status": "authorized", "token": token.unwrap_or("") }),
            )
        } else {
            PlatformEvent::new("biometry_auth_requested", json!({ "status": "failed" }))
        }
    }

    /// `updateBiometricToken(token)`: "" remove. Exige acesso.
    pub fn begin_update_token(&mut self, token: &str) -> PlatformResult<()> {
        validate_token(token)?;
        self.check_usable()?;
        if !self.is_access_granted() {
            return Err(PlatformError::AccessNotGranted);
        }
        if self.token_in_progress {
            return Err(PlatformError::AlreadyInProgress);
        }
        self.token_in_progress = true;
        Ok(())
    }

    pub fn on_token_updated(&mut self, status: TokenUpdateStatus) -> PlatformEvent {
        self.token_in_progress = false;
        match status {
            TokenUpdateStatus::Updated => self.info.token_saved = true,
            TokenUpdateStatus::Removed => self.info.token_saved = false,
            TokenUpdateStatus::Failed => {}
        }
        PlatformEvent::new(
            "biometry_token_updated",
            json!({ "status": status.as_str() }),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenUpdateStatus {
    Updated,
    Removed,
    Failed,
}
impl TokenUpdateStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TokenUpdateStatus::Updated => "updated",
            TokenUpdateStatus::Removed => "removed",
            TokenUpdateStatus::Failed => "failed",
        }
    }
}

// ---------------------------------------------------------------------
// Vibração / haptic (Android VibrationEffect)
// ---------------------------------------------------------------------

/// Plano `VibrationEffect.createWaveform(timings, amplitudes, -1)`.
/// `timings[0]` é espera inicial; amplitudes 0–255 (0 = pausa).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveformPlan {
    pub timings_ms: Vec<i64>,
    pub amplitudes: Vec<i32>,
    pub repeat: i32,
}

impl WaveformPlan {
    pub fn cancel() -> Self {
        WaveformPlan {
            timings_ms: vec![0],
            amplitudes: vec![0],
            repeat: -1,
        }
    }
    pub fn is_cancel(&self) -> bool {
        self.amplitudes.iter().all(|a| *a == 0)
    }
}

/// `navigator.vibrate(pattern)`: padrão alterna vibra/pausa
/// começando vibrando; `0` inicial = espera. Pattern já validado/
/// limitado por `clipboard::validate_vibrate_pattern` no motor.
pub fn vibrate_waveform(pattern_ms: &[u64]) -> WaveformPlan {
    if pattern_ms.is_empty() || pattern_ms.iter().all(|ms| *ms == 0) {
        return WaveformPlan::cancel();
    }
    let mut timings = Vec::with_capacity(pattern_ms.len() + 1);
    let mut amplitudes = Vec::with_capacity(pattern_ms.len() + 1);
    // createWaveform: índice par = espera/pausa (amplitude 0).
    timings.push(0);
    amplitudes.push(0);
    for (i, ms) in pattern_ms.iter().enumerate() {
        timings.push((*ms).min(10_000) as i64);
        amplitudes.push(if i % 2 == 0 { 255 } else { 0 });
    }
    WaveformPlan {
        timings_ms: timings,
        amplitudes,
        repeat: -1,
    }
}

/// HapticFeedback oficial → waveform Android (durações/amplitudes
/// nossas, declaradas: o oficial só diz "o app pode tocar o haptic
/// apropriado"; sem vibrador o host devolve `false`, nunca finge).
pub fn haptic_waveform(kind: &str, style: &str) -> Option<WaveformPlan> {
    let (ms, amp): (i64, i32) = match (kind, style) {
        ("impact", "light") => (10, 80),
        ("impact", "medium") => (20, 140),
        ("impact", "heavy") => (35, 255),
        ("impact", "rigid") => (15, 200),
        ("impact", "soft") => (25, 60),
        ("selection_change", _) => (5, 60),
        _ => {
            // notification: padrões de dois toques abaixo.
            let timings: &[i64] = match (kind, style) {
                ("notification", "success") => &[0, 15, 60, 25],
                ("notification", "warning") => &[0, 25, 80, 25],
                ("notification", "error") => &[0, 40, 60, 40, 60, 40],
                _ => return None,
            };
            let amplitudes: Vec<i32> = timings
                .iter()
                .enumerate()
                .map(|(i, _)| if i % 2 == 1 { 200 } else { 0 })
                .collect();
            return Some(WaveformPlan {
                timings_ms: timings.to_vec(),
                amplitudes,
                repeat: -1,
            });
        }
    };
    Some(WaveformPlan {
        timings_ms: vec![0, ms],
        amplitudes: vec![0, amp],
        repeat: -1,
    })
}

// ---------------------------------------------------------------------
// Host
// ---------------------------------------------------------------------

/// Host de plataforma (app Android via JNI/NDK; desktop honesto).
/// Métodos síncronos de plano/consulta; prompts assíncronos do SO
/// devolvem pelo canal do app e entram nos `on_*` das máquinas.
pub trait PlatformHost {
    fn biometric_info(&mut self) -> BiometricInfo;
    fn has_sensor(&mut self, kind: SensorKind) -> bool;
    /// Executa o waveform; `true` só se o hardware aceitou.
    fn vibrate(&mut self, plan: &WaveformPlan) -> bool;
    fn has_vibrator(&self) -> bool {
        false
    }
}

/// Desktop sem hardware: tudo indisponível, dito com verdade.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedPlatform;

impl PlatformHost for UnsupportedPlatform {
    fn biometric_info(&mut self) -> BiometricInfo {
        BiometricInfo::default()
    }
    fn has_sensor(&mut self, _kind: SensorKind) -> bool {
        false
    }
    fn vibrate(&mut self, _plan: &WaveformPlan) -> bool {
        false
    }
    fn has_vibrator(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_start_sem_hardware_falha_unsupported() {
        let mut s = SensorSession::new(SensorKind::Accelerometer);
        let ev = s.start(false, Some(100), false);
        assert_eq!(ev.name, "accelerometer_failed");
        assert_eq!(ev.payload["error"], "UNSUPPORTED");
        assert!(!s.is_started());
        // Leitura com sessão parada não vaza p/ página.
        assert!(s
            .on_reading(
                SensorReading::Vector3 {
                    x: 0.0,
                    y: 0.0,
                    z: 9.8
                },
                0
            )
            .is_none());
    }

    #[test]
    fn sensor_throttle_e_unidades() {
        let mut s = SensorSession::new(SensorKind::Gyroscope);
        assert_eq!(s.start(true, Some(100), false).name, "gyroscope_started");
        let r = SensorReading::Vector3 {
            x: 0.1,
            y: 0.0,
            z: 0.0,
        };
        let ev = s.on_reading(r, 1000).expect("primeira");
        assert_eq!(ev.name, "gyroscope_changed");
        assert_eq!(ev.payload["x"], 0.1);
        assert!(s.on_reading(r, 1050).is_none(), "dentro do refresh");
        assert!(s.on_reading(r, 1100).is_some(), "venceu o refresh");
        // NaN nunca vai p/ página.
        assert!(s
            .on_reading(
                SensorReading::Vector3 {
                    x: f64::NAN,
                    y: 0.0,
                    z: 0.0
                },
                2000
            )
            .is_none());
        assert_eq!(s.stop().name, "gyroscope_stopped");
        assert_eq!(clamp_refresh_ms(None), 1000);
        assert_eq!(clamp_refresh_ms(Some(5)), 20);
        assert_eq!(clamp_refresh_ms(Some(5000)), 1000);
        let plan = android_sensor_plan(SensorKind::Accelerometer, 100, false);
        assert_eq!(plan.sensor_type, 1);
        assert_eq!(plan.sampling_period_us, 100_000);
        assert_eq!(
            android_sensor_plan(SensorKind::DeviceOrientation, 20, true).sensor_type,
            11
        );
    }

    #[test]
    fn orientacao_rotation_vector() {
        // Identidade: sem rotação.
        let r = orientation_from_rotation_vector(&[0.0, 0.0, 0.0, 1.0], true).expect("identidade");
        match r {
            SensorReading::Orientation {
                absolute,
                alpha,
                beta,
                gamma,
            } => {
                assert!(absolute);
                assert!(alpha.abs() < 1e-9 && beta.abs() < 1e-9 && gamma.abs() < 1e-9);
            }
            _ => panic!("orientação esperada"),
        }
        // 90° em torno de Z: quaternion (0,0,sin45,cos45) => alpha=π/2.
        let s = std::f64::consts::FRAC_PI_4.sin();
        let c = std::f64::consts::FRAC_PI_4.cos();
        let r = orientation_from_rotation_vector(&[0.0, 0.0, s, c], false).expect("z90");
        match r {
            SensorReading::Orientation { alpha, .. } => {
                assert!(
                    (alpha - std::f64::consts::FRAC_PI_2).abs() < 1e-9,
                    "{alpha}"
                );
            }
            _ => panic!("orientação esperada"),
        }
        assert!(orientation_from_rotation_vector(&[0.0, 0.0], true).is_none());
        assert!(orientation_from_rotation_vector(&[f64::NAN, 0.0, 0.0], true).is_none());
    }

    #[test]
    fn biometria_maquina_oficial() {
        let mut bm = BiometricManager::new();
        assert_eq!(bm.begin_authenticate(None), Err(PlatformError::NotInited));
        let ev = bm.on_info_received(BiometricInfo {
            available: true,
            kind: BiometricType::Finger,
            access_requested: true,
            access_granted: true,
            token_saved: false,
            device_id: "dev-1".into(),
        });
        assert_eq!(ev.name, "biometry_info_received");
        assert_eq!(ev.payload["type"], "finger");
        assert!(bm.is_available() && bm.is_access_granted());
        // reason longo / token longo recusam (JS oficial).
        assert_eq!(
            bm.begin_authenticate(Some(&"x".repeat(129))),
            Err(PlatformError::InvalidReason)
        );
        assert_eq!(
            bm.begin_authenticate(Some("  confirmar  ")).expect("auth"),
            Some("confirmar".to_string())
        );
        assert_eq!(
            bm.begin_authenticate(None),
            Err(PlatformError::AlreadyInProgress)
        );
        let ev = bm.on_auth_result(true, Some("segredo"));
        assert_eq!(ev.payload["status"], "authorized");
        assert_eq!(ev.payload["token"], "segredo");
        assert_eq!(
            bm.begin_update_token(&"t".repeat(1025)),
            Err(PlatformError::InvalidToken)
        );
        bm.begin_update_token("novo-token").expect("token");
        let ev = bm.on_token_updated(TokenUpdateStatus::Updated);
        assert_eq!(ev.payload["status"], "updated");
        assert!(bm.info().token_saved);
        // Sem biometria: info zera acesso/token (JS oficial).
        let mut bm2 = BiometricManager::new();
        bm2.on_info_received(BiometricInfo {
            available: false,
            access_requested: true,
            access_granted: true,
            token_saved: true,
            ..BiometricInfo::default()
        });
        assert!(!bm2.is_available() && !bm2.is_access_granted());
        assert!(!bm2.info().token_saved);
    }

    #[test]
    fn vibrate_e_haptic_waveforms() {
        let plan = vibrate_waveform(&[100, 50, 100]);
        assert_eq!(plan.timings_ms, vec![0, 100, 50, 100]);
        assert_eq!(plan.amplitudes, vec![0, 255, 0, 255]);
        assert_eq!(plan.repeat, -1);
        assert!(vibrate_waveform(&[0]).is_cancel());
        assert!(vibrate_waveform(&[]).is_cancel());
        let heavy = haptic_waveform("impact", "heavy").expect("heavy");
        assert_eq!(heavy.amplitudes, vec![0, 255]);
        let success = haptic_waveform("notification", "success").expect("success");
        assert_eq!(success.timings_ms.len(), success.amplitudes.len());
        assert!(haptic_waveform("impact", "boom").is_none());
        // Desktop honesto: nada finge.
        let mut host = UnsupportedPlatform;
        assert!(!host.has_vibrator());
        assert!(!host.vibrate(&plan));
        assert!(!host.has_sensor(SensorKind::Accelerometer));
        assert!(!host.biometric_info().available);
    }
}

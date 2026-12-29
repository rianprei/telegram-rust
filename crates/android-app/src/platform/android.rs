//! Implementação Android da fachada [`super`]: JNI (crate `jni`)
//! p/ permissões/vibrador/clipboard/biometria e NDK
//! (`ASensorManager` via `android_activity::ndk_sys`) p/ sensores.
//!
//! Inicialização em [`on_create`], chamado pelo
//! `android_on_create` exportado em `lib.rs` (hook do
//! `android-activity` na thread Java principal, antes do
//! `android_main` do app — sem editar `crates/app`).
//!
//! Segurança de thread: todo JNI passa por [`with_state`], que
//! segura o lock do estado durante a chamada (serializa a
//! plataforma; chamadas são curtas e nenhuma bloqueia esperando
//! usuário — prompt/diálogo são assíncronos). O callback
//! biométrico nativo não pega esse lock. Sensores têm thread
//! própria e não fazem JNI.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use android_activity::ndk_sys;
use jni::objects::{JClass, JObject, JString};
use jni::refs::Global;
use jni::{jni_sig, jni_str, Env, JValue, JavaVM};

use super::{
    lock, push_event, BiometricAvailability, BiometricError, BiometricPromptText, BiometricStatus,
    BiometricType, Permission, PermissionState, PlatformError, PlatformEvent, PlatformResult,
    SensorInfo, SensorKind, SensorSample,
};

const BRIDGE_CLASS: &str = "dev/rian/telegramrust/PlatformBridge";
const KEY_ALIAS: &str = "telegram_rust_biometric_token";
const TOKEN_FILE: &str = "biometric_token.b64";
/// Códigos de erro nossos (negativos, fora da faixa do Android).
const ERR_KEY_INVALIDATED: i32 = -1001;

struct State {
    vm: JavaVM,
    activity: Global<JObject<'static>>,
    /// Classe do shim Java, resolvida no `on_create` (thread Java
    /// principal, classloader do app). `None` se o dex não tiver
    /// a classe (APK montado sem o shim): biometria e pedido de
    /// permissão degradam p/ erro limpo, o resto segue via JNI.
    bridge: Option<Global<JClass<'static>>>,
    sdk: i32,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static FILES_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn is_initialized() -> bool {
    lock(&STATE).is_some()
}

pub fn sdk_int() -> Option<i32> {
    lock(&STATE).as_ref().map(|s| s.sdk)
}

/// Chamado do `android_on_create` (thread Java principal).
/// Nunca panica: falha de init vira log e fachada
/// `NotInitialized`/`Unsupported`, o app sobe do mesmo jeito.
pub fn on_create(state: &android_activity::OnCreateState) {
    let result = std::panic::catch_unwind(|| init(state));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("telegram-rust platform: init falhou: {e}"),
        Err(_) => eprintln!("telegram-rust platform: init panickou (ignorado)"),
    }
}

fn init(state: &android_activity::OnCreateState) -> PlatformResult<()> {
    if state.vm_as_ptr().is_null() || state.activity_as_ptr().is_null() {
        return Err(PlatformError::NotInitialized);
    }
    // SAFETY: ponteiros do android-activity, válidos durante o
    // on_create; JavaVM é singleton do processo.
    let vm = unsafe { JavaVM::from_raw(state.vm_as_ptr().cast()) };
    let activity_raw = state.activity_as_ptr() as jni::sys::jobject;
    vm.attach_current_thread(|env| -> PlatformResult<()> {
        // SAFETY: referência (global) da Activity válida durante
        // o on_create; Cast não deleta a referência alheia.
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
        let activity_global = env.new_global_ref(activity)?;
        let bridge = match env.find_class(jni_str!("dev/rian/telegramrust/PlatformBridge")) {
            Ok(class) => match env.new_global_ref(&class) {
                Ok(global) => Some(global),
                Err(e) => {
                    eprintln!("telegram-rust platform: global ref do shim falhou: {e}");
                    None
                }
            },
            Err(e) => {
                eprintln!(
                    "telegram-rust platform: shim {BRIDGE_CLASS} não encontrado ({e}); \
                     biometria/pedido de permissão indisponíveis"
                );
                None
            }
        };
        let sdk = env
            .get_static_field(
                jni_str!("android/os/Build$VERSION"),
                jni_str!("SDK_INT"),
                jni_sig!("I"),
            )
            .and_then(|v| v.i())
            .unwrap_or(0);
        if let Ok(files_dir) = files_dir_of(env, &activity_global) {
            *lock(&FILES_DIR) = files_dir;
        }
        *lock(&STATE) = Some(State {
            vm: vm.clone(),
            activity: activity_global,
            bridge,
            sdk,
        });
        Ok(())
    })
}

fn files_dir_of(env: &mut Env, activity: &JObject) -> PlatformResult<Option<PathBuf>> {
    let dir = env
        .call_method(
            activity,
            jni_str!("getFilesDir"),
            jni_sig!("()Ljava/io/File;"),
            &[],
        )?
        .l()?;
    if dir.is_null() {
        return Ok(None);
    }
    let path = env
        .call_method(
            &dir,
            jni_str!("getAbsolutePath"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )?
        .l()?;
    Ok(jobject_to_string(env, path)?.map(PathBuf::from))
}

/// Executa `f` com Env anexado + Activity (+ shim, se houver).
/// Serializa pelo lock do estado (ver doc do módulo).
fn with_state<T>(
    f: impl FnOnce(&mut Env, &JObject<'static>, Option<&JClass<'static>>, i32) -> PlatformResult<T>,
) -> PlatformResult<T> {
    let guard = lock(&STATE);
    let state = guard.as_ref().ok_or(PlatformError::NotInitialized)?;
    let bridge: Option<&JClass<'static>> = state.bridge.as_deref();
    state
        .vm
        .attach_current_thread(|env| f(env, &state.activity, bridge, state.sdk))
}

fn bridge_required<'a>(bridge: Option<&'a JClass<'static>>) -> PlatformResult<&'a JClass<'static>> {
    bridge.ok_or_else(|| {
        PlatformError::Unsupported("shim Java PlatformBridge ausente no APK (classes.dex)".into())
    })
}

/// JObject que deveria ser String (ou null) → String Rust.
fn jobject_to_string(env: &mut Env, obj: JObject) -> PlatformResult<Option<String>> {
    if obj.is_null() {
        return Ok(None);
    }
    let string: JString = env.cast_local::<JString>(obj)?;
    Ok(Some(string.try_to_string(env)?))
}

/// `activity.getSystemService(name)` entregue ao closure.
fn service_with<T>(
    env: &mut Env,
    activity: &JObject,
    name: &str,
    f: impl FnOnce(&mut Env, &JObject) -> PlatformResult<T>,
) -> PlatformResult<T> {
    let name_j = env.new_string(name)?;
    let service = env
        .call_method(
            activity,
            jni_str!("getSystemService"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
            &[JValue::Object(&name_j)],
        )?
        .l()?;
    if service.is_null() {
        return Err(PlatformError::Unsupported(format!(
            "serviço do sistema '{name}' indisponível"
        )));
    }
    f(env, &service)
}

// ---------------------------------------------------------------------------
// Permissões
// ---------------------------------------------------------------------------

static DECLARED_CACHE: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn declared_permissions(env: &mut Env, activity: &JObject) -> PlatformResult<Vec<String>> {
    if let Some(cached) = lock(&DECLARED_CACHE).as_ref() {
        return Ok(cached.clone());
    }
    let declared = declared_permissions_uncached(env, activity)?;
    *lock(&DECLARED_CACHE) = Some(declared.clone());
    Ok(declared)
}

fn declared_permissions_uncached(env: &mut Env, activity: &JObject) -> PlatformResult<Vec<String>> {
    let pm = env
        .call_method(
            activity,
            jni_str!("getPackageManager"),
            jni_sig!("()Landroid/content/pm/PackageManager;"),
            &[],
        )?
        .l()?;
    let pkg = env
        .call_method(
            activity,
            jni_str!("getPackageName"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )?
        .l()?;
    // GET_PERMISSIONS = 0x1000. getPackageInfo(String,int) está
    // depreciado mas funciona em todas as APIs >= 26; a variante
    // PackageInfoFlags é API 33+.
    let info = env
        .call_method(
            &pm,
            jni_str!("getPackageInfo"),
            jni_sig!("(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;"),
            &[JValue::Object(&pkg), JValue::Int(0x1000)],
        )?
        .l()?;
    if info.is_null() {
        return Ok(Vec::new());
    }
    let field = env.get_field(
        &info,
        jni_str!("requestedPermissions"),
        jni_sig!("[Ljava/lang/String;"),
    )?;
    let array = field.l()?;
    if array.is_null() {
        return Ok(Vec::new());
    }
    let array = env.cast_local::<jni::objects::JObjectArray>(array)?;
    let len = array.len(env)?;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let element = array.get_element(env, i)?;
        if let Some(s) = jobject_to_string(env, element)? {
            out.push(s);
        }
    }
    Ok(out)
}

fn permission_state_in(
    env: &mut Env,
    activity: &JObject,
    permission: Permission,
    declared: &[String],
    sdk: i32,
) -> PlatformResult<PermissionState> {
    // USE_BIOMETRIC só existe da API 28; antes vale USE_FINGERPRINT
    // (checkSelfPermission da nova devolveria denied em 26/27).
    if permission == Permission::UseBiometric
        && sdk < 28
        && declared
            .iter()
            .any(|d| d == "android.permission.USE_FINGERPRINT")
    {
        return Ok(PermissionState::Granted);
    }
    if !declared.iter().any(|d| d == permission.android_name()) {
        // USE_BIOMETRIC não existe antes da API 28; o manifest
        // declara USE_FINGERPRINT até lá e o estado é Granted
        // por instalação. Sem nenhuma das duas = não declarada.
        if permission == Permission::UseBiometric
            && declared
                .iter()
                .any(|d| d == "android.permission.USE_FINGERPRINT")
        {
            return Ok(PermissionState::Granted);
        }
        return Ok(PermissionState::NotDeclared);
    }
    let name_j = env.new_string(permission.android_name())?;
    let result = env
        .call_method(
            activity,
            jni_str!("checkSelfPermission"),
            jni_sig!("(Ljava/lang/String;)I"),
            &[JValue::Object(&name_j)],
        )?
        .i()?;
    // PERMISSION_GRANTED = 0, PERMISSION_DENIED = -1.
    Ok(if result == 0 {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    })
}

pub fn permission_state_impl(permission: Permission) -> PlatformResult<PermissionState> {
    with_state(|env, activity, _, sdk| {
        let declared = declared_permissions(env, activity)?;
        permission_state_in(env, activity, permission, &declared, sdk)
    })
}

pub fn should_show_rationale_impl(permission: Permission) -> PlatformResult<bool> {
    with_state(|env, activity, _, _| {
        let name_j = env.new_string(permission.android_name())?;
        let rationale = env
            .call_method(
                activity,
                jni_str!("shouldShowRequestPermissionRationale"),
                jni_sig!("(Ljava/lang/String;)Z"),
                &[JValue::Object(&name_j)],
            )?
            .z()?;
        Ok(rationale)
    })
}

static REQUEST_CODE: AtomicU64 = AtomicU64::new(0x5400);

pub fn request_permissions_impl(
    permissions: &[Permission],
) -> PlatformResult<Vec<(Permission, PermissionState)>> {
    with_state(|env, activity, bridge, sdk| {
        let declared = declared_permissions(env, activity)?;
        let mut states = Vec::with_capacity(permissions.len());
        let mut to_request: Vec<Permission> = Vec::new();
        for &permission in permissions {
            let state = permission_state_in(env, activity, permission, &declared, sdk)?;
            states.push((permission, state));
            if permission.is_runtime() && state == PermissionState::Denied {
                to_request.push(permission);
            }
        }
        if !to_request.is_empty() {
            let string_class = env.find_class(jni_str!("java/lang/String"))?;
            let array = env.new_object_array(
                to_request.len() as jni::sys::jsize,
                &string_class,
                JObject::null(),
            )?;
            for (i, permission) in to_request.iter().enumerate() {
                let name_j = env.new_string(permission.android_name())?;
                array.set_element(env, i, &name_j)?;
            }
            let code = (REQUEST_CODE.fetch_add(1, Ordering::Relaxed) & 0xffff) as i32;
            match bridge {
                // Shim posta p/ UI thread: requestPermissions
                // fora dela é frágil entre OEMs.
                Some(bridge) => {
                    env.call_static_method(
                        bridge,
                        jni_str!("requestPermissions"),
                        jni_sig!("(Landroid/app/Activity;[Ljava/lang/String;I)V"),
                        &[
                            JValue::Object(activity),
                            JValue::Object(&array),
                            JValue::Int(code),
                        ],
                    )?;
                }
                // Sem shim (dex ausente): direto na Activity.
                None => {
                    env.call_method(
                        activity,
                        jni_str!("requestPermissions"),
                        jni_sig!("([Ljava/lang/String;I)V"),
                        &[JValue::Object(&array), JValue::Int(code)],
                    )?;
                }
            }
        }
        Ok(states)
    })
}

static LAST_PERMISSION_POLL: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_PERMISSION_STATES: Mutex<Option<HashMap<Permission, PermissionState>>> =
    Mutex::new(None);

/// Detecta mudança de permissão (resultado do diálogo) e
/// enfileira evento. Estrangulado: no máximo 1 check/500 ms,
/// chamado do `drain_events` da fachada.
pub fn poll_permission_changes() {
    {
        let mut last = lock(&LAST_PERMISSION_POLL);
        let now = Instant::now();
        if let Some(prev) = *last {
            if now.duration_since(prev) < Duration::from_millis(500) {
                return;
            }
        }
        *last = Some(now);
    }
    let current = match with_state(|env, activity, _, sdk| {
        let declared = declared_permissions(env, activity)?;
        let mut map = HashMap::new();
        for permission in Permission::ALL {
            map.insert(
                permission,
                permission_state_in(env, activity, permission, &declared, sdk)?,
            );
        }
        Ok(map)
    }) {
        Ok(map) => map,
        Err(_) => return,
    };
    let mut last_states = lock(&LAST_PERMISSION_STATES);
    if let Some(previous) = last_states.as_ref() {
        for permission in Permission::ALL {
            let (before, after) = (previous.get(&permission), current.get(&permission));
            if before != after {
                if let Some(&state) = after {
                    push_event(PlatformEvent::PermissionChanged { permission, state });
                }
            }
        }
    }
    *last_states = Some(current);
}

// ---------------------------------------------------------------------------
// Vibrador / haptics
// ---------------------------------------------------------------------------

/// Vibrador padrão: API 31+ via `VibratorManager`, antes o
/// serviço `vibrator` já é o `Vibrator`.
fn vibrator_with<T>(
    env: &mut Env,
    activity: &JObject,
    sdk: i32,
    f: impl FnOnce(&mut Env, &JObject) -> PlatformResult<T>,
) -> PlatformResult<T> {
    if sdk >= 31 {
        service_with(env, activity, "vibrator_manager", |env, manager| {
            let vibrator = env
                .call_method(
                    manager,
                    jni_str!("getDefaultVibrator"),
                    jni_sig!("()Landroid/os/Vibrator;"),
                    &[],
                )?
                .l()?;
            if vibrator.is_null() {
                return Err(PlatformError::Unsupported("sem vibrador padrão".into()));
            }
            f(env, &vibrator)
        })
    } else {
        service_with(env, activity, "vibrator", f)
    }
}

pub fn has_vibrator_impl() -> PlatformResult<bool> {
    with_state(|env, activity, _, sdk| {
        vibrator_with(env, activity, sdk, |env, vibrator| {
            Ok(env
                .call_method(vibrator, jni_str!("hasVibrator"), jni_sig!("()Z"), &[])?
                .z()?)
        })
    })
}

pub fn has_amplitude_control_impl() -> PlatformResult<bool> {
    with_state(|env, activity, _, sdk| {
        if sdk < 26 {
            return Ok(false);
        }
        vibrator_with(env, activity, sdk, |env, vibrator| {
            Ok(env
                .call_method(
                    vibrator,
                    jni_str!("hasAmplitudeControl"),
                    jni_sig!("()Z"),
                    &[],
                )?
                .z()?)
        })
    })
}

pub fn vibrate_waveform_impl(
    timings_ms: &[u64],
    amplitudes: Option<&[i32]>,
    repeat: i32,
) -> PlatformResult<()> {
    with_state(|env, activity, _, sdk| {
        if sdk < 26 {
            return Err(PlatformError::Unsupported(
                "VibrationEffect exige API 26+".into(),
            ));
        }
        let timings: Vec<i64> = timings_ms.iter().map(|&ms| ms as i64).collect();
        let timings_array = env.new_long_array(timings.len())?;
        timings_array.set_region(env, 0, &timings)?;
        let effect = match amplitudes {
            Some(amps) => {
                let amps_array = env.new_int_array(amps.len())?;
                amps_array.set_region(env, 0, amps)?;
                env.call_static_method(
                    jni_str!("android/os/VibrationEffect"),
                    jni_str!("createWaveform"),
                    jni_sig!("([J[II)Landroid/os/VibrationEffect;"),
                    &[
                        JValue::Object(&timings_array),
                        JValue::Object(&amps_array),
                        JValue::Int(repeat),
                    ],
                )?
                .l()?
            }
            None => env
                .call_static_method(
                    jni_str!("android/os/VibrationEffect"),
                    jni_str!("createWaveform"),
                    jni_sig!("([JI)Landroid/os/VibrationEffect;"),
                    &[JValue::Object(&timings_array), JValue::Int(repeat)],
                )?
                .l()?,
        };
        vibrator_with(env, activity, sdk, |env, vibrator| {
            let has = env
                .call_method(vibrator, jni_str!("hasVibrator"), jni_sig!("()Z"), &[])?
                .z()?;
            if !has {
                return Err(PlatformError::Unsupported("aparelho sem vibrador".into()));
            }
            env.call_method(
                vibrator,
                jni_str!("vibrate"),
                jni_sig!("(Landroid/os/VibrationEffect;)V"),
                &[JValue::Object(&effect)],
            )?;
            Ok(())
        })
    })
}

pub fn cancel_vibration_impl() -> PlatformResult<()> {
    with_state(|env, activity, _, sdk| {
        vibrator_with(env, activity, sdk, |env, vibrator| {
            env.call_method(vibrator, jni_str!("cancel"), jni_sig!("()V"), &[])?;
            Ok(())
        })
    })
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

pub fn clipboard_write_text_impl(label: &str, text: &str) -> PlatformResult<()> {
    with_state(|env, activity, _, _| {
        let label_j = env.new_string(label)?;
        let text_j = env.new_string(text)?;
        let clip = env
            .call_static_method(
                jni_str!("android/content/ClipData"),
                jni_str!("newPlainText"),
                jni_sig!(
                    "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"
                ),
                &[JValue::Object(&label_j), JValue::Object(&text_j)],
            )?
            .l()?;
        service_with(env, activity, "clipboard", |env, manager| {
            env.call_method(
                manager,
                jni_str!("setPrimaryClip"),
                jni_sig!("(Landroid/content/ClipData;)V"),
                &[JValue::Object(&clip)],
            )?;
            Ok(())
        })
    })
}

pub fn clipboard_read_text_impl() -> PlatformResult<Option<String>> {
    with_state(|env, activity, _, _| {
        service_with(env, activity, "clipboard", |env, manager| {
            let clip = env
                .call_method(
                    manager,
                    jni_str!("getPrimaryClip"),
                    jni_sig!("()Landroid/content/ClipData;"),
                    &[],
                )?
                .l()?;
            if clip.is_null() {
                return Ok(None);
            }
            let count = env
                .call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?
                .i()?;
            if count <= 0 {
                return Ok(None);
            }
            let item = env
                .call_method(
                    &clip,
                    jni_str!("getItemAt"),
                    jni_sig!("(I)Landroid/content/ClipData$Item;"),
                    &[JValue::Int(0)],
                )?
                .l()?;
            if item.is_null() {
                return Ok(None);
            }
            // coerceToText resolve texto/URI/intent p/ CharSequence.
            let text = env
                .call_method(
                    &item,
                    jni_str!("coerceToText"),
                    jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                    &[JValue::Object(activity)],
                )?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let text = env
                .call_method(
                    &text,
                    jni_str!("toString"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            jobject_to_string(env, text)
        })
    })
}

pub fn clipboard_has_text_impl() -> PlatformResult<bool> {
    with_state(|env, activity, _, _| {
        service_with(env, activity, "clipboard", |env, manager| {
            let has = env
                .call_method(manager, jni_str!("hasPrimaryClip"), jni_sig!("()Z"), &[])?
                .z()?;
            if !has {
                return Ok(false);
            }
            let description = env
                .call_method(
                    manager,
                    jni_str!("getPrimaryClipDescription"),
                    jni_sig!("()Landroid/content/ClipDescription;"),
                    &[],
                )?
                .l()?;
            if description.is_null() {
                return Ok(false);
            }
            let mime_j = env.new_string("text/plain")?;
            let is_text = env
                .call_method(
                    &description,
                    jni_str!("hasMimeType"),
                    jni_sig!("(Ljava/lang/String;)Z"),
                    &[JValue::Object(&mime_j)],
                )?
                .z()?;
            Ok(is_text)
        })
    })
}

// ---------------------------------------------------------------------------
// Biometria + Keystore (prompt/cipher no shim Java; estado aqui)
// ---------------------------------------------------------------------------

fn token_path() -> Option<PathBuf> {
    lock(&FILES_DIR).as_ref().map(|dir| dir.join(TOKEN_FILE))
}

fn token_saved() -> bool {
    match token_path() {
        Some(path) => path.is_file(),
        None => false,
    }
}

pub fn biometric_status_impl() -> PlatformResult<BiometricStatus> {
    with_state(|env, activity, bridge, sdk| {
        if sdk < 28 {
            return Ok(BiometricStatus {
                availability: BiometricAvailability::UnsupportedApi,
                biometric_type: BiometricType::Unknown,
                token_saved: token_saved(),
            });
        }
        let bridge = bridge_required(bridge)?;
        // BiometricManager.canAuthenticate: 0 sucesso, 11 sem
        // hardware, 12 hardware indisponível, 15 nada cadastrado,
        // 16 security update required (API 30+ p/ os códigos com
        // authenticators; shim usa a variante certa por API).
        let code = env
            .call_static_method(
                bridge,
                jni_str!("canAuthenticate"),
                jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(activity)],
            )?
            .i()?;
        let availability = match code {
            0 => BiometricAvailability::Available,
            11 => BiometricAvailability::NoHardware,
            12 => BiometricAvailability::HardwareUnavailable,
            15 => BiometricAvailability::NoneEnrolled,
            16 => BiometricAvailability::SecurityUpdateRequired,
            other => BiometricAvailability::Unknown(other),
        };
        // Máscara do shim: 1 digital, 2 face, 4 íris.
        let mask = env
            .call_static_method(
                bridge,
                jni_str!("biometricTypeMask"),
                jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(activity)],
            )?
            .i()?;
        let biometric_type = match mask {
            1 => BiometricType::Fingerprint,
            2 => BiometricType::Face,
            4 => BiometricType::Iris,
            0 => BiometricType::Unknown,
            _ => BiometricType::Multiple,
        };
        Ok(BiometricStatus {
            availability,
            biometric_type,
            token_saved: token_saved(),
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Authenticate,
    SaveToken,
}

static PENDING_BIOMETRIC: Mutex<Option<HashMap<u64, PendingKind>>> = Mutex::new(None);
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn register_pending(kind: PendingKind) -> u64 {
    let id = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let mut guard = lock(&PENDING_BIOMETRIC);
    guard.get_or_insert_with(HashMap::new).insert(id, kind);
    id
}

fn take_pending(id: u64) -> Option<PendingKind> {
    lock(&PENDING_BIOMETRIC)
        .as_mut()
        .and_then(|map| map.remove(&id))
}

fn unregister_pending(id: u64) {
    let _ = take_pending(id);
}

/// Modos do shim: 0 cifra `data` (token) e devolve blob B64;
/// 1 decifra blob B64 e devolve o token; 2 auth pura (cifra
/// desafio fixo e descarta — continua amarrada à chave).
fn start_biometric(
    kind: PendingKind,
    mode: i32,
    data: &str,
    prompt: &BiometricPromptText,
) -> PlatformResult<u64> {
    let request_id = register_pending(kind);
    let result = with_state(|env, activity, bridge, sdk| {
        if sdk < 28 {
            return Err(PlatformError::Unsupported(
                "BiometricPrompt do framework exige API 28+".into(),
            ));
        }
        let bridge = bridge_required(bridge)?;
        let title = env.new_string(&prompt.title)?;
        let subtitle = match &prompt.subtitle {
            Some(s) => env.new_string(s)?,
            None => JString::null(),
        };
        let description = match &prompt.description {
            Some(s) => env.new_string(s)?,
            None => JString::null(),
        };
        let negative = env.new_string(&prompt.negative_button)?;
        let alias = env.new_string(KEY_ALIAS)?;
        let data_j = env.new_string(data)?;
        let started = env
            .call_static_method(
                bridge,
                jni_str!("authenticate"),
                jni_sig!(
                    "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;\
                     Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ILjava/lang/String;J)Z"
                ),
                &[
                    JValue::Object(activity),
                    JValue::Object(&title),
                    JValue::Object(&subtitle),
                    JValue::Object(&description),
                    JValue::Object(&negative),
                    JValue::Object(&alias),
                    JValue::Int(mode),
                    JValue::Object(&data_j),
                    JValue::Long(request_id as i64),
                ],
            )?
            .z()?;
        if started {
            Ok(())
        } else {
            Err(PlatformError::Busy(
                "prompt biométrico já aberto ou indisponível".into(),
            ))
        }
    });
    match result {
        Ok(()) => Ok(request_id),
        Err(e) => {
            unregister_pending(request_id);
            Err(e)
        }
    }
}

pub fn biometric_authenticate_impl(prompt: &BiometricPromptText) -> PlatformResult<u64> {
    if token_saved() {
        let path = token_path().ok_or(PlatformError::NotInitialized)?;
        let blob = std::fs::read_to_string(&path)
            .map_err(|e| PlatformError::Io(format!("ler blob do token: {e}")))?;
        start_biometric(PendingKind::Authenticate, 1, blob.trim(), prompt)
    } else {
        start_biometric(
            PendingKind::Authenticate,
            2,
            "telegram-rust-biometric-auth",
            prompt,
        )
    }
}

pub fn biometric_update_token_impl(
    token: &str,
    prompt: &BiometricPromptText,
) -> PlatformResult<u64> {
    start_biometric(PendingKind::SaveToken, 0, token, prompt)
}

pub fn biometric_cancel_impl() -> PlatformResult<()> {
    with_state(|env, _, bridge, _| {
        let bridge = bridge_required(bridge)?;
        env.call_static_method(bridge, jni_str!("cancelAuthenticate"), jni_sig!("()V"), &[])?;
        Ok(())
    })
}

pub fn biometric_delete_token_impl() -> PlatformResult<()> {
    if let Some(path) = token_path() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(PlatformError::Io(format!("apagar blob do token: {e}"))),
        }
    }
    with_state(|env, _, bridge, _| {
        let bridge = bridge_required(bridge)?;
        let alias = env.new_string(KEY_ALIAS)?;
        env.call_static_method(
            bridge,
            jni_str!("deleteKey"),
            jni_sig!("(Ljava/lang/String;)Z"),
            &[JValue::Object(&alias)],
        )?;
        Ok(())
    })?;
    if let Ok(status) = biometric_status_impl() {
        push_event(PlatformEvent::BiometricStatusChanged { status });
    }
    Ok(())
}

/// Callback do shim Java (`PlatformBridge.nativeOnBiometricResult`).
/// Roda na thread principal (executor do prompt). Nunca panica
/// nem deixa exceção Java pendente: só enfileira evento.
///
/// `status`: 0 sucesso (`data` = blob B64 no modo cifra, token
/// no modo decifra), 1 erro final (`error_code`/`error_message`),
/// 2 tentativa falhou (prompt continua aberto).
#[no_mangle]
pub extern "system" fn Java_dev_rian_telegramrust_PlatformBridge_nativeOnBiometricResult(
    mut env: jni::EnvUnowned,
    _class: JClass,
    request_id: i64,
    status: i32,
    data: JString,
    error_code: i32,
    error_message: JString,
) {
    let request_id = request_id.max(0) as u64;
    let data = if data.is_null() {
        None
    } else {
        // EnvUnowned -> Env p/ ler a string; falha vira None e o
        // evento sai como erro abaixo se era sucesso esperado.
        let mut out: Option<String> = None;
        let _ = env.with_env(|env| -> jni::errors::Result<()> {
            out = data.try_to_string(env).ok();
            Ok(())
        });
        out
    };
    let error_message = if error_message.is_null() {
        String::new()
    } else {
        let mut out = String::new();
        let _ = env.with_env(|env| -> jni::errors::Result<()> {
            if let Ok(s) = error_message.try_to_string(env) {
                out = s;
            }
            Ok(())
        });
        out
    };
    handle_biometric_result(request_id, status, data, error_code, error_message);
}

fn handle_biometric_result(
    request_id: u64,
    status: i32,
    data: Option<String>,
    error_code: i32,
    error_message: String,
) {
    if status == 2 {
        push_event(PlatformEvent::BiometricAttemptFailed { request_id });
        return;
    }
    let kind = match take_pending(request_id) {
        Some(kind) => kind,
        None => return, // cancelado/duplicado: sem evento fantasma
    };
    if status != 0 {
        if error_code == ERR_KEY_INVALIDATED {
            // Novo cadastro biométrico invalidou a chave: blob
            // vira lixo, apaga p/ token_saved não mentir.
            if let Some(path) = token_path() {
                let _ = std::fs::remove_file(path);
            }
        }
        let error = Some(BiometricError {
            code: error_code,
            message: error_message,
        });
        match kind {
            PendingKind::Authenticate => push_event(PlatformEvent::BiometricAuthResult {
                request_id,
                token: None,
                error,
            }),
            PendingKind::SaveToken => {
                push_event(PlatformEvent::BiometricTokenSaved { request_id, error })
            }
        }
        return;
    }
    match kind {
        PendingKind::SaveToken => {
            let error = match (data, token_path()) {
                (Some(blob), Some(path)) => match write_token_blob(&path, &blob) {
                    Ok(()) => None,
                    Err(e) => Some(BiometricError {
                        code: -1002,
                        message: e.to_string(),
                    }),
                },
                _ => Some(BiometricError {
                    code: -1002,
                    message: "blob cifrado ou diretório privado indisponível".into(),
                }),
            };
            push_event(PlatformEvent::BiometricTokenSaved { request_id, error });
            if let Ok(status) = biometric_status_impl() {
                push_event(PlatformEvent::BiometricStatusChanged { status });
            }
        }
        PendingKind::Authenticate => {
            // Com token salvo, data é o token decifrado; sem
            // token (auth pura), data é o desafio cifrado em B64
            // e é descartado — token só sai se havia blob.
            let token = if token_saved() { data } else { None };
            push_event(PlatformEvent::BiometricAuthResult {
                request_id,
                token,
                error: None,
            });
        }
    }
}

fn write_token_blob(path: &PathBuf, blob: &str) -> PlatformResult<()> {
    let tmp = path.with_extension("b64.tmp");
    std::fs::write(&tmp, blob)
        .map_err(|e| PlatformError::Io(format!("gravar blob do token: {e}")))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| PlatformError::Io(format!("gravar blob do token: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sensores (NDK ASensorManager, thread própria)
// ---------------------------------------------------------------------------

fn sensor_type_candidates(kind: SensorKind) -> &'static [(i32, bool)] {
    // (tipo ASENSOR, absolute) — orientação prefere rotation
    // vector (com magnetômetro, norte verdadeiro) e cai p/ game
    // rotation vector (relativo) se o aparelho não tiver o 1º.
    match kind {
        SensorKind::Accelerometer => &[(ndk_sys::ASENSOR_TYPE_ACCELEROMETER, false)],
        SensorKind::Gyroscope => &[(ndk_sys::ASENSOR_TYPE_GYROSCOPE, false)],
        SensorKind::DeviceOrientation => &[
            (ndk_sys::ASENSOR_TYPE_ROTATION_VECTOR, true),
            (ndk_sys::ASENSOR_TYPE_GAME_ROTATION_VECTOR, false),
        ],
    }
}

fn default_sensor(
    manager: *mut ndk_sys::ASensorManager,
    kind: SensorKind,
) -> Option<(*const ndk_sys::ASensor, bool)> {
    for &(sensor_type, absolute) in sensor_type_candidates(kind) {
        // SAFETY: manager válido (getInstance não-nulo conferido
        // por quem chama); retorno null = sensor ausente.
        let sensor = unsafe { ndk_sys::ASensorManager_getDefaultSensor(manager, sensor_type) };
        if !sensor.is_null() {
            return Some((sensor, absolute));
        }
    }
    None
}

fn sensor_manager() -> PlatformResult<*mut ndk_sys::ASensorManager> {
    // SAFETY: getInstance é thread-safe e devolve singleton do SO.
    let manager = unsafe { ndk_sys::ASensorManager_getInstance() };
    if manager.is_null() {
        Err(PlatformError::Unsupported(
            "ASensorManager indisponível".into(),
        ))
    } else {
        Ok(manager)
    }
}

fn c_str_to_string(ptr: *const std::os::raw::c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: strings do ASensor são NUL-terminadas e vivem
    // enquanto o sensor existir (singleton do SO).
    unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub fn sensor_info_impl(kind: SensorKind) -> PlatformResult<Option<SensorInfo>> {
    let manager = sensor_manager()?;
    let Some((sensor, _absolute)) = default_sensor(manager, kind) else {
        return Ok(None);
    };
    // SAFETY: sensor não-nulo vindo do manager.
    let (name, vendor, resolution, min_delay_us) = unsafe {
        (
            c_str_to_string(ndk_sys::ASensor_getName(sensor)),
            c_str_to_string(ndk_sys::ASensor_getVendor(sensor)),
            ndk_sys::ASensor_getResolution(sensor),
            ndk_sys::ASensor_getMinDelay(sensor),
        )
    };
    Ok(Some(SensorInfo {
        kind,
        name,
        vendor,
        resolution,
        min_delay_us,
    }))
}

enum SensorCommand {
    Start(SensorKind, u32),
    Stop(SensorKind),
}

struct SensorThread {
    commands: Sender<SensorCommand>,
    /// Looper da thread (p/ acordar o poll ao mandar comando).
    /// Guardado como usize: ponteiro cru não é Send, e o acesso
    /// é só `ALooper_wake`, thread-safe por contrato do NDK.
    looper: std::sync::Arc<Mutex<usize>>,
    running: std::sync::Arc<AtomicBool>,
}

static SENSOR_THREAD: OnceLock<Mutex<Option<SensorThread>>> = OnceLock::new();

fn sensor_thread() -> &'static Mutex<Option<SensorThread>> {
    SENSOR_THREAD.get_or_init(|| Mutex::new(None))
}

fn ensure_sensor_thread() -> PlatformResult<()> {
    let mut guard = lock(sensor_thread());
    if let Some(thread) = guard.as_ref() {
        if thread.running.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
    let (tx, rx) = channel::<SensorCommand>();
    let looper = std::sync::Arc::new(Mutex::new(0usize));
    let running = std::sync::Arc::new(AtomicBool::new(true));
    let thread_looper = looper.clone();
    let thread_running = running.clone();
    std::thread::Builder::new()
        .name("telegram-rust-sensors".into())
        .spawn(move || {
            sensor_loop(rx, thread_looper);
            thread_running.store(false, Ordering::Relaxed);
        })
        .map_err(|e| PlatformError::Io(format!("thread de sensores: {e}")))?;
    *guard = Some(SensorThread {
        commands: tx,
        looper,
        running,
    });
    Ok(())
}

fn send_sensor_command(command: SensorCommand) -> PlatformResult<()> {
    ensure_sensor_thread()?;
    let guard = lock(sensor_thread());
    let thread = guard
        .as_ref()
        .ok_or_else(|| PlatformError::Io("thread de sensores morreu".into()))?;
    thread
        .commands
        .send(command)
        .map_err(|_| PlatformError::Io("thread de sensores morreu".into()))?;
    let looper = *lock(&thread.looper);
    if looper != 0 {
        // SAFETY: looper publicado pela própria thread de
        // sensores e vivo enquanto ela roda; ALooper_wake é
        // thread-safe. Se a thread acabou de morrer, o ponteiro
        // pode estar velho — por isso o looper é zerado na
        // saída da thread antes de soltar o ALooper.
        unsafe { ndk_sys::ALooper_wake(looper as *mut ndk_sys::ALooper) };
    }
    Ok(())
}

pub fn start_sensor_impl(kind: SensorKind, refresh_rate_ms: u32) -> PlatformResult<()> {
    // Confere existência antes p/ erro síncrono honesto (o
    // evento SensorFailed também sai da thread se algo falhar lá).
    match sensor_info_impl(kind)? {
        Some(_) => send_sensor_command(SensorCommand::Start(kind, refresh_rate_ms)),
        None => Err(PlatformError::Unsupported(format!(
            "sensor {kind:?} ausente neste aparelho"
        ))),
    }
}

pub fn stop_sensor_impl(kind: SensorKind) -> PlatformResult<()> {
    // Parar sem nunca ter ligado é sucesso (idempotente), sem
    // subir thread à toa.
    let guard = lock(sensor_thread());
    match guard.as_ref() {
        Some(thread) if thread.running.load(Ordering::Relaxed) => {
            drop(guard);
            send_sensor_command(SensorCommand::Stop(kind))
        }
        _ => Ok(()),
    }
}

struct ActiveSensor {
    sensor: *const ndk_sys::ASensor,
    absolute: bool,
    period_us: i32,
}

fn sensor_loop(commands: Receiver<SensorCommand>, looper_out: std::sync::Arc<Mutex<usize>>) {
    // SAFETY (bloco inteiro): esta thread é dona do looper e da
    // event queue; sensores vêm do manager singleton; toda
    // chamada confere null/retorno antes de usar.
    unsafe {
        let manager = ndk_sys::ASensorManager_getInstance();
        if manager.is_null() {
            return;
        }
        let looper = ndk_sys::ALooper_prepare(ndk_sys::ALOOPER_PREPARE_ALLOW_NON_CALLBACKS as i32);
        if looper.is_null() {
            return;
        }
        *lock(&looper_out) = looper as usize;
        let queue = ndk_sys::ASensorManager_createEventQueue(
            manager,
            looper,
            1,
            None,
            std::ptr::null_mut(),
        );
        if queue.is_null() {
            *lock(&looper_out) = 0;
            return;
        }
        let mut active: HashMap<SensorKind, ActiveSensor> = HashMap::new();
        let mut events: Vec<ndk_sys::ASensorEvent> = Vec::with_capacity(64);
        loop {
            // Comandos pendentes (sem bloquear).
            loop {
                match commands.try_recv() {
                    Ok(SensorCommand::Start(kind, refresh_rate_ms)) => {
                        start_one(manager, queue, &mut active, kind, refresh_rate_ms);
                    }
                    Ok(SensorCommand::Stop(kind)) => {
                        if let Some(entry) = active.remove(&kind) {
                            ndk_sys::ASensorEventQueue_disableSensor(queue, entry.sensor);
                        }
                        // Confirma sempre (idempotente): o host
                        // mapeia p/ o callback de stop do WebApp.
                        push_event(PlatformEvent::SensorStopped { kind });
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        for (_, entry) in active.drain() {
                            ndk_sys::ASensorEventQueue_disableSensor(queue, entry.sensor);
                        }
                        ndk_sys::ASensorManager_destroyEventQueue(manager, queue);
                        *lock(&looper_out) = 0;
                        return;
                    }
                }
            }
            // Sem sensor ativo, espera comando sem girar CPU:
            // poll com timeout longo, acordado pelo ALooper_wake
            // de send_sensor_command.
            let timeout_ms = if active.is_empty() { 5_000 } else { 250 };
            let ident = ndk_sys::ALooper_pollOnce(
                timeout_ms,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if ident == 1 {
                // Eventos de sensor prontos na queue.
                loop {
                    events.clear();
                    events.resize_with(64, || std::mem::zeroed());
                    let count =
                        ndk_sys::ASensorEventQueue_getEvents(queue, events.as_mut_ptr(), 64);
                    if count <= 0 {
                        break;
                    }
                    for event in events.iter().take(count as usize) {
                        dispatch_sensor_event(&active, event);
                    }
                    if count < 64 {
                        break;
                    }
                }
            }
        }
    }
}

/// # Safety
/// `manager`/`queue` válidos e da thread de sensores.
unsafe fn start_one(
    manager: *mut ndk_sys::ASensorManager,
    queue: *mut ndk_sys::ASensorEventQueue,
    active: &mut HashMap<SensorKind, ActiveSensor>,
    kind: SensorKind,
    refresh_rate_ms: u32,
) {
    let Some((sensor, absolute)) = default_sensor(manager, kind) else {
        push_event(PlatformEvent::SensorFailed {
            kind,
            message: "sensor ausente neste aparelho".into(),
        });
        return;
    };
    // Período: refresh_rate do Telegram, respeitando o mínimo
    // do hardware (minDelay 0 = sensor on-change, sem mínimo).
    let min_delay_us = unsafe { ndk_sys::ASensor_getMinDelay(sensor) };
    let period_us = ((refresh_rate_ms as i32).saturating_mul(1000)).max(min_delay_us.max(0));
    if let Some(entry) = active.get_mut(&kind) {
        entry.period_us = period_us;
        // SAFETY: sensor já registrado nesta queue.
        unsafe { ndk_sys::ASensorEventQueue_setEventRate(queue, sensor, period_us) };
        return;
    }
    // SAFETY: queue/sensor válidos nesta thread.
    let registered =
        unsafe { ndk_sys::ASensorEventQueue_registerSensor(queue, sensor, period_us, 0) };
    if registered < 0 {
        push_event(PlatformEvent::SensorFailed {
            kind,
            message: format!("registerSensor falhou ({registered})"),
        });
        return;
    }
    // registerSensor já habilita com a taxa; enableSensor de
    // novo é redundante e algumas versões retornam erro por já
    // estar habilitado — resultado ignorado de propósito.
    // SAFETY: idem.
    let _ = unsafe { ndk_sys::ASensorEventQueue_enableSensor(queue, sensor) };
    active.insert(
        kind,
        ActiveSensor {
            sensor,
            absolute,
            period_us,
        },
    );
    push_event(PlatformEvent::SensorStarted { kind });
}

fn dispatch_sensor_event(
    active: &HashMap<SensorKind, ActiveSensor>,
    event: &ndk_sys::ASensorEvent,
) {
    // SAFETY: data[16] é a visão crua do union; acelerômetro/
    // giroscópio usam [0..3], rotation vector [0..4].
    let data = unsafe { event.__bindgen_anon_1.__bindgen_anon_1.data };
    let sample = match event.type_ {
        t if t == ndk_sys::ASENSOR_TYPE_ACCELEROMETER => SensorSample::Accelerometer {
            x: data[0],
            y: data[1],
            z: data[2],
            timestamp_ns: event.timestamp,
        },
        t if t == ndk_sys::ASENSOR_TYPE_GYROSCOPE => SensorSample::Gyroscope {
            x: data[0],
            y: data[1],
            z: data[2],
            timestamp_ns: event.timestamp,
        },
        t if t == ndk_sys::ASENSOR_TYPE_ROTATION_VECTOR
            || t == ndk_sys::ASENSOR_TYPE_GAME_ROTATION_VECTOR =>
        {
            let absolute = active
                .get(&SensorKind::DeviceOrientation)
                .map(|entry| entry.absolute)
                .unwrap_or(t == ndk_sys::ASENSOR_TYPE_ROTATION_VECTOR);
            let (alpha, beta, gamma) =
                super::rotation_vector_to_orientation([data[0], data[1], data[2], data[3]]);
            SensorSample::DeviceOrientation {
                absolute,
                alpha,
                beta,
                gamma,
                timestamp_ns: event.timestamp,
            }
        }
        _ => return,
    };
    push_event(PlatformEvent::SensorChanged { sample });
}

//! Janela do mini app: desenha o layout do motor
//! (`telegram-miniapp`) na egui e devolve cliques/teclas pra ele.
//!
//! Header com voltar/título/settings/fechar, corpo rolável pintado
//! das caixas de layout (fundo/gradiente, borda, texto, imagem,
//! canvas 2D, WebGL via `PaintCallback` glow + composite no FBO,
//! transform/opacity/animações do motor), inputs reais da egui
//! sobre as caixas, Main/SecondaryButton embaixo e fullscreen via
//! viewport da egui — igual ao oficial. O host também:
//!
//! - clipboard: `pump_clipboard_host(PasteEventHost)` por frame —
//!   escrita real (`ctx.copy_text`) e leitura de
//!   `navigator.clipboard.readText` pelo paste real do usuário
//!   (`egui::Event::Paste` alimenta o `PasteCapture`; dica Ctrl+V
//!   na tela, Esc recusa, foco perdido/timeout falham a Promise).
//!   `readTextFromClipboard` da ponte usa a mesma captura e o
//!   texto sai em [`MiniAppOutcome::clipboard_text`]: o motor
//!   ainda não expõe dispatch p/ `clipboardTextReceived`, então o
//!   `App` avisa com verdade em vez de fingir entrega.
//! - WebAudio: saída real nos dois alvos pelo render do callmedia
//!   (desktop cpal, Android AAudio — mesma API), com ducking de
//!   chamada; sem device, o motor renderiza offline (sem som).
//! - WebGL: `readPixels`/`getBufferSubData`/`getQueryParameter`/
//!   `clientWaitSync` síncronos no mesmo turno JS via
//!   `GlowSyncHost` (o `App` cria um por mini app com o
//!   `Arc<glow::Context>` de `CreationContext::gl` e passa em
//!   `LoadOptions::webgl_sync_host`): no runner/glow o contexto
//!   está corrente durante o `update()` inteiro — a thread do
//!   motor é a de UI — e o replay imediato usa o mesmo
//!   `ReplayEngine`/FBO que o `PaintCallback` compõe
//!   (`SharedGlReplays`, chaveado pelo id JS do canvas). Recusas
//!   do host (sem contexto corrente, `texImage` de nó no lote)
//!   caem no caminho assíncrono: replay no callback, resultados
//!   por `deliver_webgl_results`, fontes `texImage`/`texSubImage`
//!   resolvidas pelo `image_source_details` do frame (`<img>`/
//!   bitmap, canvas 2D composto, canvas WebGL via `surface_rgba`,
//!   vídeo pelo frame corrente decodificado no motor — poster só
//!   antes do load; o elemento `<video>` também pinta o frame).
//! - CloudStorage: fila host ([`CloudStorageHost`]) sobre
//!   `telegram_core::cloud_sync`; o `App` manda cada operação no
//!   `Command::CloudStorage`/`InvokeCustomMethod` do core e
//!   conclui a fila no `Event::*Result`. O motor ainda resolve o
//!   callback da página pelo cache local cifrado (sem
//!   `deliver_storage`), então a leitura da página pode vir do
//!   cache enquanto a sincronização real acontece atrás —
//!   declarado.
//! - Biometria/sensores/haptic: host honesto
//!   ([`DesktopPlatformHost`] sobre [`UnsupportedPlatform`],
//!   passado em `LoadOptions::platform_host`): desktop (e Android
//!   sem JNI nesta build) reporta indisponível/`UNSUPPORTED`,
//!   nunca finge hardware. Comandos do motor
//!   (`take_host_commands`) saem em
//!   [`MiniAppOutcome::host_commands`] p/ o `App` responder pelos
//!   `deliver_*` com o resultado honesto.
//! - IndexedDB cifrado por origem com o material do storage.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use telegram_core::cloud_sync::{CloudOp, CloudOutcome, CloudWriteQueue, GenericInvokeCall};
use telegram_miniapp::bridge::{
    BridgeAction, HapticImpact, HapticNotification, StorageNamespace, StorageOperation,
};
use telegram_miniapp::canvas::CanvasLayer;
use telegram_miniapp::clipboard::{
    ClipboardHost, PasteCapture, PasteEventHost, SharedPasteCapture, READ_TIMEOUT_MS,
};
use telegram_miniapp::css::{Color as CssColor, CssTransform, LinearGradient};
use telegram_miniapp::dom::NodeId;
use telegram_miniapp::indexeddb::{IndexedDb, Origin, SharedIndexedDb};
use telegram_miniapp::platform::{
    haptic_waveform, BiometricManager, PlatformEvent, PlatformHost, SensorKind, SensorSession,
    TokenUpdateStatus, UnsupportedPlatform,
};
use telegram_miniapp::storage::WebAppStorage;
use telegram_miniapp::webgl::{
    GlHostResults, GlowBackend, GlowSyncHost, ReplayEngine, SharedGlReplays, TexSourceKind,
};
use telegram_miniapp::MiniApp;

use crate::icons::Icon;
use crate::theme::{self, Palette};
use crate::widgets;

/// Resultado do replay WebGL de um frame (callback glow -> UI):
/// pixels do `readPixels` assíncrono, logs de shader/programa e
/// resultados query/sync/getBufferSubData do `take_results`.
struct GlHostResult {
    node: NodeId,
    read_pixels: Vec<Vec<u8>>,
    shader_logs: HashMap<u32, String>,
    program_logs: HashMap<u32, String>,
    results: GlHostResults,
}

/// Leitura de clipboard da ponte aguardando paste real do usuário.
struct PendingClipboardRead {
    /// Id sintético no `PasteCapture` (≠ callback da ponte).
    capture_id: u64,
    callback_id: Option<u64>,
    deadline: Instant,
}

/// Operação CloudStorage/invoke aguardando o comando do core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCloudOp {
    pub req_id: u64,
    pub chat_id: String,
    pub callback_id: Option<u64>,
    /// `None` = chamada genérica (`generic` preenchido).
    pub op: Option<CloudOp>,
    pub generic: Option<GenericInvokeCall>,
    /// Clear: primeiro `Keys`, depois `Remove` de tudo que voltar.
    clear_after_keys: bool,
    write_seq: Option<u64>,
    /// Já mandada no comando do core (não reenviar).
    pub sent: bool,
}

/// Fila host do CloudStorage: valida/plana com o `cloud_sync` do
/// core e acompanha cada operação até o `Event::*Result` do
/// comando que o `App` enviou (escrita também entra na fila
/// offline do core, que tem o retry de verdade).
#[derive(Default)]
pub struct CloudStorageHost {
    writes: CloudWriteQueue,
    pending: VecDeque<PendingCloudOp>,
    next_req: u64,
}

impl CloudStorageHost {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Converte a operação da ponte (namespace Cloud) em `CloudOp`
    /// e enfileira. `None` = namespace local (device/secure, que o
    /// motor executa) ou operação sem equivalente cloud.
    pub fn enqueue_storage(
        &mut self,
        chat_id: &str,
        namespace: StorageNamespace,
        operation: &StorageOperation,
        callback_id: Option<u64>,
    ) -> Option<Result<u64, String>> {
        if namespace != StorageNamespace::Cloud {
            return None;
        }
        let (op, clear_after_keys) = match operation {
            StorageOperation::Get { keys } => (CloudOp::Get { keys: keys.clone() }, false),
            StorageOperation::Set { items } => (
                CloudOp::Set {
                    items: items.clone(),
                },
                false,
            ),
            StorageOperation::Remove { keys } => (CloudOp::Remove { keys: keys.clone() }, false),
            StorageOperation::Keys => (CloudOp::Keys, false),
            // Não existe clear no protocolo: getStorageKeys +
            // deleteStorageValues (segunda perna em `complete`).
            StorageOperation::Clear => (CloudOp::Keys, true),
        };
        Some(self.enqueue_op(chat_id, op, clear_after_keys, callback_id))
    }

    fn enqueue_op(
        &mut self,
        chat_id: &str,
        op: CloudOp,
        clear_after_keys: bool,
        callback_id: Option<u64>,
    ) -> Result<u64, String> {
        // Escrita entra na fila offline do core (valida + coalesce
        // + retry); leitura valida pelo plano.
        let write_seq = match &op {
            CloudOp::Set { .. } | CloudOp::Remove { .. } => {
                Some(self.writes.enqueue(op.clone()).map_err(|e| e.to_string())?)
            }
            CloudOp::Get { .. } | CloudOp::Keys => {
                telegram_core::cloud_sync::plan_calls(&op).map_err(|e| e.to_string())?;
                None
            }
        };
        self.next_req += 1;
        let req_id = self.next_req;
        self.pending.push_back(PendingCloudOp {
            req_id,
            chat_id: chat_id.to_string(),
            callback_id,
            op: Some(op),
            generic: None,
            clear_after_keys,
            write_seq,
            sent: false,
        });
        Ok(req_id)
    }

    /// `invokeCustomMethod` genérico validado pelo core.
    pub fn enqueue_generic(
        &mut self,
        chat_id: &str,
        method: &str,
        params_json: &str,
        callback_id: Option<u64>,
    ) -> Result<u64, String> {
        let call = telegram_core::cloud_sync::generic_call(method, params_json)
            .map_err(|e| e.to_string())?;
        self.next_req += 1;
        let req_id = self.next_req;
        self.pending.push_back(PendingCloudOp {
            req_id,
            chat_id: chat_id.to_string(),
            callback_id,
            op: None,
            generic: Some(call),
            clear_after_keys: false,
            write_seq: None,
            sent: false,
        });
        Ok(req_id)
    }

    /// Próximas operações p/ o `App` mandar no comando do core
    /// (quando existir), respeitando o retry das escritas.
    #[cfg(test)]
    pub fn due(&self, now_ms: u64) -> Vec<PendingCloudOp> {
        let due_writes: Vec<u64> = self.writes.due(now_ms).iter().map(|w| w.seq).collect();
        self.pending
            .iter()
            .filter(|p| p.write_seq.is_none_or(|seq| due_writes.contains(&seq)))
            .cloned()
            .collect()
    }

    /// Operações ainda não mandadas no comando do core, em ordem.
    pub fn unsent(&self) -> Vec<PendingCloudOp> {
        self.pending.iter().filter(|p| !p.sent).cloned().collect()
    }

    pub fn mark_sent(&mut self, req_id: u64) {
        if let Some(op) = self.pending.iter_mut().find(|p| p.req_id == req_id) {
            op.sent = true;
        }
    }

    /// Resultado do core p/ um `req_id`: confirma a escrita na fila
    /// e, no clear, enfileira o `Remove` das chaves que voltaram.
    /// Devolve a operação concluída (p/ responder o callback).
    pub fn complete(&mut self, req_id: u64, outcome: &CloudOutcome) -> Option<PendingCloudOp> {
        let index = self.pending.iter().position(|p| p.req_id == req_id)?;
        let done = self.pending.remove(index)?;
        if let Some(seq) = done.write_seq {
            self.writes.ack(seq);
        }
        if done.clear_after_keys {
            if let Some(keys) = &outcome.keys {
                if !keys.is_empty() {
                    let _ = self.enqueue_op(
                        &done.chat_id,
                        CloudOp::Remove { keys: keys.clone() },
                        false,
                        done.callback_id,
                    );
                }
            }
        }
        Some(done)
    }

    /// Falha de rede/servidor: escrita agenda retry com backoff do
    /// core; leitura/genérica sai da fila (callback recebe o erro).
    #[cfg(test)]
    pub fn fail(&mut self, req_id: u64, now_ms: u64) -> Option<PendingCloudOp> {
        let index = self.pending.iter().position(|p| p.req_id == req_id)?;
        let is_write = self.pending[index].write_seq.is_some();
        if is_write {
            if let Some(seq) = self.pending[index].write_seq {
                self.writes.fail(seq, now_ms);
            }
            return None;
        }
        self.pending.remove(index)
    }
}

/// Host de plataforma honesto: sem biometria/sensor/vibrador
/// utilizável neste cliente (desktop sem API padrão; Android sem
/// JNI nesta build). As máquinas do `platform.rs` geram os eventos
/// oficiais de indisponibilidade; nada é fingido.
pub struct DesktopPlatformHost {
    host: UnsupportedPlatform,
    biometry: BiometricManager,
    sensors: [SensorSession; 3],
    pending_events: VecDeque<(PlatformEvent, Option<u64>)>,
}

impl Default for DesktopPlatformHost {
    fn default() -> Self {
        Self {
            host: UnsupportedPlatform,
            biometry: BiometricManager::new(),
            sensors: [
                SensorSession::new(SensorKind::Accelerometer),
                SensorSession::new(SensorKind::Gyroscope),
                SensorSession::new(SensorKind::DeviceOrientation),
            ],
            pending_events: VecDeque::new(),
        }
    }
}

impl DesktopPlatformHost {
    fn push(&mut self, event: PlatformEvent, callback_id: Option<u64>) {
        // Teto: página em loop não acumula evento sem fim.
        if self.pending_events.len() >= 64 {
            self.pending_events.pop_front();
        }
        self.pending_events.push_back((event, callback_id));
    }

    fn sensor_mut(&mut self, kind: &str) -> Option<&mut SensorSession> {
        let index = match kind {
            "accelerometer" => 0,
            "gyroscope" => 1,
            "device_orientation" => 2,
            _ => return None,
        };
        self.sensors.get_mut(index)
    }

    /// Trata uma ação de biometria/sensor da ponte e enfileira o
    /// evento oficial de resposta. `true` = ação era de plataforma.
    pub fn handle_action(&mut self, action: &BridgeAction) -> bool {
        match action {
            BridgeAction::BiometryInit { callback_id } => {
                let info = self.host.biometric_info();
                let event = self.biometry.on_info_received(info);
                self.push(event, *callback_id);
                true
            }
            BridgeAction::BiometryRequestAccess {
                reason,
                callback_id,
            } => {
                // Sem hardware: begin_* falha NotAvailable/NotInited
                // e a resposta honesta é o info indisponível.
                let _ = self.biometry.begin_request_access(reason.as_deref());
                let info = self.host.biometric_info();
                let event = self.biometry.on_info_received(info);
                self.push(event, *callback_id);
                true
            }
            BridgeAction::BiometryAuthenticate {
                reason,
                callback_id,
            } => {
                let _ = self.biometry.begin_authenticate(reason.as_deref());
                let event = self.biometry.on_auth_result(false, None);
                self.push(event, *callback_id);
                true
            }
            BridgeAction::BiometryUpdateToken { token, callback_id } => {
                // Token nunca logado/guardado aqui: sem Keystore do
                // SO, a atualização falha declaradamente.
                let _ = self.biometry.begin_update_token(token);
                let event = self.biometry.on_token_updated(TokenUpdateStatus::Failed);
                self.push(event, *callback_id);
                true
            }
            BridgeAction::BiometryOpenSettings => true,
            BridgeAction::SensorStart {
                kind,
                refresh_rate,
                need_absolute,
                callback_id,
            } => {
                let kind_enum = match kind.as_str() {
                    "accelerometer" => Some(SensorKind::Accelerometer),
                    "gyroscope" => Some(SensorKind::Gyroscope),
                    "device_orientation" => Some(SensorKind::DeviceOrientation),
                    _ => None,
                };
                let available = kind_enum.is_some_and(|k| self.host.has_sensor(k));
                if let Some(session) = self.sensor_mut(kind) {
                    let event = session.start(available, *refresh_rate, *need_absolute);
                    self.push(event, *callback_id);
                }
                true
            }
            BridgeAction::SensorStop { kind, callback_id } => {
                if let Some(session) = self.sensor_mut(kind) {
                    let event = session.stop();
                    self.push(event, *callback_id);
                }
                true
            }
            _ => false,
        }
    }

    /// Haptic da ponte: waveform mapeado, host sem vibrador devolve
    /// `false` (nunca finge que vibrou).
    pub fn haptic_impact(&mut self, impact: HapticImpact) -> bool {
        let style = match impact {
            HapticImpact::Light => "light",
            HapticImpact::Medium => "medium",
            HapticImpact::Heavy => "heavy",
            HapticImpact::Rigid => "rigid",
            HapticImpact::Soft => "soft",
        };
        self.vibrate_plan(haptic_waveform("impact", style))
    }

    pub fn haptic_notification(&mut self, kind: HapticNotification) -> bool {
        let style = match kind {
            HapticNotification::Error => "error",
            HapticNotification::Success => "success",
            HapticNotification::Warning => "warning",
        };
        self.vibrate_plan(haptic_waveform("notification", style))
    }

    pub fn haptic_selection(&mut self) -> bool {
        self.vibrate_plan(haptic_waveform("selection_change", ""))
    }

    fn vibrate_plan(&mut self, plan: Option<telegram_miniapp::platform::WaveformPlan>) -> bool {
        match plan {
            Some(plan) => self.host.vibrate(&plan),
            None => false,
        }
    }

    /// Eventos aguardando o dispatch do motor
    /// (`BridgeEvent::Platform { name, payload, callback_id }`).
    #[cfg(test)]
    pub fn take_pending_events(&mut self) -> Vec<(PlatformEvent, Option<u64>)> {
        self.pending_events.drain(..).collect()
    }
}

/// O mesmo host honesto entra no motor via
/// `LoadOptions::platform_host` (biometria/sensores/vibração).
impl PlatformHost for DesktopPlatformHost {
    fn biometric_info(&mut self) -> telegram_miniapp::platform::BiometricInfo {
        self.host.biometric_info()
    }
    fn has_sensor(&mut self, kind: SensorKind) -> bool {
        self.host.has_sensor(kind)
    }
    fn vibrate(&mut self, plan: &telegram_miniapp::platform::WaveformPlan) -> bool {
        self.host.vibrate(plan)
    }
    fn has_vibrator(&self) -> bool {
        self.host.has_vibrator()
    }
}

/// Mini app aberto na UI.
pub struct MiniAppWindow {
    pub app: MiniApp,
    pub chat_id: String,
    pub bot_name: String,
    textures: HashMap<NodeId, egui::TextureHandle>,
    /// Texturas raster do canvas: (nó, camada) -> (versão da cena, textura).
    canvas_textures: HashMap<(NodeId, usize), (u64, egui::TextureHandle)>,
    /// Frame corrente de `<video>`: nó -> (versão do frame, textura).
    video_textures: HashMap<NodeId, (u64, egui::TextureHandle)>,
    /// Dimensões decodificadas de `<img>`/poster (UV do crop).
    image_dims: HashMap<NodeId, (u32, u32)>,
    /// Replay WebGL por canvas (id JS): o mesmo mapa do host
    /// síncrono do motor e do composite no PaintCallback.
    gl_replays: SharedGlReplays,
    gl_results: Arc<Mutex<Vec<GlHostResult>>>,
    /// Resultados query/sync/buffer aguardando o dispatch do motor
    /// (`deliver_webgl_results` ainda não existe no engine).
    /// Saída do WebAudio pelo render do callmedia (desktop cpal /
    /// Android AAudio, mesma API). `None` = sem device, motor
    /// renderiza offline no tick (relógio avança, sem som).
    audio_output: Option<telegram_callmedia::audio_cpal::RenderPlayback>,
    /// Paste real do usuário alimenta as leituras de clipboard.
    paste_capture: SharedPasteCapture,
    pending_clipboard_read: Option<PendingClipboardRead>,
    next_capture_id: u64,
    /// Fila CloudStorage/invoke aguardando comando do core.
    pub cloud: CloudStorageHost,
    /// Biometria/sensores/haptic honestos (sem hardware aqui).
    pub platform: DesktopPlatformHost,
    call_active: bool,
    inputs: HashMap<NodeId, String>,
    started: Instant,
}

impl MiniAppWindow {
    pub fn new(
        mut app: MiniApp,
        chat_id: String,
        bot_name: String,
        gl_host: Option<GlowSyncHost>,
    ) -> Self {
        // CloudStorage local cifrado por bot+chat. Limite: anexar aqui é
        // depois dos scripts da carga; o caminho completo é o host passar
        // LoadOptions.storage em MiniApp::load_with_options (ver contrato).
        if !app.storage_is_persistent() {
            if let Some(storage) = open_local_storage(&chat_id, &bot_name) {
                app.attach_storage(storage);
            }
        }
        // WebAudio real nos dois alvos: o render do callmedia
        // (desktop cpal, Android AAudio direto sem JNI) puxa o
        // grafo do motor na callback do device. O grafo nasceu na
        // taxa sondada (`probe_audio_sample_rate`); lock ocupado na
        // callback = silêncio no bloco, nunca bloqueio. Sem device,
        // o motor renderiza offline no tick — nunca finge saída.
        let graph = app.audio_graph();
        let sample_rate = graph
            .lock()
            .map(|graph| graph.sample_rate())
            .unwrap_or(48_000);
        let audio_output = match telegram_callmedia::audio_cpal::start_shared_render_playback(
            sample_rate,
            graph,
            |graph, out| graph.render(out),
        ) {
            Ok(output) => {
                app.set_audio_host_rendering(true);
                Some(output)
            }
            Err(_) => None,
        };
        Self {
            app,
            chat_id,
            bot_name,
            textures: HashMap::new(),
            canvas_textures: HashMap::new(),
            video_textures: HashMap::new(),
            image_dims: HashMap::new(),
            gl_replays: gl_host
                .as_ref()
                .map(GlowSyncHost::replays)
                .unwrap_or_default(),
            gl_results: Arc::new(Mutex::new(Vec::new())),
            audio_output,
            paste_capture: PasteCapture::new_shared(),
            pending_clipboard_read: None,
            next_capture_id: 0,
            cloud: CloudStorageHost::new(),
            platform: DesktopPlatformHost::default(),
            call_active: false,
            inputs: HashMap::new(),
            started: Instant::now(),
        }
    }

    /// `readTextFromClipboard` da ponte: registra a espera pelo
    /// paste real (dica Ctrl+V aparece no próximo frame). Pedido
    /// novo substitui o anterior (o anterior resolve `None` no
    /// outcome seguinte via cancelamento).
    pub fn request_clipboard_read(&mut self, callback_id: Option<u64>) {
        self.cancel_clipboard_read();
        self.next_capture_id += 1;
        let capture_id = self.next_capture_id;
        let mut host = PasteEventHost::new(Arc::clone(&self.paste_capture), |_| {});
        let _ = host.begin_read(capture_id);
        self.pending_clipboard_read = Some(PendingClipboardRead {
            capture_id,
            callback_id,
            deadline: Instant::now() + Duration::from_millis(READ_TIMEOUT_MS),
        });
    }

    fn cancel_clipboard_read(&mut self) {
        if let Some(pending) = self.pending_clipboard_read.take() {
            let mut host = PasteEventHost::new(Arc::clone(&self.paste_capture), |_| {});
            host.cancel_read(pending.capture_id);
        }
    }

    pub fn clipboard_read_waiting(&self) -> bool {
        self.pending_clipboard_read.is_some() || self.app.clipboard_read_pending() > 0
    }
}

impl Drop for MiniAppWindow {
    fn drop(&mut self) {
        // Fecha WS/SSE/Workers/áudio/clipboard junto com a janela.
        self.cancel_clipboard_read();
        self.app.close();
    }
}

/// Taxa do device de saída p/ o grafo WebAudio nascer certo
/// (callmedia sonda o device; Android/AAudio sem sonda = 48 kHz,
/// que é a taxa pedida ao stream — o sistema resampla).
pub(crate) fn probe_audio_sample_rate() -> u32 {
    telegram_callmedia::audio_cpal::default_output_sample_rate().unwrap_or(48_000)
}

/// Diretório + nome seguro + material de chave local (0600) do
/// mini app. A cifra protege o arquivo isolado; não é keychain do
/// SO nem sync Telegram. O mesmo material alimenta o
/// `WebAppStorage` e o IndexedDB (arquivos separados, domínios de
/// derivação separados).
fn local_key_material(
    chat_id: &str,
    bot_name: &str,
) -> Option<(std::path::PathBuf, String, Vec<u8>)> {
    let home = std::env::var_os("HOME")?;
    let dir = std::path::PathBuf::from(home).join(".local/share/telegram-rust/miniapp-storage");
    std::fs::create_dir_all(&dir).ok()?;
    let safe: String = format!("{bot_name}-{chat_id}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let key_path = dir.join(format!("{safe}.key"));
    let key = match std::fs::read(&key_path) {
        Ok(key) if key.len() >= 16 => key,
        _ => {
            let mut key = vec![0u8; 32];
            use std::io::Read;
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut key))
                .ok()?;
            std::fs::write(&key_path, &key).ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
            }
            key
        }
    };
    Some((dir, safe, key))
}

/// Arquivo cifrado do storage (Cloud/Device/Secure/local).
pub(crate) fn open_local_storage(chat_id: &str, bot_name: &str) -> Option<WebAppStorage> {
    let (dir, safe, key) = local_key_material(chat_id, bot_name)?;
    WebAppStorage::open_encrypted(dir.join(format!("{safe}.enc")), &key).ok()
}

/// IndexedDB cifrado por origem (um arquivo por origem dentro do
/// diretório do bot+chat, nome = hash da origem, AAD = origem),
/// com o mesmo material do `WebAppStorage`.
pub(crate) fn open_local_indexed_db(
    chat_id: &str,
    bot_name: &str,
    origin: &str,
) -> Option<SharedIndexedDb> {
    let (dir, safe, key) = local_key_material(chat_id, bot_name)?;
    let origin = Origin::parse(origin).ok()?;
    let idb_dir = dir.join(format!("{safe}-indexeddb"));
    IndexedDb::open_encrypted(idb_dir, origin, &key)
        .ok()
        .map(IndexedDb::into_shared)
}

/// O que a UI principal precisa fazer depois do frame do mini app.
#[derive(Default)]
pub struct MiniAppOutcome {
    pub actions: Vec<BridgeAction>,
    /// Comandos do motor p/ o host (invoke custom, biometria,
    /// sensores, restore seguro): o `App` executa/responde.
    pub host_commands: Vec<telegram_miniapp::engine::MiniAppHostCommand>,
    pub close: bool,
    /// Texto colado pelo usuário p/ `readTextFromClipboard`
    /// (`None` = recusado/expirou/sem foco). O motor ainda não tem
    /// dispatch p/ `clipboardTextReceived`; o `App` guarda o
    /// resultado e avisa com verdade em vez de fingir entrega.
    pub clipboard_text: Option<(Option<u64>, Option<String>)>,
}

fn css_color(c: CssColor) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

fn parse_hex(s: &str) -> Option<Color32> {
    telegram_miniapp::css::Color::parse(s).map(css_color)
}

#[allow(clippy::too_many_arguments)]
fn webapp_button(
    ui: &mut egui::Ui,
    text: &str,
    color: Option<&str>,
    text_color: Option<&str>,
    is_active: bool,
    is_progress_visible: bool,
    width: f32,
    p: Palette,
) -> bool {
    // MainButton oficial: barra full-bleed h48, raio 0, texto
    // semibold 14; progresso = loader radial, inativo esmaece
    // (nunca o cinza stock do egui nem emoji de ampulheta).
    let fill = color.and_then(parse_hex).unwrap_or(p.accent);
    let fg = text_color.and_then(parse_hex).unwrap_or(Color32::WHITE);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width, 48.0),
        if is_active {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let mut bg = fill;
    if response.hovered() && is_active {
        bg = widgets::mix(bg, Color32::WHITE, 0.08);
    }
    if !is_active {
        bg = Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 140);
    }
    ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
    let text_w = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::semibold(14.0), fg)
        .size()
        .x;
    let extra = if is_progress_visible { 26.0 } else { 0.0 };
    if is_progress_visible {
        let time = ui.input(|i| i.time);
        widgets::paint_radial_loader(
            ui.painter(),
            egui::pos2(rect.center().x - text_w / 2.0 - 14.0, rect.center().y),
            8.0,
            time,
            fg,
        );
        ui.ctx().request_repaint();
    }
    ui.painter().text(
        rect.center() + Vec2::new(extra / 2.0, 0.0),
        egui::Align2::CENTER_CENTER,
        text,
        theme::semibold(14.0),
        fg,
    );
    if response.hovered() && is_active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    is_active && response.clicked()
}

/// Botão de ícone do header do mini app (voltar/engrenagem/X):
/// célula 40×54, glifo 22, hover circular.
fn header_icon_button(ui: &mut egui::Ui, icon: Icon, p: Palette, hint: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(40.0, 54.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .circle_filled(rect.center(), 19.0, p.menu_hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    icon.draw(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(22.0)),
        if response.hovered() {
            p.icon_fg_over
        } else {
            p.icon_fg
        },
    );
    response.on_hover_text(hint).clicked()
}

/// Desenha o mini app como painel central (substitui a conversa).
/// `call_active` liga o ducking do WebAudio durante chamada.
pub fn show(
    ctx: &egui::Context,
    win: &mut MiniAppWindow,
    p: Palette,
    call_active: bool,
) -> MiniAppOutcome {
    let mut outcome = MiniAppOutcome::default();
    if call_active != win.call_active {
        win.call_active = call_active;
        win.app.set_call_active(call_active);
    }
    // Device de saída caiu (fone removido): volta p/ render offline
    // do motor em vez de fingir que o grafo toca no vazio.
    if win
        .audio_output
        .as_ref()
        .is_some_and(|output| output.is_disconnected())
    {
        win.audio_output = None;
        win.app.set_audio_host_rendering(false);
    }
    // Clipboard leitura: paste real do usuário nesta janela focada
    // alimenta a captura; Esc recusa; foco perdido falha a espera
    // (nunca captura paste futuro fora de contexto).
    let (pastes, escape, focused) = ctx.input(|i| {
        let pastes: Vec<String> = i
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::Paste(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        let escape = i.key_pressed(egui::Key::Escape);
        (pastes, escape, i.viewport().focused)
    });
    if focused == Some(false) {
        if let Ok(mut capture) = win.paste_capture.lock() {
            capture.on_focus_lost();
        }
    }
    for text in &pastes {
        if let Ok(mut capture) = win.paste_capture.lock() {
            // Sem leitura esperando, o texto é descartado na hora.
            let _ = capture.on_paste_event(text);
        }
    }
    if escape && win.clipboard_read_waiting() {
        // Esc recusa todas as leituras esperando paste (ponte e
        // navigator.clipboard): a captura falha os waiters e o
        // pump abaixo rejeita as Promises.
        if let Ok(mut capture) = win.paste_capture.lock() {
            capture.on_focus_lost();
        }
        if let Some(pending) = win.pending_clipboard_read.take() {
            outcome.clipboard_text = Some((pending.callback_id, None));
        }
    }
    if let Some(pending) = &win.pending_clipboard_read {
        let mut host = PasteEventHost::new(Arc::clone(&win.paste_capture), |_| {});
        match host.poll_read(pending.capture_id) {
            Some(Ok(text)) => {
                let callback_id = pending.callback_id;
                win.pending_clipboard_read = None;
                outcome.clipboard_text = Some((callback_id, Some(text)));
            }
            Some(Err(_)) => {
                let callback_id = pending.callback_id;
                win.pending_clipboard_read = None;
                outcome.clipboard_text = Some((callback_id, None));
            }
            None if Instant::now() >= pending.deadline => {
                let callback_id = pending.callback_id;
                win.cancel_clipboard_read();
                outcome.clipboard_text = Some((callback_id, None));
            }
            None => {}
        }
    }
    // Clipboard real dos dois lados: PasteEventHost copia no frame
    // (ctx.copy_text) e entrega o paste capturado às leituras
    // pendentes; as Promises só resolvem aqui, no pump do host.
    {
        let ctx = ctx.clone();
        let mut host = PasteEventHost::new(Arc::clone(&win.paste_capture), move |text: String| {
            ctx.copy_text(text)
        });
        let now_ms = win.started.elapsed().as_millis() as u64;
        outcome
            .actions
            .extend(win.app.pump_clipboard_host(&mut host, now_ms));
    }
    outcome.host_commands = win.app.take_host_commands();
    // tick já chama sync() por dentro; sync extra aqui era
    // duplicado (o do fim do show captura cliques do paint).
    outcome
        .actions
        .extend(win.app.tick(win.started.elapsed().as_millis() as u64));
    // Resultados do replay WebGL do frame anterior de volta p/ a
    // página: snapshot readPixels, logs e o lote completo
    // query/sync/buffer/readPixels-por-request.
    let gl_results = win
        .gl_results
        .lock()
        .map(|mut results| std::mem::take(&mut *results))
        .unwrap_or_default();
    for result in gl_results {
        for pixels in &result.read_pixels {
            win.app.deliver_webgl_read_pixels(result.node, pixels);
        }
        if !result.shader_logs.is_empty() || !result.program_logs.is_empty() {
            win.app
                .deliver_webgl_logs(result.node, &result.shader_logs, &result.program_logs);
        }
        win.app.deliver_webgl_results(result.node, result.results);
    }
    if win.app.closed {
        outcome.close = true;
    }
    // Fullscreen: pedido da página -> viewport da egui; estado real
    // da janela -> evento fullscreenChanged de volta pra página.
    if let Some(want) = win.app.take_fullscreen_request() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(want));
    }
    if let Some(actual) = ctx.input(|i| i.viewport().fullscreen) {
        if actual != win.app.is_fullscreen() {
            outcome.actions.extend(win.app.set_fullscreen(actual));
        }
    }
    // Animações CSS/rAF/fetch pendente: repinta todo frame com o
    // mini app aberto (relógio do motor é o tick acima).
    ctx.request_repaint();

    let header_bg = win
        .app
        .header_color
        .as_deref()
        .and_then(parse_hex)
        .unwrap_or(p.panel);
    let body_bg = win
        .app
        .background_color
        .as_deref()
        .and_then(parse_hex)
        .unwrap_or(p.bg);

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(body_bg))
        .show(ctx, |ui| {
            // --- header (54, título 14 semibold + bot 12) ---
            let header_rect = ui.available_rect_before_wrap();
            let header_rect =
                Rect::from_min_size(header_rect.min, Vec2::new(header_rect.width(), 54.0));
            ui.painter().rect_filled(header_rect, 0.0, header_bg);
            ui.painter().hline(
                header_rect.x_range(),
                header_rect.bottom() - 0.5,
                Stroke::new(1.0_f32, p.separator),
            );
            ui.scope_builder(
                egui::UiBuilder::new().max_rect(header_rect.shrink2(Vec2::new(6.0, 0.0))),
                |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        if win.app.back_button.is_visible
                            && header_icon_button(ui, Icon::ChevronLeft, p, "Voltar")
                        {
                            outcome.actions.extend(win.app.press_back_button());
                        }
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(0.0, 1.0);
                            ui.add_space(9.0);
                            ui.label(
                                RichText::new(win.app.title().to_string())
                                    .font(theme::semibold(14.0))
                                    .color(p.text),
                            );
                            ui.label(
                                RichText::new(format!("mini app · {}", win.bot_name))
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            if header_icon_button(ui, Icon::Close, p, "Fechar") {
                                outcome.close = true;
                            }
                            if win.app.settings_button().is_visible
                                && header_icon_button(ui, Icon::Settings, p, "Configurações")
                            {
                                outcome.actions.extend(win.app.press_settings_button());
                            }
                        });
                    });
                },
            );
            ui.add_space(54.0);

            // Dica de clipboard: leitura só conclui com paste real.
            if win.clipboard_read_waiting() {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(
                            "O mini app pediu o clipboard: pressione Ctrl+V para colar, Esc para recusar",
                        )
                        .size(12.0)
                        .color(p.muted),
                    );
                });
                ui.add_space(4.0);
            }

            // --- corpo ---
            let main_visible = win.app.main_button.is_visible;
            let secondary_visible = win.app.secondary_button().is_visible;
            let secondary_position = win.app.secondary_button().position.clone();
            let bottom_buttons = main_visible || secondary_visible;
            let stacked = secondary_visible
                && main_visible
                && matches!(secondary_position.as_str(), "top" | "bottom");
            let buttons_height = if stacked {
                96.0
            } else if bottom_buttons {
                48.0
            } else {
                0.0
            };
            let body_height = ui.available_height() - buttons_height;
            let width = if win.app.is_fullscreen() {
                ui.available_width()
            } else {
                ui.available_width().min(560.0)
            };
            win.app.set_viewport(width, body_height.max(50.0));
            let origin_x =
                ui.available_rect_before_wrap().min.x + (ui.available_width() - width) / 2.0;

            egui::ScrollArea::vertical()
                .max_height(body_height.max(50.0))
                .show(ui, |ui| {
                    let content_height = win.app.layout().content_height.max(body_height);
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), content_height),
                        Sense::hover(),
                    );
                    let offset = Vec2::new(origin_x - rect.min.x, 0.0);
                    paint_and_interact(ui, win, rect.min + offset, width, &mut outcome);
                });

            // --- MainButton / SecondaryButton ---
            if bottom_buttons {
                let total_width = ui.available_width();
                let mb_state = win.app.main_button.clone();
                let sb_state = win.app.secondary_button().clone();
                let draw_main = |ui: &mut egui::Ui, width: f32| -> bool {
                    webapp_button(
                        ui,
                        &mb_state.text,
                        mb_state.color.as_deref(),
                        mb_state.text_color.as_deref(),
                        mb_state.is_active,
                        mb_state.is_progress_visible,
                        width,
                        p,
                    )
                };
                let draw_secondary = |ui: &mut egui::Ui, width: f32| -> bool {
                    webapp_button(
                        ui,
                        &sb_state.text,
                        sb_state.color.as_deref(),
                        sb_state.text_color.as_deref(),
                        sb_state.is_active,
                        sb_state.is_progress_visible,
                        width,
                        p,
                    )
                };
                if stacked {
                    // top: secondary acima; bottom: secondary abaixo.
                    let order: [bool; 2] = if secondary_position == "top" {
                        [false, true]
                    } else {
                        [true, false]
                    };
                    for is_main in order {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let clicked = if is_main {
                                draw_main(ui, total_width)
                            } else {
                                draw_secondary(ui, total_width)
                            };
                            if clicked {
                                outcome.actions.extend(if is_main {
                                    win.app.press_main_button()
                                } else {
                                    win.app.press_secondary_button()
                                });
                            }
                        });
                    }
                } else if main_visible && secondary_visible {
                    // left/right: lado a lado, secondary no lado pedido.
                    let half = total_width / 2.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let first_main = secondary_position == "right";
                        let clicked_first = if first_main {
                            draw_main(ui, half)
                        } else {
                            draw_secondary(ui, half)
                        };
                        let clicked_second = if first_main {
                            draw_secondary(ui, half)
                        } else {
                            draw_main(ui, half)
                        };
                        if clicked_first {
                            outcome.actions.extend(if first_main {
                                win.app.press_main_button()
                            } else {
                                win.app.press_secondary_button()
                            });
                        }
                        if clicked_second {
                            outcome.actions.extend(if first_main {
                                win.app.press_secondary_button()
                            } else {
                                win.app.press_main_button()
                            });
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let clicked = if main_visible {
                            draw_main(ui, total_width)
                        } else {
                            draw_secondary(ui, total_width)
                        };
                        if clicked {
                            outcome.actions.extend(if main_visible {
                                win.app.press_main_button()
                            } else {
                                win.app.press_secondary_button()
                            });
                        }
                    });
                }
            }
        });

    outcome.actions.extend(win.app.sync());
    if win.app.closed {
        outcome.close = true;
    }
    outcome
}

fn with_alpha(color: Color32, opacity: f32) -> Color32 {
    let a = (f32::from(color.a()) * opacity.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Transforma um ponto da caixa pelo `transform` CSS do elemento.
fn transform_point(
    pos: Pos2,
    rect: Rect,
    transform: &CssTransform,
    origin_frac: (f32, f32),
) -> Pos2 {
    if transform.is_identity() {
        return pos;
    }
    let cx = rect.min.x + rect.width() * origin_frac.0;
    let cy = rect.min.y + rect.height() * origin_frac.1;
    let (x, y) = transform.apply(pos.x, pos.y, cx, cy, rect.width(), rect.height());
    Pos2::new(x, y)
}

fn rect_corners(rect: Rect, transform: &CssTransform, origin_frac: (f32, f32)) -> [Pos2; 4] {
    [
        transform_point(rect.left_top(), rect, transform, origin_frac),
        transform_point(rect.right_top(), rect, transform, origin_frac),
        transform_point(rect.right_bottom(), rect, transform, origin_frac),
        transform_point(rect.left_bottom(), rect, transform, origin_frac),
    ]
}

/// Quad texturizado (imagem/canvas, inclusive rotacionado via mesh).
fn textured_quad(
    painter: &egui::Painter,
    texture: egui::TextureId,
    corners: [Pos2; 4],
    tint: Color32,
) {
    textured_quad_uv(painter, texture, corners, tint, None, (0, 0));
}

/// Quad texturizado com retângulo-fonte opcional (crop do
/// drawImage de 9 args) em pixels da fonte de `source_dims`.
fn textured_quad_uv(
    painter: &egui::Painter,
    texture: egui::TextureId,
    corners: [Pos2; 4],
    tint: Color32,
    src: Option<[f32; 4]>,
    source_dims: (u32, u32),
) {
    let mut mesh = egui::Mesh::with_texture(texture);
    let (u0, v0, u1, v1) = match (src, source_dims) {
        (Some([sx, sy, sw, sh]), (w, h)) if w > 0 && h > 0 => (
            (sx / w as f32).clamp(0.0, 1.0),
            (sy / h as f32).clamp(0.0, 1.0),
            ((sx + sw) / w as f32).clamp(0.0, 1.0),
            ((sy + sh) / h as f32).clamp(0.0, 1.0),
        ),
        _ => (0.0, 0.0, 1.0, 1.0),
    };
    let uvs = [
        Pos2::new(u0, v0),
        Pos2::new(u1, v0),
        Pos2::new(u1, v1),
        Pos2::new(u0, v1),
    ];
    for (pos, uv) in corners.iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *pos,
            uv,
            color: tint,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn gradient_color_at(gradient: &LinearGradient, t: f32) -> Color32 {
    let stops = &gradient.stops;
    if stops.is_empty() {
        return Color32::TRANSPARENT;
    }
    let t = t.clamp(0.0, 1.0);
    for pair in stops.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let f = if (t1 - t0).abs() < f32::EPSILON {
                1.0
            } else {
                (t - t0) / (t1 - t0)
            };
            return css_color(telegram_miniapp::css::lerp_color(c0, c1, f));
        }
    }
    css_color(stops[stops.len() - 1].1)
}

fn paint_gradient(
    painter: &egui::Painter,
    rect: Rect,
    gradient: &LinearGradient,
    transform: &CssTransform,
    origin_frac: (f32, f32),
    opacity: f32,
) {
    // Faixas ao longo do eixo do gradiente (ângulo CSS: 0 = p/ cima).
    let angle = gradient.angle_deg.to_radians();
    let dir = Vec2::new(angle.sin(), -angle.cos());
    let center = rect.center();
    let extent = (rect.width() * dir.x.abs() + rect.height() * dir.y.abs()) / 2.0;
    if extent <= 0.0 {
        return;
    }
    let strips = 24;
    for i in 0..strips {
        let t0 = i as f32 / strips as f32;
        let t1 = (i + 1) as f32 / strips as f32;
        let color = with_alpha(gradient_color_at(gradient, (t0 + t1) / 2.0), opacity);
        if color.a() == 0 {
            continue;
        }
        // Quad da faixa: projeta os cantos do retângulo no eixo e
        // recorta pela faixa via interpolação dos cantos ordenados.
        let corners = [
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
        let mut quad: Vec<Pos2> = Vec::new();
        for corner in corners {
            let proj = ((corner - center).dot(dir) / extent + 1.0) / 2.0;
            if proj >= t0 && proj <= t1 {
                quad.push(corner);
            }
        }
        for a in 0..4 {
            let (p1, p2) = (corners[a], corners[(a + 1) % 4]);
            let proj1 = ((p1 - center).dot(dir) / extent + 1.0) / 2.0;
            let proj2 = ((p2 - center).dot(dir) / extent + 1.0) / 2.0;
            for boundary in [t0, t1] {
                if (proj1 - boundary) * (proj2 - boundary) < 0.0 {
                    let f = (boundary - proj1) / (proj2 - proj1);
                    quad.push(p1 + (p2 - p1) * f);
                }
            }
        }
        if quad.len() >= 3 {
            // Ordena pelo ângulo em volta do centroide (polígono convexo).
            let centroid =
                quad.iter().fold(Vec2::ZERO, |acc, p| acc + p.to_vec2()) / quad.len() as f32;
            quad.sort_by(|a, b| {
                let angle_a = (a.y - centroid.y).atan2(a.x - centroid.x);
                let angle_b = (b.y - centroid.y).atan2(b.x - centroid.x);
                angle_a
                    .partial_cmp(&angle_b)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let transformed: Vec<Pos2> = quad
                .iter()
                .map(|pos| transform_point(*pos, rect, transform, origin_frac))
                .collect();
            painter.add(egui::Shape::convex_polygon(
                transformed,
                color,
                Stroke::NONE,
            ));
        }
    }
}

/// Textura egui do frame corrente de um `<video>` (recria só
/// quando a versão do frame muda). Devolve (id, dimensões).
fn video_frame_texture(
    win: &mut MiniAppWindow,
    ctx: &egui::Context,
    node: NodeId,
) -> Option<(egui::TextureId, (u32, u32))> {
    let frame = win.app.video_frame(node)?;
    let (width, height) = (frame.width, frame.height);
    let version = win.app.video_frame_version(node);
    let stale = win
        .video_textures
        .get(&node)
        .is_none_or(|(cached, _)| *cached != version);
    if stale {
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &frame.rgba,
        );
        let handle = ctx.load_texture(
            format!("miniapp-video-{node}"),
            color_image,
            egui::TextureOptions::LINEAR,
        );
        win.video_textures.insert(node, (version, handle));
    }
    win.video_textures
        .get(&node)
        .map(|(_, handle)| (handle.id(), (width, height)))
}

/// Textura egui de `<img>`/poster (bytes do motor, cacheada).
fn image_texture(
    win: &mut MiniAppWindow,
    ctx: &egui::Context,
    node: NodeId,
) -> Option<(egui::TextureId, (u32, u32))> {
    if !win.textures.contains_key(&node) {
        let bytes = win.app.image_of(node)?;
        let img = image::load_from_memory(bytes).ok()?;
        let rgba = img.to_rgba8();
        let dims = (rgba.width(), rgba.height());
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [dims.0 as usize, dims.1 as usize],
            rgba.as_raw(),
        );
        let handle = ctx.load_texture(
            format!("miniapp-img-{node}"),
            color_image,
            egui::TextureOptions::LINEAR,
        );
        win.textures.insert(node, handle);
        win.image_dims.insert(node, dims);
    }
    let dims = win.image_dims.get(&node).copied().unwrap_or((0, 0));
    win.textures.get(&node).map(|handle| (handle.id(), dims))
}

fn paint_and_interact(
    ui: &mut egui::Ui,
    win: &mut MiniAppWindow,
    origin: Pos2,
    _width: f32,
    outcome: &mut MiniAppOutcome,
) {
    struct DrawBox {
        node: NodeId,
        rect: Rect,
        bg: Option<Color32>,
        gradient: Option<LinearGradient>,
        radius: f32,
        border_width: f32,
        border_color: Color32,
        tag: String,
        href: String,
        transform: CssTransform,
        origin_frac: (f32, f32),
        opacity: f32,
        visible: bool,
    }
    struct DrawText {
        pos: Pos2,
        text: String,
        size: f32,
        color: Color32,
        bold: bool,
        underline: bool,
    }
    let mut boxes = Vec::new();
    let mut texts = Vec::new();
    type PaintedBox = (NodeId, Rect, CssTransform, (f32, f32), f32);
    let mut images: Vec<PaintedBox> = Vec::new();
    let mut videos: Vec<PaintedBox> = Vec::new();
    let mut canvases: Vec<PaintedBox> = Vec::new();
    let mut webgl_canvases: Vec<(NodeId, Rect, f32)> = Vec::new();
    let mut inputs: Vec<(NodeId, Rect, String)> = Vec::new();
    // Opacidade/transform acumulados dos ancestrais.
    let mut accumulated: HashMap<NodeId, (f32, CssTransform, (f32, f32), Rect)> = HashMap::new();

    for layout_box in win.app.layout().iter() {
        let node_id = layout_box.node;
        let Some(node) = win.app.doc().node(node_id) else {
            continue;
        };
        let style = win.app.styles().get(node_id);
        let rect = Rect::from_min_size(
            origin + Vec2::new(layout_box.rect.x, layout_box.rect.y),
            Vec2::new(layout_box.rect.w, layout_box.rect.h),
        );
        let parent_acc = node
            .parent
            .and_then(|parent| accumulated.get(&parent).copied());
        let own_opacity = style.map(|s| s.opacity).unwrap_or(1.0);
        let opacity = parent_acc.map(|(o, _, _, _)| o).unwrap_or(1.0) * own_opacity;
        let own_transform = style.map(|s| s.transform).unwrap_or_default();
        let own_origin = style.map(|s| s.transform_origin).unwrap_or((0.5, 0.5));
        // Transform efetivo: o do pai (sobre a caixa do pai) composto
        // com o próprio — aproximação por aplicação sequencial nos
        // cantos quando há pai transformado.
        accumulated.insert(node_id, (opacity, own_transform, own_origin, rect));
        if node.is_text() {
            if let Some(style) = style {
                if !style.visible || opacity <= 0.0 {
                    continue;
                }
                for line in &layout_box.text_lines {
                    let mut pos = origin + Vec2::new(line.x, line.y);
                    if let Some((_, parent_transform, parent_origin, parent_rect)) = parent_acc {
                        pos = transform_point(pos, parent_rect, &parent_transform, parent_origin);
                    }
                    texts.push(DrawText {
                        pos,
                        text: line.text.clone(),
                        size: style.font_size * own_transform.scale_y.abs().max(0.01),
                        color: with_alpha(css_color(style.color), opacity),
                        bold: style.font_weight >= 600,
                        underline: style.underline,
                    });
                }
            }
            continue;
        }
        let Some(el) = node.element() else { continue };
        if matches!(
            el.tag.as_str(),
            "head" | "style" | "script" | "title" | "meta" | "link"
        ) {
            continue;
        }
        let (bg, gradient, radius, border_width, border_color, visible) = match style {
            Some(s) => (
                s.background_color.map(css_color),
                s.background_gradient.clone(),
                s.border_radius,
                s.border.width,
                s.border
                    .color
                    .map(css_color)
                    .unwrap_or(Color32::TRANSPARENT),
                s.visible,
            ),
            None => (None, None, 0.0, 0.0, Color32::TRANSPARENT, true),
        };
        boxes.push(DrawBox {
            node: node_id,
            rect,
            bg,
            gradient,
            radius,
            border_width,
            border_color,
            tag: el.tag.clone(),
            href: el.attr("href").unwrap_or_default().to_string(),
            transform: own_transform,
            origin_frac: own_origin,
            opacity,
            visible,
        });
        if el.tag == "img" && win.app.image_of(node_id).is_some() {
            images.push((node_id, rect, own_transform, own_origin, opacity));
        }
        if el.tag == "video"
            && (win.app.video_frame(node_id).is_some() || win.app.image_of(node_id).is_some())
        {
            videos.push((node_id, rect, own_transform, own_origin, opacity));
        }
        if el.tag == "canvas" && win.app.canvas_scene(node_id).is_some() {
            canvases.push((node_id, rect, own_transform, own_origin, opacity));
        }
        if el.tag == "canvas" && win.app.has_webgl(node_id) {
            webgl_canvases.push((node_id, rect, opacity));
        }
        if el.tag == "input" || el.tag == "textarea" {
            inputs.push((
                node_id,
                rect,
                el.attr("placeholder").unwrap_or_default().to_string(),
            ));
        }
    }

    let painter = ui.painter().clone();
    for b in &boxes {
        if !b.visible || b.opacity <= 0.0 {
            continue;
        }
        if let Some(gradient) = &b.gradient {
            paint_gradient(
                &painter,
                b.rect,
                gradient,
                &b.transform,
                b.origin_frac,
                b.opacity,
            );
        } else if let Some(bg) = b.bg {
            let color = with_alpha(bg, b.opacity);
            if color.a() > 0 {
                if b.transform.is_identity() {
                    painter.rect_filled(b.rect, CornerRadius::same(b.radius as u8), color);
                } else {
                    painter.add(egui::Shape::convex_polygon(
                        rect_corners(b.rect, &b.transform, b.origin_frac).to_vec(),
                        color,
                        Stroke::NONE,
                    ));
                }
            }
        }
        if b.border_width > 0.0 {
            let stroke = Stroke::new(b.border_width, with_alpha(b.border_color, b.opacity));
            if b.transform.is_identity() {
                painter.rect_stroke(
                    b.rect,
                    CornerRadius::same(b.radius as u8),
                    stroke,
                    egui::StrokeKind::Inside,
                );
            } else {
                let corners = rect_corners(b.rect, &b.transform, b.origin_frac);
                for i in 0..4 {
                    painter.line_segment([corners[i], corners[(i + 1) % 4]], stroke);
                }
            }
        }
    }
    for (node_id, rect, transform, origin_frac, opacity) in images {
        if !win.textures.contains_key(&node_id) {
            if let Some(bytes) = win.app.image_of(node_id) {
                if let Ok(img) = image::load_from_memory(bytes) {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    let handle = ui.ctx().load_texture(
                        format!("miniapp-img-{node_id}"),
                        color_image,
                        egui::TextureOptions::LINEAR,
                    );
                    win.textures.insert(node_id, handle);
                }
            }
        }
        if let Some(tex) = win.textures.get(&node_id) {
            textured_quad(
                &painter,
                tex.id(),
                rect_corners(rect, &transform, origin_frac),
                with_alpha(Color32::WHITE, opacity),
            );
        }
    }
    // <video>: frame corrente decodificado (poster antes do load).
    for (node_id, rect, transform, origin_frac, opacity) in videos {
        let texture = video_frame_texture(win, ui.ctx(), node_id)
            .or_else(|| image_texture(win, ui.ctx(), node_id));
        if let Some((tex, _dims)) = texture {
            textured_quad(
                &painter,
                tex,
                rect_corners(rect, &transform, origin_frac),
                with_alpha(Color32::WHITE, opacity),
            );
        }
    }
    // Canvas 2D: camadas raster (textura) + texto/imagem overlay.
    for (node_id, rect, transform, origin_frac, opacity) in canvases {
        let Some(scene) = win.app.canvas_scene(node_id).cloned() else {
            continue;
        };
        let scale_x = rect.width() / scene.width.max(1) as f32;
        let scale_y = rect.height() / scene.height.max(1) as f32;
        for (layer_index, layer) in scene.layers().into_iter().enumerate() {
            match layer {
                CanvasLayer::Raster(raster) => {
                    let key = (node_id, layer_index);
                    let stale = win
                        .canvas_textures
                        .get(&key)
                        .is_none_or(|(version, _)| *version != scene.version);
                    if stale {
                        let color_image = egui::ColorImage::from_rgba_unmultiplied(
                            [raster.width as usize, raster.height as usize],
                            &raster.rgba,
                        );
                        let handle = ui.ctx().load_texture(
                            format!("miniapp-canvas-{node_id}-{layer_index}"),
                            color_image,
                            egui::TextureOptions::LINEAR,
                        );
                        win.canvas_textures.insert(key, (scene.version, handle));
                    }
                    if let Some((_, tex)) = win.canvas_textures.get(&key) {
                        textured_quad(
                            &painter,
                            tex.id(),
                            rect_corners(rect, &transform, origin_frac),
                            with_alpha(Color32::WHITE, opacity),
                        );
                    }
                }
                CanvasLayer::Text {
                    x,
                    y,
                    text,
                    size,
                    bold,
                    color,
                    alpha,
                    align,
                    baseline,
                    stroke_width,
                    ..
                } => {
                    let mut pos = rect.min + Vec2::new(x * scale_x, y * scale_y);
                    pos = transform_point(pos, rect, &transform, origin_frac);
                    let font = FontId::proportional(size * scale_y * if bold { 1.02 } else { 1.0 });
                    let align_x = match align.as_str() {
                        "center" => egui::Align::Center,
                        "right" | "end" => egui::Align::Max,
                        _ => egui::Align::Min,
                    };
                    let align_y = match baseline.as_str() {
                        "top" | "hanging" => egui::Align::Min,
                        "middle" => egui::Align::Center,
                        "bottom" => egui::Align::Max,
                        _ => egui::Align::Max, // alphabetic ~ base
                    };
                    let color32 = with_alpha(css_color(color), opacity * alpha);
                    if stroke_width > 0.0 {
                        for offset in [
                            Vec2::new(-1.0, 0.0),
                            Vec2::new(1.0, 0.0),
                            Vec2::new(0.0, -1.0),
                            Vec2::new(0.0, 1.0),
                        ] {
                            painter.text(
                                pos + offset,
                                egui::Align2([align_x, align_y]),
                                &text,
                                font.clone(),
                                color32,
                            );
                        }
                    }
                    painter.text(pos, egui::Align2([align_x, align_y]), text, font, color32);
                }
                CanvasLayer::Image {
                    node: image_node,
                    origin: image_origin,
                    axis_x,
                    axis_y,
                    alpha,
                    src,
                } => {
                    // drawImage(video) = frame corrente; img/poster
                    // pelos bytes do motor.
                    let texture = video_frame_texture(win, ui.ctx(), image_node)
                        .or_else(|| image_texture(win, ui.ctx(), image_node));
                    if let Some((tex, dims)) = texture {
                        let to_pos = |p: (f32, f32)| {
                            transform_point(
                                rect.min + Vec2::new(p.0 * scale_x, p.1 * scale_y),
                                rect,
                                &transform,
                                origin_frac,
                            )
                        };
                        let corners = [
                            to_pos(image_origin),
                            to_pos((image_origin.0 + axis_x.0, image_origin.1 + axis_x.1)),
                            to_pos((
                                image_origin.0 + axis_x.0 + axis_y.0,
                                image_origin.1 + axis_x.1 + axis_y.1,
                            )),
                            to_pos((image_origin.0 + axis_y.0, image_origin.1 + axis_y.1)),
                        ];
                        textured_quad_uv(
                            &painter,
                            tex,
                            corners,
                            with_alpha(Color32::WHITE, opacity * alpha),
                            src,
                            dims,
                        );
                    }
                }
            }
        }
    }
    // Canvas WebGL: replay validado + composite do FBO dentro do
    // PaintCallback glow (contexto GL da egui). Transform CSS não
    // se aplica ao quad GL (retângulo alinhado; opacity sim).
    for (node_id, rect, opacity) in webgl_canvases {
        let Some(frame) = win.app.take_webgl_frame(node_id) else {
            continue;
        };
        // texImage/texSubImage de <img>/bitmap/canvas/vídeo: o lote
        // diz o tipo da fonte; resolvemos p/ RGBA (origem no topo,
        // igual <img>) antes do replay. Canvas WebGL resolve dentro
        // do callback, lendo a superfície da outra canvas.
        let mut frame_images: Vec<(i64, u32, u32, Vec<u8>)> = Vec::new();
        let mut gl_canvas_sources: Vec<(i64, i64)> = Vec::new();
        for detail in &frame.image_source_details {
            let Some(source) = detail.node else { continue };
            if detail.kind == TexSourceKind::Canvas {
                if let Some(source_js) = win.app.webgl_js_node(source) {
                    gl_canvas_sources.push((detail.js_node, source_js));
                    continue;
                }
            }
            if let Some((width, height, rgba)) = resolve_tex_source(win, source, detail.kind) {
                frame_images.push((detail.js_node, width, height, rgba));
            }
        }
        let replays = win.gl_replays.clone();
        let results = Arc::clone(&win.gl_results);
        let canvas_js = frame.js_node;
        let commands = frame.commands;
        let read_pixels = frame.read_pixels;
        let (gl_width, gl_height) = (frame.width, frame.height);
        let callback = egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
                let Ok(mut replays) = replays.lock() else {
                    return;
                };
                // Canvas WebGL como textura: lê a superfície da
                // outra canvas (origem embaixo no GL) e vira p/
                // origem no topo, igual às outras fontes.
                let mut canvas_images: Vec<(i64, u32, u32, Vec<u8>)> = Vec::new();
                for (js_node, source) in &gl_canvas_sources {
                    if *source == canvas_js {
                        continue;
                    }
                    if let Some(other) = replays.get_mut(source) {
                        if let Ok((width, height, rgba)) = other.surface_rgba() {
                            canvas_images.push((
                                *js_node,
                                width,
                                height,
                                flip_rgba_rows(&rgba, width, height),
                            ));
                        }
                    }
                }
                let engine = replays
                    .entry(canvas_js)
                    .or_insert_with(|| ReplayEngine::new(GlowBackend::new(painter.gl().clone())));
                for (js_node, width, height, rgba) in frame_images.iter().chain(&canvas_images) {
                    engine.set_image(*js_node, *width, *height, rgba.clone());
                }
                let surface = engine.replay_commands(gl_width, gl_height, &commands);
                if let Some(surface) = surface {
                    let viewport = info.viewport_in_pixels();
                    let clip = info.clip_rect_in_pixels();
                    let _ = engine.backend.composite_clipped(
                        &surface,
                        [
                            viewport.left_px,
                            viewport.from_bottom_px,
                            viewport.width_px,
                            viewport.height_px,
                        ],
                        opacity,
                        Some([
                            clip.left_px,
                            clip.from_bottom_px,
                            clip.width_px,
                            clip.height_px,
                        ]),
                    );
                }
                let mut pixels_out: Vec<Vec<u8>> = Vec::new();
                for (x, y, width, height) in &read_pixels {
                    if let Ok(pixels) = engine.read_pixels(*x, *y, *width, *height) {
                        pixels_out.push(pixels);
                    }
                }
                let shader_logs = std::mem::take(&mut engine.backend.shader_logs);
                let program_logs = std::mem::take(&mut engine.backend.program_logs);
                for (_, log) in shader_logs.iter().chain(program_logs.iter()) {
                    if !log.trim().is_empty() {
                        eprintln!("miniapp WebGL: {log}");
                    }
                }
                // Query/sync/getBufferSubData/readPixels completo
                // produzidos neste replay, p/ devolver ao JS.
                let host_results = engine.take_results();
                if !pixels_out.is_empty()
                    || !shader_logs.is_empty()
                    || !program_logs.is_empty()
                    || !host_results.is_empty()
                {
                    if let Ok(mut results) = results.lock() {
                        results.push(GlHostResult {
                            node: node_id,
                            read_pixels: pixels_out,
                            shader_logs,
                            program_logs,
                            results: host_results,
                        });
                    }
                }
            })),
        };
        painter.add(egui::Shape::Callback(callback));
    }
    for t in texts {
        let font = FontId::proportional(if t.bold { t.size * 1.02 } else { t.size });
        let galley = painter.layout_no_wrap(t.text.clone(), font.clone(), t.color);
        let text_rect = painter.text(t.pos, egui::Align2::LEFT_TOP, t.text, font, t.color);
        if t.underline {
            let y = text_rect.bottom() - 1.0;
            painter.line_segment(
                [
                    Pos2::new(text_rect.left(), y),
                    Pos2::new(text_rect.left() + galley.size().x, y),
                ],
                Stroke::new(1.0_f32, t.color),
            );
        }
    }

    for (node_id, rect, placeholder) in inputs {
        let entry = win
            .inputs
            .entry(node_id)
            .or_insert_with(|| win.app.value_of(node_id).to_string());
        // Input do DOM: a página desenha a caixa; sem frame stock.
        let edit = egui::TextEdit::singleline(entry)
            .frame(false)
            .hint_text(placeholder)
            .desired_width(rect.width());
        let response = ui.put(rect, edit);
        if response.changed() {
            let value = entry.clone();
            outcome
                .actions
                .extend(win.app.dispatch_dom_event(node_id, "input", Some(&value)));
        }
        if response.lost_focus() {
            let value = entry.clone();
            outcome
                .actions
                .extend(win.app.dispatch_dom_event(node_id, "change", Some(&value)));
        }
    }

    let clicked = ui.input(|i| {
        i.pointer
            .primary_clicked()
            .then(|| i.pointer.interact_pos())
            .flatten()
    });
    if let Some(pos) = clicked {
        let mut best: Option<&DrawBox> = None;
        for b in &boxes {
            if b.rect.contains(pos)
                && matches!(
                    b.tag.as_str(),
                    "button" | "a" | "div" | "span" | "li" | "label" | "canvas" | "img"
                )
            {
                let area = b.rect.width() * b.rect.height();
                let best_area = best.map(|x| x.rect.width() * x.rect.height());
                if best_area.is_none_or(|a| area <= a) {
                    best = Some(b);
                }
            }
        }
        if let Some(b) = best {
            let node = b.node;
            let href = b.href.clone();
            let tag = b.tag.clone();
            // Coordenadas do clique p/ canvas/jogos (offsetX/offsetY).
            let offset_x = pos.x - b.rect.min.x;
            let offset_y = pos.y - b.rect.min.y;
            outcome.actions.extend(
                win.app
                    .dispatch_pointer_event(node, "click", offset_x, offset_y),
            );
            if tag == "a" && (href.starts_with("https://") || href.starts_with("http://")) {
                outcome.actions.push(BridgeAction::OpenLink {
                    url: href,
                    try_instant_view: false,
                });
            }
        }
    }
}

/// Teto de pixels de uma fonte texImage resolvida no host.
const MAX_TEX_SOURCE_PIXELS: u64 = 16_777_216;

fn decode_image_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_TEX_SOURCE_PIXELS {
        return None;
    }
    Some((width, height, rgba.into_raw()))
}

/// Alpha-over de um pixel RGBA não-premultiplicado sobre outro.
fn alpha_over(dst: &mut [u8], src: &[u8], alpha_scale: f32) {
    let src_a = f32::from(src[3]) / 255.0 * alpha_scale.clamp(0.0, 1.0);
    if src_a <= 0.0 {
        return;
    }
    let dst_a = f32::from(dst[3]) / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return;
    }
    for channel in 0..3 {
        let value = (f32::from(src[channel]) * src_a
            + f32::from(dst[channel]) * dst_a * (1.0 - src_a))
            / out_a;
        dst[channel] = value.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Compõe as camadas raster/imagem de uma cena canvas 2D num RGBA
/// só (origem no topo). Camada de texto não rasteriza aqui (sem
/// fonte no host de textura): declarado — o desenho na tela segue
/// mostrando o texto; só a textura WebGL sai sem ele.
fn composite_canvas_scene(
    win: &MiniAppWindow,
    scene: &telegram_miniapp::canvas::CanvasScene,
) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = (scene.width, scene.height);
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_TEX_SOURCE_PIXELS {
        return None;
    }
    let mut out = vec![0u8; width as usize * height as usize * 4];
    for layer in scene.layers() {
        match layer {
            CanvasLayer::Raster(raster) => {
                let copy_w = raster.width.min(width) as usize;
                let copy_h = raster.height.min(height) as usize;
                for row in 0..copy_h {
                    for col in 0..copy_w {
                        let src = (row * raster.width as usize + col) * 4;
                        let dst = (row * width as usize + col) * 4;
                        if let (Some(src_px), Some(dst_px)) =
                            (raster.rgba.get(src..src + 4), out.get_mut(dst..dst + 4))
                        {
                            let src_px: [u8; 4] = [src_px[0], src_px[1], src_px[2], src_px[3]];
                            alpha_over(dst_px, &src_px, 1.0);
                        }
                    }
                }
            }
            CanvasLayer::Image {
                node,
                origin,
                axis_x,
                axis_y,
                alpha,
                src,
            } => {
                // Caixa alinhada dos eixos (rotação vira bbox):
                // aproximação declarada p/ textura. Fonte: frame
                // corrente de <video> ou bytes de <img>/poster.
                let Some((img_w, img_h, rgba)) = win
                    .app
                    .video_frame(node)
                    .map(|frame| (frame.width, frame.height, frame.rgba.clone()))
                    .or_else(|| win.app.image_of(node).and_then(decode_image_rgba))
                else {
                    continue;
                };
                // Retângulo-fonte (crop) em pixels da fonte.
                let (crop_x, crop_y, crop_w, crop_h) = match src {
                    Some([sx, sy, sw, sh]) => (
                        sx.max(0.0),
                        sy.max(0.0),
                        sw.min(img_w as f32),
                        sh.min(img_h as f32),
                    ),
                    None => (0.0, 0.0, img_w as f32, img_h as f32),
                };
                let x0 = origin.0.round() as i64;
                let y0 = origin.1.round() as i64;
                let box_w = (axis_x.0.abs() + axis_y.0.abs()).round() as i64;
                let box_h = (axis_x.1.abs() + axis_y.1.abs()).round() as i64;
                if box_w <= 0 || box_h <= 0 {
                    continue;
                }
                for row in 0..box_h {
                    let dst_y = y0 + row;
                    if dst_y < 0 || dst_y >= i64::from(height) {
                        continue;
                    }
                    let src_y = ((crop_y + row as f32 * crop_h / box_h as f32) as usize)
                        .min(img_h.saturating_sub(1) as usize);
                    for col in 0..box_w {
                        let dst_x = x0 + col;
                        if dst_x < 0 || dst_x >= i64::from(width) {
                            continue;
                        }
                        let src_x = ((crop_x + col as f32 * crop_w / box_w as f32) as usize)
                            .min(img_w.saturating_sub(1) as usize);
                        let src = (src_y * img_w as usize + src_x) * 4;
                        let dst = (dst_y as usize * width as usize + dst_x as usize) * 4;
                        if let (Some(src_px), Some(dst_px)) =
                            (rgba.get(src..src + 4), out.get_mut(dst..dst + 4))
                        {
                            let src_px: [u8; 4] = [src_px[0], src_px[1], src_px[2], src_px[3]];
                            alpha_over(dst_px, &src_px, alpha);
                        }
                    }
                }
            }
            CanvasLayer::Text { .. } => {}
        }
    }
    Some((width, height, out))
}

/// Resolve a fonte de um texImage/texSubImage p/ RGBA origem-topo.
/// Vídeo: frame corrente decodificado pelo motor (poster só antes
/// do load); sem frame nem poster, `None` e o backend sobe
/// textura zerada do tamanho declarado (declarado no webgl).
fn resolve_tex_source(
    win: &MiniAppWindow,
    source: NodeId,
    kind: TexSourceKind,
) -> Option<(u32, u32, Vec<u8>)> {
    match kind {
        TexSourceKind::Canvas | TexSourceKind::Bitmap => {
            if let Some(scene) = win.app.canvas_scene(source) {
                let scene = scene.clone();
                if let Some(resolved) = composite_canvas_scene(win, &scene) {
                    return Some(resolved);
                }
            }
            win.app
                .video_frame(source)
                .map(|frame| (frame.width, frame.height, frame.rgba.clone()))
                .or_else(|| win.app.image_of(source).and_then(decode_image_rgba))
        }
        TexSourceKind::Video => win
            .app
            .video_frame(source)
            .map(|frame| (frame.width, frame.height, frame.rgba.clone()))
            .or_else(|| win.app.image_of(source).and_then(decode_image_rgba)),
        TexSourceKind::Image => win.app.image_of(source).and_then(decode_image_rgba),
    }
}

/// Vira RGBA de origem-embaixo (superfície GL) p/ origem-topo.
fn flip_rgba_rows(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row = width as usize * 4;
    if row == 0 || height <= 1 || rgba.len() < row * height as usize {
        return rgba.to_vec();
    }
    let mut out = vec![0u8; row * height as usize];
    for y in 0..height as usize {
        let src = y * row;
        let dst = (height as usize - 1 - y) * row;
        out[dst..dst + row].copy_from_slice(&rgba[src..src + row]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use telegram_miniapp::clipboard::{UnsupportedVibration, VibrationHost};

    #[test]
    fn flip_rgba_rows_inverte_linhas() {
        let rgba = vec![1, 0, 0, 255, 2, 0, 0, 255, 3, 0, 0, 255, 4, 0, 0, 255];
        assert_eq!(
            flip_rgba_rows(&rgba, 2, 2),
            vec![3, 0, 0, 255, 4, 0, 0, 255, 1, 0, 0, 255, 2, 0, 0, 255]
        );
        assert_eq!(flip_rgba_rows(&rgba, 2, 1), rgba);
    }

    #[test]
    fn alpha_over_compõe() {
        let mut dst = [0, 0, 255, 255];
        alpha_over(&mut dst, &[255, 0, 0, 128], 1.0);
        assert_eq!(dst[3], 255);
        assert!(dst[0] > 100 && dst[2] > 100, "{dst:?}");
        let mut clear = [0, 0, 0, 0];
        alpha_over(&mut clear, &[10, 20, 30, 255], 1.0);
        assert_eq!(clear, [10, 20, 30, 255]);
    }

    #[test]
    fn cloud_fila_valida_e_clear_duas_pernas() {
        let mut host = CloudStorageHost::new();
        // Namespace local não entra na fila cloud.
        assert!(host
            .enqueue_storage("1", StorageNamespace::Device, &StorageOperation::Keys, None,)
            .is_none());
        let set = host
            .enqueue_storage(
                "1",
                StorageNamespace::Cloud,
                &StorageOperation::Set {
                    items: vec![("pontos".into(), "42".into())],
                },
                Some(7),
            )
            .expect("cloud")
            .expect("set válido");
        assert_eq!(host.pending_count(), 1);
        assert_eq!(host.due(0).len(), 1);
        // Falha de escrita agenda retry: some do due imediato.
        assert!(host.fail(set, 0).is_none());
        assert!(host.due(0).is_empty());
        assert_eq!(host.due(60_000).len(), 1);
        let done = host
            .complete(set, &CloudOutcome::default())
            .expect("conclui");
        assert_eq!(done.callback_id, Some(7));
        assert_eq!(host.pending_count(), 0);
        // Clear = Keys e depois Remove do que voltar.
        let clear = host
            .enqueue_storage(
                "1",
                StorageNamespace::Cloud,
                &StorageOperation::Clear,
                Some(8),
            )
            .expect("cloud")
            .expect("clear válido");
        let outcome = CloudOutcome {
            values: None,
            keys: Some(vec!["a".into(), "b".into()]),
        };
        assert!(host.complete(clear, &outcome).is_some());
        assert_eq!(host.pending_count(), 1);
        assert!(matches!(
            host.due(0).first().and_then(|p| p.op.as_ref()),
            Some(CloudOp::Remove { .. })
        ));
        // Chave inválida não entra.
        assert!(host
            .enqueue_storage(
                "1",
                StorageNamespace::Cloud,
                &StorageOperation::Set {
                    items: vec![("com ponto".into(), "x".into())],
                },
                None,
            )
            .expect("cloud")
            .is_err());
    }

    #[test]
    fn plataforma_desktop_honesta() {
        let mut platform = DesktopPlatformHost::default();
        assert!(platform.handle_action(&BridgeAction::BiometryInit {
            callback_id: Some(1),
        }));
        assert!(platform.handle_action(&BridgeAction::SensorStart {
            kind: "accelerometer".into(),
            refresh_rate: Some(100),
            need_absolute: false,
            callback_id: Some(2),
        }));
        let events = platform.take_pending_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0.name, "biometry_info_received");
        assert_eq!(events[0].0.payload["available"], false);
        assert_eq!(events[1].0.name, "accelerometer_failed");
        assert_eq!(events[1].0.payload["error"], "UNSUPPORTED");
        assert!(!platform.haptic_impact(HapticImpact::Medium));
        assert!(!platform.haptic_selection());
        // Vibração honesta: host sem vibrador devolve false.
        let mut vibration = UnsupportedVibration;
        assert!(!vibration.is_supported());
        assert!(!vibration.vibrate(&[100]));
    }
}

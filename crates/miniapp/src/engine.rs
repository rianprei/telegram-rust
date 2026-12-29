//! Motor do mini app: junta DOM + CSS + layout + JS (Boa) + ponte
//! `Telegram.WebApp` num objeto que a UI egui desenha e alimenta com
//! cliques/teclas.
//!
//! O DOM do JS é um espelho em JS puro (snapshot do documento); as
//! mutações (`textContent`, `value`, `style.*`, `classList`,
//! `innerHTML`, `appendChild`) são registradas e aplicadas no DOM
//! Rust a cada [`MiniApp::sync`], que recalcula estilo e layout.
//! Eventos da UI entram por [`MiniApp::dispatch_dom_event`].
//!
//! Sandbox: o JS só tem intrinsics do Boa + `Telegram.WebApp` +
//! DOM + timers/rAF + `localStorage`/`indexedDB` + Canvas 2D +
//! WebGL + WebAudio + `fetch`/XHR + WebSocket/EventSource +
//! Worker (clássico e module) + módulos da página same-host +
//! WebAssembly + MessageChannel + clipboard (leitura/escrita via
//! host). Rede de página só pelo handler que o host injeta
//! (mesmo host/CORS + modo de credenciais, ver [`crate::fetch`]);
//! WS/SSE vão direto com TLS pinado anti-SSRF. O jar de cookies
//! da origem é um só entre fetch/XHR/WS/SSE/`document.cookie`
//! (o host passa o mesmo jar do fetcher em
//! [`LoadOptions::cookie_jar`]). Sem filesystem/processo/`require`
//! em hipótese alguma: o loader de módulos é o same-host do
//! Worker, nunca o `SimpleModuleLoader` de filesystem do Boa.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::bridge::{
    BackButtonState, BridgeAction, BridgeError, BridgeEvent, MainButtonState, MiniAppRuntime,
    SecondaryButtonState, SettingsButtonState, ThemeParams, WebAppInit,
};
use crate::canvas::CanvasScene;
use crate::clipboard::{
    ClipboardAccessContext, ClipboardError, ClipboardHost, ClipboardQueue, ClipboardReadError,
};
use crate::css::{
    apply_animations, compute_styles_with_media, lerp_color, lerp_length, telegram_theme_dark,
    telegram_theme_light, Color, ComputedStyle, CssTransform, Length, MediaContext, Stylesheet,
    ThemeVars, TimingFunction,
};
use crate::dom::{Document, NodeId, NodeKind};
use crate::fetch::cookies::{
    now_unix, origin_host, shared_cookie_jar, CookieRequestContext, CredentialsMode,
    SharedCookieJar,
};
use crate::fetch::{PageRequest, PageResponse};
use crate::indexeddb::{install_indexed_db, IndexedDb, Origin, SharedIndexedDb};
use crate::layout::{layout, LayoutResult};
use crate::platform::{
    android_sensor_plan, vibrate_waveform, AndroidSensorPlan, BiometricInfo, BiometricManager,
    PlatformHost, SensorKind, SensorReading, SensorSession, TokenUpdateStatus, UnsupportedPlatform,
};
use crate::platform_storage::{secure_check_set, DeviceStorageQuota};
use crate::sse::{SseEvent, SseHub};
use crate::storage::WebAppStorage;
use crate::structured_clone::{
    install_structured_clone_with_registry, poll_message_ports, PortRegistry, SharedPortRegistry,
};
use crate::video::{VideoEvent, VideoFrame, VideoPlayer, VideoState, VIDEO_JS_SHIM};
use crate::webaudio::{
    AudioAuxEvent, AudioEvent, AudioGraph, ContextState, SharedGraph, WEBAUDIO_JS_SHIM,
};
use crate::webgl::{
    GlCommand, GlContext, GlHostResults, ReadPixelsRequest, SyncGlHost, TexSourceKind,
    WEBGL_JS_SHIM,
};
use crate::websocket::{SocketId, WsData, WsEvent, WsHub};
use crate::worker::{
    install_worker_globals_with_registry, SharedWorkerManager, WorkerFetch, WorkerManager,
    WorkerModuleLoader, MAX_WORKERS,
};

/// Handler de rede da página (fetch/XHR/`new Image()`), injetado pelo
/// host — normalmente `MiniAppFetcher::page_request_with_credentials`
/// (same-host/CORS). O segundo argumento é o modo que o JS pediu
/// (`fetch(..., {credentials})` / `xhr.withCredentials`): o host
/// precisa repassá-lo ao fetcher, senão `omit`/`include` não valem.
pub type NetworkHandler =
    Box<dyn FnMut(&PageRequest, CredentialsMode) -> Result<PageResponse, String> + Send>;

/// Comando que o motor enfileira p/ o host executar fora da thread
/// da página (prompt biométrico, registro de sensor, método custom
/// p/ o servidor do bot, restore do SecureStorage). O app drena com
/// [`MiniApp::take_host_commands`] a cada frame e traduz cada
/// variante p/ o seu `Command` (ex.: `Command::MiniAppBiometryAuth`,
/// `Command::MiniAppSensorStart`, `Command::MiniAppCustomMethod`,
/// `Command::MiniAppSecureRestore`); o resultado volta pelos
/// `deliver_*` do [`MiniApp`] com o mesmo `callback_id`. Sem o host
/// drenar, o callback da página fica pendente (declarado — o motor
/// não finge sucesso de hardware/servidor que não executou).
#[derive(Debug, Clone, PartialEq)]
pub enum MiniAppHostCommand {
    InvokeCustomMethod {
        method: String,
        params: Value,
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
    SensorStart {
        kind: SensorKind,
        refresh_rate: u32,
        need_absolute: bool,
        /// Plano Android pronto (tipo de sensor + período µs).
        plan: AndroidSensorPlan,
        callback_id: Option<u64>,
    },
    SensorStop {
        kind: SensorKind,
    },
    SecureStorageRestore {
        key: String,
        callback_id: Option<u64>,
    },
}

/// Opções de carga além do HTML/init (tudo opcional; default honesto).
#[derive(Default)]
pub struct LoadOptions {
    /// Sem handler, fetch/XHR rejeitam (nada de rede escondida).
    pub network: Option<NetworkHandler>,
    /// Storage persistente cifrado; default = memória da sessão.
    pub storage: Option<WebAppStorage>,
    pub viewport_height: f32,
    pub reduced_motion: bool,
    /// Executar rede inline no `sync` (testes/host síncrono). Default:
    /// thread trabalhadora, resultado entra no próximo tick/sync.
    pub network_blocking: bool,
    /// Origem da página (`https://host[:porta]`, do fetcher do
    /// host): header `Origin` de WS/SSE, namespace do IndexedDB,
    /// `location.origin` e same-origin do Worker. Sem origem, o
    /// IndexedDB é memória da sessão num namespace placeholder e
    /// WS/SSE vão sem `Origin` (servidores podem recusar).
    pub origin: Option<String>,
    /// IndexedDB já aberto pelo host (cifrado por origem, com o
    /// material do `WebAppStorage`). Sem ele, memória da sessão
    /// na origem acima — nunca persiste escondido.
    pub indexed_db: Option<SharedIndexedDb>,
    /// Fetch same-host p/ fonte/`importScripts` de Worker (mesmo
    /// contrato do `resource`: `None` recusa). Sem ele, Worker de
    /// Blob funciona e Worker de URL é recusado honestamente.
    pub worker_fetch: Option<WorkerFetch>,
    /// Taxa do grafo WebAudio (device cpal do host). 0 = 48 kHz;
    /// é o `sampleRate` que o JS enxerga.
    pub audio_sample_rate: u32,
    /// Jar de cookies da origem: passe `fetcher.cookie_jar()` p/
    /// fetch/XHR, WS, SSE e `document.cookie` compartilharem a
    /// mesma sessão. Sem ele, o motor cria um jar próprio (WS/SSE/
    /// document.cookie compartilham; o fetcher do host, não).
    /// Nunca reusar o jar de outra origem/bot.
    pub cookie_jar: Option<SharedCookieJar>,
    /// Host de plataforma (biometria/sensores/vibração). Default:
    /// [`UnsupportedPlatform`] (desktop honesto, sem fingir).
    pub platform_host: Option<Box<dyn PlatformHost>>,
    /// Host de replay WebGL imediato na thread do motor: com ele,
    /// `readPixels`/`getBufferSubData`/`getQueryParameter`/
    /// `clientWaitSync` são síncronos de verdade, no mesmo turno
    /// JS (`__webgl_sync_call`). No egui/desktop/Android passe
    /// `webgl::GlowSyncHost` com o `Arc<glow::Context>` de
    /// `CreationContext::gl` — o contexto está corrente durante o
    /// `update()` inteiro e o FBO é o mesmo do composite. Sem
    /// host (ou com recusa dele), resultados assíncronos via
    /// [`MiniApp::deliver_webgl_results`].
    pub webgl_sync_host: Option<Box<dyn SyncGlHost>>,
}

/// Lote WebGL drenado p/ o host replayar no `PaintCallback` glow:
/// comandos já validados + pedidos de `readPixels` assíncrono e
/// imagens (`texImage2D` de `<img>`/canvas) p/ o host resolver.
pub struct WebGlFrame {
    /// Id JS do canvas (`_node` do shim): chave do mapa de
    /// replays compartilhado com o hook síncrono
    /// (`webgl::SharedGlReplays`).
    pub js_node: i64,
    pub width: u32,
    pub height: u32,
    pub version: u32,
    pub frame_version: u64,
    pub commands: Vec<GlCommand>,
    pub read_pixels: Vec<(i32, i32, u32, u32)>,
    /// Nós JS (id do elemento, pode ser temporário negativo) cujos
    /// pixels o host precisa entregar via `ReplayEngine::set_image`.
    pub image_nodes: Vec<i64>,
    /// Os mesmos nós resolvidos p/ o nó do motor (bytes via
    /// `MiniApp::image_of`), quando conhecidos.
    pub image_sources: Vec<(i64, NodeId)>,
    /// Todos os pedidos de readPixels (formato/tipo/PBO/request);
    /// resultado volta com [`MiniApp::deliver_webgl_results`].
    pub read_pixels_full: Vec<ReadPixelsRequest>,
    /// Fontes de textura resolvidas (img/canvas/bitmap/vídeo) com
    /// tipo e dimensões declaradas: o host entrega RGBA via
    /// `ReplayEngine::set_image(js_node, ..)` antes do replay —
    /// canvas WebGL via `surface_rgba` da outra canvas, canvas 2D
    /// via raster da cena, vídeo via frame corrente.
    pub image_source_details: Vec<WebGlImageSource>,
}

/// Fonte de `texImage2D`/`texSubImage2D` por nó, resolvida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebGlImageSource {
    pub js_node: i64,
    pub node: Option<NodeId>,
    pub kind: TexSourceKind,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug)]
enum AnimValue {
    Opacity(f32),
    Transform(CssTransform),
    Color(Color),
    Background(Option<Color>),
    Width(Length),
    Height(Length),
    FontSize(f32),
    Radius(f32),
}

#[derive(Clone, Debug)]
struct ActiveTransition {
    property: String,
    from: AnimValue,
    to: AnimValue,
    start_ms: f32,
    duration_ms: f32,
    delay_ms: f32,
    timing: TimingFunction,
}

struct NetJob {
    id: i64,
    request: PageRequest,
    credentials: CredentialsMode,
}
struct NetResult {
    id: i64,
    result: Result<PageResponse, String>,
}

/// Erro de carga/execução do mini app (mensagem segura p/ UI: nunca
/// contém initData nem URL com query).
#[derive(Debug)]
pub struct MiniAppError(pub String);

impl std::fmt::Display for MiniAppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for MiniAppError {}

impl From<BridgeError> for MiniAppError {
    fn from(e: BridgeError) -> Self {
        MiniAppError(e.to_string())
    }
}

/// Um mini app carregado e rodando.
pub struct MiniApp {
    doc: Document,
    sheet: Stylesheet,
    theme: ThemeVars,
    /// Estilos da cascata (sem animação/transição aplicadas).
    base_styles: Vec<ComputedStyle>,
    /// Estilos do frame atual (base + animações/transições).
    styles: Vec<ComputedStyle>,
    layout: LayoutResult,
    /// Hash dos rects já enviados ao JS (push só quando muda).
    last_rects_hash: u64,
    runtime: MiniAppRuntime,
    media: MediaContext,
    color_scheme: String,
    init_theme: ThemeParams,
    canvas_scenes: HashMap<NodeId, CanvasScene>,
    canvas_version: u64,
    /// Contextos WebGL por id JS do canvas (compartilhados com o
    /// nativo síncrono `__webgl_sync_call`) + tradução p/ o nó do
    /// motor (o shim acha o contexto pelo `_node` original,
    /// inclusive temporário).
    webgl_contexts: Rc<RefCell<HashMap<i64, GlContext>>>,
    webgl_js_nodes: HashMap<NodeId, i64>,
    /// Mantém vivo o host síncrono capturado pelo nativo JS.
    #[allow(dead_code)]
    webgl_sync_host: Rc<RefCell<Option<Box<dyn SyncGlHost>>>>,
    /// Grafo WebAudio compartilhado com a borda cpal do host.
    audio_graph: SharedGraph,
    audio_host_rendering: bool,
    audio_analysers: HashSet<u32>,
    audio_media: HashSet<u32>,
    audio_compressors: HashSet<u32>,
    /// `audioWorklet.addModule(url)` aguardando a rede: id -> moduleId JS.
    pending_worklet_modules: HashMap<i64, u64>,
    last_tick_ms: Option<u64>,
    /// Hubs de rede da página (drenados em sync/tick, fechados no
    /// `close`) + tradução id JS <-> id do hub.
    ws_hub: WsHub,
    ws_js_to_hub: HashMap<i64, SocketId>,
    ws_hub_to_js: HashMap<SocketId, i64>,
    sse_hub: SseHub,
    sse_js_to_hub: HashMap<i64, crate::sse::SourceId>,
    sse_hub_to_js: HashMap<crate::sse::SourceId, i64>,
    clipboard: ClipboardQueue,
    document_focused: bool,
    /// Registry de MessagePorts da página (poll a cada sync/tick).
    port_registry: SharedPortRegistry,
    /// Jar de cookies da origem (fetch/WS/SSE/document.cookie).
    cookie_jar: SharedCookieJar,
    /// Host de plataforma compartilhado com o nativo `__vibrate`.
    platform_host: Rc<RefCell<Box<dyn PlatformHost>>>,
    biometric: BiometricManager,
    sensors: HashMap<SensorKind, SensorSession>,
    host_commands: VecDeque<MiniAppHostCommand>,
    /// Chaves Secure removidas (canRestore/restoreItem).
    secure_tombstones: HashSet<String>,
    origin: Option<String>,
    worker_manager: SharedWorkerManager,
    /// `<audio src>` aguardando a rede: request id -> nó de mídia.
    pending_audio_src: HashMap<i64, u32>,
    next_audio_request: i64,
    /// `<video>` carregados (nó do motor -> player seekável).
    videos: HashMap<NodeId, VideoPlayer>,
    /// Nó de mídia do grafo WebAudio por vídeo (áudio AAC ligado
    /// no destination; id reservado fora do espaço do shim JS).
    video_audio_nodes: HashMap<NodeId, u32>,
    next_video_audio_node: u32,
    /// `<video src>` aguardando a rede: request id -> nó.
    pending_video_src: HashMap<i64, NodeId>,
    pending_video_poster: HashMap<i64, NodeId>,
    /// Vídeos do HTML pré-baixados via `resource` (nó -> (src,
    /// bytes)); consumidos quando a mutação `videoSrc` chega.
    preloaded_videos: HashMap<NodeId, (String, Vec<u8>)>,
    /// `play()` pedido antes do load terminar (autoplay/clique).
    video_want_play: HashSet<NodeId>,
    /// Controles pedidos antes do load (loop/muted/rate/volume/
    /// seek do HTML ou do script): reaplicados quando carrega.
    video_pending_ctl: HashMap<NodeId, Vec<(String, Option<Value>)>>,
    /// Avaliações `__video_state` enfileiradas p/ o fim do sync
    /// (handlers JS podem gravar mutações novas).
    video_js_queue: Vec<String>,
    storage: WebAppStorage,
    net_tx: Option<Sender<NetJob>>,
    net_rx: Option<Receiver<NetResult>>,
    net_blocking: Option<NetworkHandler>,
    /// Imagens dinâmicas (`new Image()`): id JS temporário -> id sintético.
    temp_nodes: HashMap<i64, NodeId>,
    next_synthetic: NodeId,
    pending_images: HashMap<i64, i64>,
    secondary_button: SecondaryButtonState,
    settings_button: SettingsButtonState,
    is_fullscreen: bool,
    fullscreen_request: Option<bool>,
    orientation_locked: bool,
    now_ms: u64,
    anim_epoch_ms: Option<u64>,
    transitions: HashMap<NodeId, Vec<ActiveTransition>>,
    /// Último refresh aplicou animação/transição (exige um
    /// refresh final de limpeza quando tudo termina).
    anim_applied: bool,
    /// Valor atual dos inputs (node -> texto), espelho p/ a UI.
    values: HashMap<NodeId, String>,
    /// Imagens baixadas (node -> bytes), p/ a UI virar textura.
    images: HashMap<NodeId, Vec<u8>>,
    title: String,
    viewport_width: f32,
    viewport_height: f32,
    /// Estado da ponte já aplicado (a UI desenha Main/BackButton).
    pub main_button: MainButtonState,
    pub back_button: BackButtonState,
    pub expanded: bool,
    pub closed: bool,
    pub header_color: Option<String>,
    pub background_color: Option<String>,
    /// Erros de script da página (degrada, não quebra o cliente).
    pub script_errors: Vec<String>,
}

impl MiniApp {
    /// Carrega de HTML já baixado. `resource` baixa CSS/JS/imagem
    /// referenciados (o host restringe ao mesmo host); devolva
    /// `None` para recusar — a página degrada.
    pub fn load(
        html: &str,
        init: &WebAppInit,
        viewport_width: f32,
        resource: impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<MiniApp, MiniAppError> {
        Self::load_with_options(html, init, viewport_width, resource, LoadOptions::default())
    }

    /// Como [`MiniApp::load`], com rede/storage/viewport do host.
    /// Para fetch e CloudStorage persistente funcionarem desde o
    /// primeiro script, o host precisa passar as opções aqui.
    pub fn load_with_options(
        html: &str,
        init: &WebAppInit,
        viewport_width: f32,
        mut resource: impl FnMut(&str) -> Option<Vec<u8>>,
        options: LoadOptions,
    ) -> Result<MiniApp, MiniAppError> {
        let doc = Document::parse(html);
        let title = doc.title().unwrap_or_else(|| "Mini App".to_string());

        // CSS: <style> inline + <link rel=stylesheet> do mesmo host.
        let mut css_text = String::new();
        for style in doc.style_texts() {
            css_text.push_str(&style);
            css_text.push('\n');
        }
        for node_id in doc.query_selector_all("link") {
            let Some(el) = doc.node(node_id).and_then(|n| n.element()) else {
                continue;
            };
            let rel = el.attr("rel").unwrap_or_default();
            if rel.eq_ignore_ascii_case("stylesheet") {
                if let Some(href) = el.attr("href") {
                    if let Some(bytes) = resource(href) {
                        css_text.push_str(&String::from_utf8_lossy(&bytes));
                        css_text.push('\n');
                    }
                }
            }
        }
        let sheet = Stylesheet::parse(&css_text);

        // Imagens referenciadas.
        let mut images = HashMap::new();
        for node_id in doc.query_selector_all("img") {
            if let Some(src) = doc
                .node(node_id)
                .and_then(|n| n.element())
                .and_then(|el| el.attr("src"))
                .map(str::to_string)
            {
                if let Some(bytes) = decode_data_uri(&src) {
                    images.insert(node_id, bytes);
                } else if !src.starts_with("data:") {
                    if let Some(bytes) = resource(&src) {
                        images.insert(node_id, bytes);
                    }
                }
            }
        }

        // Vídeos referenciados (<video src> ou <source> filho) e
        // posters: pré-baixados pelo mesmo `resource` same-host
        // das imagens; a mutação `videoSrc` do shim consome daqui
        // (sem rede) ou cai p/ o handler de rede do host.
        let mut preloaded_videos: HashMap<NodeId, (String, Vec<u8>)> = HashMap::new();
        for node_id in doc.query_selector_all("video") {
            let Some(el) = doc.node(node_id).and_then(|n| n.element()) else {
                continue;
            };
            if let Some(poster) = el.attr("poster").map(str::to_string) {
                if let Some(bytes) = decode_data_uri(&poster) {
                    images.insert(node_id, bytes);
                } else if !poster.starts_with("data:") {
                    if let Some(bytes) = resource(&poster) {
                        images.insert(node_id, bytes);
                    }
                }
            }
            let mut src = el.attr("src").map(str::to_string);
            if src.is_none() {
                if let Some(node) = doc.node(node_id) {
                    for child in &node.children {
                        let Some(child_el) = doc.node(*child).and_then(|n| n.element()) else {
                            continue;
                        };
                        if child_el.tag != "source" {
                            continue;
                        }
                        let ty = child_el.attr("type").unwrap_or_default();
                        if ty.is_empty() || ty.contains("video/mp4") {
                            src = child_el.attr("src").map(str::to_string);
                            break;
                        }
                    }
                }
            }
            if let Some(src) = src {
                if let Some(bytes) = decode_data_uri(&src) {
                    preloaded_videos.insert(node_id, (src, bytes));
                } else if !src.starts_with("data:") && !src.starts_with("blob:") {
                    if let Some(bytes) = resource(&src) {
                        preloaded_videos.insert(node_id, (src, bytes));
                    }
                }
            }
        }

        // Valores iniciais dos inputs.
        let mut values = HashMap::new();
        for node_id in doc.query_selector_all("input") {
            let value = doc
                .node(node_id)
                .and_then(|n| n.element())
                .and_then(|el| el.attr("value"))
                .unwrap_or_default()
                .to_string();
            values.insert(node_id, value);
        }
        for node_id in doc.query_selector_all("textarea") {
            values.insert(node_id, doc.text_content(node_id));
        }

        let theme = theme_vars(init);
        let viewport_height = if options.viewport_height > 0.0 {
            options.viewport_height
        } else if init.viewport_height > 0.0 {
            init.viewport_height as f32
        } else {
            700.0
        };
        let media = MediaContext {
            width: viewport_width,
            height: viewport_height,
            color_scheme: init.color_scheme.clone(),
            reduced_motion: options.reduced_motion,
        };
        let base_styles = compute_styles_with_media(&doc, &sheet, &theme, &media);
        let styles = base_styles.clone();
        let layout = layout(&doc, &styles, viewport_width);
        let storage = options.storage.unwrap_or_default();

        // Origem/IndexedDB/Worker/WebAudio do host (antes de qualquer
        // script da página enxergar os globais).
        let origin = options
            .origin
            .as_deref()
            .and_then(|raw| Origin::parse(raw).ok())
            .map(|origin| origin.as_str().to_string());
        let indexed_db: SharedIndexedDb = match options.indexed_db {
            Some(shared) => shared,
            None => {
                // Sem origem do host: namespace placeholder,
                // memória da sessão (nunca persiste).
                let namespace = match origin.as_deref().and_then(|raw| Origin::parse(raw).ok()) {
                    Some(origin) => origin,
                    None => Origin::parse("https://miniapp.invalid")
                        .map_err(|e| MiniAppError(e.to_string()))?,
                };
                IndexedDb::in_memory(namespace).into_shared()
            }
        };
        let mut worker_manager =
            WorkerManager::new(MAX_WORKERS).with_indexed_db(Arc::clone(&indexed_db));
        if let Some(origin) = &origin {
            worker_manager = worker_manager.with_origin(origin.clone());
        }
        // Fetch same-host compartilhado Worker + loader de módulos
        // da página (mesma política/tetos do host).
        let shared_fetch = options
            .worker_fetch
            .map(|fetch| Arc::new(Mutex::new(fetch)));
        if let Some(fetch) = &shared_fetch {
            worker_manager = worker_manager.with_shared_fetch(Arc::clone(fetch));
        }
        let worker_manager = worker_manager.into_shared();
        let cookie_jar = options.cookie_jar.unwrap_or_else(shared_cookie_jar);
        let platform_host: Rc<RefCell<Box<dyn PlatformHost>>> = Rc::new(RefCell::new(
            options
                .platform_host
                .unwrap_or_else(|| Box::new(UnsupportedPlatform)),
        ));
        let webgl_contexts: Rc<RefCell<HashMap<i64, GlContext>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let webgl_sync_host: Rc<RefCell<Option<Box<dyn SyncGlHost>>>> =
            Rc::new(RefCell::new(options.webgl_sync_host));
        let port_registry: SharedPortRegistry = Rc::new(RefCell::new(PortRegistry::new()));
        let audio_rate = if options.audio_sample_rate == 0 {
            48_000
        } else {
            options.audio_sample_rate
        };
        let audio_graph: SharedGraph = Arc::new(Mutex::new(AudioGraph::new(audio_rate)));

        // Loader de módulos da página: same-host via fetch do host
        // (nunca filesystem do Boa). Sem fetch, importa nada.
        let module_loader = Rc::new(WorkerModuleLoader::new(shared_fetch, origin.clone()));
        let mut runtime = MiniAppRuntime::new_with_module_loader(init, Rc::clone(&module_loader))?;
        let mut script_errors = Vec::new();

        // structuredClone (registry próprio da página) + IndexedDB +
        // WebAssembly nativos, antes do bootstrap DOM e dos scripts.
        if let Err(e) =
            install_structured_clone_with_registry(runtime.context_mut(), &port_registry)
        {
            script_errors.push(format!("structuredClone: {e}"));
        }
        // Main thread: can_block=false (Atomics.wait = TypeError,
        // wait WASM trapa); install também põe
        // crossOriginIsolated=true (SAB/Memory shared reais).
        if let Err(e) = crate::wasm::install_webassembly(runtime.context_mut()) {
            script_errors.push(format!("WebAssembly: {e}"));
            let _ = runtime.eval("globalThis.crossOriginIsolated = true;");
        }
        if let Err(e) = register_page_natives(
            runtime.context_mut(),
            &cookie_jar,
            origin.as_deref(),
            &platform_host,
            &webgl_contexts,
            &webgl_sync_host,
        ) {
            script_errors.push(format!("nativos da página: {e}"));
        }
        if let Err(e) = install_indexed_db(runtime.context_mut(), Arc::clone(&indexed_db)) {
            script_errors.push(format!("indexedDB: {e}"));
        }

        // DOM mínimo em JS antes dos scripts da página.
        let local_snapshot = storage.snapshot("local");
        if let Err(e) = runtime.eval(&dom_bootstrap_js(
            &doc,
            &values,
            &local_snapshot,
            &media,
            origin.as_deref(),
        )) {
            script_errors.push(format!("DOM bootstrap: {e}"));
        }

        // Worker depois do DOM (o shim captura URL/Blob do dom_extra
        // p/ Blob URL) e antes dos scripts da página.
        if let Err(e) = install_worker_globals_with_registry(
            runtime.context_mut(),
            Rc::clone(&worker_manager),
            &port_registry,
        ) {
            script_errors.push(format!("Worker: {e}"));
        }
        // WebAudio + WebGL: shims gravam mutações (kind audio/webgl)
        // drenadas no sync, igual ao canvas 2D.
        let audio_bootstrap = format!(
            "var __audio_sample_rate = {audio_rate};\nvar __audio_now = 0;\n{WEBAUDIO_JS_SHIM}\n             __dom_all().forEach(function (el) {{                if (el.tagName === 'AUDIO' && !el._mediaNode) __audio_enhance(el); }});"
        );
        if let Err(e) = runtime.eval(&audio_bootstrap) {
            script_errors.push(format!("WebAudio bootstrap: {e}"));
        }
        if let Err(e) = runtime.eval(WEBGL_JS_SHIM) {
            script_errors.push(format!("WebGL bootstrap: {e}"));
        }
        // <video>: shim + enhance dos elementos do HTML (src do
        // HTML vira mutação videoSrc drenada no sync inicial;
        // createElement("video") passa pelo dom_extra).
        let video_bootstrap = format!(
            "{VIDEO_JS_SHIM}\n__dom_all().forEach(function (el) {{                if (el.tagName === 'VIDEO') __video_enhance(el); }});"
        );
        if let Err(e) = runtime.eval(&video_bootstrap) {
            script_errors.push(format!("Video bootstrap: {e}"));
        }

        // Scripts: externos do mesmo host + inline, em ordem de
        // documento. O telegram-web-app.js oficial é substituído
        // pela nossa ponte (já injetada pelo runtime).
        let mut module_scripts: Vec<(String, String)> = Vec::new();
        for node_id in doc.query_selector_all("script") {
            let Some(el) = doc.node(node_id).and_then(|n| n.element()) else {
                continue;
            };
            let is_module = el
                .attr("type")
                .map(|t| t.eq_ignore_ascii_case("module"))
                .unwrap_or(false);
            let src = el.attr("src").map(str::to_string);
            let code = match src {
                Some(src) => {
                    if src.contains("telegram-web-app") {
                        continue; // a ponte já é nossa
                    }
                    match resource(&src) {
                        Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                        None => continue,
                    }
                }
                None => doc.text_content(node_id),
            };
            if code.trim().is_empty() {
                continue;
            }
            if is_module {
                // Módulo é diferido (spec): roda depois dos clássicos,
                // antes do DOMContentLoaded. Href = src (identidade
                // p/ imports relativos) ou caminho sintético na raiz
                // da origem p/ inline (imports relativos da raiz).
                let href = el
                    .attr("src")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("/__inline_module_{node_id}.js"));
                module_scripts.push((code, href));
                continue;
            }
            if let Err(e) = runtime.eval(&code) {
                script_errors.push(format!("script: {e}"));
            }
        }
        for (code, href) in module_scripts {
            if let Err(e) = eval_page_module(&mut runtime, &module_loader, &code, &href) {
                script_errors.push(format!("script module: {e}"));
            }
        }
        // DOMContentLoaded / load p/ quem espera.
        let _ = runtime.eval(
            "if (typeof __dom_fire === 'function') { __dom_fire('DOMContentLoaded'); __dom_fire('load'); }",
        );

        let (net_tx, net_rx, net_blocking) = match options.network {
            Some(handler) if options.network_blocking => (None, None, Some(handler)),
            Some(mut handler) => {
                let (job_tx, job_rx) = std::sync::mpsc::channel::<NetJob>();
                let (res_tx, res_rx) = std::sync::mpsc::channel::<NetResult>();
                std::thread::spawn(move || {
                    while let Ok(job) = job_rx.recv() {
                        let result = handler(&job.request, job.credentials);
                        if res_tx.send(NetResult { id: job.id, result }).is_err() {
                            break;
                        }
                    }
                });
                (Some(job_tx), Some(res_rx), None)
            }
            None => (None, None, None),
        };
        let mut app = MiniApp {
            doc,
            sheet,
            theme,
            base_styles,
            styles,
            layout,
            last_rects_hash: 0,
            runtime,
            media,
            color_scheme: init.color_scheme.clone(),
            init_theme: init.theme_params.clone(),
            canvas_scenes: HashMap::new(),
            canvas_version: 0,
            webgl_contexts,
            webgl_js_nodes: HashMap::new(),
            webgl_sync_host,
            audio_graph,
            audio_host_rendering: false,
            audio_analysers: HashSet::new(),
            audio_media: HashSet::new(),
            audio_compressors: HashSet::new(),
            pending_worklet_modules: HashMap::new(),
            last_tick_ms: None,
            ws_hub: {
                let mut hub = WsHub::new();
                hub.set_cookie_jar(Arc::clone(&cookie_jar));
                hub
            },
            ws_js_to_hub: HashMap::new(),
            ws_hub_to_js: HashMap::new(),
            sse_hub: {
                let mut hub = SseHub::new();
                hub.set_cookie_jar(Arc::clone(&cookie_jar));
                hub
            },
            sse_js_to_hub: HashMap::new(),
            sse_hub_to_js: HashMap::new(),
            clipboard: ClipboardQueue::new(),
            document_focused: true,
            port_registry,
            cookie_jar,
            platform_host,
            biometric: BiometricManager::new(),
            sensors: HashMap::new(),
            host_commands: VecDeque::new(),
            secure_tombstones: HashSet::new(),
            origin,
            worker_manager,
            pending_audio_src: HashMap::new(),
            next_audio_request: -2_000_000,
            videos: HashMap::new(),
            video_audio_nodes: HashMap::new(),
            next_video_audio_node: 0x6000_0000,
            pending_video_src: HashMap::new(),
            pending_video_poster: HashMap::new(),
            preloaded_videos,
            video_want_play: HashSet::new(),
            video_pending_ctl: HashMap::new(),
            video_js_queue: Vec::new(),
            storage,
            net_tx,
            net_rx,
            net_blocking,
            temp_nodes: HashMap::new(),
            next_synthetic: 1_000_000,
            pending_images: HashMap::new(),
            secondary_button: SecondaryButtonState::default(),
            settings_button: SettingsButtonState::default(),
            is_fullscreen: false,
            fullscreen_request: None,
            orientation_locked: false,
            now_ms: 0,
            anim_epoch_ms: None,
            transitions: HashMap::new(),
            anim_applied: false,
            values,
            images,
            title,
            viewport_width,
            viewport_height,
            main_button: MainButtonState::default(),
            back_button: BackButtonState::default(),
            expanded: init.is_expanded,
            closed: false,
            header_color: None,
            background_color: None,
            script_errors,
        };
        app.sync();
        Ok(app)
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn doc(&self) -> &Document {
        &self.doc
    }

    pub fn styles(&self) -> &[ComputedStyle] {
        &self.styles
    }

    pub fn layout(&self) -> &LayoutResult {
        &self.layout
    }

    pub fn value_of(&self, node: NodeId) -> &str {
        self.values.get(&node).map(String::as_str).unwrap_or("")
    }

    pub fn image_of(&self, node: NodeId) -> Option<&[u8]> {
        self.images.get(&node).map(Vec::as_slice)
    }

    pub fn secondary_button(&self) -> &SecondaryButtonState {
        &self.secondary_button
    }
    pub fn settings_button(&self) -> &SettingsButtonState {
        &self.settings_button
    }
    pub fn is_fullscreen(&self) -> bool {
        self.is_fullscreen
    }
    pub fn orientation_locked(&self) -> bool {
        self.orientation_locked
    }
    pub fn canvas_scene(&self, node: NodeId) -> Option<&CanvasScene> {
        self.canvas_scenes.get(&node)
    }
    /// Origem da página que o host passou (se válida).
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }
    /// Grafo WebAudio compartilhado: o host liga a borda cpal
    /// (`webaudio::start_cpal_output`) nele e avisa com
    /// [`MiniApp::set_audio_host_rendering`].
    pub fn audio_graph(&self) -> SharedGraph {
        Arc::clone(&self.audio_graph)
    }
    /// `true` = a callback cpal do host renderiza o grafo;
    /// `false` = o motor renderiza offline no tick (relógio e
    /// eventos avançam, sem som — host sem device).
    pub fn set_audio_host_rendering(&mut self, rendering: bool) {
        self.audio_host_rendering = rendering;
    }
    /// Ducking do WebAudio quando entra/sai chamada de voz.
    pub fn set_call_active(&mut self, active: bool) {
        if let Ok(mut graph) = self.audio_graph.lock() {
            graph.set_call_active(active);
        }
    }
    pub fn audio_current_time(&self) -> f64 {
        self.audio_graph
            .lock()
            .map(|graph| graph.current_time())
            .unwrap_or(0.0)
    }
    /// Pedidos `clipboard.writeText` aguardando o host.
    pub fn clipboard_pending(&self) -> usize {
        self.clipboard.pending_count()
    }
    /// Pedidos `clipboard.readText`/`read` aguardando o host.
    pub fn clipboard_read_pending(&self) -> usize {
        self.clipboard.pending_read_count()
    }
    /// Frame do host (legado, só escrita): copia os textos
    /// pendentes de verdade (`ctx.copy_text` na egui) e
    /// resolve/rejeita as Promises. Leituras ficam pendentes até
    /// [`MiniApp::pump_clipboard_host`] (ou rejeitam no `close`).
    pub fn pump_clipboard(&mut self, copy_text: impl FnMut(String)) -> Vec<BridgeAction> {
        let outcomes = self.clipboard.pump(copy_text);
        for outcome in outcomes {
            self.resolve_clipboard(outcome.id, outcome.result);
        }
        self.sync()
    }
    /// Frame do host completo: escrita + leitura pelo
    /// [`ClipboardHost`] real (permissão, paste do sistema,
    /// timeout de 60s da fila). `now_ms` é o relógio do host.
    pub fn pump_clipboard_host(
        &mut self,
        host: &mut dyn ClipboardHost,
        now_ms: u64,
    ) -> Vec<BridgeAction> {
        let (writes, reads) = self.clipboard.pump_host(host, now_ms);
        for outcome in writes {
            self.resolve_clipboard(outcome.id, outcome.result);
        }
        for outcome in reads {
            self.resolve_clipboard_read(outcome.id, outcome.result);
        }
        self.sync()
    }
    /// Foco real da janela (gate de leitura de clipboard +
    /// `document.hasFocus()`). Default: focado enquanto aberto.
    pub fn set_document_focused(&mut self, focused: bool) {
        self.document_focused = focused;
        let _ = self.runtime.eval(&format!("__dom_set_focused({focused})"));
    }
    /// Jar de cookies da origem (o mesmo de fetch/WS/SSE/
    /// `document.cookie`): o host pode conferir/compartilhar com
    /// o fetcher se não passou em [`LoadOptions::cookie_jar`].
    pub fn cookie_jar(&self) -> SharedCookieJar {
        Arc::clone(&self.cookie_jar)
    }
    /// Comandos aguardando o host (biometria/sensores/método
    /// custom/restore seguro): drenar a cada frame.
    pub fn take_host_commands(&mut self) -> Vec<MiniAppHostCommand> {
        self.host_commands.drain(..).collect()
    }
    pub fn host_commands_pending(&self) -> usize {
        self.host_commands.len()
    }
    /// Nós canvas com contexto WebGL (p/ o host montar o replay).
    pub fn webgl_nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self.webgl_js_nodes.keys().copied().collect();
        nodes.sort_unstable();
        nodes
    }
    pub fn has_webgl(&self, node: NodeId) -> bool {
        self.webgl_js_nodes.contains_key(&node)
    }
    /// Id JS (`_node`) do canvas WebGL deste nó, se houver: é a
    /// chave do replay no mapa compartilhado síncrono/paint.
    pub fn webgl_js_node(&self, node: NodeId) -> Option<i64> {
        self.webgl_js_nodes.get(&node).copied()
    }
    /// Drena o lote WebGL validado de um canvas p/ replay glow.
    pub fn take_webgl_frame(&mut self, node: NodeId) -> Option<WebGlFrame> {
        let js_node = self.webgl_js_nodes.get(&node).copied()?;
        let (commands, read_pixels, read_pixels_full, width, height, version, frame_version) = {
            let mut contexts = self.webgl_contexts.borrow_mut();
            let context = contexts.get_mut(&js_node)?;
            (
                context.take_pending(),
                context.take_read_pixels_requests(),
                context.take_read_pixels_requests_full(),
                context.width,
                context.height,
                context.version,
                context.frame_version,
            )
        };
        let mut image_source_details: Vec<WebGlImageSource> = Vec::new();
        for command in &commands {
            let (image, width, height, kind) = match command {
                GlCommand::TexImageNode {
                    node: image,
                    width,
                    height,
                    kind,
                    ..
                } => (*image, *width, *height, *kind),
                GlCommand::TexSubImageNode {
                    node: image,
                    width,
                    height,
                    kind,
                    ..
                } => (*image, *width, *height, *kind),
                _ => continue,
            };
            if !image_source_details.iter().any(|d| d.js_node == image) {
                let resolved = if image >= 0 {
                    Some(image as NodeId)
                } else {
                    self.temp_nodes.get(&image).copied()
                };
                image_source_details.push(WebGlImageSource {
                    js_node: image,
                    node: resolved,
                    kind,
                    width,
                    height,
                });
            }
        }
        let image_nodes: Vec<i64> = image_source_details.iter().map(|d| d.js_node).collect();
        let image_sources = image_source_details
            .iter()
            .filter_map(|d| d.node.map(|node| (d.js_node, node)))
            .collect();
        Some(WebGlFrame {
            js_node,
            width,
            height,
            version,
            frame_version,
            commands,
            read_pixels,
            image_nodes,
            image_sources,
            read_pixels_full,
            image_source_details,
        })
    }
    /// Resultados assíncronos do replay WebGL (query/sync/buffer/
    /// readPixels por request) de volta p/ a página. Com
    /// [`LoadOptions::webgl_sync_host`] eles já foram síncronos e
    /// isto fica vazio.
    pub fn deliver_webgl_results(&mut self, node: NodeId, results: GlHostResults) {
        let js_node = self
            .webgl_js_nodes
            .get(&node)
            .copied()
            .unwrap_or(node as i64);
        let mut code = String::new();
        for (id, available, result) in &results.query_results {
            code.push_str(&format!(
                "__webgl_query_result({js_node}, {id}, {available}, {result});"
            ));
        }
        for (id, status) in &results.sync_results {
            code.push_str(&format!("__webgl_sync_result({js_node}, {id}, {status});"));
        }
        for (request, bytes) in &results.buffer_data {
            let literal = Value::String(encode_base64(bytes)).to_string();
            code.push_str(&format!(
                "__webgl_buffer_sub_data({js_node}, {request}, {literal});"
            ));
        }
        for (request, bytes) in &results.read_pixels {
            let literal = Value::String(encode_base64(bytes)).to_string();
            code.push_str(&format!(
                "__webgl_read_pixels_request({js_node}, {request}, {literal});"
            ));
        }
        if !code.is_empty() {
            let _ = self.runtime.eval(&code);
        }
    }
    /// Snapshot assíncrono do `readPixels`: pixels RGBA do FBO de
    /// volta p/ o array que a página passou (preenchido tarde,
    /// declarado — não é o readPixels síncrono do navegador).
    pub fn deliver_webgl_read_pixels(&mut self, node: NodeId, rgba: &[u8]) {
        let js_node = self
            .webgl_js_nodes
            .get(&node)
            .copied()
            .unwrap_or(node as i64);
        let literal = Value::String(encode_base64(rgba)).to_string();
        let _ = self
            .runtime
            .eval(&format!("__webgl_read_pixels({js_node}, {literal})"));
    }
    /// Logs de shader/programa do replay glow de volta p/ a página
    /// (`getShaderInfoLog`/`getProgramInfoLog`).
    pub fn deliver_webgl_logs(
        &mut self,
        node: NodeId,
        shader_logs: &HashMap<u32, String>,
        program_logs: &HashMap<u32, String>,
    ) {
        let js_node = self
            .webgl_js_nodes
            .get(&node)
            .copied()
            .unwrap_or(node as i64);
        let mut code = String::new();
        for (id, log) in shader_logs {
            let literal = Value::String(log.clone()).to_string();
            code.push_str(&format!("__webgl_shader_log({js_node}, {id}, {literal});"));
        }
        for (id, log) in program_logs {
            let literal = Value::String(log.clone()).to_string();
            code.push_str(&format!("__webgl_program_log({js_node}, {id}, {literal});"));
        }
        if !code.is_empty() {
            let _ = self.runtime.eval(&code);
        }
    }
    /// Sockets/fontes/workers vivos (diagnóstico e testes).
    pub fn ws_active(&mut self) -> usize {
        self.ws_hub.active_count()
    }
    pub fn sse_active(&mut self) -> usize {
        self.sse_hub.active_count()
    }
    pub fn worker_active(&self) -> usize {
        self.worker_manager.borrow().active_count()
    }
    /// Fecha o mini app: WS/SSE fecham, Workers terminam, clipboard
    /// pendente rejeita, grafo de áudio fecha. Idempotente; o host
    /// chama ao fechar a janela (e o `Drop` garante os hubs).
    pub fn close(&mut self) {
        let outcomes = self.clipboard.fail_all(ClipboardError::Cancelado);
        for outcome in outcomes {
            self.resolve_clipboard(outcome.id, outcome.result);
        }
        let reads = self
            .clipboard
            .fail_all_reads(ClipboardReadError::Cancelado, None);
        for outcome in reads {
            self.resolve_clipboard_read(outcome.id, outcome.result);
        }
        self.host_commands.clear();
        self.videos.clear();
        self.video_audio_nodes.clear();
        self.pending_video_src.clear();
        self.pending_video_poster.clear();
        self.preloaded_videos.clear();
        self.video_want_play.clear();
        self.video_pending_ctl.clear();
        self.video_js_queue.clear();
        self.shutdown_hubs();
        self.closed = true;
    }
    fn resolve_clipboard_read(&mut self, id: u64, result: Result<String, ClipboardReadError>) {
        let code = match &result {
            Ok(text) => {
                let literal = Value::String(text.clone()).to_string();
                format!("__clipboard_resolve({id}, true, '', '', {literal})")
            }
            Err(error) => {
                let name_literal =
                    Value::String(error.dom_exception_name().to_string()).to_string();
                let message_literal = Value::String(error.to_string()).to_string();
                format!("__clipboard_resolve({id}, false, {name_literal}, {message_literal})")
            }
        };
        let _ = self.runtime.eval(&code);
    }
    /// Resultado de `invokeCustomMethod` vindo do servidor do bot.
    pub fn deliver_custom_method_result(
        &mut self,
        callback_id: Option<u64>,
        result: Result<Value, String>,
    ) -> Vec<BridgeAction> {
        let (error, value) = match result {
            Ok(value) => (None, Some(value)),
            Err(error) => (Some(error), None),
        };
        let _ = self.runtime.dispatch(&BridgeEvent::CustomMethodInvoked {
            callback_id,
            error,
            result: value,
        });
        self.sync()
    }
    /// Info biométrica atualizada (após init/requestAccess do host).
    pub fn deliver_biometry_info(
        &mut self,
        info: BiometricInfo,
        callback_id: Option<u64>,
    ) -> Vec<BridgeAction> {
        let event = self.biometric.on_info_received(info);
        self.dispatch_platform(event, callback_id);
        self.sync()
    }
    /// Resultado do prompt biométrico do host.
    pub fn deliver_biometry_auth_result(
        &mut self,
        authorized: bool,
        token: Option<String>,
        callback_id: Option<u64>,
    ) -> Vec<BridgeAction> {
        let event = self.biometric.on_auth_result(authorized, token.as_deref());
        self.dispatch_platform(event, callback_id);
        self.sync()
    }
    /// Resultado de `updateToken` no Keystore do host.
    pub fn deliver_biometry_token_result(
        &mut self,
        status: TokenUpdateStatus,
        callback_id: Option<u64>,
    ) -> Vec<BridgeAction> {
        let event = self.biometric.on_token_updated(status);
        self.dispatch_platform(event, callback_id);
        self.sync()
    }
    /// Host confirmou (ou recusou) o registro do sensor.
    pub fn deliver_sensor_started(
        &mut self,
        kind: SensorKind,
        ok: bool,
        callback_id: Option<u64>,
    ) -> Vec<BridgeAction> {
        if ok {
            let name = format!("{}_started", kind.event_prefix());
            let _ = self.runtime.dispatch(&BridgeEvent::Platform {
                name,
                payload: json!({}),
                callback_id,
            });
        } else if let Some(session) = self.sensors.get_mut(&kind) {
            let event = session.start(false, None, false);
            self.dispatch_platform(event, callback_id);
        }
        self.sync()
    }
    /// Leitura do hardware (throttle/NaN filtrados pela sessão).
    pub fn deliver_sensor_reading(
        &mut self,
        kind: SensorKind,
        reading: SensorReading,
        now_ms: u64,
    ) -> Vec<BridgeAction> {
        if let Some(session) = self.sensors.get_mut(&kind) {
            if let Some(event) = session.on_reading(reading, now_ms) {
                self.dispatch_platform(event, None);
            }
        }
        self.sync()
    }
    /// Restore do SecureStorage: só restaura com consentimento do
    /// usuário + valor recuperável do host; sem isso, erro honesto.
    pub fn deliver_secure_storage_restore(
        &mut self,
        key: &str,
        callback_id: Option<u64>,
        consented: bool,
        recovered: Option<String>,
    ) -> Vec<BridgeAction> {
        let event = if !self.secure_tombstones.contains(key) {
            storage_error_event(callback_id, "NOT_FOUND")
        } else if !consented {
            storage_error_event(callback_id, "RESTORE_DECLINED")
        } else if let Some(value) = recovered {
            let current = self.storage.snapshot("secure");
            match secure_check_set(current.len(), current.contains_key(key)) {
                Ok(()) => {
                    let operation = crate::bridge::StorageOperation::Set {
                        items: vec![(key.to_string(), value.clone())],
                    };
                    match self
                        .storage
                        .execute(crate::bridge::StorageNamespace::Secure, &operation)
                    {
                        Ok(_) => {
                            self.secure_tombstones.remove(key);
                            BridgeEvent::StorageResult {
                                callback_id,
                                error: None,
                                values: Some(
                                    [(key.to_string(), Some(value))].into_iter().collect(),
                                ),
                                keys: None,
                                can_restore: Some(false),
                            }
                        }
                        Err(error) => storage_error_event(callback_id, &error),
                    }
                }
                Err(error) => storage_error_event(callback_id, error.as_str()),
            }
        } else {
            storage_error_event(callback_id, "NOT_FOUND")
        };
        let _ = self.runtime.dispatch(&event);
        self.sync()
    }
    fn dispatch_platform(
        &mut self,
        event: crate::platform::PlatformEvent,
        callback_id: Option<u64>,
    ) {
        let (name, payload) = platform_event_parts(&event);
        let _ = self.runtime.dispatch(&BridgeEvent::Platform {
            name,
            payload,
            callback_id,
        });
    }
    fn shutdown_hubs(&mut self) {
        self.ws_hub.close_all();
        self.sse_hub.close_all();
        self.worker_manager.borrow_mut().terminate_all();
        if let Ok(mut graph) = self.audio_graph.lock() {
            graph.close();
        }
    }
    fn resolve_clipboard(&mut self, id: u64, result: Result<(), ClipboardError>) {
        let (ok, name, message) = match &result {
            Ok(()) => (true, "", String::new()),
            Err(error) => {
                let name = match error {
                    ClipboardError::NaoSuportado(_) => "NotSupportedError",
                    ClipboardError::GrandeDemais { .. } | ClipboardError::FilaCheia => {
                        "QuotaExceededError"
                    }
                    ClipboardError::Cancelado => "AbortError",
                };
                (false, name, error.to_string())
            }
        };
        let name_literal = Value::String(name.to_string()).to_string();
        let message_literal = Value::String(message).to_string();
        let _ = self.runtime.eval(&format!(
            "__clipboard_resolve({id}, {ok}, {name_literal}, {message_literal})"
        ));
    }
    pub fn storage_is_persistent(&self) -> bool {
        self.storage.is_persistent()
    }
    /// Pedido de fullscreen pendente p/ a UI executar (egui viewport).
    pub fn take_fullscreen_request(&mut self) -> Option<bool> {
        self.fullscreen_request.take()
    }
    /// A UI confirma o estado real de fullscreen; dispara o evento JS.
    pub fn set_fullscreen(&mut self, is_fullscreen: bool) -> Vec<BridgeAction> {
        if is_fullscreen != self.is_fullscreen {
            self.is_fullscreen = is_fullscreen;
            let _ = self
                .runtime
                .dispatch(&BridgeEvent::FullscreenChanged { is_fullscreen });
        }
        self.sync()
    }
    pub fn fullscreen_failed(&mut self, error: &str) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::FullscreenFailed {
            error: error.to_string(),
        });
        self.sync()
    }
    /// Anexa storage persistente depois da carga (mescla: arquivo vence
    /// nos conflitos? Não — memória da sessão vence, arquivo preenche).
    /// Limite declarado: scripts que já leram na carga não releem.
    pub fn attach_storage(&mut self, mut storage: WebAppStorage) {
        for namespace in ["cloud", "device", "secure", "local"] {
            for (key, value) in self.storage.snapshot(namespace) {
                storage.set_internal(namespace, &key, Some(&value));
            }
        }
        self.storage = storage;
    }
    /// Troca o esquema de cor (tema do cliente mudou).
    pub fn set_color_scheme(&mut self, scheme: &str, theme_params: ThemeParams) {
        if scheme != "light" && scheme != "dark" {
            return;
        }
        self.color_scheme = scheme.to_string();
        self.init_theme = theme_params;
        let init_like = WebAppInit {
            color_scheme: scheme.to_string(),
            theme_params: self.init_theme.clone(),
            ..WebAppInit::default()
        };
        self.theme = theme_vars(&init_like);
        self.media.color_scheme = scheme.to_string();
        let _ = self.runtime.dispatch(&BridgeEvent::ThemeChanged {
            color_scheme: scheme.to_string(),
            theme_params: self.init_theme.clone(),
        });
        self.recompute_styles();
        let _ = self.runtime.eval(&format!(
            "__dom_set_media({}, {}, {})",
            self.viewport_width,
            self.viewport_height,
            json!(scheme)
        ));
    }

    pub fn set_viewport_width(&mut self, width: f32) {
        self.set_viewport(width, self.viewport_height);
    }

    /// Muda a viewport: `@media` reavalia, layout recalcula, JS recebe
    /// `viewportChanged` + `resize` + matchMedia atualizado.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        if (width - self.viewport_width).abs() <= 0.5
            && (height - self.viewport_height).abs() <= 0.5
        {
            return;
        }
        self.viewport_width = width;
        self.viewport_height = height;
        self.media.width = width;
        self.media.height = height;
        self.recompute_styles();
        let _ = self.runtime.dispatch(&BridgeEvent::ViewportChanged {
            height: f64::from(height),
            stable_height: f64::from(height),
            is_expanded: self.expanded,
            is_state_stable: true,
        });
        let _ = self.runtime.eval(&format!(
            "__dom_set_media({}, {}, {})",
            width,
            height,
            json!(self.color_scheme)
        ));
    }

    /// Clique/tecla da UI num elemento: dispara listeners JS e
    /// sincroniza mutações + ações da ponte.
    pub fn dispatch_dom_event(
        &mut self,
        node: NodeId,
        event_type: &str,
        value: Option<&str>,
    ) -> Vec<BridgeAction> {
        if let Some(v) = value {
            self.values.insert(node, v.to_string());
        }
        let call = format!(
            "__dom_dispatch({}, {}, {})",
            node,
            json!(event_type),
            match value {
                Some(v) => json!(v).to_string(),
                None => "null".to_string(),
            }
        );
        if let Err(e) = self.runtime.eval(&call) {
            self.script_errors.push(format!("evento {event_type}: {e}"));
        }
        self.sync()
    }

    /// Clique com coordenadas relativas ao elemento (canvas/jogos).
    pub fn dispatch_pointer_event(
        &mut self,
        node: NodeId,
        event_type: &str,
        offset_x: f32,
        offset_y: f32,
    ) -> Vec<BridgeAction> {
        let call = format!(
            "__dom_dispatch({}, {}, null, {}, {})",
            node,
            json!(event_type),
            offset_x,
            offset_y
        );
        if let Err(e) = self.runtime.eval(&call) {
            self.script_errors.push(format!("evento {event_type}: {e}"));
        }
        self.sync()
    }

    /// Clique no MainButton/BackButton desenhados pela UI.
    pub fn press_main_button(&mut self) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::MainButtonClicked);
        self.sync()
    }

    pub fn press_back_button(&mut self) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::BackButtonClicked);
        self.sync()
    }

    pub fn press_secondary_button(&mut self) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::SecondaryButtonClicked);
        self.sync()
    }

    pub fn press_settings_button(&mut self) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::SettingsButtonClicked);
        self.sync()
    }

    /// Resposta da UI a showAlert/showConfirm/showPopup.
    pub fn resolve_popup(
        &mut self,
        callback_id: Option<u64>,
        button_id: Option<&str>,
    ) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::PopupClosed {
            callback_id,
            button_id: button_id.map(str::to_string),
        });
        self.sync()
    }

    pub fn resolve_confirm(&mut self, callback_id: Option<u64>, ok: bool) -> Vec<BridgeAction> {
        let _ = self.runtime.dispatch(&BridgeEvent::ConfirmClosed {
            callback_id,
            confirmed: ok,
        });
        self.sync()
    }

    /// Relógio do motor: timers, rAF, animações/transições CSS e
    /// resultados de rede. Chamar a cada frame (ms monotônico).
    pub fn tick(&mut self, now_ms: u64) -> Vec<BridgeAction> {
        self.now_ms = now_ms;
        if self.anim_epoch_ms.is_none() {
            self.anim_epoch_ms = Some(now_ms);
        }
        // Sem borda cpal do host, o grafo renderiza offline pelo
        // tempo decorrido (teto 250 ms/frame): currentTime,
        // onended e <audio> avançam sem device.
        if !self.audio_host_rendering {
            if let Some(last) = self.last_tick_ms {
                let elapsed = now_ms.saturating_sub(last).min(250);
                if elapsed > 0 {
                    if let Ok(mut graph) = self.audio_graph.lock() {
                        if graph.state() == ContextState::Running {
                            let frames = (u64::from(graph.sample_rate()) * elapsed / 1000) as usize;
                            let mut scratch = vec![0.0f32; 8192 * 2];
                            let mut remaining = frames;
                            while remaining > 0 {
                                let chunk = remaining.min(8192);
                                graph.render(&mut scratch[..chunk * 2]);
                                remaining -= chunk;
                            }
                        }
                    }
                }
            }
        }
        let elapsed_ms = self
            .last_tick_ms
            .map(|last| now_ms.saturating_sub(last).min(250))
            .unwrap_or(0);
        self.last_tick_ms = Some(now_ms);
        let _ = self.runtime.eval(&format!("__dom_tick({now_ms})"));
        let mut actions = self.sync();
        // <video>: relógio de reprodução pelo tick do host (teto
        // 250 ms igual ao áudio offline); frame corrente avança
        // com orçamento de decode por tick (ver video.rs).
        if elapsed_ms > 0 && !self.videos.is_empty() {
            let dt = elapsed_ms as f64 / 1000.0;
            let nodes: Vec<NodeId> = self.videos.keys().copied().collect();
            for node in nodes {
                let events = match self.videos.get_mut(&node) {
                    Some(player) => player.advance(dt),
                    None => Vec::new(),
                };
                if !events.is_empty() {
                    if events.contains(&VideoEvent::Ended) {
                        self.sync_video_audio(node, "pause", None);
                    }
                    self.queue_video_state(node, &events, None);
                }
                // Correção de drift A/V: se o relógio do grafo
                // (cpal/offline) fugiu do relógio do vídeo, realinha
                // o áudio (seek barato no buffer já decodificado).
                if let (Some(media_node), Some(player)) = (
                    self.video_audio_nodes.get(&node).copied(),
                    self.videos.get(&node),
                ) {
                    if !player.paused() {
                        let audio_time = self
                            .audio_graph
                            .lock()
                            .ok()
                            .and_then(|graph| graph.media_state(media_node))
                            .map(|(time, _, _, _)| time);
                        if let Some(audio_time) = audio_time {
                            if (audio_time - player.current_time()).abs() > 0.3 {
                                let target = player.current_time();
                                self.sync_video_audio(node, "seek", Some(target));
                            }
                        }
                    }
                }
            }
            self.flush_video_js();
            // Handlers de timeupdate/ended podem ter gravado
            // mutações (ex.: texImage2D no rAF seguinte já vê o
            // frame novo; play() no ended entra no próximo sync).
            actions.extend(self.sync());
        }
        self.push_audio_snapshots();
        self.refresh_animated_styles();
        actions
    }

    /// Snapshots de analyser + estado de `<audio>` p/ o JS (só
    /// quando existem nós; chamado no tick, não em todo sync).
    fn push_audio_snapshots(&mut self) {
        if self.audio_analysers.is_empty()
            && self.audio_media.is_empty()
            && self.audio_compressors.is_empty()
        {
            return;
        }
        let mut code = String::new();
        if let Ok(mut graph) = self.audio_graph.lock() {
            for node in &self.audio_analysers {
                if let Some(snapshot) = graph.analyser_snapshot(*node) {
                    let payload = json!({
                        "frequencyBytes": snapshot.frequency_bytes,
                        "frequencyDb": snapshot.frequency_db,
                        "timeDomain": snapshot.time_domain,
                    })
                    .to_string();
                    let literal = Value::String(payload).to_string();
                    code.push_str(&format!("__audio_snapshot({node}, {literal});"));
                }
            }
            for node in &self.audio_media {
                if let Some((time, duration, playing, ended)) = graph.media_state(*node) {
                    code.push_str(&format!(
                        "__audio_media_state({node}, {time}, {duration}, {playing}, {ended});"
                    ));
                }
            }
            for node in &self.audio_compressors {
                if let Some(reduction) = graph.compressor_reduction(*node) {
                    code.push_str(&format!("__audio_reduction({node}, {reduction});"));
                }
            }
        }
        if !code.is_empty() {
            let _ = self.runtime.eval(&code);
        }
    }

    /// Espera resultados de rede pendentes (testes/host síncrono).
    pub fn pump_network_blocking(&mut self, timeout: std::time::Duration) -> Vec<BridgeAction> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let actions = self.sync();
            if self.pending_images.is_empty() && std::time::Instant::now() >= deadline {
                return actions;
            }
            // Sem canal assíncrono, sync já resolveu tudo.
            if self.net_rx.is_none() {
                return actions;
            }
            if std::time::Instant::now() >= deadline {
                return actions;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Aplica mutações DOM pendentes e ações da ponte; devolve as
    /// ações que a UI/host precisa executar (sendData, alertas,
    /// abrir link, fechar…).
    pub fn sync(&mut self) -> Vec<BridgeAction> {
        let mut external = Vec::new();
        // Loop até aquietar: storage/rede respondem e o JS pode
        // encadear outra chamada (teto de iterações anti-loop).
        for _ in 0..16 {
            self.apply_dom_mutations();
            let net_progress = self.drain_network();
            let extras_progress = self.drain_page_extras();
            let actions = self.runtime.take_actions();
            let mut progressed = net_progress || extras_progress;
            for action in actions {
                match action {
                    BridgeAction::SetMainButton(state) => self.main_button = state,
                    BridgeAction::SetBackButton(state) => self.back_button = state,
                    BridgeAction::SetSecondaryButton(state) => self.secondary_button = state,
                    BridgeAction::SetSettingsButton(state) => self.settings_button = state,
                    BridgeAction::Expand => self.expanded = true,
                    BridgeAction::Close => {
                        // Fecha hubs/workers/áudio/clipboard junto.
                        self.close();
                        external.push(BridgeAction::Close);
                    }
                    BridgeAction::SetHeaderColor(c) => self.header_color = Some(c),
                    BridgeAction::SetBackgroundColor(c) => self.background_color = Some(c),
                    BridgeAction::SetBottomBarColor(_) => {}
                    BridgeAction::Ready => {}
                    BridgeAction::RequestFullscreen => {
                        if self.is_fullscreen {
                            let _ = self.runtime.dispatch(&BridgeEvent::FullscreenFailed {
                                error: "ALREADY_FULLSCREEN".to_string(),
                            });
                        } else {
                            self.fullscreen_request = Some(true);
                        }
                        progressed = true;
                    }
                    BridgeAction::ExitFullscreen => {
                        if self.is_fullscreen {
                            self.fullscreen_request = Some(false);
                        } else {
                            let _ = self.runtime.dispatch(&BridgeEvent::FullscreenFailed {
                                error: "NOT_FULLSCREEN".to_string(),
                            });
                        }
                        progressed = true;
                    }
                    BridgeAction::LockOrientation => self.orientation_locked = true,
                    BridgeAction::UnlockOrientation => self.orientation_locked = false,
                    BridgeAction::Storage {
                        namespace,
                        operation,
                        callback_id,
                    } => {
                        let event = self.execute_storage(namespace, &operation, callback_id);
                        let _ = self.runtime.dispatch(&event);
                        progressed = true;
                    }
                    BridgeAction::SecureStorageRestore { key, callback_id } => {
                        if self.secure_tombstones.contains(&key) {
                            self.host_commands.push_back(
                                MiniAppHostCommand::SecureStorageRestore { key, callback_id },
                            );
                        } else {
                            let event = storage_error_event(callback_id, "NOT_FOUND");
                            let _ = self.runtime.dispatch(&event);
                        }
                        progressed = true;
                    }
                    BridgeAction::InvokeCustomMethod {
                        method,
                        params,
                        callback_id,
                    } => {
                        self.host_commands
                            .push_back(MiniAppHostCommand::InvokeCustomMethod {
                                method,
                                params,
                                callback_id,
                            });
                        progressed = true;
                    }
                    BridgeAction::BiometryInit { callback_id } => {
                        let info = self.platform_host.borrow_mut().biometric_info();
                        let event = self.biometric.on_info_received(info);
                        self.dispatch_platform(event, callback_id);
                        progressed = true;
                    }
                    BridgeAction::BiometryRequestAccess {
                        reason,
                        callback_id,
                    } => {
                        match self.biometric.begin_request_access(reason.as_deref()) {
                            Ok(reason) => self.host_commands.push_back(
                                MiniAppHostCommand::BiometryRequestAccess {
                                    reason,
                                    callback_id,
                                },
                            ),
                            Err(_) => self.dispatch_platform_failure(callback_id),
                        }
                        progressed = true;
                    }
                    BridgeAction::BiometryAuthenticate {
                        reason,
                        callback_id,
                    } => {
                        match self.biometric.begin_authenticate(reason.as_deref()) {
                            Ok(reason) => self.host_commands.push_back(
                                MiniAppHostCommand::BiometryAuthenticate {
                                    reason,
                                    callback_id,
                                },
                            ),
                            Err(_) => {
                                let event = self.biometric.on_auth_result(false, None);
                                self.dispatch_platform(event, callback_id);
                            }
                        }
                        progressed = true;
                    }
                    BridgeAction::BiometryUpdateToken { token, callback_id } => {
                        match self.biometric.begin_update_token(&token) {
                            Ok(()) => self.host_commands.push_back(
                                MiniAppHostCommand::BiometryUpdateToken { token, callback_id },
                            ),
                            Err(_) => {
                                let event =
                                    self.biometric.on_token_updated(TokenUpdateStatus::Failed);
                                self.dispatch_platform(event, callback_id);
                            }
                        }
                        progressed = true;
                    }
                    BridgeAction::BiometryOpenSettings => {
                        self.host_commands
                            .push_back(MiniAppHostCommand::BiometryOpenSettings);
                        progressed = true;
                    }
                    BridgeAction::SensorStart {
                        kind,
                        refresh_rate,
                        need_absolute,
                        callback_id,
                    } => {
                        let Some(kind) = parse_sensor_kind(&kind) else {
                            self.dispatch_platform_failure(callback_id);
                            progressed = true;
                            continue;
                        };
                        let refresh = refresh_rate.unwrap_or(1000);
                        let has = self.platform_host.borrow_mut().has_sensor(kind);
                        let session = self
                            .sensors
                            .entry(kind)
                            .or_insert_with(|| SensorSession::new(kind));
                        let event = session.start(has, Some(refresh), need_absolute);
                        if has {
                            // Started só depois da confirmação do host
                            // (deliver_sensor_started): não finge HW.
                            self.host_commands
                                .push_back(MiniAppHostCommand::SensorStart {
                                    kind,
                                    refresh_rate: refresh,
                                    need_absolute,
                                    plan: android_sensor_plan(kind, refresh, need_absolute),
                                    callback_id,
                                });
                        } else {
                            self.dispatch_platform(event, callback_id);
                        }
                        progressed = true;
                    }
                    BridgeAction::SensorStop { kind, callback_id } => {
                        let Some(kind) = parse_sensor_kind(&kind) else {
                            self.dispatch_platform_failure(callback_id);
                            progressed = true;
                            continue;
                        };
                        if let Some(session) = self.sensors.get_mut(&kind) {
                            let event = session.stop();
                            self.dispatch_platform(event, callback_id);
                        } else {
                            self.dispatch_platform_failure(callback_id);
                        }
                        self.host_commands
                            .push_back(MiniAppHostCommand::SensorStop { kind });
                        progressed = true;
                    }
                    BridgeAction::HapticImpact(style) => {
                        // Vibra aqui se o host tem vibrador; a ação
                        // também vai p/ fora (UI pode tocar som etc.)
                        // — host que vibrar por conta própria deve
                        // ignorar a ação p/ não vibrar duas vezes.
                        let style_name = match style {
                            crate::bridge::HapticImpact::Light => "light",
                            crate::bridge::HapticImpact::Medium => "medium",
                            crate::bridge::HapticImpact::Heavy => "heavy",
                            crate::bridge::HapticImpact::Rigid => "rigid",
                            crate::bridge::HapticImpact::Soft => "soft",
                        };
                        if let Some(plan) = crate::platform::haptic_waveform("impact", style_name) {
                            let _ = self.platform_host.borrow_mut().vibrate(&plan);
                        }
                        external.push(BridgeAction::HapticImpact(style));
                    }
                    BridgeAction::HapticSelectionChanged => {
                        if let Some(plan) = crate::platform::haptic_waveform("selection_change", "")
                        {
                            let _ = self.platform_host.borrow_mut().vibrate(&plan);
                        }
                        external.push(BridgeAction::HapticSelectionChanged);
                    }
                    BridgeAction::HapticNotification(kind) => {
                        let style_name = match kind {
                            crate::bridge::HapticNotification::Error => "error",
                            crate::bridge::HapticNotification::Success => "success",
                            crate::bridge::HapticNotification::Warning => "warning",
                        };
                        if let Some(plan) =
                            crate::platform::haptic_waveform("notification", style_name)
                        {
                            let _ = self.platform_host.borrow_mut().vibrate(&plan);
                        }
                        external.push(BridgeAction::HapticNotification(kind));
                    }
                    other => external.push(other),
                }
            }
            if !progressed {
                break;
            }
        }
        self.push_layout_rects();
        external
    }

    fn dispatch_platform_failure(&mut self, callback_id: Option<u64>) {
        let _ = self.runtime.dispatch(&BridgeEvent::Platform {
            name: "platform_failed".to_string(),
            payload: json!({ "error": "UNSUPPORTED" }),
            callback_id,
        });
    }

    /// Storage com as quotas oficiais por namespace (Device 5 MiB,
    /// Secure 10 itens) e tombstones do Secure (canRestore).
    /// CloudStorage é o namespace local cifrado/memória do motor
    /// (declarado: não sincroniza com o servidor do Telegram;
    /// método custom vai pelo host).
    fn execute_storage(
        &mut self,
        namespace: crate::bridge::StorageNamespace,
        operation: &crate::bridge::StorageOperation,
        callback_id: Option<u64>,
    ) -> BridgeEvent {
        use crate::bridge::{StorageNamespace, StorageOperation};
        // Quotas antes de gravar (lote inteiro ou nada).
        if let StorageOperation::Set { items } = operation {
            match namespace {
                StorageNamespace::Device => {
                    let mut simulated = self.storage.snapshot("device");
                    for (key, value) in items {
                        let quota = DeviceStorageQuota::from_map(&simulated);
                        if let Err(error) = quota.check_set(&simulated, key, Some(value.as_str())) {
                            return storage_error_event(callback_id, error.as_str());
                        }
                        simulated.insert(key.clone(), value.clone());
                    }
                }
                StorageNamespace::Secure => {
                    let current = self.storage.snapshot("secure");
                    let mut count = current.len();
                    for (key, _) in items {
                        let exists = current.contains_key(key);
                        if let Err(error) = secure_check_set(count, exists) {
                            return storage_error_event(callback_id, error.as_str());
                        }
                        if !exists {
                            count += 1;
                        }
                    }
                }
                StorageNamespace::Cloud => {}
            }
        }
        // Tombstones: remove/clear de chave existente marca;
        // set limpa a marca.
        if namespace == StorageNamespace::Secure {
            match operation {
                StorageOperation::Remove { keys } => {
                    let current = self.storage.snapshot("secure");
                    for key in keys {
                        if current.contains_key(key) {
                            self.secure_tombstones.insert(key.clone());
                        }
                    }
                }
                StorageOperation::Clear => {
                    for key in self.storage.snapshot("secure").keys() {
                        self.secure_tombstones.insert(key.clone());
                    }
                }
                StorageOperation::Set { items } => {
                    for (key, _) in items {
                        self.secure_tombstones.remove(key);
                    }
                }
                _ => {}
            }
        }
        match self.storage.execute(namespace, operation) {
            Ok(outcome) => {
                let can_restore = if namespace == StorageNamespace::Secure {
                    if let StorageOperation::Get { keys } = operation {
                        if keys.len() == 1 {
                            let key = &keys[0];
                            let present = outcome
                                .values
                                .as_ref()
                                .and_then(|values| values.get(key))
                                .map(|value| value.is_some())
                                .unwrap_or(false);
                            Some(!present && self.secure_tombstones.contains(key))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                BridgeEvent::StorageResult {
                    callback_id,
                    error: None,
                    values: outcome.values,
                    keys: outcome.keys,
                    can_restore,
                }
            }
            Err(error) => storage_error_event(callback_id, &error),
        }
    }

    /// Entrega retângulos de layout ao JS (getBoundingClientRect).
    fn push_layout_rects(&mut self) {
        // Só empurra quando o layout mudou: serializar todos os
        // rects + eval a cada sync (3x/frame) era custo idle puro.
        use std::fmt::Write as _;
        let mut hash = 0xcbf29ce484222325u64;
        for layout_box in self.layout.iter() {
            for v in [
                layout_box.node as u64,
                u64::from(layout_box.rect.x.to_bits()),
                u64::from(layout_box.rect.y.to_bits()),
                u64::from(layout_box.rect.w.to_bits()),
                u64::from(layout_box.rect.h.to_bits()),
            ] {
                hash ^= v;
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        if hash == self.last_rects_hash {
            return;
        }
        self.last_rects_hash = hash;
        let mut payload = String::with_capacity(self.layout.boxes.len() * 32);
        payload.push('{');
        for (i, layout_box) in self.layout.iter().enumerate() {
            if i > 0 {
                payload.push(',');
            }
            let _ = write!(
                payload,
                "\"{}\":[{},{},{},{}]",
                layout_box.node,
                layout_box.rect.x,
                layout_box.rect.y,
                layout_box.rect.w,
                layout_box.rect.h
            );
        }
        payload.push('}');
        let literal = Value::String(payload).to_string();
        let _ = self.runtime.eval(&format!("__dom_set_rects({literal})"));
    }

    /// Drena pedidos fetch/XHR do JS e resultados da thread de rede.
    /// Devolve true se algo foi resolvido (JS pode encadear).
    fn drain_network(&mut self) -> bool {
        let mut progressed = false;
        // Pedidos novos do JS.
        if let Ok(Some(raw)) = self.runtime.eval("__net_take()") {
            let raw = strip_js_string(&raw);
            if let Ok(requests) = serde_json::from_str::<Vec<Value>>(raw) {
                for req in requests.into_iter().take(64) {
                    let id = req.get("id").and_then(Value::as_i64).unwrap_or(0);
                    let request = PageRequest {
                        method: req
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET")
                            .to_string(),
                        url: req
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        headers: req
                            .get("headers")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|pair| {
                                        let pair = pair.as_array()?;
                                        Some((
                                            pair.first()?.as_str()?.to_string(),
                                            pair.get(1)?.as_str()?.to_string(),
                                        ))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        body: req
                            .get("bodyBase64")
                            .and_then(Value::as_str)
                            .and_then(decode_base64)
                            .or_else(|| {
                                req.get("body")
                                    .and_then(Value::as_str)
                                    .map(|b| b.as_bytes().to_vec())
                            }),
                    };
                    let credentials = req
                        .get("credentials")
                        .and_then(Value::as_str)
                        .and_then(CredentialsMode::parse)
                        .unwrap_or(CredentialsMode::SameOrigin);
                    self.submit_network(id, request, credentials);
                    progressed = true;
                }
            }
        }
        // Resultados assíncronos prontos.
        let mut results = Vec::new();
        if let Some(rx) = &self.net_rx {
            while let Ok(result) = rx.try_recv() {
                results.push(result);
            }
        }
        for result in results {
            self.resolve_network(result);
            progressed = true;
        }
        progressed
    }

    /// Drena filas WS/SSE/clipboard do JS, eventos dos hubs,
    /// eventos de Worker e eventos/relógio do WebAudio.
    /// Devolve true se algo foi entregue (JS pode encadear).
    fn drain_page_extras(&mut self) -> bool {
        let mut progressed = false;
        progressed |= self.drain_ws_requests();
        progressed |= self.drain_sse_requests();
        progressed |= self.drain_clipboard_requests();
        // Eventos WS -> JS.
        for event in self.ws_hub.poll_events() {
            progressed = true;
            match event {
                WsEvent::Open { id, protocol } => {
                    if let Some(js) = self.ws_hub_to_js.get(&id).copied() {
                        self.dispatch_ws(json!({
                            "id": js, "type": "open", "protocol": protocol,
                            "bufferedAmount": self.ws_hub.buffered_amount(id),
                        }));
                    }
                }
                WsEvent::Message { id, data } => {
                    if let Some(js) = self.ws_hub_to_js.get(&id).copied() {
                        let payload = match data {
                            WsData::Text(text) => json!({
                                "id": js, "type": "message", "data": text,
                                "bufferedAmount": self.ws_hub.buffered_amount(id),
                            }),
                            WsData::Binary(bytes) => json!({
                                "id": js, "type": "message",
                                "dataBase64": encode_base64(&bytes),
                                "bufferedAmount": self.ws_hub.buffered_amount(id),
                            }),
                        };
                        self.dispatch_ws(payload);
                    }
                }
                WsEvent::Error { id, message } => {
                    if let Some(js) = self.ws_hub_to_js.get(&id).copied() {
                        self.dispatch_ws(json!({
                            "id": js, "type": "error", "message": message,
                        }));
                    }
                }
                WsEvent::Close {
                    id,
                    code,
                    reason,
                    was_clean,
                } => {
                    if let Some(js) = self.ws_hub_to_js.remove(&id) {
                        self.ws_js_to_hub.remove(&js);
                        self.dispatch_ws(json!({
                            "id": js, "type": "close", "code": code,
                            "reason": reason, "wasClean": was_clean,
                        }));
                    }
                }
            }
        }
        // Eventos SSE -> JS.
        for event in self.sse_hub.poll_events() {
            progressed = true;
            match event {
                SseEvent::Open { id } => {
                    if let Some(js) = self.sse_hub_to_js.get(&id).copied() {
                        self.dispatch_sse(json!({ "id": js, "type": "open" }));
                    }
                }
                SseEvent::Message {
                    id,
                    event_type,
                    data,
                    last_event_id,
                } => {
                    if let Some(js) = self.sse_hub_to_js.get(&id).copied() {
                        self.dispatch_sse(json!({
                            "id": js, "type": "message",
                            "eventType": event_type, "data": data,
                            "lastEventId": last_event_id,
                        }));
                    }
                }
                SseEvent::Error {
                    id,
                    message,
                    will_reconnect,
                } => {
                    if let Some(js) = self.sse_hub_to_js.get(&id).copied() {
                        self.dispatch_sse(json!({
                            "id": js, "type": "error", "message": message,
                            "willReconnect": will_reconnect,
                        }));
                    }
                }
                SseEvent::Closed { id } => {
                    if let Some(js) = self.sse_hub_to_js.remove(&id) {
                        self.sse_js_to_hub.remove(&js);
                        self.dispatch_sse(json!({ "id": js, "type": "closed" }));
                    }
                }
            }
        }
        // Eventos de Worker -> página (structured clone de verdade).
        let worker_events = self.worker_manager.borrow_mut().poll_events();
        for (id, event) in worker_events {
            progressed = true;
            if let Err(e) = self.runtime.deliver_worker_event(id, &event) {
                if self.script_errors.len() < 100 {
                    self.script_errors.push(format!("worker evento: {e}"));
                }
            }
        }
        // MessagePorts da página (MessageChannel/postMessage entre
        // frames da própria página): poll a cada sync/tick.
        match poll_message_ports(self.runtime.context_mut(), &self.port_registry) {
            Ok(delivered) if delivered > 0 => {
                progressed = true;
                let _ = self.runtime.run_jobs();
            }
            Ok(_) => {}
            Err(e) => {
                if self.script_errors.len() < 100 {
                    self.script_errors.push(format!("message port: {e}"));
                }
            }
        }
        // WebAudio: relógio + onended/ended + aux do AudioWorklet.
        let (now, audio_events, aux_events) = match self.audio_graph.lock() {
            Ok(mut graph) => (
                graph.current_time(),
                graph.take_events(),
                graph.take_aux_events(),
            ),
            Err(_) => (0.0, Vec::new(), Vec::new()),
        };
        let mut code = format!("__audio_now = {now};");
        for event in &audio_events {
            match event {
                AudioEvent::NodeEnded { node } | AudioEvent::MediaEnded { node } => {
                    progressed = true;
                    code.push_str(&format!("__audio_event({node}, 'ended');"));
                }
                AudioEvent::StateChanged { .. } => {}
            }
        }
        for event in &aux_events {
            progressed = true;
            match event {
                AudioAuxEvent::WorkletMessage { node, data_json } => {
                    let literal = Value::String(data_json.clone()).to_string();
                    code.push_str(&format!("__audio_worklet_message({node}, {literal});"));
                }
                AudioAuxEvent::WorkletError { node, message } => {
                    let literal = Value::String(message.clone()).to_string();
                    code.push_str(&format!("__audio_worklet_error({node}, {literal});"));
                }
                AudioAuxEvent::WorkletModuleLoaded {
                    module_id,
                    ok,
                    error,
                } => {
                    let literal = Value::String(error.clone()).to_string();
                    code.push_str(&format!(
                        "__audio_worklet_module({module_id}, {ok}, {literal});"
                    ));
                }
            }
        }
        let _ = self.runtime.eval(&code);
        progressed
    }

    fn dispatch_ws(&mut self, payload: Value) {
        let literal = Value::String(payload.to_string()).to_string();
        let _ = self.runtime.eval(&format!("__ws_dispatch({literal})"));
    }

    fn dispatch_sse(&mut self, payload: Value) {
        let literal = Value::String(payload.to_string()).to_string();
        let _ = self.runtime.eval(&format!("__sse_dispatch({literal})"));
    }

    fn take_js_queue(&mut self, call: &str) -> Vec<Value> {
        let Ok(Some(raw)) = self.runtime.eval(call) else {
            return Vec::new();
        };
        let raw = strip_js_string(&raw);
        serde_json::from_str::<Vec<Value>>(raw).unwrap_or_default()
    }

    fn drain_ws_requests(&mut self) -> bool {
        let requests = self.take_js_queue("__ws_take()");
        if requests.is_empty() {
            return false;
        }
        for req in requests.into_iter().take(256) {
            let js_id = req.get("id").and_then(Value::as_i64).unwrap_or(0);
            match req.get("op").and_then(Value::as_str).unwrap_or_default() {
                "open" => {
                    let url = req
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let protocols: Vec<String> = req
                        .get("protocols")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    match self.ws_hub.open(&url, &protocols, self.origin.as_deref()) {
                        Ok(hub_id) => {
                            self.ws_js_to_hub.insert(js_id, hub_id);
                            self.ws_hub_to_js.insert(hub_id, js_id);
                        }
                        Err(e) => {
                            // Recusa síncrona do hub vira error+close
                            // (o construtor JS já retornou).
                            self.dispatch_ws(json!({
                                "id": js_id, "type": "error",
                                "message": e.to_string(),
                            }));
                            self.dispatch_ws(json!({
                                "id": js_id, "type": "close", "code": 1006,
                                "reason": "", "wasClean": false,
                            }));
                        }
                    }
                }
                "sendText" => {
                    if let Some(hub_id) = self.ws_js_to_hub.get(&js_id).copied() {
                        let text = req.get("text").and_then(Value::as_str).unwrap_or_default();
                        if let Err(e) = self.ws_hub.send_text(hub_id, text) {
                            self.dispatch_ws(json!({
                                "id": js_id, "type": "error",
                                "message": e.to_string(),
                            }));
                        }
                    }
                }
                "sendBinary" => {
                    if let Some(hub_id) = self.ws_js_to_hub.get(&js_id).copied() {
                        let bytes = req
                            .get("dataBase64")
                            .and_then(Value::as_str)
                            .and_then(decode_base64)
                            .unwrap_or_default();
                        if let Err(e) = self.ws_hub.send_binary(hub_id, &bytes) {
                            self.dispatch_ws(json!({
                                "id": js_id, "type": "error",
                                "message": e.to_string(),
                            }));
                        }
                    }
                }
                "close" => {
                    if let Some(hub_id) = self.ws_js_to_hub.get(&js_id).copied() {
                        let code = req.get("code").and_then(Value::as_u64).unwrap_or(1000) as u16;
                        let reason = req
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let _ = self.ws_hub.close(hub_id, code, reason);
                    }
                }
                _ => {}
            }
        }
        // bufferedAmount honesto de volta p/ o JS.
        let mut code = String::new();
        for (js_id, hub_id) in &self.ws_js_to_hub {
            code.push_str(&format!(
                "__ws_set_buffered({js_id}, {});",
                self.ws_hub.buffered_amount(*hub_id)
            ));
        }
        if !code.is_empty() {
            let _ = self.runtime.eval(&code);
        }
        true
    }

    fn drain_sse_requests(&mut self) -> bool {
        let requests = self.take_js_queue("__sse_take()");
        if requests.is_empty() {
            return false;
        }
        for req in requests.into_iter().take(64) {
            let js_id = req.get("id").and_then(Value::as_i64).unwrap_or(0);
            match req.get("op").and_then(Value::as_str).unwrap_or_default() {
                "open" => {
                    let url = req
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let with_credentials = req
                        .get("withCredentials")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    match self.sse_hub.open_with_credentials(
                        &url,
                        self.origin.as_deref(),
                        with_credentials,
                    ) {
                        Ok(hub_id) => {
                            self.sse_js_to_hub.insert(js_id, hub_id);
                            self.sse_hub_to_js.insert(hub_id, js_id);
                        }
                        Err(e) => {
                            self.dispatch_sse(json!({
                                "id": js_id, "type": "error",
                                "message": e.to_string(),
                                "willReconnect": false,
                            }));
                            self.dispatch_sse(json!({
                                "id": js_id, "type": "closed",
                            }));
                        }
                    }
                }
                "close" => {
                    if let Some(hub_id) = self.sse_js_to_hub.remove(&js_id) {
                        self.sse_hub_to_js.remove(&hub_id);
                        self.sse_hub.close(hub_id);
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn drain_clipboard_requests(&mut self) -> bool {
        let requests = self.take_js_queue("__clipboard_take()");
        if requests.is_empty() {
            return false;
        }
        for req in requests.into_iter().take(64) {
            let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
            match req.get("op").and_then(Value::as_str).unwrap_or("write") {
                "read" => {
                    let context = ClipboardAccessContext {
                        // Contexto seguro: origem https (ou página
                        // local sem origem, tratada como segura).
                        secure_context: self
                            .origin
                            .as_deref()
                            .map(|origin| origin.starts_with("https://"))
                            .unwrap_or(true),
                        document_focused: self.document_focused
                            && req.get("focused").and_then(Value::as_bool).unwrap_or(true),
                        user_activation: req
                            .get("userActivation")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    };
                    if let Err(e) = self.clipboard.request_read(id, context) {
                        self.resolve_clipboard_read(id, Err(e));
                    }
                }
                _ => {
                    let text = req.get("text").and_then(Value::as_str).unwrap_or_default();
                    // Erro de fila/teto rejeita já; sucesso só no pump.
                    if let Err(e) = self.clipboard.request_write(id, text) {
                        self.resolve_clipboard(id, Err(e));
                    }
                }
            }
        }
        true
    }

    fn submit_network(&mut self, id: i64, request: PageRequest, credentials: CredentialsMode) {
        if let Some(handler) = &mut self.net_blocking {
            let result = handler(&request, credentials);
            self.resolve_network(NetResult { id, result });
        } else if let Some(tx) = &self.net_tx {
            if tx
                .send(NetJob {
                    id,
                    request,
                    credentials,
                })
                .is_err()
            {
                self.resolve_network(NetResult {
                    id,
                    result: Err("thread de rede encerrada".to_string()),
                });
            }
        } else {
            self.resolve_network(NetResult {
                id,
                result: Err("fetch sem handler de rede: o host não passou \
                             origem/fetcher do mini app"
                    .to_string()),
            });
        }
    }

    fn resolve_network(&mut self, result: NetResult) {
        // audioWorklet.addModule(url): código p/ o grafo ou erro JS.
        if let Some(module_id) = self.pending_worklet_modules.remove(&result.id) {
            match &result.result {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    let code = String::from_utf8_lossy(&resp.body).into_owned();
                    self.apply_worklet_module(module_id, &code);
                }
                Ok(resp) => {
                    let literal =
                        Value::String(format!("addModule: HTTP {}", resp.status)).to_string();
                    let _ = self.runtime.eval(&format!(
                        "__audio_worklet_module({module_id}, false, {literal})"
                    ));
                }
                Err(error) => {
                    let literal = Value::String(error.clone()).to_string();
                    let _ = self.runtime.eval(&format!(
                        "__audio_worklet_module({module_id}, false, {literal})"
                    ));
                }
            }
            return;
        }
        // <audio src> interno: decodifica e liga no nó de mídia.
        if let Some(media_node) = self.pending_audio_src.remove(&result.id) {
            let loaded = match &result.result {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    self.load_audio_bytes(media_node, &resp.body)
                }
                _ => None,
            };
            match loaded {
                Some(duration) => {
                    let _ = self
                        .runtime
                        .eval(&format!("__audio_media_loaded({media_node}, {duration})"));
                }
                None => {
                    let _ = self.runtime.eval(&format!(
                        "var __el = __audio_media[{media_node}];                          if (__el) __el._fire('error');"
                    ));
                }
            }
            return;
        }
        // <video src> interno: demux/decode e eventos p/ o JS.
        if let Some(node) = self.pending_video_src.remove(&result.id) {
            match &result.result {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    self.load_video_bytes(node, resp.body.clone());
                }
                Ok(resp) => {
                    self.queue_video_error(node, &format!("vídeo: HTTP {}", resp.status));
                }
                Err(e) => {
                    let message = e.clone();
                    self.queue_video_error(node, &message);
                }
            }
            self.flush_video_js();
            return;
        }
        if let Some(node) = self.pending_video_poster.remove(&result.id) {
            if let Ok(resp) = &result.result {
                if (200..300).contains(&resp.status) {
                    self.images.insert(node, resp.body.clone());
                }
            }
            return;
        }
        // Imagem dinâmica interna (new Image()): guarda bytes, avisa JS.
        if let Some(temp_id) = self.pending_images.remove(&result.id) {
            let ok = match &result.result {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    let synthetic = self.synthetic_node(temp_id);
                    self.images.insert(synthetic, resp.body.clone());
                    true
                }
                _ => false,
            };
            let _ = self
                .runtime
                .eval(&format!("__dom_img_loaded({temp_id}, {ok})"));
            return;
        }
        let payload = match &result.result {
            Ok(resp) => json!({
                "ok": true, "status": resp.status, "statusText": resp.status_text,
                "headers": resp.headers, "url": resp.url,
                "bodyBase64": encode_base64(&resp.body),
            }),
            Err(e) => json!({ "ok": false, "error": e }),
        };
        let literal = Value::String(payload.to_string()).to_string();
        let _ = self
            .runtime
            .eval(&format!("__net_resolve({}, {literal})", result.id));
    }

    /// `audioWorklet.addModule(url)` (mutação do shim): blob: do
    /// registro compartilhado resolve local; http(s) vai pela rede
    /// do host same-origin (credentials same-origin).
    fn request_worklet_module(&mut self, value: &str) {
        let Ok(parsed) = serde_json::from_str::<Value>(value) else {
            return;
        };
        let module_id = parsed.get("id").and_then(Value::as_u64).unwrap_or(0);
        let url = parsed
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if url.starts_with("blob:") {
            let literal = Value::String(url.clone()).to_string();
            let code = self
                .runtime
                .eval(&format!("__blob_url_text({literal})"))
                .ok()
                .flatten()
                .map(|raw| strip_js_string(&raw).to_string());
            match code {
                Some(code) if code != "null" => self.apply_worklet_module(module_id, &code),
                _ => {
                    let _ = self.runtime.eval(&format!(
                        "__audio_worklet_module({module_id}, false, 'Blob URL desconhecida')"
                    ));
                }
            }
            return;
        }
        let request_id = self.next_audio_request;
        self.next_audio_request -= 1;
        self.pending_worklet_modules.insert(request_id, module_id);
        self.submit_network(
            request_id,
            PageRequest {
                method: "GET".to_string(),
                url,
                headers: Vec::new(),
                body: None,
            },
            CredentialsMode::SameOrigin,
        );
    }

    fn apply_worklet_module(&mut self, module_id: u64, code: &str) {
        let batch = json!([{
            "op": "workletModule",
            "moduleId": module_id,
            "code": code,
        }])
        .to_string();
        if let Ok(mut graph) = self.audio_graph.lock() {
            graph.apply_json(&batch);
        }
        // O aux event WorkletModuleLoaded confirma no próximo drain.
    }

    /// Frame corrente decodificado de um `<video>` (o host sobe
    /// p/ textura WebGL / pinta no canvas e no elemento).
    pub fn video_frame(&self, node: NodeId) -> Option<&VideoFrame> {
        self.videos.get(&node).and_then(|p| p.current_frame())
    }
    /// Versão do frame corrente (muda a cada frame apresentado;
    /// o host usa p/ invalidar a textura egui).
    pub fn video_frame_version(&self, node: NodeId) -> u64 {
        self.videos.get(&node).map_or(0, |p| p.frame_version())
    }
    pub fn video_state(&self, node: NodeId) -> Option<VideoState> {
        self.videos.get(&node).map(|p| p.state())
    }
    pub fn has_video(&self, node: NodeId) -> bool {
        self.videos.contains_key(&node)
    }
    pub fn video_nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self.videos.keys().copied().collect();
        nodes.sort_unstable();
        nodes
    }

    /// Enfileira `__video_state(node, json)` p/ o JS (drenado no
    /// fim do sync/tick; handlers podem gravar mutações novas).
    fn queue_video_state(&mut self, node: NodeId, events: &[VideoEvent], error: Option<&str>) {
        let js_node = self.js_node_of(node);
        let payload = match self.videos.get(&node) {
            Some(player) => {
                let state = player.state();
                json!({
                    "currentTime": state.current_time,
                    "duration": state.duration,
                    "paused": state.paused,
                    "ended": state.ended,
                    "readyState": state.ready_state,
                    "videoWidth": state.video_width,
                    "videoHeight": state.video_height,
                    "frameVersion": state.frame_version,
                    "presentedFrames": state.presented_frames,
                    "events": events.iter().map(|e| e.as_str()).collect::<Vec<_>>(),
                    "error": error.or_else(|| player.error()),
                })
            }
            None => json!({
                "currentTime": 0, "duration": null, "paused": true,
                "ended": false, "readyState": 0, "videoWidth": 0,
                "videoHeight": 0, "frameVersion": 0, "presentedFrames": 0,
                "events": events.iter().map(|e| e.as_str()).collect::<Vec<_>>(),
                "error": error,
            }),
        };
        let literal = Value::String(payload.to_string()).to_string();
        self.video_js_queue
            .push(format!("__video_state({js_node}, {literal});"));
    }

    fn flush_video_js(&mut self) {
        if self.video_js_queue.is_empty() {
            return;
        }
        let code = std::mem::take(&mut self.video_js_queue).join("\n");
        let _ = self.runtime.eval(&code);
    }

    /// Id JS do elemento (temporário negativo p/ createElement
    /// ainda não anexado; senão o nó do motor).
    fn js_node_of(&self, node: NodeId) -> i64 {
        self.temp_nodes
            .iter()
            .find(|(_, real)| **real == node)
            .map(|(temp, _)| *temp)
            .unwrap_or(node as i64)
    }

    /// Carrega bytes MP4 num `<video>`: player + áudio AAC no
    /// grafo WebAudio + eventos loaded*/canplay p/ o JS.
    fn load_video_bytes(&mut self, node: NodeId, bytes: Vec<u8>) {
        // Tetos da página: nº de vídeos e bytes totais em memória.
        const MAX_VIDEOS: usize = 4;
        const MAX_TOTAL_VIDEO_BYTES: usize = 64 * 1024 * 1024;
        if !self.videos.contains_key(&node) && self.videos.len() >= MAX_VIDEOS {
            self.queue_video_error(node, "vídeos demais na página (limite 4)");
            return;
        }
        let total: usize = self
            .videos
            .iter()
            .filter(|(id, _)| **id != node)
            .map(|(_, p)| p.input_bytes())
            .sum();
        if total + bytes.len() > MAX_TOTAL_VIDEO_BYTES {
            self.queue_video_error(node, "vídeos da página acima do teto de memória");
            return;
        }
        match VideoPlayer::load(bytes) {
            Ok(mut player) => {
                // Áudio: nó de mídia reservado ligado no destination.
                if let Some(audio) = player.take_audio() {
                    let media_node = self.video_audio_node(node);
                    let buffer_id = 0x8000_0000u32 | media_node;
                    if let Ok(mut graph) = self.audio_graph.lock() {
                        if let Some(data) =
                            crate::webaudio::AudioBufferData::new(audio.sample_rate, audio.channels)
                        {
                            graph.insert_buffer(buffer_id, data);
                        }
                        let command = json!({ "commands": [
                            { "op": "setBuffer", "node": media_node, "buffer": buffer_id },
                            { "op": "setLoop", "node": media_node, "loop": player.loop_() },
                            { "op": "media", "node": media_node, "action": "volume",
                              "value": if player.muted() { 0.0 } else { player.volume() } },
                        ]})
                        .to_string();
                        graph.apply_json(&command);
                    }
                }
                self.videos.insert(node, player);
                // loadedmetadata/loadeddata/canplay/canplaythrough:
                // o load já demuxou e decodificou o primeiro frame.
                self.queue_video_state(node, &[], None);
                let js_node = self.js_node_of(node);
                self.video_js_queue.push(format!(
                    "var __v = __video_elements[{js_node}]; if (__v) {{ \
                     __v._fire('loadedmetadata'); __v._fire('loadeddata'); \
                     __v._fire('canplay'); __v._fire('canplaythrough'); \
                     __v._fire('durationchange'); __v._fire('resize'); }}"
                ));
                if let Some(pending) = self.video_pending_ctl.remove(&node) {
                    for (action, value) in pending {
                        self.apply_video_ctl(node, &action, value.as_ref());
                    }
                }
                if self.video_want_play.remove(&node) {
                    self.apply_video_ctl(node, "play", None);
                }
            }
            Err(e) => {
                self.videos.remove(&node);
                self.queue_video_error(node, &e);
            }
        }
    }

    fn queue_video_error(&mut self, node: NodeId, message: &str) {
        self.queue_video_state(node, &[], Some(message));
        let js_node = self.js_node_of(node);
        self.video_js_queue.push(format!(
            "var __v = __video_elements[{js_node}]; if (__v) __v._fire('error');"
        ));
    }

    /// Nó de mídia do grafo p/ o áudio do vídeo (cria+conecta na
    /// primeira vez).
    fn video_audio_node(&mut self, node: NodeId) -> u32 {
        if let Some(existing) = self.video_audio_nodes.get(&node) {
            return *existing;
        }
        let media_node = self.next_video_audio_node;
        self.next_video_audio_node += 1;
        self.video_audio_nodes.insert(node, media_node);
        if let Ok(mut graph) = self.audio_graph.lock() {
            let command = json!({ "commands": [
                { "op": "create", "node": media_node, "kind": "media" },
                { "op": "connect", "from": media_node, "to": 0 },
            ]})
            .to_string();
            graph.apply_json(&command);
        }
        media_node
    }

    /// Espelha play/pause/seek/rate/volume/loop no nó de áudio.
    fn sync_video_audio(&mut self, node: NodeId, action: &str, value: Option<f64>) {
        let Some(media_node) = self.video_audio_nodes.get(&node).copied() else {
            return;
        };
        let Some(player) = self.videos.get(&node) else {
            return;
        };
        let commands = match action {
            "play" => json!([
                { "op": "media", "node": media_node, "action": "seek",
                  "value": player.current_time() },
                { "op": "media", "node": media_node, "action": "play" },
            ]),
            "pause" => json!([
                { "op": "media", "node": media_node, "action": "pause" },
            ]),
            "seek" => json!([
                { "op": "media", "node": media_node, "action": "seek",
                  "value": value.unwrap_or_else(|| player.current_time()) },
            ]),
            "rate" => json!([
                { "op": "media", "node": media_node, "action": "rate",
                  "value": player.playback_rate() },
            ]),
            "volume" | "muted" => json!([
                { "op": "media", "node": media_node, "action": "volume",
                  "value": if player.muted() { 0.0 } else { player.volume() } },
            ]),
            "loop" => json!([
                { "op": "setLoop", "node": media_node, "loop": player.loop_() },
            ]),
            _ => return,
        };
        if let Ok(mut graph) = self.audio_graph.lock() {
            graph.apply_json(&json!({ "commands": commands }).to_string());
        }
    }

    /// Controle do elemento vindo do shim (`videoCtl`).
    fn apply_video_ctl(&mut self, node: NodeId, action: &str, value: Option<&Value>) {
        let num = value.and_then(Value::as_f64);
        let flag = value.and_then(Value::as_bool);
        if !self.videos.contains_key(&node) {
            // Antes do load (rede assíncrona): play vira want-play,
            // o resto fica pendente e reaplica quando carregar —
            // loop/muted do HTML não se perdem.
            if action == "play" {
                self.video_want_play.insert(node);
            } else if action == "pause" {
                self.video_want_play.remove(&node);
            } else {
                self.video_pending_ctl
                    .entry(node)
                    .or_default()
                    .push((action.to_string(), value.cloned()));
            }
            return;
        }
        let Some(player) = self.videos.get_mut(&node) else {
            return;
        };
        let events = match action {
            "play" => player.play(),
            "pause" => player.pause(),
            "seek" => player.seek(num.unwrap_or(0.0)),
            "rate" => player.set_rate(num.unwrap_or(1.0)),
            "volume" => player.set_volume(num.unwrap_or(1.0)),
            "muted" => player.set_muted(flag.unwrap_or(false)),
            "loop" => {
                player.set_loop(flag.unwrap_or(false));
                Vec::new()
            }
            _ => Vec::new(),
        };
        self.sync_video_audio(node, action, num);
        if !events.is_empty() || action == "seek" {
            self.queue_video_state(node, &events, None);
        }
    }

    /// `videoSrc` do shim: data:/blob:/preload/rede do host.
    fn request_video_src(&mut self, node: NodeId, src: &str) {
        if src.is_empty() {
            self.videos.remove(&node);
            self.video_want_play.remove(&node);
            self.sync_video_audio(node, "pause", None);
            return;
        }
        // Preload do HTML (resource same-host) vence a rede.
        if let Some((preloaded_src, bytes)) = self.preloaded_videos.remove(&node) {
            if preloaded_src == src {
                self.load_video_bytes(node, bytes);
                return;
            }
        }
        if let Some(bytes) = decode_data_uri(src) {
            self.load_video_bytes(node, bytes);
            return;
        }
        if src.starts_with("blob:") {
            let literal = Value::String(src.to_string()).to_string();
            let bytes = self
                .runtime
                .eval(&format!("__video_blob_b64({literal})"))
                .ok()
                .flatten()
                .and_then(|raw| {
                    let raw = strip_js_string(&raw);
                    if raw == "null" {
                        None
                    } else {
                        decode_base64(raw)
                    }
                });
            match bytes {
                Some(bytes) => self.load_video_bytes(node, bytes),
                None => self.queue_video_error(node, "Blob URL de vídeo desconhecida/grande"),
            }
            return;
        }
        let request_id = self.next_audio_request;
        self.next_audio_request -= 1;
        self.pending_video_src.insert(request_id, node);
        self.submit_network(
            request_id,
            PageRequest {
                method: "GET".to_string(),
                url: src.to_string(),
                headers: Vec::new(),
                body: None,
            },
            CredentialsMode::SameOrigin,
        );
    }

    /// Poster dinâmico: bytes de imagem no mapa `images` (o host
    /// pinta enquanto não há frame / como fallback de textura).
    fn request_video_poster(&mut self, node: NodeId, src: &str) {
        if self.images.contains_key(&node) {
            return; // preload do HTML já resolveu
        }
        if let Some(bytes) = decode_data_uri(src) {
            self.images.insert(node, bytes);
            return;
        }
        if src.starts_with("blob:") || src.is_empty() {
            return;
        }
        let request_id = self.next_audio_request;
        self.next_audio_request -= 1;
        self.pending_video_poster.insert(request_id, node);
        self.submit_network(
            request_id,
            PageRequest {
                method: "GET".to_string(),
                url: src.to_string(),
                headers: Vec::new(),
                body: None,
            },
            CredentialsMode::SameOrigin,
        );
    }

    /// Decodifica bytes de áudio e liga no nó de mídia do grafo.
    /// Devolve a duração (s) ou `None` (formato recusado/erro).
    fn load_audio_bytes(&mut self, media_node: u32, bytes: &[u8]) -> Option<f64> {
        let data = crate::webaudio::decode_audio(bytes).ok()?;
        let duration = data.duration();
        // Id de buffer fora do espaço do shim JS (__audio_seq).
        let buffer_id = 0x8000_0000u32 | media_node;
        let mut graph = self.audio_graph.lock().ok()?;
        if !graph.insert_buffer(buffer_id, data) {
            return None;
        }
        let command = json!({ "commands": [
            { "op": "setBuffer", "node": media_node, "buffer": buffer_id }
        ]})
        .to_string();
        if graph.apply_json(&command) == 0 {
            return None;
        }
        Some(duration)
    }

    fn synthetic_node(&mut self, temp_id: i64) -> NodeId {
        if let Some(node) = self.temp_nodes.get(&temp_id) {
            return *node;
        }
        let node = self.next_synthetic;
        self.next_synthetic += 1;
        self.temp_nodes.insert(temp_id, node);
        node
    }

    /// Recalcula estilos base (cascata+@media), detecta transições e
    /// relayouta.
    fn recompute_styles(&mut self) {
        let new_base = compute_styles_with_media(&self.doc, &self.sheet, &self.theme, &self.media);
        self.detect_transitions(&new_base);
        self.base_styles = new_base;
        self.refresh_animated_styles();
    }

    fn detect_transitions(&mut self, new_base: &[ComputedStyle]) {
        let now = self.now_ms as f32;
        for (node, (old, new)) in self.base_styles.iter().zip(new_base).enumerate() {
            if new.transitions.is_empty() {
                continue;
            }
            let current = self
                .styles
                .get(node)
                .cloned()
                .unwrap_or_else(|| old.clone());
            for spec in &new.transitions {
                if spec.duration_ms <= 0.0 {
                    continue;
                }
                let all_props: &[&str] = &[
                    "opacity",
                    "transform",
                    "color",
                    "background-color",
                    "width",
                    "height",
                    "font-size",
                    "border-radius",
                ];
                let single = [spec.property.as_str()];
                let props: &[&str] = if spec.property == "all" {
                    all_props
                } else {
                    &single
                };
                for prop in props {
                    let (from, to) = match *prop {
                        "opacity" => (
                            AnimValue::Opacity(current.opacity),
                            AnimValue::Opacity(new.opacity),
                        ),
                        "transform" => (
                            AnimValue::Transform(current.transform),
                            AnimValue::Transform(new.transform),
                        ),
                        "color" => (AnimValue::Color(current.color), AnimValue::Color(new.color)),
                        "background-color" | "background" => (
                            AnimValue::Background(current.background_color),
                            AnimValue::Background(new.background_color),
                        ),
                        "width" => (AnimValue::Width(current.width), AnimValue::Width(new.width)),
                        "height" => (
                            AnimValue::Height(current.height),
                            AnimValue::Height(new.height),
                        ),
                        "font-size" => (
                            AnimValue::FontSize(current.font_size),
                            AnimValue::FontSize(new.font_size),
                        ),
                        "border-radius" => (
                            AnimValue::Radius(current.border_radius),
                            AnimValue::Radius(new.border_radius),
                        ),
                        _ => continue,
                    };
                    if format!("{from:?}") == format!("{to:?}") {
                        continue;
                    }
                    let list = self.transitions.entry(node).or_default();
                    list.retain(|t| t.property != *prop);
                    list.push(ActiveTransition {
                        property: (*prop).to_string(),
                        from,
                        to,
                        start_ms: now,
                        duration_ms: spec.duration_ms,
                        delay_ms: spec.delay_ms,
                        timing: spec.timing,
                    });
                }
            }
        }
    }

    /// Estilos do frame: base + transições ativas + animações keyframes.
    fn refresh_animated_styles(&mut self) {
        // Idle sem transição/animação: nada muda. Evita clonar
        // todos os ComputedStyle + comparar + relayout a cada tick.
        let has_animations = !self.media.reduced_motion
            && self.base_styles.iter().any(|st| !st.animations.is_empty());
        if self.transitions.is_empty() && !has_animations && !self.anim_applied {
            return;
        }
        self.anim_applied = !self.transitions.is_empty() || has_animations;
        let elapsed = self
            .anim_epoch_ms
            .map(|epoch| self.now_ms.saturating_sub(epoch) as f32)
            .unwrap_or(0.0);
        let now = self.now_ms as f32;
        let mut styles = self.base_styles.clone();
        let mut layout_dirty = false;
        // Transições.
        let mut finished: Vec<NodeId> = Vec::new();
        for (node, list) in &self.transitions {
            let Some(style) = styles.get_mut(*node) else {
                continue;
            };
            for transition in list {
                let local = now - transition.start_ms - transition.delay_ms;
                if local < 0.0 {
                    apply_anim_value(style, &transition.from);
                    continue;
                }
                let t = (local / transition.duration_ms).clamp(0.0, 1.0);
                let eased = transition.timing.eval(t);
                apply_anim_lerp(style, &transition.from, &transition.to, eased);
                if matches!(
                    transition.from,
                    AnimValue::Width(_) | AnimValue::Height(_) | AnimValue::FontSize(_)
                ) {
                    layout_dirty = true;
                }
            }
            if list
                .iter()
                .all(|t| now - t.start_ms - t.delay_ms >= t.duration_ms)
            {
                finished.push(*node);
            }
        }
        for node in finished {
            self.transitions.remove(&node);
        }
        // Animações keyframes (vencem transições, como no CSS).
        if !self.media.reduced_motion {
            for style in &mut styles {
                if !style.animations.is_empty() {
                    layout_dirty |= apply_animations(style, &self.sheet, &self.theme, elapsed);
                }
            }
        }
        let changed = styles != self.styles;
        self.styles = styles;
        if layout_dirty || changed {
            self.layout = layout(&self.doc, &self.styles, self.viewport_width);
        }
    }

    fn apply_dom_mutations(&mut self) {
        let Ok(Some(raw)) = self.runtime.eval("__dom_take_mutations()") else {
            return;
        };
        let raw = strip_js_string(&raw);
        let Ok(mutations) = serde_json::from_str::<Vec<Value>>(raw) else {
            return;
        };
        if mutations.is_empty() {
            return;
        }
        let mut structural = false;
        for m in &mutations {
            let raw_node = m.get("node").and_then(Value::as_i64);
            let kind = m.get("kind").and_then(Value::as_str).unwrap_or_default();
            let value = m.get("value").and_then(Value::as_str).unwrap_or_default();
            // Nó temporário (createElement/new Image) -> nó real/sintético.
            let node = raw_node.map(|n| {
                if n >= 0 {
                    n as NodeId
                } else {
                    self.synthetic_node(n)
                }
            });
            match (kind, node) {
                ("text", Some(id)) if id < 1_000_000 => {
                    self.doc.set_text_content(id, value);
                    structural = true;
                }
                ("html", Some(id)) if id < 1_000_000 => {
                    self.doc.set_inner_html(id, value);
                    structural = true;
                }
                ("value", Some(id)) => {
                    self.values.insert(id, value.to_string());
                }
                ("attr", Some(id)) if id < 1_000_000 => {
                    if let Some(name) = m.get("name").and_then(Value::as_str) {
                        self.doc.set_attr(id, name, value);
                        structural = true;
                    }
                }
                ("removeAttr", Some(id)) if id < 1_000_000 => {
                    if let Some(name) = m.get("name").and_then(Value::as_str) {
                        self.doc.remove_attr(id, name);
                        structural = true;
                    }
                }
                ("remove", Some(id)) if id < 1_000_000 => {
                    self.doc.set_attr(id, "hidden", "");
                    structural = true;
                }
                ("style", Some(id)) if id < 1_000_000 => {
                    let current = self
                        .doc
                        .node(id)
                        .and_then(|n| n.element())
                        .and_then(|el| el.attr("style"))
                        .unwrap_or_default()
                        .to_string();
                    let merged = merge_inline_style(&current, value);
                    self.doc.set_attr(id, "style", &merged);
                    structural = true;
                }
                ("append", Some(parent)) if parent < 1_000_000 => {
                    if let Some(tag) = m.get("tag").and_then(Value::as_str) {
                        if let Some(id) = self.doc.append_element(parent, tag) {
                            if let Some(temp) = m.get("tempId").and_then(Value::as_i64) {
                                if temp < 0 {
                                    // Canvas/img criado em JS passa a ser este nó;
                                    // cena/bytes já guardados migram junto.
                                    if let Some(old) = self.temp_nodes.insert(temp, id) {
                                        if let Some(scene) = self.canvas_scenes.remove(&old) {
                                            self.canvas_scenes.insert(id, scene);
                                        }
                                        if let Some(js_node) = self.webgl_js_nodes.remove(&old) {
                                            self.webgl_js_nodes.insert(id, js_node);
                                        }
                                        if let Some(bytes) = self.images.remove(&old) {
                                            self.images.insert(id, bytes);
                                        }
                                        if let Some(player) = self.videos.remove(&old) {
                                            self.videos.insert(id, player);
                                        }
                                        if let Some(media) = self.video_audio_nodes.remove(&old) {
                                            self.video_audio_nodes.insert(id, media);
                                        }
                                        if self.video_want_play.remove(&old) {
                                            self.video_want_play.insert(id);
                                        }
                                        if let Some(pending) = self.video_pending_ctl.remove(&old) {
                                            self.video_pending_ctl.insert(id, pending);
                                        }
                                    }
                                }
                            }
                            if let Some(class) = m.get("class").and_then(Value::as_str) {
                                if !class.is_empty() {
                                    self.doc.set_attr(id, "class", class);
                                }
                            }
                            if let Some(id_attr) = m.get("idAttr").and_then(Value::as_str) {
                                if !id_attr.is_empty() {
                                    self.doc.set_attr(id, "id", id_attr);
                                }
                            }
                            if let Some(attrs) = m.get("attrs").and_then(Value::as_object) {
                                for (name, v) in attrs {
                                    if let Some(v) = v.as_str() {
                                        self.doc.set_attr(id, name, v);
                                    }
                                }
                            }
                            if !value.is_empty() {
                                self.doc.set_text_content(id, value);
                            }
                            structural = true;
                        }
                    }
                }
                ("canvas", Some(id)) => {
                    self.canvas_version += 1;
                    let version = self.canvas_version;
                    // Resolve nós temporários de drawImage(img) na cena.
                    let scene_json = self.resolve_canvas_image_nodes(value);
                    if let Some(scene) = CanvasScene::from_json(&scene_json, version) {
                        self.canvas_scenes.insert(id, scene);
                    }
                }
                ("audio", _) => {
                    self.apply_audio_mutation(value);
                }
                ("audioSrc", Some(id)) => {
                    // `node` aqui é o id do nó de mídia do grafo
                    // (shim __audio_enhance), não um nó do DOM.
                    let media_node = id as u32;
                    self.audio_media.insert(media_node);
                    if let Some(bytes) = decode_data_uri(value) {
                        match self.load_audio_bytes(media_node, &bytes) {
                            Some(duration) => {
                                let _ = self.runtime.eval(&format!(
                                    "__audio_media_loaded({media_node}, {duration})"
                                ));
                            }
                            None => {
                                let _ = self.runtime.eval(&format!(
                                    "var __el = __audio_media[{media_node}]; \
                                     if (__el) __el._fire('error');"
                                ));
                            }
                        }
                    } else if !value.is_empty() {
                        let request_id = self.next_audio_request;
                        self.next_audio_request -= 1;
                        self.pending_audio_src.insert(request_id, media_node);
                        self.submit_network(
                            request_id,
                            PageRequest {
                                method: "GET".to_string(),
                                url: value.to_string(),
                                headers: Vec::new(),
                                body: None,
                            },
                            CredentialsMode::SameOrigin,
                        );
                    }
                }
                ("videoSrc", Some(id)) => {
                    self.request_video_src(id, value);
                }
                ("videoPoster", Some(id)) => {
                    self.request_video_poster(id, value);
                }
                ("videoCtl", Some(id)) => {
                    if let Ok(parsed) = serde_json::from_str::<Value>(value) {
                        let action = parsed
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let ctl_value = parsed.get("value").cloned();
                        self.apply_video_ctl(id, &action, ctl_value.as_ref());
                    }
                }
                ("audioWorkletModule", _) => {
                    self.request_worklet_module(value);
                }
                ("webgl", Some(id)) => {
                    let js_node = raw_node.unwrap_or(id as i64);
                    self.webgl_js_nodes.insert(id, js_node);
                    let parsed = serde_json::from_str::<Value>(value).ok();
                    let version = parsed
                        .as_ref()
                        .and_then(|v| v.get("version"))
                        .and_then(Value::as_u64)
                        .unwrap_or(1) as u32;
                    let width = parsed
                        .as_ref()
                        .and_then(|v| v.get("width"))
                        .and_then(Value::as_u64)
                        .unwrap_or(300) as u32;
                    let height = parsed
                        .as_ref()
                        .and_then(|v| v.get("height"))
                        .and_then(Value::as_u64)
                        .unwrap_or(150) as u32;
                    // Contexto compartilhado com __webgl_sync_call,
                    // chaveado pelo _node JS; borrow solto antes do
                    // eval (o JS pode reentrar no sync call).
                    let errors = {
                        let mut contexts = self.webgl_contexts.borrow_mut();
                        let context = contexts
                            .entry(js_node)
                            .or_insert_with(|| GlContext::new(version, width, height));
                        context.width = width;
                        context.height = height;
                        if version > context.version {
                            context.version = version;
                        }
                        let _ = context.apply_json(value);
                        let mut errors = Vec::new();
                        loop {
                            let code = context.validator.take_error();
                            if code == 0 {
                                break;
                            }
                            errors.push(code);
                        }
                        errors
                    };
                    if !errors.is_empty() {
                        let literal = Value::String(json!(errors).to_string()).to_string();
                        let _ = self
                            .runtime
                            .eval(&format!("__webgl_errors({js_node}, {literal})"));
                    }
                }
                ("lsSet", _) => {
                    if let Some(key) = m.get("name").and_then(Value::as_str) {
                        self.storage.set_internal("local", key, Some(value));
                    }
                }
                ("lsRemove", _) => {
                    if let Some(key) = m.get("name").and_then(Value::as_str) {
                        self.storage.set_internal("local", key, None);
                    }
                }
                ("lsClear", _) => self.storage.clear_internal("local"),
                ("imgSrc", Some(_)) => {
                    if let Some(temp) = raw_node {
                        if let Some(bytes) = decode_data_uri(value) {
                            let synthetic = self.synthetic_node(temp);
                            self.images.insert(synthetic, bytes);
                            let _ = self
                                .runtime
                                .eval(&format!("__dom_img_loaded({temp}, true)"));
                        } else if !value.is_empty() {
                            // Baixa pela rede do host (same-host/CORS).
                            let request_id = -(temp.abs()) - 1_000_000;
                            self.pending_images.insert(request_id, temp);
                            self.submit_network(
                                request_id,
                                PageRequest {
                                    method: "GET".to_string(),
                                    url: value.to_string(),
                                    headers: Vec::new(),
                                    body: None,
                                },
                                CredentialsMode::SameOrigin,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        self.flush_video_js();
        if structural {
            self.recompute_styles();
        }
    }

    /// Lote de comandos WebAudio do shim -> grafo. `decodeBuffer`
    /// responde `__audio_decoded` com metadados (ou erro honesto).
    fn apply_audio_mutation(&mut self, value: &str) {
        let mut decode_ids: Vec<u32> = Vec::new();
        if let Ok(parsed) = serde_json::from_str::<Value>(value) {
            if let Some(commands) = parsed.get("commands").and_then(Value::as_array) {
                for command in commands {
                    match command.get("op").and_then(Value::as_str) {
                        Some("create") => {
                            if let Some(node) = command.get("node").and_then(Value::as_u64) {
                                match command.get("kind").and_then(Value::as_str) {
                                    Some("analyser") => {
                                        self.audio_analysers.insert(node as u32);
                                    }
                                    Some("media") => {
                                        self.audio_media.insert(node as u32);
                                    }
                                    Some("compressor") => {
                                        self.audio_compressors.insert(node as u32);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Some("decodeBuffer") => {
                            if let Some(buffer) = command.get("buffer").and_then(Value::as_u64) {
                                decode_ids.push(buffer as u32);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut replies: Vec<String> = Vec::new();
        if let Ok(mut graph) = self.audio_graph.lock() {
            graph.apply_json(value);
            for buffer_id in decode_ids {
                match graph.buffer(buffer_id) {
                    Some(data) => {
                        let meta = json!({
                            "channels": data.channels.len(),
                            "length": data.frames(),
                            "sampleRate": data.sample_rate,
                        })
                        .to_string();
                        let literal = Value::String(meta).to_string();
                        replies.push(format!("__audio_decoded({buffer_id}, true, {literal});"));
                    }
                    None => {
                        replies.push(format!("__audio_decoded({buffer_id}, false, '{{}}');"));
                    }
                }
            }
        }
        if !replies.is_empty() {
            let _ = self.runtime.eval(&replies.concat());
        }
    }

    fn resolve_canvas_image_nodes(&mut self, scene_json: &str) -> String {
        let Ok(mut value) = serde_json::from_str::<Value>(scene_json) else {
            return scene_json.to_string();
        };
        if let Some(ops) = value.get_mut("ops").and_then(Value::as_array_mut) {
            for op in ops.iter_mut() {
                if let Some(node) = op.get("node").and_then(Value::as_i64) {
                    if node < 0 {
                        let synthetic = self.synthetic_node(node);
                        op["node"] = json!(synthetic);
                    }
                }
            }
        }
        value.to_string()
    }
}

impl Drop for MiniApp {
    fn drop(&mut self) {
        // Sem eval no Drop: só encerra threads/sockets/grafo. O
        // caminho limpo é `close()` (rejeita clipboard pendente).
        self.shutdown_hubs();
    }
}

fn strip_js_string(raw: &str) -> &str {
    // display() do Boa envolve a string em aspas sem escapar o miolo
    // (o JSON de dentro já vem escapado do JSON.stringify do JS).
    raw.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(raw)
}

fn apply_anim_value(style: &mut ComputedStyle, value: &AnimValue) {
    match value {
        AnimValue::Opacity(v) => style.opacity = *v,
        AnimValue::Transform(v) => style.transform = *v,
        AnimValue::Color(v) => style.color = *v,
        AnimValue::Background(v) => style.background_color = *v,
        AnimValue::Width(v) => style.width = *v,
        AnimValue::Height(v) => style.height = *v,
        AnimValue::FontSize(v) => style.font_size = *v,
        AnimValue::Radius(v) => style.border_radius = *v,
    }
}

fn apply_anim_lerp(style: &mut ComputedStyle, from: &AnimValue, to: &AnimValue, t: f32) {
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    match (from, to) {
        (AnimValue::Opacity(a), AnimValue::Opacity(b)) => style.opacity = lerp(*a, *b),
        (AnimValue::Transform(a), AnimValue::Transform(b)) => style.transform = a.lerp(b, t),
        (AnimValue::Color(a), AnimValue::Color(b)) => style.color = lerp_color(*a, *b, t),
        (AnimValue::Background(Some(a)), AnimValue::Background(Some(b))) => {
            style.background_color = Some(lerp_color(*a, *b, t));
        }
        (AnimValue::Background(_), AnimValue::Background(b)) => {
            style.background_color = *b;
        }
        (AnimValue::Width(a), AnimValue::Width(b)) => style.width = lerp_length(*a, *b, t),
        (AnimValue::Height(a), AnimValue::Height(b)) => style.height = lerp_length(*a, *b, t),
        (AnimValue::FontSize(a), AnimValue::FontSize(b)) => style.font_size = lerp(*a, *b),
        (AnimValue::Radius(a), AnimValue::Radius(b)) => style.border_radius = lerp(*a, *b),
        _ => apply_anim_value(style, to),
    }
}

const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(BASE64[(b[0] >> 2) as usize] as char);
        out.push(BASE64[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            BASE64[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let value = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(b - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks(4) {
        let padding = chunk.iter().filter(|b| **b == b'=').count();
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            let v = if *b == b'=' { 0 } else { value(*b)? };
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if padding < 2 {
            out.push((acc >> 8) as u8);
        }
        if padding < 1 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

/// `data:image/png;base64,...` (ou texto) embutido na página.
fn decode_data_uri(src: &str) -> Option<Vec<u8>> {
    let rest = src.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        if data.len() > 8 * 1024 * 1024 {
            return None;
        }
        decode_base64(data)
    } else {
        Some(data.as_bytes().to_vec())
    }
}

/// Tema CSS a partir do `themeParams` da ponte.
fn theme_vars(init: &WebAppInit) -> ThemeVars {
    let mut vars = if init.color_scheme == "dark" {
        telegram_theme_dark()
    } else {
        telegram_theme_light()
    };
    let t = &init.theme_params;
    let pairs: [(&str, &Option<String>); 13] = [
        ("--tg-theme-bg-color", &t.bg_color),
        ("--tg-theme-text-color", &t.text_color),
        ("--tg-theme-hint-color", &t.hint_color),
        ("--tg-theme-link-color", &t.link_color),
        ("--tg-theme-button-color", &t.button_color),
        ("--tg-theme-button-text-color", &t.button_text_color),
        ("--tg-theme-secondary-bg-color", &t.secondary_bg_color),
        ("--tg-theme-header-bg-color", &t.header_bg_color),
        ("--tg-theme-accent-text-color", &t.accent_text_color),
        ("--tg-theme-section-bg-color", &t.section_bg_color),
        (
            "--tg-theme-section-header-text-color",
            &t.section_header_text_color,
        ),
        ("--tg-theme-subtitle-text-color", &t.subtitle_text_color),
        (
            "--tg-theme-destructive-text-color",
            &t.destructive_text_color,
        ),
    ];
    for (key, value) in pairs {
        if let Some(value) = value {
            vars.insert(key.to_string(), value.clone());
        }
    }
    vars
}

/// Funde `prop: valor;` novo no style inline existente.
fn merge_inline_style(current: &str, addition: &str) -> String {
    let prop = addition.split(':').next().unwrap_or_default().trim();
    let mut kept: Vec<String> = current
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .filter(|d| {
            d.split(':')
                .next()
                .map(|p| !p.trim().eq_ignore_ascii_case(prop))
                .unwrap_or(true)
        })
        .map(str::to_string)
        .collect();
    kept.push(addition.trim().trim_end_matches(';').to_string());
    kept.join("; ")
}

fn parse_sensor_kind(raw: &str) -> Option<SensorKind> {
    match raw {
        "accelerometer" => Some(SensorKind::Accelerometer),
        "gyroscope" => Some(SensorKind::Gyroscope),
        "device_orientation" => Some(SensorKind::DeviceOrientation),
        _ => None,
    }
}

fn platform_event_parts(event: &crate::platform::PlatformEvent) -> (String, Value) {
    (event.name.to_string(), event.payload.clone())
}

fn storage_error_event(callback_id: Option<u64>, error: &str) -> BridgeEvent {
    BridgeEvent::StorageResult {
        callback_id,
        error: Some(error.to_string()),
        values: None,
        keys: None,
        can_restore: None,
    }
}

// ---------------------------------------------------------------------------
// Nativos síncronos da página: document.cookie, navigator.vibrate e
// __webgl_sync_call. Capturas sem JsValue (Trace vazio, como worker.rs).
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CookieCapture {
    jar: SharedCookieJar,
    host: Option<String>,
}
// SAFETY: captura só Arc/String, nenhum valor do GC.
impl boa_engine::Finalize for CookieCapture {}
unsafe impl boa_engine::Trace for CookieCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

#[derive(Clone)]
struct PlatformCapture {
    host: Rc<RefCell<Box<dyn PlatformHost>>>,
}
// SAFETY: captura só Rc, nenhum valor do GC.
impl boa_engine::Finalize for PlatformCapture {}
unsafe impl boa_engine::Trace for PlatformCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

#[derive(Clone)]
struct GlSyncCapture {
    contexts: Rc<RefCell<HashMap<i64, GlContext>>>,
    sync_host: Rc<RefCell<Option<Box<dyn SyncGlHost>>>>,
}
// SAFETY: captura só Rc, nenhum valor do GC.
impl boa_engine::Finalize for GlSyncCapture {}
unsafe impl boa_engine::Trace for GlSyncCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

fn register_page_natives(
    ctx: &mut boa_engine::Context,
    cookie_jar: &SharedCookieJar,
    origin: Option<&str>,
    platform_host: &Rc<RefCell<Box<dyn PlatformHost>>>,
    webgl_contexts: &Rc<RefCell<HashMap<i64, GlContext>>>,
    webgl_sync_host: &Rc<RefCell<Option<Box<dyn SyncGlHost>>>>,
) -> Result<(), String> {
    use boa_engine::{JsString, JsValue, NativeFunction};
    let host = origin.and_then(origin_host);
    let cookie_get = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, capture: &CookieCapture, _ctx| {
            let text = match &capture.host {
                Some(host) => {
                    let request = CookieRequestContext::subresource(host, "/", Some(host));
                    match capture.jar.lock() {
                        Ok(mut jar) => jar.document_cookie(&request, now_unix()),
                        Err(poisoned) => {
                            poisoned.into_inner().document_cookie(&request, now_unix())
                        }
                    }
                }
                None => String::new(),
            };
            Ok(JsValue::from(JsString::from(text.as_str())))
        },
        CookieCapture {
            jar: Arc::clone(cookie_jar),
            host: host.clone(),
        },
    );
    let cookie_set = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &CookieCapture, _ctx| {
            if let (Some(host), Some(raw)) = (
                &capture.host,
                args.first()
                    .and_then(|v| v.as_string())
                    .map(|s| s.to_std_string_lossy()),
            ) {
                let request = CookieRequestContext::subresource(host, "/", Some(host));
                match capture.jar.lock() {
                    Ok(mut jar) => {
                        let _ = jar.set_document_cookie(&request, &raw, now_unix());
                    }
                    Err(poisoned) => {
                        let _ =
                            poisoned
                                .into_inner()
                                .set_document_cookie(&request, &raw, now_unix());
                    }
                }
            }
            Ok(JsValue::undefined())
        },
        CookieCapture {
            jar: Arc::clone(cookie_jar),
            host,
        },
    );
    let vibrate = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &PlatformCapture, _ctx| {
            let raw = args
                .first()
                .and_then(|v| v.as_string())
                .map(|s| s.to_std_string_lossy())
                .unwrap_or_default();
            let pattern: Vec<u64> = serde_json::from_str(&raw).unwrap_or_default();
            let ok = crate::clipboard::validate_vibrate_pattern(&pattern).is_ok()
                && capture
                    .host
                    .borrow_mut()
                    .vibrate(&vibrate_waveform(&pattern));
            Ok(JsValue::from(ok))
        },
        PlatformCapture {
            host: Rc::clone(platform_host),
        },
    );
    let gl_sync = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &GlSyncCapture, _ctx| {
            let js_node = args.first().and_then(|v| v.as_number()).unwrap_or(0.0) as i64;
            let raw = args
                .get(1)
                .and_then(|v| v.as_string())
                .map(|s| s.to_std_string_lossy())
                .unwrap_or_default();
            let mut contexts = capture.contexts.borrow_mut();
            let context = contexts.entry(js_node).or_insert_with(|| {
                // Versão/dimensões reais chegam na mutação async;
                // o batch já carrega os comandos na ordem.
                GlContext::new(1, 300, 150)
            });
            let mut host = capture.sync_host.borrow_mut();
            match host.as_mut() {
                Some(host) => {
                    let out = context.handle_sync_call_json(js_node, &raw, host.as_mut());
                    Ok(JsValue::from(JsString::from(out.as_str())))
                }
                None => {
                    // Sem host síncrono: aplica o batch na fila
                    // async (nada se perde) e devolve null p/ o
                    // shim seguir o caminho assíncrono.
                    if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                        if let Some(batch) = value.get("batch") {
                            let _ = context.apply_json(&batch.to_string());
                        }
                    }
                    Ok(JsValue::null())
                }
            }
        },
        GlSyncCapture {
            contexts: Rc::clone(webgl_contexts),
            sync_host: Rc::clone(webgl_sync_host),
        },
    );
    for (name, func, len) in [
        ("__cookie_get", cookie_get, 0usize),
        ("__cookie_set", cookie_set, 1),
        ("__vibrate", vibrate, 1),
        ("__webgl_sync_call", gl_sync, 2),
    ] {
        ctx.register_global_builtin_callable(JsString::from(name), len, func)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `<script type="module">`: parse, registra a entry no loader
/// same-host (imports circulares de volta acham a mesma instância)
/// e faz load/link/evaluate. Import relativo busca pelo fetch do host;
/// bare/cross-origin/filesystem são recusados pelo loader.
fn eval_page_module(
    runtime: &mut MiniAppRuntime,
    loader: &Rc<WorkerModuleLoader>,
    code: &str,
    href: &str,
) -> Result<(), BridgeError> {
    use boa_engine::builtins::promise::PromiseState;
    use boa_engine::module::Module;
    use boa_engine::Source;
    if code.len() > crate::bridge::MAX_SCRIPT_BYTES {
        return Err(BridgeError::Js("script module grande demais".to_string()));
    }
    let ctx = runtime.context_mut();
    let source = Source::from_bytes(code.as_bytes()).with_path(std::path::Path::new(href));
    let module = Module::parse(source, None, ctx).map_err(|e| BridgeError::Js(e.to_string()))?;
    loader.register_entry(href, module.clone());
    let promise = module.load_link_evaluate(ctx);
    runtime.run_jobs()?;
    match promise.state() {
        PromiseState::Rejected(reason) => Err(BridgeError::Js(format!(
            "module {href}: {}",
            reason.display()
        ))),
        _ => Ok(()),
    }
}

/// Bootstrap do DOM mínimo em JS puro (espelho do documento).
fn dom_bootstrap_js(
    doc: &Document,
    values: &HashMap<NodeId, String>,
    local_snapshot: &std::collections::BTreeMap<String, String>,
    media: &MediaContext,
    origin: Option<&str>,
) -> String {
    let mut elements = Vec::new();
    for node in doc.nodes() {
        let NodeKind::Element(el) = &node.kind else {
            continue;
        };
        // Atributos completos só p/ mídia (video/source/audio):
        // autoplay/loop/muted/poster/preload/type vivem neles.
        let attrs: serde_json::Map<String, Value> =
            if matches!(el.tag.as_str(), "video" | "source" | "audio") {
                el.attributes
                    .iter()
                    .map(|(name, value)| (name.to_lowercase(), json!(value)))
                    .collect()
            } else {
                serde_json::Map::new()
            };
        elements.push(json!({
            "node": node.id,
            "attrs": attrs,
            "tag": el.tag,
            "id": el.id().unwrap_or_default(),
            "classes": el.classes(),
            "text": doc.text_content(node.id),
            "value": values.get(&node.id).cloned().unwrap_or_default(),
            "placeholder": el.attr("placeholder").unwrap_or_default(),
            "href": el.attr("href").unwrap_or_default(),
            "src": el.attr("src").unwrap_or_default(),
            "type": el.attr("type").unwrap_or_default(),
            "checked": el.attr("checked").is_some(),
            "disabled": el.attr("disabled").is_some(),
            "width": el.attr("width").unwrap_or_default(),
            "height": el.attr("height").unwrap_or_default(),
            "parent": node.parent,
        }));
    }
    let snapshot = serde_json::to_string(&elements).unwrap_or_else(|_| "[]".to_string());
    let local_json = serde_json::to_string(local_snapshot).unwrap_or_else(|_| "{}".to_string());
    let media_json = json!({
        "width": media.width, "height": media.height,
        "colorScheme": media.color_scheme, "reducedMotion": media.reduced_motion,
    })
    .to_string();
    let origin_json = json!(origin.unwrap_or_default()).to_string();
    let mut js = format!(
        r##"
var __dom_origin = {origin_json};
var __dom_snapshot = {snapshot};
var __dom_local_snapshot = {local_json};
var __dom_media = {media_json};
var __dom_mutations = [];
var __dom_elements = {{}};
var __dom_timers = [];
var __dom_timer_seq = 1;
var __dom_now = 0;
var __dom_temp_seq = -1000;
function __dom_next_temp() {{ return __dom_temp_seq--; }}
function __dom_record(m) {{ if (__dom_mutations.length < 10000) __dom_mutations.push(m); }}
function __dom_take_mutations() {{
  var out = JSON.stringify(__dom_mutations);
  __dom_mutations = [];
  return out;
}}
function __dom_style(node) {{
  var props = ["display","color","backgroundColor","background","width","height","fontSize",
    "fontWeight","opacity","visibility","padding","margin","textAlign",
    "borderRadius","flexDirection","justifyContent","alignItems","gap",
    "transform","transformOrigin","transition","animation","position",
    "top","left","right","bottom","zIndex","overflow","cursor","pointerEvents"];
  var style = {{}};
  props.forEach(function (p) {{
    var css = p.replace(/[A-Z]/g, function (c) {{ return "-" + c.toLowerCase(); }});
    Object.defineProperty(style, p, {{
      get: function () {{ return style["_" + p] || ""; }},
      set: function (v) {{
        style["_" + p] = String(v);
        __dom_record({{ kind: "style", node: node, value: css + ": " + String(v) }});
      }}
    }});
  }});
  style.setProperty = function (name, v) {{
    __dom_record({{ kind: "style", node: node, value: name + ": " + String(v) }});
  }};
  return style;
}}
function __dom_make_el(data) {{
  var el = {{
    _node: data.node, _listeners: {{}}, _text: data.text || "",
    _parent: (data.parent === undefined ? null : data.parent),
    _attrs: data.attrs || {{}},
    _value: data.value || "", _classes: (data.classes || []).slice(),
    tagName: (data.tag || "div").toUpperCase(),
    id: data.id || "", placeholder: data.placeholder || "",
    href: data.href || "", src: data.src || "", type: data.type || "",
    checked: !!data.checked, disabled: !!data.disabled, onclick: null,
    style: __dom_style(data.node)
  }};
  Object.defineProperty(el, "textContent", {{
    get: function () {{ return el._text; }},
    set: function (v) {{
      el._text = String(v);
      __dom_record({{ kind: "text", node: el._node, value: el._text }});
    }}
  }});
  Object.defineProperty(el, "innerHTML", {{
    get: function () {{ return el._text; }},
    set: function (v) {{
      el._text = String(v).replace(/<[^>]*>/g, "");
      __dom_record({{ kind: "html", node: el._node, value: String(v) }});
    }}
  }});
  Object.defineProperty(el, "value", {{
    get: function () {{ return el._value; }},
    set: function (v) {{
      el._value = String(v);
      __dom_record({{ kind: "value", node: el._node, value: el._value }});
    }}
  }});
  Object.defineProperty(el, "className", {{
    get: function () {{ return el._classes.join(" "); }},
    set: function (v) {{
      el._classes = String(v).split(/\s+/).filter(Boolean);
      __dom_record({{ kind: "attr", node: el._node, name: "class", value: el.className }});
    }}
  }});
  el.classList = {{
    add: function (c) {{
      if (el._classes.indexOf(c) < 0) el._classes.push(c);
      __dom_record({{ kind: "attr", node: el._node, name: "class", value: el.className }});
    }},
    remove: function (c) {{
      el._classes = el._classes.filter(function (x) {{ return x !== c; }});
      __dom_record({{ kind: "attr", node: el._node, name: "class", value: el.className }});
    }},
    toggle: function (c) {{
      if (el._classes.indexOf(c) >= 0) el.classList.remove(c); else el.classList.add(c);
    }},
    contains: function (c) {{ return el._classes.indexOf(c) >= 0; }}
  }};
  el.addEventListener = function (type, fn) {{
    (el._listeners[type] = el._listeners[type] || []).push(fn);
  }};
  el.removeEventListener = function (type, fn) {{
    var list = el._listeners[type] || [];
    el._listeners[type] = list.filter(function (f) {{ return f !== fn; }});
  }};
  el.setAttribute = function (name, v) {{
    if (name === "id") el.id = String(v);
    __dom_record({{ kind: "attr", node: el._node, name: String(name), value: String(v) }});
  }};
  el.getAttribute = function (name) {{
    if (name === "id") return el.id || null;
    if (name === "class") return el.className || null;
    if (name === "href") return el.href || null;
    if (name === "src") return el.src || null;
    return null;
  }};
  el.appendChild = function (child) {{
    __dom_record({{ kind: "append", node: el._node, tag: (child.tagName || "div").toLowerCase(),
      class: child.className || "", idAttr: child.id || "", value: child._text || "",
      tempId: child._node, attrs: child._attrs || {{}} }});
    if (child._node < 0) __dom_elements[child._node] = child;
    return child;
  }};
  el.click = function () {{ __dom_dispatch(el._node, "click", null); }};
  el.focus = function () {{}};
  el.blur = function () {{}};
  return el;
}}
__dom_snapshot.forEach(function (data) {{ __dom_elements[data.node] = __dom_make_el(data); }});
function __dom_all() {{
  return Object.keys(__dom_elements).map(function (k) {{ return __dom_elements[k]; }});
}}
function __dom_matches(el, sel) {{
  sel = String(sel).trim();
  if (sel.charAt(0) === "#") return el.id === sel.slice(1);
  if (sel.charAt(0) === ".") return el._classes.indexOf(sel.slice(1)) >= 0;
  var dot = sel.indexOf(".");
  if (dot > 0) {{
    return el.tagName === sel.slice(0, dot).toUpperCase() &&
      el._classes.indexOf(sel.slice(dot + 1)) >= 0;
  }}
  return el.tagName === sel.toUpperCase();
}}
var document = {{
  title: "",
  getElementById: function (id) {{
    var found = __dom_all().filter(function (el) {{ return el.id === id; }});
    return found.length ? found[0] : null;
  }},
  querySelector: function (sel) {{
    var parts = String(sel).split(/\s+/);
    var found = __dom_all().filter(function (el) {{
      return __dom_matches(el, parts[parts.length - 1]);
    }});
    return found.length ? found[0] : null;
  }},
  querySelectorAll: function (sel) {{
    var parts = String(sel).split(/\s+/);
    return __dom_all().filter(function (el) {{
      return __dom_matches(el, parts[parts.length - 1]);
    }});
  }},
  getElementsByClassName: function (c) {{
    return __dom_all().filter(function (el) {{ return el._classes.indexOf(c) >= 0; }});
  }},
  getElementsByTagName: function (t) {{
    return __dom_all().filter(function (el) {{ return el.tagName === String(t).toUpperCase(); }});
  }},
  createElement: function (tag) {{
    return __dom_make_el({{ node: __dom_next_temp(), tag: String(tag), classes: [] }});
  }},
  createElementNS: function (ns, tag) {{ return document.createElement(tag); }},
  addEventListener: function (type, fn) {{
    (document._listeners = document._listeners || {{}});
    (document._listeners[type] = document._listeners[type] || []).push(fn);
  }},
  body: null, documentElement: null
}};
document.body = document.querySelector("body");
document.documentElement = document.querySelector("html");
function __dom_fire(type) {{
  var list = (document._listeners && document._listeners[type]) || [];
  list.forEach(function (fn) {{ try {{ fn({{ type: type }}); }} catch (e) {{}} }});
  if (type === "load" && typeof window !== "undefined" && window.onload) {{
    try {{ window.onload({{ type: type }}); }} catch (e) {{}}
  }}
}}
function __dom_dispatch(node, type, value, offsetX, offsetY) {{
  var el = __dom_elements[node];
  if (!el) return;
  if (value !== null && value !== undefined) el._value = String(value);
  var rect = (typeof __dom_rects !== "undefined" && __dom_rects[node]) || [0, 0, 0, 0];
  var event = {{ type: type, target: el, preventDefault: function () {{}},
    stopPropagation: function () {{}},
    offsetX: offsetX || 0, offsetY: offsetY || 0,
    clientX: rect[0] + (offsetX || 0), clientY: rect[1] + (offsetY || 0),
    pageX: rect[0] + (offsetX || 0), pageY: rect[1] + (offsetY || 0),
    button: 0, touches: [{{ clientX: rect[0] + (offsetX || 0),
                           clientY: rect[1] + (offsetY || 0) }}] }};
  var list = (el._listeners[type] || []).slice();
  list.forEach(function (fn) {{ fn.call(el, event); }});
  if (type === "click" && typeof el.onclick === "function") el.onclick.call(el, event);
}}
function setTimeout(fn, ms) {{
  var id = __dom_timer_seq++;
  __dom_timers.push({{ id: id, due: __dom_now + (ms || 0), fn: fn, interval: 0 }});
  return id;
}}
function setInterval(fn, ms) {{
  var id = __dom_timer_seq++;
  __dom_timers.push({{ id: id, due: __dom_now + (ms || 0), fn: fn, interval: ms || 0 }});
  return id;
}}
function clearTimeout(id) {{
  __dom_timers = __dom_timers.filter(function (t) {{ return t.id !== id; }});
}}
function clearInterval(id) {{ clearTimeout(id); }}
function __dom_tick(now) {{
  __dom_now = now;
  var due = __dom_timers.filter(function (t) {{ return t.due <= now; }});
  __dom_timers = __dom_timers.filter(function (t) {{ return t.due > now; }});
  due.forEach(function (t) {{
    try {{ t.fn(); }} catch (e) {{}}
    if (t.interval > 0) {{
      t.due = now + t.interval;
      __dom_timers.push(t);
    }}
  }});
}}
var console = {{ log: function () {{}}, warn: function () {{}}, error: function () {{}},
  info: function () {{}}, debug: function () {{}} }};
var localStorage = (function () {{
  var store = {{}};
  Object.keys(__dom_local_snapshot || {{}}).forEach(function (k) {{
    store[k] = __dom_local_snapshot[k];
  }});
  return {{
    getItem: function (k) {{ return k in store ? store[k] : null; }},
    setItem: function (k, v) {{
      store[k] = String(v);
      __dom_record({{ kind: "lsSet", node: -1, name: String(k), value: String(v) }});
    }},
    removeItem: function (k) {{
      delete store[k];
      __dom_record({{ kind: "lsRemove", node: -1, name: String(k), value: "" }});
    }},
    clear: function () {{
      store = {{}};
      __dom_record({{ kind: "lsClear", node: -1, value: "" }});
    }},
    key: function (i) {{ return Object.keys(store)[i] || null; }},
    get length() {{ return Object.keys(store).length; }}
  }};
}})();
var sessionStorage = (function () {{
  var store = {{}};
  return {{
    getItem: function (k) {{ return k in store ? store[k] : null; }},
    setItem: function (k, v) {{ store[k] = String(v); }},
    removeItem: function (k) {{ delete store[k]; }},
    clear: function () {{ store = {{}}; }}
  }};
}})();
var navigator = {{ userAgent: "telegram-rust-miniapp", language: "pt-BR" }};
var location = {{ href: "", reload: function () {{}} }};
var window = globalThis;
window.document = document;
window.addEventListener = document.addEventListener;
function alert(msg) {{
  if (window.Telegram && window.Telegram.WebApp) window.Telegram.WebApp.showAlert(String(msg));
}}
"##
    );
    js.push_str(include_str!("dom_extra.js"));
    js
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::ThemeParams;

    fn init_demo() -> WebAppInit {
        WebAppInit {
            init_data: "query_id=demo&user=%7B%22id%22%3A1%7D&hash=demo".into(),
            init_data_unsafe: json!({"user": {"id": 1, "first_name": "Rian"}}),
            platform: "tdesktop".into(),
            version: "7.10".into(),
            color_scheme: "dark".into(),
            theme_params: ThemeParams::default(),
            viewport_height: 700.0,
            viewport_stable_height: 700.0,
            is_expanded: false,
        }
    }

    #[test]
    fn fixture_demo_roda_mainbutton_e_senddata() {
        let html = include_str!("../assets/demo-miniapp.html");
        let mut app = MiniApp::load(html, &init_demo(), 420.0, |_| None).expect("carrega");
        assert_eq!(app.title(), "Loja Demo");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        // ready+expand aplicados; MainButton visível com texto.
        assert!(app.expanded);
        assert!(app.main_button.is_visible);
        assert_eq!(app.main_button.text, "Pedir agora");
        // initDataUnsafe chegou no DOM (saudação com nome).
        let ola = app.doc().get_element_by_id("ola").expect("ola");
        assert_eq!(app.doc().text_content(ola), "Olá, Rian!");
        // Layout tem altura e o grid gerou caixas.
        assert!(app.layout().content_height > 200.0);

        // Digita cupom e clica Aplicar: status muda + showAlert sai.
        let cupom = app.doc().get_element_by_id("cupom").expect("cupom");
        app.dispatch_dom_event(cupom, "input", Some("BEMVINDO10"));
        let aplicar = app.doc().get_element_by_id("aplicar").expect("aplicar");
        let actions = app.dispatch_dom_event(aplicar, "click", None);
        let status = app.doc().get_element_by_id("status").expect("status");
        assert!(app.doc().text_content(status).contains("BEMVINDO10"));
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, BridgeAction::ShowAlert { .. })),
            "showAlert esperado: {actions:?}"
        );

        // MainButton: haptic + sendData com o cupom.
        let actions = app.press_main_button();
        let send = actions.iter().find_map(|a| match a {
            BridgeAction::SendData(data) => Some(data.clone()),
            _ => None,
        });
        let send = send.expect("sendData");
        assert!(send.contains("BEMVINDO10"), "{send}");
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, BridgeAction::HapticImpact(_))),
            "haptic esperado"
        );
    }

    #[test]
    fn script_hostil_nao_tem_host() {
        let html = r#"<html><body><div id="x">oi</div><script>
            document.getElementById("x").textContent =
              (typeof process) + "/" + (typeof require) + "/" + (typeof fetch);
        </script></body></html>"#;
        let app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        let x = app.doc().get_element_by_id("x").expect("x");
        assert_eq!(app.doc().text_content(x), "undefined/undefined/function");
    }

    #[test]
    fn timers_e_innerhtml() {
        let html = r#"<html><body><div id="x">a</div><script>
            setTimeout(function () {
              document.getElementById("x").innerHTML = "<b>pronto</b>";
            }, 100);
        </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        app.tick(50);
        let x = app.doc().get_element_by_id("x").expect("x");
        assert_eq!(app.doc().text_content(x), "a");
        app.tick(150);
        assert_eq!(app.doc().text_content(x), "pronto");
    }

    #[test]
    fn pagina_de_recursos_canvas_storage_secondary_e_fetch() {
        let html = include_str!("../assets/teste-recursos.html");
        let options = LoadOptions {
            network: Some(Box::new(|req: &crate::fetch::PageRequest, _mode| {
                assert_eq!(req.url, "/api/ping");
                Ok(crate::fetch::PageResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), "text/plain".into())],
                    body: b"pong".to_vec(),
                    url: req.url.clone(),
                })
            })),
            network_blocking: true,
            viewport_height: 800.0,
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        app.tick(16);
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        assert!(text.contains("cloudGet:42"), "{text}");
        assert!(text.contains("fetch:pong"), "{text}");
        assert!(text.contains("bio:false"), "{text}");
        assert!(text.contains("webgl:null"), "{text}");
        assert!(text.contains("mq:true"), "{text}");
        assert!(text.contains("ls:agora"), "{text}");
        // SecondaryButton visível à direita; fullscreen pedido pendente.
        assert!(app.secondary_button().is_visible);
        assert_eq!(app.secondary_button().position, "right");
        assert!(app.settings_button().is_visible);
        assert_eq!(app.take_fullscreen_request(), Some(true));
        app.set_fullscreen(true);
        assert!(app.is_fullscreen());
        // Canvas: cena com gradiente+arco+texto rasteriza.
        let cv = app.doc().get_element_by_id("cv").expect("cv");
        let scene = app.canvas_scene(cv).expect("cena canvas");
        assert_eq!((scene.width, scene.height), (120, 80));
        assert!(scene.ops.len() >= 3, "{:?}", scene.ops.len());
        let layers = scene.layers();
        assert!(layers.iter().any(|l| matches!(l,
            crate::canvas::CanvasLayer::Text { text, .. } if text == "oi")));
        // @media: 400px => vermelho; tema dark do init_demo.
        let midia = app.doc().get_element_by_id("midia").expect("midia");
        assert_eq!(app.styles()[midia].color, crate::css::Color::rgb(255, 0, 0));
        app.set_viewport(800.0, 600.0);
        assert_eq!(app.styles()[midia].color, crate::css::Color::rgb(0, 170, 0));
    }

    #[test]
    fn fetch_sem_handler_rejeita_e_xhr_erro() {
        let html = r#"<html><body><div id="x">?</div><script>
            fetch("/api").then(function () {
              document.getElementById("x").textContent = "ok";
            }).catch(function () {
              document.getElementById("x").textContent = "rejeitou";
            });
        </script></body></html>"#;
        let app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        let x = app.doc().get_element_by_id("x").expect("x");
        assert_eq!(app.doc().text_content(x), "rejeitou");
    }

    #[test]
    fn transicao_e_animacao_no_relogio_do_motor() {
        let html = r#"<html><head><style>
            #caixa { opacity: 1; transition: opacity 200ms linear; }
            #caixa.apagada { opacity: 0; }
            @keyframes pulso { from { opacity: 0; } to { opacity: 1; } }
            #pulso { animation: pulso 1s linear infinite; }
            </style></head><body>
            <div id="caixa">c</div><div id="pulso">p</div>
            <button id="btn">b</button>
            <script>
              document.getElementById("btn").addEventListener("click", function () {
                document.getElementById("caixa").classList.add("apagada");
              });
            </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        app.tick(0);
        let pulso = app.doc().get_element_by_id("pulso").expect("pulso");
        assert!(app.styles()[pulso].opacity < 0.1);
        app.tick(500);
        assert!(
            (app.styles()[pulso].opacity - 0.5).abs() < 0.05,
            "{}",
            app.styles()[pulso].opacity
        );
        let btn = app.doc().get_element_by_id("btn").expect("btn");
        let caixa = app.doc().get_element_by_id("caixa").expect("caixa");
        app.dispatch_dom_event(btn, "click", None);
        app.tick(600);
        let mid = app.styles()[caixa].opacity;
        assert!(mid > 0.1 && mid < 0.9, "transição no meio: {mid}");
        app.tick(900);
        assert!(app.styles()[caixa].opacity < 0.05);
    }

    #[test]
    fn integracao_clone_idb_worker_clipboard_ws_sse() {
        let html = r#"<html><body><div id="status">inicio</div><script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          // structuredClone com ciclo
          var obj = { n: 7 }; obj.eu = obj;
          var copia = structuredClone(obj);
          out.push("clone:" + (copia.eu === copia && copia.n === 7));
          // vibrate honesto + recusas síncronas WS/SSE
          out.push("vibrate:" + navigator.vibrate(100));
          try { new WebSocket("ws://example.com/socket"); out.push("ws:http-ok"); }
          catch (e) { out.push("ws:" + e.name); }
          try {
            var es = new EventSource("https://127.0.0.1/feed",
              { withCredentials: true });
            out.push("sse:cred" + es.withCredentials);
            es.onerror = function () { out.push("sse:error"); done(); };
          } catch (e) { out.push("sse:" + e.name); }
          // WS p/ IP privado literal: hub recusa, error+close assíncronos
          var sock = new WebSocket("wss://127.0.0.1/socket");
          sock.onerror = function () { out.push("wsPrivado:error"); done(); };
          sock.onclose = function (e) { out.push("wsPrivado:close" + e.code); done(); };
          // clipboard: write só resolve no pump do host; read rejeita
          navigator.clipboard.writeText("copiado-123").then(function () {
            out.push("clip:ok"); done();
          });
          navigator.clipboard.readText().then(function (text) {
            out.push("clipRead:" + text); done();
          }).catch(function (e) {
            out.push("clipRead:" + e.name); done();
          });
          // IndexedDB: put + get por índice
          var open = indexedDB.open("app", 1);
          open.onupgradeneeded = function (e) {
            var store = e.target.result.createObjectStore("itens",
              { keyPath: "id", autoIncrement: true });
            store.createIndex("porNome", "nome", { unique: true });
          };
          open.onsuccess = function () {
            var db = open.result;
            var tx = db.transaction("itens", "readwrite");
            tx.objectStore("itens").put({ nome: "banana", preco: 3 });
            tx.oncomplete = function () {
              var req = db.transaction("itens", "readonly")
                .objectStore("itens").index("porNome").get("banana");
              req.onsuccess = function () {
                out.push("idb:" + req.result.nome + req.result.preco); done();
              };
            };
          };
          // Worker clássico de Blob com ciclo no postMessage
          var url = URL.createObjectURL(new Blob([
            "onmessage = function (e) { e.data.eu = e.data; " +
            "postMessage({ ok: e.data.eu === e.data, n: e.data.n }); };"
          ]));
          var worker = new Worker(url);
          worker.onmessage = function (e) {
            out.push("worker:" + e.data.ok + e.data.n); done();
          };
          worker.postMessage({ n: 42 });
          done();
        </script></body></html>"#;
        let options = LoadOptions {
            origin: Some("https://miniapp.example.com".into()),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        assert_eq!(app.origin(), Some("https://miniapp.example.com"));
        // Clipboard pendente até o host bombear (nada de fingir):
        // escrita e leitura só resolvem no pump do host.
        assert_eq!(app.clipboard_pending(), 1);
        assert_eq!(app.clipboard_read_pending(), 1);
        let copied = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let copied2 = std::rc::Rc::clone(&copied);
        let mut host = crate::clipboard::ClosureClipboardHost::new(
            move |text: &str| {
                copied2.borrow_mut().push(text.to_string());
                Ok(())
            },
            || Ok("colado-456".to_string()),
            crate::clipboard::ClipboardPermission::Granted,
        );
        app.pump_clipboard_host(&mut host, 16);
        assert_eq!(*copied.borrow(), vec!["copiado-123".to_string()]);
        for i in 0..100 {
            app.tick(16 + i * 16);
            let status = app.doc().get_element_by_id("status").expect("status");
            if app.doc().text_content(status).contains("worker:true42") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        for want in [
            "clone:true",
            "vibrate:false",
            "ws:SyntaxError",
            "sse:credtrue",
            "wsPrivado:error",
            "wsPrivado:close1006",
            "clip:ok",
            "clipRead:colado-456",
            "idb:banana3",
            "worker:true42",
        ] {
            assert!(text.contains(want), "faltou {want} em: {text}");
        }
        assert_eq!(app.worker_active(), 1);
        app.close();
        assert!(app.closed);
        assert_eq!(app.worker_active(), 0);
        assert_eq!(app.ws_active(), 0);
        assert_eq!(app.sse_active(), 0);
    }

    #[test]
    fn integracao_webaudio_webgl_e_audio_element() {
        let html = r#"<html><body><div id="status">inicio</div>
          <canvas id="gl" width="64" height="48"></canvas>
          <audio id="som"></audio>
          <script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          // WebAudio: oscillator -> analyser -> destination
          var ctx = new AudioContext();
          out.push("rate:" + ctx.sampleRate);
          var osc = ctx.createOscillator();
          osc.frequency.value = 440;
          var analyser = ctx.createAnalyser();
          osc.connect(analyser);
          analyser.connect(ctx.destination);
          osc.start();
          ctx.resume().then(function () { out.push("audio:" + ctx.state); done(); });
          // decodeAudioData de WAV gerado na página
          function wavBytes() {
            var samples = 4800, bytes = new Uint8Array(44 + samples * 2);
            var view = new DataView(bytes.buffer);
            function tag(at, text) {
              for (var i = 0; i < 4; i++) bytes[at + i] = text.charCodeAt(i);
            }
            tag(0, "RIFF"); view.setUint32(4, 36 + samples * 2, true);
            tag(8, "WAVE"); tag(12, "fmt ");
            view.setUint32(16, 16, true); view.setUint16(20, 1, true);
            view.setUint16(22, 1, true); view.setUint32(24, 48000, true);
            view.setUint32(28, 96000, true); view.setUint16(32, 2, true);
            view.setUint16(34, 16, true); tag(36, "data");
            view.setUint32(40, samples * 2, true);
            for (var i = 0; i < samples; i++) {
              view.setInt16(44 + i * 2, 8000, true);
            }
            return bytes;
          }
          ctx.decodeAudioData(wavBytes().buffer).then(function (buffer) {
            out.push("decode:" + buffer.length + "x" + buffer.numberOfChannels);
            done();
          }).catch(function () { out.push("decode:erro"); done(); });
          // <audio> com data URI WAV
          var el = document.getElementById("som");
          el.addEventListener("loadedmetadata", function () {
            out.push("media:" + el.duration.toFixed(2)); done();
          });
          var bin = "";
          var wav = wavBytes();
          for (var i = 0; i < wav.length; i++) bin += String.fromCharCode(wav[i]);
          el.src = "data:audio/wav;base64," + btoa(bin);
          // WebGL1: triângulo gravado p/ replay validado
          var gl = document.getElementById("gl").getContext("webgl");
          out.push("gl:" + (gl !== null));
          var buffer = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
          gl.bufferData(gl.ARRAY_BUFFER,
            new Float32Array([0, 0.5, -0.5, -0.5, 0.5, -0.5]), gl.STATIC_DRAW);
          var vs = gl.createShader(gl.VERTEX_SHADER);
          gl.shaderSource(vs,
            "attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }");
          gl.compileShader(vs);
          var fs = gl.createShader(gl.FRAGMENT_SHADER);
          gl.shaderSource(fs,
            "precision mediump float; void main() { gl_FragColor = vec4(1.0); }");
          gl.compileShader(fs);
          var program = gl.createProgram();
          gl.attachShader(program, vs);
          gl.attachShader(program, fs);
          gl.linkProgram(program);
          gl.useProgram(program);
          var loc = gl.getAttribLocation(program, "p");
          gl.enableVertexAttribArray(loc);
          gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
          gl.viewport(0, 0, 64, 48);
          gl.clearColor(0, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          var pixels = new Uint8Array(4);
          gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
          out.push("glErr:" + gl.getError());
          done();
          </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        for i in 0..20 {
            app.tick(i * 50);
        }
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        for want in [
            "rate:48000",
            "audio:running",
            "decode:4800x1",
            "media:0.10",
            "gl:true",
            "glErr:0",
        ] {
            assert!(text.contains(want), "faltou {want} em: {text}");
        }
        // Relógio do grafo avançou no render offline do tick.
        assert!(
            app.audio_current_time() > 0.5,
            "{}",
            app.audio_current_time()
        );
        // Ducking de chamada liga no grafo.
        app.set_call_active(true);
        app.set_call_active(false);
        // Lote WebGL drenável p/ o replay do host.
        let canvas = app.doc().get_element_by_id("gl").expect("canvas");
        assert!(app.has_webgl(canvas));
        let frame = app.take_webgl_frame(canvas).expect("frame webgl");
        assert_eq!((frame.width, frame.height, frame.version), (64, 48, 1));
        assert!(
            frame
                .commands
                .iter()
                .any(|c| matches!(c, GlCommand::DrawArrays { .. })),
            "drawArrays no lote: {:?}",
            frame.commands.len()
        );
        assert_eq!(frame.read_pixels, vec![(0, 0, 1, 1)]);
        app.deliver_webgl_read_pixels(canvas, &[255, 0, 0, 255]);
        app.close();
    }
    #[test]
    fn integracao_wasm_ports_e_module_same_host() {
        let html = r#"<html><body><div id="status">inicio</div><div id="mod">-</div>
        <script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          // MessageChannel da página (poll do motor, sem Worker)
          var channel = new MessageChannel();
          channel.port1.onmessage = function (e) {
            out.push("port:" + e.data); done();
          };
          channel.port2.postMessage("ping");
          // WebAssembly na página
          var bytes = Uint8Array.from(atob(
            "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags="),
            function (c) { return c.charCodeAt(0); });
          WebAssembly.instantiate(bytes).then(function (r) {
            out.push("wasm:" + r.instance.exports.add(20, 22)); done();
          }).catch(function (e) { out.push("wasm:" + e.name); done(); });
          // WebAssembly no Worker
          var url = URL.createObjectURL(new Blob([
            "onmessage = function () {" +
            " var b = Uint8Array.from(atob(" +
            "'AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=')," +
            " function (c) { return c.charCodeAt(0); });" +
            " WebAssembly.instantiate(b).then(function (r) {" +
            "  postMessage(r.instance.exports.add(1, 2)); }); };"
          ]));
          var worker = new Worker(url);
          worker.onmessage = function (e) {
            out.push("workerWasm:" + e.data); done();
          };
          worker.postMessage(null);
          done();
        </script>
        <script type="module">
          import { valor } from "./lib.js";
          document.getElementById("mod").textContent = "module:" + valor;
        </script>
        </body></html>"#;
        let options = LoadOptions {
            origin: Some("https://miniapp.example.com".into()),
            worker_fetch: Some(Box::new(|href: &str| {
                if href.ends_with("/lib.js") {
                    Some(b"export const valor = 42;".to_vec())
                } else {
                    None
                }
            })),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        for i in 0..100 {
            app.tick(16 + i * 16);
            let status = app.doc().get_element_by_id("status").expect("status");
            if app.doc().text_content(status).contains("workerWasm:3") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        for want in ["port:ping", "wasm:42", "workerWasm:3"] {
            assert!(text.contains(want), "faltou {want} em: {text}");
        }
        let module_el = app.doc().get_element_by_id("mod").expect("mod");
        assert_eq!(app.doc().text_content(module_el), "module:42");
        app.close();
    }

    #[test]
    fn module_bare_e_filesystem_recusados() {
        let html = r#"<html><body><div id="x">?</div>
        <script type="module">
          import fs from "fs";
          document.getElementById("x").textContent = "importou";
        </script></body></html>"#;
        let options = LoadOptions {
            origin: Some("https://miniapp.example.com".into()),
            worker_fetch: Some(Box::new(|_| None)),
            ..LoadOptions::default()
        };
        let app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        let x = app.doc().get_element_by_id("x").expect("x");
        assert_eq!(app.doc().text_content(x), "?");
        assert!(
            !app.script_errors.is_empty(),
            "import bare tinha que falhar"
        );
    }

    #[test]
    fn integracao_cookies_credentials_e_blob_binario() {
        let modes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let modes2 = std::sync::Arc::clone(&modes);
        let html = r#"<html><body><div id="status">inicio</div><script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          document.cookie = "sessao=abc; Path=/";
          document.cookie = "segredo=x; Path=/; HttpOnly";
          out.push("cookie:" + document.cookie);
          fetch("/a", { credentials: "omit" }).then(function () {
            return fetch("/b", { credentials: "include" });
          }).then(function () {
            var xhr = new XMLHttpRequest();
            xhr.open("GET", "/c");
            xhr.withCredentials = true;
            xhr.onload = function () { out.push("xhr:ok"); done(); };
            xhr.send();
          }).catch(function (e) { out.push("fetch:" + e.message); done(); });
          // Blob/File binários byte-exatos (sem sobrescrever _bytes)
          var blob = new Blob([new Uint8Array([0, 159, 255, 65])],
            { type: "application/octet-stream" });
          blob.arrayBuffer().then(function (buf) {
            out.push("blob:" + Array.from(new Uint8Array(buf)).join(","));
            var clone = structuredClone(blob);
            return clone.arrayBuffer();
          }).then(function (buf) {
            out.push("cloneBlob:" + Array.from(new Uint8Array(buf)).join(","));
            done();
          });
          fetch("/upload", { method: "POST", body: blob });
          done();
        </script></body></html>"#;
        let options = LoadOptions {
            origin: Some("https://miniapp.example.com".into()),
            network_blocking: true,
            network: Some(Box::new(move |req, mode| {
                modes2
                    .lock()
                    .map(|mut m| m.push((req.url.clone(), format!("{mode:?}"), req.body.clone())))
                    .ok();
                Ok(crate::fetch::PageResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: Vec::new(),
                    body: b"ok".to_vec(),
                    url: req.url.clone(),
                })
            })),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        app.tick(16);
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        assert!(text.contains("cookie:sessao=abc"), "{text}");
        assert!(!text.contains("segredo"), "HttpOnly vazou: {text}");
        assert!(text.contains("blob:0,159,255,65"), "{text}");
        assert!(text.contains("cloneBlob:0,159,255,65"), "{text}");
        assert!(text.contains("xhr:ok"), "{text}");
        let seen = modes.lock().expect("modes").clone();
        assert!(
            seen.iter().any(|(u, m, _)| u == "/a" && m == "Omit"),
            "{seen:?}"
        );
        assert!(
            seen.iter().any(|(u, m, _)| u == "/b" && m == "Include"),
            "{seen:?}"
        );
        assert!(
            seen.iter().any(|(u, m, _)| u == "/c" && m == "Include"),
            "{seen:?}"
        );
        assert!(
            seen.iter()
                .any(|(u, _, b)| u == "/upload" && b.as_deref() == Some(&[0, 159, 255, 65][..])),
            "body Blob binário: {seen:?}"
        );
        app.close();
    }

    #[test]
    fn integracao_storage_host_commands_e_plataforma() {
        let html = r#"<html><body><div id="status">inicio</div><script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          var wa = Telegram.WebApp;
          wa.SecureStorage.setItem("chave", "valor1", function () {
            wa.SecureStorage.removeItem("chave", function () {
              wa.SecureStorage.getItem("chave", function (err, value, canRestore) {
                out.push("canRestore:" + canRestore);
                wa.SecureStorage.restoreItem("chave", function (err2, restored) {
                  out.push("restored:" + restored); done();
                });
              });
            });
          });
          wa.invokeCustomMethod("meuMetodo", { a: 1 }, function (err, result) {
            out.push("custom:" + (result && result.ok)); done();
          });
          wa.BiometricManager.init(function () {
            out.push("bioInited:" + wa.BiometricManager.isInited);
            out.push("bioAvail:" + wa.BiometricManager.isBiometricAvailable);
            done();
          });
          wa.Accelerometer.start({ refresh_rate: 100 }, function (started) {
            out.push("accel:" + started); done();
          });
          done();
        </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        app.tick(16);
        let commands = app.take_host_commands();
        assert!(
            commands.iter().any(|c| matches!(
                c,
                MiniAppHostCommand::SecureStorageRestore { key, .. } if key == "chave"
            )),
            "{commands:?}"
        );
        let custom_id = commands.iter().find_map(|c| match c {
            MiniAppHostCommand::InvokeCustomMethod {
                method,
                callback_id,
                ..
            } if method == "meuMetodo" => Some(*callback_id),
            _ => None,
        });
        assert!(custom_id.is_some(), "{commands:?}");
        // Desktop sem hardware: sensor falha honesto, sem comando.
        assert!(
            !commands
                .iter()
                .any(|c| matches!(c, MiniAppHostCommand::SensorStart { .. })),
            "{commands:?}"
        );
        let restore_id = commands.iter().find_map(|c| match c {
            MiniAppHostCommand::SecureStorageRestore { callback_id, .. } => Some(*callback_id),
            _ => None,
        });
        app.deliver_secure_storage_restore(
            "chave",
            restore_id.flatten(),
            true,
            Some("valor1".to_string()),
        );
        app.deliver_custom_method_result(custom_id.flatten(), Ok(json!({ "ok": true })));
        app.tick(32);
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        for want in [
            "canRestore:true",
            "restored:valor1",
            "custom:true",
            "bioInited:true",
            "bioAvail:false",
            "accel:false",
        ] {
            assert!(text.contains(want), "faltou {want} em: {text}");
        }
        app.close();
    }
    #[test]
    fn integracao_worklet_blob_e_reduction() {
        let html = r#"<html><body><div id="status">inicio</div><script>
          var out = [];
          function done() {
            document.getElementById("status").textContent = out.join(" ");
          }
          var ctx = new AudioContext();
          var code = "class P extends AudioWorkletProcessor {" +
            " constructor() { super();" +
            "  this.port.onmessage = (e) => this.port.postMessage('eco:' + e.data); }" +
            " process(inputs, outputs) {" +
            "  outputs[0][0].fill(0.5); return true; } }" +
            "registerProcessor('p', P);";
          var url = URL.createObjectURL(new Blob([code]));
          ctx.audioWorklet.addModule(url).then(function () {
            out.push("module:ok");
            var node = new AudioWorkletNode(ctx, "p");
            node.port.onmessage = function (e) {
              out.push("worklet:" + e.data); done();
            };
            var comp = ctx.createDynamicsCompressor();
            window.__comp = comp;
            node.connect(comp);
            comp.connect(ctx.destination);
            node.port.postMessage("oi");
            return ctx.resume();
          }).catch(function (e) { out.push("module:" + e.message); done(); });
          done();
        </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |_| None).expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        for i in 0..60 {
            app.tick(16 + i * 16);
            let status = app.doc().get_element_by_id("status").expect("status");
            if app.doc().text_content(status).contains("worklet:eco:oi") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        assert!(text.contains("module:ok"), "{text}");
        assert!(text.contains("worklet:eco:oi"), "{text}");
        app.close();
    }

    struct FakeGlHost;
    impl crate::webgl::SyncGlHost for FakeGlHost {
        fn replay_and_read_pixels(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            _commands: &[GlCommand],
            request: &crate::webgl::ReadPixelsRequest,
        ) -> Option<Vec<u8>> {
            Some(vec![9u8; (request.width * request.height * 4) as usize])
        }
        fn replay_and_get_buffer_sub_data(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            _commands: &[GlCommand],
            _target: u32,
            _offset: i64,
            size: usize,
        ) -> Option<Vec<u8>> {
            Some(vec![7u8; size])
        }
        fn replay_and_query_result(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            _commands: &[GlCommand],
            _query_id: u32,
        ) -> Option<(bool, u64)> {
            Some((true, 3))
        }
        fn replay_and_client_wait_sync(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            _commands: &[GlCommand],
            _sync_id: u32,
            _flags: u32,
            _timeout_ns: u64,
        ) -> Option<u32> {
            Some(0x911A)
        }
    }

    #[test]
    fn integracao_webgl_sync_e_fontes() {
        let html = r#"<html><body><div id="status">inicio</div>
          <canvas id="gl" width="32" height="32"></canvas>
          <canvas id="src" width="4" height="4"></canvas>
          <video id="vid" width="8" height="6"></video>
        <script>
          var out = [];
          var gl = document.getElementById("gl").getContext("webgl");
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          var px = new Uint8Array(4);
          gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          out.push("syncPx:" + px[0]);
          var tex = gl.createTexture();
          gl.bindTexture(gl.TEXTURE_2D, tex);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
            gl.UNSIGNED_BYTE, document.getElementById("src"));
          gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA,
            gl.UNSIGNED_BYTE, document.getElementById("vid"));
          document.getElementById("status").textContent = out.join(" ");
        </script></body></html>"#;
        let options = LoadOptions {
            webgl_sync_host: Some(Box::new(FakeGlHost)),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        let status = app.doc().get_element_by_id("status").expect("status");
        assert!(
            app.doc().text_content(status).contains("syncPx:9"),
            "{}",
            app.doc().text_content(status)
        );
        let canvas = app.doc().get_element_by_id("gl").expect("canvas");
        let frame = app.take_webgl_frame(canvas).expect("frame");
        assert!(
            frame
                .image_source_details
                .iter()
                .any(|d| d.kind == crate::webgl::TexSourceKind::Canvas),
            "{:?}",
            frame.image_source_details
        );
        assert!(
            frame
                .image_source_details
                .iter()
                .any(|d| d.kind == crate::webgl::TexSourceKind::Video),
            "{:?}",
            frame.image_source_details
        );
        app.close();
    }

    /// Prova GL real do caminho egui/desktop: contexto EGL
    /// surfaceless (llvmpipe) corrente na thread do motor — a
    /// mesma situação do `update()` da egui com `cc.gl` — e
    /// página JS desenhando e lendo no MESMO turno do script de
    /// carga, sem tick, sem paint e sem `deliver_*` antes da
    /// asserção. Sem EGL surfaceless no ambiente, declara e pula.
    #[cfg(all(feature = "webgl-glow", target_os = "linux"))]
    #[test]
    fn webgl_read_pixels_sincrono_mesmo_turno_gl_real() {
        use crate::webgl::{gl_context_current, GlowSyncHost};
        let Some(egl) = crate::webgl::EglTestContext::new() else {
            eprintln!("sem EGL surfaceless neste ambiente: prova GL real pulada");
            return;
        };
        assert!(gl_context_current(), "contexto EGL deveria estar corrente");
        let host = GlowSyncHost::new(std::sync::Arc::clone(&egl.gl));
        let replays = host.replays();
        let html = r#"<html><body><div id="status">inicio</div>
          <canvas id="a" width="8" height="8"></canvas>
          <canvas id="b" width="4" height="4"></canvas>
        <script>
          var out = [];
          var gl = document.getElementById("a").getContext("webgl2");
          gl.viewport(0, 0, 8, 8);
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          var px = new Uint8Array(4);
          gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          out.push("clear:" + px[0] + "," + px[1] + "," + px[2] + "," + px[3]);
          var vs = gl.createShader(gl.VERTEX_SHADER);
          gl.shaderSource(vs, "attribute vec2 p;" +
            "void main() { gl_Position = vec4(p, 0.0, 1.0); }");
          gl.compileShader(vs);
          var fs = gl.createShader(gl.FRAGMENT_SHADER);
          gl.shaderSource(fs, "precision mediump float;" +
            "void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }");
          gl.compileShader(fs);
          var prog = gl.createProgram();
          gl.attachShader(prog, vs); gl.attachShader(prog, fs);
          gl.linkProgram(prog); gl.useProgram(prog);
          var buf = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, buf);
          gl.bufferData(gl.ARRAY_BUFFER,
            new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
          var loc = gl.getAttribLocation(prog, "p");
          gl.enableVertexAttribArray(loc);
          gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          gl.readPixels(4, 4, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          out.push("draw:" + px[0] + "," + px[1] + "," + px[2] + "," + px[3]);
          var data = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, data);
          gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([1.5, -2.25]),
            gl.STATIC_DRAW);
          var back = new Float32Array(2);
          gl.getBufferSubData(gl.ARRAY_BUFFER, 0, back);
          out.push("buf:" + back[0] + "," + back[1]);
          gl.finish();
          var fence = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
          var status = gl.clientWaitSync(fence, gl.SYNC_FLUSH_COMMANDS_BIT, 100000000);
          out.push("fence:" + (status === gl.ALREADY_SIGNALED ||
            status === gl.CONDITION_SATISFIED ? "signaled" : status));
          var query = gl.createQuery();
          gl.bindBuffer(gl.ARRAY_BUFFER, buf);
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.beginQuery(gl.ANY_SAMPLES_PASSED, query);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          gl.endQuery(gl.ANY_SAMPLES_PASSED);
          gl.readPixels(4, 4, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          out.push("queryDraw:" + px[0] + "," + px[1]);
          gl.finish();
          var available = false, result = 0;
          for (var i = 0; i < 1000 && !available; i++) {
            available = gl.getQueryParameter(query, gl.QUERY_RESULT_AVAILABLE);
            if (available) result = gl.getQueryParameter(query, gl.QUERY_RESULT);
          }
          out.push("query:" + available + ":" + (result > 0));
          var glb = document.getElementById("b").getContext("webgl");
          glb.viewport(0, 0, 4, 4);
          glb.clearColor(0, 0, 1, 1);
          glb.clear(glb.COLOR_BUFFER_BIT);
          var pxb = new Uint8Array(4);
          glb.readPixels(0, 0, 1, 1, glb.RGBA, glb.UNSIGNED_BYTE, pxb);
          out.push("canvasB:" + pxb[0] + "," + pxb[1] + "," + pxb[2] + "," + pxb[3]);
          var tex = gl.createTexture();
          gl.bindTexture(gl.TEXTURE_2D, tex);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
            gl.UNSIGNED_BYTE, document.getElementById("b"));
          var sentinel = new Uint8Array([77, 77, 77, 77]);
          gl.readPixels(4, 4, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, sentinel);
          out.push("texNode:" + sentinel[0]);
          document.getElementById("status").textContent = out.join(" ");
        </script></body></html>"#;
        let options = LoadOptions {
            webgl_sync_host: Some(Box::new(host)),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        // Sem tick/paint/deliver: tudo abaixo já estava no DOM ao
        // fim do turno do script de carga = mesmo turno JS.
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        for expected in [
            "clear:255,0,0,255",
            "draw:0,255,0,255",
            "buf:1.5,-2.25",
            "fence:signaled",
            "queryDraw:0,255",
            "query:true:true",
            "canvasB:0,0,255,255",
            // Lote com texImage de nó: recusa síncrona honesta,
            // array intacto; o replay assíncrono resolve a fonte.
            "texNode:77",
        ] {
            assert!(text.contains(expected), "faltou {expected} em: {text}");
        }
        // Mesmo FBO que o PaintCallback compõe: a superfície do
        // canvas A no mapa compartilhado já tem o triângulo verde.
        let canvas_a = app.doc().get_element_by_id("a").expect("canvas a");
        let js_node = app.webgl_js_node(canvas_a).expect("js_node a");
        {
            let mut map = replays.lock().expect("mapa de replays");
            assert_eq!(map.len(), 2, "um replay por canvas, sem mistura");
            let engine = map.get_mut(&js_node).expect("replay do canvas a");
            let (width, height, rgba) = engine.surface_rgba().expect("superfície a");
            assert_eq!((width, height), (8, 8));
            let center = ((4 * width + 4) * 4) as usize;
            assert_eq!(&rgba[center..center + 4], &[0, 255, 0, 255]);
        }
        // O lote recusado voltou p/ a fila assíncrona (texImage de
        // nó + readPixels), nada se perdeu.
        app.tick(16);
        let frame = app.take_webgl_frame(canvas_a).expect("frame a");
        assert_eq!(frame.js_node, js_node);
        assert!(
            frame
                .image_source_details
                .iter()
                .any(|d| d.kind == crate::webgl::TexSourceKind::Canvas),
            "{:?}",
            frame.image_source_details
        );
        app.close();
    }

    /// Sem contexto GL corrente na thread, o host síncrono recusa
    /// sem chamar GL: o array fica intacto no turno e os comandos
    /// voltam p/ o replay assíncrono do PaintCallback.
    #[cfg(all(feature = "webgl-glow", target_os = "linux"))]
    #[test]
    fn webgl_sync_sem_contexto_corrente_cai_para_assincrono() {
        use crate::webgl::{gl_context_current, GlowSyncHost};
        // Glow real carregado, mas contexto liberado desta
        // thread: a guarda tem que recusar sem chamar GL (se
        // chamasse, o replay zeraria o array em vez de recusar).
        let Some(egl) = crate::webgl::EglTestContext::new() else {
            eprintln!("sem EGL surfaceless neste ambiente: prova pulada");
            return;
        };
        let host = GlowSyncHost::new(std::sync::Arc::clone(&egl.gl));
        egl.release_current();
        assert!(
            !gl_context_current(),
            "pré-condição: nenhum contexto corrente nesta thread"
        );
        let html = r#"<html><body><div id="status">inicio</div>
          <canvas id="gl" width="4" height="4"></canvas>
        <script>
          var gl = document.getElementById("gl").getContext("webgl");
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          var px = new Uint8Array([77, 77, 77, 77]);
          gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          document.getElementById("status").textContent = "px:" + px[0];
        </script></body></html>"#;
        let options = LoadOptions {
            webgl_sync_host: Some(Box::new(host)),
            ..LoadOptions::default()
        };
        let mut app = MiniApp::load_with_options(html, &init_demo(), 400.0, |_| None, options)
            .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        let status = app.doc().get_element_by_id("status").expect("status");
        assert_eq!(app.doc().text_content(status), "px:77");
        let canvas = app.doc().get_element_by_id("gl").expect("canvas");
        app.tick(16);
        let frame = app.take_webgl_frame(canvas).expect("frame");
        assert!(
            frame.commands.len() >= 2,
            "clear+readPixels voltaram p/ a fila: {:?}",
            frame.commands.len()
        );
        app.close();
    }

    #[test]
    fn quotas_device_e_secure() {
        let mut items = String::new();
        for i in 0..11 {
            items.push_str(&format!(
                "wa.SecureStorage.setItem('k{i}', 'v', function (e) {{ out.push('s{i}:' + (e || 'ok')); done(); }});"
            ));
        }
        let html = format!(
            r#"<html><body><div id="status">inicio</div><script>
          var out = [];
          function done() {{
            document.getElementById("status").textContent = out.join(" ");
          }}
          var wa = Telegram.WebApp;
          {items}
          done();
        </script></body></html>"#
        );
        let mut app = MiniApp::load(&html, &init_demo(), 400.0, |_| None).expect("carrega");
        app.tick(16);
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        assert!(text.contains("s9:ok"), "{text}");
        assert!(text.contains("s10:QUOTA_EXCEEDED"), "{text}");
        app.close();
    }

    #[test]
    fn video_frame_corrente_teximage_drawimage_e_playback() {
        // Fixture MP4 real (vermelho 0–0,5 s, azul 0,5–1 s, AAC).
        let fixture = crate::video::VIDEO_FIXTURE_B64;
        let html = r#"<html><body><div id="status">inicio</div>
          <video id="vid" src="v.mp4" muted loop playsinline></video>
          <canvas id="gl" width="64" height="48"></canvas>
          <canvas id="c2" width="64" height="48"></canvas>
        <script>
          var out = [];
          var vid = document.getElementById("vid");
          vid.addEventListener("loadedmetadata", function () {
            out.push("meta:" + vid.videoWidth + "x" + vid.videoHeight +
              ":" + vid.readyState + ":" + vid.duration.toFixed(1));
          });
          vid.addEventListener("canplay", function () { out.push("canplay"); });
          vid.addEventListener("ended", function () { out.push("ended"); });
          out.push("canPlay:" + vid.canPlayType("video/mp4") + "/" +
            vid.canPlayType('video/mp4; codecs="avc1.640028"') + "/" +
            (vid.canPlayType("video/webm") || "nao"));
          // drawImage sem frame: InvalidStateError honesto.
          var solto = document.createElement("video");
          try {
            document.getElementById("c2").getContext("2d").drawImage(solto, 0, 0);
            out.push("drawSemFrame:ok");
          } catch (e) { out.push("drawSemFrame:" + e.name); }
          window.__snap = function (label) {
            var gl = document.getElementById("gl").getContext("webgl");
            var tex = gl.createTexture();
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
              gl.UNSIGNED_BYTE, vid);
            gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA,
              gl.UNSIGNED_BYTE, vid);
            var ctx = document.getElementById("c2").getContext("2d");
            ctx.drawImage(vid, 0, 0, 64, 48);
            ctx.drawImage(vid, 16, 12, 32, 24, 0, 0, 32, 24);
            out.push(label + ":t=" + vid.currentTime.toFixed(2) +
              ":paused=" + vid.paused + ":rs=" + vid.readyState);
            document.getElementById("status").textContent = out.join(" ");
          };
          vid.play();
        </script></body></html>"#;
        let mut app = MiniApp::load(html, &init_demo(), 400.0, |src| {
            if src == "v.mp4" {
                decode_base64(fixture)
            } else {
                None
            }
        })
        .expect("carrega");
        assert!(app.script_errors.is_empty(), "{:?}", app.script_errors);
        let vid = app.doc().get_element_by_id("vid").expect("video");
        assert!(app.has_video(vid), "player carregado via resource");
        let state = app.video_state(vid).expect("estado");
        assert_eq!((state.video_width, state.video_height), (64, 48));
        assert_eq!(state.ready_state, 4);
        assert!((state.duration - 1.0).abs() < 0.15);
        // Frame inicial vermelho (pixel conferido).
        let frame = app.video_frame(vid).expect("frame");
        let px = frame.pixel(32, 24).expect("pixel");
        assert!(px[0] > 180 && px[2] < 80, "{px:?}");
        let version0 = app.video_frame_version(vid);

        // Snapshot em t~0: texImage2D/drawImage do frame corrente.
        app.runtime.eval("__snap('a')").expect("snap a");
        app.sync();
        let gl = app.doc().get_element_by_id("gl").expect("gl");
        let frame_gl = app.take_webgl_frame(gl).expect("frame webgl");
        assert!(
            frame_gl.image_source_details.iter().any(|d| {
                d.kind == crate::webgl::TexSourceKind::Video
                    && d.width == 64
                    && d.height == 48
                    && d.node == Some(vid)
            }),
            "{:?}",
            frame_gl.image_source_details
        );
        let c2 = app.doc().get_element_by_id("c2").expect("c2");
        let scene = app.canvas_scene(c2).expect("cena canvas");
        assert!(
            scene.layers().iter().any(|layer| matches!(
                layer,
                crate::canvas::CanvasLayer::Image { node, src: Some(_), .. } if *node == vid
            )),
            "drawImage(video) com crop vira camada: {:?}",
            scene.layers()
        );

        // Playback: ticks avançam relógio e frame vira azul.
        for tick in 1..=8 {
            app.tick(tick * 100);
        }
        assert!(app.video_frame_version(vid) > version0);
        let state = app.video_state(vid).expect("estado");
        assert!(state.current_time > 0.6, "{}", state.current_time);
        assert!(!state.paused);
        let px = app
            .video_frame(vid)
            .expect("frame azul")
            .pixel(32, 24)
            .expect("pixel");
        assert!(px[2] > 180 && px[0] < 80, "{px:?}");

        // Pause congela; seek p/ trás volta ao vermelho.
        app.runtime
            .eval("document.getElementById('vid').pause()")
            .ok();
        app.sync();
        let frozen = app.video_frame_version(vid);
        app.tick(900);
        app.tick(1000);
        assert_eq!(app.video_frame_version(vid), frozen);
        app.runtime
            .eval("document.getElementById('vid').currentTime = 0.1")
            .ok();
        app.sync();
        let px = app
            .video_frame(vid)
            .expect("frame seek")
            .pixel(32, 24)
            .expect("pixel");
        assert!(px[0] > 180 && px[2] < 80, "seek p/ trás: {px:?}");

        app.runtime.eval("__snap('b')").expect("snap b");
        app.sync();
        let status = app.doc().get_element_by_id("status").expect("status");
        let text = app.doc().text_content(status);
        assert!(text.contains("meta:64x48:4:1.0"), "{text}");
        assert!(text.contains("canplay"), "{text}");
        assert!(text.contains("canPlay:maybe/probably/nao"), "{text}");
        assert!(text.contains("drawSemFrame:InvalidStateError"), "{text}");
        assert!(text.contains("a:t=0.00:paused=false:rs=4"), "{text}");
        app.close();
        assert!(!app.has_video(vid), "close libera o player");
    }
}

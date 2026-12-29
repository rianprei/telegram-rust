//! Telegram Rust — cliente Telegram 100% Rust puro.
//!
//! Protocolo MTProto via grammers (sem TDLib/C++), UI nativa egui
//! fiel ao Telegram Desktop: lista de chats à esquerda (pastas,
//! busca global, presença, rascunhos), conversa à direita (reações,
//! responder/editar/excluir/encaminhar/fixar, recibos ✓/✓✓,
//! stickers), composer embaixo. Android 16: pane único + voltar.
//!
//! Login com o número do próprio usuário: telefone → código →
//! senha 2FA, digitados aqui no app. `api_id`/`api_hash` são do
//! app do usuário em my.telegram.org (env ou config local 0600).
//!
//! Atalhos (estilo Telegram Desktop):
//! - Ctrl+K: focar a busca (Enter na busca = busca global de mensagens)
//! - Ctrl+1: pasta "Todas"; Ctrl+2..9: pastas seguintes, na ordem das abas
//! - Esc: fecha painel/modal, cancela responder/editar, volta da conversa
//! - Enter ou Ctrl+Enter: envia; Shift+Enter: quebra linha
//! - ↑ com o composer vazio: edita a última mensagem própria

pub(crate) mod call_media;
pub(crate) mod call_ui;
pub(crate) mod color_emoji;
#[cfg(not(target_os = "android"))]
pub(crate) mod desktop;
pub(crate) mod icons;
pub(crate) mod interaction;
pub(crate) mod media_ui;
pub(crate) mod miniapp_ui;
pub(crate) mod runner;
pub(crate) mod sticker_player;
pub(crate) mod sticker_tgs;
pub(crate) mod sticker_webm;
pub(crate) mod surface_ui;
pub(crate) mod theme;
pub(crate) mod voice;
pub(crate) mod widgets;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{self, Align, Color32, CornerRadius, Layout, RichText, Vec2};
use icons::Icon;
use serde::{Deserialize, Serialize};
use sticker_player::StickerPlayer;
use telegram_core::config::Config;
use telegram_core::gif_search::{self, GifPanelState};
use telegram_core::model::{
    avatar_color_index, entity_byte_range, hh_mm, initials, ButtonKind, CallKind, CallPhase,
    CallSummary, ChatInfo, ChatKind, ChatSummary, ContactItem, EntityKind, FolderDraft, FolderItem,
    LastSeenKind, MediaKind, MessageEntityItem, MessageItem, OwnProfile, ReactionItem,
    SearchFilterKind, SearchHit, StickerInfo, StickerItem, StickerKind, WebAppButton,
};
use telegram_core::qr_login::QrMatrix;
use telegram_core::secret::{SecretChatStatus, SecretChatSummary, SecretMessageItem};
use telegram_core::service::{load_config, Command, Event, Service};
use telegram_core::service::{ExtendedCommand, ExtendedEvent, SendMediaKind};
use telegram_core::{
    ReportOptionItem, ReportReasonKind, SurfaceCommand, SurfaceEvent, TwoFactorStatus,
};
use theme::Palette;

/// Reações rápidas do menu de contexto. A fonte de emoji do egui
/// (Noto Emoji monocromática) renderiza todas estas.
const QUICK_REACTIONS: [&str; 7] = ["❤️", "👍", "👎", "🔥", "🥰", "👏", "😁"];

#[cfg(not(target_os = "android"))]
fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            print_help();
            return Ok(());
        }
        Some("--version" | "-V") => {
            println!("telegram-rust {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("config-check") => {
            let cfg = load_config();
            println!(
                "api_id: {}\napi_hash: {}",
                cfg.api_id.map(|_| "configurado").unwrap_or("FALTANDO"),
                cfg.api_hash
                    .as_ref()
                    .map(|_| "configurado")
                    .unwrap_or("FALTANDO"),
            );
            println!("config: {}", telegram_core::config::config_dir().display());
            println!("dados:  {}", telegram_core::config::data_dir().display());
            return Ok(());
        }
        _ => {}
    }
    let screenshot = args
        .iter()
        .position(|a| a == "--screenshot")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let demo = screenshot.is_some() || args.iter().any(|a| a == "--demo");

    let window_size = std::env::var("TG_WINDOW_SIZE")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?])
        })
        .unwrap_or_else(|| {
            // Tamanho lembrado (oficial); demo/screenshot usa o padrão.
            if demo {
                interaction::WINDOW_DEFAULT
            } else {
                let saved = UiSettings::load();
                if saved.window_width >= interaction::WINDOW_MIN[0]
                    && saved.window_height >= interaction::WINDOW_MIN[1]
                {
                    [saved.window_width, saved.window_height]
                } else {
                    interaction::WINDOW_DEFAULT
                }
            }
        });
    runner::run(
        egui::ViewportBuilder::default()
            .with_title("Telegram Rust")
            .with_inner_size(window_size)
            .with_min_inner_size(interaction::WINDOW_MIN),
        Box::new(move |ctx, gl| {
            theme::install_fonts(ctx);
            theme::apply(ctx, true, 1.0);
            let mut app = App::new(demo, Some(gl));
            app.screenshot = screenshot.map(|path| (path, Instant::now()));
            Box::new(move |ctx| app.update(ctx))
        }),
    )
}

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: android_activity::AndroidApp) {
    // Ponteiros p/ o hook JNI de permissão RECORD_AUDIO (ver
    // call_media::request_record_audio_permission).
    call_media::register_android_jni(app.vm_as_ptr(), app.activity_as_ptr());
    let _ = runner::run(
        egui::ViewportBuilder::default().with_title("Telegram Rust"),
        app,
        Box::new(|ctx, gl| {
            theme::install_fonts(ctx);
            theme::apply(ctx, true, 1.0);
            let mut app = App::new(false, Some(gl));
            Box::new(move |ctx| app.update(ctx))
        }),
    );
}

fn print_help() {
    println!(
        "telegram-rust {v} — cliente Telegram 100% Rust puro (MTProto/grammers)\n\n\
         USO:\n  telegram-rust               abre a UI\n  \
         telegram-rust --demo        UI com dados de demonstração (sem login)\n  \
         telegram-rust --screenshot <png>  captura a demo e fecha\n  \
         TG_DEMO_VIEW=call|secret|chat|light|modal|forward|menu|surface|rich|drawer|info|info-light|settings|settings-list|contacts|archived|list|list-search|chat-menu|search|select|emoji|emoji-light|stickers|gif|reply|edit|attach|voice|login|qr|phone|calls|shortcuts|media|inline-emoji|conversa  vista da demo\n  \
         telegram-rust config-check  mostra se api_id/api_hash estão configurados\n  \
         TG_DEMO_HISTORY=N TG_DEMO_CHATS=N  demo grande (scroll/lista)\n  \
         TG_PERF=1 TG_PERF_MODE=type|scroll  CPU de frame em stderr\n\n\
         ATALHOS: Ctrl+K busca · Ctrl+1..9 pastas · Esc volta/fecha ·\n\
         Enter envia (Shift+Enter quebra) · ↑ no composer vazio edita a última.\n\n\
         LOGIN: crie seu app em https://my.telegram.org e informe api_id/api_hash\n\
         na tela inicial (ou TG_API_ID/TG_API_HASH). Depois telefone + código + 2FA.",
        v = env!("CARGO_PKG_VERSION")
    );
}

/// Configurações da UI persistidas em `data_dir()/ui-settings.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct UiSettings {
    dark: bool,
    font_scale: f32,
    notifications: bool,
    /// Escala de interface separada do tamanho de fonte (0.75–3.0
    /// no oficial; aqui aplicada como zoom egui limitado).
    interface_scale: f32,
    accent_idx: usize,
    wallpaper_idx: usize,
    enter_sends: bool,
    animations: bool,
    language: String,
    proxy: String,
    passcode: bool,
    show_stories: bool,
    // --- Wave 2A2 ---
    bubble_radius: f32,
    large_emoji: bool,
    notify_sound: bool,
    notify_preview: bool,
    auto_dl_photos: bool,
    auto_dl_videos: bool,
    auto_dl_files: bool,
    keep_archived_unmuted: bool,
    archived_show_unread: bool,
    ghost_deleted: bool,
    ghost_edited: bool,
    proxies: Vec<ProxyEntry>,
    active_proxy: Option<usize>,
    /// Hash local do código de bloqueio (só trava a UI neste
    /// aparelho; não cifra a sessão — declarado na tela).
    passcode_hash: String,
    close_to_tray: bool,
    /// Proxy falhou -> tentar conexão direta (declarado na tela).
    proxy_fallback_direct: bool,
    // --- Geometria lembrada (oficial: janela/lista/3ª coluna) ---
    /// Largura da lista arrastada (0 = razão 5/14 automática).
    list_width: f32,
    /// Largura da 3ª coluna de informações (292–392).
    info_width: f32,
    /// Tamanho da janela (0 = padrão oficial 800×600).
    window_width: f32,
    window_height: f32,
}

/// Proxy salvo localmente (SOCKS5/HTTP/MTProxy). O core consome via
/// relay local + transporte obfuscated2 (ver telegram-core::proxy).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct ProxyEntry {
    kind: String,
    host: String,
    port: String,
    user: String,
    secret: String,
}

impl ProxyEntry {
    fn to_config(&self, fallback_direct: bool) -> Option<telegram_core::ProxyConfig> {
        let kind = telegram_core::ProxyKind::parse(&self.kind)?;
        let port = self.port.trim().parse::<u16>().ok()?;
        if self.host.trim().is_empty() {
            return None;
        }
        Some(telegram_core::ProxyConfig {
            kind,
            host: self.host.trim().to_string(),
            port,
            username: self.user.trim().to_string(),
            password: self.secret.trim().to_string(),
            fallback_direct,
        })
    }
}

impl Default for ProxyEntry {
    fn default() -> Self {
        Self {
            kind: "SOCKS5".into(),
            host: String::new(),
            port: String::new(),
            user: String::new(),
            secret: String::new(),
        }
    }
}

/// Registro local de chamada (histórico da tela Chamadas; o core
/// ainda não expõe `messages.getCallLog` — declarado na tela).
#[derive(Clone)]
struct CallLogEntry {
    chat_id: String,
    name: String,
    date: i64,
    outgoing: bool,
    missed: bool,
    video: bool,
    duration_secs: i64,
}

/// Mensagem apagada/editada guardada só localmente (ghost mode).
#[derive(Clone)]
struct GhostMsg {
    chat_id: String,
    chat_name: String,
    text: String,
    date: i64,
    edited: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            dark: true,
            font_scale: 1.0,
            notifications: true,
            interface_scale: 1.0,
            accent_idx: 0,
            wallpaper_idx: 0,
            enter_sends: true,
            animations: true,
            language: "Português (Brasil)".into(),
            proxy: String::new(),
            passcode: false,
            show_stories: true,
            bubble_radius: 6.0,
            large_emoji: true,
            notify_sound: true,
            notify_preview: true,
            auto_dl_photos: true,
            auto_dl_videos: false,
            auto_dl_files: false,
            keep_archived_unmuted: true,
            archived_show_unread: true,
            ghost_deleted: false,
            ghost_edited: false,
            proxies: Vec::new(),
            active_proxy: None,
            passcode_hash: String::new(),
            close_to_tray: false,
            proxy_fallback_direct: false,
            list_width: 0.0,
            info_width: 340.0,
            window_width: 0.0,
            window_height: 0.0,
        }
    }
}

impl UiSettings {
    fn load() -> Self {
        let path = telegram_core::config::data_dir().join("ui-settings.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let dir = telegram_core::config::data_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            if let Ok(json) = serde_json::to_string_pretty(self) {
                // 0600: o arquivo guarda o secret do proxy ativo.
                let _ = telegram_core::config::write_private(
                    &dir.join("ui-settings.json"),
                    json.as_bytes(),
                );
            }
        }
    }
}

/// Rascunhos por chat persistidos em `data_dir()/drafts.json`.
fn load_drafts() -> HashMap<String, String> {
    let path = telegram_core::config::data_dir().join("drafts.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_drafts(drafts: &HashMap<String, String>) {
    let dir = telegram_core::config::data_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(json) = serde_json::to_string(drafts) {
            let _ = std::fs::write(dir.join("drafts.json"), json);
        }
    }
}

/// Fallback de notificação via `notify-send` (sem clique). O caminho
/// principal é o D-Bus em `desktop.rs` (clique abre a conversa).
#[cfg(not(target_os = "android"))]
fn notify_desktop(title: &str, body: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "Telegram Rust", title, body])
        .spawn();
}

#[cfg(target_os = "android")]
fn notify_desktop(_title: &str, _body: &str) {}

#[derive(PartialEq, Clone, Copy)]
enum Screen {
    Setup,
    Phone,
    Code,
    Password,
    Main,
}

/// Ação pedida pelo menu de contexto / chips de uma bolha.
enum MsgAction {
    Download(i32),
    Reply(MessageItem),
    Edit(MessageItem),
    Delete(i32),
    Forward(i32),
    Pin(i32, bool),
    Copy(String),
    React(i32, Option<String>),
    OpenWebApp(WebAppButton),
    VotePoll(i32, Vec<Vec<u8>>),
    Translate(MessageItem),
    Comments(i32),
    Select(i32),
    JumpTo(i32),
    Callback(i32, Vec<u8>),
    OpenUrl(String),
    OpenChat(String),
    Report(i32),
    ToggleChecklist(i32, i32),
    SendText(String),
}

/// Ação do menu de contexto de uma linha da lista / topbar.
#[derive(Clone)]
enum ChatAction {
    Archive(String, bool),
    Mute(String, Option<i64>),
    PinChat(String, bool),
    MarkUnread(String, bool),
    MarkRead(String),
    DeleteChat(String),
    LeaveChat(String),
    Block(String, bool),
    ClearHistory(String),
    AddToFolder(String, i32),
    OpenInfo(String),
    Report(String),
}

/// Etapa do diálogo de denúncia (mensagem: fluxo do servidor;
/// peer: motivos oficiais locais + comentário).
enum ReportStage {
    Loading,
    Choose {
        title: String,
        options: Vec<ReportOptionItem>,
    },
    Comment {
        option: Vec<u8>,
        optional: bool,
    },
    PeerReason {
        selected: Option<ReportReasonKind>,
    },
}

/// Diálogo de denúncia aberto (mensagem ou chat inteiro).
struct ReportDialog {
    chat_id: String,
    /// `None` = denunciar o chat/peer (`account.reportPeer`).
    message_ids: Option<Vec<i32>>,
    stage: ReportStage,
    comment: String,
    busy: bool,
    error: Option<String>,
}

/// Thumb na barra de reply do composer.
enum ComposerThumb {
    Loading,
    Bytes { key: String, bytes: Vec<u8> },
}

struct ShortcutKeys {
    num: Option<usize>,
    esc: bool,
    ctrl_f: bool,
    ctrl_k: bool,
    ctrl_o: bool,
    ctrl_w: bool,
    ctrl_q: bool,
    ctrl_m: bool,
    ctrl_shift_m: bool,
    ctrl_j: bool,
    ctrl_r: bool,
    ctrl_tab: bool,
    shift: bool,
    page_down: bool,
    page_up: bool,
    alt_down: bool,
    alt_up: bool,
    ctrl_down: bool,
    ctrl_up: bool,
    ctrl_shift_down: bool,
    ctrl_shift_up: bool,
    fmt_bold: bool,
    fmt_italic: bool,
    fmt_underline: bool,
    fmt_spoiler: bool,
    fmt_strike: bool,
    fmt_mono: bool,
    fmt_quote: bool,
    fmt_clear: bool,
    ctrl_alt_home: bool,
    ctrl_alt_end: bool,
    alt_enter: bool,
    ctrl_s: bool,
    ctrl_shift_v: bool,
    ctrl_backslash: bool,
    delete: bool,
    ctrl_l: bool,
    ctrl_shift_n: bool,
    f11: bool,
    help: bool,
    plain_f: bool,
    plain_k: bool,
    plain_o: bool,
    plain_w: bool,
    plain_q: bool,
    plain_m: bool,
    shift_m: bool,
    page_plain_down: bool,
    page_plain_up: bool,
    arrow_up: bool,
    arrow_down: bool,
    typing: bool,
}

/// Busca dentro do chat aberto (Ctrl+F).
#[derive(Default, Clone)]
struct InChatSearch {
    query: String,
    /// ids em ordem cronológica (mais antigo primeiro).
    results: Vec<i32>,
    idx: usize,
    total: Option<i32>,
    date_jump: String,
    /// Campo AAAA-MM-DD visível (botão calendário); oficial não
    /// expõe campo de data permanente na barra.
    show_date: bool,
}

/// Edição/criação de pasta.
#[derive(Clone)]
struct FolderEdit {
    id: Option<i32>,
    title: String,
    contacts: bool,
    non_contacts: bool,
    groups: bool,
    broadcasts: bool,
    bots: bool,
    exclude_muted: bool,
    exclude_read: bool,
    exclude_archived: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Emoji,
    Stickers,
    Gif,
}

/// Modal pedido pelo mini app (showAlert/showConfirm/showPopup).
enum MiniAppPopup {
    Alert {
        message: String,
        callback_id: Option<u64>,
    },
    Confirm {
        message: String,
        callback_id: Option<u64>,
    },
    Popup {
        title: Option<String>,
        message: String,
        buttons: Vec<telegram_miniapp::bridge::PopupButton>,
        callback_id: Option<u64>,
    },
}

/// Página de mini app baixada (motor nasce na thread da UI:
/// o contexto Boa não é Send).
struct LoadedMiniAppPage {
    chat_id: String,
    bot_name: String,
    html: String,
    init: telegram_miniapp::WebAppInit,
    resources: std::collections::HashMap<String, Vec<u8>>,
    fetcher: telegram_miniapp::fetch::MiniAppFetcher,
}

/// Cache de agrupamento/álbuns: (chat, nº msgs, chave, flags
/// first/last por msg, álbuns por índice, índices ocultos).
type GroupCache = (
    String,
    usize,
    i64,
    std::rc::Rc<Vec<(bool, bool)>>,
    std::rc::Rc<HashMap<usize, Vec<usize>>>,
    std::rc::Rc<HashSet<usize>>,
);

struct App {
    service: Service,
    screen: Screen,
    status: String,
    error: Option<String>,
    busy: bool,
    // setup/login
    api_id_text: String,
    api_hash_text: String,
    phone: String,
    code: String,
    password: String,
    password_hint: Option<String>,
    me_name: String,
    reconnect_after_login: bool,
    // main
    chats: Vec<ChatSummary>,
    histories: HashMap<String, Vec<MessageItem>>,
    selected: Option<String>,
    search: String,
    search_results: Option<Vec<SearchHit>>,
    highlight_msg: Option<i32>,
    composer: String,
    attach_path: String,
    show_attach: bool,
    offset_secs: i64,
    demo: bool,
    // pastas / stickers / presença
    folders: Vec<FolderItem>,
    active_folder: Option<i32>,
    stickers: Vec<StickerItem>,
    sticker_player: StickerPlayer,
    show_stickers: bool,
    stickers_requested: bool,
    typing_chats: HashSet<String>,
    last_typing_sent: Option<Instant>,
    // composer: responder / editar
    reply_to: Option<(i32, String)>,
    editing: Option<i32>,
    // modais
    confirm_delete: Option<(String, Vec<i32>)>,
    // secret chats
    secret_chats: Vec<SecretChatSummary>,
    secret_histories: HashMap<i32, Vec<SecretMessageItem>>,
    selected_secret: Option<i32>,
    pending_secret: Option<SecretChatSummary>,
    show_fingerprint: Option<i32>,
    confirm_discard_secret: Option<i32>,
    secret_typing: HashSet<i32>,
    forward_from: Option<(String, i32)>,
    show_settings: bool,
    surface: surface_ui::SurfaceUi,
    // chamadas (1:1 + group call) + driver de mídia
    call: call_ui::CallUi,
    // rascunhos + configurações
    drafts: HashMap<String, String>,
    settings: UiSettings,
    theme_dirty: bool,
    // avatares reais
    avatar_textures: HashMap<String, egui::TextureHandle>,
    avatar_requested: HashSet<String>,
    avatar_failed: HashSet<String>,
    // foco / teclado
    /// `--screenshot <path>`: captura a demo animando e fecha.
    screenshot: Option<(PathBuf, Instant)>,
    // mini app aberto + modal dele + carga assíncrona
    miniapp: Option<miniapp_ui::MiniAppWindow>,
    miniapp_popup: Option<MiniAppPopup>,
    miniapp_rx: Option<std::sync::mpsc::Receiver<Result<LoadedMiniAppPage, String>>>,
    /// Cookie jars de mini app por origem, mantidos entre janelas
    /// da mesma origem durante a sessão do app (nunca entre
    /// origens/bots, nunca em disco: fechar o app limpa a sessão).
    /// Ordem de inserção p/ teto com despejo do mais antigo.
    miniapp_cookie_jars: Vec<(String, telegram_miniapp::fetch::SharedCookieJar)>,
    /// Contexto GL do runner próprio: corrente
    /// durante o `update()` inteiro; é ele que dá o
    /// `readPixels` síncrono do mini app no mesmo turno JS
    /// (`GlowSyncHost`, mesmo FBO do composite). `None` sem
    /// renderer glow = caminho assíncrono de sempre.
    gl_context: Option<std::sync::Arc<telegram_miniapp::webgl::glow::Context>>,
    focus_search: bool,
    focus_composer: bool,
    composer_focused: bool,
    // --- Wave 2A: fidelidade de UI ---
    toast: Option<(String, Instant)>,
    conn_status: Option<String>,
    show_drawer: bool,
    show_archived: bool,
    show_contacts: bool,
    contacts: Vec<ContactItem>,
    own_profile: Option<OwnProfile>,
    chat_info: Option<ChatInfo>,
    show_info: bool,
    in_search: Option<InChatSearch>,
    selected_msgs: HashSet<i32>,
    pending_ids: HashSet<i32>,
    next_temp_id: i32,
    jump_to: Option<i32>,
    highlight_until: Option<Instant>,
    unread_anchor: HashMap<String, i32>,
    new_below: i32,
    older_loading: HashSet<String>,
    older_done: HashSet<String>,
    composer_entities: Vec<MessageEntityItem>,
    composer_sel: Option<(usize, usize)>,
    link_url: String,
    show_link_bar: bool,
    panel_tab: PanelTab,
    emoji_search: String,
    emoji_category: usize,
    recent_emojis: Vec<String>,
    silent_next: bool,
    voice_hold: Option<Instant>,
    voice_locked: bool,
    settings_section: usize,
    folder_edit: Option<FolderEdit>,
    confirm_chat: Option<ChatAction>,
    login_qr_tab: bool,
    phone_country: String,
    draft_sync_at: Option<Instant>,
    reply_cursor: Option<i32>,
    recent_chats: Vec<String>,
    attach_as_file: bool,
    profile_edit: Option<(String, String, String, String)>,
    narrow_slide_from: Option<Instant>,
    media_state: media_ui::MediaUiState,
    voice_recorder: voice::VoiceRecorder,
    // --- Wave 2A1: scroll da conversa / seleção / forward em lote ---
    conv_at_bottom: bool,
    conv_was_away: bool,
    conv_offset_y: f32,
    scroll_bottom_next: bool,
    older_restore: Option<(String, usize)>,
    forward_many: Vec<i32>,
    pinned_cycle: usize,
    /// Confirmação de desfixar (chat_id, message_id) pelo X da barra.
    confirm_unpin: Option<(String, i32)>,
    // --- Wave 2A2: drawer/settings/info/contatos/chamadas/mídia ---
    show_calls: bool,
    show_shortcuts_help: bool,
    info_tab: usize,
    info_chat_id: Option<String>,
    contact_search: String,
    calls_log: Vec<CallLogEntry>,
    /// key de mídia -> arquivo local baixado (cache resolvido).
    media_local: HashMap<String, PathBuf>,
    /// Downloads pedidos ao core, em ordem (o evento Downloaded só
    /// traz o caminho; casamos FIFO com a chave).
    download_queue: std::collections::VecDeque<String>,
    save_as_key: Option<String>,
    locked: bool,
    passcode_input: String,
    passcode_new: String,
    passcode_confirm: String,
    fullscreen: bool,
    ghost_cache: Vec<GhostMsg>,
    confirm_delete_account: bool,
    delete_account_text: String,
    twofa_current: String,
    twofa_new: String,
    twofa_hint: String,
    twofa_email: String,
    twofa_confirm_new: String,
    twofa_email_code: String,
    twofa_status: Option<TwoFactorStatus>,
    twofa_status_requested: bool,
    twofa_busy: bool,
    twofa_remove_confirm: bool,
    twofa_message: Option<String>,
    /// Thumbs de reply já baixadas / pedidas / sem thumb, por
    /// (chat_id, id da citada) — bolha e composer compartilham.
    reply_thumb_cache: HashMap<(String, i32), Vec<u8>>,
    reply_thumb_requested: HashSet<(String, i32)>,
    reply_thumb_failed: HashSet<(String, i32)>,
    report_dialog: Option<ReportDialog>,
    proxy_form: ProxyEntry,
    proxy_test_status: Option<String>,
    /// Tray + notificações D-Bus (desktop); sobe no primeiro frame.
    #[cfg(not(target_os = "android"))]
    desktop: Option<desktop::DesktopService>,
    window_visible: bool,
    quitting: bool,
    drawer_opened_at: Option<Instant>,
    page_scroll: Option<f32>,
    /// Settings em camada sobre a coluna esquerda: `None` = lista
    /// principal, `Some(idx)` = subpágina deslizando na mesma coluna.
    settings_page: Option<usize>,
    settings_slide_at: Option<Instant>,
    gif_search: String,
    /// Painel de GIFs (@gif): estado/debounce/paginação do core.
    gif_state: GifPanelState,
    /// Chat dono dos resultados atuais do painel de GIFs.
    gif_chat_id: Option<String>,
    gif_textures: HashMap<String, egui::TextureHandle>,
    gif_thumb_requested: HashSet<String>,
    gif_thumb_failed: HashSet<String>,
    /// Relógio monotônico do painel (debounce em ms).
    gif_clock: Instant,
    /// QR de login atual (matriz do core) + expiração unix.
    qr_matrix: Option<QrMatrix>,
    qr_expires_unix: i64,
    /// StartQrLogin já pedido nesta visita à tela QR.
    qr_requested: bool,
    qr_error: Option<String>,
    forward_search: String,
    /// Rect do botão emoji do composer (âncora do popup flutuante).
    emoji_button_rect: Option<egui::Rect>,
    /// Sonda de frame (TG_PERF=1): abertura/troca/scroll/digitação.
    perf: interaction::PerfProbe,
    // --- Frente interação/perf ---
    /// Alturas medidas das bolhas (virtualização do histórico).
    bubble_heights: interaction::HeightCache,
    /// Cache de agrupamento/álbuns do histórico aberto: recalcular
    /// por frame clonava o sender de cada mensagem. Chave:
    /// (chat, nº de msgs, soma de ids+grouped).
    group_cache: Option<GroupCache>,
    /// Mídias cujo cache local já foi conferido em disco (sem
    /// stat por frame no histórico).
    media_checked: HashSet<String>,
    /// Quando cada bolha foi vista 1ª vez (reveal 150ms da nova).
    msg_seen_at: HashMap<(String, i32), Instant>,
    /// Scroll animado do histórico (jump/ir-ao-fim/PageUp/Down).
    scroll_anim: Option<interaction::ScrollAnim>,
    /// Direção+início do slide de troca de pasta (200ms).
    folder_slide: Option<(i32, Instant)>,
    last_folder_key: Option<(Option<i32>, bool)>,
    /// Crossfade da troca de tema: (cor antiga do painel, início).
    theme_fade: Option<(Color32, Instant)>,
    prev_dark: bool,
    /// Ctrl+S: rascunho guardado (stash) do composer.
    composer_stash: Option<(String, Vec<MessageEntityItem>)>,
    /// Ctrl+Shift+V: próximo paste é texto puro (sem anexar caminho).
    plain_paste_next: bool,
    /// Alt+Enter sem conversa: lista volta ao topo uma vez.
    list_scroll_top_next: bool,
    /// Âncora do autoscroll com botão do meio no histórico.
    middle_scroll_anchor: Option<egui::Pos2>,
    /// Offset máximo do histórico no último frame (alvo do ir-ao-fim).
    conv_max_offset: f32,
    /// Chats cujo histórico já foi semeado p/ o reveal (abertura
    /// não anima bolha antiga; só a que chega depois).
    seen_seeded_chats: HashSet<String>,
    /// Última gravação de geometria (throttle de 1s).
    geom_saved_at: Option<Instant>,
}

impl App {
    fn new(
        demo: bool,
        gl_context: Option<std::sync::Arc<telegram_miniapp::webgl::glow::Context>>,
    ) -> Self {
        let cfg = load_config();
        // Demo não lê nem grava rascunhos/config reais: é vitrine.
        let settings = if demo {
            UiSettings::default()
        } else {
            UiSettings::load()
        };
        let mut app = Self {
            service: Service::spawn(),
            screen: Screen::Setup,
            status: String::new(),
            error: None,
            busy: false,
            api_id_text: cfg.api_id.map(|id| id.to_string()).unwrap_or_default(),
            api_hash_text: cfg.api_hash.clone().unwrap_or_default(),
            phone: String::new(),
            code: String::new(),
            password: String::new(),
            password_hint: None,
            me_name: String::new(),
            reconnect_after_login: false,
            chats: Vec::new(),
            histories: HashMap::new(),
            selected: None,
            search: String::new(),
            search_results: None,
            highlight_msg: None,
            composer: String::new(),
            attach_path: String::new(),
            show_attach: false,
            offset_secs: i64::from(jiff::Zoned::now().offset().seconds()),
            demo,
            folders: Vec::new(),
            active_folder: None,
            stickers: Vec::new(),
            sticker_player: StickerPlayer::new(),
            show_stickers: demo,
            stickers_requested: false,
            typing_chats: HashSet::new(),
            last_typing_sent: None,
            reply_to: None,
            editing: None,
            confirm_delete: None,
            secret_chats: Vec::new(),
            secret_histories: HashMap::new(),
            selected_secret: None,
            pending_secret: None,
            show_fingerprint: None,
            confirm_discard_secret: None,
            secret_typing: HashSet::new(),
            forward_from: None,
            show_settings: false,
            surface: surface_ui::SurfaceUi::default(),
            call: call_ui::CallUi::default(),
            drafts: if demo { HashMap::new() } else { load_drafts() },
            settings,
            theme_dirty: true,
            avatar_textures: HashMap::new(),
            avatar_requested: HashSet::new(),
            avatar_failed: HashSet::new(),
            screenshot: None,
            miniapp: None,
            miniapp_popup: None,
            miniapp_rx: None,
            miniapp_cookie_jars: Vec::new(),
            gl_context,
            focus_search: false,
            focus_composer: false,
            composer_focused: false,
            toast: None,
            conn_status: None,
            show_drawer: false,
            show_archived: false,
            show_contacts: false,
            contacts: Vec::new(),
            own_profile: None,
            chat_info: None,
            show_info: false,
            in_search: None,
            selected_msgs: HashSet::new(),
            pending_ids: HashSet::new(),
            next_temp_id: -1,
            jump_to: None,
            highlight_until: None,
            unread_anchor: HashMap::new(),
            new_below: 0,
            older_loading: HashSet::new(),
            older_done: HashSet::new(),
            composer_entities: Vec::new(),
            composer_sel: None,
            link_url: String::new(),
            show_link_bar: false,
            panel_tab: PanelTab::Emoji,
            emoji_search: String::new(),
            emoji_category: 0,
            recent_emojis: vec!["😂".into(), "❤️".into(), "🔥".into(), "👍".into()],
            silent_next: false,
            voice_hold: None,
            voice_locked: false,
            settings_section: 0,
            folder_edit: None,
            confirm_chat: None,
            login_qr_tab: true, // QR é a tela padrão pós-setup
            phone_country: "+55".into(),
            draft_sync_at: None,
            reply_cursor: None,
            recent_chats: Vec::new(),
            attach_as_file: false,
            profile_edit: None,
            narrow_slide_from: None,
            media_state: media_ui::MediaUiState::default(),
            voice_recorder: voice::VoiceRecorder::new(),
            conv_at_bottom: true,
            conv_was_away: false,
            conv_offset_y: 0.0,
            scroll_bottom_next: false,
            older_restore: None,
            forward_many: Vec::new(),
            pinned_cycle: 0,
            confirm_unpin: None,
            show_calls: false,
            show_shortcuts_help: false,
            info_tab: 0,
            info_chat_id: None,
            contact_search: String::new(),
            calls_log: Vec::new(),
            media_local: HashMap::new(),
            download_queue: std::collections::VecDeque::new(),
            save_as_key: None,
            locked: false,
            passcode_input: String::new(),
            passcode_new: String::new(),
            passcode_confirm: String::new(),
            fullscreen: false,
            ghost_cache: Vec::new(),
            confirm_delete_account: false,
            delete_account_text: String::new(),
            twofa_current: String::new(),
            twofa_new: String::new(),
            twofa_hint: String::new(),
            twofa_email: String::new(),
            twofa_confirm_new: String::new(),
            twofa_email_code: String::new(),
            twofa_status: None,
            twofa_status_requested: false,
            twofa_busy: false,
            twofa_remove_confirm: false,
            twofa_message: None,
            reply_thumb_cache: HashMap::new(),
            reply_thumb_requested: HashSet::new(),
            reply_thumb_failed: HashSet::new(),
            report_dialog: None,
            proxy_form: ProxyEntry::default(),
            proxy_test_status: None,
            #[cfg(not(target_os = "android"))]
            desktop: None,
            window_visible: true,
            quitting: false,
            drawer_opened_at: None,
            page_scroll: None,
            settings_page: None,
            settings_slide_at: None,
            gif_search: String::new(),
            gif_state: GifPanelState::new(),
            gif_chat_id: None,
            gif_textures: HashMap::new(),
            gif_thumb_requested: HashSet::new(),
            gif_thumb_failed: HashSet::new(),
            gif_clock: Instant::now(),
            qr_matrix: None,
            qr_expires_unix: 0,
            qr_requested: false,
            qr_error: None,
            forward_search: String::new(),
            emoji_button_rect: None,
            perf: interaction::PerfProbe::default(),
            bubble_heights: interaction::HeightCache::default(),
            group_cache: None,
            media_checked: HashSet::new(),
            msg_seen_at: HashMap::new(),
            scroll_anim: None,
            folder_slide: None,
            last_folder_key: None,
            theme_fade: None,
            prev_dark: true,
            composer_stash: None,
            plain_paste_next: false,
            list_scroll_top_next: false,
            middle_scroll_anchor: None,
            conv_max_offset: 0.0,
            seen_seeded_chats: HashSet::new(),
            geom_saved_at: None,
        };
        app.prev_dark = app.settings.dark;
        if demo {
            app.load_demo();
        } else if cfg.is_complete() {
            app.connect();
        }
        app
    }

    fn palette(&self) -> Palette {
        let mut pal = Palette::of(self.settings.dark);
        // Acento recolorível (colorizer simplificado sobre os tokens
        // de acento; 0 = oficial).
        const ACCENTS: [(u8, u8, u8); 6] = [
            (0x52, 0x88, 0xc1),
            (0x7d, 0x5b, 0xd6),
            (0x2e, 0xa6, 0x6e),
            (0xd6, 0x5b, 0x8a),
            (0xe0, 0x8a, 0x2e),
            (0x3a, 0xa7, 0xc9),
        ];
        if self.settings.accent_idx > 0 {
            if let Some(&(r, g, b)) = ACCENTS.get(self.settings.accent_idx) {
                pal.accent = Color32::from_rgb(r, g, b);
                pal.accent_text = Color32::from_rgb(
                    r.saturating_add(24),
                    g.saturating_add(24),
                    b.saturating_add(24),
                );
                pal.badge = pal.accent;
                pal.button_bg = pal.accent;
                pal.selected = Color32::from_rgb(r / 2 + 20, g / 2 + 24, b / 2 + 34);
                pal.bubble_out = pal.selected;
            }
        }
        pal
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn send_ext(&mut self, cmd: ExtendedCommand) {
        if !self.demo {
            self.service.send(Command::Extended(cmd));
        }
    }

    /// Executa ação de chat (menu da linha/topbar/drawer), com
    /// atualização otimista local + comando ao core.
    fn handle_chat_action(&mut self, action: ChatAction) {
        let just_clear = matches!(action, ChatAction::ClearHistory(_));
        match action {
            ChatAction::Archive(id, archived) => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                    c.archived = archived;
                }
                self.send_ext(ExtendedCommand::SetChatArchived {
                    chat_id: id,
                    archived,
                });
                self.toast(if archived {
                    "Chat arquivado"
                } else {
                    "Chat desarquivado"
                });
            }
            ChatAction::Mute(id, until) => {
                let muted = until.is_some();
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                    c.muted = muted;
                    c.mute_until = until;
                }
                self.send_ext(ExtendedCommand::SetChatMuted {
                    chat_id: id,
                    muted,
                    mute_until: until,
                });
                self.toast(if muted {
                    "Chat silenciado"
                } else {
                    "Som ativado"
                });
            }
            ChatAction::PinChat(id, pinned) => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                    c.pinned = pinned;
                }
                self.send_ext(ExtendedCommand::SetChatPinned {
                    chat_id: id,
                    pinned,
                });
            }
            ChatAction::MarkUnread(id, unread) => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                    c.unread_mark = unread;
                    if unread && c.unread == 0 {
                        c.unread = 1;
                    }
                    if !unread {
                        c.unread = 0;
                    }
                }
                self.send_ext(ExtendedCommand::MarkChatUnread {
                    chat_id: id,
                    unread,
                });
            }
            ChatAction::MarkRead(id) => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                    c.unread = 0;
                    c.mention_unread = 0;
                    c.reaction_unread = 0;
                    c.unread_mark = false;
                }
                self.send_ext(ExtendedCommand::MarkChatRead { chat_id: id });
            }
            ChatAction::DeleteChat(id) | ChatAction::ClearHistory(id) => {
                self.histories.remove(&id);
                if !just_clear {
                    self.chats.retain(|c| c.id != id);
                    if self.selected.as_deref() == Some(&id) {
                        self.selected = None;
                    }
                }
                self.send_ext(ExtendedCommand::DeleteChat {
                    chat_id: id,
                    revoke: !just_clear,
                    just_clear,
                });
                self.toast(if just_clear {
                    "Histórico limpo"
                } else {
                    "Chat excluído"
                });
            }
            ChatAction::LeaveChat(id) => {
                self.chats.retain(|c| c.id != id);
                if self.selected.as_deref() == Some(&id) {
                    self.selected = None;
                }
                self.send_ext(ExtendedCommand::LeaveChat { chat_id: id });
                self.toast("Você saiu do chat");
            }
            ChatAction::Block(id, blocked) => {
                if !self.demo {
                    self.service
                        .send(Command::Surface(SurfaceCommand::SetBlocked {
                            chat_id: id,
                            blocked,
                        }));
                }
                self.toast(if blocked {
                    "Usuário bloqueado"
                } else {
                    "Usuário desbloqueado"
                });
            }
            ChatAction::AddToFolder(id, folder_id) => {
                if let Some(f) = self.folders.iter_mut().find(|f| f.id == folder_id) {
                    if f.chat_ids.contains(&id) {
                        f.chat_ids.retain(|c| c != &id);
                    } else {
                        f.chat_ids.push(id.clone());
                    }
                    let draft = folder_draft_of(f);
                    self.send_ext(ExtendedCommand::UpdateFolder {
                        id: folder_id,
                        draft,
                    });
                }
            }
            ChatAction::Report(id) => {
                self.open_report_peer(id);
            }
            ChatAction::OpenInfo(id) => {
                self.show_info = true;
                self.info_chat_id = Some(id.clone());
                self.info_tab = 0;
                self.chat_info = None;
                if !self.demo {
                    self.send_ext(ExtendedCommand::LoadChatInfo {
                        chat_id: id,
                        with_shared_counts: true,
                    });
                }
            }
        }
    }

    /// Pede a thumb da citada uma vez (dedup); o evento
    /// `ReplyThumb` atualiza bolhas e composer sem travar a UI.
    fn ensure_reply_thumb(&mut self, chat_id: &str, message_id: i32) {
        let key = (chat_id.to_string(), message_id);
        if self.demo
            || self.reply_thumb_cache.contains_key(&key)
            || self.reply_thumb_requested.contains(&key)
            || self.reply_thumb_failed.contains(&key)
        {
            return;
        }
        self.reply_thumb_requested.insert(key);
        self.service.send(Command::LoadReplyThumb {
            chat_id: chat_id.to_string(),
            message_id,
        });
    }

    /// Chave de transcrição = chave de mídia da voz (doc:id
    /// quando há documento), igual à que o widget usa.
    fn transcription_key(&self, chat_id: &str, message_id: i32) -> String {
        self.histories
            .get(chat_id)
            .and_then(|h| h.iter().find(|m| m.id == message_id))
            .map(|m| media_ui::media_key(chat_id, m))
            .unwrap_or_else(|| format!("{chat_id}:{message_id}"))
    }

    /// Abre a denúncia de mensagem: o servidor devolve os
    /// motivos oficiais (`messages.report`, etapa 1).
    fn open_report_message(&mut self, chat_id: &str, message_id: i32) {
        self.report_dialog = Some(ReportDialog {
            chat_id: chat_id.to_string(),
            message_ids: Some(vec![message_id]),
            stage: ReportStage::Loading,
            comment: String::new(),
            busy: !self.demo,
            error: None,
        });
        if !self.demo {
            self.service.send(Command::ReportMessage {
                chat_id: chat_id.to_string(),
                message_ids: vec![message_id],
                option: Vec::new(),
                message: String::new(),
            });
        }
    }

    /// Abre a denúncia do chat inteiro (motivos oficiais +
    /// comentário, confirmação antes de enviar).
    fn open_report_peer(&mut self, chat_id: String) {
        self.report_dialog = Some(ReportDialog {
            chat_id,
            message_ids: None,
            stage: ReportStage::PeerReason { selected: None },
            comment: String::new(),
            busy: false,
            error: None,
        });
    }

    /// Ir ao fim da conversa com scroll animado (easeOutCirc,
    /// duração pela distância); sem animação, salta direto.
    fn scroll_to_bottom_animated(&mut self) {
        if self.settings.animations {
            // Alvo = fim estimado; ui_messages clampa ao conteúdo
            // real e encerra a animação ao chegar.
            self.scroll_anim = Some(interaction::ScrollAnim::new(
                self.conv_offset_y,
                self.conv_max_offset.max(self.conv_offset_y),
                true,
            ));
            self.conv_was_away = true;
        } else {
            self.scroll_bottom_next = true;
            self.conv_was_away = true;
            self.conv_at_bottom = false;
        }
    }

    fn jump_to_message(&mut self, message_id: i32) {
        self.jump_to = Some(message_id);
        self.highlight_msg = Some(message_id);
        self.highlight_until = Some(
            Instant::now()
                + Duration::from_secs_f32(
                    interaction::dur::HIGHLIGHT_IN + interaction::dur::HIGHLIGHT_OUT,
                ),
        );
    }

    /// Lembra larguras arrastadas (lista/3ª coluna) e tamanho da
    /// janela, gravando no máximo 1×/s e nunca na demo.
    fn remember_panel_widths(
        &mut self,
        ctx: &egui::Context,
        list_w: Option<f32>,
        info_w: Option<f32>,
    ) {
        if self.demo {
            return;
        }
        let mut changed = false;
        if let Some(w) = list_w {
            let w = interaction::clamp_list_width(w);
            if (w - self.settings.list_width).abs() > 2.0 {
                self.settings.list_width = w;
                changed = true;
            }
        }
        if let Some(w) = info_w {
            let w = interaction::clamp_info_width(w);
            if (w - self.settings.info_width).abs() > 2.0 {
                self.settings.info_width = w;
                changed = true;
            }
        }
        let size = ctx.content_rect().size();
        if !self.fullscreen
            && ((size.x - self.settings.window_width).abs() > 2.0
                || (size.y - self.settings.window_height).abs() > 2.0)
        {
            self.settings.window_width = size.x;
            self.settings.window_height = size.y;
            changed = true;
        }
        if changed
            && self
                .geom_saved_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            self.geom_saved_at = Some(Instant::now());
            self.settings.save();
        }
    }

    fn persist_settings(&mut self) {
        // Troca de tema com crossfade de 200ms (sem flash): guarda a
        // cor antiga do painel p/ esmaecer sobre a UI nova.
        if self.settings.dark != self.prev_dark {
            if self.settings.animations {
                self.theme_fade = Some((Palette::of(self.prev_dark).panel, Instant::now()));
            }
            self.prev_dark = self.settings.dark;
        }
        self.theme_dirty = true;
        if !self.demo {
            self.settings.save();
        }
    }

    fn load_demo(&mut self) {
        self.screen = Screen::Main;
        self.me_name = "Você".into();
        self.status = String::new();
        let now = jiff::Timestamp::now().as_second();

        // Avatar real de demonstração: gera um PNG e aponta photo_path
        // p/ ele, exercitando o mesmo caminho de textura do uso real.
        let demo_avatar = demo_avatar_path();

        let chat =
            |id: &str, name: &str, kind, preview: &str, mins: i64, unread, pinned| ChatSummary {
                id: id.into(),
                name: name.into(),
                username: None,
                kind,
                preview: preview.into(),
                last_date: now - mins * 60,
                unread,
                pinned,
                outgoing_last: false,
                online: false,
                draft: String::new(),
                photo_path: None,
                read_outbox_max_id: 0,
                is_bot: false,
                ..Default::default()
            };
        let mut ana = chat("5", "Ana", ChatKind::User, "kkkkk muito bom", 320, 0, false);
        ana.online = true;
        ana.photo_path = demo_avatar;
        ana.draft = "te mando o link já já".into();
        let mut rust = chat(
            "3",
            "Rust Brasil",
            ChatKind::Group,
            "Lia: saiu cliente em Rust puro",
            48,
            12,
            false,
        );
        // Mensagens próprias com id <= 3 lidas (✓✓); a de id 4 ainda não (✓).
        rust.read_outbox_max_id = 3;
        let mut tips = chat(
            "4",
            "Telegram Tips",
            ChatKind::Channel,
            "novidades da atualização",
            180,
            1,
            false,
        );
        tips.username = Some("TelegramTips".into());

        self.chats = vec![
            chat(
                "1",
                "Mensagens salvas",
                ChatKind::User,
                "link do projeto",
                5,
                0,
                true,
            ),
            chat(
                "2",
                "Família",
                ChatKind::Group,
                "Mãe: almoço domingo?",
                22,
                3,
                false,
            ),
            rust,
            tips,
            ana,
            {
                let mut loja = chat(
                    "6",
                    "Loja Demo Bot",
                    ChatKind::User,
                    "toque em Abrir loja 🛍️",
                    2,
                    1,
                    false,
                );
                loja.username = Some("LojaDemoBot".into());
                loja.is_bot = true;
                loja
            },
        ];
        // Wave 2A: badges/estados p/ exercitar a linha oficial.
        for chat in &mut self.chats {
            match chat.id.as_str() {
                "1" => {
                    chat.is_self = true;
                    chat.outgoing_last = true;
                    chat.top_message_id = 3;
                    chat.read_outbox_max_id = 3;
                }
                "2" => {
                    chat.member_count = Some(8);
                    chat.online_count = Some(2);
                    chat.mention_unread = 1;
                    chat.preview_sender = Some("Mãe".into());
                    chat.has_story = true;
                }
                "3" => {
                    chat.member_count = Some(12_480);
                    chat.online_count = Some(312);
                    chat.is_megagroup = true;
                    chat.is_group = true;
                    chat.preview_sender = Some("Lia".into());
                    chat.read_inbox_max_id = 3;
                    chat.top_message_id = 10;
                    chat.bio = Some("Comunidade Rust brasileira".into());
                }
                "4" => {
                    chat.verified = true;
                    chat.is_channel = true;
                    chat.member_count = Some(890_000);
                    chat.muted = true;
                    chat.preview_media_kind = Some(MediaKind::Photo);
                }
                "5" => {
                    chat.premium = true;
                    chat.has_story = true;
                    chat.last_seen_kind = LastSeenKind::Online;
                    chat.bio = Some("design + código".into());
                    chat.phone = Some("+55 11 99999-0000".into());
                }
                "6" => {
                    chat.verified = true;
                }
                _ => {}
            }
        }
        let mut archived = chat(
            "7",
            "Promoções antigas",
            ChatKind::Channel,
            "oferta encerrada",
            60 * 24 * 9,
            4,
            false,
        );
        archived.archived = true;
        archived.muted = true;
        archived.scam = true;
        self.chats.push(archived);
        let mut voice_chat = chat(
            "8",
            "Carlos",
            ChatKind::User,
            "mensagem de voz (0:42)",
            60 * 26,
            0,
            false,
        );
        voice_chat.preview_media_kind = Some(MediaKind::Voice);
        voice_chat.outgoing_last = true;
        voice_chat.top_message_id = 9;
        voice_chat.read_outbox_max_id = 8;
        self.chats.push(voice_chat);
        self.own_profile = Some(OwnProfile {
            chat_id: "1".into(),
            first_name: "Você".into(),
            last_name: None,
            username: Some("voce".into()),
            bio: Some("Sobre você".into()),
            phone: Some("+55 11 90000-0000".into()),
            premium: true,
            photo_path: None,
        });
        self.contacts = vec![
            ContactItem {
                chat_id: "5".into(),
                name: "Ana".into(),
                username: Some("ana".into()),
                online: true,
                premium: true,
                ..Default::default()
            },
            ContactItem {
                chat_id: "8".into(),
                name: "Carlos".into(),
                last_seen_kind: LastSeenKind::Recently,
                ..Default::default()
            },
            ContactItem {
                chat_id: "2".into(),
                name: "Mãe".into(),
                mutual: true,
                ..Default::default()
            },
        ];
        self.folders = vec![
            FolderItem {
                id: 1,
                title: "Pessoal".into(),
                chat_ids: vec!["2".into(), "5".into()],
                ..Default::default()
            },
            FolderItem {
                id: 2,
                title: "Trabalho".into(),
                chat_ids: vec!["3".into(), "4".into()],
                ..Default::default()
            },
        ];
        // "digitando…" na conversa aberta e na prévia da Família.
        self.typing_chats.insert("3".into());
        self.typing_chats.insert("2".into());
        // Rascunho local da Ana (o do servidor semearia igual).
        self.drafts
            .insert("5".into(), "te mando o link já já".into());
        // Stickers animados de demonstração (fixtures reais embutidas):
        // TGS/Lottie e WebM/VP9+alpha tocando no painel e na conversa.
        self.sticker_player.load_bytes(
            "demo-tgs",
            include_bytes!("../assets/demo-sticker.tgs"),
            StickerKind::AnimatedTgs,
        );
        self.sticker_player.load_bytes(
            "demo-webm",
            include_bytes!("../assets/demo-sticker.webm"),
            StickerKind::VideoWebm,
        );
        self.stickers = vec![
            StickerItem {
                id: "demo-tgs".into(),
                emoji: "🎉".into(),
                kind: StickerKind::AnimatedTgs,
            },
            StickerItem {
                id: "demo-webm".into(),
                emoji: "🚀".into(),
                kind: StickerKind::VideoWebm,
            },
        ];
        self.stickers
            .extend(
                ["😀", "😂", "❤️", "🔥", "👍", "🐱"]
                    .iter()
                    .enumerate()
                    .map(|(i, e)| StickerItem {
                        id: format!("demo-sticker-{i}"),
                        emoji: (*e).into(),
                        kind: StickerKind::Static,
                    }),
            );

        let msg = |id, text: &str, outgoing, mins: i64, sender: Option<&str>| MessageItem {
            id,
            text: text.into(),
            outgoing,
            date: now - mins * 60,
            sender: sender.map(str::to_string),
            media_label: None,
            reply_to: None,
            edited: false,
            reactions: Vec::new(),
            views: None,
            reply_preview: None,
            pinned: false,
            sticker: None,
            web_app_buttons: Vec::new(),
            poll: None,
            ..Default::default()
        };
        let mut m1 = msg(
            1,
            "alguém já testou cliente Telegram em Rust puro?",
            false,
            60,
            Some("Pedro"),
        );
        m1.reactions = vec![
            ReactionItem {
                emoji: "❤️".into(),
                count: 3,
                chosen: false,
                ..Default::default()
            },
            ReactionItem {
                emoji: "👍".into(),
                count: 2,
                chosen: true,
                ..Default::default()
            },
        ];
        let mut m2 = msg(
            2,
            "grammers é MTProto 100% Rust, sem TDLib (editei: e sem Electron!)",
            true,
            58,
            None,
        );
        m2.edited = true;
        m2.reply_to = Some(1);
        m2.reply_preview = Some("Pedro: alguém já testou cliente Telegram em Rust puro?".into());
        m2.reactions = vec![ReactionItem {
            emoji: "🔥".into(),
            count: 1,
            chosen: true,
            ..Default::default()
        }];
        m2.poll = Some(telegram_core::surface_polls::PollInfo {
            id: 1,
            question: "Cliente em Rust puro: aprova?".into(),
            options: vec![
                telegram_core::surface_polls::PollOption {
                    text: "Sim, demais".into(),
                    votes: 42,
                    percent: 84.0,
                    chosen: true,
                    option: vec![48],
                    correct: false,
                },
                telegram_core::surface_polls::PollOption {
                    text: "Ainda não".into(),
                    votes: 8,
                    percent: 16.0,
                    chosen: false,
                    option: vec![49],
                    correct: false,
                },
            ],
            total_votes: 50,
            closed: false,
            quiz: false,
            multiple: false,
            public_voters: false,
        });
        let mut m3 = msg(3, "saiu cliente em Rust puro 🎉", false, 48, Some("Lia"));
        m3.pinned = true;
        let m4 = msg(4, "vou mandar o sticker de comemoração", true, 47, None);
        let mut m5 = msg(5, "🎉", true, 46, None);
        m5.media_label = Some("sticker".into());
        m5.sticker = Some(StickerInfo {
            id: "demo-tgs".into(),
            emoji: "🎉".into(),
            kind: StickerKind::AnimatedTgs,
        });
        let mut m6 = msg(6, "🚀", false, 45, Some("Lia"));
        m6.media_label = Some("sticker".into());
        m6.sticker = Some(StickerInfo {
            id: "demo-webm".into(),
            emoji: "🚀".into(),
            kind: StickerKind::VideoWebm,
        });
        // Wave 2A: conversa rica (agrupamento, entidades, serviço,
        // forward, via bot, mídia, checklist, inline keyboard, link).
        let mut svc = msg(20, "Lia entrou no grupo", false, 44, None);
        svc.service = Some(telegram_core::model::ServiceMessage {
            kind: telegram_core::model::ServiceKind::MemberAdded,
            text: "Lia entrou no grupo".into(),
            ..Default::default()
        });
        let mut grouped1 = msg(
            7,
            "olha esse trecho em negrito e o código",
            false,
            43,
            Some("Lia"),
        );
        grouped1.sender_id = Some("55".into());
        grouped1.entities = vec![
            MessageEntityItem::new(EntityKind::Bold, 20, 7),
            MessageEntityItem::new(EntityKind::Code, 32, 6),
            MessageEntityItem::new(EntityKind::Italic, 10, 6),
        ];
        let mut grouped2 = msg(
            8,
            "spoiler: o cliente é 100% Rust — veja https://example.com/rust @ana #rust",
            false,
            43,
            Some("Lia"),
        );
        grouped2.sender_id = Some("55".into());
        grouped2.entities = vec![
            MessageEntityItem::new(EntityKind::Spoiler, 9, 21),
            MessageEntityItem::new(EntityKind::Url, 38, 24),
            MessageEntityItem::new(EntityKind::Mention, 63, 4),
            MessageEntityItem::new(EntityKind::Hashtag, 68, 5),
        ];
        grouped2.webpage = Some(telegram_core::model::WebPageInfo {
            url: "https://example.com/rust".into(),
            site_name: Some("Example".into()),
            title: Some("Rust puro no desktop".into()),
            description: Some("MTProto sem TDLib, UI egui fiel ao oficial.".into()),
            ..Default::default()
        });
        let mut fwd = msg(9, "anúncio encaminhado do canal", false, 42, Some("Pedro"));
        fwd.forwarded_from = Some(telegram_core::model::ForwardInfo {
            sender_name: Some("Telegram Tips".into()),
            date: now - 50 * 60,
            ..Default::default()
        });
        fwd.via_bot_name = Some("LojaDemoBot".into());
        fwd.views = Some(2048);
        fwd.forwards = Some(17);
        let mut doc = msg(10, "relatório final", true, 41, None);
        doc.media = Some(telegram_core::model::MediaInfo {
            kind: MediaKind::Document,
            file_name: Some("relatorio.pdf".into()),
            file_size: Some(2_400_000),
            mime_type: Some("application/pdf".into()),
            ..Default::default()
        });
        doc.media_label = Some("documento".into());
        let mut voice = msg(11, "", false, 40, Some("Carlos"));
        voice.media = Some(telegram_core::model::MediaInfo {
            kind: MediaKind::Voice,
            duration_secs: Some(42.0),
            waveform: Some((0..40).map(|i| ((i * 37) % 28 + 4) as u8).collect()),
            voice: true,
            ..Default::default()
        });
        voice.media_label = Some("mensagem de voz".into());
        let mut todo = msg(12, "Checklist do lançamento", true, 39, None);
        todo.checklist = Some(telegram_core::model::ChecklistInfo {
            title: "Lançamento".into(),
            items: vec![
                telegram_core::model::ChecklistItem {
                    id: 1,
                    title: "UI fiel".into(),
                    completed: true,
                    ..Default::default()
                },
                telegram_core::model::ChecklistItem {
                    id: 2,
                    title: "Screenshots".into(),
                    completed: false,
                    ..Default::default()
                },
            ],
            others_can_complete: true,
            ..Default::default()
        });
        todo.paid_stars = Some(50);
        let mut kb = msg(13, "Escolha uma opção:", false, 38, Some("LojaDemoBot"));
        kb.reply_markup = Some(telegram_core::model::ReplyMarkupInfo {
            inline: true,
            rows: vec![
                vec![
                    telegram_core::model::ButtonInfo {
                        text: "Comprar".into(),
                        kind: ButtonKind::Callback,
                        callback_data: Some(b"buy".to_vec()),
                        ..Default::default()
                    },
                    telegram_core::model::ButtonInfo {
                        text: "Site".into(),
                        kind: ButtonKind::Url,
                        url: Some("https://example.com".into()),
                        ..Default::default()
                    },
                ],
                vec![telegram_core::model::ButtonInfo {
                    text: "Abrir loja".into(),
                    kind: ButtonKind::WebApp,
                    url: Some("https://example.com/loja".into()),
                    ..Default::default()
                }],
            ],
            ..Default::default()
        });
        let mut photo = msg(14, "foto do protótipo", false, 37, Some("Lia"));
        photo.sender_id = Some("55".into());
        photo.media = Some(telegram_core::model::MediaInfo {
            kind: MediaKind::Photo,
            width: Some(1280),
            height: Some(800),
            ..Default::default()
        });
        photo.media_label = Some("foto".into());
        let mut quote_msg = msg(
            15,
            "citação importante\ncomando /start e emoji customizado ⭐ sublinhado",
            false,
            36,
            Some("Pedro"),
        );
        quote_msg.sender_id = Some("56".into());
        quote_msg.entities = vec![
            MessageEntityItem::new(EntityKind::Blockquote, 0, 18),
            MessageEntityItem::new(EntityKind::BotCommand, 27, 6),
            {
                let mut e = MessageEntityItem::new(EntityKind::CustomEmoji, 54, 1);
                e.document_id = Some(4242);
                e
            },
            MessageEntityItem::new(EntityKind::Underline, 56, 10),
        ];
        let pending_msg = msg(16, "enviando esta agora…", true, 0, None);
        self.pending_ids.insert(16);
        let old = msg(
            0,
            "mensagem de ontem p/ separador de data",
            false,
            60 * 26,
            Some("Pedro"),
        );
        self.histories.insert(
            "3".into(),
            vec![
                old,
                m1,
                m2,
                m3,
                svc,
                grouped1,
                grouped2,
                fwd,
                doc,
                voice,
                todo,
                kb,
                photo,
                quote_msg,
                m4,
                m5,
                m6,
                pending_msg,
            ],
        );
        self.unread_anchor.insert("3".into(), 7);
        // Wave 2A2 demo: álbum agrupado + mídia local tocável +
        // histórico de chamadas + info + ghost (só demo).
        {
            let album: Vec<MessageItem> = (0..4)
                .map(|i| {
                    let mut m = msg(
                        30 + i,
                        if i == 0 { "álbum do protótipo" } else { "" },
                        false,
                        35 - i64::from(i),
                        Some("Lia"),
                    );
                    m.sender_id = Some("55".into());
                    m.grouped_id = Some(777);
                    m.media = Some(telegram_core::model::MediaInfo {
                        kind: MediaKind::Photo,
                        width: Some(1280),
                        height: Some(960),
                        thumbnail: Some(media_ui::demo_thumbnail_png(
                            320,
                            240,
                            40 + (i as u8) * 50,
                        )),
                        thumb_width: Some(320),
                        thumb_height: Some(240),
                        ..Default::default()
                    });
                    m.media_label = Some("foto".into());
                    m
                })
                .collect();
            if let Some(h) = self.histories.get_mut("3") {
                // foto avulsa ganha thumbnail; voz ganha arquivo local.
                for m in h.iter_mut() {
                    if m.id == 14 {
                        if let Some(media) = &mut m.media {
                            media.thumbnail = Some(media_ui::demo_thumbnail_png(320, 200, 140));
                            media.thumb_width = Some(320);
                            media.thumb_height = Some(200);
                        }
                    }
                }
                let pos = h.iter().position(|m| m.id == 15).unwrap_or(h.len());
                for (j, m) in album.into_iter().enumerate() {
                    h.insert(pos + j, m);
                }
            }
            // Voz demo tocável: ogg real em arquivo temporário.
            let voice_demo = voice::demo_recorded_voice();
            let voice_path = std::env::temp_dir().join("telegram-rust-demo-voice.ogg");
            if std::fs::write(&voice_path, &voice_demo.ogg_opus).is_ok() {
                self.media_local.insert("3:11".into(), voice_path);
            }
            self.calls_log = vec![
                CallLogEntry {
                    chat_id: "5".into(),
                    name: "Ana".into(),
                    date: now - 3600,
                    outgoing: false,
                    missed: false,
                    video: true,
                    duration_secs: 754,
                },
                CallLogEntry {
                    chat_id: "8".into(),
                    name: "Carlos".into(),
                    date: now - 7200,
                    outgoing: true,
                    missed: true,
                    video: false,
                    duration_secs: 0,
                },
                CallLogEntry {
                    chat_id: "2".into(),
                    name: "Família".into(),
                    date: now - 86_400,
                    outgoing: false,
                    missed: false,
                    video: false,
                    duration_secs: 1830,
                },
            ];
            self.ghost_cache = vec![GhostMsg {
                chat_id: "3".into(),
                chat_name: "Rust Brasil".into(),
                text: "mensagem apagada guardada só neste aparelho".into(),
                date: now - 1800,
                edited: false,
            }];
            if let Some(chat) = self.chats.iter().find(|c| c.id == "3").cloned() {
                self.chat_info = Some(ChatInfo {
                    chat,
                    about: Some("Comunidade brasileira de Rust.".into()),
                    member_count: Some(12_480),
                    online_count: Some(312),
                    admins_count: Some(9),
                    pinned_message_id: Some(3),
                    shared_counts: vec![
                        telegram_core::model::SharedMediaCount {
                            filter: SearchFilterKind::Photos,
                            count: 128,
                        },
                        telegram_core::model::SharedMediaCount {
                            filter: SearchFilterKind::Videos,
                            count: 14,
                        },
                        telegram_core::model::SharedMediaCount {
                            filter: SearchFilterKind::Documents,
                            count: 42,
                        },
                        telegram_core::model::SharedMediaCount {
                            filter: SearchFilterKind::Links,
                            count: 301,
                        },
                        telegram_core::model::SharedMediaCount {
                            filter: SearchFilterKind::Voice,
                            count: 57,
                        },
                    ],
                    blocked: false,
                    can_pin_message: true,
                    invite_link: Some("https://t.me/+demoRustBrasil".into()),
                    linked_chat_id: None,
                    slowmode_seconds: None,
                    ttl_period: None,
                });
                self.info_chat_id = Some("3".into());
            }
        }

        let mut post = msg(
            1,
            "novidades da atualização: reações, pastas e busca global",
            false,
            180,
            None,
        );
        post.views = Some(12_345);
        self.histories.insert("4".into(), vec![post]);
        // Chat secreto de demonstração (fingerprint fictício).
        self.secret_chats = vec![SecretChatSummary {
            id: 9001,
            peer_user_id: 5,
            peer_name: "Ana".into(),
            admin: true,
            status: SecretChatStatus::Ready,
            ttl: 60,
            unread: 1,
            preview: "isso aqui só nós dois lemos".into(),
            last_date: now - 12 * 60,
            fingerprint_emojis: vec!["🦀".into(), "🔒".into(), "🌙".into(), "🎧".into()],
            fingerprint_hex: "a1b2c3d4 e5f60718 293a4b5c 6d7e8f90".into(),
        }];
        let smsg = |random_id, text: &str, outgoing, mins: i64, read| SecretMessageItem {
            random_id,
            text: text.into(),
            outgoing,
            date: now - mins * 60,
            ttl: 0,
            media_label: None,
            has_file: false,
            read,
            reply_to_random_id: None,
            sticker_alt: None,
            reactions: Vec::new(),
        };
        self.secret_histories.insert(
            9001,
            vec![
                smsg(1, "criei nosso chat secreto 🔒", true, 30, true),
                smsg(
                    2,
                    "confere os emojis do fingerprint comigo?",
                    false,
                    29,
                    true,
                ),
                smsg(3, "🦀 🔒 🌙 🎧 — bateu!", true, 28, true),
                smsg(4, "isso aqui só nós dois lemos", false, 12, false),
            ],
        );
        let mut loja_msg = msg(1, "Bem-vindo! Toque para abrir a loja:", false, 2, None);
        loja_msg.web_app_buttons = vec![WebAppButton {
            text: "🛍️ Abrir loja".into(),
            url: "https://example.com/loja".into(),
            simple: false,
        }];
        self.histories.insert("6".into(), vec![loja_msg]);
        self.selected = Some("3".into());
        // TG_DEMO_VIEW=secret: demo abre no chat secreto (screenshot
        // dele); TG_DEMO_VIEW=call: tela de chamada fictícia (group
        // call ativa com participantes); padrão abre no mini app.
        // Histórias curadas das vistas chat/light/rich: conversa
        // rica de verdade, posicionada visível (sem sticker
        // gigante contaminando o fim da conversa).
        type DemoMsg<'a> = &'a dyn Fn(i32, &str, bool, i64, Option<&str>) -> MessageItem;
        let curated_chat = |msg: DemoMsg<'_>| {
            let mut lia = msg(3, "saiu cliente em Rust puro 🎉", false, 48, Some("Lia"));
            lia.sender_id = Some("55".into());
            lia.pinned = true;
            lia.reactions = vec![
                ReactionItem {
                    emoji: "❤️".into(),
                    count: 3,
                    chosen: false,
                    ..Default::default()
                },
                ReactionItem {
                    emoji: "👍".into(),
                    count: 2,
                    chosen: true,
                    ..Default::default()
                },
            ];
            let mut reply = msg(
                2,
                "grammers é MTProto 100% Rust, sem TDLib e sem Electron — a UI é egui fiel ao Desktop",
                true,
                47,
                None,
            );
            reply.reply_to = Some(3);
            reply.reply_sender = Some("Lia".into());
            reply.reply_preview = Some("saiu cliente em Rust puro 🎉".into());
            let mut g1 = msg(
                7,
                "olha esse trecho em negrito e o código",
                false,
                43,
                Some("Lia"),
            );
            g1.sender_id = Some("55".into());
            g1.entities = vec![
                MessageEntityItem::new(EntityKind::Bold, 20, 7),
                MessageEntityItem::new(EntityKind::Code, 32, 6),
            ];
            let mut g2 = msg(
                8,
                "spoiler: o cliente é 100% Rust — veja https://example.com/rust @ana #rust",
                false,
                43,
                Some("Lia"),
            );
            g2.sender_id = Some("55".into());
            g2.entities = vec![
                MessageEntityItem::new(EntityKind::Spoiler, 9, 21),
                MessageEntityItem::new(EntityKind::Url, 38, 24),
                MessageEntityItem::new(EntityKind::Mention, 63, 4),
                MessageEntityItem::new(EntityKind::Hashtag, 68, 5),
            ];
            g2.reactions = vec![ReactionItem {
                emoji: "🔥".into(),
                count: 5,
                chosen: true,
                ..Default::default()
            }];
            let pending = msg(16, "boa! vou testar agora", true, 0, None);
            vec![lia, reply, g1, g2, pending]
        };
        let curated_rich = |msg: DemoMsg<'_>| {
            let mut old = msg(0, "ontem fechei o protótipo", false, 60 * 26, Some("Pedro"));
            old.sender_id = Some("56".into());
            let mut short = msg(1, "oi! saiu?", false, 60, Some("Lia"));
            short.sender_id = Some("55".into());
            let long = msg(
                2,
                "saiu sim — cliente Telegram em Rust puro, MTProto via grammers, UI egui fiel ao Desktop oficial, sem TDLib e sem Electron. Bolha, mídia, reações e wallpaper no lugar.",
                true,
                58,
                None,
            );
            let mut reply = msg(3, "essa foto é do protótipo novo", false, 55, Some("Lia"));
            reply.sender_id = Some("55".into());
            reply.reply_to = Some(14);
            reply.reply_sender = Some("Pedro".into());
            reply.reply_preview = Some("foto do protótipo".into());
            reply.reply_thumb = Some(media_ui::demo_thumbnail_png(96, 96, 90));
            let mut fwd = msg(9, "anúncio encaminhado do canal", false, 52, Some("Pedro"));
            fwd.sender_id = Some("56".into());
            fwd.forwarded_from = Some(telegram_core::model::ForwardInfo {
                sender_name: Some("Telegram Tips".into()),
                date: now - 90 * 60,
                ..Default::default()
            });
            fwd.views = Some(2048);
            let mut photo = msg(
                14,
                "foto do protótipo, legenda na bolha",
                false,
                50,
                Some("Lia"),
            );
            photo.sender_id = Some("55".into());
            photo.pinned = true;
            photo.media = Some(telegram_core::model::MediaInfo {
                kind: MediaKind::Photo,
                width: Some(1280),
                height: Some(560),
                thumbnail: Some(media_ui::demo_thumbnail_png(320, 160, 140)),
                thumb_width: Some(320),
                thumb_height: Some(160),
                ..Default::default()
            });
            photo.media_label = Some("foto".into());
            let mut doc = msg(10, "", true, 48, None);
            doc.media = Some(telegram_core::model::MediaInfo {
                kind: MediaKind::Document,
                file_name: Some("relatorio-final.pdf".into()),
                file_size: Some(2_400_000),
                mime_type: Some("application/pdf".into()),
                ..Default::default()
            });
            doc.media_label = Some("documento".into());
            let mut voice = msg(11, "", false, 46, Some("Carlos"));
            voice.sender_id = Some("57".into());
            voice.media = Some(telegram_core::model::MediaInfo {
                kind: MediaKind::Voice,
                duration_secs: Some(42.0),
                waveform: Some((0..64).map(|i| ((i * 37) % 28 + 4) as u8).collect()),
                voice: true,
                ..Default::default()
            });
            voice.media_label = Some("mensagem de voz".into());
            let mut spoiler = msg(
                12,
                "citação importante do canal\nspoiler: o lançamento é sexta — reage aí 🔥",
                true,
                44,
                None,
            );
            spoiler.entities = vec![
                MessageEntityItem::new(EntityKind::Blockquote, 0, 27),
                MessageEntityItem::new(EntityKind::Spoiler, 37, 20),
            ];
            spoiler.reactions = vec![
                ReactionItem {
                    emoji: "🔥".into(),
                    count: 7,
                    chosen: true,
                    ..Default::default()
                },
                ReactionItem {
                    emoji: "❤️".into(),
                    count: 3,
                    chosen: false,
                    ..Default::default()
                },
                ReactionItem {
                    emoji: "😂".into(),
                    count: 1,
                    chosen: false,
                    ..Default::default()
                },
            ];
            vec![old, short, long, reply, fwd, photo, doc, voice, spoiler]
        };
        match std::env::var("TG_DEMO_VIEW").as_deref() {
            Ok("secret") => {}
            Ok("call") => {
                self.call = call_ui::demo_call();
                self.status = String::new();
            }
            Ok("surface") => {
                self.surface.open = true;
                self.status = String::new();
            }
            Ok("chat") => {
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.unread_anchor.remove("3");
            }
            Ok("light") => {
                self.settings.dark = false;
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.unread_anchor.remove("3");
            }
            Ok("modal") => {
                // Box real de confirmação (320, título h56, botões à direita).
                self.confirm_delete = Some(("3".into(), vec![8]));
            }
            Ok("menu") => {
                self.status = String::new();
            }
            Ok("forward") => {
                self.forward_from = Some(("3".into(), 1));
                self.status = String::new();
            }
            Ok("rich") => {
                self.status = String::new();
                self.histories.insert("3".into(), curated_rich(&msg));
                self.unread_anchor.remove("3");
            }
            Ok("drawer") => {
                self.show_drawer = true;
                self.status = String::new();
            }
            Ok("info") => {
                self.show_info = true;
                self.status = String::new();
                self.surface.members = [
                    (
                        "Lia",
                        telegram_core::surface_account::MemberRole::Creator,
                        Some("lia_dev"),
                        None,
                    ),
                    (
                        "Pedro",
                        telegram_core::surface_account::MemberRole::Admin,
                        Some("pedro_rs"),
                        Some("mantenedor"),
                    ),
                    (
                        "Ana",
                        telegram_core::surface_account::MemberRole::Member,
                        Some("ana_codes"),
                        None,
                    ),
                    (
                        "Carlos",
                        telegram_core::surface_account::MemberRole::Member,
                        None,
                        None,
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (name, role, username, rank))| {
                    telegram_core::surface_account::MemberItem {
                        user_id: 55 + i as i64,
                        name: name.into(),
                        role,
                        username: username.map(str::to_string),
                        rank: rank.map(str::to_string),
                        is_self: false,
                        admin_rights: None,
                        banned_rights: None,
                        banned_until: 0,
                    }
                })
                .collect();
            }
            Ok("settings") => {
                self.show_settings = true;
                // TG_DEMO_SECTION=0..9 p/ screenshot de cada seção.
                let section = std::env::var("TG_DEMO_SECTION")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|v| *v <= 9)
                    .unwrap_or(3);
                self.settings_section = section;
                self.settings_page = Some(section);
            }
            Ok("settings-list") => {
                self.show_settings = true;
                self.settings_page = None;
            }
            Ok("contacts") => {
                self.show_contacts = true;
                self.status = String::new();
            }
            Ok("list") | Ok("list-search") | Ok("chat-menu") | Ok("list-narrow") => {
                // Dados difíceis da lista (frente 1): nomes/prévias
                // longos, emoji, badge 99+, mute/pin/verified/scam/
                // premium juntos, online, typing, draft, menção,
                // reação, marca de não-lido, stories e pastas.
                self.status = String::new();
                self.folders.push(FolderItem {
                    id: 3,
                    title: "Não lidas 🔥".into(),
                    chat_ids: vec!["2".into(), "4".into()],
                    ..Default::default()
                });
                self.folders.push(FolderItem {
                    id: 4,
                    title: "Canais de notícias muito longo".into(),
                    chat_ids: vec!["4".into()],
                    ..Default::default()
                });
                for chat in &mut self.chats {
                    match chat.id.as_str() {
                        "2" => {
                            chat.name = "Família 👨‍👩‍👧‍👦 almoço de domingo".into();
                            chat.unread = 150;
                            chat.mention_unread = 2;
                            chat.reaction_unread = 1;
                            chat.pinned = true;
                            chat.last_date = now - 3 * 60;
                        }
                        "3" => {
                            chat.name = "Rust Brasil 🦀 comunidade oficial de Rustaceans".into();
                            chat.unread = 128;
                            chat.has_story = true;
                            chat.preview =
                                "Lia: saiu cliente em Rust puro, sem Electron, sem TDLib, UI igual ao Desktop oficial 🎉🔥"
                                    .into();
                            chat.last_date = now - 48 * 60;
                        }
                        "4" => {
                            chat.name = "Telegram Tips — novidades e dicas oficiais".into();
                            chat.unread = 1234;
                            chat.has_story = true;
                            chat.preview =
                                "Foto: nova atualização com stories, pastas e muito mais 📣".into();
                            chat.last_date = now - 180 * 60;
                        }
                        "5" => {
                            chat.name = "Ana Beatriz ✨ design + código".into();
                            chat.draft =
                                "te mando o link já já, só terminar de revisar o layout inteiro 🚀"
                                    .into();
                            chat.last_date = now - 320 * 60;
                        }
                        "6" => {
                            chat.unread = 9;
                            chat.preview =
                                "toque em Abrir loja 🛍️ e confira as ofertas de hoje com frete grátis"
                                    .into();
                            chat.last_date = now - 2 * 60;
                        }
                        "8" => {
                            chat.unread_mark = true;
                            chat.last_date = now - 60 * 26 * 60;
                        }
                        _ => {}
                    }
                }
                self.drafts.insert(
                    "5".into(),
                    "te mando o link já já, só terminar de revisar o layout inteiro 🚀".into(),
                );
                let mut scam = chat(
                    "11",
                    "Suporte Oficial Telegram Premium Grátis",
                    ChatKind::User,
                    "clique aqui para ativar seu Premium grátis agora mesmo!!!",
                    1,
                    7,
                    true,
                );
                scam.scam = true;
                scam.muted = true;
                self.chats.push(scam);
                let mut group = chat(
                    "12",
                    "Grupo de estudos de Rust avançado e sistemas",
                    ChatKind::Group,
                    "Pedro: alguém testou o novo borrow checker com async closures? 😂🔥",
                    15,
                    0,
                    false,
                );
                group.is_group = true;
                group.is_megagroup = true;
                group.preview_sender = Some("Pedro".into());
                group.reaction_unread = 2;
                group.has_story = true;
                self.chats.push(group);
                let mut all_badges = chat(
                    "13",
                    "Maria Clara de Souza e Silva Premium",
                    ChatKind::User,
                    "cheguei em casa, já te ligo 📞❤️",
                    30,
                    99,
                    false,
                );
                all_badges.verified = true;
                all_badges.premium = true;
                all_badges.muted = true;
                all_badges.online = true;
                self.chats.push(all_badges);
                let mut archived_unmuted = chat(
                    "14",
                    "Banco",
                    ChatKind::User,
                    "extrato disponível",
                    60 * 5,
                    7,
                    false,
                );
                archived_unmuted.archived = true;
                self.chats.push(archived_unmuted);
                if std::env::var("TG_DEMO_VIEW").as_deref() == Ok("list-narrow") {
                    // 1 coluna: lista cheia com abas de pastas.
                    self.selected = None;
                }
                if std::env::var("TG_DEMO_VIEW").as_deref() == Ok("list-search") {
                    self.search = "rust".into();
                    self.search_results = Some(vec![
                        SearchHit {
                            chat_id: "3".into(),
                            chat_name: "Rust Brasil 🦀 comunidade oficial".into(),
                            message: msg(
                                8,
                                "saiu cliente em Rust puro 🎉🔥 agora com emoji inline colorido e lista igual ao oficial",
                                false,
                                48,
                                Some("Lia"),
                            ),
                        },
                        SearchHit {
                            chat_id: "12".into(),
                            chat_name: "Grupo de estudos de Rust avançado".into(),
                            message: msg(4, "alguém testou Rust com async closures?", false, 90, Some("Pedro")),
                        },
                        SearchHit {
                            chat_id: "5".into(),
                            chat_name: "Ana Beatriz ✨".into(),
                            message: msg(2, "o layout em Rust ficou igualzinho", true, 60 * 26, None),
                        },
                    ]);
                }
            }
            Ok("archived") => {
                self.show_archived = true;
                self.status = String::new();
            }
            Ok("search") => {
                self.in_search = Some(InChatSearch {
                    query: "Rust".into(),
                    results: vec![1, 3, 8],
                    idx: 2,
                    total: Some(3),
                    date_jump: String::new(),
                    show_date: false,
                });
                self.highlight_msg = Some(8);
                self.status = String::new();
            }
            Ok("select") => {
                self.selected_msgs = [7, 8].into_iter().collect();
                self.status = String::new();
            }
            Ok("emoji") => {
                self.show_stickers = true;
                self.panel_tab = PanelTab::Emoji;
                self.status = String::new();
            }
            Ok("gif") => {
                self.show_stickers = true;
                self.panel_tab = PanelTab::Gif;
                self.gif_chat_id = self.selected.clone();
                self.status = String::new();
                // Demo: grade fictícia sem rede (thumbs viram ícone).
                self.gif_state.page = Some(telegram_core::surface_polls::InlineResultsPage {
                    query_id: 1,
                    next_offset: None,
                    gallery: true,
                    items: (0..9)
                        .map(|i| telegram_core::surface_polls::InlineResultItem {
                            id: format!("demo{i}"),
                            title: format!("GIF demo {}", i + 1),
                            description: None,
                            thumb_url: None,
                            kind: "gif".into(),
                            url: None,
                            content_url: None,
                            content_mime: Some("video/mp4".into()),
                            thumb_mime: None,
                            width: 320,
                            height: 240,
                            document_id: None,
                            animated: true,
                        })
                        .collect(),
                });
            }
            Ok("login") | Ok("qr") => {
                self.screen = Screen::Phone;
                self.login_qr_tab = true; // QR é o padrão
                                          // Demo: matriz QR de verdade de um token fictício
                                          // (nunca pede token ao servidor).
                self.qr_matrix =
                    telegram_core::qr_login::encode_qr("tg://login?token=demo-telegram-rust").ok();
                self.qr_expires_unix = jiff::Timestamp::now().as_second() + 30;
            }
            Ok("phone") => {
                self.screen = Screen::Phone;
                self.login_qr_tab = false;
            }
            Ok("calls") => {
                self.show_calls = true;
                self.status = String::new();
            }
            Ok("shortcuts") => {
                self.show_shortcuts_help = true;
                self.status = String::new();
            }
            Ok("inline-emoji") => {
                // Prova do emoji inline colorido: nome/prévia da
                // lista, bolha (sequências ZWJ/pele/bandeira/
                // keycap, wrap, spoiler, código), reply/forward,
                // barra do composer e o próprio composer.
                self.status = String::new();
                self.typing_chats.clear();
                for chat in &mut self.chats {
                    match chat.id.as_str() {
                        "3" => {
                            chat.name = "Rust Brasil 🦀🔥".into();
                            chat.preview = "saiu! 🎉👍🏽🇧🇷".into();
                        }
                        "2" => chat.preview = "almoço domingo? 🍝❤️".into(),
                        "5" => chat.name = "Ana ✨".into(),
                        _ => {}
                    }
                }
                self.drafts.insert("5".into(), "te mando já já 🚀".into());
                let mut lia = msg(
                    3,
                    "saiu cliente em Rust puro 🎉🔥 agora com emoji inline colorido 👍🏽🇧🇷",
                    false,
                    48,
                    Some("Lia 🌸"),
                );
                lia.sender_id = Some("55".into());
                lia.pinned = true;
                let mut reply = msg(
                    2,
                    "testei aqui 😂❤️ ficou igual ao oficial ✨",
                    true,
                    47,
                    None,
                );
                reply.reply_to = Some(3);
                reply.reply_sender = Some("Lia 🌸".into());
                reply.reply_preview = Some("saiu cliente em Rust puro 🎉🔥".into());
                let mut fwd = msg(
                    9,
                    "novidade: texto com emoji 😀 no meio da frase e reações ❤️👍🔥",
                    false,
                    46,
                    Some("Pedro"),
                );
                fwd.sender_id = Some("56".into());
                fwd.forwarded_from = Some(telegram_core::model::ForwardInfo {
                    sender_name: Some("Telegram Tips 📣".into()),
                    date: now - 90 * 60,
                    ..Default::default()
                });
                let long = msg(
                    10,
                    "quebra de linha com emoji pra testar o wrap 🔥🔥🔥 e continua com família 👨‍👩‍👧‍👦, profissão 👩🏽‍💻, bandeira 🏳️‍🌈, keycap 1️⃣ e coração ❤️ no meio do texto corrido",
                    false,
                    45,
                    Some("Lia 🌸"),
                );
                let mut spoiler = msg(11, "spoiler: segredo 🔥 aqui", true, 44, None);
                spoiler.entities = vec![MessageEntityItem::new(EntityKind::Spoiler, 9, 10)];
                let mut code = msg(12, "código `x = 🔥` segue mono", false, 43, Some("Pedro"));
                code.sender_id = Some("56".into());
                code.entities = vec![MessageEntityItem::new(EntityKind::Code, 7, 8)];
                let big = msg(13, "👍🏽", true, 42, None);
                self.histories
                    .insert("3".into(), vec![lia, reply, fwd, long, spoiler, code, big]);
                self.unread_anchor.remove("3");
                self.composer = "escrevendo com emoji 🔥👍🏽🇧🇷 no composer 😂".into();
                self.reply_to = Some((3, "saiu cliente em Rust puro 🎉".into()));
            }
            // Vistas da frente topbar/composer (screenshot):
            // reply/edit/anexo/voz/stickers/info claro.
            Ok("reply") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.reply_to = Some((3, "saiu cliente em Rust puro 🎉".into()));
                self.composer = "boa, vou testar agora".into();
            }
            Ok("edit") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.editing = Some(2);
                self.composer = "grammers é MTProto 100% Rust, sem TDLib e sem Electron".into();
            }
            Ok("attach") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.show_attach = true;
                self.attach_path = "/home/voce/foto.jpg".into();
            }
            Ok("voice") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.status = String::new();
                self.histories.insert("3".into(), curated_chat(&msg));
                self.voice_recorder = voice::VoiceRecorder::demo_recording();
                self.voice_locked = true;
            }
            Ok("stickers") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.show_stickers = true;
                self.panel_tab = PanelTab::Stickers;
                self.status = String::new();
            }
            Ok("info-light") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.settings.dark = false;
                self.show_info = true;
                self.status = String::new();
                self.surface.members = [
                    (
                        "Lia",
                        telegram_core::surface_account::MemberRole::Creator,
                        Some("lia_dev"),
                        None,
                    ),
                    (
                        "Pedro",
                        telegram_core::surface_account::MemberRole::Admin,
                        Some("pedro_rs"),
                        Some("mantenedor"),
                    ),
                    (
                        "Ana",
                        telegram_core::surface_account::MemberRole::Member,
                        Some("ana_codes"),
                        None,
                    ),
                    (
                        "Carlos",
                        telegram_core::surface_account::MemberRole::Member,
                        None,
                        None,
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (name, role, username, rank))| {
                    telegram_core::surface_account::MemberItem {
                        user_id: 55 + i as i64,
                        name: name.into(),
                        role,
                        username: username.map(str::to_string),
                        rank: rank.map(str::to_string),
                        is_self: false,
                        admin_rights: None,
                        banned_rights: None,
                        banned_until: 0,
                    }
                })
                .collect();
            }
            Ok("emoji-light") => {
                self.selected = Some("3".into());
                self.selected_secret = None;
                self.settings.dark = false;
                self.show_stickers = true;
                self.panel_tab = PanelTab::Emoji;
                self.status = String::new();
            }
            Ok("media") => {
                self.status = String::new();
                let mut msgs = media_ui::demo_media_messages();
                for (i, m) in msgs.iter_mut().enumerate() {
                    m.date = now - (20 - i as i64) * 60;
                    m.sender = Some("Lia".into());
                    m.sender_id = Some("55".into());
                }
                // Voz demo tocável a partir do arquivo local.
                if let Some(path) = self.media_local.get("3:11").cloned() {
                    self.media_local.insert("3:1002".into(), path);
                }
                // Emoji único grande + sticker, sem bolha.
                let mut big = msg(1010, "🎉", true, 1, None);
                big.date = now - 60;
                msgs.push(big);
                let mut sticker = msg(1011, "❤️", false, 0, Some("Lia"));
                sticker.date = now - 30;
                sticker.sender_id = Some("55".into());
                sticker.media_label = Some("sticker".into());
                sticker.sticker = Some(StickerInfo {
                    id: "demo-sticker-2".into(),
                    emoji: "❤️".into(),
                    kind: StickerKind::Static,
                });
                msgs.push(sticker);
                self.histories.insert("3".into(), msgs);
            }
            // Vistas da frente settings/login/modais/chamada:
            // código segmentado, 2FA, QR carregando, erro de
            // login, chamada áudio/recebida e estados vazios.
            Ok("code") => {
                self.screen = Screen::Code;
                self.phone = "+55 11 98765-4321".into();
                self.code = "12".into();
            }
            Ok("password") => {
                self.screen = Screen::Password;
                self.password_hint = Some("nome do gato".into());
            }
            Ok("qr-loading") => {
                self.screen = Screen::Phone;
                self.login_qr_tab = true;
                self.qr_matrix = None;
                self.qr_error = None;
            }
            Ok("login-error") => {
                self.screen = Screen::Phone;
                self.login_qr_tab = false;
                self.phone = "+55 11 98765-4321".into();
                self.error = Some("Número inválido. Confira o código do país e o número.".into());
            }
            Ok("call-audio") => {
                self.call = call_ui::demo_call_audio();
                self.status = String::new();
            }
            Ok("call-incoming") => {
                self.call = call_ui::demo_call_incoming();
                self.status = String::new();
            }
            Ok("contacts-empty") => {
                self.show_contacts = true;
                self.contact_search = "zzz".into();
                self.status = String::new();
            }
            Ok("forward-empty") => {
                self.forward_from = Some(("3".into(), 1));
                self.forward_search = "zzz".into();
                self.status = String::new();
            }
            Ok("conversa") => {
                // Frente conversa/bolhas: casos difíceis numa vista
                // só (screenshot alto): serviço longo, curta/longa,
                // pre+tabela, RTL, blockquote, forward de canal,
                // via bot + teclado, link preview, álbum, divisor
                // de não-lidas.
                self.status = String::new();
                let mut svc = msg(200, "", false, 60 * 30, None);
                svc.service = Some(telegram_core::model::ServiceMessage {
                    kind: telegram_core::model::ServiceKind::MemberAdded,
                    text: "Lia adicionou Pedro, Carlos e Ana ao grupo Rust Brasil".into(),
                    ..Default::default()
                });
                let short = msg(201, "oi!", false, 90, Some("Lia"));
                let long = msg(
                    202,
                    "mensagem longa de verdade: a bolha quebra no teto de 430, o meta desce para a própria linha quando não cabe na última, e palavra_comprida_sem_espaco_que_precisa_quebrar_no_meio_da_linha não estoura a conversa nem empurra o wallpaper.",
                    true,
                    89,
                    None,
                );
                let pre_text =
                    "fn main() {\n    println!(\"oi\");\n}\n| nome | valor |\n| rust | 100%  |";
                let mut pre = msg(203, pre_text, false, 88, Some("Pedro"));
                pre.sender_id = Some("56".into());
                pre.entities = vec![MessageEntityItem::new(
                    EntityKind::Pre,
                    0,
                    pre_text.encode_utf16().count() as i32,
                )];
                let rtl = msg(
                    204,
                    "مرحبا بالعالم، هذه رسالة طويلة بالعربية لاختبار المحاذاة",
                    false,
                    87,
                    Some("Lia"),
                );
                let quote_text = "citação longa que quebra em mais de uma linha dentro da bolha, com fundo único";
                let mut quote = msg(
                    205,
                    &format!("{quote_text}\nresposta fora da citação"),
                    true,
                    86,
                    None,
                );
                quote.entities = vec![MessageEntityItem::new(
                    EntityKind::Blockquote,
                    0,
                    quote_text.encode_utf16().count() as i32,
                )];
                let mut fwd = msg(
                    206,
                    "anúncio do canal com visualizações",
                    false,
                    85,
                    Some("Pedro"),
                );
                fwd.sender_id = Some("56".into());
                fwd.forwarded_from = Some(telegram_core::model::ForwardInfo {
                    sender_name: Some("Telegram Tips".into()),
                    date: now - 120 * 60,
                    ..Default::default()
                });
                fwd.views = Some(12_345);
                fwd.forwards = Some(321);
                let mut bot = msg(207, "resultado via bot inline", true, 84, None);
                bot.via_bot_name = Some("LojaDemoBot".into());
                bot.reply_markup = Some(telegram_core::model::ReplyMarkupInfo {
                    inline: true,
                    rows: vec![vec![
                        telegram_core::model::ButtonInfo {
                            text: "Comprar".into(),
                            kind: ButtonKind::Callback,
                            callback_data: Some(b"buy".to_vec()),
                            ..Default::default()
                        },
                        telegram_core::model::ButtonInfo {
                            text: "Site".into(),
                            kind: ButtonKind::Url,
                            url: Some("https://example.com".into()),
                            ..Default::default()
                        },
                    ]],
                    ..Default::default()
                });
                let mut link = msg(208, "olha https://example.com/rust", false, 83, Some("Lia"));
                link.sender_id = Some("55".into());
                link.entities = vec![MessageEntityItem::new(EntityKind::Url, 5, 24)];
                link.webpage = Some(telegram_core::model::WebPageInfo {
                    url: "https://example.com/rust".into(),
                    site_name: Some("Example".into()),
                    title: Some("Rust puro no desktop".into()),
                    description: Some(
                        "MTProto sem TDLib, UI egui fiel ao oficial, bolhas e mídia no lugar."
                            .into(),
                    ),
                    photo_id: Some(42),
                    ..Default::default()
                });
                let album: Vec<MessageItem> = (0..3)
                    .map(|i| {
                        let mut m = msg(
                            210 + i,
                            if i == 1 { "álbum de três fotos" } else { "" },
                            false,
                            82 - i64::from(i),
                            Some("Lia"),
                        );
                        m.sender_id = Some("55".into());
                        m.grouped_id = Some(777);
                        m.media = Some(telegram_core::model::MediaInfo {
                            kind: MediaKind::Photo,
                            width: Some(if i == 0 { 800 } else { 1280 }),
                            height: Some(if i == 0 { 1200 } else { 800 }),
                            thumbnail: Some(media_ui::demo_thumbnail_png(
                                160,
                                120,
                                60 + (i as u8) * 50,
                            )),
                            thumb_width: Some(160),
                            thumb_height: Some(120),
                            ..Default::default()
                        });
                        m.media_label = Some("foto".into());
                        m
                    })
                    .collect();
                let mut msgs = vec![svc, short, long, pre, rtl, quote, fwd, bot, link];
                msgs.extend(album);
                self.histories.insert("3".into(), msgs);
                self.unread_anchor.insert("3".into(), 207);
            }
            _ => self.open_demo_miniapp(),
        }
        // TG_DEMO_LIGHT=1: qualquer vista no tema Default (claro).
        if std::env::var("TG_DEMO_LIGHT").as_deref() == Ok("1") {
            self.settings.dark = false;
        }
        self.selected_secret = if matches!(
            std::env::var("TG_DEMO_VIEW").as_deref(),
            Ok("chat")
                | Ok("light")
                | Ok("modal")
                | Ok("forward")
                | Ok("menu")
                | Ok("rich")
                | Ok("drawer")
                | Ok("info")
                | Ok("settings")
                | Ok("settings-list")
                | Ok("contacts")
                | Ok("archived")
                | Ok("search")
                | Ok("select")
                | Ok("emoji")
                | Ok("gif")
                | Ok("login")
                | Ok("qr")
                | Ok("phone")
                | Ok("calls")
                | Ok("shortcuts")
                | Ok("media")
                | Ok("call")
                | Ok("call-audio")
                | Ok("call-incoming")
                | Ok("code")
                | Ok("password")
                | Ok("qr-loading")
                | Ok("login-error")
                | Ok("contacts-empty")
                | Ok("forward-empty")
                | Ok("surface")
                | Ok("list")
                | Ok("list-search")
                | Ok("chat-menu")
                | Ok("list-narrow")
                | Ok("inline-emoji")
                | Ok("conversa")
                | Ok("reply")
                | Ok("edit")
                | Ok("attach")
                | Ok("voice")
                | Ok("stickers")
                | Ok("info-light")
                | Ok("emoji-light")
        ) {
            None
        } else {
            // Chat secreto demo tem id 9001 (não 1: com 1 a
            // vista secret mostrava "Chat secreto encerrado").
            Some(9001)
        };
        if self.selected_secret.is_some() {
            // Igual ao open_secret real: só o secreto fica ativo.
            self.selected = None;
        }
        if !matches!(
            std::env::var("TG_DEMO_VIEW").as_deref(),
            Ok("emoji") | Ok("gif") | Ok("stickers") | Ok("emoji-light")
        ) {
            self.show_stickers = false;
        }
        // Demo grande p/ medir scroll/digitação (frente interação):
        // TG_DEMO_HISTORY=N bolhas no chat 3, TG_DEMO_CHATS=N linhas.
        if let Ok(n) = std::env::var("TG_DEMO_HISTORY")
            .unwrap_or_default()
            .parse::<usize>()
        {
            if n > 0 {
                let texts = [
                    "mensagem curta",
                    "uma mensagem um pouco mais longa para quebrar em duas linhas na bolha do histórico",
                    "ok",
                    "concordo! e ainda tem o relatório da semana para revisar com calma amanhã cedo",
                    "👍",
                ];
                let mut msgs: Vec<MessageItem> = (0..n)
                    .map(|i| {
                        let mut m = msg(
                            10_000 + i as i32,
                            texts[i % texts.len()],
                            i % 3 == 0,
                            (n - i) as i64,
                            if i % 3 == 0 { None } else { Some("Lia") },
                        );
                        if i % 50 == 49 {
                            m.media = Some(telegram_core::model::MediaInfo {
                                kind: MediaKind::Document,
                                file_name: Some(format!("arquivo-{i}.pdf")),
                                file_size: Some(1_200_000),
                                ..Default::default()
                            });
                            m.media_label = Some("documento".into());
                        }
                        m
                    })
                    .collect();
                msgs.sort_by_key(|m| m.date);
                self.histories.insert("3".into(), msgs);
                self.unread_anchor.remove("3");
                self.selected = Some("3".into());
                self.show_stickers = false;
            }
        }
        if let Ok(n) = std::env::var("TG_DEMO_CHATS")
            .unwrap_or_default()
            .parse::<usize>()
        {
            if let Some(template) = self.chats.first().cloned() {
                for i in 0..n {
                    let mut chat = template.clone();
                    chat.id = format!("demo-{i}");
                    chat.name = format!("Chat de demonstração {i}");
                    chat.preview = "prévia da última mensagem do chat".into();
                    chat.last_date = now - i as i64 * 60;
                    chat.unread = if i % 7 == 0 { 3 } else { 0 };
                    chat.pinned = false;
                    chat.archived = false;
                    chat.has_story = false;
                    self.chats.push(chat);
                }
            }
        }
    }

    fn connect(&mut self) {
        let Ok(api_id) = self.api_id_text.trim().parse::<i32>() else {
            self.error = Some("api_id inválido (número do seu app em my.telegram.org)".into());
            return;
        };
        let api_hash = self.api_hash_text.trim().to_string();
        if api_hash.is_empty() {
            self.error = Some("api_hash vazio".into());
            return;
        }
        let cfg = Config {
            api_id: Some(api_id),
            api_hash: Some(api_hash.clone()),
        };
        if let Err(e) = cfg.save() {
            self.status = format!("Não foi possível salvar as configurações ({e})");
        }
        self.error = None;
        self.busy = true;
        self.status = "conectando…".into();
        let proxy = self
            .settings
            .active_proxy
            .and_then(|idx| self.settings.proxies.get(idx))
            .and_then(|entry| entry.to_config(self.settings.proxy_fallback_direct));
        self.service.send(Command::Connect {
            api_id,
            api_hash,
            proxy,
        });
    }

    /// Pede o QR de login ao core (uma vez por visita à tela; o
    /// polling/refresh é do core, a matriz chega em QrLoginToken).
    fn start_qr_login(&mut self) {
        if self.demo || self.qr_requested {
            return;
        }
        self.qr_requested = true;
        self.qr_error = None;
        self.error = None;
        self.service.send(Command::StartQrLogin);
    }

    fn stop_qr_login(&mut self) {
        if self.qr_requested {
            self.service.send(Command::StopQrLogin);
        }
        self.qr_requested = false;
        self.qr_matrix = None;
        self.qr_error = None;
    }

    /// Troca de proxy vale já: reconecta com as credenciais atuais.
    fn reconnect_for_proxy(&mut self) {
        if self.demo
            || self.api_id_text.trim().parse::<i32>().is_err()
            || self.api_hash_text.trim().is_empty()
        {
            return;
        }
        self.toast("Reconectando com o novo proxy…");
        self.connect();
    }

    /// Host WebGL síncrono de um mini app novo (um por janela:
    /// mapa de replays próprio, compartilhado com o composite).
    fn webgl_sync_host(&self) -> Option<telegram_miniapp::webgl::GlowSyncHost> {
        self.gl_context
            .as_ref()
            .map(|gl| telegram_miniapp::webgl::GlowSyncHost::new(std::sync::Arc::clone(gl)))
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        self.poll_call_media(ctx);
        if let Some(rx) = &self.miniapp_rx {
            if let Ok(result) = rx.try_recv() {
                self.miniapp_rx = None;
                self.busy = false;
                match result {
                    Ok(page) => {
                        let resources = page.resources;
                        let mut fetcher = page.fetcher;
                        // Origem do fetcher: Origin WS/SSE, namespace
                        // do IndexedDB cifrado e same-origin do Worker.
                        let origin = fetcher.origin();
                        let indexed_db = miniapp_ui::open_local_indexed_db(
                            &page.chat_id,
                            &page.bot_name,
                            &origin,
                        );
                        // Worker same-host: recursos pré-baixados +
                        // fetcher próprio (mesmo host, tetos próprios).
                        let worker_resources = resources.clone();
                        // Worker usa o MESMO jar da origem (sessão
                        // da página), nunca um jar novo isolado.
                        let mut worker_fetcher =
                            telegram_miniapp::fetch::MiniAppFetcher::with_cookie_jar(
                                &format!("{origin}/"),
                                fetcher.cookie_jar(),
                            )
                            .ok();
                        // Mesmo jar p/ fetch/XHR/WS/SSE/document.cookie.
                        let cookie_jar = fetcher.cookie_jar();
                        let gl_host = self.webgl_sync_host();
                        let options = telegram_miniapp::LoadOptions {
                            webgl_sync_host: gl_host.clone().map(|host| {
                                Box::new(host) as Box<dyn telegram_miniapp::webgl::SyncGlHost>
                            }),
                            network: Some(Box::new(move |req, mode| {
                                fetcher
                                    .page_request_with_credentials(req, mode)
                                    .map_err(|e| e.to_string())
                            })),
                            cookie_jar: Some(cookie_jar),
                            // Biometria/sensores/vibração honestos
                            // (sem hardware neste host).
                            platform_host: Some(Box::new(
                                miniapp_ui::DesktopPlatformHost::default(),
                            )),
                            storage: miniapp_ui::open_local_storage(&page.chat_id, &page.bot_name),
                            viewport_height: 700.0,
                            origin: Some(origin),
                            indexed_db,
                            worker_fetch: Some(Box::new(move |href: &str| {
                                if let Some(bytes) = worker_resources.get(href) {
                                    return Some(bytes.clone());
                                }
                                worker_fetcher
                                    .as_mut()
                                    .and_then(|fetcher| fetcher.fetch_resource(href))
                            })),
                            audio_sample_rate: miniapp_ui::probe_audio_sample_rate(),
                            ..Default::default()
                        };
                        match telegram_miniapp::MiniApp::load_with_options(
                            &page.html,
                            &page.init,
                            520.0,
                            |href| resources.get(href).cloned(),
                            options,
                        ) {
                            Ok(app) => {
                                self.miniapp = Some(miniapp_ui::MiniAppWindow::new(
                                    app,
                                    page.chat_id,
                                    page.bot_name,
                                    gl_host,
                                ));
                            }
                            Err(e) => self.error = Some(format!("mini app: {e}")),
                        }
                    }
                    Err(e) => self.error = Some(format!("mini app: {e}")),
                }
            }
        }
        while let Ok(event) = self.service.events.try_recv() {
            match event {
                Event::ProxyTestResult { ok, detail } => {
                    self.proxy_test_status = Some(if ok {
                        format!("✓ {detail}")
                    } else {
                        format!("✗ {detail}")
                    });
                    self.toast(if ok {
                        "Proxy respondeu"
                    } else {
                        "Proxy não respondeu"
                    });
                }
                Event::Status(s) => {
                    // Barra de conexão (connecting/updating) em vez de
                    // linha de status permanente.
                    let low = s.to_lowercase();
                    if low.contains("conect") || low.contains("atualiz") || low.contains("connect")
                    {
                        self.conn_status = Some(s.clone());
                    } else {
                        self.conn_status = None;
                    }
                    self.status = s;
                }
                Event::NeedPhone => {
                    self.busy = false;
                    self.qr_requested = false;
                    self.qr_matrix = None;
                    self.qr_error = None;
                    self.screen = Screen::Phone;
                    self.status = "conectado; escaneie o QR ou informe seu telefone".into();
                    if self.login_qr_tab {
                        self.start_qr_login();
                    }
                }
                Event::QrLoginToken {
                    matrix,
                    expires_unix,
                } => {
                    self.busy = false;
                    self.qr_matrix = Some(matrix);
                    self.qr_expires_unix = expires_unix;
                    self.qr_error = None;
                    self.screen = Screen::Phone;
                    self.login_qr_tab = true;
                    self.status = "aguardando você escanear o QR…".into();
                }
                Event::QrLoginFailed { message } => {
                    self.busy = false;
                    self.qr_requested = false;
                    self.qr_matrix = None;
                    self.qr_error = Some(message);
                }
                Event::NeedCode => {
                    self.busy = false;
                    self.screen = Screen::Code;
                    self.status = "código enviado pelo Telegram".into();
                }
                Event::NeedPassword { hint } => {
                    self.busy = false;
                    self.qr_requested = false;
                    self.qr_matrix = None;
                    self.password_hint = hint;
                    self.screen = Screen::Password;
                    self.status = "conta com verificação em duas etapas".into();
                }
                Event::Authorized { name } => {
                    self.me_name = name;
                    self.qr_requested = false;
                    self.qr_matrix = None;
                    self.qr_error = None;
                    self.busy = false;
                    self.error = None;
                    if self.reconnect_after_login {
                        self.reconnect_after_login = false;
                        self.screen = Screen::Main;
                        self.service.send(Command::LoadDialogs { limit: 200 });
                        self.service.send(Command::LoadFolders);
                        self.service.send(Command::SecretList);
                        self.send_ext(ExtendedCommand::LoadOwnProfile);
                    } else if self.screen == Screen::Setup {
                        self.screen = Screen::Main;
                        self.service.send(Command::LoadDialogs { limit: 200 });
                        self.service.send(Command::LoadFolders);
                        self.service.send(Command::SecretList);
                    } else {
                        // login novo: reconecta p/ ativar updates
                        self.reconnect_after_login = true;
                        self.screen = Screen::Main;
                        self.connect();
                    }
                }
                Event::Dialogs(dialogs) => {
                    self.busy = false;
                    self.chats = dialogs;
                    // Rascunho do servidor semeia o local se estiver vazio.
                    for chat in &self.chats {
                        if !chat.draft.is_empty()
                            && self.drafts.get(&chat.id).is_none_or(|d| d.is_empty())
                        {
                            self.drafts.insert(chat.id.clone(), chat.draft.clone());
                        }
                    }
                    if !self.demo {
                        save_drafts(&self.drafts);
                    }
                    self.status = format!("{} chats", self.chats.len());
                }
                Event::History { chat_id, messages } => {
                    self.busy = false;
                    // Âncora de não-lidas: primeira msg após read_inbox.
                    if let Some(chat) = self.chats.iter().find(|c| c.id == chat_id) {
                        if chat.unread > 0 && chat.read_inbox_max_id > 0 {
                            if let Some(first) =
                                messages.iter().find(|m| m.id > chat.read_inbox_max_id)
                            {
                                self.unread_anchor.insert(chat_id.clone(), first.id);
                            }
                        }
                    }
                    self.histories.insert(chat_id, messages);
                }
                Event::Incoming { chat_id, message } => {
                    self.maybe_notify(&chat_id, &message);
                    if self.selected.as_deref() == Some(&chat_id) && !message.outgoing {
                        self.new_below += 1;
                    }
                    if message.mentioned {
                        if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                            c.mention_unread += 1;
                        }
                    }
                    self.upsert_message(&chat_id, message, true);
                }
                Event::Sent { chat_id, message } => {
                    self.busy = false;
                    // Envio otimista: remove a bolha pendente (id temp).
                    if let Some(history) = self.histories.get_mut(&chat_id) {
                        if let Some(pos) = history
                            .iter()
                            .position(|m| self.pending_ids.contains(&m.id))
                        {
                            let temp = history.remove(pos);
                            self.pending_ids.remove(&temp.id);
                        }
                    }
                    self.upsert_message(&chat_id, message, false);
                }
                Event::Downloaded { path } => {
                    if let Some(key) = self.download_queue.pop_front() {
                        self.media_state.downloads.complete(&key, path.clone());
                        self.media_local.insert(key.clone(), path.clone());
                        if self.save_as_key.as_deref() == Some(&key) {
                            self.save_as_key = None;
                            self.save_media_as(&path);
                        }
                    }
                    self.toast(format!("Baixado: {}", path.display()));
                }
                Event::Resolved { chat } => {
                    self.busy = false;
                    let id = chat.id.clone();
                    if !self.chats.iter().any(|c| c.id == id) {
                        self.chats.insert(0, chat);
                    }
                    self.open_chat(&id);
                }
                Event::MessageDeleted {
                    chat_id,
                    message_ids,
                } => {
                    // Ghost mode (local): guarda cópia antes de remover.
                    if self.settings.ghost_deleted {
                        let targets: Vec<String> = if chat_id.is_empty() {
                            self.histories.keys().cloned().collect()
                        } else {
                            vec![chat_id.clone()]
                        };
                        for cid in targets {
                            if let Some(history) = self.histories.get(&cid) {
                                for m in history.iter().filter(|m| message_ids.contains(&m.id)) {
                                    let name = self
                                        .chats
                                        .iter()
                                        .find(|c| c.id == cid)
                                        .map(|c| c.name.clone())
                                        .unwrap_or_default();
                                    self.ghost_cache.push(GhostMsg {
                                        chat_id: cid.clone(),
                                        chat_name: name,
                                        text: if m.text.is_empty() {
                                            m.media_label.clone().unwrap_or_default()
                                        } else {
                                            m.text.clone()
                                        },
                                        date: m.date,
                                        edited: false,
                                    });
                                }
                            }
                        }
                        self.ghost_cache.truncate(200);
                    }
                    if chat_id.is_empty() {
                        for history in self.histories.values_mut() {
                            history.retain(|m| !message_ids.contains(&m.id));
                        }
                    } else if let Some(history) = self.histories.get_mut(&chat_id) {
                        history.retain(|m| !message_ids.contains(&m.id));
                    }
                }
                Event::Folders(folders) => {
                    self.folders = folders;
                }
                Event::SearchResults(hits) => {
                    self.busy = false;
                    self.status = format!("{} resultado(s) na busca", hits.len());
                    self.search_results = Some(hits);
                }
                Event::RecentStickers(stickers) => {
                    self.stickers = stickers;
                }
                Event::StickerFile {
                    sticker_id,
                    path,
                    kind,
                } => {
                    self.sticker_player.load_file(&sticker_id, &path, kind);
                    if let Some(e) = self.sticker_player.error(&sticker_id) {
                        self.status = format!("sticker não tocou: {e}");
                    }
                }
                Event::Avatar { chat_id, path } => {
                    self.avatar_failed.remove(&chat_id);
                    self.avatar_textures.remove(&chat_id);
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                        chat.photo_path = Some(path);
                    }
                }
                Event::Presence {
                    chat_id,
                    online,
                    typing,
                } => {
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                        chat.online = online;
                    }
                    if typing {
                        self.typing_chats.insert(chat_id);
                    } else {
                        self.typing_chats.remove(&chat_id);
                    }
                }
                Event::ReadReceipt { chat_id, max_id } => {
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                        chat.read_outbox_max_id = chat.read_outbox_max_id.max(max_id);
                    }
                }
                Event::SecretChats(list) => {
                    self.secret_chats = list;
                }
                Event::SecretChatUpdated(summary) => {
                    self.busy = false;
                    if let Some(existing) =
                        self.secret_chats.iter_mut().find(|c| c.id == summary.id)
                    {
                        *existing = summary;
                    } else {
                        self.secret_chats.insert(0, summary);
                    }
                }
                Event::SecretRequested(summary) => {
                    if !self.secret_chats.iter().any(|c| c.id == summary.id) {
                        self.secret_chats.insert(0, summary.clone());
                    }
                    self.status = format!("pedido de chat secreto de {}", summary.peer_name);
                    if !self.demo && self.settings.notifications {
                        self.desktop_notify("Chat secreto", "novo pedido de chat secreto", None);
                    }
                    self.pending_secret = Some(summary);
                }
                Event::SecretDiscarded { id } => {
                    self.busy = false;
                    self.secret_chats.retain(|c| c.id != id);
                    self.secret_histories.remove(&id);
                    if self.selected_secret == Some(id) {
                        self.selected_secret = None;
                    }
                    if self.pending_secret.as_ref().map(|c| c.id) == Some(id) {
                        self.pending_secret = None;
                    }
                    self.status = "chat secreto encerrado".into();
                }
                Event::SecretHistory { id, messages } => {
                    self.busy = false;
                    self.secret_histories.insert(id, messages);
                }
                Event::SecretIncoming { id, message } => {
                    if self.selected_secret != Some(id) && !self.demo && self.settings.notifications
                    {
                        // Notificação genérica: texto secreto nunca vaza.
                        self.desktop_notify("Chat secreto", "nova mensagem secreta", None);
                    }
                    let history = self.secret_histories.entry(id).or_default();
                    if !history.iter().any(|m| m.random_id == message.random_id) {
                        history.push(message);
                    }
                    if self.selected_secret == Some(id) && !self.demo {
                        self.service.send(Command::SecretMarkRead { id });
                    }
                }
                Event::SecretSent { id, message } => {
                    self.busy = false;
                    let history = self.secret_histories.entry(id).or_default();
                    if !history.iter().any(|m| m.random_id == message.random_id) {
                        history.push(message);
                    }
                }
                Event::SecretTyping { id, typing } => {
                    if typing {
                        self.secret_typing.insert(id);
                    } else {
                        self.secret_typing.remove(&id);
                    }
                }
                Event::SecretRead { id } => {
                    if let Some(history) = self.secret_histories.get_mut(&id) {
                        for m in history.iter_mut() {
                            if m.outgoing {
                                m.read = true;
                            }
                        }
                    }
                }
                Event::SecretReaction {
                    id,
                    target_random_id,
                    emoji,
                    custom_emoji_id,
                    removed,
                    outgoing,
                } => {
                    if let Some(history) = self.secret_histories.get_mut(&id) {
                        if let Some(message) =
                            history.iter_mut().find(|m| m.random_id == target_random_id)
                        {
                            message.reactions.retain(|r| r.outgoing != outgoing);
                            if !removed {
                                message
                                    .reactions
                                    .push(telegram_core::secret::SecretReactionItem {
                                        emoji,
                                        custom_emoji_id,
                                        outgoing,
                                    });
                            }
                        }
                    }
                }
                Event::CloudStorageResult {
                    req_id,
                    queued,
                    outcome,
                    ..
                } => {
                    if queued {
                        self.status =
                            "mini app: CloudStorage na fila offline, aguardando rede".into();
                    } else if let Some(id) = req_id
                        .strip_prefix("cloud-")
                        .and_then(|id| id.parse::<u64>().ok())
                    {
                        if let Some(win) = &mut self.miniapp {
                            match outcome {
                                Ok(outcome) => {
                                    win.cloud.complete(id, &outcome);
                                    self.status = "mini app: CloudStorage sincronizado".into();
                                }
                                Err(e) => {
                                    // Core já tentou com retry: encerra
                                    // a operação na fila host.
                                    win.cloud.complete(
                                        id,
                                        &telegram_core::cloud_sync::CloudOutcome::default(),
                                    );
                                    self.status = format!("mini app: CloudStorage falhou ({e})");
                                }
                            }
                        }
                        // Segunda perna do clear entra na fila aqui.
                        self.flush_miniapp_cloud_queue();
                    }
                }
                Event::CustomMethodResult {
                    req_id, outcome, ..
                } => {
                    if let Some(id) = req_id
                        .strip_prefix("invoke-")
                        .and_then(|id| id.parse::<u64>().ok())
                    {
                        let mut actions = Vec::new();
                        if let Some(win) = &mut self.miniapp {
                            let done = win
                                .cloud
                                .complete(id, &telegram_core::cloud_sync::CloudOutcome::default());
                            let callback_id = done.and_then(|op| op.callback_id);
                            let result = outcome.map(|json| {
                                serde_json::from_str::<serde_json::Value>(&json)
                                    .unwrap_or(serde_json::Value::String(json))
                            });
                            actions = win.app.deliver_custom_method_result(callback_id, result);
                        }
                        if !actions.is_empty() {
                            self.handle_miniapp_actions(ctx, actions);
                            self.flush_miniapp_cloud_queue();
                        }
                    }
                }
                Event::MiniAppReady {
                    chat_id,
                    url,
                    query_id,
                } => {
                    self.busy = false;
                    let bot_name = self
                        .chats
                        .iter()
                        .find(|c| c.id == chat_id)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "bot".into());
                    self.load_miniapp_url(chat_id, bot_name, url.0, query_id);
                }
                Event::CallUpdated(mut summary) => {
                    self.busy = false;
                    if summary.phase != CallPhase::Ringing {
                        self.call.incoming = false;
                    }
                    // Grupo: o core emite Connecting (join aceito);
                    // Active/timer só quando a mídia conecta aqui.
                    if summary.kind == CallKind::Group && self.call.media_connected {
                        summary.phase = CallPhase::Active;
                    }
                    // 1:1: o core emite Active quando o DH fecha;
                    // Active/timer só quando a mídia P2P conecta aqui.
                    if summary.kind == CallKind::Direct
                        && summary.phase == CallPhase::Active
                        && !self.call.media_connected
                    {
                        summary.phase = CallPhase::Connecting;
                    }
                    if summary.phase == CallPhase::Active && self.call.started.is_none() {
                        self.call.started = Some(Instant::now());
                    }
                    self.call.summary = Some(summary);
                }
                Event::CallIncoming(summary) => {
                    self.busy = false;
                    if !self.demo && self.settings.notifications {
                        self.desktop_notify(
                            "Chamada recebida",
                            &format!("{} está ligando", summary.title),
                            None,
                        );
                    }
                    self.call.incoming = true;
                    self.call.minimized = false;
                    self.call.summary = Some(summary);
                }
                Event::CallEnded {
                    chat_id,
                    title,
                    reason,
                } => {
                    self.busy = false;
                    let _ = chat_id;
                    self.call.clear();
                    self.status = format!("chamada com {title}: {reason}");
                }
                Event::DirectCallEstablished {
                    chat_id,
                    outgoing,
                    stun_servers,
                    classified,
                } => {
                    self.busy = false;
                    let ours = self
                        .call
                        .summary
                        .as_ref()
                        .is_some_and(|s| s.chat_id == chat_id && s.kind == CallKind::Direct);
                    if ours {
                        if let Some(media) = self.call.direct_media.take() {
                            media.stop();
                        }
                        self.call.media_connected = false;
                        let muted = self
                            .call
                            .summary
                            .as_ref()
                            .is_some_and(|summary| summary.muted);
                        match call_media::DirectCallMedia::start_with_servers(
                            outgoing,
                            muted,
                            stun_servers,
                            classified,
                        ) {
                            Ok(media) => {
                                // Sinalização que chegou antes do
                                // driver nascer, na ordem.
                                for json in self.call.pending_signaling.drain(..) {
                                    media.send(call_media::MediaCommand::ApplySignaling { json });
                                }
                                self.call.direct_media = Some(media);
                                self.status = "conectando áudio da chamada 1:1…".into();
                            }
                            Err(e) => {
                                self.call.media_error = Some(e.clone());
                                self.error = Some(format!("mídia da chamada: {e}"));
                            }
                        }
                    }
                }
                Event::CallSignaling { json } => {
                    match &self.call.direct_media {
                        Some(media) => {
                            media.send(call_media::MediaCommand::ApplySignaling { json });
                        }
                        // Driver ainda não nasceu: guarda p/ drenar
                        // no DirectCallEstablished (teto p/ não
                        // acumular sem chamada).
                        None => {
                            if self.call.pending_signaling.len() < 128 {
                                self.call.pending_signaling.push(json);
                            }
                        }
                    }
                }
                Event::GroupCallInfo {
                    chat_id,
                    active,
                    scheduled,
                    participants_count,
                    title,
                } => {
                    self.call.group_info.insert(
                        chat_id,
                        call_ui::GroupCallInfo {
                            active,
                            scheduled,
                            participants_count,
                            title,
                        },
                    );
                }
                Event::GroupCallParticipants {
                    chat_id,
                    participants,
                } => {
                    let ours = self
                        .call
                        .summary
                        .as_ref()
                        .is_some_and(|s| s.chat_id == chat_id && s.kind == CallKind::Group);
                    if ours || self.call.summary.is_none() {
                        let sources: Vec<u32> =
                            participants.iter().filter_map(|p| p.source).collect();
                        let video_sources: Vec<(u32, Option<u32>)> = participants
                            .iter()
                            .flat_map(|p| p.video_sources.iter().copied())
                            .collect();
                        self.call.participants = participants;
                        if let Some(media) = &self.call.media {
                            media.send(call_media::MediaCommand::SyncSources(sources));
                            media.send(call_media::MediaCommand::SyncVideoSources(video_sources));
                        }
                    }
                }
                Event::GroupCallConnection {
                    chat_id,
                    params_json,
                } => {
                    let sources: Vec<u32> = self
                        .call
                        .participants
                        .iter()
                        .filter_map(|p| p.source)
                        .collect();
                    match &self.call.media {
                        Some(media) => {
                            media.send(call_media::MediaCommand::ApplyRemote {
                                params_json,
                                sources,
                            });
                            self.status = "conectando mídia da chamada de grupo…".into();
                        }
                        None => {
                            self.status =
                                format!("resposta da chamada de {chat_id} sem mídia local");
                        }
                    }
                }
                Event::GroupCallJoinFailed {
                    chat_id,
                    ssrc_duplicate,
                    message,
                } => {
                    self.busy = false;
                    if ssrc_duplicate && self.call.join_attempts < 3 {
                        self.status = "SSRC duplicado; tentando de novo…".into();
                        self.rejoin_group_call(&chat_id);
                    } else {
                        self.call.clear();
                        self.error = Some(format!("entrar na chamada: {message}"));
                    }
                }
                Event::GroupCallConnectionLost { chat_id } => {
                    if self.call.join_attempts < 5 {
                        self.status = "conexão da chamada caiu; reconectando…".into();
                        self.call.media_connected = false;
                        self.rejoin_group_call(&chat_id);
                    } else {
                        self.call.clear();
                        self.error = Some("chamada de grupo: reconexões esgotadas".into());
                    }
                }
                Event::ReplyThumb {
                    chat_id,
                    message_id,
                    bytes,
                    error,
                } => {
                    let key = (chat_id.clone(), message_id);
                    self.reply_thumb_requested.remove(&key);
                    match bytes {
                        Some(bytes) => {
                            self.reply_thumb_failed.remove(&key);
                            self.reply_thumb_cache.insert(key, bytes.clone());
                            if let Some(history) = self.histories.get_mut(&chat_id) {
                                for msg in history.iter_mut() {
                                    if msg.reply_to == Some(message_id) {
                                        msg.reply_thumb = Some(bytes.clone());
                                        msg.reply_has_thumb = true;
                                    }
                                }
                            }
                        }
                        None => {
                            // Sem mídia visual ou falha: colapsa o
                            // placeholder (erro não vira toast —
                            // thumb é detalhe, não ação do usuário).
                            self.reply_thumb_failed.insert(key);
                            if let Some(history) = self.histories.get_mut(&chat_id) {
                                for msg in history.iter_mut() {
                                    if msg.reply_to == Some(message_id) && msg.reply_thumb.is_none()
                                    {
                                        msg.reply_has_thumb = false;
                                    }
                                }
                            }
                            let _ = error;
                        }
                    }
                }
                Event::Transcription {
                    chat_id,
                    message_id,
                    pending,
                    text,
                    trial_remains_num,
                    ..
                } => {
                    let key = self.transcription_key(&chat_id, message_id);
                    if pending {
                        self.media_state.set_transcription(
                            &key,
                            if text.is_empty() {
                                media_ui::TranscriptionState::Loading
                            } else {
                                media_ui::TranscriptionState::Partial(text)
                            },
                        );
                    } else {
                        self.media_state
                            .set_transcription(&key, media_ui::TranscriptionState::Done(text));
                        if let Some(restam) = trial_remains_num {
                            self.toast(format!(
                                "Transcrição pronta · trial gratuito: restam {restam}"
                            ));
                        }
                    }
                }
                Event::TranscriptionFailed {
                    chat_id,
                    message_id,
                    message,
                    premium_required: _,
                } => {
                    let key = self.transcription_key(&chat_id, message_id);
                    self.media_state.set_transcription(
                        &key,
                        media_ui::TranscriptionState::Failed(message.clone()),
                    );
                    self.toast(message);
                }
                Event::ReportOptions {
                    chat_id,
                    title,
                    options,
                    ..
                } => {
                    if let Some(dialog) = &mut self.report_dialog {
                        if dialog.chat_id == chat_id {
                            dialog.busy = false;
                            dialog.error = None;
                            dialog.stage = ReportStage::Choose { title, options };
                        }
                    }
                }
                Event::ReportComment {
                    chat_id,
                    option,
                    optional,
                    ..
                } => {
                    if let Some(dialog) = &mut self.report_dialog {
                        if dialog.chat_id == chat_id {
                            dialog.busy = false;
                            dialog.error = None;
                            dialog.stage = ReportStage::Comment { option, optional };
                        }
                    }
                }
                Event::Reported { .. } => {
                    self.report_dialog = None;
                    self.toast("Denúncia enviada ao Telegram");
                }
                Event::ReportFailed { message, .. } => {
                    if let Some(dialog) = &mut self.report_dialog {
                        dialog.busy = false;
                        dialog.error = Some(message);
                    } else {
                        self.toast(message);
                    }
                }
                Event::TwoFactorStatus { status } => {
                    self.twofa_busy = false;
                    self.twofa_status_requested = true;
                    if self.twofa_hint.is_empty() {
                        self.twofa_hint = status.hint.clone().unwrap_or_default();
                    }
                    self.twofa_status = Some(status);
                }
                Event::TwoFactorUpdated { status, message } => {
                    self.twofa_busy = false;
                    self.twofa_remove_confirm = false;
                    self.twofa_current.clear();
                    self.twofa_new.clear();
                    self.twofa_confirm_new.clear();
                    self.twofa_email_code.clear();
                    if status.is_some() {
                        self.twofa_status = status;
                        self.twofa_status_requested = true;
                    }
                    self.twofa_message = Some(message.clone());
                    self.toast(message);
                }
                Event::TwoFactorFailed {
                    message,
                    email_code_len,
                } => {
                    self.twofa_busy = false;
                    self.twofa_message = Some(message.clone());
                    self.toast(message);
                    let _ = email_code_len;
                }
                Event::Surface(ev) => {
                    self.busy = false;
                    self.surface.on_event(&ev);
                    match &ev {
                        SurfaceEvent::Done(text) => self.status = text.clone(),
                        SurfaceEvent::Created { title } => {
                            self.status = format!("criado: {title}");
                            self.service.send(Command::LoadDialogs { limit: 200 });
                        }
                        SurfaceEvent::Blocked { blocked, .. } => {
                            self.status = if *blocked {
                                "contato bloqueado".into()
                            } else {
                                "contato desbloqueado".into()
                            };
                        }
                        SurfaceEvent::InlineResults {
                            chat_id,
                            bot_username,
                            query,
                            offset,
                            page,
                        } if bot_username == gif_search::GIF_BOT_USERNAME
                            && self.selected.as_deref() == Some(chat_id.as_str()) =>
                        {
                            let append = !offset.is_empty();
                            let generation = self.gif_state.generation;
                            let gif_page = telegram_core::surface_polls::gif_results_page(page);
                            self.gif_state
                                .on_results(generation, query, gif_page, append);
                        }
                        SurfaceEvent::GifThumb { key, path } => {
                            self.gif_thumb_requested.remove(key);
                            if let Some(texture) = load_gif_thumb_texture(ctx, key, path) {
                                self.gif_textures.insert(key.clone(), texture);
                            } else {
                                self.gif_thumb_failed.insert(key.clone());
                            }
                        }
                        SurfaceEvent::GifThumbFailed { key, .. } => {
                            self.gif_thumb_requested.remove(key);
                            self.gif_thumb_failed.insert(key.clone());
                        }
                        SurfaceEvent::AccountSwitched { .. } => {
                            self.chats.clear();
                            self.histories.clear();
                            self.selected = None;
                            self.connect();
                        }
                        _ => {}
                    }
                }
                // Wave 1A: eventos estendidos ainda sem UI (próxima wave).
                Event::Extended(ev) => self.handle_extended(ev),
                Event::LoggedOut => {
                    self.chats.clear();
                    self.histories.clear();
                    self.folders.clear();
                    self.selected = None;
                    self.secret_chats.clear();
                    self.secret_histories.clear();
                    self.selected_secret = None;
                    self.call.clear();
                    self.call.group_info.clear();
                    self.screen = Screen::Phone;
                    self.status = "sessão encerrada".into();
                }
                Event::Error(e) => {
                    self.busy = false;
                    if self.gif_state.loading || self.gif_state.loading_more {
                        let generation = self.gif_state.generation;
                        self.gif_state.on_error(generation, e.clone());
                    }
                    // Mute otimista pode ter falhado no servidor:
                    // mídia volta ao estado do resumo.
                    if let Some(summary) = &self.call.summary {
                        if let Some(media) = &self.call.media {
                            media.send(call_media::MediaCommand::SetMuted(summary.muted));
                        }
                        if let Some(media) = &self.call.direct_media {
                            media.send(call_media::MediaCommand::SetMuted(summary.muted));
                        }
                    }
                    self.error = Some(e);
                }
            }
            ctx.request_repaint();
        }
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// Eventos dos drivers de mídia (grupo e 1:1) +
    /// `checkGroupCall` periódico.
    fn handle_extended(&mut self, ev: ExtendedEvent) {
        match ev {
            ExtendedEvent::ChatMuted {
                chat_id,
                muted,
                mute_until,
            } => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                    c.muted = muted;
                    c.mute_until = mute_until;
                }
            }
            ExtendedEvent::ChatPinned { chat_id, pinned } => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                    c.pinned = pinned;
                }
            }
            ExtendedEvent::ChatArchived { chat_id, archived } => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                    c.archived = archived;
                }
            }
            ExtendedEvent::ChatMarkedUnread { chat_id, unread } => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                    c.unread_mark = unread;
                }
            }
            ExtendedEvent::ChatMarkedRead { chat_id } => {
                if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                    c.unread = 0;
                    c.mention_unread = 0;
                    c.unread_mark = false;
                }
            }
            ExtendedEvent::ChatDeleted { chat_id } | ExtendedEvent::ChatLeft { chat_id } => {
                self.chats.retain(|c| c.id != chat_id);
                self.histories.remove(&chat_id);
                if self.selected.as_deref() == Some(&chat_id) {
                    self.selected = None;
                }
            }
            ExtendedEvent::OlderHistory {
                chat_id,
                messages,
                has_more,
                ..
            } => {
                self.older_loading.remove(&chat_id);
                if !has_more {
                    self.older_done.insert(chat_id.clone());
                }
                let history = self.histories.entry(chat_id.clone()).or_default();
                let known: HashSet<i32> = history.iter().map(|m| m.id).collect();
                let mut merged: Vec<MessageItem> = messages
                    .into_iter()
                    .filter(|m| !known.contains(&m.id))
                    .collect();
                let added = merged.len();
                merged.append(history);
                *history = merged;
                if added > 0 {
                    self.older_restore = Some((chat_id, added));
                }
            }
            ExtendedEvent::SearchInChatResults {
                messages, total, ..
            } => {
                let mut ids: Vec<i32> = messages.iter().map(|m| m.id).collect();
                ids.sort_unstable();
                if let Some(search) = &mut self.in_search {
                    search.results = ids;
                    search.total = total;
                    search.idx = search.results.len().saturating_sub(1);
                }
                if let Some(id) = self
                    .in_search
                    .as_ref()
                    .and_then(|s| s.results.get(s.idx).copied())
                {
                    self.jump_to_message(id);
                }
            }
            ExtendedEvent::InvitePreview(preview) => {
                self.toast(format!("Convite: {}", preview.title));
            }
            ExtendedEvent::JoinedChat { chat, title } => {
                if let Some(chat) = chat {
                    let id = chat.id.clone();
                    if !self.chats.iter().any(|c| c.id == id) {
                        self.chats.insert(0, chat);
                    }
                    self.open_chat(&id);
                }
                self.toast(format!("Você entrou em {title}"));
            }
            ExtendedEvent::Contacts(contacts) => {
                self.contacts = contacts;
            }
            ExtendedEvent::OwnProfile(profile) => {
                self.me_name = profile.first_name.clone();
                self.own_profile = Some(profile);
            }
            ExtendedEvent::CallbackAnswered { answer, .. } => {
                if let Some(url) = answer.url {
                    self.toast("Abrindo link do bot…");
                    let _ = url;
                } else if let Some(text) = answer.message {
                    self.toast(text);
                }
            }
            ExtendedEvent::ChatInfo(info) => {
                self.chat_info = Some(info);
            }
            ExtendedEvent::DraftSaved { .. } => {}
            ExtendedEvent::StoryPosted { .. } => self.toast("História publicada"),
            ExtendedEvent::StoryReacted { .. } => {}
        }
    }

    fn poll_call_media(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(media) = &self.call.media {
            while let Ok(event) = media.events.try_recv() {
                events.push(event);
            }
        }
        if let Some(media) = &self.call.direct_media {
            while let Ok(event) = media.events.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            match event {
                call_media::MediaEvent::Connected => {
                    self.call.media_connected = true;
                    self.call.media_error = None;
                    self.call.join_attempts = 0;
                    if self.call.started.is_none() {
                        self.call.started = Some(Instant::now());
                    }
                    if let Some(summary) = self.call.summary.as_mut() {
                        summary.phase = CallPhase::Active;
                    }
                    self.status = if self.call.is_group() {
                        "chamada de grupo conectada".into()
                    } else {
                        "chamada 1:1 conectada".into()
                    };
                }
                call_media::MediaEvent::Signaling(json) => {
                    self.service.send(Command::CallSignaling { json });
                }
                call_media::MediaEvent::RemoteLevel {
                    level_dbov_neg,
                    voice,
                } => {
                    // 1:1 não tem lista de participantes: chave 0 é
                    // o outro lado no anel de quem fala.
                    if voice && level_dbov_neg <= 70 {
                        self.call
                            .speaking_until
                            .insert(0, Instant::now() + Duration::from_millis(600));
                    }
                }
                call_media::MediaEvent::PeerMuted(muted) => {
                    self.status = if muted {
                        "o outro lado mutou o microfone".into()
                    } else {
                        "o outro lado desmutou o microfone".into()
                    };
                }
                call_media::MediaEvent::AudioLevel {
                    ssrc,
                    level_dbov_neg,
                    voice,
                } => {
                    // -dBov: 0 = alto, 127 = silêncio. Voz + nível
                    // razoável = falando (anel por ~600 ms).
                    if voice && level_dbov_neg <= 70 {
                        self.call
                            .speaking_until
                            .insert(ssrc, Instant::now() + Duration::from_millis(600));
                    }
                }
                call_media::MediaEvent::LocalLevel {
                    level_dbov_neg,
                    voice,
                } => {
                    let muted = self
                        .call
                        .summary
                        .as_ref()
                        .is_some_and(|summary| summary.muted);
                    if voice && level_dbov_neg <= 70 && !muted {
                        self.call.local_speaking_until =
                            Some(Instant::now() + Duration::from_millis(600));
                    }
                }
                call_media::MediaEvent::Device(message) => {
                    self.call.media_error = Some(message.clone());
                    self.status = message;
                }
                call_media::MediaEvent::Error(message) => {
                    self.call.media_error = Some(message.clone());
                    self.status = format!("mídia da chamada: {message}");
                }
                call_media::MediaEvent::VideoFrame {
                    ssrc,
                    width,
                    height,
                    rgba,
                } => {
                    self.call.on_video_frame(ctx, ssrc, width, height, rgba);
                }
                call_media::MediaEvent::LocalVideoFrame {
                    width,
                    height,
                    rgba,
                } => {
                    self.call.on_local_video_frame(ctx, width, height, rgba);
                }
                call_media::MediaEvent::PeerVideoState(on) => self.call.peer_video_on = on,
                call_media::MediaEvent::CameraState(on) => self.call.camera_on = on,
                call_media::MediaEvent::LocalScreenFrame {
                    width,
                    height,
                    rgba,
                } => {
                    self.call.on_local_screen_frame(ctx, width, height, rgba);
                }
                call_media::MediaEvent::PeerScreencastState(on) => {
                    self.call.peer_screencast_on = on;
                    self.status = if on {
                        "o outro lado está compartilhando a tela".into()
                    } else {
                        "o outro lado parou de compartilhar a tela".into()
                    };
                }
                call_media::MediaEvent::PeerScreenSsrc(ssrc) => {
                    self.call.peer_screen_ssrc = Some(ssrc);
                }
                call_media::MediaEvent::ScreencastState(on) => {
                    self.call.screencast_on = on;
                    self.status = if on {
                        "compartilhando sua tela".into()
                    } else {
                        "compartilhamento de tela parado".into()
                    };
                }
                call_media::MediaEvent::Closed => {
                    self.call.media_connected = false;
                    self.status = "mídia da chamada fechou".into();
                }
            }
            ctx.request_repaint();
        }
        // checkGroupCall a cada ~4s com a mídia de grupo de pé
        // (doc oficial); 1:1 não tem check.
        if self.call.media_connected && self.call.is_group() && !self.demo {
            let due = self
                .call
                .last_check
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(4));
            if due {
                self.call.last_check = Some(Instant::now());
                self.service.send(Command::GroupCallCheck);
            }
        }
    }

    /// Tela/barra de chamada sobre a UI principal.
    fn ui_call(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        if let Some(action) = call_ui::show(ctx, &mut self.call, p, &self.avatar_textures) {
            self.handle_call_action(action);
        }
    }

    fn handle_call_action(&mut self, action: call_ui::CallAction) {
        match action {
            call_ui::CallAction::Expand => self.call.minimized = false,
            call_ui::CallAction::Accept => {
                self.call.incoming = false;
                if self.demo {
                    self.status = String::new();
                } else {
                    self.service.send(Command::CallAccept);
                }
            }
            call_ui::CallAction::Decline => {
                if self.demo {
                    self.call.clear();
                } else {
                    self.service.send(Command::CallDiscard);
                }
            }
            call_ui::CallAction::End => {
                if self.demo {
                    self.call.clear();
                    self.status = String::new();
                } else if self.call.is_group() {
                    if let Some(media) = self.call.media.take() {
                        media.stop();
                    }
                    self.service.send(Command::GroupCallLeave);
                } else {
                    if let Some(media) = self.call.direct_media.take() {
                        media.stop();
                    }
                    self.call.pending_signaling.clear();
                    self.service.send(Command::CallDiscard);
                }
            }
            call_ui::CallAction::ToggleCamera => {
                let on = !self.call.camera_on;
                if let Some(media) = &self.call.media {
                    media.send(call_media::MediaCommand::SetCamera(on));
                }
                if let Some(media) = &self.call.direct_media {
                    media.send(call_media::MediaCommand::SetCamera(on));
                }
                if self.demo {
                    self.call.camera_on = on;
                }
            }
            call_ui::CallAction::ToggleScreencast => {
                let on = !self.call.screencast_on;
                if let Some(media) = &self.call.direct_media {
                    media.send(call_media::MediaCommand::SetScreencast(on));
                } else if self.demo {
                    self.call.screencast_on = on;
                } else {
                    self.status = "compartilhar tela: só em chamada 1:1 estabelecida".into();
                }
            }
            call_ui::CallAction::ToggleMute => {
                let Some(summary) = self.call.summary.as_mut() else {
                    return;
                };
                summary.muted = !summary.muted;
                let muted = summary.muted;
                let group = summary.kind == CallKind::Group;
                if let Some(media) = &self.call.media {
                    media.send(call_media::MediaCommand::SetMuted(muted));
                }
                if let Some(media) = &self.call.direct_media {
                    media.send(call_media::MediaCommand::SetMuted(muted));
                }
                if !self.demo {
                    if group {
                        self.service.send(Command::GroupCallMute { muted });
                    } else {
                        self.service.send(Command::CallMute { muted });
                    }
                }
            }
        }
    }

    /// Botão de chamada 1:1 no cabeçalho da conversa com usuário.
    fn start_direct_call(&mut self, chat: &ChatSummary) {
        if self.demo {
            self.call = call_ui::demo_call();
            self.status = String::new();
            return;
        }
        if self.call.in_call() {
            self.status = "já há uma chamada em andamento".into();
            return;
        }
        self.call.summary = Some(CallSummary {
            chat_id: chat.id.clone(),
            title: chat.name.clone(),
            kind: CallKind::Direct,
            phase: CallPhase::Calling,
            outgoing: true,
            muted: false,
            can_self_unmute: true,
            participants_count: 2,
            started_unix: 0,
            photo_path: chat.photo_path.clone(),
        });
        self.call.incoming = false;
        self.call.minimized = false;
        self.service.send(Command::CallStart {
            chat_id: chat.id.clone(),
        });
    }

    /// Botão/banner de group call: mídia local nasce aqui (envelope
    /// de join), o core cria/inicia/entrar e devolve o SFU.
    fn join_group_call(&mut self, chat: &ChatSummary) {
        if self.demo {
            self.call = call_ui::demo_call();
            self.status = String::new();
            return;
        }
        if self.call.in_call() {
            self.status = "já há uma chamada em andamento".into();
            return;
        }
        self.call.join_attempts = 0;
        self.call.summary = Some(CallSummary {
            chat_id: chat.id.clone(),
            title: chat.name.clone(),
            kind: CallKind::Group,
            phase: CallPhase::Connecting,
            outgoing: true,
            muted: false,
            can_self_unmute: true,
            participants_count: 0,
            started_unix: 0,
            photo_path: chat.photo_path.clone(),
        });
        self.call.incoming = false;
        self.call.minimized = false;
        self.rejoin_group_call(&chat.id.clone());
    }

    /// (Re)cria o driver de mídia com SSRC novo e reenvia o join.
    fn rejoin_group_call(&mut self, chat_id: &str) {
        if let Some(media) = self.call.media.take() {
            media.stop();
        }
        self.call.media_connected = false;
        self.call.join_attempts += 1;
        let muted = self
            .call
            .summary
            .as_ref()
            .is_some_and(|summary| summary.muted);
        match call_media::CallMedia::start(muted) {
            Ok(media) => {
                let params_json = media.params_json.clone();
                let ssrc = media.ssrc;
                self.call.media = Some(media);
                self.service.send(Command::GroupCallJoin {
                    chat_id: chat_id.to_string(),
                    params_json,
                    ssrc,
                    muted,
                });
            }
            Err(e) => {
                self.call.clear();
                self.error = Some(format!("mídia da chamada: {e}"));
            }
        }
    }

    fn ensure_desktop(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_os = "android"))]
        if self.desktop.is_none() && !self.demo {
            let ctx = ctx.clone();
            self.desktop = Some(desktop::DesktopService::start(move || {
                ctx.request_repaint();
            }));
        }
        #[cfg(target_os = "android")]
        let _ = ctx;
    }

    fn tray_active(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            self.desktop.as_ref().is_some_and(|d| d.tray_registered())
        }
        #[cfg(target_os = "android")]
        {
            false
        }
    }

    fn set_window_visible(&mut self, ctx: &egui::Context, visible: bool) {
        self.window_visible = visible;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
        if visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        #[cfg(not(target_os = "android"))]
        if let Some(desktop) = &self.desktop {
            desktop.set_window_visible(visible);
        }
    }

    /// Eventos da tray/notificação + badge de não lidas.
    fn poll_desktop(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_os = "android"))]
        {
            let mut events = Vec::new();
            if let Some(desktop) = &self.desktop {
                while let Ok(event) = desktop.events.try_recv() {
                    events.push(event);
                }
                let unread: i32 = self
                    .chats
                    .iter()
                    .filter(|c| !c.muted)
                    .map(|c| c.unread.max(0))
                    .sum();
                desktop.set_unread(unread as u32);
            }
            for event in events {
                match event {
                    desktop::DesktopEvent::ToggleWindow => {
                        let visible = !self.window_visible;
                        self.set_window_visible(ctx, visible);
                    }
                    desktop::DesktopEvent::Quit => {
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    desktop::DesktopEvent::OpenChat(chat_id) => {
                        self.set_window_visible(ctx, true);
                        if self.screen == Screen::Main {
                            self.open_chat(&chat_id);
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "android")]
        let _ = ctx;
    }

    /// Notificação desktop; com chat, o clique abre a conversa
    /// (D-Bus). Sem barramento, cai p/ notify-send sem clique.
    fn desktop_notify(&self, title: &str, body: &str, chat_id: Option<&str>) {
        #[cfg(not(target_os = "android"))]
        if let Some(desktop) = &self.desktop {
            desktop.notify(title, body, chat_id);
            return;
        }
        #[cfg(target_os = "android")]
        let _ = chat_id;
        notify_desktop(title, body);
    }

    /// Notifica mensagem de chat que não está aberto.
    fn maybe_notify(&self, chat_id: &str, message: &MessageItem) {
        if self.demo
            || !self.settings.notifications
            || message.outgoing
            || self.selected.as_deref() == Some(chat_id)
        {
            return;
        }
        let chat = self.chats.iter().find(|c| c.id == chat_id);
        // Silenciado não notifica, exceto menção direta.
        if chat.is_some_and(|c| c.muted) && !message.mentioned {
            return;
        }
        let name = chat
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Telegram".into());
        if !self.settings.notify_preview {
            self.desktop_notify("Telegram Rust", "nova mensagem", Some(chat_id));
            return;
        }
        let body = if message.text.is_empty() {
            message
                .media_label
                .as_ref()
                .map(|m| format!("[{m}]"))
                .unwrap_or_default()
        } else {
            truncate(&message.text.replace('\n', " "), 120)
        };
        let title = match &message.sender {
            Some(sender) if sender != &name => format!("{name} · {sender}"),
            _ => name,
        };
        self.desktop_notify(&title, &body, Some(chat_id));
        if self.settings.notify_sound {
            #[cfg(not(target_os = "android"))]
            let _ = std::process::Command::new("canberra-gtk-play")
                .args(["-i", "message-new-instant"])
                .spawn();
        }
    }

    fn upsert_message(&mut self, chat_id: &str, message: MessageItem, incoming: bool) {
        if let Some(chat) = self.chats.iter_mut().find(|c| c.id == chat_id) {
            chat.preview = if message.text.is_empty() {
                message
                    .media_label
                    .as_ref()
                    .map(|m| format!("[{m}]"))
                    .unwrap_or_default()
            } else {
                message.text.replace('\n', " ")
            };
            chat.last_date = message.date;
            chat.outgoing_last = message.outgoing;
            chat.top_message_id = message.id.max(chat.top_message_id);
            chat.preview_sender = if message.outgoing {
                None
            } else {
                message.sender.clone()
            };
            chat.preview_media_kind = message.media.as_ref().map(|m| m.kind);
            if incoming && !message.outgoing && self.selected.as_deref() != Some(chat_id) {
                chat.unread += 1;
                if message.mentioned {
                    chat.mention_unread += 1;
                }
            }
            if incoming
                && !message.outgoing
                && self.selected.as_deref() == Some(chat_id)
                && !self.conv_at_bottom
            {
                self.new_below += 1;
            }
        }
        if self.settings.ghost_edited {
            if let Some(old) = self
                .histories
                .get(chat_id)
                .and_then(|h| h.iter().find(|m| m.id == message.id))
            {
                if old.text != message.text && !old.text.is_empty() {
                    let name = self
                        .chats
                        .iter()
                        .find(|c| c.id == chat_id)
                        .map(|c| c.name.clone())
                        .unwrap_or_default();
                    self.ghost_cache.push(GhostMsg {
                        chat_id: chat_id.to_string(),
                        chat_name: name,
                        text: old.text.clone(),
                        date: old.date,
                        edited: true,
                    });
                    self.ghost_cache.truncate(200);
                }
            }
        }
        let history = self.histories.entry(chat_id.to_string()).or_default();
        if let Some(existing) = history.iter_mut().find(|m| m.id == message.id) {
            *existing = message;
        } else {
            history.push(message);
        }
    }

    /// Guarda o rascunho do chat atual e restaura o do novo.
    fn stash_draft(&mut self) {
        if let Some(current) = self.selected.clone() {
            if self.editing.is_none() {
                if self.composer.trim().is_empty() {
                    self.drafts.remove(&current);
                } else {
                    self.drafts.insert(current.clone(), self.composer.clone());
                }
                if !self.demo {
                    save_drafts(&self.drafts);
                    // Draft sync com o servidor (messages.saveDraft).
                    self.send_ext(ExtendedCommand::SaveDraft {
                        chat_id: current,
                        text: self.composer.clone(),
                        entities: self.composer_entities.clone(),
                        reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
                        no_webpage: false,
                    });
                }
            }
        }
    }

    fn open_chat(&mut self, chat_id: &str) {
        self.perf.mark_switch();
        // Bolhas já existentes não fazem reveal ao abrir; só as que
        // chegarem depois (pendente/enviada/recebida no fim).
        self.seen_seeded_chats.insert(chat_id.to_string());
        if let Some(history) = self.histories.get(chat_id) {
            let past = Instant::now() - Duration::from_secs(2);
            for msg in history {
                self.msg_seen_at
                    .entry((chat_id.to_string(), msg.id))
                    .or_insert(past);
            }
        }
        if self.selected.as_deref() != Some(chat_id) {
            self.stash_draft();
            self.reply_to = None;
            self.editing = None;
            self.composer = self.drafts.get(chat_id).cloned().unwrap_or_default();
        }
        self.selected = Some(chat_id.to_string());
        self.narrow_slide_from = Some(Instant::now());
        self.selected_secret = None;
        self.focus_composer = true;
        self.selected_msgs.clear();
        self.in_search = None;
        self.new_below = 0;
        self.conv_at_bottom = true;
        self.conv_was_away = false;
        self.scroll_bottom_next = false;
        self.older_restore = None;
        self.pinned_cycle = 0;
        if let Some(id) = self.highlight_msg {
            self.jump_to = Some(id);
            self.highlight_until = Some(
                Instant::now()
                    + Duration::from_secs_f32(
                        interaction::dur::HIGHLIGHT_IN + interaction::dur::HIGHLIGHT_OUT,
                    ),
            );
        }
        self.recent_chats.retain(|c| c != chat_id);
        self.recent_chats.insert(0, chat_id.to_string());
        self.recent_chats.truncate(12);
        // Abre na divisória de não-lidas sem zerar o contador: o
        // MarkRead sai quando a conversa chega ao fim (scroll).
        if let Some(chat) = self.chats.iter().find(|c| c.id == chat_id) {
            if chat.unread > 0 {
                if let Some(first) = self
                    .histories
                    .get(chat_id)
                    .and_then(|h| h.iter().find(|m| m.id > chat.read_inbox_max_id))
                {
                    self.unread_anchor.insert(chat_id.to_string(), first.id);
                    self.jump_to = Some(first.id);
                }
            }
        }
        if !self.demo {
            self.busy = true;
            self.service.send(Command::LoadHistory {
                chat_id: chat_id.to_string(),
                limit: 80,
            });
            // Grupo/canal: descobre group call ativa p/ o banner.
            let is_group = self
                .chats
                .iter()
                .find(|c| c.id == chat_id)
                .is_some_and(|c| matches!(c.kind, ChatKind::Group | ChatKind::Channel));
            if is_group {
                self.service.send(Command::GroupCallLoad {
                    chat_id: chat_id.to_string(),
                });
            }
        }
    }

    fn open_secret(&mut self, id: i32) {
        self.stash_draft();
        self.selected = None;
        self.selected_secret = Some(id);
        self.reply_to = None;
        self.editing = None;
        self.composer.clear();
        self.focus_composer = true;
        if let Some(chat) = self.secret_chats.iter_mut().find(|c| c.id == id) {
            chat.unread = 0;
        }
        if !self.demo {
            self.busy = true;
            self.service.send(Command::SecretHistory { id });
            self.service.send(Command::SecretMarkRead { id });
        }
    }

    fn send_secret_composer(&mut self) {
        let Some(id) = self.selected_secret else {
            return;
        };
        if self.show_attach && !self.attach_path.trim().is_empty() {
            let path = PathBuf::from(self.attach_path.trim());
            let caption = self.composer.trim().to_string();
            self.composer.clear();
            self.attach_path.clear();
            self.show_attach = false;
            if self.demo {
                self.status = String::new();
            } else {
                self.busy = true;
                self.service
                    .send(Command::SecretSendFile { id, path, caption });
            }
            return;
        }
        let text = self.composer.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.composer.clear();
        if self.demo {
            let history = self.secret_histories.entry(id).or_default();
            history.push(SecretMessageItem {
                random_id: jiff::Timestamp::now().as_second(),
                text,
                outgoing: true,
                date: jiff::Timestamp::now().as_second(),
                ttl: 60,
                media_label: None,
                has_file: false,
                read: false,
                reply_to_random_id: None,
                sticker_alt: None,
                reactions: Vec::new(),
            });
        } else {
            self.busy = true;
            self.service.send(Command::SecretSendText { id, text });
        }
    }

    fn send_composer(&mut self) {
        let Some(chat_id) = self.selected.clone() else {
            return;
        };
        let text = self.composer.trim().to_string();

        // Modo edição: salva e sai.
        if let Some(message_id) = self.editing.take() {
            if text.is_empty() {
                self.editing = Some(message_id);
                return;
            }
            self.composer.clear();
            if let Some(msg) = self
                .histories
                .get_mut(&chat_id)
                .and_then(|h| h.iter_mut().find(|m| m.id == message_id))
            {
                msg.text = text.clone();
                msg.edited = true;
            }
            if !self.demo {
                self.service.send(Command::EditMessage {
                    chat_id,
                    message_id,
                    text,
                });
            }
            return;
        }

        if self.show_attach && !self.attach_path.trim().is_empty() {
            let path = PathBuf::from(self.attach_path.trim());
            if self.demo {
                self.toast("Arquivo não enviado");
            } else {
                self.busy = true;
                let kind = if self.attach_as_file {
                    SendMediaKind::Document
                } else {
                    media_kind_for_path(&path)
                };
                let caption_entities = std::mem::take(&mut self.composer_entities);
                self.send_ext(ExtendedCommand::SendMediaPath {
                    chat_id: chat_id.clone(),
                    kind,
                    path,
                    caption: text,
                    caption_entities,
                    duration_secs: None,
                    width: None,
                    height: None,
                    waveform: None,
                    spoiler: false,
                    reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
                });
            }
            self.attach_path.clear();
            self.show_attach = false;
            self.composer.clear();
            self.reply_to = None;
            self.clear_draft(&chat_id);
            return;
        }
        if text.is_empty() {
            return;
        }
        // Bot inline: "@bot consulta" busca em vez de enviar texto.
        if !self.demo && reply_is_none(&self.reply_to) {
            if let Some((bot, query)) = telegram_core::surface_polls::parse_inline_query(&text) {
                self.composer.clear();
                self.clear_draft(&chat_id);
                self.surface.open = true;
                self.surface.tab = 1;
                self.surface.inline_bot = bot.clone();
                self.surface.inline_query = query.clone();
                self.busy = true;
                self.service
                    .send(Command::Surface(SurfaceCommand::InlineQuery {
                        chat_id,
                        bot_username: bot,
                        query,
                        offset: String::new(),
                    }));
                return;
            }
        }
        let raw = self.composer.clone();
        self.composer.clear();
        self.clear_draft(&chat_id);
        let reply = self.reply_to.take();
        let entities = trim_entities(&raw, std::mem::take(&mut self.composer_entities));
        let silent = std::mem::take(&mut self.silent_next);
        if !self.demo {
            // Bolha otimista com relógio (pendente) até o Sent chegar.
            let temp_id = self.next_temp_id;
            self.next_temp_id -= 1;
            self.pending_ids.insert(temp_id);
            let now = jiff::Timestamp::now().as_second();
            self.upsert_message(
                &chat_id,
                MessageItem {
                    id: temp_id,
                    text: text.clone(),
                    outgoing: true,
                    date: now,
                    entities: entities.clone(),
                    reply_to: reply.as_ref().map(|(id, _)| *id),
                    reply_preview: reply.as_ref().map(|(_, preview)| preview.clone()),
                    silent,
                    ..Default::default()
                },
                false,
            );
            self.busy = true;
            self.send_ext(ExtendedCommand::SendTextFormatted {
                chat_id,
                text,
                entities,
                reply_to: reply.map(|(id, _)| id),
                no_webpage: false,
                silent,
            });
            return;
        }
        if self.demo {
            let now = jiff::Timestamp::now().as_second();
            let next_id = self
                .histories
                .get(&chat_id)
                .and_then(|h| h.iter().map(|m| m.id).max())
                .unwrap_or(0)
                + 1;
            self.upsert_message(
                &chat_id,
                MessageItem {
                    id: next_id,
                    text,
                    outgoing: true,
                    date: now,
                    sender: None,
                    media_label: None,
                    reply_to: reply.as_ref().map(|(id, _)| *id),
                    edited: false,
                    reactions: Vec::new(),
                    views: None,
                    reply_preview: reply.map(|(_, preview)| preview),
                    pinned: false,
                    sticker: None,
                    web_app_buttons: Vec::new(),
                    poll: None,
                    ..Default::default()
                },
                false,
            );
        }
    }

    fn clear_draft(&mut self, chat_id: &str) {
        if self.drafts.remove(chat_id).is_some() && !self.demo {
            save_drafts(&self.drafts);
        }
        if !self.demo {
            self.send_ext(ExtendedCommand::ClearDraft {
                chat_id: chat_id.to_string(),
            });
        }
    }

    /// Executa uma ação do menu de contexto / chip de reação.
    fn handle_msg_action(&mut self, ctx: &egui::Context, chat_id: &str, action: MsgAction) {
        match action {
            MsgAction::Download(message_id) => {
                self.start_media_download(chat_id, message_id);
            }
            MsgAction::Reply(msg) => {
                self.editing = None;
                self.reply_to = Some((msg.id, reply_preview_of(&msg)));
                self.focus_composer = true;
            }
            MsgAction::Edit(msg) => {
                self.reply_to = None;
                self.editing = Some(msg.id);
                self.composer = msg.text;
                self.focus_composer = true;
            }
            MsgAction::Delete(message_id) => {
                self.confirm_delete = Some((chat_id.to_string(), vec![message_id]));
            }
            MsgAction::Forward(message_id) => {
                self.forward_from = Some((chat_id.to_string(), message_id));
            }
            MsgAction::Pin(message_id, pin) => {
                if let Some(msg) = self
                    .histories
                    .get_mut(chat_id)
                    .and_then(|h| h.iter_mut().find(|m| m.id == message_id))
                {
                    msg.pinned = pin;
                }
                if !self.demo {
                    self.service.send(Command::PinMessage {
                        chat_id: chat_id.to_string(),
                        message_id,
                        pin,
                    });
                }
            }
            MsgAction::VotePoll(message_id, options) => {
                if !self.demo {
                    self.busy = true;
                    self.service
                        .send(Command::Surface(SurfaceCommand::VotePoll {
                            chat_id: chat_id.to_string(),
                            message_id,
                            options,
                        }));
                }
            }
            MsgAction::Translate(msg) => {
                self.surface.open = true;
                self.surface.tab = 4;
                if !self.demo {
                    let lang = if self.surface.translate_lang.trim().is_empty() {
                        "pt".to_string()
                    } else {
                        self.surface.translate_lang.clone()
                    };
                    self.busy = true;
                    self.service
                        .send(Command::Surface(SurfaceCommand::Translate {
                            chat_id: chat_id.to_string(),
                            message_id: msg.id,
                            text: msg.text,
                            to_lang: lang,
                        }));
                }
            }
            MsgAction::Comments(message_id) => {
                self.surface.open = true;
                self.surface.tab = 2;
                self.surface.comment_target = Some(message_id);
                if !self.demo {
                    self.busy = true;
                    self.service
                        .send(Command::Surface(SurfaceCommand::LoadComments {
                            chat_id: chat_id.to_string(),
                            message_id,
                        }));
                }
            }
            MsgAction::Copy(text) => {
                ctx.copy_text(text);
                self.toast("Texto copiado");
            }
            MsgAction::React(message_id, emoji) => {
                // Atualização otimista; o update do servidor confirma.
                if let Some(msg) = self
                    .histories
                    .get_mut(chat_id)
                    .and_then(|h| h.iter_mut().find(|m| m.id == message_id))
                {
                    apply_reaction(msg, emoji.as_deref());
                }
                if !self.demo {
                    self.service.send(Command::React {
                        chat_id: chat_id.to_string(),
                        message_id,
                        emoji,
                    });
                }
            }
            MsgAction::OpenWebApp(button) => {
                if self.demo {
                    self.open_demo_miniapp();
                } else {
                    self.busy = true;
                    self.status = "abrindo mini app…".into();
                    self.service.send(Command::OpenWebAppButton {
                        chat_id: chat_id.to_string(),
                        url: button.url,
                        simple: button.simple,
                    });
                }
            }
            MsgAction::Select(message_id) => {
                if !self.selected_msgs.remove(&message_id) {
                    self.selected_msgs.insert(message_id);
                }
            }
            MsgAction::JumpTo(message_id) => self.jump_to_message(message_id),
            MsgAction::Callback(message_id, data) => {
                self.send_ext(ExtendedCommand::AnswerCallback {
                    chat_id: chat_id.to_string(),
                    message_id,
                    data,
                });
                if self.demo {
                    self.toast("Botão pressionado");
                }
            }
            MsgAction::OpenUrl(url) => {
                if url.starts_with("tg://") || url.contains("t.me/") {
                    self.send_ext(ExtendedCommand::ResolveDeepLink { link: url });
                } else {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            }
            MsgAction::OpenChat(id) => {
                if self.chats.iter().any(|c| c.id == id) {
                    self.open_chat(&id);
                } else if !self.demo {
                    self.service.send(Command::ResolveUsername { username: id });
                }
            }
            MsgAction::Report(message_id) => {
                self.open_report_message(chat_id, message_id);
            }
            MsgAction::ToggleChecklist(message_id, item_id) => {
                // Sem comando core de toggle ainda: otimista local.
                if let Some(item) = self
                    .histories
                    .get_mut(chat_id)
                    .and_then(|h| h.iter_mut().find(|m| m.id == message_id))
                    .and_then(|m| m.checklist.as_mut())
                    .and_then(|c| c.items.iter_mut().find(|i| i.id == item_id))
                {
                    item.completed = !item.completed;
                }
            }
            MsgAction::SendText(text) => {
                self.composer = text;
                self.send_composer();
            }
        }
    }

    /// Mini app de demonstração (fixture embutida, sem rede).
    fn open_demo_miniapp(&mut self) {
        let init = telegram_miniapp::WebAppInit {
            init_data: "query_id=demo&hash=demo".into(),
            init_data_unsafe: serde_json::json!({
                "user": {"id": 1, "first_name": "Rian"}
            }),
            platform: "tdesktop".into(),
            version: "7.10".into(),
            color_scheme: if self.settings.dark { "dark" } else { "light" }.into(),
            theme_params: Default::default(),
            viewport_height: 700.0,
            viewport_stable_height: 700.0,
            is_expanded: false,
        };
        let gl_host = self.webgl_sync_host();
        let options = telegram_miniapp::LoadOptions {
            webgl_sync_host: gl_host
                .clone()
                .map(|host| Box::new(host) as Box<dyn telegram_miniapp::webgl::SyncGlHost>),
            origin: Some("https://demo.telegram-rust.invalid".into()),
            audio_sample_rate: miniapp_ui::probe_audio_sample_rate(),
            ..Default::default()
        };
        match telegram_miniapp::MiniApp::load_with_options(
            include_str!("../../miniapp/assets/demo-miniapp.html"),
            &init,
            520.0,
            |_| None,
            options,
        ) {
            Ok(app) => {
                self.miniapp = Some(miniapp_ui::MiniAppWindow::new(
                    app,
                    "6".into(),
                    "Loja Demo Bot".into(),
                    gl_host,
                ));
            }
            Err(e) => self.error = Some(format!("Mini app: {e}")),
        }
    }

    /// Jar de cookies da origem da URL, criado na primeira abertura
    /// e mantido nas seguintes (teto de origens com despejo FIFO).
    /// URL inválida = `None` (o fetcher reporta o erro de verdade).
    fn miniapp_cookie_jar_for(
        &mut self,
        url: &str,
    ) -> Option<telegram_miniapp::fetch::SharedCookieJar> {
        const MAX_COOKIE_JARS: usize = 32;
        let parsed = telegram_miniapp::fetch::parse_https_url(url).ok()?;
        let origin = format!("https://{}", parsed.host);
        if let Some((_, jar)) = self
            .miniapp_cookie_jars
            .iter()
            .find(|(known, _)| *known == origin)
        {
            return Some(std::sync::Arc::clone(jar));
        }
        if self.miniapp_cookie_jars.len() >= MAX_COOKIE_JARS {
            self.miniapp_cookie_jars.remove(0);
        }
        let jar = telegram_miniapp::fetch::cookies::shared_cookie_jar();
        self.miniapp_cookie_jars
            .push((origin, std::sync::Arc::clone(&jar)));
        Some(jar)
    }

    /// Baixa a página do mini app em thread e abre no motor.
    /// A URL pode ter initData: nunca logada.
    fn load_miniapp_url(
        &mut self,
        chat_id: String,
        bot_name: String,
        url: String,
        _query_id: Option<i64>,
    ) {
        let dark = self.settings.dark;
        // Jar da origem mantido entre janelas (sessão sobrevive a
        // fechar/abrir o mesmo mini app nesta execução do app).
        let cookie_jar = self.miniapp_cookie_jar_for(&url);
        let (tx, rx) = std::sync::mpsc::channel();
        self.miniapp_rx = Some(rx);
        self.busy = true;
        self.status = "carregando mini app…".into();
        std::thread::spawn(move || {
            let result = (|| -> Result<LoadedMiniAppPage, String> {
                let init = webapp_init_from_url(&url, dark);
                let mut fetcher = match cookie_jar {
                    Some(jar) => {
                        telegram_miniapp::fetch::MiniAppFetcher::with_cookie_jar(&url, jar)
                    }
                    None => telegram_miniapp::fetch::MiniAppFetcher::new(&url),
                }
                .map_err(|e| e.to_string())?;
                let html = fetcher.fetch_page().map_err(|e| e.to_string())?;
                // Pré-baixa recursos referenciados (mesmo host).
                let doc = telegram_miniapp::dom::Document::parse(&html);
                let mut resources = std::collections::HashMap::new();
                for tag in ["link", "script", "img"] {
                    for node_id in doc.query_selector_all(tag) {
                        let href = doc.node(node_id).and_then(|n| n.element()).and_then(|el| {
                            el.attr("href")
                                .or_else(|| el.attr("src"))
                                .map(str::to_string)
                        });
                        if let Some(href) = href {
                            if let std::collections::hash_map::Entry::Vacant(slot) =
                                resources.entry(href.clone())
                            {
                                if let Some(bytes) = fetcher.fetch_resource(&href) {
                                    slot.insert(bytes);
                                }
                            }
                        }
                    }
                }
                Ok(LoadedMiniAppPage {
                    chat_id,
                    bot_name,
                    html,
                    init,
                    resources,
                    fetcher,
                })
            })();
            let _ = tx.send(result);
        });
    }

    /// Executa ações da ponte WebApp vindas do motor.
    /// Manda no core as operações CloudStorage/invoke ainda não
    /// enviadas da fila host do mini app aberto.
    fn flush_miniapp_cloud_queue(&mut self) {
        let Some(win) = &mut self.miniapp else { return };
        for pending in win.cloud.unsent() {
            let chat_id = pending.chat_id.clone();
            if let Some(op) = pending.op.clone() {
                self.service
                    .cloud_storage(chat_id, format!("cloud-{}", pending.req_id), op);
            } else if let Some(generic) = pending.generic.clone() {
                self.service.invoke_custom_method(
                    chat_id,
                    format!("invoke-{}", pending.req_id),
                    generic.method,
                    generic.params_json,
                );
            }
            win.cloud.mark_sent(pending.req_id);
        }
    }

    /// Comandos do motor p/ o host: responde pelos `deliver_*`
    /// com o resultado honesto deste cliente (sem hardware de
    /// biometria/sensores, sem comando de servidor no core ainda).
    fn handle_miniapp_host_commands(
        &mut self,
        ctx: &egui::Context,
        commands: Vec<telegram_miniapp::engine::MiniAppHostCommand>,
    ) {
        use telegram_miniapp::engine::MiniAppHostCommand as H;
        for command in commands {
            match command {
                H::InvokeCustomMethod {
                    method,
                    params,
                    callback_id,
                } => {
                    if let Some(win) = &mut self.miniapp {
                        let chat_id = win.chat_id.clone();
                        match win.cloud.enqueue_generic(
                            &chat_id,
                            &method,
                            &params.to_string(),
                            callback_id,
                        ) {
                            Ok(_) => {
                                self.status =
                                    "mini app: invokeCustomMethod enviado ao servidor".into();
                            }
                            Err(e) => {
                                let actions = win
                                    .app
                                    .deliver_custom_method_result(callback_id, Err(e.to_string()));
                                self.handle_miniapp_actions(ctx, actions);
                            }
                        }
                    }
                }
                H::BiometryRequestAccess { callback_id, .. } => {
                    if let Some(win) = &mut self.miniapp {
                        let info = telegram_miniapp::platform::BiometricInfo::default();
                        let actions = win.app.deliver_biometry_info(info, callback_id);
                        self.handle_miniapp_actions(ctx, actions);
                    }
                    self.status = "mini app: biometria indisponível neste cliente".into();
                }
                H::BiometryAuthenticate { callback_id, .. } => {
                    if let Some(win) = &mut self.miniapp {
                        let actions =
                            win.app
                                .deliver_biometry_auth_result(false, None, callback_id);
                        self.handle_miniapp_actions(ctx, actions);
                    }
                    self.status = "mini app: biometria indisponível neste cliente".into();
                }
                H::BiometryUpdateToken { callback_id, .. } => {
                    if let Some(win) = &mut self.miniapp {
                        let actions = win.app.deliver_biometry_token_result(
                            telegram_miniapp::platform::TokenUpdateStatus::Failed,
                            callback_id,
                        );
                        self.handle_miniapp_actions(ctx, actions);
                    }
                }
                H::BiometryOpenSettings => {
                    self.status = "mini app: sem configurações de biometria neste cliente".into();
                }
                H::SensorStart {
                    kind, callback_id, ..
                } => {
                    if let Some(win) = &mut self.miniapp {
                        let actions = win.app.deliver_sensor_started(kind, false, callback_id);
                        self.handle_miniapp_actions(ctx, actions);
                    }
                }
                H::SensorStop { .. } => {}
                H::SecureStorageRestore { key, callback_id } => {
                    if let Some(win) = &mut self.miniapp {
                        // Sem consentimento coletado nem valor
                        // recuperável neste host: recusa honesta.
                        let actions =
                            win.app
                                .deliver_secure_storage_restore(&key, callback_id, false, None);
                        self.handle_miniapp_actions(ctx, actions);
                    }
                }
            }
        }
    }

    fn handle_miniapp_actions(
        &mut self,
        ctx: &egui::Context,
        actions: Vec<telegram_miniapp::BridgeAction>,
    ) {
        use telegram_miniapp::BridgeAction as A;
        for action in actions {
            match action {
                A::SendData(data) => {
                    if let Some(win) = &self.miniapp {
                        let chat_id = win.chat_id.clone();
                        if self.demo {
                            self.status = format!("demo sendData: {data}");
                        } else {
                            self.service.send(Command::SendWebViewData {
                                chat_id,
                                button_text: "Mini App".into(),
                                data,
                            });
                        }
                    }
                    self.miniapp = None;
                }
                A::Close => self.miniapp = None,
                A::ShowAlert {
                    message,
                    callback_id,
                } => {
                    self.miniapp_popup = Some(MiniAppPopup::Alert {
                        message,
                        callback_id,
                    });
                }
                A::ShowConfirm {
                    message,
                    callback_id,
                } => {
                    self.miniapp_popup = Some(MiniAppPopup::Confirm {
                        message,
                        callback_id,
                    });
                }
                A::ShowPopup {
                    title,
                    message,
                    buttons,
                    callback_id,
                } => {
                    self.miniapp_popup = Some(MiniAppPopup::Popup {
                        title,
                        message,
                        buttons,
                        callback_id,
                    });
                }
                A::OpenLink { url, .. } | A::OpenTelegramLink { url } => {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
                A::SwitchInlineQuery { query, .. } => {
                    self.composer = query;
                    self.miniapp = None;
                    self.focus_composer = true;
                }
                A::HapticImpact(impact) => {
                    if let Some(win) = &mut self.miniapp {
                        // Sem vibrador neste host: false honesto.
                        let _ = win.platform.haptic_impact(impact);
                    }
                }
                A::HapticNotification(kind) => {
                    if let Some(win) = &mut self.miniapp {
                        let _ = win.platform.haptic_notification(kind);
                    }
                }
                A::HapticSelectionChanged => {
                    if let Some(win) = &mut self.miniapp {
                        let _ = win.platform.haptic_selection();
                    }
                }
                A::ReadTextFromClipboard { callback_id } => {
                    if let Some(win) = &mut self.miniapp {
                        win.request_clipboard_read(callback_id);
                        self.status =
                            "mini app pediu o clipboard: Ctrl+V na janela dele p/ colar".into();
                    }
                }
                A::Storage {
                    namespace,
                    operation,
                    callback_id,
                } => {
                    // Hoje o motor executa storage local sem
                    // externalizar; se externalizar Cloud, a fila
                    // host guarda p/ o comando do core (ainda sem
                    // Command::CloudStorage — cache local segue).
                    if let Some(win) = &mut self.miniapp {
                        let chat_id = win.chat_id.clone();
                        match win.cloud.enqueue_storage(
                            &chat_id,
                            namespace,
                            &operation,
                            callback_id,
                        ) {
                            Some(Ok(_)) => {
                                self.status = String::new();
                            }
                            Some(Err(e)) => {
                                self.status = format!("mini app: CloudStorage recusado ({e})");
                            }
                            None => {}
                        }
                    }
                }
                A::InvokeCustomMethod {
                    method,
                    params,
                    callback_id,
                } => {
                    if let Some(win) = &mut self.miniapp {
                        let chat_id = win.chat_id.clone();
                        match win.cloud.enqueue_generic(
                            &chat_id,
                            &method,
                            &params.to_string(),
                            callback_id,
                        ) {
                            Ok(_) => {
                                self.status = String::new();
                            }
                            Err(e) => {
                                self.status =
                                    format!("mini app: invokeCustomMethod recusado ({e})");
                            }
                        }
                    }
                }
                action @ (A::BiometryInit { .. }
                | A::BiometryRequestAccess { .. }
                | A::BiometryAuthenticate { .. }
                | A::BiometryUpdateToken { .. }
                | A::BiometryOpenSettings
                | A::SensorStart { .. }
                | A::SensorStop { .. }) => {
                    // Host honesto: evento oficial de
                    // indisponibilidade gerado e enfileirado p/ o
                    // dispatch do motor; nada de hardware fingido.
                    if let Some(win) = &mut self.miniapp {
                        let _ = win.platform.handle_action(&action);
                    }
                    self.status = "mini app: biometria/sensores indisponíveis neste cliente".into();
                }
                A::RequestWriteAccess { callback_id } => {
                    if let Some(win) = &mut self.miniapp {
                        let _ = win.app.resolve_popup(callback_id, Some("allowed"));
                    }
                }
                A::RequestContact { callback_id } => {
                    if let Some(win) = &mut self.miniapp {
                        let _ = win.app.resolve_popup(callback_id, Some("cancelled"));
                    }
                    self.status = "mini app pediu contato: recusado".into();
                }
                _other => {
                    // Sem Debug da ação: pode conter dados da página.
                    self.status = "mini app: ação não suportada neste cliente".into();
                }
            }
        }
    }

    /// Modal do mini app (alert/confirm/popup) sobre tudo.
    fn ui_miniapp_popup(&mut self, ctx: &egui::Context) {
        let Some(popup) = self.miniapp_popup.take() else {
            return;
        };
        let p = self.palette();
        let mut resolved: Option<Option<String>> = None;
        let mut confirm: Option<bool> = None;
        let mut alert_done = false;
        let title = match &popup {
            MiniAppPopup::Popup { title, .. } => title.clone().unwrap_or_else(|| "Mini App".into()),
            _ => "Mini App".into(),
        };
        widgets::show_modal(ctx, p, "miniapp-popup", false, |ui| {
            widgets::modal_header(ui, p, &title);
            widgets::modal_body(ui, |ui| match &popup {
                MiniAppPopup::Alert { message, .. } => {
                    ui.label(RichText::new(message).size(14.0).color(p.text));
                    ui.add_space(10.0);
                    widgets::modal_buttons(ui, |ui| {
                        if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "OK", true)
                            .clicked()
                        {
                            alert_done = true;
                        }
                    });
                }
                MiniAppPopup::Confirm { message, .. } => {
                    ui.label(RichText::new(message).size(14.0).color(p.text));
                    ui.add_space(10.0);
                    widgets::modal_buttons(ui, |ui| {
                        if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "OK", true)
                            .clicked()
                        {
                            confirm = Some(true);
                        }
                        ui.add_space(8.0);
                        if widgets::tg_button(
                            ui,
                            p,
                            widgets::ButtonKind::Secondary,
                            "Cancelar",
                            true,
                        )
                        .clicked()
                        {
                            confirm = Some(false);
                        }
                    });
                }
                MiniAppPopup::Popup {
                    message, buttons, ..
                } => {
                    ui.label(RichText::new(message).size(14.0).color(p.text));
                    ui.add_space(10.0);
                    widgets::modal_buttons(ui, |ui| {
                        for (i, button) in buttons.iter().enumerate() {
                            if i > 0 {
                                ui.add_space(8.0);
                            }
                            let label = button.text.clone().unwrap_or_else(|| button.kind.clone());
                            let danger = button.kind == "destructive";
                            if widgets::tg_button(
                                ui,
                                p,
                                if danger {
                                    widgets::ButtonKind::Danger
                                } else {
                                    widgets::ButtonKind::Secondary
                                },
                                &label,
                                true,
                            )
                            .clicked()
                            {
                                resolved = Some(Some(button.id.clone()));
                            }
                        }
                    });
                }
            });
            ui.add_space(14.0);
        });
        match popup {
            MiniAppPopup::Alert {
                message,
                callback_id,
            } => {
                if alert_done {
                    if let Some(win) = &mut self.miniapp {
                        win.app.resolve_popup(callback_id, None);
                    }
                } else {
                    self.miniapp_popup = Some(MiniAppPopup::Alert {
                        message,
                        callback_id,
                    });
                }
            }
            MiniAppPopup::Confirm {
                message,
                callback_id,
            } => {
                if let Some(ok) = confirm {
                    if let Some(win) = &mut self.miniapp {
                        win.app.resolve_confirm(callback_id, ok);
                    }
                } else {
                    self.miniapp_popup = Some(MiniAppPopup::Confirm {
                        message,
                        callback_id,
                    });
                }
            }
            MiniAppPopup::Popup {
                title,
                message,
                buttons,
                callback_id,
            } => {
                if let Some(button_id) = resolved {
                    if let Some(win) = &mut self.miniapp {
                        win.app.resolve_popup(callback_id, button_id.as_deref());
                    }
                } else {
                    self.miniapp_popup = Some(MiniAppPopup::Popup {
                        title,
                        message,
                        buttons,
                        callback_id,
                    });
                }
            }
        }
    }

    /// Pede o arquivo do sticker ao serviço (uma vez), p/ animar.
    fn ensure_sticker(&mut self, sticker_id: &str) {
        if self.demo {
            return;
        }
        if self.sticker_player.want(sticker_id) {
            self.service.send(Command::LoadSticker {
                sticker_id: sticker_id.to_string(),
            });
        }
    }

    fn send_sticker(&mut self, sticker: &StickerItem) {
        let Some(chat_id) = self.selected.clone() else {
            return;
        };
        if self.demo {
            let now = jiff::Timestamp::now().as_second();
            let next_id = self
                .histories
                .get(&chat_id)
                .and_then(|h| h.iter().map(|m| m.id).max())
                .unwrap_or(0)
                + 1;
            self.upsert_message(
                &chat_id,
                MessageItem {
                    id: next_id,
                    text: sticker.emoji.clone(),
                    outgoing: true,
                    date: now,
                    sender: None,
                    media_label: Some("sticker".into()),
                    reply_to: None,
                    edited: false,
                    reactions: Vec::new(),
                    views: None,
                    reply_preview: None,
                    pinned: false,
                    sticker: Some(StickerInfo {
                        id: sticker.id.clone(),
                        emoji: sticker.emoji.clone(),
                        kind: sticker.kind,
                    }),
                    web_app_buttons: Vec::new(),
                    poll: None,
                    ..Default::default()
                },
                false,
            );
        } else {
            self.busy = true;
            self.service.send(Command::SendSticker {
                chat_id,
                sticker_id: sticker.id.clone(),
            });
        }
    }

    /// Enter na busca: busca global de mensagens (demo: local).
    fn run_global_search(&mut self) {
        let query = self.search.trim().to_string();
        if query.is_empty() {
            self.search_results = None;
            return;
        }
        if self.demo {
            let needle = query.to_lowercase();
            let mut hits = Vec::new();
            for chat in &self.chats {
                if let Some(history) = self.histories.get(&chat.id) {
                    for msg in history {
                        if msg.text.to_lowercase().contains(&needle) {
                            hits.push(SearchHit {
                                chat_id: chat.id.clone(),
                                chat_name: chat.name.clone(),
                                message: msg.clone(),
                            });
                        }
                    }
                }
            }
            self.status = format!("{} resultado(s) na busca (demo)", hits.len());
            self.search_results = Some(hits);
        } else {
            self.busy = true;
            self.service.send(Command::SearchMessages { query });
        }
    }

    /// Carrega texturas de avatar dos chats com `photo_path` e pede
    /// `LoadAvatar` (uma vez por chat) dos que ainda não têm foto.
    fn ensure_avatars(&mut self, ctx: &egui::Context) {
        let mut to_load: Vec<(String, String)> = Vec::new();
        let mut to_request: Vec<String> = Vec::new();
        for chat in &self.chats {
            match &chat.photo_path {
                Some(path) => {
                    if !self.avatar_textures.contains_key(&chat.id)
                        && !self.avatar_failed.contains(&chat.id)
                    {
                        to_load.push((chat.id.clone(), path.clone()));
                    }
                }
                None => {
                    if !self.demo && !self.avatar_requested.contains(&chat.id) {
                        to_request.push(chat.id.clone());
                    }
                }
            }
        }
        for (chat_id, path) in to_load {
            match load_avatar_texture(ctx, &chat_id, &path) {
                Some(texture) => {
                    self.avatar_textures.insert(chat_id, texture);
                }
                None => {
                    self.avatar_failed.insert(chat_id);
                }
            }
        }
        // Limita o lote p/ não inundar o núcleo com 200 pedidos de uma vez.
        for chat_id in to_request.into_iter().take(40) {
            self.avatar_requested.insert(chat_id.clone());
            self.service.send(Command::LoadAvatar { chat_id });
        }
    }
}

/// Alterna a reação escolhida de uma mensagem (otimista/demo).
fn apply_reaction(msg: &mut MessageItem, emoji: Option<&str>) {
    for reaction in &mut msg.reactions {
        if reaction.chosen {
            reaction.chosen = false;
            reaction.count = (reaction.count - 1).max(0);
        }
    }
    msg.reactions.retain(|r| r.count > 0);
    if let Some(emoji) = emoji {
        if let Some(existing) = msg.reactions.iter_mut().find(|r| r.emoji == emoji) {
            existing.count += 1;
            existing.chosen = true;
        } else {
            msg.reactions.push(ReactionItem {
                emoji: emoji.to_string(),
                count: 1,
                chosen: true,
                ..Default::default()
            });
        }
    }
}

fn reply_preview_of(msg: &MessageItem) -> String {
    let who = if msg.outgoing {
        "Você".to_string()
    } else {
        msg.sender.clone().unwrap_or_default()
    };
    let body = if msg.text.is_empty() {
        msg.media_label
            .as_ref()
            .map(|m| format!("[{m}]"))
            .unwrap_or_default()
    } else {
        truncate(&msg.text.replace('\n', " "), 80)
    };
    if who.is_empty() {
        body
    } else {
        format!("{who}: {body}")
    }
}

/// Decodifica o arquivo do avatar (jpeg/png) numa textura egui.
fn load_avatar_texture(
    ctx: &egui::Context,
    chat_id: &str,
    path: &str,
) -> Option<egui::TextureHandle> {
    let img = image::ImageReader::open(path).ok()?.decode().ok()?;
    let thumb = img.thumbnail(128, 128).to_rgba8();
    let size = [thumb.width() as usize, thumb.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, thumb.as_raw());
    Some(ctx.load_texture(
        format!("avatar-{chat_id}"),
        color,
        egui::TextureOptions::LINEAR,
    ))
}

/// Thumb de GIF do cache local (jpeg/png/webp/gif) → textura.
fn load_gif_thumb_texture(
    ctx: &egui::Context,
    key: &str,
    path: &str,
) -> Option<egui::TextureHandle> {
    let img = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let thumb = img.thumbnail(320, 320).to_rgba8();
    let size = [thumb.width() as usize, thumb.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, thumb.as_raw());
    Some(ctx.load_texture(
        format!("gif-thumb-{key}"),
        color,
        egui::TextureOptions::LINEAR,
    ))
}

/// PNG de demonstração p/ provar o avatar real no `--demo`.
fn demo_avatar_path() -> Option<String> {
    let dir = telegram_core::config::data_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("demo-avatar.png");
    let mut img = image::RgbaImage::new(96, 96);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let t = (x + y) as f32 / 192.0;
        *pixel = image::Rgba([
            (0xee as f32 * (1.0 - t) + 0x2a as f32 * t) as u8,
            (0x7a as f32 * (1.0 - t) + 0xab as f32 * t) as u8,
            (0xae as f32 * (1.0 - t) + 0xee as f32 * t) as u8,
            255,
        ]);
    }
    img.save(&path).ok()?;
    Some(path.to_string_lossy().into_owned())
}

impl App {
    fn update(&mut self, ctx: &egui::Context) {
        let frame_started = Instant::now();
        // TG_PERF_MODE=type|scroll (demo): força repaint contínuo e
        // simula digitação/scroll p/ medir CPU de frame.
        if self.perf.enabled && self.demo {
            ctx.request_repaint();
            match std::env::var("TG_PERF_MODE").as_deref() {
                Ok("type") => {
                    if self.composer.len() > 400 {
                        self.composer.clear();
                    }
                    self.composer.push('x');
                }
                Ok("scroll") => {
                    self.page_scroll = Some(if self.conv_offset_y > 4000.0 {
                        -4000.0
                    } else {
                        240.0
                    });
                }
                _ => {}
            }
        }
        theme::set_animations_enabled(ctx, self.settings.animations);
        self.ensure_desktop(ctx);
        self.poll_desktop(ctx);
        // Fechar para a tray: cancela o fechamento e só oculta.
        if ctx.input(|i| i.viewport().close_requested())
            && self.settings.close_to_tray
            && !self.quitting
            && self.tray_active()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.set_window_visible(ctx, false);
        }
        if self.theme_dirty {
            self.theme_dirty = false;
            theme::apply(ctx, self.settings.dark, self.settings.font_scale);
        }
        self.poll_events(ctx);
        self.maybe_screenshot(ctx);
        match self.screen {
            Screen::Main => {
                if self.locked {
                    self.ui_lock_screen(ctx);
                    return;
                }
                self.handle_shortcuts(ctx);
                self.ensure_avatars(ctx);
                self.ui_main(ctx);
                self.ui_modals(ctx);
                self.ui_drawer(ctx);
                self.ui_settings_panel(ctx);
                self.ui_contacts_panel(ctx);
                self.ui_calls_panel(ctx);
                self.ui_shortcuts_help(ctx);
                // Viewer de mídia em tela cheia (wave 2B) por frame.
                let palette = self.palette();
                let viewer_event = media_ui::viewer_overlay(ctx, &mut self.media_state, palette);
                if viewer_event != media_ui::MediaEvent::None {
                    let chat_id = self.selected.clone().unwrap_or_default();
                    self.handle_media_event(ctx, &chat_id, viewer_event);
                }
                if let Some((text, at)) = self.toast.clone() {
                    let age = at.elapsed().as_secs_f32();
                    if age > 3.5 {
                        self.toast = None;
                    } else {
                        widgets::show_toast(ctx, self.palette(), &text, age);
                        ctx.request_repaint_after(Duration::from_millis(100));
                    }
                }
                self.ui_demo_menu(ctx);
                self.ui_miniapp_popup(ctx);
                self.ui_call(ctx);
            }
            _ => self.ui_login(ctx),
        }
        if let Some((old_panel, at)) = self.theme_fade {
            let t = at.elapsed().as_secs_f32() / interaction::dur::THEME;
            if t >= 1.0 {
                self.theme_fade = None;
            } else {
                let alpha = (110.0 * (1.0 - interaction::ease_out_cubic(t))) as u8;
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::new("theme-fade"),
                ));
                painter.rect_filled(
                    ctx.content_rect(),
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(
                        old_panel.r(),
                        old_panel.g(),
                        old_panel.b(),
                        alpha,
                    ),
                );
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
        let history_msgs = self
            .selected
            .as_ref()
            .and_then(|id| self.histories.get(id))
            .map_or(0, Vec::len);
        self.perf
            .frame(frame_started.elapsed(), self.chats.len(), history_msgs);
    }
}

impl App {
    /// `--screenshot`: espera a animação rodar, captura e fecha.
    fn maybe_screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, started)) = self.screenshot.clone() else {
            return;
        };
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = shot {
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
            if let Some(img) =
                image::RgbaImage::from_raw(image.width() as u32, image.height() as u32, rgba)
            {
                let _ = img.save(&path);
            }
            self.screenshot = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if started.elapsed() >= Duration::from_millis(1600) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    /// Ctrl+K busca · Ctrl+1..9 pastas · Esc volta/fecha.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Coleta teclas uma vez (modifiers.command = Ctrl/⌘).
        let keys = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            let alt = i.modifiers.alt;
            let num = [
                egui::Key::Num0,
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::Num5,
                egui::Key::Num6,
                egui::Key::Num7,
                egui::Key::Num8,
                egui::Key::Num9,
            ]
            .iter()
            .position(|k| cmd && !shift && i.key_pressed(*k));
            ShortcutKeys {
                num,
                esc: i.key_pressed(egui::Key::Escape),
                ctrl_f: cmd && i.key_pressed(egui::Key::F),
                ctrl_k: cmd && i.key_pressed(egui::Key::K),
                ctrl_o: cmd && i.key_pressed(egui::Key::O),
                ctrl_w: cmd && i.key_pressed(egui::Key::W),
                ctrl_q: cmd && i.key_pressed(egui::Key::Q),
                ctrl_m: cmd && !shift && i.key_pressed(egui::Key::M),
                ctrl_shift_m: cmd && shift && i.key_pressed(egui::Key::M),
                ctrl_j: cmd && i.key_pressed(egui::Key::J),
                ctrl_r: cmd && i.key_pressed(egui::Key::R),
                ctrl_tab: cmd && i.key_pressed(egui::Key::Tab),
                shift,
                page_down: cmd && i.key_pressed(egui::Key::PageDown),
                page_up: cmd && i.key_pressed(egui::Key::PageUp),
                alt_down: alt && i.key_pressed(egui::Key::ArrowDown),
                alt_up: alt && i.key_pressed(egui::Key::ArrowUp),
                ctrl_down: cmd && !shift && i.key_pressed(egui::Key::ArrowDown),
                ctrl_up: cmd && !shift && i.key_pressed(egui::Key::ArrowUp),
                ctrl_shift_down: cmd && shift && i.key_pressed(egui::Key::ArrowDown),
                ctrl_shift_up: cmd && shift && i.key_pressed(egui::Key::ArrowUp),
                fmt_bold: cmd && i.key_pressed(egui::Key::B),
                fmt_italic: cmd && i.key_pressed(egui::Key::I),
                fmt_underline: cmd && i.key_pressed(egui::Key::U),
                fmt_spoiler: cmd && shift && i.key_pressed(egui::Key::P),
                fmt_strike: cmd && shift && i.key_pressed(egui::Key::X),
                fmt_mono: cmd && shift && i.key_pressed(egui::Key::M),
                fmt_quote: cmd && shift && i.key_pressed(egui::Key::Period),
                fmt_clear: cmd && shift && i.key_pressed(egui::Key::N),
                ctrl_alt_home: cmd && alt && i.key_pressed(egui::Key::Home),
                ctrl_alt_end: cmd && alt && i.key_pressed(egui::Key::End),
                alt_enter: alt && i.key_pressed(egui::Key::Enter),
                ctrl_s: cmd && !shift && i.key_pressed(egui::Key::S),
                ctrl_shift_v: cmd && shift && i.key_pressed(egui::Key::V),
                ctrl_backslash: cmd && i.key_pressed(egui::Key::Backslash),
                delete: i.key_pressed(egui::Key::Delete),
                ctrl_l: cmd && i.key_pressed(egui::Key::L),
                ctrl_shift_n: cmd && shift && i.key_pressed(egui::Key::N),
                f11: i.key_pressed(egui::Key::F11),
                help: shift && i.key_pressed(egui::Key::Questionmark),
                plain_f: !cmd && !alt && i.key_pressed(egui::Key::F),
                plain_k: !cmd && !alt && i.key_pressed(egui::Key::K),
                plain_o: !cmd && !alt && i.key_pressed(egui::Key::O),
                plain_w: !cmd && !alt && i.key_pressed(egui::Key::W),
                plain_q: !cmd && !alt && i.key_pressed(egui::Key::Q),
                plain_m: !cmd && !alt && !shift && i.key_pressed(egui::Key::M),
                shift_m: !cmd && shift && i.key_pressed(egui::Key::M),
                page_plain_down: !cmd && i.key_pressed(egui::Key::PageDown),
                page_plain_up: !cmd && i.key_pressed(egui::Key::PageUp),
                arrow_up: !cmd && !alt && i.key_pressed(egui::Key::ArrowUp),
                arrow_down: !cmd && !alt && i.key_pressed(egui::Key::ArrowDown),
                typing: false,
            }
        });

        let mut keys = keys;
        keys.typing = self.composer_focused || ctx.memory(|m| m.focused().is_some());
        if keys.ctrl_q {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if keys.f11 {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        }
        if keys.ctrl_l {
            if self.settings.passcode && !self.settings.passcode_hash.is_empty() {
                self.locked = true;
                self.passcode_input.clear();
            } else {
                self.show_settings = true;
                self.settings_section = 8;
                self.settings_page = Some(8);
                self.settings_slide_at = Some(Instant::now());
                self.toast("Defina um código de bloqueio em Segurança");
            }
        }
        if keys.ctrl_shift_n && !self.composer_focused {
            self.surface.open = true;
            self.surface.tab = 5;
            self.toast("Novo grupo/canal em Criar/Admin");
        }
        if keys.help && !keys.typing {
            self.show_shortcuts_help = !self.show_shortcuts_help;
        }
        // Letras de contexto (fora de campos de texto), estilo oficial.
        if !keys.typing {
            if keys.plain_f && self.selected.is_some() {
                self.in_search = Some(InChatSearch::default());
            }
            if keys.plain_k {
                self.focus_search = true;
            }
            if keys.plain_o {
                if let Some(id) = self.selected.clone() {
                    self.handle_chat_action(ChatAction::OpenInfo(id));
                }
            }
            if keys.plain_w && self.selected.is_some() {
                self.stash_draft();
                self.selected = None;
            }
            if keys.plain_q {
                if self.show_drawer || self.show_info || self.show_contacts || self.show_calls {
                    self.show_drawer = false;
                    self.show_info = false;
                    self.show_contacts = false;
                    self.show_calls = false;
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            }
            if keys.plain_m || keys.shift_m {
                if let Some(id) = self.selected.clone() {
                    let muted = self
                        .chats
                        .iter()
                        .find(|c| c.id == id)
                        .is_some_and(|c| c.muted);
                    self.handle_chat_action(ChatAction::Mute(
                        id,
                        if muted { None } else { Some(i64::MAX / 2) },
                    ));
                }
            }
            if keys.page_plain_down {
                self.page_scroll = Some(520.0);
            }
            if keys.page_plain_up {
                self.page_scroll = Some(-520.0);
            }
            // ↑/↓ fora do composer: responder anterior/seguinte.
            if (keys.arrow_up || keys.arrow_down) && self.selected.is_some() {
                self.reply_step(keys.arrow_up);
            }
        }
        if keys.ctrl_m {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if keys.ctrl_w {
            if self.settings.close_to_tray && self.tray_active() {
                // Com tray: Ctrl+W oculta p/ a bandeja (oficial).
                self.set_window_visible(ctx, false);
            } else if self.selected.is_some() || self.selected_secret.is_some() {
                self.stash_draft();
                self.selected = None;
                self.selected_secret = None;
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        if let Some(num) = keys.num {
            if num == 0 {
                // Ctrl+0: Mensagens salvas.
                if let Some(saved) = self.chats.iter().find(|c| c.is_self).map(|c| c.id.clone()) {
                    self.show_archived = false;
                    self.open_chat(&saved);
                }
            } else if self.folders.is_empty() && (1..=8).contains(&num) {
                // Sem pastas, Ctrl+1..8 oficial abre o chat fixado N.
                let mut pinned: Vec<&ChatSummary> = self
                    .chats
                    .iter()
                    .filter(|c| c.pinned && !c.archived)
                    .collect();
                pinned.sort_by_key(|c| c.pinned_order);
                if let Some(chat) = pinned.get(num - 1) {
                    let id = chat.id.clone();
                    self.open_chat(&id);
                }
            } else {
                match folder_shortcut(num, self.folders.len()) {
                    FolderShortcut::All => {
                        self.active_folder = None;
                        self.show_archived = false;
                    }
                    FolderShortcut::Folder(idx) => {
                        self.active_folder = self.folders.get(idx).map(|f| f.id);
                        self.show_archived = false;
                    }
                    FolderShortcut::Archived => self.show_archived = true,
                    FolderShortcut::None => {}
                }
            }
        }
        if keys.ctrl_f && self.selected.is_some() && self.in_search.is_none() {
            self.in_search = Some(InChatSearch::default());
        }
        if keys.ctrl_k {
            if self.composer_focused {
                // No composer, Ctrl+K oficial = criar link sobre a seleção.
                self.show_link_bar = true;
            } else {
                self.focus_search = true;
                if ctx.content_rect().width() < 712.0 {
                    self.stash_draft();
                    self.selected = None;
                }
            }
        }
        if keys.ctrl_o {
            self.show_attach = true;
            self.attach_as_file = false;
        }
        if keys.ctrl_j {
            self.show_contacts = true;
            if self.contacts.is_empty() {
                self.send_ext(ExtendedCommand::LoadContacts);
            }
        }
        if keys.ctrl_shift_m && !self.composer_focused {
            if let Some(id) = self.selected.clone() {
                let muted = self
                    .chats
                    .iter()
                    .find(|c| c.id == id)
                    .is_some_and(|c| c.muted);
                self.handle_chat_action(ChatAction::Mute(
                    id,
                    if muted { None } else { Some(i64::MAX / 2) },
                ));
            }
        }
        if keys.ctrl_r {
            if let Some(id) = self.selected.clone() {
                self.handle_chat_action(ChatAction::MarkRead(id));
            }
        }
        // Navegação entre chats: Ctrl+Tab/Shift+Tab (recentes),
        // Ctrl+PageUp/Down e Alt+↑/↓ (lista visível).
        let cycle = if keys.ctrl_tab {
            Some(if keys.shift { -1 } else { 1 })
        } else if keys.page_down || keys.alt_down {
            Some(1)
        } else if keys.page_up || keys.alt_up {
            Some(-1)
        } else {
            None
        };
        if let Some(dir) = cycle {
            let list: Vec<String> = if keys.ctrl_tab && self.recent_chats.len() > 1 {
                self.recent_chats.clone()
            } else {
                self.visible_chat_ids()
            };
            if !list.is_empty() {
                let cur = self
                    .selected
                    .as_ref()
                    .and_then(|id| list.iter().position(|c| c == id))
                    .unwrap_or(0);
                let next = (cur as i32 + dir).rem_euclid(list.len() as i32) as usize;
                let id = list[next].clone();
                self.open_chat(&id);
            }
        }
        if keys.ctrl_shift_down || keys.ctrl_shift_up {
            // Pasta seguinte/anterior.
            let mut order: Vec<Option<i32>> = vec![None];
            order.extend(self.folders.iter().map(|f| Some(f.id)));
            let cur = order
                .iter()
                .position(|f| *f == self.active_folder)
                .unwrap_or(0);
            let dir = if keys.ctrl_shift_down { 1 } else { -1 };
            let next = (cur as i32 + dir).rem_euclid(order.len() as i32) as usize;
            self.active_folder = order[next];
            self.show_archived = false;
        }
        // Ctrl+↑/↓: responder à mensagem anterior/seguinte.
        if (keys.ctrl_up || keys.ctrl_down) && self.composer_focused {
            if let Some(chat_id) = self.selected.clone() {
                let ids: Vec<i32> = self
                    .histories
                    .get(&chat_id)
                    .map(|h| {
                        h.iter()
                            .filter(|m| m.service.is_none())
                            .map(|m| m.id)
                            .collect()
                    })
                    .unwrap_or_default();
                if !ids.is_empty() {
                    let cur = self
                        .reply_cursor
                        .and_then(|id| ids.iter().position(|m| *m == id));
                    let next = match (cur, keys.ctrl_up) {
                        (None, true) => Some(ids.len() - 1),
                        (None, false) => None,
                        (Some(0), true) => Some(0),
                        (Some(i), true) => Some(i - 1),
                        (Some(i), false) if i + 1 < ids.len() => Some(i + 1),
                        (Some(_), false) => None,
                    };
                    match next {
                        Some(i) => {
                            let id = ids[i];
                            self.reply_cursor = Some(id);
                            if let Some(msg) = self
                                .histories
                                .get(&chat_id)
                                .and_then(|h| h.iter().find(|m| m.id == id).cloned())
                            {
                                self.reply_to = Some((id, reply_preview_of(&msg)));
                                self.jump_to_message(id);
                            }
                        }
                        None => {
                            self.reply_cursor = None;
                            self.reply_to = None;
                        }
                    }
                }
            }
        }
        // Formatação sobre a seleção do composer.
        if self.composer_focused {
            let kind = if keys.fmt_bold {
                Some(EntityKind::Bold)
            } else if keys.fmt_italic {
                Some(EntityKind::Italic)
            } else if keys.fmt_underline {
                Some(EntityKind::Underline)
            } else if keys.fmt_spoiler {
                Some(EntityKind::Spoiler)
            } else if keys.fmt_strike {
                Some(EntityKind::Strike)
            } else if keys.fmt_mono {
                Some(EntityKind::Code)
            } else if keys.fmt_quote {
                Some(EntityKind::Blockquote)
            } else {
                None
            };
            if let Some(kind) = kind {
                self.apply_formatting(kind, None);
            }
            if keys.fmt_clear {
                // Ctrl+Shift+N oficial: remove a formatação da seleção
                // (sem seleção, limpa todas as entidades do rascunho).
                match self.composer_sel {
                    Some((a, b)) if a != b => {
                        let (lo, hi) = (a.min(b), a.max(b));
                        let chars: Vec<char> = self.composer.chars().collect();
                        let start =
                            utf16_len(&chars[..lo.min(chars.len())].iter().collect::<String>());
                        let end =
                            utf16_len(&chars[..hi.min(chars.len())].iter().collect::<String>());
                        self.composer_entities
                            .retain(|e| e.offset + e.length <= start || e.offset >= end);
                    }
                    _ => self.composer_entities.clear(),
                }
            }
        }
        // Ctrl+Alt+Home/End: primeiro/último chat da lista visível.
        if keys.ctrl_alt_home || keys.ctrl_alt_end {
            let list = self.visible_chat_ids();
            let target = if keys.ctrl_alt_home {
                list.first()
            } else {
                list.last()
            };
            if let Some(id) = target.cloned() {
                self.open_chat(&id);
            }
        }
        // Alt+Enter oficial: fim da conversa (ou topo da lista).
        if keys.alt_enter {
            if self.selected.is_some() {
                self.scroll_to_bottom_animated();
            } else {
                self.list_scroll_top_next = true;
            }
        }
        // Ctrl+S oficial: guarda/restaura o texto sendo digitado.
        if keys.ctrl_s && self.media_state.viewer.is_none() && self.selected.is_some() {
            match self.composer_stash.take() {
                Some((text, entities)) => {
                    self.composer = text;
                    self.composer_entities = entities;
                    self.focus_composer = true;
                }
                None => {
                    if !self.composer.is_empty() {
                        self.composer_stash = Some((
                            std::mem::take(&mut self.composer),
                            std::mem::take(&mut self.composer_entities),
                        ));
                        self.toast("Rascunho guardado (Ctrl+S restaura)");
                    }
                }
            }
        }
        if keys.ctrl_shift_v {
            self.plain_paste_next = true;
        }
        // Ctrl+\ oficial: menu do chat aberto (info/ações).
        if keys.ctrl_backslash {
            if let Some(id) = self.selected.clone() {
                self.handle_chat_action(ChatAction::OpenInfo(id));
            }
        }
        if keys.delete && !self.selected_msgs.is_empty() {
            if let Some(chat_id) = self.selected.clone() {
                let ids: Vec<i32> = self.selected_msgs.iter().copied().collect();
                self.confirm_delete = Some((chat_id, ids));
            }
        }
        if keys.esc {
            if self.show_shortcuts_help {
                self.show_shortcuts_help = false;
            } else if self.show_calls {
                self.show_calls = false;
            } else if self.show_drawer {
                self.show_drawer = false;
            } else if self.in_search.is_some() {
                self.in_search = None;
            } else if !self.selected_msgs.is_empty() {
                self.selected_msgs.clear();
            } else if self.show_info {
                self.show_info = false;
            } else if self.show_contacts {
                self.show_contacts = false;
            } else if self.folder_edit.is_some() {
                self.folder_edit = None;
            } else if self.confirm_chat.is_some() {
                self.confirm_chat = None;
            } else if self.show_link_bar {
                self.show_link_bar = false;
            } else if self.pending_secret.is_some() {
                self.pending_secret = None;
            } else if self.show_fingerprint.is_some() {
                self.show_fingerprint = None;
            } else if self.confirm_discard_secret.is_some() {
                self.confirm_discard_secret = None;
            } else if self.confirm_delete.is_some() {
                self.confirm_delete = None;
            } else if self.forward_from.is_some() {
                self.forward_from = None;
            } else if self.show_settings && self.settings_page.is_some() {
                self.settings_page = None;
                self.settings_slide_at = Some(Instant::now());
            } else if self.show_settings {
                self.show_settings = false;
            } else if self.surface.open {
                self.surface.open = false;
            } else if self.show_stickers {
                self.show_stickers = false;
            } else if self.editing.is_some() {
                self.editing = None;
                self.composer = self
                    .selected
                    .as_ref()
                    .and_then(|id| self.drafts.get(id).cloned())
                    .unwrap_or_default();
            } else if self.reply_to.is_some() {
                self.reply_to = None;
                self.reply_cursor = None;
            } else if self.search_results.is_some() {
                self.search_results = None;
            } else if self.show_archived {
                self.show_archived = false;
            } else if self.selected_secret.is_some() {
                self.selected_secret = None;
                self.composer.clear();
            } else if self.selected.is_some() {
                self.stash_draft();
                self.selected = None;
            }
        }
    }

    fn visible_chat_ids(&self) -> Vec<String> {
        let folder_ids: Option<Vec<String>> = self.active_folder.and_then(|fid| {
            self.folders
                .iter()
                .find(|f| f.id == fid)
                .map(|f| f.chat_ids.clone())
        });
        let mut chats: Vec<&ChatSummary> = self
            .chats
            .iter()
            .filter(|c| c.archived == self.show_archived)
            .filter(|c| folder_ids.as_ref().is_none_or(|ids| ids.contains(&c.id)))
            .collect();
        chats.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.last_date.cmp(&a.last_date)));
        chats.iter().map(|c| c.id.clone()).collect()
    }

    fn apply_formatting(&mut self, kind: EntityKind, url: Option<String>) {
        let Some(sel) = self.composer_sel else {
            self.toast("Selecione um trecho para formatar");
            return;
        };
        match formatting_entity(&self.composer, sel, kind, url) {
            Some(entity) => {
                // Toggle: mesma faixa+tipo remove.
                if let Some(pos) = self.composer_entities.iter().position(|e| {
                    e.kind == entity.kind && e.offset == entity.offset && e.length == entity.length
                }) {
                    self.composer_entities.remove(pos);
                } else {
                    self.composer_entities.push(entity);
                }
            }
            None => self.toast("Selecione um trecho para formatar"),
        }
    }

    /// Intro oficial: coluna de 300 centrada (`introStepWidth`
    /// 380 / campos 300), título 17 semibold, descrição 13,
    /// campos h61 fonte 16, botão 300×42 raio 6. Sem logo
    /// gigante/wordmark nas etapas (isso é só a capa).
    fn ui_login(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.panel))
            .show(ctx, |ui| {
                let qr_screen = self.screen == Screen::Phone && self.login_qr_tab;
                let total = if qr_screen {
                    470.0
                } else {
                    match self.screen {
                        Screen::Phone | Screen::Setup => 430.0,
                        _ => 360.0,
                    }
                };
                let spacer = ((ui.available_height() - total) / 2.0).clamp(20.0, 140.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(spacer);
                    let width = 300.0_f32.min(ui.available_width() - 32.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| match self.screen {
                            Screen::Setup => self.ui_setup(ui),
                            Screen::Phone => self.ui_phone(ui),
                            Screen::Code => self.ui_code(ui),
                            Screen::Password => self.ui_password(ui),
                            Screen::Main => {}
                        },
                    );
                    if let Some(error) = &self.error.clone() {
                        ui.add_space(14.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(width, 0.0),
                            Layout::top_down(Align::Center),
                            |ui| {
                                ui.label(
                                    RichText::new(error)
                                        .color(p.box_error)
                                        .size(13.0)
                                        .line_height(Some(18.0)),
                                );
                            },
                        );
                    }
                    if !self.status.is_empty() {
                        ui.add_space(8.0);
                        ui.label(RichText::new(&self.status).color(p.muted).size(12.0));
                    }
                    if self.busy {
                        ui.add_space(12.0);
                        widgets::radial_loader(ui, p, 24.0);
                    }
                });
            });
    }

    /// `introNextButton`: 300×42, raio 6, 14 semibold,
    /// `activeButtonBg` (+Over), desabilitado esmaecido.
    fn login_primary(&mut self, ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
        let p = self.palette();
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 42.0),
            if enabled {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            },
        );
        let fill = if !enabled {
            widgets::mix(p.button_bg, p.panel, 0.5)
        } else if resp.hovered() {
            p.button_hover
        } else {
            p.button_bg
        };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            theme::semibold(14.0),
            if enabled {
                Color32::WHITE
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 170)
            },
        );
        if enabled && resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        enabled && resp.clicked()
    }

    fn login_title_desc(&self, ui: &mut egui::Ui, title: &str, desc: &str) {
        let p = self.palette();
        ui.vertical_centered(|ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(title)
                        .font(theme::semibold(17.0))
                        .color(p.text),
                )
                .wrap_mode(egui::TextWrapMode::Extend),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(desc)
                    .color(p.muted)
                    .size(13.0)
                    .line_height(Some(20.0)),
            );
        });
    }

    fn login_link(&mut self, ui: &mut egui::Ui, label: &str) -> bool {
        let p = self.palette();
        let mut clicked = false;
        ui.vertical_centered(|ui| {
            let resp = ui.add(
                egui::Label::new(
                    RichText::new(label)
                        .font(theme::semibold(13.0))
                        .color(p.accent_text),
                )
                .sense(egui::Sense::click()),
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            clicked = resp.clicked();
        });
        clicked
    }

    fn ui_setup(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        self.login_title_desc(
            ui,
            "API do Telegram",
            "Informe o api_id e o api_hash do seu app em my.telegram.org (API development tools).",
        );
        ui.add_space(28.0);
        widgets::text_field_boxed(ui, p, &mut self.api_id_text, "api_id", false, false);
        ui.add_space(12.0);
        widgets::text_field_boxed(ui, p, &mut self.api_hash_text, "api_hash", false, true);
        ui.add_space(24.0);
        if self.login_primary(ui, "Avançar", true) {
            self.connect();
        }
    }

    fn ui_phone(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        if self.login_qr_tab {
            self.ui_login_qr(ui);
            return;
        }
        self.login_title_desc(
            ui,
            "Seu número de telefone",
            "Confirme o país e digite o número. O código chega no seu Telegram.",
        );
        ui.add_space(28.0);
        const COUNTRIES: [(&str, &str); 8] = [
            ("+55", "Brasil"),
            ("+351", "Portugal"),
            ("+1", "Estados Unidos"),
            ("+34", "Espanha"),
            ("+54", "Argentina"),
            ("+52", "México"),
            ("+44", "Reino Unido"),
            ("+49", "Alemanha"),
        ];
        let country_name = COUNTRIES
            .iter()
            .find(|(code, _)| *code == self.phone_country)
            .map(|(_, name)| *name)
            .unwrap_or("Brasil");
        // País: caixa h61, label pequena no topo, nome 16 embaixo.
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 61.0), egui::Sense::click());
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            egui::Stroke::new(1.0_f32, p.input_border),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            egui::pos2(rect.left() + 14.0, rect.top() + 16.0),
            egui::Align2::LEFT_CENTER,
            "País",
            egui::FontId::proportional(13.0),
            p.muted,
        );
        ui.painter().text(
            egui::pos2(rect.left() + 14.0, rect.top() + 42.0),
            egui::Align2::LEFT_CENTER,
            country_name,
            egui::FontId::proportional(16.0),
            p.text,
        );
        Icon::ChevronDown.draw(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(rect.right() - 22.0, rect.center().y),
                Vec2::splat(18.0),
            ),
            p.icon_fg,
        );
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let mut chosen: Option<&str> = None;
        egui::Popup::menu(&resp)
            .align(egui::RectAlign::BOTTOM_START)
            .frame(theme::menu_frame(p))
            .width(rect.width())
            .show(|ui| {
                ui.set_width(rect.width());
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for (code, name) in COUNTRIES {
                    let label = format!("{name} ({code})");
                    if theme::menu_item_checked(
                        ui,
                        p,
                        Icon::Globe,
                        &label,
                        false,
                        self.phone_country == code,
                    )
                    .clicked()
                    {
                        chosen = Some(code);
                        ui.close();
                    }
                }
            });
        if let Some(code) = chosen {
            let rest = self
                .phone
                .trim()
                .strip_prefix(&self.phone_country)
                .unwrap_or("")
                .trim()
                .to_string();
            self.phone_country = code.to_string();
            self.phone = if rest.is_empty() {
                format!("{code} ")
            } else {
                format!("{code} {rest}")
            };
        }
        ui.add_space(6.0);
        if self.phone.trim().is_empty() {
            self.phone = format!("{} ", self.phone_country);
        }
        // Código do país 64 + número 225 (`introCountryCode`/
        // `introPhone`), respiro 11.
        let mut national = self
            .phone
            .trim()
            .strip_prefix(&self.phone_country)
            .unwrap_or("")
            .trim()
            .to_string();
        let mut phone_resp = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (code_rect, _) =
                ui.allocate_exact_size(Vec2::new(64.0, 61.0), egui::Sense::hover());
            ui.painter().rect_stroke(
                code_rect,
                CornerRadius::same(6),
                egui::Stroke::new(1.0_f32, p.input_border),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                egui::pos2(code_rect.left() + 12.0, code_rect.center().y),
                egui::Align2::LEFT_CENTER,
                &self.phone_country,
                egui::FontId::proportional(16.0),
                p.text,
            );
            ui.add_space(11.0);
            ui.allocate_ui_with_layout(
                Vec2::new(225.0, 61.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    phone_resp = Some(widgets::text_field_boxed(
                        ui,
                        p,
                        &mut national,
                        "Telefone",
                        self.error.is_some(),
                        false,
                    ));
                },
            );
        });
        let resp = phone_resp.expect("campo de telefone desenhado");
        if resp.changed() {
            self.phone = if national.trim().is_empty() {
                format!("{} ", self.phone_country)
            } else {
                format!("{} {}", self.phone_country, national.trim())
            };
        }
        ui.add_space(24.0);
        let ready = national.chars().filter(|c| c.is_ascii_digit()).count() >= 8;
        if (self.login_primary(ui, "Avançar", ready)
            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))))
            && ready
            && !self.demo
        {
            self.busy = true;
            self.error = None;
            self.service.send(Command::RequestCode {
                phone: self.phone.clone(),
            });
        }
        ui.add_space(24.0);
        if self.login_link(ui, "Entrar escaneando o código QR") {
            self.login_qr_tab = true;
            self.start_qr_login();
        }
    }

    /// QR oficial: matriz máx. 180 em cartão branco (skip 12),
    /// logo ⌀44 no centro, título 17, passos numerados em
    /// coluna de 292 e link p/ telefone. Sem contagem regressiva
    /// (o oficial renova em silêncio).
    fn ui_login_qr(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        if !self.demo && self.qr_matrix.is_none() && self.qr_error.is_none() {
            self.start_qr_login();
        }
        ui.vertical_centered(|ui| {
            let (card, _) = ui.allocate_exact_size(Vec2::splat(204.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(card, CornerRadius::same(8), Color32::WHITE);
            match &self.qr_matrix {
                Some(matrix) => {
                    let qr = card.shrink(12.0);
                    let total = (matrix.size + 8) as f32;
                    let cell = qr.width() / total;
                    for y in 0..matrix.size {
                        for x in 0..matrix.size {
                            if matrix.is_dark(x, y) {
                                let r = egui::Rect::from_min_size(
                                    qr.min
                                        + Vec2::new((x + 4) as f32 * cell, (y + 4) as f32 * cell),
                                    Vec2::splat(cell + 0.5),
                                );
                                ui.painter()
                                    .rect_filled(r, CornerRadius::ZERO, Color32::BLACK);
                            }
                        }
                    }
                    // Logo no centro (`introQrCenterSize` 44).
                    ui.painter()
                        .circle_filled(card.center(), 26.0, Color32::WHITE);
                    ui.painter().circle_filled(
                        card.center(),
                        22.0,
                        Color32::from_rgb(0x40, 0xa7, 0xe3),
                    );
                    Icon::Send.draw(
                        ui.painter(),
                        egui::Rect::from_center_size(card.center(), Vec2::splat(24.0)),
                        Color32::WHITE,
                    );
                }
                None => {
                    if self.qr_error.is_none() {
                        let time = ui.input(|i| i.time);
                        widgets::paint_radial_loader(
                            ui.painter(),
                            card.center() + Vec2::new(0.0, -14.0),
                            16.0,
                            time,
                            p.accent_text,
                        );
                        ui.painter().text(
                            card.center() + Vec2::new(0.0, 24.0),
                            egui::Align2::CENTER_CENTER,
                            "gerando código…",
                            egui::FontId::proportional(13.0),
                            Color32::from_gray(120),
                        );
                        ui.ctx().request_repaint_after(Duration::from_millis(33));
                    } else {
                        let icon_rect =
                            egui::Rect::from_center_size(card.center(), Vec2::splat(56.0));
                        Icon::QrCode.draw(ui.painter(), icon_rect, Color32::from_gray(170));
                    }
                }
            }
            ui.add_space(24.0);
            ui.label(
                RichText::new("Entrar escaneando o código QR")
                    .font(theme::semibold(17.0))
                    .color(p.text),
            );
            ui.add_space(16.0);
            ui.allocate_ui_with_layout(
                Vec2::new(292.0, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    for (n, step) in [
                        "Abra o Telegram no seu telefone",
                        "Vá em Configurações > Dispositivos > Conectar dispositivo",
                        "Aponte a câmera para esta tela",
                    ]
                    .iter()
                    .enumerate()
                    {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let (badge, _) =
                                ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                            ui.painter().circle_filled(badge.center(), 10.0, p.accent);
                            ui.painter().text(
                                badge.center(),
                                egui::Align2::CENTER_CENTER,
                                (n + 1).to_string(),
                                theme::semibold(11.0),
                                Color32::WHITE,
                            );
                            ui.add_space(12.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(260.0, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.label(
                                        RichText::new(*step)
                                            .color(p.text)
                                            .size(13.0)
                                            .line_height(Some(18.0)),
                                    );
                                },
                            );
                        });
                        ui.add_space(10.0);
                    }
                },
            );
            if let Some(error) = self.qr_error.clone() {
                ui.add_space(6.0);
                ui.label(RichText::new(error).color(p.box_error).size(13.0));
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(300.0, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        if self.login_primary(ui, "Tentar de novo", !self.demo) {
                            self.qr_error = None;
                            self.start_qr_login();
                        }
                    },
                );
            }
            ui.add_space(18.0);
            if self.login_link(ui, "Entrar com número de telefone") {
                self.stop_qr_login();
                self.login_qr_tab = false;
            }
        });
    }

    /// Código segmentado (`introCodeDigit*`): 5 caixas 50×50,
    /// respiro 10, dígito 20; completa → envia sozinho.
    fn ui_code(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        self.login_title_desc(
            ui,
            &format!("Código enviado para {}", self.phone.trim()),
            "Digite o código que o Telegram te enviou. Nunca compartilhe esse código com ninguém.",
        );
        ui.add_space(32.0);
        self.code.retain(|c| c.is_ascii_digit());
        self.code.truncate(5);
        let total_w = 5.0 * 50.0 + 4.0 * 10.0;
        let mut resp = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(((ui.available_width() - total_w) / 2.0).max(0.0));
            let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 50.0), egui::Sense::hover());
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            let edit = child.add_sized(
                rect.size(),
                egui::TextEdit::singleline(&mut self.code)
                    .frame(false)
                    .font(egui::FontId::proportional(20.0))
                    .text_color(Color32::TRANSPARENT),
            );
            let focused = edit.has_focus();
            let active = self.code.len().min(4);
            for i in 0..5 {
                let box_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + i as f32 * 60.0, rect.top()),
                    Vec2::splat(50.0),
                );
                let (border, w): (_, f32) = if self.error.is_some() {
                    (p.active_line_error, 2.0)
                } else if focused && i == active {
                    (p.active_line, 2.0)
                } else {
                    (p.input_border, 1.0)
                };
                ui.painter().rect_stroke(
                    box_rect,
                    CornerRadius::same(6),
                    egui::Stroke::new(w, border),
                    egui::StrokeKind::Inside,
                );
                if let Some(digit) = self.code.chars().nth(i) {
                    ui.painter().text(
                        box_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        digit.to_string(),
                        egui::FontId::proportional(20.0),
                        p.text,
                    );
                }
            }
            resp = Some(edit);
        });
        let resp = resp.expect("campo de código desenhado");
        ui.add_space(28.0);
        let ready = self.code.len() >= 5;
        let clicked = self.login_primary(ui, "Avançar", ready);
        let submit = ready
            && (resp.changed()
                || clicked
                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))));
        if submit && !self.demo && !self.busy {
            self.busy = true;
            self.error = None;
            self.service.send(Command::SignIn {
                code: self.code.clone(),
            });
            self.code.clear();
        }
        ui.add_space(24.0);
        if self.login_link(ui, "Voltar") {
            self.screen = Screen::Phone;
            self.error = None;
        }
    }

    fn ui_password(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        self.login_title_desc(
            ui,
            "Senha em duas etapas",
            "Sua conta tem verificação em duas etapas. Digite a senha adicional.",
        );
        if let Some(hint) = &self.password_hint.clone() {
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(format!("Dica: {hint}"))
                        .color(p.muted)
                        .size(13.0),
                );
            });
        }
        ui.add_space(28.0);
        let resp = widgets::text_field_boxed(
            ui,
            p,
            &mut self.password,
            "Senha",
            self.error.is_some(),
            true,
        );
        ui.add_space(24.0);
        let ready = !self.password.is_empty();
        if (self.login_primary(ui, "Avançar", ready)
            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))))
            && ready
            && !self.demo
        {
            self.busy = true;
            self.error = None;
            self.service.send(Command::CheckPassword {
                password: self.password.clone(),
            });
            self.password.clear();
        }
    }

    fn ui_main(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        // 1 coluna abaixo da soma dos mínimos oficiais:
        // trilho 72 + lista 260 + conversa 380 = 712 (640 sem trilho).
        let narrow =
            ctx.content_rect().width() < interaction::narrow_breakpoint(!self.folders.is_empty());
        // Slide de troca de pasta (200ms): detecta a troca aqui e
        // desloca o conteúdo da lista na direção da pasta.
        let folder_key = (self.active_folder, self.show_archived);
        if let Some(prev) = self.last_folder_key {
            if prev != folder_key && self.settings.animations {
                let order = |key: (Option<i32>, bool)| -> i32 {
                    if key.1 {
                        return 10_000;
                    }
                    match key.0 {
                        None => -1,
                        Some(id) => self
                            .folders
                            .iter()
                            .position(|f| f.id == id)
                            .map_or(0, |i| i as i32),
                    }
                };
                let dir = (order(folder_key) - order(prev)).signum();
                if dir != 0 {
                    self.folder_slide = Some((dir, Instant::now()));
                }
            }
        }
        self.last_folder_key = Some(folder_key);
        let folder_offset = match self.folder_slide {
            Some((dir, at)) => {
                let t = at.elapsed().as_secs_f32() / interaction::dur::FOLDER_SLIDE;
                if t >= 1.0 {
                    self.folder_slide = None;
                    0.0
                } else {
                    ctx.request_repaint_after(Duration::from_millis(16));
                    dir as f32 * 28.0 * (1.0 - interaction::ease_out_circ(t))
                }
            }
            None => 0.0,
        };
        let show_list = !narrow || (self.selected.is_none() && self.selected_secret.is_none());
        let show_chat = !narrow || self.selected.is_some() || self.selected_secret.is_some();

        if show_list && !narrow && !self.folders.is_empty() {
            egui::SidePanel::left("folder-rail")
                .resizable(false)
                .exact_width(theme::metrics::FOLDER_RAIL)
                .frame(egui::Frame::new().fill(p.sidebar_bg))
                .show(ctx, |ui| self.ui_folder_rail(ui));
        }
        // 3ª coluna de informações (292–392) quando há largura;
        // no estreito vira overlay (ui_info_overlay via modals).
        // 3ª coluna desliza em 200ms (prepareThirdSectionAnimation);
        // largura lembrada nos limites oficiais 292–392.
        let info_t = ctx.animate_bool_with_time(
            egui::Id::new("chat-info-slide"),
            self.show_info,
            if self.settings.animations {
                theme::anim::FADE
            } else {
                0.0
            },
        );
        if info_t > 0.0 && ctx.content_rect().width() >= 980.0 {
            let target_w = interaction::clamp_info_width(self.settings.info_width);
            let panel = egui::SidePanel::right("chat-info").frame(egui::Frame::new().fill(p.panel));
            let panel = if info_t < 1.0 {
                panel
                    .resizable(false)
                    .exact_width((target_w * interaction::ease_out_circ(info_t)).max(1.0))
            } else {
                panel
                    .resizable(true)
                    .width_range(292.0..=392.0)
                    .default_width(target_w)
            };
            let shown = panel.show(ctx, |ui| self.ui_info_panel(ui));
            if info_t >= 1.0 {
                self.remember_panel_widths(ctx, None, Some(shown.response.rect.width()));
            }
        }
        if show_list {
            let shown = egui::SidePanel::left("chats")
                .resizable(!narrow)
                .width_range(if narrow {
                    200.0..=2000.0
                } else {
                    theme::metrics::LIST_MIN..=theme::metrics::LIST_MAX
                })
                .default_width(if narrow {
                    ctx.content_rect().width()
                } else {
                    // Proporção sobre a área útil: desconta o trilho
                    // de pastas (72) antes de aplicar 5/14.
                    let rail = if self.folders.is_empty() {
                        0.0
                    } else {
                        theme::metrics::FOLDER_RAIL
                    };
                    interaction::list_default_width(
                        ctx.content_rect().width(),
                        rail,
                        (self.settings.list_width > 0.0).then_some(self.settings.list_width),
                    )
                })
                .frame(egui::Frame::new().fill(p.panel).inner_margin(egui::Margin {
                    left: folder_offset.max(0.0) as i8,
                    right: (-folder_offset).max(0.0) as i8,
                    top: 0,
                    bottom: 0,
                }))
                .show(ctx, |ui| self.ui_chat_list(ui));
            if !narrow {
                self.remember_panel_widths(ctx, Some(shown.response.rect.width()), None);
            }
        }
        if self.miniapp.is_some() {
            // Mini app ocupa a área da conversa (lista segue à esquerda).
            if let Some(mut win) = self.miniapp.take() {
                let outcome = miniapp_ui::show(ctx, &mut win, p, self.call.in_call());
                self.miniapp = Some(win);
                if outcome.close {
                    self.miniapp = None;
                }
                if let Some((_callback_id, text)) = outcome.clipboard_text {
                    // O motor ainda não tem dispatch p/
                    // clipboardTextReceived: avisa com verdade, sem
                    // mostrar o conteúdo colado.
                    self.status = if text.is_some() {
                        "Texto colado recebido".into()
                    } else {
                        "mini app: leitura de clipboard recusada/expirada".into()
                    };
                }
                self.handle_miniapp_actions(ctx, outcome.actions);
                self.handle_miniapp_host_commands(ctx, outcome.host_commands);
                self.flush_miniapp_cloud_queue();
            }
        } else if show_chat {
            // Slide 1-coluna 240ms/100px easeOutCirc ao abrir chat.
            let slide = if narrow {
                match self.narrow_slide_from {
                    Some(at) => {
                        let t = (at.elapsed().as_secs_f32() / 0.240).clamp(0.0, 1.0);
                        if t < 1.0 {
                            ctx.request_repaint_after(Duration::from_millis(16));
                        }
                        100.0 * (1.0 - ease_out_circ(t))
                    }
                    None => 0.0,
                }
            } else {
                0.0
            };
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin {
                    left: slide as i8,
                    right: 0,
                    top: 0,
                    bottom: 0,
                }))
                .show(ctx, |ui| {
                    // Wallpaper procedural atrás da conversa (o
                    // cabeçalho/composer opacos cobrem as bordas).
                    theme::paint_wallpaper(
                        ui.painter(),
                        ui.max_rect(),
                        p,
                        self.settings.wallpaper_idx,
                    );
                    self.ui_conversation(ui, narrow);
                });
        }
    }

    /// Trilho de pastas (72px) igual ao Desktop: menu principal no
    /// topo, "Todas" com ícone de balão, pasta com ícone do tipo,
    /// rótulo 11 semibold, badge h17 fonte 12 semibold com stroke
    /// de 2px da cor do trilho (cinza se só há silenciados).
    /// Pitch exato de 62 por botão (sem item_spacing vazando).
    fn ui_folder_rail(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        // Menu principal no topo do trilho (`windowFiltersMainMenu`
        // minHeight 54, ícone centrado).
        let (menu_rect, menu_resp) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), egui::Sense::click());
        if menu_resp.hovered() {
            ui.painter()
                .circle_filled(menu_rect.center(), 20.0, p.sidebar_active);
        }
        theme::paint_ripple_round(ui, &menu_resp, menu_rect.center(), 20.0, p.sidebar_ripple);
        Icon::Menu.draw(
            ui.painter(),
            egui::Rect::from_center_size(menu_rect.center(), Vec2::splat(24.0)),
            if menu_resp.hovered() {
                p.sidebar_icon_active
            } else {
                p.sidebar_icon
            },
        );
        if menu_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if menu_resp.on_hover_text("Menu principal").clicked() {
            self.show_drawer = true;
            self.drawer_opened_at = Some(Instant::now());
            if self.own_profile.is_none() {
                self.send_ext(ExtendedCommand::LoadOwnProfile);
            }
        }

        // (id, título, ícone, emoji da pasta, não-lidas, só silenciadas)
        type FolderItem = (Option<i32>, String, Icon, Option<String>, i32, bool);
        let mut items: Vec<FolderItem> = Vec::new();
        let (all_unread, all_muted) = self.folder_unread(None);
        items.push((
            None,
            "Todas".into(),
            Icon::Comment,
            None,
            all_unread,
            all_muted,
        ));
        for folder in self.folders.clone() {
            let (unread, muted_only) = self.folder_unread(Some(&folder));
            items.push((
                Some(folder.id),
                folder.title.clone(),
                folder_icon(&folder),
                folder.emoticon.clone().filter(|e| !e.trim().is_empty()),
                unread,
                muted_only,
            ));
        }
        // Trilho rola quando há pastas demais (scrollbar overlay).
        let rail_output = egui::ScrollArea::vertical()
            .id_salt("folder-rail-scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for (id, title, icon, emoticon, unread, muted_only) in items {
                    let active = self.active_folder == id && !self.show_archived;
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), theme::metrics::FOLDER_BUTTON),
                        egui::Sense::click(),
                    );
                    if active {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::ZERO, p.sidebar_active);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::ZERO,
                            p.sidebar_active.gamma_multiply(0.55),
                        );
                    }
                    theme::paint_ripple(ui, &resp, rect, p.sidebar_ripple);
                    // Ícone e texto têm tokens próprios (sideBarIcon/TextFg).
                    let icon_color = if active {
                        p.sidebar_icon_active
                    } else {
                        p.sidebar_icon
                    };
                    let text_color = if active {
                        p.sidebar_text_active
                    } else {
                        p.sidebar_text
                    };
                    let icon_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.center().x - 12.0, rect.top() + 6.0),
                        Vec2::splat(24.0),
                    );
                    if let Some(emoji) = &emoticon {
                        ui.painter().text(
                            icon_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            emoji,
                            egui::FontId::proportional(20.0),
                            icon_color,
                        );
                    } else {
                        icon.draw(ui.painter(), icon_rect, icon_color);
                    }
                    let label = widgets::elide_text(
                        ui.painter(),
                        &title,
                        theme::semibold(11.0),
                        rect.width() - 8.0,
                    );
                    ui.painter().text(
                        egui::pos2(rect.center().x, rect.top() + 40.0),
                        egui::Align2::CENTER_TOP,
                        label,
                        theme::semibold(11.0),
                        text_color,
                    );
                    if unread > 0 {
                        let label = if unread > 99 {
                            "99+".into()
                        } else {
                            unread.to_string()
                        };
                        let text_w =
                            widgets::measure_text(ui.painter(), &label, theme::semibold(12.0));
                        let badge_w = (text_w + 8.0).max(17.0);
                        let badge = egui::Rect::from_min_size(
                            egui::pos2(rect.right() - 4.0 - badge_w, rect.top() + 5.0),
                            Vec2::new(badge_w, 17.0),
                        );
                        // Stroke de 2px da cor do trilho ao redor do badge.
                        ui.painter().rect_filled(
                            badge.expand(2.0),
                            CornerRadius::same(11),
                            p.sidebar_bg,
                        );
                        ui.painter().rect_filled(
                            badge,
                            CornerRadius::same(9),
                            if muted_only {
                                p.sidebar_badge_muted
                            } else {
                                p.sidebar_badge
                            },
                        );
                        ui.painter().text(
                            badge.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            theme::semibold(12.0),
                            Color32::WHITE,
                        );
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.active_folder = id;
                        self.show_archived = false;
                    }
                }
            });
        widgets::paint_scrollbar_for(ui, &rail_output, p, false);
    }

    /// Não-lidas de uma pasta (`None` = todas) e se são só de chats
    /// silenciados (badge cinza). Arquivados ficam de fora.
    fn folder_unread(&self, folder: Option<&FolderItem>) -> (i32, bool) {
        let mut total = 0;
        let mut muted_total = 0;
        for chat in &self.chats {
            if chat.archived {
                continue;
            }
            if let Some(folder) = folder {
                if !folder.chat_ids.contains(&chat.id) {
                    continue;
                }
            }
            total += chat.unread;
            if chat.muted {
                muted_total += chat.unread;
            }
        }
        (total, total > 0 && muted_total == total)
    }

    fn ui_chat_list(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        // Pitch da lista é exato (62/linha): o item_spacing global
        // (8,6) não pode vazar p/ cá nem p/ o trilho de pastas.
        ui.spacing_mut().item_spacing.y = 0.0;
        // Cabeçalho só com a busca (o hambúrguer mora no topo do
        // trilho); sem trilho (sem pastas/estreito) ele volta aqui.
        let show_menu = self.folders.is_empty()
            || ui.ctx().content_rect().width()
                < interaction::narrow_breakpoint(!self.folders.is_empty());
        let (header_rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 49.0), egui::Sense::hover());
        let mut header = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header_rect.shrink2(Vec2::new(10.0, 4.5)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        header.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
        if show_menu
            && icons::icon_button(&mut header, Icon::Menu, 40.0, p.icon_fg, p.menu_hover)
                .on_hover_text("Menu principal")
                .clicked()
        {
            self.show_drawer = true;
            self.drawer_opened_at = Some(Instant::now());
            if self.own_profile.is_none() {
                self.send_ext(ExtendedCommand::LoadOwnProfile);
            }
        }
        // Pílula oficial (h35/raio 18, lupa + X de limpar).
        let pill = header.allocate_ui_with_layout(
            Vec2::new(header.available_width(), 35.0),
            Layout::left_to_right(Align::Center),
            |ui| widgets::search_pill(ui, p, &mut self.search, "Buscar"),
        );
        let resp = pill.inner.response;
        if pill.inner.cleared {
            self.search_results = None;
        }
        if self.focus_search {
            self.focus_search = false;
            resp.request_focus();
        }
        if resp.lost_focus() && header.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.run_global_search();
        }
        if resp.changed() && self.search.is_empty() {
            self.search_results = None;
        }

        // Abas de pastas só no estreito; no desktop é o trilho de 72px.
        // Aba oficial: semibold 13, ativa em acento com sublinhado de
        // 2px, badge de não-lidas ao lado (cinza se só silenciados).
        if !self.folders.is_empty()
            && ui.ctx().content_rect().width() < interaction::narrow_breakpoint(true)
        {
            let mut tabs: Vec<(Option<i32>, String, i32, bool)> = Vec::new();
            let (all_unread, all_muted) = self.folder_unread(None);
            tabs.push((None, "Todas".into(), all_unread, all_muted));
            for folder in self.folders.clone() {
                let (unread, muted_only) = self.folder_unread(Some(&folder));
                tabs.push((Some(folder.id), folder.title.clone(), unread, muted_only));
            }
            egui::ScrollArea::horizontal()
                .id_salt("folders")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        for (id, title, unread, muted_only) in &tabs {
                            let active = self.active_folder == *id && !self.show_archived;
                            let font = theme::semibold(13.0);
                            let title_w = widgets::measure_text(ui.painter(), title, font.clone());
                            let badge_label = (*unread > 0).then(|| {
                                if *unread > 99 {
                                    "99+".to_string()
                                } else {
                                    unread.to_string()
                                }
                            });
                            let badge_w = badge_label
                                .as_ref()
                                .map(|l| widgets::badge_width(ui.painter(), l) + 5.0)
                                .unwrap_or(0.0);
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(title_w + badge_w + 20.0, 40.0),
                                egui::Sense::click(),
                            );
                            if resp.hovered() && !active {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, p.panel_hover);
                            }
                            theme::paint_ripple(ui, &resp, rect, p.ripple);
                            let color = if active { p.accent_text } else { p.muted };
                            widgets::paint_elided(
                                ui,
                                egui::pos2(rect.left() + 10.0, rect.center().y - 8.0),
                                title,
                                font,
                                color,
                                title_w,
                            );
                            if let Some(label) = &badge_label {
                                let w = widgets::badge_width(ui.painter(), label);
                                widgets::paint_badge_colors(
                                    ui.painter(),
                                    egui::pos2(
                                        rect.left() + 15.0 + title_w + w / 2.0,
                                        rect.center().y,
                                    ),
                                    label,
                                    if *muted_only { p.badge_muted } else { p.badge },
                                    Color32::WHITE,
                                );
                            }
                            if active {
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_size(
                                        egui::pos2(rect.left() + 8.0, rect.bottom() - 2.0),
                                        Vec2::new(rect.width() - 16.0, 2.0),
                                    ),
                                    CornerRadius::same(1),
                                    p.accent_text,
                                );
                            }
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                self.active_folder = *id;
                                self.show_archived = false;
                            }
                        }
                    });
                });
        }

        if let Some(error) = &self.error.clone() {
            // Barra "importante" oficial (h37) em vez de label stock.
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 37.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, p.panel_hover);
            widgets::paint_elided(
                ui,
                egui::pos2(rect.left() + 10.0, rect.center().y - 8.0),
                error,
                egui::FontId::proportional(13.0),
                p.danger,
                rect.width() - 20.0,
            );
        }

        // Resultados da busca global substituem a lista: faixa
        // `searchedBar` + linhas de 62 com avatar/nome/data/prévia,
        // como a lista (sem card stock). Limpar é o X da pílula/Esc.
        if let Some(hits) = self.search_results.clone() {
            let (bar, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(bar, CornerRadius::ZERO, p.panel_hover);
            ui.painter().text(
                egui::pos2(bar.left() + 10.0, bar.center().y),
                egui::Align2::LEFT_CENTER,
                format!("Mensagens ({})", hits.len()),
                theme::semibold(13.0),
                p.muted,
            );
            let mut open: Option<(String, i32)> = None;
            let output = egui::ScrollArea::vertical()
                .id_salt("search-results")
                .auto_shrink([false, false])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for hit in &hits {
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), theme::metrics::ROW_HEIGHT),
                            egui::Sense::click(),
                        );
                        let hovered = resp.hovered();
                        if hovered {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::ZERO, p.panel_hover);
                        }
                        theme::paint_ripple(ui, &resp, rect, p.ripple);
                        let avatar_rect = egui::Rect::from_min_size(
                            rect.min + Vec2::new(10.0, 8.0),
                            Vec2::splat(theme::metrics::ROW_AVATAR),
                        );
                        if let Some(tex) = self.avatar_textures.get(&hit.chat_id) {
                            paint_avatar_photo(ui, avatar_rect, tex);
                        } else {
                            widgets::paint_avatar(
                                ui.painter(),
                                avatar_rect,
                                p,
                                &hit.chat_name,
                                theme::peer_color_index_for(&hit.chat_id, &hit.chat_name),
                                false,
                                false,
                                if hovered { p.panel_hover } else { p.panel },
                            );
                        }
                        let text_x = rect.left() + 68.0;
                        let right = rect.right() - 10.0;
                        let date_label = list_date_label(
                            hit.message.date,
                            jiff::Timestamp::now().as_second(),
                            self.offset_secs,
                        );
                        let date_w = widgets::measure_text(
                            ui.painter(),
                            &date_label,
                            egui::FontId::proportional(13.0),
                        );
                        ui.painter().text(
                            egui::pos2(right - date_w, rect.top() + 10.0),
                            egui::Align2::LEFT_TOP,
                            &date_label,
                            egui::FontId::proportional(13.0),
                            if hovered { p.date_over } else { p.date_fg },
                        );
                        widgets::paint_elided(
                            ui,
                            egui::pos2(text_x, rect.top() + 10.0),
                            &hit.chat_name,
                            theme::semibold(13.0),
                            if hovered { p.name_over } else { p.name_fg },
                            (right - date_w - 8.0 - text_x).max(0.0),
                        );
                        // Prévia com o termo buscado em acento
                        // (highlight oficial), elidida em conjunto.
                        {
                            let preview = hit.message.text.replace('\n', " ");
                            let query = self.search.trim().to_lowercase();
                            let found = (!query.is_empty())
                                .then(|| preview.to_lowercase().find(&query))
                                .flatten()
                                .filter(|i| {
                                    preview.is_char_boundary(*i)
                                        && preview.is_char_boundary(i + query.len())
                                });
                            let base = if hovered { p.text_over } else { p.muted };
                            let font = egui::FontId::proportional(13.0);
                            let max_w = (right - text_x).max(0.0);
                            match found {
                                Some(i) => {
                                    let mut cx = text_x;
                                    for (seg, color) in [
                                        (&preview[..i], base),
                                        (&preview[i..i + query.len()], p.accent_text),
                                        (&preview[i + query.len()..], base),
                                    ] {
                                        let remaining = max_w - (cx - text_x);
                                        if remaining <= 0.0 {
                                            break;
                                        }
                                        let (w, truncated) = color_emoji::paint_line(
                                            ui,
                                            egui::pos2(cx, rect.top() + 34.0),
                                            egui::Align2::LEFT_TOP,
                                            seg,
                                            font.clone(),
                                            color,
                                            Some(remaining),
                                        );
                                        cx += w;
                                        if truncated {
                                            break;
                                        }
                                    }
                                }
                                None => {
                                    widgets::paint_elided(
                                        ui,
                                        egui::pos2(text_x, rect.top() + 34.0),
                                        &preview,
                                        font,
                                        base,
                                        max_w,
                                    );
                                }
                            }
                        }
                        if hovered {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            open = Some((hit.chat_id.clone(), hit.message.id));
                        }
                    }
                    if hits.is_empty() {
                        ui.add_space(28.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("Nada encontrado")
                                    .font(theme::semibold(13.0))
                                    .color(p.muted),
                            );
                            ui.add_space(4.0);
                            ui.label(RichText::new("Tente outra busca").size(13.0).color(p.muted));
                        });
                    }
                });
            widgets::paint_scrollbar_for(ui, &output, p, false);
            if let Some((chat_id, message_id)) = open {
                self.highlight_msg = Some(message_id);
                self.open_chat(&chat_id);
                self.jump_to_message(message_id);
            }
            return;
        }

        let query = self.search.to_lowercase();
        // Stories row: avatares com anel dos chats com história ativa.
        let story_chats: Vec<ChatSummary> = self
            .chats
            .iter()
            .filter(|c| c.has_story && !c.archived)
            .cloned()
            .collect();
        let mut open: Option<String> = None;
        if self.settings.show_stories
            && !story_chats.is_empty()
            && query.is_empty()
            && !self.show_archived
        {
            // Stories full oficial (`dialogsStoriesFull`): h77, item
            // 62 (photoLeft 10 + foto 42 + 10), foto em (10,9), anel
            // de 2px (lineTwice 4), nome 11 em topo 56. Primeiro item
            // é o próprio ("Meu story", + no canto do avatar).
            let own_name = self
                .own_profile
                .as_ref()
                .map(|pr| pr.first_name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Você".into());
            egui::ScrollArea::horizontal()
                .id_salt("stories-row")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        {
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(62.0, 77.0), egui::Sense::click());
                            let avatar_rect = egui::Rect::from_min_size(
                                egui::pos2(rect.left() + 10.0, rect.top() + 9.0),
                                Vec2::splat(42.0),
                            );
                            widgets::paint_avatar(
                                ui.painter(),
                                avatar_rect,
                                p,
                                &own_name,
                                theme::peer_color_index_for("self", &own_name),
                                false,
                                false,
                                p.panel,
                            );
                            // Botão + (acento, anel da cor do fundo).
                            let plus = avatar_rect.right_bottom() - Vec2::splat(7.0);
                            ui.painter().circle_filled(plus, 10.0, p.panel);
                            ui.painter().circle_filled(plus, 8.0, p.accent);
                            let s = egui::Stroke::new(2.0_f32, Color32::WHITE);
                            ui.painter().line_segment(
                                [plus - Vec2::new(4.0, 0.0), plus + Vec2::new(4.0, 0.0)],
                                s,
                            );
                            ui.painter().line_segment(
                                [plus - Vec2::new(0.0, 4.0), plus + Vec2::new(0.0, 4.0)],
                                s,
                            );
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 56.0),
                                egui::Align2::CENTER_TOP,
                                "Meu story",
                                egui::FontId::proportional(11.0),
                                p.muted,
                            );
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                self.toast("Stories: publicar ainda sem core");
                            }
                        }
                        for chat in &story_chats {
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(62.0, 77.0), egui::Sense::click());
                            let avatar_rect = egui::Rect::from_min_size(
                                egui::pos2(rect.left() + 10.0, rect.top() + 9.0),
                                Vec2::splat(42.0),
                            );
                            widgets::paint_story_ring(ui.painter(), avatar_rect.center(), 24.5, p);
                            if let Some(tex) = self.avatar_textures.get(&chat.id) {
                                paint_avatar_photo(ui, avatar_rect, tex);
                            } else {
                                widgets::paint_avatar(
                                    ui.painter(),
                                    avatar_rect,
                                    p,
                                    &chat.name,
                                    theme::peer_color_index_for(&chat.id, &chat.name),
                                    false,
                                    false,
                                    p.panel,
                                );
                            }
                            // Oficial: usuário mostra o primeiro nome;
                            // grupo/canal, o título elidido.
                            let story_label = if chat.kind == ChatKind::User {
                                chat.name.split_whitespace().next().unwrap_or(&chat.name)
                            } else {
                                &chat.name
                            };
                            let name = widgets::elide_text(
                                ui.painter(),
                                story_label,
                                egui::FontId::proportional(11.0),
                                56.0,
                            );
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 56.0),
                                egui::Align2::CENTER_TOP,
                                name,
                                egui::FontId::proportional(11.0),
                                p.text,
                            );
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                open = Some(chat.id.clone());
                            }
                        }
                    });
                });
        }

        // Cabeçalho dos arquivados / entrada de arquivados no topo.
        let archived: Vec<ChatSummary> =
            self.chats.iter().filter(|c| c.archived).cloned().collect();
        if self.show_archived {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), egui::Sense::hover());
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            child.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
            child.add_space(6.0);
            if icons::icon_button(&mut child, Icon::ChevronLeft, 40.0, p.icon_fg, p.menu_hover)
                .on_hover_text("Voltar")
                .clicked()
            {
                self.show_archived = false;
            }
            child.label(
                RichText::new("Arquivados")
                    .font(theme::semibold(13.0))
                    .color(p.name_fg),
            );
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0_f32, p.separator),
            );
        } else if !archived.is_empty() && query.is_empty() && self.active_folder.is_none() {
            let unread: i32 = archived.iter().map(|c| c.unread).sum();
            let unread_unmuted: i32 = archived.iter().filter(|c| !c.muted).map(|c| c.unread).sum();
            // Prévia = nomes dos arquivados, 1 linha elidida por pixel.
            let mut names: Vec<&ChatSummary> = archived.iter().collect();
            names.sort_by_key(|c| std::cmp::Reverse(c.last_date));
            let preview = names
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let (rect, resp) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), theme::metrics::ROW_HEIGHT),
                egui::Sense::click(),
            );
            let hovered = resp.hovered();
            if hovered {
                ui.painter()
                    .rect_filled(rect, CornerRadius::ZERO, p.panel_hover);
            }
            theme::paint_ripple(ui, &resp, rect, p.ripple);
            let avatar_rect = egui::Rect::from_min_size(
                rect.min + Vec2::new(10.0, 8.0),
                Vec2::splat(theme::metrics::ROW_AVATAR),
            );
            ui.painter().circle_filled(
                avatar_rect.center(),
                theme::metrics::ROW_AVATAR / 2.0,
                p.badge_muted,
            );
            Icon::Archive.draw(ui.painter(), avatar_rect.shrink(11.0), Color32::WHITE);
            let text_x = rect.left() + 68.0;
            let badge_label = if unread > 99 {
                "99+".to_string()
            } else {
                unread.to_string()
            };
            let badge_w = if unread > 0 {
                widgets::badge_width(ui.painter(), &badge_label) + 8.0
            } else {
                0.0
            };
            ui.painter().text(
                egui::pos2(text_x, rect.top() + 10.0),
                egui::Align2::LEFT_TOP,
                "Arquivados",
                theme::semibold(13.0),
                if hovered { p.name_over } else { p.archive_fg },
            );
            widgets::paint_elided(
                ui,
                egui::pos2(text_x, rect.top() + 34.0),
                &preview,
                egui::FontId::proportional(13.0),
                if hovered { p.text_over } else { p.muted },
                rect.right() - 10.0 - badge_w - text_x,
            );
            if unread > 0 {
                let w = widgets::badge_width(ui.painter(), &badge_label);
                widgets::paint_badge_colors(
                    ui.painter(),
                    egui::pos2(rect.right() - 10.0 - w / 2.0, rect.top() + 43.0),
                    &badge_label,
                    if unread_unmuted > 0 {
                        p.badge
                    } else if hovered {
                        p.badge_muted_over
                    } else {
                        p.badge_muted
                    },
                    Color32::WHITE,
                );
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                self.show_archived = true;
            }
        }

        let folder_ids: Option<Vec<String>> = self.active_folder.and_then(|fid| {
            self.folders
                .iter()
                .find(|f| f.id == fid)
                .map(|f| f.chat_ids.clone())
        });
        // Índices filtrados/ordenados sem clonar todos os chats a
        // cada frame; linhas fixas de 62 virtualizadas com
        // show_rows (só as visíveis fazem layout/pintura).
        let mut chat_idx: Vec<usize> = self
            .chats
            .iter()
            .enumerate()
            .filter(|(_, c)| c.archived == self.show_archived)
            .filter(|(_, c)| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.username
                        .as_ref()
                        .is_some_and(|u| u.to_lowercase().contains(&query))
            })
            .filter(|(_, c)| folder_ids.as_ref().is_none_or(|ids| ids.contains(&c.id)))
            .map(|(i, _)| i)
            .collect();
        // Fixados primeiro (ordem de pin), depois mais recentes.
        chat_idx.sort_by(|&a, &b| {
            let (a, b) = (&self.chats[a], &self.chats[b]);
            b.pinned
                .cmp(&a.pinned)
                .then(a.pinned_order.cmp(&b.pinned_order))
                .then(b.last_date.cmp(&a.last_date))
        });
        let secret_idx: Vec<usize> = if self.show_archived {
            Vec::new()
        } else {
            self.secret_chats
                .iter()
                .enumerate()
                .filter(|(_, c)| query.is_empty() || c.peer_name.to_lowercase().contains(&query))
                .map(|(i, _)| i)
                .collect()
        };
        let folders = self.folders.clone();
        let mut chat_action: Option<ChatAction> = None;
        let mut open_secret: Option<i32> = None;
        // Shift+roda acelera a lista (oficial), não vira horizontal.
        if ui.input(|i| i.modifiers.shift && i.smooth_scroll_delta.x != 0.0)
            && ui
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|pos| ui.max_rect().contains(pos))
        {
            ui.ctx().input_mut(|i| {
                i.smooth_scroll_delta.y +=
                    i.smooth_scroll_delta.x * interaction::SHIFT_WHEEL_FACTOR;
                i.smooth_scroll_delta.x = 0.0;
            });
        }
        let total_rows = chat_idx.len() + secret_idx.len();
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut list_area = egui::ScrollArea::vertical()
            .id_salt("chat-list")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
        if self.list_scroll_top_next {
            self.list_scroll_top_next = false;
            list_area = list_area.vertical_scroll_offset(0.0);
        }
        let list_output = if total_rows == 0 {
            list_area.show(ui, |ui| {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if self.show_archived {
                            "Nenhum chat arquivado"
                        } else {
                            "Nenhum chat"
                        })
                        .color(p.muted),
                    );
                });
            })
        } else {
            list_area.show_rows(ui, theme::metrics::ROW_HEIGHT, total_rows, |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in range {
                    if row < chat_idx.len() {
                        let chat = &self.chats[chat_idx[row]];
                        let draft = if self.selected.as_deref() == Some(&chat.id) {
                            if self.editing.is_none() && !self.composer.trim().is_empty() {
                                Some(self.composer.clone())
                            } else {
                                None
                            }
                        } else {
                            self.drafts.get(&chat.id).cloned().or_else(|| {
                                (!chat.draft.trim().is_empty()).then(|| chat.draft.clone())
                            })
                        };
                        let (clicked, action) = chat_row(
                            ui,
                            chat,
                            self.selected.as_deref() == Some(&chat.id),
                            self.offset_secs,
                            p,
                            self.avatar_textures.get(&chat.id),
                            self.typing_chats.contains(&chat.id),
                            draft.as_deref(),
                            &folders,
                        );
                        if clicked {
                            open = Some(chat.id.clone());
                        }
                        if action.is_some() {
                            chat_action = action;
                        }
                    } else {
                        // Secret chats: verde + cadeado, como o oficial.
                        let secret = &self.secret_chats[secret_idx[row - chat_idx.len()]];
                        if secret_chat_row(
                            ui,
                            secret,
                            self.selected_secret == Some(secret.id),
                            self.offset_secs,
                            p,
                            self.secret_typing.contains(&secret.id),
                        ) {
                            open_secret = Some(secret.id);
                        }
                    }
                }
            })
        };
        widgets::paint_scrollbar_for(ui, &list_output, p, false);
        if let Some(action) = chat_action {
            match action {
                ChatAction::DeleteChat(_)
                | ChatAction::LeaveChat(_)
                | ChatAction::Block(_, _)
                | ChatAction::ClearHistory(_) => self.confirm_chat = Some(action),
                other => self.handle_chat_action(other),
            }
        }
        if let Some(id) = open {
            self.highlight_msg = None;
            self.open_chat(&id);
        }
        if let Some(id) = open_secret {
            self.open_secret(id);
        }
        // Barra de conexão (connecting/updating) no rodapé da lista.
        if let Some(conn) = self.conn_status.clone() {
            let rect = egui::Rect::from_min_size(
                egui::pos2(ui.max_rect().left(), ui.max_rect().bottom() - 26.0),
                Vec2::new(ui.max_rect().width(), 26.0),
            );
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, p.sidebar_bg);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                conn,
                theme::semibold(12.0),
                p.sidebar_text,
            );
            ui.ctx().request_repaint_after(Duration::from_millis(400));
        }
    }

    fn ui_secret_conversation(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let p = self.palette();
        let green = p.secret;
        let Some(id) = self.selected_secret else {
            return;
        };
        let Some(chat) = self.secret_chats.iter().find(|c| c.id == id).cloned() else {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Chat secreto encerrado").color(p.muted));
            });
            return;
        };
        let typing = self.secret_typing.contains(&id);
        // Cabeçalho verde com cadeado, igual ao oficial.
        egui::Frame::new()
            .fill(p.panel)
            .inner_margin(egui::Margin {
                left: 12,
                right: 8,
                top: 8,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if narrow
                        && icons::icon_button(ui, Icon::ChevronLeft, 40.0, p.icon_fg, p.menu_hover)
                            .clicked()
                    {
                        self.selected_secret = None;
                    }
                    avatar(
                        ui,
                        &initials(&chat.peer_name),
                        theme::peer_color_index_for_id(chat.peer_user_id),
                        40.0,
                        None,
                        false,
                        p,
                    );
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!("🔒 {}", chat.peer_name))
                                .font(theme::semibold(13.0))
                                .color(green),
                        );
                        if typing {
                            typing_label(ui, green);
                        } else {
                            let sub = match chat.status {
                                SecretChatStatus::Ready => "chat secreto",
                                SecretChatStatus::Waiting => "aguardando o outro lado aceitar…",
                                SecretChatStatus::Requested => {
                                    "pedido recebido — aceite para conversar"
                                }
                                SecretChatStatus::Discarded => "encerrado",
                            };
                            ui.label(RichText::new(sub).color(green).size(12.0));
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let menu_resp = icons::icon_button(
                            ui,
                            Icon::MoreVertical,
                            40.0,
                            p.icon_fg,
                            p.menu_hover,
                        );
                        egui::Popup::menu(&menu_resp)
                            .align(egui::RectAlign::BOTTOM_END)
                            .frame(theme::menu_frame(p))
                            .width(260.0)
                            .show(|ui| {
                                ui.set_width(260.0);
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                if widgets::menu_item(
                                    ui,
                                    p,
                                    Icon::Shield,
                                    "Fingerprint (emojis)",
                                    false,
                                )
                                .clicked()
                                {
                                    self.show_fingerprint = Some(id);
                                    ui.close();
                                }
                                let timer_resp = widgets::menu_item_submenu(
                                    ui,
                                    p,
                                    Icon::Clock,
                                    "Timer de autodestruição",
                                );
                                egui::Popup::menu(&timer_resp)
                                    .align(egui::RectAlign::LEFT_START)
                                    .frame(theme::menu_frame(p))
                                    .width(200.0)
                                    .show(|ui| {
                                        ui.set_width(200.0);
                                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                                        for (label, secs) in [
                                            ("Desligado", 0),
                                            ("5 segundos", 5),
                                            ("10 segundos", 10),
                                            ("30 segundos", 30),
                                            ("1 minuto", 60),
                                            ("1 hora", 3600),
                                            ("1 dia", 86400),
                                            ("1 semana", 604800),
                                        ] {
                                            if theme::menu_item_checked(
                                                ui,
                                                p,
                                                Icon::Clock,
                                                label,
                                                false,
                                                chat.ttl == secs,
                                            )
                                            .clicked()
                                            {
                                                if self.demo {
                                                    if let Some(c) = self
                                                        .secret_chats
                                                        .iter_mut()
                                                        .find(|c| c.id == id)
                                                    {
                                                        c.ttl = secs;
                                                    }
                                                } else {
                                                    self.service.send(Command::SecretSetTtl {
                                                        id,
                                                        ttl_seconds: secs,
                                                    });
                                                }
                                                ui.close();
                                            }
                                        }
                                    });
                                if widgets::menu_item(ui, p, Icon::Trash, "Limpar histórico", false)
                                    .clicked()
                                {
                                    if self.demo {
                                        self.secret_histories.remove(&id);
                                    } else {
                                        self.service.send(Command::SecretFlush { id });
                                    }
                                    ui.close();
                                }
                                if widgets::menu_item(
                                    ui,
                                    p,
                                    Icon::Close,
                                    "Encerrar chat secreto",
                                    true,
                                )
                                .clicked()
                                {
                                    self.confirm_discard_secret = Some(id);
                                    ui.close();
                                }
                            });
                    });
                });
            });
        // Banner do timer.
        if chat.ttl > 0 {
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(egui::Margin::symmetric(12, 5))
                .show(ui, |ui| {
                    color_emoji::inline_label(
                        ui,
                        &format!("⏱ Mensagens se autodestroem em {}", ttl_label(chat.ttl)),
                        egui::FontId::proportional(12.0),
                        green,
                        ui.available_width(),
                    );
                });
        }
        if chat.status == SecretChatStatus::Requested {
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} quer iniciar um chat secreto com você.",
                            chat.peer_name
                        ))
                        .color(p.text),
                    );
                    ui.horizontal(|ui| {
                        if widgets::button_primary(ui, p, "Aceitar").clicked() && !self.demo {
                            self.busy = true;
                            self.service.send(Command::SecretAccept { id });
                            self.pending_secret = None;
                        }
                        if widgets::button_danger(ui, p, "Recusar").clicked() && !self.demo {
                            self.service.send(Command::SecretDiscard {
                                id,
                                delete_history: false,
                            });
                            self.pending_secret = None;
                        }
                    });
                });
        }

        // Composer secreto (sem stickers/reações: protocolo não tem).
        egui::TopBottomPanel::bottom("secret-composer")
            .frame(egui::Frame::new().fill(p.panel).inner_margin(8.0))
            .show_inside(ui, |ui| {
                if self.show_attach {
                    ui.horizontal(|ui| {
                        let (clip_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::hover());
                        Icon::Attach.draw(ui.painter(), clip_rect.shrink(2.0), green);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.attach_path)
                                .frame(false)
                                .font(theme::text_base())
                                .text_color(p.text)
                                .hint_text(
                                    RichText::new("caminho do arquivo (cifrado antes de subir)")
                                        .color(p.placeholder)
                                        .size(13.0),
                                )
                                .desired_width(ui.available_width() - 90.0),
                        );
                        if icons::icon_button(ui, Icon::Close, 32.0, p.icon_fg, p.menu_hover)
                            .clicked()
                        {
                            self.show_attach = false;
                            self.attach_path.clear();
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if icons::icon_button(ui, Icon::Attach, 46.0, p.icon_fg, p.menu_hover)
                        .on_hover_text("Anexar arquivo")
                        .clicked()
                    {
                        self.show_attach = !self.show_attach;
                    }
                    let resp = ui.add(
                        egui::TextEdit::multiline(&mut self.composer)
                            .frame(false)
                            .margin(egui::Margin::symmetric(7, 14))
                            .font(theme::text_base())
                            .text_color(p.text)
                            .hint_text(
                                RichText::new("Mensagem secreta")
                                    .color(p.placeholder)
                                    .size(13.0),
                            )
                            .desired_rows(1)
                            .desired_width(ui.available_width() - 52.0),
                    );
                    if self.focus_composer {
                        self.focus_composer = false;
                        resp.request_focus();
                    }
                    if resp.changed() && !self.demo {
                        let due = self
                            .last_typing_sent
                            .is_none_or(|t| t.elapsed() > Duration::from_secs(4));
                        if due {
                            self.last_typing_sent = Some(Instant::now());
                            self.service.send(Command::SecretTyping { id });
                        }
                    }
                    let enter = resp.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                    if icons::icon_button(ui, Icon::Send, 46.0, p.accent, p.menu_hover).clicked()
                        || enter
                    {
                        self.send_secret_composer();
                    }
                });
            });

        // Mensagens (expiradas somem da tela; core purga no cofre).
        let now = jiff::Timestamp::now().as_second();
        let messages: Vec<SecretMessageItem> = self
            .secret_histories
            .get(&id)
            .map(|h| {
                h.iter()
                    .filter(|m| m.ttl <= 0 || m.date + i64::from(m.ttl) > now)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if messages.iter().any(|m| m.ttl > 0) {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        let mut action: Option<SecretMsgAction> = None;
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.add_space(8.0);
                for msg in &messages {
                    if let Some(a) = secret_bubble(ui, msg, self.offset_secs, p, green) {
                        action = Some(a);
                    }
                    ui.add_space(4.0);
                }
                if messages.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(30.0);
                        ui.label(
                            RichText::new(
                                "🔒 Mensagens aqui são cifradas de ponta a ponta.\n\
                                 Só este aparelho e o do outro lado leem.",
                            )
                            .color(p.muted)
                            .size(13.0),
                        );
                    });
                }
            });
        if let Some(action) = action {
            match action {
                SecretMsgAction::Copy(text) => ui.ctx().copy_text(text),
                SecretMsgAction::Download(random_id) => {
                    if !self.demo {
                        self.service.send(Command::SecretDownload { id, random_id });
                    }
                }
                SecretMsgAction::Delete(random_id) => {
                    if self.demo {
                        if let Some(h) = self.secret_histories.get_mut(&id) {
                            h.retain(|m| m.random_id != random_id);
                        }
                    } else {
                        self.service.send(Command::SecretDeleteMessages {
                            id,
                            random_ids: vec![random_id],
                        });
                    }
                }
            }
        }
    }

    fn ui_modals(&mut self, ctx: &egui::Context) {
        let p = self.palette();

        // Pedido de chat secreto: consentimento explícito.
        if let Some(pending) = self.pending_secret.clone() {
            let mut close = false;
            let mut accept = false;
            let mut refuse = false;
            let veil = widgets::show_modal(ctx, p, "secret-request", false, |ui| {
                if widgets::modal_header(ui, p, "Pedido de chat secreto") {
                    close = true;
                }
                widgets::modal_body(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} quer iniciar um chat secreto com você. \
                             Mensagens serão cifradas de ponta a ponta e só \
                             existem neste aparelho e no dele.",
                            pending.peer_name
                        ))
                        .color(p.text)
                        .size(14.0),
                    );
                });
                widgets::modal_buttons(ui, |ui| {
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Aceitar", true)
                        .clicked()
                    {
                        accept = true;
                    }
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Recusar", true)
                        .clicked()
                    {
                        refuse = true;
                    }
                });
            });
            if accept {
                if !self.demo {
                    self.busy = true;
                    self.service.send(Command::SecretAccept { id: pending.id });
                }
                self.pending_secret = None;
                self.open_secret(pending.id);
            } else if refuse {
                if !self.demo {
                    self.service.send(Command::SecretDiscard {
                        id: pending.id,
                        delete_history: false,
                    });
                }
                self.pending_secret = None;
            } else if close || veil {
                self.pending_secret = None;
            }
        }

        // Fingerprint: emojis coloridos + hash p/ conferir fora de banda.
        if let Some(id) = self.show_fingerprint {
            let chat = self.secret_chats.iter().find(|c| c.id == id).cloned();
            let mut close = false;
            let mut copy = false;
            let veil = widgets::show_modal(ctx, p, "fingerprint", true, |ui| {
                if widgets::modal_header(ui, p, "Chave de criptografia") {
                    close = true;
                }
                if let Some(chat) = &chat {
                    widgets::modal_body(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Confira com {} por outro canal. Se os emojis \
                                 forem iguais nos dois aparelhos, ninguém está \
                                 no meio da conversa.",
                                chat.peer_name
                            ))
                            .color(p.text)
                            .size(14.0),
                        );
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);
                            for emoji in &chat.fingerprint_emojis {
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(40.0), egui::Sense::hover());
                                if !color_emoji::paint_in(ui, rect, emoji) {
                                    ui.painter().text(
                                        rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        emoji_display(emoji),
                                        egui::FontId::proportional(32.0),
                                        p.text,
                                    );
                                }
                            }
                        });
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(&chat.fingerprint_hex)
                                .monospace()
                                .size(13.0)
                                .color(p.muted),
                        );
                    });
                    widgets::modal_buttons(ui, |ui| {
                        if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Copiar", true)
                            .clicked()
                        {
                            copy = true;
                        }
                    });
                }
            });
            if copy {
                if let Some(chat) = &chat {
                    ctx.copy_text(format!(
                        "{} {}",
                        chat.fingerprint_emojis.join(" "),
                        chat.fingerprint_hex
                    ));
                }
            }
            if close || veil {
                self.show_fingerprint = None;
            }
        }

        // Confirmar encerramento do chat secreto.
        if let Some(id) = self.confirm_discard_secret {
            let mut close = false;
            let mut confirmed = false;
            let veil = widgets::show_modal(ctx, p, "discard-secret", false, |ui| {
                widgets::modal_header_plain(ui, p, "Encerrar chat secreto?");
                widgets::modal_body(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "O chat secreto será encerrado nos dois lados e o \
                             histórico local apagado. Não tem volta.",
                        )
                        .color(p.text)
                        .size(14.0),
                    );
                });
                widgets::modal_buttons(ui, |ui| {
                    if widgets::tg_button(
                        ui,
                        p,
                        widgets::ButtonKind::Danger,
                        "Encerrar e apagar",
                        true,
                    )
                    .clicked()
                    {
                        confirmed = true;
                    }
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Cancelar", true)
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
            if confirmed {
                if self.demo {
                    self.secret_chats.retain(|c| c.id != id);
                    self.secret_histories.remove(&id);
                    self.selected_secret = None;
                } else {
                    self.busy = true;
                    self.service.send(Command::SecretDiscard {
                        id,
                        delete_history: true,
                    });
                }
                self.confirm_discard_secret = None;
            } else if close || veil {
                self.confirm_discard_secret = None;
            }
        }

        // Painel da superfície restante (enquetes, inline, tópicos…).
        {
            let selected = self.selected.clone();
            let actions = self.surface.show(ctx, p, selected.as_deref(), self.demo);
            for action in actions {
                match action {
                    surface_ui::SurfaceAction::Send(cmd) => {
                        if !self.demo {
                            self.busy = true;
                            self.service.send(Command::Surface(cmd));
                        }
                    }
                }
            }
        }

        // Confirmar exclusão (revoke = apagar p/ todos).
        if let Some((chat_id, message_ids)) = self.confirm_delete.clone() {
            let mut close = false;
            let mut confirmed = false;
            let many = message_ids.len() > 1;
            let veil = widgets::show_modal(ctx, p, "delete-message", false, |ui| {
                widgets::modal_header_plain(
                    ui,
                    p,
                    if many {
                        "Excluir mensagens?"
                    } else {
                        "Excluir mensagem?"
                    },
                );
                widgets::modal_body(ui, |ui| {
                    ui.label(
                        RichText::new(if many {
                            "As mensagens serão apagadas para todos."
                        } else {
                            "A mensagem será apagada para todos."
                        })
                        .color(p.text)
                        .size(14.0),
                    );
                });
                widgets::modal_buttons(ui, |ui| {
                    if widgets::tg_button(
                        ui,
                        p,
                        widgets::ButtonKind::Danger,
                        "Excluir para todos",
                        true,
                    )
                    .clicked()
                    {
                        confirmed = true;
                    }
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Cancelar", true)
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
            if confirmed {
                if let Some(history) = self.histories.get_mut(&chat_id) {
                    history.retain(|m| !message_ids.contains(&m.id));
                }
                if !self.demo {
                    self.service.send(Command::DeleteMessages {
                        chat_id,
                        message_ids,
                        revoke: true,
                    });
                }
                self.confirm_delete = None;
            } else if close || veil {
                self.confirm_delete = None;
            }
        }

        // Confirmação destrutiva de chat (excluir/sair/bloquear/limpar).
        if let Some(action) = self.confirm_chat.clone() {
            let (title, body, confirm_label) = match &action {
                ChatAction::DeleteChat(_) => (
                    "Excluir conversa?",
                    "A conversa será excluída para você e para o outro lado.",
                    "Excluir",
                ),
                ChatAction::LeaveChat(_) => (
                    "Sair do chat?",
                    "Você deixará de receber mensagens deste chat.",
                    "Sair",
                ),
                ChatAction::Block(_, _) => (
                    "Bloquear usuário?",
                    "Ele não poderá mais te enviar mensagens.",
                    "Bloquear",
                ),
                ChatAction::ClearHistory(_) => (
                    "Limpar histórico?",
                    "Todas as mensagens serão apagadas deste chat.",
                    "Limpar",
                ),
                _ => ("Confirmar?", "", "Confirmar"),
            };
            let mut close = false;
            let mut confirmed = false;
            let veil = widgets::show_modal(ctx, p, "confirm-chat", false, |ui| {
                widgets::modal_header_plain(ui, p, title);
                widgets::modal_body(ui, |ui| {
                    ui.label(RichText::new(body).color(p.text).size(14.0));
                });
                widgets::modal_buttons(ui, |ui| {
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Danger, confirm_label, true)
                        .clicked()
                    {
                        confirmed = true;
                    }
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Cancelar", true)
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
            if confirmed {
                self.confirm_chat = None;
                self.handle_chat_action(action);
            } else if close || veil {
                self.confirm_chat = None;
            }
        }

        // Confirmação de desfixar (X da barra de fixada).
        if let Some((chat_id, message_id)) = self.confirm_unpin.clone() {
            let mut close = false;
            let mut confirmed = false;
            let veil = widgets::show_modal(ctx, p, "confirm-unpin", false, |ui| {
                widgets::modal_header_plain(ui, p, "Desfixar mensagem?");
                widgets::modal_body(ui, |ui| {
                    ui.label(
                        RichText::new("A mensagem deixará de ficar fixada no topo do chat.")
                            .color(p.text)
                            .size(14.0),
                    );
                });
                widgets::modal_buttons(ui, |ui| {
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Danger, "Desfixar", true)
                        .clicked()
                    {
                        confirmed = true;
                    }
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Cancelar", true)
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
            if confirmed {
                self.confirm_unpin = None;
                self.handle_msg_action(ctx, &chat_id, MsgAction::Pin(message_id, false));
            } else if close || veil {
                self.confirm_unpin = None;
            }
        }

        // Denúncia (mensagem ou chat): motivos oficiais + confirmação.
        self.ui_report_modal(ctx, p);

        // Info como overlay quando não cabe a 3ª coluna: véu
        // layerBg + sombra + divisor na borda esquerda.
        if self.show_info && ctx.content_rect().width() < 980.0 {
            let screen = ctx.content_rect();
            let width = 340.0_f32.min(screen.width());
            let panel = egui::Rect::from_min_size(
                egui::pos2(screen.right() - width, screen.top()),
                Vec2::new(width, screen.height()),
            );
            let veil = egui::Area::new(egui::Id::new("info-overlay-veil"))
                .order(egui::Order::Middle)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::ZERO,
                        Color32::from_black_alpha(p.layer_bg.a()),
                    );
                    resp
                });
            if veil.inner.clicked()
                && ctx
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(|pos| pos.x < panel.left())
            {
                self.show_info = false;
            }
            egui::Area::new(egui::Id::new("info-overlay"))
                .order(egui::Order::Foreground)
                .fixed_pos(panel.min)
                .show(ctx, |ui| {
                    for (off, alpha) in [(1.0, 70u8), (2.0, 40), (3.0, 20)] {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(panel.left() - off, panel.top()),
                                Vec2::new(1.0, panel.height()),
                            ),
                            CornerRadius::ZERO,
                            Color32::from_black_alpha(alpha),
                        );
                    }
                    ui.painter().rect_filled(panel, CornerRadius::ZERO, p.panel);
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(panel.min, Vec2::new(1.0, panel.height())),
                        CornerRadius::ZERO,
                        p.separator,
                    );
                    ui.set_clip_rect(panel);
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(panel)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    self.ui_info_panel(&mut child);
                });
        }

        // Encaminhar: box larga (364) com busca + lista de chats.
        if let Some((from_chat_id, message_id)) = self.forward_from.clone() {
            let mut close = false;
            let mut target: Option<String> = None;
            let query = self.forward_search.to_lowercase();
            let veil = widgets::show_modal(ctx, p, "forward", true, |ui| {
                if widgets::modal_header(ui, p, "Encaminhar para…") {
                    close = true;
                }
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width() - 44.0, 35.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            widgets::search_pill(ui, p, &mut self.forward_search, "Buscar");
                        },
                    );
                });
                ui.add_space(6.0);
                let output = egui::ScrollArea::vertical()
                    .id_salt("forward-scroll")
                    .max_height(340.0)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let mut any = false;
                        for chat in self.chats.clone() {
                            if !query.is_empty() && !chat.name.to_lowercase().contains(&query) {
                                continue;
                            }
                            any = true;
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 62.0),
                                egui::Sense::click(),
                            );
                            if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                            }
                            theme::paint_ripple(ui, &resp, rect, p.menu_ripple);
                            let mut child = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect.shrink2(Vec2::new(10.0, 8.0)))
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            avatar(
                                &mut child,
                                &initials(&chat.name),
                                theme::peer_color_index_for(&chat.id, &chat.name),
                                46.0,
                                self.avatar_textures.get(&chat.id),
                                chat.online,
                                p,
                            );
                            child.add_space(12.0);
                            let name_w = child.available_width();
                            color_emoji::inline_label(
                                &mut child,
                                &chat.name,
                                theme::semibold(13.0),
                                p.text,
                                name_w,
                            );
                            if resp.clicked() {
                                target = Some(chat.id.clone());
                            }
                        }
                        if !any {
                            widgets::empty_state(
                                ui,
                                p,
                                Icon::Search,
                                "Nenhum resultado",
                                "Tente outro nome.",
                            );
                        }
                    });
                widgets::paint_scrollbar_for(ui, &output, p, false);
                ui.add_space(10.0);
            });
            if let Some(to_chat_id) = target {
                let many = std::mem::take(&mut self.forward_many);
                let many_empty = many.is_empty();
                if !many_empty && !self.demo {
                    for message_id in many {
                        self.service.send(Command::ForwardMessage {
                            from_chat_id: from_chat_id.clone(),
                            to_chat_id: to_chat_id.clone(),
                            message_id,
                        });
                    }
                }
                if self.demo {
                    let original = self
                        .histories
                        .get(&from_chat_id)
                        .and_then(|h| h.iter().find(|m| m.id == message_id).cloned());
                    if let Some(mut msg) = original {
                        let now = jiff::Timestamp::now().as_second();
                        msg.id = self
                            .histories
                            .get(&to_chat_id)
                            .and_then(|h| h.iter().map(|m| m.id).max())
                            .unwrap_or(0)
                            + 1;
                        msg.date = now;
                        msg.outgoing = true;
                        msg.sender = None;
                        msg.reactions.clear();
                        msg.pinned = false;
                        self.upsert_message(&to_chat_id, msg, false);
                    }
                } else if many_empty {
                    self.busy = true;
                    self.service.send(Command::ForwardMessage {
                        from_chat_id,
                        to_chat_id,
                        message_id,
                    });
                }
                self.forward_from = None;
                self.forward_many.clear();
                self.forward_search.clear();
            } else if close || veil {
                self.forward_from = None;
                self.forward_many.clear();
                self.forward_search.clear();
            }
        }
    }

    /// `TG_DEMO_VIEW=menu`: menu de contexto de demonstração (mesmos
    /// itens/frame do menu real da bolha) p/ screenshot de prova.
    fn ui_demo_menu(&mut self, ctx: &egui::Context) {
        let view = std::env::var("TG_DEMO_VIEW").unwrap_or_default();
        if !self.demo || (view != "menu" && view != "chat-menu") {
            return;
        }
        let p = self.palette();
        if view == "chat-menu" {
            // Menu de contexto da linha (mesmos itens/frame do real).
            egui::Area::new(egui::Id::new("demo-chat-menu"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::LEFT_CENTER, Vec2::new(348.0, 0.0))
                .show(ctx, |ui| {
                    theme::menu_frame(p).show(ui, |ui| {
                        ui.set_width(230.0);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let _ = widgets::menu_item(ui, p, Icon::Archive, "Arquivar", false);
                        let _ = widgets::menu_item(ui, p, Icon::Pin, "Fixar", false);
                        let _ = widgets::menu_item_submenu(ui, p, Icon::Mute, "Silenciar");
                        let _ = widgets::menu_item(ui, p, Icon::Check, "Marcar como lido", false);
                        let _ =
                            widgets::menu_item_submenu(ui, p, Icon::Folder, "Adicionar à pasta");
                        let _ = widgets::menu_item(ui, p, Icon::Profile, "Informações", false);
                        widgets::menu_separator(ui, p);
                        let _ = widgets::menu_item(ui, p, Icon::Trash, "Limpar histórico", false);
                        let _ = widgets::menu_item(ui, p, Icon::Shield, "Bloquear", true);
                        let _ = widgets::menu_item(ui, p, Icon::Trash, "Excluir conversa", true);
                    });
                });
            return;
        }
        // Pílula de reações flutuante separada, acima do menu
        // (emoji coloridos via color_emoji), sem strip duplicada dentro.
        egui::Area::new(egui::Id::new("demo-reaction-pill"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::new(0.0, -176.0))
            .show(ctx, |ui| {
                let _ = widgets::reaction_picker_strip(ui, p, &QUICK_REACTIONS);
            });
        egui::Area::new(egui::Id::new("demo-context-menu"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::new(0.0, 24.0))
            .show(ctx, |ui| {
                theme::menu_frame(p).show(ui, |ui| {
                    ui.set_width(220.0);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let _ = theme::menu_item(ui, p, Icon::Reply, "Responder", false);
                    let _ = theme::menu_item(ui, p, Icon::Edit, "Editar", false);
                    let _ = theme::menu_item(ui, p, Icon::Pin, "Fixar", false);
                    let _ = theme::menu_item(ui, p, Icon::Forward, "Encaminhar", false);
                    let _ = theme::menu_item_submenu(ui, p, Icon::Translate, "Traduzir");
                    let _ = theme::menu_item(ui, p, Icon::Comment, "Comentários", false);
                    let _ = theme::menu_item(ui, p, Icon::Copy, "Copiar texto", false);
                    theme::menu_separator(ui, p);
                    let _ = theme::menu_item(ui, p, Icon::Trash, "Excluir", true);
                });
            });
    }

    fn ui_conversation(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let p = self.palette();
        if self.selected_secret.is_some() {
            self.ui_secret_conversation(ui, narrow);
            return;
        }
        let Some(chat_id) = self.selected.clone() else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 2.0 - 16.0);
                egui::Frame::new()
                    .fill(p.service_bg)
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(14, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Selecione um chat para começar a conversar")
                                .color(Color32::WHITE)
                                .font(theme::semibold(13.0)),
                        );
                    });
            });
            return;
        };
        let chat = self.chats.iter().find(|c| c.id == chat_id).cloned();
        let typing = self.typing_chats.contains(&chat_id);
        let fade = ui.ctx().animate_bool_with_time(
            egui::Id::new(("conv-fade", &chat_id)),
            true,
            theme::anim::FADE,
        );
        ui.set_opacity(0.25 + 0.75 * fade);

        // Drag & drop: overlay + envio dos arquivos soltados.
        let hovered_files = ui.ctx().input(|i| i.raw.hovered_files.len());
        let dropped = ui.ctx().input(|i| i.raw.dropped_files.clone());
        if hovered_files > 0 {
            let rect = ui.max_rect();
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(120));
            ui.painter().rect_stroke(
                rect.shrink(16.0),
                CornerRadius::same(12),
                egui::Stroke::new(2.0_f32, p.accent_text),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Solte para enviar",
                theme::semibold(18.0),
                Color32::WHITE,
            );
        }
        if !dropped.is_empty() {
            for file in dropped {
                self.send_dropped_file(&chat_id, file);
            }
        }
        // Colar caminho de arquivo existente anexa (imagem do clipboard
        // não é exposta pelo egui — ver relatório da wave).
        let pasted: Vec<String> = ui.ctx().input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Paste(text) => Some(text.clone()),
                    _ => None,
                })
                .collect()
        });
        for text in pasted {
            let path = PathBuf::from(text.trim());
            if self.plain_paste_next {
                // Ctrl+Shift+V: texto puro, sem virar anexo.
                self.plain_paste_next = false;
                continue;
            }
            if path.is_file() && self.composer_focused {
                self.attach_path = text.trim().to_string();
                self.show_attach = true;
                self.toast("Arquivo colado pronto para enviar");
            }
        }

        if self.in_search.is_some() {
            self.ui_in_chat_search(ui, &chat_id, p);
        } else if !self.selected_msgs.is_empty() {
            self.ui_selection_bar(ui, &chat_id, p);
        } else if let Some(chat) = &chat {
            self.ui_topbar(ui, chat, typing, narrow, p);
        }

        // Banner de group call ativa/agendada neste grupo/canal.
        let group_banner = chat.as_ref().and_then(|chat| {
            let info = self.call.group_info.get(&chat.id)?;
            let already_in = self
                .call
                .summary
                .as_ref()
                .is_some_and(|s| s.chat_id == chat.id && s.kind == CallKind::Group);
            if info.active && !already_in {
                Some((chat.clone(), info.clone()))
            } else {
                None
            }
        });
        if let Some((banner_chat, info)) = group_banner {
            egui::Frame::new()
                .fill(p.accent)
                .inner_margin(egui::Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for i in 0..info.participants_count.min(4) {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::hover());
                            widgets::paint_avatar(
                                ui.painter(),
                                rect,
                                p,
                                &format!("P{}", i + 1),
                                i as usize,
                                false,
                                false,
                                p.accent,
                            );
                        }
                        let label = if info.scheduled {
                            match &info.title {
                                Some(title) if !title.trim().is_empty() => {
                                    format!("Chamada agendada · {title}")
                                }
                                _ => "Chamada de voz agendada".to_string(),
                            }
                        } else if info.participants_count > 0 {
                            format!(
                                "Chamada de voz ativa · {} participantes",
                                info.participants_count
                            )
                        } else {
                            "Chamada de voz ativa".to_string()
                        };
                        ui.label(
                            RichText::new(label)
                                .color(Color32::WHITE)
                                .font(theme::semibold(13.0)),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .button(
                                    RichText::new(if info.scheduled {
                                        "Iniciar"
                                    } else {
                                        "Entrar"
                                    })
                                    .font(theme::semibold(13.0)),
                                )
                                .clicked()
                            {
                                self.join_group_call(&banner_chat);
                            }
                        });
                    });
                });
        }

        self.ui_pinned_bar(ui, &chat_id, p);

        // Composer (baixo).
        let is_channel_subscriber = chat
            .as_ref()
            .is_some_and(|c| (c.is_channel || c.kind == ChatKind::Channel) && !c.is_creator);
        egui::TopBottomPanel::bottom("composer")
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show_inside(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                // Separador/sombra sobre o composer (faixa total).
                let top_rect = egui::Rect::from_min_size(
                    ui.max_rect().min,
                    Vec2::new(ui.max_rect().width(), 4.0),
                );
                paint_bar_shadow(ui.painter(), top_rect, p, false);
                if is_channel_subscriber {
                    if let Some(chat) = &chat {
                        let label = if chat.muted {
                            "Ativar notificações"
                        } else {
                            "Silenciar"
                        };
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), theme::metrics::COMPOSER),
                            egui::Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            theme::semibold(13.0),
                            p.accent_text,
                        );
                        if resp.clicked() {
                            let action = ChatAction::Mute(
                                chat.id.clone(),
                                if chat.muted { None } else { Some(i64::MAX / 2) },
                            );
                            self.handle_chat_action(action);
                        }
                    }
                } else {
                    self.ui_composer(ui, &chat_id, chat.as_ref(), p);
                }
            });

        self.ui_messages(ui, &chat_id, chat.as_ref(), p);
    }

    fn send_dropped_file(&mut self, chat_id: &str, file: egui::DroppedFile) {
        if self.demo {
            self.toast("Arquivo não enviado");
            return;
        }
        let caption = self.composer.trim().to_string();
        let entities = std::mem::take(&mut self.composer_entities);
        if let Some(path) = file.path {
            let kind = media_kind_for_path(&path);
            self.send_ext(ExtendedCommand::SendMediaPath {
                chat_id: chat_id.to_string(),
                kind,
                path,
                caption,
                caption_entities: entities,
                duration_secs: None,
                width: None,
                height: None,
                waveform: None,
                spoiler: false,
                reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
            });
        } else if let Some(bytes) = file.bytes {
            let kind = if file.mime.starts_with("image/") {
                SendMediaKind::Photo
            } else if file.mime.starts_with("video/") {
                SendMediaKind::Video
            } else {
                SendMediaKind::Document
            };
            self.send_ext(ExtendedCommand::SendMediaBytes {
                chat_id: chat_id.to_string(),
                kind,
                file_name: if file.name.is_empty() {
                    "arquivo".into()
                } else {
                    file.name
                },
                mime_type: (!file.mime.is_empty()).then_some(file.mime),
                bytes: bytes.to_vec(),
                caption,
                caption_entities: entities,
                duration_secs: None,
                width: None,
                height: None,
                waveform: None,
                spoiler: false,
                reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
            });
        }
        self.composer.clear();
        self.reply_to = None;
    }

    /// Topbar oficial h54: avatar 42 centrado, nome/status em
    /// linhas justas elididas por pixel, ícones por tipo de chat
    /// (grupo: busca+vídeo+⋮; privado: busca+telefone+⋮; canal/
    /// bot/salvos: busca+⋮), sem dot online, separador/sombra embaixo.
    fn ui_topbar(
        &mut self,
        ui: &mut egui::Ui,
        chat: &ChatSummary,
        typing: bool,
        narrow: bool,
        p: Palette,
    ) {
        let mut chat_action: Option<ChatAction> = None;
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), theme::metrics::TOP_BAR),
            egui::Sense::hover(),
        );
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.panel);
        ui.spacing_mut().item_spacing = Vec2::ZERO;

        let is_group = chat.is_group || chat.is_megagroup || chat.kind == ChatKind::Group;
        let is_channel = chat.is_channel || chat.kind == ChatKind::Channel;
        // Ícones da direita (sem ⋮, que é o último e abre o menu).
        #[derive(Clone, Copy, PartialEq)]
        enum TopAction {
            Search,
            Phone,
            Video,
        }
        let mut actions: Vec<(Icon, TopAction, &'static str)> =
            vec![(Icon::Search, TopAction::Search, "Buscar no chat (Ctrl+F)")];
        if is_group {
            actions.push((Icon::Video, TopAction::Video, "Chamada do grupo"));
        } else if !is_channel && !chat.is_bot && !chat.is_self {
            actions.push((Icon::Phone, TopAction::Phone, "Chamada de voz"));
        }
        let bot_button_w = if chat.is_bot { 72.0 } else { 0.0 };
        // Ações 40×54 + menu 44×54 (`topBarMenuToggle`).
        let icons_w = actions.len() as f32 * 40.0 + 44.0;
        let icons_left = rect.right() - icons_w - bot_button_w;

        // Voltar (estreito).
        let mut left = rect.left();
        if narrow {
            let back_rect = egui::Rect::from_min_size(rect.min, Vec2::new(40.0, rect.height()));
            let back = ui.interact(back_rect, ui.id().with("topbar-back"), egui::Sense::click());
            icons::paint_icon_button_glyph(
                ui,
                &back,
                back_rect,
                Icon::ChevronLeft,
                p.icon_fg,
                p.icon_fg_over,
                p.menu_hover,
                false,
                20.0,
            );
            if back.clicked() {
                self.stash_draft();
                self.selected = None;
            }
            left += 40.0;
        }

        // Avatar 42 dentro do botão 54×54 (`topBarInfoButton`):
        // x=6, nome após o botão + respiro.
        let avatar_rect = egui::Rect::from_min_size(
            egui::pos2(
                left + 6.0,
                rect.center().y - theme::metrics::TOP_AVATAR / 2.0,
            ),
            Vec2::splat(theme::metrics::TOP_AVATAR),
        );
        if chat.has_story {
            widgets::paint_story_ring(ui.painter(), avatar_rect.center(), 23.0, p);
        }
        if chat.is_self {
            paint_saved_avatar(ui, avatar_rect, p);
        } else if let Some(tex) = self.avatar_textures.get(&chat.id).cloned() {
            paint_avatar_photo(ui, avatar_rect, &tex);
        } else {
            widgets::paint_avatar(
                ui.painter(),
                avatar_rect,
                p,
                &chat.name,
                theme::peer_color_index_for(&chat.id, &chat.name),
                false,
                false,
                p.panel,
            );
        }
        let name_x = left + 62.0;
        let name_right = icons_left - 8.0;
        // Clique no bloco avatar+nome abre as informações.
        let block_rect = egui::Rect::from_min_max(
            egui::pos2(left, rect.top()),
            egui::pos2(name_right.max(name_x), rect.bottom()),
        );
        let block = ui.interact(
            block_rect,
            ui.id().with("topbar-info"),
            egui::Sense::click(),
        );
        if block.clicked() {
            chat_action = Some(ChatAction::OpenInfo(chat.id.clone()));
        }
        if block.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let painter = ui.painter();
        let badges_reserve = (if chat.verified { 19.0 } else { 0.0 })
            + (if chat.premium { 19.0 } else { 0.0 })
            + (if chat.scam || chat.fake { 42.0 } else { 0.0 })
            + (if chat.muted { 19.0 } else { 0.0 });
        let name_w = widgets::paint_elided(
            ui,
            egui::pos2(name_x, rect.top() + 10.0),
            &chat.name,
            theme::semibold(13.0),
            p.name_fg,
            (name_right - name_x - badges_reserve).max(0.0),
        );
        let mut x = name_x + name_w;
        let badge_y = rect.top() + 18.0;
        if chat.verified {
            x += 4.0;
            widgets::paint_verified_badge(
                painter,
                egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_y), Vec2::splat(15.0)),
                p,
                false,
            );
            x += 15.0;
        }
        if chat.premium {
            x += 4.0;
            widgets::paint_premium_badge_color(
                painter,
                egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_y), Vec2::splat(15.0)),
                p.peer_avatar(4).1,
            );
            x += 15.0;
        }
        if chat.scam || chat.fake {
            x += 4.0;
            x += widgets::paint_scam_badge(
                painter,
                egui::pos2(x, badge_y),
                p,
                if chat.scam { "SCAM" } else { "FAKE" },
            );
        }
        if chat.muted {
            x += 4.0;
            Icon::Mute.draw(
                painter,
                egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_y), Vec2::splat(15.0)),
                p.muted,
            );
        }
        // Status justo sob o nome (topo 29), elidido por pixel.
        if typing {
            let prefix = match &chat.preview_sender {
                Some(sender) if is_group => format!("{sender} está digitando"),
                _ => "digitando".to_string(),
            };
            let t = ui.input(|i| i.time);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
            paint_typing_text(
                ui,
                egui::pos2(name_x, rect.top() + 29.0),
                &prefix,
                p.accent_text,
                (name_right - name_x).max(0.0),
                t,
            );
        } else {
            let status = chat_status_label(
                chat,
                false,
                self.offset_secs,
                jiff::Timestamp::now().as_second(),
            );
            widgets::paint_elided(
                ui,
                egui::pos2(name_x, rect.top() + 29.0),
                &status,
                egui::FontId::proportional(13.0),
                if chat.online {
                    p.accent_text
                } else {
                    p.sub_text
                },
                (name_right - name_x).max(0.0),
            );
        }

        // Botão "Abrir" do bot (mini app), antes dos ícones.
        if chat.is_bot {
            let btn = egui::Rect::from_center_size(
                egui::pos2(icons_left + bot_button_w / 2.0, rect.center().y),
                Vec2::new(64.0, 32.0),
            );
            let resp = ui.interact(btn, ui.id().with("topbar-bot-open"), egui::Sense::click());
            ui.painter().rect_filled(
                btn,
                CornerRadius::same(6),
                if resp.hovered() {
                    p.button_hover
                } else {
                    p.accent
                },
            );
            ui.painter().text(
                btn.center(),
                egui::Align2::CENTER_CENTER,
                "Abrir",
                theme::semibold(13.0),
                p.on_accent,
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                if self.demo {
                    self.open_demo_miniapp();
                } else {
                    self.busy = true;
                    self.status = "abrindo mini app…".into();
                    self.service.send(Command::OpenBotMiniApp {
                        chat_id: chat.id.clone(),
                    });
                }
            }
        }

        // Ícones 40×54, glifo ~18 (ícone em (11,19) no oficial),
        // hover circular ⌀40 sem moldura.
        let mut icon_x = rect.right() - icons_w;
        for (icon, action, tooltip) in actions {
            let btn = egui::Rect::from_min_size(
                egui::pos2(icon_x, rect.top()),
                Vec2::new(40.0, rect.height()),
            );
            let resp = ui.interact(btn, ui.id().with(("topbar", tooltip)), egui::Sense::click());
            icons::paint_icon_button_glyph(
                ui,
                &resp,
                btn,
                icon,
                p.icon_fg,
                p.icon_fg_over,
                p.menu_hover,
                false,
                20.0,
            );
            if resp.on_hover_text(tooltip).clicked() {
                match action {
                    TopAction::Search => self.in_search = Some(InChatSearch::default()),
                    TopAction::Phone => self.start_direct_call(chat),
                    TopAction::Video => self.join_group_call(chat),
                }
            }
            icon_x += 40.0;
        }

        // Menu ⋮: itens oficiais, largura pelo conteúdo.
        let menu_rect = egui::Rect::from_min_size(
            egui::pos2(icon_x, rect.top()),
            Vec2::new(44.0, rect.height()),
        );
        let menu_resp = ui.interact(menu_rect, ui.id().with("topbar-more"), egui::Sense::click());
        icons::paint_icon_button_glyph(
            ui,
            &menu_resp,
            menu_rect,
            Icon::MoreVertical,
            p.icon_fg,
            p.icon_fg_over,
            p.menu_hover,
            false,
            20.0,
        );
        let info_label = if is_group {
            "Informações do grupo"
        } else if is_channel {
            "Informações do canal"
        } else {
            "Informações"
        };
        let mute_label = if chat.muted {
            "Ativar som"
        } else {
            "Silenciar"
        };
        let leave_label = if is_group {
            "Sair do grupo"
        } else if is_channel {
            "Sair do canal"
        } else {
            "Excluir conversa"
        };
        let menu_width = [
            info_label,
            "Buscar",
            mute_label,
            "Limpar histórico",
            leave_label,
        ]
        .iter()
        .map(|label| widgets::measure_text(ui.painter(), label, egui::FontId::proportional(13.0)))
        .fold(0.0_f32, f32::max)
            + 64.0;
        let menu_width = menu_width.clamp(180.0, 300.0);
        egui::Popup::menu(&menu_resp)
            .align(egui::RectAlign::BOTTOM_END)
            .frame(theme::menu_frame(p))
            .width(menu_width)
            .show(|ui| {
                ui.set_width(menu_width);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let id = chat.id.clone();
                if widgets::menu_item(ui, p, Icon::Profile, info_label, false).clicked() {
                    chat_action = Some(ChatAction::OpenInfo(id.clone()));
                    ui.close();
                }
                if widgets::menu_item(ui, p, Icon::Search, "Buscar", false).clicked() {
                    self.in_search = Some(InChatSearch::default());
                    ui.close();
                }
                if chat.muted {
                    if widgets::menu_item(ui, p, Icon::Bell, mute_label, false).clicked() {
                        chat_action = Some(ChatAction::Mute(id.clone(), None));
                        ui.close();
                    }
                } else {
                    // Silenciar com submenu de durações (seta à direita).
                    let mute_resp = widgets::menu_item_submenu(ui, p, Icon::Mute, mute_label);
                    let mut mute_until: Option<i64> = None;
                    egui::Popup::menu(&mute_resp)
                        .align(egui::RectAlign::LEFT_START)
                        .frame(theme::menu_frame(p))
                        .width(200.0)
                        .show(|ui| {
                            ui.set_width(200.0);
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let now = jiff::Timestamp::now().as_second();
                            for (label, until) in [
                                ("Por 1 hora", now + 3600),
                                ("Por 8 horas", now + 8 * 3600),
                                ("Por 2 dias", now + 2 * 86_400),
                                ("Para sempre", i64::MAX / 2),
                            ] {
                                if widgets::menu_item(ui, p, Icon::Mute, label, false).clicked() {
                                    mute_until = Some(until);
                                    ui.close();
                                }
                            }
                        });
                    if let Some(until) = mute_until {
                        chat_action = Some(ChatAction::Mute(id.clone(), Some(until)));
                        ui.close();
                    }
                }
                if widgets::menu_item(ui, p, Icon::Shield, "Denunciar", false).clicked() {
                    chat_action = Some(ChatAction::Report(id.clone()));
                    ui.close();
                }
                widgets::menu_separator(ui, p);
                if widgets::menu_item(ui, p, Icon::Trash, "Limpar histórico", true).clicked() {
                    chat_action = Some(ChatAction::ClearHistory(id.clone()));
                    ui.close();
                }
                if is_group || is_channel {
                    if widgets::menu_item(ui, p, Icon::Leave, leave_label, true).clicked() {
                        chat_action = Some(ChatAction::LeaveChat(id.clone()));
                        ui.close();
                    }
                } else if widgets::menu_item(ui, p, Icon::Trash, leave_label, true).clicked() {
                    chat_action = Some(ChatAction::DeleteChat(id.clone()));
                    ui.close();
                }
            });

        // Separador + sombra sob a topbar.
        paint_bar_shadow(ui.painter(), rect, p, true);
        if let Some(action) = chat_action {
            match action {
                ChatAction::DeleteChat(_)
                | ChatAction::LeaveChat(_)
                | ChatAction::Block(_, _)
                | ChatAction::ClearHistory(_) => self.confirm_chat = Some(action),
                other => self.handle_chat_action(other),
            }
        }
    }

    /// Barra de busca no chat (substitui a topbar): pill flexível,
    /// contador, navegar ↑↓, calendário p/ salto por data e fechar.
    fn ui_in_chat_search(&mut self, ui: &mut egui::Ui, chat_id: &str, p: Palette) {
        let mut run = false;
        let mut step: i32 = 0;
        let mut close = false;
        let mut date_jump = false;
        // Barra oficial: substitui a topbar (h54), campo pill
        // flexível (busca da lista: h35/raio18), contador 13,
        // setas, calendário (abre o campo de data) e X.
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), theme::metrics::TOP_BAR),
            egui::Sense::hover(),
        );
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.panel);
        paint_bar_shadow(ui.painter(), rect, p, true);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(8.0, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        let ui = &mut child;
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
        if icons::icon_button(ui, Icon::ChevronLeft, 40.0, p.icon_fg, p.menu_hover)
            .on_hover_text("Fechar busca (Esc)")
            .clicked()
        {
            close = true;
        }
        if let Some(search) = &mut self.in_search {
            // Largura flexível: sobra p/ contador+setas+calendário+X
            // (e o campo de data quando aberto).
            let reserved = if search.show_date { 430.0 } else { 300.0 };
            let field_w = (ui.available_width() - reserved).clamp(140.0, 420.0);
            let pill = ui
                .allocate_ui_with_layout(
                    Vec2::new(field_w, theme::metrics::SEARCH_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| widgets::search_pill(ui, p, &mut search.query, "Buscar no chat"),
                )
                .inner;
            // Busca ao digitar (oficial) + Enter.
            if pill.response.changed()
                || (pill.response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                run = true;
            }
            let counter = if search.results.is_empty() {
                if search.query.is_empty() {
                    String::new()
                } else {
                    "0 resultados".into()
                }
            } else {
                format!(
                    "{} de {}",
                    search.idx + 1,
                    search.total.unwrap_or(search.results.len() as i32)
                )
            };
            ui.add_sized(
                [64.0, 20.0],
                egui::Label::new(RichText::new(counter).color(p.sub_text).size(13.0)),
            );
            if icons::icon_button(ui, Icon::ChevronUp, 36.0, p.icon_fg, p.menu_hover)
                .on_hover_text("Anterior")
                .clicked()
            {
                step = -1;
            }
            if icons::icon_button(ui, Icon::ChevronDown, 36.0, p.icon_fg, p.menu_hover)
                .on_hover_text("Próximo")
                .clicked()
            {
                step = 1;
            }
            if search.show_date {
                let resp = ui.add_sized(
                    [118.0, theme::metrics::SEARCH_HEIGHT],
                    egui::TextEdit::singleline(&mut search.date_jump)
                        .frame(false)
                        .font(theme::text_base())
                        .text_color(p.text)
                        .hint_text(RichText::new("AAAA-MM-DD").color(p.placeholder).size(13.0))
                        .desired_width(118.0),
                );
                if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    date_jump = true;
                }
            }
            if icons::icon_button_state(
                ui,
                Icon::Calendar,
                36.0,
                if search.show_date {
                    p.accent
                } else {
                    p.icon_fg
                },
                p.menu_hover,
                search.show_date,
            )
            .on_hover_text("Ir para a data")
            .clicked()
            {
                if search.show_date && !search.date_jump.trim().is_empty() {
                    date_jump = true;
                } else {
                    search.show_date = !search.show_date;
                }
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::icon_button(ui, Icon::Close, 40.0, p.icon_fg, p.menu_hover)
                .on_hover_text("Fechar busca (Esc)")
                .clicked()
            {
                close = true;
            }
        });
        if close {
            self.in_search = None;
            return;
        }
        if run {
            let query = self
                .in_search
                .as_ref()
                .map(|s| s.query.trim().to_string())
                .unwrap_or_default();
            if self.demo {
                let ids = self
                    .histories
                    .get(chat_id)
                    .map(|h| local_search_ids(h, &query))
                    .unwrap_or_default();
                if let Some(search) = &mut self.in_search {
                    search.total = Some(ids.len() as i32);
                    search.idx = ids.len().saturating_sub(1);
                    search.results = ids;
                }
                if let Some(id) = self
                    .in_search
                    .as_ref()
                    .and_then(|s| s.results.get(s.idx).copied())
                {
                    self.jump_to_message(id);
                }
            } else if !query.is_empty() {
                self.send_ext(ExtendedCommand::SearchInChat {
                    chat_id: chat_id.to_string(),
                    query,
                    filter: SearchFilterKind::All,
                    from_chat_id: None,
                    min_date: None,
                    max_date: None,
                    offset_id: 0,
                    limit: 100,
                });
            }
        }
        if step != 0 {
            if let Some(search) = &mut self.in_search {
                if !search.results.is_empty() {
                    let len = search.results.len() as i32;
                    search.idx = (search.idx as i32 + step).rem_euclid(len) as usize;
                }
            }
            if let Some(id) = self
                .in_search
                .as_ref()
                .and_then(|s| s.results.get(s.idx).copied())
            {
                self.jump_to_message(id);
            }
        }
        if date_jump {
            let text = self
                .in_search
                .as_ref()
                .map(|s| s.date_jump.clone())
                .unwrap_or_default();
            match parse_date_jump(&text, self.offset_secs) {
                Some(ts) => {
                    let target = self.histories.get(chat_id).and_then(|h| {
                        h.iter()
                            .find(|m| m.date >= ts)
                            .map(|m| m.id)
                            .or_else(|| h.last().map(|m| m.id))
                    });
                    if let Some(id) = target {
                        self.jump_to_message(id);
                    }
                }
                None => self.toast("Data inválida (use AAAA-MM-DD)"),
            }
        }
    }

    /// Barra de seleção múltipla: encaminhar/excluir/copiar em lote.
    fn ui_selection_bar(&mut self, ui: &mut egui::Ui, chat_id: &str, p: Palette) {
        egui::Frame::new()
            .fill(p.panel)
            .inner_margin(egui::Margin::symmetric(8, 0))
            .show(ui, |ui| {
                ui.set_height(theme::metrics::TOP_BAR);
                ui.horizontal(|ui| {
                    if icons::icon_button(ui, Icon::Close, 40.0, p.icon_fg, p.menu_hover).clicked()
                    {
                        self.selected_msgs.clear();
                    }
                    ui.label(
                        RichText::new(format!("{} selecionada(s)", self.selected_msgs.len()))
                            .font(theme::semibold(13.0))
                            .color(p.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::icon_button(ui, Icon::Trash, 40.0, p.danger, p.menu_hover)
                            .on_hover_text("Excluir selecionadas")
                            .clicked()
                        {
                            let ids: Vec<i32> = self.selected_msgs.iter().copied().collect();
                            self.confirm_delete = Some((chat_id.to_string(), ids));
                            self.selected_msgs.clear();
                        }
                        if icons::icon_button(ui, Icon::Copy, 40.0, p.icon_fg, p.menu_hover)
                            .on_hover_text("Copiar selecionadas")
                            .clicked()
                        {
                            let texts: Vec<String> = self
                                .histories
                                .get(chat_id)
                                .map(|h| {
                                    h.iter()
                                        .filter(|m| self.selected_msgs.contains(&m.id))
                                        .map(|m| m.text.clone())
                                        .collect()
                                })
                                .unwrap_or_default();
                            ui.ctx().copy_text(texts.join("\n"));
                            self.toast("Mensagens copiadas");
                            self.selected_msgs.clear();
                        }
                        if icons::icon_button(ui, Icon::Forward, 40.0, p.icon_fg, p.menu_hover)
                            .on_hover_text("Encaminhar selecionadas")
                            .clicked()
                        {
                            let mut ids: Vec<i32> = self.selected_msgs.iter().copied().collect();
                            ids.sort_unstable();
                            if let Some((first, rest)) = ids.split_first() {
                                self.forward_from = Some((chat_id.to_string(), *first));
                                self.forward_many = rest.to_vec();
                            }
                            self.selected_msgs.clear();
                        }
                    });
                });
            });
    }

    /// Barra da fixada h49 (fundo `historyPinnedBg`): segmentinhos
    /// à esquerda quando há várias, preview elidido por pixel,
    /// clique salta/cicla, X pede confirmação p/ desfixar.
    fn ui_pinned_bar(&mut self, ui: &mut egui::Ui, chat_id: &str, p: Palette) {
        let pinned: Vec<MessageItem> = self
            .histories
            .get(chat_id)
            .map(|h| h.iter().filter(|m| m.pinned).cloned().collect())
            .unwrap_or_default();
        if pinned.is_empty() {
            return;
        }
        let idx = self.pinned_cycle % pinned.len();
        let msg = pinned[idx].clone();
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 49.0), egui::Sense::hover());
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, p.pinned_bg);
        // Segmentinhos: um por fixada, ativo em acento.
        let seg_x = rect.left() + 12.0;
        if pinned.len() > 1 {
            let total_h = 28.0;
            let gap = 2.0;
            let seg_h = (total_h - gap * (pinned.len() - 1) as f32) / pinned.len() as f32;
            for i in 0..pinned.len() {
                let y = rect.center().y - total_h / 2.0 + i as f32 * (seg_h + gap);
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(egui::pos2(seg_x, y), Vec2::new(2.0, seg_h)),
                    CornerRadius::same(1),
                    if i == idx {
                        p.accent_text
                    } else {
                        p.muted.gamma_multiply(0.45)
                    },
                );
            }
        } else {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(seg_x, rect.center().y - 14.0),
                    Vec2::new(2.0, 28.0),
                ),
                CornerRadius::same(1),
                p.accent_text,
            );
        }
        let text_x = seg_x + 10.0;
        let close_rect = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 40.0, rect.top()),
            Vec2::new(40.0, rect.height()),
        );
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(text_x, rect.top()),
            egui::pos2(close_rect.left() - 4.0, rect.bottom()),
        );
        let text_resp = ui.interact(text_rect, ui.id().with("pinned-jump"), egui::Sense::click());
        if text_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let painter = ui.painter();
        painter.text(
            egui::pos2(text_x, rect.top() + 7.0),
            egui::Align2::LEFT_TOP,
            "Mensagem fixada",
            theme::semibold(13.0),
            p.accent_text,
        );
        let body = if msg.text.is_empty() {
            msg.media_label.clone().unwrap_or_default()
        } else {
            msg.text.replace('\n', " ")
        };
        // Grupo: oficial prefixa o autor ("Lia: …").
        let preview = match &msg.sender {
            Some(sender) if !msg.outgoing && !sender.is_empty() => {
                format!("{sender}: {body}")
            }
            _ => body,
        };
        widgets::paint_elided(
            ui,
            egui::pos2(text_x, rect.top() + 26.0),
            &preview,
            egui::FontId::proportional(13.0),
            p.muted,
            (text_rect.right() - text_x).max(0.0),
        );
        let close = ui.interact(
            close_rect,
            ui.id().with("pinned-close"),
            egui::Sense::click(),
        );
        icons::paint_icon_button_glyph(
            ui,
            &close,
            close_rect,
            Icon::Close,
            p.cancel_fg,
            p.cancel_over,
            p.menu_hover,
            false,
            16.0,
        );
        if text_resp.clicked() {
            self.jump_to_message(msg.id);
            self.pinned_cycle = idx + 1;
        }
        if close.on_hover_text("Desfixar").clicked() {
            self.confirm_unpin = Some((chat_id.to_string(), msg.id));
        }
    }

    /// Barra reply/edit h49 sobre o composer: ícone reply/edit em
    /// (13,13) `historyReplyIconFg`, barra vertical de acento,
    /// título semibold + preview elidido por pixel, X à direita
    /// (cancelar 49×49, glifo 16). Retorna (clicou, X).
    fn ui_composer_bar(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        icon: Icon,
        title: &str,
        preview: &str,
        thumb: Option<ComposerThumb>,
    ) -> (bool, bool) {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 49.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::ZERO, p.panel);
        icon.draw(
            ui.painter(),
            egui::Rect::from_min_size(
                egui::pos2(rect.left() + 13.0, rect.top() + 13.0),
                Vec2::splat(23.0),
            ),
            p.accent,
        );
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.left() + 48.0, rect.center().y - 17.0),
                Vec2::new(2.0, 34.0),
            ),
            CornerRadius::same(1),
            p.accent_text,
        );
        let close_rect = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 49.0, rect.top()),
            Vec2::new(49.0, rect.height()),
        );
        // Thumb da citada (36px) entre a barra e os textos.
        let text_left = if thumb.is_some() {
            rect.left() + 102.0
        } else {
            rect.left() + 58.0
        };
        if let Some(thumb) = &thumb {
            let thumb_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 58.0, rect.center().y - 18.0),
                Vec2::splat(36.0),
            );
            match thumb {
                ComposerThumb::Loading => {
                    paint_reply_thumb(ui, p, thumb_rect, "composer-loading", None)
                }
                ComposerThumb::Bytes { key, bytes } => {
                    paint_reply_thumb(ui, p, thumb_rect, key, Some(bytes))
                }
            }
        }
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(text_left, rect.top()),
            egui::pos2(close_rect.left() - 4.0, rect.bottom()),
        );
        let text_resp = ui.interact(
            text_rect,
            ui.id().with(("composer-bar", title)),
            egui::Sense::click(),
        );
        widgets::paint_elided(
            ui,
            egui::pos2(text_rect.left(), rect.top() + 7.0),
            title,
            theme::semibold(13.0),
            p.accent_text,
            text_rect.width(),
        );
        widgets::paint_elided(
            ui,
            egui::pos2(text_rect.left(), rect.top() + 26.0),
            &preview.replace('\n', " "),
            egui::FontId::proportional(13.0),
            p.muted,
            text_rect.width(),
        );
        let close = ui.interact(
            close_rect,
            ui.id().with(("composer-bar-close", title)),
            egui::Sense::click(),
        );
        icons::paint_icon_button_glyph(
            ui,
            &close,
            close_rect,
            Icon::Close,
            p.cancel_fg,
            p.cancel_over,
            p.menu_hover,
            false,
            16.0,
        );
        // Separador sob a barra.
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0_f32, p.separator),
        );
        (text_resp.clicked(), close.clicked())
    }

    /// Modal de denúncia: mensagem segue as etapas do servidor
    /// (motivos → comentário opcional → confirmação); chat usa os
    /// motivos oficiais + comentário + botão explícito. Sucesso
    /// só aparece quando o core confirma (`Event::Reported`).
    fn ui_report_modal(&mut self, ctx: &egui::Context, p: Palette) {
        let Some(mut dialog) = self.report_dialog.take() else {
            return;
        };
        enum Action {
            None,
            Close,
            Choose(Vec<u8>),
            SendComment(Vec<u8>),
            SendPeer(ReportReasonKind),
            Retry,
        }
        let mut action = Action::None;
        let is_message = dialog.message_ids.is_some();
        let veil = widgets::show_modal(ctx, p, "report", false, |ui| {
            if widgets::modal_header(
                ui,
                p,
                if is_message {
                    "Denunciar mensagem"
                } else {
                    "Denunciar chat"
                },
            ) {
                action = Action::Close;
            }
            widgets::modal_body(ui, |ui| {
                if self.demo {
                    ui.label(
                        RichText::new("Modo demo: nenhuma denúncia é enviada ao Telegram.")
                            .color(p.muted)
                            .size(14.0),
                    );
                    return;
                }
                if let Some(error) = &dialog.error {
                    ui.label(RichText::new(error).color(p.danger).size(13.0));
                    ui.add_space(8.0);
                }
                match &mut dialog.stage {
                    ReportStage::Loading => {
                        ui.horizontal(|ui| {
                            widgets::radial_loader(ui, p, 18.0);
                            ui.label(
                                RichText::new("Carregando motivos oficiais…")
                                    .color(p.muted)
                                    .size(14.0),
                            );
                        });
                    }
                    ReportStage::Choose { title, options } => {
                        ui.label(RichText::new(title.clone()).color(p.text).size(14.0));
                        ui.add_space(8.0);
                        for option in options.iter() {
                            if widgets::menu_item(ui, p, Icon::Shield, &option.text, false)
                                .clicked()
                                && !dialog.busy
                            {
                                action = Action::Choose(option.option.clone());
                            }
                        }
                    }
                    ReportStage::Comment { option, optional } => {
                        ui.label(
                            RichText::new(if *optional {
                                "Adicione um comentário (opcional):"
                            } else {
                                "Descreva o problema:"
                            })
                            .color(p.text)
                            .size(14.0),
                        );
                        ui.add_space(8.0);
                        widgets::text_field_underline(
                            ui,
                            p,
                            &mut dialog.comment,
                            "Comentário",
                            false,
                        );
                        let _ = option;
                    }
                    ReportStage::PeerReason { selected } => {
                        ui.label(
                            RichText::new("Por que você está denunciando este chat?")
                                .color(p.text)
                                .size(14.0),
                        );
                        ui.add_space(8.0);
                        for reason in ReportReasonKind::all() {
                            let reason = *reason;
                            if widgets::radio(ui, p, *selected == Some(reason), reason.label())
                                .clicked()
                            {
                                *selected = Some(reason);
                            }
                        }
                        ui.add_space(8.0);
                        widgets::text_field_underline(
                            ui,
                            p,
                            &mut dialog.comment,
                            "Comentário (opcional)",
                            false,
                        );
                    }
                }
                if dialog.busy && !matches!(dialog.stage, ReportStage::Loading) {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Enviando…").color(p.muted).size(13.0));
                }
            });
            widgets::modal_buttons(ui, |ui| {
                let (label, enabled, primary) = if self.demo {
                    ("Fechar", true, false)
                } else {
                    match &dialog.stage {
                        ReportStage::Loading => ("Tentar de novo", dialog.error.is_some(), false),
                        ReportStage::Choose { .. } => ("Cancelar", true, false),
                        ReportStage::Comment { optional, .. } => (
                            "Enviar denúncia",
                            !dialog.busy && (*optional || !dialog.comment.trim().is_empty()),
                            true,
                        ),
                        ReportStage::PeerReason { selected } => {
                            ("Denunciar", !dialog.busy && selected.is_some(), true)
                        }
                    }
                };
                if widgets::tg_button(
                    ui,
                    p,
                    if primary {
                        widgets::ButtonKind::Danger
                    } else {
                        widgets::ButtonKind::Secondary
                    },
                    label,
                    enabled,
                )
                .clicked()
                {
                    action = if self.demo {
                        Action::Close
                    } else {
                        match &dialog.stage {
                            ReportStage::Loading => Action::Retry,
                            ReportStage::Choose { .. } => Action::Close,
                            ReportStage::Comment { option, .. } => {
                                Action::SendComment(option.clone())
                            }
                            ReportStage::PeerReason { selected } => match selected {
                                Some(reason) => Action::SendPeer(*reason),
                                None => Action::None,
                            },
                        }
                    };
                }
                if primary {
                    ui.add_space(8.0);
                    if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "Cancelar", true)
                        .clicked()
                    {
                        action = Action::Close;
                    }
                }
            });
        });
        if veil {
            action = Action::Close;
        }
        match action {
            Action::Close => {}
            Action::None => self.report_dialog = Some(dialog),
            Action::Retry => {
                dialog.busy = true;
                dialog.error = None;
                if let Some(message_ids) = dialog.message_ids.clone() {
                    self.service.send(Command::ReportMessage {
                        chat_id: dialog.chat_id.clone(),
                        message_ids,
                        option: Vec::new(),
                        message: String::new(),
                    });
                }
                self.report_dialog = Some(dialog);
            }
            Action::Choose(option) => {
                dialog.busy = true;
                dialog.error = None;
                if let Some(message_ids) = dialog.message_ids.clone() {
                    self.service.send(Command::ReportMessage {
                        chat_id: dialog.chat_id.clone(),
                        message_ids,
                        option,
                        message: String::new(),
                    });
                }
                self.report_dialog = Some(dialog);
            }
            Action::SendComment(option) => {
                dialog.busy = true;
                dialog.error = None;
                if let Some(message_ids) = dialog.message_ids.clone() {
                    self.service.send(Command::ReportMessage {
                        chat_id: dialog.chat_id.clone(),
                        message_ids,
                        option,
                        message: dialog.comment.clone(),
                    });
                }
                self.report_dialog = Some(dialog);
            }
            Action::SendPeer(reason) => {
                dialog.busy = true;
                dialog.error = None;
                self.service.send(Command::ReportPeer {
                    chat_id: dialog.chat_id.clone(),
                    reason,
                    message: dialog.comment.clone(),
                });
                self.report_dialog = Some(dialog);
            }
        }
    }

    fn ui_composer(
        &mut self,
        ui: &mut egui::Ui,
        chat_id: &str,
        chat: Option<&ChatSummary>,
        p: Palette,
    ) {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        // Responder a Fulano (autor da mensagem original).
        if let Some((reply_id, preview)) = self.reply_to.clone() {
            let author = self
                .histories
                .get(chat_id)
                .and_then(|h| h.iter().find(|m| m.id == reply_id))
                .map(|m| {
                    if m.outgoing {
                        "Você".to_string()
                    } else {
                        m.sender
                            .clone()
                            .unwrap_or_else(|| chat.map(|c| c.name.clone()).unwrap_or_default())
                    }
                })
                .unwrap_or_else(|| chat.map(|c| c.name.clone()).unwrap_or_default());
            let title = if author.is_empty() {
                "Responder".to_string()
            } else {
                format!("Responder a {author}")
            };
            // Thumb da citada: cache > embutida da mídia > download.
            let cited = self
                .histories
                .get(chat_id)
                .and_then(|h| h.iter().find(|m| m.id == reply_id))
                .cloned();
            let visual = cited.as_ref().is_some_and(|m| {
                m.media.as_ref().is_some_and(|media| {
                    matches!(
                        media.kind,
                        MediaKind::Photo
                            | MediaKind::Video
                            | MediaKind::Gif
                            | MediaKind::Sticker
                            | MediaKind::Document
                    )
                }) || matches!(
                    m.media_label.as_deref(),
                    Some("foto" | "documento" | "sticker" | "mídia")
                )
            }) || matches!(
                preview.as_str(),
                "[foto]" | "[documento]" | "[sticker]" | "[mídia]"
            );
            let key = (chat_id.to_string(), reply_id);
            let thumb_bytes = self.reply_thumb_cache.get(&key).cloned().or_else(|| {
                cited
                    .as_ref()
                    .and_then(|m| m.media.as_ref())
                    .and_then(|media| media.thumbnail.clone())
            });
            let thumb = match thumb_bytes {
                Some(bytes) => Some(ComposerThumb::Bytes {
                    key: format!("{chat_id}:{reply_id}"),
                    bytes,
                }),
                None if visual && !self.reply_thumb_failed.contains(&key) => {
                    self.ensure_reply_thumb(chat_id, reply_id);
                    Some(ComposerThumb::Loading)
                }
                None => None,
            };
            let (jump, close) = self.ui_composer_bar(ui, p, Icon::Reply, &title, &preview, thumb);
            if jump {
                self.jump_to_message(reply_id);
            }
            if close {
                self.reply_to = None;
                self.reply_cursor = None;
            }
        }
        // Editar com preview do texto original.
        if let Some(edit_id) = self.editing {
            let preview = self
                .histories
                .get(chat_id)
                .and_then(|h| h.iter().find(|m| m.id == edit_id))
                .map(|m| {
                    if m.text.is_empty() {
                        m.media_label.clone().unwrap_or_default()
                    } else {
                        m.text.clone()
                    }
                })
                .unwrap_or_else(|| self.composer.clone());
            let (_, close) =
                self.ui_composer_bar(ui, p, Icon::Edit, "Editando mensagem", &preview, None);
            if close {
                self.editing = None;
                self.composer = self.drafts.get(chat_id).cloned().unwrap_or_default();
            }
        }
        // Barra de link (Ctrl+K sobre a seleção).
        if self.show_link_bar {
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(egui::Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.set_height(35.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::hover());
                        Icon::Link.draw(ui.painter(), icon_rect, p.accent);
                        let w = (ui.available_width() - 150.0).max(140.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(w, 35.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                widgets::search_pill(ui, p, &mut self.link_url, "https://…");
                            },
                        );
                        if widgets::button_secondary(ui, p, "Aplicar").clicked()
                            && !self.link_url.trim().is_empty()
                        {
                            let url = self.link_url.trim().to_string();
                            self.apply_formatting(EntityKind::TextUrl, Some(url));
                            self.link_url.clear();
                            self.show_link_bar = false;
                            self.focus_composer = true;
                        }
                        if icons::icon_button(ui, Icon::Close, 36.0, p.cancel_fg, p.menu_hover)
                            .clicked()
                        {
                            self.show_link_bar = false;
                        }
                    });
                });
        }
        // Reply keyboard do bot (última mensagem com markup reply).
        let reply_kb = self.histories.get(chat_id).and_then(|h| {
            h.iter().rev().find_map(|m| {
                m.reply_markup
                    .as_ref()
                    .filter(|mk| !mk.inline && !mk.hidden)
                    .cloned()
            })
        });
        if let Some(markup) = reply_kb {
            for row in &markup.rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 0.0);
                    ui.add_space(5.0);
                    let cell = (ui.available_width() - 5.0) / row.len().max(1) as f32 - 5.0;
                    for button in row {
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(cell, 36.0), egui::Sense::click());
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(6),
                            if resp.is_pointer_button_down_on() {
                                p.bot_kb_down
                            } else {
                                p.bot_kb_bg
                            },
                        );
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            &button.text,
                            theme::semibold(13.0),
                            p.text,
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            self.composer = button.text.clone();
                            self.send_composer();
                        }
                    }
                });
                ui.add_space(5.0);
            }
        }
        if self.show_attach {
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(egui::Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.set_height(35.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::hover());
                        Icon::Attach.draw(ui.painter(), icon_rect, p.accent);
                        let w = (ui.available_width() - 190.0).max(140.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(w, 35.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                widgets::search_pill(
                                    ui,
                                    p,
                                    &mut self.attach_path,
                                    "/home/voce/foto.jpg (ou arraste p/ a janela)",
                                );
                            },
                        );
                        let mut as_file = self.attach_as_file;
                        if widgets::checkbox_round(ui, p, &mut as_file, "como arquivo").changed() {
                            self.attach_as_file = as_file;
                        }
                        if icons::icon_button(ui, Icon::Close, 36.0, p.cancel_fg, p.menu_hover)
                            .clicked()
                        {
                            self.show_attach = false;
                        }
                    });
                });
        }
        // ↑ com composer vazio edita a última própria.
        if self.composer_focused
            && self.composer.is_empty()
            && self.editing.is_none()
            && ui.input(|i| i.key_pressed(egui::Key::ArrowUp))
        {
            if let Some(last) = self
                .histories
                .get(chat_id)
                .and_then(|h| h.iter().rev().find(|m| m.outgoing).cloned())
            {
                self.reply_to = None;
                self.editing = Some(last.id);
                self.composer = last.text;
                self.focus_composer = true;
            }
        }
        // Gravação de voz substitui a linha do composer (h46):
        // ponto vermelho pulsante + timer, waveform flexível,
        // dica elidida, travar/excluir/enviar 46 à direita.
        self.voice_recorder.poll();
        if self.voice_recorder.is_recording() {
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), theme::metrics::COMPOSER),
                egui::Sense::hover(),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            let ui = &mut child;
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(16.0);
            let t = ui.input(|i| i.time);
            let alpha = 0.4 + 0.6 * ((t * 3.0).sin() * 0.5 + 0.5) as f32;
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(dot.center(), 6.0, p.danger.gamma_multiply(alpha));
            ui.add_space(6.0);
            ui.add_sized(
                [44.0, 20.0],
                egui::Label::new(
                    RichText::new(duration_label(self.voice_recorder.elapsed_secs()))
                        .color(p.text)
                        .size(13.0),
                ),
            );
            let levels: Vec<f32> = self
                .voice_recorder
                .preview_waveform()
                .iter()
                .map(|b| f32::from(*b) / 31.0)
                .collect();
            // Waveform ocupa o meio; dica só se sobrar espaço.
            let wave_w = (ui.available_width() - 46.0 * 3.0 - 12.0).clamp(80.0, 420.0);
            let (wave, _) = ui.allocate_exact_size(Vec2::new(wave_w, 24.0), egui::Sense::hover());
            widgets::paint_waveform(ui.painter(), wave, p, &levels, 1.0, true);
            if ui.available_width() > 260.0 {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(if self.voice_locked {
                        "gravando (travado)"
                    } else {
                        "solte p/ enviar · deslize p/ cancelar"
                    })
                    .color(p.sub_text)
                    .size(13.0),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if icons::icon_button_sized(
                    ui,
                    Icon::Send,
                    Vec2::splat(46.0),
                    p.accent,
                    p.accent,
                    p.menu_hover,
                    false,
                )
                .on_hover_text("Enviar voz")
                .clicked()
                {
                    self.finish_voice(chat_id, true);
                }
                if icons::icon_button_sized(
                    ui,
                    Icon::Trash,
                    Vec2::splat(46.0),
                    p.danger,
                    p.danger,
                    p.menu_hover,
                    false,
                )
                .on_hover_text("Cancelar")
                .clicked()
                {
                    self.finish_voice(chat_id, false);
                }
                if !self.voice_locked
                    && icons::icon_button_sized(
                        ui,
                        Icon::Lock,
                        Vec2::splat(46.0),
                        p.icon_fg,
                        p.icon_fg_over,
                        p.menu_hover,
                        false,
                    )
                    .on_hover_text("Travar gravação")
                    .clicked()
                {
                    self.voice_locked = true;
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(80));
            return;
        }

        // Faixa do composer: h46, campo sem caixa crescendo até
        // 224 com scroll interno, botões 46 no rodapé da faixa.
        ui.with_layout(Layout::left_to_right(Align::Max), |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            // Emoji (popup flutuante) à esquerda, como o oficial.
            let emoji_resp = icons::icon_button_sized(
                ui,
                Icon::Emoji,
                Vec2::splat(theme::metrics::COMPOSER_BUTTON),
                if self.show_stickers {
                    p.accent
                } else {
                    p.icon_fg
                },
                if self.show_stickers {
                    p.accent
                } else {
                    p.icon_fg_over
                },
                p.menu_hover,
                self.show_stickers,
            )
            .on_hover_text("Emoji, stickers e GIFs");
            self.emoji_button_rect = Some(emoji_resp.rect);
            if emoji_resp.clicked() {
                self.show_stickers = !self.show_stickers;
                if self.show_stickers && self.stickers.is_empty() && !self.demo {
                    self.stickers_requested = true;
                    self.service.send(Command::LoadRecentStickers);
                }
            }
            let width = (ui.available_width() - 46.0 - 46.0).max(80.0);
            // Hint de bot vem do teclado da última mensagem (não
            // varrer o histórico inteiro a cada frame/digitação).
            let hint = chat
                .and_then(|c| {
                    self.histories
                        .get(chat_id)
                        .and_then(|h| h.last())
                        .and_then(|m| {
                            m.reply_markup
                                .as_ref()
                                .and_then(|mk| mk.placeholder.clone())
                        })
                        .or_else(|| c.is_bot.then(|| "Mensagem".to_string()))
                })
                .unwrap_or_else(|| "Escrever mensagem…".into());
            // Placeholder esmaece p/ placeholderFgActive em 100ms
            // ao focar (historyComposeField.duration).
            let placeholder_t = ui.ctx().animate_bool_with_time(
                egui::Id::new("composer-placeholder"),
                self.composer_focused,
                theme::anim_duration(ui.ctx(), theme::anim::PLACEHOLDER),
            );
            let placeholder_color =
                widgets::mix(p.placeholder, p.placeholder_active, placeholder_t);
            // Linhas estimadas (quebra por largura) p/ o campo
            // crescer; o teto de 224 + scroll segura textos longos.
            let chars_per_line = ((width - 14.0) / 6.5).max(10.0) as usize;
            let rows: usize = self
                .composer
                .split('\n')
                .map(|line| (line.chars().count() / chars_per_line.max(1)) + 1)
                .sum::<usize>()
                .clamp(1, 16);
            let field_h = (rows as f32 * 18.0 + 28.0).clamp(46.0, 224.0);
            let output = egui::ScrollArea::vertical()
                .id_salt("composer-scroll")
                .max_height(field_h)
                .min_scrolled_height(field_h)
                .max_width(width)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let output = egui::TextEdit::multiline(&mut self.composer)
                        .frame(false)
                        .margin(egui::Margin::symmetric(7, 14))
                        .min_size(Vec2::new(width, field_h))
                        .hint_text(RichText::new(hint).color(placeholder_color).size(13.0))
                        .font(theme::text_base())
                        .text_color(p.text)
                        .desired_rows(rows)
                        .desired_width(width)
                        .show(ui);
                    // Emoji colorido por cima do glifo mono do
                    // campo (cursor/seleção seguem do TextEdit).
                    color_emoji::paint_composer_overlay(ui, &output, 13.0, p.panel);
                    output
                })
                .inner;
            let resp = output.response;
            self.composer_focused = resp.has_focus();
            if let Some(range) = output.cursor_range {
                self.composer_sel = Some((range.primary.index, range.secondary.index));
            }
            if self.focus_composer {
                self.focus_composer = false;
                resp.request_focus();
            }
            if resp.changed() {
                // Typing p/ o outro lado (máx. a cada ~4s) + draft sync.
                if !self.composer.trim().is_empty() && !self.demo {
                    let due = self
                        .last_typing_sent
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(4));
                    if due {
                        self.last_typing_sent = Some(Instant::now());
                        self.service.send(Command::Typing {
                            chat_id: chat_id.to_string(),
                        });
                    }
                }
                self.draft_sync_at = Some(Instant::now());
                self.drafts
                    .insert(chat_id.to_string(), self.composer.clone());
            }
            // Anexo: clipe sem moldura, menu abre p/ cima.
            let (attach_rect, attach_resp) = ui.allocate_exact_size(
                Vec2::splat(theme::metrics::COMPOSER_BUTTON),
                egui::Sense::click(),
            );
            icons::paint_icon_button(
                ui,
                &attach_resp,
                attach_rect,
                Icon::Attach,
                p.icon_fg,
                p.icon_fg_over,
                p.menu_hover,
                false,
            );
            let attach_resp = attach_resp.on_hover_text("Anexar");
            let attach_labels = [
                "Foto ou vídeo",
                "Arquivo",
                "Áudio",
                "Localização",
                "Contato",
                "Enquete",
            ];
            let attach_width = attach_labels
                .iter()
                .map(|label| {
                    widgets::measure_text(ui.painter(), label, egui::FontId::proportional(13.0))
                })
                .fold(0.0_f32, f32::max)
                + 64.0;
            egui::Popup::menu(&attach_resp)
                .align(egui::RectAlign::TOP_END)
                .frame(theme::menu_frame(p))
                .width(attach_width)
                .show(|ui| {
                    ui.set_width(attach_width);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    if widgets::menu_item(ui, p, Icon::Image, "Foto ou vídeo", false).clicked() {
                        self.show_attach = true;
                        self.attach_as_file = false;
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::File, "Arquivo", false).clicked() {
                        self.show_attach = true;
                        self.attach_as_file = true;
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::VoiceWave, "Áudio", false).clicked() {
                        self.show_attach = true;
                        self.attach_as_file = false;
                        ui.close();
                    }
                    widgets::menu_separator(ui, p);
                    if widgets::menu_item(ui, p, Icon::Location, "Localização", false).clicked() {
                        self.toast("Localização em breve");
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::ContactCard, "Contato", false).clicked() {
                        self.show_contacts = true;
                        if self.contacts.is_empty() {
                            self.send_ext(ExtendedCommand::LoadContacts);
                        }
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::Poll, "Enquete", false).clicked() {
                        self.surface.open = true;
                        ui.close();
                    }
                });
            let enter = resp.has_focus()
                && ui.input(|i| {
                    i.key_pressed(egui::Key::Enter)
                        && if self.settings.enter_sends {
                            !i.modifiers.shift
                        } else {
                            i.modifiers.command
                        }
                });
            let has_text = !self.composer.trim().is_empty()
                || (self.show_attach && !self.attach_path.trim().is_empty());
            // Transição mic↔enviar em 120ms (historyRecordVoiceDuration).
            let send_t = ui.ctx().animate_bool_with_time(
                egui::Id::new("composer-send-mic"),
                self.editing.is_some() || has_text,
                if self.settings.animations {
                    theme::anim::MICRO
                } else {
                    0.0
                },
            );
            if self.editing.is_some() || has_text {
                ui.set_opacity(interaction::ease_out_cubic(send_t).max(0.01));
                let send_resp = icons::icon_button_sized(
                    ui,
                    if self.editing.is_some() {
                        Icon::Check
                    } else {
                        Icon::Send
                    },
                    Vec2::splat(theme::metrics::COMPOSER_BUTTON),
                    p.accent,
                    p.accent,
                    p.menu_hover,
                    false,
                )
                .on_hover_text(if self.editing.is_some() {
                    "Salvar"
                } else {
                    "Enviar (botão direito: silencioso/agendar)"
                });
                // Menu do enviar: silencioso / agendar.
                let mut schedule: Option<Option<i64>> = None;
                let mut silent_send = false;
                send_resp.context_menu(|ui| {
                    ui.set_min_width(230.0);
                    if widgets::menu_item(ui, p, Icon::Mute, "Enviar sem som", false).clicked() {
                        silent_send = true;
                        ui.close();
                    }
                    let now = jiff::Timestamp::now().as_second();
                    if widgets::menu_item(ui, p, Icon::Clock, "Agendar p/ daqui a 1 hora", false)
                        .clicked()
                    {
                        schedule = Some(Some(now + 3600));
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::Calendar, "Agendar p/ amanhã", false)
                        .clicked()
                    {
                        schedule = Some(Some(now + 86_400));
                        ui.close();
                    }
                    if widgets::menu_item(ui, p, Icon::Bell, "Enviar quando online", false)
                        .clicked()
                    {
                        schedule = Some(None);
                        ui.close();
                    }
                });
                if silent_send {
                    self.silent_next = true;
                    self.send_composer();
                    self.focus_composer = true;
                } else if let Some(when) = schedule {
                    self.schedule_composer(chat_id, when);
                } else if send_resp.clicked() || enter {
                    self.send_composer();
                    self.focus_composer = true;
                }
                ui.set_opacity(1.0);
            } else {
                ui.set_opacity(interaction::ease_out_cubic(1.0 - send_t).max(0.01));
                // Mic: segurar grava, soltar envia.
                let mic_resp = icons::icon_button_sized(
                    ui,
                    Icon::Microphone,
                    Vec2::splat(theme::metrics::COMPOSER_BUTTON),
                    p.icon_fg,
                    p.icon_fg_over,
                    p.menu_hover,
                    false,
                )
                .on_hover_text("Segure para gravar voz");
                if mic_resp.is_pointer_button_down_on() && self.voice_hold.is_none() {
                    self.voice_hold = Some(Instant::now());
                    self.voice_locked = false;
                    if let Err(err) = self.voice_recorder.start() {
                        self.toast(format!("Microfone: {err}"));
                        self.voice_hold = None;
                    }
                }
                if self.voice_hold.is_some()
                    && !ui.input(|i| i.pointer.primary_down())
                    && !self.voice_locked
                {
                    self.voice_hold = None;
                    self.finish_voice(chat_id, true);
                }
                ui.set_opacity(1.0);
            }
        });
        self.ui_emoji_popup(ui, p);
        // Draft sync com debounce de 2s.
        if let Some(at) = self.draft_sync_at {
            if at.elapsed() >= Duration::from_secs(2) {
                self.draft_sync_at = None;
                if !self.demo && self.editing.is_none() {
                    save_drafts(&self.drafts);
                    self.send_ext(ExtendedCommand::SaveDraft {
                        chat_id: chat_id.to_string(),
                        text: self.composer.clone(),
                        entities: self.composer_entities.clone(),
                        reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
                        no_webpage: false,
                    });
                }
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    fn schedule_composer(&mut self, chat_id: &str, when: Option<i64>) {
        let text = self.composer.trim().to_string();
        if text.is_empty() {
            return;
        }
        if when.is_none() {
            self.toast("Enviar quando online em breve");
            return;
        }
        self.composer.clear();
        self.composer_entities.clear();
        self.clear_draft(chat_id);
        if self.demo {
            self.toast("Mensagem agendada");
        } else {
            self.service
                .send(Command::Surface(SurfaceCommand::SendScheduled {
                    chat_id: chat_id.to_string(),
                    text,
                    schedule_date: when,
                    silent: false,
                }));
            self.toast("Mensagem agendada");
        }
        self.focus_composer = true;
    }

    fn finish_voice(&mut self, chat_id: &str, send: bool) {
        self.voice_locked = false;
        if !send {
            self.voice_recorder.cancel();
            return;
        }
        match self.voice_recorder.stop() {
            Ok(Some(recorded)) => {
                if self.demo {
                    self.toast("Mensagem de voz gravada");
                } else {
                    self.send_ext(ExtendedCommand::SendMediaBytes {
                        chat_id: chat_id.to_string(),
                        kind: SendMediaKind::Voice,
                        file_name: "voice.ogg".into(),
                        mime_type: Some("audio/ogg".into()),
                        bytes: recorded.ogg_opus,
                        caption: String::new(),
                        caption_entities: Vec::new(),
                        duration_secs: Some(recorded.duration_secs),
                        width: None,
                        height: None,
                        waveform: Some(recorded.waveform),
                        spoiler: false,
                        reply_to: self.reply_to.as_ref().map(|(id, _)| *id),
                    });
                    self.reply_to = None;
                }
            }
            Ok(None) => self.toast("Segure o microfone para gravar"),
            Err(err) => self.toast(format!("Voz: {err}")),
        }
    }

    /// Popup flutuante de emoji/stickers/GIF (~345) ancorado acima
    /// do botão emoji do composer, sem empurrar o histórico:
    /// sombra, raio 8, abas de texto com sublinhado accent (sem
    /// pill), busca pill full-width, categorias cinza, grade de
    /// emoji coloridos (color_emoji) com busca por nome pt/en e
    /// inserção no cursor do composer.
    fn ui_emoji_popup(&mut self, ui: &mut egui::Ui, p: Palette) {
        // Painel abre em 200ms / fecha esmaecendo (defaultPanelAnimation).
        let open_t = ui.ctx().animate_bool_with_time(
            egui::Id::new("emoji-popup-open"),
            self.show_stickers,
            if self.settings.animations {
                theme::anim::MENU_OPEN
            } else {
                0.0
            },
        );
        if open_t <= 0.0 {
            return;
        }
        let (panel_opacity, panel_sx, panel_sy) = interaction::menu_panel(open_t);
        let Some(button) = self.emoji_button_rect else {
            return;
        };
        let screen = ui.ctx().content_rect();
        let width = 345.0_f32.min(screen.width() - 16.0) * panel_sx;
        let height = 392.0_f32.min(screen.height() - 70.0) * panel_sy;
        let x = button.left().clamp(
            screen.left() + 8.0,
            (screen.right() - width - 8.0).max(screen.left() + 8.0),
        );
        let y = (button.top() - height - 8.0).max(screen.top() + 8.0);
        let panel = egui::Rect::from_min_size(egui::pos2(x, y), Vec2::new(width, height));
        // Clique fora fecha (o botão emoji alterna por conta própria).
        if self.show_stickers && ui.input(|i| i.pointer.primary_clicked()) {
            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                if !panel.contains(pos) && !button.contains(pos) {
                    self.show_stickers = false;
                    return;
                }
            }
        }
        egui::Area::new(egui::Id::new("emoji-popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(panel.min)
            .show(ui.ctx(), |ui| {
                ui.set_opacity(panel_opacity);
                egui::Frame::new()
                    .fill(p.emoji_pan_bg)
                    .corner_radius(CornerRadius::same(8))
                    .shadow(egui::Shadow {
                        offset: [0, 2],
                        blur: 14,
                        spread: 1,
                        color: Color32::from_black_alpha(96),
                    })
                    .inner_margin(egui::Margin::ZERO)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.set_height(height);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        self.ui_emoji_panel(ui, p, width, height);
                    });
            });
    }

    fn ui_emoji_panel(&mut self, ui: &mut egui::Ui, p: Palette, width: f32, height: f32) {
        // Abas de texto sublinhadas (sem pill), faixa ~44.
        ui.add_space(13.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(14.0);
            for (tab, label) in [
                (PanelTab::Emoji, "Emoji"),
                (PanelTab::Stickers, "Stickers"),
                (PanelTab::Gif, "GIFs"),
            ] {
                let active = self.panel_tab == tab;
                let resp = ui.add(
                    egui::Label::new(
                        RichText::new(label)
                            .font(theme::semibold(13.0))
                            .color(if active { p.accent_text } else { p.muted }),
                    )
                    .sense(egui::Sense::click()),
                );
                if active {
                    ui.painter().hline(
                        resp.rect.x_range(),
                        resp.rect.bottom() + 8.0,
                        egui::Stroke::new(2.0_f32, p.accent),
                    );
                }
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    self.panel_tab = tab;
                }
                ui.add_space(22.0);
            }
        });
        ui.add_space(11.0);
        widgets::menu_separator(ui, p);
        ui.add_space(10.0);
        // Busca pill full-width (emoji e GIF).
        match self.panel_tab {
            PanelTab::Emoji => {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - 20.0, 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            widgets::search_pill(ui, p, &mut self.emoji_search, "Buscar emoji");
                        },
                    );
                });
                ui.add_space(8.0);
            }
            PanelTab::Gif => {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - 20.0, 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            widgets::search_pill(ui, p, &mut self.gif_search, "Buscar GIFs");
                        },
                    );
                });
                ui.add_space(8.0);
            }
            PanelTab::Stickers => {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - 20.0, 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            widgets::search_pill(ui, p, &mut self.emoji_search, "Buscar stickers");
                        },
                    );
                });
                ui.add_space(8.0);
            }
        }
        let body_h = (height - ui.cursor().min.y + ui.max_rect().top()).max(120.0);
        match self.panel_tab {
            PanelTab::Emoji => {
                // Categorias: faixa `emojiPanCategories`, ícones
                // cinza, ativa só em accent (sem sublinhado).
                let cat_rect = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(width, 34.0));
                ui.painter()
                    .rect_filled(cat_rect, CornerRadius::ZERO, p.emoji_pan_categories);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.add_space(8.0);
                    let cell = (width - 16.0) / EMOJI_CATEGORIES.len() as f32;
                    for (i, (label, _)) in EMOJI_CATEGORIES.iter().enumerate() {
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(cell, 34.0), egui::Sense::click());
                        let active = self.emoji_category == i && self.emoji_search.is_empty();
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            emoji_display(label),
                            egui::FontId::proportional(18.0),
                            if active {
                                p.emoji_icon_active
                            } else {
                                p.emoji_icon_fg
                            },
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            self.emoji_category = i;
                            self.emoji_search.clear();
                        }
                    }
                });
                let query = normalize_search(&self.emoji_search);
                let mut picked: Option<String> = None;
                let output = egui::ScrollArea::vertical()
                    .id_salt("emoji-grid")
                    .max_height(body_h - 34.0)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let cell = (width - 20.0) / 8.0;
                        let grid =
                            |ui: &mut egui::Ui, emojis: &[String], picked: &mut Option<String>| {
                                for row in emojis.chunks(8) {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                                        ui.add_space(10.0);
                                        for emoji in row {
                                            let (rect, resp) = ui.allocate_exact_size(
                                                Vec2::splat(cell),
                                                egui::Sense::click(),
                                            );
                                            if resp.hovered() {
                                                ui.painter().rect_filled(
                                                    rect.shrink(2.0),
                                                    CornerRadius::same(6),
                                                    p.menu_hover,
                                                );
                                            }
                                            let emoji_rect = egui::Rect::from_center_size(
                                                rect.center(),
                                                Vec2::splat(28.0),
                                            );
                                            if !color_emoji::paint_in(ui, emoji_rect, emoji) {
                                                ui.painter().text(
                                                    rect.center(),
                                                    egui::Align2::CENTER_CENTER,
                                                    emoji_display(emoji),
                                                    egui::FontId::proportional(24.0),
                                                    p.text,
                                                );
                                            }
                                            if resp.clicked() {
                                                *picked = Some(emoji.clone());
                                            }
                                        }
                                    });
                                }
                            };
                        if query.is_empty() {
                            if !self.recent_emojis.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.add_space(12.0);
                                    ui.label(
                                        RichText::new("Recentes")
                                            .font(theme::semibold(13.0))
                                            .color(p.emoji_header_fg),
                                    );
                                });
                                ui.add_space(6.0);
                                let recents = self.recent_emojis.clone();
                                grid(ui, &recents, &mut picked);
                                ui.add_space(8.0);
                            }
                            let (_, emojis) = EMOJI_CATEGORIES
                                [self.emoji_category.min(EMOJI_CATEGORIES.len() - 1)];
                            let list: Vec<String> = emojis.iter().map(|e| e.to_string()).collect();
                            grid(ui, &list, &mut picked);
                        } else {
                            // Busca por nome (pt/en) em todas as categorias.
                            let mut seen: Vec<String> = Vec::new();
                            for (_, emojis) in EMOJI_CATEGORIES {
                                for emoji in emojis {
                                    if emoji_matches_query(emoji, &query)
                                        && !seen.iter().any(|e| e == emoji)
                                    {
                                        seen.push(emoji.to_string());
                                    }
                                }
                            }
                            if seen.is_empty() {
                                ui.vertical_centered(|ui| {
                                    ui.add_space(36.0);
                                    ui.label(
                                        RichText::new("Nenhum emoji encontrado")
                                            .color(p.muted)
                                            .size(13.0),
                                    );
                                });
                            } else {
                                grid(ui, &seen, &mut picked);
                            }
                        }
                        ui.add_space(10.0);
                    });
                widgets::paint_scrollbar_for(ui, &output, p, false);
                if let Some(emoji) = picked {
                    // Insere no cursor do composer (não só no fim).
                    let cursor = self
                        .composer_sel
                        .map(|(primary, _)| primary)
                        .unwrap_or_else(|| self.composer.chars().count());
                    let byte = self
                        .composer
                        .char_indices()
                        .nth(cursor)
                        .map(|(b, _)| b)
                        .unwrap_or(self.composer.len());
                    self.composer.insert_str(byte, &emoji);
                    let next = cursor + emoji.chars().count();
                    self.composer_sel = Some((next, next));
                    self.recent_emojis.retain(|e| e != &emoji);
                    self.recent_emojis.insert(0, emoji);
                    self.recent_emojis.truncate(24);
                    self.focus_composer = true;
                }
            }
            PanelTab::Stickers => {
                if self.stickers.is_empty() && !self.stickers_requested && !self.demo {
                    self.stickers_requested = true;
                    self.service.send(Command::LoadRecentStickers);
                }
                let output = egui::ScrollArea::vertical()
                    .id_salt("sticker-grid")
                    .max_height(body_h)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        if self.stickers.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(48.0);
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(48.0), egui::Sense::hover());
                                Icon::Sticker.draw(ui.painter(), rect, p.emoji_icon_fg);
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("Nenhum sticker recente")
                                        .color(p.muted)
                                        .size(13.0),
                                );
                            });
                        }
                        let cell = (width - 20.0) / 4.0;
                        let query = normalize_search(&self.emoji_search);
                        let stickers: Vec<_> = self
                            .stickers
                            .iter()
                            .filter(|st| query.is_empty() || emoji_matches_query(&st.emoji, &query))
                            .cloned()
                            .collect();
                        for row in stickers.chunks(4) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                ui.add_space(10.0);
                                for sticker in row {
                                    self.ensure_sticker(&sticker.id);
                                    let size = (cell - 8.0).max(48.0);
                                    let tex =
                                        self.sticker_player.texture(ui.ctx(), &sticker.id, size);
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::splat(cell),
                                        egui::Sense::click(),
                                    );
                                    if resp.hovered() {
                                        ui.painter().rect_filled(
                                            rect.shrink(2.0),
                                            CornerRadius::same(6),
                                            p.menu_hover,
                                        );
                                    }
                                    match tex {
                                        Some(tex) => {
                                            let img_rect = egui::Rect::from_center_size(
                                                rect.center(),
                                                Vec2::splat(size),
                                            );
                                            ui.painter().image(
                                                tex.id(),
                                                img_rect,
                                                egui::Rect::from_min_max(
                                                    egui::Pos2::ZERO,
                                                    egui::pos2(1.0, 1.0),
                                                ),
                                                Color32::WHITE,
                                            );
                                        }
                                        None => {
                                            let emoji_rect = egui::Rect::from_center_size(
                                                rect.center(),
                                                Vec2::splat(40.0),
                                            );
                                            if !color_emoji::paint_in(
                                                ui,
                                                emoji_rect,
                                                &sticker.emoji,
                                            ) {
                                                ui.painter().text(
                                                    rect.center(),
                                                    egui::Align2::CENTER_CENTER,
                                                    emoji_display(&sticker.emoji),
                                                    egui::FontId::proportional(34.0),
                                                    p.text,
                                                );
                                            }
                                        }
                                    }
                                    if resp.clicked() {
                                        self.send_sticker(sticker);
                                    }
                                }
                            });
                        }
                        ui.add_space(10.0);
                    });
                widgets::paint_scrollbar_for(ui, &output, p, false);
            }
            PanelTab::Gif => {
                self.ui_gif_panel(ui, p, width, body_h);
            }
        }
    }

    /// Painel de GIFs de verdade: busca no @gif oficial (debounce no
    /// estado do core), grade com thumbs em cache, paginação e envio
    /// por sendInlineBotResult (chega como animação/documento).
    fn ui_gif_panel(&mut self, ui: &mut egui::Ui, p: Palette, width: f32, body_h: f32) {
        let now_ms = self.gif_clock.elapsed().as_millis() as u64;
        self.gif_state.set_query(&self.gif_search.clone(), now_ms);
        let chat_id = self.selected.clone();
        if self.gif_chat_id != chat_id {
            // Resultados são do chat anterior: começa limpo (mantém
            // o texto da busca).
            self.gif_chat_id = chat_id.clone();
            self.gif_state = GifPanelState::new();
        }
        if !self.demo {
            if let Some(chat_id) = &chat_id {
                if self.gif_state.page.is_none()
                    && !self.gif_state.loading
                    && self.gif_state.error.is_none()
                {
                    let (_, query) = self.gif_state.search_now();
                    self.service
                        .send(Command::Surface(SurfaceCommand::InlineQuery {
                            chat_id: chat_id.clone(),
                            bot_username: gif_search::GIF_BOT_USERNAME.to_string(),
                            query,
                            offset: String::new(),
                        }));
                } else if let Some((_, query)) = self.gif_state.due_search(now_ms) {
                    self.service
                        .send(Command::Surface(SurfaceCommand::InlineQuery {
                            chat_id: chat_id.clone(),
                            bot_username: gif_search::GIF_BOT_USERNAME.to_string(),
                            query,
                            offset: String::new(),
                        }));
                }
            }
        }
        if self.gif_state.loading || self.gif_state.loading_more {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        let query_id = self.gif_state.page.as_ref().map(|page| page.query_id);
        let items = self.gif_state.items().to_vec();
        if !self.demo {
            if self.gif_textures.len() > 240 {
                self.gif_textures.clear();
            }
            if let Some(query_id) = query_id {
                for item in &items {
                    if self.gif_thumb_requested.len() >= 8 {
                        break;
                    }
                    let key = format!("{query_id}:{}", item.id);
                    if !self.gif_textures.contains_key(&key)
                        && !self.gif_thumb_requested.contains(&key)
                        && !self.gif_thumb_failed.contains(&key)
                    {
                        self.gif_thumb_requested.insert(key.clone());
                        self.service
                            .send(Command::Surface(SurfaceCommand::LoadGifThumb {
                                key,
                                thumb_url: item.thumb_url.clone(),
                                thumb_mime: item.thumb_mime.clone(),
                                query_id,
                                result_id: item.id.clone(),
                            }));
                    }
                }
            }
        }
        let output = egui::ScrollArea::vertical()
            .id_salt("gif-grid")
            .max_height(body_h)
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if chat_id.is_none() && !self.demo {
                    ui.vertical_centered(|ui| {
                        ui.add_space(48.0);
                        ui.label(
                            RichText::new("Abra uma conversa para enviar GIFs")
                                .color(p.muted)
                                .size(13.0),
                        );
                    });
                    return;
                }
                if let Some(error) = self.gif_state.error.clone() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(48.0), egui::Sense::hover());
                        Icon::Gif.draw(ui.painter(), rect, p.emoji_icon_fg);
                        ui.add_space(10.0);
                        ui.label(RichText::new(error).color(p.danger).size(13.0));
                        ui.add_space(10.0);
                        if widgets::button_secondary(ui, p, "Tentar de novo").clicked()
                            && !self.demo
                        {
                            if let Some(chat_id) = &chat_id {
                                let (_, query) = self.gif_state.search_now();
                                self.service
                                    .send(Command::Surface(SurfaceCommand::InlineQuery {
                                        chat_id: chat_id.clone(),
                                        bot_username: gif_search::GIF_BOT_USERNAME.to_string(),
                                        query,
                                        offset: String::new(),
                                    }));
                            }
                        }
                    });
                    return;
                }
                if items.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(52.0);
                        if self.gif_state.loading {
                            widgets::radial_loader(ui, p, 24.0);
                            ui.add_space(10.0);
                            ui.label(RichText::new("Buscando GIFs…").color(p.muted).size(13.0));
                        } else {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(48.0), egui::Sense::hover());
                            Icon::Gif.draw(ui.painter(), rect, p.emoji_icon_fg);
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(if self.gif_search.trim().is_empty() {
                                    "Busque GIFs para enviar".to_string()
                                } else {
                                    format!("Nenhum GIF para {:?}", self.gif_search.trim())
                                })
                                .color(p.muted)
                                .size(13.0),
                            );
                        }
                    });
                    return;
                }
                let cell_w = (width - 20.0) / 3.0;
                let cell_h = cell_w * 0.78;
                let mut picked: Option<String> = None;
                for row in items.chunks(3) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        ui.add_space(10.0);
                        for item in row {
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(cell_w, cell_h),
                                egui::Sense::click(),
                            );
                            let inner = rect.shrink(1.0);
                            ui.painter()
                                .rect_filled(inner, CornerRadius::same(4), p.menu_hover);
                            let key = format!("{}:{}", query_id.unwrap_or_default(), item.id);
                            match self.gif_textures.get(&key) {
                                Some(tex) => {
                                    ui.painter().image(
                                        tex.id(),
                                        inner,
                                        egui::Rect::from_min_max(
                                            egui::Pos2::ZERO,
                                            egui::pos2(1.0, 1.0),
                                        ),
                                        Color32::WHITE,
                                    );
                                }
                                None => {
                                    let icon_rect = egui::Rect::from_center_size(
                                        inner.center(),
                                        Vec2::splat(28.0),
                                    );
                                    Icon::Gif.draw(ui.painter(), icon_rect, p.emoji_icon_fg);
                                }
                            }
                            if resp.hovered() {
                                ui.painter().rect_stroke(
                                    inner,
                                    CornerRadius::same(4),
                                    egui::Stroke::new(1.0_f32, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let resp = resp.on_hover_text(&item.title);
                            if resp.clicked() {
                                picked = Some(item.id.clone());
                            }
                        }
                    });
                }
                if self.gif_state.loading_more {
                    ui.vertical_centered(|ui| {
                        ui.add_space(10.0);
                        widgets::radial_loader(ui, p, 24.0);
                    });
                } else if self.gif_state.can_load_more() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(8.0);
                        if widgets::button_secondary(ui, p, "Carregar mais GIFs").clicked()
                            && !self.demo
                        {
                            if let (Some(chat_id), Some((_, query, offset))) =
                                (&chat_id, self.gif_state.load_more())
                            {
                                self.service
                                    .send(Command::Surface(SurfaceCommand::InlineQuery {
                                        chat_id: chat_id.clone(),
                                        bot_username: gif_search::GIF_BOT_USERNAME.to_string(),
                                        query,
                                        offset,
                                    }));
                            }
                        }
                    });
                }
                ui.add_space(10.0);
                if let Some(result_id) = picked {
                    if let (Some(chat_id), Some(query_id)) = (&chat_id, query_id) {
                        if !self.demo {
                            self.service
                                .send(Command::Surface(SurfaceCommand::InlineSend {
                                    chat_id: chat_id.clone(),
                                    query_id,
                                    result_id,
                                }));
                            self.toast("GIF enviado");
                        }
                        self.show_stickers = false;
                    }
                }
            });
        widgets::paint_scrollbar_for(ui, &output, p, false);
    }

    /// Histórico: separadores de data/serviço, divisor de não-lidas,
    /// agrupamento, paginação no topo, jump+highlight, botão ir-ao-fim,
    /// data flutuante e abertura na primeira não-lida.
    fn ui_messages(
        &mut self,
        ui: &mut egui::Ui,
        chat_id: &str,
        chat: Option<&ChatSummary>,
        p: Palette,
    ) {
        // Take em vez de clone: o histórico inteiro era clonado a
        // cada frame (scroll/digitação pagavam todas as strings).
        // Devolvido ao mapa antes de tratar ação/evento de mídia.
        let mut messages = self.histories.remove(chat_id).unwrap_or_default();
        for msg in &messages {
            if let Some(info) = &msg.sticker {
                self.ensure_sticker(&info.id);
            }
        }
        let font_scale = self.settings.font_scale;
        let read_outbox = chat.map_or(0, |c| c.read_outbox_max_id);
        let is_group =
            chat.is_some_and(|c| c.is_group || c.is_megagroup || matches!(c.kind, ChatKind::Group));
        let group_key: i64 = messages
            .iter()
            .map(|m| i64::from(m.id) + m.grouped_id.unwrap_or(0) % 100_003)
            .sum();
        let cached = match &self.group_cache {
            Some((chat, len, key, flags, albums, skip))
                if chat == chat_id && *len == messages.len() && *key == group_key =>
            {
                Some((flags.clone(), albums.clone(), skip.clone()))
            }
            _ => None,
        };
        let (flags, albums, album_skip) = match cached {
            Some(hit) => hit,
            None => {
                let flags = std::rc::Rc::new(group_flags(&messages));
                let albums = std::rc::Rc::new(album_groups(&messages));
                let skip: HashSet<usize> = albums
                    .values()
                    .flat_map(|idxs| idxs.iter().skip(1).copied())
                    .collect();
                let skip = std::rc::Rc::new(skip);
                self.group_cache = Some((
                    chat_id.to_string(),
                    messages.len(),
                    group_key,
                    flags.clone(),
                    albums.clone(),
                    skip.clone(),
                ));
                (flags, albums, skip)
            }
        };
        let anchor = self.unread_anchor.get(chat_id).copied();
        let now = jiff::Timestamp::now().as_second();
        // Destaque oficial: fade-in 500ms, fade-out 3000ms.
        let highlight_alpha = self
            .highlight_until
            .map(|until| {
                let remain = until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32();
                let total = interaction::dur::HIGHLIGHT_IN + interaction::dur::HIGHLIGHT_OUT;
                interaction::highlight_alpha(total - remain)
            })
            .unwrap_or(0.0);
        if highlight_alpha > 0.0 {
            ui.ctx().request_repaint_after(Duration::from_millis(60));
        }
        let mut action: Option<MsgAction> = None;
        let mut media_event = media_ui::MediaEvent::None;
        // Resolve cache local + auto-download conforme toggles.
        for msg in &messages {
            if msg.media.is_none() {
                continue;
            }
            let key = media_ui::media_key(chat_id, msg);
            // Cache em disco conferido 1× por mídia (antes: stat do
            // filesystem por mídia a cada frame).
            if !self.media_local.contains_key(&key) && !self.media_checked.contains(&key) {
                self.media_checked.insert(key.clone());
                let cache = telegram_core::config::data_dir()
                    .join("downloads")
                    .join(format!("{chat_id}-{}.bin", msg.id));
                if cache.exists() {
                    self.media_state.downloads.complete(&key, cache.clone());
                    self.media_local.insert(key.clone(), cache);
                }
            }
            let kind = msg.media.as_ref().map(|m| m.kind);
            let auto = match kind {
                Some(MediaKind::Photo) => self.settings.auto_dl_photos,
                Some(MediaKind::Video | MediaKind::Gif | MediaKind::RoundVideo) => {
                    self.settings.auto_dl_videos
                }
                Some(MediaKind::Document | MediaKind::Audio) => self.settings.auto_dl_files,
                _ => false,
            };
            if auto
                && !self.demo
                && !self.media_local.contains_key(&key)
                && self.media_state.downloads.state(&key) == media_ui::DownloadState::NotDownloaded
            {
                self.start_media_download(chat_id, msg.id);
            }
        }
        // Thumbs de reply: reaplica cache em memória (histórico
        // recarregado) e pede as que faltam (assíncrono, dedup).
        let thumb_wanted: Vec<i32> = messages
            .iter()
            .filter(|m| m.reply_has_thumb && m.reply_thumb.is_none())
            .filter_map(|m| m.reply_to)
            .collect();
        for reply_to in thumb_wanted {
            let key = (chat_id.to_string(), reply_to);
            if let Some(bytes) = self.reply_thumb_cache.get(&key).cloned() {
                for item in messages.iter_mut() {
                    if item.reply_to == Some(reply_to) && item.reply_thumb.is_none() {
                        item.reply_thumb = Some(bytes.clone());
                    }
                }
            } else {
                self.ensure_reply_thumb(chat_id, reply_to);
            }
        }
        let bubble_radius = self.settings.bubble_radius;
        let large_emoji = self.settings.large_emoji;
        // Shift+roda acelera o scroll vertical (oficial), em vez de
        // virar horizontal como no egui stock; roda cancela o
        // scroll animado em curso.
        let pointer_over = ui
            .input(|i| i.pointer.hover_pos())
            .is_some_and(|pos| ui.max_rect().contains(pos));
        if pointer_over {
            let (shift, wheel) = ui.input(|i| (i.modifiers.shift, i.smooth_scroll_delta));
            if wheel != Vec2::ZERO {
                self.scroll_anim = None;
            }
            if shift && wheel.x != 0.0 {
                ui.ctx().input_mut(|i| {
                    i.smooth_scroll_delta.y +=
                        i.smooth_scroll_delta.x * interaction::SHIFT_WHEEL_FACTOR;
                    i.smooth_scroll_delta.x = 0.0;
                });
            }
        }
        // Autoscroll com botão do meio (wiki Mouse oficial):
        // velocidade proporcional ao deslocamento da âncora.
        let mut middle_delta = 0.0_f32;
        let (middle_down, pointer_pos) = ui.input(|i| {
            (
                i.pointer.button_down(egui::PointerButton::Middle),
                i.pointer.interact_pos(),
            )
        });
        if middle_down && pointer_over {
            match (self.middle_scroll_anchor, pointer_pos) {
                (None, Some(pos)) => self.middle_scroll_anchor = Some(pos),
                (Some(anchor), Some(pos)) => {
                    middle_delta = (pos.y - anchor.y) * 0.12;
                    if middle_delta.abs() > 0.5 {
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                    }
                }
                _ => {}
            }
        } else {
            self.middle_scroll_anchor = None;
        }
        if let Some(delta) = self.page_scroll.take() {
            // PageUp/Down com assentamento animado (easeOutCirc).
            if self.settings.animations {
                let target = (self.conv_offset_y + delta).clamp(0.0, self.conv_max_offset.max(0.0));
                self.scroll_anim = Some(interaction::ScrollAnim::new(
                    self.conv_offset_y,
                    target,
                    true,
                ));
            } else {
                self.scroll_anim = Some(interaction::ScrollAnim::new(
                    self.conv_offset_y,
                    (self.conv_offset_y + delta).max(0.0),
                    false,
                ));
            }
            self.conv_at_bottom = false;
        }
        let mut scroll_area = egui::ScrollArea::vertical()
            .id_salt(("history", chat_id))
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .stick_to_bottom(
                self.conv_at_bottom && self.jump_to.is_none() && self.scroll_anim.is_none(),
            );
        if self.scroll_bottom_next {
            scroll_area = scroll_area.vertical_scroll_offset(f32::MAX / 4.0);
        }
        if let Some(anim) = self.scroll_anim {
            match anim.offset_at(Instant::now()) {
                Some(offset) => {
                    scroll_area = scroll_area.vertical_scroll_offset(offset.max(0.0));
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                }
                None => {
                    scroll_area = scroll_area.vertical_scroll_offset(anim.to.max(0.0));
                    self.scroll_anim = None;
                }
            }
        }
        if let Some((restore_chat, added)) = self.older_restore.clone() {
            if restore_chat == chat_id {
                scroll_area =
                    scroll_area.vertical_scroll_offset(self.conv_offset_y + added as f32 * 72.0);
                self.older_restore = None;
            }
        }
        if !self.seen_seeded_chats.contains(chat_id) {
            self.seen_seeded_chats.insert(chat_id.to_string());
            let past = Instant::now() - Duration::from_secs(2);
            for msg in &messages {
                self.msg_seen_at
                    .entry((chat_id.to_string(), msg.id))
                    .or_insert(past);
            }
        }
        let jump_target = self.jump_to;
        let mut top_visible_date: Option<i64> = None;
        let output = scroll_area.show(ui, |ui| {
            if middle_delta.abs() > 0.5 {
                ui.scroll_with_delta_animation(
                    Vec2::new(0.0, -middle_delta),
                    egui::style::ScrollAnimation::none(),
                );
            }
            let clip = ui.clip_rect();
            // Sem spacing global somado aos gaps das bolhas:
            // anexada 2, grupo novo 6 (explícitos abaixo).
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(8.0);
            if self.older_loading.contains(chat_id) {
                ui.vertical_centered(|ui| {
                    widgets::radial_loader(ui, p, 24.0);
                });
            }
            if messages.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if self.busy {
                            "carregando…"
                        } else {
                            "Sem mensagens"
                        })
                        .color(p.muted),
                    );
                });
            }
            let mut prev_date: Option<i64> = None;
            for (i, msg) in messages.iter().enumerate() {
                if album_skip.contains(&i) {
                    prev_date = Some(msg.date);
                    continue;
                }
                let (first, last) = flags[i];
                if prev_date.is_none_or(|d| !same_local_day(d, msg.date, self.offset_secs)) {
                    // Pílula de data centrada (fora da tela: só espaço).
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 32.0),
                        egui::Sense::hover(),
                    );
                    if rect.intersects(clip.expand(700.0)) {
                        let label = date_pill_label(msg.date, now, self.offset_secs);
                        widgets::paint_date_pill(ui.painter(), rect.center(), p, &label);
                    }
                }
                prev_date = Some(msg.date);
                if anchor == Some(msg.id) {
                    widgets::unread_divider(ui, p, "Mensagens não lidas");
                }
                if let Some(service) = &msg.service {
                    // Serviço longo quebra em linhas centradas
                    // (pílula cresce), com margem 4 em cima/baixo.
                    // Fora da tela: altura estimada, sem layout.
                    let pos_y = ui.next_widget_position().y;
                    if pos_y < clip.top() - 700.0 || pos_y > clip.bottom() + 700.0 {
                        ui.add_space(37.0);
                        continue;
                    }
                    let max_w = (ui.available_width() - 32.0).max(120.0);
                    let pill_h = widgets::service_pill_height(ui.painter(), &service.text, max_w);
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), pill_h + 8.0),
                        egui::Sense::hover(),
                    );
                    widgets::paint_service_pill_max(
                        ui.painter(),
                        rect.center(),
                        p,
                        &service.text,
                        max_w,
                    );
                    continue;
                }
                if !first {
                    ui.add_space(2.0);
                } else if i > 0 {
                    // msgMargin: bottom 2 + top 6 do grupo novo.
                    ui.add_space(8.0);
                }
                // Virtualização: bolha fora da viewport (+overscan)
                // com altura já medida vira espaço exato, sem
                // layout/pintura — scroll longo e digitação não
                // pagam o histórico inteiro. Jump/destaque força
                // renderizar (precisa do rect real).
                let fingerprint = interaction::bubble_fingerprint(&[
                    msg.text.len() as u64,
                    msg.entities.len() as u64,
                    msg.reactions.iter().map(|r| r.count as u64).sum(),
                    u64::from(msg.media.is_some()),
                    msg.media.as_ref().map_or(0, |m| {
                        (m.width.unwrap_or(0) as u64) << 16 | (m.height.unwrap_or(0) as u64)
                    }),
                    u64::from(msg.reply_to.is_some()),
                    u64::from(msg.edited),
                    u64::from(msg.pinned),
                    albums.get(&i).map_or(0, |idxs| idxs.len() as u64),
                    u64::from(font_scale.to_bits()),
                    u64::from(bubble_radius.to_bits()),
                    u64::from(large_emoji),
                    u64::from(!self.selected_msgs.is_empty()),
                    u64::from(self.selected_msgs.contains(&msg.id)),
                    u64::from(
                        msg.media.is_some()
                            && self
                                .media_local
                                .contains_key(&media_ui::media_key(chat_id, msg)),
                    ),
                    u64::from(msg.reply_thumb.is_some()),
                    u64::from(msg.poll.is_some()),
                    u64::from(msg.checklist.is_some()),
                    u64::from(msg.reply_markup.is_some()),
                ]);
                let avail_w = ui.available_width();
                let pos_y = ui.next_widget_position().y;
                let forced = jump_target == Some(msg.id)
                    || self.highlight_msg == Some(msg.id)
                    || self.pending_ids.contains(&msg.id);
                if !forced {
                    // Sem cache ainda: altura estimada como
                    // placeholder (1ª abertura não renderiza o
                    // histórico inteiro; mede ao entrar na tela).
                    let height = self
                        .bubble_heights
                        .get(chat_id, msg.id, fingerprint, avail_w)
                        .unwrap_or_else(|| {
                            interaction::estimate_bubble_height(
                                msg.text.chars().count(),
                                avail_w,
                                msg.media.is_some(),
                                msg.reply_preview.is_some() || msg.forwarded_from.is_some(),
                                !msg.reactions.is_empty(),
                            )
                        });
                    let overscan = 700.0;
                    if pos_y + height < clip.top() - overscan || pos_y > clip.bottom() + overscan {
                        let (rect, _) = ui
                            .allocate_exact_size(Vec2::new(avail_w, height), egui::Sense::hover());
                        if top_visible_date.is_none() && rect.bottom() > clip.top() {
                            top_visible_date = Some(msg.date);
                        }
                        continue;
                    }
                }
                let bctx = BubbleCtx {
                    first_in_group: first,
                    last_in_group: last,
                    pending: self.pending_ids.contains(&msg.id),
                    selection_mode: !self.selected_msgs.is_empty(),
                    selected: self.selected_msgs.contains(&msg.id),
                    highlight_alpha: if self.highlight_msg == Some(msg.id) {
                        highlight_alpha
                    } else {
                        0.0
                    },
                    show_sender: is_group,
                    chat_id: chat_id.to_string(),
                    album: albums.get(&i).map(|idxs| {
                        idxs.iter()
                            .filter_map(|&j| {
                                let m = &messages[j];
                                m.media.clone().map(|media| {
                                    let key = media_ui::media_key(chat_id, m);
                                    let path = self.media_local.get(&key).cloned();
                                    (key, media, path)
                                })
                            })
                            .collect()
                    }),
                    local_path: msg.media.as_ref().and_then(|_| {
                        self.media_local
                            .get(&media_ui::media_key(chat_id, msg))
                            .cloned()
                    }),
                    bubble_radius,
                    large_emoji,
                    demo: self.demo,
                    reply_thumb_loading: msg.reply_has_thumb
                        && msg.reply_thumb.is_none()
                        && msg.reply_to.is_some_and(|id| {
                            !self.reply_thumb_failed.contains(&(chat_id.to_string(), id))
                        }),
                };
                // Legenda do álbum pode estar em qualquer item.
                let album_caption = albums.get(&i).and_then(|idxs| {
                    idxs.iter()
                        .map(|&j| messages[j].text.clone())
                        .find(|t| !t.is_empty())
                });
                let bubble_msg;
                let msg = if msg.text.is_empty() && album_caption.is_some() {
                    bubble_msg = {
                        let mut m = msg.clone();
                        m.text = album_caption.unwrap_or_default();
                        m
                    };
                    &bubble_msg
                } else {
                    msg
                };
                let history_left = ui.min_rect().left();
                // Reveal da bolha nova (150ms): só as últimas do
                // histórico/pendentes; assenta de +12px esmaecendo,
                // sem mudar a altura total (sem salto de scroll).
                let mut reveal = (1.0_f32, 0.0_f32);
                if self.settings.animations
                    && (i + 3 >= messages.len() || self.pending_ids.contains(&msg.id))
                {
                    let key = (chat_id.to_string(), msg.id);
                    let seen = *self.msg_seen_at.entry(key).or_insert_with(Instant::now);
                    let age = seen.elapsed().as_secs_f32();
                    if age < interaction::dur::ITEM_REVEAL {
                        reveal = interaction::bubble_reveal(age);
                        ui.ctx().request_repaint_after(Duration::from_millis(16));
                    }
                }
                if reveal.1 > 0.0 {
                    ui.add_space(reveal.1);
                }
                let prev_opacity = ui.opacity();
                if reveal.0 < 1.0 {
                    ui.set_opacity(prev_opacity * reveal.0);
                }
                let (row_action, row_event, bubble_rect) = bubble(
                    ui,
                    msg,
                    self.offset_secs,
                    p,
                    read_outbox,
                    &bctx,
                    &mut self.sticker_player,
                    font_scale,
                    &mut self.media_state,
                );
                if reveal.0 < 1.0 {
                    ui.set_opacity(prev_opacity);
                }
                if reveal.1 > 0.0 {
                    ui.add_space(-reveal.1);
                }
                self.bubble_heights.put(
                    chat_id,
                    msg.id,
                    fingerprint,
                    avail_w,
                    bubble_rect.height(),
                );
                // Avatar do grupo: x14, ⌀33, alinhado à base da
                // última bolha do grupo (inset da bolha = 54).
                if is_group && !msg.outgoing && last && self.selected_msgs.is_empty() {
                    let name = msg.sender.as_deref().unwrap_or("?");
                    let idx = msg
                        .sender_id
                        .as_ref()
                        .map(|id| theme::peer_color_index_for(id, name))
                        .unwrap_or_else(|| avatar_color_index(name));
                    let avatar_rect = egui::Rect::from_min_size(
                        egui::pos2(history_left + 14.0, bubble_rect.bottom() - 33.0),
                        Vec2::splat(33.0),
                    );
                    widgets::paint_avatar(
                        ui.painter(),
                        avatar_rect,
                        p,
                        name,
                        idx,
                        false,
                        false,
                        p.bg,
                    );
                }
                if let Some(a) = row_action {
                    action = Some(a);
                }
                if row_event != media_ui::MediaEvent::None {
                    media_event = row_event;
                }
                if top_visible_date.is_none() && bubble_rect.bottom() > ui.clip_rect().top() {
                    top_visible_date = Some(msg.date);
                }
                if jump_target == Some(msg.id) {
                    ui.scroll_to_rect(bubble_rect, Some(Align::Center));
                }
            }
            ui.add_space(8.0);
        });
        if jump_target.is_some() {
            self.jump_to = None;
            self.conv_at_bottom = false;
            self.conv_was_away = true;
        }
        self.scroll_bottom_next = false;
        let offset_y = output.state.offset.y;
        let viewport_h = output.inner_rect.height();
        self.conv_max_offset = (output.content_size.y - viewport_h).max(0.0);
        // Scrollbar oficial da conversa (w12/raio 3, cores
        // historyScroll*, auto-hide 1000/150ms, arrastável).
        widgets::paint_scrollbar_for(ui, &output, p, true);
        let distance = (output.content_size.y - viewport_h - offset_y).max(0.0);
        let was_at_bottom = self.conv_at_bottom;
        self.conv_at_bottom = distance < 40.0;
        if distance > 480.0 {
            self.conv_was_away = true;
        }
        let scrolled = (offset_y - self.conv_offset_y).abs() > 1.0;
        self.conv_offset_y = offset_y;
        // Chegou ao fim depois de estar longe: marca lido.
        if self.conv_at_bottom && self.conv_was_away && !was_at_bottom {
            self.conv_was_away = false;
            self.new_below = 0;
            if let Some(c) = self.chats.iter_mut().find(|c| c.id == chat_id) {
                if c.unread > 0 || c.mention_unread > 0 {
                    c.unread = 0;
                    c.mention_unread = 0;
                    c.reaction_unread = 0;
                    c.unread_mark = false;
                    if !self.demo {
                        self.send_ext(ExtendedCommand::MarkChatRead {
                            chat_id: chat_id.to_string(),
                        });
                    }
                }
            }
        }
        if self.conv_at_bottom {
            self.new_below = 0;
        }
        // Paginação: perto do topo carrega página antiga.
        if offset_y < 60.0
            && !messages.is_empty()
            && !self.demo
            && !self.older_loading.contains(chat_id)
            && !self.older_done.contains(chat_id)
        {
            if let Some(first) = messages.iter().map(|m| m.id).filter(|id| *id > 0).min() {
                self.older_loading.insert(chat_id.to_string());
                self.send_ext(ExtendedCommand::LoadOlderHistory {
                    chat_id: chat_id.to_string(),
                    before_id: first,
                    limit: 50,
                });
            }
        }
        // Data flutuante enquanto rola.
        if scrolled {
            if let Some(date) = top_visible_date {
                let label = date_pill_label(date, now, self.offset_secs);
                let pos = egui::pos2(output.inner_rect.center().x, output.inner_rect.top() + 22.0);
                egui::Area::new(egui::Id::new(("floating-date", chat_id)))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos)
                    .interactable(false)
                    .show(ui.ctx(), |ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(180.0, 24.0), egui::Sense::hover());
                        widgets::paint_date_pill(ui.painter(), rect.center(), p, &label);
                    });
            }
        }
        // Botão ir-ao-fim + badge de novas abaixo (fade 150ms).
        let to_down_t = ui.ctx().animate_bool_with_time(
            egui::Id::new(("to-down-fade", chat_id)),
            distance > theme::metrics::TO_DOWN_SHOW_AFTER,
            if self.settings.animations {
                theme::anim::TO_DOWN
            } else {
                0.0
            },
        );
        if to_down_t > 0.0 {
            let pos = egui::pos2(
                output.inner_rect.right() - theme::metrics::TO_DOWN_WIDTH - 12.0,
                output.inner_rect.bottom() - theme::metrics::TO_DOWN_HEIGHT - 8.0,
            );
            let mut clicked = false;
            egui::Area::new(egui::Id::new(("to-down", chat_id)))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    let unread = (self.new_below > 0).then_some(self.new_below as u32);
                    if widgets::scroll_to_bottom_button(ui, p, unread, to_down_t).clicked() {
                        clicked = true;
                    }
                });
            if clicked {
                self.scroll_to_bottom_animated();
            }
        }
        // Botão de menções não lidas (acima do ir-ao-fim).
        let mention_unread = chat.map_or(0, |c| c.mention_unread);
        if mention_unread > 0 && anchor.is_some() {
            let pos = egui::pos2(
                output.inner_rect.right() - theme::metrics::TO_DOWN_WIDTH - 12.0,
                output.inner_rect.bottom() - theme::metrics::TO_DOWN_HEIGHT * 2.0 - 16.0,
            );
            let mut clicked = false;
            egui::Area::new(egui::Id::new(("to-mention", chat_id)))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    if widgets::scroll_to_bottom_button(ui, p, Some(mention_unread as u32), 1.0)
                        .clicked()
                    {
                        clicked = true;
                    }
                });
            if clicked {
                if let Some(id) = anchor {
                    self.jump_to_message(id);
                }
            }
        }
        self.histories.insert(chat_id.to_string(), messages);
        if media_event != media_ui::MediaEvent::None {
            self.handle_media_event(ui.ctx(), chat_id, media_event);
        }
        if let Some(action) = action {
            self.handle_msg_action(ui.ctx(), chat_id, action);
        }
    }
}

/// Separador + sombra suave numa borda horizontal da barra
/// (`bottom` = sob a topbar; senão sobre o composer).
fn paint_bar_shadow(painter: &egui::Painter, rect: egui::Rect, p: Palette, bottom: bool) {
    let alphas: [u8; 3] = if p.dark { [44, 26, 12] } else { [20, 12, 6] };
    for (i, alpha) in alphas.iter().enumerate() {
        let y = if bottom {
            rect.bottom() - 4.0 + i as f32
        } else {
            rect.top() + i as f32
        };
        painter.rect_filled(
            egui::Rect::from_min_size(egui::pos2(rect.left(), y), Vec2::new(rect.width(), 1.0)),
            CornerRadius::ZERO,
            Color32::from_black_alpha(*alpha),
        );
    }
    let y = if bottom {
        rect.bottom() - 0.5
    } else {
        rect.top() + 0.5
    };
    painter.hline(rect.x_range(), y, egui::Stroke::new(1.0_f32, p.separator));
}

/// Pinta "digitando"/"Nome está digitando" + 3 pontos animados
/// (alpha em ciclo), elidindo o texto por pixel p/ caber os pontos.
fn paint_typing_text(
    ui: &egui::Ui,
    pos: egui::Pos2,
    prefix: &str,
    color: Color32,
    max_width: f32,
    time: f64,
) {
    let font = egui::FontId::proportional(13.0);
    let width = widgets::paint_elided(ui, pos, prefix, font, color, (max_width - 20.0).max(0.0));
    let dots = egui::Rect::from_min_size(
        egui::pos2(pos.x + width + 1.0, pos.y + 1.0),
        Vec2::new(18.0, 16.0),
    );
    widgets::paint_typing_dots_color(ui.painter(), dots, color, time);
}

/// Rótulo de digitação p/ layouts egui (chat secreto).
fn typing_label(ui: &mut egui::Ui, color: Color32) {
    let t = ui.input(|i| i.time);
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(120));
    let (rect, _) = ui.allocate_exact_size(Vec2::new(110.0, 18.0), egui::Sense::hover());
    paint_typing_text(ui, rect.min, "digitando", color, 110.0, t);
}

/// Foto de avatar com center-crop (sem esticar): recorta o centro
/// quadrado da textura via UV e mascara em círculo.
fn paint_avatar_photo(ui: &mut egui::Ui, rect: egui::Rect, tex: &egui::TextureHandle) {
    let [w, h] = tex.size();
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let uv = if w > h {
        let inset = (1.0 - h / w) / 2.0;
        egui::Rect::from_min_max(egui::pos2(inset, 0.0), egui::pos2(1.0 - inset, 1.0))
    } else {
        let inset = (1.0 - w / h) / 2.0;
        egui::Rect::from_min_max(egui::pos2(0.0, inset), egui::pos2(1.0, 1.0 - inset))
    };
    let image = egui::Image::new(tex)
        .uv(uv)
        .fit_to_exact_size(rect.size())
        .corner_radius(rect.width() / 2.0);
    ui.put(rect, image);
}

/// Avatar de Mensagens salvas: círculo azul (gradiente do peer 4)
/// com bookmark branco preenchido.
fn paint_saved_avatar(ui: &egui::Ui, rect: egui::Rect, p: Palette) {
    let (top, bottom) = p.peer_avatar(3);
    theme::paint_avatar_gradient(ui.painter(), rect, top, bottom);
    let c = rect.center();
    let w = rect.width() * 0.24;
    let h = rect.height() * 0.30;
    let pts = vec![
        egui::pos2(c.x - w, c.y - h),
        egui::pos2(c.x + w, c.y - h),
        egui::pos2(c.x + w, c.y + h),
        egui::pos2(c.x, c.y + h * 0.45),
        egui::pos2(c.x - w, c.y + h),
    ];
    ui.painter().add(egui::Shape::convex_polygon(
        pts,
        Color32::WHITE,
        egui::Stroke::NONE,
    ));
}

/// Avatar: foto real (center-crop) se houver, senão iniciais sobre
/// o gradiente vertical oficial da cor do peer; bolinha online.
fn avatar(
    ui: &mut egui::Ui,
    text: &str,
    peer_color_idx: usize,
    size: f32,
    texture: Option<&egui::TextureHandle>,
    online: bool,
    p: Palette,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    match texture {
        Some(tex) => paint_avatar_photo(ui, rect, tex),
        None => {
            let (top, bottom) = p.peer_avatar(peer_color_idx);
            theme::paint_avatar_gradient(ui.painter(), rect, top, bottom);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                theme::semibold(size * 0.36),
                Color32::WHITE,
            );
        }
    }
    if online {
        // dialogsOnlineBadge: ⌀10 com anel de 2px da cor do fundo.
        let dot_center = rect.right_bottom() - Vec2::splat(6.0);
        ui.painter().circle_filled(dot_center, 7.0, p.panel);
        ui.painter().circle_filled(dot_center, 5.0, p.online);
    }
}

#[allow(clippy::too_many_arguments)]
enum SecretMsgAction {
    Copy(String),
    Download(i64),
    Delete(i64),
}

fn ttl_label(secs: i32) -> String {
    match secs {
        0 => "desligado".into(),
        1..=59 => format!("{secs}s"),
        60..=3599 => format!("{} min", secs / 60),
        3600..=86399 => format!("{} h", secs / 3600),
        86400..=604799 => format!("{} dia(s)", secs / 86400),
        _ => format!("{} semana(s)", secs / 604800),
    }
}

/// Linha do chat secreto na lista: nome verde + cadeado, mesma
/// geometria/elipse por pixel da linha normal.
fn secret_chat_row(
    ui: &mut egui::Ui,
    chat: &SecretChatSummary,
    selected: bool,
    offset_secs: i64,
    p: Palette,
    typing: bool,
) -> bool {
    let green = p.secret;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), theme::metrics::ROW_HEIGHT),
        egui::Sense::click(),
    );
    let hovered = response.hovered() && !selected;
    if selected || hovered {
        ui.painter().rect_filled(
            rect,
            CornerRadius::ZERO,
            if selected { p.selected } else { p.panel_hover },
        );
    }
    theme::paint_ripple(
        ui,
        &response,
        rect,
        if selected { p.ripple_active } else { p.ripple },
    );
    let avatar_rect = egui::Rect::from_min_size(
        rect.min + Vec2::new(10.0, 8.0),
        Vec2::splat(theme::metrics::ROW_AVATAR),
    );
    widgets::paint_avatar(
        ui.painter(),
        avatar_rect,
        p,
        &chat.peer_name,
        theme::peer_color_index_for_id(chat.peer_user_id),
        false,
        false,
        p.panel,
    );
    let painter = ui.painter();
    let text_x = rect.left() + 68.0;
    let right = rect.right() - 10.0;
    let date_label = hh_mm(chat.last_date, offset_secs);
    let date_font = egui::FontId::proportional(13.0);
    let date_w = widgets::measure_text(painter, &date_label, date_font.clone());
    painter.text(
        egui::pos2(right - date_w, rect.top() + 10.0),
        egui::Align2::LEFT_TOP,
        &date_label,
        date_font,
        if selected {
            Color32::WHITE
        } else if chat.unread > 0 {
            green
        } else if hovered {
            p.date_over
        } else {
            p.date_fg
        },
    );
    Icon::Lock.draw(
        painter,
        egui::Rect::from_center_size(
            egui::pos2(text_x + 7.0, rect.top() + 18.0),
            Vec2::splat(14.0),
        ),
        if selected { Color32::WHITE } else { green },
    );
    widgets::paint_elided(
        ui,
        egui::pos2(text_x + 18.0, rect.top() + 10.0),
        &chat.peer_name,
        theme::semibold(13.0),
        if selected { Color32::WHITE } else { green },
        (right - date_w - 8.0 - text_x - 18.0).max(0.0),
    );
    let badge_label = (chat.unread > 0).then(|| {
        if chat.unread > 99 {
            "99+".to_string()
        } else {
            chat.unread.to_string()
        }
    });
    let badge_w = badge_label
        .as_ref()
        .map(|label| widgets::badge_width(painter, label) + 8.0)
        .unwrap_or(0.0);
    let preview_max = (right - badge_w - text_x).max(0.0);
    if typing {
        let t = ui.input(|i| i.time);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
        paint_typing_text(
            ui,
            egui::pos2(text_x, rect.top() + 34.0),
            "digitando",
            if selected { Color32::WHITE } else { green },
            preview_max,
            t,
        );
    } else {
        let preview = match chat.status {
            SecretChatStatus::Waiting => "aguardando aceite…".to_string(),
            SecretChatStatus::Requested => "pedido de chat secreto".to_string(),
            _ => chat.preview.replace('\n', " "),
        };
        widgets::paint_elided(
            ui,
            egui::pos2(text_x, rect.top() + 34.0),
            &preview,
            egui::FontId::proportional(13.0),
            if selected {
                Color32::WHITE
            } else if hovered {
                p.text_over
            } else {
                p.muted
            },
            preview_max,
        );
    }
    if let Some(label) = &badge_label {
        let w = widgets::badge_width(painter, label);
        widgets::paint_badge_colors(
            painter,
            egui::pos2(right - w / 2.0, rect.top() + 43.0),
            label,
            if selected { Color32::WHITE } else { green },
            if selected { p.selected } else { Color32::WHITE },
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn secret_bubble(
    ui: &mut egui::Ui,
    msg: &SecretMessageItem,
    offset_secs: i64,
    p: Palette,
    green: Color32,
) -> Option<SecretMsgAction> {
    let mut action = None;
    let layout = if msg.outgoing {
        Layout::right_to_left(Align::Min)
    } else {
        Layout::left_to_right(Align::Min)
    };
    ui.with_layout(layout, |ui| {
        let max_w = (ui.available_width() * 0.72).min(560.0);
        let inner = egui::Frame::new()
            .fill(if msg.outgoing { p.bubble_out } else { p.bubble })
            .corner_radius(if msg.outgoing {
                CornerRadius {
                    nw: 6,
                    ne: 6,
                    sw: 6,
                    se: 0,
                }
            } else {
                CornerRadius {
                    nw: 6,
                    ne: 6,
                    sw: 0,
                    se: 6,
                }
            })
            .inner_margin(egui::Margin::symmetric(11, 8))
            .show(ui, |ui| {
                ui.set_max_width(max_w);
                if let Some(label) = &msg.media_label {
                    color_emoji::inline_label(
                        ui,
                        &format!("📎 {label}"),
                        egui::FontId::proportional(13.0),
                        green,
                        max_w,
                    );
                    if msg.has_file
                        && widgets::button_secondary(ui, p, "Baixar (decifra local)").clicked()
                    {
                        action = Some(SecretMsgAction::Download(msg.random_id));
                    }
                }
                if !msg.text.is_empty() {
                    color_emoji::inline_label(
                        ui,
                        &msg.text,
                        egui::FontId::proportional(13.0),
                        if msg.outgoing { p.text_out } else { p.text },
                        max_w,
                    );
                }
                ui.horizontal(|ui| {
                    if msg.ttl > 0 {
                        color_emoji::inline_label(
                            ui,
                            "⏱",
                            egui::FontId::proportional(10.0),
                            green,
                            20.0,
                        );
                    }
                    ui.label(
                        RichText::new(hh_mm(msg.date, offset_secs))
                            .size(10.5)
                            .color(p.muted),
                    );
                    if msg.outgoing {
                        ui.label(
                            RichText::new(if msg.read { "✓✓" } else { "✓" })
                                .size(10.5)
                                .color(green),
                        );
                    }
                });
            });
        inner.response.context_menu(|ui| {
            if !msg.text.is_empty()
                && theme::menu_item(ui, p, Icon::Copy, "Copiar texto", false).clicked()
            {
                action = Some(SecretMsgAction::Copy(msg.text.clone()));
                ui.close();
            }
            if msg.has_file
                && theme::menu_item(ui, p, Icon::Download, "Baixar arquivo", false).clicked()
            {
                action = Some(SecretMsgAction::Download(msg.random_id));
                ui.close();
            }
            if theme::menu_item(ui, p, Icon::Trash, "Excluir para os dois", true).clicked() {
                action = Some(SecretMsgAction::Delete(msg.random_id));
                ui.close();
            }
        });
    });
    action
}

/// Ícone do trilho por tipo de pasta: regras da pasta primeiro
/// (grupos/canais/bots/contatos), depois o título, senão pasta.
fn folder_icon(folder: &FolderItem) -> Icon {
    if folder.groups {
        return Icon::Group;
    }
    if folder.broadcasts {
        return Icon::Channel;
    }
    if folder.bots {
        return Icon::Bot;
    }
    if folder.contacts || folder.non_contacts {
        return Icon::Profile;
    }
    if folder.is_chatlist {
        return Icon::Link;
    }
    let title = folder.title.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| title.contains(w));
    if has(&["grupo", "group"]) {
        Icon::Group
    } else if has(&["canal", "channel", "notícia", "noticia", "news"]) {
        Icon::Channel
    } else if has(&["bot"]) {
        Icon::Bot
    } else if has(&[
        "pessoal", "personal", "família", "familia", "family", "amigos",
    ]) {
        Icon::Profile
    } else if has(&["trabalho", "work", "job"]) {
        Icon::Folder
    } else if has(&["não lidas", "nao lidas", "unread"]) {
        Icon::MarkUnread
    } else if has(&["arquiv", "archive"]) {
        Icon::Archive
    } else {
        Icon::Folder
    }
}

/// Linha da lista oficial (h62): avatar 46 (+anel de história/online),
/// nome semibold + selos (verificado/scam/premium/tipo/silenciado),
/// data oficial à direita com checks de envio, prévia com remetente/
/// mídia coloridos ou rascunho vermelho, badges menção/não-lidas
/// (cinza se silenciado), pin. Retorna (clicou, ação do menu).
#[allow(clippy::too_many_arguments)]
fn chat_row(
    ui: &mut egui::Ui,
    chat: &ChatSummary,
    selected: bool,
    offset: i64,
    p: Palette,
    texture: Option<&egui::TextureHandle>,
    typing: bool,
    draft: Option<&str>,
    folders: &[FolderItem],
) -> (bool, Option<ChatAction>) {
    // Geometria oficial: linha h62, padding (10,8), avatar 46 em
    // (10,8), texto em x=68, nome topo 10, prévia topo 34.
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), theme::metrics::ROW_HEIGHT),
        egui::Sense::click(),
    );
    let hovered = resp.hovered() && !selected;
    let row_bg = if selected {
        p.selected
    } else if hovered {
        p.panel_hover
    } else {
        p.panel
    };
    if selected || hovered {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, row_bg);
    }
    theme::paint_ripple(
        ui,
        &resp,
        rect,
        if selected { p.ripple_active } else { p.ripple },
    );
    if resp.has_focus() && !selected {
        // Foco de teclado na linha (Tab + Enter abre, como o oficial).
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::ZERO,
            egui::Stroke::new(1.5_f32, p.accent_text),
            egui::StrokeKind::Inside,
        );
    }
    let now = jiff::Timestamp::now().as_second();
    // Linha ativa: nome/prévia/data/checks brancos. Hover: tokens
    // dialogs*FgOver. Resto: tokens normais da lista.
    let name_color = if selected {
        Color32::WHITE
    } else if hovered {
        p.name_over
    } else {
        p.name_fg
    };
    let preview_color = if selected {
        Color32::WHITE
    } else if hovered {
        p.text_over
    } else {
        p.muted
    };
    let service_color = if selected {
        Color32::WHITE
    } else {
        p.service_fg
    };
    let icon_color = if selected {
        Color32::WHITE
    } else if hovered {
        p.text_over
    } else {
        p.muted
    };

    // Avatar (+anel gradiente de história também na linha).
    let avatar_rect = egui::Rect::from_min_size(
        rect.min + Vec2::new(10.0, 8.0),
        Vec2::splat(theme::metrics::ROW_AVATAR),
    );
    // Com story, a foto encolhe p/ dentro do anel (gap visível,
    // como o oficial); sem story, avatar cheio de 46.
    let photo_rect = if chat.has_story {
        avatar_rect.shrink(3.0)
    } else {
        avatar_rect
    };
    if chat.has_story {
        widgets::paint_story_ring(ui.painter(), avatar_rect.center(), 24.5, p);
    }
    if chat.is_self {
        paint_saved_avatar(ui, photo_rect, p);
    } else if let Some(tex) = texture {
        paint_avatar_photo(ui, photo_rect, tex);
    } else {
        widgets::paint_avatar(
            ui.painter(),
            photo_rect,
            p,
            &chat.name,
            theme::peer_color_index_for(&chat.id, &chat.name),
            false,
            false,
            row_bg,
        );
    }
    if chat.online && !chat.is_self {
        // Anel = fundo da linha; ponto branco na linha ativa.
        let dot_center = avatar_rect.right_bottom() - Vec2::splat(5.0);
        ui.painter().circle_filled(dot_center, 7.0, row_bg);
        ui.painter().circle_filled(
            dot_center,
            5.0,
            if selected { Color32::WHITE } else { p.online },
        );
    }

    let painter = ui.painter();
    let text_x = rect.left() + 68.0;
    let right = rect.right() - 10.0;

    // Data (fonte 13) + checks à esquerda dela.
    let date_label = list_date_label(chat.last_date, now, offset);
    let date_font = egui::FontId::proportional(13.0);
    let date_w = widgets::measure_text(painter, &date_label, date_font.clone());
    let date_x = right - date_w;
    let show_checks = chat.outgoing_last && chat.top_message_id > 0;
    if show_checks {
        let state = if chat.top_message_id <= chat.read_outbox_max_id {
            widgets::SendState::Read
        } else {
            widgets::SendState::Sent
        };
        widgets::paint_send_state(
            painter,
            egui::Rect::from_min_size(
                egui::pos2(date_x - 19.0, rect.top() + 13.0),
                Vec2::new(14.0, 11.0),
            ),
            state,
            if selected { Color32::WHITE } else { p.sent_fg },
        );
    }
    painter.text(
        egui::pos2(date_x, rect.top() + 10.0),
        egui::Align2::LEFT_TOP,
        &date_label,
        date_font,
        if selected {
            Color32::WHITE
        } else if chat.mention_unread > 0 {
            p.accent_text
        } else if hovered {
            p.date_over
        } else {
            p.date_fg
        },
    );

    // Nome elidido por pixel, reservando glifo de tipo, selos e data.
    let glyph = if chat.is_self {
        None
    } else if chat.is_bot {
        Some(Icon::Bot)
    } else if chat.is_channel || chat.kind == ChatKind::Channel {
        Some(Icon::Channel)
    } else if chat.is_group || chat.is_megagroup || chat.kind == ChatKind::Group {
        Some(Icon::Group)
    } else {
        None
    };
    let mut x = text_x;
    if let Some(icon) = glyph {
        icon.draw(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 8.0, rect.top() + 18.0), Vec2::splat(16.0)),
            icon_color,
        );
        x += 20.0;
    }
    let scam_w = if chat.scam || chat.fake {
        widgets::measure_text(
            painter,
            if chat.scam { "SCAM" } else { "FAKE" },
            theme::semibold(9.0),
        ) + 8.0
    } else {
        0.0
    };
    let badges_reserve = (if chat.verified { 19.0 } else { 0.0 })
        + (if chat.premium { 19.0 } else { 0.0 })
        + scam_w
        + (if chat.muted { 19.0 } else { 0.0 });
    let name_right = date_x - if show_checks { 24.0 } else { 0.0 } - 8.0;
    let name_w = widgets::paint_elided(
        ui,
        egui::pos2(x, rect.top() + 10.0),
        &chat.name,
        theme::semibold(13.0),
        name_color,
        (name_right - x - badges_reserve).max(0.0),
    );
    x += name_w;
    let badge_center_y = rect.top() + 18.0;
    if chat.verified {
        x += 4.0;
        widgets::paint_verified_badge(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_center_y), Vec2::splat(15.0)),
            p,
            selected,
        );
        x += 15.0;
    }
    if chat.premium {
        x += 4.0;
        // Só a estrela, sem disco (branca na linha ativa).
        widgets::paint_premium_badge_color(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_center_y), Vec2::splat(15.0)),
            if selected {
                Color32::WHITE
            } else {
                p.peer_avatar(4).1
            },
        );
        x += 15.0;
    }
    if chat.scam || chat.fake {
        x += 4.0;
        let w = widgets::paint_scam_badge(
            painter,
            egui::pos2(x, badge_center_y),
            p,
            if chat.scam { "SCAM" } else { "FAKE" },
        );
        x += w;
    }
    if chat.muted {
        x += 4.0;
        Icon::Mute.draw(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 7.5, badge_center_y), Vec2::splat(15.0)),
            icon_color,
        );
    }

    // Direita da prévia: badge/pin/menção/reação (pin embaixo, na
    // posição do badge; com badge, o pin fica à esquerda dele).
    let badge_label = if chat.unread > 99 {
        Some("99+".to_string())
    } else if chat.unread > 0 {
        Some(chat.unread.to_string())
    } else {
        None
    };
    // Marca de não-lido sem contador é um ponto, não um badge vazio.
    let mark_w = (badge_label.is_none() && chat.unread_mark).then_some(10.0);
    let badge_w = badge_label
        .as_ref()
        .map(|label| widgets::badge_width(painter, label))
        .or(mark_w);
    let mention_w = (chat.mention_unread > 0).then(|| widgets::badge_width(painter, "@"));
    let reaction_w = (chat.reaction_unread > 0).then_some(19.0);
    let pin_w = chat.pinned.then_some(16.0);
    let items_w: f32 = [badge_w, pin_w, mention_w, reaction_w]
        .into_iter()
        .flatten()
        .map(|w| w + 6.0)
        .sum::<f32>()
        .max(0.0);
    let preview_max = (right - items_w - text_x).max(0.0);
    let preview_y = rect.top() + 34.0;
    let font = egui::FontId::proportional(13.0);

    if typing {
        // Grupo: "Nome está digitando" + pontos animados.
        let prefix = match &chat.preview_sender {
            Some(sender) if chat.is_group || chat.is_megagroup || chat.kind == ChatKind::Group => {
                format!("{sender} está digitando")
            }
            _ => "digitando".to_string(),
        };
        let t = ui.input(|i| i.time);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
        paint_typing_text(
            ui,
            egui::pos2(text_x, preview_y),
            &prefix,
            if selected {
                Color32::WHITE
            } else {
                p.accent_text
            },
            preview_max,
            t,
        );
    } else {
        // Segmentos coloridos, elididos em conjunto por pixel.
        let mut segments: Vec<(String, Color32)> = Vec::new();
        if let Some(draft) = draft.filter(|d| !d.trim().is_empty()) {
            segments.push((
                "Rascunho: ".into(),
                if selected {
                    p.selected_muted()
                } else {
                    p.draft
                },
            ));
            segments.push((draft.replace('\n', " "), preview_color));
        } else {
            let mut preview = chat.preview.replace('\n', " ");
            if chat.outgoing_last {
                // "Você:" em cor de serviço.
                segments.push(("Você: ".into(), service_color));
            } else if let Some(sender) = &chat.preview_sender {
                segments.push((format!("{sender}: "), service_color));
                if let Some(rest) = preview.strip_prefix(&format!("{sender}: ")) {
                    preview = rest.to_string();
                }
            }
            if let Some(kind) = chat.preview_media_kind {
                let label = kind.label();
                let mut label = label.to_string();
                if let Some(first) = label.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                segments.push((label, service_color));
                let caption = preview.trim();
                if !caption.is_empty()
                    && !caption.starts_with('[')
                    && !caption.to_lowercase().contains(kind.label())
                {
                    // Sem separador inventado: só espaço.
                    segments.push((format!(" {caption}"), preview_color));
                }
            } else if !preview.is_empty() {
                segments.push((preview, preview_color));
            }
        }
        let mut cx = text_x;
        for (text, color) in segments {
            let remaining = preview_max - (cx - text_x);
            if remaining <= 0.0 {
                break;
            }
            // Emoji inline colorido também na prévia da lista.
            let (w, truncated) = color_emoji::paint_line(
                ui,
                egui::pos2(cx, preview_y),
                egui::Align2::LEFT_TOP,
                &text,
                font.clone(),
                color,
                Some(remaining),
            );
            cx += w;
            if truncated {
                break;
            }
        }
    }

    // Itens da direita, da direita p/ esquerda.
    let center_y = rect.top() + 43.0;
    let mut rx = right;
    if badge_label.is_none() {
        if let Some(w) = mark_w {
            ui.painter().circle_filled(
                egui::pos2(rx - w / 2.0, center_y),
                5.0,
                if selected {
                    Color32::WHITE
                } else if chat.muted {
                    p.badge_muted
                } else {
                    p.badge
                },
            );
            rx -= w + 6.0;
        }
    }
    if let (Some(label), Some(w)) = (&badge_label, badge_w) {
        let (bg, fg) = if selected {
            (
                if chat.muted {
                    p.badge_active_muted_bg
                } else {
                    p.badge_active_bg
                },
                p.badge_active_fg,
            )
        } else if chat.muted {
            (
                if hovered {
                    p.badge_muted_over
                } else {
                    p.badge_muted
                },
                Color32::WHITE,
            )
        } else {
            (p.badge, Color32::WHITE)
        };
        widgets::paint_badge_colors(painter, egui::pos2(rx - w / 2.0, center_y), label, bg, fg);
        rx -= w + 6.0;
    }
    if let Some(w) = pin_w {
        Icon::Pin.draw(
            painter,
            egui::Rect::from_center_size(egui::pos2(rx - w / 2.0, center_y), Vec2::splat(16.0)),
            icon_color,
        );
        rx -= w + 6.0;
    }
    if let Some(w) = mention_w {
        let (bg, fg) = if selected {
            (p.badge_active_bg, p.badge_active_fg)
        } else {
            (p.badge, Color32::WHITE)
        };
        widgets::paint_badge_colors(painter, egui::pos2(rx - w / 2.0, center_y), "@", bg, fg);
        rx -= w + 6.0;
    }
    if let Some(w) = reaction_w {
        // Reação não-lida: badge circular do acento com coração
        // branco (como o badge de menção), não coração solto.
        let center = egui::pos2(rx - w / 2.0, center_y);
        painter.circle_filled(center, 9.5, if selected { Color32::WHITE } else { p.badge });
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            "❤",
            egui::FontId::proportional(10.0),
            if selected { p.selected } else { Color32::WHITE },
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // Menu de contexto completo (botão direito), ordem oficial:
    // arquivar, fixar, silenciar (submenu), marcar, pasta
    // (submenu), informações, limpar/bloquear/excluir. Submenus
    // são Popup próprios com menu_item (sem menu_button stock).
    let mut action: Option<ChatAction> = None;
    resp.context_menu(|ui| {
        ui.set_min_width(230.0);
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let id = chat.id.clone();
        if widgets::menu_item(
            ui,
            p,
            Icon::Archive,
            if chat.archived {
                "Desarquivar"
            } else {
                "Arquivar"
            },
            false,
        )
        .clicked()
        {
            action = Some(ChatAction::Archive(id.clone(), !chat.archived));
            ui.close();
        }
        if widgets::menu_item(
            ui,
            p,
            if chat.pinned { Icon::Unpin } else { Icon::Pin },
            if chat.pinned { "Desfixar" } else { "Fixar" },
            false,
        )
        .clicked()
        {
            action = Some(ChatAction::PinChat(id.clone(), !chat.pinned));
            ui.close();
        }
        if chat.muted {
            if widgets::menu_item(ui, p, Icon::Bell, "Ativar som", false).clicked() {
                action = Some(ChatAction::Mute(id.clone(), None));
                ui.close();
            }
        } else {
            let mute_resp = widgets::menu_item_submenu(ui, p, Icon::Mute, "Silenciar");
            let mut mute_until: Option<i64> = None;
            egui::Popup::menu(&mute_resp)
                .align(egui::RectAlign::RIGHT_START)
                .frame(theme::menu_frame(p))
                .width(200.0)
                .show(|ui| {
                    ui.set_width(200.0);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    for (label, secs) in [
                        ("Por 1 hora", 3600),
                        ("Por 8 horas", 8 * 3600),
                        ("Por 2 dias", 2 * 86_400),
                        ("Para sempre", i64::MAX / 2),
                    ] {
                        if widgets::menu_item(ui, p, Icon::Mute, label, false).clicked() {
                            mute_until = Some(if secs > 86_400 * 365 {
                                secs
                            } else {
                                now + secs
                            });
                            ui.close();
                        }
                    }
                });
            if let Some(until) = mute_until {
                action = Some(ChatAction::Mute(id.clone(), Some(until)));
                ui.close();
            }
        }
        if chat.unread > 0 || chat.unread_mark {
            if widgets::menu_item(ui, p, Icon::Check, "Marcar como lido", false).clicked() {
                action = Some(ChatAction::MarkRead(id.clone()));
                ui.close();
            }
        } else if widgets::menu_item(ui, p, Icon::MarkUnread, "Marcar como não lido", false)
            .clicked()
        {
            action = Some(ChatAction::MarkUnread(id.clone(), true));
            ui.close();
        }
        if !folders.is_empty() {
            let folder_resp = widgets::menu_item_submenu(ui, p, Icon::Folder, "Adicionar à pasta");
            let mut add_to: Option<i32> = None;
            egui::Popup::menu(&folder_resp)
                .align(egui::RectAlign::RIGHT_START)
                .frame(theme::menu_frame(p))
                .width(220.0)
                .show(|ui| {
                    ui.set_width(220.0);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    for folder in folders {
                        let inside = folder.chat_ids.contains(&chat.id);
                        if theme::menu_item_checked(
                            ui,
                            p,
                            Icon::Folder,
                            &folder.title,
                            false,
                            inside,
                        )
                        .clicked()
                        {
                            add_to = Some(folder.id);
                            ui.close();
                        }
                    }
                });
            if let Some(folder_id) = add_to {
                action = Some(ChatAction::AddToFolder(id.clone(), folder_id));
                ui.close();
            }
        }
        if widgets::menu_item(ui, p, Icon::Profile, "Informações", false).clicked() {
            action = Some(ChatAction::OpenInfo(id.clone()));
            ui.close();
        }
        widgets::menu_separator(ui, p);
        if matches!(chat.kind, ChatKind::Group | ChatKind::Channel) {
            if widgets::menu_item(ui, p, Icon::Leave, "Sair do chat", true).clicked() {
                action = Some(ChatAction::LeaveChat(id.clone()));
                ui.close();
            }
        } else {
            if widgets::menu_item(ui, p, Icon::Trash, "Limpar histórico", false).clicked() {
                action = Some(ChatAction::ClearHistory(id.clone()));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Shield, "Bloquear", true).clicked() {
                action = Some(ChatAction::Block(id.clone(), true));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Trash, "Excluir conversa", true).clicked() {
                action = Some(ChatAction::DeleteChat(id.clone()));
                ui.close();
            }
        }
    });
    (resp.clicked(), action)
}

/// Contexto de render de uma bolha (agrupamento/estado/seleção).
struct BubbleCtx {
    first_in_group: bool,
    last_in_group: bool,
    pending: bool,
    selection_mode: bool,
    selected: bool,
    highlight_alpha: f32,
    show_sender: bool,
    chat_id: String,
    album: Option<Vec<(String, telegram_core::model::MediaInfo, Option<PathBuf>)>>,
    local_path: Option<PathBuf>,
    bubble_radius: f32,
    large_emoji: bool,
    demo: bool,
    /// Thumb do reply ainda baixando: placeholder no bloco.
    reply_thumb_loading: bool,
}

/// Segmento de entidade com faixa de caracteres no texto inteiro.
struct SegRange {
    chars: std::ops::Range<usize>,
    seg: EntitySegment,
}

fn seg_is_link(seg: &EntitySegment) -> bool {
    seg.kinds.iter().any(|k| {
        matches!(
            k,
            EntityKind::Url
                | EntityKind::TextUrl
                | EntityKind::Email
                | EntityKind::Phone
                | EntityKind::Mention
                | EntityKind::MentionName
                | EntityKind::Hashtag
                | EntityKind::Cashtag
                | EntityKind::BotCommand
        )
    })
}

/// Monta o `LayoutJob` do texto da mensagem: fonte 13, pitch de
/// linha 18, link só na cor (sem sublinhado), código mono na cor
/// `msgIn/OutMonoFg` sem fundo chip, spoiler invisível até revelar
/// (pontos pintados por cima). Um único galley = wrap e shrink
/// medidos de verdade.
///
/// Emoji inline: dentro de cada segmento de entidade, sequência
/// com glifo CBDT vira um placeholder transparente de um glifo
/// (`color_emoji::PLACEHOLDER`) e volta em `emojis` (índice de
/// char no texto transformado) p/ a textura ser pintada sobre a
/// célula; sem glifo, fallback mono sem tofu. Código/pre fica
/// literal mono. Spoiler não revelado não pinta textura (não
/// vaza o emoji sob os pontos). `SegRange.chars` é no texto
/// transformado — é ele que o galley/clique enxerga.
/// Texto é RTL? Decide pelo primeiro caractere forte
/// (hebraico/árabe vs latino/cirílico/CJK), como o bidi oficial.
fn text_is_rtl(text: &str) -> bool {
    for c in text.chars() {
        let cp = c as u32;
        if (0x0590..=0x05ff).contains(&cp)
            || (0x0600..=0x06ff).contains(&cp)
            || (0x0750..=0x077f).contains(&cp)
            || (0x08a0..=0x08ff).contains(&cp)
            || (0xfb50..=0xfdff).contains(&cp)
            || (0xfe70..=0xfeff).contains(&cp)
        {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

fn text_job(
    msg: &MessageItem,
    p: Palette,
    wrap_width: f32,
    spoiler_revealed: bool,
) -> (egui::text::LayoutJob, Vec<SegRange>, Vec<(usize, String)>) {
    let base = if msg.outgoing { p.text_out } else { p.text };
    let link = if msg.outgoing { p.link_out } else { p.link_in };
    let segments = entity_segments(&msg.text, &msg.entities);
    let mut job = egui::text::LayoutJob {
        text: String::new(),
        wrap: egui::text::TextWrapping {
            max_width: wrap_width.max(40.0),
            ..Default::default()
        },
        // Parágrafo RTL (1º caractere forte hebraico/árabe)
        // alinha à direita dentro da bolha, como o oficial.
        halign: if text_is_rtl(&msg.text) {
            egui::Align::Max
        } else {
            egui::Align::Min
        },
        ..Default::default()
    };
    let mut ranges = Vec::new();
    let mut emojis: Vec<(usize, String)> = Vec::new();
    let mut chars = 0usize;
    for seg in segments {
        let is_code = seg
            .kinds
            .iter()
            .any(|k| matches!(k, EntityKind::Code | EntityKind::Pre));
        let is_spoiler = seg.kinds.contains(&EntityKind::Spoiler);
        let color = if is_spoiler && !spoiler_revealed {
            Color32::TRANSPARENT
        } else if seg_is_link(&seg) {
            link
        } else if is_code {
            if msg.outgoing {
                p.mono_out
            } else {
                p.mono_in
            }
        } else {
            base
        };
        let font_id = if is_code {
            theme::mono(13.0)
        } else if seg.kinds.contains(&EntityKind::Bold) {
            theme::semibold(13.0)
        } else if seg.kinds.contains(&EntityKind::Italic) {
            theme::italic(13.0)
        } else {
            egui::FontId::proportional(13.0)
        };
        let mut format = egui::text::TextFormat {
            font_id,
            line_height: Some(18.0),
            color,
            italics: seg.kinds.contains(&EntityKind::Italic)
                && seg.kinds.contains(&EntityKind::Bold),
            ..Default::default()
        };
        if seg.kinds.contains(&EntityKind::Underline) {
            format.underline = egui::Stroke::new(1.0_f32, color);
        }
        if seg.kinds.contains(&EntityKind::Strike) {
            format.strikethrough = egui::Stroke::new(1.0_f32, color);
        }
        if seg.kinds.contains(&EntityKind::CustomEmoji) {
            format.background = Color32::from_rgba_unmultiplied(140, 170, 205, 40);
        }
        let seg_chars_start = chars;
        // Subfatia texto/emoji mantendo o formato da entidade;
        // placeholder herda fonte/pitch, só a cor some (a
        // textura entra por cima em `entity_text`).
        let pieces: Vec<(String, Option<String>)> = if is_code {
            vec![(seg.text.clone(), None)]
        } else {
            color_emoji::segment(&seg.text)
                .into_iter()
                .map(|(range, is_emoji)| {
                    let piece = &seg.text[range];
                    if is_emoji && color_emoji::has_color(piece) {
                        (
                            color_emoji::PLACEHOLDER.to_string(),
                            Some(piece.to_string()),
                        )
                    } else if is_emoji {
                        (color_emoji::fallback_display(piece), None)
                    } else {
                        (piece.to_string(), None)
                    }
                })
                .collect()
        };
        for (shown, emoji) in pieces {
            if shown.is_empty() {
                continue;
            }
            let byte = job.text.len();
            let mut piece_format = format.clone();
            if let Some(emoji) = emoji {
                piece_format.color = Color32::TRANSPARENT;
                piece_format.underline = egui::Stroke::NONE;
                piece_format.strikethrough = egui::Stroke::NONE;
                if !is_spoiler || spoiler_revealed {
                    emojis.push((chars, emoji));
                }
            }
            job.text.push_str(&shown);
            job.sections.push(egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: byte..byte + shown.len(),
                format: piece_format,
            });
            chars += shown.chars().count();
        }
        ranges.push(SegRange {
            chars: seg_chars_start..chars,
            seg,
        });
    }
    if job.sections.is_empty() && !msg.text.is_empty() {
        job.text = msg.text.clone();
        job.sections.push(egui::text::LayoutSection {
            leading_space: 0.0,
            byte_range: 0..msg.text.len(),
            format: egui::text::TextFormat {
                font_id: egui::FontId::proportional(13.0),
                line_height: Some(18.0),
                color: base,
                ..Default::default()
            },
        });
    }
    (job, ranges, emojis)
}

fn spoiler_revealed(ui: &egui::Ui, msg: &MessageItem) -> bool {
    ui.ctx()
        .data_mut(|d| d.get_temp::<bool>(egui::Id::new(("spoiler", msg.id, msg.date))))
        .unwrap_or(false)
}

/// Mede o texto (galley) p/ shrink-wrap da bolha.
fn measure_text_galley(
    ui: &egui::Ui,
    msg: &MessageItem,
    p: Palette,
    wrap_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let (job, _, _) = text_job(msg, p, wrap_width, true);
    ui.painter().layout_job(job)
}

/// Texto com entidades num único galley (pitch 18): clique em
/// link/menção/comando/hashtag e spoiler (revela), blockquote com
/// fundo tingido só no trecho + barra, spoiler com pontos sem véu.
fn entity_text(
    ui: &mut egui::Ui,
    msg: &MessageItem,
    p: Palette,
    action: &mut Option<MsgAction>,
    wrap_width: f32,
) -> egui::Rect {
    let revealed = spoiler_revealed(ui, msg);
    let (job, ranges, emojis) = text_job(msg, p, wrap_width, revealed);
    let job_text = job.text.clone();
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    // RTL (halign Max): origem do galley é a borda DIREITA da
    // linha (row.pos.x = -largura); pintar a partir de rect.right.
    let origin = if text_is_rtl(&msg.text) {
        egui::pos2(rect.right(), rect.top())
    } else {
        rect.min
    };
    let painter = ui.painter().clone();
    let tint = if msg.outgoing {
        p.reply_bg_out
    } else {
        p.reply_bg_in
    };
    let bar_color = if msg.outgoing {
        p.reply_bar_out
    } else {
        p.reply_bar_in
    };
    // Retângulo único de um bloco (blockquote/pre): fundo tingido
    // na largura do conteúdo, raio 4 — não um fundo por linha.
    let block_rect = |kind: EntityKind| -> Option<egui::Rect> {
        let mut top: Option<f32> = None;
        let mut bottom = 0.0f32;
        let mut char_idx = 0usize;
        for row in &galley.rows {
            let row_chars = row.row.glyphs.len();
            let hit = ranges.iter().any(|r| {
                r.seg.kinds.contains(&kind)
                    && r.chars.start < char_idx + row_chars
                    && char_idx < r.chars.end
            });
            if hit {
                top = Some(top.map_or(row.pos.y, |t: f32| t.min(row.pos.y)));
                bottom = bottom.max(row.pos.y + 18.0);
            }
            char_idx += row_chars + usize::from(row.row.ends_with_newline);
        }
        top.map(|top| {
            egui::Rect::from_min_max(
                egui::pos2(rect.left() - 7.0, rect.top() + top),
                egui::pos2(rect.left() + wrap_width, rect.top() + bottom),
            )
        })
    };
    if let Some(bg) = block_rect(EntityKind::Blockquote) {
        painter.rect_filled(bg, CornerRadius::same(4), tint);
        painter.rect_filled(
            egui::Rect::from_min_size(bg.min, Vec2::new(2.0, bg.height())),
            CornerRadius::same(1),
            bar_color,
        );
    }
    let pre_rect = block_rect(EntityKind::Pre);
    if let Some(bg) = pre_rect {
        painter.rect_filled(bg, CornerRadius::same(4), tint);
    }
    // Seleção de texto (arrastar): fundo atrás dos glifos.
    let sel_id = egui::Id::new("text-selection");
    let selection: Option<(i32, i64, usize, usize)> = ui.ctx().data_mut(|d| d.get_temp(sel_id));
    let my_selection = selection
        .filter(|(id, date, _, _)| *id == msg.id && *date == msg.date)
        .map(|(_, _, a, b)| (a.min(b), a.max(b)));
    if let Some((sel_start, sel_end)) = my_selection.filter(|(a, b)| a != b) {
        let mut char_idx = 0usize;
        for row in &galley.rows {
            let mut min_x: Option<f32> = None;
            let mut max_x = 0.0f32;
            for glyph in &row.row.glyphs {
                if (sel_start..sel_end).contains(&char_idx) {
                    min_x = Some(min_x.map_or(glyph.pos.x, |m: f32| m.min(glyph.pos.x)));
                    max_x = max_x.max(glyph.pos.x + glyph.advance_width);
                }
                char_idx += 1;
            }
            if let Some(min_x) = min_x {
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(origin.x + min_x, rect.top() + row.pos.y + 1.0),
                        egui::pos2(origin.x + max_x, rect.top() + row.pos.y + 17.0),
                    ),
                    CornerRadius::ZERO,
                    p.msg_in_selected.gamma_multiply(0.85),
                );
            }
            if row.row.ends_with_newline {
                char_idx += 1;
            }
        }
    }
    painter.galley(origin, galley.clone(), Color32::WHITE);
    // Emoji inline colorido sobre as células placeholder.
    color_emoji::paint_galley(ui, &painter, origin, &galley, &emojis);
    // Spoiler não revelado: nuvem de pontos sobre o trecho.
    if !revealed {
        let spoiler_ranges: Vec<&SegRange> = ranges
            .iter()
            .filter(|r| r.seg.kinds.contains(&EntityKind::Spoiler))
            .collect();
        if !spoiler_ranges.is_empty() {
            let t = ui.input(|i| i.time);
            let base = if msg.outgoing { p.text_out } else { p.text };
            let mut char_idx = 0usize;
            for row in &galley.rows {
                let mut min_x: Option<f32> = None;
                let mut max_x = 0.0f32;
                for glyph in &row.row.glyphs {
                    if spoiler_ranges.iter().any(|r| r.chars.contains(&char_idx)) {
                        min_x = Some(min_x.map_or(glyph.pos.x, |m: f32| m.min(glyph.pos.x)));
                        max_x = max_x.max(glyph.pos.x + glyph.advance_width);
                    }
                    char_idx += 1;
                }
                if let Some(min_x) = min_x {
                    let cover = egui::Rect::from_min_max(
                        egui::pos2(origin.x + min_x, rect.top() + row.pos.y + 1.0),
                        egui::pos2(origin.x + max_x, rect.top() + row.pos.y + 17.0),
                    );
                    widgets::paint_spoiler_cover(
                        &painter,
                        cover,
                        t,
                        (msg.id as u32) ^ (cover.left() as u32),
                        base,
                    );
                }
                if row.row.ends_with_newline {
                    char_idx += 1;
                }
            }
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
    }
    // Clique/hover: char sob o ponteiro → segmento.
    let hover_pos = resp.hover_pos().or_else(|| resp.interact_pointer_pos());
    let hover_cursor = hover_pos.map(|pos| galley.cursor_from_pos(pos - origin).index);
    let hover_seg = hover_cursor.and_then(|idx| ranges.iter().find(|r| r.chars.contains(&idx)));
    if let Some(sr) = hover_seg {
        if seg_is_link(&sr.seg) || sr.seg.kinds.contains(&EntityKind::Spoiler) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            // Link sublinha no hover, como o oficial.
            if seg_is_link(&sr.seg) {
                let link = if msg.outgoing { p.link_out } else { p.link_in };
                let mut char_idx = 0usize;
                for row in &galley.rows {
                    let mut min_x: Option<f32> = None;
                    let mut max_x = 0.0f32;
                    for glyph in &row.row.glyphs {
                        if sr.chars.contains(&char_idx) {
                            min_x = Some(min_x.map_or(glyph.pos.x, |m: f32| m.min(glyph.pos.x)));
                            max_x = max_x.max(glyph.pos.x + glyph.advance_width);
                        }
                        char_idx += 1;
                    }
                    if let Some(min_x) = min_x {
                        let y = rect.top() + row.pos.y + 15.5;
                        painter.line_segment(
                            [
                                egui::pos2(origin.x + min_x, y),
                                egui::pos2(origin.x + max_x, y),
                            ],
                            egui::Stroke::new(1.0_f32, link),
                        );
                    }
                    if row.row.ends_with_newline {
                        char_idx += 1;
                    }
                }
            }
        } else {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        if sr.seg.kinds.contains(&EntityKind::CustomEmoji) {
            resp.clone().on_hover_text("emoji customizado");
        }
    }
    // Botão copiar do bloco pre (hover, canto superior direito).
    let mut pre_copy_rect = egui::Rect::NOTHING;
    if let (Some(bg), Some(sr)) = (pre_rect, hover_seg) {
        if sr.seg.kinds.contains(&EntityKind::Pre) {
            pre_copy_rect = egui::Rect::from_min_size(
                egui::pos2(bg.right() - 58.0, bg.top() + 3.0),
                Vec2::new(54.0, 18.0),
            );
            painter.rect_filled(pre_copy_rect, CornerRadius::same(4), p.panel);
            painter.text(
                pre_copy_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Copiar",
                egui::FontId::proportional(11.0),
                if msg.outgoing { p.text_out } else { p.text },
            );
        }
    }
    // Arrastar seleciona; clique simples limpa a seleção.
    if resp.drag_started() {
        if let Some(idx) = hover_cursor {
            ui.ctx()
                .data_mut(|d| d.insert_temp(sel_id, (msg.id, msg.date, idx, idx)));
        }
    } else if resp.dragged() {
        if let (Some(idx), Some((id, date, anchor, _))) = (hover_cursor, selection) {
            if id == msg.id && date == msg.date {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(sel_id, (id, date, anchor, idx)));
            }
        }
    }
    // Ctrl+C copia a seleção desta mensagem.
    if let Some((sel_start, sel_end)) = my_selection.filter(|(a, b)| a != b) {
        let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if copy {
            let mut out = String::new();
            for (i, c) in job_text.chars().enumerate() {
                if (sel_start..sel_end).contains(&i) {
                    if let Some((_, emoji)) = emojis.iter().find(|(idx, _)| *idx == i) {
                        out.push_str(emoji);
                    } else {
                        out.push(c);
                    }
                }
            }
            ui.ctx().copy_text(out);
        }
    }
    if resp.clicked() {
        let click_pos = resp.interact_pointer_pos();
        if click_pos.is_some_and(|pos| pre_copy_rect.contains(pos)) {
            if let Some(sr) = hover_seg {
                *action = Some(MsgAction::Copy(sr.seg.text.clone()));
            }
            return rect;
        }
        ui.ctx().data_mut(|d| {
            d.remove::<(i32, i64, usize, usize)>(sel_id);
        });
        if let Some(sr) = hover_seg {
            let seg = &sr.seg;
            if seg.kinds.contains(&EntityKind::Spoiler) {
                let id = egui::Id::new(("spoiler", msg.id, msg.date));
                ui.ctx().data_mut(|d| d.insert_temp(id, !revealed));
            } else if seg_is_link(seg) {
                let text = seg.text.trim();
                if seg.kinds.contains(&EntityKind::Mention)
                    || seg.kinds.contains(&EntityKind::MentionName)
                {
                    let target = seg
                        .user_id
                        .clone()
                        .unwrap_or_else(|| text.trim_start_matches('@').to_string());
                    *action = Some(MsgAction::OpenChat(target));
                } else if seg.kinds.contains(&EntityKind::BotCommand) {
                    *action = Some(MsgAction::SendText(text.to_string()));
                } else if seg.kinds.contains(&EntityKind::Hashtag)
                    || seg.kinds.contains(&EntityKind::Cashtag)
                {
                    *action = Some(MsgAction::Copy(text.to_string()));
                } else {
                    let url = seg.url.clone().unwrap_or_else(|| {
                        if text.contains("://") || text.starts_with("tg:") {
                            text.to_string()
                        } else if seg.kinds.contains(&EntityKind::Email) {
                            format!("mailto:{text}")
                        } else {
                            format!("https://{text}")
                        }
                    });
                    *action = Some(MsgAction::OpenUrl(url));
                }
            }
        }
    }
    rect
}

/// Cartão de mídia simples inline (foto/vídeo/voz/arquivo/geo/...).
/// Download/viewer completo é da wave de mídia; aqui o clique baixa.
fn media_card(ui: &mut egui::Ui, msg: &MessageItem, p: Palette, action: &mut Option<MsgAction>) {
    let Some(media) = &msg.media else {
        if let Some(label) = &msg.media_label {
            // Sem botão stock: cartão de documento clicável.
            if widgets::document_card(ui, p, label, "", msg.outgoing, None).clicked() {
                *action = Some(MsgAction::Download(msg.id));
            }
        }
        return;
    };
    match media.kind {
        MediaKind::Document | MediaKind::Audio => {
            let name = media
                .file_name
                .clone()
                .or_else(|| media.title.clone())
                .unwrap_or_else(|| media.kind.label().to_string());
            let size = media
                .file_size
                .map(file_size_label)
                .unwrap_or_else(|| media.mime_type.clone().unwrap_or_default());
            if widgets::document_card(ui, p, &name, &size, msg.outgoing, None).clicked() {
                *action = Some(MsgAction::Download(msg.id));
            }
        }
        MediaKind::Voice | MediaKind::RoundVideo => {
            ui.horizontal(|ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(44.0), egui::Sense::click());
                ui.painter().circle_filled(
                    rect.center(),
                    22.0,
                    if msg.outgoing {
                        p.file_out_bg
                    } else {
                        p.file_in_bg
                    },
                );
                Icon::Play.draw(ui.painter(), rect.shrink(13.0), Color32::WHITE);
                if resp.clicked() {
                    *action = Some(MsgAction::Download(msg.id));
                }
                let levels: Vec<f32> = media
                    .waveform
                    .as_ref()
                    .map(|w| w.iter().map(|b| f32::from(*b) / 31.0).collect())
                    .unwrap_or_else(|| vec![0.4; 32]);
                let (wave, _) =
                    ui.allocate_exact_size(Vec2::new(150.0, 24.0), egui::Sense::hover());
                widgets::paint_waveform(ui.painter(), wave, p, &levels, 0.0, msg.outgoing);
                ui.label(
                    RichText::new(duration_label(media.duration_secs.unwrap_or(0.0)))
                        .size(12.0)
                        .color(p.muted),
                );
            });
        }
        MediaKind::Photo | MediaKind::Video | MediaKind::Gif => {
            let (w, h) = media_dimensions(media.width, media.height);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::click());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), p.chip.gamma_multiply(0.8));
            let icon = match media.kind {
                MediaKind::Photo => Icon::Image,
                MediaKind::Gif => Icon::Gif,
                _ => Icon::Play,
            };
            icon.draw(
                ui.painter(),
                rect.shrink2(Vec2::new(w / 2.0 - 18.0, h / 2.0 - 18.0)),
                p.icon_fg,
            );
            if media.spoiler {
                let t = ui.input(|i| i.time);
                widgets::paint_spoiler_cover(ui.painter(), rect, t, msg.id as u32, Color32::WHITE);
            }
            let badge = match media.kind {
                MediaKind::Gif => "GIF".to_string(),
                MediaKind::Video => duration_label(media.duration_secs.unwrap_or(0.0)),
                _ => String::new(),
            };
            if !badge.is_empty() {
                let pos = rect.left_bottom() + Vec2::new(8.0, -12.0);
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(pos, Vec2::new(44.0, 18.0)),
                    CornerRadius::same(9),
                    Color32::from_black_alpha(140),
                );
                ui.painter().text(
                    pos,
                    egui::Align2::CENTER_CENTER,
                    badge,
                    theme::semibold(11.0),
                    Color32::WHITE,
                );
            }
            if resp.clicked() {
                *action = Some(MsgAction::Download(msg.id));
            }
        }
        MediaKind::Sticker => {}
        _ => {
            let label = media
                .name
                .clone()
                .unwrap_or_else(|| media.kind.label().to_string());
            let sub = media.description.clone().unwrap_or_default();
            let resp = ui
                .vertical(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.label(
                        RichText::new(format!("{} · {label}", media.kind.label()))
                            .font(theme::semibold(13.0))
                            .color(p.text),
                    );
                    if !sub.is_empty() {
                        ui.label(RichText::new(sub).size(12.0).color(p.muted));
                    }
                })
                .response
                .interact(egui::Sense::click());
            if resp.clicked() {
                *action = Some(MsgAction::Download(msg.id));
            }
        }
    }
}

/// Teto da bolha: 430, descontadas as margens externas
/// (16 própria / 56 oposta / inset de grupo 54).
fn bubble_max_width(avail: f32, left_inset: f32, right_inset: f32) -> f32 {
    let w = avail - left_inset - right_inset;
    if w.is_nan() {
        theme::metrics::BUBBLE_MAX
    } else {
        w.clamp(140.0, theme::metrics::BUBBLE_MAX)
    }
}

/// O meta cabe inline na última linha do texto?
fn meta_inline_fits(last_line_w: f32, meta_w: f32, content_w: f32) -> bool {
    // msgDateSpace: 12 entre a última linha e o meta.
    last_line_w + 12.0 + meta_w <= content_w + 0.5
}

/// Largura do meta (hora + checks/relógio + views/forwards/pin/
/// silenciosa/editada/stars) em fonte 11.
fn meta_width(ui: &egui::Ui, msg: &MessageItem) -> f32 {
    let mut w = widgets::measure_text(
        ui.painter(),
        &hh_mm(msg.date, 0),
        egui::FontId::proportional(11.0),
    );
    if msg.edited {
        w += widgets::measure_text(ui.painter(), "editada ", egui::FontId::proportional(11.0));
    }
    if msg.outgoing {
        w += 4.0 + 16.0; // respiro + checks/relógio
    }
    if let Some(views) = msg.views {
        w += 6.0
            + 14.0
            + 2.0
            + widgets::measure_text(
                ui.painter(),
                &format_count(views),
                egui::FontId::proportional(11.0),
            );
    }
    if let Some(forwards) = msg.forwards.filter(|f| *f > 0) {
        w += 6.0
            + 14.0
            + 2.0
            + widgets::measure_text(
                ui.painter(),
                &format_count(forwards),
                egui::FontId::proportional(11.0),
            );
    }
    if msg.pinned {
        w += 6.0 + 13.0;
    }
    if msg.silent {
        w += 6.0 + 13.0;
    }
    if let Some(stars) = msg.paid_stars {
        w += 6.0
            + widgets::measure_text(
                ui.painter(),
                &format!("⭐ {stars}"),
                egui::FontId::proportional(11.0),
            );
    }
    w
}

/// Pinta o meta terminando em `right`, com a base em `bottom`.
/// Sobre mídia/sticker (`on_media`) vai numa pílula escura
/// `msgDateImgBg/Fg` sobreposta; na bolha, cores `msgIn/OutDateFg`
/// + `historyOutIconFg` (checks) / `historySendingOutIconFg` (relógio).
#[allow(clippy::too_many_arguments)]
fn paint_meta(
    ui: &egui::Ui,
    right: f32,
    bottom: f32,
    msg: &MessageItem,
    offset: i64,
    p: Palette,
    pending: bool,
    read_outbox_max_id: i32,
    on_media: bool,
) {
    let painter = ui.painter();
    let w = meta_width(ui, msg);
    let height = 14.0;
    let (right, bottom) = if on_media {
        // Selo sobre mídia: h18, raio 9, padding x8
        // (`msgDateImgPadding`).
        let pill = egui::Rect::from_min_max(
            egui::pos2(right - w - 16.0, bottom - 18.0),
            egui::pos2(right, bottom),
        );
        painter.rect_filled(pill, CornerRadius::same(9), p.date_img_bg);
        (right - 8.0, bottom - 2.0)
    } else {
        (right, bottom)
    };
    let date_color = if on_media {
        p.date_img_fg
    } else if msg.outgoing {
        p.msg_date_out
    } else {
        p.msg_date_in
    };
    let mut x = right - w;
    let cy = bottom - height / 2.0;
    let icon = |x: &mut f32, icon: Icon, size: f32, color: Color32| {
        icon.draw(
            painter,
            egui::Rect::from_center_size(egui::pos2(*x + size / 2.0, cy), Vec2::splat(size)),
            color,
        );
        *x += size;
    };
    let text = |x: &mut f32, s: &str| {
        let tw = widgets::measure_text(painter, s, egui::FontId::proportional(11.0));
        painter.text(
            egui::pos2(*x, cy),
            egui::Align2::LEFT_CENTER,
            s,
            egui::FontId::proportional(11.0),
            date_color,
        );
        *x += tw;
    };
    if msg.pinned {
        icon(&mut x, Icon::Pin, 13.0, date_color);
        x += 6.0;
    }
    if msg.silent {
        icon(&mut x, Icon::Mute, 13.0, date_color);
        x += 6.0;
    }
    if let Some(views) = msg.views {
        icon(&mut x, Icon::Eye, 14.0, date_color);
        x += 2.0;
        text(&mut x, &format_count(views));
        x += 6.0;
    }
    if let Some(forwards) = msg.forwards.filter(|f| *f > 0) {
        icon(&mut x, Icon::Forward, 14.0, date_color);
        x += 2.0;
        text(&mut x, &format_count(forwards));
        x += 6.0;
    }
    if let Some(stars) = msg.paid_stars {
        text(&mut x, &format!("⭐ {stars}"));
        x += 6.0;
    }
    if msg.edited {
        text(&mut x, "editada ");
    }
    text(&mut x, &hh_mm(msg.date, offset));
    if msg.outgoing {
        x += 4.0;
        let state = if pending {
            widgets::SendState::Sending
        } else if msg.id <= read_outbox_max_id {
            widgets::SendState::Read
        } else {
            widgets::SendState::Sent
        };
        let color = if on_media {
            p.date_img_fg
        } else if pending {
            p.sending_out_fg
        } else {
            p.checks
        };
        widgets::paint_send_state(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 8.0, cy), Vec2::new(16.0, 11.0)),
            state,
            color,
        );
    }
    // Tooltip com data completa é do chamador (rect do meta).
    let _ = x;
}

/// Cauda da última bolha do grupo, projetada para fora do canto
/// inferior (em direção ao avatar/lado próprio).
fn paint_tail(painter: &egui::Painter, rect: egui::Rect, outgoing: bool, fill: Color32) {
    let (tip_x, inner_x, edge_x) = if outgoing {
        (rect.right() + 7.0, rect.right() - 8.0, rect.right())
    } else {
        (rect.left() - 7.0, rect.left() + 8.0, rect.left())
    };
    // Curva quadrática do topo da cauda até a ponta.
    let p0 = egui::pos2(edge_x, rect.bottom() - 14.0);
    let ctrl = egui::pos2(edge_x + (tip_x - edge_x) * 0.25, rect.bottom() - 1.0);
    let p1 = egui::pos2(tip_x, rect.bottom());
    let mut pts = vec![egui::pos2(inner_x, rect.bottom()), p1];
    for i in (1..8).rev() {
        let t = i as f32 / 8.0;
        let a = p0 + (ctrl - p0) * t;
        let b = ctrl + (p1 - ctrl) * t;
        pts.push(a + (b - a) * t);
    }
    pts.push(p0);
    painter.add(egui::Shape::convex_polygon(pts, fill, egui::Stroke::NONE));
}

/// Thumb 36px do reply: imagem decodificada (cache de textura
/// por chave+tamanho) ou placeholder com spinner enquanto baixa.
fn paint_reply_thumb(
    ui: &mut egui::Ui,
    p: Palette,
    rect: egui::Rect,
    key: &str,
    bytes: Option<&[u8]>,
) {
    let Some(bytes) = bytes else {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), p.chip);
        let time = ui.input(|i| i.time);
        widgets::paint_radial_loader(ui.painter(), rect.center(), 7.0, time, p.accent_text);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
        return;
    };
    let tex_id = egui::Id::new(("reply-thumb", key, bytes.len()));
    let tex = ui
        .ctx()
        .data_mut(|d| d.get_temp::<egui::TextureHandle>(tex_id));
    let tex = match tex {
        Some(tex) => Some(tex),
        None => image::load_from_memory(bytes).ok().map(|img| {
            let rgba = img.thumbnail(96, 96).to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            let handle = ui.ctx().load_texture(
                format!("reply-thumb-{key}"),
                color,
                egui::TextureOptions::LINEAR,
            );
            ui.ctx().data_mut(|d| d.insert_temp(tex_id, handle.clone()));
            handle
        }),
    };
    match tex {
        Some(tex) => media_ui::paint_rounded_image(
            ui.painter(),
            rect,
            CornerRadius::same(4),
            tex.id(),
            Color32::WHITE,
        ),
        None => {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), p.chip);
        }
    }
}

/// Bolha de mensagem oficial: shrink-wrap (largura = conteúdo +
/// padding 11/8, teto 430, margens 16 própria / 56 oposta, inset
/// de grupo 54 = avatar x14 ⌀33 + respiro), mídia bleed, meta
/// inline na última linha, reações dentro da bolha, cauda na
/// última do grupo. Sticker/round/emoji único sem bolha.
/// Devolve (ação, evento de mídia, rect da bolha).
#[allow(clippy::too_many_arguments)]
fn bubble(
    ui: &mut egui::Ui,
    msg: &MessageItem,
    offset: i64,
    p: Palette,
    read_outbox_max_id: i32,
    bctx: &BubbleCtx,
    sticker_player: &mut StickerPlayer,
    font_scale: f32,
    media_state: &mut media_ui::MediaUiState,
) -> (Option<MsgAction>, media_ui::MediaEvent, egui::Rect) {
    let avail = ui.available_width();
    let group_in = bctx.show_sender && !msg.outgoing;
    let left_inset = if msg.outgoing {
        56.0
    } else if group_in {
        54.0
    } else {
        16.0
    };
    let right_inset =
        (if msg.outgoing { 16.0 } else { 56.0 }) + if bctx.selection_mode { 36.0 } else { 0.0 };
    let max_bubble = bubble_max_width(avail, left_inset, right_inset);
    let content_max = (max_bubble - 22.0).max(100.0);
    let mut action: Option<MsgAction> = None;
    let mut media_event = media_ui::MediaEvent::None;

    let media = msg.media.as_ref();
    let is_sticker = msg.media_label.as_deref() == Some("sticker")
        || media.is_some_and(|m| m.kind == MediaKind::Sticker);
    let is_round = media.is_some_and(|m| {
        m.kind == MediaKind::RoundVideo || (m.kind == MediaKind::Video && m.round)
    });
    let is_bleed = !is_sticker
        && !is_round
        && (bctx.album.is_some()
            || media.is_some_and(|m| {
                matches!(m.kind, MediaKind::Photo | MediaKind::Video | MediaKind::Gif)
            }));
    let is_filelike = !is_sticker
        && !is_round
        && !is_bleed
        && media.is_some_and(|m| {
            matches!(
                m.kind,
                MediaKind::Document | MediaKind::Audio | MediaKind::Voice
            )
        });
    let big_emoji = bctx.large_emoji
        && is_single_emoji(&msg.text)
        && media.is_none()
        && msg.reply_preview.is_none()
        && msg.forwarded_from.is_none();
    let has_header = msg.forwarded_from.is_some()
        || msg.via_bot_name.is_some()
        || msg.reply_preview.is_some()
        || (bctx.show_sender
            && bctx.first_in_group
            && !msg.outgoing
            && msg.forwarded_from.is_none()
            && msg.sender.is_some());
    let has_caption = !msg.text.is_empty() && !big_emoji;
    let has_reactions = !msg.reactions.is_empty();
    let meta_w = meta_width(ui, msg);

    // ---- largura shrink-wrap por tipo ----
    let mut media_size = Vec2::ZERO;
    let width: f32 = if is_sticker {
        let cap = (256.0 * font_scale).clamp(96.0, 320.0);
        let (mw, mh) = media
            .map(|m| {
                (
                    m.width.or(m.thumb_width).unwrap_or(512) as f32,
                    m.height.or(m.thumb_height).unwrap_or(512) as f32,
                )
            })
            .unwrap_or((512.0, 512.0));
        media_size = media_ui::aspect_fit(mw, mh, cap, cap);
        // aspect_fit tem piso de foto; sticker pequeno mantém aspecto.
        let scale = (cap / mw.max(1.0)).min(cap / mh.max(1.0)).min(1.0);
        if mw * scale >= 40.0 {
            media_size = Vec2::new(mw * scale, mh * scale);
        }
        media_size.x
    } else if is_round {
        media_size = Vec2::splat(240.0f32.min(max_bubble));
        media_size.x
    } else if big_emoji {
        48.0
    } else if is_bleed {
        media_size = if let Some(album) = &bctx.album {
            let w = max_bubble;
            let rects = media_ui::album_layout_aspects(&media_ui::album_aspects(album), w, 2.0);
            Vec2::new(w, media_ui::album_height(&rects))
        } else {
            media_ui::bubble_media_size(media.expect("bleed tem mídia"), max_bubble)
        };
        let mut w = media_size.x;
        if has_caption || has_header || has_reactions {
            w = w.max(200.0).min(max_bubble);
            if w > media_size.x && bctx.album.is_none() {
                media_size.y *= w / media_size.x;
                media_size.x = w;
            }
        }
        w
    } else {
        // Conteúdo com padding (11,8): mede cada bloco.
        let mut content_w: f32 = 0.0;
        if let Some(fwd) = &msg.forwarded_from {
            let name = fwd.sender_name.as_deref().unwrap_or("origem oculta");
            content_w = content_w.max(
                widgets::measure_text(
                    ui.painter(),
                    "Encaminhado de ",
                    egui::FontId::proportional(13.0),
                ) + widgets::measure_text(ui.painter(), name, theme::semibold(13.0)),
            );
        }
        if let Some(bot) = &msg.via_bot_name {
            content_w = content_w.max(widgets::measure_text(
                ui.painter(),
                &format!("via @{bot}"),
                theme::semibold(13.0),
            ));
        }
        if bctx.show_sender && bctx.first_in_group && !msg.outgoing && msg.forwarded_from.is_none()
        {
            if let Some(sender) = &msg.sender {
                content_w = content_w.max(widgets::measure_text(
                    ui.painter(),
                    sender,
                    theme::semibold(13.0),
                ));
            }
        }
        if msg.reply_preview.is_some() {
            let thumb_w = if msg.reply_thumb.is_some() || bctx.reply_thumb_loading {
                40.0
            } else {
                0.0
            };
            let mut reply_w = 0.0f32;
            if let Some(author) = &msg.reply_sender {
                reply_w = reply_w.max(widgets::measure_text(
                    ui.painter(),
                    author,
                    theme::semibold(13.0),
                ));
            }
            let quote = msg
                .quote_text
                .as_deref()
                .or(msg.reply_preview.as_deref())
                .unwrap_or_default();
            reply_w = reply_w.max(widgets::measure_text(
                ui.painter(),
                &quote.replace('\n', " "),
                egui::FontId::proportional(13.0),
            ));
            // Barra 2 + respiros internos 8+8 (+ thumb).
            content_w = content_w.max((reply_w + 18.0 + thumb_w).min(content_max));
        }
        if is_filelike {
            let m = media.expect("filelike tem mídia");
            let file_content = match m.kind {
                MediaKind::Voice => {
                    let dur = m.duration_secs.unwrap_or(10.0) as f32;
                    let wave = (130.0 + dur * 1.6).clamp(140.0, 250.0);
                    55.0 + wave
                }
                MediaKind::Audio => {
                    let title = m
                        .title
                        .clone()
                        .or_else(|| m.file_name.clone())
                        .unwrap_or_else(|| "Áudio".into());
                    let sub = format!(
                        "{} · {}",
                        m.performer.clone().unwrap_or_default(),
                        duration_label(m.duration_secs.unwrap_or(0.0))
                    );
                    55.0 + widgets::measure_text(ui.painter(), &title, theme::semibold(13.0)).max(
                        widgets::measure_text(ui.painter(), &sub, egui::FontId::proportional(12.0)),
                    )
                }
                _ => {
                    let name = m
                        .file_name
                        .clone()
                        .or_else(|| m.title.clone())
                        .unwrap_or_else(|| "documento".into());
                    let size = m
                        .file_size
                        .map(file_size_label)
                        .unwrap_or_else(|| m.mime_type.clone().unwrap_or_default());
                    // Nome, ou tamanho + meta na mesma linha.
                    55.0 + widgets::measure_text(ui.painter(), &name, theme::semibold(13.0)).max(
                        widgets::measure_text(
                            ui.painter(),
                            &size,
                            egui::FontId::proportional(12.0),
                        ) + 8.0
                            + meta_w,
                    )
                }
            };
            let file_min = if m.kind == MediaKind::Voice {
                200.0
            } else {
                246.0
            };
            content_w = content_w.max(file_content.clamp(file_min, content_max));
        } else if media.is_some() || msg.media_label.is_some() {
            // Cartão fallback (geo/contato/rótulo): largura própria.
            content_w = content_w.max(246.0f32.min(content_max));
        }
        if msg.poll.is_some() {
            content_w = content_w.max(300.0f32.min(content_max));
        }
        if msg.webpage.is_some() {
            content_w = content_w.max(320.0f32.min(content_max));
        }
        if let Some(checklist) = &msg.checklist {
            let mut w =
                widgets::measure_text(ui.painter(), &checklist.title, theme::semibold(13.0));
            for item in &checklist.items {
                w = w.max(
                    28.0 + widgets::measure_text(
                        ui.painter(),
                        &item.title,
                        egui::FontId::proportional(13.0),
                    ),
                );
            }
            content_w = content_w.max(w.min(content_max));
        }
        if msg.reply_markup.is_some() || !msg.web_app_buttons.is_empty() {
            content_w = content_w.max(260.0f32.min(content_max));
        }
        // Texto: galley medido no teto; meta inline se couber na
        // última linha (alargando a bolha só o necessário).
        let mut meta_inline = false;
        if has_caption {
            let galley = measure_text_galley(ui, msg, p, content_max);
            content_w = content_w.max(galley.size().x);
            let last_w = galley.rows.last().map_or(0.0, |r| r.row.size.x);
            let extra_blocks = msg.poll.is_some()
                || msg.checklist.is_some()
                || msg.webpage.is_some()
                || is_filelike;
            if !has_reactions && !extra_blocks && last_w + 12.0 + meta_w <= content_max {
                content_w = content_w.max(last_w + 12.0 + meta_w);
                meta_inline = true;
            }
        }
        if has_reactions {
            let chips_w: f32 = msg
                .reactions
                .iter()
                .map(|r| widgets::reaction_chip_width(ui, r.count.max(0) as u32))
                .sum::<f32>()
                + 6.0 * (msg.reactions.len().saturating_sub(1)) as f32;
            content_w = content_w.max(chips_w.min(content_max));
            if chips_w + 12.0 + meta_w <= content_max {
                content_w = content_w.max(chips_w + 12.0 + meta_w);
            }
        }
        if !has_caption && !is_filelike && media.is_none() && msg.media_label.is_none() {
            content_w = content_w.max(meta_w);
        }
        let _ = meta_inline;
        (content_w + 22.0).clamp(64.0, max_bubble)
    };
    let content_w = (width - 22.0).max(40.0);
    let x_offset = if msg.outgoing {
        (avail - right_inset - width).max(left_inset)
    } else {
        left_inset
    };

    let r = bctx.bubble_radius.clamp(0.0, 18.0) as u8;
    let tail_corner = if bctx.last_in_group { 0 } else { r };
    let radius = if msg.outgoing {
        CornerRadius {
            nw: r,
            ne: r,
            sw: r,
            se: tail_corner,
        }
    } else {
        CornerRadius {
            nw: r,
            ne: r,
            sw: tail_corner,
            se: r,
        }
    };
    let fill = if bctx.selected {
        if msg.outgoing {
            p.msg_out_selected
        } else {
            p.msg_in_selected
        }
    } else if msg.outgoing {
        p.bubble_out
    } else {
        p.bubble
    };
    let no_bubble = is_sticker || is_round || big_emoji;

    let mut bubble_rect = egui::Rect::NOTHING;
    let mut text_rect: Option<egui::Rect> = None;
    let mut media_rect: Option<egui::Rect> = None;
    let mut reactions_rect: Option<egui::Rect> = None;
    let mut frame_resp: Option<egui::Response> = None;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.add_space(x_offset);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.set_width(width);
            if no_bubble {
                // Sticker / round / emoji único: sem fundo nem padding.
                let (rect, _) = ui.allocate_exact_size(
                    if big_emoji {
                        Vec2::splat(48.0)
                    } else {
                        media_size
                    },
                    egui::Sense::hover(),
                );
                bubble_rect = rect;
                media_rect = Some(rect);
                if is_sticker {
                    let tex = match &msg.sticker {
                        Some(info) if ui.is_rect_visible(rect) => sticker_player.texture(
                            ui.ctx(),
                            &info.id,
                            media_size.x.max(media_size.y),
                        ),
                        _ => None,
                    };
                    match tex {
                        Some(tex) => {
                            ui.painter().image(
                                tex.id(),
                                rect,
                                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        None => {
                            let emoji = msg
                                .sticker
                                .as_ref()
                                .map(|info| info.emoji.clone())
                                .unwrap_or_else(|| msg.text.clone());
                            if !color_emoji::paint_in(ui, rect, &emoji) {
                                ui.put(
                                    rect,
                                    egui::Label::new(
                                        RichText::new(emoji_display(&emoji))
                                            .size(media_size.y * 0.7),
                                    ),
                                );
                            }
                        }
                    }
                } else if is_round {
                    let m = media.expect("round tem mídia");
                    let key = media_ui::media_key(&bctx.chat_id, msg);
                    // media_widget aloca o próprio rect; desenha sobre
                    // o rect reservado via scope posicionado.
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    media_event = media_ui::media_widget_for(
                        &mut child,
                        media_state,
                        p,
                        &key,
                        m,
                        bctx.local_path.as_deref(),
                        media_size.x,
                        msg.outgoing,
                        CornerRadius::ZERO,
                    );
                } else if !color_emoji::paint_in(ui, rect, msg.text.trim()) {
                    ui.put(
                        rect,
                        egui::Label::new(RichText::new(emoji_display(&msg.text)).size(44.0)),
                    );
                }
                if has_caption && is_round {
                    let mut cap = msg.clone();
                    cap.media = None;
                    text_rect = Some(entity_text(ui, &cap, p, &mut action, width));
                }
            } else {
                let frame = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(radius)
                    .inner_margin(egui::Margin::ZERO);
                let inner = frame.show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.set_width(width);
                    // ---- cabeçalho (forward/via/remetente/reply) ----
                    if has_header {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.add_space(11.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                ui.set_width(content_w);
                                ui.add_space(8.0);
                                if let Some(fwd) = &msg.forwarded_from {
                                    let name = fwd
                                        .sender_name
                                        .clone()
                                        .unwrap_or_else(|| "origem oculta".into());
                                    let service = if msg.outgoing {
                                        p.service_out_fg
                                    } else {
                                        p.service_in_fg
                                    };
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(content_w, 18.0),
                                        egui::Sense::click(),
                                    );
                                    let prefix = "Encaminhado de ";
                                    let prefix_w = widgets::measure_text(
                                        ui.painter(),
                                        prefix,
                                        egui::FontId::proportional(13.0),
                                    );
                                    ui.painter().text(
                                        egui::pos2(rect.left(), rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        prefix,
                                        egui::FontId::proportional(13.0),
                                        service,
                                    );
                                    color_emoji::paint_line(
                                        ui,
                                        egui::pos2(rect.left() + prefix_w, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        &name,
                                        theme::semibold(13.0),
                                        if msg.outgoing { p.link_out } else { p.link_in },
                                        Some((content_w - prefix_w).max(0.0)),
                                    );
                                    if resp.clicked() {
                                        if let Some(id) = &fwd.sender_id {
                                            action = Some(MsgAction::OpenChat(id.clone()));
                                        }
                                    }
                                }
                                if let Some(bot) = &msg.via_bot_name {
                                    let service = if msg.outgoing {
                                        p.service_out_fg
                                    } else {
                                        p.service_in_fg
                                    };
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::new(content_w, 18.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().text(
                                        egui::pos2(rect.left(), rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        "via ",
                                        egui::FontId::proportional(13.0),
                                        service,
                                    );
                                    let via_w = widgets::measure_text(
                                        ui.painter(),
                                        "via ",
                                        egui::FontId::proportional(13.0),
                                    );
                                    ui.painter().text(
                                        egui::pos2(rect.left() + via_w, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        format!("@{bot}"),
                                        theme::semibold(13.0),
                                        if msg.outgoing { p.link_out } else { p.link_in },
                                    );
                                }
                                if bctx.show_sender
                                    && bctx.first_in_group
                                    && !msg.outgoing
                                    && msg.forwarded_from.is_none()
                                {
                                    if let Some(sender) = &msg.sender {
                                        let idx = msg
                                            .sender_id
                                            .as_ref()
                                            .map(|id| theme::peer_color_index_for(id, sender))
                                            .unwrap_or_else(|| avatar_color_index(sender));
                                        let (rect, _) = ui.allocate_exact_size(
                                            Vec2::new(content_w, 18.0),
                                            egui::Sense::hover(),
                                        );
                                        color_emoji::paint_line(
                                            ui,
                                            egui::pos2(rect.left(), rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            sender,
                                            theme::semibold(13.0),
                                            p.peer_name(idx),
                                            Some(content_w),
                                        );
                                    }
                                }
                                if let Some(preview) = &msg.reply_preview {
                                    if msg.forwarded_from.is_some()
                                        || msg.via_bot_name.is_some()
                                        || (bctx.show_sender
                                            && bctx.first_in_group
                                            && msg.sender.is_some())
                                    {
                                        ui.add_space(3.0);
                                    }
                                    let block_h = 40.0;
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(content_w, block_h),
                                        egui::Sense::click(),
                                    );
                                    let tint = if msg.outgoing {
                                        p.reply_bg_out
                                    } else {
                                        p.reply_bg_in
                                    };
                                    let bar_color = if msg.outgoing {
                                        p.reply_bar_out
                                    } else {
                                        p.reply_bar_in
                                    };
                                    let service = if msg.outgoing {
                                        p.service_out_fg
                                    } else {
                                        p.service_in_fg
                                    };
                                    ui.painter().rect_filled(rect, CornerRadius::same(4), tint);
                                    ui.painter().rect_filled(
                                        egui::Rect::from_min_size(
                                            rect.min,
                                            Vec2::new(2.0, block_h),
                                        ),
                                        CornerRadius::same(1),
                                        bar_color,
                                    );
                                    let thumb_w =
                                        if msg.reply_thumb.is_some() || bctx.reply_thumb_loading {
                                            40.0
                                        } else {
                                            0.0
                                        };
                                    let text_x = rect.left() + 10.0;
                                    let text_w = (content_w - 18.0 - thumb_w).max(0.0);
                                    if let Some(author) = &msg.reply_sender {
                                        color_emoji::paint_line(
                                            ui,
                                            egui::pos2(text_x, rect.top() + 11.0),
                                            egui::Align2::LEFT_CENTER,
                                            author,
                                            theme::semibold(13.0),
                                            service,
                                            Some(text_w),
                                        );
                                    }
                                    let quote = msg.quote_text.as_deref().unwrap_or(preview);
                                    color_emoji::paint_line(
                                        ui,
                                        egui::pos2(
                                            text_x,
                                            rect.top()
                                                + if msg.reply_sender.is_some() {
                                                    28.0
                                                } else {
                                                    20.0
                                                },
                                        ),
                                        egui::Align2::LEFT_CENTER,
                                        &quote.replace('\n', " "),
                                        egui::FontId::proportional(13.0),
                                        if msg.outgoing { p.text_out } else { p.text },
                                        Some(text_w),
                                    );
                                    if thumb_w > 0.0 {
                                        let thumb_rect = egui::Rect::from_min_size(
                                            egui::pos2(rect.right() - 36.0, rect.top() + 4.0),
                                            Vec2::splat(32.0),
                                        );
                                        paint_reply_thumb(
                                            ui,
                                            p,
                                            thumb_rect,
                                            &format!(
                                                "{}:{}",
                                                bctx.chat_id,
                                                msg.reply_to.unwrap_or(msg.id)
                                            ),
                                            msg.reply_thumb.as_deref(),
                                        );
                                    }
                                    if resp.clicked() {
                                        if let Some(id) = msg.reply_to {
                                            action = Some(MsgAction::JumpTo(id));
                                        }
                                    }
                                }
                                ui.add_space(4.0);
                            });
                            ui.add_space(11.0);
                        });
                    }
                    // ---- mídia bleed (bordas da bolha) ----
                    if is_bleed {
                        let media_corner = CornerRadius {
                            nw: if has_header { 0 } else { r },
                            ne: if has_header { 0 } else { r },
                            sw: if has_caption || has_reactions {
                                0
                            } else if msg.outgoing {
                                r
                            } else {
                                tail_corner
                            },
                            se: if has_caption || has_reactions {
                                0
                            } else if msg.outgoing {
                                tail_corner
                            } else {
                                r
                            },
                        };
                        let allocated = ui.allocate_ui_with_layout(
                            media_size,
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                if let Some(album) = &bctx.album {
                                    media_event = media_ui::album_widget(
                                        ui,
                                        media_state,
                                        p,
                                        album,
                                        media_size.x,
                                        media_corner,
                                    );
                                } else {
                                    media_event = media_ui::media_widget(
                                        ui,
                                        media_state,
                                        p,
                                        &bctx.chat_id,
                                        msg,
                                        bctx.local_path.as_deref(),
                                        media_size.x,
                                        media_corner,
                                    );
                                }
                            },
                        );
                        media_rect = Some(allocated.response.rect);
                    }
                    // ---- conteúdo com padding (11,8) ----
                    let has_body = has_caption
                        || is_filelike
                        || (!is_bleed && (media.is_some() || msg.media_label.is_some()))
                        || msg.poll.is_some()
                        || msg.checklist.is_some()
                        || msg.webpage.is_some();
                    if has_body {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.add_space(11.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                ui.set_width(content_w);
                                ui.add_space(if is_bleed {
                                    6.0
                                } else if !has_header {
                                    8.0
                                } else {
                                    2.0
                                });
                                if is_filelike {
                                    let allocated = ui.allocate_ui_with_layout(
                                        Vec2::new(content_w, 44.0),
                                        Layout::top_down(Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                                            media_event = media_ui::media_widget(
                                                ui,
                                                media_state,
                                                p,
                                                &bctx.chat_id,
                                                msg,
                                                bctx.local_path.as_deref(),
                                                content_w,
                                                CornerRadius::ZERO,
                                            );
                                        },
                                    );
                                    media_rect = Some(allocated.response.rect);
                                } else if !is_bleed
                                    && (media.is_some() || msg.media_label.is_some())
                                {
                                    media_card(ui, msg, p, &mut action);
                                }
                                if has_caption {
                                    if is_filelike || media.is_some() {
                                        ui.add_space(4.0);
                                    }
                                    text_rect =
                                        Some(entity_text(ui, msg, p, &mut action, content_w));
                                }
                                if let Some(checklist) = &msg.checklist {
                                    ui.label(
                                        RichText::new(&checklist.title)
                                            .font(theme::semibold(13.0))
                                            .color(p.text),
                                    );
                                    for item in &checklist.items {
                                        let mut checked = item.completed;
                                        if widgets::checkbox_round(ui, p, &mut checked, &item.title)
                                            .changed()
                                        {
                                            action =
                                                Some(MsgAction::ToggleChecklist(msg.id, item.id));
                                        }
                                    }
                                }
                                if let Some(page) = &msg.webpage {
                                    ui.add_space(4.0);
                                    let resp = ui
                                        .scope(|ui| {
                                            ui.set_max_width(content_w);
                                            widgets::link_preview_card_out(
                                                ui,
                                                p,
                                                page.site_name.as_deref().unwrap_or_default(),
                                                page.title.as_deref().unwrap_or_default(),
                                                page.description.as_deref().unwrap_or_default(),
                                                page.photo_id.is_some(),
                                                msg.outgoing,
                                            );
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if resp.clicked() {
                                        action = Some(MsgAction::OpenUrl(page.url.clone()));
                                    }
                                }
                                if let Some(poll) = &msg.poll {
                                    ui.label(
                                        RichText::new(poll.question.clone())
                                            .color(p.text)
                                            .font(theme::semibold(14.0)),
                                    );
                                    ui.label(
                                        RichText::new(if poll.quiz {
                                            "Quiz"
                                        } else if poll.multiple {
                                            "Enquete · múltipla escolha"
                                        } else {
                                            "Enquete anônima"
                                        })
                                        .color(p.muted)
                                        .size(12.0),
                                    );
                                    ui.add_space(4.0);
                                    for option in &poll.options {
                                        let label = format!(
                                            "{}{} · {:.0}% ({})",
                                            if option.chosen { "✔ " } else { "" },
                                            option.text,
                                            option.percent,
                                            option.votes
                                        );
                                        let resp = egui::Frame::new()
                                            .fill(Color32::from_rgba_unmultiplied(
                                                140, 170, 205, 36,
                                            ))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(egui::Margin::symmetric(9, 6))
                                            .show(ui, |ui| {
                                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                                ui.set_width(content_w - 18.0);
                                                ui.label(
                                                    RichText::new(label).color(p.text).size(13.0),
                                                );
                                                if poll.total_votes > 0 {
                                                    ui.add_space(3.0);
                                                    widgets::progress_bar(
                                                        ui,
                                                        p,
                                                        option.percent / 100.0,
                                                    );
                                                }
                                            })
                                            .response
                                            .interact(egui::Sense::click());
                                        if resp.clicked() && !poll.closed {
                                            action = Some(MsgAction::VotePoll(
                                                msg.id,
                                                vec![option.option.clone()],
                                            ));
                                        }
                                        ui.add_space(4.0);
                                    }
                                    ui.label(
                                        RichText::new(format!("{} votos", poll.total_votes))
                                            .color(p.muted)
                                            .size(11.0),
                                    );
                                }
                                // Reserva da linha do meta quando ele
                                // não cabe inline nem nas reações.
                                let meta_needs_row = !has_reactions
                                    && !(is_filelike && !has_caption)
                                    && !(has_caption
                                        && text_rect.is_some()
                                        && msg.poll.is_none()
                                        && msg.checklist.is_none()
                                        && msg.webpage.is_none()
                                        && !is_filelike
                                        && {
                                            let galley = measure_text_galley(ui, msg, p, content_w);
                                            let last_w =
                                                galley.rows.last().map_or(0.0, |r| r.row.size.x);
                                            last_w + 12.0 + meta_w <= content_w + 0.5
                                        });
                                if meta_needs_row {
                                    ui.add_space(14.0);
                                }
                                ui.add_space(if has_reactions { 4.0 } else { 8.0 });
                            });
                            ui.add_space(11.0);
                        });
                    }
                    // ---- reações dentro da bolha, acima do meta ----
                    if has_reactions {
                        if !has_body {
                            ui.add_space(8.0);
                        }
                        // Layout manual dos chips (altura exata, sem
                        // spacing vazado do horizontal_wrapped).
                        let chip_widths: Vec<f32> = msg
                            .reactions
                            .iter()
                            .map(|r| widgets::reaction_chip_width(ui, r.count.max(0) as u32))
                            .collect();
                        let mut rows = 1usize;
                        let mut row_w = 0.0f32;
                        for w in &chip_widths {
                            if row_w > 0.0 && row_w + 6.0 + w > content_w {
                                rows += 1;
                                row_w = *w;
                            } else {
                                row_w += if row_w > 0.0 { 6.0 } else { 0.0 } + w;
                            }
                        }
                        let chips_h = rows as f32 * 24.0 + (rows - 1) as f32 * 4.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.add_space(11.0);
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(content_w, chips_h),
                                egui::Sense::hover(),
                            );
                            reactions_rect = Some(rect);
                            let mut cx = rect.left();
                            let mut cy = rect.top();
                            for (reaction, w) in msg.reactions.iter().zip(&chip_widths) {
                                if cx > rect.left() && cx + w > rect.right() + 0.5 {
                                    cx = rect.left();
                                    cy += 28.0;
                                }
                                let chip_rect = egui::Rect::from_min_size(
                                    egui::pos2(cx, cy),
                                    Vec2::new(*w, 24.0),
                                );
                                let mut child = ui.new_child(
                                    egui::UiBuilder::new()
                                        .max_rect(chip_rect)
                                        .layout(Layout::left_to_right(Align::TOP)),
                                );
                                child.spacing_mut().item_spacing = Vec2::ZERO;
                                let resp = widgets::reaction_chip(
                                    &mut child,
                                    p,
                                    &emoji_display(&reaction.emoji),
                                    reaction.count.max(0) as u32,
                                    reaction.chosen,
                                    msg.outgoing,
                                );
                                let peers: Vec<&str> = msg
                                    .reaction_peers
                                    .iter()
                                    .filter(|rp| rp.emoji == reaction.emoji)
                                    .map(|rp| rp.peer_id.as_str())
                                    .collect();
                                if !peers.is_empty() {
                                    resp.clone().on_hover_text(peers.join(", "));
                                }
                                if resp.clicked() {
                                    action = Some(MsgAction::React(
                                        msg.id,
                                        if reaction.chosen {
                                            None
                                        } else {
                                            Some(reaction.emoji.clone())
                                        },
                                    ));
                                }
                                cx += w + 6.0;
                            }
                            ui.add_space(11.0);
                        });
                        // Respiro inferior; se o meta não couber na
                        // linha dos chips, reserva a linha dele.
                        let chips_w: f32 = chip_widths.iter().sum::<f32>()
                            + 6.0 * (msg.reactions.len().saturating_sub(1)) as f32;
                        ui.add_space(if chips_w + 12.0 + meta_w <= content_w + 0.5 {
                            8.0
                        } else {
                            22.0
                        });
                    }
                    if !has_body && !has_reactions && !is_bleed {
                        ui.add_space(16.0);
                    }
                });
                bubble_rect = inner.response.rect;
                frame_resp = Some(inner.response);
            }

            // ---- meta ----
            if no_bubble {
                if let Some(rect) = media_rect {
                    let meta_right = if big_emoji && msg.outgoing {
                        rect.left() - 6.0
                    } else if big_emoji {
                        rect.right() + meta_w + 18.0
                    } else if is_round {
                        rect.right() - 20.0
                    } else {
                        rect.right() - 6.0
                    };
                    paint_meta(
                        ui,
                        meta_right,
                        rect.bottom() - if is_round { 10.0 } else { 6.0 },
                        msg,
                        offset,
                        p,
                        bctx.pending,
                        read_outbox_max_id,
                        true,
                    );
                }
            } else if is_bleed && !has_caption && !has_reactions {
                if let Some(rect) = media_rect {
                    paint_meta(
                        ui,
                        rect.right() - 6.0,
                        rect.bottom() - 6.0,
                        msg,
                        offset,
                        p,
                        bctx.pending,
                        read_outbox_max_id,
                        true,
                    );
                }
            } else if let Some(rect) = reactions_rect {
                // Meta alinhado à última linha de chips se couber
                // nela; senão na linha reservada abaixo (pad 22).
                let chips_w: f32 = msg
                    .reactions
                    .iter()
                    .map(|r| widgets::reaction_chip_width(ui, r.count.max(0) as u32))
                    .sum::<f32>()
                    + 6.0 * (msg.reactions.len().saturating_sub(1)) as f32;
                let meta_bottom = if chips_w + 12.0 + meta_w <= content_w + 0.5 {
                    rect.bottom() - 5.0
                } else {
                    bubble_rect.bottom() - 8.0
                };
                paint_meta(
                    ui,
                    bubble_rect.right() - 11.0,
                    meta_bottom,
                    msg,
                    offset,
                    p,
                    bctx.pending,
                    read_outbox_max_id,
                    false,
                );
            } else if is_filelike && !has_caption {
                paint_meta(
                    ui,
                    bubble_rect.right() - 11.0,
                    bubble_rect.bottom() - 10.0,
                    msg,
                    offset,
                    p,
                    bctx.pending,
                    read_outbox_max_id,
                    false,
                );
            } else if let Some(rect) = text_rect {
                let galley = measure_text_galley(ui, msg, p, content_w);
                let last_w = galley.rows.last().map_or(0.0, |r| r.row.size.x);
                let extra_blocks = msg.poll.is_some()
                    || msg.checklist.is_some()
                    || msg.webpage.is_some()
                    || is_filelike;
                if !extra_blocks && meta_inline_fits(last_w, meta_w, content_w) {
                    // Inline: mesma linha do texto, canto inferior.
                    paint_meta(
                        ui,
                        bubble_rect.right() - 11.0,
                        rect.bottom() - 2.0,
                        msg,
                        offset,
                        p,
                        bctx.pending,
                        read_outbox_max_id,
                        false,
                    );
                } else {
                    paint_meta(
                        ui,
                        bubble_rect.right() - 11.0,
                        bubble_rect.bottom() - 8.0,
                        msg,
                        offset,
                        p,
                        bctx.pending,
                        read_outbox_max_id,
                        false,
                    );
                }
            } else {
                paint_meta(
                    ui,
                    bubble_rect.right() - 11.0,
                    bubble_rect.bottom() - 8.0,
                    msg,
                    offset,
                    p,
                    bctx.pending,
                    read_outbox_max_id,
                    false,
                );
            }

            // ---- sombra só embaixo (tingida) + cauda ----
            if !no_bubble {
                let shadow = if msg.outgoing {
                    p.msg_shadow_out
                } else {
                    p.msg_shadow_in
                };
                if shadow.a() > 0 {
                    let strip = egui::Rect::from_min_max(
                        egui::pos2(bubble_rect.left() + 6.0, bubble_rect.bottom()),
                        egui::pos2(bubble_rect.right() - 6.0, bubble_rect.bottom() + 2.0),
                    );
                    ui.painter()
                        .rect_filled(strip, CornerRadius::same(1), shadow);
                }
                if bctx.last_in_group {
                    if shadow.a() > 0 {
                        paint_tail(
                            ui.painter(),
                            bubble_rect.translate(Vec2::new(0.0, 2.0)),
                            msg.outgoing,
                            shadow,
                        );
                    }
                    paint_tail(ui.painter(), bubble_rect, msg.outgoing, fill);
                }
                if bctx.highlight_alpha > 0.0 {
                    ui.painter().rect_filled(
                        bubble_rect,
                        radius,
                        p.msg_select_overlay.gamma_multiply(bctx.highlight_alpha),
                    );
                }
            }
            if bctx.selection_mode {
                // Círculo de seleção ⌀22 alinhado na borda direita
                // da conversa (espaço reservado no right_inset),
                // centrado na altura da bolha.
                let center = egui::pos2(ui.clip_rect().right() - 28.0, bubble_rect.center().y);
                if bctx.selected {
                    ui.painter().circle_filled(center, 11.0, p.accent);
                    Icon::Check.draw(
                        ui.painter(),
                        egui::Rect::from_center_size(center, Vec2::splat(14.0)),
                        Color32::WHITE,
                    );
                } else {
                    ui.painter().circle_filled(
                        center,
                        11.0,
                        Color32::from_black_alpha(if p.dark { 70 } else { 36 }),
                    );
                    ui.painter().circle_stroke(
                        center,
                        10.0,
                        egui::Stroke::new(2.0_f32, Color32::WHITE),
                    );
                }
            }

            // ---- reações abaixo de sticker/round/emoji ----
            if no_bubble && has_reactions {
                ui.add_space(4.0);
                // Chips alinhados ao lado do sticker/emoji
                // (saída encosta à direita, como o oficial).
                let chips_w: f32 = msg
                    .reactions
                    .iter()
                    .map(|r| widgets::reaction_chip_width(ui, r.count.max(0) as u32))
                    .sum::<f32>()
                    + 6.0 * (msg.reactions.len().saturating_sub(1)) as f32;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    if msg.outgoing && chips_w < width {
                        ui.add_space(width - chips_w);
                    }
                    for reaction in &msg.reactions {
                        let resp = widgets::reaction_chip(
                            ui,
                            p,
                            &emoji_display(&reaction.emoji),
                            reaction.count.max(0) as u32,
                            reaction.chosen,
                            msg.outgoing,
                        );
                        if resp.clicked() {
                            action = Some(MsgAction::React(
                                msg.id,
                                if reaction.chosen {
                                    None
                                } else {
                                    Some(reaction.emoji.clone())
                                },
                            ));
                        }
                    }
                });
            }

            // ---- teclado inline do bot (grade h36) ----
            if let Some(markup) = &msg.reply_markup {
                if markup.inline {
                    ui.add_space(4.0);
                    for row in &markup.rows {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                            let w = (width - 4.0 * (row.len().saturating_sub(1)) as f32)
                                / row.len().max(1) as f32;
                            for button in row {
                                let (rect, resp) = ui
                                    .allocate_exact_size(Vec2::new(w, 36.0), egui::Sense::click());
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(6),
                                    if resp.hovered() {
                                        p.bot_kb_down
                                    } else {
                                        p.bot_kb_bg
                                    },
                                );
                                let label = widgets::elide_text(
                                    ui.painter(),
                                    &button.text,
                                    egui::FontId::proportional(13.0),
                                    w - 16.0,
                                );
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    label,
                                    theme::semibold(13.0),
                                    p.text,
                                );
                                if resp.clicked() {
                                    action = Some(match button.kind {
                                        ButtonKind::Callback => MsgAction::Callback(
                                            msg.id,
                                            button.callback_data.clone().unwrap_or_default(),
                                        ),
                                        ButtonKind::Url | ButtonKind::UrlAuth => {
                                            MsgAction::OpenUrl(
                                                button.url.clone().unwrap_or_default(),
                                            )
                                        }
                                        ButtonKind::WebApp => MsgAction::OpenWebApp(WebAppButton {
                                            text: button.text.clone(),
                                            url: button.url.clone().unwrap_or_default(),
                                            simple: false,
                                        }),
                                        ButtonKind::CopyText => MsgAction::Copy(
                                            button.copy_text.clone().unwrap_or_default(),
                                        ),
                                        ButtonKind::SwitchInline
                                        | ButtonKind::SwitchInlineSamePeer => MsgAction::SendText(
                                            button.switch_inline_query.clone().unwrap_or_default(),
                                        ),
                                        ButtonKind::UserProfile => MsgAction::OpenChat(
                                            button.user_id.clone().unwrap_or_default(),
                                        ),
                                        _ => MsgAction::SendText(button.text.clone()),
                                    });
                                }
                            }
                        });
                        ui.add_space(4.0);
                    }
                }
            } else {
                for button in &msg.web_app_buttons {
                    ui.add_space(4.0);
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(width, 36.0), egui::Sense::click());
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(6),
                        if resp.hovered() {
                            p.bot_kb_down
                        } else {
                            p.bot_kb_bg
                        },
                    );
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        &button.text,
                        theme::semibold(13.0),
                        p.text,
                    );
                    if resp.clicked() {
                        action = Some(MsgAction::OpenWebApp(button.clone()));
                    }
                }
            }
        });
    });

    // ---- hover: botão único de reação rápida (❤️) no canto
    // externo superior da bolha, como o oficial; a faixa completa
    // só abre no menu de contexto. Só no hover real (ponteiro
    // mexeu) p/ não piscar no screenshot/demo.
    let pointer_moved = ui.ctx().data_mut(|d| {
        d.get_temp::<bool>(egui::Id::new("pointer-moved"))
            .unwrap_or(false)
    });
    if ui.input(|i| i.pointer.delta().length() > 0.0) && !pointer_moved {
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::new("pointer-moved"), true));
    }
    let hovered = frame_resp.as_ref().is_some_and(|r| r.hovered())
        || (no_bubble
            && ui
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|pos| bubble_rect.contains(pos)));
    if hovered
        && pointer_moved
        && !bctx.selection_mode
        && !(bctx.demo && std::env::var("TG_DEMO_VIEW").as_deref() == Ok("menu"))
    {
        let clip = ui.clip_rect();
        let center = egui::pos2(
            if msg.outgoing {
                bubble_rect.left() - 20.0
            } else {
                bubble_rect.right() + 20.0
            }
            .clamp(clip.left() + 18.0, clip.right() - 18.0),
            bubble_rect.top() + 16.0,
        );
        let mut quick = false;
        egui::Area::new(egui::Id::new(("quick-react", msg.id, msg.date)))
            .order(egui::Order::Foreground)
            .fixed_pos(center - Vec2::splat(16.0))
            .show(ui.ctx(), |ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::click());
                ui.painter().circle_filled(
                    rect.center() + Vec2::new(0.0, 1.0),
                    16.0,
                    Color32::from_black_alpha(70),
                );
                ui.painter().circle_filled(
                    rect.center(),
                    16.0,
                    if resp.hovered() { p.menu_bg } else { p.panel },
                );
                if !color_emoji::paint_in(ui, rect.shrink(6.0), "❤️") {
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "❤",
                        egui::FontId::proportional(15.0),
                        p.danger,
                    );
                }
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                quick = resp.clicked();
            });
        if quick {
            let emoji = QUICK_REACTIONS[0].to_string();
            let chosen = msg.reactions.iter().any(|r| r.emoji == emoji && r.chosen);
            action = Some(MsgAction::React(
                msg.id,
                if chosen { None } else { Some(emoji) },
            ));
        }
    }
    if let Some(resp) = &frame_resp {
        if resp.double_clicked() && !bctx.selection_mode {
            action = Some(MsgAction::Reply(msg.clone()));
        }
        if bctx.selection_mode && resp.clicked() {
            action = Some(MsgAction::Select(msg.id));
        }
        // Menu de contexto: ações; as reações vão na pílula
        // flutuante separada acima do menu (emoji coloridos),
        // sem strip duplicada dentro dele.
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let menu_rect = ui.max_rect();
            let mut picked: Option<usize> = None;
            egui::Area::new(egui::Id::new(("ctx-reaction-pill", msg.id, msg.date)))
                .order(egui::Order::Foreground)
                .fixed_pos(egui::pos2(menu_rect.left(), menu_rect.top() - 52.0))
                .show(ui.ctx(), |ui| {
                    picked = widgets::reaction_picker_strip(ui, p, &QUICK_REACTIONS);
                });
            if let Some(i) = picked {
                let emoji = QUICK_REACTIONS[i];
                let chosen = msg.reactions.iter().any(|r| r.emoji == emoji && r.chosen);
                action = Some(MsgAction::React(
                    msg.id,
                    if chosen {
                        None
                    } else {
                        Some(emoji.to_string())
                    },
                ));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Reply, "Responder", false).clicked() {
                action = Some(MsgAction::Reply(msg.clone()));
                ui.close();
            }
            if msg.outgoing && widgets::menu_item(ui, p, Icon::Edit, "Editar", false).clicked() {
                action = Some(MsgAction::Edit(msg.clone()));
                ui.close();
            }
            if widgets::menu_item(
                ui,
                p,
                if msg.pinned { Icon::Unpin } else { Icon::Pin },
                if msg.pinned { "Desfixar" } else { "Fixar" },
                false,
            )
            .clicked()
            {
                action = Some(MsgAction::Pin(msg.id, !msg.pinned));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Forward, "Encaminhar", false).clicked() {
                action = Some(MsgAction::Forward(msg.id));
                ui.close();
            }
            if !msg.text.is_empty()
                && widgets::menu_item(ui, p, Icon::Copy, "Copiar texto", false).clicked()
            {
                action = Some(MsgAction::Copy(msg.text.clone()));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Select, "Selecionar", false).clicked() {
                action = Some(MsgAction::Select(msg.id));
                ui.close();
            }
            if !msg.text.is_empty()
                && widgets::menu_item_submenu(ui, p, Icon::Translate, "Traduzir").clicked()
            {
                action = Some(MsgAction::Translate(msg.clone()));
                ui.close();
            }
            if widgets::menu_item(ui, p, Icon::Comment, "Comentários", false).clicked() {
                action = Some(MsgAction::Comments(msg.id));
                ui.close();
            }
            if (msg.media.is_some() || msg.media_label.is_some())
                && widgets::menu_item(ui, p, Icon::Download, "Baixar mídia", false).clicked()
            {
                action = Some(MsgAction::Download(msg.id));
                ui.close();
            }
            if !msg.outgoing
                && widgets::menu_item(ui, p, Icon::Shield, "Denunciar", false).clicked()
            {
                action = Some(MsgAction::Report(msg.id));
                ui.close();
            }
            widgets::menu_separator(ui, p);
            if widgets::menu_item(ui, p, Icon::Trash, "Excluir", true).clicked() {
                action = Some(MsgAction::Delete(msg.id));
                ui.close();
            }
        });
    }
    (action, media_event, bubble_rect)
}

/// Texto é um único emoji (p/ emoji grande estilo oficial)?
/// Sequência inteira conta: 👍🏽, 🇧🇷, 👨‍👩‍👧 são um emoji só.
fn is_single_emoji(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && matches!(color_emoji::segment(t).as_slice(), [(range, true)] if range.start == 0 && range.end == t.len())
}

/// Grupos de álbum: índice da 1ª msg -> índices do grupo
/// (consecutivas, mesmo `grouped_id`, com mídia visual).
fn album_groups(messages: &[MessageItem]) -> HashMap<usize, Vec<usize>> {
    let mut out: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut i = 0;
    while i < messages.len() {
        if let Some(gid) = messages[i].grouped_id {
            let mut j = i + 1;
            while j < messages.len() && messages[j].grouped_id == Some(gid) {
                j += 1;
            }
            if j - i > 1
                && messages[i..j]
                    .iter()
                    .all(|m| m.media.is_some() && m.service.is_none())
            {
                out.insert(i, (i..j).collect());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn media_kind_for_path(path: &std::path::Path) -> SendMediaKind {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" | "png" | "webp" | "bmp" => SendMediaKind::Photo,
        "mp4" | "mov" | "mkv" | "webm" => SendMediaKind::Video,
        "gif" => SendMediaKind::Gif,
        "ogg" | "opus" => SendMediaKind::Voice,
        "mp3" | "m4a" | "flac" | "wav" => SendMediaKind::Audio,
        _ => SendMediaKind::Document,
    }
}

fn reply_is_none(reply: &Option<(i32, String)>) -> bool {
    reply.is_none()
}

fn format_count(n: i32) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", f64::from(n) / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", f64::from(n) / 1_000.0)
    } else {
        n.to_string()
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Emoji p/ exibição mono: fora o que a fonte monocromática do
/// egui não tem (U+FE0F/ZWJ/pele/tags virariam tofu).
fn emoji_display(emoji: &str) -> String {
    color_emoji::fallback_display(emoji)
}

/// Monta o WebAppInit a partir da URL do requestWebView: o
/// initData vem no fragmento (`tgWebAppData`), nunca logado.
fn webapp_init_from_url(url: &str, dark: bool) -> telegram_miniapp::WebAppInit {
    let fragment = url.split('#').nth(1).unwrap_or_default();
    let mut init_data = String::new();
    for pair in fragment.split('&') {
        if let Some(value) = pair.strip_prefix("tgWebAppData=") {
            init_data = percent_decode(value);
        }
    }
    // initDataUnsafe: pares da query, com user/chat em JSON.
    let mut unsafe_map = serde_json::Map::new();
    for pair in init_data.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            let value = percent_decode(value);
            let parsed = serde_json::from_str::<serde_json::Value>(&value)
                .unwrap_or(serde_json::Value::String(value));
            unsafe_map.insert(key.to_string(), parsed);
        }
    }
    telegram_miniapp::WebAppInit {
        init_data,
        init_data_unsafe: serde_json::Value::Object(unsafe_map),
        platform: "tdesktop".into(),
        version: "7.10".into(),
        color_scheme: if dark { "dark" } else { "light" }.into(),
        theme_params: Default::default(),
        viewport_height: 700.0,
        viewport_stable_height: 700.0,
        is_expanded: false,
    }
}

// ---------------------------------------------------------------------
// Wave 2A: helpers puros (testáveis sem UI)
// ---------------------------------------------------------------------

/// Dias desde a epoch -> (ano, mês, dia) civil (algoritmo de Hinnant).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn local_day(unix: i64, offset: i64) -> i64 {
    (unix + offset).div_euclid(86_400)
}

const WEEKDAYS_PT: [&str; 7] = ["qui", "sex", "sáb", "dom", "seg", "ter", "qua"];
const WEEKDAYS_FULL_PT: [&str; 7] = [
    "quinta-feira",
    "sexta-feira",
    "sábado",
    "domingo",
    "segunda-feira",
    "terça-feira",
    "quarta-feira",
];
const MONTHS_PT: [&str; 12] = [
    "janeiro",
    "fevereiro",
    "março",
    "abril",
    "maio",
    "junho",
    "julho",
    "agosto",
    "setembro",
    "outubro",
    "novembro",
    "dezembro",
];

/// Data da linha da lista, formato oficial: hoje HH:MM, esta semana
/// dia da semana abreviado, mais antigo DD.MM.YY.
fn list_date_label(unix: i64, now: i64, offset: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let day = local_day(unix, offset);
    let today = local_day(now, offset);
    if day == today {
        hh_mm(unix, offset)
    } else if today - day >= 1 && today - day < 7 {
        WEEKDAYS_PT[day.rem_euclid(7) as usize].to_string()
    } else {
        let (y, m, d) = civil_from_days(day);
        format!("{d:02}.{m:02}.{:02}", y.rem_euclid(100))
    }
}

/// Pílula separadora de data na conversa.
fn date_pill_label(unix: i64, now: i64, offset: i64) -> String {
    let day = local_day(unix, offset);
    let today = local_day(now, offset);
    if day == today {
        return "Hoje".into();
    }
    if day == today - 1 {
        return "Ontem".into();
    }
    let (y, m, d) = civil_from_days(day);
    let month = MONTHS_PT[(m - 1) as usize];
    if today - day < 7 {
        format!(
            "{}, {d} de {month}",
            WEEKDAYS_FULL_PT[day.rem_euclid(7) as usize]
        )
    } else if civil_from_days(today).0 == y {
        format!("{d} de {month}")
    } else {
        format!("{d} de {month} de {y}")
    }
}

fn same_local_day(a: i64, b: i64, offset: i64) -> bool {
    local_day(a, offset) == local_day(b, offset)
}

/// Agrupamento oficial: mensagens consecutivas do mesmo remetente
/// (sem serviço no meio, intervalo curto) formam grupo; retorna
/// (primeira_do_grupo, última_do_grupo) por mensagem.
fn group_flags(messages: &[MessageItem]) -> Vec<(bool, bool)> {
    let key = |m: &MessageItem| (m.outgoing, m.sender_id.clone().or_else(|| m.sender.clone()));
    let joined = |a: &MessageItem, b: &MessageItem| {
        a.service.is_none()
            && b.service.is_none()
            && key(a) == key(b)
            && (b.date - a.date).abs() <= 600
            && a.grouped_id.is_none()
            && b.grouped_id.is_none()
    };
    messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let first = i == 0 || !joined(&messages[i - 1], m);
            let last = i + 1 == messages.len() || !joined(m, &messages[i + 1]);
            (first, last)
        })
        .collect()
}

/// Um trecho de texto com as entidades que o cobrem.
#[derive(Debug, PartialEq)]
struct EntitySegment {
    text: String,
    kinds: Vec<EntityKind>,
    url: Option<String>,
    user_id: Option<String>,
    document_id: Option<i64>,
}

/// Fatia o texto nas fronteiras das entidades (offsets UTF-16 do
/// Telegram convertidos p/ bytes); entidades inválidas são ignoradas.
fn entity_segments(text: &str, entities: &[MessageEntityItem]) -> Vec<EntitySegment> {
    let mut bounds: Vec<usize> = vec![0, text.len()];
    let mut ranges: Vec<(std::ops::Range<usize>, &MessageEntityItem)> = Vec::new();
    for e in entities {
        if let Some(r) = entity_byte_range(text, e.offset, e.length) {
            if !r.is_empty() {
                bounds.push(r.start);
                bounds.push(r.end);
                ranges.push((r, e));
            }
        }
    }
    bounds.sort_unstable();
    bounds.dedup();
    let mut out = Vec::new();
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let mut seg = EntitySegment {
            text: text[a..b].to_string(),
            kinds: Vec::new(),
            url: None,
            user_id: None,
            document_id: None,
        };
        for (r, e) in &ranges {
            if r.start <= a && b <= r.end {
                seg.kinds.push(e.kind);
                if e.url.is_some() {
                    seg.url = e.url.clone();
                }
                if e.user_id.is_some() {
                    seg.user_id = e.user_id.clone();
                }
                if e.document_id.is_some() {
                    seg.document_id = e.document_id;
                }
            }
        }
        out.push(seg);
    }
    out
}

/// Destino de Ctrl+1..9 oficial: 1=Todas, 2..8=pastas, 9=Arquivados.
#[derive(Debug, PartialEq, Eq)]
enum FolderShortcut {
    All,
    Folder(usize),
    Archived,
    None,
}

fn folder_shortcut(num: usize, folders_len: usize) -> FolderShortcut {
    match num {
        1 => FolderShortcut::All,
        9 => FolderShortcut::Archived,
        2..=8 if num - 2 < folders_len => FolderShortcut::Folder(num - 2),
        _ => FolderShortcut::None,
    }
}

/// Comprimento em unidades UTF-16 (offsets de entidade do Telegram).
fn utf16_len(text: &str) -> i32 {
    text.chars().map(|c| c.len_utf16() as i32).sum()
}

/// Entidade de formatação sobre a seleção (índices de char do egui).
fn formatting_entity(
    text: &str,
    sel: (usize, usize),
    kind: EntityKind,
    url: Option<String>,
) -> Option<MessageEntityItem> {
    let (a, b) = (sel.0.min(sel.1), sel.0.max(sel.1));
    if a == b {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    if b > chars.len() {
        return None;
    }
    let before: String = chars[..a].iter().collect();
    let inside: String = chars[a..b].iter().collect();
    let mut e = MessageEntityItem::new(kind, utf16_len(&before), utf16_len(&inside));
    e.url = url;
    Some(e)
}

fn folder_draft_of(folder: &FolderItem) -> FolderDraft {
    FolderDraft {
        title: folder.title.clone(),
        title_entities: folder.title_entities.clone(),
        emoticon: folder.emoticon.clone(),
        color: folder.color,
        contacts: folder.contacts,
        non_contacts: folder.non_contacts,
        groups: folder.groups,
        broadcasts: folder.broadcasts,
        bots: folder.bots,
        exclude_muted: folder.exclude_muted,
        exclude_read: folder.exclude_read,
        exclude_archived: folder.exclude_archived,
        pinned_chat_ids: folder.pinned_chat_ids.clone(),
        include_chat_ids: if folder.include_chat_ids.is_empty() {
            folder.chat_ids.clone()
        } else {
            folder.include_chat_ids.clone()
        },
        exclude_chat_ids: folder.exclude_chat_ids.clone(),
    }
}

/// Status do topbar a partir do modelo v2.
fn chat_status_label(chat: &ChatSummary, typing: bool, offset: i64, now: i64) -> String {
    if typing {
        return "digitando…".into();
    }
    if chat.is_bot {
        return "bot".into();
    }
    match chat.kind {
        ChatKind::Channel => match chat.member_count {
            Some(n) => format!("{} inscritos", format_count(n)),
            None => "canal".into(),
        },
        ChatKind::Group => match (chat.member_count, chat.online_count) {
            (Some(n), Some(on)) if on > 0 => {
                format!("{} membros, {} online", format_count(n), format_count(on))
            }
            (Some(n), _) => format!("{} membros", format_count(n)),
            _ => "grupo".into(),
        },
        _ => {
            if chat.online {
                "online".into()
            } else {
                match chat.last_seen_kind {
                    LastSeenKind::Online => "online".into(),
                    LastSeenKind::Offline => match chat.last_seen {
                        Some(ts) => last_seen_label(ts, now, offset),
                        None => "offline".into(),
                    },
                    LastSeenKind::Recently => "visto recentemente".into(),
                    LastSeenKind::LastWeek => "visto na última semana".into(),
                    LastSeenKind::LastMonth => "visto no último mês".into(),
                    LastSeenKind::Empty | LastSeenKind::Unknown => match &chat.username {
                        Some(u) => format!("@{u}"),
                        None => chat.kind.label().to_string(),
                    },
                }
            }
        }
    }
}

/// "visto por último ..." relativo, como o oficial.
fn last_seen_label(ts: i64, now: i64, offset: i64) -> String {
    let diff = (now - ts).max(0);
    if diff < 60 {
        "visto agora mesmo".into()
    } else if diff < 3600 {
        format!("visto há {} min", diff / 60)
    } else if same_local_day(ts, now, offset) {
        format!("visto às {}", hh_mm(ts, offset))
    } else if local_day(now, offset) - local_day(ts, offset) == 1 {
        format!("visto ontem às {}", hh_mm(ts, offset))
    } else {
        format!("visto em {}", list_date_label(ts, now, offset))
    }
}

/// Quebra em palavras mantendo os espaços (wrap de spans de entidade).
#[cfg(test)]
fn split_words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, ch) in text.char_indices() {
        if ch == ' ' || ch == '\n' {
            if start < i {
                out.push(&text[start..i]);
            }
            out.push(&text[i..i + ch.len_utf8()]);
            start = i + ch.len_utf8();
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn file_size_label(bytes: i64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn duration_label(secs: f64) -> String {
    let total = secs.max(0.0).round() as i64;
    if total >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            total / 3600,
            (total % 3600) / 60,
            total % 60
        )
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

/// Dimensões do cartão de foto/vídeo: máx. 430 de largura, altura
/// proporcional limitada (sem dimensões: 320×240).
fn media_dimensions(width: Option<i32>, height: Option<i32>) -> (f32, f32) {
    let (w, h) = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as f32, h as f32),
        _ => return (320.0, 240.0),
    };
    let scale = (430.0 / w).min(430.0 / h).min(1.0);
    ((w * scale).max(120.0), (h * scale).max(90.0))
}

fn local_search_ids(messages: &[MessageItem], query: &str) -> Vec<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    messages
        .iter()
        .filter(|m| m.text.to_lowercase().contains(&q))
        .map(|m| m.id)
        .collect()
}

/// "AAAA-MM-DD" -> unix do início do dia local.
fn parse_date_jump(text: &str, offset: i64) -> Option<i64> {
    let mut parts = text.trim().split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days_from_civil (Hinnant), inverso de civil_from_days.
    let yy = if m <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if civil_from_days(days) != (y, m, d) {
        return None;
    }
    Some(days * 86_400 - offset)
}

/// Ajusta entidades ao trim do texto enviado (offsets UTF-16).
fn trim_entities(raw: &str, entities: Vec<MessageEntityItem>) -> Vec<MessageEntityItem> {
    let lead = raw.len() - raw.trim_start().len();
    let lead_u16 = utf16_len(&raw[..lead]);
    let trimmed_len = utf16_len(raw.trim());
    entities
        .into_iter()
        .filter_map(|mut e| {
            let start = e.offset - lead_u16;
            let end = start + e.length;
            let start = start.max(0);
            let end = end.min(trimmed_len);
            if end <= start {
                return None;
            }
            e.offset = start;
            e.length = end - start;
            Some(e)
        })
        .collect()
}

/// Categorias do painel de emoji (rótulo do footer + grade).
const EMOJI_CATEGORIES: [(&str, &[&str]); 8] = [
    (
        "😀",
        &[
            "😀", "😁", "😂", "🤣", "😊", "😍", "😘", "😎", "🤔", "😴", "😢", "😭", "😡", "🥳",
            "🤯", "😱", "👍", "👎", "👏", "🙏", "💪", "🔥", "❤️", "💯", "😅", "😆", "😉", "😌",
            "😋", "😜", "🤪", "😝", "🤑", "🤗", "🤭", "🫣", "🤫", "🫠", "🙄", "😬", "😮", "🥺",
            "😤", "😠", "🤬", "😈", "💀", "💩", "🤡", "👻", "👽", "🤖",
        ],
    ),
    (
        "🐱",
        &[
            "🐶", "🐱", "🐭", "🐹", "🐰", "🦊", "🐻", "🐼", "🐨", "🐯", "🦁", "🐮", "🐷", "🐸",
            "🐵", "🐔", "🦄", "🐝", "🦋", "🐢", "🐙", "🦀", "🌸", "🌻", "🌹", "🌷", "🌲", "🌴",
            "🍀", "🍁", "🍄", "🌍", "🌙", "⭐", "☀️", "🌈", "❄️", "⚡", "💧",
        ],
    ),
    (
        "🍎",
        &[
            "🍎", "🍐", "🍊", "🍋", "🍉", "🍇", "🍓", "🍒", "🍑", "🥭", "🍍", "🥑", "🍔", "🍟",
            "🍕", "🌮", "🍣", "🍩", "🍪", "🎂", "☕", "🍺", "🍷", "🧀", "🍞", "🥐", "🥞", "🍗",
            "🍖", "🌭", "🍿", "🧁", "🍦", "🍫", "🍬", "🍯", "🥛", "🧃", "🍾",
        ],
    ),
    (
        "⚽",
        &[
            "⚽", "🏀", "🏈", "⚾", "🎾", "🏐", "🎱", "🏓", "🏸", "🥅", "🎯", "🎮", "🎲", "🎸",
            "🎹", "🎺", "🎤", "🎧", "🏆", "🥇", "🚴", "🏊", "🧗", "🤸", "🎨", "🎭", "🎬", "🎪",
            "🎟️", "🎫", "🎣", "🤿", "🥊", "🥋", "⛸️", "🛹", "🪂", "🏋️", "🧘",
        ],
    ),
    (
        "🚗",
        &[
            "🚗", "🚕", "🚌", "🚎", "🏎️", "🚓", "🚑", "🚒", "✈️", "🚀", "🚁", "⛵", "🚢", "🚲",
            "🛵", "🏠", "🏢", "🏖️", "⛰️", "🌋", "🗼", "🎡", "🌉", "🌅", "🌆", "🌇", "🏙️", "🏰",
            "🏯", "🗽", "⛲", "🏕️", "🏜️", "🏝️", "🛣️", "🛤️", "🚂", "🚇", "🛩️",
        ],
    ),
    (
        "💡",
        &[
            "💡", "🔦", "🕯️", "📱", "💻", "⌨️", "🖥️", "📷", "📹", "🔋", "🔌", "💾", "💿", "📀",
            "🧲", "🔧", "🔨", "⚙️", "🧰", "🔑", "🔒", "✂️", "📌", "📎", "✏️", "🖊️", "📝", "📚",
            "📖", "🔍", "🔎", "💰", "💳", "🧾", "📦", "✉️", "📩", "🎁", "🎈",
        ],
    ),
    (
        "❤️",
        &[
            "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "💔", "💕", "💞", "💓", "💗", "💖",
            "💘", "💝", "💟", "☮️", "✝️", "☪️", "🕉️", "☸️", "✡️", "🔯", "🕎", "☯️", "☦️", "🛐",
            "⛎", "♈", "♉", "♊", "♋", "♌", "♍", "♎", "♏", "♐", "♑",
        ],
    ),
    (
        "🚩",
        &[
            "🚩",
            "🏁",
            "🏴",
            "🏳️",
            "🏳️‍🌈",
            "🇧🇷",
            "🇵🇹",
            "🇺🇸",
            "🇬🇧",
            "🇪🇸",
            "🇫🇷",
            "🇩🇪",
            "🇮🇹",
            "🇯🇵",
            "🇰🇷",
            "🇨🇳",
            "🇮🇳",
            "🇷🇺",
            "🇦🇷",
            "🇲🇽",
            "🇨🇦",
            "🇦🇺",
            "🇿🇦",
            "🇳🇬",
            "🇪🇬",
            "🇹🇷",
            "🇵🇱",
            "🇳🇱",
            "🇸🇪",
            "🇳🇴",
            "🇫🇮",
            "🇩🇰",
            "🇨🇭",
            "🇦🇹",
            "🇧🇪",
            "🇮🇪",
            "🇬🇷",
            "🇨🇱",
            "🇨🇴",
            "🇵🇪",
            "🇻🇪",
            "🇺🇾",
        ],
    ),
];

/// Normaliza busca: minúsculas sem acentos (pt/en).
fn normalize_search(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// Nomes de busca (pt/en) dos emojis da grade.
const EMOJI_NAMES: &[(&str, &str)] = &[
    ("😀", "sorriso feliz smile happy grin"),
    ("😁", "sorriso dentes grin beaming"),
    ("😂", "risada chorando rindo laugh joy tears"),
    ("🤣", "rolando rindo rofl laughing"),
    ("😊", "sorriso timido blush smile"),
    ("😍", "apaixonado olhos coracao love heart eyes"),
    ("😘", "beijo kiss blowing"),
    ("😎", "oculos sol legal sunglasses cool"),
    ("🤔", "pensando duvida thinking"),
    ("😴", "sono dormindo sleepy sleeping"),
    ("😢", "triste choro cry sad tear"),
    ("😭", "chorando muito sob crying"),
    ("😡", "bravo raiva angry mad"),
    ("🥳", "festa aniversario partying"),
    ("🤯", "explodindo cabeca mind blown"),
    ("😱", "grito medo scream fear"),
    ("👍", "positivo joinha like thumbs up ok"),
    ("👎", "negativo dislike thumbs down"),
    ("👏", "palmas aplauso clap"),
    ("🙏", "oracao por favor obrigado pray please thanks"),
    ("💪", "musculo forca muscle strong"),
    ("🔥", "fogo chama fire hot"),
    ("❤️", "coracao vermelho amor heart love red"),
    ("💯", "cem perfeito hundred perfect"),
    ("🐶", "cachorro cao dog puppy"),
    ("🐱", "gato cat kitten"),
    ("🐭", "rato mouse"),
    ("🐰", "coelho rabbit bunny"),
    ("🦊", "raposa fox"),
    ("🐻", "urso bear"),
    ("🐼", "panda"),
    ("🐯", "tigre tiger"),
    ("🦁", "leao lion"),
    ("🐮", "vaca cow"),
    ("🐷", "porco pig"),
    ("🐸", "sapo frog"),
    ("🐵", "macaco monkey"),
    ("🦄", "unicornio unicorn"),
    ("🐝", "abelha bee"),
    ("🦋", "borboleta butterfly"),
    ("🌸", "flor cerejeira blossom flower"),
    ("🌻", "girassol sunflower"),
    ("🍎", "maca apple"),
    ("🍊", "laranja orange tangerine"),
    ("🍋", "limao lemon"),
    ("🍉", "melancia watermelon"),
    ("🍇", "uva grapes"),
    ("🍓", "morango strawberry"),
    ("🍒", "cereja cherry"),
    ("🍑", "pessego peach"),
    ("🍍", "abacaxi pineapple"),
    ("🥑", "abacate avocado"),
    ("🍔", "hamburguer burger"),
    ("🍟", "batata frita fries"),
    ("🍕", "pizza"),
    ("🌮", "taco"),
    ("🍣", "sushi"),
    ("🍩", "donut rosquinha"),
    ("🍪", "biscoito cookie"),
    ("🎂", "bolo aniversario cake birthday"),
    ("☕", "cafe coffee"),
    ("🍺", "cerveja beer"),
    ("🍷", "vinho wine"),
    ("⚽", "futebol bola soccer football"),
    ("🏀", "basquete basketball"),
    ("🎾", "tenis tennis"),
    ("🎯", "alvo dardo target dart"),
    ("🎮", "jogo videogame game controller"),
    ("🎲", "dado dice"),
    ("🎸", "guitarra violao guitar"),
    ("🎹", "piano teclado"),
    ("🎤", "microfone microphone mic"),
    ("🎧", "fone ouvido headphone"),
    ("🏆", "trofeu trophy"),
    ("🥇", "medalha ouro gold medal"),
    ("🚗", "carro car automobile"),
    ("🚕", "taxi"),
    ("🚌", "onibus bus"),
    ("✈️", "aviao airplane plane"),
    ("🚀", "foguete rocket"),
    ("🚁", "helicoptero helicopter"),
    ("🚲", "bicicleta bike bicycle"),
    ("🏠", "casa home house"),
    ("🏖️", "praia beach"),
    ("💡", "lampada ideia bulb idea"),
    ("📱", "celular telefone phone mobile"),
    ("💻", "notebook computador laptop computer"),
    ("📷", "camera foto camera photo"),
    ("🔋", "bateria battery"),
    ("🔧", "chave ferramenta wrench tool"),
    ("🔨", "martelo hammer"),
    ("⚙️", "engrenagem configuracao gear settings"),
    ("🔑", "chave key"),
    ("🔒", "cadeado trancado lock"),
    ("✂️", "tesoura scissors"),
    ("🧡", "coracao laranja orange heart"),
    ("💛", "coracao amarelo yellow heart"),
    ("💚", "coracao verde green heart"),
    ("💙", "coracao azul blue heart"),
    ("💜", "coracao roxo purple heart"),
    ("🖤", "coracao preto black heart"),
    ("🤍", "coracao branco white heart"),
    ("💔", "coracao partido broken heart"),
    ("🚩", "bandeira flag"),
    ("🇧🇷", "brasil brazil bandeira flag"),
    ("🇵🇹", "portugal bandeira flag"),
    ("🇺🇸", "estados unidos eua usa america flag"),
];

fn emoji_matches_query(emoji: &str, normalized_query: &str) -> bool {
    if normalized_query.is_empty() {
        return true;
    }
    if emoji.contains(normalized_query) {
        return true;
    }
    EMOJI_NAMES
        .iter()
        .find(|(e, _)| *e == emoji)
        .is_some_and(|(_, names)| {
            names
                .split_whitespace()
                .any(|word| word.starts_with(normalized_query))
        })
}

// =====================================================================
// Wave 2A2 — drawer/settings/info/contatos/chamadas/atalhos/login +
// integração de mídia (media_ui/voice). Hooks honestos onde o core
// ainda não expõe o comando (declarado na própria tela).
// =====================================================================

/// easeOutCirc oficial do slide (240ms).
fn ease_out_circ(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (1.0 - (t - 1.0).powi(2)).max(0.0).sqrt()
}

/// Hash local do código de bloqueio (FNV-1a com sal fixo do app).
/// Só trava a UI neste aparelho; NÃO cifra sessão/dados.
fn passcode_hash(code: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in b"telegram-rust-lock:".iter().chain(code.as_bytes()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Rótulos PT/EN das seções de configurações (idioma da UI).
fn settings_section_label(idx: usize, english: bool) -> &'static str {
    const PT: [&str; 10] = [
        "Meu perfil",
        "Notificações e sons",
        "Privacidade e segurança",
        "Configurações de chat",
        "Pastas de chats",
        "Idioma",
        "Dados e armazenamento",
        "Proxy",
        "Bloqueio e 2FA",
        "Avançado",
    ];
    const EN: [&str; 10] = [
        "My Profile",
        "Notifications and Sounds",
        "Privacy and Security",
        "Chat Settings",
        "Chat Folders",
        "Language",
        "Data and Storage",
        "Proxy",
        "Passcode and 2FA",
        "Advanced",
    ];
    if english {
        EN.get(idx).copied().unwrap_or("Settings")
    } else {
        PT.get(idx).copied().unwrap_or("Configurações")
    }
}

fn dir_size_bytes(dir: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    total += dir_size_bytes(&entry.path());
                } else {
                    total += meta.len();
                }
            }
        }
    }
    total
}

/// Linha do menu principal: h42, ícone 26 em (26,8), texto
/// semibold 13 em x76 (métricas oficiais do main menu).
fn drawer_row(
    ui: &mut egui::Ui,
    p: Palette,
    icon: Icon,
    label: &str,
    danger: bool,
) -> egui::Response {
    // `mainMenu` itemPadding (76,13,28,13) + semibold 13 => h44;
    // ícone canvas 24 em itemIconPosition (26,8)+2 de respiro.
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            CornerRadius::ZERO,
            if danger {
                p.attention_hover
            } else {
                p.menu_hover
            },
        );
    }
    theme::paint_ripple(ui, &resp, rect, p.menu_ripple);
    let color = if danger {
        p.danger
    } else if resp.hovered() {
        p.icon_fg_over
    } else {
        p.icon_fg
    };
    icon.draw(
        ui.painter(),
        egui::Rect::from_min_size(
            egui::pos2(rect.left() + 26.0, rect.top() + 10.0),
            Vec2::splat(24.0),
        ),
        color,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 76.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::semibold(13.0),
        if danger { p.danger } else { p.bold },
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

impl App {
    fn english(&self) -> bool {
        self.settings.language.starts_with("English")
    }

    /// ↑/↓ (ou Ctrl+↑/↓) responder anterior/seguinte.
    fn reply_step(&mut self, up: bool) {
        let Some(chat_id) = self.selected.clone() else {
            return;
        };
        let ids: Vec<i32> = self
            .histories
            .get(&chat_id)
            .map(|h| {
                h.iter()
                    .filter(|m| m.service.is_none())
                    .map(|m| m.id)
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let cur = self
            .reply_cursor
            .and_then(|id| ids.iter().position(|m| *m == id));
        let next = match (cur, up) {
            (None, true) => Some(ids.len() - 1),
            (None, false) => None,
            (Some(0), true) => Some(0),
            (Some(i), true) => Some(i - 1),
            (Some(i), false) if i + 1 < ids.len() => Some(i + 1),
            (Some(_), false) => None,
        };
        match next {
            Some(i) => {
                let id = ids[i];
                self.reply_cursor = Some(id);
                if let Some(msg) = self
                    .histories
                    .get(&chat_id)
                    .and_then(|h| h.iter().find(|m| m.id == id).cloned())
                {
                    self.reply_to = Some((id, reply_preview_of(&msg)));
                    self.jump_to_message(id);
                    self.focus_composer = true;
                }
            }
            None => {
                self.reply_cursor = None;
                self.reply_to = None;
            }
        }
    }

    // ---------------- mídia (media_ui) ----------------

    fn media_msg_for_key(&self, chat_id: &str, key: &str) -> Option<MessageItem> {
        self.histories
            .get(chat_id)?
            .iter()
            .find(|m| media_ui::media_key(chat_id, m) == key)
            .cloned()
    }

    fn start_media_download(&mut self, chat_id: &str, message_id: i32) {
        let Some(msg) = self
            .histories
            .get(chat_id)
            .and_then(|h| h.iter().find(|m| m.id == message_id).cloned())
        else {
            return;
        };
        let key = media_ui::media_key(chat_id, &msg);
        if self.media_local.contains_key(&key) {
            return;
        }
        let file_name = msg
            .media
            .as_ref()
            .and_then(|m| m.file_name.clone())
            .unwrap_or_else(|| format!("{chat_id}-{message_id}.bin"));
        let total = msg.media.as_ref().and_then(|m| m.file_size);
        self.media_state.downloads.start(&key, &file_name, total);
        if self.demo {
            // Demo: completa com thumbnail/voz local quando houver.
            self.media_state
                .downloads
                .fail(&key, "download indisponível".into());
            self.toast("Download indisponível");
            return;
        }
        self.download_queue.push_back(key);
        self.service.send(Command::DownloadMedia {
            chat_id: chat_id.to_string(),
            message_id,
        });
    }

    fn save_media_as(&mut self, path: &std::path::Path) {
        // Sem file-picker puro ainda: copia p/ ~/Downloads com nome
        // único e avisa (honesto, sem fingir seletor).
        let dir = std::env::var("HOME")
            .map(|h| PathBuf::from(h).join("Downloads"))
            .unwrap_or_else(|_| PathBuf::from("Downloads"));
        let _ = std::fs::create_dir_all(&dir);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "arquivo".into());
        let dest = media_ui::unique_save_path(&dir, &name);
        match std::fs::copy(path, &dest) {
            Ok(_) => self.toast(format!("Salvo em {}", dest.display())),
            Err(e) => self.toast(format!("Salvar como: {e}")),
        }
    }

    fn handle_media_event(
        &mut self,
        ctx: &egui::Context,
        chat_id: &str,
        event: media_ui::MediaEvent,
    ) {
        use media_ui::MediaEvent as E;
        match event {
            E::None | E::SpoilerRevealed { .. } => {}
            E::OpenViewer { key } => {
                // Itens do viewer: álbum da msg ou fotos/vídeos do chat.
                let history = self.histories.get(chat_id).cloned().unwrap_or_default();
                let target = history
                    .iter()
                    .find(|m| media_ui::media_key(chat_id, m) == key)
                    .cloned();
                let grouped = target.as_ref().and_then(|m| m.grouped_id);
                let items: Vec<media_ui::ViewerItem> = history
                    .iter()
                    .filter(|m| {
                        m.media.as_ref().is_some_and(|media| {
                            matches!(
                                media.kind,
                                MediaKind::Photo
                                    | MediaKind::Video
                                    | MediaKind::Gif
                                    | MediaKind::RoundVideo
                            )
                        }) && grouped.is_none_or(|g| m.grouped_id == Some(g))
                    })
                    .filter_map(|m| {
                        m.media.clone().map(|media| {
                            let k = media_ui::media_key(chat_id, m);
                            media_ui::ViewerItem {
                                local_path: self.media_local.get(&k).cloned(),
                                key: k,
                                media,
                                caption: m.text.clone(),
                            }
                        })
                    })
                    .collect();
                let index = items.iter().position(|it| it.key == key).unwrap_or(0);
                self.media_state.open_viewer(items, index);
            }
            E::Download { key } => {
                if let Some(msg) = self.media_msg_for_key(chat_id, &key) {
                    self.start_media_download(chat_id, msg.id);
                }
            }
            E::CancelDownload { key } => {
                self.media_state.downloads.cancel(&key);
                self.download_queue.retain(|k| k != &key);
                self.toast("Download cancelado");
            }
            E::PauseDownload { key } => {
                self.media_state.downloads.pause(&key);
                self.toast("Download pausado");
            }
            E::ResumeDownload { key } => {
                self.media_state.downloads.resume(&key);
            }
            E::OpenFile { path } => {
                if let Err(e) = media_ui::open_file(&path) {
                    self.toast(e);
                }
            }
            E::SaveAs { key } => {
                if let Some(path) = self.media_local.get(&key).cloned() {
                    self.save_media_as(&path);
                } else if let Some(msg) = self.media_msg_for_key(chat_id, &key) {
                    self.save_as_key = Some(key);
                    self.start_media_download(chat_id, msg.id);
                }
            }
            E::Forward { key } => {
                if let Some(msg) = self.media_msg_for_key(chat_id, &key) {
                    self.forward_from = Some((chat_id.to_string(), msg.id));
                    self.media_state.close_viewer();
                }
            }
            E::Delete { key } => {
                if let Some(msg) = self.media_msg_for_key(chat_id, &key) {
                    self.confirm_delete = Some((chat_id.to_string(), vec![msg.id]));
                    self.media_state.close_viewer();
                }
            }
            E::Transcribe { key } => {
                if self.demo {
                    self.media_state.set_transcription(
                        &key,
                        media_ui::TranscriptionState::Failed(
                            "demo: transcrição não é pedida ao servidor".into(),
                        ),
                    );
                } else if let Some(msg) = self.media_msg_for_key(chat_id, &key) {
                    self.media_state
                        .set_transcription(&key, media_ui::TranscriptionState::Loading);
                    self.service.send(Command::TranscribeAudio {
                        chat_id: chat_id.to_string(),
                        message_id: msg.id,
                    });
                } else {
                    self.media_state.set_transcription(
                        &key,
                        media_ui::TranscriptionState::Failed(
                            "mensagem não encontrada para transcrever".into(),
                        ),
                    );
                }
            }
        }
        let _ = ctx;
    }

    // ---------------- drawer principal ----------------

    fn ui_drawer(&mut self, ctx: &egui::Context) {
        let t = ctx.animate_bool_with_time(
            egui::Id::new("main-drawer"),
            self.show_drawer,
            if self.settings.animations { 0.240 } else { 0.0 },
        );
        if t <= 0.0 {
            return;
        }
        let p = self.palette();
        let screen = ctx.content_rect();
        let width = 274.0_f32.min(screen.width() * 0.85);
        let x = screen.left() - width * (1.0 - ease_out_circ(t));
        // Véu layerBg clicável fecha.
        let veil = egui::Area::new(egui::Id::new("drawer-veil"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha((127.0 * t) as u8),
                );
                resp
            });
        if veil.inner.clicked()
            && ctx
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|pos| pos.x > x + width)
        {
            self.show_drawer = false;
        }
        let profile = self.own_profile.clone();
        let name = profile
            .as_ref()
            .map(|pr| {
                format!(
                    "{} {}",
                    pr.first_name,
                    pr.last_name.clone().unwrap_or_default()
                )
                .trim()
                .to_string()
            })
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                if self.me_name.is_empty() {
                    "Telegram".into()
                } else {
                    self.me_name.clone()
                }
            });
        let phone = profile
            .as_ref()
            .and_then(|pr| pr.phone.clone())
            .unwrap_or_default();
        let premium = profile.as_ref().is_some_and(|pr| pr.premium);
        egui::Area::new(egui::Id::new("main-drawer-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(x, screen.top()))
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.set_height(screen.height());
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let panel = egui::Rect::from_min_size(
                    egui::pos2(x, screen.top()),
                    Vec2::new(width, screen.height()),
                );
                ui.painter().rect_filled(panel, CornerRadius::ZERO, p.panel);
                // Sombra/divisor na borda direita.
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(panel.right(), panel.top()),
                        Vec2::new(1.0, panel.height()),
                    ),
                    CornerRadius::ZERO,
                    p.separator,
                );
                // Capa azul `mainMenuCoverBg` h134: avatar 48 em
                // (24,20), nome semibold 13, telefone `coverFg`
                // branco, nuvem de salvos no canto, chevron da conta.
                let cover = egui::Rect::from_min_size(panel.min, Vec2::new(width, 134.0));
                ui.painter()
                    .rect_filled(cover, CornerRadius::ZERO, p.main_menu_cover);
                let avatar_rect = egui::Rect::from_min_size(
                    egui::pos2(cover.left() + 24.0, cover.top() + 20.0),
                    Vec2::splat(48.0),
                );
                {
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(avatar_rect)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    avatar(
                        &mut child,
                        &initials(&name),
                        theme::peer_color_index_for("self", &name),
                        48.0,
                        None,
                        false,
                        p,
                    );
                }
                // Botão nuvem (Mensagens salvas): hit 48x48
                // (`mainMenuCloudButton`), círculo ⌀32
                // (`mainMenuCloudSize`) no canto da capa.
                let cloud_rect = egui::Rect::from_min_size(
                    egui::pos2(cover.right() - 54.0, cover.top() + 6.0),
                    Vec2::splat(48.0),
                );
                let cloud = ui.interact(
                    cloud_rect,
                    ui.id().with("drawer-cloud"),
                    egui::Sense::click(),
                );
                ui.painter()
                    .circle_filled(cloud_rect.center(), 16.0, p.main_menu_cloud);
                Icon::Cloud.draw(
                    ui.painter(),
                    egui::Rect::from_center_size(cloud_rect.center(), Vec2::splat(18.0)),
                    p.main_menu_cover_fg,
                );
                if cloud.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if cloud.clicked() {
                    self.show_drawer = false;
                    self.show_archived = false;
                    if let Some(saved) = self.chats.iter().find(|c| c.is_self).map(|c| c.id.clone())
                    {
                        self.open_chat(&saved);
                    }
                }
                // Texto da capa em x30 (`mainMenuCoverTextLeft`),
                // nome topo 84, status topo 102.
                let name_y = cover.top() + 92.0;
                let name_w = widgets::paint_elided(
                    ui,
                    egui::pos2(cover.left() + 30.0, cover.top() + 84.0),
                    &name,
                    theme::semibold(13.0),
                    p.main_menu_cover_fg,
                    width - 30.0 - 64.0,
                );
                if premium {
                    widgets::paint_premium_badge_color(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(cover.left() + 30.0 + name_w + 12.0, name_y),
                            Vec2::splat(15.0),
                        ),
                        p.main_menu_cover_fg,
                    );
                }
                if !phone.is_empty() {
                    ui.painter().text(
                        egui::pos2(cover.left() + 30.0, cover.top() + 102.0),
                        egui::Align2::LEFT_TOP,
                        &phone,
                        egui::FontId::proportional(13.0),
                        p.main_menu_cover_fg,
                    );
                }
                // Chevron da conta (abre o perfil nas Configurações).
                let chev_rect = egui::Rect::from_center_size(
                    egui::pos2(cover.right() - 28.0, cover.top() + 103.0),
                    Vec2::splat(32.0),
                );
                let chev = ui.interact(
                    chev_rect,
                    ui.id().with("drawer-account"),
                    egui::Sense::click(),
                );
                Icon::ChevronDown.draw(
                    ui.painter(),
                    egui::Rect::from_center_size(chev_rect.center(), Vec2::splat(18.0)),
                    p.main_menu_cover_fg,
                );
                if chev.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if chev.clicked() {
                    self.show_drawer = false;
                    self.show_settings = true;
                    self.settings_section = 0;
                    self.settings_page = Some(0);
                    self.settings_slide_at = Some(Instant::now());
                }
                ui.add_space(134.0);
                let output = egui::ScrollArea::vertical()
                    .id_salt("drawer-scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        ui.add_space(6.0);
                        if drawer_row(ui, p, Icon::Saved, "Mensagens salvas", false).clicked() {
                            self.show_drawer = false;
                            self.show_archived = false;
                            if let Some(saved) =
                                self.chats.iter().find(|c| c.is_self).map(|c| c.id.clone())
                            {
                                self.open_chat(&saved);
                            }
                        }
                        if drawer_row(ui, p, Icon::Archived, "Arquivados", false).clicked() {
                            self.show_drawer = false;
                            self.show_archived = true;
                            self.active_folder = None;
                        }
                        if drawer_row(ui, p, Icon::Contacts, "Contatos", false).clicked() {
                            self.show_drawer = false;
                            self.show_contacts = true;
                            if self.contacts.is_empty() {
                                self.send_ext(ExtendedCommand::LoadContacts);
                            }
                        }
                        if drawer_row(ui, p, Icon::Calls, "Chamadas", false).clicked() {
                            self.show_drawer = false;
                            self.show_calls = true;
                        }
                        if drawer_row(ui, p, Icon::Settings, "Configurações", false).clicked() {
                            self.show_drawer = false;
                            self.show_settings = true;
                            self.settings_page = None;
                            self.settings_slide_at = Some(Instant::now());
                            if self.own_profile.is_none() {
                                self.send_ext(ExtendedCommand::LoadOwnProfile);
                            }
                        }
                        // Modo noturno com toggle à direita da linha.
                        let mut dark = self.settings.dark;
                        let resp = drawer_row(ui, p, Icon::NightMode, "Modo noturno", false);
                        if resp.clicked() {
                            dark = !dark;
                        }
                        let toggle_rect = egui::Rect::from_center_size(
                            egui::pos2(resp.rect.right() - 34.0, resp.rect.center().y),
                            Vec2::new(36.0, 20.0),
                        );
                        let mut child = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(toggle_rect)
                                .layout(Layout::left_to_right(Align::Center)),
                        );
                        let _ = widgets::toggle_switch(&mut child, p, &mut dark);
                        if dark != self.settings.dark {
                            self.settings.dark = dark;
                            self.persist_settings();
                        }
                        // Premium só aparece p/ quem não tem (oficial).
                        if !premium
                            && drawer_row(ui, p, Icon::Premium, "Telegram Premium", false).clicked()
                        {
                            self.toast("Premium: assinatura ainda sem core");
                        }
                        ui.add_space(16.0);
                    });
                widgets::paint_scrollbar_for(ui, &output, p, false);
                // Rodapé fixo oficial: nome semibold + versão em
                // `windowSubTextFg`, x30 (`mainMenuFooterLeft`),
                // bases a 43/21 do fundo.
                ui.painter().text(
                    egui::pos2(panel.left() + 30.0, panel.bottom() - 59.0),
                    egui::Align2::LEFT_TOP,
                    "Telegram Rust",
                    theme::semibold(13.0),
                    p.sub_text,
                );
                ui.painter().text(
                    egui::pos2(panel.left() + 30.0, panel.bottom() - 37.0),
                    egui::Align2::LEFT_TOP,
                    format!("Versão {}", env!("CARGO_PKG_VERSION")),
                    egui::FontId::proportional(13.0),
                    p.sub_text,
                );
            });
        if self.show_drawer {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn ui_lock_screen(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(120.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(80.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 40.0, p.accent);
                    Icon::Lock.draw(ui.painter(), rect.shrink(20.0), Color32::WHITE);
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("Telegram Rust bloqueado")
                            .font(theme::semibold(20.0))
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new("Digite seu código de bloqueio local (Ctrl+L trava).")
                            .color(p.muted)
                            .size(13.0),
                    );
                    ui.add_space(18.0);
                    let width = 280.0_f32.min(ui.available_width() - 32.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            let resp = widgets::text_field_underline_password(
                                ui,
                                p,
                                &mut self.passcode_input,
                                "código",
                                false,
                            );
                            resp.request_focus();
                            ui.add_space(12.0);
                            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if widgets::button_primary(ui, p, "Desbloquear").clicked() || enter {
                                if passcode_hash(self.passcode_input.trim())
                                    == self.settings.passcode_hash
                                {
                                    self.locked = false;
                                    self.passcode_input.clear();
                                    self.error = None;
                                } else {
                                    self.error = Some("Código incorreto".into());
                                    self.passcode_input.clear();
                                }
                            }
                            if let Some(error) = &self.error.clone() {
                                ui.add_space(8.0);
                                ui.label(RichText::new(error).color(p.danger).size(13.0));
                            }
                        },
                    );
                });
            });
    }

    // ---------------- ajuda de atalhos ----------------

    fn ui_shortcuts_help(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts_help {
            return;
        }
        let p = self.palette();
        let mut close = false;
        let veil_clicked = widgets::show_modal(ctx, p, "shortcuts-help", true, |ui| {
            if widgets::modal_header(ui, p, "Atalhos de teclado") {
                close = true;
            }
            widgets::modal_body(ui, |ui| {
                ui.set_min_height(460.0);
                let output = egui::ScrollArea::vertical()
                    .max_height(460.0)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.set_min_height(440.0);
                        for (keys, what) in SHORTCUT_HELP {
                            // Duas linhas: tecla longa (Ctrl+Tab /
                            // Ctrl+Shift+Tab) sobrepunha a descrição
                            // no layout lado a lado.
                            ui.label(
                                RichText::new(*keys)
                                    .monospace()
                                    .size(13.0)
                                    .color(p.accent_text),
                            );
                            ui.horizontal(|ui| {
                                ui.add_space(14.0);
                                ui.label(RichText::new(*what).size(13.0).color(p.text));
                            });
                            ui.add_space(5.0);
                        }
                    });
                widgets::paint_scrollbar_for(ui, &output, p, false);
            });
            ui.add_space(14.0);
        });
        if close || veil_clicked {
            self.show_shortcuts_help = false;
        }
    }
}

const SHORTCUT_HELP: &[(&str, &str)] = &[
    ("Ctrl+K", "Buscar (no composer: criar link)"),
    ("Ctrl+F / F", "Buscar no chat aberto"),
    ("Ctrl+J", "Contatos"),
    ("Ctrl+0", "Mensagens salvas"),
    ("Ctrl+1..8", "Pastas (1 = Todas)"),
    ("Ctrl+9", "Arquivados"),
    (
        "Ctrl+Tab / Ctrl+Shift+Tab",
        "Chat recente seguinte/anterior",
    ),
    ("Ctrl+PageUp/Down · Alt+Up/Down", "Chat anterior/seguinte"),
    ("Ctrl+Shift+Up/Down", "Pasta anterior/seguinte"),
    ("Ctrl+Alt+Home/End", "Primeiro/último chat da lista"),
    ("Alt+Enter", "Fim da conversa / topo da lista"),
    ("Ctrl+\\", "Menu/informações do chat aberto"),
    ("Ctrl+S", "Guardar/restaurar o texto digitado"),
    ("Ctrl+Shift+V", "Colar como texto puro"),
    ("PageUp / PageDown", "Rolar a conversa"),
    ("Ctrl+Up/Down · Up/Down", "Responder anterior/seguinte"),
    ("Up (composer vazio)", "Editar última mensagem própria"),
    ("Ctrl+O", "Anexar arquivo"),
    ("Ctrl+R", "Marcar chat como lido"),
    ("M / Shift+M · Ctrl+Shift+M", "Silenciar/ativar som do chat"),
    ("O", "Informações do chat"),
    ("W / Ctrl+W", "Fechar conversa"),
    ("Q / Ctrl+Q", "Minimizar / sair"),
    ("Ctrl+M", "Minimizar janela"),
    ("Ctrl+L", "Travar com código local"),
    ("Ctrl+Shift+N", "Novo grupo/canal"),
    ("F11", "Tela cheia"),
    ("Delete", "Excluir mensagens selecionadas"),
    ("Ctrl+B/I/U", "Negrito/itálico/sublinhado"),
    ("Ctrl+Shift+X/P/M/.", "Riscado/spoiler/mono/citação"),
    ("Ctrl+Shift+N", "Limpar formatação (no composer)"),
    ("Enter", "Enviar (configurável) · Shift+Enter nova linha"),
    ("Esc", "Fechar camada atual / voltar"),
    ("Shift+?", "Esta ajuda"),
    (
        "Viewer: Left/Right · Espaço/K · Esc",
        "Navegar / play-pause / fechar mídia",
    ),
];

impl App {
    // ---------------- configurações (tela em coluna) ----------------

    fn ui_settings_panel(&mut self, ctx: &egui::Context) {
        let t = ctx.animate_bool_with_time(
            egui::Id::new("settings-layer"),
            self.show_settings,
            if self.settings.animations { 0.240 } else { 0.0 },
        );
        if t <= 0.0 {
            return;
        }
        let p = self.palette();
        let screen = ctx.content_rect();
        // Camada sobre a coluna esquerda (trilho + lista): a
        // conversa continua visível à direita. Nada de fullscreen 2col.
        let rail = if self.folders.is_empty() {
            0.0
        } else {
            theme::metrics::FOLDER_RAIL
        };
        let width = if screen.width() < interaction::narrow_breakpoint(rail > 0.0) {
            screen.width()
        } else {
            rail + interaction::list_default_width(
                screen.width(),
                rail,
                (self.settings.list_width > 0.0).then_some(self.settings.list_width),
            )
        };
        let x = screen.left() - width * (1.0 - ease_out_circ(t));
        let panel = egui::Rect::from_min_size(
            egui::pos2(x, screen.top()),
            Vec2::new(width, screen.height()),
        );
        // Deslize da subpágina dentro da mesma coluna (240ms).
        let slide = match self.settings_slide_at {
            Some(at) => {
                let k = (at.elapsed().as_secs_f32() / 0.240).clamp(0.0, 1.0);
                if k < 1.0 {
                    ctx.request_repaint_after(Duration::from_millis(16));
                }
                1.0 - ease_out_circ(k)
            }
            None => 0.0,
        };
        let mut close = false;
        let mut back = false;
        egui::Area::new(egui::Id::new("settings-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(panel.min)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.set_height(screen.height());
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.painter().rect_filled(panel, CornerRadius::ZERO, p.panel);
                // Sombra + divisor na borda direita da camada.
                for (off, alpha) in [(0.0, 70u8), (1.0, 40), (2.0, 20)] {
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(panel.right() + off, panel.top()),
                            Vec2::new(1.0, panel.height()),
                        ),
                        CornerRadius::ZERO,
                        Color32::from_black_alpha(alpha),
                    );
                }
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(panel.right() - 1.0, panel.top()),
                        Vec2::new(1.0, panel.height()),
                    ),
                    CornerRadius::ZERO,
                    p.separator,
                );
                let content = egui::Rect::from_min_size(
                    egui::pos2(panel.left() + 56.0 * slide, panel.top()),
                    Vec2::new(width, panel.height()),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content)
                        .layout(Layout::top_down(Align::LEFT)),
                );
                child.set_clip_rect(panel);
                child.spacing_mut().item_spacing = Vec2::ZERO;
                // Cabeçalho: voltar + título.
                let title = match self.settings_page {
                    Some(idx) => settings_section_label(idx, self.english()).to_string(),
                    None => {
                        if self.english() {
                            "Settings".to_string()
                        } else {
                            "Configurações".to_string()
                        }
                    }
                };
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    if icons::icon_button(ui, Icon::ChevronLeft, 54.0, p.icon_fg, p.menu_hover)
                        .clicked()
                    {
                        if self.settings_page.is_some() {
                            back = true;
                        } else {
                            close = true;
                        }
                    }
                    ui.label(
                        RichText::new(title)
                            .font(theme::semibold(14.0))
                            .color(p.text),
                    );
                });
                if self.settings_page.is_none() {
                    self.settings_main_list(&mut child, p, width);
                } else {
                    let output = egui::ScrollArea::vertical()
                        .id_salt("settings-scroll")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(&mut child, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                            ui.horizontal(|ui| {
                                ui.add_space(22.0);
                                ui.vertical(|ui| {
                                    ui.set_width((width - 44.0).max(200.0));
                                    ui.add_space(8.0);
                                    self.ui_settings_section(ui, p);
                                    ui.add_space(30.0);
                                });
                            });
                        });
                    widgets::paint_scrollbar_for(&child, &output, p, false);
                }
            });
        if back {
            self.settings_page = None;
            self.settings_slide_at = Some(Instant::now());
        }
        if close {
            self.show_settings = false;
            self.settings_page = None;
        }
        if self.show_settings && t < 1.0 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Lista principal das Configurações: header do perfil
    /// (avatar, nome semibold 13, sub muted) + itens oficiais
    /// (ícone em (26,8), texto semibold 13 em x76, valor muted à
    /// direita; ativo/pressionado discreto com ícone/texto brancos).
    fn settings_main_list(&mut self, ui: &mut egui::Ui, p: Palette, width: f32) {
        let profile = self.own_profile.clone();
        let name = profile
            .as_ref()
            .map(|pr| {
                format!(
                    "{} {}",
                    pr.first_name,
                    pr.last_name.clone().unwrap_or_default()
                )
                .trim()
                .to_string()
            })
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.me_name.clone());
        let sub = profile
            .as_ref()
            .and_then(|pr| {
                pr.username
                    .clone()
                    .map(|un| format!("@{un}"))
                    .or_else(|| pr.phone.clone())
            })
            .unwrap_or_default();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 62.0), egui::Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
        }
        theme::paint_ripple(ui, &resp, rect, p.menu_ripple);
        {
            let avatar_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 22.0, rect.top() + 7.0),
                Vec2::splat(48.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(avatar_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            avatar(
                &mut child,
                &initials(&name),
                theme::peer_color_index_for("self", &name),
                48.0,
                None,
                false,
                p,
            );
        }
        ui.painter().text(
            egui::pos2(rect.left() + 82.0, rect.top() + 22.0),
            egui::Align2::LEFT_CENTER,
            &name,
            theme::semibold(14.0),
            p.text,
        );
        if !sub.is_empty() {
            ui.painter().text(
                egui::pos2(rect.left() + 82.0, rect.top() + 42.0),
                egui::Align2::LEFT_CENTER,
                &sub,
                egui::FontId::proportional(13.0),
                p.muted,
            );
        }
        if resp.clicked() {
            self.settings_section = 0;
            self.settings_page = Some(0);
            self.settings_slide_at = Some(Instant::now());
            self.on_settings_section_open(0);
        }
        ui.add_space(6.0);
        widgets::menu_separator(ui, p);
        let icons = [
            Icon::Profile,
            Icon::Notifications,
            Icon::Privacy,
            Icon::Settings,
            Icon::Folder,
            Icon::Language,
            Icon::Storage,
            Icon::Proxy,
            Icon::Lock,
            Icon::Settings,
        ];
        let output = egui::ScrollArea::vertical()
            .id_salt("settings-nav-scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for (idx, icon) in icons.iter().enumerate() {
                    let label = settings_section_label(idx, self.english());
                    let value: Option<String> = match idx {
                        3 => Some(if self.settings.dark {
                            "Escuro".into()
                        } else {
                            "Claro".into()
                        }),
                        5 => Some(self.settings.language.clone()),
                        7 => self.settings.active_proxy.map(|_| "Ativo".to_string()),
                        _ => None,
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(width, 44.0), egui::Sense::click());
                    let active = resp.is_pointer_button_down_on();
                    if active {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::ZERO, p.selected);
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                    }
                    theme::paint_ripple(ui, &resp, rect, p.menu_ripple);
                    icon.draw(
                        ui.painter(),
                        egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 22.0, rect.top() + 10.0),
                            Vec2::splat(24.0),
                        ),
                        if active { Color32::WHITE } else { p.icon_fg },
                    );
                    ui.painter().text(
                        egui::pos2(rect.left() + 60.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(14.0),
                        if active { Color32::WHITE } else { p.text },
                    );
                    if let Some(value) = value {
                        ui.painter().text(
                            egui::pos2(rect.right() - 23.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            value,
                            egui::FontId::proportional(14.0),
                            if active {
                                Color32::WHITE
                            } else {
                                p.accent_text
                            },
                        );
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.settings_section = idx;
                        self.settings_page = Some(idx);
                        self.settings_slide_at = Some(Instant::now());
                        self.on_settings_section_open(idx);
                    }
                }
                ui.add_space(16.0);
            });
        widgets::paint_scrollbar_for(ui, &output, p, false);
    }

    fn on_settings_section_open(&mut self, idx: usize) {
        if self.demo {
            return;
        }
        match idx {
            0 if self.own_profile.is_none() => self.send_ext(ExtendedCommand::LoadOwnProfile),
            2 => {
                self.service
                    .send(Command::Surface(SurfaceCommand::LoadPrivacy));
                self.service
                    .send(Command::Surface(SurfaceCommand::LoadSessions));
            }
            _ => {}
        }
    }

    fn settings_toggle(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        label: &str,
        get: fn(&UiSettings) -> bool,
        set: fn(&mut UiSettings, bool),
    ) {
        let mut value = get(&self.settings);
        if widgets::toggle_row(ui, p, label, &mut value).changed() {
            set(&mut self.settings, value);
            self.persist_settings();
        }
    }

    fn ui_settings_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        match self.settings_section {
            0 => self.settings_profile(ui, p),
            1 => {
                self.settings_toggle(
                    ui,
                    p,
                    "Notificações de desktop",
                    |s| s.notifications,
                    |s, v| s.notifications = v,
                );
                self.settings_toggle(
                    ui,
                    p,
                    "Som de notificação",
                    |s| s.notify_sound,
                    |s, v| s.notify_sound = v,
                );
                self.settings_toggle(
                    ui,
                    p,
                    "Mostrar prévia da mensagem",
                    |s| s.notify_preview,
                    |s, v| s.notify_preview = v,
                );
                ui.label(
                    RichText::new(
                        "Chats silenciados não notificam, exceto menções diretas (@você).",
                    )
                    .color(p.muted)
                    .size(13.0),
                );
                ui.add_space(10.0);
                if widgets::button_secondary(ui, p, "Testar notificação").clicked() {
                    self.desktop_notify("Telegram Rust", "notificação de teste", None);
                    self.toast("Notificação enviada");
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(if self.tray_active() {
                        "Bandeja do sistema: ativa (ícone com badge de não lidas). Clicar numa notificação abre a conversa."
                    } else {
                        "Bandeja do sistema: nenhum watcher encontrado neste desktop. Clicar numa notificação abre a conversa quando há servidor de notificações."
                    })
                    .color(p.muted)
                    .size(13.0),
                );
            }
            2 => self.settings_privacy(ui, p),
            3 => self.settings_chat(ui, p),
            4 => self.settings_folders(ui, p),
            5 => {
                for lang in ["Português (Brasil)", "English"] {
                    if widgets::radio(ui, p, self.settings.language == lang, lang).clicked() {
                        self.settings.language = lang.to_string();
                        self.persist_settings();
                    }
                    ui.add_space(4.0);
                }
            }
            6 => self.settings_storage(ui, p),
            7 => self.settings_proxy(ui, p),
            8 => self.settings_security(ui, p),
            _ => self.settings_advanced(ui, p),
        }
    }

    fn settings_profile(&mut self, ui: &mut egui::Ui, p: Palette) {
        if self.profile_edit.is_none() {
            let pr = self.own_profile.clone();
            self.profile_edit = Some((
                pr.as_ref()
                    .map(|x| x.first_name.clone())
                    .unwrap_or_default(),
                pr.as_ref()
                    .and_then(|x| x.last_name.clone())
                    .unwrap_or_default(),
                pr.as_ref().and_then(|x| x.bio.clone()).unwrap_or_default(),
                pr.as_ref()
                    .and_then(|x| x.username.clone())
                    .unwrap_or_default(),
            ));
        }
        let (mut first, mut last, mut bio, mut username) =
            self.profile_edit.clone().unwrap_or_default();
        // Cabeçalho do perfil oficial: foto ⌀84 centrada
        // (`settingsInfoPhotoSize`), nome 17 semibold, @username.
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            let display = format!("{first} {last}").trim().to_string();
            let display = if display.is_empty() {
                self.me_name.clone()
            } else {
                display
            };
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(84.0), egui::Sense::hover());
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            avatar(
                &mut child,
                &initials(&display),
                theme::peer_color_index_for("self", &display),
                84.0,
                None,
                false,
                p,
            );
            ui.add_space(10.0);
            ui.label(
                RichText::new(&display)
                    .font(theme::semibold(17.0))
                    .color(p.text),
            );
            if !username.trim().is_empty() {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("@{}", username.trim().trim_start_matches('@')))
                        .color(p.muted)
                        .size(13.0),
                );
            }
            ui.add_space(14.0);
        });
        for (label, value, hint) in [
            ("Nome", &mut first, "Seu nome"),
            ("Sobrenome", &mut last, "Sobrenome (opcional)"),
            ("Bio", &mut bio, "Sobre você"),
            ("@username", &mut username, "username"),
        ] {
            ui.label(RichText::new(label).color(p.accent_text).size(12.0));
            widgets::text_field_underline(ui, p, value, hint, false);
            ui.add_space(10.0);
        }
        self.profile_edit = Some((first.clone(), last.clone(), bio.clone(), username.clone()));
        ui.horizontal(|ui| {
            if widgets::button_primary(ui, p, "Salvar perfil").clicked() {
                if self.demo {
                    self.toast("Perfil não enviado");
                } else {
                    self.send_ext(ExtendedCommand::EditOwnProfile {
                        first_name: Some(first.clone()),
                        last_name: Some(last.clone()),
                        bio: Some(bio.clone()),
                        username: Some(username.trim().trim_start_matches('@').to_string()),
                    });
                    self.toast("Perfil enviado ao servidor");
                }
                if let Some(pr) = &mut self.own_profile {
                    pr.first_name = first.clone();
                    pr.last_name = Some(last.clone());
                    pr.bio = Some(bio.clone());
                    pr.username = Some(username.clone());
                }
                self.me_name = format!("{first} {last}").trim().to_string();
            }
            ui.add_space(8.0);
            if widgets::button_secondary(ui, p, "Recarregar").clicked() {
                self.profile_edit = None;
                self.send_ext(ExtendedCommand::LoadOwnProfile);
            }
        });
        if let Some(pr) = &self.own_profile.clone() {
            ui.add_space(14.0);
            if let Some(phone) = &pr.phone {
                ui.label(
                    RichText::new(format!("Telefone: {phone}"))
                        .color(p.text)
                        .size(13.0),
                );
            }
            ui.label(
                RichText::new(if pr.premium {
                    "Telegram Premium: ativo"
                } else {
                    "Telegram Premium: inativo"
                })
                .color(p.muted)
                .size(13.0),
            );
        }
    }

    /// Gestão da verificação em duas etapas (settings >
    /// privacidade; reusada em Bloqueio e 2FA): status real do
    /// servidor, definir/trocar/remover senha e dica via SRP no
    /// core. Senhas mascaradas, limpas ao enviar, nunca logadas.
    fn ui_two_factor_management(&mut self, ui: &mut egui::Ui, p: Palette) {
        widgets::section_header(ui, p, "Verificação em duas etapas (2FA)");
        ui.add_space(6.0);
        if self.demo {
            ui.label(
                RichText::new("Modo demo: status e alterações de 2FA não são pedidos ao servidor.")
                    .color(p.muted)
                    .size(13.0),
            );
            return;
        }
        if !self.twofa_status_requested && !self.twofa_busy {
            self.twofa_status_requested = true;
            self.twofa_busy = true;
            self.service.send(Command::LoadTwoFactorStatus);
        }
        let status = self.twofa_status.clone();
        match &status {
            None => {
                ui.label(
                    RichText::new(if self.twofa_busy {
                        "Carregando status do servidor…"
                    } else {
                        "Status ainda não carregado."
                    })
                    .color(p.muted)
                    .size(13.0),
                );
                if !self.twofa_busy && widgets::button_secondary(ui, p, "Carregar status").clicked()
                {
                    self.twofa_status_requested = false;
                }
            }
            Some(status) => {
                ui.label(
                    RichText::new(if status.has_password {
                        "2FA ativo: senha adicional definida."
                    } else {
                        "2FA inativo: nenhuma senha adicional definida."
                    })
                    .color(p.text)
                    .size(13.0),
                );
                if let Some(hint) = &status.hint {
                    if !hint.is_empty() {
                        ui.label(
                            RichText::new(format!("Dica atual: {hint}"))
                                .color(p.muted)
                                .size(13.0),
                        );
                    }
                }
                if status.has_recovery {
                    ui.label(
                        RichText::new("E-mail de recuperação configurado.")
                            .color(p.muted)
                            .size(13.0),
                    );
                }
                if let Some(pattern) = &status.email_unconfirmed_pattern {
                    ui.label(
                        RichText::new(format!(
                            "E-mail de recuperação aguardando confirmação: {pattern}"
                        ))
                        .color(p.muted)
                        .size(13.0),
                    );
                }
                if let Some(reset) = status.pending_reset_date {
                    let days =
                        ((i64::from(reset) - jiff::Timestamp::now().as_second()) / 86_400).max(0);
                    ui.label(
                        RichText::new(format!(
                            "Redefinição de senha pendente (conclui em ~{days} dia(s))."
                        ))
                        .color(p.muted)
                        .size(13.0),
                    );
                }
            }
        }
        if let Some(message) = self.twofa_message.clone() {
            ui.add_space(6.0);
            ui.label(RichText::new(message).color(p.accent_text).size(13.0));
        }
        let has_password = status.as_ref().is_some_and(|s| s.has_password);
        let ready = status.is_some() && !self.twofa_busy;
        ui.add_space(10.0);
        if has_password {
            ui.label(RichText::new("Senha atual").color(p.accent_text).size(12.0));
            widgets::text_field_underline_password(
                ui,
                p,
                &mut self.twofa_current,
                "obrigatória para trocar ou remover",
                false,
            );
            ui.add_space(8.0);
        }
        ui.label(
            RichText::new(if has_password { "Nova senha" } else { "Senha" })
                .color(p.accent_text)
                .size(12.0),
        );
        widgets::text_field_underline_password(
            ui,
            p,
            &mut self.twofa_new,
            "senha adicional da conta",
            false,
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new("Confirmar nova senha")
                .color(p.accent_text)
                .size(12.0),
        );
        widgets::text_field_underline_password(
            ui,
            p,
            &mut self.twofa_confirm_new,
            "repita a nova senha",
            false,
        );
        ui.add_space(8.0);
        ui.label(RichText::new("Dica").color(p.accent_text).size(12.0));
        widgets::text_field_underline(
            ui,
            p,
            &mut self.twofa_hint,
            "dica exibida no login (opcional)",
            false,
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new("E-mail de recuperação")
                .color(p.accent_text)
                .size(12.0),
        );
        widgets::text_field_underline(
            ui,
            p,
            &mut self.twofa_email,
            "opcional; pede código de confirmação",
            false,
        );
        if has_password {
            ui.add_space(6.0);
            ui.label(
                RichText::new("Para mudar só a dica, redigite a mesma senha como nova.")
                    .color(p.muted)
                    .size(12.0),
            );
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let label = if has_password {
                "Trocar senha"
            } else {
                "Definir senha 2FA"
            };
            if widgets::tg_button(ui, p, widgets::ButtonKind::Primary, label, ready).clicked() {
                if has_password && self.twofa_current.is_empty() {
                    self.twofa_message = Some("Informe a senha atual.".into());
                } else if self.twofa_new.is_empty() {
                    self.twofa_message = Some("Informe a nova senha.".into());
                } else if self.twofa_new != self.twofa_confirm_new {
                    self.twofa_message = Some("Nova senha e confirmação não conferem.".into());
                } else {
                    self.twofa_busy = true;
                    self.twofa_message = None;
                    let email = self.twofa_email.trim().to_string();
                    self.service.send(Command::UpdateTwoFactor {
                        current_password: if has_password {
                            Some(self.twofa_current.clone())
                        } else {
                            None
                        },
                        new_password: Some(self.twofa_new.clone()),
                        hint: self.twofa_hint.clone(),
                        email: if email.is_empty() { None } else { Some(email) },
                    });
                    self.twofa_current.clear();
                    self.twofa_new.clear();
                    self.twofa_confirm_new.clear();
                }
            }
            ui.add_space(8.0);
            if widgets::tg_button(
                ui,
                p,
                widgets::ButtonKind::Secondary,
                "Atualizar status",
                !self.twofa_busy,
            )
            .clicked()
            {
                self.twofa_status_requested = false;
            }
        });
        // Confirmação do e-mail de recuperação pendente.
        if status
            .as_ref()
            .is_some_and(|s| s.email_unconfirmed_pattern.is_some())
        {
            ui.add_space(12.0);
            ui.label(
                RichText::new("Código de confirmação do e-mail")
                    .color(p.accent_text)
                    .size(12.0),
            );
            widgets::text_field_underline(
                ui,
                p,
                &mut self.twofa_email_code,
                "código recebido por e-mail",
                false,
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if widgets::tg_button(
                    ui,
                    p,
                    widgets::ButtonKind::Primary,
                    "Confirmar e-mail",
                    ready && !self.twofa_email_code.trim().is_empty(),
                )
                .clicked()
                {
                    self.twofa_busy = true;
                    self.twofa_message = None;
                    self.service.send(Command::ConfirmTwoFactorEmail {
                        code: self.twofa_email_code.trim().to_string(),
                    });
                    self.twofa_email_code.clear();
                }
                ui.add_space(8.0);
                if widgets::tg_button(
                    ui,
                    p,
                    widgets::ButtonKind::Secondary,
                    "Cancelar e-mail pendente",
                    ready,
                )
                .clicked()
                {
                    self.twofa_busy = true;
                    self.twofa_message = None;
                    self.service.send(Command::CancelTwoFactorEmail);
                }
            });
        }
        // Remoção com confirmação explícita.
        if has_password {
            ui.add_space(14.0);
            if !self.twofa_remove_confirm {
                if widgets::tg_button(ui, p, widgets::ButtonKind::Danger, "Remover 2FA", ready)
                    .clicked()
                {
                    self.twofa_remove_confirm = true;
                }
            } else {
                ui.label(
                    RichText::new(
                        "Remover a senha 2FA? A conta fica só com o código de login.                          Informe a senha atual acima e confirme.",
                    )
                    .color(p.danger)
                    .size(13.0),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::tg_button(
                        ui,
                        p,
                        widgets::ButtonKind::Danger,
                        "Remover mesmo assim",
                        ready,
                    )
                    .clicked()
                    {
                        if self.twofa_current.is_empty() {
                            self.twofa_message = Some("Informe a senha atual para remover.".into());
                        } else {
                            self.twofa_busy = true;
                            self.twofa_message = None;
                            self.service.send(Command::UpdateTwoFactor {
                                current_password: Some(self.twofa_current.clone()),
                                new_password: None,
                                hint: String::new(),
                                email: None,
                            });
                            self.twofa_current.clear();
                            self.twofa_new.clear();
                            self.twofa_confirm_new.clear();
                        }
                    }
                    ui.add_space(8.0);
                    if widgets::button_secondary(ui, p, "Cancelar").clicked() {
                        self.twofa_remove_confirm = false;
                    }
                });
            }
        }
        if self.twofa_busy {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                widgets::radial_loader(ui, p, 18.0);
                ui.label(
                    RichText::new("Falando com o servidor…")
                        .color(p.muted)
                        .size(13.0),
                );
            });
        }
    }

    fn settings_privacy(&mut self, ui: &mut egui::Ui, p: Palette) {
        self.ui_two_factor_management(ui, p);
        ui.add_space(18.0);
        widgets::section_header(ui, p, "Quem pode ver / me contatar");
        ui.add_space(6.0);
        if self.surface.privacy.is_empty() {
            ui.label(
                RichText::new("Privacidade ainda não carregada do servidor.")
                    .color(p.muted)
                    .size(13.0),
            );
            if widgets::button_secondary(ui, p, "Carregar privacidade").clicked() && !self.demo {
                self.service
                    .send(Command::Surface(SurfaceCommand::LoadPrivacy));
            }
        }
        // Reusa os dados da surface; edição completa lá também.
        for setting in self.surface.privacy.clone() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{:?}", setting.key))
                        .color(p.text)
                        .size(13.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:?}", setting.rule))
                            .color(p.accent_text)
                            .size(13.0),
                    );
                });
            });
            ui.add_space(4.0);
        }
        ui.add_space(8.0);
        if widgets::button_secondary(ui, p, "Editar privacidade e bloqueios").clicked() {
            self.surface.open = true;
            self.surface.tab = 4;
        }
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Dispositivos / sessões ativas");
        ui.add_space(6.0);
        if self.surface.sessions.is_empty() {
            ui.label(
                RichText::new("Sessões ainda não carregadas.")
                    .color(p.muted)
                    .size(13.0),
            );
            if widgets::button_secondary(ui, p, "Carregar sessões").clicked() && !self.demo {
                self.service
                    .send(Command::Surface(SurfaceCommand::LoadSessions));
            }
        }
        let mut reset: Option<String> = None;
        for session in self.surface.sessions.clone() {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}{} · {}",
                            if session.current { "★ " } else { "" },
                            session.device,
                            session.platform
                        ))
                        .color(p.text)
                        .size(13.0),
                    );
                    ui.label(
                        RichText::new(session.country.clone())
                            .color(p.muted)
                            .size(12.0),
                    );
                });
                if !session.current {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::button_danger(ui, p, "Encerrar").clicked() {
                            reset = Some(session.hash.clone());
                        }
                    });
                }
            });
            ui.add_space(6.0);
        }
        if let Some(hash) = reset {
            if !self.demo {
                self.service
                    .send(Command::Surface(SurfaceCommand::ResetSession { hash }));
            }
            self.toast("Sessão encerrada");
        }
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Mensagens apagadas e editadas");
        ui.add_space(6.0);
        self.settings_toggle(
            ui,
            p,
            "Guardar mensagens apagadas",
            |s| s.ghost_deleted,
            |s, v| s.ghost_deleted = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Guardar versões editadas",
            |s| s.ghost_edited,
            |s, v| s.ghost_edited = v,
        );
        ui.label(RichText::new("Cópias ficam só neste aparelho, a partir de agora; não recuperam o passado nem afetam outros dispositivos.").color(p.muted).size(13.0));
        for ghost in self.ghost_cache.iter().rev().take(20) {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "{} · {}: {}",
                    if ghost.edited { "editada" } else { "apagada" },
                    ghost.chat_name,
                    truncate(&ghost.text, 80)
                ))
                .color(p.text)
                .size(13.0),
            );
        }
        if !self.ghost_cache.is_empty()
            && widgets::button_danger(ui, p, "Limpar cópias locais").clicked()
        {
            self.ghost_cache.clear();
            self.toast("Cópias locais apagadas");
        }
    }

    fn settings_chat(&mut self, ui: &mut egui::Ui, p: Palette) {
        // Cards de preview do tema (Claro/Escuro) com mini-conversa.
        widgets::section_header(ui, p, "Tema");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(12.0, 0.0);
            let card_w = 80.0;
            for (dark, label) in [(false, "Claro"), (true, "Escuro")] {
                let tp = Palette::of(dark);
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(card_w, 110.0), egui::Sense::click());
                let preview = egui::Rect::from_min_size(rect.min, Vec2::new(card_w, 80.0));
                theme::paint_wallpaper(ui.painter(), preview, tp, self.settings.wallpaper_idx);
                // Mini bolhas do preview.
                let b_in = egui::Rect::from_min_size(
                    egui::pos2(preview.left() + 10.0, preview.top() + 12.0),
                    Vec2::new(card_w * 0.52, 18.0),
                );
                ui.painter()
                    .rect_filled(b_in, CornerRadius::same(6), tp.bubble);
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(b_in.left() + 8.0, b_in.top() + 8.0),
                        Vec2::new(b_in.width() - 24.0, 6.0),
                    ),
                    CornerRadius::same(3),
                    tp.muted,
                );
                let b_out = egui::Rect::from_min_size(
                    egui::pos2(preview.right() - 8.0 - card_w * 0.44, preview.top() + 40.0),
                    Vec2::new(card_w * 0.44, 18.0),
                );
                ui.painter()
                    .rect_filled(b_out, CornerRadius::same(6), tp.bubble_out);
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(b_out.left() + 8.0, b_out.top() + 8.0),
                        Vec2::new(b_out.width() - 24.0, 6.0),
                    ),
                    CornerRadius::same(3),
                    tp.text_out,
                );
                let selected = self.settings.dark == dark;
                ui.painter().rect_stroke(
                    preview,
                    CornerRadius::same(8),
                    egui::Stroke::new(
                        if selected { 2.0_f32 } else { 1.0 },
                        if selected { p.accent } else { p.separator },
                    ),
                    egui::StrokeKind::Inside,
                );
                // Rótulo + radio embaixo do preview.
                let cy = rect.top() + 96.0;
                let center = egui::pos2(rect.left() + 10.0, cy);
                ui.painter().circle_stroke(
                    center,
                    9.0,
                    egui::Stroke::new(2.0_f32, if selected { p.accent } else { p.checkbox_fg }),
                );
                if selected {
                    ui.painter().circle_filled(center, 4.5, p.accent);
                }
                ui.painter().text(
                    egui::pos2(rect.left() + 26.0, cy),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::FontId::proportional(13.0),
                    p.text,
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() && self.settings.dark != dark {
                    self.settings.dark = dark;
                    self.persist_settings();
                }
            }
        });
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Cor de destaque");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            const ACCENTS: [(u8, u8, u8); 6] = [
                (0x52, 0x88, 0xc1),
                (0x7d, 0x5b, 0xd6),
                (0x2e, 0xa6, 0x6e),
                (0xd6, 0x5b, 0x8a),
                (0xe0, 0x8a, 0x2e),
                (0x3a, 0xa7, 0xc9),
            ];
            for (idx, (r, g, b)) in ACCENTS.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
                ui.painter()
                    .circle_filled(rect.center(), 12.0, Color32::from_rgb(*r, *g, *b));
                if self.settings.accent_idx == idx {
                    ui.painter().circle_stroke(
                        rect.center(),
                        15.0,
                        egui::Stroke::new(2.0_f32, p.accent_text),
                    );
                }
                if resp.clicked() {
                    self.settings.accent_idx = idx;
                    self.persist_settings();
                }
            }
        });
        ui.add_space(16.0);
        // Papel de parede: thumbnails clicáveis.
        widgets::section_header(ui, p, "Papel de parede");
        ui.add_space(8.0);
        let labels = ["Padrão", "Grafite", "Azul", "Verde", "Roxo", "Sem padrão"];
        let thumb_w = 76.0;
        for row in 0..2 {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                for col in 0..3 {
                    let idx = row * 3 + col;
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(thumb_w, 96.0), egui::Sense::click());
                    let thumb = egui::Rect::from_min_size(rect.min, Vec2::new(thumb_w, 76.0));
                    theme::paint_wallpaper(ui.painter(), thumb, p, idx);
                    let selected = self.settings.wallpaper_idx == idx;
                    ui.painter().rect_stroke(
                        thumb,
                        CornerRadius::same(6),
                        egui::Stroke::new(
                            if selected { 2.0_f32 } else { 1.0 },
                            if selected { p.accent } else { p.separator },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    if selected {
                        let badge = egui::Rect::from_center_size(
                            egui::pos2(thumb.right() - 12.0, thumb.top() + 12.0),
                            Vec2::splat(18.0),
                        );
                        ui.painter().circle_filled(badge.center(), 9.0, p.accent);
                        Icon::Check.draw(ui.painter(), badge.shrink(4.0), Color32::WHITE);
                    }
                    ui.painter().text(
                        egui::pos2(rect.left() + 2.0, rect.top() + 86.0),
                        egui::Align2::LEFT_CENTER,
                        labels[idx],
                        egui::FontId::proportional(12.0),
                        p.muted,
                    );
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.settings.wallpaper_idx = idx;
                        self.persist_settings();
                    }
                }
            });
            ui.add_space(6.0);
        }
        ui.add_space(10.0);
        // Fonte.
        widgets::section_header(ui, p, "Tamanho da fonte");
        ui.horizontal(|ui| {
            let mut scale = self.settings.font_scale;
            let slider_w = (ui.available_width() - 64.0).max(80.0);
            let changed = ui
                .allocate_ui_with_layout(
                    Vec2::new(slider_w, 24.0),
                    Layout::left_to_right(Align::Center),
                    |ui| widgets::slider(ui, p, &mut scale, 0.85..=1.30).changed(),
                )
                .inner;
            if changed {
                self.settings.font_scale = (scale * 20.0).round() / 20.0;
                self.persist_settings();
            }
            ui.label(
                RichText::new(format!("{:.0}%", self.settings.font_scale * 100.0))
                    .color(p.muted)
                    .size(13.0),
            );
        });
        ui.add_space(12.0);
        self.settings_toggle(
            ui,
            p,
            "Animações da interface",
            |s| s.animations,
            |s, v| s.animations = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Enviar com Enter",
            |s| s.enter_sends,
            |s, v| s.enter_sends = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Emoji grande",
            |s| s.large_emoji,
            |s, v| s.large_emoji = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Mostrar histórias na lista",
            |s| s.show_stories,
            |s, v| s.show_stories = v,
        );
    }

    fn settings_folders(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.label(
            RichText::new(
                "Pastas sincronizadas com a conta. Ctrl+1..8 alterna; Ctrl+9 abre Arquivados.",
            )
            .color(p.muted)
            .size(13.0),
        );
        ui.add_space(10.0);
        let folders = self.folders.clone();
        for (idx, folder) in folders.iter().enumerate() {
            ui.horizontal(|ui| {
                Icon::Folder.draw(
                    ui.painter(),
                    egui::Rect::from_center_size(
                        ui.cursor().min + Vec2::new(12.0, 12.0),
                        Vec2::splat(24.0),
                    ),
                    p.icon_fg,
                );
                ui.add_space(34.0);
                ui.vertical(|ui| {
                    ui.set_min_width(92.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&folder.title)
                                .font(theme::semibold(13.0))
                                .color(p.text),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend),
                    );
                    ui.label(
                        RichText::new(format!("{} chats", folder.chat_ids.len()))
                            .color(p.muted)
                            .size(12.0),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button_danger(ui, p, "Excluir").clicked() {
                        self.folders.retain(|f| f.id != folder.id);
                        self.send_ext(ExtendedCommand::DeleteFolder { id: folder.id });
                        self.toast("Pasta excluída");
                    }
                    if widgets::button_secondary(ui, p, "Editar").clicked() {
                        self.folder_edit = Some(FolderEdit {
                            id: Some(folder.id),
                            title: folder.title.clone(),
                            contacts: folder.contacts,
                            non_contacts: folder.non_contacts,
                            groups: folder.groups,
                            broadcasts: folder.broadcasts,
                            bots: folder.bots,
                            exclude_muted: folder.exclude_muted,
                            exclude_read: folder.exclude_read,
                            exclude_archived: folder.exclude_archived,
                        });
                    }
                    if idx > 0
                        && icons::icon_button(ui, Icon::ChevronUp, 36.0, p.icon_fg, p.menu_hover)
                            .on_hover_text("Subir")
                            .clicked()
                    {
                        self.folders.swap(idx, idx - 1);
                        let order: Vec<i32> = self.folders.iter().map(|f| f.id).collect();
                        self.send_ext(ExtendedCommand::ReorderFolders { order });
                    }
                });
            });
            ui.add_space(8.0);
        }
        if widgets::button_primary(ui, p, "Nova pasta").clicked() {
            self.folder_edit = Some(FolderEdit {
                id: None,
                title: String::new(),
                contacts: false,
                non_contacts: false,
                groups: false,
                broadcasts: false,
                bots: false,
                exclude_muted: false,
                exclude_read: false,
                exclude_archived: false,
            });
        }
        // Editor inline da pasta.
        if let Some(mut edit) = self.folder_edit.clone() {
            ui.add_space(16.0);
            widgets::section_header(
                ui,
                p,
                if edit.id.is_some() {
                    "Editar pasta"
                } else {
                    "Nova pasta"
                },
            );
            ui.add_space(6.0);
            ui.label(RichText::new("Nome").color(p.accent_text).size(12.0));
            widgets::text_field_underline(ui, p, &mut edit.title, "Nome da pasta", false);
            ui.add_space(8.0);
            for (label, value) in [
                ("Contatos", &mut edit.contacts),
                ("Não contatos", &mut edit.non_contacts),
                ("Grupos", &mut edit.groups),
                ("Canais", &mut edit.broadcasts),
                ("Bots", &mut edit.bots),
                ("Excluir silenciados", &mut edit.exclude_muted),
                ("Excluir lidos", &mut edit.exclude_read),
                ("Excluir arquivados", &mut edit.exclude_archived),
            ] {
                widgets::toggle_row(ui, p, label, value);
                ui.add_space(4.0);
            }
            self.folder_edit = Some(edit.clone());
            ui.horizontal(|ui| {
                if widgets::button_primary(ui, p, "Salvar pasta").clicked()
                    && !edit.title.trim().is_empty()
                {
                    let draft = FolderDraft {
                        title: edit.title.clone(),
                        contacts: edit.contacts,
                        non_contacts: edit.non_contacts,
                        groups: edit.groups,
                        broadcasts: edit.broadcasts,
                        bots: edit.bots,
                        exclude_muted: edit.exclude_muted,
                        exclude_read: edit.exclude_read,
                        exclude_archived: edit.exclude_archived,
                        ..Default::default()
                    };
                    match edit.id {
                        Some(id) => {
                            if let Some(f) = self.folders.iter_mut().find(|f| f.id == id) {
                                f.title = edit.title.clone();
                            }
                            self.send_ext(ExtendedCommand::UpdateFolder { id, draft });
                        }
                        None => {
                            let new_id = self.folders.iter().map(|f| f.id).max().unwrap_or(0) + 1;
                            self.folders.push(FolderItem {
                                id: new_id,
                                title: edit.title.clone(),
                                ..Default::default()
                            });
                            self.send_ext(ExtendedCommand::CreateFolder { draft });
                        }
                    }
                    self.folder_edit = None;
                    self.toast("Pasta salva");
                }
                ui.add_space(8.0);
                if widgets::button_secondary(ui, p, "Cancelar").clicked() {
                    self.folder_edit = None;
                }
            });
        }
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Arquivados");
        ui.add_space(6.0);
        self.settings_toggle(
            ui,
            p,
            "Manter arquivados sem silenciar",
            |s| s.keep_archived_unmuted,
            |s, v| s.keep_archived_unmuted = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Mostrar não lidas dos arquivados",
            |s| s.archived_show_unread,
            |s, v| s.archived_show_unread = v,
        );
    }

    fn settings_storage(&mut self, ui: &mut egui::Ui, p: Palette) {
        let data = telegram_core::config::data_dir();
        let downloads = data.join("downloads");
        let cache = data.join("cache");
        for (label, dir) in [
            ("Downloads de mídia", &downloads),
            ("Cache", &cache),
            ("Dados do app", &data),
        ] {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).color(p.text).size(13.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(media_ui::format_file_size(dir_size_bytes(dir) as i64))
                            .color(p.muted)
                            .size(13.0),
                    );
                });
            });
            ui.add_space(6.0);
        }
        ui.horizontal_wrapped(|ui| {
            if widgets::button_danger(ui, p, "Limpar downloads").clicked() {
                let _ = std::fs::remove_dir_all(&downloads);
                self.media_local.clear();
                self.toast("Downloads limpos");
            }
            ui.add_space(8.0);
            if widgets::button_secondary(ui, p, "Limpar cache de mídia").clicked() {
                self.media_state.textures.clear();
                let _ = std::fs::remove_dir_all(&cache);
                self.toast("Cache limpo");
            }
        });
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Download automático");
        ui.add_space(6.0);
        self.settings_toggle(
            ui,
            p,
            "Fotos",
            |s| s.auto_dl_photos,
            |s, v| s.auto_dl_photos = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Vídeos e GIFs",
            |s| s.auto_dl_videos,
            |s, v| s.auto_dl_videos = v,
        );
        self.settings_toggle(
            ui,
            p,
            "Arquivos e áudios",
            |s| s.auto_dl_files,
            |s, v| s.auto_dl_files = v,
        );
    }

    fn settings_proxy(&mut self, ui: &mut egui::Ui, p: Palette) {
        let proxies = self.settings.proxies.clone();
        for (idx, proxy) in proxies.iter().enumerate() {
            ui.horizontal(|ui| {
                let active = self.settings.active_proxy == Some(idx);
                if widgets::radio(
                    ui,
                    p,
                    active,
                    &format!("{} {}:{}", proxy.kind, proxy.host, proxy.port),
                )
                .clicked()
                {
                    self.settings.active_proxy = if active { None } else { Some(idx) };
                    self.persist_settings();
                    self.reconnect_for_proxy();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::button_danger(ui, p, "Remover").clicked() {
                        self.settings.proxies.remove(idx);
                        if self.settings.active_proxy == Some(idx) {
                            self.settings.active_proxy = None;
                        }
                        self.persist_settings();
                    }
                });
            });
            ui.add_space(6.0);
        }
        if let Some(idx) = self.settings.active_proxy {
            if let Some(entry) = self.settings.proxies.get(idx).cloned() {
                ui.horizontal(|ui| {
                    if widgets::button_secondary(ui, p, "Testar proxy ativo").clicked() {
                        match entry.to_config(false) {
                            Some(config) => {
                                self.proxy_test_status = Some("testando…".into());
                                self.service.send(Command::TestProxy { proxy: config });
                            }
                            None => {
                                self.proxy_test_status = Some("✗ servidor/porta inválidos".into());
                            }
                        }
                    }
                });
                ui.add_space(6.0);
            }
        }
        if let Some(status) = &self.proxy_test_status {
            ui.label(RichText::new(status).color(p.muted).size(13.0));
            ui.add_space(6.0);
        }
        self.settings_toggle(
            ui,
            p,
            "Se o proxy falhar, conectar direto",
            |s| s.proxy_fallback_direct,
            |s, v| s.proxy_fallback_direct = v,
        );
        ui.label(
            RichText::new(
                "SOCKS5/HTTP e MTProxy (secret dd/ee, incl. fake-TLS) valem p/ todo o tráfego MTProto. Trocar o proxy ativo reconecta.",
            )
            .color(p.muted)
            .size(13.0),
        );
        ui.add_space(10.0);
        widgets::section_header(ui, p, "Adicionar proxy");
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for kind in ["SOCKS5", "HTTP", "MTProxy"] {
                if widgets::radio(ui, p, self.proxy_form.kind == kind, kind).clicked() {
                    self.proxy_form.kind = kind.to_string();
                }
            }
        });
        for (label, value, hint) in [
            ("Servidor", &mut self.proxy_form.host, "proxy.exemplo.com"),
            ("Porta", &mut self.proxy_form.port, "1080"),
            ("Usuário (opcional)", &mut self.proxy_form.user, ""),
            ("Senha/segredo (opcional)", &mut self.proxy_form.secret, ""),
        ] {
            ui.label(RichText::new(label).color(p.accent_text).size(12.0));
            widgets::text_field_underline(ui, p, value, hint, false);
            ui.add_space(8.0);
        }
        if widgets::button_primary(ui, p, "Adicionar").clicked() {
            if self.proxy_form.host.trim().is_empty() || self.proxy_form.port.trim().is_empty() {
                self.toast("Informe servidor e porta");
            } else {
                self.settings.proxies.push(self.proxy_form.clone());
                self.proxy_form = ProxyEntry::default();
                self.persist_settings();
                self.toast("Proxy salvo");
            }
        }
    }

    fn settings_security(&mut self, ui: &mut egui::Ui, p: Palette) {
        widgets::section_header(ui, p, "Código de bloqueio local");
        ui.add_space(6.0);
        ui.label(RichText::new("Trava só a interface neste aparelho (Ctrl+L). Não cifra a sessão nem os dados em disco.").color(p.muted).size(13.0));
        ui.add_space(8.0);
        let mut passcode = self.settings.passcode;
        if widgets::toggle_row(ui, p, "Bloqueio por código", &mut passcode).changed() {
            if passcode && self.settings.passcode_hash.is_empty() {
                self.toast("Defina o código abaixo primeiro");
            } else {
                self.settings.passcode = passcode;
                self.persist_settings();
            }
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Novo código").color(p.accent_text).size(12.0));
        widgets::text_field_underline(ui, p, &mut self.passcode_new, "mín. 4 dígitos", false);
        ui.add_space(8.0);
        ui.label(
            RichText::new("Confirmar código")
                .color(p.accent_text)
                .size(12.0),
        );
        widgets::text_field_underline(ui, p, &mut self.passcode_confirm, "repita o código", false);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if widgets::button_primary(ui, p, "Definir código").clicked() {
                if self.passcode_new.trim().len() < 4 {
                    self.toast("Código precisa de ao menos 4 caracteres");
                } else if self.passcode_new != self.passcode_confirm {
                    self.toast("Códigos não conferem");
                } else {
                    self.settings.passcode_hash = passcode_hash(self.passcode_new.trim());
                    self.settings.passcode = true;
                    self.passcode_new.clear();
                    self.passcode_confirm.clear();
                    self.persist_settings();
                    self.toast("Código definido — Ctrl+L trava");
                }
            }
            ui.add_space(8.0);
            if self.settings.passcode && widgets::button_secondary(ui, p, "Travar agora").clicked()
            {
                self.locked = true;
                self.passcode_input.clear();
            }
        });
        ui.add_space(18.0);
        self.ui_two_factor_management(ui, p);
    }

    fn settings_advanced(&mut self, ui: &mut egui::Ui, p: Palette) {
        widgets::section_header(ui, p, "Conexão");
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "Estado: {}",
                self.conn_status
                    .clone()
                    .unwrap_or_else(|| "conectado".into())
            ))
            .color(p.text)
            .size(13.0),
        );
        ui.label(
            RichText::new(format!(
                "Chats carregados: {} · Pastas: {}",
                self.chats.len(),
                self.folders.len()
            ))
            .color(p.muted)
            .size(13.0),
        );
        if let Some(idx) = self.settings.active_proxy {
            if let Some(proxy) = self.settings.proxies.get(idx) {
                ui.label(
                    RichText::new(format!(
                        "Proxy ativo: {} {}:{}",
                        proxy.kind, proxy.host, proxy.port
                    ))
                    .color(p.muted)
                    .size(13.0),
                );
            }
        }
        ui.add_space(10.0);
        self.settings_toggle(
            ui,
            p,
            "Fechar para a bandeja (tray)",
            |s| s.close_to_tray,
            |s, v| s.close_to_tray = v,
        );
        ui.add_space(16.0);
        widgets::section_header(ui, p, "Exportar dados");
        ui.add_space(6.0);
        ui.label(
            RichText::new("Exporta suas configurações e rascunhos para um arquivo local.")
                .color(p.muted)
                .size(13.0),
        );
        ui.add_space(8.0);
        if widgets::button_secondary(ui, p, "Exportar agora").clicked() {
            let dir = telegram_core::config::data_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("export-local.json");
            let payload = serde_json::json!({
                "exported_at": jiff::Timestamp::now().as_second(),
                "me": self.me_name,
                "chats": self.chats.iter().map(|c| serde_json::json!({"id": c.id, "name": c.name, "unread": c.unread})).collect::<Vec<_>>(),
                "drafts": self.drafts,
                "ghost_local": self.ghost_cache.iter().map(|g| serde_json::json!({"chat_id": g.chat_id, "chat": g.chat_name, "text": g.text, "date": g.date, "edited": g.edited})).collect::<Vec<_>>(),
            });
            match std::fs::write(&path, payload.to_string()) {
                Ok(()) => self.toast(format!("Exportado: {}", path.display())),
                Err(e) => self.toast(format!("Exportar: {e}")),
            }
        }
        ui.add_space(18.0);
        widgets::section_header(ui, p, "Zona de perigo");
        ui.add_space(6.0);
        if widgets::button_danger(ui, p, "Excluir minha conta").clicked() {
            self.confirm_delete_account = true;
            self.delete_account_text.clear();
        }
        if self.confirm_delete_account {
            ui.add_space(10.0);
            ui.label(
                RichText::new("Excluir a conta é irreversível. Digite EXCLUIR para continuar.")
                    .color(p.danger)
                    .size(13.0),
            );
            ui.add_space(8.0);
            widgets::text_field_underline(ui, p, &mut self.delete_account_text, "EXCLUIR", false);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if widgets::button_danger(ui, p, "Confirmar exclusão").clicked() {
                    if self.delete_account_text.trim() == "EXCLUIR" {
                        self.toast("Para excluir, acesse my.telegram.org/deactivate");
                        self.confirm_delete_account = false;
                    } else {
                        self.toast("Digite EXCLUIR para confirmar");
                    }
                }
                ui.add_space(8.0);
                if widgets::button_secondary(ui, p, "Cancelar").clicked() {
                    self.confirm_delete_account = false;
                }
            });
        }
        ui.add_space(18.0);
        ui.label(
            RichText::new(format!("Telegram Rust {}", env!("CARGO_PKG_VERSION")))
                .color(p.muted)
                .size(12.0),
        );
    }
}

impl App {
    // ---------------- informações do chat (3ª coluna) ----------------

    fn ui_info_panel(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let chat_id = self
            .info_chat_id
            .clone()
            .or_else(|| self.selected.clone())
            .unwrap_or_default();
        let chat = self
            .chat_info
            .as_ref()
            .filter(|info| info.chat.id == chat_id)
            .map(|info| info.chat.clone())
            .or_else(|| self.chats.iter().find(|c| c.id == chat_id).cloned());
        let Some(chat) = chat else {
            ui.vertical_centered(|ui| {
                ui.add_space(30.0);
                ui.label(RichText::new("Selecione um chat").color(p.muted));
            });
            return;
        };
        let info = self
            .chat_info
            .clone()
            .filter(|info| info.chat.id == chat_id);
        let output = egui::ScrollArea::vertical()
            .id_salt("info-scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                // Sem título "Informações": só o X discreto no canto.
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(6.0);
                        if icons::icon_button_glyph(
                            ui,
                            Icon::Close,
                            16.0,
                            p.cancel_fg,
                            p.menu_hover,
                        )
                        .on_hover_text("Fechar")
                        .clicked()
                        {
                            self.show_info = false;
                        }
                    });
                });
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    avatar(
                        ui,
                        &initials(&chat.name),
                        theme::peer_color_index_for(&chat.id, &chat.name),
                        96.0,
                        self.avatar_textures.get(&chat.id),
                        chat.online,
                        p,
                    );
                    ui.add_space(10.0);
                    color_emoji::inline_label(
                        ui,
                        &chat.name,
                        theme::semibold(17.0),
                        p.text,
                        ui.available_width(),
                    );
                    if chat.verified || chat.premium || chat.scam || chat.fake {
                        ui.label(
                            RichText::new(
                                [
                                    chat.verified.then_some("verificado"),
                                    chat.premium.then_some("Premium"),
                                    chat.scam.then_some("SCAM"),
                                    chat.fake.then_some("FAKE"),
                                ]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" · "),
                            )
                            .color(p.accent_text)
                            .size(12.0),
                        );
                    }
                    let status = match &info {
                        Some(info)
                            if matches!(chat.kind, ChatKind::Group | ChatKind::Channel)
                                && info.member_count.is_some() =>
                        {
                            let mut parts = vec![format!(
                                "{} {}",
                                format_count(info.member_count.unwrap_or_default()),
                                if chat.kind == ChatKind::Channel {
                                    "inscritos"
                                } else {
                                    "membros"
                                }
                            )];
                            if let Some(online) = info.online_count {
                                parts.push(format!("{online} online"));
                            }
                            parts.join(", ")
                        }
                        _ => chat_status_label(
                            &chat,
                            self.typing_chats.contains(&chat.id),
                            self.offset_secs,
                            jiff::Timestamp::now().as_second(),
                        ),
                    };
                    ui.label(RichText::new(status).color(p.sub_text).size(13.0));
                });
                ui.add_space(14.0);
                widgets::menu_separator(ui, p);
                // Bio / username / telefone copiáveis.
                let about = info
                    .as_ref()
                    .and_then(|i| i.about.clone())
                    .or_else(|| chat.bio.clone());
                let mut copy: Option<String> = None;
                let rows: Vec<(Icon, String, String)> = {
                    let mut rows = Vec::new();
                    if let Some(about) = about.filter(|a| !a.is_empty()) {
                        rows.push((Icon::Profile, about, "bio".into()));
                    }
                    if let Some(username) = &chat.username {
                        rows.push((Icon::Link, format!("@{username}"), "nome de usuário".into()));
                    }
                    if let Some(phone) = &chat.phone {
                        rows.push((Icon::Phone, phone.clone(), "telefone".into()));
                    }
                    if let Some(link) = info.as_ref().and_then(|i| i.invite_link.clone()) {
                        rows.push((Icon::Share, link, "link de convite".into()));
                    }
                    rows
                };
                for (icon, value, label) in rows {
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 48.0),
                        egui::Sense::click(),
                    );
                    if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    icon.draw(
                        ui.painter(),
                        egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 20.0, rect.top() + 12.0),
                            Vec2::splat(24.0),
                        ),
                        p.icon_fg,
                    );
                    let text_w = (rect.width() - 62.0 - 14.0).max(40.0);
                    widgets::paint_elided(
                        ui,
                        egui::pos2(rect.left() + 62.0, rect.top() + 7.0),
                        &value,
                        egui::FontId::proportional(13.0),
                        p.text,
                        text_w,
                    );
                    widgets::paint_elided(
                        ui,
                        egui::pos2(rect.left() + 62.0, rect.top() + 26.0),
                        &label,
                        egui::FontId::proportional(12.0),
                        p.sub_text,
                        text_w,
                    );
                    if resp.on_hover_text("Copiar").clicked() {
                        copy = Some(value);
                    }
                }
                if let Some(text) = copy {
                    ui.ctx().copy_text(text);
                    self.toast("Copiado");
                }
                if info.is_none() && !self.demo {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        widgets::radial_loader(ui, p, 24.0);
                        ui.label(RichText::new("carregando informações…").color(p.muted));
                    });
                }
                // Toggle de notificações (linha info oficial).
                {
                    let mut notify = !chat.muted;
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 48.0),
                        egui::Sense::click(),
                    );
                    if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                    }
                    Icon::Notifications.draw(
                        ui.painter(),
                        egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 20.0, rect.top() + 12.0),
                            Vec2::splat(24.0),
                        ),
                        p.icon_fg,
                    );
                    ui.painter().text(
                        egui::pos2(rect.left() + 62.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Notificações",
                        egui::FontId::proportional(13.0),
                        p.text,
                    );
                    let toggle_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.right() - 34.0, rect.center().y),
                        Vec2::new(36.0, 20.0),
                    );
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(toggle_rect)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    let toggled = widgets::toggle_switch(&mut child, p, &mut notify).changed();
                    if resp.clicked() && !toggled {
                        notify = !notify;
                    }
                    if notify == chat.muted {
                        self.handle_chat_action(ChatAction::Mute(
                            chat.id.clone(),
                            if notify { None } else { Some(i64::MAX / 2) },
                        ));
                    }
                }
                widgets::menu_separator(ui, p);
                // Abas oficiais (sem contador no rótulo):
                // Membros/Mídia/Arquivos/Links/Música/Voz/GIFs.
                let tabs = [
                    "Membros", "Mídia", "Arquivos", "Links", "Música", "Voz", "GIFs",
                ];
                egui::ScrollArea::horizontal()
                    .id_salt("info-tabs")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.add_space(14.0);
                            for (idx, label) in tabs.iter().enumerate() {
                                let active = self.info_tab == idx;
                                let resp = ui.add(
                                    egui::Label::new(
                                        RichText::new(*label)
                                            .font(theme::semibold(13.0))
                                            .color(if active { p.accent_text } else { p.sub_text }),
                                    )
                                    .sense(egui::Sense::click()),
                                );
                                if active {
                                    ui.painter().hline(
                                        resp.rect.x_range(),
                                        resp.rect.bottom() + 6.0,
                                        egui::Stroke::new(2.0_f32, p.accent),
                                    );
                                }
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    self.info_tab = idx;
                                    if idx == 0
                                        && matches!(chat.kind, ChatKind::Group | ChatKind::Channel)
                                        && !self.demo
                                    {
                                        self.service.send(Command::Surface(
                                            SurfaceCommand::LoadMembers {
                                                chat_id: chat.id.clone(),
                                            },
                                        ));
                                    }
                                }
                                ui.add_space(18.0);
                            }
                        });
                    });
                ui.add_space(8.0);
                widgets::menu_separator(ui, p);
                ui.add_space(6.0);
                match self.info_tab {
                    0 => {
                        if matches!(chat.kind, ChatKind::Group | ChatKind::Channel) {
                            if self.surface.members.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.add_space(20.0);
                                    ui.label(
                                        RichText::new("Nenhum membro carregado ainda.")
                                            .color(p.sub_text)
                                            .size(13.0),
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(12.0);
                                    if widgets::button_secondary(ui, p, "Carregar membros")
                                        .clicked()
                                        && !self.demo
                                    {
                                        self.service.send(Command::Surface(
                                            SurfaceCommand::LoadMembers {
                                                chat_id: chat.id.clone(),
                                            },
                                        ));
                                    }
                                });
                            }
                            // Linha de membro oficial: avatar 42,
                            // nome semibold 13, cargo/@ 12 muted,
                            // hover largura total.
                            for member in self.surface.members.clone() {
                                let (rect, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 54.0),
                                    egui::Sense::click(),
                                );
                                if resp.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::ZERO,
                                        p.menu_hover,
                                    );
                                }
                                let avatar_rect = egui::Rect::from_min_size(
                                    egui::pos2(rect.left() + 14.0, rect.top() + 6.0),
                                    Vec2::splat(42.0),
                                );
                                widgets::paint_avatar(
                                    ui.painter(),
                                    avatar_rect,
                                    p,
                                    &member.name,
                                    avatar_color_index(&member.name),
                                    false,
                                    false,
                                    p.panel,
                                );
                                let sub = member
                                    .rank
                                    .clone()
                                    .filter(|r| !r.is_empty())
                                    .or_else(|| member.username.as_ref().map(|u| format!("@{u}")))
                                    .unwrap_or_else(|| member.role.label().to_string());
                                let text_w = (rect.width() - 68.0 - 14.0).max(40.0);
                                widgets::paint_elided(
                                    ui,
                                    egui::pos2(rect.left() + 68.0, rect.top() + 10.0),
                                    &member.name,
                                    theme::semibold(13.0),
                                    p.text,
                                    text_w,
                                );
                                widgets::paint_elided(
                                    ui,
                                    egui::pos2(rect.left() + 68.0, rect.top() + 29.0),
                                    &sub,
                                    egui::FontId::proportional(12.0),
                                    p.sub_text,
                                    text_w,
                                );
                            }
                            ui.horizontal(|ui| {
                                ui.add_space(12.0);
                                if widgets::button_secondary(ui, p, "Administradores").clicked() {
                                    self.surface.open = true;
                                    self.surface.tab = 5;
                                }
                            });
                        } else {
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.label(
                                    RichText::new("Chat privado: sem lista de membros.")
                                        .color(p.sub_text)
                                        .size(13.0),
                                );
                            });
                        }
                    }
                    tab => {
                        // Mídia compartilhada já carregada: grade
                        // 3 colunas p/ mídia/GIFs, linhas c/ ícone
                        // p/ arquivos/links/música/voz; clique salta.
                        let history = self.histories.get(&chat.id).cloned().unwrap_or_default();
                        let mut items: Vec<MessageItem> = Vec::new();
                        for msg in history.iter().rev() {
                            let matches_tab = match tab {
                                1 => msg.media.as_ref().is_some_and(|m| {
                                    matches!(
                                        m.kind,
                                        MediaKind::Photo | MediaKind::Video | MediaKind::RoundVideo
                                    )
                                }),
                                2 => msg
                                    .media
                                    .as_ref()
                                    .is_some_and(|m| m.kind == MediaKind::Document),
                                3 => {
                                    msg.webpage.is_some()
                                        || msg.entities.iter().any(|e| {
                                            matches!(e.kind, EntityKind::Url | EntityKind::TextUrl)
                                        })
                                }
                                4 => msg
                                    .media
                                    .as_ref()
                                    .is_some_and(|m| m.kind == MediaKind::Audio),
                                5 => msg
                                    .media
                                    .as_ref()
                                    .is_some_and(|m| m.kind == MediaKind::Voice),
                                6 => msg.media.as_ref().is_some_and(|m| m.kind == MediaKind::Gif),
                                _ => false,
                            };
                            if matches_tab {
                                items.push(msg.clone());
                            }
                            if items.len() >= 60 {
                                break;
                            }
                        }
                        if items.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.label(
                                    RichText::new("Nada por aqui ainda.")
                                        .color(p.sub_text)
                                        .size(13.0),
                                );
                            });
                        } else if matches!(tab, 1 | 6) {
                            let cell = (ui.available_width() - 4.0) / 3.0;
                            for row in items.chunks(3) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                                    ui.add_space(1.0);
                                    for msg in row {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            Vec2::splat(cell),
                                            egui::Sense::click(),
                                        );
                                        match msg.media.as_ref().and_then(|m| m.thumbnail.as_ref())
                                        {
                                            Some(bytes) => paint_reply_thumb(
                                                ui,
                                                p,
                                                rect,
                                                &format!("info:{}:{}", chat.id, msg.id),
                                                Some(bytes),
                                            ),
                                            None => {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::ZERO,
                                                    p.chip,
                                                );
                                                Icon::Image.draw(
                                                    ui.painter(),
                                                    egui::Rect::from_center_size(
                                                        rect.center(),
                                                        Vec2::splat(28.0),
                                                    ),
                                                    p.emoji_icon_fg,
                                                );
                                            }
                                        }
                                        if resp.hovered() {
                                            ui.ctx()
                                                .set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        if resp.clicked() {
                                            self.open_chat(&chat.id);
                                            self.jump_to_message(msg.id);
                                        }
                                    }
                                });
                                ui.add_space(2.0);
                            }
                        } else {
                            for msg in &items {
                                let (icon, title, sub) = match tab {
                                    3 => (
                                        Icon::Link,
                                        if msg.text.is_empty() {
                                            "Link".to_string()
                                        } else {
                                            msg.text.replace('\n', " ")
                                        },
                                        String::new(),
                                    ),
                                    4 | 5 => (
                                        Icon::VoiceWave,
                                        msg.media
                                            .as_ref()
                                            .and_then(|m| m.file_name.clone())
                                            .unwrap_or_else(|| {
                                                if tab == 5 {
                                                    "Mensagem de voz".into()
                                                } else {
                                                    "Áudio".into()
                                                }
                                            }),
                                        msg.media
                                            .as_ref()
                                            .and_then(|m| m.duration_secs)
                                            .map(duration_label)
                                            .unwrap_or_default(),
                                    ),
                                    _ => (
                                        Icon::File,
                                        msg.media
                                            .as_ref()
                                            .and_then(|m| m.file_name.clone())
                                            .unwrap_or_else(|| truncate(&msg.text, 40)),
                                        msg.media
                                            .as_ref()
                                            .and_then(|m| m.file_size)
                                            .map(|n| format!("{} KB", (n / 1024).max(1)))
                                            .unwrap_or_default(),
                                    ),
                                };
                                let (rect, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 48.0),
                                    egui::Sense::click(),
                                );
                                if resp.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::ZERO,
                                        p.menu_hover,
                                    );
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                ui.painter().circle_filled(
                                    egui::pos2(rect.left() + 35.0, rect.center().y),
                                    21.0,
                                    p.file_in_bg,
                                );
                                icon.draw(
                                    ui.painter(),
                                    egui::Rect::from_center_size(
                                        egui::pos2(rect.left() + 35.0, rect.center().y),
                                        Vec2::splat(22.0),
                                    ),
                                    Color32::WHITE,
                                );
                                let text_w = (rect.width() - 68.0 - 14.0).max(40.0);
                                widgets::paint_elided(
                                    ui,
                                    egui::pos2(rect.left() + 68.0, rect.top() + 7.0),
                                    &title,
                                    egui::FontId::proportional(13.0),
                                    p.text,
                                    text_w,
                                );
                                if !sub.is_empty() {
                                    widgets::paint_elided(
                                        ui,
                                        egui::pos2(rect.left() + 68.0, rect.top() + 26.0),
                                        &sub,
                                        egui::FontId::proportional(12.0),
                                        p.sub_text,
                                        text_w,
                                    );
                                }
                                if resp.clicked() {
                                    self.open_chat(&chat.id);
                                    self.jump_to_message(msg.id);
                                }
                            }
                        }
                    }
                }
                ui.add_space(14.0);
                widgets::menu_separator(ui, p);
                // Ações destrutivas / bloqueio.
                if matches!(chat.kind, ChatKind::Group | ChatKind::Channel) {
                    if drawer_row(ui, p, Icon::Leave, "Sair do chat", true).clicked() {
                        self.confirm_chat = Some(ChatAction::LeaveChat(chat.id.clone()));
                    }
                } else {
                    let blocked = info.as_ref().is_some_and(|i| i.blocked);
                    if drawer_row(
                        ui,
                        p,
                        Icon::Shield,
                        if blocked { "Desbloquear" } else { "Bloquear" },
                        !blocked,
                    )
                    .clicked()
                    {
                        if blocked {
                            self.handle_chat_action(ChatAction::Block(chat.id.clone(), false));
                        } else {
                            self.confirm_chat = Some(ChatAction::Block(chat.id.clone(), true));
                        }
                    }
                    if drawer_row(ui, p, Icon::Trash, "Excluir conversa", true).clicked() {
                        self.confirm_chat = Some(ChatAction::DeleteChat(chat.id.clone()));
                    }
                }
                if drawer_row(ui, p, Icon::Shield, "Denunciar", true).clicked() {
                    self.open_report_peer(chat.id.clone());
                }
                ui.add_space(18.0);
            });
        widgets::paint_scrollbar_for(ui, &output, p, false);
    }

    // ---------------- contatos ----------------

    fn ui_contacts_panel(&mut self, ctx: &egui::Context) {
        if !self.show_contacts {
            return;
        }
        let p = self.palette();
        let screen = ctx.content_rect();
        // Seção na coluna esquerda (trilho + lista), sem véu.
        let rail = if self.folders.is_empty() {
            0.0
        } else {
            theme::metrics::FOLDER_RAIL
        };
        let width = if screen.width() < 720.0 {
            screen.width()
        } else {
            rail + ((screen.width() - rail) * theme::metrics::LIST_RATIO)
                .clamp(theme::metrics::LIST_MIN, theme::metrics::LIST_MAX)
        };
        let mut close = false;
        let mut open: Option<String> = None;
        egui::Area::new(egui::Id::new("contacts-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let panel =
                    egui::Rect::from_min_size(screen.min, Vec2::new(width, screen.height()));
                ui.painter().rect_filled(panel, CornerRadius::ZERO, p.panel);
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(panel.right() - 1.0, panel.top()),
                        Vec2::new(1.0, panel.height()),
                    ),
                    CornerRadius::ZERO,
                    p.separator,
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(panel)
                        .layout(Layout::top_down(Align::LEFT)),
                );
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    if icons::icon_button(ui, Icon::ChevronLeft, 54.0, p.icon_fg, p.menu_hover)
                        .clicked()
                    {
                        close = true;
                    }
                    ui.label(
                        RichText::new("Contatos")
                            .font(theme::semibold(14.0))
                            .color(p.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(10.0);
                        if icons::icon_button(ui, Icon::Plus, 54.0, p.accent_text, p.menu_hover)
                            .on_hover_text("Novo contato")
                            .clicked()
                        {
                            self.toast("Adicionar contato em breve");
                        }
                    });
                });
                child.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - 20.0, 35.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            widgets::search_pill(
                                ui,
                                p,
                                &mut self.contact_search,
                                "Buscar contatos",
                            );
                        },
                    );
                });
                child.add_space(8.0);
                let query = self.contact_search.to_lowercase();
                let contacts: Vec<ContactItem> = self
                    .contacts
                    .iter()
                    .filter(|c| {
                        query.is_empty()
                            || c.name.to_lowercase().contains(&query)
                            || c.username
                                .as_ref()
                                .is_some_and(|u| u.to_lowercase().contains(&query))
                    })
                    .cloned()
                    .collect();
                egui::ScrollArea::vertical()
                    .id_salt("contacts-scroll")
                    .auto_shrink([false, false])
                    .show(&mut child, |ui| {
                        if contacts.is_empty() {
                            if query.is_empty() && !self.demo {
                                widgets::skeleton_rows(ui, p, 6);
                            } else {
                                widgets::empty_state(
                                    ui,
                                    p,
                                    Icon::Profile,
                                    "Nenhum contato",
                                    "Nenhum resultado para a busca.",
                                );
                            }
                        }
                        for contact in &contacts {
                            let (rect, resp) = ui
                                .allocate_exact_size(Vec2::new(width, 62.0), egui::Sense::click());
                            if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                            }
                            theme::paint_ripple(ui, &resp, rect, p.ripple);
                            let mut row = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect.shrink2(Vec2::new(10.0, 8.0)))
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            avatar(
                                &mut row,
                                &initials(&contact.name),
                                theme::peer_color_index_for(&contact.chat_id, &contact.name),
                                46.0,
                                self.avatar_textures.get(&contact.chat_id),
                                contact.online,
                                p,
                            );
                            row.add_space(12.0);
                            row.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    color_emoji::inline_label(
                                        ui,
                                        &contact.name,
                                        theme::semibold(13.0),
                                        p.text,
                                        ui.available_width(),
                                    );
                                    if contact.verified {
                                        let (r, _) = ui.allocate_exact_size(
                                            Vec2::splat(15.0),
                                            egui::Sense::hover(),
                                        );
                                        widgets::paint_verified_badge(ui.painter(), r, p, false);
                                    }
                                    if contact.premium {
                                        let (r, _) = ui.allocate_exact_size(
                                            Vec2::splat(15.0),
                                            egui::Sense::hover(),
                                        );
                                        widgets::paint_premium_badge(ui.painter(), r, p);
                                    }
                                });
                                let sub = if contact.online {
                                    "online".to_string()
                                } else if let Some(un) = &contact.username {
                                    format!("@{un}")
                                } else if let Some(phone) = &contact.phone {
                                    phone.clone()
                                } else {
                                    "visto recentemente".into()
                                };
                                ui.label(
                                    RichText::new(sub)
                                        .color(if contact.online {
                                            p.accent_text
                                        } else {
                                            p.muted
                                        })
                                        .size(13.0),
                                );
                            });
                            if resp.clicked() {
                                open = Some(contact.chat_id.clone());
                            }
                        }
                    });
            });
        if close {
            self.show_contacts = false;
        }
        if let Some(id) = open {
            self.show_contacts = false;
            if self.chats.iter().any(|c| c.id == id) {
                self.open_chat(&id);
            } else if !self.demo {
                self.service.send(Command::ResolveUsername { username: id });
            } else {
                self.open_chat(&id);
            }
        }
    }

    // ---------------- chamadas ----------------

    fn ui_calls_panel(&mut self, ctx: &egui::Context) {
        if !self.show_calls {
            return;
        }
        let p = self.palette();
        let screen = ctx.content_rect();
        // Seção na coluna esquerda (trilho + lista), sem véu.
        let rail = if self.folders.is_empty() {
            0.0
        } else {
            theme::metrics::FOLDER_RAIL
        };
        let width = if screen.width() < 720.0 {
            screen.width()
        } else {
            rail + ((screen.width() - rail) * theme::metrics::LIST_RATIO)
                .clamp(theme::metrics::LIST_MIN, theme::metrics::LIST_MAX)
        };
        let mut close = false;
        let mut call: Option<String> = None;
        egui::Area::new(egui::Id::new("calls-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let panel =
                    egui::Rect::from_min_size(screen.min, Vec2::new(width, screen.height()));
                ui.painter().rect_filled(panel, CornerRadius::ZERO, p.panel);
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(panel.right() - 1.0, panel.top()),
                        Vec2::new(1.0, panel.height()),
                    ),
                    CornerRadius::ZERO,
                    p.separator,
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(panel)
                        .layout(Layout::top_down(Align::LEFT)),
                );
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    if icons::icon_button(ui, Icon::ChevronLeft, 54.0, p.icon_fg, p.menu_hover)
                        .clicked()
                    {
                        close = true;
                    }
                    ui.label(
                        RichText::new("Chamadas")
                            .font(theme::semibold(14.0))
                            .color(p.text),
                    );
                });
                child.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - 28.0, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new("Chamadas recentes")
                                    .color(p.accent_text)
                                    .font(theme::semibold(13.0)),
                            );
                        },
                    );
                });
                child.add_space(8.0);
                let now = jiff::Timestamp::now().as_second();
                egui::ScrollArea::vertical()
                    .id_salt("calls-scroll")
                    .auto_shrink([false, false])
                    .show(&mut child, |ui| {
                        if self.calls_log.is_empty() {
                            widgets::empty_state(
                                ui,
                                p,
                                Icon::Phone,
                                "Nenhuma chamada",
                                "Suas chamadas recentes aparecem aqui.",
                            );
                        }
                        for entry in self.calls_log.clone() {
                            let (rect, resp) = ui
                                .allocate_exact_size(Vec2::new(width, 62.0), egui::Sense::click());
                            if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
                            }
                            theme::paint_ripple(ui, &resp, rect, p.ripple);
                            let mut row = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect.shrink2(Vec2::new(10.0, 8.0)))
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            avatar(
                                &mut row,
                                &initials(&entry.name),
                                theme::peer_color_index_for(&entry.chat_id, &entry.name),
                                46.0,
                                self.avatar_textures.get(&entry.chat_id),
                                false,
                                p,
                            );
                            row.add_space(12.0);
                            row.vertical(|ui| {
                                color_emoji::inline_label(
                                    ui,
                                    &entry.name,
                                    theme::semibold(13.0),
                                    if entry.missed { p.danger } else { p.text },
                                    ui.available_width(),
                                );
                                let arrow = if entry.outgoing { "↗" } else { "↙" };
                                let kind = if entry.video { "vídeo" } else { "voz" };
                                let dur = if entry.missed {
                                    "perdida".to_string()
                                } else {
                                    duration_label(entry.duration_secs as f64)
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{arrow} {kind} · {dur} · {}",
                                        list_date_label(entry.date, now, self.offset_secs)
                                    ))
                                    .color(p.muted)
                                    .size(13.0),
                                );
                            });
                            row.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let icon = if entry.video {
                                    Icon::Video
                                } else {
                                    Icon::Phone
                                };
                                icon.draw(
                                    ui.painter(),
                                    egui::Rect::from_center_size(
                                        ui.cursor().center(),
                                        Vec2::splat(22.0),
                                    ),
                                    p.accent_text,
                                );
                            });
                            if resp.clicked() {
                                call = Some(entry.chat_id.clone());
                            }
                        }
                    });
            });
        if close {
            self.show_calls = false;
        }
        if let Some(id) = call {
            self.show_calls = false;
            if let Some(chat) = self.chats.iter().find(|c| c.id == id).cloned() {
                match chat.kind {
                    ChatKind::User => self.start_direct_call(&chat),
                    _ => self.join_group_call(&chat),
                }
            }
        }
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or_default();
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod wave2a_tests {
    use super::*;

    #[test]
    fn emoji_search_by_name_pt_en() {
        assert!(emoji_matches_query("❤️", &normalize_search("coração")));
        assert!(emoji_matches_query("❤️", &normalize_search("heart")));
        assert!(emoji_matches_query("🔥", &normalize_search("fogo")));
        assert!(emoji_matches_query("🐱", &normalize_search("gato")));
        assert!(emoji_matches_query("✈️", &normalize_search("avião")));
        assert!(!emoji_matches_query("🐱", &normalize_search("cachorro")));
        assert_eq!(normalize_search("Avião"), "aviao");
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }

    #[test]
    fn list_date_formats() {
        // 2026-12-28 12:00 UTC (segunda-feira)
        let now = 1_798_459_200;
        assert_eq!(list_date_label(now - 3600, now, 0), "11:00");
        assert_eq!(list_date_label(now - 86_400, now, 0), "dom");
        assert_eq!(list_date_label(now - 30 * 86_400, now, 0), "28.11.26");
        assert_eq!(date_pill_label(now, now, 0), "Hoje");
        assert_eq!(date_pill_label(now - 86_400, now, 0), "Ontem");
    }

    #[test]
    fn grouping_same_sender() {
        let mk = |id: i32, sender: &str, date: i64| MessageItem {
            id,
            sender: Some(sender.into()),
            date,
            ..Default::default()
        };
        let msgs = vec![
            mk(1, "Ana", 100),
            mk(2, "Ana", 160),
            mk(3, "Bob", 200),
            mk(4, "Bob", 5000),
        ];
        assert_eq!(
            group_flags(&msgs),
            vec![(true, false), (false, true), (true, true), (true, true)]
        );
    }

    #[test]
    fn entity_slicing_utf16() {
        let text = "oi 😀 mundo";
        // "mundo" começa no UTF-16 6 (oi=2, espaço=1, emoji=2, espaço=1)
        let e = MessageEntityItem::new(EntityKind::Bold, 6, 5);
        let segs = entity_segments(text, &[e]);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].text, "mundo");
        assert_eq!(segs[1].kinds, vec![EntityKind::Bold]);
        assert!(
            entity_segments(text, &[MessageEntityItem::new(EntityKind::Bold, 99, 5)])
                .iter()
                .all(|s| s.kinds.is_empty())
        );
    }

    #[test]
    fn folder_shortcuts_official() {
        assert_eq!(folder_shortcut(1, 3), FolderShortcut::All);
        assert_eq!(folder_shortcut(2, 3), FolderShortcut::Folder(0));
        assert_eq!(folder_shortcut(4, 3), FolderShortcut::Folder(2));
        assert_eq!(folder_shortcut(5, 3), FolderShortcut::None);
        assert_eq!(folder_shortcut(9, 3), FolderShortcut::Archived);
        assert_eq!(folder_shortcut(9, 8), FolderShortcut::Archived);
    }

    #[test]
    fn trim_entities_shifts_offsets() {
        let e = MessageEntityItem::new(EntityKind::Bold, 3, 5);
        let out = trim_entities("  oi mundo  ", vec![e]);
        assert_eq!((out[0].offset, out[0].length), (1, 5));
        assert!(
            trim_entities("abc", vec![MessageEntityItem::new(EntityKind::Bold, 10, 2)]).is_empty()
        );
    }

    #[test]
    fn date_jump_parse() {
        // 2026-12-28 00:00 UTC
        assert_eq!(parse_date_jump("2026-12-28", 0), Some(1_798_416_000));
        assert_eq!(parse_date_jump("2026-02-30", 0), None);
        assert_eq!(parse_date_jump("28/12/2026", 0), None);
        assert_eq!(
            parse_date_jump("2026-12-28", -3 * 3600),
            Some(1_798_416_000 + 3 * 3600)
        );
    }

    #[test]
    fn local_search_and_labels() {
        let mk = |id: i32, text: &str| MessageItem {
            id,
            text: text.into(),
            ..Default::default()
        };
        let msgs = vec![mk(1, "Rust puro"), mk(2, "outra"), mk(3, "mais rust aqui")];
        assert_eq!(local_search_ids(&msgs, "rust"), vec![1, 3]);
        assert!(local_search_ids(&msgs, " ").is_empty());
        assert_eq!(file_size_label(2_400_000), "2.3 MB");
        assert_eq!(duration_label(42.0), "0:42");
        assert_eq!(duration_label(3725.0), "1:02:05");
        assert_eq!(media_dimensions(Some(1280), Some(800)), (430.0, 268.75));
        assert_eq!(media_dimensions(None, None), (320.0, 240.0));
        assert_eq!(
            split_words("oi mundo\nde novo"),
            vec!["oi", " ", "mundo", "\n", "de", " ", "novo"]
        );
    }

    #[test]
    fn last_seen_relative() {
        let now = 1_798_459_200; // 2026-12-28 12:00 UTC
        assert_eq!(last_seen_label(now - 30, now, 0), "visto agora mesmo");
        assert_eq!(last_seen_label(now - 600, now, 0), "visto há 10 min");
        assert_eq!(last_seen_label(now - 7200, now, 0), "visto às 10:00");
        assert_eq!(
            last_seen_label(now - 86_400, now, 0),
            "visto ontem às 12:00"
        );
    }

    #[test]
    fn formatting_entity_offsets() {
        let e = formatting_entity("a 😀 b", (2, 3), EntityKind::Italic, None).unwrap();
        assert_eq!((e.offset, e.length), (2, 2));
        assert!(formatting_entity("abc", (1, 1), EntityKind::Bold, None).is_none());
    }

    #[test]
    fn wave2a2_helpers() {
        assert_eq!(ease_out_circ(0.0), 0.0);
        assert!((ease_out_circ(1.0) - 1.0).abs() < 1e-6);
        assert!(ease_out_circ(0.5) > 0.8);
        assert_eq!(passcode_hash("1234"), passcode_hash("1234"));
        assert_ne!(passcode_hash("1234"), passcode_hash("4321"));
        assert_eq!(settings_section_label(3, false), "Configurações de chat");
        assert_eq!(settings_section_label(3, true), "Chat Settings");
        assert!(is_single_emoji("🎉"));
        assert!(is_single_emoji("👍🏽"));
        assert!(is_single_emoji("🇧🇷"));
        assert!(is_single_emoji("👨‍👩‍👧"));
        assert!(!is_single_emoji("🎉🎉"));
        assert!(!is_single_emoji("oi 🎉"));
        assert!(!is_single_emoji(""));
    }

    #[test]
    fn bubble_geometry_official() {
        // Teto 430 com margens 16/56; grupo incoming inset 54.
        assert_eq!(bubble_max_width(1200.0, 56.0, 16.0), 430.0);
        assert_eq!(bubble_max_width(448.0, 54.0, 56.0), 338.0);
        assert_eq!(bubble_max_width(448.0, 56.0, 16.0), 376.0);
        assert_eq!(bubble_max_width(200.0, 56.0, 16.0), 140.0);
        // Meta inline só se couber na última linha
        // (msgDateSpace 12 entre texto e meta).
        assert!(meta_inline_fits(98.0, 50.0, 160.0));
        assert!(!meta_inline_fits(100.0, 50.0, 160.0));
    }

    #[test]
    fn album_grouping_by_grouped_id() {
        let mk = |id: i32, gid: Option<i64>| MessageItem {
            id,
            grouped_id: gid,
            media: Some(telegram_core::model::MediaInfo {
                kind: MediaKind::Photo,
                ..Default::default()
            }),
            ..Default::default()
        };
        let msgs = vec![
            mk(1, None),
            mk(2, Some(9)),
            mk(3, Some(9)),
            mk(4, Some(9)),
            mk(5, Some(7)),
        ];
        let groups = album_groups(&msgs);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[&1], vec![1, 2, 3]);
    }
}

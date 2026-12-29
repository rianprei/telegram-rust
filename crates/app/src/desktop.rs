//! Integração desktop Linux via D-Bus (zbus, Rust puro — já estava na
//! árvore via accesskit; nenhum C novo):
//!
//! - **Tray real**: `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`
//!   servidos no barramento de sessão e registrados no
//!   `org.kde.StatusNotifierWatcher` (KDE, GNOME com extensão, waybar,
//!   etc.). Menu mostrar/ocultar/sair, clique no ícone alterna a
//!   janela, badge de não lidas desenhado no `IconPixmap` + tooltip.
//!   Se o watcher aparecer depois (painel reiniciou), re-registra via
//!   `NameOwnerChanged`.
//! - **Notificações com clique**: `org.freedesktop.Notifications`
//!   com ação `default`; o sinal `ActionInvoked` volta pelo mesmo
//!   barramento e vira [`DesktopEvent::OpenChat`] — a UI foca a
//!   janela e abre a conversa. Sem servidor de notificações, cai p/
//!   `notify-send` (sem clique, declarado).
//!
//! Tudo roda em threads próprias (API blocking do zbus); a UI só
//! recebe eventos por canal e pede repaint.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use zbus::blocking::{Connection, MessageIterator};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, MatchRule};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopEvent {
    /// Clique no ícone da tray ou item mostrar/ocultar do menu.
    ToggleWindow,
    /// Item "Sair" do menu da tray.
    Quit,
    /// Clique numa notificação: abrir esta conversa.
    OpenChat(String),
}

#[derive(Default)]
struct Shared {
    unread: u32,
    window_visible: bool,
    tray_registered: bool,
    menu_revision: u32,
    /// notification id -> chat_id (p/ o clique abrir a conversa).
    notifications: HashMap<u32, String>,
}

type SharedState = Arc<Mutex<Shared>>;
/// `(título, ícones (w, h, ARGB), título do corpo, corpo)` da spec SNI.
type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);
type Repaint = Arc<dyn Fn() + Send + Sync>;

fn emit(shared: &SharedState, tx: &Sender<DesktopEvent>, repaint: &Repaint, event: DesktopEvent) {
    let _ = shared;
    if tx.send(event).is_ok() {
        repaint();
    }
}

// ---------------------------------------------------------------------
// Ícone com badge (ARGB32 network order, como manda a spec SNI)
// ---------------------------------------------------------------------

const ICON_SIZE: i32 = 48;

fn digit_rows(digit: u8) -> [&'static str; 5] {
    match digit {
        b'0' => ["###", "# #", "# #", "# #", "###"],
        b'1' => [" # ", "## ", " # ", " # ", "###"],
        b'2' => ["###", "  #", "###", "#  ", "###"],
        b'3' => ["###", "  #", " ##", "  #", "###"],
        b'4' => ["# #", "# #", "###", "  #", "  #"],
        b'5' => ["###", "#  ", "###", "  #", "###"],
        b'6' => ["###", "#  ", "###", "# #", "###"],
        b'7' => ["###", "  #", " # ", " # ", " # "],
        b'8' => ["###", "# #", "###", "# #", "###"],
        _ => ["###", "# #", "###", "  #", "###"],
    }
}

/// Ícone 48x48: círculo azul com avião de papel branco e, se houver
/// não lidas, badge vermelho com o número (teto 99).
pub fn icon_pixmap(unread: u32) -> Vec<(i32, i32, Vec<u8>)> {
    let size = ICON_SIZE as usize;
    let mut pixels = vec![0u8; size * size * 4];
    let mut put = |x: i32, y: i32, argb: [u8; 4]| {
        if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
            let at = (y as usize * size + x as usize) * 4;
            pixels[at..at + 4].copy_from_slice(&argb);
        }
    };
    let center = ICON_SIZE as f32 / 2.0;
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            if dx * dx + dy * dy <= (center - 1.0) * (center - 1.0) {
                put(x, y, [255, 0x2a, 0xab, 0xee]);
            }
        }
    }
    // Avião de papel simplificado (triângulo apontando p/ direita-cima).
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let (fx, fy) = (x as f32, y as f32);
            let in_plane = fx > 13.0
                && fx < 36.0
                && fy > 12.0
                && fy < 36.0
                && (fy - 12.0) > (fx - 13.0) * 0.55
                && (36.0 - fy) > (fx - 13.0) * 0.55;
            if in_plane {
                put(x, y, [255, 255, 255, 255]);
            }
        }
    }
    if unread > 0 {
        let label = if unread > 99 {
            "99".to_string()
        } else {
            unread.to_string()
        };
        let scale = 2i32;
        let text_w = label.len() as i32 * 4 * scale - scale;
        let badge_r = (text_w / 2 + 5).max(10);
        let (cx, cy) = (ICON_SIZE - badge_r - 1, badge_r + 1);
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy <= badge_r * badge_r {
                    put(x, y, [255, 0xe5, 0x39, 0x35]);
                }
            }
        }
        let start_x = cx - text_w / 2;
        let start_y = cy - (5 * scale) / 2;
        for (i, digit) in label.bytes().enumerate() {
            for (row, line) in digit_rows(digit).iter().enumerate() {
                for (col, ch) in line.chars().enumerate() {
                    if ch == '#' {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                put(
                                    start_x + (i as i32 * 4 + col as i32) * scale + dx,
                                    start_y + row as i32 * scale + dy,
                                    [255, 255, 255, 255],
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    vec![(ICON_SIZE, ICON_SIZE, pixels)]
}

// ---------------------------------------------------------------------
// StatusNotifierItem
// ---------------------------------------------------------------------

struct TrayItem {
    shared: SharedState,
    tx: Sender<DesktopEvent>,
    repaint: Repaint,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl TrayItem {
    #[zbus(property)]
    fn category(&self) -> &'static str {
        "Communications"
    }

    #[zbus(property)]
    fn id(&self) -> &'static str {
        "telegram-rust"
    }

    #[zbus(property)]
    fn title(&self) -> &'static str {
        "Telegram Rust"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "Active"
    }

    #[zbus(property)]
    fn icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let unread = self.shared.lock().map(|s| s.unread).unwrap_or(0);
        icon_pixmap(unread)
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        let unread = self.shared.lock().map(|s| s.unread).unwrap_or(0);
        let body = if unread == 0 {
            String::new()
        } else if unread == 1 {
            "1 mensagem não lida".to_string()
        } else {
            format!("{unread} mensagens não lidas")
        };
        (
            String::new(),
            icon_pixmap(unread),
            "Telegram Rust".to_string(),
            body,
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_static_str_unchecked("/MenuBar").into()
    }

    fn activate(&self, _x: i32, _y: i32) {
        emit(
            &self.shared,
            &self.tx,
            &self.repaint,
            DesktopEvent::ToggleWindow,
        );
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        emit(
            &self.shared,
            &self.tx,
            &self.repaint,
            DesktopEvent::ToggleWindow,
        );
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        // O menu de verdade é o DBusMenu em /MenuBar (propriedade
        // Menu); hosts SNI abrem ele sozinhos no clique direito.
    }

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_attention_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_overlay_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------
// DBusMenu (com.canonical.dbusmenu)
// ---------------------------------------------------------------------

const MENU_TOGGLE: i32 = 1;
const MENU_SEPARATOR: i32 = 2;
const MENU_QUIT: i32 = 3;

struct TrayMenu {
    shared: SharedState,
    tx: Sender<DesktopEvent>,
    repaint: Repaint,
}

type MenuLayout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

impl TrayMenu {
    fn item(&self, id: i32) -> MenuLayout {
        let (visible, unread) = self
            .shared
            .lock()
            .map(|s| (s.window_visible, s.unread))
            .unwrap_or((true, 0));
        let mut props: HashMap<String, OwnedValue> = HashMap::new();
        let mut set = |key: &str, value: Value<'_>| {
            if let Ok(owned) = OwnedValue::try_from(value) {
                props.insert(key.to_string(), owned);
            }
        };
        match id {
            MENU_TOGGLE => {
                let label = if visible {
                    "Ocultar janela".to_string()
                } else if unread > 0 {
                    format!("Mostrar janela ({unread} não lidas)")
                } else {
                    "Mostrar janela".to_string()
                };
                set("label", Value::from(label.as_str()));
                set("enabled", Value::from(true));
                set("visible", Value::from(true));
            }
            MENU_SEPARATOR => {
                set("type", Value::from("separator"));
                set("visible", Value::from(true));
            }
            MENU_QUIT => {
                set("label", Value::from("Sair"));
                set("enabled", Value::from(true));
                set("visible", Value::from(true));
            }
            _ => {}
        }
        (id, props, Vec::new())
    }

    fn layout(&self) -> MenuLayout {
        let children = [MENU_TOGGLE, MENU_SEPARATOR, MENU_QUIT]
            .iter()
            .filter_map(|id| OwnedValue::try_from(Value::from(self.item(*id))).ok())
            .collect();
        (0, HashMap::new(), children)
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl TrayMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, MenuLayout) {
        let revision = self.shared.lock().map(|s| s.menu_revision).unwrap_or(0);
        (revision, self.layout())
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        ids.iter()
            .map(|id| {
                let (id, props, _) = self.item(*id);
                (id, props)
            })
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> OwnedValue {
        let (_, props, _) = self.item(id);
        props
            .get(name)
            .cloned()
            .unwrap_or_else(|| OwnedValue::try_from(Value::from("")).expect("variant vazia"))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        match id {
            MENU_TOGGLE => emit(
                &self.shared,
                &self.tx,
                &self.repaint,
                DesktopEvent::ToggleWindow,
            ),
            MENU_QUIT => emit(&self.shared, &self.tx, &self.repaint, DesktopEvent::Quit),
            _ => {}
        }
    }

    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        let mut unknown = Vec::new();
        for (id, event_id, data, timestamp) in events {
            if [MENU_TOGGLE, MENU_SEPARATOR, MENU_QUIT].contains(&id) {
                self.event(id, &event_id, data, timestamp);
            } else {
                unknown.push(id);
            }
        }
        unknown
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &SignalEmitter<'_>,
        updated: Vec<(i32, HashMap<String, OwnedValue>)>,
        removed: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------
// Serviço
// ---------------------------------------------------------------------

pub struct DesktopService {
    connection: Option<Connection>,
    shared: SharedState,
    pub events: Receiver<DesktopEvent>,
}

impl DesktopService {
    /// Sobe tray + ouvinte de notificações. Sem barramento de sessão
    /// devolve serviço inerte (notificações caem p/ notify-send) —
    /// nunca derruba o app por falta de desktop.
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_at(None, repaint)
    }

    /// Igual a [`Self::start`], num barramento explícito (testes com
    /// dbus-daemon privado).
    pub fn start_at(address: Option<&str>, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, events) = std::sync::mpsc::channel();
        let shared: SharedState = Arc::new(Mutex::new(Shared {
            window_visible: true,
            ..Shared::default()
        }));
        let repaint: Repaint = Arc::new(repaint);
        let connection = Self::connect(address, &shared, &tx, &repaint).ok();
        Self {
            connection,
            shared,
            events,
        }
    }

    fn connect(
        address: Option<&str>,
        shared: &SharedState,
        tx: &Sender<DesktopEvent>,
        repaint: &Repaint,
    ) -> zbus::Result<Connection> {
        let item = TrayItem {
            shared: Arc::clone(shared),
            tx: tx.clone(),
            repaint: Arc::clone(repaint),
        };
        let menu = TrayMenu {
            shared: Arc::clone(shared),
            tx: tx.clone(),
            repaint: Arc::clone(repaint),
        };
        // Nome no padrão SNI: org.kde.StatusNotifierItem-<pid>-1.
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let builder = match address {
            Some(address) => zbus::blocking::connection::Builder::address(address)?,
            None => zbus::blocking::connection::Builder::session()?,
        };
        let connection = builder
            .name(name.as_str())?
            .serve_at("/StatusNotifierItem", item)?
            .serve_at("/MenuBar", menu)?
            .build()?;
        register_tray(&connection, shared);
        spawn_signal_listeners(&connection, shared, tx, repaint);
        Ok(connection)
    }

    /// Só p/ teste: houve barramento de sessão utilizável.
    #[cfg(test)]
    pub fn has_bus(&self) -> bool {
        self.connection.is_some()
    }

    pub fn tray_registered(&self) -> bool {
        self.shared
            .lock()
            .map(|s| s.tray_registered)
            .unwrap_or(false)
    }

    /// Atualiza badge/tooltip/menu. Barato: só emite sinais se mudou.
    pub fn set_unread(&self, unread: u32) {
        let changed = self
            .shared
            .lock()
            .map(|mut s| {
                if s.unread != unread {
                    s.unread = unread;
                    s.menu_revision = s.menu_revision.wrapping_add(1);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if changed {
            self.emit_tray_refresh();
        }
    }

    pub fn set_window_visible(&self, visible: bool) {
        let changed = self
            .shared
            .lock()
            .map(|mut s| {
                if s.window_visible != visible {
                    s.window_visible = visible;
                    s.menu_revision = s.menu_revision.wrapping_add(1);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if changed {
            self.emit_menu_refresh();
        }
    }

    fn emit_tray_refresh(&self) {
        let Some(connection) = &self.connection else {
            return;
        };
        if let Ok(iface) = connection
            .object_server()
            .interface::<_, TrayItem>("/StatusNotifierItem")
        {
            let emitter = iface.signal_emitter();
            let _ = zbus::block_on(TrayItem::new_icon(emitter));
            let _ = zbus::block_on(TrayItem::new_tool_tip(emitter));
        }
        self.emit_menu_refresh();
    }

    fn emit_menu_refresh(&self) {
        let Some(connection) = &self.connection else {
            return;
        };
        let revision = self.shared.lock().map(|s| s.menu_revision).unwrap_or(0);
        if let Ok(iface) = connection
            .object_server()
            .interface::<_, TrayMenu>("/MenuBar")
        {
            let _ = zbus::block_on(TrayMenu::layout_updated(
                iface.signal_emitter(),
                revision,
                0,
            ));
        }
    }

    /// Notificação desktop com ação de clique quando há chat.
    /// Devolve `true` se foi pelo D-Bus (clique funciona).
    pub fn notify(&self, title: &str, body: &str, chat_id: Option<&str>) -> bool {
        if let Some(connection) = &self.connection {
            let actions: Vec<&str> = if chat_id.is_some() {
                vec!["default", "Abrir conversa"]
            } else {
                Vec::new()
            };
            let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
            hints.insert("urgency", Value::from(1u8));
            hints.insert("desktop-entry", Value::from("telegram-rust"));
            let reply = connection.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Telegram Rust",
                    0u32,
                    "",
                    title,
                    body,
                    actions,
                    hints,
                    -1i32,
                ),
            );
            if let Ok(message) = reply {
                if let Ok(id) = message.body().deserialize::<u32>() {
                    if let (Some(chat_id), Ok(mut shared)) = (chat_id, self.shared.lock()) {
                        shared.notifications.insert(id, chat_id.to_string());
                    }
                    return true;
                }
            }
        }
        // Fallback sem clique: notify-send (declarado na UI).
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "Telegram Rust", title, body])
            .spawn();
        false
    }
}

fn register_tray(connection: &Connection, shared: &SharedState) {
    let service = connection
        .unique_name()
        .map(|name| name.to_string())
        .unwrap_or_default();
    let ok = connection
        .call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "RegisterStatusNotifierItem",
            &(service.as_str(),),
        )
        .is_ok();
    if let Ok(mut shared) = shared.lock() {
        shared.tray_registered = ok;
    }
}

fn spawn_signal_listeners(
    connection: &Connection,
    shared: &SharedState,
    tx: &Sender<DesktopEvent>,
    repaint: &Repaint,
) {
    // Clique/fecho de notificação.
    if let Ok(rule) = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.Notifications")
        .map(|b| b.build())
    {
        if let Ok(iterator) = MessageIterator::for_match_rule(rule, connection, Some(16)) {
            let shared = Arc::clone(shared);
            let tx = tx.clone();
            let repaint = Arc::clone(repaint);
            std::thread::spawn(move || {
                for message in iterator {
                    let Ok(message) = message else { continue };
                    let header = message.header();
                    match header.member().map(|m| m.as_str()) {
                        Some("ActionInvoked") => {
                            if let Ok((id, _action)) = message.body().deserialize::<(u32, String)>()
                            {
                                let chat_id = shared
                                    .lock()
                                    .ok()
                                    .and_then(|mut s| s.notifications.remove(&id));
                                if let Some(chat_id) = chat_id {
                                    emit(&shared, &tx, &repaint, DesktopEvent::OpenChat(chat_id));
                                }
                            }
                        }
                        Some("NotificationClosed") => {
                            if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() {
                                if let Ok(mut shared) = shared.lock() {
                                    shared.notifications.remove(&id);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
    }
    // Watcher da tray (re)apareceu: re-registra.
    if let Ok(rule) = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|b| b.interface("org.freedesktop.DBus"))
        .and_then(|b| b.member("NameOwnerChanged"))
        .map(|b| b.build())
    {
        if let Ok(iterator) = MessageIterator::for_match_rule(rule, connection, Some(16)) {
            let connection = connection.clone();
            let shared = Arc::clone(shared);
            std::thread::spawn(move || {
                for message in iterator {
                    let Ok(message) = message else { continue };
                    if let Ok((name, _old, new)) =
                        message.body().deserialize::<(String, String, String)>()
                    {
                        if name == "org.kde.StatusNotifierWatcher" && !new.is_empty() {
                            register_tray(&connection, &shared);
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::time::Duration;

    #[derive(Default, Clone)]
    struct FakeWatcher {
        registered: Arc<Mutex<Vec<String>>>,
    }

    #[interface(name = "org.kde.StatusNotifierWatcher")]
    impl FakeWatcher {
        fn register_status_notifier_item(&self, service: &str) {
            self.registered.lock().unwrap().push(service.to_string());
        }
        fn register_status_notifier_host(&self, _service: &str) {}
        #[zbus(property)]
        fn registered_status_notifier_items(&self) -> Vec<String> {
            self.registered.lock().unwrap().clone()
        }
        #[zbus(property)]
        fn is_status_notifier_host_registered(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn protocol_version(&self) -> i32 {
            0
        }
    }

    type FakeCalls = Arc<Mutex<Vec<(String, String, Vec<String>)>>>;

    #[derive(Default, Clone)]
    struct FakeNotifications {
        calls: FakeCalls,
    }

    #[interface(name = "org.freedesktop.Notifications")]
    impl FakeNotifications {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            app_name: &str,
            _replaces_id: u32,
            _icon: &str,
            summary: &str,
            body: &str,
            actions: Vec<String>,
            _hints: HashMap<String, Value<'_>>,
            _expire: i32,
        ) -> u32 {
            self.calls
                .lock()
                .unwrap()
                .push((summary.to_string(), body.to_string(), actions));
            let _ = app_name;
            42
        }
        fn get_capabilities(&self) -> Vec<String> {
            vec!["actions".into()]
        }
        #[zbus(signal)]
        async fn action_invoked(
            emitter: &SignalEmitter<'_>,
            id: u32,
            action_key: &str,
        ) -> zbus::Result<()>;
        #[zbus(signal)]
        async fn notification_closed(
            emitter: &SignalEmitter<'_>,
            id: u32,
            reason: u32,
        ) -> zbus::Result<()>;
    }

    /// Barramento privado + watcher/notifications falsos: prova
    /// registro da tray, menu, badge, Notify com ação e o clique
    /// voltando como OpenChat — sem depender de um painel real.
    #[test]
    fn tray_e_notificacao_em_barramento_privado() {
        let mut daemon = match std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                eprintln!("sem dbus-daemon ({e}); teste pulado");
                return;
            }
        };
        let mut reader = BufReader::new(daemon.stdout.take().unwrap());
        let mut address = String::new();
        reader.read_line(&mut address).unwrap();
        let address = address.trim().to_string();
        assert!(address.starts_with("unix:"), "endereço: {address}");

        let watcher = FakeWatcher::default();
        let notifications = FakeNotifications::default();
        let server = zbus::blocking::connection::Builder::address(address.as_str())
            .unwrap()
            .name("org.kde.StatusNotifierWatcher")
            .unwrap()
            .name("org.freedesktop.Notifications")
            .unwrap()
            .serve_at("/StatusNotifierWatcher", watcher.clone())
            .unwrap()
            .serve_at("/org/freedesktop/Notifications", notifications.clone())
            .unwrap()
            .build()
            .unwrap();

        let service = DesktopService::start_at(Some(&address), || {});
        assert!(service.has_bus());
        assert!(service.tray_registered(), "tray registrou no watcher");
        assert_eq!(watcher.registered.lock().unwrap().len(), 1);

        // Propriedades do item + badge.
        service.set_unread(7);
        let client = zbus::blocking::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .unwrap();
        let item_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let get_prop = |iface: &str, prop: &str| {
            client
                .call_method(
                    Some(item_name.as_str()),
                    "/StatusNotifierItem",
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &(iface, prop),
                )
                .unwrap()
                .body()
                .deserialize::<OwnedValue>()
                .unwrap()
        };
        let title: String = get_prop("org.kde.StatusNotifierItem", "Title")
            .try_into()
            .unwrap();
        assert_eq!(title, "Telegram Rust");
        let pixmap: Vec<(i32, i32, Vec<u8>)> = get_prop("org.kde.StatusNotifierItem", "IconPixmap")
            .try_into()
            .unwrap();
        assert_eq!(pixmap[0].0, ICON_SIZE);
        assert_eq!(pixmap[0].2.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        // Badge vermelho presente no canto superior direito.
        assert!(
            pixmap[0]
                .2
                .chunks(4)
                .any(|px| px == [255, 0xe5, 0x39, 0x35]),
            "badge de não lidas desenhado"
        );

        // Menu: layout com mostrar/ocultar + sair; clique em Sair.
        let reply = client
            .call_method(
                Some(item_name.as_str()),
                "/MenuBar",
                Some("com.canonical.dbusmenu"),
                "GetLayout",
                &(0i32, -1i32, Vec::<String>::new()),
            )
            .unwrap();
        let (_revision, layout) = reply.body().deserialize::<(u32, MenuLayout)>().unwrap();
        assert_eq!(layout.2.len(), 3, "toggle + separador + sair");
        client
            .call_method(
                Some(item_name.as_str()),
                "/MenuBar",
                Some("com.canonical.dbusmenu"),
                "Event",
                &(MENU_TOGGLE, "clicked", Value::from(0i32), 0u32),
            )
            .unwrap();
        assert_eq!(
            service.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            DesktopEvent::ToggleWindow
        );

        // Notificação com ação default; clique abre o chat certo.
        assert!(service.notify("Lia", "oi", Some("chat-9")));
        {
            let calls = notifications.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "Lia");
            assert_eq!(calls[0].2, vec!["default", "Abrir conversa"]);
        }
        let iface = server
            .object_server()
            .interface::<_, FakeNotifications>("/org/freedesktop/Notifications")
            .unwrap();
        zbus::block_on(FakeNotifications::action_invoked(
            iface.signal_emitter(),
            42,
            "default",
        ))
        .unwrap();
        assert_eq!(
            service.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            DesktopEvent::OpenChat("chat-9".into())
        );

        drop(service);
        drop(client);
        drop(server);
        let _ = daemon.kill();
    }

    #[test]
    fn icone_sem_nao_lidas_nao_tem_badge() {
        let pixmap = icon_pixmap(0);
        assert!(!pixmap[0]
            .2
            .chunks(4)
            .any(|px| px == [255, 0xe5, 0x39, 0x35]));
        let pixmap = icon_pixmap(150);
        assert!(pixmap[0]
            .2
            .chunks(4)
            .any(|px| px == [255, 0xe5, 0x39, 0x35]));
    }
}

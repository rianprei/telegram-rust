// Ícones vetoriais próprios, desenhados à mão com paths do `Painter` do egui.
//
// Nenhum asset é copiado de outro cliente: cada glifo é um conjunto de
// segmentos, arcos amostrados, curvas de Bézier cúbicas, círculos e
// polígonos definidos neste arquivo, em equivalentes genéricos de estilo
// outline grosso e silhuetas preenchidas nos glifos que o cliente
// oficial desenha sólidos (enviar, telefone, sino, coração, estrela,
// pin, megafone, download, reply/forward, lápis, chama).
//
// Métrica consistente para todos os ícones:
// - grade de desenho ("viewBox") de 24×24 unidades, origem no canto
//   superior esquerdo, conteúdo em geral dentro de 3,5..=20,5;
// - traço de [`STROKE_UNITS`] (1,8) unidades, escalado com o retângulo
//   de destino (com piso de 1 px para não sumir em tamanhos pequenos);
// - pontas e junções arredondadas (discos do raio do traço nos vértices).
//
// Uso típico:
// ```ignore
// // dentro de um `mod icons;` no crate do app (egui 0.33, runner próprio)
// icons::Icon::Search.draw(ui.painter(), rect, color);
// if icons::icon_button(ui, icons::Icon::Send, 40.0, color, hover_bg).clicked() { /* … */ }
// ```

use egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

/// Lado da grade de desenho de cada ícone.
pub const VIEW_BOX: f32 = 24.0;
/// Espessura do traço, em unidades da grade de 24. O glifo oficial
/// em canvas 24 tem traço ~2 (o 1,8 anterior lia fino sobre branco
/// e obrigava a escurecer `icon_fg` fora do token).
pub const STROKE_UNITS: f32 = 2.0;

/// Um ícone vetorial. Variantes com nomes sinônimos (`Saved`/`Bookmark`,
/// `Group`/`Users`) desenham o mesmo glifo, para o chamador usar o termo
/// do contexto (mensagens salvas, grupo, etc.).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum Icon {
    Search,
    Menu,
    Attach,
    Microphone,
    Send,
    Emoji,
    Pin,
    Mute,
    Bell,
    Verified,
    Lock,
    Phone,
    Check,
    Checks,
    Reply,
    Forward,
    Edit,
    Trash,
    Settings,
    Archive,
    Bookmark,
    Saved,
    Cloud,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    Close,
    Plus,
    Camera,
    File,
    Play,
    Pause,
    Download,
    Eye,
    Heart,
    ThumbsUp,
    Fire,
    MoreVertical,
    MoreHorizontal,
    Users,
    Group,
    Channel,
    Bot,
    Calendar,
    Clock,
    Globe,
    Translate,
    Shield,
    Logout,
    Sun,
    Moon,
    Sticker,
    Gif,
    Location,
    Poll,
    Wallet,
    Star,
    Copy,
    Link,
    Share,
    Comment,
    Unpin,
    Select,
    Video,
    MicOff,
    CameraOff,
    ScreenShare,
    Hangup,
    Leave,
    MarkUnread,
    Folder,
    Contacts,
    Profile,
    Calls,
    QrCode,
    Proxy,
    Language,
    Storage,
    Privacy,
    Notifications,
    Premium,
    Scam,
    Image,
    ContactCard,
    ExternalLink,
    SecretChat,
    Archived,
    VoiceWave,
    Delete,
    NightMode,
}

#[allow(dead_code)]
impl Icon {
    /// Todos os ícones, na ordem de declaração (útil para galerias/testes).
    pub const ALL: &'static [Icon] = &[
        Icon::Search,
        Icon::Menu,
        Icon::Attach,
        Icon::Microphone,
        Icon::Send,
        Icon::Emoji,
        Icon::Pin,
        Icon::Mute,
        Icon::Bell,
        Icon::Verified,
        Icon::Lock,
        Icon::Phone,
        Icon::Check,
        Icon::Checks,
        Icon::Reply,
        Icon::Forward,
        Icon::Edit,
        Icon::Trash,
        Icon::Settings,
        Icon::Archive,
        Icon::Bookmark,
        Icon::Saved,
        Icon::Cloud,
        Icon::ChevronDown,
        Icon::ChevronLeft,
        Icon::ChevronRight,
        Icon::ChevronUp,
        Icon::Close,
        Icon::Plus,
        Icon::Camera,
        Icon::File,
        Icon::Play,
        Icon::Pause,
        Icon::Download,
        Icon::Eye,
        Icon::Heart,
        Icon::ThumbsUp,
        Icon::Fire,
        Icon::MoreVertical,
        Icon::MoreHorizontal,
        Icon::Users,
        Icon::Group,
        Icon::Channel,
        Icon::Bot,
        Icon::Calendar,
        Icon::Clock,
        Icon::Globe,
        Icon::Translate,
        Icon::Shield,
        Icon::Logout,
        Icon::Sun,
        Icon::Moon,
        Icon::Sticker,
        Icon::Gif,
        Icon::Location,
        Icon::Poll,
        Icon::Wallet,
        Icon::Star,
        Icon::Copy,
        Icon::Link,
        Icon::Share,
        Icon::Comment,
        Icon::Unpin,
        Icon::Select,
        Icon::Video,
        Icon::MicOff,
        Icon::CameraOff,
        Icon::ScreenShare,
        Icon::Hangup,
        Icon::Leave,
        Icon::MarkUnread,
        Icon::Folder,
        Icon::Contacts,
        Icon::Profile,
        Icon::Calls,
        Icon::QrCode,
        Icon::Proxy,
        Icon::Language,
        Icon::Storage,
        Icon::Privacy,
        Icon::Notifications,
        Icon::Premium,
        Icon::Scam,
        Icon::Image,
        Icon::ContactCard,
        Icon::ExternalLink,
        Icon::SecretChat,
        Icon::Archived,
        Icon::VoiceWave,
        Icon::Delete,
        Icon::NightMode,
    ];

    /// Identificador curto e estável (slug), ex.: `"more_vertical"`.
    pub fn name(self) -> &'static str {
        match self {
            Icon::Search => "search",
            Icon::Menu => "menu",
            Icon::Attach => "attach",
            Icon::Microphone => "microphone",
            Icon::Send => "send",
            Icon::Emoji => "emoji",
            Icon::Pin => "pin",
            Icon::Mute => "mute",
            Icon::Bell => "bell",
            Icon::Verified => "verified",
            Icon::Lock => "lock",
            Icon::Phone => "phone",
            Icon::Check => "check",
            Icon::Checks => "checks",
            Icon::Reply => "reply",
            Icon::Forward => "forward",
            Icon::Edit => "edit",
            Icon::Trash => "trash",
            Icon::Settings => "settings",
            Icon::Archive => "archive",
            Icon::Bookmark => "bookmark",
            Icon::Saved => "saved",
            Icon::Cloud => "cloud",
            Icon::ChevronDown => "chevron_down",
            Icon::ChevronLeft => "chevron_left",
            Icon::ChevronRight => "chevron_right",
            Icon::ChevronUp => "chevron_up",
            Icon::Close => "close",
            Icon::Plus => "plus",
            Icon::Camera => "camera",
            Icon::File => "file",
            Icon::Play => "play",
            Icon::Pause => "pause",
            Icon::Download => "download",
            Icon::Eye => "eye",
            Icon::Heart => "heart",
            Icon::ThumbsUp => "thumbs_up",
            Icon::Fire => "fire",
            Icon::MoreVertical => "more_vertical",
            Icon::MoreHorizontal => "more_horizontal",
            Icon::Users => "users",
            Icon::Group => "group",
            Icon::Channel => "channel",
            Icon::Bot => "bot",
            Icon::Calendar => "calendar",
            Icon::Clock => "clock",
            Icon::Globe => "globe",
            Icon::Translate => "translate",
            Icon::Shield => "shield",
            Icon::Logout => "logout",
            Icon::Sun => "sun",
            Icon::Moon => "moon",
            Icon::Sticker => "sticker",
            Icon::Gif => "gif",
            Icon::Location => "location",
            Icon::Poll => "poll",
            Icon::Wallet => "wallet",
            Icon::Star => "star",
            Icon::Copy => "copy",
            Icon::Link => "link",
            Icon::Share => "share",
            Icon::Comment => "comment",
            Icon::Unpin => "unpin",
            Icon::Select => "select",
            Icon::Video => "video",
            Icon::MicOff => "mic_off",
            Icon::CameraOff => "camera_off",
            Icon::ScreenShare => "screen_share",
            Icon::Hangup => "hangup",
            Icon::Leave => "leave",
            Icon::MarkUnread => "mark_unread",
            Icon::Folder => "folder",
            Icon::Contacts => "contacts",
            Icon::Profile => "profile",
            Icon::Calls => "calls",
            Icon::QrCode => "qr_code",
            Icon::Proxy => "proxy",
            Icon::Language => "language",
            Icon::Storage => "storage",
            Icon::Privacy => "privacy",
            Icon::Notifications => "notifications",
            Icon::Premium => "premium",
            Icon::Scam => "scam",
            Icon::Image => "image",
            Icon::ContactCard => "contact_card",
            Icon::ExternalLink => "external_link",
            Icon::SecretChat => "secret_chat",
            Icon::Archived => "archived",
            Icon::VoiceWave => "voice_wave",
            Icon::Delete => "delete",
            Icon::NightMode => "night_mode",
        }
    }

    /// Rótulo em português, pronto para tooltip/acessibilidade.
    pub fn label(self) -> &'static str {
        match self {
            Icon::Search => "Buscar",
            Icon::Menu => "Menu",
            Icon::Attach => "Anexar",
            Icon::Microphone => "Microfone",
            Icon::Send => "Enviar",
            Icon::Emoji => "Emoji",
            Icon::Pin => "Fixar",
            Icon::Mute => "Silenciar",
            Icon::Bell => "Notificações",
            Icon::Verified => "Verificado",
            Icon::Lock => "Bloqueado",
            Icon::Phone => "Ligar",
            Icon::Check => "Enviado",
            Icon::Checks => "Lido",
            Icon::Reply => "Responder",
            Icon::Forward => "Encaminhar",
            Icon::Edit => "Editar",
            Icon::Trash => "Excluir",
            Icon::Settings => "Configurações",
            Icon::Archive => "Arquivar",
            Icon::Bookmark => "Favoritar",
            Icon::Saved => "Mensagens salvas",
            Icon::Cloud => "Mensagens salvas",
            Icon::ChevronDown => "Expandir",
            Icon::ChevronLeft => "Voltar",
            Icon::ChevronRight => "Avançar",
            Icon::ChevronUp => "Recolher",
            Icon::Close => "Fechar",
            Icon::Plus => "Adicionar",
            Icon::Camera => "Câmera",
            Icon::File => "Arquivo",
            Icon::Play => "Reproduzir",
            Icon::Pause => "Pausar",
            Icon::Download => "Baixar",
            Icon::Eye => "Visualizações",
            Icon::Heart => "Curtir",
            Icon::ThumbsUp => "Gostei",
            Icon::Fire => "Reação",
            Icon::MoreVertical => "Mais opções",
            Icon::MoreHorizontal => "Mais opções",
            Icon::Users => "Usuários",
            Icon::Group => "Grupo",
            Icon::Channel => "Canal",
            Icon::Bot => "Bot",
            Icon::Calendar => "Calendário",
            Icon::Clock => "Horário",
            Icon::Globe => "Idioma",
            Icon::Translate => "Traduzir",
            Icon::Shield => "Privacidade e segurança",
            Icon::Logout => "Sair",
            Icon::Sun => "Tema claro",
            Icon::Moon => "Tema escuro",
            Icon::Sticker => "Figurinhas",
            Icon::Gif => "GIF",
            Icon::Location => "Localização",
            Icon::Poll => "Enquete",
            Icon::Wallet => "Carteira",
            Icon::Star => "Premium",
            Icon::Copy => "Copiar",
            Icon::Link => "Copiar link",
            Icon::Share => "Compartilhar",
            Icon::Comment => "Comentários",
            Icon::Unpin => "Desfixar",
            Icon::Select => "Selecionar",
            Icon::Video => "Vídeo",
            Icon::MicOff => "Microfone desligado",
            Icon::CameraOff => "Câmera desligada",
            Icon::ScreenShare => "Compartilhar tela",
            Icon::Hangup => "Encerrar chamada",
            Icon::Leave => "Sair do grupo",
            Icon::MarkUnread => "Marcar como não lida",
            Icon::Folder => "Pasta",
            Icon::Contacts => "Contatos",
            Icon::Profile => "Perfil",
            Icon::Calls => "Chamadas",
            Icon::QrCode => "Código QR",
            Icon::Proxy => "Proxy",
            Icon::Language => "Idioma",
            Icon::Storage => "Armazenamento",
            Icon::Privacy => "Privacidade",
            Icon::Notifications => "Notificações",
            Icon::Premium => "Premium",
            Icon::Scam => "Golpe",
            Icon::Image => "Foto",
            Icon::ContactCard => "Contato",
            Icon::ExternalLink => "Abrir link externo",
            Icon::SecretChat => "Chat secreto",
            Icon::Archived => "Arquivados",
            Icon::VoiceWave => "Mensagem de voz",
            Icon::Delete => "Excluir",
            Icon::NightMode => "Modo noturno",
        }
    }

    /// Desenha o ícone centrado em `rect` (o glifo ocupa o menor lado do
    /// retângulo, preservando a proporção 1:1), na cor dada.
    pub fn draw(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        self.draw_with_stroke(painter, rect, color, STROKE_UNITS);
    }

    /// Como [`Icon::draw`], mas com espessura de traço própria
    /// (em unidades da grade de 24; 1,8 é o padrão do conjunto).
    pub fn draw_with_stroke(
        self,
        painter: &egui::Painter,
        rect: Rect,
        color: Color32,
        stroke_units: f32,
    ) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 || color.a() == 0 {
            return;
        }
        let canvas = Canvas::new(painter, rect, color, stroke_units);
        draw_icon(&canvas, self);
    }
}

/// Atalho funcional para [`Icon::draw`].
#[allow(dead_code)]
pub fn draw_icon_in(painter: &egui::Painter, icon: Icon, rect: Rect, color: Color32) {
    icon.draw(painter, rect, color);
}

/// Botão só com ícone, sem moldura: hover/ripple são um círculo
/// (⌀40 no máximo) atrás do glifo, nunca um fundo quadrado.
/// `size` é o lado do botão; o glifo é 24 nos botões de
/// composer/topbar (40–46) e encolhe nos menores.
/// Tooltip fica a cargo do chamador:
/// `icon_button(...).on_hover_text(icon.label())`.
pub fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    hover_bg: Color32,
) -> egui::Response {
    icon_button_state(ui, icon, size, color, hover_bg, false)
}

/// Como [`icon_button`], mas `glyph_size` é o tamanho do glifo em
/// pontos (o botão ganha o respiro proporcional ao redor).
#[allow(dead_code)]
pub fn icon_button_glyph(
    ui: &mut egui::Ui,
    icon: Icon,
    glyph_size: f32,
    color: Color32,
    hover_bg: Color32,
) -> egui::Response {
    icon_button_state(ui, icon, glyph_size + 16.0, color, hover_bg, false)
}

/// Como [`icon_button`], com estado selecionado: quando `selected`,
/// o círculo de fundo fica visível mesmo sem hover.
pub fn icon_button_state(
    ui: &mut egui::Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    hover_bg: Color32,
    selected: bool,
) -> egui::Response {
    icon_button_sized(
        ui,
        icon,
        Vec2::splat(size.max(1.0)),
        color,
        color,
        hover_bg,
        selected,
    )
}

/// Botão de ícone retangular (topbar 40×54, fixada 40×44): glifo
/// 24 centrado, hover/ripple circulares ⌀40, sem moldura egui.
/// `hover_color` é a cor do glifo sob o mouse (`icon_fg_over`).
pub fn icon_button_sized(
    ui: &mut egui::Ui,
    icon: Icon,
    size: Vec2,
    color: Color32,
    hover_color: Color32,
    hover_bg: Color32,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    paint_icon_button(
        ui,
        &response,
        rect,
        icon,
        color,
        hover_color,
        hover_bg,
        selected,
    );
    response
}

/// Pinta hover circular + ripple + glifo de um botão de ícone já
/// alocado (p/ botões com popup, onde quem aloca é o chamador).
#[allow(clippy::too_many_arguments)] // parâmetros de pintura, sem estado p/ agrupar
pub fn paint_icon_button(
    ui: &egui::Ui,
    response: &egui::Response,
    rect: Rect,
    icon: Icon,
    color: Color32,
    hover_color: Color32,
    hover_bg: Color32,
    selected: bool,
) {
    let glyph = if rect.width().min(rect.height()) >= 40.0 {
        24.0
    } else {
        (rect.width().min(rect.height()) - 16.0).clamp(12.0, 24.0)
    };
    paint_icon_button_glyph(
        ui,
        response,
        rect,
        icon,
        color,
        hover_color,
        hover_bg,
        selected,
        glyph,
    );
}

/// Como [`paint_icon_button`], com glifo explícito: topbar oficial
/// usa glifo ~18 em botão 40×54 (`topBarSearch` ícone em (11,19))
/// e X de barras (fixada/reply/info) ~16, não 24.
#[allow(clippy::too_many_arguments)]
pub fn paint_icon_button_glyph(
    ui: &egui::Ui,
    response: &egui::Response,
    rect: Rect,
    icon: Icon,
    color: Color32,
    hover_color: Color32,
    hover_bg: Color32,
    selected: bool,
    glyph: f32,
) {
    let hovered = response.hovered() || response.is_pointer_button_down_on();
    if response.has_focus() {
        // Foco de teclado: anel de acento no círculo do botão.
        ui.painter().circle_stroke(
            rect.center(),
            (rect.width().min(rect.height()) / 2.0).min(20.0) - 1.0,
            egui::Stroke::new(1.5_f32, hover_color),
        );
    }
    let radius = (rect.width().min(rect.height()) / 2.0).min(20.0);
    let painter = ui.painter();
    if (selected || hovered) && hover_bg.a() > 0 {
        painter.circle_filled(rect.center(), radius, hover_bg);
    }
    crate::theme::paint_ripple_round(
        ui,
        response,
        rect.center(),
        radius,
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 72),
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    icon.draw(
        painter,
        Rect::from_center_size(rect.center(), Vec2::splat(glyph)),
        if hovered { hover_color } else { color },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), icon.label())
    });
}

// ---------------------------------------------------------------------------
// Canvas: transforma coordenadas da grade 24×24 para o retângulo de destino
// e oferece as primitivas de path usadas pelos glifos.
// Ângulos em graus, 0° = +x, positivos no sentido horário (y para baixo).
// ---------------------------------------------------------------------------

type Pt = (f32, f32);

fn polar(center: Pt, radius: f32, degrees: f32) -> Pt {
    let rad = degrees.to_radians();
    (center.0 + radius * rad.cos(), center.1 + radius * rad.sin())
}

struct Canvas<'a> {
    painter: &'a egui::Painter,
    origin: Pos2,
    scale: f32,
    color: Color32,
    stroke: Stroke,
    /// Raio, em px, dos discos que arredondam pontas e junções.
    cap_radius: f32,
}

impl<'a> Canvas<'a> {
    fn new(painter: &'a egui::Painter, rect: Rect, color: Color32, stroke_units: f32) -> Self {
        let side = rect.width().min(rect.height());
        let scale = side / VIEW_BOX;
        let origin = rect.center() - Vec2::splat(side / 2.0);
        let width_px = (stroke_units.max(0.1) * scale).max(1.0);
        Self {
            painter,
            origin,
            scale,
            color,
            stroke: Stroke::new(width_px, color),
            cap_radius: width_px / 2.0,
        }
    }

    /// Cópia com traço mais fino, para detalhes internos pequenos
    /// (linhas de texto do arquivo, letras do GIF).
    fn thin(&self) -> Canvas<'a> {
        let width_px = (self.stroke.width * 0.72).max(0.8);
        Canvas {
            painter: self.painter,
            origin: self.origin,
            scale: self.scale,
            color: self.color,
            stroke: Stroke::new(width_px, self.color),
            cap_radius: width_px / 2.0,
        }
    }

    /// Cópia com traço escalado por `factor` (detalhe/ênfase).
    fn weight(&self, factor: f32) -> Canvas<'a> {
        let width_px = (self.stroke.width * factor).max(0.8);
        Canvas {
            painter: self.painter,
            origin: self.origin,
            scale: self.scale,
            color: self.color,
            stroke: Stroke::new(width_px, self.color),
            cap_radius: width_px / 2.0,
        }
    }

    /// Cópia com traço mais grosso (barra do mute).
    fn thick(&self) -> Canvas<'a> {
        let width_px = self.stroke.width * 1.2;
        Canvas {
            painter: self.painter,
            origin: self.origin,
            scale: self.scale,
            color: self.color,
            stroke: Stroke::new(width_px, self.color),
            cap_radius: width_px / 2.0,
        }
    }

    fn pt(&self, p: Pt) -> Pos2 {
        self.origin + Vec2::new(p.0 * self.scale, p.1 * self.scale)
    }

    fn cap(&self, p: Pt) {
        self.painter
            .circle_filled(self.pt(p), self.cap_radius, self.color);
    }

    fn line(&self, a: Pt, b: Pt) {
        self.painter
            .line_segment([self.pt(a), self.pt(b)], self.stroke);
        self.cap(a);
        self.cap(b);
    }

    /// Path amostrado (arcos/Béziers): sem discos nas junções internas,
    /// só pontas arredondadas quando aberto.
    fn path(&self, points: &[Pt], closed: bool) {
        if points.len() < 2 {
            return;
        }
        let pts: Vec<Pos2> = points.iter().map(|&p| self.pt(p)).collect();
        self.painter.add(egui::epaint::PathShape {
            points: pts,
            closed,
            fill: Color32::TRANSPARENT,
            stroke: self.stroke.into(),
        });
        if !closed {
            self.cap(points[0]);
            self.cap(points[points.len() - 1]);
        }
    }

    /// Polilinha de poucos vértices: discos em cada vértice para a junção
    /// não ficar pontuda/falhada.
    fn polyline(&self, points: &[Pt], closed: bool) {
        self.path(points, closed);
        for &p in points {
            self.cap(p);
        }
    }

    /// Polígono preenchido. O preenchimento de `PathShape` no egui só é
    /// correto para polígonos convexos — usar apenas nesses casos
    /// (triângulo do play); formas côncavas ficam só no contorno.
    fn polygon_filled(&self, points: &[Pt]) {
        let pts: Vec<Pos2> = points.iter().map(|&p| self.pt(p)).collect();
        self.painter.add(egui::epaint::PathShape {
            points: pts,
            closed: true,
            fill: self.color,
            stroke: egui::epaint::PathStroke::NONE,
        });
        for &p in points {
            self.cap(p);
        }
    }

    /// Silhueta preenchida de polígono simples (côncavo ok):
    /// triangulação por ear clipping própria + contorno fino da
    /// mesma cor p/ a borda não serrilhar. É o desenho sólido dos
    /// glifos oficiais (avião, monofone, sino, coração…).
    fn filled(&self, points: &[Pt]) {
        // Amostragens de curva repetem vértices de junção; sem
        // dedup o ear clipping trava e a silhueta sai só outline.
        let mut dedup: Vec<Pt> = Vec::with_capacity(points.len());
        for &p in points {
            if dedup
                .last()
                .is_none_or(|&q| (p.0 - q.0).abs() > 0.01 || (p.1 - q.1).abs() > 0.01)
            {
                dedup.push(p);
            }
        }
        if dedup.len() > 1 {
            let (first, last) = (dedup[0], dedup[dedup.len() - 1]);
            if (first.0 - last.0).abs() <= 0.01 && (first.1 - last.1).abs() <= 0.01 {
                dedup.pop();
            }
        }
        let points = &dedup[..];
        if points.len() < 3 {
            return;
        }
        let mut mesh = egui::epaint::Mesh::default();
        for &p in points {
            mesh.colored_vertex(self.pt(p), self.color);
        }
        for tri in ear_clip(points) {
            mesh.add_triangle(tri[0] as u32, tri[1] as u32, tri[2] as u32);
        }
        self.painter.add(egui::Shape::mesh(mesh));
        self.weight(0.55).path(points, true);
    }

    /// Silhueta preenchida de curva suave (Catmull-Rom amostrado).
    fn filled_smooth(&self, points: &[Pt]) {
        let n = points.len();
        if n < 3 {
            return;
        }
        let get = |i: isize| points[i.rem_euclid(n as isize) as usize];
        let mut sampled: Vec<Pt> = Vec::new();
        for i in 0..n {
            let (p0, p1, p2, p3) = (
                get(i as isize - 1),
                get(i as isize),
                get(i as isize + 1),
                get(i as isize + 2),
            );
            let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
            let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
            let seg = cubic_pts(p1, c1, c2, p2);
            sampled.extend_from_slice(&seg[..seg.len() - 1]);
        }
        self.filled(&sampled);
    }

    fn circle(&self, center: Pt, radius: f32) {
        self.painter
            .circle_stroke(self.pt(center), radius * self.scale, self.stroke);
    }

    fn dot(&self, center: Pt, radius: f32) {
        self.painter
            .circle_filled(self.pt(center), (radius * self.scale).max(0.8), self.color);
    }

    fn rect_outline(&self, min: Pt, max: Pt, radius_units: f32) {
        let rect = Rect::from_min_max(self.pt(min), self.pt(max));
        let radius = (radius_units * self.scale).round().clamp(0.0, 127.0) as u8;
        self.painter.rect_stroke(
            rect,
            CornerRadius::same(radius),
            self.stroke,
            StrokeKind::Middle,
        );
    }

    fn rect_filled(&self, min: Pt, max: Pt, radius_units: f32) {
        let rect = Rect::from_min_max(self.pt(min), self.pt(max));
        let radius = (radius_units * self.scale).round().clamp(0.0, 127.0) as u8;
        self.painter
            .rect_filled(rect, CornerRadius::same(radius), self.color);
    }

    fn arc(&self, center: Pt, radius: f32, from_deg: f32, to_deg: f32) {
        self.path(&arc_pts(center, radius, radius, from_deg, to_deg), false);
    }

    /// Cadeia de Béziers cúbicas: cada item é (início, controle1, controle2, fim).
    fn cubics(&self, segments: &[(Pt, Pt, Pt, Pt)], closed: bool) {
        let mut points: Vec<Pt> = Vec::new();
        for &(p0, p1, p2, p3) in segments {
            let sampled = cubic_pts(p0, p1, p2, p3);
            if points.is_empty() {
                points.extend_from_slice(&sampled);
            } else {
                points.extend_from_slice(&sampled[1..]);
            }
        }
        self.path(&points, closed);
    }

    /// Curva suave passando pelos pontos (Catmull-Rom → Bézier),
    /// para formas orgânicas: telefone, chama, mão.
    #[allow(dead_code)] // curva orgânica p/ glifos futuros
    fn smooth(&self, points: &[Pt], closed: bool) {
        let n = points.len();
        if n < 3 {
            self.polyline(points, closed);
            return;
        }
        let get = |i: isize| -> Pt {
            if closed {
                points[i.rem_euclid(n as isize) as usize]
            } else {
                points[i.clamp(0, n as isize - 1) as usize]
            }
        };
        let last = if closed { n } else { n - 1 };
        let mut segments: Vec<(Pt, Pt, Pt, Pt)> = Vec::with_capacity(last);
        for i in 0..last {
            let p0 = get(i as isize - 1);
            let p1 = get(i as isize);
            let p2 = get(i as isize + 1);
            let p3 = get(i as isize + 2);
            let c1 = (p1.0 + (p2.0 - p0.0) / 6.0, p1.1 + (p2.1 - p0.1) / 6.0);
            let c2 = (p2.0 - (p3.0 - p1.0) / 6.0, p2.1 - (p3.1 - p1.1) / 6.0);
            segments.push((p1, c1, c2, p2));
        }
        self.cubics(&segments, closed);
    }
}

/// Triangulação ear-clipping de polígono simples (qualquer
/// orientação). Polígonos dos glifos são pequenos (< 100 vértices
/// amostrados), O(n²) é irrelevante.
fn ear_clip(points: &[Pt]) -> Vec<[usize; 3]> {
    let n = points.len();
    let signed_area: f32 = (0..n)
        .map(|i| {
            let (x1, y1) = points[i];
            let (x2, y2) = points[(i + 1) % n];
            x1 * y2 - x2 * y1
        })
        .sum();
    let orient = if signed_area >= 0.0 { 1.0 } else { -1.0 };
    let cross = |a: Pt, b: Pt, c: Pt| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    let in_tri = |p: Pt, a: Pt, b: Pt, c: Pt| {
        let (d1, d2, d3) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
        let neg = d1 < -1e-6 || d2 < -1e-6 || d3 < -1e-6;
        let pos = d1 > 1e-6 || d2 > 1e-6 || d3 > 1e-6;
        !(neg && pos)
    };
    let mut idx: Vec<usize> = (0..n).collect();
    let mut tris = Vec::with_capacity(n.saturating_sub(2));
    let mut guard = 0;
    while idx.len() > 3 && guard < n * n {
        guard += 1;
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (points[ia], points[ib], points[ic]);
            if cross(a, b, c) * orient <= 1e-6 {
                continue; // reflexo ou degenerado
            }
            if idx
                .iter()
                .any(|&j| j != ia && j != ib && j != ic && in_tri(points[j], a, b, c))
            {
                continue;
            }
            tris.push([ia, ib, ic]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if idx.len() == 3 {
        tris.push([idx[0], idx[1], idx[2]]);
    }
    tris
}

/// Pontos de um arco de elipse (raios iguais = arco de círculo).
fn arc_pts(center: Pt, rx: f32, ry: f32, from_deg: f32, to_deg: f32) -> Vec<Pt> {
    let sweep = to_deg - from_deg;
    let steps = ((sweep.abs() / 6.0).ceil() as usize).clamp(2, 72);
    (0..=steps)
        .map(|i| {
            let rad = (from_deg + sweep * i as f32 / steps as f32).to_radians();
            (center.0 + rx * rad.cos(), center.1 + ry * rad.sin())
        })
        .collect()
}

/// Pontos amostrados de uma Bézier cúbica.
fn cubic_pts(p0: Pt, p1: Pt, p2: Pt, p3: Pt) -> Vec<Pt> {
    const STEPS: usize = 24;
    (0..=STEPS)
        .map(|i| {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
                a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Glifos. Coordenadas na grade 24×24; ver a métrica no topo do arquivo.
// ---------------------------------------------------------------------------

fn draw_icon(c: &Canvas, icon: Icon) {
    match icon {
        Icon::Search => {
            // Lupa oficial: anel grosso + cabo grosso curto.
            let thick = c.weight(1.3);
            thick.circle((10.3, 10.3), 6.3);
            thick.line((14.9, 14.9), (20.2, 20.2));
        }
        Icon::Menu => {
            // Hambúrguer: 3 barras sólidas 16×2,2 (não linhas finas).
            for y in [6.5, 12.0, 17.5] {
                c.rect_filled((4.0, y - 1.1), (20.0, y + 1.1), 1.1);
            }
        }
        Icon::Attach => {
            // Clipe de papel: um único path que entra, contorna por fora
            // e volta por dentro.
            let mut pts = vec![(7.5, 5.5), (7.5, 16.0)];
            pts.extend(arc_pts((12.0, 16.0), 4.5, 4.5, 180.0, 0.0));
            pts.push((16.5, 7.0));
            pts.extend(arc_pts((14.0, 7.0), 2.5, 2.5, 0.0, -180.0));
            pts.push((11.5, 14.8));
            pts.extend(arc_pts((12.9, 14.8), 1.4, 1.4, 180.0, 0.0));
            c.weight(1.12).path(&pts, false);
        }
        Icon::Microphone => {
            // Cabeça sólida + arco/base grossos (glifo do composer).
            c.rect_filled((9.3, 3.5), (14.7, 14.2), 2.7);
            c.weight(1.12).arc((12.0, 11.5), 6.4, 0.0, 180.0);
            c.weight(1.12).line((12.0, 17.9), (12.0, 20.5));
            c.weight(1.12).line((8.5, 20.5), (15.5, 20.5));
        }
        Icon::Send => {
            // Avião de papel sólido em duas asas com a dobra como
            // vão entre elas (o oficial é preenchido, não outline).
            c.filled(&[(20.8, 3.2), (3.2, 10.6), (9.0, 12.9)]);
            c.filled(&[(20.8, 3.2), (9.9, 13.7), (11.3, 20.6)]);
        }
        Icon::Emoji => {
            c.weight(1.12).circle((12.0, 12.0), 8.5);
            c.dot((9.0, 10.0), 1.3);
            c.dot((15.0, 10.0), 1.3);
            c.weight(1.12).arc((12.0, 12.3), 4.4, 28.0, 152.0);
        }
        Icon::Pin => {
            // Tachinha sólida: cabeça trapezoidal + agulha grossa.
            c.filled(&[
                (9.0, 3.8),
                (15.0, 3.8),
                (15.0, 8.8),
                (17.8, 12.6),
                (6.2, 12.6),
                (9.0, 8.8),
            ]);
            c.weight(1.12).line((12.0, 12.6), (12.0, 20.2));
        }
        Icon::Bell => bell(c, true),
        Icon::Mute => {
            bell(c, false);
            // Barra diagonal por cima do sino.
            c.thick().line((4.5, 4.5), (19.5, 19.5));
        }
        Icon::Verified => {
            // Selo dentado (12 pontas rasas) com check grosso.
            // O selo da lista é `widgets::paint_verified_badge`
            // (preenchido, check na cor do fundo); este é o glifo
            // monocromático p/ menus/cabeçalho.
            let pts: Vec<Pt> = (0..24)
                .map(|i| {
                    let radius = if i % 2 == 0 { 9.2 } else { 8.4 };
                    polar((12.0, 12.0), radius, -90.0 + i as f32 * 15.0)
                })
                .collect();
            c.weight(0.9).polyline(&pts, true);
            c.weight(1.25)
                .polyline(&[(8.3, 12.4), (11.0, 15.1), (16.0, 9.2)], false);
        }
        Icon::Lock => {
            c.weight(1.12).arc((12.0, 11.0), 4.5, 180.0, 360.0);
            c.rect_outline((6.0, 11.0), (18.0, 20.0), 2.0);
            c.dot((12.0, 14.8), 1.4);
            c.line((12.0, 15.4), (12.0, 17.4));
        }
        Icon::Phone => {
            // Monofone clássico sólido (silhueta suavizada).
            c.filled_smooth(&[
                (6.0, 4.0),
                (9.2, 4.2),
                (10.2, 8.8),
                (8.0, 10.8),
                (10.0, 13.8),
                (13.0, 16.0),
                (15.2, 13.8),
                (19.8, 14.8),
                (19.6, 18.2),
                (16.5, 19.8),
                (11.0, 18.0),
                (6.5, 13.0),
                (4.8, 7.5),
            ]);
        }
        Icon::Check => {
            c.weight(1.2)
                .polyline(&[(4.2, 12.8), (9.6, 18.0), (19.8, 6.2)], false);
        }
        Icon::Checks => {
            // Checks sobrepostos como o oficial: o segundo nasce
            // sobre a perna longa do primeiro, não lado a lado.
            let thick = c.weight(1.2);
            thick.polyline(&[(1.8, 13.2), (5.6, 17.2), (12.6, 7.2)], false);
            thick.polyline(&[(9.2, 13.2), (13.0, 17.2), (20.0, 7.2)], false);
        }
        Icon::Reply => {
            // Seta curva sólida (menu oficial), ponta à esquerda.
            c.filled(&[
                (9.5, 4.2),
                (3.8, 9.8),
                (9.5, 15.4),
                (9.5, 11.8),
                (13.2, 11.8),
                (16.2, 14.0),
                (16.2, 19.8),
                (19.8, 19.8),
                (19.8, 13.2),
                (16.0, 8.6),
                (9.5, 8.6),
            ]);
        }
        Icon::Forward => {
            c.filled(&[
                (14.5, 4.2),
                (20.2, 9.8),
                (14.5, 15.4),
                (14.5, 11.8),
                (10.8, 11.8),
                (7.8, 14.0),
                (7.8, 19.8),
                (4.2, 19.8),
                (4.2, 13.2),
                (8.0, 8.6),
                (14.5, 8.6),
            ]);
        }
        Icon::Edit => {
            // Lápis sólido na diagonal, ponta no canto inferior
            // esquerdo, vão separando a ponta do corpo.
            c.filled(&[(6.4, 13.6), (15.2, 4.8), (19.2, 8.8), (10.4, 17.6)]);
            c.filled(&[(4.2, 19.8), (5.6, 15.2), (8.8, 18.4)]);
        }
        Icon::Trash => {
            c.line((4.5, 6.5), (19.5, 6.5));
            c.polyline(&[(9.5, 6.5), (9.5, 4.3), (14.5, 4.3), (14.5, 6.5)], false);
            c.polyline(&[(6.5, 6.5), (7.5, 20.0), (16.5, 20.0), (17.5, 6.5)], false);
            c.line((10.2, 10.0), (10.5, 16.5));
            c.line((13.8, 10.0), (13.5, 16.5));
        }
        Icon::Settings => {
            // Engrenagem de 8 dentes gerada por raios alternados.
            let mut pts: Vec<Pt> = Vec::with_capacity(32);
            for i in 0..8 {
                let base = i as f32 * 45.0;
                pts.push(polar((12.0, 12.0), 6.9, base - 16.0));
                pts.push(polar((12.0, 12.0), 8.6, base - 10.0));
                pts.push(polar((12.0, 12.0), 8.6, base + 10.0));
                pts.push(polar((12.0, 12.0), 6.9, base + 16.0));
            }
            c.polyline(&pts, true);
            c.circle((12.0, 12.0), 3.2);
        }
        Icon::Archive => {
            c.rect_outline((4.0, 5.0), (20.0, 9.5), 1.2);
            c.polyline(&[(6.0, 9.5), (6.0, 19.5), (18.0, 19.5), (18.0, 9.5)], false);
            c.line((9.5, 13.8), (14.5, 13.8));
        }
        Icon::Bookmark | Icon::Saved => {
            c.polyline(
                &[
                    (7.0, 4.0),
                    (17.0, 4.0),
                    (17.0, 20.0),
                    (12.0, 15.5),
                    (7.0, 20.0),
                ],
                true,
            );
        }
        Icon::Cloud => {
            // Nuvem (botão de salvos na capa do drawer).
            c.polyline(
                &[
                    (7.0, 18.5),
                    (5.2, 18.0),
                    (4.2, 16.4),
                    (4.6, 14.6),
                    (6.2, 13.4),
                    (6.6, 11.2),
                    (8.4, 9.6),
                    (10.6, 9.8),
                    (12.0, 8.0),
                    (14.6, 7.4),
                    (16.8, 9.0),
                    (17.4, 11.4),
                    (19.0, 12.8),
                    (19.6, 15.0),
                    (18.4, 17.4),
                    (16.6, 18.5),
                ],
                true,
            );
        }
        Icon::ChevronDown => c
            .weight(1.15)
            .polyline(&[(5.2, 8.6), (12.0, 15.4), (18.8, 8.6)], false),
        Icon::ChevronLeft => c
            .weight(1.15)
            .polyline(&[(15.2, 4.8), (8.4, 12.0), (15.2, 19.2)], false),
        Icon::ChevronRight => c
            .weight(1.15)
            .polyline(&[(8.8, 4.8), (15.6, 12.0), (8.8, 19.2)], false),
        Icon::ChevronUp => c
            .weight(1.15)
            .polyline(&[(5.2, 15.4), (12.0, 8.6), (18.8, 15.4)], false),
        Icon::Close => {
            let thick = c.weight(1.1);
            thick.line((5.8, 5.8), (18.2, 18.2));
            thick.line((18.2, 5.8), (5.8, 18.2));
        }
        Icon::Plus => {
            let thick = c.weight(1.1);
            thick.line((12.0, 4.8), (12.0, 19.2));
            thick.line((4.8, 12.0), (19.2, 12.0));
        }
        Icon::Camera => {
            c.polyline(&[(8.5, 8.0), (10.0, 5.3), (14.0, 5.3), (15.5, 8.0)], false);
            c.rect_outline((3.5, 8.0), (20.5, 19.5), 2.0);
            c.circle((12.0, 13.8), 3.6);
            c.dot((17.8, 11.0), 0.9);
        }
        Icon::File => {
            c.polyline(
                &[
                    (7.0, 3.5),
                    (14.0, 3.5),
                    (18.0, 7.5),
                    (18.0, 20.5),
                    (7.0, 20.5),
                ],
                true,
            );
            c.polyline(&[(14.0, 3.5), (14.0, 7.5), (18.0, 7.5)], false);
            let thin = c.thin();
            thin.line((9.8, 12.3), (15.2, 12.3));
            thin.line((9.8, 15.8), (15.2, 15.8));
        }
        Icon::Play => {
            c.polygon_filled(&[(8.0, 5.5), (8.0, 18.5), (18.5, 12.0)]);
        }
        Icon::Pause => {
            c.rect_filled((7.0, 5.5), (10.2, 18.5), 1.2);
            c.rect_filled((13.8, 5.5), (17.0, 18.5), 1.2);
        }
        Icon::Download => {
            // Seta sólida + bandeja (círculo de arquivo da bolha).
            c.filled(&[
                (10.2, 3.8),
                (13.8, 3.8),
                (13.8, 10.6),
                (17.4, 10.6),
                (12.0, 16.4),
                (6.6, 10.6),
                (10.2, 10.6),
            ]);
            c.weight(1.12).polyline(
                &[(5.0, 16.8), (5.0, 20.0), (19.0, 20.0), (19.0, 16.8)],
                false,
            );
        }
        Icon::Eye => {
            c.cubics(
                &[
                    ((3.5, 12.0), (7.0, 5.5), (17.0, 5.5), (20.5, 12.0)),
                    ((20.5, 12.0), (17.0, 18.5), (7.0, 18.5), (3.5, 12.0)),
                ],
                true,
            );
            c.circle((12.0, 12.0), 3.2);
            c.dot((12.0, 12.0), 1.8);
        }
        Icon::Heart => {
            // Coração sólido (reação/menu oficial).
            let heart: Vec<Pt> = [
                ((12.0, 20.0), (6.0, 16.0), (4.0, 12.5), (4.0, 9.5)),
                ((4.0, 9.5), (4.0, 6.5), (6.0, 4.5), (8.7, 4.5)),
                ((8.7, 4.5), (10.3, 4.5), (11.5, 5.4), (12.0, 6.8)),
                ((12.0, 6.8), (12.5, 5.4), (13.7, 4.5), (15.3, 4.5)),
                ((15.3, 4.5), (18.0, 4.5), (20.0, 6.5), (20.0, 9.5)),
                ((20.0, 9.5), (20.0, 12.5), (18.0, 16.0), (12.0, 20.0)),
            ]
            .iter()
            .flat_map(|&(a, b, cc, d)| cubic_pts(a, b, cc, d))
            .collect();
            c.filled(&heart);
        }
        Icon::ThumbsUp => {
            c.rect_outline((3.8, 11.0), (7.6, 19.0), 1.0);
            c.polyline(
                &[
                    (7.6, 11.2),
                    (10.6, 10.4),
                    (11.8, 5.4),
                    (14.6, 4.6),
                    (15.4, 6.8),
                    (14.4, 10.0),
                    (19.2, 10.0),
                    (18.2, 18.6),
                    (7.6, 18.6),
                ],
                true,
            );
            c.thin().line((14.6, 13.4), (18.7, 13.4));
        }
        Icon::Fire => {
            c.filled_smooth(&[
                (12.0, 20.5),
                (7.5, 17.5),
                (6.8, 13.0),
                (9.0, 8.5),
                (10.0, 11.0),
                (12.5, 4.0),
                (13.5, 8.0),
                (16.5, 11.0),
                (17.2, 15.0),
                (15.0, 19.0),
            ]);
        }
        Icon::MoreVertical => {
            for y in [5.2, 12.0, 18.8] {
                c.dot((12.0, y), 1.95);
            }
        }
        Icon::MoreHorizontal => {
            for x in [5.2, 12.0, 18.8] {
                c.dot((x, 12.0), 1.95);
            }
        }
        Icon::Users | Icon::Group => users(c),
        Icon::Channel => {
            // Megafone sólido + ondas sonoras grossas.
            c.filled(&[(3.8, 9.8), (14.2, 5.2), (14.2, 18.8), (3.8, 14.2)]);
            c.filled(&[(6.8, 14.0), (8.2, 20.0), (11.0, 20.0), (9.8, 14.8)]);
            c.weight(1.12).arc((14.2, 12.0), 3.1, -55.0, 55.0);
            c.weight(1.12).arc((14.2, 12.0), 6.0, -55.0, 55.0);
        }
        Icon::Bot => {
            c.line((12.0, 8.5), (12.0, 5.4));
            c.dot((12.0, 4.2), 1.3);
            c.rect_outline((5.0, 8.5), (19.0, 19.0), 3.0);
            c.line((5.0, 13.0), (3.2, 13.0));
            c.line((19.0, 13.0), (20.8, 13.0));
            c.dot((9.3, 13.3), 1.3);
            c.dot((14.7, 13.3), 1.3);
            c.line((9.5, 16.7), (14.5, 16.7));
        }
        Icon::Calendar => {
            c.line((8.5, 4.0), (8.5, 8.0));
            c.line((15.5, 4.0), (15.5, 8.0));
            c.rect_outline((4.5, 6.0), (19.5, 20.0), 2.0);
            c.line((4.5, 10.2), (19.5, 10.2));
            for x in [8.5, 12.0, 15.5] {
                for y in [13.6, 16.9] {
                    c.dot((x, y), 0.8);
                }
            }
        }
        Icon::Clock => {
            c.circle((12.0, 12.0), 8.5);
            c.polyline(&[(12.0, 7.5), (12.0, 12.0), (15.5, 14.0)], false);
        }
        Icon::Globe => {
            c.circle((12.0, 12.0), 8.5);
            c.path(&arc_pts((12.0, 12.0), 3.9, 8.5, 0.0, 360.0), true);
            c.line((3.5, 12.0), (20.5, 12.0));
        }
        Icon::Translate => {
            // "A" + glifo abstrato, distinto do globo.
            c.polyline(&[(4.0, 18.0), (8.0, 6.0), (12.0, 18.0)], false);
            c.line((5.8, 14.0), (10.2, 14.0));
            c.line((14.5, 7.0), (20.0, 7.0));
            c.line((17.2, 7.0), (17.2, 12.0));
            c.cubics(
                &[((14.8, 18.0), (16.0, 14.8), (18.4, 14.8), (19.8, 18.0))],
                false,
            );
        }
        Icon::Shield => {
            let mut pts = vec![(12.0, 3.5), (19.0, 6.0), (19.0, 11.0)];
            pts.extend(cubic_pts(
                (19.0, 11.0),
                (19.0, 16.0),
                (16.0, 19.0),
                (12.0, 20.5),
            ));
            pts.extend(cubic_pts(
                (12.0, 20.5),
                (8.0, 19.0),
                (5.0, 16.0),
                (5.0, 11.0),
            ));
            pts.push((5.0, 6.0));
            c.path(&pts, true);
            c.polyline(&[(8.8, 11.8), (11.0, 14.0), (15.2, 9.2)], false);
        }
        Icon::Logout => {
            // Moldura da porta aberta + seta saindo.
            c.polyline(&[(15.0, 4.5), (7.0, 4.5), (7.0, 19.5), (15.0, 19.5)], false);
            c.line((11.0, 12.0), (20.0, 12.0));
            c.polyline(&[(16.5, 8.0), (20.5, 12.0), (16.5, 16.0)], false);
        }
        Icon::Sun => {
            c.circle((12.0, 12.0), 3.9);
            for i in 0..8 {
                let angle = i as f32 * 45.0;
                c.line(
                    polar((12.0, 12.0), 6.0, angle),
                    polar((12.0, 12.0), 9.2, angle),
                );
            }
        }
        Icon::Moon => {
            // Crescente: arco externo maior que meia volta + curva interna.
            let mut pts = arc_pts((11.0, 12.0), 8.2, 8.2, -52.0, -308.0);
            let bottom = pts.last().copied().unwrap_or((11.0, 20.2));
            let top = pts.first().copied().unwrap_or((11.0, 3.8));
            pts.extend(cubic_pts(bottom, (10.5, 16.5), (10.5, 7.5), top));
            c.path(&pts, false);
        }
        Icon::Sticker => {
            // Folha com canto dobrado e carinha.
            c.polyline(
                &[
                    (5.0, 4.0),
                    (19.0, 4.0),
                    (19.0, 14.0),
                    (14.0, 19.0),
                    (5.0, 19.0),
                ],
                true,
            );
            c.polyline(&[(19.0, 14.0), (14.0, 14.0), (14.0, 19.0)], false);
            c.dot((8.6, 8.6), 1.15);
            c.dot((13.8, 8.6), 1.15);
            c.weight(1.1).arc((11.2, 9.6), 2.7, 35.0, 145.0);
        }
        Icon::Gif => {
            c.rect_outline((3.5, 6.0), (20.5, 18.0), 2.5);
            let thin = c.thin();
            // G
            thin.path(&arc_pts((8.2, 12.0), 2.7, 2.7, -35.0, -325.0), false);
            thin.line((8.2, 12.0), (10.7, 12.0));
            // I
            thin.line((13.2, 9.4), (13.2, 14.6));
            // F
            thin.polyline(&[(18.6, 9.4), (15.9, 9.4), (15.9, 14.6)], false);
            thin.line((15.9, 12.0), (18.1, 12.0));
        }
        Icon::Location => {
            c.cubics(
                &[
                    ((12.0, 20.5), (7.0, 15.5), (5.0, 12.5), (5.0, 9.5)),
                    ((5.0, 9.5), (5.0, 5.8), (8.1, 3.5), (12.0, 3.5)),
                    ((12.0, 3.5), (15.9, 3.5), (19.0, 5.8), (19.0, 9.5)),
                    ((19.0, 9.5), (19.0, 12.5), (17.0, 15.5), (12.0, 20.5)),
                ],
                true,
            );
            c.dot((12.0, 9.5), 2.6);
        }
        Icon::Poll => {
            c.rect_filled((5.0, 12.0), (8.2, 19.0), 1.0);
            c.rect_filled((10.4, 6.0), (13.6, 19.0), 1.0);
            c.rect_filled((15.8, 9.0), (19.0, 19.0), 1.0);
            c.line((4.0, 20.0), (20.0, 20.0));
        }
        Icon::Wallet => {
            c.rect_outline((4.0, 6.5), (20.0, 18.5), 2.5);
            // Bolso do cartão, aberto na borda direita.
            let mut pts = vec![(20.0, 10.3), (15.2, 10.3)];
            pts.extend(arc_pts((15.2, 12.5), 2.2, 2.2, -90.0, -270.0));
            pts.push((20.0, 14.7));
            c.path(&pts, false);
            c.dot((17.2, 12.5), 1.1);
        }
        Icon::Star => {
            let pts: Vec<Pt> = (0..10)
                .map(|i| {
                    let radius = if i % 2 == 0 { 8.8 } else { 3.7 };
                    polar((12.0, 12.0), radius, -90.0 + i as f32 * 36.0)
                })
                .collect();
            c.polyline(&pts, true);
        }
        Icon::Copy => {
            // Duas folhas sobrepostas.
            c.rect_outline((8.5, 8.5), (20.0, 20.0), 2.0);
            c.polyline(
                &[
                    (15.5, 8.5),
                    (15.5, 6.0),
                    (13.5, 4.0),
                    (6.0, 4.0),
                    (4.0, 6.0),
                    (4.0, 15.5),
                    (6.0, 15.5),
                ],
                false,
            );
        }
        Icon::Link => {
            // Dois elos de corrente na diagonal.
            c.path(&arc_pts((9.0, 15.0), 4.6, 4.6, 45.0, 315.0), false);
            c.path(&arc_pts((15.0, 9.0), 4.6, 4.6, 225.0, 495.0), false);
            c.line((10.2, 13.8), (13.8, 10.2));
        }
        Icon::Share => {
            // Seta subindo saindo da caixa.
            c.line((12.0, 15.0), (12.0, 4.0));
            c.polyline(&[(7.5, 8.0), (12.0, 3.5), (16.5, 8.0)], false);
            c.polyline(
                &[(5.0, 12.0), (5.0, 20.0), (19.0, 20.0), (19.0, 12.0)],
                false,
            );
        }
        Icon::Comment => {
            // Balão de conversa com rabinho.
            c.rect_outline((4.0, 5.0), (20.0, 16.0), 3.0);
            c.polyline(&[(8.0, 16.0), (8.0, 20.5), (13.5, 16.0)], false);
            c.thin().line((7.5, 9.5), (16.5, 9.5));
            c.thin().line((7.5, 13.0), (13.5, 13.0));
        }
        Icon::Unpin => {
            // Tachinha outline com barra de "remover" (sólida, a
            // barra sumiria dentro da cabeça).
            c.polyline(
                &[
                    (9.0, 3.8),
                    (15.0, 3.8),
                    (15.0, 8.8),
                    (17.8, 12.6),
                    (6.2, 12.6),
                    (9.0, 8.8),
                ],
                true,
            );
            c.line((12.0, 12.6), (12.0, 20.2));
            c.thick().line((4.5, 19.5), (19.5, 4.5));
        }
        Icon::Select => {
            // Círculo com check (selecionar mensagens).
            c.circle((12.0, 12.0), 8.5);
            c.polyline(&[(8.0, 12.5), (11.0, 15.5), (16.5, 9.0)], false);
        }

        Icon::Video => {
            // Câmera de vídeo: corpo + lente triangular.
            c.rect_outline((3.5, 7.0), (14.5, 17.0), 2.0);
            c.polyline(
                &[(14.5, 10.5), (20.5, 6.5), (20.5, 17.5), (14.5, 13.5)],
                false,
            );
        }
        Icon::MicOff => {
            c.rect_outline((9.4, 3.5), (14.6, 14.0), 2.6);
            c.arc((12.0, 11.5), 6.2, 0.0, 180.0);
            c.line((12.0, 17.7), (12.0, 20.5));
            c.thick().line((4.5, 4.5), (19.5, 19.5));
        }
        Icon::CameraOff => {
            c.rect_outline((3.5, 7.0), (14.5, 17.0), 2.0);
            c.polyline(
                &[(14.5, 10.5), (20.5, 6.5), (20.5, 17.5), (14.5, 13.5)],
                false,
            );
            c.thick().line((4.0, 20.0), (20.0, 4.0));
        }
        Icon::ScreenShare => {
            // Monitor com seta subindo.
            c.rect_outline((3.5, 5.0), (20.5, 16.5), 2.0);
            c.line((9.0, 20.0), (15.0, 20.0));
            c.line((12.0, 16.5), (12.0, 20.0));
            c.line((12.0, 13.5), (12.0, 8.0));
            c.polyline(&[(9.0, 10.5), (12.0, 7.5), (15.0, 10.5)], false);
        }
        Icon::Hangup => {
            // Monofone sólido virado p/ baixo (encerrar chamada):
            // arco largo grosso com pontas sólidas arredondadas.
            c.weight(1.9).arc((12.0, 16.0), 8.0, 198.0, 342.0);
            c.dot((4.4, 13.6), 2.7);
            c.dot((19.6, 13.6), 2.7);
        }
        Icon::Leave => {
            // Porta + seta saindo p/ esquerda (sair do grupo/canal).
            c.polyline(&[(9.0, 4.5), (17.0, 4.5), (17.0, 19.5), (9.0, 19.5)], false);
            c.line((13.0, 12.0), (4.0, 12.0));
            c.polyline(&[(7.5, 8.0), (3.5, 12.0), (7.5, 16.0)], false);
        }
        Icon::MarkUnread => {
            // Envelope fechado com ponto de não-lida.
            c.rect_outline((3.5, 6.0), (20.5, 18.0), 2.0);
            c.polyline(&[(4.5, 7.5), (12.0, 13.0), (19.5, 7.5)], false);
            c.dot((19.2, 4.8), 2.5);
        }
        Icon::Folder => {
            c.polyline(
                &[
                    (3.5, 18.5),
                    (3.5, 6.5),
                    (9.5, 6.5),
                    (12.0, 9.0),
                    (20.5, 9.0),
                    (20.5, 18.5),
                ],
                true,
            );
        }
        Icon::Contacts => {
            // Caderneta com pessoa.
            c.rect_outline((6.0, 3.5), (19.0, 20.5), 2.0);
            c.line((6.0, 7.5), (3.8, 7.5));
            c.line((6.0, 12.0), (3.8, 12.0));
            c.line((6.0, 16.5), (3.8, 16.5));
            c.circle((12.5, 10.5), 2.6);
            c.arc((12.5, 17.5), 3.8, 180.0, 360.0);
        }
        Icon::Profile => {
            c.dot((12.0, 8.3), 3.9);
            c.weight(1.25).arc((12.0, 21.2), 6.6, 180.0, 360.0);
        }
        Icon::Calls => {
            // Monofone sólido + relógio pequeno (histórico).
            c.filled_smooth(&[
                (5.5, 4.0),
                (8.2, 4.2),
                (9.0, 8.0),
                (7.2, 9.8),
                (9.0, 12.4),
                (11.6, 14.2),
                (13.4, 12.4),
                (17.2, 13.2),
                (17.0, 16.0),
                (14.4, 17.4),
                (9.8, 15.8),
                (5.8, 11.4),
                (4.4, 6.8),
            ]);
            c.circle((17.5, 17.5), 3.6);
            c.polyline(&[(17.5, 15.6), (17.5, 17.5), (19.0, 18.4)], false);
        }
        Icon::QrCode => {
            for (x, y) in [(4.5, 4.5), (14.5, 4.5), (4.5, 14.5)] {
                c.rect_outline((x, y), (x + 5.0, y + 5.0), 1.0);
                c.rect_filled((x + 1.8, y + 1.8), (x + 3.2, y + 3.2), 0.4);
            }
            c.rect_filled((14.5, 14.5), (17.0, 17.0), 0.4);
            c.rect_filled((17.5, 17.5), (20.0, 20.0), 0.4);
            c.rect_filled((14.5, 18.5), (16.0, 20.0), 0.4);
            c.rect_filled((18.5, 14.5), (20.0, 16.0), 0.4);
        }
        Icon::Proxy => {
            // Círculo com setas de troca (proxy de rede), distinto
            // do globo de idioma.
            c.circle((12.0, 12.0), 8.5);
            c.weight(1.1).line((7.5, 9.5), (15.5, 9.5));
            c.weight(1.1)
                .polyline(&[(13.2, 7.2), (15.8, 9.5), (13.2, 11.8)], false);
            c.weight(1.1).line((16.5, 14.5), (8.5, 14.5));
            c.weight(1.1)
                .polyline(&[(10.8, 12.2), (8.2, 14.5), (10.8, 16.8)], false);
        }
        Icon::Language => {
            // "A" + caractere abstrato (= Translate, termo do menu).
            c.polyline(&[(4.0, 18.0), (8.0, 6.0), (12.0, 18.0)], false);
            c.line((5.8, 14.0), (10.2, 14.0));
            c.line((14.5, 7.0), (20.0, 7.0));
            c.line((17.2, 7.0), (17.2, 12.0));
            c.cubics(
                &[((14.8, 18.0), (16.0, 14.8), (18.4, 14.8), (19.8, 18.0))],
                false,
            );
        }
        Icon::Storage => {
            // Disco/pilha de dados.
            c.path(&arc_pts((12.0, 6.5), 7.5, 2.8, 0.0, 360.0), true);
            c.polyline(&[(4.5, 6.5), (4.5, 17.5)], false);
            c.polyline(&[(19.5, 6.5), (19.5, 17.5)], false);
            c.path(&arc_pts((12.0, 17.5), 7.5, 2.8, 0.0, 180.0), false);
            c.path(&arc_pts((12.0, 12.0), 7.5, 2.8, 0.0, 180.0), false);
        }
        Icon::Privacy => {
            // Olho com barra (privacidade).
            c.cubics(
                &[
                    ((3.5, 12.0), (7.0, 5.5), (17.0, 5.5), (20.5, 12.0)),
                    ((20.5, 12.0), (17.0, 18.5), (7.0, 18.5), (3.5, 12.0)),
                ],
                true,
            );
            c.circle((12.0, 12.0), 3.2);
            c.thick().line((4.5, 19.5), (19.5, 4.5));
        }
        Icon::Notifications => bell(c, true),
        Icon::Premium => {
            // Estrela premium sólida (a `Star` comum fica outline).
            let pts: Vec<Pt> = (0..10)
                .map(|i| {
                    let radius = if i % 2 == 0 { 9.0 } else { 3.9 };
                    polar((12.0, 12.0), radius, -90.0 + i as f32 * 36.0)
                })
                .collect();
            c.filled(&pts);
        }
        Icon::Scam => {
            // Triângulo de alerta com "!".
            c.polyline(&[(12.0, 4.5), (20.5, 19.0), (3.5, 19.0)], true);
            c.line((12.0, 10.0), (12.0, 14.5));
            c.dot((12.0, 16.8), 1.1);
        }
        Icon::Image => {
            c.rect_outline((3.5, 5.0), (20.5, 19.0), 2.0);
            c.circle((8.5, 9.5), 1.8);
            c.polyline(
                &[
                    (4.5, 17.5),
                    (10.0, 12.0),
                    (13.5, 15.0),
                    (16.0, 12.5),
                    (19.5, 16.0),
                ],
                false,
            );
        }
        Icon::ContactCard => {
            c.rect_outline((3.5, 5.5), (20.5, 18.5), 2.0);
            c.circle((8.5, 10.5), 2.2);
            c.arc((8.5, 16.5), 3.2, 180.0, 360.0);
            c.thin().line((14.0, 9.5), (18.0, 9.5));
            c.thin().line((14.0, 13.0), (18.0, 13.0));
        }
        Icon::ExternalLink => {
            c.polyline(
                &[
                    (10.0, 5.0),
                    (5.0, 5.0),
                    (5.0, 19.0),
                    (19.0, 19.0),
                    (19.0, 14.0),
                ],
                false,
            );
            c.line((13.5, 10.5), (19.5, 4.5));
            c.polyline(&[(15.0, 4.5), (19.5, 4.5), (19.5, 9.0)], false);
        }
        Icon::SecretChat => {
            // Balão com cadeado (chat secreto).
            c.rect_outline((4.0, 4.5), (20.0, 15.5), 3.0);
            c.polyline(&[(8.0, 15.5), (8.0, 20.0), (13.0, 15.5)], false);
            c.arc((12.0, 10.5), 2.4, 180.0, 360.0);
            c.rect_outline((9.0, 10.5), (15.0, 14.5), 1.0);
            c.dot((12.0, 12.5), 0.9);
        }
        Icon::Archived => {
            // Caixa de arquivados com seta p/ baixo.
            c.rect_outline((4.0, 5.0), (20.0, 9.5), 1.2);
            c.polyline(&[(6.0, 9.5), (6.0, 19.5), (18.0, 19.5), (18.0, 9.5)], false);
            c.line((12.0, 11.5), (12.0, 16.0));
            c.polyline(&[(9.5, 14.0), (12.0, 16.5), (14.5, 14.0)], false);
        }
        Icon::VoiceWave => {
            // Barras de waveform de voz.
            for (x, h) in [
                (4.5, 3.0),
                (7.5, 6.0),
                (10.5, 9.0),
                (13.5, 6.5),
                (16.5, 8.0),
                (19.5, 3.5),
            ] {
                c.weight(1.15)
                    .line((x, 12.0 - h / 2.0), (x, 12.0 + h / 2.0));
            }
        }
        Icon::Delete => {
            c.line((4.5, 6.5), (19.5, 6.5));
            c.polyline(&[(9.5, 6.5), (9.5, 4.3), (14.5, 4.3), (14.5, 6.5)], false);
            c.polyline(&[(6.5, 6.5), (7.5, 20.0), (16.5, 20.0), (17.5, 6.5)], false);
            c.line((10.2, 10.0), (10.5, 16.5));
            c.line((13.8, 10.0), (13.5, 16.5));
        }
        Icon::NightMode => {
            let mut pts = arc_pts((11.0, 12.0), 8.2, 8.2, -52.0, -308.0);
            let bottom = pts.last().copied().unwrap_or((11.0, 20.2));
            let top = pts.first().copied().unwrap_or((11.0, 3.8));
            pts.extend(cubic_pts(bottom, (10.5, 16.5), (10.5, 7.5), top));
            c.path(&pts, false);
            c.dot((17.5, 6.0), 1.0);
        }
    }
}

/// Sino genérico; `clapper` desenha o badalo (no mute ele sai, para a
/// barra diagonal não competir com ele).
fn bell(c: &Canvas, clapper: bool) {
    c.dot((12.0, 3.7), 1.2);
    if clapper {
        // Sino sólido (notificações): cúpula + saia + badalo.
        let mut pts = arc_pts((12.0, 10.8), 5.9, 5.9, 180.0, 360.0);
        pts.push((19.2, 17.2));
        pts.push((4.8, 17.2));
        c.filled(&pts);
        c.arc((12.0, 17.2), 2.4, 0.0, 180.0);
    } else {
        // Mute: outline, p/ a barra diagonal continuar legível.
        c.arc((12.0, 10.5), 5.8, 180.0, 360.0);
        c.line((6.2, 10.5), (5.0, 17.0));
        c.line((17.8, 10.5), (19.0, 17.0));
        c.line((5.0, 17.0), (19.0, 17.0));
    }
}

/// Duas pessoas: cabeça/ombros principais à esquerda, segunda cabeça atrás.
fn users(c: &Canvas) {
    // Cabeças sólidas + ombros grossos (silhueta de grupo).
    c.dot((9.0, 9.0), 3.5);
    c.weight(1.2).arc((9.0, 20.2), 5.9, 180.0, 360.0);
    c.dot((17.2, 10.2), 2.8);
    c.weight(1.2).arc((17.4, 20.2), 4.0, 200.0, 360.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ear_clip_covers_concave_polygon() {
        // Avião (côncavo) e estrela: a soma das áreas dos
        // triângulos tem que fechar a área do polígono.
        for pts in [
            vec![(20.8, 3.2), (3.2, 10.6), (9.0, 12.9), (11.3, 20.6)],
            (0..10)
                .map(|i| {
                    let r = if i % 2 == 0 { 9.0 } else { 3.9 };
                    polar((12.0, 12.0), r, -90.0 + i as f32 * 36.0)
                })
                .collect(),
        ] {
            let poly_area: f32 = (0..pts.len())
                .map(|i| {
                    let (x1, y1) = pts[i];
                    let (x2, y2) = pts[(i + 1) % pts.len()];
                    x1 * y2 - x2 * y1
                })
                .sum::<f32>()
                .abs()
                / 2.0;
            let tri_area: f32 = ear_clip(&pts)
                .iter()
                .map(|&[a, b, c]| {
                    let (x1, y1) = pts[a];
                    let (x2, y2) = pts[b];
                    let (x3, y3) = pts[c];
                    ((x2 - x1) * (y3 - y1) - (y2 - y1) * (x3 - x1)).abs() / 2.0
                })
                .sum();
            assert!(
                (tri_area - poly_area).abs() < 0.5,
                "tri {tri_area} vs poly {poly_area}"
            );
        }
        assert_eq!(STROKE_UNITS, 2.0);
    }

    #[test]
    fn all_icons_have_unique_name_and_label() {
        assert_eq!(Icon::ALL.len(), 91);
        let mut names: Vec<&str> = Icon::ALL.iter().map(|i| i.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Icon::ALL.len(), "slug duplicado");
        for icon in Icon::ALL {
            assert!(!icon.label().is_empty(), "{icon:?}");
            assert!(!icon.name().is_empty(), "{icon:?}");
        }
        // Ícones pedidos na Wave 1B existem pelo nome do contexto.
        for want in [
            Icon::Video,
            Icon::MicOff,
            Icon::CameraOff,
            Icon::ScreenShare,
            Icon::Hangup,
            Icon::Folder,
            Icon::Contacts,
            Icon::QrCode,
            Icon::Proxy,
            Icon::Scam,
            Icon::SecretChat,
            Icon::VoiceWave,
        ] {
            assert!(Icon::ALL.contains(&want), "{want:?}");
        }
    }
}

//! Tela de chamada estilo Telegram: painel 720×540 com avatar, nome,
//! estado/timer, participantes do grupo (quem fala = anel verde por
//! nível RTP, mudo = ícone), aceitar/recusar na recebida e controles
//! mutar/encerrar. Minimizada vira barra h38 no topo p/ seguir no chat.
//!
//! Estado fica aqui ([`CallUi`]); ações voltam p/ o `App` executar
//! (comandos do core + driver de mídia), desenho não faz I/O.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use egui::{self, Align, Color32, CornerRadius, Layout, RichText, Vec2};
use telegram_core::model::{initials, CallKind, CallParticipantItem, CallPhase, CallSummary};

use crate::call_media::{CallMedia, DirectCallMedia};
use crate::icons::Icon;
use crate::theme::{self, Palette};

/// Group call descoberta num chat (banner "entrar na chamada").
#[derive(Clone, Debug)]
pub struct GroupCallInfo {
    pub active: bool,
    pub scheduled: bool,
    pub participants_count: i32,
    pub title: Option<String>,
}

#[derive(Default)]
pub struct CallUi {
    /// Chamada atual (1:1 ou grupo); `None` = nenhuma tela.
    pub summary: Option<CallSummary>,
    pub participants: Vec<CallParticipantItem>,
    /// Chamada 1:1 recebida aguardando aceitar/recusar.
    pub incoming: bool,
    pub minimized: bool,
    /// Driver de mídia da group call (thread UDP/WebRTC).
    pub media: Option<CallMedia>,
    /// Driver de mídia da chamada 1:1 (thread UDP/P2P), nasce no
    /// `DirectCallEstablished` do core.
    pub direct_media: Option<DirectCallMedia>,
    /// Sinalização 1:1 que chegou antes do driver nascer.
    pub pending_signaling: Vec<String>,
    pub media_connected: bool,
    pub media_error: Option<String>,
    /// Quando a mídia/DH fechou (timer da tela).
    pub started: Option<Instant>,
    /// Offset do timer na demo fictícia.
    pub demo_offset: Duration,
    /// Último nível RTP com voz por SSRC (quem fala).
    pub speaking_until: HashMap<u32, Instant>,
    pub local_speaking_until: Option<Instant>,
    /// Banner de group call por chat.
    pub group_info: HashMap<String, GroupCallInfo>,
    /// Último `checkGroupCall` enviado (a cada ~4s com mídia de pé).
    pub last_check: Option<Instant>,
    /// Tentativas de join/rejoin (SSRC duplicado, conexão perdida).
    pub join_attempts: u32,
    /// Nossa câmera ligada (confirmação do driver).
    pub camera_on: bool,
    /// Outro lado com câmera ligada (1:1, MediaState).
    pub peer_video_on: bool,
    /// Nossa tela compartilhando (confirmação do driver, 1:1).
    pub screencast_on: bool,
    /// Outro lado compartilhando a tela (1:1, MediaState).
    pub peer_screencast_on: bool,
    /// SSRC da tela do peer (tile certo no dual câmera+tela).
    pub peer_screen_ssrc: Option<u32>,
    /// Preview da nossa tela.
    pub local_screen_texture: Option<egui::TextureHandle>,
    /// Texturas de vídeo por SSRC (participantes/peer).
    pub video_textures: HashMap<u32, egui::TextureHandle>,
    /// Preview da nossa câmera.
    pub local_video_texture: Option<egui::TextureHandle>,
    /// Frame local pendente de upload (demo sem ctx).
    pub pending_local_frame: Option<(u32, u32, Vec<u8>)>,
}

impl CallUi {
    pub fn is_group(&self) -> bool {
        self.summary
            .as_ref()
            .is_some_and(|s| s.kind == CallKind::Group)
    }

    pub fn in_call(&self) -> bool {
        self.summary.is_some()
    }

    /// Encerra o lado local (mídia + tela). O core confirma pelo
    /// evento CallEnded; aqui é só limpeza otimista/final.
    pub fn clear(&mut self) {
        if let Some(media) = self.media.take() {
            media.stop();
        }
        if let Some(media) = self.direct_media.take() {
            media.stop();
        }
        self.pending_signaling.clear();
        self.summary = None;
        self.participants.clear();
        self.incoming = false;
        self.minimized = false;
        self.media_connected = false;
        self.media_error = None;
        self.started = None;
        self.demo_offset = Duration::ZERO;
        self.speaking_until.clear();
        self.local_speaking_until = None;
        self.join_attempts = 0;
        self.camera_on = false;
        self.peer_video_on = false;
        self.screencast_on = false;
        self.peer_screencast_on = false;
        self.peer_screen_ssrc = None;
        self.video_textures.clear();
        self.local_video_texture = None;
        self.local_screen_texture = None;
        self.pending_local_frame = None;
    }

    /// Frame decodificado de um participante/peer -> textura do tile.
    pub fn on_video_frame(
        &mut self,
        ctx: &egui::Context,
        ssrc: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) {
        let image =
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        match self.video_textures.get_mut(&ssrc) {
            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
            None => {
                let texture = ctx.load_texture(
                    format!("call-video-{ssrc}"),
                    image,
                    egui::TextureOptions::LINEAR,
                );
                self.video_textures.insert(ssrc, texture);
            }
        }
    }

    /// Preview da nossa câmera -> textura.
    pub fn on_local_video_frame(
        &mut self,
        ctx: &egui::Context,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) {
        let image =
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        match &mut self.local_video_texture {
            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
            None => {
                self.local_video_texture =
                    Some(ctx.load_texture("call-video-local", image, egui::TextureOptions::LINEAR));
            }
        }
    }

    /// Preview da nossa tela -> textura.
    pub fn on_local_screen_frame(
        &mut self,
        ctx: &egui::Context,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) {
        let image =
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        match &mut self.local_screen_texture {
            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
            None => {
                self.local_screen_texture = Some(ctx.load_texture(
                    "call-screen-local",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

    #[allow(dead_code)] // consulta de estado p/ UI/teste
    pub fn has_video(&self) -> bool {
        self.camera_on
            || self.peer_video_on
            || self.screencast_on
            || self.peer_screencast_on
            || !self.video_textures.is_empty()
    }

    fn elapsed(&self) -> Option<Duration> {
        self.started
            .map(|started| self.demo_offset + started.elapsed())
    }

    fn participant_speaking(&self, participant: &CallParticipantItem) -> bool {
        if participant.muted {
            return false;
        }
        if participant.speaking {
            return true; // demo / nível já resolvido
        }
        let now = Instant::now();
        if participant.is_self {
            return self.local_speaking_until.is_some_and(|until| until > now);
        }
        participant
            .source
            .and_then(|source| self.speaking_until.get(&source))
            .is_some_and(|until| *until > now)
    }
}

pub enum CallAction {
    Accept,
    Decline,
    End,
    ToggleMute,
    ToggleCamera,
    ToggleScreencast,
    Expand,
}

/// Tile de vídeo raio 6 (`callRadius`) com pílula de nome e
/// anel de quem fala. Desenha em `rect` exato (grade/PiP/preview).
fn video_tile_at(
    ui: &mut egui::Ui,
    texture: &egui::TextureHandle,
    label: &str,
    rect: egui::Rect,
    speaking: bool,
    p: Palette,
) {
    let image = egui::Image::new(texture)
        .fit_to_exact_size(rect.size())
        .maintain_aspect_ratio(false)
        .corner_radius(6.0);
    ui.put(rect, image);
    if speaking {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            egui::Stroke::new(3.0_f32, p.secret),
            egui::StrokeKind::Inside,
        );
    }
    if !label.is_empty() {
        let galley = ui.painter().layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(12.0),
            p.call_name,
        );
        let pill = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, rect.bottom() - galley.size().y - 14.0),
            galley.size() + Vec2::new(14.0, 6.0),
        );
        ui.painter()
            .rect_filled(pill, CornerRadius::same(9), Color32::from_black_alpha(0x66));
        ui.painter()
            .galley(pill.min + Vec2::new(7.0, 3.0), galley, p.call_name);
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// Avatar circular da chamada; anel verde quando falando.
fn call_avatar(
    ui: &mut egui::Ui,
    name: &str,
    size: f32,
    texture: Option<&egui::TextureHandle>,
    speaking: bool,
    p: Palette,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    if speaking {
        ui.painter().circle_stroke(
            rect.center(),
            size / 2.0 + 3.0,
            egui::Stroke::new(3.0_f32, p.secret),
        );
    }
    match texture {
        Some(tex) => {
            let image = egui::Image::new(tex)
                .fit_to_exact_size(Vec2::splat(size))
                .corner_radius(size / 2.0);
            ui.put(rect, image);
        }
        None => {
            let idx = theme::peer_color_index_for("", name);
            let (top, bottom) = p.peer_avatar(idx);
            theme::paint_avatar_gradient(ui.painter(), rect, top, bottom);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                initials(name),
                theme::semibold(size * 0.36),
                p.call_name,
            );
        }
    }
}

/// Botão de controle oficial (`callButton` 68×79): círculo ⌀44
/// no topo, ícone 24, rótulo 11 embaixo. `pos` = canto superior
/// esquerdo da célula 68×79.
fn control_button_at(
    ui: &mut egui::Ui,
    pos: egui::Pos2,
    icon: Icon,
    label: &str,
    fill: Color32,
    p: Palette,
) -> bool {
    let rect = egui::Rect::from_min_size(pos, Vec2::new(68.0, 79.0));
    let response = ui.interact(
        rect,
        ui.id().with(("call-control", label)),
        egui::Sense::click(),
    );
    let fill = if response.hovered() {
        crate::widgets::mix(fill, Color32::WHITE, 0.12)
    } else {
        fill
    };
    let center = egui::pos2(rect.center().x, rect.top() + 22.0);
    ui.painter().circle_filled(center, 22.0, fill);
    icon.draw(
        ui.painter(),
        egui::Rect::from_center_size(center, Vec2::splat(24.0)),
        p.call_name,
    );
    ui.painter().text(
        egui::pos2(rect.center().x, rect.top() + 56.0),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(11.0),
        p.call_name,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn status_text(call: &CallUi, summary: &CallSummary) -> String {
    if let Some(error) = &call.media_error {
        if !call.media_connected {
            return error.clone();
        }
    }
    match summary.phase {
        CallPhase::Active => match call.elapsed() {
            Some(elapsed) => format_elapsed(elapsed),
            None => "em chamada".into(),
        },
        CallPhase::Connecting if summary.kind == CallKind::Group && !call.media_connected => {
            "conectando à chamada de grupo…".into()
        }
        phase => phase.label().to_string(),
    }
}

/// Desenha a tela/barra da chamada atual. Devolve a ação pedida.
///
/// Painel centrado 720×540 (`callWidth/Height`, raio 6, véu
/// `layerBg` atrás — a janela separada oficial aproximada como
/// overlay), corpo `callBodyLayout` (foto ⌀160, ou ⌀100 com
/// preview), preview de saída 540×180, PiP local 160×110 e
/// controles fixos embaixo (87, botões 68×79/⌀44/rótulo 11).
/// Nada pode empurrar os controles p/ fora do painel.
pub fn show(
    ctx: &egui::Context,
    call: &mut CallUi,
    p: Palette,
    avatar_textures: &HashMap<String, egui::TextureHandle>,
) -> Option<CallAction> {
    let summary = call.summary.clone()?;
    ctx.request_repaint_after(Duration::from_millis(250));
    if let Some((width, height, rgba)) = call.pending_local_frame.take() {
        call.on_local_video_frame(ctx, width, height, rgba);
    }
    if call.minimized && !call.incoming {
        return show_minimized(ctx, call, &summary, p);
    }

    let mut action = None;
    let screen = ctx.content_rect();
    let panel_size = Vec2::new(
        720.0_f32.min((screen.width() - 24.0).max(320.0)),
        540.0_f32.min((screen.height() - 24.0).max(400.0)),
    );
    let panel = egui::Rect::from_center_size(screen.center(), panel_size);
    let has_remote_video = !call.video_textures.is_empty();
    let has_local_video = call.local_video_texture.is_some() || call.local_screen_texture.is_some();
    let has_video = has_remote_video || has_local_video;

    egui::Area::new(egui::Id::new("call-screen"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.set_min_size(screen.size());
            ui.painter()
                .rect_filled(screen, CornerRadius::ZERO, p.layer_bg);
            // Sombra larga + painel opaco raio 6.
            ui.painter().rect_filled(
                panel.expand(6.0),
                CornerRadius::same(9),
                Color32::from_black_alpha(70),
            );
            ui.painter()
                .rect_filled(panel, CornerRadius::same(6), p.call_bg);

            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(panel)
                    .layout(Layout::top_down(Align::LEFT)),
            );
            child.set_clip_rect(panel);
            child.spacing_mut().item_spacing = Vec2::ZERO;

            // Minimizar (só em chamada, não na recebida).
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.add_space(panel.width() - 48.0);
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(40.0), egui::Sense::click());
                if !call.incoming {
                    Icon::ChevronDown.draw(
                        ui.painter(),
                        rect.shrink(9.0),
                        if resp.hovered() {
                            p.call_name
                        } else {
                            p.call_status
                        },
                    );
                    if resp.on_hover_text("minimizar (seguir no chat)").clicked() {
                        call.minimized = true;
                    }
                }
            });

            let speaking = call
                .participants
                .iter()
                .any(|participant| call.participant_speaking(participant))
                || call
                    .speaking_until
                    .get(&0)
                    .is_some_and(|until| *until > Instant::now());
            // callBodyLayout: foto 160 (100 com preview de vídeo).
            let avatar_size = if has_video { 100.0 } else { 160.0 };
            child.vertical_centered(|ui| {
                ui.add_space(2.0);
                call_avatar(
                    ui,
                    &summary.title,
                    avatar_size,
                    avatar_textures.get(&summary.chat_id),
                    speaking && summary.kind == CallKind::Direct,
                    p,
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(&summary.title)
                        .font(theme::semibold(21.0))
                        .color(p.call_name),
                );
                ui.add_space(3.0);
                let mut status = status_text(call, &summary);
                if summary.kind == CallKind::Group {
                    let count = if call.participants.is_empty() {
                        summary.participants_count
                    } else {
                        call.participants.len() as i32
                    };
                    if count > 0 {
                        status = format!("{status} · {count} participantes");
                    }
                }
                ui.label(RichText::new(status).size(14.0).color(p.call_status));
            });

            // Área de mídia/participantes: o que sobra entre o
            // corpo e os controles fixos (87).
            let body_top = child.cursor().min.y;
            let body_bottom = panel.bottom() - 87.0;
            let body_h = (body_bottom - body_top).max(0.0);

            if has_remote_video {
                // Grade remota + PiP local 160×110 no canto.
                let mut tiles: Vec<(String, egui::TextureHandle)> = call
                    .video_textures
                    .iter()
                    .map(|(ssrc, texture)| {
                        let name = call
                            .participants
                            .iter()
                            .find(|part| part.source == Some(*ssrc))
                            .map(|part| part.name.clone())
                            .unwrap_or_else(|| {
                                if call.peer_screen_ssrc == Some(*ssrc) {
                                    format!("tela de {}", summary.title)
                                } else {
                                    summary.title.clone()
                                }
                            });
                        (name, texture.clone())
                    })
                    .collect();
                tiles.sort_by(|a, b| a.0.cmp(&b.0));
                let cols = if tiles.len() <= 1 {
                    1
                } else if tiles.len() <= 4 {
                    2
                } else {
                    3
                };
                let rows = tiles.len().div_ceil(cols).max(1);
                let gap = 8.0;
                let avail_w = panel.width() - 24.0;
                let tile_w = (avail_w - gap * (cols - 1) as f32) / cols as f32;
                let tile_h = ((body_h - 16.0 - gap * (rows - 1) as f32) / rows as f32)
                    .min(tile_w * 9.0 / 16.0)
                    .max(60.0);
                for (i, (label, texture)) in tiles.iter().enumerate() {
                    let col = (i % cols) as f32;
                    let row = (i / cols) as f32;
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(
                            panel.left() + 12.0 + col * (tile_w + gap),
                            body_top + 12.0 + row * (tile_h + gap),
                        ),
                        Vec2::new(tile_w, tile_h),
                    );
                    video_tile_at(ui, texture, label, rect, false, p);
                }
                if let Some(local) = &call.local_video_texture {
                    let pip = egui::Rect::from_min_size(
                        egui::pos2(panel.right() - 12.0 - 160.0, body_bottom - 12.0 - 110.0),
                        Vec2::new(160.0, 110.0),
                    );
                    ui.painter().rect_filled(
                        pip.expand(3.0),
                        CornerRadius::same(8),
                        Color32::from_black_alpha(90),
                    );
                    video_tile_at(ui, local, "você", pip, false, p);
                }
            } else if has_local_video {
                // Preview de saída 540×180 centrado.
                let preview_w = 540.0_f32.min(panel.width() - 48.0);
                let preview_h = 180.0_f32.min((body_h - 24.0).max(80.0));
                let rect = egui::Rect::from_center_size(
                    egui::pos2(panel.center().x, body_top + 12.0 + preview_h / 2.0),
                    Vec2::new(preview_w, preview_h),
                );
                if let Some(local) = &call.local_video_texture {
                    video_tile_at(ui, local, "você", rect, false, p);
                } else if let Some(screen_tex) = &call.local_screen_texture {
                    video_tile_at(ui, screen_tex, "sua tela", rect, false, p);
                }
            }

            // Participantes do grupo: linhas compactas no espaço
            // restante (com vídeo, faixa abaixo do preview).
            if summary.kind == CallKind::Group && !call.participants.is_empty() {
                let list_top = if has_remote_video {
                    body_bottom
                } else if has_local_video {
                    body_top + 12.0 + 180.0_f32.min((body_h - 24.0).max(80.0)) + 10.0
                } else {
                    body_top + 16.0
                };
                let list_h = body_bottom - list_top;
                if list_h >= 44.0 {
                    let col = 420.0_f32.min(panel.width() - 48.0);
                    let list_rect = egui::Rect::from_min_size(
                        egui::pos2(panel.center().x - col / 2.0, list_top),
                        Vec2::new(col, list_h),
                    );
                    let mut list_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(list_rect)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    list_ui.set_clip_rect(list_rect);
                    egui::ScrollArea::vertical()
                        .id_salt("call-participants")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(&mut list_ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            for participant in call.participants.clone() {
                                let speaking = call.participant_speaking(&participant);
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(col, 52.0),
                                    egui::Sense::hover(),
                                );
                                let mut row = ui.new_child(
                                    egui::UiBuilder::new()
                                        .max_rect(rect)
                                        .layout(Layout::left_to_right(Align::Center)),
                                );
                                call_avatar(
                                    &mut row,
                                    &participant.name,
                                    40.0,
                                    avatar_textures.get(&participant.chat_id),
                                    speaking,
                                    p,
                                );
                                row.add_space(12.0);
                                row.vertical(|ui| {
                                    let name = if participant.is_self {
                                        format!("{} (você)", participant.name)
                                    } else {
                                        participant.name.clone()
                                    };
                                    ui.label(
                                        RichText::new(name)
                                            .font(theme::semibold(13.0))
                                            .color(p.call_name),
                                    );
                                    let sub = if speaking {
                                        "falando…"
                                    } else if participant.muted {
                                        if participant.can_self_unmute {
                                            "mutado"
                                        } else {
                                            "mutado pelo admin"
                                        }
                                    } else {
                                        "na chamada"
                                    };
                                    ui.label(RichText::new(sub).size(12.0).color(if speaking {
                                        p.secret
                                    } else {
                                        p.call_status
                                    }));
                                });
                                let (icon, color) = if participant.muted {
                                    (Icon::MicOff, p.danger)
                                } else if speaking {
                                    (Icon::Microphone, p.secret)
                                } else {
                                    (Icon::Microphone, p.call_status)
                                };
                                icon.draw(
                                    ui.painter(),
                                    egui::Rect::from_center_size(
                                        egui::pos2(rect.right() - 16.0, rect.center().y),
                                        Vec2::splat(20.0),
                                    ),
                                    color,
                                );
                            }
                        });
                }
            }

            // Controles fixos: faixa de 87 embaixo do painel.
            let controls: Vec<(Icon, &str, Color32, CallAction)> = if call.incoming {
                vec![
                    (Icon::Hangup, "Recusar", p.call_hangup, CallAction::Decline),
                    (Icon::Phone, "Aceitar", p.call_answer, CallAction::Accept),
                ]
            } else {
                let mut v = vec![
                    (
                        if summary.muted {
                            Icon::MicOff
                        } else {
                            Icon::Microphone
                        },
                        if summary.muted {
                            "Ativar som"
                        } else {
                            "Silenciar"
                        },
                        if summary.muted {
                            p.button_bg
                        } else {
                            p.call_control_bg
                        },
                        CallAction::ToggleMute,
                    ),
                    (
                        if call.camera_on {
                            Icon::Video
                        } else {
                            Icon::CameraOff
                        },
                        if call.camera_on {
                            "Parar vídeo"
                        } else {
                            "Vídeo"
                        },
                        if call.camera_on {
                            p.button_bg
                        } else {
                            p.call_control_bg
                        },
                        CallAction::ToggleCamera,
                    ),
                ];
                if summary.kind == CallKind::Direct {
                    v.push((
                        Icon::ScreenShare,
                        if call.screencast_on {
                            "Parar tela"
                        } else {
                            "Tela"
                        },
                        if call.screencast_on {
                            p.button_bg
                        } else {
                            p.call_control_bg
                        },
                        CallAction::ToggleScreencast,
                    ));
                }
                v.push((
                    Icon::Hangup,
                    if summary.kind == CallKind::Group {
                        "Sair"
                    } else {
                        "Encerrar"
                    },
                    p.call_hangup,
                    CallAction::End,
                ));
                v
            };
            let gap = if call.incoming { 68.0 } else { 8.0 };
            let total_w = controls.len() as f32 * 68.0 + (controls.len() - 1) as f32 * gap;
            let mut x = panel.center().x - total_w / 2.0;
            let y = panel.bottom() - 87.0 + 4.0;
            for (icon, label, fill, act) in controls {
                if control_button_at(ui, egui::pos2(x, y), icon, label, fill, p) {
                    action = Some(act);
                }
                x += 68.0 + gap;
            }
        });
    action
}

/// Barra de chamada minimizada (`callBar`): faixa h38 de ponta
/// a ponta no topo, `callBarBg`/`Muted`, título+timer centrados,
/// mudo/encerrar à direita. Clique no título reexpande.
fn show_minimized(
    ctx: &egui::Context,
    call: &CallUi,
    summary: &CallSummary,
    p: Palette,
) -> Option<CallAction> {
    let mut action = None;
    let screen = ctx.content_rect();
    let bar = egui::Rect::from_min_size(screen.min, Vec2::new(screen.width(), 38.0));
    egui::Area::new(egui::Id::new("call-bar"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.set_min_size(Vec2::new(screen.width(), 38.0));
            ui.painter().rect_filled(
                bar,
                CornerRadius::ZERO,
                if summary.muted {
                    p.call_bar_muted
                } else {
                    p.call_bar
                },
            );
            let status = status_text(call, summary);
            let title_rect = egui::Rect::from_center_size(
                bar.center(),
                Vec2::new((screen.width() - 160.0).max(80.0), 38.0),
            );
            let resp = ui.interact(
                title_rect,
                ui.id().with("call-bar-expand"),
                egui::Sense::click(),
            );
            ui.painter().text(
                bar.center(),
                egui::Align2::CENTER_CENTER,
                format!("{} · {}", summary.title, status),
                theme::semibold(13.0),
                p.call_name,
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.on_hover_text("voltar à tela de chamada").clicked() {
                action = Some(CallAction::Expand);
            }
            for (i, (icon, act, hint)) in [
                (
                    if summary.muted {
                        Icon::MicOff
                    } else {
                        Icon::Microphone
                    },
                    CallAction::ToggleMute,
                    "mutar/desmutar",
                ),
                (Icon::Hangup, CallAction::End, "encerrar/sair"),
            ]
            .into_iter()
            .enumerate()
            {
                let rect = egui::Rect::from_min_size(
                    egui::pos2(bar.right() - 38.0 * (2 - i) as f32, bar.top()),
                    Vec2::splat(38.0),
                );
                let resp = ui.interact(
                    rect,
                    ui.id().with(("call-bar-btn", i)),
                    egui::Sense::click(),
                );
                if resp.hovered() {
                    ui.painter()
                        .circle_filled(rect.center(), 16.0, Color32::from_white_alpha(36));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                icon.draw(ui.painter(), rect.shrink(9.0), p.call_name);
                if resp.on_hover_text(hint).clicked() {
                    action = Some(act);
                }
            }
        });
    action
}

/// Chamada fictícia da demo (`TG_DEMO_VIEW=call`): group call ativa
/// com participantes, um falando e um mutado, timer correndo.
pub fn demo_call() -> CallUi {
    let participant =
        |chat_id: &str, name: &str, is_self: bool, muted: bool, speaking: bool, source: u32| {
            CallParticipantItem {
                chat_id: chat_id.into(),
                name: name.into(),
                photo_path: None,
                muted,
                can_self_unmute: true,
                is_self,
                source: Some(source),
                volume: Some(10_000),
                speaking,
                video_sources: Vec::new(),
            }
        };
    CallUi {
        summary: Some(CallSummary {
            chat_id: "3".into(),
            title: "Rust Brasil".into(),
            kind: CallKind::Group,
            phase: CallPhase::Active,
            outgoing: true,
            muted: false,
            can_self_unmute: true,
            participants_count: 4,
            started_unix: 0,
            photo_path: None,
        }),
        participants: vec![
            participant("0", "Você", true, false, false, 1001),
            participant("5", "Ana", false, false, true, 1002),
            participant("7", "Pedro", false, true, false, 1003),
            participant("8", "Lia", false, false, false, 1004),
        ],
        started: Some(Instant::now()),
        demo_offset: Duration::from_secs(3 * 60 + 24),
        media_connected: true,
        camera_on: true,
        pending_local_frame: Some(demo_pattern_rgba(640, 360)),
        ..CallUi::default()
    }
}

/// Demo áudio 1:1 (sem vídeo): foto ⌀160 + controles.
pub fn demo_call_audio() -> CallUi {
    let mut call = demo_call();
    call.camera_on = false;
    call.pending_local_frame = None;
    call.participants.clear();
    if let Some(summary) = &mut call.summary {
        summary.kind = CallKind::Direct;
        summary.title = "Ana".into();
        summary.participants_count = 2;
    }
    call
}

/// Demo chamada recebida 1:1: aceitar/recusar.
pub fn demo_call_incoming() -> CallUi {
    let mut call = demo_call_audio();
    call.incoming = true;
    call.started = None;
    call.demo_offset = Duration::ZERO;
    if let Some(summary) = &mut call.summary {
        summary.phase = CallPhase::Ringing;
    }
    call
}

/// Padrão RGBA da demo (gradiente + barras), sem depender do codec.
fn demo_pattern_rgba(width: u32, height: u32) -> (u32, u32, Vec<u8>) {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            rgba[i] = (x * 255 / width.max(1)) as u8;
            rgba[i + 1] = (y * 255 / height.max(1)) as u8;
            rgba[i + 2] = 180;
            rgba[i + 3] = 255;
        }
    }
    (width, height, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_e_demo() {
        assert_eq!(format_elapsed(Duration::from_secs(65)), "01:05");
        assert_eq!(format_elapsed(Duration::from_secs(3725)), "1:02:05");
        let demo = demo_call();
        assert!(demo.in_call() && demo.is_group());
        assert_eq!(demo.participants.len(), 4);
        assert!(demo.participant_speaking(&demo.participants[1]));
        assert!(!demo.participant_speaking(&demo.participants[2]));
    }
}

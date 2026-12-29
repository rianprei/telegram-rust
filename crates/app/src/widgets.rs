//! Widgets customizados estilo Telegram Desktop (Wave 1B).
//!
//! Substitutos fiéis aos widgets stock do egui (audit frontD §5):
//! toggle, checkbox redondo, radio, slider, campo com linha ativa,
//! busca em pílula, botões primário/leve/destrutivo, menu, modal,
//! toast, tooltip, badges, checks, pílulas, reações, avatar,
//! progresso, waveform, documento, link preview e spoiler.
//! Métricas/cores: `docs/UI-FIDELITY-SPEC.md` §1-2 via
//! [`crate::theme::Palette`]; ícones próprios de [`crate::icons`].
//! Helpers puros de geometria/cor ficam separados do desenho e
//! têm testes no fim do arquivo.
#![allow(dead_code)]

use egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::icons::Icon;
use crate::theme::{self, anim, metrics, Palette};

/// Interpola duas cores (alpha incluso), `t` em 0..=1.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        m(a.r(), b.r()),
        m(a.g(), b.g()),
        m(a.b(), b.b()),
        m(a.a(), b.a()),
    )
}

fn text_width(ui: &egui::Ui, text: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

/// Largura real do texto na fonte dada (px lógicos), já com
/// emoji inline: sequência colorida conta uma célula, não um
/// glifo mono por codepoint.
pub fn measure_text(painter: &egui::Painter, text: &str, font: FontId) -> f32 {
    crate::color_emoji::measure_line(painter, text, font)
}

/// Elide por **largura em pixels** (não por nº de caracteres):
/// corta no maior prefixo que cabe em `max_width` com "…" no fim.
/// `measure` mede a largura de um trecho; separado p/ testar sem UI.
pub fn elide_with_measure(text: &str, max_width: f32, measure: impl Fn(&str) -> f32) -> String {
    let text = text.replace('\n', " ");
    if max_width <= 0.0 {
        return String::new();
    }
    if measure(&text) <= max_width {
        return text;
    }
    let ellipsis = measure("…");
    if ellipsis > max_width {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let prefix: String = chars[..mid].iter().collect();
        if measure(&prefix) + ellipsis <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

/// [`elide_with_measure`] medindo com o painter/fonte reais.
/// O corte é por unidade (char ou sequência emoji inteira):
/// nunca parte ZWJ/pele/bandeira no meio.
pub fn elide_text(painter: &egui::Painter, text: &str, font: FontId, max_width: f32) -> String {
    let text = text.replace('\n', " ");
    if max_width <= 0.0 {
        return String::new();
    }
    if measure_text(painter, &text, font.clone()) <= max_width {
        return text;
    }
    let ellipsis = measure_text(painter, "…", font.clone());
    if ellipsis > max_width {
        return String::new();
    }
    // Unidades: cada sequência emoji é uma, o resto é char.
    let mut units: Vec<&str> = Vec::new();
    for (range, is_emoji) in crate::color_emoji::segment(&text) {
        if is_emoji {
            units.push(&text[range]);
        } else {
            let mut start = range.start;
            for (off, ch) in text[range.clone()].char_indices() {
                let end = range.start + off + ch.len_utf8();
                units.push(&text[start..end]);
                start = end;
            }
        }
    }
    let (mut lo, mut hi) = (0usize, units.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let prefix: String = units[..mid].concat();
        if measure_text(painter, &prefix, font.clone()) + ellipsis <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = units[..lo].concat();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

/// Pinta uma linha elidida por pixel a partir de `pos` (canto
/// superior esquerdo), com emoji inline colorido; retorna a
/// largura pintada.
pub fn paint_elided(
    ui: &egui::Ui,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> f32 {
    crate::color_emoji::paint_line(
        ui,
        pos,
        Align2::LEFT_TOP,
        text,
        font,
        color,
        Some(max_width),
    )
    .0
}

/// Anel de foco de teclado consistente (acento, 1.5px, dentro do
/// rect): hover/pressionado já têm cor própria; foco é o estado que
/// faltava p/ navegação por Tab parecer oficial.
pub fn paint_focus_ring(
    ui: &egui::Ui,
    response: &egui::Response,
    rect: Rect,
    p: Palette,
    radius: u8,
) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(radius),
            Stroke::new(1.5_f32, p.accent_text),
            egui::StrokeKind::Inside,
        );
    }
}

fn pointer(ui: &egui::Ui, response: &egui::Response) {
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

// ---------------------------------------------------------------- toggle

/// Centro x do botão do toggle p/ progresso `t` (0 desligado,
/// 1 ligado) dentro de `rect` (34×20: `ToggleView` oficial —
/// diâmetro 20, deslocamento 14, trilho interno 14 de altura).
pub fn toggle_knob_center(rect: Rect, t: f32) -> Pos2 {
    let r = rect.height() / 2.0;
    let x = rect.left() + r + (rect.width() - 2.0 * r) * t.clamp(0.0, 1.0);
    Pos2::new(x, rect.center().y)
}

/// Trilho: tom apagado do estado (o botão carrega a cor cheia).
pub fn toggle_track_color(p: Palette, t: f32) -> Color32 {
    mix(
        mix(p.checkbox_fg, p.panel, 0.45),
        mix(p.accent, p.panel, 0.45),
        t,
    )
}

/// Interruptor oficial (`ToggleView`): total 34×20, trilho h14
/// centrado, botão ⌀20 liso colorido (`checkboxFg`→acento), sem
/// glifo dentro, deslizando em 120ms (`universalDuration`).
/// Não é o pill iOS de botão branco.
pub fn toggle_switch(ui: &mut egui::Ui, p: Palette, on: &mut bool) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(
        Vec2::new(metrics::TOGGLE_WIDTH, metrics::TOGGLE_HEIGHT),
        Sense::click(),
    );
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(
        response.id,
        *on,
        theme::anim_duration(ui.ctx(), anim::MICRO),
    );
    let painter = ui.painter();
    let track = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), 14.0));
    painter.rect_filled(track, CornerRadius::same(7), toggle_track_color(p, t));
    let knob = toggle_knob_center(rect, t);
    painter.circle_filled(
        knob + Vec2::new(0.0, 1.0),
        rect.height() / 2.0,
        Color32::from_black_alpha(40),
    );
    painter.circle_filled(knob, rect.height() / 2.0, mix(p.checkbox_fg, p.accent, t));
    pointer(ui, &response);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, "")
    });
    response
}

/// Linha de configuração (`settingsButton`): h40, rótulo 14
/// (`boxTextFont`) à esquerda, toggle à direita. A linha
/// inteira clica, como no oficial.
pub fn toggle_row(ui: &mut egui::Ui, p: Palette, label: &str, on: &mut bool) -> egui::Response {
    let (rect, row_resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
    if row_resp.hovered() {
        // Hover de borda a borda: o conteúdo já vem insetado 22.
        ui.painter().rect_filled(
            rect.expand2(Vec2::new(22.0, 0.0)),
            CornerRadius::ZERO,
            p.menu_hover,
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().text(
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        p.text,
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(
                Pos2::new(rect.right() - metrics::TOGGLE_WIDTH, rect.center().y - 10.0),
                Vec2::new(metrics::TOGGLE_WIDTH, 20.0),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let mut resp = toggle_switch(&mut child, p, on);
    if row_resp.clicked() && !resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp
}

// ------------------------------------------------------- checkbox / radio

/// Checkbox redondo oficial (boxes de seleção múltipla): círculo
/// 20, borda `checkboxFg`, marcado = disco acento + check branco.
pub fn checkbox_round(
    ui: &mut egui::Ui,
    p: Palette,
    checked: &mut bool,
    label: &str,
) -> egui::Response {
    let w = metrics::CHECKBOX_SIZE + 10.0 + text_width(ui, label, FontId::proportional(14.0));
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(
        response.id,
        *checked,
        theme::anim_duration(ui.ctx(), anim::MICRO),
    );
    let center = Pos2::new(rect.left() + metrics::CHECKBOX_SIZE / 2.0, rect.center().y);
    let painter = ui.painter();
    painter.circle_stroke(
        center,
        metrics::CHECKBOX_SIZE / 2.0 - 1.0,
        Stroke::new(2.0_f32, mix(p.checkbox_fg, p.accent, t)),
    );
    if t > 0.0 {
        painter.circle_filled(center, (metrics::CHECKBOX_SIZE / 2.0 - 1.0) * t, p.accent);
        let check = Rect::from_center_size(center, Vec2::splat(13.0 * t.max(0.4)));
        Icon::Check.draw_with_stroke(painter, check, Color32::WHITE, 2.6);
    }
    painter.text(
        Pos2::new(rect.left() + metrics::CHECKBOX_SIZE + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        p.text,
    );
    pointer(ui, &response);
    response
}

/// Radio oficial: anel 20 `checkboxFg`, selecionado = anel acento
/// + ponto central. Retorna a resposta; o chamador troca o valor.
pub fn radio(ui: &mut egui::Ui, p: Palette, selected: bool, label: &str) -> egui::Response {
    let w = metrics::RADIO_SIZE + 10.0 + text_width(ui, label, FontId::proportional(14.0));
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(
        response.id,
        selected,
        theme::anim_duration(ui.ctx(), anim::MICRO),
    );
    let center = Pos2::new(rect.left() + metrics::RADIO_SIZE / 2.0, rect.center().y);
    let painter = ui.painter();
    painter.circle_stroke(
        center,
        metrics::RADIO_SIZE / 2.0 - 1.0,
        Stroke::new(2.0_f32, mix(p.checkbox_fg, p.accent, t)),
    );
    if t > 0.0 {
        painter.circle_filled(center, 5.0 * t, p.accent);
    }
    painter.text(
        Pos2::new(rect.left() + metrics::RADIO_SIZE + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        p.text,
    );
    pointer(ui, &response);
    response
}

// ----------------------------------------------------------------- slider

/// Fração 0..=1 de `value` no intervalo (clampada).
pub fn slider_fraction(value: f32, min: f32, max: f32) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0)
}

/// Slider oficial: trilho 4 `sliderBgInactive`, parte ativa
/// `sliderBgActive`, handle ⌀15 (`seekSize`) branco, borda acento.
pub fn slider(
    ui: &mut egui::Ui,
    p: Palette,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> egui::Response {
    let width = ui.available_width().clamp(80.0, 320.0);
    slider_sized(ui, p, value, range, width)
}

/// Slider oficial com largura explícita (seek/volume do viewer).
pub fn slider_sized(
    ui: &mut egui::Ui,
    p: Palette,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    width: f32,
) -> egui::Response {
    let width = width.max(48.0);
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click_and_drag());
    let (min, max) = (*range.start(), *range.end());
    if response.dragged() || response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let frac = ((pos.x - rect.left() - 8.0) / (rect.width() - 16.0)).clamp(0.0, 1.0);
            let new = min + frac * (max - min);
            if (*value - new).abs() > f32::EPSILON {
                *value = new;
                response.mark_changed();
            }
        }
    }
    let frac = slider_fraction(*value, min, max);
    let track = Rect::from_min_max(
        Pos2::new(rect.left() + 8.0, rect.center().y - 2.0),
        Pos2::new(rect.right() - 8.0, rect.center().y + 2.0),
    );
    let painter = ui.painter();
    painter.rect_filled(track, CornerRadius::same(2), p.slider_inactive);
    let active = Rect::from_min_max(
        track.min,
        Pos2::new(track.left() + track.width() * frac, track.bottom()),
    );
    painter.rect_filled(active, CornerRadius::same(2), p.slider_active);
    let knob = Pos2::new(track.left() + track.width() * frac, rect.center().y);
    painter.circle_filled(
        knob + Vec2::new(0.0, 1.0),
        7.5,
        Color32::from_black_alpha(40),
    );
    painter.circle_filled(knob, 7.5, Color32::WHITE);
    painter.circle_stroke(knob, 7.5, Stroke::new(2.0_f32, p.slider_active));
    pointer(ui, &response);
    response
}

// ------------------------------------------------------------ text fields

/// Campo de configurações/login: sem caixa, linha inferior
/// `inputBorderFg` que vira `activeLineFg` (2px) com foco e
/// `activeLineFgError` em erro. Placeholder `placeholderFg`.
pub fn text_field_underline(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    error: bool,
) -> egui::Response {
    text_field_underline_inner(ui, p, text, hint, error, false)
}

/// Mesmo campo, mascarado (senha 2FA nunca aparece na tela).
pub fn text_field_underline_password(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    error: bool,
) -> egui::Response {
    text_field_underline_inner(ui, p, text, hint, error, true)
}

/// Campo underline com largura explícita (linhas horizontais).
pub fn text_field_underline_sized(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    text_field_underline_inner_sized(ui, p, text, hint, false, false, width)
}

/// Campo multilinha sem caixa stock: texto + linha inferior
/// oficial (enquete/agendar/tópico da superfície).
pub fn text_field_multiline_underline(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    rows: usize,
) -> egui::Response {
    let width = ui.available_width();
    let response = ui.add_sized(
        Vec2::new(width, rows as f32 * 18.0 + 14.0),
        egui::TextEdit::multiline(text)
            .frame(false)
            .hint_text(RichText::new(hint).color(p.placeholder).size(13.0))
            .font(theme::text_base())
            .text_color(p.text)
            .desired_rows(rows)
            .desired_width(width),
    );
    let y = response.rect.bottom() - 1.0;
    let (color, width_px) = if response.has_focus() {
        (p.active_line, 2.0)
    } else {
        (p.input_border, 1.0_f32)
    };
    ui.painter()
        .hline(response.rect.x_range(), y, Stroke::new(width_px, color));
    response
}

fn text_field_underline_inner(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    error: bool,
    password: bool,
) -> egui::Response {
    let width = ui.available_width();
    text_field_underline_inner_sized(ui, p, text, hint, error, password, width)
}

fn text_field_underline_inner_sized(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
    error: bool,
    password: bool,
    width: f32,
) -> egui::Response {
    let response = ui.add_sized(
        Vec2::new(width, 32.0),
        egui::TextEdit::singleline(text)
            .password(password)
            .frame(false)
            .hint_text(RichText::new(hint).color(p.placeholder).size(13.0))
            .font(theme::text_base())
            .text_color(p.text),
    );
    let y = response.rect.bottom() - 1.0;
    let (color, width_px) = if error {
        (p.active_line_error, 2.0)
    } else if response.has_focus() {
        (p.active_line, 2.0)
    } else {
        (p.input_border, 1.0_f32)
    };
    ui.painter()
        .hline(response.rect.x_range(), y, Stroke::new(width_px, color));
    response
}

/// Campo boxed do intro (`introCountry`): caixa h61 raio 6,
/// fonte 16, label flutuante *dentro* da caixa (pequena no topo
/// quando focado/preenchido, placeholder 16 centrado quando
/// vazio), borda `inputBorderFg` → `activeLineFg` 2px no foco
/// (erro: `activeLineFgError`). Senha ganha olho à direita.
pub fn text_field_boxed(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    label: &str,
    error: bool,
    password: bool,
) -> egui::Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 61.0), Sense::hover());
    let eye_w = if password { 40.0 } else { 0.0 };
    let show_key = ui.id().with(("tg-field-show", label));
    let shown: bool = ui.ctx().data(|d| d.get_temp(show_key).unwrap_or(false));
    let inner = Rect::from_min_max(
        Pos2::new(rect.left() + 14.0, rect.top() + 26.0),
        Pos2::new(rect.right() - 14.0 - eye_w, rect.bottom() - 4.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let response = child.add_sized(
        inner.size(),
        egui::TextEdit::singleline(text)
            .frame(false)
            .password(password && !shown)
            .font(FontId::proportional(16.0))
            .text_color(p.text),
    );
    let focused = response.has_focus();
    let floating = focused || !text.is_empty();
    let (border, border_w) = if error {
        (p.active_line_error, 2.0)
    } else if focused {
        (p.active_line, 2.0)
    } else {
        (p.input_border, 1.0_f32)
    };
    let painter = ui.painter();
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(border_w, border),
        egui::StrokeKind::Inside,
    );
    if floating {
        let label_color = if error {
            p.active_line_error
        } else if focused {
            p.active_line
        } else {
            p.muted
        };
        painter.text(
            Pos2::new(rect.left() + 14.0, rect.top() + 16.0),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.0),
            label_color,
        );
    } else {
        painter.text(
            Pos2::new(rect.left() + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(16.0),
            p.placeholder,
        );
    }
    if password {
        let eye_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 22.0, rect.center().y),
            Vec2::splat(36.0),
        );
        let eye = ui.interact(
            eye_rect,
            ui.id().with(("tg-field-eye", label)),
            Sense::click(),
        );
        Icon::Eye.draw(
            ui.painter(),
            eye_rect.shrink(7.0),
            if shown || eye.hovered() {
                p.icon_fg_over
            } else {
                p.icon_fg
            },
        );
        if eye.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if eye.clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(show_key, !shown));
        }
    }
    response
}

pub struct SearchPillResponse {
    pub response: egui::Response,
    pub cleared: bool,
}

/// Busca da lista: pílula h35 raio 18, fundo
/// `filterInputInactiveBg`→`ActiveBg`, borda focada
/// `filterInputBorderFg`, lupa à esquerda, X p/ limpar.
/// O fundo usa o foco do frame anterior (o frame pinta antes do
/// conteúdo); a borda usa o foco atual.
pub fn search_pill(
    ui: &mut egui::Ui,
    p: Palette,
    text: &mut String,
    hint: &str,
) -> SearchPillResponse {
    let key = ui.id().with("tg-search-pill-focus");
    let focused_prev: bool = ui.ctx().data(|d| d.get_temp(key).unwrap_or(false));
    let mut cleared = false;
    let mut response = None;
    let avail = ui.available_width();
    let frame = egui::Frame::new()
        .fill(if focused_prev {
            p.search_bg_active
        } else {
            p.search_bg
        })
        .corner_radius(CornerRadius::same(metrics::SEARCH_RADIUS as u8))
        .inner_margin(egui::Margin::symmetric(12, 4));
    let outer = frame.show(ui, |ui| {
        // Pilula oficial ocupa a largura toda do cabecalho (margens
        // de 10 de quem chama); sem isto o frame encolhia ao conteudo.
        ui.set_min_width((avail - 24.0).max(40.0));
        ui.set_min_height(metrics::SEARCH_HEIGHT - 8.0);
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.horizontal_centered(|ui| {
            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
            Icon::Search.draw(ui.painter(), icon_rect.shrink(1.0), p.icon_fg);
            // Campo ocupa o resto da pílula (clique em qualquer
            // ponto foca); com texto, reserva o X de limpar.
            let clear_w = if text.is_empty() { 0.0 } else { 34.0 };
            let edit_width = (ui.available_width() - clear_w).max(40.0);
            response = Some(
                ui.add_sized(
                    Vec2::new(edit_width, 24.0),
                    egui::TextEdit::singleline(text)
                        .frame(false)
                        .hint_text(
                            RichText::new(hint)
                                .color(if focused_prev {
                                    p.placeholder_active
                                } else {
                                    p.placeholder
                                })
                                .size(13.0),
                        )
                        .font(theme::text_base())
                        .text_color(p.text),
                ),
            );
            if !text.is_empty() {
                let (clear_rect, clear) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
                Icon::Close.draw(
                    ui.painter(),
                    clear_rect.shrink(7.0),
                    if clear.hovered() {
                        p.cancel_over
                    } else {
                        p.cancel_fg
                    },
                );
                if clear.clicked() {
                    text.clear();
                    cleared = true;
                }
                pointer(ui, &clear);
            }
        });
    });
    let response = response.expect("search_pill sempre desenha o campo");
    // NUNCA chamar has_focus() (nem qualquer método que relê o
    // Context) dentro do closure de data_mut: data_mut segura o
    // lock de escrita do Context e has_focus tenta relê-lo →
    // deadlock (epaint RwLock não é reentrante). Ler antes.
    let focused = response.has_focus();
    ui.ctx().data_mut(|d| d.insert_temp(key, focused));
    if focused {
        ui.painter().rect_stroke(
            outer.response.rect,
            CornerRadius::same(metrics::SEARCH_RADIUS as u8),
            Stroke::new(2.0_f32, p.search_border),
            egui::StrokeKind::Inside,
        );
    }
    SearchPillResponse { response, cleared }
}

// ---------------------------------------------------------------- buttons

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ButtonKind {
    /// `activeButtonBg` (primário de modal/login).
    Primary,
    /// `lightButton` (texto acento, hover tingido).
    Secondary,
    /// `attentionButtonFg` (destrutivo).
    Danger,
}

/// Cores (fundo, texto) de um botão por estado.
pub fn button_colors(
    p: Palette,
    kind: ButtonKind,
    hovered: bool,
    pressed: bool,
) -> (Color32, Color32) {
    match kind {
        ButtonKind::Primary => {
            let bg = if pressed {
                p.button_ripple
            } else if hovered {
                p.button_hover
            } else {
                p.button_bg
            };
            (bg, p.on_accent)
        }
        ButtonKind::Secondary => {
            let bg = if pressed {
                p.light_button_ripple
            } else if hovered {
                p.light_button_hover
            } else {
                p.light_button_bg
            };
            (bg, p.light_button_fg)
        }
        ButtonKind::Danger => {
            let bg = if hovered || pressed {
                p.attention_hover
            } else {
                Color32::TRANSPARENT
            };
            (bg, p.danger)
        }
    }
}

/// Botão de modal: h36, fonte 14 semibold, raio 3
/// (`defaultBoxButton`/`buttonRadius`), ripple no clique.
pub fn tg_button(
    ui: &mut egui::Ui,
    p: Palette,
    kind: ButtonKind,
    label: &str,
    enabled: bool,
) -> egui::Response {
    let w = text_width(ui, label, theme::text_box_button()) + 24.0;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(w.max(64.0), metrics::BOX_BUTTON_HEIGHT),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let (bg, fg) = button_colors(
        p,
        kind,
        enabled && response.hovered(),
        enabled && response.is_pointer_button_down_on(),
    );
    let painter = ui.painter();
    if bg.a() > 0 {
        painter.rect_filled(rect, CornerRadius::same(metrics::BUTTON_RADIUS), bg);
    }
    if enabled {
        theme::paint_ripple(ui, &response, rect, p.menu_ripple);
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        theme::text_box_button(),
        if enabled { fg } else { p.menu_disabled },
    );
    if enabled {
        pointer(ui, &response);
        paint_focus_ring(ui, &response, rect, p, metrics::BUTTON_RADIUS);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response
}

pub fn button_primary(ui: &mut egui::Ui, p: Palette, label: &str) -> egui::Response {
    tg_button(ui, p, ButtonKind::Primary, label, true)
}
pub fn button_secondary(ui: &mut egui::Ui, p: Palette, label: &str) -> egui::Response {
    tg_button(ui, p, ButtonKind::Secondary, label, true)
}
pub fn button_danger(ui: &mut egui::Ui, p: Palette, label: &str) -> egui::Response {
    tg_button(ui, p, ButtonKind::Danger, label, true)
}

// ------------------------------------------------------------------- menu

/// Largura do menu clampada 180..=300 (`defaultMenu`).
pub fn menu_width(content_width: f32) -> f32 {
    content_width.clamp(metrics::MENU_MIN_WIDTH, metrics::MENU_MAX_WIDTH)
}

/// Container de menu de contexto: `menuBg` opaco, raio 6,
/// sombra `defaultRoundShadow`, padding
/// vertical 8. Itens: [`menu_item`] (h34, ícone 24, texto em 48).
pub fn context_menu_frame(p: Palette) -> egui::Frame {
    theme::menu_frame(p)
}

pub fn menu_item(
    ui: &mut egui::Ui,
    p: Palette,
    icon: Icon,
    label: &str,
    danger: bool,
) -> egui::Response {
    theme::menu_item(ui, p, icon, label, danger)
}

/// Item de menu desabilitado (`menuFgDisabled`, sem clique).
pub fn menu_item_disabled(ui: &mut egui::Ui, p: Palette, icon: Icon, label: &str) {
    let width = ui.available_width().max(metrics::MENU_MIN_WIDTH);
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(width, metrics::MENU_ITEM_HEIGHT), Sense::hover());
    icon.draw(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 24.0, rect.center().y),
            Vec2::splat(24.0),
        ),
        p.menu_disabled,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 48.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::text_base(),
        p.menu_disabled,
    );
}

pub fn menu_separator(ui: &mut egui::Ui, p: Palette) {
    theme::menu_separator(ui, p);
}

/// Item com seta de submenu à direita.
pub fn menu_item_submenu(ui: &mut egui::Ui, p: Palette, icon: Icon, label: &str) -> egui::Response {
    theme::menu_item_submenu(ui, p, icon, label)
}

/// Cabeçalho de seção (settings/menu): 13 semibold acento.
pub fn section_header(ui: &mut egui::Ui, p: Palette, label: &str) {
    ui.label(
        RichText::new(label)
            .font(theme::semibold(13.0))
            .color(p.accent_text),
    );
}

// ------------------------------------------------------------------ modal

/// Escala do box ao abrir: 0.96→1.0 em `boxDuration` 200ms
/// (aproximação do scale/fade oficial; o egui não escala janela).
pub fn modal_scale(t: f32) -> f32 {
    crate::interaction::modal_scale(t)
}

/// Véu + fade do modal; retorna (alpha, escala) p/ o chamador
/// aplicar `ui.set_opacity(alpha)` e largura × escala.
pub fn modal_animation(ctx: &egui::Context, p: Palette, id: &str) -> (f32, f32) {
    let alpha = theme::paint_modal_veil(ctx, p, id);
    (alpha, modal_scale(alpha))
}

/// Modal centrado largura 320 (364 larga), raio 3, sombra larga,
/// véu `layerBg` com fade 200. Fecha ao clicar no véu se
/// `close_on_veil`. Retorna `true` se pediu fechar pelo véu.
pub fn show_modal(
    ctx: &egui::Context,
    p: Palette,
    id: &str,
    wide: bool,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let (alpha, scale) = modal_animation(ctx, p, id);
    let width = if wide {
        metrics::BOX_WIDTH_WIDE
    } else {
        metrics::BOX_WIDTH
    } * scale;
    // Clique no véu: área de fundo clicável atrás do box.
    let veil = egui::Area::new(egui::Id::new(("tg-modal-veil", id)))
        .order(egui::Order::Middle)
        .fixed_pos(ctx.content_rect().min)
        .show(ctx, |ui| {
            ui.allocate_exact_size(ctx.content_rect().size(), Sense::click())
                .1
        });
    let veil_clicked = veil.inner.clicked();
    egui::Area::new(egui::Id::new(("tg-modal", id)))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            theme::modal_frame(p).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                add_contents(ui);
            });
        });
    veil_clicked
}

/// Título do modal: faixa h56 exata, 17 semibold `boxTitleFg`
/// com padding esquerdo 22, X à direita (área 56×56).
/// Retorna `true` se o X foi clicado.
pub fn modal_header(ui: &mut egui::Ui, p: Palette, title: &str) -> bool {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), metrics::BOX_TITLE_HEIGHT),
        Sense::hover(),
    );
    ui.painter().text(
        Pos2::new(rect.left() + 23.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::text_box_title(),
        p.box_title,
    );
    let close_rect = Rect::from_min_size(
        Pos2::new(rect.right() - metrics::BOX_TITLE_HEIGHT, rect.top()),
        Vec2::splat(metrics::BOX_TITLE_HEIGHT),
    );
    let resp = ui.interact(close_rect, ui.id().with("modal-close"), Sense::click());
    if resp.hovered() {
        // Ripple circular do IconButton, não quadrado.
        ui.painter()
            .circle_filled(close_rect.center(), 20.0, p.menu_hover);
    }
    Icon::Close.draw(
        ui.painter(),
        Rect::from_center_size(close_rect.center(), Vec2::splat(20.0)),
        if resp.hovered() {
            p.cancel_over
        } else {
            p.cancel_fg
        },
    );
    pointer(ui, &resp);
    resp.clicked()
}

/// Título de box de confirmação: faixa h56, 17 semibold em
/// x23, **sem X** (o ConfirmBox oficial só tem os botões).
pub fn modal_header_plain(ui: &mut egui::Ui, p: Palette, title: &str) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), metrics::BOX_TITLE_HEIGHT),
        Sense::hover(),
    );
    ui.painter().text(
        Pos2::new(rect.left() + 23.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::text_box_title(),
        p.box_title,
    );
}

/// Estado vazio oficial: ícone grande `menuIconFg`, título
/// semibold 15, subtítulo muted 13, centrados.
pub fn empty_state(ui: &mut egui::Ui, p: Palette, icon: Icon, title: &str, subtitle: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(36.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
        icon.draw(ui.painter(), rect.shrink(6.0), p.icon_fg);
        ui.add_space(12.0);
        ui.label(
            RichText::new(title)
                .font(theme::semibold(15.0))
                .color(p.text),
        );
        if !subtitle.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(subtitle).size(13.0).color(p.muted));
        }
        ui.add_space(36.0);
    });
}

/// Skeleton de lista (carregando): linhas h62, avatar ⌀46 e
/// barras de texto com pulso suave sobre `windowBgOver`.
pub fn skeleton_rows(ui: &mut egui::Ui, p: Palette, rows: usize) {
    let time = ui.input(|i| i.time);
    let pulse = 0.55 + 0.45 * ((time * 2.4).sin() as f32 * 0.5 + 0.5);
    let base = mix(p.panel, p.window_bg_over, pulse);
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(50));
    for i in 0..rows {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 62.0), Sense::hover());
        let avatar = Rect::from_min_size(
            Pos2::new(rect.left() + 10.0, rect.top() + 8.0),
            Vec2::splat(46.0),
        );
        ui.painter().circle_filled(avatar.center(), 23.0, base);
        let name_w = 110.0 + ((i * 53) % 70) as f32;
        let sub_w = 150.0 + ((i * 37) % 90) as f32;
        for (y, w) in [(rect.top() + 14.0, name_w), (rect.top() + 36.0, sub_w)] {
            ui.painter().rect_filled(
                Rect::from_min_size(Pos2::new(rect.left() + 68.0, y), Vec2::new(w, 11.0)),
                CornerRadius::same(5),
                base,
            );
        }
    }
}

/// Loader radial centrado (substitui o spinner stock do egui).
pub fn radial_loader(ui: &mut egui::Ui, p: Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let time = ui.input(|i| i.time);
    paint_radial_loader(
        ui.painter(),
        rect.center(),
        size / 2.0 - 2.0,
        time,
        p.accent_text,
    );
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}

/// Corpo do box: padding lateral 22, texto 14 (`boxTextFont`).
pub fn modal_body<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let mut out = None;
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 22.0).max(0.0));
            out = Some(add(ui));
        });
    });
    out.expect("modal_body sempre desenha")
}

/// Linha de botões do box: à direita, h36, 14 semibold
/// (`defaultBoxButton`); o chamador põe light/attention aqui
/// em ordem direita→esquerda (primário/destrutivo por último
/// no código = mais à direita na tela).
pub fn modal_buttons(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(14.0);
            add(ui);
        });
    });
    ui.add_space(14.0);
}

// ------------------------------------------------------------ toast/tooltip

/// Alpha do toast: fade-in 200ms, segura, fade-out 200ms.
pub fn toast_alpha(age_secs: f32, hold_secs: f32) -> f32 {
    let fade = anim::FADE;
    if age_secs < 0.0 {
        0.0
    } else if age_secs < fade {
        age_secs / fade
    } else if age_secs < fade + hold_secs {
        1.0
    } else if age_secs < fade + hold_secs + fade {
        1.0 - (age_secs - fade - hold_secs) / fade
    } else {
        0.0
    }
}

/// Toast oficial: `toastBg #000000b2`, texto 16 branco, embaixo
/// no centro. `age` = segundos desde que apareceu.
pub fn show_toast(ctx: &egui::Context, p: Palette, text: &str, age_secs: f32) {
    let alpha = toast_alpha(age_secs, 2.6);
    if alpha <= 0.0 {
        return;
    }
    egui::Area::new(egui::Id::new("tg-toast"))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -28.0))
        .interactable(false)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            egui::Frame::new()
                .fill(p.toast_bg)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(text)
                            .font(theme::text_toast())
                            .color(p.toast_fg),
                    );
                });
        });
    ctx.request_repaint();
}

/// Tooltip com cores oficiais e delay (`interaction.tooltip_delay`
/// = 500ms em `theme::apply`, que o egui respeita no hover).
pub fn tooltip(response: egui::Response, p: Palette, text: &str) -> egui::Response {
    let fade = response.ctx.animate_bool_with_time(
        response.id.with("tg-tooltip"),
        response.hovered(),
        anim::MICRO,
    );
    response.on_hover_ui(|ui| {
        ui.set_opacity(fade);
        egui::Frame::new()
            .fill(p.tooltip_bg)
            .stroke(Stroke::new(1.0_f32, p.tooltip_border))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.label(RichText::new(text).size(12.0).color(p.tooltip_fg));
            });
    })
}

// ------------------------------------------------------------------ badges

/// Tamanho do badge de não-lidas: h19, padding horizontal 5,
/// mínimo circular (`dialogsUnreadHeight/Padding`).
pub fn badge_size(text_width: f32) -> Vec2 {
    Vec2::new(
        (text_width + 10.0).max(metrics::BADGE_HEIGHT),
        metrics::BADGE_HEIGHT,
    )
}

/// Badge de não-lidas centrado em `center`; retorna o rect.
/// `muted` usa `dialogsUnreadBgMuted`, senão `dialogsUnreadBg`.
pub fn paint_badge(
    painter: &egui::Painter,
    center: Pos2,
    p: Palette,
    text: &str,
    muted: bool,
) -> Rect {
    paint_badge_colors(
        painter,
        center,
        text,
        if muted { p.badge_muted } else { p.badge },
        p.on_accent,
    )
}

/// Badge de não-lidas com fundo/texto explícitos (linha ativa:
/// fundo branco `dialogsUnreadBgActive`, número na cor selected).
pub fn paint_badge_colors(
    painter: &egui::Painter,
    center: Pos2,
    text: &str,
    bg: Color32,
    fg: Color32,
) -> Rect {
    let galley = painter.layout_no_wrap(text.to_owned(), theme::text_badge(), fg);
    let size = badge_size(galley.size().x);
    let rect = Rect::from_center_size(center, size);
    painter.rect_filled(
        rect,
        CornerRadius::same((metrics::BADGE_HEIGHT / 2.0) as u8),
        bg,
    );
    painter.galley(rect.center() - galley.size() / 2.0, galley, fg);
    rect
}

/// Largura do badge p/ `text` (reservar espaço antes de elidir).
pub fn badge_width(painter: &egui::Painter, text: &str) -> f32 {
    badge_size(measure_text(painter, text, theme::text_badge())).x
}

/// Badge de menção (@) no mesmo estilo do de não-lidas.
pub fn paint_mention_badge(painter: &egui::Painter, center: Pos2, p: Palette) -> Rect {
    paint_badge(painter, center, p, "@", false)
}

/// Selo verificado: estrela dentada `dialogsVerifiedIconBg` +
/// check `dialogsVerifiedIconFg` (invertido na linha ativa).
pub fn paint_verified_badge(painter: &egui::Painter, rect: Rect, p: Palette, active_row: bool) {
    let (bg, fg) = if active_row {
        (Color32::WHITE, p.selected)
    } else {
        (p.verified_bg, p.verified_fg)
    };
    let center = rect.center();
    let r = rect.width().min(rect.height()) / 2.0;
    let pts: Vec<Pos2> = (0..24)
        .map(|i| {
            let radius = if i % 2 == 0 { r } else { r * 0.88 };
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::TAU / 24.0;
            center + Vec2::new(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::convex_polygon(pts, bg, Stroke::NONE));
    Icon::Check.draw_with_stroke(painter, rect.shrink(r * 0.55), fg, 2.8);
}

/// Selo scam/fake: fonte 9 semibold, raio 2, padding (2,0)
/// (`dialogsScam*`), contorno na cor de alerta. Retorna largura.
pub fn paint_scam_badge(painter: &egui::Painter, left_center: Pos2, p: Palette, text: &str) -> f32 {
    let font = theme::semibold(9.0);
    let galley = painter.layout_no_wrap(text.to_owned(), font, p.scam_fg);
    let size = Vec2::new(galley.size().x + 4.0, 13.0);
    let rect = Rect::from_min_size(Pos2::new(left_center.x, left_center.y - size.y / 2.0), size);
    painter.rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0_f32, p.scam_fg),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.center() - galley.size() / 2.0, galley, p.scam_fg);
    size.x
}

/// Selo premium: só a estrela (sem disco), no roxo do gradiente
/// de participante; na linha ativa quem chama passa branco.
pub fn paint_premium_badge(painter: &egui::Painter, rect: Rect, p: Palette) {
    paint_premium_badge_color(painter, rect, p.peer_avatar(4).1);
}

pub fn paint_premium_badge_color(painter: &egui::Painter, rect: Rect, color: Color32) {
    Icon::Premium.draw(painter, rect, color);
}

/// Ponto online ⌀10 com anel 2 da cor do fundo, no canto inferior
/// direito do avatar. `t` = progresso do fade 150ms.
pub fn paint_online_dot(painter: &egui::Painter, avatar: Rect, p: Palette, ring: Color32, t: f32) {
    if t <= 0.0 {
        return;
    }
    let center = Pos2::new(avatar.right() - 5.0, avatar.bottom() - 5.0);
    let r = 5.0 * t.clamp(0.0, 1.0);
    painter.circle_filled(center, r + 2.0, ring);
    painter.circle_filled(center, r, p.online);
}

// ------------------------------------------------------------- send state

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendState {
    Sending,
    Sent,
    Read,
}

/// Checks/relógio de envio (~14×10, espaço reservado 24).
/// Cor: quem chama passa `historyOutIconFg`/`dialogsSentIconFg`
/// ou `historySendingOutIconFg` p/ o relógio.
pub fn paint_send_state(painter: &egui::Painter, rect: Rect, state: SendState, color: Color32) {
    match state {
        SendState::Sending => Icon::Clock.draw(painter, rect, color),
        SendState::Sent => Icon::Check.draw(painter, rect, color),
        SendState::Read => Icon::Checks.draw(painter, rect, color),
    }
}

/// Alpha de cada ponto do "digitando" (~400ms por ponto).
pub fn typing_dot_alpha(time_secs: f64, index: usize) -> f32 {
    let phase = (time_secs * 2.5 - index as f64 * 0.35).rem_euclid(1.0);
    (0.25 + 0.75 * (phase * std::f64::consts::TAU).sin().abs()) as f32
}

/// Três pontos animados de digitação na cor de ação.
pub fn paint_typing_dots(painter: &egui::Painter, rect: Rect, p: Palette, time_secs: f64) {
    paint_typing_dots_color(painter, rect, p.accent_text, time_secs);
}

/// Pontos de digitação animados numa cor qualquer (branco na
/// linha ativa, acento no resto).
pub fn paint_typing_dots_color(
    painter: &egui::Painter,
    rect: Rect,
    color: Color32,
    time_secs: f64,
) {
    for i in 0..3 {
        let center = Pos2::new(rect.left() + 3.0 + i as f32 * 6.0, rect.center().y);
        let a = typing_dot_alpha(time_secs, i);
        let c = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (255.0 * a) as u8);
        painter.circle_filled(center, 2.0, c);
    }
}

// ------------------------------------------------------------------- pills

/// Tamanho da pílula de data/serviço: padding (12,3,12,4),
/// semibold 13 (`msgServicePadding/Font`): fonte de 13 tem
/// altura de linha 17, logo a pílula mede 17+3+4 = 24 de altura
/// (raio 12), não 21.
pub fn pill_size(text_width: f32) -> Vec2 {
    Vec2::new(text_width + 24.0, 24.0)
}

/// Altura da pílula de serviço p/ texto que quebra em várias
/// linhas dentro de `max_width` (serviço longo: "X criou o grupo
/// …" não estoura a conversa; o oficial quebra e centra).
pub fn service_pill_height(painter: &egui::Painter, text: &str, max_width: f32) -> f32 {
    let galley = painter.layout(
        text.to_owned(),
        theme::semibold(13.0),
        Color32::WHITE,
        (max_width - 24.0).max(40.0),
    );
    galley.size().y + 7.0
}

/// Pílula centrada em `center` (`msgServiceBg/Fg` com alpha).
/// Com `max_width`, texto longo quebra em linhas centradas e a
/// pílula cresce (raio continua metade da altura de uma linha).
pub fn paint_service_pill_max(
    painter: &egui::Painter,
    center: Pos2,
    p: Palette,
    text: &str,
    max_width: f32,
) -> Rect {
    let wrap_w = if max_width.is_finite() {
        (max_width - 24.0).max(40.0)
    } else {
        f32::INFINITY
    };
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), theme::semibold(13.0), p.on_accent, wrap_w);
    job.halign = egui::Align::Center;
    let galley = painter.layout_job(job);
    // Largura real = maior linha (o galley centrado reporta a
    // largura de wrap, não a do texto).
    let text_w = galley
        .rows
        .iter()
        .map(|r| r.row.size.x)
        .fold(0.0f32, f32::max)
        .min(wrap_w);
    let size = Vec2::new(text_w + 24.0, galley.size().y + 7.0);
    let rect = Rect::from_center_size(center, size);
    painter.rect_filled(rect, CornerRadius::same(12), p.service_bg);
    // halign Center no epaint: origem do galley é o CENTRO da
    // linha (row.pos.x = -largura/2), não o canto esquerdo.
    painter.galley(
        Pos2::new(rect.center().x, rect.center().y - galley.size().y / 2.0),
        galley,
        p.on_accent,
    );
    rect
}

/// Pílula centrada em `center` (`msgServiceBg/Fg` com alpha).
pub fn paint_service_pill(painter: &egui::Painter, center: Pos2, p: Palette, text: &str) -> Rect {
    paint_service_pill_max(painter, center, p, text, f32::INFINITY)
}

/// Pílula de data (mesma métrica da de serviço).
pub fn paint_date_pill(painter: &egui::Painter, center: Pos2, p: Palette, text: &str) -> Rect {
    paint_service_pill(painter, center, p, text)
}

/// Barra "mensagens não lidas": h32, margem 8, semibold centrado
/// (`historyUnreadBarBg/Fg`).
pub fn unread_divider(ui: &mut egui::Ui, p: Palette, text: &str) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), metrics::UNREAD_BAR_HEIGHT + 16.0),
        Sense::hover(),
    );
    let bar = rect.shrink2(Vec2::new(0.0, 8.0));
    ui.painter()
        .rect_filled(bar, CornerRadius::ZERO, p.unread_bar_bg);
    ui.painter().text(
        bar.center(),
        Align2::CENTER_CENTER,
        text,
        theme::semibold(13.0),
        p.unread_bar_fg,
    );
}

/// Botão "ir ao fim": área 52×62, círculo ripple ⌀42
/// `historyToDownBg/Over/Fg`, badge de não-lidas ⌀22 no topo.
/// Aparece após 480px de scroll (quem chama decide), fade 150ms
/// via `alpha`.
pub fn scroll_to_bottom_button(
    ui: &mut egui::Ui,
    p: Palette,
    unread: Option<u32>,
    alpha: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(metrics::TO_DOWN_WIDTH, metrics::TO_DOWN_HEIGHT),
        Sense::click(),
    );
    if alpha <= 0.0 {
        return response;
    }
    let center = Pos2::new(
        rect.center().x,
        rect.top() + 15.0 + metrics::TO_DOWN_RIPPLE / 2.0,
    );
    let painter = ui.painter();
    painter.circle_filled(
        center + Vec2::new(0.0, 2.0),
        metrics::TO_DOWN_RIPPLE / 2.0,
        Color32::from_black_alpha((64.0 * alpha) as u8),
    );
    painter.circle_filled(
        center,
        metrics::TO_DOWN_RIPPLE / 2.0,
        if response.hovered() {
            p.to_down_over
        } else {
            p.to_down_bg
        },
    );
    theme::paint_ripple(
        ui,
        &response,
        Rect::from_center_size(center, Vec2::splat(metrics::TO_DOWN_RIPPLE)),
        p.to_down_ripple,
    );
    Icon::ChevronDown.draw_with_stroke(
        painter,
        Rect::from_center_size(center, Vec2::splat(20.0)),
        p.to_down_fg,
        2.2,
    );
    if let Some(n) = unread.filter(|n| *n > 0) {
        paint_badge(
            painter,
            Pos2::new(center.x, rect.top() + 11.0),
            p,
            &n.to_string(),
            false,
        );
    }
    pointer(ui, &response);
    response
}

// --------------------------------------------------------------- reactions

/// Métricas da faixa de reações: container 40, item 32,
/// emoji 26, respiro 7.
pub mod reaction_metrics {
    pub const STRIP_HEIGHT: f32 = 40.0;
    pub const ITEM: f32 = 32.0;
    pub const EMOJI: f32 = 26.0;
    pub const GAP: f32 = 7.0;
}

/// Largura da faixa p/ `n` reações.
pub fn reaction_picker_width(n: usize) -> f32 {
    if n == 0 {
        return 0.0;
    }
    n as f32 * reaction_metrics::ITEM + (n - 1) as f32 * reaction_metrics::GAP + 16.0
}

/// Contador de reação como o oficial: inteiro até 9999, depois
/// abreviado com uma casa (`12.3K`, `1.2M`).
pub fn reaction_count_label(count: u32) -> String {
    if count < 10_000 {
        count.to_string()
    } else if count < 1_000_000 {
        format!("{:.1}K", f64::from(count) / 1000.0)
    } else {
        format!("{:.1}M", f64::from(count) / 1_000_000.0)
    }
}

/// Chip de reação dentro da bolha: emoji ⌀20 + contador semibold
/// 13, h24 raio 12, padding (6,·,8). As cores dependem do lado
/// da bolha e do tema (`msgIn/OutReactionBg` e variantes
/// escolhidas): escolhido é preenchimento forte com texto
/// branco; senão, tingido sobre a bolha (claro sobre a bolha
/// escura/azul, escuro translúcido sobre a branca/verde).
pub fn reaction_chip(
    ui: &mut egui::Ui,
    p: Palette,
    emoji: &str,
    count: u32,
    chosen: bool,
    outgoing: bool,
) -> egui::Response {
    let count_label = reaction_count_label(count);
    let count_w = text_width(ui, &count_label, theme::semibold(13.0));
    let w = 6.0 + 20.0 + 4.0 + count_w + 8.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
    let painter = ui.painter();
    let hovered = response.hovered();
    let bg = match (p.dark, outgoing, chosen) {
        // Night: escolhida azul forte nos dois lados (mais clara
        // na bolha azul p/ não sumir nela).
        (true, false, true) => Color32::from_rgb(0x3f, 0x96, 0xd0),
        (true, true, true) => Color32::from_rgb(0x5a, 0xa9, 0xe6),
        (true, _, false) => {
            Color32::from_rgba_unmultiplied(255, 255, 255, if hovered { 38 } else { 24 })
        }
        // Default: escolhida acento (entrada) / verde (saída).
        (false, false, true) => p.accent,
        (false, true, true) => Color32::from_rgb(0x5d, 0xc4, 0x52),
        (false, true, false) => {
            Color32::from_rgba_unmultiplied(93, 196, 82, if hovered { 64 } else { 44 })
        }
        (false, false, false) => {
            Color32::from_rgba_unmultiplied(0, 0, 0, if hovered { 26 } else { 16 })
        }
    };
    painter.rect_filled(rect, CornerRadius::same(12), bg);
    let fg = if chosen {
        Color32::WHITE
    } else if outgoing {
        p.text_out
    } else {
        p.text
    };
    let emoji_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 6.0 + 10.0, rect.center().y),
        Vec2::splat(20.0),
    );
    if !crate::color_emoji::paint_in(ui, emoji_rect, emoji) {
        painter.text(
            emoji_rect.center(),
            Align2::CENTER_CENTER,
            emoji,
            FontId::proportional(15.0),
            fg,
        );
    }
    painter.text(
        Pos2::new(emoji_rect.right() + 4.0, rect.center().y),
        Align2::LEFT_CENTER,
        count_label,
        theme::semibold(13.0),
        fg,
    );
    pointer(ui, &response);
    response
}

/// Largura de um chip de reação (p/ medir a linha dentro da bolha).
pub fn reaction_chip_width(ui: &egui::Ui, count: u32) -> f32 {
    6.0 + 20.0 + 4.0 + text_width(ui, &reaction_count_label(count), theme::semibold(13.0)) + 8.0
}

/// Faixa seletora de reações (picker): pílula h40 `menuBg` com
/// sombra, itens 32, emoji 26, respiro 7; hover amplia o item.
/// Retorna o índice clicado.
pub fn reaction_picker_strip(ui: &mut egui::Ui, p: Palette, emojis: &[&str]) -> Option<usize> {
    let width = reaction_picker_width(emojis.len());
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(width, reaction_metrics::STRIP_HEIGHT),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(
        rect.translate(Vec2::new(0.0, 2.0)),
        CornerRadius::same(20),
        Color32::from_black_alpha(70),
    );
    painter.rect_filled(rect, CornerRadius::same(20), p.menu_bg);
    let mut clicked = None;
    for (i, emoji) in emojis.iter().enumerate() {
        let x = rect.left() + 8.0 + i as f32 * (reaction_metrics::ITEM + reaction_metrics::GAP);
        let item = Rect::from_min_size(
            Pos2::new(x, rect.center().y - reaction_metrics::ITEM / 2.0),
            Vec2::splat(reaction_metrics::ITEM),
        );
        let resp = ui.interact(item, ui.id().with(("reaction", i)), Sense::click());
        let size = if resp.hovered() {
            reaction_metrics::EMOJI * 1.15
        } else {
            reaction_metrics::EMOJI
        };
        let emoji_rect = Rect::from_center_size(item.center(), Vec2::splat(size));
        if !crate::color_emoji::paint_in(ui, emoji_rect, emoji) {
            painter.text(
                item.center(),
                Align2::CENTER_CENTER,
                *emoji,
                FontId::proportional(size),
                p.text,
            );
        }
        pointer(ui, &resp);
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

// ------------------------------------------------------------------ avatar

/// Iniciais (1ª letra das 2 primeiras palavras, maiúsculas).
pub fn initials_of(name: &str) -> String {
    name.split_whitespace()
        .filter(|w| w.chars().next().is_some_and(|c| c.is_alphanumeric()))
        .take(2)
        .filter_map(|w| w.chars().next())
        .flat_map(|c| c.to_uppercase())
        .collect()
}

#[allow(clippy::too_many_arguments)]
/// Avatar de iniciais com gradiente oficial + ponto online +
/// anel de story (gradiente roxo/azul) opcional.
pub fn paint_avatar(
    painter: &egui::Painter,
    rect: Rect,
    p: Palette,
    name: &str,
    peer_idx: usize,
    online: bool,
    story_ring: bool,
    ring_bg: Color32,
) {
    if story_ring {
        paint_story_ring(
            painter,
            rect.center(),
            rect.width().min(rect.height()) / 2.0 + 2.5,
            p,
        );
    }
    let (top, bottom) = p.peer_avatar(peer_idx);
    theme::paint_avatar_gradient(painter, rect, top, bottom);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials_of(name),
        theme::semibold(rect.width() * 0.38),
        Color32::WHITE,
    );
    if online {
        paint_online_dot(painter, rect, p, ring_bg, 1.0);
    }
}

/// Anel de história em gradiente (roxo→azul do participante 5),
/// centrado em `center` com raio `radius` e traço de 2px.
pub fn paint_story_ring(painter: &egui::Painter, center: Pos2, radius: f32, p: Palette) {
    let (top, bottom) = p.peer_avatar(4);
    for i in 0..64 {
        let a0 = i as f32 / 64.0 * std::f32::consts::TAU;
        let a1 = (i + 1) as f32 / 64.0 * std::f32::consts::TAU;
        // Gradiente diagonal: topo roxo claro, base azul.
        let t = (a0.sin() * 0.5 + 0.5).clamp(0.0, 1.0);
        painter.line_segment(
            [
                center + Vec2::new(a0.cos(), a0.sin()) * radius,
                center + Vec2::new(a1.cos(), a1.sin()) * radius,
            ],
            Stroke::new(2.0_f32, mix(top, bottom, t)),
        );
    }
}

// ---------------------------------------------------------------- progress

/// Anel de progresso (download/upload): trilho translúcido +
/// arco acento a partir do topo.
pub fn paint_progress_ring(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    fraction: f32,
    color: Color32,
) {
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(
            2.5_f32,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 70),
        ),
    );
    let frac = fraction.clamp(0.0, 1.0);
    if frac <= 0.0 {
        return;
    }
    let steps = ((frac * 64.0).ceil() as usize).max(1);
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2
                + frac * std::f32::consts::TAU * i as f32 / steps as f32;
            center + Vec2::new(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(pts, Stroke::new(2.5_f32, color)));
}

/// Barra de progresso h4: trilho `sliderBgInactive`, ativo acento.
pub fn progress_bar(ui: &mut egui::Ui, p: Palette, fraction: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), p.slider_inactive);
    let w = rect.width() * fraction.clamp(0.0, 1.0);
    if w > 0.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(w, rect.height())),
            CornerRadius::same(2),
            p.slider_active,
        );
    }
}

/// Loader radial (350ms por volta aprox.): arco girando.
pub fn paint_radial_loader(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    time_secs: f64,
    color: Color32,
) {
    let start = (time_secs / 0.35).rem_euclid(1.0) as f32 * std::f32::consts::TAU;
    let pts: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = start + i as f32 / 24.0 * std::f32::consts::TAU * 0.75;
            center + Vec2::new(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(pts, Stroke::new(2.5_f32, color)));
}

// ---------------------------------------------------------------- waveform

/// Altura da barra do waveform: nível 0..=1 → 3..=22
/// (`msgWaveform*`: barra 2, respiro 1, altura total 24).
pub fn waveform_bar_height(level: f32) -> f32 {
    3.0 + 19.0 * level.clamp(0.0, 1.0)
}

/// Waveform de voz: barras 2+1, parte tocada ativa, resto
/// inativa (`msgWaveformIn/OutActive/Inactive`).
pub fn paint_waveform(
    painter: &egui::Painter,
    rect: Rect,
    p: Palette,
    levels: &[f32],
    progress: f32,
    outgoing: bool,
) {
    let (active, inactive) = if outgoing {
        (p.wave_out_active, p.wave_out_inactive)
    } else {
        (p.wave_in_active, p.wave_in_inactive)
    };
    let max_bars = ((rect.width() + 1.0) / 3.0) as usize;
    for (i, level) in levels.iter().take(max_bars).enumerate() {
        let x = rect.left() + i as f32 * 3.0;
        let h = waveform_bar_height(*level).min(rect.height());
        let frac = if levels.is_empty() {
            0.0
        } else {
            i as f32 / levels.len() as f32
        };
        let color = if frac <= progress { active } else { inactive };
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(x, rect.center().y - h / 2.0), Vec2::new(2.0, h)),
            CornerRadius::same(1),
            color,
        );
    }
}

// ------------------------------------------------------- documento / link

/// Cartão de documento dentro da bolha: círculo ⌀44
/// `msgFileIn/OutBg` (+Over no hover) com seta/anel, nome
/// semibold 13 elidido por pixel, tamanho secundário. Sem botão
/// "Baixar": o clique no cartão inteiro baixa/abre. A largura é
/// a disponível (quem chama faz shrink-wrap com mín. 268).
pub fn document_card(
    ui: &mut egui::Ui,
    p: Palette,
    name: &str,
    size_label: &str,
    outgoing: bool,
    progress: Option<f32>,
) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 44.0), Sense::click());
    let painter = ui.painter();
    let center = Pos2::new(rect.left() + 22.0, rect.center().y);
    let bg = if outgoing {
        if response.hovered() {
            p.file_out_over
        } else {
            p.file_out_bg
        }
    } else if response.hovered() {
        p.file_in_over
    } else {
        p.file_in_bg
    };
    painter.circle_filled(center, 22.0, bg);
    let icon_fg = if outgoing && !p.dark {
        p.bubble_out // historyFileOutIconFg = msgOutBg no claro
    } else {
        Color32::WHITE
    };
    match progress {
        Some(frac) => {
            paint_progress_ring(painter, center, 17.0, frac, icon_fg);
            Icon::Close.draw(
                painter,
                Rect::from_center_size(center, Vec2::splat(14.0)),
                icon_fg,
            );
        }
        None => Icon::Download.draw(
            painter,
            Rect::from_center_size(center, Vec2::splat(24.0)),
            icon_fg,
        ),
    }
    let text_x = rect.left() + 44.0 + 11.0;
    let text_w = (rect.right() - text_x).max(0.0);
    let name_elided = elide_text(painter, name, theme::semibold(13.0), text_w);
    painter.text(
        Pos2::new(text_x, rect.center().y - 9.0),
        Align2::LEFT_CENTER,
        name_elided,
        theme::semibold(13.0),
        if outgoing { p.text_out } else { p.text },
    );
    let size_elided = elide_text(painter, size_label, theme::text_secondary(), text_w);
    painter.text(
        Pos2::new(text_x, rect.center().y + 10.0),
        Align2::LEFT_CENTER,
        size_elided,
        theme::text_secondary(),
        if outgoing {
            p.msg_date_out
        } else {
            p.msg_date_in
        },
    );
    pointer(ui, &response);
    response
}

/// Casca do link preview (`historyPagePreview`): fundo tingido
/// raio 4, barra 2 na altura exata do conteúdo, padding
/// (10,5,7,7), site em serviço semibold, título semibold,
/// descrição 13 (máx. 3 linhas), foto 72 à direita quando
/// `has_photo` (quem chama pinta a foto no rect devolvido).
/// `outgoing` tinge barra/fundo com as cores da bolha de saída.
pub fn link_preview_card_out(
    ui: &mut egui::Ui,
    p: Palette,
    site: &str,
    title: &str,
    description: &str,
    has_photo: bool,
    outgoing: bool,
) -> Option<Rect> {
    let tint = if outgoing {
        p.reply_bg_out
    } else {
        p.reply_bg_in
    };
    let bar_color = if outgoing {
        p.reply_bar_out
    } else {
        p.reply_bar_in
    };
    let service = if outgoing {
        p.service_out_fg
    } else {
        p.service_in_fg
    };
    let text_color = if outgoing { p.text_out } else { p.text };
    let mut photo_rect = None;
    let frame = egui::Frame::new()
        .fill(tint)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin {
            left: 10,
            right: 7,
            top: 5,
            bottom: 7,
        })
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let avail = ui.available_width();
                let photo_w = if has_photo { 82.0 } else { 0.0 };
                let text_w = (avail - photo_w).max(60.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.set_width(text_w);
                    if !site.is_empty() {
                        ui.label(
                            RichText::new(site)
                                .font(theme::semibold(13.0))
                                .color(service),
                        );
                    }
                    if !title.is_empty() {
                        ui.label(
                            RichText::new(title)
                                .font(theme::semibold(13.0))
                                .color(text_color),
                        );
                    }
                    if !description.is_empty() {
                        // Descrição longa elide em 3 linhas como o
                        // oficial (não empurra a bolha sem fim).
                        let desc: String = description.chars().take(220).collect();
                        ui.label(RichText::new(desc).size(13.0).color(text_color));
                    }
                });
                if has_photo {
                    ui.add_space(10.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(72.0), Sense::hover());
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(4), p.chip);
                    Icon::Image.draw(ui.painter(), rect.shrink(24.0), p.icon_fg);
                    photo_rect = Some(rect);
                }
            });
        });
    // Barra sobre a borda esquerda, na altura do bloco inteiro.
    let rect = frame.response.rect;
    ui.painter().rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(2.0, rect.height())),
        CornerRadius::same(1),
        bar_color,
    );
    photo_rect
}

/// Link preview de mensagem recebida (compatível).
pub fn link_preview_card(
    ui: &mut egui::Ui,
    p: Palette,
    site: &str,
    title: &str,
    description: &str,
    has_photo: bool,
) -> Option<Rect> {
    link_preview_card_out(ui, p, site, title, description, has_photo, false)
}

/// Cobertura de spoiler: só pontos animados na cor do texto
/// (sem véu preto — o oficial mostra a nuvem de pontos sobre a
/// bolha, com no máximo um tingido levíssimo).
pub fn paint_spoiler_cover(
    painter: &egui::Painter,
    rect: Rect,
    time_secs: f64,
    seed: u32,
    color: Color32,
) {
    painter.rect_filled(
        rect,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 14),
    );
    let clip = painter.with_clip_rect(rect);
    // Nuvem densa do oficial: grade ~6px, pontos de raio
    // variado (0.8–1.9) com jitter e alpha pulsante fora de fase.
    let step = 7.0;
    let cols = (rect.width() / step) as i32 + 1;
    let rows = (rect.height() / step) as i32 + 1;
    for row in 0..rows {
        for col in 0..cols {
            let mut h = seed
                ^ (col as u32).wrapping_mul(0x9e37_79b1)
                ^ (row as u32).wrapping_mul(0x85eb_ca6b);
            h ^= h >> 13;
            h = h.wrapping_mul(0x27d4_eb2f);
            h ^= h >> 15;
            let phase = f64::from(h % 628) / 100.0;
            let a = 0.30 + 0.70 * ((time_secs * 2.4 + phase).sin() * 0.5 + 0.5);
            let jitter_x = f32::from((h >> 8) as u8 % 5) - 2.0;
            let jitter_y = f32::from((h >> 16) as u8 % 5) - 2.0;
            let pos = Pos2::new(
                rect.left() + 3.0 + col as f32 * step + jitter_x,
                rect.top() + 3.0 + row as f32 * step + jitter_y,
            );
            let radius = 0.7 + f32::from((h >> 24) as u8 % 9) / 10.0;
            clip.circle_filled(
                pos,
                radius,
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (175.0 * a) as u8),
            );
        }
    }
}

// --------------------------------------------------------------- scrollbar

/// Rect do thumb dentro do trilho: `offset`/`visible` frações
/// 0..=1 do conteúdo, thumb mín. 20 (`defaultScrollArea`).
pub fn scrollbar_thumb_rect(track: Rect, offset: f32, visible: f32) -> Rect {
    let visible = visible.clamp(0.0, 1.0);
    let thumb_h = (track.height() * visible)
        .max(metrics::SCROLL_THUMB_MIN)
        .min(track.height());
    let max_y = track.height() - thumb_h;
    let denom = (1.0 - visible).max(f32::EPSILON);
    let y = track.top() + max_y * (offset.clamp(0.0, 1.0) / denom).clamp(0.0, 1.0);
    Rect::from_min_size(
        Pos2::new(track.left(), y),
        Vec2::new(track.width(), thumb_h),
    )
}

/// Alpha da scrollbar fina: cheia no hover/scroll, some após
/// 1000ms parado com fade 150ms (`defaultScrollArea`).
pub fn scrollbar_alpha(secs_since_scroll: f32, hovered: bool) -> f32 {
    if hovered || secs_since_scroll <= anim::SCROLL_HIDE_AFTER {
        1.0
    } else {
        (1.0 - (secs_since_scroll - anim::SCROLL_HIDE_AFTER) / anim::SCROLL_FADE).clamp(0.0, 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
/// Desenha trilho+thumb com as cores oficiais (lista:
/// `scrollBarBg/scrollBg` w10 raio 2; conversa:
/// `historyScroll*` w12 raio 3). O egui não expõe cor de thumb
/// por área, então quem quer a cor exata desenha por cima com
/// este helper (e esconde a barra stock da área).
pub fn paint_scrollbar(
    painter: &egui::Painter,
    track: Rect,
    p: Palette,
    offset: f32,
    visible: f32,
    history: bool,
    hovered: bool,
    alpha: f32,
) {
    if alpha <= 0.0 || visible >= 1.0 {
        return;
    }
    let (thumb_c, thumb_over, track_c, track_over, radius) = if history {
        (
            p.history_scroll_thumb,
            p.history_scroll_thumb_over,
            p.history_scroll_track,
            p.history_scroll_track_over,
            metrics::HISTORY_SCROLL_RADIUS as u8,
        )
    } else {
        (
            p.scroll_thumb,
            p.scroll_thumb_over,
            p.scroll_track,
            p.scroll_track_over,
            metrics::SCROLL_RADIUS as u8,
        )
    };
    let fade = |c: Color32| {
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (f32::from(c.a()) * alpha) as u8)
    };
    painter.rect_filled(
        track,
        CornerRadius::same(radius),
        fade(if hovered { track_over } else { track_c }),
    );
    let thumb = scrollbar_thumb_rect(track, offset, visible);
    painter.rect_filled(
        thumb,
        CornerRadius::same(radius),
        fade(if hovered { thumb_over } else { thumb_c }),
    );
}

/// Liga [`paint_scrollbar`] numa `ScrollArea` já desenhada com a
/// barra stock escondida (`AlwaysHidden`): trilho w10 (lista) ou
/// w12 (conversa) encostado à direita de `inner_rect`, cores e
/// alphas oficiais. `output` é o retorno do `ScrollArea::show`.
pub fn paint_scrollbar_for<R>(
    ui: &egui::Ui,
    output: &egui::scroll_area::ScrollAreaOutput<R>,
    p: Palette,
    history: bool,
) {
    let inner = output.inner_rect;
    let content_h = output.content_size.y;
    if content_h <= inner.height() + 1.0 || inner.height() <= 0.0 {
        return;
    }
    let width = if history {
        metrics::HISTORY_SCROLL_WIDTH
    } else {
        metrics::SCROLL_WIDTH
    };
    let track = Rect::from_min_max(
        Pos2::new(inner.right() - width, inner.top()),
        Pos2::new(inner.right(), inner.bottom()),
    );
    let visible = (inner.height() / content_h).clamp(0.0, 1.0);
    let offset = (output.state.offset.y / content_h).clamp(0.0, 1.0);
    let hovered = ui
        .input(|i| i.pointer.hover_pos())
        .is_some_and(|pos| track.expand(6.0).contains(pos));
    // Auto-hide oficial: cheia rolando/hover, some após 1000ms
    // parado com fade de 150ms (defaultScrollArea). O estado é por
    // área (id do Ui chamador) e só pede repaint durante o fade.
    let now = ui.input(|i| i.time);
    let state_id = ui.id().with("tg-scrollbar-state");
    let mut last_change = now;
    ui.ctx().data_mut(|data| {
        let state = data
            .get_temp_mut_or_insert_with::<(f32, f64)>(state_id, || (output.state.offset.y, now));
        if (state.0 - output.state.offset.y).abs() > 0.5 {
            *state = (output.state.offset.y, now);
        }
        last_change = state.1;
    });
    let alpha = crate::interaction::scrollbar_alpha((now - last_change) as f32, hovered);
    if alpha > 0.0 && alpha < 1.0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(30));
    }
    // Arrastar o thumb / clicar no trilho rola a área (oficial).
    // Área de pegada um pouco maior que o trilho fino.
    let grab = Rect::from_min_max(
        Pos2::new(track.left() - 4.0, track.top()),
        Pos2::new(track.right(), track.bottom()),
    );
    let resp = ui.interact(
        grab,
        ui.id().with("tg-scrollbar-drag"),
        Sense::click_and_drag(),
    );
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let thumb = scrollbar_thumb_rect(track, offset, visible);
            let travel = (track.height() - thumb.height()).max(1.0);
            let frac = ((pos.y - track.top() - thumb.height() / 2.0) / travel).clamp(0.0, 1.0);
            let max_offset = (content_h - inner.height()).max(0.0);
            let desired = frac * max_offset;
            let delta = desired - output.state.offset.y;
            if delta.abs() > 0.5 {
                ui.scroll_with_delta_animation(
                    Vec2::new(0.0, -delta),
                    egui::style::ScrollAnimation::none(),
                );
            }
        }
    }
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    paint_scrollbar(
        ui.painter(),
        track,
        p,
        offset,
        visible,
        history,
        hovered || resp.dragged(),
        if resp.dragged() { 1.0 } else { alpha },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_endpoints_and_midpoint() {
        let a = Color32::from_rgb(0, 0, 0);
        let b = Color32::from_rgb(100, 200, 255);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(50, 100, 128));
        assert_eq!(mix(a, b, 2.0), b);
    }

    #[test]
    fn toggle_knob_travels_inside_track() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(36.0, 20.0));
        let off = toggle_knob_center(rect, 0.0);
        let on = toggle_knob_center(rect, 1.0);
        assert_eq!(off, Pos2::new(10.0, 10.0));
        assert_eq!(on, Pos2::new(26.0, 10.0));
        assert_eq!(toggle_knob_center(rect, 0.5).x, 18.0);
    }

    #[test]
    fn elide_by_pixel_width_not_chars() {
        // Fonte fake: 'W' largo (10), resto estreito (2), '…' = 6.
        let measure = |t: &str| {
            t.chars()
                .map(|c| {
                    if c == 'W' {
                        10.0
                    } else if c == '…' {
                        6.0
                    } else {
                        2.0
                    }
                })
                .sum::<f32>()
        };
        assert_eq!(elide_with_measure("abc", 100.0, measure), "abc");
        assert_eq!(elide_with_measure("WWWW", 26.0, measure), "WW…");
        assert_eq!(elide_with_measure("abcdefghij", 16.0, measure), "abcde…");
        assert_eq!(
            elide_with_measure("linha1\nlinha2", 100.0, measure),
            "linha1 linha2"
        );
        assert_eq!(elide_with_measure("abc", 0.0, measure), "");
    }

    #[test]
    fn badge_and_pill_geometry() {
        assert_eq!(badge_size(0.0), Vec2::new(19.0, 19.0));
        assert_eq!(badge_size(20.0), Vec2::new(30.0, 19.0));
        assert_eq!(pill_size(50.0), Vec2::new(74.0, 24.0));
    }

    #[test]
    fn reaction_count_abbreviates_like_official() {
        assert_eq!(reaction_count_label(0), "0");
        assert_eq!(reaction_count_label(9999), "9999");
        assert_eq!(reaction_count_label(12_345), "12.3K");
        assert_eq!(reaction_count_label(1_234_567), "1.2M");
    }

    #[test]
    fn reaction_picker_metrics_40_32_26_7() {
        assert_eq!(reaction_metrics::STRIP_HEIGHT, 40.0);
        assert_eq!(reaction_metrics::ITEM, 32.0);
        assert_eq!(reaction_metrics::EMOJI, 26.0);
        assert_eq!(reaction_metrics::GAP, 7.0);
        assert_eq!(reaction_picker_width(0), 0.0);
        assert_eq!(reaction_picker_width(1), 48.0);
        assert_eq!(reaction_picker_width(7), 7.0 * 32.0 + 6.0 * 7.0 + 16.0);
    }

    #[test]
    fn slider_and_waveform_clamps() {
        assert_eq!(slider_fraction(5.0, 0.0, 10.0), 0.5);
        assert_eq!(slider_fraction(-1.0, 0.0, 10.0), 0.0);
        assert_eq!(slider_fraction(99.0, 0.0, 10.0), 1.0);
        // Geometria oficial documentada em waveform_bar_height: 3..=22.
        assert_eq!(waveform_bar_height(0.0), 3.0);
        assert_eq!(waveform_bar_height(1.0), 22.0);
        assert_eq!(waveform_bar_height(9.0), 22.0);
    }

    #[test]
    fn toast_modal_scrollbar_timing() {
        assert_eq!(toast_alpha(0.0, 2.6), 0.0);
        assert_eq!(toast_alpha(0.1, 2.6), 0.5);
        assert_eq!(toast_alpha(1.0, 2.6), 1.0);
        assert_eq!(toast_alpha(99.0, 2.6), 0.0);
        assert_eq!(modal_scale(0.0), 0.96);
        assert_eq!(modal_scale(1.0), 1.0);
        assert_eq!(scrollbar_alpha(0.5, false), 1.0);
        assert_eq!(scrollbar_alpha(99.0, false), 0.0);
        assert_eq!(scrollbar_alpha(99.0, true), 1.0);
    }

    #[test]
    fn scrollbar_thumb_min_and_travel() {
        let track = Rect::from_min_size(Pos2::ZERO, Vec2::new(12.0, 200.0));
        let top = scrollbar_thumb_rect(track, 0.0, 0.25);
        assert_eq!(top.height(), 50.0);
        assert_eq!(top.top(), 0.0);
        let bottom = scrollbar_thumb_rect(track, 0.75, 0.25);
        assert_eq!(bottom.bottom(), 200.0);
        // Conteúdo enorme: thumb respeita o mínimo 20.
        let tiny = scrollbar_thumb_rect(track, 0.0, 0.001);
        assert_eq!(tiny.height(), 20.0);
    }

    #[test]
    fn search_pill_fills_available_width() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut pill_right = 0.0;
        let mut ui_right = 0.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0))),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_width(240.0);
                ui_right = ui.max_rect().right();
                let out = search_pill(ui, theme::DARK, &mut text, "Buscar");
                pill_right = out.response.rect.right();
            });
        });
        // Campo termina na margem interna direita da pílula (12),
        // não ~40px antes como no layout antigo.
        assert!(ui_right - pill_right <= 13.0, "{ui_right} vs {pill_right}");
    }

    /// Regressão do deadlock: search_pill chamava
    /// `response.has_focus()` dentro do closure de `data_mut`
    /// (lock de escrita do Context + releitura = trava). Roda
    /// dois frames headless numa thread com timeout: se travar,
    /// o teste falha em vez de pendurar a suíte inteira.
    #[test]
    fn search_pill_does_not_deadlock() {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        std::thread::spawn(move || {
            let ctx = egui::Context::default();
            let mut text = String::from("busca");
            let mut focused_seen = false;
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0))),
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let out = search_pill(ui, theme::DARK, &mut text, "Buscar");
                        focused_seen = out.response.has_focus();
                        assert!(!out.cleared);
                    });
                });
            }
            let _ = tx.send(focused_seen);
        });
        let focused = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("search_pill travou (deadlock de lock do Context)");
        assert!(!focused);
    }

    #[test]
    fn button_colors_by_kind_and_state() {
        let p = theme::DARK;
        assert_eq!(
            button_colors(p, ButtonKind::Primary, false, false),
            (p.button_bg, p.on_accent)
        );
        assert_eq!(
            button_colors(p, ButtonKind::Primary, true, false).0,
            p.button_hover
        );
        assert_eq!(
            button_colors(p, ButtonKind::Secondary, false, false),
            (p.light_button_bg, p.light_button_fg)
        );
        assert_eq!(
            button_colors(p, ButtonKind::Danger, true, false),
            (p.attention_hover, p.danger)
        );
        assert_eq!(menu_width(100.0), 180.0);
        assert_eq!(menu_width(999.0), 300.0);
        assert_eq!(initials_of("Ana Maria Silva"), "AM");
        assert_eq!(initials_of("rust"), "R");
    }
}

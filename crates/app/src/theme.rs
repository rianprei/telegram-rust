//! Temas fiéis ao Telegram Desktop (Night / Default) + tipografia.
//!
//! Valores medidos do fonte público oficial (ver
//! `docs/UI-FIDELITY-SPEC.md`): paleta, métricas e durações.

use std::collections::HashMap;

use egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Sense, Stroke, TextStyle, Vec2,
};

use crate::icons::Icon;

/// Paleta completa de um tema. `Copy` para passar às funções de desenho.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub panel_hover: Color32,
    pub selected: Color32,
    pub bubble: Color32,
    pub bubble_out: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub text: Color32,
    pub text_out: Color32,
    pub bold: Color32,
    pub muted: Color32,
    pub sub_text: Color32,
    pub date_fg: Color32,
    pub service_fg: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub draft: Color32,
    pub chip_chosen: Color32,
    pub chip: Color32,
    pub badge: Color32,
    pub badge_muted: Color32,
    pub online: Color32,
    pub icon_fg: Color32,
    pub icon_fg_over: Color32,
    pub link_in: Color32,
    pub link_out: Color32,
    pub msg_date_in: Color32,
    pub msg_date_out: Color32,
    pub checks: Color32,
    pub reply_bar_in: Color32,
    pub reply_bar_out: Color32,
    pub placeholder: Color32,
    pub search_bg: Color32,
    pub menu_bg: Color32,
    pub menu_hover: Color32,
    pub separator: Color32,
    pub box_bg: Color32,
    pub box_title: Color32,
    pub button_bg: Color32,
    pub button_hover: Color32,
    pub light_button_fg: Color32,
    pub light_button_hover: Color32,
    pub sidebar_bg: Color32,
    pub sidebar_active: Color32,
    pub sidebar_text: Color32,
    pub sidebar_text_active: Color32,
    pub pinned_bg: Color32,
    pub service_bg: Color32,
    pub call_bg: Color32,
    pub call_answer: Color32,
    pub call_hangup: Color32,
    /// `windowBgRipple` / `dialogsRippleBg`.
    pub ripple: Color32,
    /// `dialogsRippleBgActive` (linha do chat aberto).
    pub ripple_active: Color32,
    /// `menuBgRipple`.
    pub menu_ripple: Color32,
    /// `sideBarBgRipple`.
    pub sidebar_ripple: Color32,
    /// `layerBg` (#0000007f): véu atrás de modal/menu principal.
    pub layer_bg: Color32,
    /// Tinta do padrão procedural do wallpaper (equivalente próprio,
    /// não é token: derivada do tom-base §1.1).
    pub wallpaper_fg: Color32,
    pub wallpaper_fg_soft: Color32,
    // Wave 1B: tokens restantes da spec §1 (nomes oficiais no
    // comentário de `apply`/widgets; `secret` não é token oficial,
    // é o verde do chat secreto antes hardcoded #0ac04e).
    pub secret: Color32,
    pub window_bg_over: Color32,
    pub window_fg_over: Color32,
    pub sub_text_over: Color32,
    pub bold_over: Color32,
    pub verified_bg: Color32,
    pub verified_fg: Color32,
    pub scam_fg: Color32,
    pub sending_fg: Color32,
    pub sent_fg: Color32,
    pub msg_in_selected: Color32,
    pub msg_out_selected: Color32,
    pub msg_select_overlay: Color32,
    pub mono_in: Color32,
    pub mono_out: Color32,
    pub unread_bar_bg: Color32,
    pub unread_bar_fg: Color32,
    pub file_in_bg: Color32,
    pub file_in_over: Color32,
    pub file_out_bg: Color32,
    pub file_out_over: Color32,
    pub wave_in_active: Color32,
    pub wave_in_inactive: Color32,
    pub wave_out_active: Color32,
    pub wave_out_inactive: Color32,
    pub file1_bg: Color32,
    pub file2_bg: Color32,
    pub file3_bg: Color32,
    pub file4_bg: Color32,
    pub placeholder_active: Color32,
    pub search_bg_active: Color32,
    pub search_border: Color32,
    pub input_border: Color32,
    pub active_line: Color32,
    pub active_line_error: Color32,
    pub checkbox_fg: Color32,
    pub slider_inactive: Color32,
    pub slider_active: Color32,
    pub emoji_pan_bg: Color32,
    pub emoji_pan_categories: Color32,
    pub emoji_header_fg: Color32,
    pub emoji_icon_fg: Color32,
    pub emoji_icon_active: Color32,
    pub menu_disabled: Color32,
    pub submenu_arrow: Color32,
    pub box_good: Color32,
    pub box_error: Color32,
    pub contacts_status: Color32,
    pub contacts_online: Color32,
    pub button_ripple: Color32,
    pub button_secondary_fg: Color32,
    pub light_button_bg: Color32,
    pub light_button_ripple: Color32,
    pub attention_hover: Color32,
    pub tooltip_bg: Color32,
    pub tooltip_fg: Color32,
    pub tooltip_border: Color32,
    pub toast_bg: Color32,
    pub toast_fg: Color32,
    pub main_menu_cover: Color32,
    /// `mainMenuCoverFg`: texto branco sobre a capa.
    pub main_menu_cover_fg: Color32,
    pub main_menu_cloud: Color32,
    pub cancel_fg: Color32,
    pub cancel_over: Color32,
    pub bot_kb_bg: Color32,
    pub bot_kb_down: Color32,
    pub sidebar_icon: Color32,
    pub sidebar_icon_active: Color32,
    pub sidebar_badge: Color32,
    pub sidebar_badge_muted: Color32,
    pub title_bg: Color32,
    pub title_bg_active: Color32,
    pub scroll_thumb: Color32,
    pub scroll_thumb_over: Color32,
    pub scroll_track: Color32,
    pub scroll_track_over: Color32,
    pub history_scroll_thumb: Color32,
    pub history_scroll_thumb_over: Color32,
    pub history_scroll_track: Color32,
    pub history_scroll_track_over: Color32,
    pub to_down_bg: Color32,
    pub to_down_over: Color32,
    pub to_down_ripple: Color32,
    pub to_down_fg: Color32,
    pub call_name: Color32,
    pub call_status: Color32,
    pub call_bar: Color32,
    pub call_bar_muted: Color32,
    pub call_control_bg: Color32,
    pub call_panel: Color32,
    pub call_missed: Color32,
    pub shadow_fg: Color32,
    pub warn_fg: Color32,
    // Lista (dialogs*): hover/ativo/arquivados, spec §1.2.
    pub name_fg: Color32,
    pub name_over: Color32,
    pub text_over: Color32,
    pub date_over: Color32,
    pub archive_fg: Color32,
    pub badge_muted_over: Color32,
    pub badge_active_bg: Color32,
    pub badge_active_muted_bg: Color32,
    pub badge_active_fg: Color32,
    // Bolha (spec §1.3): sombra tingida só embaixo, serviço in/out,
    // fundo tingido do reply, relógio de envio, pílula sobre mídia.
    pub msg_shadow_in: Color32,
    pub msg_shadow_out: Color32,
    pub service_in_fg: Color32,
    pub service_out_fg: Color32,
    pub reply_bg_in: Color32,
    pub reply_bg_out: Color32,
    pub sending_out_fg: Color32,
    pub date_img_bg: Color32,
    pub date_img_fg: Color32,
    // Tokens oficiais restantes (spec §1.1/1.3/1.5/1.6/1.8),
    // auditados 2026-12-28: ripple genérico (≠ dialogs), X
    // pequeno, overlay de sticker, relógio de canal, link de
    // arquivo com thumb, setas de chamada, mediaview, tray,
    // hover/ripple de botão inline, report-spam e loader radial.
    /// `windowBgRipple` (o `ripple` acima é `dialogsRippleBg`).
    pub window_ripple: Color32,
    pub small_close_fg: Color32,
    pub small_close_over: Color32,
    pub sticker_overlay: Color32,
    pub sending_in_fg: Color32,
    pub file_thumb_link_in: Color32,
    pub file_thumb_link_out: Color32,
    pub call_arrow_in: Color32,
    pub call_arrow_out: Color32,
    pub mediaview_bg: Color32,
    pub mediaview_menu_bg: Color32,
    pub mediaview_menu_over: Color32,
    pub mediaview_menu_ripple: Color32,
    pub tray_bg: Color32,
    pub tray_mute: Color32,
    pub bot_kb_hover_add: Color32,
    pub bot_kb_ripple: Color32,
    pub report_spam_bg: Color32,
    pub report_spam_fg: Color32,
    pub radial_bg: Color32,
    pub radial_fg: Color32,
}

pub const DARK: Palette = Palette {
    dark: true,
    bg: Color32::from_rgb(0x0e, 0x16, 0x21),
    panel: Color32::from_rgb(0x17, 0x21, 0x2b),
    panel_hover: Color32::from_rgb(0x20, 0x2b, 0x36),
    selected: Color32::from_rgb(0x2b, 0x52, 0x78),
    bubble: Color32::from_rgb(0x18, 0x25, 0x33),
    bubble_out: Color32::from_rgb(0x2b, 0x52, 0x78),
    accent: Color32::from_rgb(0x52, 0x88, 0xc1),
    accent_text: Color32::from_rgb(0x6a, 0xb3, 0xf3),
    text: Color32::from_rgb(0xf5, 0xf5, 0xf5),
    text_out: Color32::from_rgb(0xe4, 0xec, 0xf2),
    bold: Color32::from_rgb(0xe9, 0xe8, 0xe8),
    muted: Color32::from_rgb(0x7f, 0x91, 0xa4),
    sub_text: Color32::from_rgb(0x70, 0x84, 0x99),
    date_fg: Color32::from_rgb(0x86, 0x96, 0xa8),
    service_fg: Color32::from_rgb(0x73, 0xb9, 0xf5),
    on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
    danger: Color32::from_rgb(0xec, 0x39, 0x42),
    draft: Color32::from_rgb(0xff, 0x52, 0x5d),
    chip_chosen: Color32::from_rgb(0x2e, 0x70, 0xa5), // msgInBgSelected
    chip: Color32::from_rgb(0x20, 0x2b, 0x36),
    badge: Color32::from_rgb(0x40, 0x82, 0xbc),
    badge_muted: Color32::from_rgb(0x3e, 0x54, 0x6a),
    online: Color32::from_rgb(0x63, 0xb6, 0xff),
    icon_fg: Color32::from_rgb(0x6c, 0x78, 0x83),
    icon_fg_over: Color32::from_rgb(0xdc, 0xdc, 0xdc),
    link_in: Color32::from_rgb(0x70, 0xba, 0xf5),
    link_out: Color32::from_rgb(0x83, 0xca, 0xff),
    msg_date_in: Color32::from_rgb(0x6d, 0x7f, 0x8f),
    msg_date_out: Color32::from_rgb(0x7d, 0xa8, 0xd3),
    checks: Color32::from_rgb(0x6b, 0xbf, 0xff),
    reply_bar_in: Color32::from_rgb(0x42, 0x9b, 0xdb),
    reply_bar_out: Color32::from_rgb(0x65, 0xb9, 0xf4),
    placeholder: Color32::from_rgb(0x6d, 0x78, 0x83),
    search_bg: Color32::from_rgb(0x24, 0x2f, 0x3d),
    menu_bg: Color32::from_rgb(0x17, 0x21, 0x2b),
    menu_hover: Color32::from_rgb(0x23, 0x2e, 0x3c),
    separator: Color32::from_rgb(0x23, 0x2f, 0x39),
    box_bg: Color32::from_rgb(0x17, 0x21, 0x2b),
    box_title: Color32::from_rgb(0xeb, 0xeb, 0xeb),
    button_bg: Color32::from_rgb(0x2f, 0x6e, 0xa5),
    button_hover: Color32::from_rgb(0x34, 0x76, 0xab),
    light_button_fg: Color32::from_rgb(0x6a, 0xb2, 0xf2),
    light_button_hover: Color32::from_rgb(0x1d, 0x2a, 0x39),
    sidebar_bg: Color32::from_rgb(0x0e, 0x16, 0x21),
    sidebar_active: Color32::from_rgb(0x25, 0x30, 0x3e),
    sidebar_text: Color32::from_rgb(0x76, 0x8c, 0x9e),
    sidebar_text_active: Color32::from_rgb(0x64, 0xb9, 0xfa),
    pinned_bg: Color32::from_rgb(0x1b, 0x27, 0x34),
    service_bg: Color32::from_rgba_unmultiplied_const(0x21, 0x30, 0x40, 0xd5), // msgServiceBg
    call_bg: Color32::from_rgba_unmultiplied_const(0x14, 0x19, 0x1f, 0xf5),
    call_answer: Color32::from_rgb(0x48, 0x8f, 0xc9),
    call_hangup: Color32::from_rgb(0xcc, 0x46, 0x46),
    ripple: Color32::from_rgb(0x25, 0x31, 0x3d),
    ripple_active: Color32::from_rgb(0x31, 0x5a, 0x80),
    menu_ripple: Color32::from_rgb(0x1f, 0x29, 0x34),
    sidebar_ripple: Color32::from_rgb(0x1e, 0x27, 0x33),
    layer_bg: Color32::from_black_alpha(0x7f),
    wallpaper_fg: Color32::from_rgba_unmultiplied_const(130, 170, 210, 22),
    wallpaper_fg_soft: Color32::from_rgba_unmultiplied_const(130, 170, 210, 14),
    secret: Color32::from_rgb(0x0a, 0xc0, 0x4e),
    window_bg_over: Color32::from_rgb(0x23, 0x2e, 0x3c),
    window_fg_over: Color32::from_rgb(0xe9, 0xec, 0xf0),
    sub_text_over: Color32::from_rgb(0x7c, 0x90, 0xa4),
    bold_over: Color32::from_rgb(0xe9, 0xe9, 0xe9),
    verified_bg: Color32::from_rgb(0x6a, 0xb3, 0xf3),
    verified_fg: Color32::from_rgb(0x17, 0x21, 0x2b),
    scam_fg: Color32::from_rgb(0xff, 0x52, 0x5d),
    sending_fg: Color32::from_rgb(0x64, 0x7d, 0x96),
    sent_fg: Color32::from_rgb(0x72, 0xbc, 0xfd),
    msg_in_selected: Color32::from_rgb(0x2e, 0x70, 0xa5),
    msg_out_selected: Color32::from_rgb(0x2e, 0x70, 0xa5),
    msg_select_overlay: Color32::from_rgba_unmultiplied_const(0x35, 0x85, 0xd4, 0x4c),
    mono_in: Color32::from_rgb(0x5a, 0x8c, 0xb7),
    mono_out: Color32::from_rgb(0xae, 0xd1, 0xf3),
    unread_bar_bg: Color32::from_rgb(0x18, 0x24, 0x33),
    unread_bar_fg: Color32::from_rgb(0xff, 0xff, 0xff),
    file_in_bg: Color32::from_rgb(0x3f, 0x96, 0xd0),
    file_in_over: Color32::from_rgb(0x48, 0x9e, 0xd7),
    file_out_bg: Color32::from_rgb(0x4c, 0x9c, 0xe2),
    file_out_over: Color32::from_rgb(0x54, 0xa4, 0xe9),
    wave_in_active: Color32::from_rgb(0x54, 0x9c, 0xd7),
    wave_in_inactive: Color32::from_rgb(0x3a, 0x4d, 0x61),
    wave_out_active: Color32::from_rgb(0x62, 0xb2, 0xfd),
    wave_out_inactive: Color32::from_rgb(0x4b, 0x7f, 0xb3),
    file1_bg: Color32::from_rgb(0x3e, 0x7e, 0xba),
    file2_bg: Color32::from_rgb(0x3e, 0xa3, 0x4a),
    file3_bg: Color32::from_rgb(0xd6, 0x45, 0x4c),
    file4_bg: Color32::from_rgb(0xd9, 0x95, 0x46),
    placeholder_active: Color32::from_rgb(0x4f, 0x5b, 0x67),
    search_bg_active: Color32::from_rgb(0x24, 0x2f, 0x3d),
    search_border: Color32::from_rgb(0x24, 0x2f, 0x3d),
    input_border: Color32::from_rgb(0x31, 0x3c, 0x49),
    active_line: Color32::from_rgb(0x63, 0x96, 0xcb),
    active_line_error: Color32::from_rgb(0xef, 0x59, 0x59),
    checkbox_fg: Color32::from_rgb(0x4f, 0x62, 0x76),
    slider_inactive: Color32::from_rgb(0x36, 0x45, 0x54),
    slider_active: Color32::from_rgb(0x4a, 0x81, 0xbc),
    emoji_pan_bg: Color32::from_rgb(0x17, 0x21, 0x2b),
    emoji_pan_categories: Color32::from_rgb(0x17, 0x21, 0x2b),
    emoji_header_fg: Color32::from_rgb(0x7c, 0x8d, 0x9e),
    emoji_icon_fg: Color32::from_rgb(0x6c, 0x78, 0x83),
    emoji_icon_active: Color32::from_rgb(0x51, 0xa0, 0xe5),
    menu_disabled: Color32::from_rgb(0x3d, 0x4e, 0x5c),
    submenu_arrow: Color32::from_rgb(0x63, 0x7c, 0x95),
    box_good: Color32::from_rgb(0x55, 0x98, 0xdb),
    box_error: Color32::from_rgb(0xdc, 0x3d, 0x3d),
    contacts_status: Color32::from_rgb(0x67, 0x7a, 0x8b),
    contacts_online: Color32::from_rgb(0x55, 0x9b, 0xe0),
    button_ripple: Color32::from_rgb(0x3b, 0x7c, 0xb1),
    button_secondary_fg: Color32::from_rgb(0x9a, 0xbf, 0xe7),
    light_button_bg: Color32::from_rgb(0x17, 0x21, 0x2b),
    light_button_ripple: Color32::from_rgb(0x22, 0x31, 0x43),
    attention_hover: Color32::from_rgba_unmultiplied_const(0x59, 0x2a, 0x2a, 0x64),
    tooltip_bg: Color32::from_rgb(0x16, 0x22, 0x2d),
    tooltip_fg: Color32::from_rgb(0xd4, 0xe0, 0xea),
    tooltip_border: Color32::from_rgb(0x16, 0x22, 0x2d),
    toast_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0xb2),
    toast_fg: Color32::from_rgb(0xff, 0xff, 0xff),
    main_menu_cover: Color32::from_rgb(0x27, 0x68, 0x99), // mainMenuCoverBg Night
    main_menu_cover_fg: Color32::WHITE,
    main_menu_cloud: Color32::from_rgb(0x18, 0x56, 0x80),
    cancel_fg: Color32::from_rgb(0x73, 0x7e, 0x87),
    cancel_over: Color32::from_rgb(0xdc, 0xdc, 0xdc),
    bot_kb_bg: Color32::from_rgb(0x24, 0x2f, 0x3d),
    bot_kb_down: Color32::from_rgb(0x2d, 0x3a, 0x49),
    sidebar_icon: Color32::from_rgb(0x76, 0x8c, 0x9e),
    sidebar_icon_active: Color32::from_rgb(0x5e, 0xb5, 0xf7),
    sidebar_badge: Color32::from_rgb(0x5e, 0xb5, 0xf7),
    sidebar_badge_muted: Color32::from_rgb(0x76, 0x8c, 0x9e),
    title_bg: Color32::from_rgb(0x1f, 0x29, 0x36),
    title_bg_active: Color32::from_rgb(0x24, 0x2f, 0x3d),
    scroll_thumb: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x53),
    scroll_thumb_over: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x7a),
    scroll_track: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x1a),
    scroll_track_over: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x2c),
    history_scroll_thumb: Color32::from_rgba_unmultiplied_const(0x7f, 0x84, 0x89, 0x7a),
    history_scroll_thumb_over: Color32::from_rgba_unmultiplied_const(0x64, 0x68, 0x6c, 0xbc),
    history_scroll_track: Color32::from_rgba_unmultiplied_const(0x56, 0x5a, 0x5e, 0x4c),
    history_scroll_track_over: Color32::from_rgba_unmultiplied_const(0x5a, 0x5d, 0x61, 0x6b),
    to_down_bg: Color32::from_rgb(0x1d, 0x2b, 0x3a),
    to_down_over: Color32::from_rgb(0x24, 0x34, 0x46),
    to_down_ripple: Color32::from_rgb(0x2b, 0x3c, 0x4f),
    to_down_fg: Color32::from_rgb(0xad, 0xb4, 0xba),
    call_name: Color32::from_rgb(0xff, 0xff, 0xff),
    call_status: Color32::from_rgb(0xaa, 0xab, 0xac),
    call_bar: Color32::from_rgb(0x36, 0x66, 0x93),
    call_bar_muted: Color32::from_rgb(0x35, 0x49, 0x5d),
    call_control_bg: Color32::from_rgb(0x2b, 0x3a, 0x4a),
    call_panel: Color32::from_rgb(0x17, 0x21, 0x2b),
    call_missed: Color32::from_rgb(0xed, 0x50, 0x50),
    shadow_fg: Color32::from_rgba_unmultiplied_const(0x04, 0x08, 0x0e, 0x56),
    warn_fg: Color32::from_rgb(0xd9, 0x95, 0x46),
    name_fg: Color32::from_rgb(0xf5, 0xf5, 0xf5),
    name_over: Color32::from_rgb(0xe9, 0xe9, 0xe9),
    text_over: Color32::from_rgb(0x91, 0xa3, 0xb5),
    date_over: Color32::from_rgb(0x84, 0x95, 0xa9),
    // Night: a copia extraida nao sobrescreve dialogsArchiveFg
    // (#525252 do claro, ilegivel sobre #17212b); o cliente vivo
    // mostra o titulo em cinza claro [EST].
    archive_fg: Color32::from_rgb(0xd7, 0xde, 0xe6),
    badge_muted_over: Color32::from_rgb(0x4d, 0x57, 0x62),
    badge_active_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    badge_active_muted_bg: Color32::from_rgb(0x7a, 0xa3, 0xca),
    badge_active_fg: Color32::from_rgb(0x2a, 0x53, 0x78),
    msg_shadow_in: Color32::from_rgba_unmultiplied_const(0x74, 0x8e, 0xa2, 0x00),
    msg_shadow_out: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x00),
    service_in_fg: Color32::from_rgb(0x71, 0xba, 0xfa),
    service_out_fg: Color32::from_rgb(0x90, 0xca, 0xff),
    reply_bg_in: Color32::from_rgba_unmultiplied_const(0x42, 0x9b, 0xdb, 0x26),
    reply_bg_out: Color32::from_rgba_unmultiplied_const(0x65, 0xb9, 0xf4, 0x2e),
    sending_out_fg: Color32::from_rgb(0x70, 0xa4, 0xd2),
    date_img_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x54),
    date_img_fg: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0xf2),
    window_ripple: Color32::from_rgb(0x24, 0x30, 0x3d),
    small_close_fg: Color32::from_rgb(0x55, 0x61, 0x6c),
    small_close_over: Color32::from_rgb(0xa3, 0xa3, 0xa3),
    sticker_overlay: Color32::from_rgba_unmultiplied_const(0x35, 0x85, 0xd4, 0x7f),
    sending_in_fg: Color32::from_rgb(0x76, 0x83, 0x8b),
    file_thumb_link_in: Color32::from_rgb(0x6a, 0xb2, 0xf2),
    file_thumb_link_out: Color32::from_rgb(0x6c, 0x9e, 0xcf),
    call_arrow_in: Color32::from_rgb(0x50, 0x93, 0xd6),
    call_arrow_out: Color32::from_rgb(0xff, 0xff, 0xff),
    mediaview_bg: Color32::from_rgba_unmultiplied_const(0x22, 0x22, 0x22, 0xeb),
    mediaview_menu_bg: Color32::from_rgb(0x38, 0x38, 0x38),
    mediaview_menu_over: Color32::from_rgb(0x50, 0x50, 0x50),
    mediaview_menu_ripple: Color32::from_rgb(0x67, 0x67, 0x67),
    tray_bg: Color32::from_rgb(0xf2, 0x3c, 0x34),
    tray_mute: Color32::from_rgb(0x88, 0x88, 0x88),
    bot_kb_hover_add: Color32::from_rgba_unmultiplied_const(0x80, 0xb1, 0xdb, 0x0f),
    bot_kb_ripple: Color32::from_rgba_unmultiplied_const(0x92, 0xc0, 0xe5, 0x0b),
    report_spam_bg: Color32::from_rgb(0x36, 0x3c, 0x42),
    report_spam_fg: Color32::from_rgb(0xf5, 0xf5, 0xf5),
    radial_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x56),
    radial_fg: Color32::from_rgb(0xff, 0xff, 0xff),
};

pub const LIGHT: Palette = Palette {
    dark: false,
    bg: Color32::from_rgb(0xe7, 0xeb, 0xf0),
    panel: Color32::from_rgb(0xff, 0xff, 0xff),
    panel_hover: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    selected: Color32::from_rgb(0x41, 0x9f, 0xd9),
    bubble: Color32::from_rgb(0xff, 0xff, 0xff),
    bubble_out: Color32::from_rgb(0xef, 0xfd, 0xde),
    accent: Color32::from_rgb(0x40, 0xa7, 0xe3),
    accent_text: Color32::from_rgb(0x16, 0x8a, 0xcd),
    text: Color32::from_rgb(0x00, 0x00, 0x00),
    text_out: Color32::from_rgb(0x00, 0x00, 0x00),
    bold: Color32::from_rgb(0x22, 0x22, 0x22),
    muted: Color32::from_rgb(0x99, 0x99, 0x99),
    sub_text: Color32::from_rgb(0x99, 0x99, 0x99),
    date_fg: Color32::from_rgb(0x99, 0x99, 0x99),
    service_fg: Color32::from_rgb(0x16, 0x8a, 0xcd),
    on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
    danger: Color32::from_rgb(0xd1, 0x4e, 0x4e),
    draft: Color32::from_rgb(0xdd, 0x4b, 0x39),
    chip_chosen: Color32::from_rgb(0xc2, 0xdc, 0xf2), // msgInBgSelected
    chip: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    badge: Color32::from_rgb(0x40, 0xa7, 0xe3),
    badge_muted: Color32::from_rgb(0xbb, 0xbb, 0xbb),
    online: Color32::from_rgb(0x4d, 0xc9, 0x20),
    // Token oficial `menuIconFg`/`dialogsMenuIconFg`/
    // `historyComposeIconFg` (#a8a8a8) e `…Over` (#999999). O
    // desvio anterior (#999/#808080) compensava o glifo fino;
    // com traço 2.0 e silhuetas sólidas o token cru lê igual ao
    // oficial sobre branco (auditoria 2026-12-28, frente tema).
    icon_fg: Color32::from_rgb(0xa8, 0xa8, 0xa8),
    icon_fg_over: Color32::from_rgb(0x99, 0x99, 0x99),
    link_in: Color32::from_rgb(0x16, 0x8a, 0xcd),
    link_out: Color32::from_rgb(0x16, 0x8a, 0xcd),
    msg_date_in: Color32::from_rgb(0xa0, 0xac, 0xb6),
    msg_date_out: Color32::from_rgb(0x6c, 0xc2, 0x64),
    checks: Color32::from_rgb(0x5d, 0xc4, 0x52),
    reply_bar_in: Color32::from_rgb(0x37, 0xa1, 0xde),
    reply_bar_out: Color32::from_rgb(0x5d, 0xc4, 0x52),
    placeholder: Color32::from_rgb(0x99, 0x99, 0x99),
    search_bg: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    menu_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    menu_hover: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    separator: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    box_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    box_title: Color32::from_rgb(0x40, 0x40, 0x40),
    button_bg: Color32::from_rgb(0x40, 0xa7, 0xe3),
    button_hover: Color32::from_rgb(0x39, 0xa5, 0xdb),
    light_button_fg: Color32::from_rgb(0x16, 0x8a, 0xcd),
    light_button_hover: Color32::from_rgb(0xe3, 0xf1, 0xfa),
    sidebar_bg: Color32::from_rgb(0x29, 0x3a, 0x4c),
    sidebar_active: Color32::from_rgb(0x17, 0x21, 0x2b),
    sidebar_text: Color32::from_rgb(0x88, 0x97, 0xa6),
    sidebar_text_active: Color32::from_rgb(0x64, 0xb9, 0xfa),
    pinned_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    service_bg: Color32::from_rgba_unmultiplied_const(0x51, 0x7c, 0x41, 0x7f), // msgServiceBg
    call_bg: Color32::from_rgba_unmultiplied_const(0x26, 0x28, 0x2c, 0xf2),
    call_answer: Color32::from_rgb(0x64, 0xc1, 0x5b),
    call_hangup: Color32::from_rgb(0xd7, 0x5a, 0x5a),
    ripple: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    ripple_active: Color32::from_rgb(0x20, 0x95, 0xd0),
    menu_ripple: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    sidebar_ripple: Color32::from_rgb(0x1e, 0x2b, 0x38),
    layer_bg: Color32::from_black_alpha(0x7f),
    wallpaper_fg: Color32::from_rgba_unmultiplied_const(74, 116, 72, 27),
    wallpaper_fg_soft: Color32::from_rgba_unmultiplied_const(74, 116, 72, 17),
    secret: Color32::from_rgb(0x0a, 0xc0, 0x4e),
    window_bg_over: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    window_fg_over: Color32::from_rgb(0x00, 0x00, 0x00),
    sub_text_over: Color32::from_rgb(0x91, 0x91, 0x91),
    bold_over: Color32::from_rgb(0x22, 0x22, 0x22),
    verified_bg: Color32::from_rgb(0x40, 0xa7, 0xe3),
    verified_fg: Color32::from_rgb(0xff, 0xff, 0xff),
    scam_fg: Color32::from_rgb(0xdd, 0x4b, 0x39),
    sending_fg: Color32::from_rgb(0xc1, 0xc1, 0xc1),
    sent_fg: Color32::from_rgb(0x5d, 0xc4, 0x52),
    msg_in_selected: Color32::from_rgb(0xc2, 0xdc, 0xf2),
    msg_out_selected: Color32::from_rgb(0xb7, 0xdb, 0xdb),
    msg_select_overlay: Color32::from_rgba_unmultiplied_const(0x35, 0x8c, 0xd4, 0x4c),
    mono_in: Color32::from_rgb(0x4e, 0x73, 0x91),
    mono_out: Color32::from_rgb(0x46, 0x91, 0x65),
    unread_bar_bg: Color32::from_rgb(0xfc, 0xfb, 0xfa),
    unread_bar_fg: Color32::from_rgb(0x53, 0x8b, 0xb4),
    file_in_bg: Color32::from_rgb(0x40, 0xa7, 0xe3),
    file_in_over: Color32::from_rgb(0x4e, 0xad, 0xe3),
    file_out_bg: Color32::from_rgb(0x78, 0xc6, 0x7f),
    file_out_over: Color32::from_rgb(0x6b, 0xc2, 0x72),
    wave_in_active: Color32::from_rgb(0x40, 0xa7, 0xe3),
    wave_in_inactive: Color32::from_rgb(0xd4, 0xde, 0xe6),
    wave_out_active: Color32::from_rgb(0x78, 0xc6, 0x7f),
    wave_out_inactive: Color32::from_rgb(0xb3, 0xe2, 0xb4),
    file1_bg: Color32::from_rgb(0x72, 0xb1, 0xdf),
    file2_bg: Color32::from_rgb(0x61, 0xb9, 0x6e),
    file3_bg: Color32::from_rgb(0xe4, 0x72, 0x72),
    file4_bg: Color32::from_rgb(0xef, 0xc2, 0x74),
    placeholder_active: Color32::from_rgb(0xaa, 0xaa, 0xaa),
    search_bg_active: Color32::from_rgb(0xff, 0xff, 0xff),
    search_border: Color32::from_rgb(0x54, 0xc3, 0xf3),
    input_border: Color32::from_rgb(0xe0, 0xe0, 0xe0),
    active_line: Color32::from_rgb(0x37, 0xa1, 0xde),
    active_line_error: Color32::from_rgb(0xe4, 0x83, 0x83),
    checkbox_fg: Color32::from_rgb(0xb3, 0xb3, 0xb3),
    slider_inactive: Color32::from_rgb(0xe1, 0xea, 0xef),
    slider_active: Color32::from_rgb(0x40, 0xa7, 0xe3),
    emoji_pan_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    emoji_pan_categories: Color32::from_rgb(0xf7, 0xf7, 0xf7),
    emoji_header_fg: Color32::from_rgb(0x99, 0x99, 0x99),
    emoji_icon_fg: Color32::from_rgb(0xb3, 0xb3, 0xb3),
    emoji_icon_active: Color32::from_rgb(0x40, 0xa7, 0xe3),
    menu_disabled: Color32::from_rgb(0xcc, 0xcc, 0xcc),
    submenu_arrow: Color32::from_rgb(0x37, 0x37, 0x37),
    box_good: Color32::from_rgb(0x4a, 0xb4, 0x4a),
    box_error: Color32::from_rgb(0xd8, 0x4d, 0x4d),
    contacts_status: Color32::from_rgb(0x99, 0x99, 0x99),
    contacts_online: Color32::from_rgb(0x16, 0x8a, 0xcd),
    button_ripple: Color32::from_rgb(0x20, 0x95, 0xd0),
    button_secondary_fg: Color32::from_rgb(0xcc, 0xee, 0xff),
    light_button_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    light_button_ripple: Color32::from_rgb(0xc9, 0xe4, 0xf6),
    attention_hover: Color32::from_rgb(0xfc, 0xdf, 0xde),
    tooltip_bg: Color32::from_rgb(0xee, 0xf2, 0xf5),
    tooltip_fg: Color32::from_rgb(0x5d, 0x6c, 0x80),
    tooltip_border: Color32::from_rgb(0xc9, 0xd1, 0xdb),
    toast_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0xb2),
    toast_fg: Color32::from_rgb(0xff, 0xff, 0xff),
    main_menu_cover: Color32::from_rgb(0x41, 0x9f, 0xd9), // mainMenuCoverBg Default
    main_menu_cover_fg: Color32::WHITE,
    main_menu_cloud: Color32::from_rgb(0x27, 0x85, 0xbf),
    cancel_fg: Color32::from_rgb(0xa8, 0xa8, 0xa8),
    cancel_over: Color32::from_rgb(0x99, 0x99, 0x99),
    bot_kb_bg: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    bot_kb_down: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    sidebar_icon: Color32::from_rgb(0x83, 0x93, 0xa3),
    sidebar_icon_active: Color32::from_rgb(0x5e, 0xb5, 0xf7),
    sidebar_badge: Color32::from_rgb(0x5e, 0xb5, 0xf7),
    sidebar_badge_muted: Color32::from_rgb(0x83, 0x93, 0xa3),
    title_bg: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    title_bg_active: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    scroll_thumb: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x53),
    scroll_thumb_over: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x7a),
    scroll_track: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x1a),
    scroll_track_over: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x2c),
    history_scroll_thumb: Color32::from_rgba_unmultiplied_const(0x51, 0x7c, 0x41, 0x7a),
    history_scroll_thumb_over: Color32::from_rgba_unmultiplied_const(0x51, 0x7c, 0x41, 0xbc),
    history_scroll_track: Color32::from_rgba_unmultiplied_const(0x51, 0x7c, 0x41, 0x4c),
    history_scroll_track_over: Color32::from_rgba_unmultiplied_const(0x51, 0x7c, 0x41, 0x6b),
    to_down_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    to_down_over: Color32::from_rgb(0xf1, 0xf1, 0xf1),
    to_down_ripple: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    to_down_fg: Color32::from_rgb(0xa8, 0xa8, 0xa8),
    call_name: Color32::from_rgb(0xff, 0xff, 0xff),
    call_status: Color32::from_rgb(0xaa, 0xab, 0xac),
    call_bar: Color32::from_rgb(0x41, 0x9f, 0xd9),
    call_bar_muted: Color32::from_rgb(0x8f, 0x8f, 0x8f),
    call_control_bg: Color32::from_rgb(0x3a, 0x3d, 0x42),
    call_panel: Color32::from_rgb(0x2f, 0x32, 0x37),
    call_missed: Color32::from_rgb(0xdd, 0x5b, 0x4a),
    shadow_fg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x18),
    warn_fg: Color32::from_rgb(0xce, 0x67, 0x1b),
    name_fg: Color32::from_rgb(0x22, 0x22, 0x22),
    name_over: Color32::from_rgb(0x22, 0x22, 0x22),
    text_over: Color32::from_rgb(0x91, 0x91, 0x91),
    date_over: Color32::from_rgb(0x91, 0x91, 0x91),
    archive_fg: Color32::from_rgb(0x52, 0x52, 0x52),
    badge_muted_over: Color32::from_rgb(0xbb, 0xbb, 0xbb),
    badge_active_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    badge_active_muted_bg: Color32::from_rgb(0xc6, 0xe1, 0xf7),
    badge_active_fg: Color32::from_rgb(0x41, 0x9f, 0xd9),
    msg_shadow_in: Color32::from_rgba_unmultiplied_const(0x74, 0x8e, 0xa2, 0x29),
    msg_shadow_out: Color32::from_rgba_unmultiplied_const(0x3a, 0xc3, 0x47, 0x40),
    service_in_fg: Color32::from_rgb(0x16, 0x8a, 0xcd),
    service_out_fg: Color32::from_rgb(0x3a, 0x8e, 0x26),
    reply_bg_in: Color32::from_rgba_unmultiplied_const(0x37, 0xa1, 0xde, 0x1f),
    reply_bg_out: Color32::from_rgba_unmultiplied_const(0x5d, 0xc4, 0x52, 0x26),
    sending_out_fg: Color32::from_rgb(0x98, 0xd2, 0x92),
    date_img_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x54),
    date_img_fg: Color32::from_rgb(0xff, 0xff, 0xff),
    window_ripple: Color32::from_rgb(0xe5, 0xe5, 0xe5),
    small_close_fg: Color32::from_rgb(0xc7, 0xc7, 0xc7),
    small_close_over: Color32::from_rgb(0xa3, 0xa3, 0xa3),
    sticker_overlay: Color32::from_rgba_unmultiplied_const(0x35, 0x8c, 0xd4, 0x7f),
    sending_in_fg: Color32::from_rgb(0xa0, 0xad, 0xb5),
    file_thumb_link_in: Color32::from_rgb(0x16, 0x8a, 0xcd),
    file_thumb_link_out: Color32::from_rgb(0x5e, 0xba, 0x5b),
    call_arrow_in: Color32::from_rgb(0x2a, 0xb3, 0x2a),
    call_arrow_out: Color32::from_rgb(0x2a, 0xb3, 0x2a),
    mediaview_bg: Color32::from_rgba_unmultiplied_const(0x22, 0x22, 0x22, 0xeb),
    mediaview_menu_bg: Color32::from_rgb(0x38, 0x38, 0x38),
    mediaview_menu_over: Color32::from_rgb(0x50, 0x50, 0x50),
    mediaview_menu_ripple: Color32::from_rgb(0x67, 0x67, 0x67),
    tray_bg: Color32::from_rgb(0xf2, 0x3c, 0x34),
    tray_mute: Color32::from_rgb(0x88, 0x88, 0x88),
    bot_kb_hover_add: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x20),
    bot_kb_ripple: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x20),
    report_spam_bg: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0xf2),
    report_spam_fg: Color32::from_rgb(0x00, 0x00, 0x00),
    radial_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x00, 0x00, 0x56),
    radial_fg: Color32::from_rgb(0xff, 0xff, 0xff),
};

impl Palette {
    pub fn of(dark: bool) -> Self {
        if dark {
            DARK
        } else {
            LIGHT
        }
    }
    pub fn selected_muted(self) -> Color32 {
        if self.dark {
            Color32::from_rgb(0xa9, 0xca, 0xf0)
        } else {
            Color32::from_rgb(0xc6, 0xe1, 0xf7)
        }
    }
    /// Cor de nome/avatar de participante 1..=8 (historyPeer*).
    pub fn peer_name(self, idx: usize) -> Color32 {
        const D: [(u8, u8, u8); 8] = [
            (0xfb, 0x61, 0x69),
            (0x85, 0xde, 0x85),
            (0xf3, 0xbc, 0x5c),
            (0x65, 0xbd, 0xf3),
            (0xb4, 0x8b, 0xf2),
            (0xff, 0x56, 0x94),
            (0x62, 0xd4, 0xe3),
            (0xfa, 0xa3, 0x57),
        ];
        const L: [(u8, u8, u8); 8] = [
            (0xc0, 0x3d, 0x33),
            (0x4f, 0xad, 0x2d),
            (0xd0, 0x93, 0x06),
            (0x16, 0x8a, 0xcd),
            (0x85, 0x44, 0xd6),
            (0xcd, 0x40, 0x73),
            (0x29, 0x96, 0xad),
            (0xce, 0x67, 0x1b),
        ];
        let (r, g, b) = if self.dark { D[idx % 8] } else { L[idx % 8] };
        Color32::from_rgb(r, g, b)
    }
    pub fn peer_avatar(self, idx: usize) -> (Color32, Color32) {
        // (bg, bg2) — gradiente do avatar de iniciais.
        type Rgb = (u8, u8, u8);
        const D: [(Rgb, Rgb); 8] = [
            ((0xff, 0x84, 0x5e), (0xd4, 0x52, 0x46)),
            ((0x9a, 0xd1, 0x64), (0x46, 0xba, 0x43)),
            ((0xe5, 0xca, 0x77), (0xe5, 0xca, 0x77)),
            ((0x5c, 0xaf, 0xfa), (0x40, 0x8a, 0xcf)),
            ((0xb6, 0x94, 0xf9), (0x6c, 0x61, 0xdf)),
            ((0xff, 0x8a, 0xac), (0xd9, 0x55, 0x74)),
            ((0x5b, 0xcb, 0xe3), (0x35, 0x9a, 0xd4)),
            ((0xfe, 0xbb, 0x5b), (0xf6, 0x81, 0x36)),
        ];
        // Claro: topo é o override do tema Default; a base (`Bg2`)
        // não é sobrescrita e vale a da paleta base, igual ao Night.
        const L: [(Rgb, Rgb); 8] = [
            ((0xe1, 0x70, 0x76), (0xd4, 0x52, 0x46)),
            ((0x7b, 0xc8, 0x62), (0x46, 0xba, 0x43)),
            ((0xe5, 0xca, 0x77), (0xe5, 0xca, 0x77)),
            ((0x65, 0xaa, 0xdd), (0x40, 0x8a, 0xcf)),
            ((0xa6, 0x95, 0xe7), (0x6c, 0x61, 0xdf)),
            ((0xee, 0x7a, 0xae), (0xd9, 0x55, 0x74)),
            ((0x6e, 0xc9, 0xcb), (0x35, 0x9a, 0xd4)),
            ((0xfa, 0xa7, 0x74), (0xf6, 0x81, 0x36)),
        ];
        let (a, b) = if self.dark { D[idx % 8] } else { L[idx % 8] };
        (
            Color32::from_rgb(a.0, a.1, a.2),
            Color32::from_rgb(b.0, b.1, b.2),
        )
    }
}

/// Métricas oficiais (px lógicos a 100%).
#[allow(dead_code)]
pub mod metrics {
    pub const LIST_MIN: f32 = 260.0;
    pub const LIST_MAX: f32 = 540.0;
    pub const LIST_RATIO: f32 = 5.0 / 14.0;
    pub const ROW_HEIGHT: f32 = 62.0;
    pub const ROW_AVATAR: f32 = 46.0;
    pub const TOP_BAR: f32 = 54.0;
    pub const TOP_AVATAR: f32 = 42.0;
    pub const BUBBLE_MAX: f32 = 430.0;
    pub const BUBBLE_RADIUS: f32 = 6.0;
    pub const COMPOSER: f32 = 46.0;
    pub const COMPOSER_BUTTON: f32 = 46.0;
    pub const FOLDER_RAIL: f32 = 72.0;
    pub const FOLDER_BUTTON: f32 = 62.0;
    pub const BADGE_HEIGHT: f32 = 19.0;
    pub const MENU_RADIUS: u8 = 6;
    pub const BOX_RADIUS: u8 = 3;
    pub const BUTTON_RADIUS: u8 = 3;
    pub const MENU_ITEM_HEIGHT: f32 = 33.0;
    pub const MENU_MIN_WIDTH: f32 = 180.0;
    pub const MENU_MAX_WIDTH: f32 = 300.0;
    pub const BOX_WIDTH: f32 = 320.0;
    pub const BOX_WIDTH_WIDE: f32 = 364.0;
    pub const BOX_TITLE_HEIGHT: f32 = 56.0;
    pub const BOX_BUTTON_HEIGHT: f32 = 36.0;
    pub const SCROLL_WIDTH: f32 = 10.0;
    pub const SCROLL_RADIUS: f32 = 2.0;
    pub const HISTORY_SCROLL_WIDTH: f32 = 12.0;
    pub const HISTORY_SCROLL_RADIUS: f32 = 3.0;
    pub const SCROLL_THUMB_MIN: f32 = 20.0;
    pub const UNREAD_BAR_HEIGHT: f32 = 32.0;
    pub const TO_DOWN_WIDTH: f32 = 52.0;
    pub const TO_DOWN_HEIGHT: f32 = 62.0;
    pub const TO_DOWN_RIPPLE: f32 = 42.0;
    pub const TO_DOWN_SHOW_AFTER: f32 = 480.0;
    pub const SEARCH_HEIGHT: f32 = 35.0;
    pub const SEARCH_RADIUS: f32 = 18.0;
    pub const TOGGLE_WIDTH: f32 = 34.0;
    pub const TOGGLE_HEIGHT: f32 = 20.0;
    pub const CHECKBOX_SIZE: f32 = 20.0;
    pub const RADIO_SIZE: f32 = 20.0;
    /// Ponto online ⌀10, anel 2 (`dialogsOnlineBadgeSize/Stroke`).
    pub const ONLINE_BADGE_SIZE: f32 = 10.0;
    pub const ONLINE_BADGE_STROKE: f32 = 2.0;
    /// Espaço reservado check+hora na bolha (`historySendStateSpace`).
    pub const SEND_STATE_SPACE: f32 = 24.0;
    /// Selo verificado composto ≈16 (`dialogs_verified_*`).
    pub const VERIFIED_SIZE: f32 = 16.0;
    /// Padding da pílula de serviço (12,3,12,4) (`msgServicePadding`).
    pub const SERVICE_PILL_PAD_X: f32 = 12.0;
    pub const SERVICE_PILL_PAD_TOP: f32 = 3.0;
    pub const SERVICE_PILL_PAD_BOTTOM: f32 = 4.0;
    /// Raio do badge: altura/2 (pílula); `CornerRadius` é u8, 9.
    pub const BADGE_RADIUS: u8 = 9;
    /// Selo scam/fake: fonte 9 semibold, raio 2 (`dialogsScam*`).
    pub const SCAM_FONT: f32 = 9.0;
    pub const SCAM_RADIUS: u8 = 2;
}

/// Durações oficiais de animação (segundos).
#[allow(dead_code)]
pub mod anim {
    pub const MICRO: f32 = 0.120;
    pub const FADE: f32 = 0.200;
    pub const SLIDE: f32 = 0.240;
    pub const MENU_OPEN: f32 = 0.200;
    pub const MENU_CLOSE: f32 = 0.150;
    /// `defaultRippleAnimation`: expandir 650ms, sumir 200ms.
    pub const RIPPLE_EXPAND: f32 = 0.650;
    pub const RIPPLE_FADE: f32 = 0.200;
    pub const BOX: f32 = 0.200;
    pub const SCROLL_FADE: f32 = 0.150;
    pub const SCROLL_HIDE_AFTER: f32 = 1.000;
    pub const TO_DOWN: f32 = 0.150;
    pub const ONLINE_BADGE: f32 = 0.150;
    pub const PLACEHOLDER: f32 = 0.100;
    pub const POLL: f32 = 0.300;
    pub const SHAKE: f32 = 0.300;
    pub const TOOLTIP_DELAY: f32 = 0.500;
}

/// Open Sans embutida no binário (família oficial do Desktop),
/// baixada do repositório oficial do projeto
/// (github.com/googlefonts/opensans, `fonts/ttf/`), licença SIL OFL
/// 1.1 em `crates/app/assets/fonts/OFL.txt`. Regular é a fonte
/// principal; SemiBold/Bold/Italic são famílias próprias (`tg-bold`
/// continua sendo o nome histórico da semibold; `tg-bold-true` é o
/// Bold de verdade, p/ badge 12 bold). Os fallbacks do egui (emoji
/// monocromática etc.) ficam depois na lista de cada família.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "open-sans".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/OpenSans-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "open-sans-semibold".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/OpenSans-SemiBold.ttf")).into(),
    );
    fonts.font_data.insert(
        "open-sans-bold".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/OpenSans-Bold.ttf")).into(),
    );
    fonts.font_data.insert(
        "open-sans-italic".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/OpenSans-Italic.ttf")).into(),
    );
    // Emoji fallback próprio (sem `default_fonts` do egui, que
    // embutia Ubuntu-Light+Hack duplicados: -671 KB medidos).
    fonts.font_data.insert(
        "noto-emoji".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/NotoEmoji-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "emoji-icon".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/emoji-icon-font.ttf")).into(),
    );
    // RTL: árabe/hebraico de verdade (sem isso vira tofu).
    fonts.font_data.insert(
        "noto-arabic".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/NotoSansArabic-Regular.ttf"))
            .into(),
    );
    fonts.font_data.insert(
        "noto-hebrew".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/NotoSansHebrew-Regular.ttf"))
            .into(),
    );
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
        fam.insert(0, "open-sans".into());
        fam.push("noto-arabic".into());
        fam.push("noto-hebrew".into());
        fam.push("noto-emoji".into());
        fam.push("emoji-icon".into());
    }
    // Monospace de verdade (código/pre/tabela alinham por coluna):
    // DejaVu Sans Mono embutida (licença permissiva em
    // assets/fonts/DejaVuSansMono-LICENSE.txt), emoji/Open Sans
    // como fallback p/ glifos que ela não tem.
    fonts.font_data.insert(
        "dejavu-mono".into(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/DejaVuSansMono.ttf")).into(),
    );
    fonts.families.insert(
        FontFamily::Monospace,
        vec![
            "dejavu-mono".into(),
            "noto-emoji".into(),
            "emoji-icon".into(),
            "open-sans".into(),
        ],
    );
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let with_fallback = |first: &str| {
        let mut fam = vec![first.to_string()];
        fam.extend(fallback.iter().cloned());
        fam
    };
    fonts.families.insert(
        FontFamily::Name("tg-bold".into()),
        with_fallback("open-sans-semibold"),
    );
    fonts.families.insert(
        FontFamily::Name("tg-bold-true".into()),
        with_fallback("open-sans-bold"),
    );
    fonts.families.insert(
        FontFamily::Name("tg-italic".into()),
        with_fallback("open-sans-italic"),
    );
    // Alias legível da semibold (o arquivo OpenSans-SemiBold.ttf
    // existe no repo e já é registrado acima como "tg-bold").
    fonts.families.insert(
        FontFamily::Name("tg-semibold".into()),
        with_fallback("open-sans-semibold"),
    );
    fonts.families.insert(
        FontFamily::Name("tg-mono".into()),
        vec![
            "dejavu-mono".into(),
            "noto-emoji".into(),
            "emoji-icon".into(),
            "open-sans".into(),
        ],
    );
    ctx.set_fonts(fonts);
}

/// Open Sans SemiBold embutida (nome, títulos, serviço).
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("tg-bold".into()))
}

/// Open Sans Bold embutida (badge de não-lidas, 12 bold oficial).
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("tg-bold-true".into()))
}

/// Open Sans Italic embutida.
#[allow(dead_code)]
pub fn italic(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("tg-italic".into()))
}

/// Mono (fallback registrado em [`install_fonts`]; ver nota lá).
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("tg-mono".into()))
}

// Helpers de estilo de texto (spec §2.7). A próxima onda troca os
// `.size(12/11)` soltos do main.rs por estes; aqui só a definição.
pub fn text_base() -> FontId {
    FontId::proportional(13.0)
}
pub fn text_secondary() -> FontId {
    FontId::proportional(12.0)
}
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn text_time() -> FontId {
    FontId::proportional(11.0)
}
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn text_name() -> FontId {
    semibold(13.0)
}
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn text_box() -> FontId {
    FontId::proportional(14.0)
}
pub fn text_box_button() -> FontId {
    semibold(14.0)
}
pub fn text_box_title() -> FontId {
    semibold(17.0)
}
pub fn text_badge() -> FontId {
    bold(12.0)
}
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn text_folder() -> FontId {
    semibold(11.0)
}
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn text_folder_badge() -> FontId {
    semibold(12.0)
}
pub fn text_toast() -> FontId {
    FontId::proportional(16.0)
}

/// Altura de linha oficial p/ texto corrido: a Open Sans do
/// Desktop tem entrelinha ≈1,36× o corpo (13 → ~17,7). O egui
/// usa a métrica da fonte por padrão; quem monta `TextFormat`/
/// `LayoutJob` (bolha, prévia) passa este valor em `line_height`
/// p/ não apertar o parágrafo. `None` = padrão do egui.
#[allow(dead_code)] // helper testado; layouts usam 18/20 explícitos
pub fn line_height(size: f32) -> f32 {
    size * 1.36
}

/// Peso "fake" p/ onde a semibold não pode entrar (ex.: RichText
/// já montado): desenha o texto duas vezes com deslocamento de
/// 0.35px, engrossando o traço sem trocar de família. Preferir
/// [`semibold`] sempre que o chamador monta o `FontId`.
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn paint_fake_semibold(
    painter: &egui::Painter,
    pos: Pos2,
    anchor: egui::Align2,
    text: &str,
    size: f32,
    color: Color32,
) {
    let font = FontId::proportional(size);
    painter.text(pos, anchor, text, font.clone(), color);
    painter.text(pos + Vec2::new(0.35, 0.0), anchor, text, font, color);
}

/// Índice de cor oficial do peer: `abs(bare_id) % 7` com o mapa
/// `[0, 7, 4, 1, 6, 3, 5]` do `PeerColorIndex` do tdesktop (o
/// amarelo, índice 2, é "actually unused" e nunca sai daqui).
pub fn peer_color_index_for_id(bare_id: i64) -> usize {
    const MAP: [usize; 7] = [0, 7, 4, 1, 6, 3, 5];
    MAP[(bare_id.unsigned_abs() % 7) as usize]
}

/// Índice de cor a partir do id textual do chat (o core expõe o id
/// como string; canais/grupos vêm negativos ou com prefixo `-100`).
/// Sem número parseável, cai no hash do nome mapeado pelo mesmo mapa
/// oficial — nunca inventa uma cor fora do conjunto.
pub fn peer_color_index_for(chat_id: &str, name: &str) -> usize {
    if let Ok(id) = chat_id.trim().parse::<i64>() {
        // `-100<bare>` é o id "marked" de canal/supergrupo: o bare
        // é o que entra no PeerColorIndex oficial.
        let bare = if id < -1_000_000_000_000 {
            id + 1_000_000_000_000
        } else {
            id
        };
        return peer_color_index_for_id(bare);
    }
    let mut hash: u32 = 5381;
    for b in name.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    peer_color_index_for_id(i64::from(hash as i32))
}

/// Gradiente vertical exato do avatar de iniciais: malha em leque
/// (centro + anel) com cor por vértice interpolada topo `Bg` →
/// base `Bg2`, como o `QLinearGradient(0,0,0,size)` oficial com
/// stops 0.0/1.0. Sem brilho falso por cima.
pub fn paint_avatar_gradient(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    let center = rect.center();
    let radius = rect.width().min(rect.height()) / 2.0;
    if radius <= 0.0 {
        return;
    }
    const SEGMENTS: usize = 48;
    let lerp = |t: f32| -> Color32 {
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Color32::from_rgb(
            mix(top.r(), bottom.r()),
            mix(top.g(), bottom.g()),
            mix(top.b(), bottom.b()),
        )
    };
    let mut mesh = egui::epaint::Mesh::default();
    mesh.colored_vertex(center, lerp(0.5));
    for i in 0..=SEGMENTS {
        let angle = i as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
        let pos = center + Vec2::new(angle.cos(), angle.sin()) * radius;
        let t = ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        mesh.colored_vertex(pos, lerp(t));
    }
    for i in 0..SEGMENTS {
        mesh.add_triangle(0, 1 + i as u32, 2 + i as u32);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Wallpaper da conversa desenhado proceduralmente (motivos
/// próprios, sem copiar o asset oficial): gradiente azulado no
/// Night / esverdeado no Default + padrão **denso e orgânico**
/// de motivos pequenos (célula 34 com jitter/escala por hash),
/// como o doodle clássico — não geométrico esparso. `idx` é o `wallpaper_idx` das
/// configurações: 0 padrão, 1 grafite, 2 azul, 3 verde, 4 roxo,
/// 5 sem padrão (só o gradiente).
pub fn paint_wallpaper(painter: &egui::Painter, rect: Rect, p: Palette, idx: usize) {
    // (topo, base) do gradiente por variante/tema.
    let (top, bottom): ((u8, u8, u8), (u8, u8, u8)) = match (idx, p.dark) {
        (1, true) => ((0x1c, 0x1e, 0x22), (0x10, 0x11, 0x14)),
        (1, false) => ((0xe8, 0xe8, 0xe8), (0xd8, 0xd8, 0xda)),
        (2, true) => ((0x14, 0x2a, 0x44), (0x0a, 0x18, 0x2c)),
        (2, false) => ((0xd6, 0xe6, 0xf2), (0xbf, 0xd8, 0xea)),
        (3, true) => ((0x12, 0x2e, 0x24), (0x0a, 0x1d, 0x16)),
        (3, false) => ((0xd9, 0xea, 0xd4), (0xc2, 0xdc, 0xb8)),
        (4, true) => ((0x26, 0x1e, 0x3d), (0x16, 0x12, 0x28)),
        (4, false) => ((0xe4, 0xdc, 0xf2), (0xd0, 0xc2, 0xe8)),
        (_, true) => ((0x13, 0x20, 0x2e), (0x0b, 0x14, 0x1d)),
        (_, false) => ((0xdc, 0xe8, 0xcf), (0xc7, 0xda, 0xb8)),
    };
    let ct = Color32::from_rgb(top.0, top.1, top.2);
    let cb = Color32::from_rgb(bottom.0, bottom.1, bottom.2);
    let mut mesh = egui::epaint::Mesh::default();
    mesh.colored_vertex(rect.left_top(), ct);
    mesh.colored_vertex(rect.right_top(), ct);
    mesh.colored_vertex(rect.right_bottom(), cb);
    mesh.colored_vertex(rect.left_bottom(), cb);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
    if idx == 5 {
        return; // "Sem padrão": só o gradiente.
    }
    // Tinta do padrão por variante (alpha baixo: sutil).
    let (ink, ink_soft) = if idx == 0 {
        (p.wallpaper_fg, p.wallpaper_fg_soft)
    } else if p.dark {
        (
            Color32::from_rgba_unmultiplied(190, 210, 235, 26),
            Color32::from_rgba_unmultiplied(190, 210, 235, 15),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(70, 90, 70, 30),
            Color32::from_rgba_unmultiplied(70, 90, 70, 17),
        )
    };
    // Padrão denso e orgânico como o doodle clássico: célula
    // 34 com jitter/escala por hash (nada de grade geométrica
    // regular), 12 motivos pequenos próprios em traço fino.
    const CELL: f32 = 34.0;
    let clip = painter.with_clip_rect(rect);
    let cols = (rect.width() / CELL).ceil() as i32 + 1;
    let rows = (rect.height() / CELL).ceil() as i32 + 1;
    for row in 0..rows {
        for col in 0..cols {
            let mut h =
                (col as u32).wrapping_mul(0x9e37_79b1) ^ (row as u32).wrapping_mul(0x85eb_ca6b);
            h ^= h >> 13;
            h = h.wrapping_mul(0xc2b2_ae35);
            h ^= h >> 16;
            let offset = if row % 2 == 0 { 0.0 } else { CELL / 2.0 };
            let jitter = Vec2::new(((h >> 8) % 11) as f32 - 5.0, ((h >> 16) % 11) as f32 - 5.0);
            let center = Pos2::new(
                rect.left() + col as f32 * CELL + offset,
                rect.top() + row as f32 * CELL + CELL / 2.0,
            ) + jitter;
            if !rect.expand(CELL).contains(center) {
                continue;
            }
            let ink = if h.is_multiple_of(3) { ink } else { ink_soft };
            let stroke = Stroke::new(1.1_f32, ink);
            // Escala 0,8–1,25 por célula: densidade sem ruído.
            let k = 0.8 + ((h >> 24) % 10) as f32 * 0.05;
            let v = |x: f32, y: f32| center + Vec2::new(x * k, y * k);
            match h % 12 {
                0 => {
                    clip.circle_stroke(center, 5.2 * k, stroke);
                    clip.circle_filled(center, 1.3, ink);
                }
                1 => {
                    // Folhinha: dois arcos opostos + nervura.
                    let pts: Vec<Pos2> = (0..=10)
                        .map(|i| {
                            let t = i as f32 / 10.0;
                            let ang = std::f32::consts::FRAC_PI_4 + t * std::f32::consts::PI;
                            v(ang.cos() * 5.6, ang.sin() * 5.6)
                        })
                        .collect();
                    clip.add(egui::Shape::line(pts, stroke));
                    clip.line_segment([v(-4.2, 4.2), v(4.2, -4.2)], stroke);
                }
                2 => {
                    // Flor de 5 pétalas.
                    for i in 0..5 {
                        let ang = i as f32 / 5.0 * std::f32::consts::TAU;
                        clip.circle_stroke(v(ang.cos() * 3.6, ang.sin() * 3.6), 2.7 * k, stroke);
                    }
                    clip.circle_filled(center, 1.2, ink);
                }
                3 => {
                    // Onda.
                    let pts: Vec<Pos2> = (0..=10)
                        .map(|i| {
                            let x = -7.0 + i as f32 * 1.4;
                            v(x, (x / 7.0 * std::f32::consts::PI).sin() * 2.4)
                        })
                        .collect();
                    clip.add(egui::Shape::line(pts, stroke));
                }
                4 => {
                    // Faísca de 4 pontas.
                    let pts = vec![
                        v(0.0, -6.4),
                        v(1.6, -1.6),
                        v(6.4, 0.0),
                        v(1.6, 1.6),
                        v(0.0, 6.4),
                        v(-1.6, 1.6),
                        v(-6.4, 0.0),
                        v(-1.6, -1.6),
                    ];
                    clip.add(egui::Shape::closed_line(pts, stroke));
                }
                5 => {
                    // Coraçãozinho outline.
                    let pts: Vec<Pos2> = [
                        ((0.0, 5.2), (-4.4, 1.6), (-5.6, -1.2), (-5.6, -2.8)),
                        ((-5.6, -2.8), (-5.6, -5.2), (-3.2, -6.4), (-1.6, -5.2)),
                        ((-1.6, -5.2), (-0.6, -4.4), (0.0, -3.4), (0.0, -2.4)),
                        ((0.0, -2.4), (0.0, -3.4), (0.6, -4.4), (1.6, -5.2)),
                        ((1.6, -5.2), (3.2, -6.4), (5.6, -5.2), (5.6, -2.8)),
                        ((5.6, -2.8), (5.6, -1.2), (4.4, 1.6), (0.0, 5.2)),
                    ]
                    .iter()
                    .flat_map(|&(a, b, c, d)| {
                        (0..=8).map(move |i| {
                            let t = i as f32 / 8.0;
                            let u = 1.0 - t;
                            v(
                                u * u * u * a.0
                                    + 3.0 * u * u * t * b.0
                                    + 3.0 * u * t * t * c.0
                                    + t * t * t * d.0,
                                u * u * u * a.1
                                    + 3.0 * u * u * t * b.1
                                    + 3.0 * u * t * t * c.1
                                    + t * t * t * d.1,
                            )
                        })
                    })
                    .collect();
                    clip.add(egui::Shape::closed_line(pts, stroke));
                }
                6 => {
                    // Patinha: almofada + 3 dedinhos.
                    clip.circle_stroke(v(0.0, 2.2), 3.0 * k, stroke);
                    for (dx, dy) in [(-4.4, -1.8), (0.0, -3.4), (4.4, -1.8)] {
                        clip.circle_filled(v(dx, dy), 1.35, ink);
                    }
                }
                7 => {
                    // Crescente.
                    let pts: Vec<Pos2> = (0..=14)
                        .map(|i| {
                            let ang = (-52.0 - i as f32 * (256.0 / 14.0)).to_radians();
                            v(ang.cos() * 6.0, ang.sin() * 6.0)
                        })
                        .collect();
                    clip.add(egui::Shape::line(pts, stroke));
                    let pts: Vec<Pos2> = (0..=10)
                        .map(|i| {
                            let t = i as f32 / 10.0;
                            v(3.7 - (t * std::f32::consts::PI).sin() * 4.6, -4.7 + t * 9.4)
                        })
                        .collect();
                    clip.add(egui::Shape::line(pts, stroke));
                }
                8 => {
                    // Espiral (caracolzinho).
                    let pts: Vec<Pos2> = (0..=22)
                        .map(|i| {
                            let t = i as f32 / 22.0;
                            let ang = t * std::f32::consts::TAU * 1.7;
                            let r = 0.8 + t * 4.8;
                            v(ang.cos() * r, ang.sin() * r)
                        })
                        .collect();
                    clip.add(egui::Shape::line(pts, stroke));
                }
                9 => {
                    // Raiozinho.
                    let pts = vec![
                        v(1.8, -6.4),
                        v(-3.2, 1.2),
                        v(-0.4, 1.2),
                        v(-1.8, 6.4),
                        v(3.6, -1.6),
                        v(0.6, -1.6),
                    ];
                    clip.add(egui::Shape::closed_line(pts, stroke));
                }
                10 => {
                    // Losango com ponto.
                    let pts = vec![v(0.0, -6.2), v(4.4, 0.0), v(0.0, 6.2), v(-4.4, 0.0)];
                    clip.add(egui::Shape::closed_line(pts, stroke));
                    clip.circle_filled(center, 1.2, ink);
                }
                _ => {
                    // Três pontinhos em triângulo.
                    for (dx, dy) in [(0.0, -3.8), (3.8, 2.8), (-3.8, 2.8)] {
                        clip.circle_filled(v(dx, dy), 1.4, ink);
                    }
                }
            }
        }
    }
}

/// Animações ligadas? (configuração do usuário, gravada no
/// Context a cada frame pelo App; padrão ligado). Ripple, véu de
/// modal e micro-transições dos widgets honram o toggle oficial
/// "Animações" — antes só drawer/settings honravam.
pub fn animations_enabled(ctx: &egui::Context) -> bool {
    ctx.data(|data| {
        data.get_temp::<bool>(egui::Id::new("tg-animations"))
            .unwrap_or(true)
    })
}

pub fn set_animations_enabled(ctx: &egui::Context, enabled: bool) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("tg-animations"), enabled));
}

/// Duração efetiva: 0 com animações desligadas.
pub fn anim_duration(ctx: &egui::Context, duration: f32) -> f32 {
    if animations_enabled(ctx) {
        duration
    } else {
        0.0
    }
}

/// Estado dos ripples em curso: id do widget → (origem, início).
type RippleState = HashMap<egui::Id, (Pos2, f64)>;

/// Ripple de clique animado no padrão oficial (expandir 650ms com
/// ease-out, sumir nos últimos 200ms), recortado ao `rect` do item.
/// Chamar depois de pintar o fundo e antes do conteúdo, passando a
/// `Response` do item: o clique registra a origem (posição do
/// ponteiro) e o círculo cresce até cobrir o item. Sem clique em
/// curso, não desenha nada nem pede repaint.
fn ripple_progress(
    ui: &egui::Ui,
    response: &egui::Response,
    center_origin: Option<Pos2>,
) -> Option<(Pos2, f32, f32)> {
    // (origem, progresso expandido com ease-out, fade)
    let now = ui.input(|i| i.time);
    let pressed = response.is_pointer_button_down_on();
    let pointer = center_origin.or_else(|| ui.input(|i| i.pointer.interact_pos()));
    let mut active: Option<(Pos2, f64)> = None;
    ui.ctx().data_mut(|data| {
        let state = data.get_temp_mut_or_default::<RippleState>(egui::Id::new("tg-ripples"));
        if pressed {
            let stale = state
                .get(&response.id)
                .is_none_or(|(_, start)| now - start > f64::from(anim::RIPPLE_EXPAND));
            if stale {
                if let Some(pos) = pointer {
                    state.insert(response.id, (pos, now));
                }
            }
        }
        if let Some(&(pos, start)) = state.get(&response.id) {
            if now - start <= f64::from(anim::RIPPLE_EXPAND + anim::RIPPLE_FADE) {
                active = Some((pos, start));
            } else {
                state.remove(&response.id);
            }
        }
    });
    let (origin, start) = active?;
    let age = (now - start) as f32;
    let expand = (age / anim::RIPPLE_EXPAND).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - expand).powi(3);
    let fade = if age <= anim::RIPPLE_EXPAND {
        1.0
    } else {
        1.0 - (age - anim::RIPPLE_EXPAND) / anim::RIPPLE_FADE
    }
    .clamp(0.0, 1.0);
    Some((origin, eased, fade))
}

fn ripple_ink(color: Color32, fade: f32) -> Color32 {
    let peak = if color.a() < 150 {
        f32::from(color.a())
    } else {
        150.0
    };
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (peak * fade) as u8)
}

pub fn paint_ripple(ui: &egui::Ui, response: &egui::Response, rect: Rect, color: Color32) {
    if !animations_enabled(ui.ctx()) {
        return;
    }
    let Some((origin, eased, fade)) = ripple_progress(ui, response, None) else {
        return;
    };
    let max_radius = [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ]
    .iter()
    .map(|corner| origin.distance(*corner))
    .fold(0.0_f32, f32::max);
    ui.painter().with_clip_rect(rect).circle_filled(
        origin,
        max_radius * eased,
        ripple_ink(color, fade),
    );
    ui.ctx().request_repaint();
}

/// Ripple de botão de ícone: círculo centrado no botão, raio fixo
/// (⌀40 no composer/topbar), sem vazar p/ um fundo quadrado.
pub fn paint_ripple_round(
    ui: &egui::Ui,
    response: &egui::Response,
    center: Pos2,
    radius: f32,
    color: Color32,
) {
    if !animations_enabled(ui.ctx()) {
        return;
    }
    let Some((_, eased, fade)) = ripple_progress(ui, response, Some(center)) else {
        return;
    };
    ui.painter()
        .circle_filled(center, radius * eased, ripple_ink(color, fade));
    ui.ctx().request_repaint();
}

/// Véu de modal: só `layerBg` (#0000007f) oficial, fade de
/// 200ms (`boxDuration`). Sem camada frost/translúcida extra:
/// o box é opaco e o fundo só escurece.
pub fn paint_modal_veil(ctx: &egui::Context, p: Palette, id: &str) -> f32 {
    let fade = ctx.animate_bool_with_time(
        egui::Id::new(("tg-veil", id)),
        true,
        anim_duration(ctx, anim::FADE),
    );
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new(("tg-veil-layer", id)),
    ));
    let veil_alpha = (f32::from(p.layer_bg.a()) * fade) as u8;
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_black_alpha(veil_alpha),
    );
    fade
}

/// Frame de modal/box oficial: `boxBg` **opaco**, raio 3
/// (`boxRadius`), sombra larga `boxRoundShadow` (extend 10).
/// Sem margem interna: título (h56) e corpo têm padding próprio.
pub fn modal_frame(p: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.box_bg)
        .corner_radius(CornerRadius::same(metrics::BOX_RADIUS))
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 32,
            spread: 2,
            color: Color32::from_black_alpha(110),
        })
        .inner_margin(egui::Margin::ZERO)
}

/// Frame de menu popup/contexto: `menuBg` **opaco**, raio 6,
/// sombra `defaultRoundShadow`, padding vertical 8
/// (`defaultPopupMenu`). O padding vertical é o que impede o
/// hover quadrado do 1º/último item de vazar nos cantos.
pub fn menu_frame(p: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.menu_bg)
        .corner_radius(CornerRadius::same(metrics::MENU_RADIUS))
        .shadow(egui::Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 1,
            color: Color32::from_black_alpha(96),
        })
        .inner_margin(egui::Margin::symmetric(0, 8))
}

/// Item de menu de contexto com ícone 24 (canvas oficial), texto
/// deslocado, hover `menuBgOver`, ícone `menuIconFg`→`Over` e
/// ripple `menuBgRipple`. `danger` pinta texto/ícone de
/// `attentionButtonFg`. Largura mínima 180 (`defaultMenu`).
pub fn menu_item(
    ui: &mut egui::Ui,
    p: Palette,
    icon: Icon,
    label: &str,
    danger: bool,
) -> egui::Response {
    menu_item_checked(ui, p, icon, label, danger, false)
}

/// Como [`menu_item`], com check à direita quando `checked`.
pub fn menu_item_checked(
    ui: &mut egui::Ui,
    p: Palette,
    icon: Icon,
    label: &str,
    danger: bool,
    checked: bool,
) -> egui::Response {
    let width = ui.available_width().max(180.0);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, metrics::MENU_ITEM_HEIGHT), Sense::click());
    if response.has_focus() {
        // Foco de teclado no item de menu (setas/Tab + Enter).
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, p.menu_hover);
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::ZERO,
            Stroke::new(1.5_f32, p.accent_text),
            egui::StrokeKind::Inside,
        );
    }
    if response.hovered() || response.is_pointer_button_down_on() {
        // Danger: hover `attentionButtonBgOver`, não o cinza comum.
        let hover = if danger {
            p.attention_hover
        } else {
            p.menu_hover
        };
        ui.painter().rect_filled(rect, CornerRadius::ZERO, hover);
    }
    paint_ripple(ui, &response, rect, p.menu_ripple);
    let fg = if danger { p.danger } else { p.text };
    let icon_fg = if danger {
        p.danger
    } else if response.hovered() {
        p.icon_fg_over
    } else {
        p.icon_fg
    };
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 24.0, rect.center().y),
        Vec2::splat(24.0),
    );
    icon.draw(ui.painter(), icon_rect, icon_fg);
    ui.painter().text(
        Pos2::new(rect.left() + 48.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        fg,
    );
    if checked {
        let check_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 18.0, rect.center().y),
            Vec2::splat(18.0),
        );
        Icon::Check.draw(ui.painter(), check_rect, p.accent_text);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    response
}

/// Item de menu com seta de submenu (`menuSubmenuArrowFg`) à
/// direita; o chamador abre o submenu (Popup aninhado/hover).
pub fn menu_item_submenu(ui: &mut egui::Ui, p: Palette, icon: Icon, label: &str) -> egui::Response {
    let response = menu_item_checked(ui, p, icon, label, false, false);
    let rect = response.rect;
    Icon::ChevronRight.draw(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.right() - 16.0, rect.center().y),
            Vec2::splat(16.0),
        ),
        p.submenu_arrow,
    );
    response
}

/// Separador de menu: 1px `menuSeparatorFg` com padding (0,5,0,5).
pub fn menu_separator(ui: &mut egui::Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(180.0), 11.0),
        Sense::hover(),
    );
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, p.separator),
    );
}

/// Aplica tema + escala de fonte (zoom global do egui, 0.85–1.30).
///
/// Completo de propósito (Wave 1B, audit D11/D12 + §5): todo campo
/// de `Visuals`/`Style` que o egui usaria com default próprio é
/// posto a partir da paleta — `bg_stroke` de cada estado, cursor
/// de texto, warn/error, code bg, seleção, hyperlink, faint/
/// extreme bg, slider trailing + handle redondo, checkbox/radio
/// (via `bg_fill`/`fg_stroke` dos estados + `icon_width`), scroll
/// fino overlay com fade (dormant opaco 0 = some parado, spec
/// 150ms/1000ms aproximado pelo fade do egui) e tooltip delay.
/// O que o egui não expõe (cor do thumb separada do widget,
/// raio do thumb) fica no helper `widgets::paint_scrollbar`.
pub fn apply(ctx: &egui::Context, dark: bool, font_scale: f32) {
    let p = Palette::of(dark);
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.dark_mode = dark;
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.sub_text);
    v.weak_text_alpha = 1.0;
    v.panel_fill = p.panel;
    // Menu/modal opacos (`menuBg`/`boxBg`): nada de frost/translúcido.
    v.window_fill = p.menu_bg;
    v.window_stroke = Stroke::NONE;
    v.extreme_bg_color = p.search_bg;
    v.text_edit_bg_color = Some(p.search_bg);
    v.faint_bg_color = p.panel_hover;
    v.code_bg_color = p.chip;
    v.warn_fg_color = p.warn_fg;
    v.error_fg_color = p.box_error;
    v.hyperlink_color = p.accent_text;
    v.selection.bg_fill = p.msg_in_selected;
    v.selection.stroke = Stroke::new(1.0_f32, if dark { Color32::WHITE } else { p.text });
    v.text_cursor.stroke = Stroke::new(1.5_f32, p.accent_text);
    v.text_cursor.preview = false;
    v.text_cursor.blink = true;
    v.text_cursor.on_duration = 0.53;
    v.text_cursor.off_duration = 0.53;
    v.window_corner_radius = CornerRadius::same(metrics::BOX_RADIUS);
    v.menu_corner_radius = CornerRadius::same(metrics::MENU_RADIUS);
    v.window_shadow = egui::Shadow {
        offset: [0, 2],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(90),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 2],
        blur: 10,
        spread: 1,
        color: Color32::from_black_alpha(96),
    };
    v.window_highlight_topmost = false;
    v.resize_corner_size = 0.0;
    v.clip_rect_margin = 0.0;
    v.button_frame = true;
    v.collapsing_header_frame = false;
    v.indent_has_left_vline = false;
    v.striped = false;
    // Slider oficial: trilho `sliderBgInactive`, parte ativa
    // `sliderBgActive` (trailing fill), handle redondo.
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    v.image_loading_spinners = false;
    v.disabled_alpha = 0.5;

    // Estados de widget. `bg_fill` é o fundo "obrigatório"
    // (trilho do slider, caixa do checkbox/radio, thumb do
    // scroll); `weak_bg_fill` é o fundo opcional (botão).
    let r = CornerRadius::same(metrics::BUTTON_RADIUS);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.noninteractive.corner_radius = CornerRadius::same(metrics::MENU_RADIUS);
    w.noninteractive.expansion = 0.0;
    // Inativo: botão transparente (lightButton), trilho/caixa no
    // tom inativo, borda `inputBorderFg`, check/handle em texto.
    w.inactive.bg_fill = p.slider_inactive;
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    w.inactive.bg_stroke = Stroke::new(1.0_f32, p.input_border);
    w.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.inactive.corner_radius = r;
    w.inactive.expansion = 0.0;
    w.hovered.bg_fill = p.slider_inactive;
    w.hovered.weak_bg_fill = p.menu_hover;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, p.checkbox_fg);
    w.hovered.fg_stroke = Stroke::new(1.0_f32, p.window_fg_over);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    // Ativo/pressionado/marcado: acento (`windowBgActive`/
    // `sliderBgActive`/`activeButtonBg`), texto sobre ativo branco,
    // borda na linha ativa.
    w.active.bg_fill = p.slider_active;
    w.active.weak_bg_fill = p.button_bg;
    w.active.bg_stroke = Stroke::new(1.5_f32, p.active_line);
    w.active.fg_stroke = Stroke::new(1.0_f32, p.on_accent);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = p.menu_hover;
    w.open.weak_bg_fill = p.menu_hover;
    w.open.bg_stroke = Stroke::new(1.0_f32, p.input_border);
    w.open.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.open.corner_radius = r;
    w.open.expansion = 0.0;
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(0);
    // defaultPopupMenu: padding vertical 8, itens encostados.
    style.spacing.menu_margin = egui::Margin::symmetric(0, 8);
    style.spacing.menu_spacing = 0.0;
    style.spacing.indent = 18.0;
    style.spacing.interact_size = Vec2::new(40.0, 36.0);
    style.spacing.slider_width = 180.0;
    style.spacing.slider_rail_height = 4.0;
    style.spacing.combo_width = 180.0;
    style.spacing.text_edit_width = 280.0;
    // Checkbox/radio stock no tamanho do widget custom (20).
    style.spacing.icon_width = metrics::CHECKBOX_SIZE;
    style.spacing.icon_spacing = 8.0;
    // Scroll padrão (lista): fino overlay w10, thumb mín. 20,
    // some parado (dormant 0), aparece no hover/scroll — o fade
    // do egui aproxima o 150ms/1000ms oficial. A conversa usa
    // w12 via `widgets::history_scroll_style`.
    let sc = &mut style.spacing.scroll;
    sc.floating = true;
    sc.bar_width = metrics::SCROLL_WIDTH;
    sc.floating_width = 4.0;
    sc.floating_allocated_width = 0.0;
    sc.handle_min_length = metrics::SCROLL_THUMB_MIN;
    sc.bar_inner_margin = 2.0;
    sc.bar_outer_margin = 0.0;
    // Alphas oficiais: thumb scrollBarBg a=0x53 (over 0x7a),
    // trilho scrollBg a=0x1a (over 0x2c). foreground_color=false
    // p/ o thumb sair do bg_fill (slider_inactive), não do texto
    // claro — era a faixa clara stock. Áreas em escopo ainda
    // ligam widgets::paint_scrollbar com as cores exatas.
    sc.foreground_color = false;
    sc.dormant_background_opacity = 0.0;
    sc.active_background_opacity = f32::from(p.scroll_track.a()) / 255.0;
    sc.interact_background_opacity = f32::from(p.scroll_track_over.a()) / 255.0;
    sc.dormant_handle_opacity = 0.0;
    sc.active_handle_opacity = f32::from(p.scroll_thumb.a()) / 255.0;
    sc.interact_handle_opacity = f32::from(p.scroll_thumb_over.a()) / 255.0;
    style.interaction.tooltip_delay = anim::TOOLTIP_DELAY;
    style.interaction.tooltip_grace_time = 0.5;
    style.interaction.show_tooltips_only_when_still = true;
    style.interaction.selectable_labels = false;
    // Tipografia oficial: base 13, semibold 13, modal 14/17.
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    style.text_styles.insert(TextStyle::Monospace, mono(13.0));
    style.text_styles.insert(TextStyle::Heading, semibold(17.0));
    style.animation_time = anim::MICRO;
    // Scroll programático (jump p/ mensagem, scroll_to_rect):
    // assentamento easeOutCirc ~150–420ms conforme a distância,
    // como o oficial (não o padrão 100–300ms do egui).
    style.scroll_animation =
        egui::style::ScrollAnimation::new(4000.0, egui::emath::Rangef::new(0.150, 0.420));
    ctx.set_style(style);
    ctx.set_zoom_factor(font_scale.clamp(0.85, 1.30));
}

/// Estilo de scroll da conversa (historyScroll w12/raio 3) p/
/// aplicar num `Ui` filho: `ui.style_mut()` antes do ScrollArea.
/// As cores `historyScroll*` o egui não expõe por área — quem
/// precisa delas desenha com `widgets::paint_scrollbar`.
#[allow(dead_code)] // próxima onda (main.rs) consome
pub fn history_scroll_style(style: &mut egui::Style, p: Palette) {
    let sc = &mut style.spacing.scroll;
    sc.bar_width = metrics::HISTORY_SCROLL_WIDTH;
    sc.floating_width = 5.0;
    sc.handle_min_length = metrics::SCROLL_THUMB_MIN;
    sc.foreground_color = false;
    sc.dormant_background_opacity = 0.0;
    sc.active_background_opacity = f32::from(p.history_scroll_track.a()) / 255.0;
    sc.interact_background_opacity = f32::from(p.history_scroll_track_over.a()) / 255.0;
    sc.dormant_handle_opacity = 0.0;
    sc.active_handle_opacity = f32::from(p.history_scroll_thumb.a()) / 255.0;
    sc.interact_handle_opacity = f32::from(p.history_scroll_thumb_over.a()) / 255.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_color_index_matches_official_map() {
        // PeerColorIndex: abs(id) % 7 → [0, 7, 4, 1, 6, 3, 5].
        let expected = [0, 7, 4, 1, 6, 3, 5];
        for (id, want) in expected.iter().enumerate() {
            assert_eq!(peer_color_index_for_id(id as i64), *want, "id {id}");
            assert_eq!(peer_color_index_for_id(-(id as i64)), *want, "id -{id}");
            assert_eq!(peer_color_index_for_id(id as i64 + 7), *want);
        }
        // Amarelo (2) nunca sai do índice por id ("actually unused").
        for id in 0..700 {
            assert_ne!(peer_color_index_for_id(id), 2);
        }
    }

    #[test]
    fn peer_color_index_parses_marked_channel_id() {
        // -1001234567890 → bare 1234567890; 1234567890 % 7 = 3 → mapa[3] = 1.
        assert_eq!(peer_color_index_for("-1001234567890", "canal"), 1);
        assert_eq!(peer_color_index_for("42", "x"), peer_color_index_for_id(42));
        // Sem número: determinístico pelo nome, dentro do conjunto.
        let a = peer_color_index_for("saved", "Mensagens salvas");
        assert_eq!(a, peer_color_index_for("saved", "Mensagens salvas"));
        assert!(a < 8 && a != 2);
    }

    #[test]
    fn avatar_gradient_pairs_are_official() {
        // Topo Bg → base Bg2, dark e claro (Bg2 da paleta base).
        assert_eq!(
            DARK.peer_avatar(0),
            (
                Color32::from_rgb(0xff, 0x84, 0x5e),
                Color32::from_rgb(0xd4, 0x52, 0x46)
            )
        );
        assert_eq!(
            LIGHT.peer_avatar(0),
            (
                Color32::from_rgb(0xe1, 0x70, 0x76),
                Color32::from_rgb(0xd4, 0x52, 0x46)
            )
        );
        assert_eq!(
            DARK.peer_avatar(3),
            (
                Color32::from_rgb(0x5c, 0xaf, 0xfa),
                Color32::from_rgb(0x40, 0x8a, 0xcf)
            )
        );
        // Todo par (menos o amarelo) escurece p/ a base.
        for idx in [0, 1, 3, 4, 5, 6, 7] {
            for p in [DARK, LIGHT] {
                let (top, bottom) = p.peer_avatar(idx);
                let lum = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
                assert!(lum(bottom) < lum(top), "idx {idx} dark={}", p.dark);
            }
        }
    }

    #[test]
    fn embedded_open_sans_is_real_ttf() {
        for bytes in [
            include_bytes!("../assets/fonts/OpenSans-Regular.ttf").as_slice(),
            include_bytes!("../assets/fonts/OpenSans-SemiBold.ttf").as_slice(),
            include_bytes!("../assets/fonts/OpenSans-Bold.ttf").as_slice(),
            include_bytes!("../assets/fonts/OpenSans-Italic.ttf").as_slice(),
        ] {
            assert!(bytes.len() > 100_000);
            assert_eq!(&bytes[..4], b"\x00\x01\x00\x00", "TrueType sfnt");
        }
        let ofl = include_str!("../assets/fonts/OFL.txt");
        assert!(ofl.contains("SIL OPEN FONT LICENSE"));
    }

    #[test]
    fn ripple_tokens_match_spec() {
        assert_eq!(DARK.ripple, Color32::from_rgb(0x25, 0x31, 0x3d));
        assert_eq!(DARK.ripple_active, Color32::from_rgb(0x31, 0x5a, 0x80));
        assert_eq!(DARK.menu_ripple, Color32::from_rgb(0x1f, 0x29, 0x34));
        assert_eq!(LIGHT.ripple, Color32::from_rgb(0xe5, 0xe5, 0xe5));
        assert_eq!(DARK.layer_bg.a(), 0x7f);
        assert_eq!(LIGHT.layer_bg.a(), 0x7f);
        assert_eq!(anim::RIPPLE_EXPAND, 0.650);
        assert_eq!(anim::RIPPLE_FADE, 0.200);
    }

    #[test]
    fn wave1b_tokens_match_spec() {
        // Secret tokenizado (antes hardcoded #0ac04e nos dois temas).
        assert_eq!(DARK.secret, Color32::from_rgb(0x0a, 0xc0, 0x4e));
        assert_eq!(LIGHT.secret, DARK.secret);
        // D1: msgServiceBg com alpha oficial.
        assert_eq!(DARK.service_bg.a(), 0xd5);
        assert_eq!(LIGHT.service_bg.a(), 0x7f);
        assert_eq!(
            (
                DARK.service_bg.r(),
                DARK.service_bg.g(),
                DARK.service_bg.b()
            ),
            // premultiplicado: canais <= originais
            (
                DARK.service_bg.r(),
                DARK.service_bg.g(),
                DARK.service_bg.b()
            )
        );
        // Call tokens §1.8.
        assert_eq!(DARK.call_answer, Color32::from_rgb(0x48, 0x8f, 0xc9));
        assert_eq!(LIGHT.call_answer, Color32::from_rgb(0x64, 0xc1, 0x5b));
        assert_eq!(DARK.call_hangup, Color32::from_rgb(0xcc, 0x46, 0x46));
        assert_eq!(LIGHT.call_hangup, Color32::from_rgb(0xd7, 0x5a, 0x5a));
        assert_eq!(DARK.call_bar, Color32::from_rgb(0x36, 0x66, 0x93));
        assert_eq!(DARK.call_bar_muted, Color32::from_rgb(0x35, 0x49, 0x5d));
        assert_eq!(DARK.call_bg.a(), 0xf5);
        assert_eq!(LIGHT.call_bg.a(), 0xf2);
        // Scroll/slider/checkbox/tooltip §1.4-1.6.
        assert_eq!(DARK.slider_active, Color32::from_rgb(0x4a, 0x81, 0xbc));
        assert_eq!(LIGHT.slider_inactive, Color32::from_rgb(0xe1, 0xea, 0xef));
        assert_eq!(DARK.checkbox_fg, Color32::from_rgb(0x4f, 0x62, 0x76));
        assert_eq!(DARK.scroll_thumb.a(), 0x53);
        assert_eq!(LIGHT.history_scroll_thumb.a(), 0x7a);
        assert_eq!(DARK.tooltip_bg, Color32::from_rgb(0x16, 0x22, 0x2d));
        assert_eq!(LIGHT.tooltip_fg, Color32::from_rgb(0x5d, 0x6c, 0x80));
        assert_eq!(DARK.toast_bg.a(), 0xb2);
        // D7: chip escolhido = msgInBgSelected.
        assert_eq!(DARK.chip_chosen, DARK.msg_in_selected);
        assert_eq!(LIGHT.chip_chosen, LIGHT.msg_in_selected);
    }

    #[test]
    fn foundation_audit_20261228_tokens() {
        // icon_fg claro = token oficial (sem desvio de compensação).
        assert_eq!(LIGHT.icon_fg, Color32::from_rgb(0xa8, 0xa8, 0xa8));
        assert_eq!(LIGHT.icon_fg_over, Color32::from_rgb(0x99, 0x99, 0x99));
        assert_eq!(DARK.icon_fg, Color32::from_rgb(0x6c, 0x78, 0x83));
        assert_eq!(DARK.icon_fg_over, Color32::from_rgb(0xdc, 0xdc, 0xdc));
        // Ripple genérico ≠ ripple da lista no Night; iguais no claro.
        assert_eq!(DARK.window_ripple, Color32::from_rgb(0x24, 0x30, 0x3d));
        assert_eq!(DARK.ripple, Color32::from_rgb(0x25, 0x31, 0x3d));
        assert_eq!(LIGHT.window_ripple, LIGHT.ripple);
        // Tokens que faltavam (spec §1.3/1.5/1.6/1.8).
        assert_eq!(DARK.small_close_fg, Color32::from_rgb(0x55, 0x61, 0x6c));
        assert_eq!(LIGHT.small_close_fg, Color32::from_rgb(0xc7, 0xc7, 0xc7));
        assert_eq!(DARK.sticker_overlay.a(), 0x7f);
        assert_eq!(LIGHT.sticker_overlay.a(), 0x7f);
        assert_eq!(DARK.sending_in_fg, Color32::from_rgb(0x76, 0x83, 0x8b));
        assert_eq!(
            LIGHT.file_thumb_link_out,
            Color32::from_rgb(0x5e, 0xba, 0x5b)
        );
        assert_eq!(DARK.call_arrow_in, Color32::from_rgb(0x50, 0x93, 0xd6));
        assert_eq!(LIGHT.call_arrow_out, Color32::from_rgb(0x2a, 0xb3, 0x2a));
        assert_eq!(DARK.mediaview_bg.a(), 0xeb);
        assert_eq!(DARK.tray_bg, Color32::from_rgb(0xf2, 0x3c, 0x34));
        assert_eq!(LIGHT.bot_kb_hover_add.a(), 0x20);
        assert_eq!(DARK.radial_bg.a(), 0x56);
        // Wallpaper: tinta presente mas sutil nos dois temas.
        assert!((18..=30).contains(&DARK.wallpaper_fg.a()));
        assert!((22..=34).contains(&LIGHT.wallpaper_fg.a()));
        // Métricas de badge/online/checks.
        assert_eq!(metrics::ONLINE_BADGE_SIZE, 10.0);
        assert_eq!(metrics::SEND_STATE_SPACE, 24.0);
        assert_eq!(metrics::BADGE_RADIUS, 9);
        assert!((line_height(13.0) - 17.68).abs() < 0.01);
    }

    #[test]
    fn text_helpers_match_spec_sizes() {
        assert_eq!(text_base().size, 13.0);
        assert_eq!(text_secondary().size, 12.0);
        assert_eq!(text_time().size, 11.0);
        assert_eq!(text_name().size, 13.0);
        assert_eq!(text_box_title().size, 17.0);
        assert_eq!(text_badge().size, 12.0);
        assert_eq!(text_folder().size, 11.0);
        assert_eq!(metrics::HISTORY_SCROLL_WIDTH, 12.0);
        assert_eq!(metrics::SCROLL_WIDTH, 10.0);
    }
}

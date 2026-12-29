//! Folha de prova visual da fundação (tema/tipografia/ícones/
//! wallpaper): renderiza headless, sem janela, a grade de todos
//! os ícones e uma folha de tema claro/escuro, e grava PNGs.
//!
//! Uso: `cargo run -p telegram-rust --example fidelity_sheet -- [dir]`
//! (dir padrão: `dist/fidelity`). Rasterização própria por
//! triângulo (barycentric + atlas de fontes do egui), supersample
//! 2× via pixels-per-point.

#![allow(dead_code)]

#[path = "../src/icons.rs"]
mod icons;
#[path = "../src/theme.rs"]
mod theme;

use std::collections::HashMap;

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};
use icons::Icon;
use theme::Palette;

const PPP: f32 = 2.0;

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "dist/fidelity".to_owned());
    std::fs::create_dir_all(&dir).expect("criar dir de saída");
    let icons_png = format!("{dir}/theme-icons-grid.png");
    let theme_png = format!("{dir}/theme-sheet.png");
    render(&icons_png, 1080.0, 920.0, draw_icon_grid);
    render(&theme_png, 1080.0, 760.0, draw_theme_sheet);
    println!("{icons_png}\n{theme_png}");
}

/// Roda um frame egui headless e rasteriza as shapes em PNG.
fn render(path: &str, w: f32, h: f32, draw: fn(&egui::Context)) {
    let ctx = egui::Context::default();
    theme::install_fonts(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))),
        ..Default::default()
    };
    // Frames repetidos: o atlas de fontes cresce por deltas
    // parciais (`pos`), que precisam ser acumulados entre frames.
    let mut textures: HashMap<egui::TextureId, egui::ColorImage> = HashMap::new();
    let mut out = None;
    for _ in 0..3 {
        let frame = ctx.run(input.clone(), draw);
        for (id, delta) in &frame.textures_delta.set {
            let egui::ImageData::Color(image) = &delta.image;
            match delta.pos {
                None => {
                    textures.insert(*id, (**image).clone());
                }
                Some([ox, oy]) => {
                    if let Some(base) = textures.get_mut(id) {
                        for y in 0..image.size[1] {
                            for x in 0..image.size[0] {
                                let (bx, by) = (ox + x, oy + y);
                                if bx < base.size[0] && by < base.size[1] {
                                    base.pixels[by * base.size[0] + bx] =
                                        image.pixels[y * image.size[0] + x];
                                }
                            }
                        }
                    }
                }
            }
        }
        out = Some(frame);
    }
    let out = out.expect("frame");
    let primitives = ctx.tessellate(out.shapes, PPP);
    let (pw, ph) = ((w * PPP) as usize, (h * PPP) as usize);
    // Framebuffer RGBA premultiplicado sobre fundo opaco.
    let mut fb = vec![[0.0f32; 4]; pw * ph];
    fb.fill([0.0, 0.0, 0.0, 1.0]);
    for clipped in primitives {
        let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive else {
            continue;
        };
        let clip = clipped.clip_rect;
        for tri in mesh.indices.as_chunks::<3>().0 {
            let v: Vec<_> = tri.iter().map(|&i| mesh.vertices[i as usize]).collect();
            raster_triangle(&mut fb, pw, ph, clip, &v, textures.get(&mesh.texture_id));
        }
    }
    let mut rgba = Vec::with_capacity(pw * ph * 4);
    for px in fb {
        for c in px {
            rgba.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
    }
    let img = image::RgbaImage::from_raw(pw as u32, ph as u32, rgba).expect("framebuffer");
    img.save(path).expect("gravar PNG");
}

fn raster_triangle(
    fb: &mut [[f32; 4]],
    pw: usize,
    ph: usize,
    clip: Rect,
    v: &[egui::epaint::Vertex],
    texture: Option<&egui::ColorImage>,
) {
    let p: Vec<Pos2> = v.iter().map(|v| v.pos * PPP).collect();
    let area = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
    if area.abs() < f32::EPSILON {
        return;
    }
    let min_x = p
        .iter()
        .map(|p| p.x)
        .fold(f32::MAX, f32::min)
        .floor()
        .max(clip.left() * PPP)
        .max(0.0) as usize;
    let max_x = (p
        .iter()
        .map(|p| p.x)
        .fold(f32::MIN, f32::max)
        .ceil()
        .min(clip.right() * PPP) as usize)
        .min(pw);
    let min_y = p
        .iter()
        .map(|p| p.y)
        .fold(f32::MAX, f32::min)
        .floor()
        .max(clip.top() * PPP)
        .max(0.0) as usize;
    let max_y = (p
        .iter()
        .map(|p| p.y)
        .fold(f32::MIN, f32::max)
        .ceil()
        .min(clip.bottom() * PPP) as usize)
        .min(ph);
    for y in min_y..max_y {
        for x in min_x..max_x {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let w0 = ((p[1].x - fx) * (p[2].y - fy) - (p[1].y - fy) * (p[2].x - fx)) / area;
            let w1 = ((p[2].x - fx) * (p[0].y - fy) - (p[2].y - fy) * (p[0].x - fx)) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let ws = [w0, w1, w2];
            let mut src = [0.0f32; 4];
            for (i, vert) in v.iter().enumerate() {
                let c = vert.color;
                src[0] += ws[i] * f32::from(c.r()) / 255.0;
                src[1] += ws[i] * f32::from(c.g()) / 255.0;
                src[2] += ws[i] * f32::from(c.b()) / 255.0;
                src[3] += ws[i] * f32::from(c.a()) / 255.0;
            }
            if let Some(tex) = texture {
                let u: f32 = v.iter().zip(ws).map(|(vert, w)| vert.uv.x * w).sum();
                let vv: f32 = v.iter().zip(ws).map(|(vert, w)| vert.uv.y * w).sum();
                let tx = ((u * tex.size[0] as f32) as usize).min(tex.size[0] - 1);
                let ty = ((vv * tex.size[1] as f32) as usize).min(tex.size[1] - 1);
                let t = tex.pixels[ty * tex.size[0] + tx];
                src[0] *= f32::from(t.r()) / 255.0;
                src[1] *= f32::from(t.g()) / 255.0;
                src[2] *= f32::from(t.b()) / 255.0;
                src[3] *= f32::from(t.a()) / 255.0;
            }
            // Blend premultiplicado: src + dst*(1-src.a).
            let dst = &mut fb[y * pw + x];
            let inv = 1.0 - src[3];
            for i in 0..4 {
                dst[i] = src[i] + dst[i] * inv;
            }
        }
    }
}

/// Grade de todos os ícones: Night à esquerda, Default à direita,
/// glifo 36 (inspeção) + nome; fileira inferior em 24 (uso real).
fn draw_icon_grid(ctx: &egui::Context) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(Color32::from_rgb(0x0e, 0x16, 0x21)))
        .show(ctx, |ui| {
            let painter = ui.painter().clone();
            for (side, p) in [(0.0f32, theme::DARK), (540.0, theme::LIGHT)] {
                let panel = Rect::from_min_size(Pos2::new(side, 0.0), Vec2::new(540.0, 920.0));
                painter.rect_filled(panel, CornerRadius::ZERO, p.panel);
                painter.text(
                    Pos2::new(side + 16.0, 22.0),
                    egui::Align2::LEFT_CENTER,
                    if p.dark {
                        "Night — ícones"
                    } else {
                        "Default — ícones"
                    },
                    theme::semibold(15.0),
                    p.text,
                );
                let cols = 7usize;
                let (cell_w, cell_h) = (74.0f32, 62.0f32);
                for (i, icon) in Icon::ALL.iter().enumerate() {
                    let cx = side + 14.0 + (i % cols) as f32 * cell_w;
                    let cy = 44.0 + (i / cols) as f32 * cell_h;
                    let glyph = Rect::from_center_size(
                        Pos2::new(cx + cell_w / 2.0, cy + 20.0),
                        Vec2::splat(36.0),
                    );
                    // Destaque de hover num a cada 7 p/ ver icon_fg_over.
                    let color = if i % 7 == 3 {
                        p.icon_fg_over
                    } else {
                        p.icon_fg
                    };
                    icon.draw(&painter, glyph, color);
                    painter.text(
                        Pos2::new(cx + cell_w / 2.0, cy + 48.0),
                        egui::Align2::CENTER_CENTER,
                        icon.name(),
                        FontId::proportional(9.0),
                        p.muted,
                    );
                }
            }
        });
}

/// Folha de tema: wallpaper+bolhas, badges/checks, avatares peer,
/// escala tipográfica, menu/box/botões e swatches-chave.
fn draw_theme_sheet(ctx: &egui::Context) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(Color32::from_rgb(0x0e, 0x16, 0x21)))
        .show(ctx, |ui| {
            let painter = ui.painter().clone();
            for (side, p) in [(0.0f32, theme::DARK), (540.0, theme::LIGHT)] {
                theme_half(&painter, side, p);
            }
        });
}

fn theme_half(painter: &egui::Painter, x0: f32, p: Palette) {
    let panel = Rect::from_min_size(Pos2::new(x0, 0.0), Vec2::new(540.0, 760.0));
    painter.rect_filled(panel, CornerRadius::ZERO, p.panel);
    let mut y = 14.0f32;
    let label = |painter: &egui::Painter, y: f32, text: &str| {
        painter.text(
            Pos2::new(x0 + 16.0, y),
            egui::Align2::LEFT_CENTER,
            text,
            theme::semibold(12.0),
            p.muted,
        );
    };
    painter.text(
        Pos2::new(x0 + 16.0, y + 8.0),
        egui::Align2::LEFT_CENTER,
        if p.dark { "Night" } else { "Default" },
        theme::semibold(17.0),
        p.text,
    );
    y += 34.0;

    // Wallpaper + bolhas + pílula de serviço + checks/hora.
    label(painter, y, "wallpaper + bolhas");
    y += 10.0;
    let wall = Rect::from_min_size(Pos2::new(x0 + 16.0, y), Vec2::new(508.0, 168.0));
    theme::paint_wallpaper(painter, wall, p, 0);
    let pill = Rect::from_center_size(Pos2::new(wall.center().x, y + 18.0), Vec2::new(64.0, 22.0));
    painter.rect_filled(pill, CornerRadius::same(11), p.service_bg);
    painter.text(
        pill.center(),
        egui::Align2::CENTER_CENTER,
        "Hoje",
        theme::semibold(13.0),
        p.on_accent,
    );
    let bin = Rect::from_min_size(Pos2::new(x0 + 36.0, y + 38.0), Vec2::new(250.0, 52.0));
    painter.rect_filled(bin, CornerRadius::same(6), p.bubble);
    painter.text(
        bin.min + Vec2::new(11.0, 16.0),
        egui::Align2::LEFT_CENTER,
        "Mensagem recebida 13",
        FontId::proportional(13.0),
        p.text,
    );
    painter.text(
        bin.max - Vec2::new(11.0, 13.0),
        egui::Align2::RIGHT_CENTER,
        "20:29",
        FontId::proportional(11.0),
        p.msg_date_in,
    );
    let bout = Rect::from_min_size(Pos2::new(x0 + 238.0, y + 102.0), Vec2::new(250.0, 52.0));
    painter.rect_filled(bout, CornerRadius::same(6), p.bubble_out);
    painter.text(
        bout.min + Vec2::new(11.0, 16.0),
        egui::Align2::LEFT_CENTER,
        "Mensagem enviada",
        FontId::proportional(13.0),
        p.text_out,
    );
    painter.text(
        bout.max - Vec2::new(34.0, 13.0),
        egui::Align2::RIGHT_CENTER,
        "20:30",
        FontId::proportional(11.0),
        p.msg_date_out,
    );
    Icon::Checks.draw(
        painter,
        Rect::from_min_size(bout.max - Vec2::new(30.0, 20.0), Vec2::new(20.0, 14.0)),
        p.checks,
    );
    // Recebida não tem check; o check solto vai ao lado do badge
    // de serviço, como na lista (dialogsSentIconFg).
    y += 186.0;

    // Badges, online, verificado, avatares peer 1..8.
    label(painter, y, "badges / online / verificado / peers");
    y += 12.0;
    let mut bx = x0 + 16.0;
    for (text, bg, fg) in [
        ("3", p.badge, p.on_accent),
        ("12", p.badge, p.on_accent),
        ("99+", p.badge_muted, p.on_accent),
        ("@", p.badge, p.on_accent),
        ("12", p.badge_active_bg, p.badge_active_fg),
    ] {
        let g = painter.layout_no_wrap(text.to_owned(), theme::text_badge(), fg);
        let w = (g.size().x + 10.0).max(19.0);
        let r = Rect::from_min_size(Pos2::new(bx, y), Vec2::new(w, 19.0));
        painter.rect_filled(r, CornerRadius::same(9), bg);
        painter.galley(r.center() - g.size() / 2.0, g, fg);
        bx += w + 10.0;
    }
    // Online ⌀10 anel 2 sobre avatar peer.
    for idx in 0..8 {
        let c = Pos2::new(x0 + 300.0 + idx as f32 * 30.0, y + 10.0);
        let (top, bottom) = p.peer_avatar(idx);
        theme::paint_avatar_gradient(
            painter,
            Rect::from_center_size(c, Vec2::splat(26.0)),
            top,
            bottom,
        );
        painter.text(
            c,
            egui::Align2::CENTER_CENTER,
            format!("{}", idx + 1),
            theme::semibold(11.0),
            Color32::WHITE,
        );
        if idx == 3 {
            let dot = c + Vec2::new(9.0, 9.0);
            painter.circle_filled(dot, 7.0, p.panel);
            painter.circle_filled(dot, 5.0, p.online);
        }
    }
    Icon::Verified.draw(
        painter,
        Rect::from_min_size(Pos2::new(bx + 6.0, y), Vec2::splat(19.0)),
        p.verified_bg,
    );
    y += 38.0;

    // Escala tipográfica.
    label(painter, y, "tipografia (Open Sans)");
    y += 14.0;
    for (font, text, color) in [
        (
            theme::semibold(17.0),
            "Título do box 17 semibold",
            p.box_title,
        ),
        (FontId::proportional(14.0), "Texto do box 14", p.text),
        (theme::semibold(13.0), "Nome semibold 13", p.bold),
        (FontId::proportional(13.0), "Mensagem / prévia 13", p.text),
        (FontId::proportional(13.0), "Prévia secundária 13", p.muted),
        (FontId::proportional(12.0), "Secundário 12", p.sub_text),
        (
            FontId::proportional(11.0),
            "Hora 11 · pasta 11 semibold",
            p.date_fg,
        ),
    ] {
        painter.text(
            Pos2::new(x0 + 16.0, y),
            egui::Align2::LEFT_CENTER,
            text,
            font,
            color,
        );
        y += 21.0;
    }
    y += 4.0;

    // Menu, box, botões, busca, divisor, sombra.
    label(painter, y, "menu / box / botões / busca / divisor");
    y += 12.0;
    let menu = Rect::from_min_size(Pos2::new(x0 + 16.0, y), Vec2::new(210.0, 112.0));
    painter.rect_filled(
        menu.translate(Vec2::new(0.0, 3.0)),
        CornerRadius::same(6),
        Color32::from_black_alpha(70),
    );
    painter.rect_filled(menu, CornerRadius::same(6), p.menu_bg);
    painter.rect_stroke(
        menu,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, p.separator),
        egui::StrokeKind::Inside,
    );
    for (i, (icon, text, danger)) in [
        (Icon::Reply, "Responder", false),
        (Icon::Copy, "Copiar", false),
        (Icon::Pin, "Fixar", false),
        (Icon::Trash, "Excluir", true),
    ]
    .iter()
    .enumerate()
    {
        let ry = menu.top() + 8.0 + i as f32 * 26.0;
        if i == 1 {
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(menu.left(), ry - 2.0),
                    Vec2::new(menu.width(), 26.0),
                ),
                CornerRadius::ZERO,
                p.menu_hover,
            );
        }
        let fg = if *danger { p.danger } else { p.text };
        icon.draw(
            painter,
            Rect::from_center_size(Pos2::new(menu.left() + 24.0, ry + 11.0), Vec2::splat(24.0)),
            if *danger { p.danger } else { p.icon_fg },
        );
        painter.text(
            Pos2::new(menu.left() + 48.0, ry + 11.0),
            egui::Align2::LEFT_CENTER,
            *text,
            FontId::proportional(13.0),
            fg,
        );
    }
    let bx0 = x0 + 246.0;
    let search = Rect::from_min_size(Pos2::new(bx0, y), Vec2::new(278.0, 35.0));
    painter.rect_filled(search, CornerRadius::same(18), p.search_bg);
    Icon::Search.draw(
        painter,
        Rect::from_center_size(Pos2::new(bx0 + 22.0, y + 17.5), Vec2::splat(20.0)),
        p.icon_fg,
    );
    painter.text(
        Pos2::new(bx0 + 42.0, y + 17.5),
        egui::Align2::LEFT_CENTER,
        "Buscar",
        FontId::proportional(13.0),
        p.placeholder,
    );
    let btn = Rect::from_min_size(Pos2::new(bx0, y + 48.0), Vec2::new(130.0, 36.0));
    painter.rect_filled(btn, CornerRadius::same(3), p.button_bg);
    painter.text(
        btn.center(),
        egui::Align2::CENTER_CENTER,
        "SALVAR",
        theme::text_box_button(),
        p.on_accent,
    );
    let btn2 = Rect::from_min_size(Pos2::new(bx0 + 142.0, y + 48.0), Vec2::new(130.0, 36.0));
    painter.rect_filled(btn2, CornerRadius::same(3), p.light_button_hover);
    painter.text(
        btn2.center(),
        egui::Align2::CENTER_CENTER,
        "CANCELAR",
        theme::text_box_button(),
        p.light_button_fg,
    );
    painter.hline(
        bx0..=(bx0 + 278.0),
        y + 100.0,
        Stroke::new(1.0_f32, p.separator),
    );
    painter.text(
        Pos2::new(bx0, y + 112.0),
        egui::Align2::LEFT_CENTER,
        "divisor separator 1px",
        FontId::proportional(11.0),
        p.muted,
    );
    y += 128.0;

    // Swatches-chave com hex.
    label(painter, y, "tokens-chave");
    y += 12.0;
    let swatches: [(&str, Color32); 12] = [
        ("panel", p.panel),
        ("selected", p.selected),
        ("bubble", p.bubble),
        ("bub_out", p.bubble_out),
        ("accent", p.accent),
        ("acc_text", p.accent_text),
        ("badge", p.badge),
        ("online", p.online),
        ("icon_fg", p.icon_fg),
        ("danger", p.danger),
        ("sidebar", p.sidebar_bg),
        ("separat.", p.separator),
    ];
    for (i, (name, color)) in swatches.iter().enumerate() {
        let sx = x0 + 16.0 + (i % 6) as f32 * 86.0;
        let sy = y + (i / 6) as f32 * 44.0;
        let r = Rect::from_min_size(Pos2::new(sx, sy), Vec2::new(76.0, 22.0));
        painter.rect_filled(r, CornerRadius::same(3), *color);
        painter.rect_stroke(
            r,
            CornerRadius::same(3),
            Stroke::new(1.0_f32, p.separator),
            egui::StrokeKind::Inside,
        );
        painter.text(
            Pos2::new(sx, sy + 32.0),
            egui::Align2::LEFT_CENTER,
            format!(
                "{name} #{:02x}{:02x}{:02x}",
                color.r(),
                color.g(),
                color.b()
            ),
            FontId::proportional(9.0),
            p.muted,
        );
    }
}

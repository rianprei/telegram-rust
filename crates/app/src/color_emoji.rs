//! Emoji colorido a partir da fonte de cor do sistema (CBDT/CBLC,
//! ex.: Noto Color Emoji), extraindo o PNG do glifo e desenhando
//! como textura egui.
//!
//! Por que não via fonte do egui: o epaint (ab_glyph) rasteriza só
//! glifos monocromáticos — uma fonte CBDT/COLR registrada nele não
//! pinta cor (e pode nem rasterizar). Então o caminho honesto é
//! ler a tabela CBDT da fonte instalada e usar os bitmaps PNG que
//! ela já traz. Sem fonte de cor no sistema/vendor, devolve
//! `None` e quem chama cai no fallback monocromático embutido
//! (Noto Emoji) — limitação registrada, nada inventado.
//!
//! Escopo: codepoint único (+ U+FE0F) e sequências resolvidas
//! pela ligadura GSUB (tipo 4) da própria fonte — ZWJ, tom de
//! pele, bandeira (par regional), keycap e bandeira de tag.
//! Sem glifo CBDT p/ a sequência, quem chama usa o fallback
//! monocromático ([`fallback_display`]).
//!
//! Inline no texto: [`segment`] fatia texto/emoji; cada emoji com
//! cor vira um placeholder transparente de um glifo
//! ([`PLACEHOLDER`], avanço da fonte mono de emoji) no galley do
//! egui — largura/quebra/baseline do layout de texto valem — e a
//! textura colorida é pintada por cima da célula do glifo
//! ([`paint_galley`]/[`paint_line`]/[`inline_label`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use egui::{Align2, Color32, FontId, Pos2, Rect, Vec2};

/// Caminhos conhecidos da fonte de emoji colorida (sistema/vendor).
const FONT_PATHS: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/noto/NotoColorEmoji.ttf",
    "/usr/share/fonts/google-noto-emoji/NotoColorEmoji.ttf",
    "/system/fonts/NotoColorEmoji.ttf",
];

struct CbdtFont {
    data: Vec<u8>,
    cmap: (usize, usize),
    cblc: (usize, usize),
    cbdt: (usize, usize),
    /// Ligaduras GSUB tipo 4: sequência de glyph ids -> glyph id
    /// da sequência (ZWJ/pele/bandeira/keycap/tag).
    ligatures: HashMap<Vec<u16>, u16>,
}

fn be16(d: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(off)?, *d.get(off + 1)?]))
}
fn be32(d: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(off)?,
        *d.get(off + 1)?,
        *d.get(off + 2)?,
        *d.get(off + 3)?,
    ]))
}

/// Ligaduras GSUB (lookup tipo 4, subtable formato 1): é assim
/// que a Noto Color Emoji mapeia sequência -> glifo único.
/// Tabela malformada = mapa vazio (sequência cai no mono), nunca
/// panic: toda leitura passa por `be16` com bounds.
fn parse_ligatures(d: &[u8], gsub: usize) -> HashMap<Vec<u16>, u16> {
    let mut out = HashMap::new();
    let Some(lookup_list_off) = be16(d, gsub + 8) else {
        return out;
    };
    let lookups = gsub + lookup_list_off as usize;
    let Some(count) = be16(d, lookups) else {
        return out;
    };
    for i in 0..count as usize {
        let Some(off) = be16(d, lookups + 2 + i * 2) else {
            continue;
        };
        let lookup = lookups + off as usize;
        if be16(d, lookup) != Some(4) {
            continue; // só ligadura interessa
        }
        let Some(subtables) = be16(d, lookup + 4) else {
            continue;
        };
        for j in 0..subtables as usize {
            let Some(off) = be16(d, lookup + 6 + j * 2) else {
                continue;
            };
            let sub = lookup + off as usize;
            if be16(d, sub) != Some(1) {
                continue;
            }
            let (Some(cov_off), Some(sets)) = (be16(d, sub + 2), be16(d, sub + 4)) else {
                continue;
            };
            // Coverage: formato 1 = lista, 2 = faixas.
            let cov = sub + cov_off as usize;
            let mut first_glyphs: Vec<u16> = Vec::new();
            match be16(d, cov) {
                Some(1) => {
                    let n = be16(d, cov + 2).unwrap_or(0) as usize;
                    for k in 0..n {
                        if let Some(g) = be16(d, cov + 4 + k * 2) {
                            first_glyphs.push(g);
                        }
                    }
                }
                Some(2) => {
                    let n = be16(d, cov + 2).unwrap_or(0) as usize;
                    for k in 0..n {
                        let rec = cov + 4 + k * 6;
                        if let (Some(a), Some(b)) = (be16(d, rec), be16(d, rec + 2)) {
                            first_glyphs.extend(a..=b);
                        }
                    }
                }
                _ => continue,
            }
            for (idx, first) in first_glyphs.iter().take(sets as usize).enumerate() {
                let Some(set_off) = be16(d, sub + 6 + idx * 2) else {
                    continue;
                };
                if set_off == 0 {
                    continue;
                }
                let set = sub + set_off as usize;
                let n = be16(d, set).unwrap_or(0) as usize;
                for k in 0..n {
                    let Some(lig_off) = be16(d, set + 2 + k * 2) else {
                        continue;
                    };
                    let lig = set + lig_off as usize;
                    let (Some(glyph), Some(components)) = (be16(d, lig), be16(d, lig + 2)) else {
                        continue;
                    };
                    if components < 2 {
                        continue;
                    }
                    let mut seq = vec![*first];
                    let mut ok = true;
                    for m in 0..components as usize - 1 {
                        match be16(d, lig + 4 + m * 2) {
                            Some(g) => seq.push(g),
                            None => ok = false,
                        }
                    }
                    if ok {
                        out.entry(seq).or_insert(glyph);
                    }
                }
            }
        }
    }
    out
}

impl CbdtFont {
    fn load() -> Option<Self> {
        for path in FONT_PATHS {
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            if let Some(font) = Self::parse(data) {
                return Some(font);
            }
        }
        // Vendor ao lado do executável / no repo (dev).
        for cand in [
            "assets/fonts/NotoColorEmoji.ttf",
            "crates/app/assets/fonts/NotoColorEmoji.ttf",
        ] {
            if let Ok(data) = std::fs::read(cand) {
                if let Some(font) = Self::parse(data) {
                    return Some(font);
                }
            }
        }
        None
    }

    fn parse(data: Vec<u8>) -> Option<Self> {
        let num = be16(&data, 4)? as usize;
        let mut tables: HashMap<[u8; 4], (usize, usize)> = HashMap::new();
        for i in 0..num {
            let off = 12 + i * 16;
            let tag = [
                *data.get(off)?,
                *data.get(off + 1)?,
                *data.get(off + 2)?,
                *data.get(off + 3)?,
            ];
            let offset = be32(&data, off + 8)? as usize;
            let len = be32(&data, off + 12)? as usize;
            tables.insert(tag, (offset, len));
        }
        let ligatures = tables
            .get(b"GSUB")
            .map(|&(off, _)| parse_ligatures(&data, off))
            .unwrap_or_default();
        Some(Self {
            cmap: *tables.get(b"cmap")?,
            cblc: *tables.get(b"CBLC")?,
            cbdt: *tables.get(b"CBDT")?,
            ligatures,
            data,
        })
    }

    /// codepoint → glyph id via cmap formato 12 (preferido) ou 4.
    fn glyph_id(&self, cp: u32) -> Option<u16> {
        let d = &self.data;
        let (base, _) = self.cmap;
        let n = be16(d, base + 2)? as usize;
        let mut fmt4: Option<usize> = None;
        for i in 0..n {
            let rec = base + 4 + i * 8;
            let sub = base + be32(d, rec + 4)? as usize;
            match be16(d, sub)? {
                12 => {
                    let groups = be32(d, sub + 12)? as usize;
                    let (mut lo, mut hi) = (0usize, groups);
                    while lo < hi {
                        let mid = (lo + hi) / 2;
                        let g = sub + 16 + mid * 12;
                        let start = be32(d, g)?;
                        let end = be32(d, g + 4)?;
                        if cp < start {
                            hi = mid;
                        } else if cp > end {
                            lo = mid + 1;
                        } else {
                            let gid = be32(d, g + 8)? + (cp - start);
                            return u16::try_from(gid).ok().filter(|g| *g != 0);
                        }
                    }
                    return None;
                }
                4 => fmt4 = Some(sub),
                _ => {}
            }
        }
        let sub = fmt4?;
        if cp > 0xFFFF {
            return None;
        }
        let seg_count = (be16(d, sub + 6)? / 2) as usize;
        let end_off = sub + 14;
        let start_off = end_off + 2 * seg_count + 2;
        let delta_off = start_off + 2 * seg_count;
        let range_off = delta_off + 2 * seg_count;
        for i in 0..seg_count {
            let end = u32::from(be16(d, end_off + i * 2)?);
            if cp > end {
                continue;
            }
            let start = u32::from(be16(d, start_off + i * 2)?);
            if cp < start {
                return None;
            }
            let delta = i32::from(be16(d, delta_off + i * 2)? as i16);
            let ro = be16(d, range_off + i * 2)?;
            let gid = if ro == 0 {
                (cp as i32 + delta) & 0xFFFF
            } else {
                let at = range_off + i * 2 + ro as usize + (cp - start) as usize * 2;
                let g = i32::from(be16(d, at)?);
                if g == 0 {
                    0
                } else {
                    (g + delta) & 0xFFFF
                }
            };
            return u16::try_from(gid).ok().filter(|g| *g != 0);
        }
        None
    }

    /// PNG do glifo na maior strike disponível (CBDT formato
    /// 17/18/19 = PNG com/sem métricas).
    fn glyph_png(&self, gid: u16) -> Option<&[u8]> {
        let d = &self.data;
        let (cblc, _) = self.cblc;
        let (cbdt, _) = self.cbdt;
        let num_sizes = be32(d, cblc + 4)? as usize;
        // BitmapSize: 48 bytes; indexSubTableArrayOffset +0,
        // indexTablesSize +4, numberOfIndexSubTables +8,
        // startGlyphIndex +40, endGlyphIndex +42, ppemX +44.
        let mut best: Option<(u8, &[u8])> = None;
        for s in 0..num_sizes {
            let size = cblc + 8 + s * 48;
            let array_off = be32(d, size)? as usize;
            let num_sub = be32(d, size + 8)? as usize;
            let start_gid = be16(d, size + 40)?;
            let end_gid = be16(d, size + 42)?;
            if gid < start_gid || gid > end_gid {
                continue;
            }
            let ppem = *d.get(size + 44)?;
            for t in 0..num_sub {
                let rec = cblc + array_off + t * 8;
                let first = be16(d, rec)?;
                let last = be16(d, rec + 2)?;
                if gid < first || gid > last {
                    continue;
                }
                let sub = cblc + array_off + be32(d, rec + 4)? as usize;
                let format = be16(d, sub)?;
                let image_format = be16(d, sub + 2)?;
                let image_data_offset = be32(d, sub + 4)? as usize;
                // Offset do glifo dentro do CBDT conforme o formato
                // do index subtable (1: offsets u32; 2: tamanho
                // fixo; 3: offsets u16).
                let (glyph_off, glyph_len) = match format {
                    1 => {
                        let i = (gid - first) as usize;
                        let a = be32(d, sub + 8 + i * 4)? as usize;
                        let b = be32(d, sub + 8 + (i + 1) * 4)? as usize;
                        (a, b.checked_sub(a)?)
                    }
                    2 => {
                        let image_size = be32(d, sub + 8)? as usize;
                        ((gid - first) as usize * image_size, image_size)
                    }
                    3 => {
                        let i = (gid - first) as usize;
                        let a = be16(d, sub + 8 + i * 2)? as usize;
                        let b = be16(d, sub + 8 + (i + 1) * 2)? as usize;
                        (a, b.checked_sub(a)?)
                    }
                    _ => return None,
                };
                if glyph_len == 0 {
                    continue;
                }
                let at = cbdt + image_data_offset + glyph_off;
                // Formatos PNG: 17 = métricas pequenas (5B) + len
                // u32; 18 = métricas grandes (8B) + len; 19 = len.
                let (len_at, png_at) = match image_format {
                    17 => (at + 5, at + 9),
                    18 => (at + 8, at + 12),
                    19 => (at, at + 4),
                    _ => continue,
                };
                let png_len = be32(d, len_at)? as usize;
                let png = d.get(png_at..png_at + png_len)?;
                if best.is_none_or(|(p, _)| ppem > p) {
                    best = Some((ppem, png));
                }
            }
        }
        best.map(|(_, png)| png)
    }

    fn emoji_png(&self, emoji: &str) -> Option<&[u8]> {
        // U+FE0F não tem glifo próprio: fora da sequência. O
        // resto mapeia codepoint -> glyph id e resolve a
        // ligadura GSUB quando é sequência.
        let mut gids = Vec::new();
        for c in emoji.chars().filter(|c| *c != '\u{fe0f}') {
            gids.push(self.glyph_id(c as u32)?);
        }
        let gid = match gids.len() {
            0 => return None,
            1 => gids[0],
            _ => *self.ligatures.get(&gids)?,
        };
        self.glyph_png(gid)
    }
}

fn font() -> Option<&'static CbdtFont> {
    static FONT: OnceLock<Option<CbdtFont>> = OnceLock::new();
    FONT.get_or_init(CbdtFont::load).as_ref()
}

/// Há fonte de emoji colorida utilizável neste sistema?
#[allow(dead_code)]
pub fn available() -> bool {
    font().is_some()
}

thread_local! {
    static CACHE: std::cell::RefCell<HashMap<String, Option<egui::TextureHandle>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Textura do emoji colorido (cache por emoji), se a fonte do
/// sistema tiver o glifo.
pub fn texture(ctx: &egui::Context, emoji: &str) -> Option<egui::TextureHandle> {
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(emoji) {
            return hit.clone();
        }
        let tex = font()
            .and_then(|f| f.emoji_png(emoji))
            .and_then(|png| image::load_from_memory(png).ok())
            .map(|img| {
                let rgba = img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                ctx.load_texture(
                    format!("color-emoji-{emoji}"),
                    color,
                    egui::TextureOptions::LINEAR,
                )
            });
        cache.borrow_mut().insert(emoji.to_string(), tex.clone());
        tex
    })
}

/// Pinta o emoji colorido centrado em `rect` (quadrado = menor
/// lado). `false` = sem glifo colorido; quem chama usa o texto.
pub fn paint(painter: &egui::Painter, rect: Rect, emoji: &str) -> bool {
    // O painter não expõe o Context; a textura é pedida via
    // `paint_in` quando há Ui. Aqui só desenha se já em cache.
    CACHE.with(|cache| {
        let hit = cache.borrow().get(emoji).cloned().flatten();
        match hit {
            Some(tex) => {
                let side = rect.width().min(rect.height());
                let draw = Rect::from_center_size(rect.center(), Vec2::splat(side));
                painter.image(
                    tex.id(),
                    draw,
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                true
            }
            None => false,
        }
    })
}

/// Como [`paint`], mas carregando a textura se preciso.
pub fn paint_in(ui: &egui::Ui, rect: Rect, emoji: &str) -> bool {
    if texture(ui.ctx(), emoji).is_none() {
        return false;
    }
    paint(ui.painter(), rect, emoji)
}

// ----------------------------------------------------------------
// Emoji inline no texto
// ----------------------------------------------------------------

/// Placeholder de um glifo no lugar da sequência colorida: a
/// fonte mono de emoji dá a ele avanço de ~1,27em (a largura de
/// um emoji na linha), a cor transparente esconde o desenho e a
/// textura CBDT é pintada por cima da célula.
pub const PLACEHOLDER: char = '\u{1f600}';

fn is_skin_tone(c: char) -> bool {
    ('\u{1f3fb}'..='\u{1f3ff}').contains(&c)
}

fn is_regional(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

fn is_tag(c: char) -> bool {
    ('\u{e0020}'..='\u{e007f}').contains(&c)
}

/// Base com apresentação emoji por padrão (sem precisar de
/// U+FE0F): pictográficos e os símbolos que já nascem emoji.
/// Símbolos de apresentação texto (©, ™, ♥, ☀…) só viram emoji
/// com U+FE0F explícito — ver [`is_text_presentation_base`].
fn is_emoji_base(c: char) -> bool {
    let cp = c as u32;
    if (0x1f000..=0x1faff).contains(&cp) {
        return true; // inclui regional/pele avulsos
    }
    matches!(cp,
        0x231a | 0x231b | 0x2328 | 0x23cf | 0x23e9..=0x23f3 | 0x23f8..=0x23fa
        | 0x25fd | 0x25fe | 0x2614 | 0x2615 | 0x2648..=0x2653 | 0x265f | 0x2660
        | 0x2663 | 0x2665 | 0x2666 | 0x2668 | 0x267b | 0x267e | 0x267f | 0x2692
        | 0x2693 | 0x2694 | 0x2695 | 0x2696 | 0x2697 | 0x2699 | 0x269b | 0x269c
        | 0x26a0 | 0x26a1 | 0x26aa | 0x26ab | 0x26b0 | 0x26b1 | 0x26bd | 0x26be
        | 0x26c4 | 0x26c5 | 0x26c8 | 0x26ce | 0x26cf | 0x26d0 | 0x26d1 | 0x26d3
        | 0x26d4 | 0x26e9 | 0x26ea | 0x26f0..=0x26f5 | 0x26f7..=0x26fa | 0x26fd
        | 0x2702 | 0x2705 | 0x2708..=0x270d | 0x270f | 0x2712 | 0x2714 | 0x2716
        | 0x271d | 0x2721 | 0x2728 | 0x2733 | 0x2734 | 0x2744 | 0x2747 | 0x274c
        | 0x274e | 0x2753..=0x2755 | 0x2757 | 0x2763 | 0x2764 | 0x2795..=0x2797
        | 0x27a1 | 0x27b0 | 0x27bf | 0x2934 | 0x2935 | 0x2b05..=0x2b07 | 0x2b1b
        | 0x2b1c | 0x2b50 | 0x2b55 | 0x3030 | 0x303d | 0x3297 | 0x3299)
}

/// Base de apresentação texto: só é emoji com U+FE0F depois
/// (☀️, ❤️ já está acima via 2764, ©️, ™️, ↔️…).
fn is_text_presentation_base(c: char) -> bool {
    let cp = c as u32;
    matches!(cp,
        0x00a9 | 0x00ae | 0x203c | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x2199
        | 0x21a9 | 0x21aa | 0x2600..=0x2604 | 0x260e | 0x2610 | 0x2611 | 0x2618
        | 0x261d | 0x2620 | 0x2622 | 0x2623 | 0x2626 | 0x262a | 0x262e | 0x262f
        | 0x2638..=0x263a | 0x2640 | 0x2642 | 0x2654..=0x265e | 0x2661 | 0x2662
        | 0x2664 | 0x2667 | 0x2669..=0x267a | 0x267c..=0x267d | 0x2680..=0x2691
        | 0x2698 | 0x269a | 0x269d..=0x269f | 0x26a2..=0x26a9 | 0x26ac..=0x26af
        | 0x26b2..=0x26bc | 0x26bf..=0x26c3 | 0x26c6 | 0x26c7 | 0x26c9..=0x26cd
        | 0x26d2 | 0x26d5..=0x26e8 | 0x26eb..=0x26ef | 0x26f6 | 0x26fb | 0x26fc
        | 0x26fe | 0x26ff | 0x2700 | 0x2701 | 0x2703 | 0x2704 | 0x2706 | 0x2707
        | 0x270e | 0x2710 | 0x2711 | 0x2713 | 0x2715 | 0x2717..=0x271c | 0x271e
        | 0x271f | 0x2720 | 0x2722..=0x2727 | 0x2729..=0x2732 | 0x2735..=0x2743
        | 0x2745 | 0x2746 | 0x2748..=0x274b | 0x274d | 0x274f..=0x2752 | 0x2756
        | 0x2758..=0x2762 | 0x2765..=0x2794 | 0x2798..=0x27a0 | 0x27a2..=0x27af
        | 0x27b1..=0x27be)
}

/// Fim (byte) da sequência emoji que começa em `start`, se
/// houver: base (+FE0F) (+pele) (ZWJ base…)*, par regional,
/// keycap (`1`/`#`/`*` + FE0F? + U+20E3) e tag (🏴+tags).
/// U+FE0E (apresentação texto explícita) cancela: é texto.
fn emoji_seq_end(chars: &[(usize, char)], i: usize, text_len: usize) -> Option<usize> {
    let at = |j: usize| chars.get(j).map(|&(_, c)| c);
    let byte_at = |j: usize| chars.get(j).map_or(text_len, |&(b, _)| b);
    let first = at(i)?;
    // Keycap.
    if matches!(first, '0'..='9' | '#' | '*') {
        let mut j = i + 1;
        if at(j) == Some('\u{fe0f}') {
            j += 1;
        }
        if at(j) == Some('\u{20e3}') {
            return Some(byte_at(j + 1));
        }
        return None;
    }
    // Par regional = bandeira; regional avulso também é emoji.
    if is_regional(first) {
        let j = if at(i + 1).is_some_and(is_regional) {
            i + 2
        } else {
            i + 1
        };
        return Some(byte_at(j));
    }
    if !is_emoji_base(first) && !is_text_presentation_base(first) {
        return None;
    }
    let mut j = i + 1;
    let mut has_fe0f = false;
    if at(j) == Some('\u{fe0f}') {
        has_fe0f = true;
        j += 1;
    } else if at(j) == Some('\u{fe0e}') {
        return None; // apresentação texto pedida: respeita
    }
    if is_text_presentation_base(first) && !is_emoji_base(first) && !has_fe0f {
        return None;
    }
    // Bandeira de tag: base + tags até o cancelamento.
    if at(j).is_some_and(is_tag) {
        while at(j).is_some_and(is_tag) {
            j += 1;
        }
        return Some(byte_at(j));
    }
    loop {
        if at(j).is_some_and(is_skin_tone) {
            j += 1;
        }
        // ZWJ só cola se o próximo também for base emoji.
        if at(j) == Some('\u{200d}')
            && at(j + 1).is_some_and(|c| is_emoji_base(c) || is_text_presentation_base(c))
        {
            j += 2;
            if at(j) == Some('\u{fe0f}') {
                j += 1;
            }
            if at(j).is_some_and(is_tag) {
                while at(j).is_some_and(is_tag) {
                    j += 1;
                }
                break;
            }
            continue;
        }
        break;
    }
    Some(byte_at(j))
}

/// Fatia `text` em trechos `(faixa_de_bytes, é_emoji)`: texto
/// corrido agrupado, cada sequência emoji atômica (nunca parte
/// ZWJ/pele/bandeira/keycap no meio).
pub fn segment(text: &str) -> Vec<(Range<usize>, bool)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out: Vec<(Range<usize>, bool)> = Vec::new();
    let mut i = 0usize;
    let mut text_start = 0usize;
    while i < chars.len() {
        if let Some(end) = emoji_seq_end(&chars, i, text.len()) {
            let start = chars[i].0;
            if text_start < start {
                out.push((text_start..start, false));
            }
            out.push((start..end, true));
            text_start = end;
            while i < chars.len() && chars[i].0 < end {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    if text_start < text.len() {
        out.push((text_start..text.len(), false));
    }
    out
}

/// A sequência tem glifo colorido CBDT nesta fonte? (cache:
/// chamado a cada frame p/ cada emoji visível.)
pub fn has_color(emoji: &str) -> bool {
    thread_local! {
        static HAS: std::cell::RefCell<HashMap<String, bool>> =
            std::cell::RefCell::new(HashMap::new());
    }
    HAS.with(|has| {
        if let Some(&hit) = has.borrow().get(emoji) {
            return hit;
        }
        let ok = font().is_some_and(|f| f.emoji_png(emoji).is_some());
        has.borrow_mut().insert(emoji.to_string(), ok);
        ok
    })
}

/// Sequência sem glifo colorido p/ a fonte mono embutida: fora
/// o que ela não tem (FE0F/ZWJ/pele/tags virariam tofu); o resto
/// desenha monocromático.
pub fn fallback_display(emoji: &str) -> String {
    emoji
        .chars()
        .filter(|c| *c != '\u{fe0f}' && *c != '\u{200d}' && !is_skin_tone(*c) && !is_tag(*c))
        .collect()
}

/// Texto pronto p/ galley: emoji com cor vira [`PLACEHOLDER`]
/// (transparente, pintado depois), emoji sem cor vira
/// [`fallback_display`], texto passa intacto. `emojis` mapeia
/// índice de char no texto transformado -> sequência original.
pub struct InlineText {
    pub text: String,
    pub emojis: Vec<(usize, String)>,
}

pub fn inline_text(text: &str) -> InlineText {
    let mut out = String::with_capacity(text.len());
    let mut emojis = Vec::new();
    let mut char_idx = 0usize;
    for (range, is_emoji) in segment(text) {
        let piece = &text[range];
        if is_emoji && has_color(piece) {
            emojis.push((char_idx, piece.to_string()));
            out.push(PLACEHOLDER);
            char_idx += 1;
        } else if is_emoji {
            let shown = fallback_display(piece);
            char_idx += shown.chars().count();
            out.push_str(&shown);
        } else {
            char_idx += piece.chars().count();
            out.push_str(piece);
        }
    }
    InlineText { text: out, emojis }
}

/// Job de uma cor só a partir do [`InlineText`]: placeholder
/// transparente, resto na cor pedida.
fn inline_job(inline: &InlineText, font: FontId, color: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob {
        text: inline.text.clone(),
        ..Default::default()
    };
    // Placeholder é só o char que `inline_text` marcou: um 😀 de
    // fallback (sem fonte de cor) desenha mono, não some.
    let mut byte = 0usize;
    for (char_idx, ch) in inline.text.chars().enumerate() {
        let is_placeholder = inline.emojis.iter().any(|(i, _)| *i == char_idx);
        let end = byte + ch.len_utf8();
        // Agrupa chars consecutivos do mesmo tipo numa seção só
        // estendendo a última quando possível.
        match job.sections.last_mut() {
            Some(last)
                if last.byte_range.end == byte
                    && (last.format.color == Color32::TRANSPARENT) == is_placeholder =>
            {
                last.byte_range.end = end;
            }
            _ => job.sections.push(egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: byte..end,
                format: egui::text::TextFormat {
                    font_id: font.clone(),
                    color: if is_placeholder {
                        Color32::TRANSPARENT
                    } else {
                        color
                    },
                    ..Default::default()
                },
            }),
        }
        byte = end;
    }
    if job.sections.is_empty() {
        job.sections.push(egui::text::LayoutSection {
            leading_space: 0.0,
            byte_range: 0..0,
            format: egui::text::TextFormat {
                font_id: font,
                color,
                ..Default::default()
            },
        });
    }
    job
}

/// Largura do texto já com emoji inline (sequência = 1 célula).
pub fn measure_line(painter: &egui::Painter, text: &str, font: FontId) -> f32 {
    let inline = inline_text(text);
    painter
        .layout_job(inline_job(&inline, font, Color32::WHITE))
        .size()
        .x
}

/// Pinta as texturas coloridas sobre as células placeholder do
/// galley já desenhado em `origin`. Baseline do glifo manda:
/// o quadrado senta sobre a linha de base como o texto ao lado.
pub fn paint_galley(
    ui: &egui::Ui,
    painter: &egui::Painter,
    origin: Pos2,
    galley: &egui::Galley,
    emojis: &[(usize, String)],
) {
    if emojis.is_empty() {
        return;
    }
    let mut char_idx = 0usize;
    for row in &galley.rows {
        for glyph in &row.row.glyphs {
            if let Some((_, emoji)) = emojis.iter().find(|(i, _)| *i == char_idx) {
                let side = glyph.advance_width;
                let baseline = origin.y + row.pos.y + glyph.pos.y;
                let rect = Rect::from_min_size(
                    Pos2::new(origin.x + row.pos.x + glyph.pos.x, baseline - side * 0.88),
                    Vec2::splat(side),
                );
                // Sem textura (fonte sumiu): placeholder fica
                // invisível — não inventa desenho.
                if let Some(tex) = texture(ui.ctx(), emoji) {
                    painter.image(
                        tex.id(),
                        rect,
                        Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
            char_idx += 1;
        }
        if row.row.ends_with_newline {
            char_idx += 1; // '\n' não vira glifo
        }
    }
}

/// Uma linha com emoji inline colorido, elidida por pixel se
/// `max_width` (corta em fronteira de sequência, nunca no meio
/// dela). Retorna `(largura pintada, truncou)`.
#[allow(clippy::too_many_arguments)]
pub fn paint_line(
    ui: &egui::Ui,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: Option<f32>,
) -> (f32, bool) {
    let painter = ui.painter();
    let mut inline = inline_text(text);
    let mut truncated = false;
    if let Some(max) = max_width {
        if max <= 0.0 {
            return (0.0, true);
        }
        let width = painter
            .layout_job(inline_job(&inline, font.clone(), color))
            .size()
            .x;
        if width > max {
            // Elide sobre o texto transformado: placeholder é 1
            // char, então o corte nunca parte uma sequência.
            let elided = crate::widgets::elide_with_measure(&inline.text, max, |t| {
                painter
                    .layout_no_wrap(t.to_owned(), font.clone(), Color32::WHITE)
                    .size()
                    .x
            });
            truncated = elided.ends_with('…');
            let kept_chars = elided.chars().count().saturating_sub(1);
            inline.emojis.retain(|(i, _)| *i < kept_chars);
            inline.text = elided;
        }
    }
    let galley = painter.layout_job(inline_job(&inline, font, color));
    let size = galley.size();
    let rect = anchor.anchor_size(pos, size);
    painter.galley(rect.min, galley.clone(), color);
    paint_galley(ui, painter, rect.min, &galley, &inline.emojis);
    (size.x, truncated)
}

/// Label que quebra linha com emoji inline colorido (bolha
/// secreta, nomes/previews em layout): aloca o galley medido e
/// pinta texto + texturas.
pub fn inline_label(
    ui: &mut egui::Ui,
    text: &str,
    font: FontId,
    color: Color32,
    wrap_width: f32,
) -> Rect {
    let inline = inline_text(text);
    let mut job = inline_job(&inline, font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: wrap_width.max(20.0),
        ..Default::default()
    };
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter().clone();
    painter.galley(rect.min, galley.clone(), color);
    paint_galley(ui, &painter, rect.min, &galley, &inline.emojis);
    rect
}

/// Overlay do composer: o `TextEdit` do egui é dono do galley
/// (cursor/seleção/scroll), então o texto não é transformado —
/// cobre o glifo mono de cada sequência com `bg` e pinta a
/// textura colorida centrada na célula. Sequência selecionada
/// fica mono (não apaga o destaque da seleção).
pub fn paint_composer_overlay(
    ui: &egui::Ui,
    output: &egui::widgets::text_edit::TextEditOutput,
    font_size: f32,
    bg: Color32,
) {
    // Reconstrói o texto a partir dos glifos: índice de char do
    // galley = ordem dos glifos (+ '\n' entre linhas).
    let mut text = String::new();
    for row in &output.galley.rows {
        for glyph in &row.row.glyphs {
            text.push(glyph.chr);
        }
        if row.row.ends_with_newline {
            text.push('\n');
        }
    }
    let selected = output.cursor_range.and_then(|range| {
        let (a, b) = (range.primary.index, range.secondary.index);
        (a != b).then(|| a.min(b)..a.max(b))
    });
    // Char -> (linha, glifo) p/ achar a célula da sequência.
    let mut cells: Vec<(usize, usize)> = Vec::new(); // (row, glyph)
    for (r, row) in output.galley.rows.iter().enumerate() {
        for g in 0..row.row.glyphs.len() {
            cells.push((r, g));
        }
        if row.row.ends_with_newline {
            cells.push((usize::MAX, usize::MAX));
        }
    }
    let painter = ui.painter().with_clip_rect(output.text_clip_rect);
    for (range, is_emoji) in segment(&text) {
        if !is_emoji {
            continue;
        }
        let seq = &text[range.clone()];
        if !has_color(seq) {
            continue;
        }
        let char_start = text[..range.start].chars().count();
        let char_end = char_start + seq.chars().count();
        if selected
            .as_ref()
            .is_some_and(|sel| sel.start < char_end && char_start < sel.end)
        {
            continue;
        }
        // União das células dos glifos da sequência (mesma linha).
        let mut union: Option<Rect> = None;
        let mut same_row = true;
        let mut row_idx: Option<usize> = None;
        for idx in char_start..char_end {
            let Some(&(r, g)) = cells.get(idx) else {
                same_row = false;
                break;
            };
            if r == usize::MAX {
                same_row = false;
                break;
            }
            if row_idx.is_some_and(|seen| seen != r) {
                same_row = false;
                break;
            }
            row_idx = Some(r);
            let row = &output.galley.rows[r];
            let glyph = &row.row.glyphs[g];
            let baseline = output.galley_pos.y + row.pos.y + glyph.pos.y;
            let cell = Rect::from_min_max(
                Pos2::new(
                    output.galley_pos.x + row.pos.x + glyph.pos.x,
                    baseline - font_size,
                ),
                Pos2::new(
                    output.galley_pos.x + row.pos.x + glyph.pos.x + glyph.advance_width,
                    baseline + font_size * 0.3,
                ),
            );
            union = Some(union.map_or(cell, |u: Rect| u.union(cell)));
        }
        let (Some(union), true) = (union, same_row) else {
            continue;
        };
        painter.rect_filled(union, egui::CornerRadius::ZERO, bg);
        let side = union.width().min(font_size * 1.27);
        let rect = Rect::from_center_size(
            Pos2::new(
                union.center().x,
                union.bottom() - font_size * 0.3 - side * 0.38,
            ),
            Vec2::splat(side),
        );
        if let Some(tex) = texture(ui.ctx(), seq) {
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_color_emoji_png_when_present() {
        // Sem fonte de cor no sistema o teste não falha: é a
        // limitação honesta (fallback mono), não um erro.
        let Some(f) = font() else {
            return;
        };
        for emoji in ["❤️", "👍", "🔥", "😂", "🎉"] {
            let png = f.emoji_png(emoji).expect("glifo CBDT");
            assert_eq!(&png[..4], b"\x89PNG", "{emoji}");
            assert!(image::load_from_memory(png).is_ok(), "{emoji}");
        }
        // Sequências via ligadura GSUB da fonte: ZWJ, pele,
        // bandeira, keycap, profissão com pele, tag.
        for emoji in ["👨‍👩‍👧", "👍🏽", "🇧🇷", "1️⃣", "👩🏽‍💻", "🏳️‍🌈", "🏴󠁧󠁢󠁥󠁮󠁧󠁿"]
        {
            let png = f.emoji_png(emoji).expect("ligadura GSUB -> CBDT");
            assert_eq!(&png[..4], b"\x89PNG", "{emoji}");
            assert!(has_color(emoji), "{emoji}");
        }
        // Sequência que a fonte não tem: fallback, não inventa.
        assert!(f.emoji_png("👍‍👍").is_none());
        assert!(!has_color("👍‍👍"));
    }

    fn pieces(text: &str) -> Vec<(&str, bool)> {
        segment(text)
            .into_iter()
            .map(|(r, e)| (&text[r], e))
            .collect()
    }

    #[test]
    fn segmentacao_texto_e_emoji() {
        assert_eq!(
            pieces("oi 🔥 tudo bem?"),
            vec![("oi ", false), ("🔥", true), (" tudo bem?", false)]
        );
        assert_eq!(pieces("sem emoji"), vec![("sem emoji", false)]);
        assert_eq!(pieces(""), Vec::<(&str, bool)>::new());
        // Colados, sem espaço: cada sequência atômica.
        assert_eq!(
            pieces("a🔥😂b"),
            vec![("a", false), ("🔥", true), ("😂", true), ("b", false)]
        );
    }

    #[test]
    fn segmentacao_sequencias_atomicas() {
        for seq in [
            "❤️",
            "👍🏽",
            "👨‍👩‍👧‍👦",
            "👩🏽‍💻",
            "🇧🇷",
            "1️⃣",
            "#️⃣",
            "🏳️‍🌈",
            "🏴󠁧󠁢󠁥󠁮󠁧󠁿",
            "☀️",
            "©️",
        ] {
            assert_eq!(pieces(seq), vec![(seq, true)], "{seq}");
            assert_eq!(
                pieces(&format!("x{seq}y")),
                vec![("x", false), (seq, true), ("y", false)],
                "{seq}"
            );
        }
        // Duas bandeiras seguidas = dois pares, não um bolo só.
        assert_eq!(pieces("🇧🇷🇦🇷"), vec![("🇧🇷", true), ("🇦🇷", true)]);
    }

    #[test]
    fn segmentacao_nao_confunde_texto() {
        // Apresentação texto sem FE0F fica texto.
        assert_eq!(pieces("© 2026 ™"), vec![("© 2026 ™", false)]);
        assert_eq!(pieces("1 + 2 = 3 #tag"), vec![("1 + 2 = 3 #tag", false)]);
        // FE0E pede apresentação texto: respeita.
        assert_eq!(pieces("❤︎"), vec![("❤︎", false)]);
        // ZWJ solto / entre letras não cola nada.
        assert_eq!(pieces("a‍b"), vec![("a‍b", false)]);
        // Dígito com FE0F mas sem keycap: texto.
        assert_eq!(pieces("1️"), vec![("1️", false)]);
    }

    #[test]
    fn inline_text_placeholder_e_fallback() {
        // Com fonte de cor: sequência vira 1 placeholder.
        // Sem: fallback mono sem tofu (FE0F/ZWJ/pele fora).
        let inline = inline_text("oi 👍🏽!");
        if has_color("👍🏽") {
            assert_eq!(inline.text, format!("oi {PLACEHOLDER}!"));
            assert_eq!(inline.emojis, vec![(3, "👍🏽".to_string())]);
        } else {
            assert_eq!(inline.text, "oi 👍!");
            assert!(inline.emojis.is_empty());
        }
        assert_eq!(fallback_display("👨‍👩‍👧"), "👨👩👧");
        assert_eq!(fallback_display("❤️"), "❤");
        // Texto puro passa intacto.
        let plain = inline_text("só texto © 2026");
        assert_eq!(plain.text, "só texto © 2026");
        assert!(plain.emojis.is_empty());
    }
}

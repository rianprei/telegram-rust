//! Layout em caixa (box model) para o subset de HTML/CSS do Mini App.
//!
//! Dado o documento, os estilos computados e a largura da viewport, produz
//! uma caixa `(x, y, w, h)` por nó visível (vetor paralelo à arena, indexado
//! por [`NodeId`]; `None` para `display: none` e texto só de espaços).
//!
//! Algoritmos implementados:
//! - **Block flow**: filhos empilhados, margens somadas (sem colapso de
//!   margens), `margin: auto` centraliza, `max-width`/`min-width` respeitados.
//! - **Inline flow**: texto e elementos inline quebram em linhas com
//!   `text-align`; caixas atômicas (imagem, botão, input, `inline-block`)
//!   participam da linha alinhadas pela base.
//! - **Flex** linha/coluna (incl. `*-reverse`): `gap`, `justify-content`,
//!   `align-items`/`align-self`, `flex-grow`/`flex-shrink`/`flex-basis`.
//! - **Grid**: colunas `px`/`%`/`fr`/`auto`, linhas automáticas pela altura
//!   do item mais alto, `gap`.
//!
//! Texto é medido por um [`TextMeasurer`] injetável; o padrão
//! ([`EstimatedTextMeasurer`]) estima ~0,52 × `font-size` por caractere.
//! Imagens sem tamanho intrínseco conhecido usam placeholder 100×75 (ou os
//! atributos `width`/`height`, mantendo a proporção quando só um lado é
//! dado pelo CSS). Botão/input têm alturas mínimas padrão via UA stylesheet
//! do módulo [`crate::css`].

use std::collections::HashMap;

use crate::css::{
    AlignItems, BoxSizing, ComputedStyle, Display, EdgesPx, FlexDirection, GridTrack,
    JustifyContent, Length, TextAlign, WhiteSpace,
};
use crate::dom::{Document, NodeId};

/// Retângulo em pixels (coordenadas absolutas a partir do topo da página).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Borda esquerda.
    pub x: f32,
    /// Borda superior.
    pub y: f32,
    /// Largura.
    pub w: f32,
    /// Altura.
    pub h: f32,
}

impl Rect {
    /// Cria um retângulo.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Coordenada da borda direita (`x + w`).
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Coordenada da borda inferior (`y + h`).
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Verdadeiro se o ponto está dentro do retângulo.
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    fn union(&self, other: Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// Uma linha de texto já quebrada e posicionada, pronta para desenhar.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLine {
    /// Texto da linha (sem espaços nas pontas).
    pub text: String,
    /// Posição horizontal absoluta do início da linha.
    pub x: f32,
    /// Posição vertical absoluta do topo da linha.
    pub y: f32,
    /// Largura medida do texto.
    pub w: f32,
    /// Altura da linha (`line-height`).
    pub h: f32,
}

/// Caixa de layout de um nó: retângulo da borda, do conteúdo e linhas de
/// texto (para nós de texto; vazio nos demais).
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    /// Nó dono da caixa.
    pub node: NodeId,
    /// Retângulo da caixa de borda (border box), sem margem.
    pub rect: Rect,
    /// Retângulo do conteúdo (dentro de padding e borda).
    pub content: Rect,
    /// Linhas de texto posicionadas (só para nós de texto).
    pub text_lines: Vec<TextLine>,
}

/// Resultado do layout: uma caixa opcional por nó da arena.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutResult {
    /// Caixas indexadas por [`NodeId`]; `None` = sem caixa (oculto).
    pub boxes: Vec<Option<LayoutBox>>,
    /// Largura da viewport usada.
    pub viewport_width: f32,
    /// Altura total do conteúdo (para rolagem).
    pub content_height: f32,
}

impl LayoutResult {
    /// Caixa de um nó, se ele tiver uma.
    pub fn get(&self, node: NodeId) -> Option<&LayoutBox> {
        self.boxes.get(node).and_then(|b| b.as_ref())
    }

    /// Itera as caixas existentes, em ordem de documento.
    pub fn iter(&self) -> impl Iterator<Item = &LayoutBox> {
        self.boxes.iter().filter_map(|b| b.as_ref())
    }
}

/// Medidor de texto injetável: quem renderiza com fonte real implementa
/// isto; o layout só depende destas duas medidas.
pub trait TextMeasurer {
    /// Largura de `text` numa linha, na fonte/tamanho/peso dados.
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> f32;

    /// Altura de linha para o estilo (padrão: `line-height` computado).
    fn line_height(&self, style: &ComputedStyle) -> f32 {
        style.line_height_px()
    }
}

/// Medidor estimado: ~0,52 × `font-size` por caractere médio, com ajustes
/// para espaços, caracteres estreitos/largos, CJK/emoji e negrito.
#[derive(Debug, Clone, Copy, Default)]
pub struct EstimatedTextMeasurer;

impl TextMeasurer for EstimatedTextMeasurer {
    fn measure(&self, text: &str, font_size: f32, font_weight: u16) -> f32 {
        let mut width = 0.0f32;
        for c in text.chars() {
            let factor = match c {
                ' ' | '\u{00a0}' => 0.30,
                'i' | 'I' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' | '(' | ')'
                | '[' | ']' => 0.30,
                'm' | 'M' | 'w' | 'W' => 0.85,
                c if (c as u32) >= 0x1100 => 1.0,
                _ => 0.52,
            };
            width += factor * font_size;
        }
        if font_weight >= 600 {
            width *= 1.03;
        }
        width
    }
}

/// Quebra `text` em linhas de no máximo `max_width` pixels.
///
/// Respeita `white-space` do estilo: `nowrap` devolve uma linha só,
/// `pre-wrap` preserva as quebras explícitas. Palavras maiores que a linha
/// são partidas por caractere.
pub fn wrap_text(
    text: &str,
    max_width: f32,
    style: &ComputedStyle,
    measurer: &dyn TextMeasurer,
) -> Vec<String> {
    let measure = |s: &str| measurer.measure(s, style.font_size, style.font_weight);
    if style.white_space == WhiteSpace::Nowrap || max_width <= 0.0 {
        let collapsed = collapse_whitespace(text);
        return if collapsed.is_empty() {
            Vec::new()
        } else {
            vec![collapsed]
        };
    }
    let mut lines = Vec::new();
    let segments: Vec<&str> = if style.white_space == WhiteSpace::PreWrap {
        text.split('\n').collect()
    } else {
        vec![text]
    };
    for segment in segments {
        let words: Vec<&str> = segment.split_whitespace().collect();
        if words.is_empty() {
            if style.white_space == WhiteSpace::PreWrap {
                lines.push(String::new());
            }
            continue;
        }
        let space = measure(" ");
        let mut line = String::new();
        let mut line_width = 0.0f32;
        for word in words {
            for piece in split_long_word(word, max_width, &measure) {
                let piece_width = measure(&piece);
                if line.is_empty() {
                    line = piece;
                    line_width = piece_width;
                } else if line_width + space + piece_width <= max_width {
                    line.push(' ');
                    line.push_str(&piece);
                    line_width += space + piece_width;
                } else {
                    lines.push(std::mem::take(&mut line));
                    line = piece;
                    line_width = piece_width;
                }
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parte uma palavra em pedaços que cabem em `max_width` (se preciso).
fn split_long_word(word: &str, max_width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    if max_width <= 0.0 || measure(word) <= max_width {
        return vec![word.to_string()];
    }
    let mut pieces = Vec::new();
    let mut current = String::new();
    for c in word.chars() {
        let mut candidate = current.clone();
        candidate.push(c);
        if !current.is_empty() && measure(&candidate) > max_width {
            pieces.push(std::mem::take(&mut current));
            current.push(c);
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

/// Faz o layout do documento com o medidor estimado padrão.
pub fn layout(doc: &Document, styles: &[ComputedStyle], viewport_width: f32) -> LayoutResult {
    layout_with_measurer(doc, styles, viewport_width, &EstimatedTextMeasurer)
}

/// Faz o layout do documento com um medidor de texto próprio.
///
/// `styles` deve ter um item por nó (saída de
/// [`crate::css::compute_styles`]); nós sem estilo usam o padrão.
pub fn layout_with_measurer(
    doc: &Document,
    styles: &[ComputedStyle],
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
) -> LayoutResult {
    let viewport_width = viewport_width.max(0.0);
    let mut layouter = Layouter {
        doc,
        styles,
        measurer,
        boxes: vec![None; doc.len()],
    };
    let (_, height) = layouter.layout_node(
        doc.root(),
        0.0,
        0.0,
        viewport_width,
        None,
        WidthMode::Fill,
        None,
    );
    LayoutResult {
        boxes: layouter.boxes,
        viewport_width,
        content_height: height,
    }
}

/// Como a largura de um nó é decidida por quem o posiciona.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WidthMode {
    /// Fluxo de bloco: `x`/`y` são a borda da margem no contêiner; o nó
    /// aplica as próprias margens (incl. `auto`) e preenche a largura.
    Fill,
    /// Largura pelo conteúdo (caixa atômica inline): `x`/`y` são a origem
    /// da caixa de borda.
    Shrink,
    /// Largura de borda exata decidida por flex/grid.
    Exact(f32),
}

struct Layouter<'a> {
    doc: &'a Document,
    styles: &'a [ComputedStyle],
    measurer: &'a dyn TextMeasurer,
    boxes: Vec<Option<LayoutBox>>,
}

impl Layouter<'_> {
    fn style(&self, id: NodeId) -> ComputedStyle {
        self.styles.get(id).cloned().unwrap_or_default()
    }

    fn tag(&self, id: NodeId) -> Option<&str> {
        self.doc.node(id).and_then(|node| node.tag())
    }

    fn children(&self, id: NodeId) -> Vec<NodeId> {
        self.doc
            .node(id)
            .map(|node| node.children.clone())
            .unwrap_or_default()
    }

    fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.doc
            .node(id)
            .and_then(|node| node.element())
            .and_then(|element| element.attr(name))
    }

    fn set_box(&mut self, id: NodeId, rect: Rect, content: Rect, text_lines: Vec<TextLine>) {
        if let Some(slot) = self.boxes.get_mut(id) {
            *slot = Some(LayoutBox {
                node: id,
                rect,
                content,
                text_lines,
            });
        }
    }

    /// Apaga as caixas do nó e dos descendentes (antes de relayout).
    fn clear_subtree(&mut self, id: NodeId) {
        if let Some(slot) = self.boxes.get_mut(id) {
            *slot = None;
        }
        for child in self.children(id) {
            self.clear_subtree(child);
        }
    }

    /// Desloca as caixas do nó e dos descendentes (reposicionamento
    /// depois de medir em posição provisória).
    fn shift_subtree(&mut self, id: NodeId, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        if let Some(Some(layout_box)) = self.boxes.get_mut(id) {
            layout_box.rect.x += dx;
            layout_box.rect.y += dy;
            layout_box.content.x += dx;
            layout_box.content.y += dy;
            for line in &mut layout_box.text_lines {
                line.x += dx;
                line.y += dy;
            }
        }
        for child in self.children(id) {
            self.shift_subtree(child, dx, dy);
        }
    }

    /// Posiciona um nó e devolve `(largura, altura)` da caixa de borda.
    #[allow(clippy::too_many_arguments)]
    fn layout_node(
        &mut self,
        id: NodeId,
        x: f32,
        y: f32,
        available_width: f32,
        containing_height: Option<f32>,
        mode: WidthMode,
        forced_height: Option<f32>,
    ) -> (f32, f32) {
        let style = self.style(id);
        if style.display == Display::None {
            self.clear_subtree(id);
            return (0.0, 0.0);
        }
        for child in self.children(id) {
            self.clear_subtree(child);
        }
        if let Some(text) = self
            .doc
            .node(id)
            .and_then(|node| node.text())
            .map(str::to_string)
        {
            return self.layout_text_node(
                id,
                &text,
                &style,
                x,
                y,
                available_width,
                mode,
                forced_height,
            );
        }

        let margin = style.margin.resolve(available_width);
        let padding = style.padding.resolve(available_width);
        let border = style.border.width.max(0.0);
        let extras_h = padding.horizontal() + border * 2.0;
        let extras_v = padding.vertical() + border * 2.0;
        let to_border_box = |value: f32, extras: f32| match style.box_sizing {
            BoxSizing::ContentBox => value + extras,
            BoxSizing::BorderBox => value,
        };

        // --- largura ---
        let specified_width = style
            .width
            .resolve(available_width)
            .map(|w| to_border_box(w, extras_h));
        // Elementos substituídos (imagem etc.) usam a largura intrínseca
        // mesmo em fluxo de bloco, em vez de preencher o contêiner.
        let replaced = matches!(
            self.tag(id),
            Some("img") | Some("video") | Some("canvas") | Some("svg")
        );
        let mut border_width = match mode {
            WidthMode::Exact(width) => width,
            WidthMode::Fill if replaced && specified_width.is_none() => {
                self.intrinsic_width(id, available_width, 0)
            }
            WidthMode::Fill => {
                specified_width.unwrap_or_else(|| available_width - margin.horizontal())
            }
            WidthMode::Shrink => {
                specified_width.unwrap_or_else(|| self.intrinsic_width(id, available_width, 0))
            }
        };
        // Imagem com altura dada e largura automática mantém a proporção.
        if self.tag(id) == Some("img") && specified_width.is_none() {
            if let (Some(height), Some((attr_w, attr_h))) = (
                style.height.resolve(containing_height.unwrap_or(0.0)),
                self.image_attr_size(id),
            ) {
                if attr_h > 0.0 {
                    border_width = to_border_box(height, extras_v) * attr_w / attr_h;
                }
            }
        }
        if let Some(min) = style.min_width.resolve(available_width) {
            border_width = border_width.max(to_border_box(min, extras_h));
        }
        if let Some(max) = style.max_width.resolve(available_width) {
            border_width = border_width.min(to_border_box(max, extras_h));
        }
        if mode != WidthMode::Exact(0.0) && !matches!(mode, WidthMode::Exact(_)) {
            border_width = border_width.min(available_width.max(0.0));
        }
        border_width = border_width.max(0.0);

        // --- origem (margens no fluxo de bloco) ---
        let (mut origin_x, mut origin_y) = (x, y);
        if mode == WidthMode::Fill {
            let fixed_margins = margin.horizontal();
            let leftover = (available_width - border_width - fixed_margins).max(0.0);
            let auto_left = style.margin.left.is_auto();
            let auto_right = style.margin.right.is_auto();
            let extra_left = match (auto_left, auto_right) {
                (true, true) => leftover / 2.0,
                (true, false) => leftover,
                _ => 0.0,
            };
            origin_x += margin.left + extra_left;
            origin_y += margin.top;
        }

        let content_width = (border_width - extras_h).max(0.0);
        let content_x = origin_x + border + padding.left;
        let content_y = origin_y + border + padding.top;

        // --- altura ---
        let specified_height = forced_height.or_else(|| {
            containing_height
                .and_then(|basis| style.height.resolve(basis))
                .or(match style.height {
                    Length::Px(px) => Some(px),
                    _ => None,
                })
                .map(|h| to_border_box(h, extras_v))
        });
        let children_basis = specified_height.map(|h| (h - extras_v).max(0.0));

        let tag = self.tag(id).unwrap_or("").to_string();
        let is_leaf = matches!(
            tag.as_str(),
            "img" | "input" | "select" | "hr" | "br" | "video" | "canvas" | "svg"
        );
        let mut content_height = if is_leaf {
            0.0
        } else {
            match style.display {
                Display::Flex => self.layout_flex(
                    id,
                    &style,
                    content_x,
                    content_y,
                    content_width,
                    children_basis,
                ),
                Display::Grid => self.layout_grid(
                    id,
                    &style,
                    content_x,
                    content_y,
                    content_width,
                    children_basis,
                ),
                _ => self.layout_flow(
                    id,
                    &style,
                    content_x,
                    content_y,
                    content_width,
                    children_basis,
                ),
            }
        };
        if tag == "textarea" {
            let rows = self
                .attr(id, "rows")
                .and_then(|rows| rows.parse::<f32>().ok())
                .unwrap_or(2.0)
                .max(1.0);
            content_height = content_height.max(rows * self.measurer.line_height(&style));
        }

        let mut border_height = match specified_height {
            Some(height) => height,
            None if tag == "img" => self.image_auto_height(id, border_width, extras_v),
            None if tag == "input" || tag == "select" => {
                self.measurer.line_height(&style) + extras_v
            }
            None => content_height + extras_v,
        };
        if let Some(min) = style.min_height.resolve(containing_height.unwrap_or(0.0)) {
            border_height = border_height.max(to_border_box(min, extras_v));
        }
        if let Some(max) = containing_height
            .and_then(|basis| style.max_height.resolve(basis))
            .or(match style.max_height {
                Length::Px(px) => Some(px),
                _ => None,
            })
        {
            border_height = border_height.min(to_border_box(max, extras_v));
        }
        border_height = border_height.max(0.0);

        let rect = Rect::new(origin_x, origin_y, border_width, border_height);
        let content = Rect::new(
            content_x,
            content_y,
            content_width,
            (border_height - extras_v).max(0.0),
        );
        self.set_box(id, rect, content, Vec::new());
        (border_width, border_height)
    }

    /// Nó de texto posicionado sozinho (item de flex/grid ou raiz).
    #[allow(clippy::too_many_arguments)]
    fn layout_text_node(
        &mut self,
        id: NodeId,
        text: &str,
        style: &ComputedStyle,
        x: f32,
        y: f32,
        available_width: f32,
        mode: WidthMode,
        forced_height: Option<f32>,
    ) -> (f32, f32) {
        let width = match mode {
            WidthMode::Exact(width) => width,
            WidthMode::Fill => available_width,
            WidthMode::Shrink => self
                .intrinsic_width(id, available_width, 0)
                .min(available_width.max(0.0)),
        }
        .max(0.0);
        let lines = wrap_text(text, width, style, self.measurer);
        let line_height = self.measurer.line_height(style);
        let height = forced_height
            .unwrap_or(lines.len() as f32 * line_height)
            .max(0.0);
        let text_lines = lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let line_width = self
                    .measurer
                    .measure(&line, style.font_size, style.font_weight);
                let offset = align_offset(style.text_align, width, line_width);
                TextLine {
                    text: line,
                    x: x + offset,
                    y: y + index as f32 * line_height,
                    w: line_width,
                    h: line_height,
                }
            })
            .collect();
        let rect = Rect::new(x, y, width, height);
        self.set_box(id, rect, rect, text_lines);
        (width, height)
    }

    /// Tamanho dos atributos `width`/`height` de uma imagem, se ambos houver.
    fn image_attr_size(&self, id: NodeId) -> Option<(f32, f32)> {
        let parse = |name: &str| {
            self.attr(id, name)
                .and_then(|value| value.trim().trim_end_matches("px").parse::<f32>().ok())
                .filter(|value| *value > 0.0)
        };
        Some((parse("width")?, parse("height")?))
    }

    /// Altura de imagem sem `height` no CSS: proporção dos atributos ou
    /// placeholder 100×75.
    fn image_auto_height(&self, id: NodeId, border_width: f32, extras_v: f32) -> f32 {
        match self.image_attr_size(id) {
            Some((attr_w, attr_h)) if attr_w > 0.0 => border_width * attr_h / attr_w,
            _ => match self
                .attr(id, "height")
                .and_then(|value| value.trim().trim_end_matches("px").parse::<f32>().ok())
            {
                Some(height) if height > 0.0 => height + extras_v,
                _ => 75.0 + extras_v,
            },
        }
    }

    fn is_inline_level(&self, id: NodeId, style: &ComputedStyle) -> bool {
        if self.doc.node(id).is_some_and(|node| node.is_text()) {
            return true;
        }
        if matches!(self.tag(id), Some("br") | Some("wbr")) {
            return true;
        }
        matches!(style.display, Display::Inline | Display::InlineBlock)
    }

    /// Fluxo normal: blocos empilhados e sequências inline em linhas.
    fn layout_flow(
        &mut self,
        id: NodeId,
        style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
        containing_height: Option<f32>,
    ) -> f32 {
        let mut cursor = content_y;
        let mut run: Vec<NodeId> = Vec::new();
        for child in self.children(id) {
            let child_style = self.style(child);
            if child_style.display == Display::None {
                self.clear_subtree(child);
                continue;
            }
            if self.is_inline_level(child, &child_style) {
                run.push(child);
                continue;
            }
            if !run.is_empty() {
                cursor += self.layout_inline_run(&run, style, content_x, cursor, content_width);
                run.clear();
            }
            let margin = child_style.margin.resolve(content_width);
            let (_, height) = self.layout_node(
                child,
                content_x,
                cursor,
                content_width,
                containing_height,
                WidthMode::Fill,
                None,
            );
            cursor += margin.top + height + margin.bottom;
        }
        if !run.is_empty() {
            cursor += self.layout_inline_run(&run, style, content_x, cursor, content_width);
        }
        cursor - content_y
    }

    /// Achata uma sequência inline em itens (palavras, caixas atômicas,
    /// quebras), medindo as caixas atômicas em posição provisória (0, 0).
    fn flatten_inline(
        &mut self,
        ids: &[NodeId],
        available_width: f32,
        owners: &mut Vec<NodeId>,
        items: &mut Vec<InlineItem>,
    ) {
        for id in ids {
            let style = self.style(*id);
            if style.display == Display::None {
                self.clear_subtree(*id);
                continue;
            }
            if let Some(text) = self
                .doc
                .node(*id)
                .and_then(|node| node.text())
                .map(str::to_string)
            {
                self.flatten_text(*id, &text, &style, available_width, owners, items);
                continue;
            }
            match self.tag(*id) {
                Some("br") => items.push(InlineItem {
                    kind: InlineItemKind::Break,
                    owners: owners.clone(),
                    space_before: false,
                }),
                Some("wbr") => {}
                _ if style.display == Display::InlineBlock
                    || matches!(
                        self.tag(*id),
                        Some("img")
                            | Some("input")
                            | Some("button")
                            | Some("select")
                            | Some("textarea")
                            | Some("video")
                            | Some("canvas")
                            | Some("svg")
                    ) =>
                {
                    let (width, height) = self.layout_node(
                        *id,
                        0.0,
                        0.0,
                        available_width,
                        None,
                        WidthMode::Shrink,
                        None,
                    );
                    items.push(InlineItem {
                        kind: InlineItemKind::Atomic {
                            node: *id,
                            width,
                            height,
                            margin: style.margin.resolve(available_width),
                        },
                        owners: owners.clone(),
                        space_before: false,
                    });
                }
                _ => {
                    owners.push(*id);
                    let children = self.children(*id);
                    self.flatten_inline(&children, available_width, owners, items);
                    owners.pop();
                }
            }
        }
    }

    fn flatten_text(
        &self,
        id: NodeId,
        text: &str,
        style: &ComputedStyle,
        available_width: f32,
        owners: &[NodeId],
        items: &mut Vec<InlineItem>,
    ) {
        let measure = |s: &str| self.measurer.measure(s, style.font_size, style.font_weight);
        let height = self.measurer.line_height(style);
        let push_word = |items: &mut Vec<InlineItem>, word: &str, space_before: bool| {
            items.push(InlineItem {
                kind: InlineItemKind::Word {
                    node: id,
                    text: word.to_string(),
                    style: style.clone(),
                    width: measure(word),
                    height,
                },
                owners: owners.to_vec(),
                space_before,
            });
        };
        if style.white_space == WhiteSpace::PreWrap {
            for (index, segment) in text.split('\n').enumerate() {
                if index > 0 {
                    items.push(InlineItem {
                        kind: InlineItemKind::Break,
                        owners: owners.to_vec(),
                        space_before: false,
                    });
                }
                let segment = segment.trim_end_matches('\r');
                if !segment.is_empty() {
                    for (piece_index, piece) in split_long_word(segment, available_width, &measure)
                        .into_iter()
                        .enumerate()
                    {
                        push_word(items, &piece, piece_index > 0);
                    }
                }
            }
            return;
        }
        let mut space_before = text.starts_with(|c: char| c.is_whitespace());
        for word in text.split_whitespace() {
            if style.white_space == WhiteSpace::Nowrap {
                push_word(items, word, space_before);
            } else {
                for (piece_index, piece) in split_long_word(word, available_width, &measure)
                    .into_iter()
                    .enumerate()
                {
                    push_word(items, &piece, space_before && piece_index == 0);
                }
            }
            space_before = true;
        }
    }

    /// Posiciona uma sequência inline em linhas quebradas por largura.
    fn layout_inline_run(
        &mut self,
        ids: &[NodeId],
        container_style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
    ) -> f32 {
        let mut items = Vec::new();
        let mut owners = Vec::new();
        self.flatten_inline(ids, content_width, &mut owners, &mut items);
        if items.is_empty() {
            return 0.0;
        }
        let nowrap = container_style.white_space == WhiteSpace::Nowrap;
        let container_line_height = self.measurer.line_height(container_style);

        // Agrupa em linhas (índices dos itens, largura e altura da linha).
        let mut lines: Vec<(Vec<usize>, f32, f32)> = Vec::new();
        let mut line: Vec<usize> = Vec::new();
        let mut line_width = 0.0f32;
        let mut line_height = container_line_height;
        for (index, item) in items.iter().enumerate() {
            if matches!(item.kind, InlineItemKind::Break) {
                lines.push((std::mem::take(&mut line), line_width, line_height));
                line_width = 0.0;
                line_height = container_line_height;
                continue;
            }
            let item_width = item.outer_width();
            let space = if line.is_empty() || !item.space_before {
                0.0
            } else {
                item.space_width(self.measurer)
            };
            if !nowrap && !line.is_empty() && line_width + space + item_width > content_width {
                lines.push((std::mem::take(&mut line), line_width, line_height));
                line_width = 0.0;
                line_height = container_line_height;
            }
            let space = if line.is_empty() || !item.space_before {
                0.0
            } else {
                item.space_width(self.measurer)
            };
            line_width += space + item_width;
            line_height = line_height.max(item.outer_height());
            line.push(index);
        }
        if !line.is_empty() || lines.is_empty() {
            lines.push((line, line_width, line_height));
        }

        // Posiciona cada linha e acumula fragmentos por nó.
        let mut unions: HashMap<NodeId, Rect> = HashMap::new();
        let mut text_lines: HashMap<NodeId, Vec<TextLine>> = HashMap::new();
        let mut cursor_y = content_y;
        for (line_items, line_width, line_height) in &lines {
            let offset = align_offset(container_style.text_align, content_width, *line_width);
            let mut cursor_x = content_x + offset;
            for (position, index) in line_items.iter().enumerate() {
                let item = &items[*index];
                if position > 0 && item.space_before {
                    cursor_x += item.space_width(self.measurer);
                }
                match &item.kind {
                    InlineItemKind::Word {
                        node,
                        text,
                        width,
                        height,
                        ..
                    } => {
                        let rect = Rect::new(
                            cursor_x,
                            cursor_y + (line_height - height).max(0.0),
                            *width,
                            *height,
                        );
                        merge_union(&mut unions, *node, rect);
                        for owner in &item.owners {
                            merge_union(&mut unions, *owner, rect);
                        }
                        let lines_of_node = text_lines.entry(*node).or_default();
                        let merged = match lines_of_node.last_mut() {
                            Some(last)
                                if (last.y - rect.y).abs() < 0.5
                                    && rect.x >= last.x + last.w - 0.5
                                    && rect.x - (last.x + last.w) < height.max(1.0) =>
                            {
                                if rect.x > last.x + last.w + 0.5 {
                                    last.text.push(' ');
                                }
                                last.text.push_str(text);
                                last.w = rect.right() - last.x;
                                true
                            }
                            _ => false,
                        };
                        if !merged {
                            lines_of_node.push(TextLine {
                                text: text.clone(),
                                x: rect.x,
                                y: rect.y,
                                w: rect.w,
                                h: rect.h,
                            });
                        }
                        cursor_x += width;
                    }
                    InlineItemKind::Atomic {
                        node,
                        width,
                        height,
                        margin,
                    } => {
                        let border_x = cursor_x + margin.left;
                        let border_y = cursor_y + (line_height - margin.bottom - height).max(0.0);
                        // A caixa foi medida em (0, 0); desloca para o lugar.
                        self.shift_subtree(*node, border_x, border_y);
                        let rect = Rect::new(border_x, border_y, *width, *height);
                        for owner in &item.owners {
                            merge_union(&mut unions, *owner, rect);
                        }
                        cursor_x += margin.horizontal() + width;
                    }
                    InlineItemKind::Break => {}
                }
            }
            cursor_y += line_height;
        }
        for (node, rect) in unions {
            let lines = text_lines.remove(&node).unwrap_or_default();
            self.set_box(node, rect, rect, lines);
        }
        cursor_y - content_y
    }

    /// Filhos visíveis que participam de flex/grid (texto só de espaços fora).
    fn container_items(&mut self, id: NodeId) -> Vec<NodeId> {
        let mut items = Vec::new();
        for child in self.children(id) {
            let style = self.style(child);
            if style.display == Display::None {
                self.clear_subtree(child);
                continue;
            }
            if let Some(text) = self.doc.node(child).and_then(|node| node.text()) {
                if text.trim().is_empty() {
                    self.clear_subtree(child);
                    continue;
                }
            }
            items.push(child);
        }
        items
    }

    fn layout_flex(
        &mut self,
        id: NodeId,
        style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
        containing_height: Option<f32>,
    ) -> f32 {
        let items = self.container_items(id);
        if items.is_empty() {
            return 0.0;
        }
        match style.flex_direction {
            FlexDirection::Row | FlexDirection::RowReverse => self.layout_flex_row(
                &items,
                style,
                content_x,
                content_y,
                content_width,
                containing_height,
            ),
            FlexDirection::Column | FlexDirection::ColumnReverse => self.layout_flex_column(
                &items,
                style,
                content_x,
                content_y,
                content_width,
                containing_height,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_flex_row(
        &mut self,
        items: &[NodeId],
        style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
        containing_height: Option<f32>,
    ) -> f32 {
        let gap = style
            .gap_column
            .resolve(content_width)
            .unwrap_or(0.0)
            .max(0.0);
        struct FlexItem {
            node: NodeId,
            style: ComputedStyle,
            margin: EdgesPx,
            width: f32,
            height: f32,
            x: f32,
        }
        let mut flex_items: Vec<FlexItem> = items
            .iter()
            .map(|node| {
                let item_style = self.style(*node);
                let margin = item_style.margin.resolve(content_width);
                let padding = item_style.padding.resolve(content_width);
                let extras = padding.horizontal() + item_style.border.width.max(0.0) * 2.0;
                let base = item_style
                    .flex_basis
                    .resolve(content_width)
                    .or_else(|| item_style.width.resolve(content_width))
                    .map(|w| match item_style.box_sizing {
                        BoxSizing::ContentBox => w + extras,
                        BoxSizing::BorderBox => w,
                    })
                    .unwrap_or_else(|| self.intrinsic_width(*node, content_width, 0));
                FlexItem {
                    node: *node,
                    style: item_style,
                    margin,
                    width: base.max(0.0),
                    height: 0.0,
                    x: 0.0,
                }
            })
            .collect();

        let gaps_total = gap * (flex_items.len().saturating_sub(1)) as f32;
        let outer_total: f32 = flex_items
            .iter()
            .map(|item| item.width + item.margin.horizontal())
            .sum::<f32>()
            + gaps_total;
        let free = content_width - outer_total;
        if free > 0.0 {
            let total_grow: f32 = flex_items.iter().map(|item| item.style.flex_grow).sum();
            if total_grow > 0.0 {
                for item in &mut flex_items {
                    item.width += free * item.style.flex_grow / total_grow;
                }
            }
        } else if free < 0.0 {
            let total_shrink: f32 = flex_items
                .iter()
                .map(|item| item.style.flex_shrink * item.width)
                .sum();
            if total_shrink > 0.0 {
                for item in &mut flex_items {
                    let reduction = (-free) * (item.style.flex_shrink * item.width) / total_shrink;
                    let min_width = item.style.min_width.resolve(content_width).unwrap_or(0.0);
                    item.width = (item.width - reduction).max(min_width).max(0.0);
                }
            }
        }
        let used: f32 = flex_items
            .iter()
            .map(|item| item.width + item.margin.horizontal())
            .sum::<f32>()
            + gaps_total;
        let remaining = (content_width - used).max(0.0);
        let (start_offset, extra_gap) =
            justify_offsets(style.justify_content, remaining, flex_items.len());

        // Posiciona (invertendo a ordem visual em row-reverse).
        let order: Vec<usize> = if style.flex_direction == FlexDirection::RowReverse {
            (0..flex_items.len()).rev().collect()
        } else {
            (0..flex_items.len()).collect()
        };
        let mut cursor_x = content_x + start_offset;
        for index in order {
            let (node, width, margin) = {
                let item = &flex_items[index];
                (item.node, item.width, item.margin)
            };
            let border_x = cursor_x + margin.left;
            let (_, height) = self.layout_node(
                node,
                border_x,
                content_y + margin.top,
                content_width,
                containing_height,
                WidthMode::Exact(width),
                None,
            );
            flex_items[index].x = border_x;
            flex_items[index].height = height;
            cursor_x += margin.horizontal() + width + gap + extra_gap;
        }

        let cross = containing_height.unwrap_or_else(|| {
            flex_items
                .iter()
                .map(|item| item.height + item.margin.vertical())
                .fold(0.0f32, f32::max)
        });
        // Alinhamento transversal.
        for item in &flex_items {
            let align = item.style.align_self.unwrap_or(style.align_items);
            let outer_height = item.height + item.margin.vertical();
            match align {
                AlignItems::Stretch if item.style.height.is_auto() => {
                    let forced = (cross - item.margin.vertical()).max(0.0);
                    if (forced - item.height).abs() > 0.5 {
                        self.layout_node(
                            item.node,
                            item.x,
                            content_y + item.margin.top,
                            content_width,
                            containing_height,
                            WidthMode::Exact(item.width),
                            Some(forced),
                        );
                    }
                }
                AlignItems::Center => {
                    self.shift_subtree(item.node, 0.0, (cross - outer_height) / 2.0);
                }
                AlignItems::End => {
                    self.shift_subtree(item.node, 0.0, cross - outer_height);
                }
                _ => {}
            }
        }
        cross
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_flex_column(
        &mut self,
        items: &[NodeId],
        style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
        containing_height: Option<f32>,
    ) -> f32 {
        let gap_basis = containing_height.unwrap_or(content_width);
        let gap = style.gap_row.resolve(gap_basis).unwrap_or(0.0).max(0.0);
        let order: Vec<NodeId> = if style.flex_direction == FlexDirection::ColumnReverse {
            items.iter().rev().copied().collect()
        } else {
            items.to_vec()
        };
        struct Placed {
            node: NodeId,
            style: ComputedStyle,
            margin: EdgesPx,
            width: f32,
        }
        let mut placed: Vec<Placed> = Vec::new();
        let mut cursor_y = content_y;
        for node in &order {
            let item_style = self.style(*node);
            let margin = item_style.margin.resolve(content_width);
            let align = item_style.align_self.unwrap_or(style.align_items);
            let stretch = align == AlignItems::Stretch && item_style.width.is_auto();
            let (width, height) = if stretch || !item_style.width.is_auto() {
                self.layout_node(
                    *node,
                    content_x,
                    cursor_y,
                    content_width,
                    containing_height,
                    WidthMode::Fill,
                    None,
                )
            } else {
                self.layout_node(
                    *node,
                    content_x + margin.left,
                    cursor_y + margin.top,
                    content_width,
                    containing_height,
                    WidthMode::Shrink,
                    None,
                )
            };
            placed.push(Placed {
                node: *node,
                style: item_style,
                margin,
                width,
            });
            cursor_y += margin.vertical() + height + gap;
        }
        let total_height = (cursor_y - content_y - gap).max(0.0);

        // justify-content distribui a sobra vertical (altura definida).
        let (start_offset, extra_gap) = match containing_height {
            Some(height) if height > total_height => {
                justify_offsets(style.justify_content, height - total_height, placed.len())
            }
            _ => (0.0, 0.0),
        };
        for (index, item) in placed.iter().enumerate() {
            let dy = start_offset + extra_gap * index as f32;
            let align = item.style.align_self.unwrap_or(style.align_items);
            let outer_width = item.width + item.margin.horizontal();
            let dx = match align {
                AlignItems::Center => (content_width - outer_width).max(0.0) / 2.0,
                AlignItems::End => (content_width - outer_width).max(0.0),
                _ => 0.0,
            };
            self.shift_subtree(item.node, dx, dy);
        }
        containing_height.unwrap_or(total_height)
    }

    fn layout_grid(
        &mut self,
        id: NodeId,
        style: &ComputedStyle,
        content_x: f32,
        content_y: f32,
        content_width: f32,
        containing_height: Option<f32>,
    ) -> f32 {
        let items = self.container_items(id);
        if items.is_empty() {
            return 0.0;
        }
        let tracks = if style.grid_template_columns.is_empty() {
            vec![GridTrack::Fr(1.0)]
        } else {
            style.grid_template_columns.clone()
        };
        let columns = tracks.len();
        let gap_column = style
            .gap_column
            .resolve(content_width)
            .unwrap_or(0.0)
            .max(0.0);
        let gap_row = style
            .gap_row
            .resolve(containing_height.unwrap_or(content_width))
            .unwrap_or(0.0)
            .max(0.0);

        // Largura de cada coluna.
        let mut widths = vec![0.0f32; columns];
        let mut fixed_total = gap_column * (columns.saturating_sub(1)) as f32;
        let mut total_fr = 0.0f32;
        for (index, track) in tracks.iter().enumerate() {
            match track {
                GridTrack::Px(px) => {
                    widths[index] = *px;
                    fixed_total += px;
                }
                GridTrack::Percent(percent) => {
                    widths[index] = content_width * percent / 100.0;
                    fixed_total += widths[index];
                }
                GridTrack::Auto => {
                    let widest = items
                        .iter()
                        .enumerate()
                        .filter(|(item_index, _)| item_index % columns == index)
                        .map(|(_, node)| self.intrinsic_width(*node, content_width, 0))
                        .fold(0.0f32, f32::max)
                        .min(content_width);
                    widths[index] = widest;
                    fixed_total += widest;
                }
                GridTrack::Fr(fr) => total_fr += fr,
            }
        }
        if total_fr > 0.0 {
            let remaining = (content_width - fixed_total).max(0.0);
            for (index, track) in tracks.iter().enumerate() {
                if let GridTrack::Fr(fr) = track {
                    widths[index] = remaining * fr / total_fr;
                }
            }
        }

        let mut cursor_y = content_y;
        for row_items in items.chunks(columns) {
            struct Placed {
                node: NodeId,
                style: ComputedStyle,
                margin: EdgesPx,
                x: f32,
                width: f32,
                height: f32,
            }
            let mut placed: Vec<Placed> = Vec::new();
            let mut cursor_x = content_x;
            for (column, node) in row_items.iter().enumerate() {
                let item_style = self.style(*node);
                let margin = item_style.margin.resolve(content_width);
                let column_width = widths.get(column).copied().unwrap_or(0.0);
                let specified = item_style.width.resolve(content_width).map(|w| {
                    let padding = item_style.padding.resolve(content_width);
                    let extras = padding.horizontal() + item_style.border.width.max(0.0) * 2.0;
                    match item_style.box_sizing {
                        BoxSizing::ContentBox => w + extras,
                        BoxSizing::BorderBox => w,
                    }
                });
                let width = specified
                    .unwrap_or_else(|| column_width - margin.horizontal())
                    .clamp(0.0, column_width.max(0.0));
                let border_x = cursor_x + margin.left;
                let (_, height) = self.layout_node(
                    *node,
                    border_x,
                    cursor_y + margin.top,
                    content_width,
                    containing_height,
                    WidthMode::Exact(width),
                    None,
                );
                placed.push(Placed {
                    node: *node,
                    style: item_style,
                    margin,
                    x: border_x,
                    width,
                    height,
                });
                cursor_x += column_width + gap_column;
            }
            let row_height = placed
                .iter()
                .map(|item| item.height + item.margin.vertical())
                .fold(0.0f32, f32::max);
            for item in &placed {
                let align = item.style.align_self.unwrap_or(style.align_items);
                let outer_height = item.height + item.margin.vertical();
                match align {
                    AlignItems::Stretch if item.style.height.is_auto() => {
                        let forced = (row_height - item.margin.vertical()).max(0.0);
                        if (forced - item.height).abs() > 0.5 {
                            self.layout_node(
                                item.node,
                                item.x,
                                cursor_y + item.margin.top,
                                content_width,
                                containing_height,
                                WidthMode::Exact(item.width),
                                Some(forced),
                            );
                        }
                    }
                    AlignItems::Center => {
                        self.shift_subtree(item.node, 0.0, (row_height - outer_height) / 2.0);
                    }
                    AlignItems::End => {
                        self.shift_subtree(item.node, 0.0, row_height - outer_height);
                    }
                    _ => {}
                }
            }
            cursor_y += row_height + gap_row;
        }
        (cursor_y - content_y - gap_row).max(0.0)
    }

    /// Largura intrínseca (max-content aproximada) da caixa de borda.
    fn intrinsic_width(&self, id: NodeId, available_width: f32, depth: usize) -> f32 {
        if depth > 64 {
            return 0.0;
        }
        let style = self.style(id);
        if style.display == Display::None {
            return 0.0;
        }
        if let Some(text) = self.doc.node(id).and_then(|node| node.text()) {
            return text
                .split('\n')
                .map(|line| {
                    let line = if style.white_space == WhiteSpace::PreWrap {
                        line.to_string()
                    } else {
                        collapse_whitespace(line)
                    };
                    self.measurer
                        .measure(&line, style.font_size, style.font_weight)
                })
                .fold(0.0f32, f32::max);
        }
        let padding = style.padding.resolve(available_width);
        let extras = padding.horizontal() + style.border.width.max(0.0) * 2.0;
        let to_border_box = |value: f32| match style.box_sizing {
            BoxSizing::ContentBox => value + extras,
            BoxSizing::BorderBox => value,
        };
        if let Some(width) = style.width.resolve(available_width) {
            return to_border_box(width).max(0.0);
        }
        let tag = self.tag(id).unwrap_or("");
        let fixed = match tag {
            "img" => Some(
                self.attr(id, "width")
                    .and_then(|value| value.trim().trim_end_matches("px").parse::<f32>().ok())
                    .filter(|value| *value > 0.0)
                    .unwrap_or(100.0)
                    + extras,
            ),
            "input" => {
                let input_type = self.attr(id, "type").unwrap_or("text");
                if input_type.eq_ignore_ascii_case("checkbox")
                    || input_type.eq_ignore_ascii_case("radio")
                {
                    Some(20.0)
                } else if input_type.eq_ignore_ascii_case("submit")
                    || input_type.eq_ignore_ascii_case("button")
                {
                    let label = self.attr(id, "value").unwrap_or("Enviar");
                    Some(
                        self.measurer
                            .measure(label, style.font_size, style.font_weight)
                            + extras,
                    )
                } else {
                    Some(180.0 + extras)
                }
            }
            "select" => Some(160.0 + extras),
            "textarea" => Some(220.0 + extras),
            _ => None,
        };
        if let Some(width) = fixed {
            return width.max(0.0);
        }

        let children: Vec<NodeId> = self
            .children(id)
            .into_iter()
            .filter(|child| self.style(*child).display != Display::None)
            .collect();
        let child_outer = |child: &NodeId| {
            let child_style = self.style(*child);
            let margin = child_style.margin.resolve(available_width);
            self.intrinsic_width(*child, available_width, depth + 1) + margin.horizontal()
        };
        let content = match style.display {
            Display::Flex
                if matches!(
                    style.flex_direction,
                    FlexDirection::Row | FlexDirection::RowReverse
                ) =>
            {
                let gap = style.gap_column.resolve(available_width).unwrap_or(0.0);
                children.iter().map(child_outer).sum::<f32>()
                    + gap * (children.len().saturating_sub(1)) as f32
            }
            Display::Grid if !style.grid_template_columns.is_empty() => {
                let columns = style.grid_template_columns.len();
                let gap = style.gap_column.resolve(available_width).unwrap_or(0.0);
                let mut total = gap * (columns.saturating_sub(1)) as f32;
                for (index, track) in style.grid_template_columns.iter().enumerate() {
                    total += match track {
                        GridTrack::Px(px) => *px,
                        GridTrack::Percent(percent) => available_width * percent / 100.0,
                        GridTrack::Fr(_) | GridTrack::Auto => children
                            .iter()
                            .enumerate()
                            .filter(|(item_index, _)| item_index % columns == index)
                            .map(|(_, child)| child_outer(child))
                            .fold(0.0f32, f32::max),
                    };
                }
                total
            }
            _ => {
                // Bloco: maior entre filhos de bloco e sequências inline.
                let mut widest = 0.0f32;
                let mut run = 0.0f32;
                for child in &children {
                    let child_style = self.style(*child);
                    if self.is_inline_level(*child, &child_style) {
                        run += child_outer(child);
                    } else {
                        widest = widest.max(run).max(child_outer(child));
                        run = 0.0;
                    }
                }
                widest.max(run)
            }
        };
        let mut width = content + extras;
        if let Some(max) = style.max_width.resolve(available_width) {
            width = width.min(to_border_box(max));
        }
        if let Some(min) = style.min_width.resolve(available_width) {
            width = width.max(to_border_box(min));
        }
        width.max(0.0)
    }
}

#[allow(clippy::large_enum_variant)] // itens inline de vida curta
enum InlineItemKind {
    Word {
        node: NodeId,
        text: String,
        style: ComputedStyle,
        width: f32,
        height: f32,
    },
    Atomic {
        node: NodeId,
        width: f32,
        height: f32,
        margin: EdgesPx,
    },
    Break,
}

struct InlineItem {
    kind: InlineItemKind,
    /// Elementos inline ancestrais (para a caixa de união deles).
    owners: Vec<NodeId>,
    space_before: bool,
}

impl InlineItem {
    fn outer_width(&self) -> f32 {
        match &self.kind {
            InlineItemKind::Word { width, .. } => *width,
            InlineItemKind::Atomic { width, margin, .. } => width + margin.horizontal(),
            InlineItemKind::Break => 0.0,
        }
    }

    fn outer_height(&self) -> f32 {
        match &self.kind {
            InlineItemKind::Word { height, .. } => *height,
            InlineItemKind::Atomic { height, margin, .. } => height + margin.vertical(),
            InlineItemKind::Break => 0.0,
        }
    }

    fn space_width(&self, measurer: &dyn TextMeasurer) -> f32 {
        match &self.kind {
            InlineItemKind::Word { style, .. } => {
                measurer.measure(" ", style.font_size, style.font_weight)
            }
            _ => 0.0,
        }
    }
}

fn merge_union(unions: &mut HashMap<NodeId, Rect>, node: NodeId, rect: Rect) {
    unions
        .entry(node)
        .and_modify(|existing| *existing = existing.union(rect))
        .or_insert(rect);
}

fn align_offset(align: TextAlign, available: f32, width: f32) -> f32 {
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Center => ((available - width) / 2.0).max(0.0),
        TextAlign::Right => (available - width).max(0.0),
    }
}

/// `(deslocamento inicial, espaço extra entre itens)` para o
/// `justify-content`, dada a sobra do eixo principal.
fn justify_offsets(justify: JustifyContent, free: f32, count: usize) -> (f32, f32) {
    if count == 0 || free <= 0.0 {
        return (0.0, 0.0);
    }
    match justify {
        JustifyContent::Start => (0.0, 0.0),
        JustifyContent::Center => (free / 2.0, 0.0),
        JustifyContent::End => (free, 0.0),
        JustifyContent::SpaceBetween => {
            if count > 1 {
                (0.0, free / (count - 1) as f32)
            } else {
                (0.0, 0.0)
            }
        }
        JustifyContent::SpaceAround => {
            let unit = free / count as f32;
            (unit / 2.0, unit)
        }
        JustifyContent::SpaceEvenly => {
            let unit = free / (count + 1) as f32;
            (unit, unit)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::{compute_styles, telegram_theme_light, Stylesheet};

    fn render(html: &str, css: &str, width: f32) -> (Document, LayoutResult) {
        let doc = Document::parse(html);
        let sheet = Stylesheet::parse(css);
        let styles = compute_styles(&doc, &sheet, &telegram_theme_light());
        let result = layout(&doc, &styles, width);
        (doc, result)
    }

    fn rect_of(doc: &Document, result: &LayoutResult, selector: &str) -> Rect {
        let node = doc.query_selector(selector).expect("seletor");
        result.get(node).expect("caixa").rect
    }

    fn approx(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.6,
            "esperado {expected}, veio {actual}"
        );
    }

    #[test]
    fn bloco_empilha_com_padding_e_centraliza() {
        let (doc, result) = render(
            r#"<body><div class="caixa"><p class="a">um</p><p class="b">dois</p></div></body>"#,
            ".caixa { max-width: 200px; margin: 0 auto; padding: 10px; }
             p { margin: 0; height: 30px; }",
            400.0,
        );
        let caixa = rect_of(&doc, &result, ".caixa");
        // max-width 200 + padding 20 = 220, centralizado em 400 -> x=90.
        approx(caixa.w, 220.0);
        approx(caixa.x, 90.0);
        approx(caixa.h, 80.0);
        let a = rect_of(&doc, &result, ".a");
        let b = rect_of(&doc, &result, ".b");
        approx(a.y, 10.0);
        approx(b.y, 40.0);
        approx(a.w, 200.0);
    }

    #[test]
    fn flex_linha_space_between_gap_e_grow() {
        let (doc, result) = render(
            r#"<div class="linha"><div class="i"></div><div class="i"></div><div class="i"></div></div>"#,
            ".linha { display: flex; justify-content: space-between; gap: 10px; }
             .i { width: 50px; height: 20px; }",
            300.0,
        );
        let items = doc.query_selector_all(".i");
        let xs: Vec<f32> = items
            .iter()
            .map(|node| result.get(*node).expect("caixa").rect.x)
            .collect();
        assert_eq!(xs, vec![0.0, 125.0, 250.0]);

        let (doc, result) = render(
            r#"<div class="linha"><div class="g"></div><div class="g"></div></div>"#,
            ".linha { display: flex; gap: 20px; } .g { flex: 1; height: 10px; }",
            300.0,
        );
        let items = doc.query_selector_all(".g");
        approx(result.get(items[0]).expect("caixa").rect.w, 140.0);
        approx(result.get(items[1]).expect("caixa").rect.x, 160.0);
    }

    #[test]
    fn flex_coluna_align_center_e_justify() {
        let (doc, result) = render(
            r#"<div class="col"><div class="i"></div><div class="i"></div></div>"#,
            ".col { display: flex; flex-direction: column; align-items: center;
                    justify-content: center; height: 200px; gap: 10px; }
             .i { width: 60px; height: 30px; }",
            300.0,
        );
        let items = doc.query_selector_all(".i");
        let first = result.get(items[0]).expect("caixa").rect;
        let second = result.get(items[1]).expect("caixa").rect;
        approx(first.x, 120.0);
        // Total 70, sobra 130, centro -> começa em 65.
        approx(first.y, 65.0);
        approx(second.y, 105.0);
    }

    #[test]
    fn grid_colunas_fr_e_px() {
        let (doc, result) = render(
            r#"<div class="grade"><div class="c"></div><div class="c"></div>
               <div class="c"></div><div class="c"></div></div>"#,
            ".grade { display: grid; grid-template-columns: 1fr 2fr; gap: 10px; }
             .c { height: 40px; }",
            310.0,
        );
        let cells = doc.query_selector_all(".c");
        let rects: Vec<Rect> = cells
            .iter()
            .map(|node| result.get(*node).expect("caixa").rect)
            .collect();
        approx(rects[0].w, 100.0);
        approx(rects[1].x, 110.0);
        approx(rects[1].w, 200.0);
        // Segunda linha abaixo da primeira + gap.
        approx(rects[2].y, 50.0);
        approx(result.content_height, 90.0);
    }

    #[test]
    fn texto_quebra_em_linhas() {
        let style = ComputedStyle::default();
        let lines = wrap_text(
            "um texto bem mais longo que a largura disponivel aqui",
            100.0,
            &style,
            &EstimatedTextMeasurer,
        );
        assert!(lines.len() >= 3, "linhas: {lines:?}");

        let (doc, result) = render(
            "<p>um texto bem mais longo que a largura disponivel aqui</p>",
            "p { margin: 0; width: 100px; }",
            400.0,
        );
        let p = rect_of(&doc, &result, "p");
        // Pelo menos 3 linhas de 20px (16 * 1.25).
        assert!(p.h >= 60.0, "altura do parágrafo: {}", p.h);
        let text_node = doc
            .nodes()
            .iter()
            .find(|node| node.is_text())
            .expect("texto")
            .id;
        let text_box = result.get(text_node).expect("caixa do texto");
        assert!(text_box.text_lines.len() >= 3);
    }

    #[test]
    fn imagem_placeholder_e_proporcao_botao_e_input() {
        let (doc, result) = render(
            r#"<div><img class="sem"><img class="com" width="200" height="100">
               <button>Comprar</button><input type="text"></div>"#,
            ".com { width: 100px; display: block; } .sem { display: block; }",
            400.0,
        );
        let sem = rect_of(&doc, &result, ".sem");
        approx(sem.w, 100.0);
        approx(sem.h, 75.0);
        let com = rect_of(&doc, &result, ".com");
        approx(com.w, 100.0);
        approx(com.h, 50.0);
        let button = rect_of(&doc, &result, "button");
        assert!(button.h >= 36.0, "altura do botão: {}", button.h);
        assert!(button.w > 50.0, "largura do botão: {}", button.w);
        let input = rect_of(&doc, &result, "input");
        assert!(input.h >= 40.0, "altura do input: {}", input.h);
    }

    #[test]
    fn display_none_sem_caixa_e_altura_total() {
        let (doc, result) = render(
            r#"<div class="a"></div><div class="oculta"></div><div class="b"></div>"#,
            ".a { height: 10px; } .oculta { display: none; height: 999px; }
             .b { height: 20px; }",
            200.0,
        );
        let oculta = doc.query_selector(".oculta").expect("oculta");
        assert!(result.get(oculta).is_none());
        approx(rect_of(&doc, &result, ".b").y, 10.0);
        approx(result.content_height, 30.0);
    }
}

//! Subset de CSS para Mini Apps: parser, cascata e estilos computados.
//!
//! Suporta os seletores do módulo [`crate::dom`] (`#id`, `.classe`, `tag`,
//! `tag.classe`, descendente, `*`, `[atributo]`, `:root`), estilo inline,
//! `!important`, especificidade e ordem de declaração. Propriedades fora do
//! subset são ignoradas silenciosamente, como um navegador faz com o que não
//! conhece.
//!
//! Variáveis `var(--tg-theme-*)` são resolvidas a partir do mapa de tema
//! passado para [`compute_styles`] (use [`telegram_theme_light`] /
//! [`telegram_theme_dark`] como base). Variáveis definidas em `:root` pela
//! própria página também são honradas. `var(--x, fallback)` usa o fallback
//! quando a variável não existe.
//!
//! Propriedades entendidas: `display` (block/flex/grid/none/inline/
//! inline-block), `flex-direction`, `justify-content`, `align-items`,
//! `align-self`, `flex`/`flex-grow`/`flex-shrink`/`flex-basis`, `gap`,
//! `grid-template-columns` (px/%/fr/auto, `repeat()`), `width`/`height`/
//! `min-*`/`max-*`, `padding`/`margin` (shorthand e lados), `background`/
//! `background-color`, `color`, `font-size`, `font-weight`, `font-family`,
//! `font` (parcial), `line-height`, `text-align`, `text-decoration`,
//! `border`/`border-width`/`border-color`, `border-radius`, `box-sizing`,
//! `white-space`, `opacity` e `visibility`.

use std::collections::HashMap;

use crate::dom::{Document, Element, NodeKind, Selector};

/// Mapa de variáveis de tema, ex.: `"--tg-theme-bg-color" -> "#ffffff"`.
///
/// As chaves incluem o prefixo `--`. Valores são strings CSS cruas.
pub type ThemeVars = HashMap<String, String>;

/// Tema claro padrão do Telegram (valores de `Telegram.WebApp.themeParams`).
pub fn telegram_theme_light() -> ThemeVars {
    theme_from_pairs(&[
        ("--tg-theme-bg-color", "#ffffff"),
        ("--tg-theme-text-color", "#000000"),
        ("--tg-theme-hint-color", "#999999"),
        ("--tg-theme-link-color", "#2481cc"),
        ("--tg-theme-button-color", "#2481cc"),
        ("--tg-theme-button-text-color", "#ffffff"),
        ("--tg-theme-secondary-bg-color", "#f1f1f1"),
        ("--tg-theme-header-bg-color", "#ffffff"),
        ("--tg-theme-accent-text-color", "#2481cc"),
        ("--tg-theme-section-bg-color", "#ffffff"),
        ("--tg-theme-section-header-text-color", "#6d6d71"),
        ("--tg-theme-subtitle-text-color", "#999999"),
        ("--tg-theme-destructive-text-color", "#ff3b30"),
        ("--tg-theme-section-separator-color", "#c8c7cc"),
        ("--tg-theme-bottom-bar-bg-color", "#ffffff"),
    ])
}

/// Tema escuro padrão do Telegram.
pub fn telegram_theme_dark() -> ThemeVars {
    theme_from_pairs(&[
        ("--tg-theme-bg-color", "#0e1621"),
        ("--tg-theme-text-color", "#ffffff"),
        ("--tg-theme-hint-color", "#708499"),
        ("--tg-theme-link-color", "#6ab3f3"),
        ("--tg-theme-button-color", "#5288c1"),
        ("--tg-theme-button-text-color", "#ffffff"),
        ("--tg-theme-secondary-bg-color", "#17212b"),
        ("--tg-theme-header-bg-color", "#17212b"),
        ("--tg-theme-accent-text-color", "#6ab3f3"),
        ("--tg-theme-section-bg-color", "#17212b"),
        ("--tg-theme-section-header-text-color", "#708499"),
        ("--tg-theme-subtitle-text-color", "#708499"),
        ("--tg-theme-destructive-text-color", "#ec3942"),
        ("--tg-theme-section-separator-color", "#101921"),
        ("--tg-theme-bottom-bar-bg-color", "#17212b"),
    ])
}

fn theme_from_pairs(pairs: &[(&str, &str)]) -> ThemeVars {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Cor RGBA de 8 bits por canal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Color {
    /// Vermelho 0–255.
    pub r: u8,
    /// Verde 0–255.
    pub g: u8,
    /// Azul 0–255.
    pub b: u8,
    /// Alfa 0–255 (255 = opaco).
    pub a: u8,
}

impl Color {
    /// Cor opaca a partir de componentes RGB.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    /// Preto opaco.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Branco opaco.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// Totalmente transparente.
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    /// Parseia uma cor CSS: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`,
    /// `rgb()`/`rgba()`, `hsl()`/`hsla()` e nomes comuns.
    ///
    /// Não resolve `var()` — use [`resolve_vars`] antes, ou
    /// [`Color::parse_with_vars`].
    pub fn parse(value: &str) -> Option<Color> {
        let value = value.trim().to_ascii_lowercase();
        if let Some(hex) = value.strip_prefix('#') {
            return parse_hex_color(hex);
        }
        if let Some(inner) =
            strip_function(&value, "rgb").or_else(|| strip_function(&value, "rgba"))
        {
            return parse_rgb_function(inner);
        }
        if let Some(inner) =
            strip_function(&value, "hsl").or_else(|| strip_function(&value, "hsla"))
        {
            return parse_hsl_function(inner);
        }
        named_color(&value)
    }

    /// Como [`Color::parse`], resolvendo `var()` com o mapa de tema antes.
    pub fn parse_with_vars(value: &str, vars: &ThemeVars) -> Option<Color> {
        Color::parse(&resolve_vars(value, vars))
    }
}

fn strip_function<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    let rest = value.strip_prefix(name)?.trim_start();
    let inner = rest.strip_prefix('(')?;
    inner.strip_suffix(')')
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    };
    let bytes = hex.as_bytes();
    let pair =
        |i: usize| -> Option<u8> { Some(digit(*bytes.get(i)?)? * 16 + digit(*bytes.get(i + 1)?)?) };
    match bytes.len() {
        3 | 4 => {
            let expand = |i: usize| digit(bytes[i]).map(|d| d * 17);
            Some(Color {
                r: expand(0)?,
                g: expand(1)?,
                b: expand(2)?,
                a: if bytes.len() == 4 { expand(3)? } else { 255 },
            })
        }
        6 | 8 => Some(Color {
            r: pair(0)?,
            g: pair(2)?,
            b: pair(4)?,
            a: if bytes.len() == 8 { pair(6)? } else { 255 },
        }),
        _ => None,
    }
}

/// Componentes de `rgb()`: separados por vírgula ou espaço, alfa após `/`.
fn split_components(inner: &str) -> Vec<String> {
    inner
        .replace('/', " ")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| part.to_string())
        .collect()
}

fn parse_channel(part: &str) -> Option<u8> {
    if let Some(percent) = part.strip_suffix('%') {
        let value: f32 = percent.parse().ok()?;
        Some((value.clamp(0.0, 100.0) * 255.0 / 100.0).round() as u8)
    } else {
        let value: f32 = part.parse().ok()?;
        Some(value.clamp(0.0, 255.0).round() as u8)
    }
}

fn parse_alpha(part: Option<&String>) -> u8 {
    match part {
        None => 255,
        Some(text) => {
            if let Some(percent) = text.strip_suffix('%') {
                percent
                    .parse::<f32>()
                    .map(|v| (v.clamp(0.0, 100.0) * 255.0 / 100.0).round() as u8)
                    .unwrap_or(255)
            } else {
                text.parse::<f32>()
                    .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
                    .unwrap_or(255)
            }
        }
    }
}

fn parse_rgb_function(inner: &str) -> Option<Color> {
    let parts = split_components(inner);
    if parts.len() < 3 {
        return None;
    }
    Some(Color {
        r: parse_channel(&parts[0])?,
        g: parse_channel(&parts[1])?,
        b: parse_channel(&parts[2])?,
        a: parse_alpha(parts.get(3)),
    })
}

fn parse_hsl_function(inner: &str) -> Option<Color> {
    let parts = split_components(inner);
    if parts.len() < 3 {
        return None;
    }
    let hue: f32 = parts[0].trim_end_matches("deg").parse().ok()?;
    let saturation: f32 = parts[1].strip_suffix('%')?.parse().ok()?;
    let lightness: f32 = parts[2].strip_suffix('%')?.parse().ok()?;
    let h = hue.rem_euclid(360.0) / 360.0;
    let s = (saturation / 100.0).clamp(0.0, 1.0);
    let l = (lightness / 100.0).clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = chroma * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = l - chroma / 2.0;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let channel = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(Color {
        r: channel(r),
        g: channel(g),
        b: channel(b),
        a: parse_alpha(parts.get(3)),
    })
}

fn named_color(name: &str) -> Option<Color> {
    let (r, g, b, a) = match name {
        "transparent" => (0, 0, 0, 0),
        "black" => (0, 0, 0, 255),
        "white" => (255, 255, 255, 255),
        "red" => (255, 0, 0, 255),
        "green" => (0, 128, 0, 255),
        "lime" => (0, 255, 0, 255),
        "blue" => (0, 0, 255, 255),
        "navy" => (0, 0, 128, 255),
        "teal" => (0, 128, 128, 255),
        "aqua" | "cyan" => (0, 255, 255, 255),
        "fuchsia" | "magenta" => (255, 0, 255, 255),
        "purple" => (128, 0, 128, 255),
        "maroon" => (128, 0, 0, 255),
        "olive" => (128, 128, 0, 255),
        "yellow" => (255, 255, 0, 255),
        "orange" => (255, 165, 0, 255),
        "pink" => (255, 192, 203, 255),
        "brown" => (165, 42, 42, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "darkgray" | "darkgrey" => (169, 169, 169, 255),
        "lightgray" | "lightgrey" => (211, 211, 211, 255),
        "silver" => (192, 192, 192, 255),
        "gold" => (255, 215, 0, 255),
        "coral" => (255, 127, 80, 255),
        "salmon" => (250, 128, 114, 255),
        "khaki" => (240, 230, 140, 255),
        "beige" => (245, 245, 220, 255),
        "ivory" => (255, 255, 240, 255),
        "lavender" => (230, 230, 250, 255),
        "turquoise" => (64, 224, 208, 255),
        "crimson" => (220, 20, 60, 255),
        "indigo" => (75, 0, 130, 255),
        "violet" => (238, 130, 238, 255),
        "skyblue" => (135, 206, 235, 255),
        "royalblue" => (65, 105, 225, 255),
        "seagreen" => (46, 139, 87, 255),
        "tomato" => (255, 99, 71, 255),
        "whitesmoke" => (245, 245, 245, 255),
        "gainsboro" => (220, 220, 220, 255),
        _ => return None,
    };
    Some(Color { r, g, b, a })
}

/// Substitui `var(--nome)` / `var(--nome, fallback)` usando `vars`.
///
/// Variável ausente sem fallback vira string vazia (a declaração que a usa
/// então não parseia e é ignorada). Repete até estabilizar, com teto de
/// iterações para variáveis que referenciam a si mesmas.
pub fn resolve_vars(value: &str, vars: &ThemeVars) -> String {
    let mut current = value.to_string();
    for _ in 0..8 {
        let Some(start) = current.find("var(") else {
            break;
        };
        let Some((inner, end)) = balanced_parens(&current, start + 3) else {
            break;
        };
        let (name, fallback) = match split_first_top_level_comma(inner) {
            Some((name, fallback)) => (name.trim(), Some(fallback.trim())),
            None => (inner.trim(), None),
        };
        let replacement = vars
            .get(name)
            .map(|v| v.as_str())
            .or(fallback)
            .unwrap_or("")
            .to_string();
        current = format!("{}{}{}", &current[..start], replacement, &current[end..]);
    }
    current
}

/// Dado o índice do `(` em `text`, retorna o conteúdo e o índice logo após
/// o `)` correspondente.
fn balanced_parens(text: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    for (i, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[open + 1..i], i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

fn split_first_top_level_comma(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (i, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => return Some((&text[..i], &text[i + 1..])),
            _ => {}
        }
    }
    None
}

/// Comprimento CSS: automático, pixels ou porcentagem da base de referência.
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub enum Length {
    #[default]
    /// `auto` (ou `none`/`max-content` etc. em propriedades de tamanho).
    Auto,
    /// Pixels já resolvidos (`em`/`rem` viram px com base 16 na leitura).
    Px(f32),
    /// Porcentagem (100 = 100% da base).
    Percent(f32),
}

impl Length {
    /// Parseia um comprimento: `12px`, `50%`, `1.5rem`, `0`, `auto`.
    pub fn parse(value: &str) -> Option<Length> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "auto" | "none" | "max-content" | "min-content" | "fit-content" | "inherit"
            | "initial" | "unset" => return Some(Length::Auto),
            _ => {}
        }
        for (suffix, factor) in [
            ("px", 1.0f32),
            ("rem", 16.0),
            ("em", 16.0),
            ("pt", 96.0 / 72.0),
            ("vw", f32::NAN),
            ("vh", f32::NAN),
        ] {
            if let Some(number) = value.strip_suffix(suffix) {
                let number: f32 = number.trim().parse().ok()?;
                return Some(if factor.is_nan() {
                    // vw/vh aproximados como % da base de referência.
                    Length::Percent(number)
                } else {
                    Length::Px(number * factor)
                });
            }
        }
        if let Some(number) = value.strip_suffix('%') {
            let number: f32 = number.trim().parse().ok()?;
            return Some(Length::Percent(number));
        }
        // Número puro é aceito como px (tolerância; CSS exige unidade, menos no 0).
        value.parse::<f32>().ok().map(Length::Px)
    }

    /// Resolve para pixels contra `basis`; `Auto` vira `None`.
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match self {
            Length::Auto => None,
            Length::Px(px) => Some(*px),
            Length::Percent(percent) => Some(basis * percent / 100.0),
        }
    }

    /// Verdadeiro se for `auto`.
    pub fn is_auto(&self) -> bool {
        matches!(self, Length::Auto)
    }
}

/// Os quatro lados de `padding`/`margin`, ainda como [`Length`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edges {
    /// Lado superior.
    pub top: Length,
    /// Lado direito.
    pub right: Length,
    /// Lado inferior.
    pub bottom: Length,
    /// Lado esquerdo.
    pub left: Length,
}

impl Default for Edges {
    fn default() -> Self {
        Edges {
            top: Length::Px(0.0),
            right: Length::Px(0.0),
            bottom: Length::Px(0.0),
            left: Length::Px(0.0),
        }
    }
}

impl Edges {
    /// Todos os lados iguais.
    pub fn all(value: Length) -> Edges {
        Edges {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Resolve os lados para pixels (`auto` vira 0) contra a largura do
    /// bloco contêiner, como manda o CSS para padding/margin em %.
    pub fn resolve(&self, basis: f32) -> EdgesPx {
        EdgesPx {
            top: self.top.resolve(basis).unwrap_or(0.0),
            right: self.right.resolve(basis).unwrap_or(0.0),
            bottom: self.bottom.resolve(basis).unwrap_or(0.0),
            left: self.left.resolve(basis).unwrap_or(0.0),
        }
    }
}

/// Os quatro lados já resolvidos em pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgesPx {
    /// Lado superior.
    pub top: f32,
    /// Lado direito.
    pub right: f32,
    /// Lado inferior.
    pub bottom: f32,
    /// Lado esquerdo.
    pub left: f32,
}

impl EdgesPx {
    /// Soma horizontal (esquerda + direita).
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    /// Soma vertical (topo + base).
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}

/// Borda uniforme (mesma largura/cor nos quatro lados, neste subset).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Border {
    /// Largura em pixels (0 = sem borda).
    pub width: f32,
    /// Cor, ou `None` para usar a cor do texto (`currentColor`).
    pub color: Option<Color>,
}

/// Tipo de exibição do elemento.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    /// Bloco que ocupa a largura disponível e empilha filhos.
    #[default]
    Block,
    /// Contêiner flexível (linha ou coluna).
    Flex,
    /// Grade de colunas.
    Grid,
    /// Não renderiza nem ocupa espaço.
    None,
    /// Fluxo inline (texto e elementos inline na mesma linha).
    Inline,
    /// Caixa atômica dentro do fluxo inline (botão, imagem, input…).
    InlineBlock,
}

/// Direção principal do flex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    /// Itens lado a lado.
    #[default]
    Row,
    /// Itens lado a lado, da direita para a esquerda.
    RowReverse,
    /// Itens empilhados.
    Column,
    /// Itens empilhados de baixo para cima.
    ColumnReverse,
}

/// Distribuição dos itens no eixo principal do flex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyContent {
    /// Agrupados no início.
    #[default]
    Start,
    /// Agrupados no centro.
    Center,
    /// Agrupados no fim.
    End,
    /// Espaço igual entre os itens, sem espaço nas pontas.
    SpaceBetween,
    /// Espaço igual ao redor de cada item.
    SpaceAround,
    /// Espaço igual entre itens e nas pontas.
    SpaceEvenly,
}

/// Alinhamento dos itens no eixo transversal do flex / linhas do grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignItems {
    /// No início do eixo transversal.
    Start,
    /// Centralizados.
    Center,
    /// No fim.
    End,
    /// Esticados para preencher (padrão do CSS).
    #[default]
    Stretch,
}

/// Alinhamento horizontal do texto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    /// À esquerda.
    #[default]
    Left,
    /// Centralizado.
    Center,
    /// À direita.
    Right,
}

/// Como `width`/`height` se relacionam com padding e borda.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxSizing {
    /// `width` é só o conteúdo (padrão do CSS).
    #[default]
    ContentBox,
    /// `width` inclui padding e borda.
    BorderBox,
}

/// Tratamento de espaços e quebras no texto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhiteSpace {
    /// Colapsa espaços e quebra linhas normalmente.
    #[default]
    Normal,
    /// Colapsa espaços, mas não quebra linhas.
    Nowrap,
    /// Preserva espaços e quebras, quebrando linhas longas.
    PreWrap,
}

/// Altura de linha: multiplicador do tamanho da fonte ou pixels fixos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    /// Múltiplo do `font-size`.
    Multiplier(f32),
    /// Valor fixo em pixels.
    Px(f32),
}

impl Default for LineHeight {
    fn default() -> Self {
        LineHeight::Multiplier(1.25)
    }
}

/// Uma trilha de `grid-template-columns`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrack {
    /// Largura fixa em pixels.
    Px(f32),
    /// Porcentagem da largura do contêiner.
    Percent(f32),
    /// Fração do espaço restante (`1fr`, `2fr`…).
    Fr(f32),
    /// Dimensionada pelo conteúdo mais largo da coluna.
    Auto,
}

/// Contexto de mídia para `@media`/`matchMedia`.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaContext {
    pub width: f32,
    pub height: f32,
    /// "light" | "dark".
    pub color_scheme: String,
    pub reduced_motion: bool,
}
impl Default for MediaContext {
    fn default() -> Self {
        MediaContext {
            width: 1024.0,
            height: 768.0,
            color_scheme: "light".to_string(),
            reduced_motion: false,
        }
    }
}
impl MediaContext {
    pub fn orientation(&self) -> &'static str {
        if self.height >= self.width {
            "portrait"
        } else {
            "landscape"
        }
    }
}

/// Avalia uma lista de media queries (vírgula = OU). Feature desconhecida
/// é falsa (honesto), `print` é falso, `screen`/`all` verdadeiros.
pub fn media_matches(query_list: &str, ctx: &MediaContext) -> bool {
    split_top_level(query_list, ',')
        .iter()
        .any(|q| media_query_matches(q.trim(), ctx))
}
fn media_query_matches(query: &str, ctx: &MediaContext) -> bool {
    let lower = query.to_ascii_lowercase();
    let mut rest = lower.trim();
    let mut negate = false;
    if let Some(r) = rest.strip_prefix("not ") {
        negate = true;
        rest = r.trim();
    }
    if let Some(r) = rest.strip_prefix("only ") {
        rest = r.trim();
    }
    // Tipo de mídia opcional antes do primeiro '(' ou 'and'.
    let mut result = true;
    let mut features_part = rest;
    if !rest.starts_with('(') {
        let type_end = rest
            .find(|c: char| c.is_whitespace() || c == '(')
            .unwrap_or(rest.len());
        let media_type = &rest[..type_end];
        result = matches!(media_type, "screen" | "all" | "");
        features_part = rest[type_end..].trim();
        if let Some(r) = features_part.strip_prefix("and ") {
            features_part = r.trim();
        }
    }
    if result && !features_part.is_empty() {
        // Features ligadas por 'and'; 'or' também aceito no nível simples.
        let or_parts: Vec<&str> = features_part.split(" or ").collect();
        result = or_parts.iter().any(|part| {
            part.split(" and ")
                .all(|feature| media_feature_matches(feature.trim(), ctx))
        });
    }
    result != negate
}
fn media_feature_matches(feature: &str, ctx: &MediaContext) -> bool {
    let inner = feature
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    let (name, value) = match inner.split_once(':') {
        Some((n, v)) => (n.trim(), Some(v.trim())),
        None => (inner, None),
    };
    let length = |v: Option<&str>| -> Option<f32> {
        match Length::parse(v?)? {
            Length::Px(px) => Some(px),
            _ => None,
        }
    };
    match name {
        "min-width" => length(value).is_some_and(|v| ctx.width >= v),
        "max-width" => length(value).is_some_and(|v| ctx.width <= v),
        "width" => length(value).is_some_and(|v| (ctx.width - v).abs() < 0.5),
        "min-height" => length(value).is_some_and(|v| ctx.height >= v),
        "max-height" => length(value).is_some_and(|v| ctx.height <= v),
        "height" => length(value).is_some_and(|v| (ctx.height - v).abs() < 0.5),
        "orientation" => value == Some(ctx.orientation()),
        "prefers-color-scheme" => value == Some(ctx.color_scheme.as_str()),
        "prefers-reduced-motion" => match value {
            Some("reduce") => ctx.reduced_motion,
            Some("no-preference") => !ctx.reduced_motion,
            None => ctx.reduced_motion,
            _ => false,
        },
        "hover" => matches!(value, Some("hover") | None),
        "pointer" => matches!(value, Some("fine") | Some("coarse")),
        "min-aspect-ratio" | "max-aspect-ratio" | "aspect-ratio" => {
            let Some((a, b)) = value.and_then(|v| v.split_once('/')) else {
                return false;
            };
            let (Ok(a), Ok(b)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>()) else {
                return false;
            };
            if b == 0.0 || ctx.height == 0.0 {
                return false;
            }
            let (want, have) = (a / b, ctx.width / ctx.height);
            match name {
                "min-aspect-ratio" => have >= want,
                "max-aspect-ratio" => have <= want,
                _ => (have - want).abs() < 0.01,
            }
        }
        _ => false,
    }
}

/// `transform` CSS decomposto (translate/scale/rotate/skew).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssTransform {
    pub translate_x: Length,
    pub translate_y: Length,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotate_deg: f32,
    pub skew_x_deg: f32,
    pub skew_y_deg: f32,
}
impl Default for CssTransform {
    fn default() -> Self {
        CssTransform {
            translate_x: Length::Px(0.0),
            translate_y: Length::Px(0.0),
            scale_x: 1.0,
            scale_y: 1.0,
            rotate_deg: 0.0,
            skew_x_deg: 0.0,
            skew_y_deg: 0.0,
        }
    }
}
impl CssTransform {
    pub fn is_identity(&self) -> bool {
        *self == CssTransform::default()
    }
    /// Aplica a um ponto em volta da origem (cx, cy); % de translate é
    /// relativo ao tamanho da caixa (w, h), como manda o CSS.
    pub fn apply(&self, x: f32, y: f32, cx: f32, cy: f32, w: f32, h: f32) -> (f32, f32) {
        let tx = self.translate_x.resolve(w).unwrap_or(0.0);
        let ty = self.translate_y.resolve(h).unwrap_or(0.0);
        let (mut px, mut py) = (x - cx, y - cy);
        px += py * self.skew_x_deg.to_radians().tan();
        py += px * self.skew_y_deg.to_radians().tan();
        px *= self.scale_x;
        py *= self.scale_y;
        let (sin, cos) = self.rotate_deg.to_radians().sin_cos();
        (cx + px * cos - py * sin + tx, cy + px * sin + py * cos + ty)
    }
    pub fn lerp(&self, other: &CssTransform, t: f32) -> CssTransform {
        let len = |a: Length, b: Length| -> Length {
            match (a, b) {
                (Length::Px(x), Length::Px(y)) => Length::Px(x + (y - x) * t),
                (Length::Percent(x), Length::Percent(y)) => Length::Percent(x + (y - x) * t),
                _ => {
                    if t < 0.5 {
                        a
                    } else {
                        b
                    }
                }
            }
        };
        let f = |a: f32, b: f32| a + (b - a) * t;
        CssTransform {
            translate_x: len(self.translate_x, other.translate_x),
            translate_y: len(self.translate_y, other.translate_y),
            scale_x: f(self.scale_x, other.scale_x),
            scale_y: f(self.scale_y, other.scale_y),
            rotate_deg: f(self.rotate_deg, other.rotate_deg),
            skew_x_deg: f(self.skew_x_deg, other.skew_x_deg),
            skew_y_deg: f(self.skew_y_deg, other.skew_y_deg),
        }
    }
}

pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color {
        r: ch(a.r, b.r),
        g: ch(a.g, b.g),
        b: ch(a.b, b.b),
        a: ch(a.a, b.a),
    }
}

/// Gradiente linear de fundo (`background: linear-gradient(...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct LinearGradient {
    pub angle_deg: f32,
    pub stops: Vec<(f32, Color)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TimingFunction {
    Linear,
    #[default]
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, bool),
}
impl TimingFunction {
    pub fn eval(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match *self {
            TimingFunction::Linear => t,
            TimingFunction::Ease => cubic_bezier(0.25, 0.1, 0.25, 1.0, t),
            TimingFunction::EaseIn => cubic_bezier(0.42, 0.0, 1.0, 1.0, t),
            TimingFunction::EaseOut => cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            TimingFunction::EaseInOut => cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
            TimingFunction::CubicBezier(x1, y1, x2, y2) => cubic_bezier(x1, y1, x2, y2, t),
            TimingFunction::Steps(n, jump_start) => {
                if n == 0 {
                    return t;
                }
                let step = (t * n as f32).floor();
                ((step + if jump_start { 1.0 } else { 0.0 }) / n as f32).min(1.0)
            }
        }
    }
    pub fn parse(value: &str) -> Option<TimingFunction> {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "linear" => Some(TimingFunction::Linear),
            "ease" => Some(TimingFunction::Ease),
            "ease-in" => Some(TimingFunction::EaseIn),
            "ease-out" => Some(TimingFunction::EaseOut),
            "ease-in-out" => Some(TimingFunction::EaseInOut),
            "step-start" => Some(TimingFunction::Steps(1, true)),
            "step-end" => Some(TimingFunction::Steps(1, false)),
            _ => {
                if let Some(inner) = strip_function(&v, "cubic-bezier") {
                    let parts: Vec<f32> = inner
                        .split(',')
                        .filter_map(|p| p.trim().parse().ok())
                        .collect();
                    if parts.len() == 4 {
                        return Some(TimingFunction::CubicBezier(
                            parts[0], parts[1], parts[2], parts[3],
                        ));
                    }
                }
                if let Some(inner) = strip_function(&v, "steps") {
                    let mut it = inner.split(',');
                    if let Some(n) = it.next().and_then(|p| p.trim().parse::<u32>().ok()) {
                        let jump_start = it.next().is_some_and(|p| {
                            p.trim().starts_with("jump-start") || p.trim() == "start"
                        });
                        return Some(TimingFunction::Steps(n, jump_start));
                    }
                }
                None
            }
        }
    }
}
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    // Resolve x(u)=t por Newton/bisseção e devolve y(u).
    let bez = |a: f32, b: f32, u: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let (mut lo, mut hi, mut u) = (0.0f32, 1.0f32, t);
    for _ in 0..24 {
        let x = bez(x1, x2, u);
        if (x - t).abs() < 0.0001 {
            break;
        }
        if x < t {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) / 2.0;
    }
    bez(y1, y2, u)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionSpec {
    pub property: String,
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub timing: TimingFunction,
}
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationSpec {
    pub name: String,
    pub duration_ms: f32,
    pub delay_ms: f32,
    /// `f32::INFINITY` = infinite.
    pub iterations: f32,
    pub direction: String,
    pub fill_mode: String,
    pub timing: TimingFunction,
    pub play_state_paused: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    pub offset: f32,
    pub declarations: Vec<Declaration>,
}
pub fn parse_time_ms(value: &str) -> Option<f32> {
    let v = value.trim().to_ascii_lowercase();
    if let Some(n) = v.strip_suffix("ms") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = v.strip_suffix('s') {
        n.trim().parse::<f32>().ok().map(|s| s * 1000.0)
    } else {
        None
    }
}

/// Estilo final de um nó, depois da cascata e da herança.
///
/// Há um `ComputedStyle` por nó do documento, no mesmo índice do
/// [`NodeId`]; nós de texto herdam as propriedades de texto do pai.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    /// `display`.
    pub display: Display,
    /// `flex-direction`.
    pub flex_direction: FlexDirection,
    /// `justify-content`.
    pub justify_content: JustifyContent,
    /// `align-items`.
    pub align_items: AlignItems,
    /// `align-self`, se declarado (sobrepõe `align-items` do pai).
    pub align_self: Option<AlignItems>,
    /// `flex-grow`.
    pub flex_grow: f32,
    /// `flex-shrink`.
    pub flex_shrink: f32,
    /// `flex-basis`.
    pub flex_basis: Length,
    /// `row-gap`.
    pub gap_row: Length,
    /// `column-gap`.
    pub gap_column: Length,
    /// `grid-template-columns` (vazio = uma coluna).
    pub grid_template_columns: Vec<GridTrack>,
    /// `width`.
    pub width: Length,
    /// `height`.
    pub height: Length,
    /// `min-width`.
    pub min_width: Length,
    /// `max-width` (`Auto` = sem limite).
    pub max_width: Length,
    /// `min-height`.
    pub min_height: Length,
    /// `max-height` (`Auto` = sem limite).
    pub max_height: Length,
    /// `padding`.
    pub padding: Edges,
    /// `margin` (lados podem ser `auto` para centralizar).
    pub margin: Edges,
    /// `border` uniforme.
    pub border: Border,
    /// `border-radius` em pixels (valor único).
    pub border_radius: f32,
    /// `background-color`; `None` = transparente.
    pub background_color: Option<Color>,
    /// `color` do texto (herdado).
    pub color: Color,
    /// `font-size` em pixels (herdado).
    pub font_size: f32,
    /// `font-weight` numérico 100–900 (herdado).
    pub font_weight: u16,
    /// `font-family` como declarado (herdado).
    pub font_family: Option<String>,
    /// `text-align` (herdado).
    pub text_align: TextAlign,
    /// `line-height` (herdado).
    pub line_height: LineHeight,
    /// Sublinhado de `text-decoration: underline`.
    pub underline: bool,
    /// `box-sizing`.
    pub box_sizing: BoxSizing,
    /// `white-space` (herdado).
    pub white_space: WhiteSpace,
    /// `opacity` 0–1.
    pub opacity: f32,
    /// `visibility: visible` (falso mantém o espaço, só não desenha).
    pub visible: bool,
    /// `transform` decomposto.
    pub transform: CssTransform,
    /// `transform-origin` em frações da caixa (0–1).
    pub transform_origin: (f32, f32),
    /// `transition` (lista).
    pub transitions: Vec<TransitionSpec>,
    /// `animation` (lista).
    pub animations: Vec<AnimationSpec>,
    /// `background: linear-gradient(...)`, se houver.
    pub background_gradient: Option<LinearGradient>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        ComputedStyle {
            display: Display::Block,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Stretch,
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            gap_row: Length::Px(0.0),
            gap_column: Length::Px(0.0),
            grid_template_columns: Vec::new(),
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Px(0.0),
            max_width: Length::Auto,
            min_height: Length::Px(0.0),
            max_height: Length::Auto,
            padding: Edges::default(),
            margin: Edges::default(),
            border: Border::default(),
            border_radius: 0.0,
            background_color: None,
            color: Color::BLACK,
            font_size: 16.0,
            font_weight: 400,
            font_family: None,
            text_align: TextAlign::Left,
            line_height: LineHeight::default(),
            underline: false,
            box_sizing: BoxSizing::ContentBox,
            white_space: WhiteSpace::Normal,
            opacity: 1.0,
            visible: true,
            transform: CssTransform::default(),
            transform_origin: (0.5, 0.5),
            transitions: Vec::new(),
            animations: Vec::new(),
            background_gradient: None,
        }
    }
}

impl ComputedStyle {
    /// Altura de uma linha de texto em pixels.
    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Multiplier(factor) => self.font_size * factor,
            LineHeight::Px(px) => px,
        }
    }

    /// Estilo herdado do pai: só as propriedades que o CSS herda, o resto
    /// volta ao padrão. É o ponto de partida da cascata de cada nó.
    fn inherited_from(parent: &ComputedStyle) -> ComputedStyle {
        ComputedStyle {
            color: parent.color,
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_family: parent.font_family.clone(),
            text_align: parent.text_align,
            line_height: parent.line_height,
            white_space: parent.white_space,
            visible: parent.visible,
            ..ComputedStyle::default()
        }
    }
}

/// Uma declaração `propriedade: valor`, com flag de `!important`.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// Nome da propriedade em minúsculas (ex.: `"background-color"`).
    pub property: String,
    /// Valor cru, ainda sem resolver `var()`.
    pub value: String,
    /// Verdadeiro se declarado com `!important`.
    pub important: bool,
}

/// Uma regra `seletores { declarações }` da folha de estilos.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    /// Seletores da regra (lista separada por vírgula).
    pub selectors: Vec<Selector>,
    /// Declarações do bloco.
    pub declarations: Vec<Declaration>,
    /// Posição da regra na folha (desempate da cascata).
    pub order: usize,
    /// Queries `@media` envolventes (todas precisam casar; vazio = sempre).
    pub media: Vec<String>,
}

/// Folha de estilos parseada.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stylesheet {
    /// Regras em ordem de aparição.
    pub rules: Vec<Rule>,
    /// `@keyframes` por nome.
    pub keyframes: HashMap<String, Vec<Keyframe>>,
}

impl Stylesheet {
    /// Parseia CSS tolerante: comentários removidos, `@media` (aninhado),
    /// `@keyframes` e `@supports` entendidos; outras at-rules ignoradas.
    pub fn parse(css: &str) -> Stylesheet {
        let css = strip_comments(css);
        let mut sheet = Stylesheet::default();
        parse_css_block(&css, &[], &mut sheet);
        sheet
    }

    /// Junta todos os `<style>` do documento numa folha só, em ordem.
    pub fn from_document(doc: &Document) -> Stylesheet {
        let mut sheet = Stylesheet::default();
        for text in doc.style_texts() {
            sheet.extend(Stylesheet::parse(&text));
        }
        sheet
    }

    /// Acrescenta as regras de outra folha, renumerando a ordem.
    pub fn extend(&mut self, other: Stylesheet) {
        for mut rule in other.rules {
            rule.order = self.rules.len();
            self.rules.push(rule);
        }
        for (name, frames) in other.keyframes {
            self.keyframes.insert(name, frames);
        }
    }
}

fn parse_css_block(css: &str, media: &[String], sheet: &mut Stylesheet) {
    let chars: Vec<char> = css.chars().collect();
    let mut pos = 0usize;
    while pos < chars.len() {
        let start = pos;
        while pos < chars.len() && chars[pos] != '{' && chars[pos] != ';' {
            pos += 1;
        }
        if pos >= chars.len() {
            break;
        }
        let prelude: String = chars[start..pos].iter().collect();
        if chars[pos] == ';' {
            pos += 1;
            continue;
        }
        let block_start = pos + 1;
        let mut depth = 1usize;
        pos += 1;
        while pos < chars.len() && depth > 0 {
            match chars[pos] {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            pos += 1;
        }
        let block_end = if depth == 0 { pos - 1 } else { pos };
        let prelude = prelude.trim();
        if prelude.is_empty() {
            continue;
        }
        let body: String = chars[block_start..block_end].iter().collect();
        let lower = prelude.to_ascii_lowercase();
        if let Some(query) = lower.strip_prefix("@media") {
            let mut nested = media.to_vec();
            nested.push(query.trim().to_string());
            parse_css_block(&body, &nested, sheet);
            continue;
        }
        if let Some(rest) = lower
            .strip_prefix("@keyframes")
            .or_else(|| lower.strip_prefix("@-webkit-keyframes"))
        {
            let name = rest.trim().to_string();
            if !name.is_empty() {
                sheet.keyframes.insert(name, parse_keyframes(&body));
            }
            continue;
        }
        if let Some(condition) = lower.strip_prefix("@supports") {
            if supports_matches(condition.trim()) {
                parse_css_block(&body, media, sheet);
            }
            continue;
        }
        if prelude.starts_with('@') {
            continue;
        }
        let selectors = Selector::parse_list(prelude);
        if selectors.is_empty() {
            continue;
        }
        let order = sheet.rules.len();
        sheet.rules.push(Rule {
            selectors,
            declarations: parse_declarations(&body),
            order,
            media: media.to_vec(),
        });
    }
}

fn parse_keyframes(body: &str) -> Vec<Keyframe> {
    let mut frames = Vec::new();
    let chars: Vec<char> = body.chars().collect();
    let mut pos = 0usize;
    while pos < chars.len() {
        let start = pos;
        while pos < chars.len() && chars[pos] != '{' {
            pos += 1;
        }
        if pos >= chars.len() {
            break;
        }
        let prelude: String = chars[start..pos].iter().collect();
        let block_start = pos + 1;
        let mut depth = 1usize;
        pos += 1;
        while pos < chars.len() && depth > 0 {
            match chars[pos] {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            pos += 1;
        }
        let block_end = if depth == 0 { pos - 1 } else { pos };
        let declarations: Vec<Declaration> =
            parse_declarations(&chars[block_start..block_end].iter().collect::<String>());
        for part in prelude.split(',') {
            let part = part.trim().to_ascii_lowercase();
            let offset = match part.as_str() {
                "from" => Some(0.0),
                "to" => Some(1.0),
                _ => part
                    .strip_suffix('%')
                    .and_then(|n| n.trim().parse::<f32>().ok())
                    .map(|n| (n / 100.0).clamp(0.0, 1.0)),
            };
            if let Some(offset) = offset {
                frames.push(Keyframe {
                    offset,
                    declarations: declarations.clone(),
                });
            }
        }
    }
    frames.sort_by(|a, b| {
        a.offset
            .partial_cmp(&b.offset)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    frames
}

/// `@supports`: verdadeiro só para propriedades que o subset entende.
fn supports_matches(condition: &str) -> bool {
    let c = condition.trim();
    if let Some(rest) = c.strip_prefix("not ") {
        return !supports_matches(rest);
    }
    // and/or no nível simples (sem parênteses aninhados complexos).
    if c.contains(" and ") {
        return c.split(" and ").all(supports_matches);
    }
    if c.contains(" or ") {
        return c.split(" or ").any(supports_matches);
    }
    let inner = c.trim_start_matches('(').trim_end_matches(')').trim();
    let Some((property, _)) = inner.split_once(':') else {
        return false;
    };
    matches!(
        property.trim(),
        "display"
            | "flex"
            | "flex-direction"
            | "justify-content"
            | "align-items"
            | "grid-template-columns"
            | "gap"
            | "transform"
            | "transition"
            | "animation"
            | "opacity"
            | "color"
            | "background"
            | "background-color"
            | "border-radius"
            | "width"
            | "height"
            | "padding"
            | "margin"
            | "font-size"
            | "position"
    )
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Parseia um bloco de declarações (`"color: red; margin: 0"`), como o de
/// um atributo `style` inline ou o corpo de uma regra.
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let mut declarations = Vec::new();
    for chunk in split_top_level(text, ';') {
        let Some((property, value)) = chunk.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        if property.is_empty() {
            continue;
        }
        let mut value = value.trim().to_string();
        let mut important = false;
        if let Some(stripped) = value
            .to_ascii_lowercase()
            .strip_suffix("!important")
            .map(|_| value.len() - "!important".len())
        {
            value.truncate(stripped);
            value = value.trim_end().to_string();
            important = true;
        }
        if value.is_empty() {
            continue;
        }
        declarations.push(Declaration {
            property,
            value,
            important,
        });
    }
    declarations
}

/// Divide por `separator` ignorando o que está entre parênteses/aspas
/// (para `var(--x, a;b)` e `url("a;b")` não quebrarem).
fn split_top_level(text: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match quote {
            Some(q) => {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    current.push(c);
                }
                '(' => {
                    depth += 1;
                    current.push(c);
                }
                ')' => {
                    depth = depth.saturating_sub(1);
                    current.push(c);
                }
                c if c == separator && depth == 0 => {
                    parts.push(std::mem::take(&mut current));
                }
                c => current.push(c),
            },
        }
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

/// Divide um valor em tokens por espaço, mantendo `rgb(1, 2, 3)` inteiro.
fn split_value_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for c in value.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Calcula o estilo final de cada nó do documento.
///
/// Retorna um vetor do tamanho da arena, indexado por [`NodeId`]. A cascata
/// segue o CSS: `!important` vence, depois estilo inline, depois
/// especificidade do seletor, depois ordem na folha. Propriedades de texto
/// são herdadas do pai. `theme` resolve os `var(--tg-theme-*)`.
pub fn compute_styles(doc: &Document, sheet: &Stylesheet, theme: &ThemeVars) -> Vec<ComputedStyle> {
    compute_styles_with_media(doc, sheet, theme, &MediaContext::default())
}

/// Como [`compute_styles`], avaliando `@media` contra `media`.
pub fn compute_styles_with_media(
    doc: &Document,
    sheet: &Stylesheet,
    theme: &ThemeVars,
    media: &MediaContext,
) -> Vec<ComputedStyle> {
    // Variáveis: tema do Telegram por baixo, `:root`/`html` da página por cima.
    let mut vars = theme.clone();
    for rule in sheet
        .rules
        .iter()
        .filter(|r| r.media.iter().all(|q| media_matches(q, media)))
    {
        let is_root_rule = rule.selectors.iter().any(|selector| {
            selector.parts.len() == 1
                && (selector.parts[0].root || selector.parts[0].tag.as_deref() == Some("html"))
        });
        if is_root_rule {
            for declaration in &rule.declarations {
                if declaration.property.starts_with("--") {
                    vars.insert(declaration.property.clone(), declaration.value.clone());
                }
            }
        }
    }

    let mut styles: Vec<ComputedStyle> = Vec::with_capacity(doc.len());
    for node in doc.nodes() {
        let parent_style = node
            .parent
            .and_then(|parent| styles.get(parent))
            .cloned()
            .unwrap_or_default();
        let mut style = ComputedStyle::inherited_from(&parent_style);
        match &node.kind {
            NodeKind::Document => {
                style.display = Display::Block;
            }
            NodeKind::Text(_) => {
                style.display = Display::Inline;
            }
            NodeKind::Element(element) => {
                apply_ua_defaults(&mut style, element);
                // Coleta declarações aplicáveis com a chave da cascata.
                let mut applicable: Vec<CascadeEntry> = Vec::new();
                for rule in sheet
                    .rules
                    .iter()
                    .filter(|r| r.media.iter().all(|q| media_matches(q, media)))
                {
                    let specificity = rule
                        .selectors
                        .iter()
                        .filter(|selector| selector.matches(doc, node.id))
                        .map(|selector| selector.specificity())
                        .max();
                    if let Some(specificity) = specificity {
                        for (index, declaration) in rule.declarations.iter().enumerate() {
                            applicable.push(CascadeEntry {
                                important: declaration.important,
                                inline: false,
                                specificity,
                                order: rule.order,
                                index,
                                declaration: declaration.clone(),
                            });
                        }
                    }
                }
                if let Some(inline) = element.attr("style") {
                    for (index, declaration) in parse_declarations(inline).into_iter().enumerate() {
                        applicable.push(CascadeEntry {
                            important: declaration.important,
                            inline: true,
                            specificity: (0, 0, 0),
                            order: usize::MAX,
                            index,
                            declaration,
                        });
                    }
                }
                applicable.sort_by_key(|entry| {
                    (
                        entry.important,
                        entry.inline,
                        entry.specificity,
                        entry.order,
                        entry.index,
                    )
                });
                for entry in applicable {
                    apply_declaration(&mut style, &entry.declaration, &vars);
                }
            }
        }
        styles.push(style);
    }
    styles
}

struct CascadeEntry {
    important: bool,
    inline: bool,
    specificity: (u32, u32, u32),
    order: usize,
    index: usize,
    declaration: Declaration,
}

/// Estilos padrão de navegador (UA stylesheet) simplificados para Mini App.
///
/// Diferença deliberada: `body` sem margem (a viewport do Mini App já é a
/// área útil; páginas costumam zerar a margem de qualquer forma).
fn apply_ua_defaults(style: &mut ComputedStyle, element: &Element) {
    let tag = element.tag.as_str();
    style.display = match tag {
        "head" | "title" | "meta" | "link" | "script" | "style" | "base" | "noscript" => {
            Display::None
        }
        "span" | "a" | "em" | "strong" | "b" | "i" | "u" | "s" | "small" | "label" | "code"
        | "abbr" | "sub" | "sup" | "mark" => Display::Inline,
        "img" | "button" | "input" | "select" | "textarea" | "video" | "canvas" | "svg" => {
            Display::InlineBlock
        }
        _ => Display::Block,
    };
    if element.attr("hidden").is_some() {
        style.display = Display::None;
    }
    let px = Length::Px;
    match tag {
        "h1" => heading(style, 32.0, 21.0),
        "h2" => heading(style, 24.0, 19.0),
        "h3" => heading(style, 19.0, 18.0),
        "h4" => heading(style, 16.0, 21.0),
        "h5" => heading(style, 13.0, 22.0),
        "h6" => heading(style, 11.0, 24.0),
        "p" | "ul" | "ol" | "blockquote" | "figure" => {
            style.margin.top = px(16.0);
            style.margin.bottom = px(16.0);
            if tag == "ul" || tag == "ol" {
                style.padding.left = px(24.0);
            }
        }
        "b" | "strong" => style.font_weight = 700,
        "a" => {
            style.color = Color::rgb(0x24, 0x81, 0xcc);
            style.underline = true;
        }
        "small" => style.font_size *= 0.85,
        "code" | "pre" => {
            style.font_family = Some("monospace".to_string());
            if tag == "pre" {
                style.white_space = WhiteSpace::PreWrap;
                style.margin.top = px(16.0);
                style.margin.bottom = px(16.0);
            }
        }
        "hr" => {
            style.height = px(1.0);
            style.background_color = Some(Color::rgb(0xc8, 0xc7, 0xcc));
            style.margin.top = px(8.0);
            style.margin.bottom = px(8.0);
        }
        "button" => {
            style.padding = Edges {
                top: px(6.0),
                right: px(12.0),
                bottom: px(6.0),
                left: px(12.0),
            };
            style.min_height = px(36.0);
            style.text_align = TextAlign::Center;
            style.background_color = Some(Color::rgb(0xef, 0xef, 0xef));
            style.border_radius = 6.0;
        }
        "input" | "select" | "textarea" => {
            style.padding = Edges {
                top: px(6.0),
                right: px(8.0),
                bottom: px(6.0),
                left: px(8.0),
            };
            style.min_height = px(40.0);
            style.border = Border {
                width: 1.0,
                color: Some(Color::rgb(0xc8, 0xc7, 0xcc)),
            };
            style.border_radius = 6.0;
            style.background_color = Some(Color::WHITE);
            if tag == "input"
                && element
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
            {
                style.display = Display::None;
            }
        }
        _ => {}
    }
}

fn heading(style: &mut ComputedStyle, font_size: f32, margin: f32) {
    style.font_size = font_size;
    style.font_weight = 700;
    style.margin.top = Length::Px(margin);
    style.margin.bottom = Length::Px(margin);
}

/// Aplica uma declaração ao estilo, resolvendo `var()` com `vars`.
/// Propriedades/valores fora do subset são ignorados.
fn apply_declaration(style: &mut ComputedStyle, declaration: &Declaration, vars: &ThemeVars) {
    let property = declaration.property.as_str();
    if property.starts_with("--") {
        return;
    }
    let value = resolve_vars(&declaration.value, vars);
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    let lower = value.to_ascii_lowercase();
    match property {
        "display" => {
            style.display = match lower.as_str() {
                "none" => Display::None,
                "flex" | "inline-flex" => Display::Flex,
                "grid" | "inline-grid" => Display::Grid,
                "inline" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                // block, list-item, table*, contents… viram bloco neste subset.
                _ => Display::Block,
            };
        }
        "flex-direction" => {
            style.flex_direction = match lower.as_str() {
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => FlexDirection::Row,
            };
        }
        "justify-content" => {
            style.justify_content = match lower.as_str() {
                "center" => JustifyContent::Center,
                "flex-end" | "end" | "right" => JustifyContent::End,
                "space-between" => JustifyContent::SpaceBetween,
                "space-around" => JustifyContent::SpaceAround,
                "space-evenly" => JustifyContent::SpaceEvenly,
                _ => JustifyContent::Start,
            };
        }
        "align-items" => {
            if let Some(align) = parse_align(&lower) {
                style.align_items = align;
            }
        }
        "align-self" => {
            style.align_self = parse_align(&lower);
        }
        "flex-grow" => {
            if let Ok(grow) = lower.parse::<f32>() {
                style.flex_grow = grow.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Ok(shrink) = lower.parse::<f32>() {
                style.flex_shrink = shrink.max(0.0);
            }
        }
        "flex-basis" => {
            if let Some(length) = Length::parse(value) {
                style.flex_basis = length;
            }
        }
        "flex" => apply_flex_shorthand(style, &lower),
        "gap" => {
            let tokens = split_value_tokens(value);
            if let Some(first) = tokens.first().and_then(|t| Length::parse(t)) {
                style.gap_row = first;
                style.gap_column = tokens
                    .get(1)
                    .and_then(|t| Length::parse(t))
                    .unwrap_or(first);
            }
        }
        "row-gap" => {
            if let Some(length) = Length::parse(value) {
                style.gap_row = length;
            }
        }
        "column-gap" => {
            if let Some(length) = Length::parse(value) {
                style.gap_column = length;
            }
        }
        "grid-template-columns" => {
            style.grid_template_columns = parse_grid_tracks(value);
        }
        "width" => set_length(&mut style.width, value),
        "height" => set_length(&mut style.height, value),
        "min-width" => set_length(&mut style.min_width, value),
        "max-width" => set_length(&mut style.max_width, value),
        "min-height" => set_length(&mut style.min_height, value),
        "max-height" => set_length(&mut style.max_height, value),
        "padding" => {
            if let Some(edges) = parse_edges(value) {
                style.padding = edges;
            }
        }
        "margin" => {
            if let Some(edges) = parse_edges(value) {
                style.margin = edges;
            }
        }
        "padding-top" => set_length(&mut style.padding.top, value),
        "padding-right" => set_length(&mut style.padding.right, value),
        "padding-bottom" => set_length(&mut style.padding.bottom, value),
        "padding-left" => set_length(&mut style.padding.left, value),
        "margin-top" => set_length(&mut style.margin.top, value),
        "margin-right" => set_length(&mut style.margin.right, value),
        "margin-bottom" => set_length(&mut style.margin.bottom, value),
        "margin-left" => set_length(&mut style.margin.left, value),
        "background-color" => {
            style.background_color = Color::parse(value);
        }
        "background" | "background-image" => {
            if lower == "none" {
                style.background_color = None;
                style.background_gradient = None;
            } else if lower.contains("linear-gradient(") {
                style.background_gradient = parse_linear_gradient(value);
            } else if let Some(color) = split_value_tokens(value)
                .iter()
                .find_map(|token| Color::parse(token))
            {
                style.background_color = Some(color);
            }
        }
        "color" => {
            if let Some(color) = Color::parse(value) {
                style.color = color;
            }
        }
        "font-size" => {
            if let Some(size) = parse_font_size(&lower, style.font_size) {
                style.font_size = size;
            }
        }
        "font-weight" => {
            if let Some(weight) = parse_font_weight(&lower) {
                style.font_weight = weight;
            }
        }
        "font-family" => {
            style.font_family = Some(value.to_string());
        }
        "font" => apply_font_shorthand(style, value),
        "line-height" => {
            if lower == "normal" {
                style.line_height = LineHeight::Multiplier(1.25);
            } else if let Ok(multiplier) = lower.parse::<f32>() {
                style.line_height = LineHeight::Multiplier(multiplier);
            } else if let Some(Length::Px(px)) = Length::parse(value) {
                style.line_height = LineHeight::Px(px);
            }
        }
        "text-align" => {
            style.text_align = match lower.as_str() {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => TextAlign::Left,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = lower.contains("underline");
        }
        "border" => apply_border_shorthand(style, value),
        "border-width" => {
            if let Some(width) = parse_border_width(&lower) {
                style.border.width = width;
            }
        }
        "border-color" => {
            style.border.color = Color::parse(value);
        }
        "border-style" => {
            if lower == "none" || lower == "hidden" {
                style.border.width = 0.0;
            } else if style.border.width == 0.0 {
                style.border.width = 1.0;
            }
        }
        "border-radius" => {
            if let Some(Length::Px(px)) = split_value_tokens(value)
                .first()
                .and_then(|t| Length::parse(t))
            {
                style.border_radius = px.max(0.0);
            }
        }
        "box-sizing" => {
            style.box_sizing = if lower == "border-box" {
                BoxSizing::BorderBox
            } else {
                BoxSizing::ContentBox
            };
        }
        "white-space" => {
            style.white_space = match lower.as_str() {
                "nowrap" => WhiteSpace::Nowrap,
                "pre" | "pre-wrap" | "pre-line" | "break-spaces" => WhiteSpace::PreWrap,
                _ => WhiteSpace::Normal,
            };
        }
        "opacity" => {
            if let Ok(opacity) = lower.parse::<f32>() {
                style.opacity = opacity.clamp(0.0, 1.0);
            }
        }
        "visibility" => {
            style.visible = lower != "hidden" && lower != "collapse";
        }
        "transform" => {
            if let Some(t) = parse_transform(value) {
                style.transform = t;
            }
        }
        "transform-origin" => {
            let tokens = split_value_tokens(&lower);
            let frac = |tok: Option<&String>| -> f32 {
                match tok.map(String::as_str) {
                    Some("left") | Some("top") => 0.0,
                    Some("right") | Some("bottom") => 1.0,
                    Some("center") | None => 0.5,
                    Some(v) => v
                        .strip_suffix('%')
                        .and_then(|n| n.parse::<f32>().ok())
                        .map(|n| (n / 100.0).clamp(0.0, 1.0))
                        .unwrap_or(0.5),
                }
            };
            style.transform_origin = (frac(tokens.first()), frac(tokens.get(1)));
        }
        "transition" => style.transitions = parse_transitions(value),
        "transition-property" => {
            let props: Vec<String> = split_top_level(&lower, ',')
                .iter()
                .map(|p| p.trim().to_string())
                .collect();
            resize_specs(&mut style.transitions, props.len());
            for (spec, prop) in style.transitions.iter_mut().zip(props) {
                spec.property = prop;
            }
        }
        "transition-duration" => {
            let vals: Vec<f32> = split_top_level(&lower, ',')
                .iter()
                .filter_map(|p| parse_time_ms(p))
                .collect();
            if !vals.is_empty() {
                resize_specs(&mut style.transitions, vals.len());
                for (i, spec) in style.transitions.iter_mut().enumerate() {
                    spec.duration_ms = vals[i % vals.len()];
                }
            }
        }
        "transition-delay" => {
            let vals: Vec<f32> = split_top_level(&lower, ',')
                .iter()
                .filter_map(|p| parse_time_ms(p))
                .collect();
            if !vals.is_empty() {
                resize_specs(&mut style.transitions, vals.len());
                for (i, spec) in style.transitions.iter_mut().enumerate() {
                    spec.delay_ms = vals[i % vals.len()];
                }
            }
        }
        "transition-timing-function" => {
            let vals: Vec<TimingFunction> = split_top_level(&lower, ',')
                .iter()
                .filter_map(|p| TimingFunction::parse(p))
                .collect();
            if !vals.is_empty() {
                resize_specs(&mut style.transitions, vals.len());
                for (i, spec) in style.transitions.iter_mut().enumerate() {
                    spec.timing = vals[i % vals.len()];
                }
            }
        }
        "animation" => style.animations = parse_animations(value),
        "animation-name" => {
            let names: Vec<String> = split_top_level(value, ',')
                .iter()
                .map(|p| p.trim().to_string())
                .collect();
            resize_anims(&mut style.animations, names.len());
            for (spec, name) in style.animations.iter_mut().zip(names) {
                spec.name = name;
            }
        }
        "animation-duration" => {
            let vals: Vec<f32> = split_top_level(&lower, ',')
                .iter()
                .filter_map(|p| parse_time_ms(p))
                .collect();
            if !vals.is_empty() {
                resize_anims(&mut style.animations, vals.len());
                for (i, spec) in style.animations.iter_mut().enumerate() {
                    spec.duration_ms = vals[i % vals.len()];
                }
            }
        }
        "animation-delay" => {
            let vals: Vec<f32> = split_top_level(&lower, ',')
                .iter()
                .filter_map(|p| parse_time_ms(p))
                .collect();
            if !vals.is_empty() {
                resize_anims(&mut style.animations, vals.len());
                for (i, spec) in style.animations.iter_mut().enumerate() {
                    spec.delay_ms = vals[i % vals.len()];
                }
            }
        }
        "animation-iteration-count" => {
            let vals: Vec<f32> = split_top_level(&lower, ',')
                .iter()
                .map(|p| {
                    if p.trim() == "infinite" {
                        f32::INFINITY
                    } else {
                        p.trim().parse().unwrap_or(1.0)
                    }
                })
                .collect();
            resize_anims(&mut style.animations, vals.len());
            for (i, spec) in style.animations.iter_mut().enumerate() {
                spec.iterations = vals[i % vals.len()];
            }
        }
        "animation-direction" => {
            for spec in &mut style.animations {
                spec.direction = lower.clone();
            }
        }
        "animation-fill-mode" => {
            for spec in &mut style.animations {
                spec.fill_mode = lower.clone();
            }
        }
        "animation-timing-function" => {
            if let Some(t) = TimingFunction::parse(&lower) {
                for spec in &mut style.animations {
                    spec.timing = t;
                }
            }
        }
        "animation-play-state" => {
            for spec in &mut style.animations {
                spec.play_state_paused = lower == "paused";
            }
        }
        _ => {}
    }
}

fn resize_specs(specs: &mut Vec<TransitionSpec>, len: usize) {
    while specs.len() < len {
        specs.push(TransitionSpec {
            property: "all".to_string(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            timing: TimingFunction::Ease,
        });
    }
}
fn resize_anims(specs: &mut Vec<AnimationSpec>, len: usize) {
    while specs.len() < len {
        specs.push(AnimationSpec {
            name: "none".to_string(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            iterations: 1.0,
            direction: "normal".to_string(),
            fill_mode: "none".to_string(),
            timing: TimingFunction::Ease,
            play_state_paused: false,
        });
    }
}
pub fn parse_transform(value: &str) -> Option<CssTransform> {
    let lower = value.trim().to_ascii_lowercase();
    if lower == "none" {
        return Some(CssTransform::default());
    }
    let mut t = CssTransform::default();
    let mut found = false;
    for token in split_value_tokens(&lower) {
        let Some(open) = token.find('(') else {
            continue;
        };
        let name = &token[..open];
        let inner = token[open + 1..].trim_end_matches(')');
        let args: Vec<&str> = inner
            .split([',', ' '])
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .collect();
        let angle = |a: Option<&&str>| -> f32 {
            let Some(a) = a else { return 0.0 };
            if let Some(deg) = a.strip_suffix("deg") {
                deg.parse().unwrap_or(0.0)
            } else if let Some(rad) = a.strip_suffix("rad") {
                rad.parse::<f32>().unwrap_or(0.0).to_degrees()
            } else if let Some(turn) = a.strip_suffix("turn") {
                turn.parse::<f32>().unwrap_or(0.0) * 360.0
            } else {
                a.parse().unwrap_or(0.0)
            }
        };
        match name {
            "translate" => {
                if let Some(x) = args.first().and_then(|a| Length::parse(a)) {
                    t.translate_x = x;
                }
                if let Some(y) = args.get(1).and_then(|a| Length::parse(a)) {
                    t.translate_y = y;
                }
                found = true;
            }
            "translatex" => {
                if let Some(x) = args.first().and_then(|a| Length::parse(a)) {
                    t.translate_x = x;
                }
                found = true;
            }
            "translatey" => {
                if let Some(y) = args.first().and_then(|a| Length::parse(a)) {
                    t.translate_y = y;
                }
                found = true;
            }
            "scale" => {
                if let Some(x) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    t.scale_x = x;
                    t.scale_y = args.get(1).and_then(|a| a.parse::<f32>().ok()).unwrap_or(x);
                }
                found = true;
            }
            "scalex" => {
                if let Some(x) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    t.scale_x = x;
                }
                found = true;
            }
            "scaley" => {
                if let Some(y) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    t.scale_y = y;
                }
                found = true;
            }
            "rotate" => {
                t.rotate_deg = angle(args.first());
                found = true;
            }
            "skewx" => {
                t.skew_x_deg = angle(args.first());
                found = true;
            }
            "skewy" => {
                t.skew_y_deg = angle(args.first());
                found = true;
            }
            "matrix" => {
                let n: Vec<f32> = args.iter().filter_map(|a| a.parse().ok()).collect();
                if n.len() == 6 {
                    t.scale_x = (n[0] * n[0] + n[1] * n[1]).sqrt();
                    t.scale_y = (n[2] * n[2] + n[3] * n[3]).sqrt();
                    t.rotate_deg = n[1].atan2(n[0]).to_degrees();
                    t.translate_x = Length::Px(n[4]);
                    t.translate_y = Length::Px(n[5]);
                    found = true;
                }
            }
            _ => {}
        }
    }
    found.then_some(t)
}
fn parse_transitions(value: &str) -> Vec<TransitionSpec> {
    let mut out = Vec::new();
    for part in split_top_level(value, ',') {
        let mut spec = TransitionSpec {
            property: "all".to_string(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            timing: TimingFunction::Ease,
        };
        let mut times = 0;
        for token in split_value_tokens(&part.to_ascii_lowercase()) {
            if let Some(ms) = parse_time_ms(&token) {
                if times == 0 {
                    spec.duration_ms = ms;
                } else {
                    spec.delay_ms = ms;
                }
                times += 1;
            } else if let Some(t) = TimingFunction::parse(&token) {
                spec.timing = t;
            } else if token != "none" {
                spec.property = token;
            }
        }
        if spec.property != "none" || spec.duration_ms > 0.0 {
            out.push(spec);
        }
    }
    out
}
fn parse_animations(value: &str) -> Vec<AnimationSpec> {
    let mut out = Vec::new();
    for part in split_top_level(value, ',') {
        let mut spec = AnimationSpec {
            name: "none".to_string(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            iterations: 1.0,
            direction: "normal".to_string(),
            fill_mode: "none".to_string(),
            timing: TimingFunction::Ease,
            play_state_paused: false,
        };
        let mut times = 0;
        for token in split_value_tokens(part.trim()) {
            let lower = token.to_ascii_lowercase();
            if let Some(ms) = parse_time_ms(&lower) {
                if times == 0 {
                    spec.duration_ms = ms;
                } else {
                    spec.delay_ms = ms;
                }
                times += 1;
            } else if let Some(t) = TimingFunction::parse(&lower) {
                spec.timing = t;
            } else if lower == "infinite" {
                spec.iterations = f32::INFINITY;
            } else if matches!(
                lower.as_str(),
                "normal" | "reverse" | "alternate" | "alternate-reverse"
            ) {
                spec.direction = lower;
            } else if matches!(lower.as_str(), "forwards" | "backwards" | "both") {
                spec.fill_mode = lower;
            } else if lower == "paused" {
                spec.play_state_paused = true;
            } else if lower == "running" {
                spec.play_state_paused = false;
            } else if let Ok(n) = lower.parse::<f32>() {
                spec.iterations = n;
            } else if lower != "none" {
                spec.name = token;
            }
        }
        if spec.name != "none" {
            out.push(spec);
        }
    }
    out
}
pub fn parse_linear_gradient(value: &str) -> Option<LinearGradient> {
    let lower = value.to_ascii_lowercase();
    let start = lower.find("linear-gradient(")? + "linear-gradient(".len();
    let (inner, _) = balanced_parens(value, start - 1)?;
    let parts = split_top_level(inner, ',');
    if parts.is_empty() {
        return None;
    }
    let mut angle = 180.0f32;
    let mut stop_parts: &[String] = &parts;
    let first = parts[0].trim().to_ascii_lowercase();
    if let Some(deg) = first.strip_suffix("deg") {
        if let Ok(v) = deg.trim().parse::<f32>() {
            angle = v;
            stop_parts = &parts[1..];
        }
    } else if first.starts_with("to ") {
        angle = match first.as_str() {
            "to top" => 0.0,
            "to right" => 90.0,
            "to bottom" => 180.0,
            "to left" => 270.0,
            "to top right" | "to right top" => 45.0,
            "to bottom right" | "to right bottom" => 135.0,
            "to bottom left" | "to left bottom" => 225.0,
            "to top left" | "to left top" => 315.0,
            _ => 180.0,
        };
        stop_parts = &parts[1..];
    }
    let mut stops: Vec<(f32, Color)> = Vec::new();
    for (i, part) in stop_parts.iter().enumerate() {
        let tokens = split_value_tokens(part.trim());
        let color = tokens.iter().find_map(|t| Color::parse(t));
        let Some(color) = color else { continue };
        let pos = tokens.iter().find_map(|t| {
            t.strip_suffix('%')
                .and_then(|n| n.parse::<f32>().ok())
                .map(|n| n / 100.0)
        });
        let fallback = if stop_parts.len() > 1 {
            i as f32 / (stop_parts.len() - 1) as f32
        } else {
            0.0
        };
        stops.push((pos.unwrap_or(fallback).clamp(0.0, 1.0), color));
    }
    if stops.is_empty() {
        return None;
    }
    if stops.len() == 1 {
        stops.push((1.0, stops[0].1));
    }
    Some(LinearGradient {
        angle_deg: angle,
        stops,
    })
}

/// Aplica animações `@keyframes` de `style` no instante `elapsed_ms`
/// (relógio do motor). Devolve true se alguma propriedade de layout
/// (width/height/font-size) mudou — quem chama relayouta.
pub fn apply_animations(
    style: &mut ComputedStyle,
    sheet: &Stylesheet,
    theme: &ThemeVars,
    elapsed_ms: f32,
) -> bool {
    let mut layout_dirty = false;
    let animations = style.animations.clone();
    for spec in &animations {
        if spec.play_state_paused || spec.duration_ms <= 0.0 {
            continue;
        }
        let Some(frames) = sheet.keyframes.get(&spec.name) else {
            continue;
        };
        if frames.is_empty() {
            continue;
        }
        let local = elapsed_ms - spec.delay_ms;
        let total = spec.duration_ms * spec.iterations;
        let progress = if local < 0.0 {
            if matches!(spec.fill_mode.as_str(), "backwards" | "both") {
                0.0
            } else {
                continue;
            }
        } else if local >= total {
            if matches!(spec.fill_mode.as_str(), "forwards" | "both") {
                directed_progress(spec, spec.iterations, 1.0)
            } else {
                continue;
            }
        } else {
            let iteration = (local / spec.duration_ms).floor();
            let frac = (local % spec.duration_ms) / spec.duration_ms;
            directed_progress(spec, iteration, frac)
        };
        let eased = spec.timing.eval(progress);
        layout_dirty |= apply_keyframe_at(style, frames, eased, theme);
    }
    layout_dirty
}
fn directed_progress(spec: &AnimationSpec, iteration: f32, frac: f32) -> f32 {
    let odd = (iteration as i64) % 2 == 1;
    match spec.direction.as_str() {
        "reverse" => 1.0 - frac,
        "alternate" => {
            if odd {
                1.0 - frac
            } else {
                frac
            }
        }
        "alternate-reverse" => {
            if odd {
                frac
            } else {
                1.0 - frac
            }
        }
        _ => frac,
    }
}
fn apply_keyframe_at(
    style: &mut ComputedStyle,
    frames: &[Keyframe],
    progress: f32,
    theme: &ThemeVars,
) -> bool {
    // Interpolação por propriedade: cada uma usa os keyframes que a
    // declaram (com o estilo base nos extremos 0/1 se faltar).
    let base = style.clone();
    let mut props: Vec<&str> = Vec::new();
    for frame in frames {
        for decl in &frame.declarations {
            if !props.contains(&decl.property.as_str()) {
                props.push(decl.property.as_str());
            }
        }
    }
    let mut layout_dirty = false;
    for prop in props {
        let points: Vec<&Keyframe> = frames
            .iter()
            .filter(|f| f.declarations.iter().any(|d| d.property == prop))
            .collect();
        let decls_at = |frame: &Keyframe| -> Vec<Declaration> {
            frame
                .declarations
                .iter()
                .filter(|d| d.property == prop)
                .cloned()
                .collect()
        };
        let mut before: Option<&Keyframe> = None;
        let mut after: Option<&Keyframe> = None;
        for frame in &points {
            if frame.offset <= progress {
                before = Some(frame);
            }
            if frame.offset >= progress && after.is_none() {
                after = Some(frame);
            }
        }
        // Extremos sem declaração usam o estilo base (regra do CSS).
        let (from_style, to_style, t) = match (before, after) {
            (Some(b), Some(a)) => {
                let span = a.offset - b.offset;
                let t = if span <= f32::EPSILON {
                    0.0
                } else {
                    (progress - b.offset) / span
                };
                (
                    style_from_decls(&base, &decls_at(b), theme),
                    style_from_decls(&base, &decls_at(a), theme),
                    t,
                )
            }
            (Some(b), None) => {
                let span = 1.0 - b.offset;
                let t = if span <= f32::EPSILON {
                    0.0
                } else {
                    (progress - b.offset) / span
                };
                (
                    style_from_decls(&base, &decls_at(b), theme),
                    base.clone(),
                    t,
                )
            }
            (None, Some(a)) => {
                let t = if a.offset <= f32::EPSILON {
                    0.0
                } else {
                    progress / a.offset
                };
                (
                    base.clone(),
                    style_from_decls(&base, &decls_at(a), theme),
                    t,
                )
            }
            (None, None) => continue,
        };
        layout_dirty |= interpolate_prop(style, prop, &from_style, &to_style, t);
    }
    layout_dirty
}
fn interpolate_prop(
    style: &mut ComputedStyle,
    prop: &str,
    from: &ComputedStyle,
    to: &ComputedStyle,
    t: f32,
) -> bool {
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    match prop {
        "opacity" => style.opacity = lerp(from.opacity, to.opacity),
        "transform" => style.transform = from.transform.lerp(&to.transform, t),
        "color" => style.color = lerp_color(from.color, to.color, t),
        "background-color" | "background" => {
            if let (Some(a), Some(b)) = (from.background_color, to.background_color) {
                style.background_color = Some(lerp_color(a, b, t));
            } else {
                style.background_color = to.background_color;
            }
            style.background_gradient = to.background_gradient.clone();
        }
        "width" => {
            style.width = lerp_length(from.width, to.width, t);
            return true;
        }
        "height" => {
            style.height = lerp_length(from.height, to.height, t);
            return true;
        }
        "font-size" => {
            style.font_size = lerp(from.font_size, to.font_size);
            return true;
        }
        "border-radius" => style.border_radius = lerp(from.border_radius, to.border_radius),
        "visibility" => style.visible = to.visible,
        _ => {}
    }
    false
}
fn style_from_decls(
    base: &ComputedStyle,
    decls: &[Declaration],
    theme: &ThemeVars,
) -> ComputedStyle {
    let mut style = base.clone();
    for decl in decls {
        apply_declaration(&mut style, decl, theme);
    }
    style
}
pub fn lerp_length(a: Length, b: Length, t: f32) -> Length {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Length::Px(x + (y - x) * t),
        (Length::Percent(x), Length::Percent(y)) => Length::Percent(x + (y - x) * t),
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

fn set_length(target: &mut Length, value: &str) {
    if let Some(length) = Length::parse(value) {
        *target = length;
    }
}

fn parse_align(value: &str) -> Option<AlignItems> {
    match value {
        "flex-start" | "start" | "self-start" => Some(AlignItems::Start),
        "center" => Some(AlignItems::Center),
        "flex-end" | "end" | "self-end" => Some(AlignItems::End),
        "stretch" | "normal" => Some(AlignItems::Stretch),
        // baseline é aproximado como início neste subset.
        "baseline" => Some(AlignItems::Start),
        _ => None,
    }
}

fn apply_flex_shorthand(style: &mut ComputedStyle, value: &str) {
    match value {
        "none" => {
            style.flex_grow = 0.0;
            style.flex_shrink = 0.0;
            style.flex_basis = Length::Auto;
        }
        "auto" => {
            style.flex_grow = 1.0;
            style.flex_shrink = 1.0;
            style.flex_basis = Length::Auto;
        }
        "initial" => {
            style.flex_grow = 0.0;
            style.flex_shrink = 1.0;
            style.flex_basis = Length::Auto;
        }
        _ => {
            // `flex: 1`, `flex: 1 0`, `flex: 1 0 0%`, `flex: 200px`.
            let mut numbers = Vec::new();
            for token in split_value_tokens(value) {
                if let Ok(number) = token.parse::<f32>() {
                    numbers.push(number);
                } else if let Some(length) = Length::parse(&token) {
                    style.flex_basis = length;
                }
            }
            if let Some(grow) = numbers.first() {
                style.flex_grow = grow.max(0.0);
                style.flex_shrink = numbers.get(1).copied().unwrap_or(1.0).max(0.0);
                if numbers.len() == 1 && style.flex_basis.is_auto() {
                    style.flex_basis = Length::Percent(0.0);
                }
            }
        }
    }
}

/// Shorthand de 1–4 valores na ordem CSS (topo, direita, base, esquerda).
fn parse_edges(value: &str) -> Option<Edges> {
    let tokens = split_value_tokens(value);
    let lengths: Vec<Length> = tokens
        .iter()
        .filter_map(|token| Length::parse(token))
        .collect();
    match lengths.len() {
        1 => Some(Edges::all(lengths[0])),
        2 => Some(Edges {
            top: lengths[0],
            bottom: lengths[0],
            right: lengths[1],
            left: lengths[1],
        }),
        3 => Some(Edges {
            top: lengths[0],
            right: lengths[1],
            left: lengths[1],
            bottom: lengths[2],
        }),
        4 => Some(Edges {
            top: lengths[0],
            right: lengths[1],
            bottom: lengths[2],
            left: lengths[3],
        }),
        _ => None,
    }
}

fn parse_font_size(value: &str, current: f32) -> Option<f32> {
    match value {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some(current * 0.85),
        "larger" => Some(current * 1.2),
        _ => match Length::parse(value) {
            Some(Length::Px(px)) => Some(px.max(1.0)),
            Some(Length::Percent(percent)) => Some((current * percent / 100.0).max(1.0)),
            _ => None,
        },
    }
}

fn parse_font_weight(value: &str) -> Option<u16> {
    match value {
        "normal" => Some(400),
        "bold" | "bolder" => Some(700),
        "lighter" => Some(300),
        _ => value.parse::<u16>().ok().map(|w| w.clamp(100, 900)),
    }
}

/// `font: [peso] tamanho[/altura-linha] família` (parcial, tolerante).
fn apply_font_shorthand(style: &mut ComputedStyle, value: &str) {
    let tokens = split_value_tokens(value);
    let mut family_start = None;
    for (index, token) in tokens.iter().enumerate() {
        let lower = token.to_ascii_lowercase();
        if let Some(weight) = parse_font_weight(&lower) {
            style.font_weight = weight;
            continue;
        }
        let (size_part, line_part) = match lower.split_once('/') {
            Some((size, line)) => (size.to_string(), Some(line.to_string())),
            None => (lower.clone(), None),
        };
        if let Some(size) = parse_font_size(&size_part, style.font_size) {
            style.font_size = size;
            if let Some(line) = line_part {
                if let Ok(multiplier) = line.parse::<f32>() {
                    style.line_height = LineHeight::Multiplier(multiplier);
                } else if let Some(Length::Px(px)) = Length::parse(&line) {
                    style.line_height = LineHeight::Px(px);
                }
            }
            family_start = Some(index + 1);
            break;
        }
    }
    if let Some(start) = family_start {
        if start < tokens.len() {
            style.font_family = Some(tokens[start..].join(" "));
        }
    }
}

fn parse_border_width(value: &str) -> Option<f32> {
    match value {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => match Length::parse(value) {
            Some(Length::Px(px)) => Some(px.max(0.0)),
            _ => None,
        },
    }
}

/// `border: 1px solid #ccc` em qualquer ordem; `border: none` zera.
fn apply_border_shorthand(style: &mut ComputedStyle, value: &str) {
    let lower = value.to_ascii_lowercase();
    if lower == "none" || lower == "hidden" || lower == "0" {
        style.border = Border::default();
        return;
    }
    let mut width = None;
    let mut color = None;
    let mut has_style = false;
    for token in split_value_tokens(value) {
        let token_lower = token.to_ascii_lowercase();
        if matches!(
            token_lower.as_str(),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"
        ) {
            has_style = true;
        } else if let Some(parsed) = parse_border_width(&token_lower) {
            width = Some(parsed);
        } else if let Some(parsed) = Color::parse(&token) {
            color = Some(parsed);
        }
    }
    style.border.width = width.unwrap_or(if has_style { 1.0 } else { 0.0 });
    if color.is_some() {
        style.border.color = color;
    }
}

/// `grid-template-columns`: `1fr 2fr`, `100px 1fr`, `repeat(3, 1fr)`, `auto`.
fn parse_grid_tracks(value: &str) -> Vec<GridTrack> {
    let mut tracks = Vec::new();
    for token in split_value_tokens(value) {
        let lower = token.to_ascii_lowercase();
        if let Some(inner) = strip_function(&lower, "repeat") {
            if let Some((count, rest)) = inner.split_once(',') {
                if let Ok(count) = count.trim().parse::<usize>() {
                    let repeated = parse_grid_tracks(rest.trim());
                    for _ in 0..count.min(64) {
                        tracks.extend(repeated.iter().copied());
                    }
                    continue;
                }
            }
        }
        let track = if lower == "auto" {
            Some(GridTrack::Auto)
        } else if let Some(fr) = lower.strip_suffix("fr") {
            fr.parse::<f32>().ok().map(|v| GridTrack::Fr(v.max(0.0)))
        } else {
            match Length::parse(&lower) {
                Some(Length::Px(px)) => Some(GridTrack::Px(px.max(0.0))),
                Some(Length::Percent(percent)) => Some(GridTrack::Percent(percent.max(0.0))),
                _ => None,
            }
        };
        if let Some(track) = track {
            tracks.push(track);
        }
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles_for(html: &str, css: &str) -> (Document, Vec<ComputedStyle>) {
        let doc = Document::parse(html);
        let sheet = Stylesheet::parse(css);
        let styles = compute_styles(&doc, &sheet, &telegram_theme_light());
        (doc, styles)
    }

    #[test]
    fn cascata_especificidade_ordem_inline_e_important() {
        let (doc, styles) = styles_for(
            r#"<p id="x" class="a b" style="color: rgb(1, 2, 3)">t</p>"#,
            "p { color: red; font-size: 10px; }
             .a { color: green; }
             .b { font-size: 20px; }
             #x { color: blue; }",
        );
        let p = doc.query_selector("p").expect("p");
        // Inline vence id/classe/tag.
        assert_eq!(styles[p].color, Color::rgb(1, 2, 3));
        // Classe vence tag mesmo vindo depois na folha.
        assert_eq!(styles[p].font_size, 20.0);

        let (doc, styles) = styles_for(
            r#"<p class="a" style="color: red">t</p>"#,
            ".a { color: green !important; }",
        );
        let p = doc.query_selector("p").expect("p");
        // !important da folha vence inline comum.
        assert_eq!(styles[p].color, Color::rgb(0, 128, 0));
    }

    #[test]
    fn var_de_tema_e_fallback_e_root() {
        let doc = Document::parse(r#"<body><div class="cartao">x</div></body>"#);
        let sheet = Stylesheet::parse(
            ":root { --marca: #123456; }
             body { background: var(--tg-theme-bg-color); color: var(--tg-theme-text-color); }
             .cartao { background-color: var(--marca);
                       border: 1px solid var(--inexistente, rgb(9, 8, 7)); }",
        );
        let dark = compute_styles(&doc, &sheet, &telegram_theme_dark());
        let body = doc.query_selector("body").expect("body");
        assert_eq!(dark[body].background_color, Color::parse("#0e1621"));
        assert_eq!(dark[body].color, Color::WHITE);
        let cartao = doc.query_selector(".cartao").expect("cartão");
        assert_eq!(dark[cartao].background_color, Color::parse("#123456"));
        assert_eq!(dark[cartao].border.width, 1.0);
        assert_eq!(dark[cartao].border.color, Some(Color::rgb(9, 8, 7)));
    }

    #[test]
    fn cores_hex_rgb_nomeadas() {
        assert_eq!(Color::parse("#fff"), Some(Color::WHITE));
        assert_eq!(Color::parse("#2481cc"), Some(Color::rgb(36, 129, 204)));
        assert_eq!(
            Color::parse("rgba(255, 0, 0, 0.5)"),
            Some(Color {
                r: 255,
                g: 0,
                b: 0,
                a: 128
            })
        );
        assert_eq!(Color::parse("transparent").map(|c| c.a), Some(0));
        assert_eq!(Color::parse("rebeccapurple"), None);
        assert_eq!(Color::parse("purple"), Some(Color::rgb(128, 0, 128)));
    }

    #[test]
    fn shorthand_padding_margin_e_grid() {
        let (doc, styles) = styles_for(
            r#"<div class="g"></div>"#,
            ".g { display: grid; grid-template-columns: repeat(2, 1fr) 100px;
                  padding: 4px 8px; margin: 0 auto; gap: 10px 20px; }",
        );
        let div = doc.query_selector(".g").expect("div");
        let style = &styles[div];
        assert_eq!(style.display, Display::Grid);
        assert_eq!(
            style.grid_template_columns,
            vec![GridTrack::Fr(1.0), GridTrack::Fr(1.0), GridTrack::Px(100.0)]
        );
        assert_eq!(style.padding.top, Length::Px(4.0));
        assert_eq!(style.padding.left, Length::Px(8.0));
        assert_eq!(style.margin.left, Length::Auto);
        assert_eq!(style.gap_row, Length::Px(10.0));
        assert_eq!(style.gap_column, Length::Px(20.0));
    }

    #[test]
    fn heranca_de_texto_e_ua() {
        let (doc, styles) = styles_for(
            "<body><h1>Título <span>parte</span></h1><script>x</script></body>",
            "body { color: #111111; font-size: 15px; }",
        );
        let span = doc.query_selector("span").expect("span");
        assert_eq!(styles[span].color, Color::rgb(0x11, 0x11, 0x11));
        // h1 tem tamanho próprio do UA, herdado pelo span.
        assert_eq!(styles[span].font_size, 32.0);
        assert_eq!(styles[span].font_weight, 700);
        let script = doc.query_selector("script").expect("script");
        assert_eq!(styles[script].display, Display::None);
    }

    #[test]
    fn folha_do_documento_e_at_rules_ignoradas() {
        // @media agora é entendido: regra existe, mas não casa em 1024px.
        let doc = Document::parse(
            "<style>p { color: red; } @media (max-width: 600px) { p { color: blue; } }</style><p>x</p>",
        );
        let sheet = Stylesheet::from_document(&doc);
        assert_eq!(sheet.rules.len(), 2);
        let styles = compute_styles(&doc, &sheet, &ThemeVars::new());
        let p = doc.query_selector("p").expect("p");
        assert_eq!(styles[p].color, Color::rgb(255, 0, 0));
        // Em viewport estreita, a regra do @media vence (ordem posterior).
        let narrow = MediaContext {
            width: 400.0,
            height: 700.0,
            color_scheme: "light".into(),
            reduced_motion: false,
        };
        let styles = compute_styles_with_media(&doc, &sheet, &ThemeVars::new(), &narrow);
        assert_eq!(styles[p].color, Color::rgb(0, 0, 255));
    }

    #[test]
    fn media_queries_largura_altura_orientacao_tema() {
        let ctx = MediaContext {
            width: 400.0,
            height: 800.0,
            color_scheme: "dark".into(),
            reduced_motion: true,
        };
        assert!(media_matches("(max-width: 600px)", &ctx));
        assert!(!media_matches("(min-width: 600px)", &ctx));
        assert!(media_matches(
            "screen and (min-height: 700px) and (orientation: portrait)",
            &ctx
        ));
        assert!(media_matches("(prefers-color-scheme: dark)", &ctx));
        assert!(media_matches("(prefers-reduced-motion: reduce)", &ctx));
        assert!(media_matches("print, (max-width: 500px)", &ctx));
        assert!(!media_matches("print", &ctx));
        assert!(media_matches("not print", &ctx));
        assert!(!media_matches("(feature-inventada: 1)", &ctx));
        assert!(media_matches("(min-aspect-ratio: 1/3)", &ctx));
    }

    #[test]
    fn keyframes_transicao_e_transform() {
        let doc = Document::parse(r#"<div class="caixa">x</div>"#);
        let sheet = Stylesheet::parse(
            "@keyframes pulso { from { opacity: 0; transform: scale(1); }
                                50% { opacity: 0.5; }
                                to { opacity: 1; transform: scale(2) rotate(90deg); } }
             .caixa { animation: pulso 1s linear infinite alternate;
                      transition: opacity 200ms ease-in, transform 1s;
                      background: linear-gradient(90deg, #ff0000, #0000ff 100%); }",
        );
        assert!(sheet.keyframes.contains_key("pulso"));
        let styles = compute_styles(&doc, &sheet, &ThemeVars::new());
        let div = doc.query_selector("div").expect("div");
        let mut style = styles[div].clone();
        assert_eq!(style.animations.len(), 1);
        assert_eq!(style.transitions.len(), 2);
        assert_eq!(style.transitions[0].duration_ms, 200.0);
        let gradient = style.background_gradient.clone().expect("gradiente");
        assert_eq!(gradient.angle_deg, 90.0);
        assert_eq!(gradient.stops.len(), 2);
        // Meio da animação (linear): opacity ~0.5, scale ~1.5.
        apply_animations(&mut style, &sheet, &ThemeVars::new(), 500.0);
        assert!((style.opacity - 0.5).abs() < 0.05, "{}", style.opacity);
        assert!((style.transform.scale_x - 1.5).abs() < 0.05);
        // alternate: segundo ciclo anda pra trás.
        let mut style2 = styles[div].clone();
        apply_animations(&mut style2, &sheet, &ThemeVars::new(), 1500.0);
        assert!((style2.opacity - 0.5).abs() < 0.05);
        // Timing functions.
        assert_eq!(TimingFunction::Linear.eval(0.3), 0.3);
        assert!(TimingFunction::EaseIn.eval(0.5) < 0.5);
        assert!(TimingFunction::EaseOut.eval(0.5) > 0.5);
        assert_eq!(TimingFunction::Steps(2, false).eval(0.6), 0.5);
    }
}

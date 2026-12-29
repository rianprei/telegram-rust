//! Motor de stickers animados TGS/Lottie em Rust puro (sem rlottie/FFI).
//!
//! Suporta o subconjunto real usado por stickers do Telegram:
//! - `.tgs` (JSON Lottie comprimido com gzip) e JSON Lottie puro;
//! - layers shape (4), null (3), solid (1), precomp (0, via `assets`/`refId`,
//!   com time-remap `tm`), image (2, apenas PNG embutido em data URI);
//! - parenting (`parent`/`ind`), `ip`/`op`/`st`/`sr`, `hd`, blend mode `bm`,
//!   track matte `tt`/`td` (alpha, alpha invertido, luma, luma invertido) e
//!   máscaras `masksProperties` (modos a/s/i/l/d/f, `inv`, opacidade e
//!   expansão aproximada por stroke);
//! - transform completo (`o`, `r`, `p` ou `px`/`py` separados, `a`, `s`,
//!   `sk`, `sa`) e auto-orient `ao`;
//! - shapes: grupo `gr`+`tr`, path `sh` animado, `rc`, `el`, `sr`
//!   (estrela/polígono), fill `fl`, stroke `st` (largura, caps, joins,
//!   miter, dashes), gradientes `gf`/`gs` lineares e radiais (com stops de
//!   cor e de alpha separados), trim paths `tm` (simultâneo e individual),
//!   repeater `rp` (cópias fracionárias, offset, opacidade inicial/final) e
//!   merge paths `mm` (merge/add combinam contornos; subtract/exclude são
//!   aproximados com fill even-odd; intersect degrada para combinar);
//! - propriedades animadas com keyframes (`t`/`s`/`e`/`h`), easing cúbico de
//!   Bézier por dimensão (`i`/`o`) e tangentes espaciais `ti`/`to`;
//! - fill rule nonzero/even-odd (`r`).
//!
//! Degradações graciosas (ignoradas, sem erro): expressões (`x`, usa o valor
//! base), efeitos (`ef`), layer styles, texto (ty 5), imagem externa ou JPEG,
//! modificadores de shape `rd`/`tw`/`pb`/`op`/`zz`, fill aplicado a grupo
//! aninhado inteiro e trim aplicado a grupo aninhado inteiro.
//!
//! Limites anti-DoS: entrada, tamanho descomprimido, nº de layers/shapes/
//! assets/nós JSON, profundidade de precomp/parenting, tamanho de render e
//! nº de operações de desenho por frame são todos limitados.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use serde_json::Value;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient,
    Paint, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient, SpreadMode, Stroke, StrokeDash,
    Transform,
};

const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_LAYERS: usize = 2048;
const MAX_SHAPES: usize = 16384;
const MAX_ASSETS: usize = 1024;
const MAX_JSON_NODES: usize = 1_500_000;
const MAX_RENDER_SIZE: u32 = 2048;
const MAX_DRAW_OPS: usize = 20_000;
const MAX_LAYER_RENDERS: usize = 10_000;
const MAX_PRECOMP_DEPTH: usize = 16;
const MAX_PARENT_DEPTH: usize = 32;
const MAX_REPEATER_COPIES: f32 = 256.0;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Um frame renderizado: RGBA não-premultiplicado, row-major, 4 bytes/pixel.
#[derive(Clone, Debug)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Animação TGS/Lottie parseada, pronta para renderizar frames.
pub struct TgsAnimation {
    root: Value,
    fps: f32,
    ip: f32,
    op: f32,
    width: f32,
    height: f32,
    /// Assets por `id` (precomps e imagens), clonados do JSON raiz.
    assets: HashMap<String, Value>,
    /// Imagens PNG embutidas já decodificadas, por id do asset.
    images: HashMap<String, Pixmap>,
}

impl TgsAnimation {
    /// Aceita bytes de `.tgs` (gzip) ou JSON Lottie puro.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.is_empty() {
            return Err("sticker vazio".to_string());
        }
        if bytes.len() > MAX_INPUT_BYTES {
            return Err("sticker grande demais".to_string());
        }
        let json_bytes: Vec<u8> = if bytes.starts_with(&[0x1f, 0x8b]) {
            let decoder = flate2::read::GzDecoder::new(bytes);
            let mut limited = decoder.take((MAX_DECOMPRESSED_BYTES + 1) as u64);
            let mut out = Vec::new();
            limited
                .read_to_end(&mut out)
                .map_err(|e| format!("falha ao descomprimir o .tgs (gzip): {e}"))?;
            if out.len() > MAX_DECOMPRESSED_BYTES {
                return Err("sticker descomprimido grande demais".to_string());
            }
            out
        } else {
            let trimmed = strip_bom_and_space(bytes);
            if trimmed.first() != Some(&b'{') {
                return Err("formato não reconhecido: esperado .tgs (gzip) ou JSON Lottie".into());
            }
            bytes.to_vec()
        };
        let text = std::str::from_utf8(&json_bytes)
            .map_err(|_| "JSON do sticker não é UTF-8 válido".to_string())?;
        let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("JSON do sticker inválido: {e}"))?;
        if !root.is_object() {
            return Err("JSON do sticker não é um objeto Lottie".to_string());
        }
        if count_nodes(&root, 0) > MAX_JSON_NODES {
            return Err("sticker complexo demais (nós JSON)".to_string());
        }
        let width = field_f32(&root, "w").unwrap_or(512.0);
        let height = field_f32(&root, "h").unwrap_or(512.0);
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
            || width > 8192.0
            || height > 8192.0
        {
            return Err("dimensões inválidas no sticker".to_string());
        }
        let fps = field_f32(&root, "fr").unwrap_or(60.0);
        if !fps.is_finite() || fps <= 0.0 || fps > 1000.0 {
            return Err("fps inválido no sticker".to_string());
        }
        let ip = field_f32(&root, "ip").unwrap_or(0.0);
        let op = field_f32(&root, "op").unwrap_or(ip + 1.0);
        if !ip.is_finite() || !op.is_finite() || op <= ip {
            return Err("intervalo de frames inválido no sticker".to_string());
        }
        let layers = root
            .get("layers")
            .and_then(Value::as_array)
            .ok_or_else(|| "sticker sem layers".to_string())?;
        if layers.is_empty() {
            return Err("sticker sem layers".to_string());
        }

        let mut assets: HashMap<String, Value> = HashMap::new();
        let mut images: HashMap<String, Pixmap> = HashMap::new();
        if let Some(list) = root.get("assets").and_then(Value::as_array) {
            if list.len() > MAX_ASSETS {
                return Err("sticker com assets demais".to_string());
            }
            for asset in list {
                if let Some(id) = asset.get("id").and_then(Value::as_str) {
                    if let Some(pixmap) = decode_embedded_image(asset) {
                        images.insert(id.to_string(), pixmap);
                    }
                    assets.insert(id.to_string(), asset.clone());
                }
            }
        }

        let mut counters = Counters::default();
        count_layers(layers, &mut counters, 0);
        for asset in assets.values() {
            if let Some(comp_layers) = asset.get("layers").and_then(Value::as_array) {
                count_layers(comp_layers, &mut counters, 0);
            }
        }
        if counters.layers > MAX_LAYERS {
            return Err("sticker com layers demais".to_string());
        }
        if counters.shapes > MAX_SHAPES {
            return Err("sticker com shapes demais".to_string());
        }

        Ok(Self {
            root,
            fps,
            ip,
            op,
            width,
            height,
            assets,
            images,
        })
    }

    pub fn fps(&self) -> f32 {
        self.fps
    }

    /// Duração em frames (`op - ip`).
    pub fn frame_count(&self) -> f32 {
        self.op - self.ip
    }

    // API do player (dimensões nativas); a UI usa o lado maior.
    #[allow(dead_code)]
    pub fn width(&self) -> f32 {
        self.width
    }

    #[allow(dead_code)]
    pub fn height(&self) -> f32 {
        self.height
    }

    /// Renderiza `frame` (0-based a partir de `ip`, ou absoluto se >= `ip`)
    /// com o lado maior medindo `size` pixels, preservando a proporção.
    pub fn render(&self, frame: f32, size: u32) -> Result<RgbaFrame, String> {
        if size == 0 || size > MAX_RENDER_SIZE {
            return Err(format!("tamanho de render inválido: {size}"));
        }
        if !frame.is_finite() {
            return Err("frame inválido".to_string());
        }
        let scale = size as f32 / self.width.max(self.height);
        let out_w = ((self.width * scale).round() as u32).max(1);
        let out_h = ((self.height * scale).round() as u32).max(1);
        let mut pixmap =
            Pixmap::new(out_w, out_h).ok_or_else(|| "falha ao alocar o frame".to_string())?;

        // Frame 0-based (a partir de ip) ou absoluto; clampa no intervalo e
        // evita o instante exato de `op`, onde as layers já sumiram.
        let mut f = if frame < self.ip {
            self.ip + frame
        } else {
            frame
        };
        f = f.clamp(self.ip, self.op);
        if f >= self.op {
            f = (self.op - 0.001).max(self.ip);
        }

        let ctx = Ctx {
            transform: Transform::from_scale(scale, scale),
            opacity: 1.0,
            frame: f,
        };
        let mut state = RenderState::default();
        if let Some(layers) = self.root.get("layers").and_then(Value::as_array) {
            self.render_layers(layers, ctx, &mut pixmap, &mut state, 0);
        }

        // tiny-skia trabalha premultiplicado; a saída é RGBA puro.
        let mut rgba = pixmap.take();
        for px in rgba.as_chunks_mut::<4>().0.iter_mut() {
            let a = u32::from(px[3]);
            if a == 0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
            } else if a < 255 {
                for c in px.iter_mut().take(3) {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Ok(RgbaFrame {
            width: out_w,
            height: out_h,
            rgba,
        })
    }
}

fn strip_bom_and_space(bytes: &[u8]) -> &[u8] {
    let mut rest = bytes;
    if rest.starts_with(&[0xef, 0xbb, 0xbf]) {
        rest = &rest[3..];
    }
    while let Some((first, tail)) = rest.split_first() {
        if first.is_ascii_whitespace() {
            rest = tail;
        } else {
            break;
        }
    }
    rest
}

fn count_nodes(value: &Value, depth: usize) -> usize {
    if depth > 128 {
        return MAX_JSON_NODES + 1;
    }
    match value {
        Value::Array(items) => {
            1 + items
                .iter()
                .map(|item| count_nodes(item, depth + 1))
                .sum::<usize>()
                .min(MAX_JSON_NODES + 1)
        }
        Value::Object(map) => {
            1 + map
                .values()
                .map(|item| count_nodes(item, depth + 1))
                .sum::<usize>()
                .min(MAX_JSON_NODES + 1)
        }
        _ => 1,
    }
}

#[derive(Default)]
struct Counters {
    layers: usize,
    shapes: usize,
}

fn count_layers(layers: &[Value], counters: &mut Counters, depth: usize) {
    if depth > 64 {
        return;
    }
    for layer in layers {
        counters.layers += 1;
        if let Some(shapes) = layer.get("shapes").and_then(Value::as_array) {
            count_shapes(shapes, counters, depth + 1);
        }
    }
}

fn count_shapes(items: &[Value], counters: &mut Counters, depth: usize) {
    if depth > 64 {
        return;
    }
    for item in items {
        counters.shapes += 1;
        if let Some(inner) = item.get("it").and_then(Value::as_array) {
            count_shapes(inner, counters, depth + 1);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers de leitura do JSON
// ---------------------------------------------------------------------------

fn field_f32(value: &Value, key: &str) -> Option<f32> {
    value.get(key).and_then(Value::as_f64).map(|n| n as f32)
}

fn field_i64(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64).or_else(|| {
        value
            .get(key)
            .and_then(Value::as_f64)
            .map(|n| n.round() as i64)
    })
}

fn field_bool(value: &Value, key: &str) -> bool {
    match value.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        _ => false,
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

fn clamp01(value: f32) -> f32 {
    finite_or(value, 0.0).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Propriedades animadas (keyframes + easing)
// ---------------------------------------------------------------------------

/// Tangente de easing: vetores x/y por dimensão (ou escalares repetidos).
#[derive(Clone, Default)]
struct Tangent {
    x: Vec<f32>,
    y: Vec<f32>,
}

fn parse_tangent(value: Option<&Value>) -> Option<Tangent> {
    let obj = value?;
    let read = |key: &str| -> Vec<f32> {
        match obj.get(key) {
            Some(Value::Number(n)) => vec![n.as_f64().unwrap_or(0.0) as f32],
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_f64().map(|n| n as f32))
                .collect(),
            _ => Vec::new(),
        }
    };
    let tangent = Tangent {
        x: read("x"),
        y: read("y"),
    };
    if tangent.x.is_empty() || tangent.y.is_empty() {
        None
    } else {
        Some(tangent)
    }
}

fn tangent_at(tangent: &Tangent, dim: usize) -> (f32, f32) {
    let pick = |values: &[f32]| -> f32 {
        values
            .get(dim)
            .or_else(|| values.last())
            .copied()
            .unwrap_or(0.0)
    };
    (pick(&tangent.x), pick(&tangent.y))
}

/// Resolve o easing cúbico de Bézier: dado x (progresso linear), devolve y.
fn cubic_bezier_ease(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let sample = |t: f32, a: f32, b: f32| -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // Bisseção: simples, estável e suficiente para easing.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut t = x;
    for _ in 0..24 {
        let current = sample(t, x1, x2);
        if (current - x).abs() < 0.0001 {
            break;
        }
        if current < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) * 0.5;
    }
    sample(t, y1, y2)
}

struct Keyframe {
    t: f32,
    s: Vec<f32>,
    e: Option<Vec<f32>>,
    hold: bool,
    ease_in: Option<Tangent>,
    ease_out: Option<Tangent>,
    ti: Option<Vec<f32>>,
    to: Option<Vec<f32>>,
}

fn numbers_from(value: &Value) -> Option<Vec<f32>> {
    match value {
        Value::Number(n) => n.as_f64().map(|v| vec![v as f32]),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(item.as_f64()? as f32);
            }
            Some(out)
        }
        _ => None,
    }
}

fn parse_keyframes(items: &[Value]) -> Option<Vec<Keyframe>> {
    let mut keyframes = Vec::with_capacity(items.len());
    for item in items {
        let t = field_f32(item, "t")?;
        let s = item.get("s").and_then(numbers_from).unwrap_or_default();
        keyframes.push(Keyframe {
            t,
            s,
            e: item.get("e").and_then(numbers_from),
            hold: field_bool(item, "h"),
            ease_in: parse_tangent(item.get("i")),
            ease_out: parse_tangent(item.get("o")),
            ti: item.get("ti").and_then(numbers_from),
            to: item.get("to").and_then(numbers_from),
        });
    }
    if keyframes.is_empty() {
        return None;
    }
    keyframes.sort_by(|a, b| a.t.total_cmp(&b.t));
    Some(keyframes)
}

/// Avalia uma propriedade numérica (escalar, vetor, cor, gradiente...) no
/// frame dado. Expressões (`x`) são ignoradas: vale o valor base.
fn eval_numbers(prop: &Value, frame: f32) -> Option<Vec<f32>> {
    match prop {
        Value::Number(_) => numbers_from(prop),
        Value::Array(items) => {
            if items.first().is_some_and(Value::is_object) {
                eval_keyframes(&parse_keyframes(items)?, frame)
            } else {
                numbers_from(prop)
            }
        }
        Value::Object(_) => {
            let k = prop.get("k")?;
            let animated = field_i64(prop, "a") == Some(1)
                || k.as_array()
                    .is_some_and(|items| items.first().is_some_and(Value::is_object));
            if animated {
                let items = k.as_array()?;
                eval_keyframes(&parse_keyframes(items)?, frame)
            } else {
                numbers_from(k)
            }
        }
        _ => None,
    }
}

fn eval_keyframes(keyframes: &[Keyframe], frame: f32) -> Option<Vec<f32>> {
    let first = keyframes.first()?;
    if frame <= first.t || keyframes.len() == 1 {
        return Some(first.s.clone());
    }
    let last = keyframes.last()?;
    if frame >= last.t {
        return Some(last.s.clone());
    }
    let mut idx = 0usize;
    while idx + 1 < keyframes.len() && frame >= keyframes[idx + 1].t {
        idx += 1;
    }
    let current = &keyframes[idx];
    let next = &keyframes[idx + 1];
    if current.hold {
        return Some(current.s.clone());
    }
    let span = next.t - current.t;
    if span <= 0.0 {
        return Some(next.s.clone());
    }
    let raw = ((frame - current.t) / span).clamp(0.0, 1.0);
    let start = &current.s;
    let end: &[f32] = current.e.as_deref().unwrap_or(&next.s);
    let dims = start.len().max(end.len());
    if dims == 0 {
        return Some(Vec::new());
    }
    let at = |values: &[f32], dim: usize| -> f32 {
        values
            .get(dim)
            .or_else(|| values.last())
            .copied()
            .unwrap_or(0.0)
    };
    let eased = |dim: usize| -> f32 {
        match (&current.ease_out, &next.ease_in) {
            (Some(out), Some(inn)) => {
                let (x1, y1) = tangent_at(out, dim);
                let (x2, y2) = tangent_at(inn, dim);
                cubic_bezier_ease(x1, y1, x2, y2, raw)
            }
            _ => raw,
        }
    };

    // Tangentes espaciais (posição em curva): Bézier cúbico no plano.
    if dims >= 2 && (current.to.is_some() || next.ti.is_some()) {
        let t = eased(0);
        let u = 1.0 - t;
        let mut out = Vec::with_capacity(dims);
        for dim in 0..dims {
            let p0 = at(start, dim);
            let p3 = at(end, dim);
            if dim < 2 {
                let p1 = p0 + current.to.as_deref().map_or(0.0, |v| at(v, dim));
                let p2 = p3 + next.ti.as_deref().map_or(0.0, |v| at(v, dim));
                out.push(
                    u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3,
                );
            } else {
                out.push(p0 + (p3 - p0) * t);
            }
        }
        return Some(out);
    }

    let mut out = Vec::with_capacity(dims);
    for dim in 0..dims {
        let p0 = at(start, dim);
        let p1 = at(end, dim);
        out.push(p0 + (p1 - p0) * eased(dim));
    }
    Some(out)
}

fn eval_scalar(prop: Option<&Value>, frame: f32, default: f32) -> f32 {
    prop.and_then(|p| eval_numbers(p, frame))
        .and_then(|values| values.first().copied())
        .map(|v| finite_or(v, default))
        .unwrap_or(default)
}

fn eval_vec2(prop: Option<&Value>, frame: f32, default: (f32, f32)) -> (f32, f32) {
    match prop.and_then(|p| eval_numbers(p, frame)) {
        Some(values) if values.len() >= 2 => (
            finite_or(values[0], default.0),
            finite_or(values[1], default.1),
        ),
        Some(values) if values.len() == 1 => {
            let v = finite_or(values[0], default.0);
            (v, v)
        }
        _ => default,
    }
}

/// Posição de um transform: `p` normal ou `px`/`py` separados (`s: true`).
fn eval_position(ks: &Value, frame: f32) -> (f32, f32) {
    if let Some(p) = ks.get("p") {
        if p.get("px").is_some() || p.get("py").is_some() {
            return (
                eval_scalar(p.get("px"), frame, 0.0),
                eval_scalar(p.get("py"), frame, 0.0),
            );
        }
        return eval_vec2(Some(p), frame, (0.0, 0.0));
    }
    if ks.get("px").is_some() || ks.get("py").is_some() {
        return (
            eval_scalar(ks.get("px"), frame, 0.0),
            eval_scalar(ks.get("py"), frame, 0.0),
        );
    }
    (0.0, 0.0)
}

// ---------------------------------------------------------------------------
// Transform (ks de layer / tr de grupo)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TransformParts {
    opacity: f32, // 0..=1
    rotation: f32,
    position: (f32, f32),
    anchor: (f32, f32),
    scale: (f32, f32), // fração (1 = 100%)
    skew: f32,
    skew_axis: f32,
}

impl Default for TransformParts {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            rotation: 0.0,
            position: (0.0, 0.0),
            anchor: (0.0, 0.0),
            scale: (1.0, 1.0),
            skew: 0.0,
            skew_axis: 0.0,
        }
    }
}

fn eval_transform_parts(ks: Option<&Value>, frame: f32) -> TransformParts {
    let Some(ks) = ks else {
        return TransformParts::default();
    };
    let scale_pct = eval_vec2(ks.get("s"), frame, (100.0, 100.0));
    TransformParts {
        opacity: clamp01(eval_scalar(ks.get("o"), frame, 100.0) / 100.0),
        rotation: eval_scalar(ks.get("r").or_else(|| ks.get("rz")), frame, 0.0),
        position: eval_position(ks, frame),
        anchor: eval_vec2(ks.get("a"), frame, (0.0, 0.0)),
        scale: (scale_pct.0 / 100.0, scale_pct.1 / 100.0),
        skew: eval_scalar(ks.get("sk"), frame, 0.0),
        skew_axis: eval_scalar(ks.get("sa"), frame, 0.0),
    }
}

/// Matriz do transform. `exponent` > 1 é usado pelo repeater (a cópia `n`
/// aplica o transform `n` vezes: posição/rotação/skew multiplicam, escala
/// eleva à potência).
fn transform_matrix(parts: &TransformParts, exponent: f32) -> Transform {
    let mut matrix =
        Transform::from_translate(parts.position.0 * exponent, parts.position.1 * exponent);
    matrix = matrix.pre_concat(Transform::from_rotate(parts.rotation * exponent));
    if parts.skew != 0.0 {
        matrix = matrix.pre_concat(Transform::from_rotate(parts.skew_axis));
        let tan = (parts.skew * exponent).to_radians().tan();
        matrix = matrix.pre_concat(Transform::from_row(1.0, 0.0, tan, 1.0, 0.0, 0.0));
        matrix = matrix.pre_concat(Transform::from_rotate(-parts.skew_axis));
    }
    let sx = if exponent == 1.0 {
        parts.scale.0
    } else {
        parts.scale.0.abs().powf(exponent) * parts.scale.0.signum()
    };
    let sy = if exponent == 1.0 {
        parts.scale.1
    } else {
        parts.scale.1.abs().powf(exponent) * parts.scale.1.signum()
    };
    matrix = matrix.pre_concat(Transform::from_scale(sx, sy));
    matrix = matrix.pre_concat(Transform::from_translate(-parts.anchor.0, -parts.anchor.1));
    matrix
}

// ---------------------------------------------------------------------------
// Contornos (geometria antes de virar Path do tiny-skia)
// ---------------------------------------------------------------------------

type Pt = (f32, f32);

#[derive(Clone, Copy)]
enum Seg {
    Line(Pt),
    Cubic(Pt, Pt, Pt),
}

#[derive(Clone)]
struct Contour {
    start: Pt,
    segs: Vec<Seg>,
    closed: bool,
}

impl Contour {
    fn reversed(&self) -> Contour {
        // Achata para polilinha e inverte: simples e correto p/ direção `d`.
        let mut points = self.flatten();
        points.reverse();
        let start = points.first().copied().unwrap_or(self.start);
        let segs = points.iter().skip(1).map(|p| Seg::Line(*p)).collect();
        Contour {
            start,
            segs,
            closed: self.closed,
        }
    }

    /// Polilinha aproximada (inclui o ponto inicial; se fechado, repete o
    /// inicial no fim para fechar o comprimento).
    fn flatten(&self) -> Vec<Pt> {
        let mut points = vec![self.start];
        let mut current = self.start;
        for seg in &self.segs {
            match *seg {
                Seg::Line(end) => {
                    points.push(end);
                    current = end;
                }
                Seg::Cubic(c1, c2, end) => {
                    let approx_len = dist(current, c1) + dist(c1, c2) + dist(c2, end);
                    let steps = ((approx_len / 3.0) as usize).clamp(4, 48);
                    for i in 1..=steps {
                        let t = i as f32 / steps as f32;
                        points.push(cubic_at(current, c1, c2, end, t));
                    }
                    current = end;
                }
            }
            if points.len() > 8192 {
                break;
            }
        }
        if self.closed {
            if let Some(first) = points.first().copied() {
                if dist(current, first) > 0.001 {
                    points.push(first);
                }
            }
        }
        points
    }

    fn push_to(&self, builder: &mut PathBuilder) {
        builder.move_to(self.start.0, self.start.1);
        for seg in &self.segs {
            match *seg {
                Seg::Line(end) => builder.line_to(end.0, end.1),
                Seg::Cubic(c1, c2, end) => builder.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1),
            }
        }
        if self.closed {
            builder.close();
        }
    }
}

fn dist(a: Pt, b: Pt) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    (dx * dx + dy * dy).sqrt()
}

fn cubic_at(p0: Pt, p1: Pt, p2: Pt, p3: Pt, t: f32) -> Pt {
    let u = 1.0 - t;
    let a = u * u * u;
    let b = 3.0 * u * u * t;
    let c = 3.0 * u * t * t;
    let d = t * t * t;
    (
        a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
        a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
    )
}

fn polyline_length(points: &[Pt]) -> f32 {
    points.windows(2).map(|w| dist(w[0], w[1])).sum()
}

/// Recorta a polilinha ao intervalo de comprimento [from, to].
fn cut_polyline(points: &[Pt], from: f32, to: f32) -> Option<Contour> {
    if points.len() < 2 || to <= from {
        return None;
    }
    let mut out: Vec<Pt> = Vec::new();
    let mut acc = 0.0f32;
    for window in points.windows(2) {
        let (a, b) = (window[0], window[1]);
        let seg_len = dist(a, b);
        if seg_len <= 0.0 {
            continue;
        }
        let seg_start = acc;
        let seg_end = acc + seg_len;
        acc = seg_end;
        if seg_end < from || seg_start > to {
            continue;
        }
        let t0 = ((from - seg_start) / seg_len).clamp(0.0, 1.0);
        let t1 = ((to - seg_start) / seg_len).clamp(0.0, 1.0);
        let lerp = |t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        if out.is_empty() {
            out.push(lerp(t0));
        }
        out.push(lerp(t1));
    }
    if out.len() < 2 {
        return None;
    }
    let start = out[0];
    Some(Contour {
        start,
        segs: out.iter().skip(1).map(|p| Seg::Line(*p)).collect(),
        closed: false,
    })
}

/// Trim paths: mantém o trecho [start_pct, end_pct] (com offset em graus)
/// de cada contorno (simultâneo) ou do conjunto (individual).
fn trim_contours(
    contours: &[Contour],
    start_pct: f32,
    end_pct: f32,
    offset_deg: f32,
    individual: bool,
) -> Vec<Contour> {
    let offset_pct = offset_deg / 360.0 * 100.0;
    let span = end_pct - start_pct;
    if span >= 100.0 {
        return contours.to_vec();
    }
    if span <= 0.0 {
        return Vec::new();
    }
    let start = (start_pct + offset_pct).rem_euclid(100.0) / 100.0;
    let end = start + span / 100.0; // pode passar de 1 (wrap)

    let cut_range = |points: &[Pt], total: f32, from: f32, to: f32, out: &mut Vec<Contour>| {
        if total <= 0.0 {
            return;
        }
        if to <= 1.0 {
            if let Some(piece) = cut_polyline(points, from * total, to * total) {
                out.push(piece);
            }
        } else {
            if let Some(piece) = cut_polyline(points, from * total, total) {
                out.push(piece);
            }
            if let Some(piece) = cut_polyline(points, 0.0, (to - 1.0) * total) {
                out.push(piece);
            }
        }
    };

    let mut out = Vec::new();
    if individual {
        let flattened: Vec<Vec<Pt>> = contours.iter().map(Contour::flatten).collect();
        let lengths: Vec<f32> = flattened.iter().map(|p| polyline_length(p)).collect();
        let total: f32 = lengths.iter().sum();
        if total <= 0.0 {
            return out;
        }
        // Intervalos globais (com wrap viram dois).
        let ranges: Vec<(f32, f32)> = if end <= 1.0 {
            vec![(start, end)]
        } else {
            vec![(start, 1.0), (0.0, end - 1.0)]
        };
        let mut acc = 0.0f32;
        for (points, len) in flattened.iter().zip(lengths.iter()) {
            let seg_from = acc / total;
            let seg_to = (acc + len) / total;
            for (range_from, range_to) in &ranges {
                let from = range_from.max(seg_from);
                let to = range_to.min(seg_to);
                if to > from && *len > 0.0 {
                    let local_from = (from - seg_from) * total;
                    let local_to = (to - seg_from) * total;
                    if let Some(piece) = cut_polyline(points, local_from, local_to) {
                        out.push(piece);
                    }
                }
            }
            acc += len;
        }
    } else {
        for contour in contours {
            let points = contour.flatten();
            let total = polyline_length(&points);
            cut_range(&points, total, start, end, &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Path Lottie (v/i/o/c), estático ou animado
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct PathData {
    verts: Vec<Pt>,
    ins: Vec<Pt>,
    outs: Vec<Pt>,
    closed: bool,
}

fn parse_path_data(value: &Value) -> Option<PathData> {
    let read_points = |key: &str| -> Vec<Pt> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let coords = item.as_array()?;
                        let x = coords.first().and_then(Value::as_f64)? as f32;
                        let y = coords.get(1).and_then(Value::as_f64)? as f32;
                        Some((finite_or(x, 0.0), finite_or(y, 0.0)))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let verts = read_points("v");
    if verts.is_empty() || verts.len() > 4096 {
        return None;
    }
    let mut ins = read_points("i");
    let mut outs = read_points("o");
    ins.resize(verts.len(), (0.0, 0.0));
    outs.resize(verts.len(), (0.0, 0.0));
    Some(PathData {
        verts,
        ins,
        outs,
        closed: field_bool(value, "c"),
    })
}

fn lerp_path(a: &PathData, b: &PathData, t: f32) -> PathData {
    if a.verts.len() != b.verts.len() {
        return if t < 0.5 { a.clone() } else { b.clone() };
    }
    let mix = |xs: &[Pt], ys: &[Pt]| -> Vec<Pt> {
        xs.iter()
            .zip(ys.iter())
            .map(|(p, q)| (p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t))
            .collect()
    };
    PathData {
        verts: mix(&a.verts, &b.verts),
        ins: mix(&a.ins, &b.ins),
        outs: mix(&a.outs, &b.outs),
        closed: a.closed,
    }
}

/// Keyframe de path: (t, início, fim, hold, easing in, easing out).
type PathKeyframe = (
    f32,
    PathData,
    Option<PathData>,
    bool,
    Option<Tangent>,
    Option<Tangent>,
);

/// Avalia a propriedade de path (`ks` do shape, `pt` da máscara).
fn eval_path(prop: &Value, frame: f32) -> Option<PathData> {
    let k = prop.get("k").unwrap_or(prop);
    if let Some(items) = k.as_array() {
        // Keyframes: s/e são arrays com um objeto de path.
        let mut frames: Vec<PathKeyframe> = Vec::new();
        for item in items {
            let t = field_f32(item, "t")?;
            let start = item
                .get("s")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(parse_path_data)
                .or_else(|| item.get("s").and_then(parse_path_data))?;
            let end = item
                .get("e")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(parse_path_data)
                .or_else(|| item.get("e").and_then(parse_path_data));
            frames.push((
                t,
                start,
                end,
                field_bool(item, "h"),
                parse_tangent(item.get("i")),
                parse_tangent(item.get("o")),
            ));
        }
        if frames.is_empty() {
            return None;
        }
        frames.sort_by(|a, b| a.0.total_cmp(&b.0));
        if frame <= frames[0].0 || frames.len() == 1 {
            return Some(frames[0].1.clone());
        }
        let last = frames.len() - 1;
        if frame >= frames[last].0 {
            return Some(frames[last].1.clone());
        }
        let mut idx = 0usize;
        while idx + 1 < frames.len() && frame >= frames[idx + 1].0 {
            idx += 1;
        }
        let (t0, start, end, hold, _, ease_out) = &frames[idx];
        let (t1, next_start, _, _, ease_in, _) = &frames[idx + 1];
        if *hold {
            return Some(start.clone());
        }
        let span = t1 - t0;
        if span <= 0.0 {
            return Some(next_start.clone());
        }
        let raw = ((frame - t0) / span).clamp(0.0, 1.0);
        let eased = match (ease_out, ease_in) {
            (Some(out), Some(inn)) => {
                let (x1, y1) = tangent_at(out, 0);
                let (x2, y2) = tangent_at(inn, 0);
                cubic_bezier_ease(x1, y1, x2, y2, raw)
            }
            _ => raw,
        };
        let target = end.as_ref().unwrap_or(next_start);
        return Some(lerp_path(start, target, eased));
    }
    parse_path_data(k)
}

fn contour_from_path(data: &PathData) -> Option<Contour> {
    let n = data.verts.len();
    if n == 0 {
        return None;
    }
    if n == 1 {
        return Some(Contour {
            start: data.verts[0],
            segs: Vec::new(),
            closed: false,
        });
    }
    let mut segs = Vec::new();
    let segment_count = if data.closed { n } else { n - 1 };
    for i in 0..segment_count {
        let from = data.verts[i];
        let to = data.verts[(i + 1) % n];
        let c1 = (from.0 + data.outs[i].0, from.1 + data.outs[i].1);
        let next_in = data.ins[(i + 1) % n];
        let c2 = (to.0 + next_in.0, to.1 + next_in.1);
        if dist(c1, from) < 0.001 && dist(c2, to) < 0.001 {
            segs.push(Seg::Line(to));
        } else {
            segs.push(Seg::Cubic(c1, c2, to));
        }
    }
    Some(Contour {
        start: data.verts[0],
        segs,
        closed: data.closed,
    })
}

// ---------------------------------------------------------------------------
// Geometrias primitivas (rc/el/sr)
// ---------------------------------------------------------------------------

const KAPPA: f32 = 0.552_284_8;

fn ellipse_contour(center: Pt, size: (f32, f32)) -> Contour {
    let rx = size.0.abs() / 2.0;
    let ry = size.1.abs() / 2.0;
    let (cx, cy) = center;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    Contour {
        start: (cx + rx, cy),
        segs: vec![
            Seg::Cubic((cx + rx, cy + ky), (cx + kx, cy + ry), (cx, cy + ry)),
            Seg::Cubic((cx - kx, cy + ry), (cx - rx, cy + ky), (cx - rx, cy)),
            Seg::Cubic((cx - rx, cy - ky), (cx - kx, cy - ry), (cx, cy - ry)),
            Seg::Cubic((cx + kx, cy - ry), (cx + rx, cy - ky), (cx + rx, cy)),
        ],
        closed: true,
    }
}

fn rect_contour(center: Pt, size: (f32, f32), radius: f32) -> Contour {
    let hw = size.0.abs() / 2.0;
    let hh = size.1.abs() / 2.0;
    let (cx, cy) = center;
    let r = radius.abs().min(hw).min(hh);
    if r <= 0.01 {
        return Contour {
            start: (cx - hw, cy - hh),
            segs: vec![
                Seg::Line((cx + hw, cy - hh)),
                Seg::Line((cx + hw, cy + hh)),
                Seg::Line((cx - hw, cy + hh)),
            ],
            closed: true,
        };
    }
    let k = r * KAPPA;
    Contour {
        start: (cx - hw + r, cy - hh),
        segs: vec![
            Seg::Line((cx + hw - r, cy - hh)),
            Seg::Cubic(
                (cx + hw - r + k, cy - hh),
                (cx + hw, cy - hh + r - k),
                (cx + hw, cy - hh + r),
            ),
            Seg::Line((cx + hw, cy + hh - r)),
            Seg::Cubic(
                (cx + hw, cy + hh - r + k),
                (cx + hw - r + k, cy + hh),
                (cx + hw - r, cy + hh),
            ),
            Seg::Line((cx - hw + r, cy + hh)),
            Seg::Cubic(
                (cx - hw + r - k, cy + hh),
                (cx - hw, cy + hh - r + k),
                (cx - hw, cy + hh - r),
            ),
            Seg::Line((cx - hw, cy - hh + r)),
            Seg::Cubic(
                (cx - hw, cy - hh + r - k),
                (cx - hw + r - k, cy - hh),
                (cx - hw + r, cy - hh),
            ),
        ],
        closed: true,
    }
}

fn star_contour(item: &Value, frame: f32) -> Option<Contour> {
    let is_star = field_i64(item, "sy").unwrap_or(1) == 1;
    let points = eval_scalar(item.get("pt"), frame, 5.0)
        .round()
        .clamp(2.0, 256.0) as usize;
    let center = eval_vec2(item.get("p"), frame, (0.0, 0.0));
    let rotation = eval_scalar(item.get("r"), frame, 0.0).to_radians();
    let outer_r = eval_scalar(item.get("or"), frame, 0.0).abs();
    let inner_r = eval_scalar(item.get("ir"), frame, 0.0).abs();
    let outer_round = clamp01(eval_scalar(item.get("os"), frame, 0.0) / 100.0);
    let inner_round = clamp01(eval_scalar(item.get("is"), frame, 0.0) / 100.0);
    if outer_r <= 0.0 {
        return None;
    }
    // Vértices com sua "redondeza" (0 = ponta viva).
    let mut verts: Vec<(Pt, f32)> = Vec::new();
    let total = if is_star { points * 2 } else { points };
    for i in 0..total {
        let angle = rotation - std::f32::consts::FRAC_PI_2
            + (i as f32) * std::f32::consts::TAU / (total as f32);
        let (radius, roundness) = if is_star && i % 2 == 1 {
            (inner_r, inner_round)
        } else {
            (outer_r, outer_round)
        };
        verts.push((
            (
                center.0 + radius * angle.cos(),
                center.1 + radius * angle.sin(),
            ),
            roundness,
        ));
    }
    let n = verts.len();
    let mut segs = Vec::with_capacity(n);
    for i in 0..n {
        let (from, from_round) = verts[i];
        let (to, to_round) = verts[(i + 1) % n];
        let prev = verts[(i + n - 1) % n].0;
        let after = verts[(i + 2) % n].0;
        if from_round <= 0.001 && to_round <= 0.001 {
            segs.push(Seg::Line(to));
        } else {
            // Tangentes ao longo das arestas vizinhas, proporcionais à
            // redondeza (aproximação do arredondamento do After Effects).
            let c1 = (
                from.0 + (to.0 - prev.0) * 0.5 * from_round * KAPPA,
                from.1 + (to.1 - prev.1) * 0.5 * from_round * KAPPA,
            );
            let c2 = (
                to.0 - (after.0 - from.0) * 0.5 * to_round * KAPPA,
                to.1 - (after.1 - from.1) * 0.5 * to_round * KAPPA,
            );
            segs.push(Seg::Cubic(c1, c2, to));
        }
    }
    Some(Contour {
        start: verts[0].0,
        segs,
        closed: true,
    })
}

// ---------------------------------------------------------------------------
// Estilos (fill/stroke/gradiente) e operações de desenho
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum PaintKind {
    Solid([f32; 4]),
    Gradient {
        radial: bool,
        start: Pt,
        end: Pt,
        /// Ponto focal (highlight) do gradiente radial, se houver.
        focal: Option<Pt>,
        stops: Vec<(f32, [f32; 4])>,
    },
}

#[derive(Clone)]
enum Style {
    Fill {
        paint: PaintKind,
        rule: FillRule,
        blend: BlendMode,
    },
    Stroke {
        paint: PaintKind,
        stroke: Stroke,
        blend: BlendMode,
    },
}

#[derive(Clone)]
struct DrawOp {
    contours: Vec<Contour>,
    style: Style,
    transform: Transform,
    opacity: f32,
}

#[derive(Clone, Copy)]
struct Ctx {
    transform: Transform,
    opacity: f32,
    frame: f32,
}

#[derive(Default)]
struct RenderState {
    draw_ops: usize,
    layer_renders: usize,
}

impl RenderState {
    fn tick_op(&mut self) -> bool {
        self.draw_ops += 1;
        self.draw_ops <= MAX_DRAW_OPS
    }
}

fn blend_mode_from_bm(bm: Option<i64>) -> BlendMode {
    match bm {
        Some(1) => BlendMode::Multiply,
        Some(2) => BlendMode::Screen,
        Some(3) => BlendMode::Overlay,
        Some(4) => BlendMode::Darken,
        Some(5) => BlendMode::Lighten,
        Some(6) => BlendMode::ColorDodge,
        Some(7) => BlendMode::ColorBurn,
        Some(8) => BlendMode::HardLight,
        Some(9) => BlendMode::SoftLight,
        Some(10) => BlendMode::Difference,
        Some(11) => BlendMode::Exclusion,
        Some(12) => BlendMode::Hue,
        Some(13) => BlendMode::Saturation,
        Some(14) => BlendMode::Color,
        Some(15) => BlendMode::Luminosity,
        Some(16) => BlendMode::Plus,
        _ => BlendMode::SourceOver,
    }
}

fn eval_color(prop: Option<&Value>, frame: f32) -> [f32; 4] {
    match prop.and_then(|p| eval_numbers(p, frame)) {
        Some(values) if values.len() >= 3 => [
            clamp01(values[0]),
            clamp01(values[1]),
            clamp01(values[2]),
            clamp01(values.get(3).copied().unwrap_or(1.0)),
        ],
        _ => [0.0, 0.0, 0.0, 1.0],
    }
}

fn fill_rule_of(item: &Value) -> FillRule {
    if field_i64(item, "r") == Some(2) {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

fn parse_dashes(item: &Value, frame: f32) -> Option<StrokeDash> {
    let entries = item.get("d")?.as_array()?;
    let mut array: Vec<f32> = Vec::new();
    let mut offset = 0.0f32;
    for entry in entries {
        let name = entry.get("n").and_then(Value::as_str).unwrap_or("");
        let value = eval_scalar(entry.get("v"), frame, 0.0).max(0.0);
        match name {
            "d" | "g" => array.push(value),
            "o" => offset = value,
            _ => {}
        }
    }
    if array.is_empty() || array.iter().all(|v| *v <= 0.0) {
        return None;
    }
    if array.len() % 2 == 1 {
        let duplicate = array.clone();
        array.extend(duplicate);
    }
    StrokeDash::new(array, offset)
}

fn stroke_of(item: &Value, frame: f32) -> Stroke {
    Stroke {
        width: eval_scalar(item.get("w"), frame, 1.0).max(0.0),
        miter_limit: field_f32(item, "ml").unwrap_or(4.0).max(1.0),
        line_cap: match field_i64(item, "lc") {
            Some(2) => LineCap::Round,
            Some(3) => LineCap::Square,
            _ => LineCap::Butt,
        },
        line_join: match field_i64(item, "lj") {
            Some(2) => LineJoin::Round,
            Some(3) => LineJoin::Bevel,
            _ => LineJoin::Miter,
        },
        dash: parse_dashes(item, frame),
    }
}

/// Stops do gradiente: `g.p` stops de cor (pos,r,g,b) seguidos de stops de
/// alpha opcionais (pos,a). Une as posições e interpola cor e alpha.
fn gradient_stops(item: &Value, frame: f32) -> Vec<(f32, [f32; 4])> {
    let Some(gradient) = item.get("g") else {
        return Vec::new();
    };
    let count = field_i64(gradient, "p").unwrap_or(0).clamp(0, 64) as usize;
    let values = gradient
        .get("k")
        .and_then(|k| eval_numbers(k, frame))
        .unwrap_or_default();
    if count == 0 || values.len() < count * 4 {
        return Vec::new();
    }
    let mut colors: Vec<(f32, [f32; 3])> = Vec::new();
    for i in 0..count {
        let base = i * 4;
        colors.push((
            clamp01(values[base]),
            [
                clamp01(values[base + 1]),
                clamp01(values[base + 2]),
                clamp01(values[base + 3]),
            ],
        ));
    }
    let mut alphas: Vec<(f32, f32)> = Vec::new();
    let rest = &values[count * 4..];
    let mut i = 0;
    while i + 1 < rest.len() {
        alphas.push((clamp01(rest[i]), clamp01(rest[i + 1])));
        i += 2;
    }
    colors.sort_by(|a, b| a.0.total_cmp(&b.0));
    alphas.sort_by(|a, b| a.0.total_cmp(&b.0));

    let sample_color = |pos: f32| -> [f32; 3] {
        if pos <= colors[0].0 {
            return colors[0].1;
        }
        for window in colors.windows(2) {
            if pos <= window[1].0 {
                let span = (window[1].0 - window[0].0).max(f32::EPSILON);
                let t = ((pos - window[0].0) / span).clamp(0.0, 1.0);
                return [
                    window[0].1[0] + (window[1].1[0] - window[0].1[0]) * t,
                    window[0].1[1] + (window[1].1[1] - window[0].1[1]) * t,
                    window[0].1[2] + (window[1].1[2] - window[0].1[2]) * t,
                ];
            }
        }
        colors[colors.len() - 1].1
    };
    let sample_alpha = |pos: f32| -> f32 {
        if alphas.is_empty() {
            return 1.0;
        }
        if pos <= alphas[0].0 {
            return alphas[0].1;
        }
        for window in alphas.windows(2) {
            if pos <= window[1].0 {
                let span = (window[1].0 - window[0].0).max(f32::EPSILON);
                let t = ((pos - window[0].0) / span).clamp(0.0, 1.0);
                return window[0].1 + (window[1].1 - window[0].1) * t;
            }
        }
        alphas[alphas.len() - 1].1
    };

    let mut positions: Vec<f32> = colors.iter().map(|c| c.0).collect();
    positions.extend(alphas.iter().map(|a| a.0));
    positions.sort_by(|a, b| a.total_cmp(b));
    positions.dedup_by(|a, b| (*a - *b).abs() < 0.0001);
    positions
        .into_iter()
        .map(|pos| {
            let rgb = sample_color(pos);
            (pos, [rgb[0], rgb[1], rgb[2], sample_alpha(pos)])
        })
        .collect()
}

fn gradient_paint(item: &Value, frame: f32) -> Option<PaintKind> {
    let stops = gradient_stops(item, frame);
    if stops.is_empty() {
        return None;
    }
    let start = eval_vec2(item.get("s"), frame, (0.0, 0.0));
    let end = eval_vec2(item.get("e"), frame, (0.0, 0.0));
    let radial = field_i64(item, "t") == Some(2);
    let focal = if radial {
        let highlight = eval_scalar(item.get("h"), frame, 0.0);
        if highlight.abs() > 0.01 {
            let angle = eval_scalar(item.get("a"), frame, 0.0).to_radians();
            let dx = end.0 - start.0;
            let dy = end.1 - start.1;
            let (sin, cos) = angle.sin_cos();
            let scale = highlight / 100.0;
            Some((
                start.0 + (dx * cos - dy * sin) * scale,
                start.1 + (dx * sin + dy * cos) * scale,
            ))
        } else {
            None
        }
    } else {
        None
    };
    Some(PaintKind::Gradient {
        radial,
        start,
        end,
        focal,
        stops,
    })
}

fn style_of(item: &Value, frame: f32) -> Option<(Style, f32)> {
    let ty = item.get("ty").and_then(Value::as_str)?;
    if field_bool(item, "hd") {
        return None;
    }
    let opacity = clamp01(eval_scalar(item.get("o"), frame, 100.0) / 100.0);
    let blend = blend_mode_from_bm(field_i64(item, "bm"));
    let style = match ty {
        "fl" => Style::Fill {
            paint: PaintKind::Solid(eval_color(item.get("c"), frame)),
            rule: fill_rule_of(item),
            blend,
        },
        "gf" => Style::Fill {
            paint: gradient_paint(item, frame)?,
            rule: fill_rule_of(item),
            blend,
        },
        "st" => Style::Stroke {
            paint: PaintKind::Solid(eval_color(item.get("c"), frame)),
            stroke: stroke_of(item, frame),
            blend,
        },
        "gs" => Style::Stroke {
            paint: gradient_paint(item, frame)?,
            stroke: stroke_of(item, frame),
            blend,
        },
        _ => return None,
    };
    Some((style, opacity))
}

fn geometry_of(item: &Value, frame: f32) -> Option<Vec<Contour>> {
    let ty = item.get("ty").and_then(Value::as_str)?;
    if field_bool(item, "hd") {
        return None;
    }
    let contour = match ty {
        "sh" => contour_from_path(&eval_path(item.get("ks")?, frame)?)?,
        "rc" => rect_contour(
            eval_vec2(item.get("p"), frame, (0.0, 0.0)),
            eval_vec2(item.get("s"), frame, (0.0, 0.0)),
            eval_scalar(item.get("r"), frame, 0.0),
        ),
        "el" => ellipse_contour(
            eval_vec2(item.get("p"), frame, (0.0, 0.0)),
            eval_vec2(item.get("s"), frame, (0.0, 0.0)),
        ),
        "sr" => star_contour(item, frame)?,
        _ => return None,
    };
    // Direção reversa (d = 2, ou 3 em alguns exportadores).
    let contour = if matches!(field_i64(item, "d"), Some(2) | Some(3)) {
        contour.reversed()
    } else {
        contour
    };
    Some(vec![contour])
}

impl TgsAnimation {
    /// Coleta as operações de desenho de uma lista de shapes (grupo ou layer)
    /// já em ordem de pintura (fundo primeiro).
    ///
    /// Semântica Lottie: a lista é de cima para baixo; um estilo se aplica às
    /// geometrias acumuladas acima dele desde o último estilo. Por isso os
    /// lotes são invertidos no fim (sem inverter o interior de cada lote).
    fn collect_ops(
        &self,
        items: &[Value],
        ctx: Ctx,
        state: &mut RenderState,
        depth: usize,
    ) -> Vec<DrawOp> {
        let mut batches: Vec<Vec<DrawOp>> = Vec::new();
        let mut pending: Vec<Contour> = Vec::new();
        let mut pending_styled = false;
        let mut batch_start = 0usize;
        let mut rule_override: Option<FillRule> = None;

        for item in items {
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            if field_bool(item, "hd") && ty != "tr" {
                continue;
            }
            match ty {
                "gr" => {
                    if depth >= 32 {
                        continue;
                    }
                    let Some(inner) = item.get("it").and_then(Value::as_array) else {
                        continue;
                    };
                    let tr = inner
                        .iter()
                        .find(|child| child.get("ty").and_then(Value::as_str) == Some("tr"));
                    let parts = eval_transform_parts(tr, ctx.frame);
                    let child_ctx = Ctx {
                        transform: ctx.transform.pre_concat(transform_matrix(&parts, 1.0)),
                        opacity: ctx.opacity * parts.opacity,
                        frame: ctx.frame,
                    };
                    let ops = self.collect_ops(inner, child_ctx, state, depth + 1);
                    if !ops.is_empty() {
                        batches.push(ops);
                    }
                }
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(contours) = geometry_of(item, ctx.frame) {
                        if pending_styled {
                            pending.clear();
                            batch_start = batches.len();
                            pending_styled = false;
                            rule_override = None;
                        }
                        pending.extend(contours);
                    }
                }
                "fl" | "st" | "gf" | "gs" => {
                    if pending.is_empty() {
                        continue;
                    }
                    if let Some((mut style, style_opacity)) = style_of(item, ctx.frame) {
                        if let (
                            Some(rule),
                            Style::Fill {
                                rule: fill_rule, ..
                            },
                        ) = (rule_override, &mut style)
                        {
                            *fill_rule = rule;
                        }
                        if !state.tick_op() {
                            continue;
                        }
                        batches.push(vec![DrawOp {
                            contours: pending.clone(),
                            style,
                            transform: ctx.transform,
                            opacity: ctx.opacity * style_opacity,
                        }]);
                        pending_styled = true;
                    }
                }
                "tm" => {
                    let start = eval_scalar(item.get("s"), ctx.frame, 0.0);
                    let end = eval_scalar(item.get("e"), ctx.frame, 100.0);
                    let offset = eval_scalar(item.get("o"), ctx.frame, 0.0);
                    let individual = field_i64(item, "m") == Some(2);
                    pending = trim_contours(&pending, start, end, offset, individual);
                    // Trim depois do estilo também recorta o que já foi
                    // registrado para este lote de geometrias.
                    for batch in batches.iter_mut().skip(batch_start) {
                        for op in batch.iter_mut() {
                            op.contours =
                                trim_contours(&op.contours, start, end, offset, individual);
                        }
                    }
                }
                "mm" => {
                    // Merge/add: contornos combinados (já é o comportamento).
                    // Subtract/exclude: aproximação even-odd. Intersect: combina.
                    if matches!(field_i64(item, "mm"), Some(3) | Some(5)) {
                        rule_override = Some(FillRule::EvenOdd);
                    }
                }
                "rp" => {
                    let copies =
                        eval_scalar(item.get("c"), ctx.frame, 1.0).clamp(0.0, MAX_REPEATER_COPIES);
                    let offset = eval_scalar(item.get("o"), ctx.frame, 0.0);
                    let parts = eval_transform_parts(item.get("tr"), ctx.frame);
                    let start_opacity =
                        clamp01(eval_scalar(item.get("so"), ctx.frame, 100.0) / 100.0);
                    let end_opacity =
                        clamp01(eval_scalar(item.get("eo"), ctx.frame, 100.0) / 100.0);
                    let below = field_i64(item, "m") == Some(2);
                    let base_ops: Vec<DrawOp> = batches.drain(..).flatten().collect();
                    if base_ops.is_empty() || copies <= 0.0 {
                        batches.clear();
                        continue;
                    }
                    let total = copies.ceil() as usize;
                    let ctx_inverse = ctx.transform.invert();
                    let mut repeated: Vec<DrawOp> = Vec::new();
                    let order: Vec<usize> = if below {
                        (0..total).collect()
                    } else {
                        (0..total).rev().collect()
                    };
                    for i in order {
                        let index = i as f32 + offset;
                        let rep_matrix = transform_matrix(&parts, index);
                        let copy_opacity = if total > 1 {
                            let t = i as f32 / (total - 1) as f32;
                            start_opacity + (end_opacity - start_opacity) * t
                        } else {
                            start_opacity
                        };
                        let frac = if i + 1 == total && copies.fract() > 0.0 {
                            copies.fract()
                        } else {
                            1.0
                        };
                        for op in &base_ops {
                            if !state.tick_op() {
                                break;
                            }
                            let mut copy = op.clone();
                            if let Some(inverse) = ctx_inverse {
                                let relative = inverse.pre_concat(op.transform);
                                copy.transform =
                                    ctx.transform.pre_concat(rep_matrix).pre_concat(relative);
                            }
                            copy.opacity *= copy_opacity * frac * parts.opacity;
                            repeated.push(copy);
                        }
                    }
                    batches.push(repeated);
                    // Geometrias pendentes já foram repetidas via ops.
                    pending.clear();
                    pending_styled = false;
                    batch_start = batches.len();
                }
                // "tr" já foi consumido pelo grupo; demais modificadores
                // (rd/tw/pb/op/zz) degradam graciosamente.
                _ => {}
            }
        }

        batches.into_iter().rev().flatten().collect()
    }

    fn draw_ops(&self, ops: &[DrawOp], pixmap: &mut Pixmap) {
        for op in ops {
            if op.opacity <= 0.001 || op.contours.is_empty() {
                continue;
            }
            let mut builder = PathBuilder::new();
            for contour in &op.contours {
                contour.push_to(&mut builder);
            }
            let Some(path) = builder.finish() else {
                continue;
            };
            match &op.style {
                Style::Fill { paint, rule, blend } => {
                    let Some(paint) = make_paint(paint, op.opacity, *blend) else {
                        continue;
                    };
                    pixmap.fill_path(&path, &paint, *rule, op.transform, None);
                }
                Style::Stroke {
                    paint,
                    stroke,
                    blend,
                } => {
                    if stroke.width <= 0.0 {
                        continue;
                    }
                    let Some(paint) = make_paint(paint, op.opacity, *blend) else {
                        continue;
                    };
                    pixmap.stroke_path(&path, &paint, stroke, op.transform, None);
                }
            }
        }
    }
}

fn make_paint(kind: &PaintKind, opacity: f32, blend: BlendMode) -> Option<Paint<'static>> {
    let shader = match kind {
        PaintKind::Solid(rgba) => {
            let color = Color::from_rgba(rgba[0], rgba[1], rgba[2], clamp01(rgba[3] * opacity))?;
            tiny_skia::Shader::SolidColor(color)
        }
        PaintKind::Gradient {
            radial,
            start,
            end,
            focal,
            stops,
        } => {
            let gradient_stops: Vec<GradientStop> = stops
                .iter()
                .filter_map(|(pos, rgba)| {
                    Color::from_rgba(rgba[0], rgba[1], rgba[2], clamp01(rgba[3] * opacity))
                        .map(|color| GradientStop::new(*pos, color))
                })
                .collect();
            if gradient_stops.is_empty() {
                return None;
            }
            // Pontos em coordenadas locais: o tiny-skia aplica o transform
            // do desenho ao shader.
            if *radial {
                let radius = dist(*start, *end).max(0.001);
                let focal_point = focal.unwrap_or(*start);
                RadialGradient::new(
                    Point::from_xy(focal_point.0, focal_point.1),
                    Point::from_xy(start.0, start.1),
                    radius,
                    gradient_stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                )?
            } else {
                LinearGradient::new(
                    Point::from_xy(start.0, start.1),
                    Point::from_xy(end.0, end.1),
                    gradient_stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                )?
            }
        }
    };
    Some(Paint {
        shader,
        blend_mode: blend,
        anti_alias: true,
        force_hq_pipeline: false,
    })
}

// ---------------------------------------------------------------------------
// Layers
// ---------------------------------------------------------------------------

/// Frame local da layer: `(frame - st) / sr`.
fn local_frame(layer: &Value, frame: f32) -> f32 {
    let start = field_f32(layer, "st").unwrap_or(0.0);
    let stretch = field_f32(layer, "sr").unwrap_or(1.0);
    let stretch = if stretch == 0.0 { 1.0 } else { stretch };
    (frame - start) / stretch
}

fn layer_visible(layer: &Value, frame: f32) -> bool {
    if field_bool(layer, "hd") {
        return false;
    }
    let ip = field_f32(layer, "ip").unwrap_or(f32::NEG_INFINITY);
    let op = field_f32(layer, "op").unwrap_or(f32::INFINITY);
    frame >= ip && frame < op
}

impl TgsAnimation {
    fn render_layers(
        &self,
        layers: &[Value],
        ctx: Ctx,
        pixmap: &mut Pixmap,
        state: &mut RenderState,
        depth: usize,
    ) {
        // Lista é de cima para baixo: pinta do fundo para o topo.
        let mut consumed_mattes: HashSet<usize> = HashSet::new();
        for idx in (0..layers.len()).rev() {
            if consumed_mattes.contains(&idx) {
                continue;
            }
            let layer = &layers[idx];
            if field_bool(layer, "td") {
                // Layer de track matte: só é pintada através da layer abaixo.
                continue;
            }
            let matte_type = field_i64(layer, "tt").unwrap_or(0);
            if (1..=4).contains(&matte_type) && idx > 0 {
                let matte_idx = idx - 1;
                consumed_mattes.insert(matte_idx);
                self.render_with_matte(
                    layer,
                    &layers[matte_idx],
                    matte_type,
                    layers,
                    ctx,
                    pixmap,
                    state,
                    depth,
                );
            } else {
                self.render_layer(layer, layers, ctx, pixmap, state, depth, false);
            }
        }
    }

    /// Track matte: renderiza conteúdo e matte separados e multiplica o
    /// alpha do conteúdo pelo alpha/luma do matte (ou invertido).
    #[allow(clippy::too_many_arguments)]
    fn render_with_matte(
        &self,
        layer: &Value,
        matte_layer: &Value,
        matte_type: i64,
        siblings: &[Value],
        ctx: Ctx,
        pixmap: &mut Pixmap,
        state: &mut RenderState,
        depth: usize,
    ) {
        let (w, h) = (pixmap.width(), pixmap.height());
        let (Some(mut content), Some(mut matte)) = (Pixmap::new(w, h), Pixmap::new(w, h)) else {
            return;
        };
        let solo_ctx = Ctx {
            opacity: 1.0,
            ..ctx
        };
        self.render_layer(layer, siblings, solo_ctx, &mut content, state, depth, true);
        // O matte pode estar `hd`/`td`: renderiza mesmo assim.
        let mut matte_visible = matte_layer.clone();
        if let Some(obj) = matte_visible.as_object_mut() {
            obj.remove("hd");
            obj.remove("td");
            obj.remove("tt");
        }
        self.render_layer(
            &matte_visible,
            siblings,
            solo_ctx,
            &mut matte,
            state,
            depth,
            true,
        );

        let matte_data = matte.data();
        for (pixel, matte_px) in content
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(matte_data.as_chunks::<4>().0.iter())
        {
            let factor = match matte_type {
                1 => f32::from(matte_px[3]) / 255.0,
                2 => 1.0 - f32::from(matte_px[3]) / 255.0,
                // RGB do matte é premultiplicado: luma já inclui o alpha.
                3 => {
                    (0.2126 * f32::from(matte_px[0])
                        + 0.7152 * f32::from(matte_px[1])
                        + 0.0722 * f32::from(matte_px[2]))
                        / 255.0
                }
                _ => {
                    1.0 - (0.2126 * f32::from(matte_px[0])
                        + 0.7152 * f32::from(matte_px[1])
                        + 0.0722 * f32::from(matte_px[2]))
                        / 255.0
                }
            };
            for channel in pixel.iter_mut() {
                *channel = (f32::from(*channel) * factor).round().clamp(0.0, 255.0) as u8;
            }
        }
        let paint = PixmapPaint {
            opacity: clamp01(ctx.opacity),
            blend_mode: blend_mode_from_bm(field_i64(layer, "bm")),
            quality: FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(0, 0, content.as_ref(), &paint, Transform::identity(), None);
    }

    /// Transform acumulado dos ancestrais (`parent`/`ind`), só transform —
    /// opacidade do pai não afeta o filho no Lottie.
    fn parent_transform(
        &self,
        layer: &Value,
        siblings: &[Value],
        frame: f32,
        depth: usize,
        visited: &mut HashSet<i64>,
    ) -> Transform {
        if depth >= MAX_PARENT_DEPTH {
            return Transform::identity();
        }
        let Some(parent_ind) = field_i64(layer, "parent") else {
            return Transform::identity();
        };
        if !visited.insert(parent_ind) {
            return Transform::identity();
        }
        let Some(parent) = siblings
            .iter()
            .find(|candidate| field_i64(candidate, "ind") == Some(parent_ind))
        else {
            return Transform::identity();
        };
        let grandparent = self.parent_transform(parent, siblings, frame, depth + 1, visited);
        let parts = eval_transform_parts(parent.get("ks"), local_frame(parent, frame));
        grandparent.pre_concat(transform_matrix(&parts, 1.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_layer(
        &self,
        layer: &Value,
        siblings: &[Value],
        ctx: Ctx,
        pixmap: &mut Pixmap,
        state: &mut RenderState,
        depth: usize,
        suppress_blend: bool,
    ) {
        state.layer_renders += 1;
        if state.layer_renders > MAX_LAYER_RENDERS || depth > MAX_PRECOMP_DEPTH {
            return;
        }
        if !layer_visible(layer, ctx.frame) {
            return;
        }
        let frame = local_frame(layer, ctx.frame);
        let mut parts = eval_transform_parts(layer.get("ks"), frame);
        if field_i64(layer, "ao") == Some(1) {
            // Auto-orient: gira na direção do movimento da posição.
            if let Some(ks) = layer.get("ks") {
                let now = eval_position(ks, frame);
                let next = eval_position(ks, frame + 0.5);
                let (dx, dy) = (next.0 - now.0, next.1 - now.1);
                if dx.abs() > 0.001 || dy.abs() > 0.001 {
                    parts.rotation += dy.atan2(dx).to_degrees();
                }
            }
        }
        let mut visited = HashSet::new();
        let parent = self.parent_transform(layer, siblings, ctx.frame, 0, &mut visited);
        let full_transform = ctx
            .transform
            .pre_concat(parent)
            .pre_concat(transform_matrix(&parts, 1.0));
        let layer_opacity = clamp01(ctx.opacity * parts.opacity);
        if layer_opacity <= 0.001 {
            return;
        }
        let blend = if suppress_blend {
            BlendMode::SourceOver
        } else {
            blend_mode_from_bm(field_i64(layer, "bm"))
        };
        let masks = layer
            .get("masksProperties")
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty());
        let needs_offscreen =
            layer_opacity < 0.999 || blend != BlendMode::SourceOver || masks.is_some();

        if needs_offscreen {
            let Some(mut offscreen) = Pixmap::new(pixmap.width(), pixmap.height()) else {
                return;
            };
            let body_ctx = Ctx {
                transform: full_transform,
                opacity: 1.0,
                frame,
            };
            self.render_layer_body(layer, body_ctx, &mut offscreen, state, depth);
            if let Some(masks) = masks {
                apply_masks(&mut offscreen, masks, full_transform, frame);
            }
            let paint = PixmapPaint {
                opacity: layer_opacity,
                blend_mode: blend,
                quality: FilterQuality::Nearest,
            };
            pixmap.draw_pixmap(
                0,
                0,
                offscreen.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        } else {
            let body_ctx = Ctx {
                transform: full_transform,
                opacity: layer_opacity,
                frame,
            };
            self.render_layer_body(layer, body_ctx, pixmap, state, depth);
        }
    }

    fn render_layer_body(
        &self,
        layer: &Value,
        ctx: Ctx,
        pixmap: &mut Pixmap,
        state: &mut RenderState,
        depth: usize,
    ) {
        match field_i64(layer, "ty").unwrap_or(4) {
            4 => {
                if let Some(shapes) = layer.get("shapes").and_then(Value::as_array) {
                    let ops = self.collect_ops(shapes, ctx, state, 0);
                    self.draw_ops(&ops, pixmap);
                }
            }
            3 => {} // null: só serve de pai
            1 => {
                // Solid: retângulo sw x sh na cor `sc` (#rrggbb).
                let w = field_f32(layer, "sw").unwrap_or(0.0);
                let h = field_f32(layer, "sh").unwrap_or(0.0);
                if w > 0.0 && h > 0.0 {
                    let rgba = parse_hex_color(layer.get("sc").and_then(Value::as_str));
                    let contour = Contour {
                        start: (0.0, 0.0),
                        segs: vec![Seg::Line((w, 0.0)), Seg::Line((w, h)), Seg::Line((0.0, h))],
                        closed: true,
                    };
                    let op = DrawOp {
                        contours: vec![contour],
                        style: Style::Fill {
                            paint: PaintKind::Solid(rgba),
                            rule: FillRule::Winding,
                            blend: BlendMode::SourceOver,
                        },
                        transform: ctx.transform,
                        opacity: ctx.opacity,
                    };
                    self.draw_ops(&[op], pixmap);
                }
            }
            2 => {
                // Image: só PNG embutido (data URI) já decodificado.
                if let Some(ref_id) = layer.get("refId").and_then(Value::as_str) {
                    if let Some(image) = self.images.get(ref_id) {
                        let paint = PixmapPaint {
                            opacity: clamp01(ctx.opacity),
                            blend_mode: BlendMode::SourceOver,
                            quality: FilterQuality::Bilinear,
                        };
                        pixmap.draw_pixmap(0, 0, image.as_ref(), &paint, ctx.transform, None);
                    }
                }
            }
            0 => {
                // Precomp: layers do asset, com time-remap `tm` (segundos).
                let Some(ref_id) = layer.get("refId").and_then(Value::as_str) else {
                    return;
                };
                let Some(asset) = self.assets.get(ref_id) else {
                    return;
                };
                let Some(comp_layers) = asset.get("layers").and_then(Value::as_array) else {
                    return;
                };
                let comp_frame = if layer.get("tm").is_some() {
                    eval_scalar(layer.get("tm"), ctx.frame, 0.0) * self.fps
                } else {
                    ctx.frame
                };
                let comp_ctx = Ctx {
                    transform: ctx.transform,
                    opacity: ctx.opacity,
                    frame: comp_frame,
                };
                // Clip nos limites da precomp (w/h da layer), se declarados.
                let clip = match (field_f32(layer, "w"), field_f32(layer, "h")) {
                    (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some((w, h)),
                    _ => None,
                };
                if let Some((clip_w, clip_h)) = clip {
                    if let Some(mut offscreen) = Pixmap::new(pixmap.width(), pixmap.height()) {
                        let inner_ctx = Ctx {
                            opacity: 1.0,
                            ..comp_ctx
                        };
                        self.render_layers(
                            comp_layers,
                            inner_ctx,
                            &mut offscreen,
                            state,
                            depth + 1,
                        );
                        apply_rect_clip(&mut offscreen, ctx.transform, clip_w, clip_h);
                        let paint = PixmapPaint {
                            opacity: clamp01(ctx.opacity),
                            blend_mode: BlendMode::SourceOver,
                            quality: FilterQuality::Nearest,
                        };
                        pixmap.draw_pixmap(
                            0,
                            0,
                            offscreen.as_ref(),
                            &paint,
                            Transform::identity(),
                            None,
                        );
                        return;
                    }
                }
                self.render_layers(comp_layers, comp_ctx, pixmap, state, depth + 1);
            }
            _ => {} // texto e tipos desconhecidos: degrada
        }
    }
}

/// Multiplica o alpha do pixmap pela máscara combinada de `masksProperties`.
fn apply_masks(pixmap: &mut Pixmap, masks: &[Value], transform: Transform, frame: f32) {
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut combined = vec![0.0f32; (w as usize) * (h as usize)];
    let mut any = false;
    for mask in masks {
        let mode = mask.get("mode").and_then(Value::as_str).unwrap_or("a");
        if mode == "n" {
            continue;
        }
        let Some(path_prop) = mask.get("pt") else {
            continue;
        };
        let Some(data) = eval_path(path_prop, frame) else {
            continue;
        };
        let Some(contour) = contour_from_path(&data) else {
            continue;
        };
        let Some(mut mask_pixmap) = Pixmap::new(w, h) else {
            continue;
        };
        let opacity = clamp01(eval_scalar(mask.get("o"), frame, 100.0) / 100.0);
        let expansion = eval_scalar(mask.get("x"), frame, 0.0);
        let mut builder = PathBuilder::new();
        contour.push_to(&mut builder);
        let Some(path) = builder.finish() else {
            continue;
        };
        let paint = Paint {
            shader: tiny_skia::Shader::SolidColor(
                Color::from_rgba(1.0, 1.0, 1.0, opacity).unwrap_or(Color::WHITE),
            ),
            blend_mode: BlendMode::SourceOver,
            anti_alias: true,
            force_hq_pipeline: false,
        };
        mask_pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
        if expansion > 0.01 {
            // Expansão positiva: dilata com stroke de largura 2x.
            let stroke = Stroke {
                width: expansion * 2.0,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            mask_pixmap.stroke_path(&path, &paint, &stroke, transform, None);
        } else if expansion < -0.01 {
            // Expansão negativa: erosão aproximada apagando a borda.
            let erase = Paint {
                shader: tiny_skia::Shader::SolidColor(Color::WHITE),
                blend_mode: BlendMode::DestinationOut,
                anti_alias: true,
                force_hq_pipeline: false,
            };
            let stroke = Stroke {
                width: -expansion * 2.0,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            mask_pixmap.stroke_path(&path, &erase, &stroke, transform, None);
        }
        let inverted = field_bool(mask, "inv");
        for (acc, pixel) in combined
            .iter_mut()
            .zip(mask_pixmap.data().as_chunks::<4>().0.iter())
        {
            let mut value = f32::from(pixel[3]) / 255.0;
            if inverted {
                value = 1.0 - value;
            }
            *acc = match mode {
                "s" => *acc * (1.0 - value),
                "i" => *acc * value,
                "l" => acc.max(value),
                "d" => acc.min(value),
                "f" => (*acc - value).abs(),
                _ => *acc + value * (1.0 - *acc), // "a" (add)
            };
        }
        any = true;
    }
    if !any {
        return;
    }
    for (pixel, factor) in pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(combined.iter())
    {
        for channel in pixel.iter_mut() {
            *channel = (f32::from(*channel) * factor).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Clip retangular (limites da precomp) em coordenadas locais da layer.
fn apply_rect_clip(pixmap: &mut Pixmap, transform: Transform, clip_w: f32, clip_h: f32) {
    let Some(mut mask_pixmap) = Pixmap::new(pixmap.width(), pixmap.height()) else {
        return;
    };
    let contour = Contour {
        start: (0.0, 0.0),
        segs: vec![
            Seg::Line((clip_w, 0.0)),
            Seg::Line((clip_w, clip_h)),
            Seg::Line((0.0, clip_h)),
        ],
        closed: true,
    };
    let mut builder = PathBuilder::new();
    contour.push_to(&mut builder);
    let Some(path) = builder.finish() else {
        return;
    };
    let paint = Paint {
        shader: tiny_skia::Shader::SolidColor(Color::WHITE),
        blend_mode: BlendMode::SourceOver,
        anti_alias: true,
        force_hq_pipeline: false,
    };
    mask_pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
    for (pixel, mask_px) in pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask_pixmap.data().as_chunks::<4>().0.iter())
    {
        let factor = f32::from(mask_px[3]) / 255.0;
        for channel in pixel.iter_mut() {
            *channel = (f32::from(*channel) * factor).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn parse_hex_color(text: Option<&str>) -> [f32; 4] {
    let Some(text) = text else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let hex = text.trim_start_matches('#');
    let parse = |slice: &str| u8::from_str_radix(slice, 16).unwrap_or(0);
    if hex.len() >= 6 {
        [
            f32::from(parse(&hex[0..2])) / 255.0,
            f32::from(parse(&hex[2..4])) / 255.0,
            f32::from(parse(&hex[4..6])) / 255.0,
            1.0,
        ]
    } else if hex.len() == 3 {
        let expand = |i: usize| {
            let digit = parse(&hex[i..i + 1]);
            f32::from(digit * 16 + digit) / 255.0
        };
        [expand(0), expand(1), expand(2), 1.0]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

// ---------------------------------------------------------------------------
// Imagem embutida (data URI PNG)
// ---------------------------------------------------------------------------

fn decode_embedded_image(asset: &Value) -> Option<Pixmap> {
    let path = asset.get("p").and_then(Value::as_str)?;
    let base64 = path
        .strip_prefix("data:image/png;base64,")
        .or_else(|| path.strip_prefix("data:image/png;base64"))?;
    let bytes = decode_base64(base64)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    // PNG via crate `image` (já dependência): tiny-skia sem a
    // feature png-format elimina o png 0.17 duplicado.
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if w > 4096 || h > 4096 {
        return None;
    }
    let mut data = img.into_raw();
    // tiny-skia trabalha premultiplicado.
    for px in data.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(w, h)?)
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value_of = |byte: u8| -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some(u32::from(byte - b'A')),
            b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut acc_bits = 0u32;
    for byte in text.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        acc = (acc << 6) | value_of(byte)?;
        acc_bits += 6;
        if acc_bits >= 8 {
            acc_bits -= 8;
            out.push((acc >> acc_bits) as u8);
        }
        if out.len() > MAX_IMAGE_BYTES {
            return None;
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Testes
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn anim(json: &str) -> TgsAnimation {
        TgsAnimation::from_bytes(json.as_bytes()).expect("fixture deve parsear")
    }

    fn pixel(frame: &RgbaFrame, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * frame.width + x) * 4) as usize;
        [
            frame.rgba[idx],
            frame.rgba[idx + 1],
            frame.rgba[idx + 2],
            frame.rgba[idx + 3],
        ]
    }

    /// Retângulo 40x40 que anda da esquerda p/ direita, muda de cor
    /// (vermelho -> azul) e perde opacidade.
    const MOVING_RECT: &str = r##"{
        "v": "5.7.4", "fr": 30, "ip": 0, "op": 11, "w": 100, "h": 100,
        "layers": [{
            "ind": 1, "ty": 4, "ip": 0, "op": 11, "st": 0,
            "ks": {
                "o": {"a": 1, "k": [
                    {"t": 0, "s": [100], "e": [40], "i": {"x": [0.5], "y": [1]}, "o": {"x": [0.5], "y": [0]}},
                    {"t": 10, "s": [40]}
                ]},
                "r": {"a": 0, "k": 0},
                "p": {"a": 1, "k": [
                    {"t": 0, "s": [25, 50], "e": [75, 50], "to": [10, -20], "ti": [-10, -20],
                     "i": {"x": [0.5], "y": [1]}, "o": {"x": [0.5], "y": [0]}},
                    {"t": 10, "s": [75, 50]}
                ]},
                "a": {"a": 0, "k": [0, 0]},
                "s": {"a": 0, "k": [100, 100]}
            },
            "shapes": [{
                "ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [40, 40]},
                     "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 1,
                     "c": {"a": 1, "k": [
                        {"t": 0, "s": [1, 0, 0, 1], "e": [0, 0, 1, 1]},
                        {"t": 10, "s": [0, 0, 1, 1]}
                     ]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                ]
            }]
        }]
    }"##;

    #[test]
    fn retangulo_animado_posicao_cor_opacidade() {
        let animation = anim(MOVING_RECT);
        assert_eq!(animation.fps(), 30.0);
        assert_eq!(animation.frame_count(), 11.0);
        assert_eq!(animation.width(), 100.0);
        assert_eq!(animation.height(), 100.0);

        let first = animation.render(0.0, 100).expect("render frame 0");
        assert_eq!((first.width, first.height), (100, 100));
        let center = pixel(&first, 25, 50);
        assert!(
            center[0] > 200 && center[2] < 60 && center[3] > 200,
            "{center:?}"
        );
        assert_eq!(pixel(&first, 2, 2)[3], 0, "canto transparente");
        assert_eq!(pixel(&first, 75, 50)[3], 0, "ainda não chegou na direita");

        let last = animation.render(10.0, 100).expect("render frame 10");
        let moved = pixel(&last, 75, 50);
        assert!(moved[2] > 200 && moved[0] < 60, "azul no fim: {moved:?}");
        assert!(
            (60..=140).contains(&moved[3]),
            "opacidade ~40% no fim: {moved:?}"
        );
        assert_eq!(pixel(&last, 25, 50)[3], 0, "saiu da esquerda");

        // Frame do meio (tangentes espaciais): subiu, não está no centro.
        let middle = animation.render(5.0, 100).expect("render frame 5");
        assert_ne!(pixel(&middle, 50, 30), pixel(&first, 50, 30));
    }

    #[test]
    fn path_curvo_e_gradiente() {
        // Círculo via path Bézier + gradiente linear vermelho -> azul.
        let json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "layers": [{
                "ind": 1, "ty": 4, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                       "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]},
                       "s": {"a": 0, "k": [100, 100]}},
                "shapes": [{"ty": "gr", "it": [
                    {"ty": "sh", "ks": {"a": 0, "k": {
                        "v": [[40, 0], [0, 40], [-40, 0], [0, -40]],
                        "i": [[0, -22], [22, 0], [0, 22], [-22, 0]],
                        "o": [[0, 22], [-22, 0], [0, -22], [22, 0]],
                        "c": true
                    }}},
                    {"ty": "gf", "o": {"a": 0, "k": 100}, "r": 1, "t": 1,
                     "s": {"a": 0, "k": [-40, 0]}, "e": {"a": 0, "k": [40, 0]},
                     "g": {"p": 2, "k": {"a": 0, "k": [0, 1, 0, 0, 1, 0, 0, 1]}}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                ]}]
            }]
        }"##;
        let frame = anim(json).render(0.0, 100).expect("render");
        let left = pixel(&frame, 20, 50);
        let right = pixel(&frame, 80, 50);
        assert!(
            left[0] > 150 && left[2] < 110,
            "esquerda avermelhada: {left:?}"
        );
        assert!(
            right[2] > 150 && right[0] < 110,
            "direita azulada: {right:?}"
        );
        assert_eq!(pixel(&frame, 3, 3)[3], 0, "fora do círculo");
        assert!(pixel(&frame, 50, 50)[3] > 200, "centro preenchido");
    }

    #[test]
    fn grupo_com_transform_e_estrela_com_stroke() {
        // Barra horizontal girada 90° pelo tr do grupo vira vertical;
        // estrela sr com fill + stroke no centro.
        let json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "layers": [
                {"ind": 1, "ty": 4, "ip": 0, "op": 60,
                 "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                        "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]},
                        "s": {"a": 0, "k": [100, 100]}},
                 "shapes": [{"ty": "gr", "it": [
                    {"ty": "sr", "sy": 1, "pt": {"a": 0, "k": 5},
                     "p": {"a": 0, "k": [0, 0]}, "r": {"a": 0, "k": 0},
                     "ir": {"a": 0, "k": 10}, "is": {"a": 0, "k": 0},
                     "or": {"a": 0, "k": 24}, "os": {"a": 0, "k": 0}},
                    {"ty": "st", "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 3},
                     "lc": 2, "lj": 2, "c": {"a": 0, "k": [0, 0, 0, 1]}},
                    {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 1,
                     "c": {"a": 0, "k": [1, 0.8, 0, 1]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                 ]}]},
                {"ind": 2, "ty": 4, "ip": 0, "op": 60,
                 "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                        "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]},
                        "s": {"a": 0, "k": [100, 100]}},
                 "shapes": [{"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [80, 16]},
                     "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 1,
                     "c": {"a": 0, "k": [0, 0.7, 0, 1]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 90},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                 ]}]}
            ]
        }"##;
        let frame = anim(json).render(0.0, 100).expect("render");
        // Barra vertical (fundo): topo pintado, lateral não (estrela é menor).
        let top = pixel(&frame, 50, 14);
        assert!(
            top[1] > 120 && top[3] > 200,
            "barra girada no topo: {top:?}"
        );
        assert_eq!(pixel(&frame, 14, 50)[3], 0, "lateral vazia");
        // Estrela amarela por cima no centro.
        let center = pixel(&frame, 50, 50);
        assert!(
            center[0] > 200 && center[1] > 150,
            "estrela no centro: {center:?}"
        );
    }

    #[test]
    fn precomp_com_parent() {
        // Null em (30,50) é pai da precomp; dentro dela um retângulo verde
        // centrado em (50,50) com anchor (50,50) => cai em (30,50).
        let json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "assets": [{
                "id": "comp1",
                "layers": [{
                    "ind": 1, "ty": 4, "ip": 0, "op": 60,
                    "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                           "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]},
                           "s": {"a": 0, "k": [100, 100]}},
                    "shapes": [{"ty": "gr", "it": [
                        {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [40, 40]},
                         "r": {"a": 0, "k": 0}},
                        {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 1,
                         "c": {"a": 0, "k": [0, 1, 0, 1]}},
                        {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                         "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                         "s": {"a": 0, "k": [100, 100]}}
                    ]}]
                }]
            }],
            "layers": [
                {"ind": 2, "ty": 0, "refId": "comp1", "parent": 1, "ip": 0, "op": 60,
                 "w": 100, "h": 100,
                 "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                        "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [50, 50]},
                        "s": {"a": 0, "k": [100, 100]}}},
                {"ind": 1, "ty": 3, "ip": 0, "op": 60,
                 "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                        "p": {"a": 0, "k": [30, 50]}, "a": {"a": 0, "k": [0, 0]},
                        "s": {"a": 0, "k": [100, 100]}}}
            ]
        }"##;
        let frame = anim(json).render(0.0, 100).expect("render");
        let center = pixel(&frame, 30, 50);
        assert!(
            center[1] > 200 && center[3] > 200,
            "precomp via parent: {center:?}"
        );
        assert_eq!(pixel(&frame, 85, 50)[3], 0, "fora do retângulo");
    }

    #[test]
    fn trim_paths_e_even_odd_e_mascara() {
        // Linha horizontal com trim 0..50% e stroke grosso: só metade esquerda.
        let trim_json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "layers": [{"ind": 1, "ty": 4, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                       "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                       "s": {"a": 0, "k": [100, 100]}},
                "shapes": [{"ty": "gr", "it": [
                    {"ty": "sh", "ks": {"a": 0, "k": {
                        "v": [[10, 50], [90, 50]], "i": [[0, 0], [0, 0]],
                        "o": [[0, 0], [0, 0]], "c": false}}},
                    {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50},
                     "o": {"a": 0, "k": 0}, "m": 1},
                    {"ty": "st", "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 10},
                     "lc": 1, "lj": 1, "c": {"a": 0, "k": [1, 0, 0, 1]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                ]}]}]
        }"##;
        let frame = anim(trim_json).render(0.0, 100).expect("render trim");
        assert!(pixel(&frame, 30, 50)[3] > 200, "metade esquerda do trim");
        assert_eq!(pixel(&frame, 70, 50)[3], 0, "metade direita cortada");

        // Dois retângulos sobrepostos com fill even-odd: sobreposição vira buraco.
        let even_odd_json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "layers": [{"ind": 1, "ty": 4, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                       "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                       "s": {"a": 0, "k": [100, 100]}},
                "shapes": [{"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [35, 50]}, "s": {"a": 0, "k": [50, 50]},
                     "r": {"a": 0, "k": 0}},
                    {"ty": "rc", "p": {"a": 0, "k": [65, 50]}, "s": {"a": 0, "k": [50, 50]},
                     "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 2,
                     "c": {"a": 0, "k": [0, 0, 1, 1]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                ]}]}]
        }"##;
        let frame = anim(even_odd_json)
            .render(0.0, 100)
            .expect("render even-odd");
        assert!(pixel(&frame, 20, 50)[3] > 200, "só primeiro retângulo");
        assert_eq!(pixel(&frame, 50, 50)[3], 0, "buraco even-odd");
        assert!(pixel(&frame, 80, 50)[3] > 200, "só segundo retângulo");

        // Máscara add cobrindo a metade esquerda de um retângulo cheio.
        let mask_json = r##"{
            "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
            "layers": [{"ind": 1, "ty": 4, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                       "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]},
                       "s": {"a": 0, "k": [100, 100]}},
                "masksProperties": [{
                    "inv": false, "mode": "a",
                    "pt": {"a": 0, "k": {
                        "v": [[-50, -50], [0, -50], [0, 50], [-50, 50]],
                        "i": [[0, 0], [0, 0], [0, 0], [0, 0]],
                        "o": [[0, 0], [0, 0], [0, 0], [0, 0]], "c": true}},
                    "o": {"a": 0, "k": 100}, "x": {"a": 0, "k": 0}
                }],
                "shapes": [{"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]},
                     "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "o": {"a": 0, "k": 100}, "r": 1,
                     "c": {"a": 0, "k": [1, 0, 0, 1]}},
                    {"ty": "tr", "o": {"a": 0, "k": 100}, "r": {"a": 0, "k": 0},
                     "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]},
                     "s": {"a": 0, "k": [100, 100]}}
                ]}]}]
        }"##;
        let frame = anim(mask_json).render(0.0, 100).expect("render máscara");
        assert!(pixel(&frame, 25, 50)[3] > 200, "dentro da máscara");
        assert_eq!(pixel(&frame, 75, 50)[3], 0, "fora da máscara");
    }

    #[test]
    fn tgs_gzip_gerado_no_teste() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(MOVING_RECT.as_bytes())
            .expect("comprimir fixture");
        let tgs = encoder.finish().expect("finalizar gzip");
        assert!(tgs.starts_with(&[0x1f, 0x8b]));
        let animation = TgsAnimation::from_bytes(&tgs).expect("parse .tgs");
        let frame = animation.render(0.0, 100).expect("render .tgs");
        let center = pixel(&frame, 25, 50);
        assert!(center[0] > 200 && center[3] > 200, "{center:?}");
    }

    #[test]
    fn bytes_invalidos_dao_erro() {
        assert!(TgsAnimation::from_bytes(&[]).is_err());
        assert!(TgsAnimation::from_bytes(b"nao e sticker").is_err());
        assert!(TgsAnimation::from_bytes(b"{json quebrado").is_err());
        assert!(TgsAnimation::from_bytes(b"{\"w\":100}").is_err());
        assert!(TgsAnimation::from_bytes(&[0x1f, 0x8b, 1, 2, 3]).is_err());
        let animation = anim(MOVING_RECT);
        assert!(animation.render(0.0, 0).is_err());
        assert!(animation.render(f32::NAN, 100).is_err());
    }

    #[test]
    fn demo_sticker_real() {
        let bytes = include_bytes!("../assets/demo-sticker.tgs");
        let animation = TgsAnimation::from_bytes(bytes).expect("parse demo .tgs");
        assert_eq!(animation.fps(), 60.0);
        assert_eq!(animation.frame_count(), 90.0);
        assert_eq!(animation.width(), 512.0);
        assert_eq!(animation.height(), 512.0);

        let first = animation.render(0.0, 256).expect("render demo frame 0");
        assert_eq!((first.width, first.height), (256, 256));
        assert_eq!(first.rgba.len(), 256 * 256 * 4);
        let painted = first
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 10)
            .count();
        assert!(painted > 500, "demo deve pintar pixels: {painted}");
        assert_eq!(pixel(&first, 2, 2)[3], 0, "canto transparente");

        let later = animation.render(45.0, 256).expect("render demo frame 45");
        let different = first
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(later.rgba.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            different > 100,
            "animação deve mudar entre frames: {different}"
        );
    }
}

//! Canvas 2D: display list validada + rasterizador software próprio.
//!
//! A página desenha via `getContext('2d')` (JS no bootstrap do motor);
//! as operações chegam como JSON, são validadas aqui (tetos de
//! dimensão/operações/pontos, números finitos) e rasterizadas em RGBA
//! com anti-aliasing 2x (fill even-odd/nonzero, stroke com cap/join/
//! dash, gradientes linear/radial/cônico, clip, `globalAlpha`,
//! composite source-over/destination-out/lighter/multiply/screen/
//! darken/lighten/xor/copy, sombra aproximada, `clearRect` de verdade
//! dentro do segmento raster). Texto e `drawImage(img|video)` viram camadas
//! overlay para a UI egui pintar com fonte/textura reais, na ordem.
//!
//! Não suportado (declarado, sem fingir): WebGL (`getContext` devolve
//! `null`), `getImageData`/`toDataURL` (exigiriam leitura síncrona do
//! raster no meio do script; lançam erro), pattern de `<img>` (só de
//! canvas), texto rotacionado sai com glifos retos na posição certa.

use serde_json::Value;

use crate::css::Color;

pub const MAX_CANVAS_DIM: u32 = 2048;
pub const MAX_CANVAS_PIXELS: u64 = 4_194_304;
pub const MAX_CANVAS_OPS: usize = 5000;
pub const MAX_CANVAS_POINTS: usize = 20_000;

pub type Point = (f32, f32);
pub type Poly = Vec<Point>;

#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Solid(Color),
    Linear {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stops: Vec<(f32, Color)>,
    },
    Radial {
        x0: f32,
        y0: f32,
        r0: f32,
        x1: f32,
        y1: f32,
        r1: f32,
        stops: Vec<(f32, Color)>,
    },
    Conic {
        x: f32,
        y: f32,
        start_angle: f32,
        stops: Vec<(f32, Color)>,
    },
    PatternCanvas {
        scene: Box<CanvasScene>,
    },
}

impl Paint {
    fn color_at(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Paint::Solid(c) => rgba_f32(*c),
            Paint::Linear {
                x0,
                y0,
                x1,
                y1,
                stops,
            } => {
                let (dx, dy) = (x1 - x0, y1 - y0);
                let len2 = dx * dx + dy * dy;
                let t = if len2 <= f32::EPSILON {
                    1.0
                } else {
                    ((x - x0) * dx + (y - y0) * dy) / len2
                };
                gradient_color(stops, t)
            }
            Paint::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
                stops,
            } => {
                let dist = ((x - x1).powi(2) + (y - y1).powi(2)).sqrt();
                let _ = (x0, y0);
                let t = if (r1 - r0).abs() <= f32::EPSILON {
                    1.0
                } else {
                    (dist - r0) / (r1 - r0)
                };
                gradient_color(stops, t)
            }
            Paint::Conic {
                x: cx,
                y: cy,
                start_angle,
                stops,
            } => {
                let mut t = ((y - cy).atan2(x - cx) - start_angle) / std::f32::consts::TAU;
                t -= t.floor();
                gradient_color(stops, t)
            }
            Paint::PatternCanvas { scene } => {
                let (w, h) = (scene.width.max(1) as f32, scene.height.max(1) as f32);
                let px = x.rem_euclid(w) as u32;
                let py = y.rem_euclid(h) as u32;
                scene.raster_pixel(px, py).map(rgba_f32).unwrap_or([0.0; 4])
            }
        }
    }
    pub fn representative_color(&self) -> Color {
        match self {
            Paint::Solid(c) => *c,
            Paint::Linear { stops, .. }
            | Paint::Radial { stops, .. }
            | Paint::Conic { stops, .. } => stops
                .get(stops.len() / 2)
                .map(|(_, c)| *c)
                .unwrap_or(Color::BLACK),
            Paint::PatternCanvas { .. } => Color::BLACK,
        }
    }
}

fn rgba_f32(c: Color) -> [f32; 4] {
    [
        f32::from(c.r) / 255.0,
        f32::from(c.g) / 255.0,
        f32::from(c.b) / 255.0,
        f32::from(c.a) / 255.0,
    ]
}

fn gradient_color(stops: &[(f32, Color)], t: f32) -> [f32; 4] {
    if stops.is_empty() {
        return [0.0; 4];
    }
    let t = t.clamp(0.0, 1.0);
    if t <= stops[0].0 {
        return rgba_f32(stops[0].1);
    }
    for pair in stops.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let f = if (t1 - t0).abs() <= f32::EPSILON {
                1.0
            } else {
                (t - t0) / (t1 - t0)
            };
            let (a, b) = (rgba_f32(c0), rgba_f32(c1));
            return [
                a[0] + (b[0] - a[0]) * f,
                a[1] + (b[1] - a[1]) * f,
                a[2] + (b[2] - a[2]) * f,
                a[3] + (b[3] - a[3]) * f,
            ];
        }
    }
    rgba_f32(stops[stops.len() - 1].1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composite {
    SourceOver,
    DestinationOut,
    Copy,
    Lighter,
    Multiply,
    Screen,
    Darken,
    Lighten,
    Xor,
}

impl Composite {
    fn parse(s: &str) -> Composite {
        match s {
            "destination-out" => Composite::DestinationOut,
            "copy" => Composite::Copy,
            "lighter" => Composite::Lighter,
            "multiply" => Composite::Multiply,
            "screen" => Composite::Screen,
            "darken" => Composite::Darken,
            "lighten" => Composite::Lighten,
            "xor" => Composite::Xor,
            _ => Composite::SourceOver,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    pub color: Color,
    pub blur: f32,
    pub dx: f32,
    pub dy: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CanvasOp {
    Fill {
        polys: Vec<Poly>,
        paint: Paint,
        alpha: f32,
        even_odd: bool,
        clips: Vec<Vec<Poly>>,
        composite: Composite,
        shadow: Option<Shadow>,
    },
    Stroke {
        polys: Vec<Poly>,
        closed: Vec<bool>,
        paint: Paint,
        alpha: f32,
        width: f32,
        cap: String,
        join: String,
        dash: Vec<f32>,
        dash_offset: f32,
        clips: Vec<Vec<Poly>>,
        composite: Composite,
        shadow: Option<Shadow>,
    },
    Clear {
        poly: Poly,
        clips: Vec<Vec<Poly>>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        size: f32,
        bold: bool,
        italic: bool,
        color: Color,
        alpha: f32,
        align: String,
        baseline: String,
        stroke_width: f32,
        max_width: Option<f32>,
        angle: f32,
    },
    Image {
        node: usize,
        origin: Point,
        axis_x: Point,
        axis_y: Point,
        alpha: f32,
        /// Retângulo-fonte em pixels da fonte (drawImage de 9
        /// args); `None` = fonte inteira. Vale p/ img e p/ o
        /// frame corrente de `<video>`.
        src: Option<[f32; 4]>,
    },
    ImageScene {
        scene: Box<CanvasScene>,
        origin: Point,
        axis_x: Point,
        axis_y: Point,
        alpha: f32,
        clips: Vec<Vec<Poly>>,
        composite: Composite,
    },
    Pixels {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CanvasScene {
    pub width: u32,
    pub height: u32,
    pub ops: Vec<CanvasOp>,
    pub version: u64,
}

impl CanvasScene {
    pub fn empty(width: u32, height: u32) -> Self {
        CanvasScene {
            width: width.clamp(1, MAX_CANVAS_DIM),
            height: height.clamp(1, MAX_CANVAS_DIM),
            ops: Vec::new(),
            version: 0,
        }
    }
    pub fn from_json(raw: &str, version: u64) -> Option<CanvasScene> {
        let v: Value = serde_json::from_str(raw).ok()?;
        Self::from_value(&v, version, 0)
    }
    fn from_value(v: &Value, version: u64, depth: usize) -> Option<CanvasScene> {
        if depth > 3 {
            return None;
        }
        let width = num(v.get("width"))?.round() as i64;
        let height = num(v.get("height"))?.round() as i64;
        if width < 1
            || height < 1
            || width > i64::from(MAX_CANVAS_DIM)
            || height > i64::from(MAX_CANVAS_DIM)
        {
            return None;
        }
        if (width as u64) * (height as u64) > MAX_CANVAS_PIXELS {
            return None;
        }
        let mut ops = Vec::new();
        if let Some(arr) = v.get("ops").and_then(Value::as_array) {
            for item in arr.iter().take(MAX_CANVAS_OPS) {
                if let Some(op) = parse_op(item, depth) {
                    ops.push(op);
                }
            }
        }
        Some(CanvasScene {
            width: width as u32,
            height: height as u32,
            ops,
            version,
        })
    }
    pub fn layers(&self) -> Vec<CanvasLayer> {
        let mut layers = Vec::new();
        let mut raster = Raster::new(self.width, self.height);
        let mut dirty = false;
        for op in &self.ops {
            match op {
                CanvasOp::Text {
                    x,
                    y,
                    text,
                    size,
                    bold,
                    italic,
                    color,
                    alpha,
                    align,
                    baseline,
                    stroke_width,
                    max_width,
                    angle,
                } => {
                    if dirty {
                        layers.push(CanvasLayer::Raster(raster.finish()));
                        raster = Raster::new(self.width, self.height);
                        dirty = false;
                    }
                    layers.push(CanvasLayer::Text {
                        x: *x,
                        y: *y,
                        text: text.clone(),
                        size: *size,
                        bold: *bold,
                        italic: *italic,
                        color: *color,
                        alpha: *alpha,
                        align: align.clone(),
                        baseline: baseline.clone(),
                        stroke_width: *stroke_width,
                        max_width: *max_width,
                        angle: *angle,
                    });
                }
                CanvasOp::Image {
                    node,
                    origin,
                    axis_x,
                    axis_y,
                    alpha,
                    src,
                } => {
                    if dirty {
                        layers.push(CanvasLayer::Raster(raster.finish()));
                        raster = Raster::new(self.width, self.height);
                        dirty = false;
                    }
                    layers.push(CanvasLayer::Image {
                        node: *node,
                        origin: *origin,
                        axis_x: *axis_x,
                        axis_y: *axis_y,
                        alpha: *alpha,
                        src: *src,
                    });
                }
                other => {
                    raster.apply(other);
                    dirty = true;
                }
            }
        }
        if dirty || layers.is_empty() {
            layers.push(CanvasLayer::Raster(raster.finish()));
        }
        layers
    }
    fn raster_pixel(&self, x: u32, y: u32) -> Option<Color> {
        let mut raster = Raster::new(self.width, self.height);
        for op in &self.ops {
            if !matches!(op, CanvasOp::Text { .. } | CanvasOp::Image { .. }) {
                raster.apply(op);
            }
        }
        let img = raster.finish();
        let idx = ((y * img.width + x) * 4) as usize;
        let px = img.rgba.get(idx..idx + 4)?;
        Some(Color {
            r: px[0],
            g: px[1],
            b: px[2],
            a: px[3],
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RasterImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CanvasLayer {
    Raster(RasterImage),
    Text {
        x: f32,
        y: f32,
        text: String,
        size: f32,
        bold: bool,
        italic: bool,
        color: Color,
        alpha: f32,
        align: String,
        baseline: String,
        stroke_width: f32,
        max_width: Option<f32>,
        angle: f32,
    },
    Image {
        node: usize,
        origin: Point,
        axis_x: Point,
        axis_y: Point,
        alpha: f32,
        src: Option<[f32; 4]>,
    },
}

fn num(v: Option<&Value>) -> Option<f32> {
    let n = v?.as_f64()? as f32;
    n.is_finite().then(|| n.clamp(-1e6, 1e6))
}
fn parse_poly(v: &Value) -> Option<Poly> {
    let arr = v.as_array()?;
    let mut poly = Vec::with_capacity(arr.len().min(MAX_CANVAS_POINTS));
    for pt in arr.iter().take(MAX_CANVAS_POINTS) {
        let pair = pt.as_array()?;
        poly.push((num(pair.first())?, num(pair.get(1))?));
    }
    (poly.len() >= 2).then_some(poly)
}
fn parse_polys(v: Option<&Value>) -> Vec<Poly> {
    let mut out = Vec::new();
    let mut total = 0usize;
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr {
            if total > MAX_CANVAS_POINTS {
                break;
            }
            if let Some(poly) = parse_poly(item) {
                total += poly.len();
                out.push(poly);
            }
        }
    }
    out
}
fn parse_clips(v: Option<&Value>) -> Vec<Vec<Poly>> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr.iter().take(8) {
            let polys = parse_polys(Some(item));
            if !polys.is_empty() {
                out.push(polys);
            }
        }
    }
    out
}
fn parse_color(v: Option<&Value>) -> Color {
    v.and_then(Value::as_str)
        .and_then(Color::parse)
        .unwrap_or(Color::BLACK)
}
fn parse_stops(v: Option<&Value>) -> Vec<(f32, Color)> {
    let mut stops = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr.iter().take(64) {
            if let Some(pair) = item.as_array() {
                if let Some(t) = num(pair.first()) {
                    stops.push((t.clamp(0.0, 1.0), parse_color(pair.get(1))));
                }
            }
        }
    }
    stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    stops
}
fn parse_paint(v: Option<&Value>, depth: usize) -> Paint {
    let Some(v) = v else {
        return Paint::Solid(Color::BLACK);
    };
    match v.get("kind").and_then(Value::as_str) {
        Some("linear") => Paint::Linear {
            x0: num(v.get("x0")).unwrap_or(0.0),
            y0: num(v.get("y0")).unwrap_or(0.0),
            x1: num(v.get("x1")).unwrap_or(0.0),
            y1: num(v.get("y1")).unwrap_or(0.0),
            stops: parse_stops(v.get("stops")),
        },
        Some("radial") => Paint::Radial {
            x0: num(v.get("x0")).unwrap_or(0.0),
            y0: num(v.get("y0")).unwrap_or(0.0),
            r0: num(v.get("r0")).unwrap_or(0.0).max(0.0),
            x1: num(v.get("x1")).unwrap_or(0.0),
            y1: num(v.get("y1")).unwrap_or(0.0),
            r1: num(v.get("r1")).unwrap_or(0.0).max(0.0),
            stops: parse_stops(v.get("stops")),
        },
        Some("conic") => Paint::Conic {
            x: num(v.get("x")).unwrap_or(0.0),
            y: num(v.get("y")).unwrap_or(0.0),
            start_angle: num(v.get("startAngle")).unwrap_or(0.0),
            stops: parse_stops(v.get("stops")),
        },
        Some("pattern") => match v
            .get("scene")
            .and_then(|s| CanvasScene::from_value(s, 0, depth + 1))
        {
            Some(scene) => Paint::PatternCanvas {
                scene: Box::new(scene),
            },
            None => Paint::Solid(Color::TRANSPARENT),
        },
        _ => Paint::Solid(parse_color(v.get("color"))),
    }
}
fn parse_shadow(v: Option<&Value>) -> Option<Shadow> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    let color = parse_color(v.get("color"));
    if color.a == 0 {
        return None;
    }
    Some(Shadow {
        color,
        blur: num(v.get("blur")).unwrap_or(0.0).clamp(0.0, 100.0),
        dx: num(v.get("dx")).unwrap_or(0.0).clamp(-500.0, 500.0),
        dy: num(v.get("dy")).unwrap_or(0.0).clamp(-500.0, 500.0),
    })
}
fn alpha_of(v: &Value) -> f32 {
    num(v.get("alpha")).unwrap_or(1.0).clamp(0.0, 1.0)
}
fn composite_of(v: &Value) -> Composite {
    Composite::parse(v.get("composite").and_then(Value::as_str).unwrap_or(""))
}
fn point_of(v: Option<&Value>) -> Point {
    match v.and_then(Value::as_array) {
        Some(pair) => (
            num(pair.first()).unwrap_or(0.0),
            num(pair.get(1)).unwrap_or(0.0),
        ),
        None => (0.0, 0.0),
    }
}
fn parse_op(v: &Value, depth: usize) -> Option<CanvasOp> {
    match v.get("op").and_then(Value::as_str)? {
        "fill" => Some(CanvasOp::Fill {
            polys: parse_polys(v.get("polys")),
            paint: parse_paint(v.get("paint"), depth),
            alpha: alpha_of(v),
            even_odd: v.get("rule").and_then(Value::as_str) == Some("evenodd"),
            clips: parse_clips(v.get("clips")),
            composite: composite_of(v),
            shadow: parse_shadow(v.get("shadow")),
        }),
        "stroke" => {
            let polys = parse_polys(v.get("polys"));
            let closed = v
                .get("closed")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|b| b.as_bool().unwrap_or(false)).collect())
                .unwrap_or_else(|| vec![false; polys.len()]);
            Some(CanvasOp::Stroke {
                polys,
                closed,
                paint: parse_paint(v.get("paint"), depth),
                alpha: alpha_of(v),
                width: num(v.get("width")).unwrap_or(1.0).clamp(0.0, 500.0),
                cap: v
                    .get("cap")
                    .and_then(Value::as_str)
                    .unwrap_or("butt")
                    .to_string(),
                join: v
                    .get("join")
                    .and_then(Value::as_str)
                    .unwrap_or("miter")
                    .to_string(),
                dash: v
                    .get("dash")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .take(32)
                            .filter_map(|n| num(Some(n)))
                            .map(|n| n.max(0.0))
                            .collect()
                    })
                    .unwrap_or_default(),
                dash_offset: num(v.get("dashOffset")).unwrap_or(0.0),
                clips: parse_clips(v.get("clips")),
                composite: composite_of(v),
                shadow: parse_shadow(v.get("shadow")),
            })
        }
        "clear" => Some(CanvasOp::Clear {
            poly: parse_poly(v.get("poly")?)?,
            clips: parse_clips(v.get("clips")),
        }),
        "text" => {
            let text: String = v
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .chars()
                .take(1000)
                .collect();
            Some(CanvasOp::Text {
                x: num(v.get("x")).unwrap_or(0.0),
                y: num(v.get("y")).unwrap_or(0.0),
                text,
                size: num(v.get("size")).unwrap_or(10.0).clamp(1.0, 500.0),
                bold: v.get("bold").and_then(Value::as_bool).unwrap_or(false),
                italic: v.get("italic").and_then(Value::as_bool).unwrap_or(false),
                color: parse_paint(v.get("paint"), depth).representative_color(),
                alpha: alpha_of(v),
                align: v
                    .get("align")
                    .and_then(Value::as_str)
                    .unwrap_or("start")
                    .to_string(),
                baseline: v
                    .get("baseline")
                    .and_then(Value::as_str)
                    .unwrap_or("alphabetic")
                    .to_string(),
                stroke_width: num(v.get("strokeWidth")).unwrap_or(0.0).clamp(0.0, 100.0),
                max_width: num(v.get("maxWidth")).filter(|w| *w > 0.0),
                angle: num(v.get("angle")).unwrap_or(0.0),
            })
        }
        "image" => Some(CanvasOp::Image {
            node: v.get("node").and_then(Value::as_u64)? as usize,
            origin: point_of(v.get("origin")),
            axis_x: point_of(v.get("axisX")),
            axis_y: point_of(v.get("axisY")),
            alpha: alpha_of(v),
            src: v.get("src").and_then(Value::as_array).and_then(|arr| {
                if arr.len() != 4 {
                    return None;
                }
                let mut rect = [0.0f32; 4];
                for (slot, item) in rect.iter_mut().zip(arr) {
                    *slot = num(Some(item))?;
                }
                (rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
            }),
        }),
        "imageScene" => Some(CanvasOp::ImageScene {
            scene: Box::new(CanvasScene::from_value(v.get("scene")?, 0, depth + 1)?),
            origin: point_of(v.get("origin")),
            axis_x: point_of(v.get("axisX")),
            axis_y: point_of(v.get("axisY")),
            alpha: alpha_of(v),
            clips: parse_clips(v.get("clips")),
            composite: composite_of(v),
        }),
        "pixels" => {
            let width = (num(v.get("width"))?.round() as i64).clamp(0, 2048) as u32;
            let height = (num(v.get("height"))?.round() as i64).clamp(0, 2048) as u32;
            let expected = (width as usize) * (height as usize) * 4;
            if expected == 0 || expected > 4 * 1024 * 1024 {
                return None;
            }
            let data: Vec<u8> = v
                .get("data")
                .and_then(Value::as_array)?
                .iter()
                .take(expected)
                .map(|n| n.as_u64().unwrap_or(0).min(255) as u8)
                .collect();
            if data.len() < expected {
                return None;
            }
            Some(CanvasOp::Pixels {
                x: num(v.get("x")).unwrap_or(0.0).round() as i32,
                y: num(v.get("y")).unwrap_or(0.0).round() as i32,
                width,
                height,
                data,
            })
        }
        _ => None,
    }
}

struct Raster {
    width: u32,
    height: u32,
    scale: u32,
    buf: Vec<[f32; 4]>,
}

impl Raster {
    fn new(width: u32, height: u32) -> Raster {
        let scale = if u64::from(width) * u64::from(height) <= 1_048_576 {
            2
        } else {
            1
        };
        Raster {
            width,
            height,
            scale,
            buf: vec![[0.0; 4]; (width * scale * height * scale) as usize],
        }
    }
    fn finish(self) -> RasterImage {
        let (w, h, s) = (self.width, self.height, self.scale);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for dy in 0..s {
                    for dx in 0..s {
                        let px = self.buf[((y * s + dy) * w * s + x * s + dx) as usize];
                        for (a, v) in acc.iter_mut().zip(px) {
                            *a += v;
                        }
                    }
                }
                let n = (s * s) as f32;
                let a = (acc[3] / n).clamp(0.0, 1.0);
                let idx = ((y * w + x) * 4) as usize;
                if a > 0.0 {
                    for c in 0..3 {
                        rgba[idx + c] = ((acc[c] / n / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
                rgba[idx + 3] = (a * 255.0).round() as u8;
            }
        }
        RasterImage {
            width: w,
            height: h,
            rgba,
        }
    }
    fn blend(&mut self, x: i32, y: i32, src: [f32; 4], composite: Composite) {
        let (w, h) = (
            (self.width * self.scale) as i32,
            (self.height * self.scale) as i32,
        );
        if x < 0 || y < 0 || x >= w || y >= h {
            return;
        }
        let idx = (y * w + x) as usize;
        let dst = self.buf[idx];
        let out = match composite {
            Composite::SourceOver => {
                let f = 1.0 - src[3];
                [
                    src[0] + dst[0] * f,
                    src[1] + dst[1] * f,
                    src[2] + dst[2] * f,
                    src[3] + dst[3] * f,
                ]
            }
            Composite::DestinationOut => {
                let f = 1.0 - src[3];
                [dst[0] * f, dst[1] * f, dst[2] * f, dst[3] * f]
            }
            Composite::Copy => src,
            Composite::Lighter => [
                (src[0] + dst[0]).min(1.0),
                (src[1] + dst[1]).min(1.0),
                (src[2] + dst[2]).min(1.0),
                (src[3] + dst[3]).min(1.0),
            ],
            Composite::Xor => {
                let (fs, fd) = (1.0 - dst[3], 1.0 - src[3]);
                [
                    src[0] * fs + dst[0] * fd,
                    src[1] * fs + dst[1] * fd,
                    src[2] * fs + dst[2] * fd,
                    src[3] * fs + dst[3] * fd,
                ]
            }
            Composite::Multiply | Composite::Screen | Composite::Darken | Composite::Lighten => {
                let straight = |p: [f32; 4]| -> [f32; 3] {
                    if p[3] > 0.0 {
                        [p[0] / p[3], p[1] / p[3], p[2] / p[3]]
                    } else {
                        [0.0; 3]
                    }
                };
                let (s, d) = (straight(src), straight(dst));
                let mut blended = [0.0; 3];
                for c in 0..3 {
                    blended[c] = match composite {
                        Composite::Multiply => s[c] * d[c],
                        Composite::Screen => s[c] + d[c] - s[c] * d[c],
                        Composite::Darken => s[c].min(d[c]),
                        _ => s[c].max(d[c]),
                    };
                }
                [
                    blended[0] * src[3] + dst[0] * (1.0 - src[3]),
                    blended[1] * src[3] + dst[1] * (1.0 - src[3]),
                    blended[2] * src[3] + dst[2] * (1.0 - src[3]),
                    src[3] + dst[3] * (1.0 - src[3]),
                ]
            }
        };
        self.buf[idx] = out;
    }
    fn apply(&mut self, op: &CanvasOp) {
        match op {
            CanvasOp::Fill {
                polys,
                paint,
                alpha,
                even_odd,
                clips,
                composite,
                shadow,
            } => {
                if let Some(sh) = shadow {
                    self.fill_shadow(polys, *even_odd, clips, sh, *alpha);
                }
                self.fill(
                    polys,
                    paint,
                    *alpha,
                    *even_odd,
                    clips,
                    *composite,
                    (0.0, 0.0),
                );
            }
            CanvasOp::Stroke {
                polys,
                closed,
                paint,
                alpha,
                width,
                cap,
                join,
                dash,
                dash_offset,
                clips,
                composite,
                shadow,
            } => {
                if let Some(sh) = shadow {
                    let shadow_paint = Paint::Solid(sh.color);
                    self.stroke(
                        polys,
                        closed,
                        &shadow_paint,
                        *alpha * 0.6,
                        *width,
                        cap,
                        join,
                        dash,
                        *dash_offset,
                        clips,
                        Composite::SourceOver,
                        (sh.dx, sh.dy),
                    );
                }
                self.stroke(
                    polys,
                    closed,
                    paint,
                    *alpha,
                    *width,
                    cap,
                    join,
                    dash,
                    *dash_offset,
                    clips,
                    *composite,
                    (0.0, 0.0),
                );
            }
            CanvasOp::Clear { poly, clips } => {
                let paint = Paint::Solid(Color::WHITE);
                self.fill(
                    std::slice::from_ref(poly),
                    &paint,
                    1.0,
                    false,
                    clips,
                    Composite::DestinationOut,
                    (0.0, 0.0),
                );
            }
            CanvasOp::ImageScene {
                scene,
                origin,
                axis_x,
                axis_y,
                alpha,
                clips,
                composite,
            } => self.image_scene(scene, *origin, *axis_x, *axis_y, *alpha, clips, *composite),
            CanvasOp::Pixels {
                x,
                y,
                width,
                height,
                data,
            } => {
                for row in 0..*height {
                    for col in 0..*width {
                        let i = ((row * width + col) * 4) as usize;
                        let c = Color {
                            r: data[i],
                            g: data[i + 1],
                            b: data[i + 2],
                            a: data[i + 3],
                        };
                        let px = premultiply(rgba_f32(c), 1.0);
                        for dy in 0..self.scale as i32 {
                            for dx in 0..self.scale as i32 {
                                self.blend(
                                    (x + col as i32) * self.scale as i32 + dx,
                                    (y + row as i32) * self.scale as i32 + dy,
                                    px,
                                    Composite::Copy,
                                );
                            }
                        }
                    }
                }
            }
            CanvasOp::Text { .. } | CanvasOp::Image { .. } => {}
        }
    }
    fn fill_shadow(
        &mut self,
        polys: &[Poly],
        even_odd: bool,
        clips: &[Vec<Poly>],
        shadow: &Shadow,
        alpha: f32,
    ) {
        let paint = Paint::Solid(shadow.color);
        let steps = if shadow.blur > 1.0 { 3 } else { 1 };
        let spread = shadow.blur / 2.0;
        let a = alpha * 0.6 / (steps * steps) as f32;
        for i in 0..steps {
            for j in 0..steps {
                let ox = shadow.dx + spread * (i as f32 / (steps - 1).max(1) as f32 - 0.5);
                let oy = shadow.dy + spread * (j as f32 / (steps - 1).max(1) as f32 - 0.5);
                self.fill(
                    polys,
                    &paint,
                    a,
                    even_odd,
                    clips,
                    Composite::SourceOver,
                    (ox, oy),
                );
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn fill(
        &mut self,
        polys: &[Poly],
        paint: &Paint,
        alpha: f32,
        even_odd: bool,
        clips: &[Vec<Poly>],
        composite: Composite,
        offset: Point,
    ) {
        if alpha <= 0.0 || polys.is_empty() {
            return;
        }
        let s = self.scale as f32;
        let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
        for poly in polys {
            for (_, y) in poly {
                min_y = min_y.min(y + offset.1);
                max_y = max_y.max(y + offset.1);
            }
        }
        let y_start = ((min_y * s).floor() as i32).max(0);
        let y_end = ((max_y * s).ceil() as i32).min((self.height * self.scale) as i32);
        let mut edges: Vec<(f32, f32, f32, f32)> = Vec::new();
        for poly in polys {
            if poly.len() < 2 {
                continue;
            }
            for i in 0..poly.len() {
                let a = poly[i];
                let b = poly[(i + 1) % poly.len()];
                edges.push((
                    (a.0 + offset.0) * s,
                    (a.1 + offset.1) * s,
                    (b.0 + offset.0) * s,
                    (b.1 + offset.1) * s,
                ));
            }
        }
        for y in y_start..y_end {
            let yc = y as f32 + 0.5;
            let mut crossings: Vec<(f32, i32)> = Vec::new();
            for &(x0, y0, x1, y1) in &edges {
                if (y0 <= yc && y1 > yc) || (y1 <= yc && y0 > yc) {
                    let t = (yc - y0) / (y1 - y0);
                    crossings.push((x0 + t * (x1 - x0), if y1 > y0 { 1 } else { -1 }));
                }
            }
            crossings.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut spans: Vec<(f32, f32)> = Vec::new();
            if even_odd {
                for pair in crossings.chunks(2) {
                    if pair.len() == 2 {
                        spans.push((pair[0].0, pair[1].0));
                    }
                }
            } else {
                let mut winding = 0i32;
                let mut span_start: Option<f32> = None;
                for (x, w) in &crossings {
                    let before = winding;
                    winding += w;
                    if before == 0 && winding != 0 {
                        span_start = Some(*x);
                    } else if before != 0 && winding == 0 {
                        if let Some(start) = span_start.take() {
                            spans.push((start, *x));
                        }
                    }
                }
            }
            for (xa, xb) in spans {
                let x_start = (xa.floor() as i32).max(0);
                let x_end = (xb.ceil() as i32).min((self.width * self.scale) as i32);
                for x in x_start..x_end {
                    let (cx, cy) = ((x as f32 + 0.5) / s, yc / s);
                    if !inside_clips(clips, cx, cy) {
                        continue;
                    }
                    let color = paint.color_at(cx - offset.0, cy - offset.1);
                    self.blend(x, y, premultiply(color, alpha), composite);
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn stroke(
        &mut self,
        polys: &[Poly],
        closed: &[bool],
        paint: &Paint,
        alpha: f32,
        width: f32,
        cap: &str,
        join: &str,
        dash: &[f32],
        dash_offset: f32,
        clips: &[Vec<Poly>],
        composite: Composite,
        offset: Point,
    ) {
        if alpha <= 0.0 || width <= 0.0 {
            return;
        }
        let s = self.scale as f32;
        let half = width / 2.0;
        let dash_pattern: Vec<f32> = if dash.is_empty() || dash.iter().all(|d| *d <= 0.0) {
            Vec::new()
        } else if dash.len() % 2 == 1 {
            dash.iter().chain(dash.iter()).copied().collect()
        } else {
            dash.to_vec()
        };
        let dash_total: f32 = dash_pattern.iter().sum();
        let dash_on = |dist: f32| -> bool {
            if dash_pattern.is_empty() || dash_total <= 0.0 {
                return true;
            }
            let mut pos = (dist + dash_offset).rem_euclid(dash_total);
            for (i, seg) in dash_pattern.iter().enumerate() {
                if pos < *seg {
                    return i % 2 == 0;
                }
                pos -= seg;
            }
            true
        };
        for (pi, poly) in polys.iter().enumerate() {
            if poly.len() < 2 {
                continue;
            }
            let is_closed = closed.get(pi).copied().unwrap_or(false);
            let seg_count = if is_closed {
                poly.len()
            } else {
                poly.len() - 1
            };
            let mut cumulative = 0.0f32;
            for i in 0..seg_count {
                let a = (poly[i].0 + offset.0, poly[i].1 + offset.1);
                let b_raw = poly[(i + 1) % poly.len()];
                let b = (b_raw.0 + offset.0, b_raw.1 + offset.1);
                let seg_len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
                let pad = half + 1.0;
                let x_start = (((a.0.min(b.0) - pad) * s).floor() as i32).max(0);
                let x_end = (((a.0.max(b.0) + pad) * s).ceil() as i32)
                    .min((self.width * self.scale) as i32);
                let y_start = (((a.1.min(b.1) - pad) * s).floor() as i32).max(0);
                let y_end = (((a.1.max(b.1) + pad) * s).ceil() as i32)
                    .min((self.height * self.scale) as i32);
                for y in y_start..y_end {
                    for x in x_start..x_end {
                        let p = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
                        let (dist, t) = point_segment(p, a, b);
                        let along = cumulative + t * seg_len;
                        let inside = if dist <= half {
                            let at_start = i == 0 && !is_closed && t <= 0.0;
                            let at_end = i == seg_count - 1 && !is_closed && t >= 1.0;
                            if (at_start || at_end) && cap == "butt" {
                                let proj = if at_start {
                                    (p.0 - a.0) * (b.0 - a.0) + (p.1 - a.1) * (b.1 - a.1)
                                } else {
                                    (p.0 - b.0) * (b.0 - a.0) + (p.1 - b.1) * (b.1 - a.1)
                                };
                                if at_start {
                                    proj >= 0.0
                                } else {
                                    proj <= 0.0
                                }
                            } else {
                                true
                            }
                        } else if join == "round" || cap == "round" {
                            let da = ((p.0 - a.0).powi(2) + (p.1 - a.1).powi(2)).sqrt();
                            let db = ((p.0 - b.0).powi(2) + (p.1 - b.1).powi(2)).sqrt();
                            da <= half || db <= half
                        } else {
                            false
                        };
                        if inside && dash_on(along) && inside_clips(clips, p.0, p.1) {
                            let color = paint.color_at(p.0 - offset.0, p.1 - offset.1);
                            self.blend(x, y, premultiply(color, alpha), composite);
                        }
                    }
                }
                cumulative += seg_len;
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn image_scene(
        &mut self,
        scene: &CanvasScene,
        origin: Point,
        axis_x: Point,
        axis_y: Point,
        alpha: f32,
        clips: &[Vec<Poly>],
        composite: Composite,
    ) {
        let det = axis_x.0 * axis_y.1 - axis_x.1 * axis_y.0;
        if det.abs() <= f32::EPSILON || alpha <= 0.0 {
            return;
        }
        let corners = [
            origin,
            (origin.0 + axis_x.0, origin.1 + axis_x.1),
            (origin.0 + axis_y.0, origin.1 + axis_y.1),
            (
                origin.0 + axis_x.0 + axis_y.0,
                origin.1 + axis_x.1 + axis_y.1,
            ),
        ];
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for c in corners {
            min_x = min_x.min(c.0);
            min_y = min_y.min(c.1);
            max_x = max_x.max(c.0);
            max_y = max_y.max(c.1);
        }
        let s = self.scale as f32;
        let x_start = ((min_x * s).floor() as i32).max(0);
        let x_end = ((max_x * s).ceil() as i32).min((self.width * self.scale) as i32);
        let y_start = ((min_y * s).floor() as i32).max(0);
        let y_end = ((max_y * s).ceil() as i32).min((self.height * self.scale) as i32);
        let mut src = Raster::new(scene.width, scene.height);
        for op in &scene.ops {
            if !matches!(op, CanvasOp::Text { .. } | CanvasOp::Image { .. }) {
                src.apply(op);
            }
        }
        let src_img = src.finish();
        for y in y_start..y_end {
            for x in x_start..x_end {
                let p = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
                let d = (p.0 - origin.0, p.1 - origin.1);
                let u = (d.0 * axis_y.1 - d.1 * axis_y.0) / det;
                let v = (axis_x.0 * d.1 - axis_x.1 * d.0) / det;
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                if !inside_clips(clips, p.0, p.1) {
                    continue;
                }
                let sx = (u * scene.width as f32) as u32;
                let sy = (v * scene.height as f32) as u32;
                let idx = ((sy * src_img.width + sx) * 4) as usize;
                if let Some(px) = src_img.rgba.get(idx..idx + 4) {
                    let color = [
                        f32::from(px[0]) / 255.0,
                        f32::from(px[1]) / 255.0,
                        f32::from(px[2]) / 255.0,
                        f32::from(px[3]) / 255.0,
                    ];
                    self.blend(x, y, premultiply(color, alpha), composite);
                }
            }
        }
    }
}

fn premultiply(color: [f32; 4], alpha: f32) -> [f32; 4] {
    let a = (color[3] * alpha).clamp(0.0, 1.0);
    [color[0] * a, color[1] * a, color[2] * a, a]
}
fn point_segment(p: Point, a: Point, b: Point) -> (f32, f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= f32::EPSILON {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    let closest = (a.0 + t * dx, a.1 + t * dy);
    (
        ((p.0 - closest.0).powi(2) + (p.1 - closest.1).powi(2)).sqrt(),
        t,
    )
}
fn point_in_polys(polys: &[Poly], x: f32, y: f32) -> bool {
    let mut winding = 0i32;
    for poly in polys {
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            if a.1 <= y {
                if b.1 > y && is_left(a, b, x, y) > 0.0 {
                    winding += 1;
                }
            } else if b.1 <= y && is_left(a, b, x, y) < 0.0 {
                winding -= 1;
            }
        }
    }
    winding != 0
}
fn is_left(a: Point, b: Point, x: f32, y: f32) -> f32 {
    (b.0 - a.0) * (y - a.1) - (x - a.0) * (b.1 - a.1)
}
fn inside_clips(clips: &[Vec<Poly>], x: f32, y: f32) -> bool {
    clips.iter().all(|polys| point_in_polys(polys, x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scene(json: &str) -> CanvasScene {
        CanvasScene::from_json(json, 1).expect("cena")
    }
    fn pixel(img: &RasterImage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        [
            img.rgba[i],
            img.rgba[i + 1],
            img.rgba[i + 2],
            img.rgba[i + 3],
        ]
    }
    fn first_raster(scene: &CanvasScene) -> RasterImage {
        match &scene.layers()[0] {
            CanvasLayer::Raster(img) => img.clone(),
            other => panic!("esperava raster, veio {other:?}"),
        }
    }
    #[test]
    fn fill_rect_gradiente_e_clear() {
        let s = scene(
            r##"{"width":40,"height":20,"ops":[
          {"op":"fill","polys":[[[0,0],[40,0],[40,20],[0,20]]],
           "paint":{"kind":"linear","x0":0,"y0":0,"x1":40,"y1":0,
                    "stops":[[0,"#ff0000"],[1,"#0000ff"]]},"alpha":1},
          {"op":"clear","poly":[[0,0],[10,0],[10,20],[0,20]]}]}"##,
        );
        let img = first_raster(&s);
        assert_eq!(pixel(&img, 2, 10)[3], 0, "clear apagou");
        let left = pixel(&img, 12, 10);
        let right = pixel(&img, 38, 10);
        assert!(left[0] > left[2], "esquerda avermelhada: {left:?}");
        assert!(right[2] > right[0], "direita azulada: {right:?}");
        assert_eq!(right[3], 255);
    }
    #[test]
    fn stroke_dash_clip_e_evenodd() {
        let s = scene(
            r##"{"width":60,"height":30,"ops":[
          {"op":"fill","polys":[[[0,0],[60,0],[60,30],[0,30]],[[10,5],[50,5],[50,25],[10,25]]],
           "paint":{"kind":"solid","color":"#00ff00"},"alpha":1,"rule":"evenodd"},
          {"op":"stroke","polys":[[[0,15],[60,15]]],"closed":[false],
           "paint":{"kind":"solid","color":"#ff0000"},"alpha":1,"width":4,
           "dash":[10,10],"clips":[[[[0,0],[30,0],[30,30],[0,30]]]]}]}"##,
        );
        let img = first_raster(&s);
        assert_eq!(pixel(&img, 30, 8)[3], 0);
        assert_eq!(pixel(&img, 5, 15), [255, 0, 0, 255]);
        assert_ne!(pixel(&img, 15, 15), [255, 0, 0, 255]);
        assert_ne!(pixel(&img, 35, 15), [255, 0, 0, 255]);
    }
    #[test]
    fn texto_e_imagem_sao_camadas_na_ordem() {
        let s = scene(
            r##"{"width":50,"height":50,"ops":[
          {"op":"fill","polys":[[[0,0],[50,0],[50,50],[0,50]]],
           "paint":{"kind":"solid","color":"#111111"},"alpha":1},
          {"op":"text","x":5,"y":20,"text":"oi","size":16,"bold":true,
           "paint":{"kind":"solid","color":"#ffffff"},"alpha":1},
          {"op":"image","node":7,"origin":[0,0],"axisX":[50,0],"axisY":[0,50],"alpha":0.5}]}"##,
        );
        let layers = s.layers();
        assert_eq!(layers.len(), 3);
        assert!(matches!(&layers[1], CanvasLayer::Text { text, .. } if text == "oi"));
        assert!(matches!(&layers[2], CanvasLayer::Image { node: 7, .. }));
    }
    #[test]
    fn cena_hostil_e_limitada() {
        assert!(CanvasScene::from_json(r#"{"width":99999,"height":99999,"ops":[]}"#, 1).is_none());
        let many = format!("{{\"width\":10,\"height\":10,\"ops\":[{}]}}",
            vec![r##"{"op":"fill","polys":[[[0,0],[1,0],[1,1]]],"paint":{"kind":"solid","color":"#fff"},"alpha":1}"##;
                 MAX_CANVAS_OPS + 10].join(","));
        let s = CanvasScene::from_json(&many, 1).expect("limitada");
        assert_eq!(s.ops.len(), MAX_CANVAS_OPS);
        assert!(CanvasScene::from_json("lixo", 1).is_none());
    }
}

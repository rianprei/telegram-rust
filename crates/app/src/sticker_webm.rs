//! Motor WebM (VP9 + alpha) em Rust puro, para stickers de vídeo do Telegram.
//!
//! Demux EBML próprio (os demuxers prontos não expõem `BlockAdditional`, que é
//! onde mora o alpha do WebM) + decode VP9 via `rusty_vp9` (crate pura, sem
//! dependências). Só `std` + `rusty_vp9`.
//!
//! Suporte real:
//! - DocType `webm` ou `matroska`; Segment e Cluster com tamanho unknown
//!   (streaming) são aceitos; os demais elementos precisam de tamanho conhecido.
//! - `Info/TimestampScale`, `Tracks/TrackEntry` (número, tipo, CodecID,
//!   DefaultDuration, PixelWidth/Height, AlphaMode), `Cluster/Timestamp`,
//!   `SimpleBlock` e `BlockGroup` com `BlockAdditions/BlockMore/BlockAddID=1`
//!   (`BlockAdditional` = stream VP9 de alpha; o plano Y dele é o alpha).
//! - Lacing none, Xiph, fixed e EBML.
//! - VP9 profile 0–3, 8/10/12 bits (reduzido para 8), subsampling 4:2:0,
//!   4:2:2 e 4:4:4. Conversão YUV→RGB BT.601 limited range (o padrão dos
//!   stickers; o `DecodedFrame` da crate não expõe colorspace/range).
//! - Alpha pareado com a cor por ordem de frame. Sem alpha: alpha = 255 e
//!   `has_alpha = false`.
//!
//! Limitações honestas:
//! - **VP8 (`V_VP8`) não é suportado**: não há decoder VP8 puro aqui; retorna
//!   erro claro. Stickers de vídeo do Telegram são VP9.
//! - Lacing dentro de `BlockGroup` com alpha: o `BlockAdditional` é associado
//!   só ao primeiro sub-frame do lace (arquivos reais com alpha não usam lacing).
//! - Anti-DoS: entrada ≤ 32 MiB, bloco ≤ 16 MiB, dimensões ≤ 4096×4096
//!   (≤ 16 MP/frame), no máximo [`MAX_FRAMES`] frames decodificados (o resto é
//!   truncado, não é erro) e teto de pacotes/elementos parseados.

use std::collections::VecDeque;

use rusty_vp9::{DecodedFrame, Error as Vp9Error, Vp9Decoder};

/// Um frame RGBA não-premultiplicado, `rgba.len() == width * height * 4`.
#[derive(Clone, Debug)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Animação decodificada inteira em memória (stickers são curtos).
#[derive(Clone, Debug)]
pub struct WebmAnimation {
    pub fps: f32,
    pub frames: Vec<RgbaFrame>,
    // Informativo p/ UI/testes; o alpha já vem nos pixels.
    #[allow(dead_code)]
    pub has_alpha: bool,
}

/// Teto de frames decodificados (anti-DoS); acima disso trunca.
const MAX_FRAMES: usize = 300;
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_BLOCK_BYTES: usize = 16 * 1024 * 1024;
const MAX_PACKETS: usize = 8192;
const MAX_ELEMENTS: usize = 1_000_000;
const MAX_TRACKS: usize = 64;
const MAX_DIM: u32 = 4096;
const MAX_PIXELS: u64 = 16_777_216;

// IDs EBML/Matroska usados.
const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOC_TYPE: u32 = 0x4282;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_DEFAULT_DURATION: u32 = 0x0023_E383;
const ID_FLAG_ENABLED: u32 = 0xB9;
const ID_MAX_BLOCK_ADDITION_ID: u32 = 0x55EE;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_ALPHA_MODE: u32 = 0x53C0;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_BLOCK_ADDITIONS: u32 = 0x75A1;
const ID_BLOCK_MORE: u32 = 0xA6;
const ID_BLOCK_ADD_ID: u32 = 0xEE;
const ID_BLOCK_ADDITIONAL: u32 = 0xA5;
const ID_POSITION: u32 = 0xA7;
const ID_PREV_SIZE: u32 = 0xAB;
const ID_SILENT_TRACKS: u32 = 0x5854;
const ID_VOID: u32 = 0xEC;
const ID_CRC32: u32 = 0xBF;

/// Decodifica um WebM VP9 (com ou sem alpha) para frames RGBA.
///
/// `max_size` é o teto do lado maior de cada frame (downscale bilinear
/// premultiplicado, sem upscale); `max_size == 0` significa sem downscale.
/// Erros são `String` em português.
pub fn decode_webm(bytes: &[u8], max_size: u32) -> Result<WebmAnimation, String> {
    if bytes.is_empty() {
        return Err("arquivo WebM vazio".to_string());
    }
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "arquivo WebM grande demais: {} bytes (limite {MAX_INPUT_BYTES})",
            bytes.len()
        ));
    }

    let mut parser = Parser {
        bytes,
        elements: 0,
        timestamp_scale_ns: 1_000_000, // padrão Matroska: 1 ms por tick
        tracks: Vec::new(),
        packets: Vec::new(),
    };
    parser.parse_file()?;

    let track = select_video_track(&parser.tracks)?;
    if let (Some(w), Some(h)) = (track.pixel_width, track.pixel_height) {
        if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
            return Err(format!("dimensões de vídeo absurdas no header: {w}x{h}"));
        }
    }
    let default_duration_ns = track.default_duration_ns;
    let track_number = track.number;

    let packets: Vec<&Packet> = parser
        .packets
        .iter()
        .filter(|p| p.track == track_number)
        .collect();
    if packets.is_empty() {
        return Err("nenhum bloco de vídeo encontrado no WebM".to_string());
    }
    // Alpha de verdade = BlockAdditional presente. AlphaMode=1 sem
    // BlockAdditional não produz alpha (has_alpha fica false).
    let alpha_expected = packets.iter().any(|p| p.alpha.is_some());

    let mut color_dec = Vp9Decoder::new();
    let mut alpha_dec = Vp9Decoder::new();
    let mut color_q: VecDeque<DecodedFrame> = VecDeque::new();
    let mut alpha_q: VecDeque<DecodedFrame> = VecDeque::new();
    let mut emitter = Emitter {
        frames: Vec::new(),
        pts_ticks: Vec::new(),
        last_alpha: None,
        has_alpha: false,
        alpha_expected,
        max_size,
    };

    for packet in &packets {
        if emitter.frames.len() >= MAX_FRAMES {
            break;
        }
        let (start, end) = packet.color;
        color_dec
            .push(&bytes[start..end], Some(packet.ts_ticks))
            .map_err(|e| format!("erro ao decodificar VP9 (cor): {e}"))?;
        drain(&mut color_dec, &mut color_q, "cor")?;
        if alpha_expected {
            if let Some((a_start, a_end)) = packet.alpha {
                alpha_dec
                    .push(&bytes[a_start..a_end], Some(packet.ts_ticks))
                    .map_err(|e| format!("erro ao decodificar VP9 (alpha): {e}"))?;
                drain(&mut alpha_dec, &mut alpha_q, "alpha")?;
            }
        }
        emitter.emit_ready(&mut color_q, &mut alpha_q, false)?;
    }
    if emitter.frames.len() < MAX_FRAMES {
        color_dec.flush();
        drain(&mut color_dec, &mut color_q, "cor")?;
        if alpha_expected {
            alpha_dec.flush();
            drain(&mut alpha_dec, &mut alpha_q, "alpha")?;
        }
        emitter.emit_ready(&mut color_q, &mut alpha_q, true)?;
    }

    if emitter.frames.is_empty() {
        return Err("nenhum frame VP9 decodificado do WebM".to_string());
    }
    let fps = compute_fps(
        &emitter.pts_ticks,
        parser.timestamp_scale_ns,
        default_duration_ns,
    );
    Ok(WebmAnimation {
        fps,
        frames: emitter.frames,
        has_alpha: emitter.has_alpha,
    })
}

/// Puxa todos os frames disponíveis do decoder para a fila.
fn drain(
    dec: &mut Vp9Decoder,
    queue: &mut VecDeque<DecodedFrame>,
    rotulo: &str,
) -> Result<(), String> {
    loop {
        match dec.next_frame() {
            Ok(frame) => queue.push_back(frame),
            Err(Vp9Error::Again | Vp9Error::Eof) => return Ok(()),
            Err(e) => return Err(format!("erro ao decodificar VP9 ({rotulo}): {e}")),
        }
    }
}

/// Pareia cor+alpha por ordem e converte para RGBA.
struct Emitter {
    frames: Vec<RgbaFrame>,
    pts_ticks: Vec<i64>,
    last_alpha: Option<DecodedFrame>,
    has_alpha: bool,
    alpha_expected: bool,
    max_size: u32,
}

impl Emitter {
    /// Emite enquanto houver cor (e alpha, se esperado). No flush final,
    /// cor sem alpha correspondente usa o último alpha visto (ou opaco).
    fn emit_ready(
        &mut self,
        color_q: &mut VecDeque<DecodedFrame>,
        alpha_q: &mut VecDeque<DecodedFrame>,
        final_flush: bool,
    ) -> Result<(), String> {
        while self.frames.len() < MAX_FRAMES {
            if color_q.is_empty() {
                break;
            }
            if self.alpha_expected && alpha_q.is_empty() && !final_flush {
                break; // espera o alpha deste frame chegar
            }
            let Some(color) = color_q.pop_front() else {
                break;
            };
            let alpha = if self.alpha_expected {
                match alpha_q.pop_front() {
                    Some(a) => {
                        self.last_alpha = Some(a.clone());
                        Some(a)
                    }
                    None => self.last_alpha.clone(),
                }
            } else {
                None
            };
            if alpha.is_some() {
                self.has_alpha = true;
            }
            if let Some(pts) = color.pts {
                self.pts_ticks.push(pts);
            }
            let frame = convert_frame(&color, alpha.as_ref(), self.max_size)?;
            self.frames.push(frame);
        }
        Ok(())
    }
}

/// fps: DefaultDuration quando concorda com a mediana dos timestamps
/// (timestamps são quantizados pelo TimestampScale, ex.: 33 ms em vez de
/// 33,333 ms); senão a mediana; senão DefaultDuration; senão 30.
fn compute_fps(
    pts_ticks: &[i64],
    timestamp_scale_ns: u64,
    default_duration_ns: Option<u64>,
) -> f32 {
    let sane = |fps: f64| fps.is_finite() && (0.1..=240.0).contains(&fps);

    let from_default = default_duration_ns
        .filter(|ns| *ns > 0)
        .map(|ns| 1_000_000_000.0 / ns as f64)
        .filter(|fps| sane(*fps));

    let mut diffs: Vec<i64> = pts_ticks
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .filter(|d| *d > 0)
        .collect();
    let from_timestamps = if !diffs.is_empty() && timestamp_scale_ns > 0 {
        diffs.sort_unstable();
        let median = diffs[diffs.len() / 2] as f64;
        let fps = 1_000_000_000.0 / (median * timestamp_scale_ns as f64);
        sane(fps).then_some(fps)
    } else {
        None
    };

    let fps = match (from_default, from_timestamps) {
        (Some(d), Some(t)) if (d - t).abs() / t < 0.1 => d,
        (_, Some(t)) => t,
        (Some(d), None) => d,
        (None, None) => 30.0,
    };
    fps as f32
}

// ---------------------------------------------------------------------------
// Conversão YUV -> RGBA + downscale
// ---------------------------------------------------------------------------

fn chroma_dim(n: u32, subsampling: u32) -> u32 {
    if subsampling == 0 {
        n
    } else {
        n.div_ceil(2)
    }
}

/// Valida dimensões/planos/strides de um frame decodificado antes de amostrar.
fn validate_frame(frame: &DecodedFrame, need_chroma: bool) -> Result<(), String> {
    let (w, h) = (frame.width, frame.height);
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("dimensões de frame VP9 absurdas: {w}x{h}"));
    }
    if !matches!(frame.bit_depth, 8 | 10 | 12) {
        return Err(format!(
            "bit depth VP9 não suportado: {} bits",
            frame.bit_depth
        ));
    }
    if frame.subsampling_x > 1 || frame.subsampling_y > 1 {
        return Err(format!(
            "subsampling VP9 não suportado: {}x{}",
            frame.subsampling_x, frame.subsampling_y
        ));
    }
    let planes_needed = if need_chroma { 3 } else { 1 };
    if frame.planes.len() < planes_needed || frame.strides.len() < planes_needed {
        return Err("frame VP9 sem os planos Y/U/V esperados".to_string());
    }
    let bps: usize = if frame.bit_depth > 8 { 2 } else { 1 };
    for p in 0..planes_needed {
        let (pw, ph) = if p == 0 {
            (w, h)
        } else {
            (
                chroma_dim(w, frame.subsampling_x),
                chroma_dim(h, frame.subsampling_y),
            )
        };
        let stride = frame.strides[p];
        let row_bytes = pw as usize * bps;
        let needed = stride
            .checked_mul(ph.saturating_sub(1) as usize)
            .and_then(|n| n.checked_add(row_bytes));
        match needed {
            Some(n) if stride >= row_bytes && frame.planes[p].len() >= n => {}
            _ => return Err("plano VP9 menor que o stride/dimensões declarados".to_string()),
        }
    }
    Ok(())
}

/// Amostra 8 bits de um plano (10/12 bits são reduzidos com shift).
/// Fora dos limites retorna 0 — `validate_frame` já garantiu os limites.
fn sample(frame: &DecodedFrame, plane: usize, x: usize, y: usize) -> u8 {
    let (Some(data), Some(&stride)) = (frame.planes.get(plane), frame.strides.get(plane)) else {
        return 0;
    };
    if frame.bit_depth > 8 {
        let idx = y * stride + x * 2;
        let lo = data.get(idx).copied().unwrap_or(0);
        let hi = data.get(idx + 1).copied().unwrap_or(0);
        let v = u16::from_le_bytes([lo, hi]) >> (frame.bit_depth - 8);
        v.min(255) as u8
    } else {
        data.get(y * stride + x).copied().unwrap_or(0)
    }
}

fn convert_frame(
    color: &DecodedFrame,
    alpha: Option<&DecodedFrame>,
    max_size: u32,
) -> Result<RgbaFrame, String> {
    validate_frame(color, true)?;
    if let Some(a) = alpha {
        validate_frame(a, false)?;
    }
    let (w, h) = (color.width as usize, color.height as usize);
    let (ss_x, ss_y) = (color.subsampling_x as usize, color.subsampling_y as usize);
    let cw = chroma_dim(color.width, color.subsampling_x) as usize;
    let ch = chroma_dim(color.height, color.subsampling_y) as usize;

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let cy = (y >> ss_y).min(ch - 1);
        for x in 0..w {
            let cx = (x >> ss_x).min(cw - 1);
            let yy = i32::from(sample(color, 0, x, y)) - 16;
            let uu = i32::from(sample(color, 1, cx, cy)) - 128;
            let vv = i32::from(sample(color, 2, cx, cy)) - 128;
            // BT.601 limited range, coeficientes inteiros clássicos.
            let r = (298 * yy + 409 * vv + 128) >> 8;
            let g = (298 * yy - 100 * uu - 208 * vv + 128) >> 8;
            let b = (298 * yy + 516 * uu + 128) >> 8;
            let a = match alpha {
                Some(af) => {
                    let ax = (x * af.width as usize / w).min(af.width as usize - 1);
                    let ay = (y * af.height as usize / h).min(af.height as usize - 1);
                    sample(af, 0, ax, ay)
                }
                None => 255,
            };
            let i = (y * w + x) * 4;
            rgba[i] = r.clamp(0, 255) as u8;
            rgba[i + 1] = g.clamp(0, 255) as u8;
            rgba[i + 2] = b.clamp(0, 255) as u8;
            rgba[i + 3] = a;
        }
    }

    let frame = RgbaFrame {
        width: color.width,
        height: color.height,
        rgba,
    };
    Ok(downscale(frame, max_size))
}

/// Downscale bilinear premultiplicado (evita halo de cor de pixel transparente).
fn downscale(frame: RgbaFrame, max_size: u32) -> RgbaFrame {
    let (w, h) = (frame.width, frame.height);
    let maior = w.max(h);
    if max_size == 0 || maior <= max_size {
        return frame;
    }
    let scale = f64::from(max_size) / f64::from(maior);
    let tw = ((f64::from(w) * scale).round() as u32).clamp(1, max_size);
    let th = ((f64::from(h) * scale).round() as u32).clamp(1, max_size);
    let (sw, sh) = (w as usize, h as usize);
    let (dw, dh) = (tw as usize, th as usize);
    let mut out = vec![0u8; dw * dh * 4];

    for dy in 0..dh {
        let src_y = ((dy as f64 + 0.5) * sh as f64 / dh as f64 - 0.5).clamp(0.0, (sh - 1) as f64);
        let y0 = src_y.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = src_y - y0 as f64;
        for dx in 0..dw {
            let src_x =
                ((dx as f64 + 0.5) * sw as f64 / dw as f64 - 0.5).clamp(0.0, (sw - 1) as f64);
            let x0 = src_x.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = src_x - x0 as f64;

            let (mut acc_r, mut acc_g, mut acc_b, mut acc_a) = (0f64, 0f64, 0f64, 0f64);
            for (px, py, weight) in [
                (x0, y0, (1.0 - fx) * (1.0 - fy)),
                (x1, y0, fx * (1.0 - fy)),
                (x0, y1, (1.0 - fx) * fy),
                (x1, y1, fx * fy),
            ] {
                let i = (py * sw + px) * 4;
                let a = f64::from(frame.rgba[i + 3]);
                acc_r += f64::from(frame.rgba[i]) * a * weight;
                acc_g += f64::from(frame.rgba[i + 1]) * a * weight;
                acc_b += f64::from(frame.rgba[i + 2]) * a * weight;
                acc_a += a * weight;
            }
            let o = (dy * dw + dx) * 4;
            if acc_a > 0.5 {
                out[o] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                out[o + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                out[o + 2] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                out[o + 3] = acc_a.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    RgbaFrame {
        width: tw,
        height: th,
        rgba: out,
    }
}

// ---------------------------------------------------------------------------
// Demux EBML
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct TrackInfo {
    number: u64,
    track_type: u64,
    codec_id: String,
    enabled: bool,
    default_duration_ns: Option<u64>,
    pixel_width: Option<u32>,
    pixel_height: Option<u32>,
    alpha_mode: u64,
    #[allow(dead_code)] // lido do header; o alpha real é o BlockAdditional
    max_block_addition_id: u64,
}

/// Pacote codificado: ranges dentro do buffer original (sem cópia).
#[derive(Clone, Debug)]
struct Packet {
    track: u64,
    ts_ticks: i64,
    color: (usize, usize),
    alpha: Option<(usize, usize)>,
}

fn select_video_track(tracks: &[TrackInfo]) -> Result<&TrackInfo, String> {
    if let Some(t) = tracks
        .iter()
        .find(|t| t.enabled && t.track_type == 1 && t.codec_id == "V_VP9")
    {
        return Ok(t);
    }
    if let Some(t) = tracks.iter().find(|t| t.enabled && t.track_type == 1) {
        if t.codec_id == "V_VP8" {
            return Err(
                "codec V_VP8 não suportado (sem decoder VP8 em Rust puro aqui); \
                 stickers de vídeo do Telegram são VP9"
                    .to_string(),
            );
        }
        return Err(format!(
            "codec de vídeo não suportado: {} (esperado V_VP9)",
            t.codec_id
        ));
    }
    Err("nenhuma track de vídeo encontrada no WebM".to_string())
}

/// Um elemento EBML já delimitado.
struct Elem {
    id: u32,
    start: usize, // início do payload
    end: usize,   // fim do payload (== fim do pai se tamanho unknown)
    unknown_size: bool,
    next: usize, // onde começa o próximo irmão (== end, salvo unknown)
}

struct Parser<'a> {
    bytes: &'a [u8],
    elements: usize,
    timestamp_scale_ns: u64,
    tracks: Vec<TrackInfo>,
    packets: Vec<Packet>,
}

impl Parser<'_> {
    fn parse_file(&mut self) -> Result<(), String> {
        let len = self.bytes.len();
        let first = self.elem(0, len)?;
        if first.id != ID_EBML {
            return Err("não é um arquivo EBML/WebM (header EBML ausente)".to_string());
        }
        if first.unknown_size {
            return Err("header EBML com tamanho unknown".to_string());
        }
        self.parse_ebml_header(first.start, first.end)?;

        let mut pos = first.next;
        let mut saw_segment = false;
        while pos < len {
            let e = self.elem(pos, len)?;
            match e.id {
                ID_SEGMENT => {
                    saw_segment = true;
                    self.parse_segment(e.start, e.end)?;
                    pos = e.next;
                }
                ID_VOID | ID_CRC32 => {
                    if e.unknown_size {
                        return Err("elemento de topo com tamanho unknown".to_string());
                    }
                    pos = e.next;
                }
                _ => {
                    if e.unknown_size {
                        return Err(format!(
                            "elemento de topo desconhecido (0x{:X}) com tamanho unknown",
                            e.id
                        ));
                    }
                    pos = e.next;
                }
            }
        }
        if !saw_segment {
            return Err("Segment ausente no WebM".to_string());
        }
        Ok(())
    }

    fn parse_ebml_header(&mut self, start: usize, end: usize) -> Result<(), String> {
        let mut pos = start;
        let mut doc_type: Option<String> = None;
        while pos < end {
            let e = self.elem(pos, end)?;
            if e.unknown_size {
                return Err("elemento do header EBML com tamanho unknown".to_string());
            }
            if e.id == ID_DOC_TYPE {
                doc_type = Some(self.parse_string(e.start, e.end)?);
            }
            pos = e.next;
        }
        match doc_type.as_deref() {
            Some("webm" | "matroska") => Ok(()),
            Some(other) => Err(format!(
                "DocType não suportado: {other:?} (esperado \"webm\" ou \"matroska\")"
            )),
            None => Err("DocType ausente no header EBML".to_string()),
        }
    }

    fn parse_segment(&mut self, start: usize, end: usize) -> Result<(), String> {
        let mut pos = start;
        while pos < end {
            let e = self.elem(pos, end)?;
            match e.id {
                ID_INFO => {
                    self.require_known(&e, "Info")?;
                    self.parse_info(e.start, e.end)?;
                    pos = e.next;
                }
                ID_TRACKS => {
                    self.require_known(&e, "Tracks")?;
                    self.parse_tracks(e.start, e.end)?;
                    pos = e.next;
                }
                ID_CLUSTER => {
                    // Cluster unknown-size termina onde começa um elemento
                    // que não é filho de Cluster; parse_cluster devolve a
                    // posição real consumida.
                    pos = self.parse_cluster(e.start, e.end, e.unknown_size)?;
                    if !e.unknown_size {
                        pos = e.next;
                    }
                }
                ID_SEEK_HEAD | ID_VOID | ID_CRC32 => {
                    self.require_known(&e, "elemento do Segment")?;
                    pos = e.next;
                }
                _ => {
                    // Cues, Tags, Chapters, Attachments e desconhecidos: pula.
                    self.require_known(&e, "elemento do Segment")?;
                    pos = e.next;
                }
            }
        }
        Ok(())
    }

    fn parse_info(&mut self, start: usize, end: usize) -> Result<(), String> {
        let mut pos = start;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento do Info")?;
            if e.id == ID_TIMESTAMP_SCALE {
                let scale = self.parse_uint(e.start, e.end)?;
                if scale == 0 || scale > 1_000_000_000 {
                    return Err(format!("TimestampScale absurdo: {scale}"));
                }
                self.timestamp_scale_ns = scale;
            }
            pos = e.next;
        }
        Ok(())
    }

    fn parse_tracks(&mut self, start: usize, end: usize) -> Result<(), String> {
        let mut pos = start;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de Tracks")?;
            if e.id == ID_TRACK_ENTRY {
                if self.tracks.len() >= MAX_TRACKS {
                    return Err("tracks demais no WebM".to_string());
                }
                let track = self.parse_track_entry(e.start, e.end)?;
                self.tracks.push(track);
            }
            pos = e.next;
        }
        Ok(())
    }

    fn parse_track_entry(&mut self, start: usize, end: usize) -> Result<TrackInfo, String> {
        let mut track = TrackInfo {
            enabled: true,
            ..TrackInfo::default()
        };
        let mut pos = start;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de TrackEntry")?;
            match e.id {
                ID_TRACK_NUMBER => track.number = self.parse_uint(e.start, e.end)?,
                ID_TRACK_TYPE => track.track_type = self.parse_uint(e.start, e.end)?,
                ID_CODEC_ID => track.codec_id = self.parse_string(e.start, e.end)?,
                ID_DEFAULT_DURATION => {
                    track.default_duration_ns = Some(self.parse_uint(e.start, e.end)?);
                }
                ID_FLAG_ENABLED => track.enabled = self.parse_uint(e.start, e.end)? != 0,
                ID_MAX_BLOCK_ADDITION_ID => {
                    track.max_block_addition_id = self.parse_uint(e.start, e.end)?;
                }
                ID_VIDEO => self.parse_video(&mut track, e.start, e.end)?,
                _ => {} // CodecPrivate, Language, Name, Colour etc.: ignora
            }
            pos = e.next;
        }
        Ok(track)
    }

    fn parse_video(
        &mut self,
        track: &mut TrackInfo,
        start: usize,
        end: usize,
    ) -> Result<(), String> {
        let mut pos = start;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de Video")?;
            match e.id {
                ID_PIXEL_WIDTH => {
                    track.pixel_width = Some(self.parse_uint(e.start, e.end)? as u32);
                }
                ID_PIXEL_HEIGHT => {
                    track.pixel_height = Some(self.parse_uint(e.start, e.end)? as u32);
                }
                ID_ALPHA_MODE => track.alpha_mode = self.parse_uint(e.start, e.end)?,
                _ => {}
            }
            pos = e.next;
        }
        Ok(())
    }

    /// Retorna a posição após o Cluster (relevante p/ tamanho unknown).
    fn parse_cluster(
        &mut self,
        start: usize,
        end: usize,
        unknown_size: bool,
    ) -> Result<usize, String> {
        let mut pos = start;
        let mut cluster_ts: i64 = 0;
        while pos < end {
            // Num Cluster unknown-size, um ID que não é filho de Cluster
            // marca o fim do Cluster (ex.: próximo Cluster, Cues, Tags).
            if unknown_size {
                let (id, _) = read_id(self.bytes, pos, end)?;
                if !matches!(
                    id,
                    ID_CLUSTER_TIMESTAMP
                        | ID_SIMPLE_BLOCK
                        | ID_BLOCK_GROUP
                        | ID_POSITION
                        | ID_PREV_SIZE
                        | ID_SILENT_TRACKS
                        | ID_VOID
                        | ID_CRC32
                ) {
                    break;
                }
            }
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento do Cluster")?;
            match e.id {
                ID_CLUSTER_TIMESTAMP => {
                    let ts = self.parse_uint(e.start, e.end)?;
                    cluster_ts = i64::try_from(ts)
                        .map_err(|_| "timestamp de Cluster grande demais".to_string())?;
                }
                ID_SIMPLE_BLOCK => {
                    self.parse_block_payload(e.start, e.end, cluster_ts, None)?;
                }
                ID_BLOCK_GROUP => {
                    self.parse_block_group(e.start, e.end, cluster_ts)?;
                }
                _ => {} // Position, PrevSize, SilentTracks, Void, CRC: pula
            }
            pos = e.next;
        }
        Ok(pos)
    }

    fn parse_block_group(
        &mut self,
        start: usize,
        end: usize,
        cluster_ts: i64,
    ) -> Result<(), String> {
        let mut pos = start;
        let mut block: Option<(usize, usize)> = None;
        let mut alpha: Option<(usize, usize)> = None;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de BlockGroup")?;
            match e.id {
                ID_BLOCK => block = Some((e.start, e.end)),
                ID_BLOCK_ADDITIONS => {
                    alpha = self.parse_block_additions(e.start, e.end)?;
                }
                _ => {} // BlockDuration, ReferenceBlock etc.: ignora
            }
            pos = e.next;
        }
        let (b_start, b_end) = block.ok_or("BlockGroup sem Block")?;
        self.parse_block_payload(b_start, b_end, cluster_ts, alpha)
    }

    /// Retorna o range do BlockAdditional com BlockAddID == 1 (alpha), se houver.
    fn parse_block_additions(
        &mut self,
        start: usize,
        end: usize,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut pos = start;
        let mut alpha = None;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de BlockAdditions")?;
            if e.id == ID_BLOCK_MORE {
                if let Some(range) = self.parse_block_more(e.start, e.end)? {
                    alpha = Some(range);
                }
            }
            pos = e.next;
        }
        Ok(alpha)
    }

    fn parse_block_more(
        &mut self,
        start: usize,
        end: usize,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut pos = start;
        let mut add_id: Option<u64> = None;
        let mut additional: Option<(usize, usize)> = None;
        while pos < end {
            let e = self.elem(pos, end)?;
            self.require_known(&e, "elemento de BlockMore")?;
            match e.id {
                ID_BLOCK_ADD_ID => add_id = Some(self.parse_uint(e.start, e.end)?),
                ID_BLOCK_ADDITIONAL => {
                    if e.end - e.start > MAX_BLOCK_BYTES {
                        return Err("BlockAdditional grande demais".to_string());
                    }
                    additional = Some((e.start, e.end));
                }
                _ => {}
            }
            pos = e.next;
        }
        // BlockAddID 1 = alpha no WebM/VP9. Outros IDs são ignorados.
        Ok(match (add_id, additional) {
            (Some(1), Some(range)) => Some(range),
            _ => None,
        })
    }

    /// Parseia o payload de um (Simple)Block: track vint, timestamp i16,
    /// flags (keyframe/invisible/lacing) e os frames (com lacing se houver).
    fn parse_block_payload(
        &mut self,
        start: usize,
        end: usize,
        cluster_ts: i64,
        alpha: Option<(usize, usize)>,
    ) -> Result<(), String> {
        if end - start > MAX_BLOCK_BYTES {
            return Err("bloco de vídeo grande demais".to_string());
        }
        let (track, mut pos) = read_vint(self.bytes, start, end)?;
        let track = track.ok_or("número de track inválido no bloco")?;
        if track == 0 {
            return Err("número de track 0 no bloco".to_string());
        }
        if end - pos < 3 {
            return Err("bloco truncado (sem timestamp/flags)".to_string());
        }
        let rel_ts = i16::from_be_bytes([self.bytes[pos], self.bytes[pos + 1]]);
        let flags = self.bytes[pos + 2];
        pos += 3;
        // flags: 0x80 keyframe, 0x08 invisible (o show_frame do VP9 manda
        // no que é exibido), bits 0x06 = tipo de lacing.
        let lacing = (flags >> 1) & 0b11;

        let sizes: Vec<usize> = if lacing == 0 {
            vec![end - pos]
        } else {
            if pos >= end {
                return Err("bloco com lacing truncado (sem contagem)".to_string());
            }
            let count = usize::from(self.bytes[pos]) + 1;
            pos += 1;
            let (sizes, data_start) = lace_sizes(self.bytes, pos, end, count, lacing)?;
            pos = data_start;
            sizes
        };

        let ts_ticks = cluster_ts.saturating_add(i64::from(rel_ts));
        let mut frame_start = pos;
        for (i, size) in sizes.iter().enumerate() {
            if *size == 0 {
                return Err("frame vazio dentro do bloco".to_string());
            }
            let frame_end = frame_start
                .checked_add(*size)
                .filter(|fe| *fe <= end)
                .ok_or("frame do bloco passa do fim do bloco")?;
            if self.packets.len() >= MAX_PACKETS {
                return Err("pacotes demais no WebM".to_string());
            }
            self.packets.push(Packet {
                track,
                ts_ticks,
                color: (frame_start, frame_end),
                // Com lacing, o alpha só pode ser associado ao 1º sub-frame.
                alpha: if i == 0 { alpha } else { None },
            });
            frame_start = frame_end;
        }
        Ok(())
    }

    // -- primitivas EBML ----------------------------------------------------

    fn elem(&mut self, pos: usize, parent_end: usize) -> Result<Elem, String> {
        self.elements += 1;
        if self.elements > MAX_ELEMENTS {
            return Err("elementos EBML demais no arquivo".to_string());
        }
        let (id, after_id) = read_id(self.bytes, pos, parent_end)?;
        let (size, payload_start) = read_vint(self.bytes, after_id, parent_end)?;
        match size {
            Some(size) => {
                let size = usize::try_from(size)
                    .map_err(|_| "tamanho de elemento EBML grande demais".to_string())?;
                let end = payload_start
                    .checked_add(size)
                    .filter(|e| *e <= parent_end)
                    .ok_or_else(|| {
                        format!("elemento EBML 0x{id:X} truncado (passa do fim do pai)")
                    })?;
                Ok(Elem {
                    id,
                    start: payload_start,
                    end,
                    unknown_size: false,
                    next: end,
                })
            }
            None => Ok(Elem {
                id,
                start: payload_start,
                end: parent_end,
                unknown_size: true,
                next: parent_end,
            }),
        }
    }

    fn require_known(&self, e: &Elem, contexto: &str) -> Result<(), String> {
        if e.unknown_size {
            return Err(format!(
                "{contexto} (0x{:X}) com tamanho unknown não suportado",
                e.id
            ));
        }
        Ok(())
    }

    fn parse_uint(&self, start: usize, end: usize) -> Result<u64, String> {
        if end - start > 8 {
            return Err("inteiro EBML com mais de 8 bytes".to_string());
        }
        let mut value: u64 = 0;
        for &b in &self.bytes[start..end] {
            value = (value << 8) | u64::from(b);
        }
        Ok(value)
    }

    fn parse_string(&self, start: usize, end: usize) -> Result<String, String> {
        let raw = &self.bytes[start..end];
        let raw = match raw.iter().position(|b| *b == 0) {
            Some(nul) => &raw[..nul],
            None => raw,
        };
        std::str::from_utf8(raw)
            .map(|s| s.trim().to_string())
            .map_err(|_| "string EBML inválida (não é UTF-8)".to_string())
    }
}

/// Lê um ID EBML (1–4 bytes, marker bits mantidos).
fn read_id(bytes: &[u8], pos: usize, end: usize) -> Result<(u32, usize), String> {
    let first = *bytes
        .get(pos)
        .filter(|_| pos < end)
        .ok_or("fim inesperado lendo ID EBML")?;
    if first == 0 {
        return Err("ID EBML inválido (byte 0x00)".to_string());
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err("ID EBML com mais de 4 bytes".to_string());
    }
    if pos + len > end {
        return Err("ID EBML truncado".to_string());
    }
    let mut id: u32 = 0;
    for &b in &bytes[pos..pos + len] {
        id = (id << 8) | u32::from(b);
    }
    Ok((id, pos + len))
}

/// Lê um vint de tamanho EBML (1–8 bytes, marker removido).
/// `None` = tamanho unknown (todos os bits de dados em 1).
fn read_vint(bytes: &[u8], pos: usize, end: usize) -> Result<(Option<u64>, usize), String> {
    let (value, _len, next) = read_vint_raw(bytes, pos, end)?;
    Ok((value, next))
}

/// Como `read_vint`, mas também devolve o comprimento (p/ lacing EBML).
fn read_vint_raw(
    bytes: &[u8],
    pos: usize,
    end: usize,
) -> Result<(Option<u64>, usize, usize), String> {
    let first = *bytes
        .get(pos)
        .filter(|_| pos < end)
        .ok_or("fim inesperado lendo tamanho EBML")?;
    if first == 0 {
        return Err("tamanho EBML inválido (byte 0x00)".to_string());
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err("tamanho EBML com mais de 8 bytes".to_string());
    }
    if pos + len > end {
        return Err("tamanho EBML truncado".to_string());
    }
    // len == 8: o primeiro byte é só o marker (0x01), sem bits de dados.
    let mask: u8 = if len >= 8 { 0 } else { 0xFF >> len };
    let mut value = u64::from(first & mask);
    for &b in &bytes[pos + 1..pos + len] {
        value = (value << 8) | u64::from(b);
    }
    let unknown = value == (1u64 << (7 * len)) - 1;
    Ok((if unknown { None } else { Some(value) }, len, pos + len))
}

/// Tamanhos dos sub-frames de um bloco com lacing.
/// Retorna (tamanhos, posição onde os dados começam).
fn lace_sizes(
    bytes: &[u8],
    mut pos: usize,
    end: usize,
    count: usize,
    lacing: u8,
) -> Result<(Vec<usize>, usize), String> {
    if count == 0 || count > 256 {
        return Err(format!("contagem de lacing absurda: {count}"));
    }
    let mut sizes: Vec<usize> = Vec::with_capacity(count);
    match lacing {
        1 => {
            // Xiph: soma de bytes 255-terminados para cada frame menos o último.
            for _ in 0..count - 1 {
                let mut size: usize = 0;
                loop {
                    let b = *bytes
                        .get(pos)
                        .filter(|_| pos < end)
                        .ok_or("lacing Xiph truncado")?;
                    pos += 1;
                    size += usize::from(b);
                    if b < 255 {
                        break;
                    }
                    if size > MAX_BLOCK_BYTES {
                        return Err("tamanho de lace Xiph grande demais".to_string());
                    }
                }
                sizes.push(size);
            }
        }
        2 => {
            // Fixed: todos do mesmo tamanho.
            let remaining = end - pos;
            if !remaining.is_multiple_of(count) {
                return Err("lacing fixed não divide o bloco igualmente".to_string());
            }
            sizes = vec![remaining / count; count];
            return Ok((sizes, pos));
        }
        3 => {
            // EBML: primeiro tamanho unsigned vint, seguintes signed vint
            // (diferença com bias), último é o resto.
            let (first, _len, next) = read_vint_raw(bytes, pos, end)?;
            let first = first.ok_or("tamanho de lace EBML inválido")?;
            pos = next;
            let mut prev = i64::try_from(first)
                .map_err(|_| "tamanho de lace EBML grande demais".to_string())?;
            sizes.push(usize::try_from(prev).map_err(|_| "lace EBML negativa".to_string())?);
            for _ in 1..count - 1 {
                let (raw, len, next) = read_vint_raw(bytes, pos, end)?;
                let raw = raw.ok_or("diferença de lace EBML inválida")?;
                pos = next;
                let bias = (1i64 << (7 * len - 1)) - 1;
                let diff = i64::try_from(raw)
                    .map_err(|_| "diferença de lace EBML grande demais".to_string())?
                    - bias;
                prev = prev
                    .checked_add(diff)
                    .filter(|v| *v >= 0)
                    .ok_or("tamanho de lace EBML negativo")?;
                sizes.push(
                    usize::try_from(prev).map_err(|_| "lace EBML grande demais".to_string())?,
                );
            }
        }
        _ => return Err(format!("tipo de lacing desconhecido: {lacing}")),
    }
    // Último frame: o que sobra do bloco.
    let used: usize = sizes.iter().sum();
    let remaining = end - pos;
    let last = remaining
        .checked_sub(used)
        .ok_or("tamanhos de lacing passam do fim do bloco")?;
    sizes.push(last);
    Ok((sizes, pos))
}

// ---------------------------------------------------------------------------
// Testes
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_vp9::{Vp9Encoder, Vp9EncoderConfig};

    // -- encoder VP9 de verdade (crate) p/ gerar os packets dos testes ------

    fn encode_frames(frames: &[[Vec<u8>; 3]], w: u32, h: u32) -> Vec<Vec<u8>> {
        let mut enc = Vp9Encoder::default();
        enc.configure(&Vp9EncoderConfig {
            crf: Some(6),
            speed: Some(6),
            lag: Some(0),
            ..Default::default()
        })
        .expect("configurar encoder");
        let chroma = w.div_ceil(2) as usize;
        let mut packets = Vec::new();
        for [y, u, v] in frames {
            enc.push_frame([y, u, v], [w as usize, chroma, chroma], w, h)
                .expect("push_frame");
            while let Ok(p) = enc.next_packet() {
                packets.push(p.data);
            }
        }
        enc.flush();
        while let Ok(p) = enc.next_packet() {
            packets.push(p.data);
        }
        packets
    }

    /// 4 frames 64x64 vermelhos (Y sobe um pouco a cada frame).
    fn color_frames() -> Vec<[Vec<u8>; 3]> {
        (0..4)
            .map(|i| {
                [
                    vec![81 + i * 8; 64 * 64],
                    vec![90; 32 * 32],
                    vec![240; 32 * 32],
                ]
            })
            .collect()
    }

    /// 4 frames de alpha 64x64: metade esquerda opaca, direita transparente.
    fn alpha_frames() -> Vec<[Vec<u8>; 3]> {
        (0..4)
            .map(|_| {
                let mut y = vec![0u8; 64 * 64];
                for row in 0..64 {
                    for x in 0..32 {
                        y[row * 64 + x] = 255;
                    }
                }
                [y, vec![128; 32 * 32], vec![128; 32 * 32]]
            })
            .collect()
    }

    // -- muxer EBML mínimo p/ montar o WebM de teste --------------------------

    fn size_vint(value: usize) -> Vec<u8> {
        for len in 1..=8usize {
            if value < (1usize << (7 * len)) - 1 {
                let encoded = value | (1usize << (7 * len));
                return encoded.to_be_bytes()[8 - len..].to_vec();
            }
        }
        panic!("tamanho grande demais p/ vint");
    }

    fn elem(id: u32, payload: &[u8]) -> Vec<u8> {
        let id_bytes = id.to_be_bytes();
        let id_len = if id > 0x00FF_FFFF {
            4
        } else if id > 0x0000_FFFF {
            3
        } else if id > 0x0000_00FF {
            2
        } else {
            1
        };
        let mut out = id_bytes[4 - id_len..].to_vec();
        out.extend(size_vint(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    fn elem_unknown_size(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = elem(id, &[]);
        out.truncate(out.len() - 1); // remove o tamanho 0
        out.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        out.extend_from_slice(payload);
        out
    }

    fn uint_elem(id: u32, value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let first = bytes.iter().position(|b| *b != 0).unwrap_or(7);
        elem(id, &bytes[first..])
    }

    fn block_payload(packet: &[u8], rel_ts: i16, keyframe: bool) -> Vec<u8> {
        let mut out = vec![0x81]; // track 1 (vint)
        out.extend(rel_ts.to_be_bytes());
        out.push(if keyframe { 0x80 } else { 0x00 });
        out.extend_from_slice(packet);
        out
    }

    /// Monta um WebM completo: Segment e Cluster unknown-size, Info, Tracks
    /// e um BlockGroup (com alpha) ou SimpleBlock (sem) por frame.
    fn mux_webm(
        color_packets: &[Vec<u8>],
        alpha_packets: Option<&[Vec<u8>]>,
        codec_id: &str,
        doc_type: &str,
    ) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend(uint_elem(0x4286, 1)); // EBMLVersion
        header.extend(uint_elem(0x42F7, 1)); // EBMLReadVersion
        header.extend(uint_elem(0x42F2, 4)); // EBMLMaxIDLength
        header.extend(uint_elem(0x42F3, 8)); // EBMLMaxSizeLength
        header.extend(elem(ID_DOC_TYPE, doc_type.as_bytes()));
        header.extend(uint_elem(0x4287, 2)); // DocTypeVersion
        header.extend(uint_elem(0x4285, 2)); // DocTypeReadVersion

        let mut info = Vec::new();
        info.extend(uint_elem(ID_TIMESTAMP_SCALE, 1_000_000));

        let mut video = Vec::new();
        video.extend(uint_elem(ID_PIXEL_WIDTH, 64));
        video.extend(uint_elem(ID_PIXEL_HEIGHT, 64));
        if alpha_packets.is_some() {
            video.extend(uint_elem(ID_ALPHA_MODE, 1));
        }
        let mut track = Vec::new();
        track.extend(uint_elem(ID_TRACK_NUMBER, 1));
        track.extend(uint_elem(ID_TRACK_TYPE, 1));
        track.extend(elem(ID_CODEC_ID, codec_id.as_bytes()));
        track.extend(uint_elem(ID_DEFAULT_DURATION, 33_333_333));
        if alpha_packets.is_some() {
            track.extend(uint_elem(ID_MAX_BLOCK_ADDITION_ID, 1));
        }
        track.extend(elem(ID_VIDEO, &video));

        let mut cluster = Vec::new();
        cluster.extend(uint_elem(ID_CLUSTER_TIMESTAMP, 0));
        for (i, packet) in color_packets.iter().enumerate() {
            let rel_ts = (i * 33) as i16;
            let block = block_payload(packet, rel_ts, i == 0);
            match alpha_packets {
                Some(alphas) => {
                    let mut more = Vec::new();
                    more.extend(uint_elem(ID_BLOCK_ADD_ID, 1));
                    more.extend(elem(ID_BLOCK_ADDITIONAL, &alphas[i]));
                    let additions = elem(ID_BLOCK_ADDITIONS, &elem(ID_BLOCK_MORE, &more));
                    let mut group = elem(ID_BLOCK, &block);
                    group.extend(additions);
                    cluster.extend(elem(ID_BLOCK_GROUP, &group));
                }
                None => cluster.extend(elem(ID_SIMPLE_BLOCK, &block)),
            }
        }

        let mut segment = Vec::new();
        segment.extend(elem(ID_INFO, &info));
        segment.extend(elem(ID_TRACKS, &elem(ID_TRACK_ENTRY, &track)));
        segment.extend(elem_unknown_size(ID_CLUSTER, &cluster));

        let mut out = elem(ID_EBML, &header);
        out.extend(elem_unknown_size(ID_SEGMENT, &segment));
        out
    }

    fn generated_webm(with_alpha: bool) -> Vec<u8> {
        let color = encode_frames(&color_frames(), 64, 64);
        assert_eq!(color.len(), 4, "encoder devia emitir 4 packets de cor");
        let alpha = if with_alpha {
            let packets = encode_frames(&alpha_frames(), 64, 64);
            assert_eq!(packets.len(), 4, "encoder devia emitir 4 packets de alpha");
            Some(packets)
        } else {
            None
        };
        mux_webm(&color, alpha.as_deref(), "V_VP9", "webm")
    }

    fn pixel(frame: &RgbaFrame, x: usize, y: usize) -> [u8; 4] {
        let i = (y * frame.width as usize + x) * 4;
        [
            frame.rgba[i],
            frame.rgba[i + 1],
            frame.rgba[i + 2],
            frame.rgba[i + 3],
        ]
    }

    // -- testes ---------------------------------------------------------------

    #[test]
    fn decodifica_webm_gerado_com_alpha() {
        let webm = generated_webm(true);
        let anim = decode_webm(&webm, 0).expect("decode do WebM gerado");
        assert_eq!(anim.frames.len(), 4);
        assert!(anim.has_alpha, "devia detectar alpha do BlockAdditional");
        assert!(
            (29.0..=31.0).contains(&anim.fps),
            "fps esperado ~30, veio {}",
            anim.fps
        );
        let f = &anim.frames[0];
        assert_eq!((f.width, f.height), (64, 64));
        assert_eq!(f.rgba.len(), 64 * 64 * 4);

        let esquerdo = pixel(f, 8, 32); // metade opaca, vermelha
        assert!(
            esquerdo[3] > 200,
            "alpha esquerdo devia ser opaco: {esquerdo:?}"
        );
        assert!(
            esquerdo[0] > 200 && esquerdo[1] < 60 && esquerdo[2] < 60,
            "cor esquerda devia ser ~vermelha: {esquerdo:?}"
        );
        let direito = pixel(f, 56, 32); // metade transparente
        assert!(
            direito[3] < 55,
            "alpha direito devia ser transparente: {direito:?}"
        );

        // Downscale p/ 32: dimensões e alpha preservados.
        let menor = decode_webm(&webm, 32).expect("decode com downscale");
        assert_eq!(menor.frames.len(), 4);
        assert_eq!((menor.frames[0].width, menor.frames[0].height), (32, 32));
        assert!(pixel(&menor.frames[0], 4, 16)[3] > 200);
        assert!(pixel(&menor.frames[0], 28, 16)[3] < 55);
    }

    #[test]
    fn sem_alpha_fica_opaco() {
        let webm = generated_webm(false);
        let anim = decode_webm(&webm, 512).expect("decode sem alpha");
        assert_eq!(anim.frames.len(), 4);
        assert!(!anim.has_alpha);
        assert!(anim.frames[0]
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255));
    }

    #[test]
    fn demo_real_tem_alpha() {
        // Fixture real: VP9 256x256, 30 fps, 2 s, alpha_mode=1 (ffmpeg
        // libvpx-vp9 yuva420p). É a prova com arquivo de verdade.
        let bytes = include_bytes!("../assets/demo-sticker.webm");
        let anim = decode_webm(bytes, 256).expect("decode da fixture real");
        assert!(
            anim.frames.len() >= 30,
            "esperava >=30 frames, veio {}",
            anim.frames.len()
        );
        assert!(anim.has_alpha, "fixture real devia ter alpha");
        assert!(
            (25.0..=35.0).contains(&anim.fps),
            "fps esperado ~30, veio {}",
            anim.fps
        );
        assert_eq!((anim.frames[0].width, anim.frames[0].height), (256, 256));

        let mut transparentes = 0usize;
        let mut opacos = 0usize;
        for frame in &anim.frames {
            assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
            for px in frame.rgba.as_chunks::<4>().0 {
                if px[3] < 32 {
                    transparentes += 1;
                } else if px[3] > 224 {
                    opacos += 1;
                }
            }
        }
        assert!(transparentes > 0, "nenhum pixel transparente na fixture");
        assert!(opacos > 0, "nenhum pixel opaco na fixture");
    }

    #[test]
    fn bytes_invalidos_e_doctype_errado() {
        assert!(decode_webm(&[], 256).is_err());
        assert!(decode_webm(b"isto nao e um webm de verdade........", 256).is_err());
        assert!(decode_webm(&[0x1A, 0x45, 0xDF, 0xA3, 0xFF], 256).is_err());

        let color = encode_frames(&color_frames(), 64, 64);
        let errado = mux_webm(&color, None, "V_VP9", "avi");
        let err = decode_webm(&errado, 256).expect_err("DocType avi devia falhar");
        assert!(err.contains("DocType"), "erro inesperado: {err}");

        // Truncado no meio do último bloco: erro, não panic.
        let mut truncado = generated_webm(true);
        truncado.truncate(truncado.len() - 5);
        assert!(decode_webm(&truncado, 256).is_err());
    }

    #[test]
    fn vp8_erro_honesto() {
        let color = encode_frames(&color_frames(), 64, 64);
        let webm = mux_webm(&color, None, "V_VP8", "webm");
        let err = decode_webm(&webm, 256).expect_err("VP8 devia falhar");
        assert!(err.contains("V_VP8"), "erro inesperado: {err}");
    }

    #[test]
    fn lacing_xiph_fixed_ebml() {
        // Monta payloads de bloco sintéticos e confere o split dos laces.
        fn parse(payload: &[u8]) -> Vec<Vec<u8>> {
            let mut parser = Parser {
                bytes: payload,
                elements: 0,
                timestamp_scale_ns: 1_000_000,
                tracks: Vec::new(),
                packets: Vec::new(),
            };
            parser
                .parse_block_payload(0, payload.len(), 100, None)
                .expect("parse_block_payload");
            parser
                .packets
                .iter()
                .map(|p| {
                    assert_eq!(p.ts_ticks, 105);
                    payload[p.color.0..p.color.1].to_vec()
                })
                .collect()
        }
        // Header comum: track 1, rel_ts 5, flags com lacing nos bits 0x06.
        let header = |lacing: u8| vec![0x81, 0x00, 0x05, lacing << 1];

        // Xiph: 2 frames, primeiro com 3 bytes.
        let mut xiph = header(1);
        xiph.extend([1, 3]); // count-1, tamanho Xiph do 1º
        xiph.extend([10, 11, 12, 20, 21]);
        assert_eq!(parse(&xiph), vec![vec![10, 11, 12], vec![20, 21]]);

        // Fixed: 3 frames de 2 bytes.
        let mut fixed = header(2);
        fixed.extend([2]);
        fixed.extend([1, 2, 3, 4, 5, 6]);
        assert_eq!(parse(&fixed), vec![vec![1, 2], vec![3, 4], vec![5, 6]]);

        // EBML: tamanhos 3, 5, 2 (1º vint 3; diff +2 com bias 63 => 65).
        let mut ebml = header(3);
        ebml.extend([2, 0x83, 0xC1]);
        ebml.extend([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(
            parse(&ebml),
            vec![vec![1, 2, 3], vec![4, 5, 6, 7, 8], vec![9, 10]]
        );
    }
}

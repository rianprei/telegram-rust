//! Vídeo de chamada em Rust puro: frame I420, codecs VP8/VP9,
//! fonte de captura (trait) e conversões p/ exibição.
//!
//! Escolha de codec (pesquisa 2026-12-25, ver README):
//! - **VP8** é o codec primário do Telegram (1:1 tgcalls e SFU de
//!   grupo anunciam VP8/rtx e VP9/rtx). Encoder+decoder realtime
//!   puros existem: `vp8-encoder`/`vp8-decoder` 0.1.3 (zero deps,
//!   keyframe on request p/ PLI, rate control). Medido nesta VM
//!   (1,5 core): 640x360 enc ~7,5 ms/frame, dec ~1,5 ms/frame.
//! - **VP9** puro encode+decode: `rusty_vp9` 0.4 (já usado nos
//!   stickers). Sem API de keyframe forçado: PLI recria o encoder
//!   (primeiro frame é keyframe) e há intervalo periódico.
//! - H.264 puro também existe (`rusty_h264`), mas o Telegram não o
//!   negocia nas chamadas WebRTC atuais — fora do caminho.
//! - WebP/VP8 de imagem (`image-webp`, `zenwebp`) é só keyframe de
//!   still: não serve p/ vídeo inter-frame.
//!
//! Tudo sans-I/O: quem captura (câmera/test pattern), dirige relógio
//! e desenha é o chamador. Frame é sempre I420 8-bit tightly packed.

use crate::{MediaError, Result};

/// Codec de vídeo negociável com o Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    Vp8,
    Vp9,
}

impl VideoCodec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::Vp9 => "VP9",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("vp8") {
            Some(Self::Vp8)
        } else if name.eq_ignore_ascii_case("vp9") {
            Some(Self::Vp9)
        } else {
            None
        }
    }
}

/// Frame I420 8-bit tightly packed (Y, depois U, depois V; cromas
/// `ceil(w/2) x ceil(h/2)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub i420: Vec<u8>,
    /// Timestamp de captura/apresentação (µs, relógio do chamador).
    pub timestamp_us: i64,
}

impl VideoFrame {
    pub fn new(width: u32, height: u32, timestamp_us: i64) -> Result<Self> {
        let len = i420_len(width, height)?;
        Ok(Self {
            width,
            height,
            i420: vec![0u8; len],
            timestamp_us,
        })
    }

    pub fn from_i420(width: u32, height: u32, i420: Vec<u8>, timestamp_us: i64) -> Result<Self> {
        let expected = i420_len(width, height)?;
        if i420.len() != expected {
            return Err(MediaError::Codec(format!(
                "I420 {width}x{height}: esperado {expected} bytes, veio {}",
                i420.len()
            )));
        }
        Ok(Self {
            width,
            height,
            i420,
            timestamp_us,
        })
    }

    pub fn chroma_width(&self) -> usize {
        (self.width as usize).div_ceil(2)
    }

    pub fn chroma_height(&self) -> usize {
        (self.height as usize).div_ceil(2)
    }

    pub fn planes(&self) -> (&[u8], &[u8], &[u8]) {
        let y_len = self.width as usize * self.height as usize;
        let c_len = self.chroma_width() * self.chroma_height();
        (
            &self.i420[..y_len],
            &self.i420[y_len..y_len + c_len],
            &self.i420[y_len + c_len..],
        )
    }

    pub fn planes_mut(&mut self) -> (&mut [u8], &mut [u8], &mut [u8]) {
        let y_len = self.width as usize * self.height as usize;
        let c_len = self.chroma_width() * self.chroma_height();
        let (y, rest) = self.i420.split_at_mut(y_len);
        let (u, v) = rest.split_at_mut(c_len);
        (y, u, v)
    }

    /// Converte p/ RGBA8 (BT.601 limited range, como o WebRTC emite).
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let cw = self.chroma_width();
        let (y_plane, u_plane, v_plane) = self.planes();
        let mut out = vec![0u8; w * h * 4];
        for row in 0..h {
            for col in 0..w {
                let y = f32::from(y_plane[row * w + col]);
                let u = f32::from(u_plane[(row / 2) * cw + col / 2]) - 128.0;
                let v = f32::from(v_plane[(row / 2) * cw + col / 2]) - 128.0;
                let yy = 1.164 * (y - 16.0);
                let idx = (row * w + col) * 4;
                out[idx] = clamp_u8(yy + 1.596 * v);
                out[idx + 1] = clamp_u8(yy - 0.813 * v - 0.391 * u);
                out[idx + 2] = clamp_u8(yy + 2.018 * u);
                out[idx + 3] = 255;
            }
        }
        out
    }

    /// Redimensiona (box/bilinear simples por vizinho mais próximo no
    /// luma e cromas) p/ a resolução de envio/exibição. Mesmo tamanho
    /// devolve clone sem custo de amostragem.
    pub fn scaled(&self, width: u32, height: u32) -> Result<Self> {
        if width == self.width && height == self.height {
            return Ok(self.clone());
        }
        let mut out = Self::new(width, height, self.timestamp_us)?;
        let (sy, su, sv) = self.planes();
        let (sw, sh) = (self.width as usize, self.height as usize);
        let (scw, sch) = (self.chroma_width(), self.chroma_height());
        let (dw, dh) = (width as usize, height as usize);
        let (dcw, dch) = (out.chroma_width(), out.chroma_height());
        let (dy, du, dv) = out.planes_mut();
        scale_plane(sy, sw, sh, dy, dw, dh);
        scale_plane(su, scw, sch, du, dcw, dch);
        scale_plane(sv, scw, sch, dv, dcw, dch);
        Ok(out)
    }
}

fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn scale_plane(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    for row in 0..dh {
        // Centro do pixel de destino no espaço da fonte.
        let srow = ((row * 2 + 1) * sh / (dh * 2)).min(sh - 1);
        for col in 0..dw {
            let scol = ((col * 2 + 1) * sw / (dw * 2)).min(sw - 1);
            dst[row * dw + col] = src[srow * sw + scol];
        }
    }
}

pub fn i420_len(width: u32, height: u32) -> Result<usize> {
    if width == 0 || height == 0 || width > 7680 || height > 4320 {
        return Err(MediaError::Codec(format!(
            "dimensões de vídeo inválidas: {width}x{height}"
        )));
    }
    let y = width as usize * height as usize;
    let c = (width as usize).div_ceil(2) * (height as usize).div_ceil(2);
    Ok(y + 2 * c)
}

/// YUYV (YUV 4:2:2 packed, formato típico de webcam V4L2) -> I420.
pub fn yuyv_to_i420(data: &[u8], width: u32, height: u32, timestamp_us: i64) -> Result<VideoFrame> {
    let (w, h) = (width as usize, height as usize);
    if data.len() < w * h * 2 {
        return Err(MediaError::Codec(format!(
            "YUYV {width}x{height} curto: {} bytes",
            data.len()
        )));
    }
    let mut frame = VideoFrame::new(width, height, timestamp_us)?;
    let cw = frame.chroma_width();
    let (y_plane, u_plane, v_plane) = frame.planes_mut();
    for row in 0..h {
        let src_row = &data[row * w * 2..(row + 1) * w * 2];
        for col in 0..w {
            y_plane[row * w + col] = src_row[col * 2];
        }
        if row % 2 == 0 {
            for pair in 0..cw {
                let base = (pair * 2).min(w.saturating_sub(2)) * 2;
                u_plane[(row / 2) * cw + pair] = src_row[base + 1];
                v_plane[(row / 2) * cw + pair] = src_row[base + 3];
            }
        }
    }
    Ok(frame)
}

/// RGBA8 -> I420 (BT.601 limited), p/ fontes sintéticas/preview.
pub fn rgba_to_i420(rgba: &[u8], width: u32, height: u32, timestamp_us: i64) -> Result<VideoFrame> {
    let (w, h) = (width as usize, height as usize);
    if rgba.len() < w * h * 4 {
        return Err(MediaError::Codec("RGBA curto".into()));
    }
    let mut frame = VideoFrame::new(width, height, timestamp_us)?;
    let cw = frame.chroma_width();
    let (y_plane, u_plane, v_plane) = frame.planes_mut();
    for row in 0..h {
        for col in 0..w {
            let idx = (row * w + col) * 4;
            let (r, g, b) = (
                f32::from(rgba[idx]),
                f32::from(rgba[idx + 1]),
                f32::from(rgba[idx + 2]),
            );
            y_plane[row * w + col] =
                clamp_u8(16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0);
            if row % 2 == 0 && col % 2 == 0 {
                let cidx = (row / 2) * cw + col / 2;
                u_plane[cidx] = clamp_u8(128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0);
                v_plane[cidx] = clamp_u8(128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0);
            }
        }
    }
    Ok(frame)
}

/// Fonte de vídeo (câmera, tela, test pattern). `next_frame` devolve
/// o frame mais recente ou `None` se ainda não há um novo.
pub trait VideoSource {
    fn next_frame(&mut self) -> Result<Option<VideoFrame>>;
    fn dimensions(&self) -> (u32, u32);
}

/// Fonte sintética determinística: gradiente que anda, caixa móvel
/// e barras de cor. É o que roda sem câmera (VM/demo/simulação) e o
/// que prova o pipeline com frames reais atravessando o codec/RTP.
pub struct TestPatternSource {
    width: u32,
    height: u32,
    frame_no: u64,
    fps: u32,
}

impl TestPatternSource {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width,
            height,
            frame_no: 0,
            fps: fps.max(1),
        }
    }

    pub fn frame_no(&self) -> u64 {
        self.frame_no
    }
}

impl VideoSource for TestPatternSource {
    fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        let n = self.frame_no;
        self.frame_no += 1;
        let ts = (n as i64) * 1_000_000 / i64::from(self.fps);
        let mut frame = VideoFrame::new(self.width, self.height, ts)?;
        let (w, h) = (self.width as usize, self.height as usize);
        let cw = frame.chroma_width();
        let ch = frame.chroma_height();
        let (y_plane, u_plane, v_plane) = frame.planes_mut();
        let shift = (n as usize * 4) % w.max(1);
        let box_w = (w / 6).max(8);
        let box_h = (h / 6).max(8);
        let box_x = (n as usize * 6) % w.saturating_sub(box_w).max(1);
        let box_y = (n as usize * 3) % h.saturating_sub(box_h).max(1);
        for row in 0..h {
            for col in 0..w {
                let mut y = (((col + shift) * 255) / w.max(1)) as u8;
                if row < h / 8 {
                    // Barra superior: 8 faixas de luma.
                    y = ((col * 8 / w.max(1)) * 32) as u8;
                }
                if (box_x..box_x + box_w).contains(&col) && (box_y..box_y + box_h).contains(&row) {
                    y = 235;
                }
                y_plane[row * w + col] = y;
            }
        }
        for row in 0..ch {
            for col in 0..cw {
                u_plane[row * cw + col] = (90 + ((col * 60) / cw.max(1))) as u8;
                v_plane[row * cw + col] = (160 - ((row * 60) / ch.max(1))) as u8;
            }
        }
        Ok(Some(frame))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Configuração do encoder de vídeo de envio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncoderConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    /// Keyframe periódico (frames); 0 = só no início/PLI.
    pub keyframe_interval: u32,
}

impl VideoEncoderConfig {
    pub fn new(codec: VideoCodec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            fps: 30,
            bitrate_bps: default_bitrate_bps(width, height),
            keyframe_interval: 150,
        }
    }
}

/// Bitrate alvo razoável p/ câmera por resolução (ponto de partida;
/// o controle de congestionamento ajusta via `set_bitrate`).
pub fn default_bitrate_bps(width: u32, height: u32) -> u32 {
    let pixels = u64::from(width) * u64::from(height);
    match pixels {
        0..=120_000 => 300_000,       // <= ~400x300
        120_001..=400_000 => 800_000, // <= ~640x360/854x480
        400_001..=1_000_000 => 1_500_000,
        _ => 2_500_000,
    }
}

/// Frame codificado pronto p/ packetizar em RTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedVideoFrame {
    pub codec: VideoCodec,
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub timestamp_us: i64,
}

enum EncoderInner {
    Vp8(Box<vp8_encoder::Encoder>),
    Vp9(Box<rusty_vp9::Vp9Encoder>),
}

/// Encoder de vídeo realtime (um stream/layer).
pub struct VideoEncoder {
    config: VideoEncoderConfig,
    inner: EncoderInner,
    force_keyframe: bool,
    frames_encoded: u64,
}

impl VideoEncoder {
    pub fn new(config: VideoEncoderConfig) -> Result<Self> {
        let inner = Self::build(&config)?;
        Ok(Self {
            config,
            inner,
            force_keyframe: true,
            frames_encoded: 0,
        })
    }

    fn build(config: &VideoEncoderConfig) -> Result<EncoderInner> {
        match config.codec {
            VideoCodec::Vp8 => {
                let mut cfg = vp8_encoder::EncoderConfig::new(
                    config.width,
                    config.height,
                    config.fps.max(1),
                    config.bitrate_bps.max(10_000),
                );
                if config.keyframe_interval > 0 {
                    cfg = cfg.with_keyframe_interval(Some(config.keyframe_interval));
                }
                let enc = vp8_encoder::Encoder::new(cfg)
                    .map_err(|e| MediaError::Codec(format!("vp8 encoder: {e}")))?;
                Ok(EncoderInner::Vp8(Box::new(enc)))
            }
            VideoCodec::Vp9 => {
                let mut enc = rusty_vp9::Vp9Encoder::default();
                enc.configure(&rusty_vp9::Vp9EncoderConfig {
                    bitrate_bps: Some(f64::from(config.bitrate_bps.max(10_000))),
                    fps: Some(f64::from(config.fps.max(1))),
                    speed: Some(6),
                    lag: Some(0),
                    keyframe_interval: (config.keyframe_interval > 0)
                        .then_some(config.keyframe_interval),
                    ..Default::default()
                })
                .map_err(|e| MediaError::Codec(format!("vp9 encoder: {e}")))?;
                Ok(EncoderInner::Vp9(Box::new(enc)))
            }
        }
    }

    pub fn config(&self) -> VideoEncoderConfig {
        self.config
    }

    /// Próximo frame sai keyframe (resposta a PLI/FIR do peer/SFU).
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
        if let EncoderInner::Vp8(enc) = &mut self.inner {
            enc.request_keyframe();
        }
    }

    pub fn set_bitrate(&mut self, bitrate_bps: u32) {
        self.config.bitrate_bps = bitrate_bps.max(10_000);
        if let EncoderInner::Vp8(enc) = &mut self.inner {
            enc.set_rates(self.config.bitrate_bps, self.config.fps.max(1));
        }
        // VP9: reconfigurar sem recriar (rate control lê o config).
        if let EncoderInner::Vp9(enc) = &mut self.inner {
            let _ = enc.configure(&rusty_vp9::Vp9EncoderConfig {
                bitrate_bps: Some(f64::from(self.config.bitrate_bps)),
                fps: Some(f64::from(self.config.fps.max(1))),
                speed: Some(6),
                lag: Some(0),
                keyframe_interval: (self.config.keyframe_interval > 0)
                    .then_some(self.config.keyframe_interval),
                ..Default::default()
            });
        }
    }

    /// Codifica um frame (redimensiona se vier em outra resolução).
    /// `Ok(None)` = rate control pulou o frame (VP8 sob pressão).
    pub fn encode(&mut self, frame: &VideoFrame) -> Result<Option<EncodedVideoFrame>> {
        let scaled;
        let frame = if frame.width != self.config.width || frame.height != self.config.height {
            scaled = frame.scaled(self.config.width, self.config.height)?;
            &scaled
        } else {
            frame
        };
        let force = self.force_keyframe;
        let out = match &mut self.inner {
            EncoderInner::Vp8(enc) => {
                let picture =
                    vp8_encoder::Picture::from_i420(&frame.i420, frame.width, frame.height)
                        .ok_or_else(|| MediaError::Codec("vp8: picture I420 inválida".into()))?;
                match enc
                    .encode(&picture, force)
                    .map_err(|e| MediaError::Codec(format!("vp8 encode: {e}")))?
                {
                    Some(encoded) => Some(EncodedVideoFrame {
                        codec: VideoCodec::Vp8,
                        keyframe: encoded.keyframe,
                        data: encoded.data,
                        timestamp_us: frame.timestamp_us,
                    }),
                    None => None,
                }
            }
            EncoderInner::Vp9(_enc) => {
                if force && self.frames_encoded > 0 {
                    // rusty_vp9 não expõe keyframe forçado: recriar o
                    // encoder faz o próximo frame ser keyframe.
                    self.inner = Self::build(&self.config)?;
                    self.force_keyframe = false;
                    self.frames_encoded = 0;
                    return self.encode(frame);
                }
                let cw = frame.chroma_width();
                let (y, u, v) = frame.planes();
                let (w, h) = (frame.width, frame.height);
                if let EncoderInner::Vp9(enc) = &mut self.inner {
                    enc.push_frame([y, u, v], [w as usize, cw, cw], w, h)
                        .map_err(|e| MediaError::Codec(format!("vp9 encode: {e}")))?;
                    match enc.next_packet() {
                        Ok(packet) => Some(EncodedVideoFrame {
                            codec: VideoCodec::Vp9,
                            keyframe: packet.keyframe,
                            data: packet.data,
                            timestamp_us: frame.timestamp_us,
                        }),
                        Err(_) => None,
                    }
                } else {
                    None
                }
            }
        };
        if out.is_some() {
            self.force_keyframe = false;
            self.frames_encoded += 1;
        }
        Ok(out)
    }
}

enum DecoderInner {
    Vp8(Box<vp8_decoder::Decoder>),
    Vp9(Box<rusty_vp9::Vp9Decoder>),
}

/// Decoder de vídeo de um participante (estado de referência próprio).
pub struct VideoDecoder {
    codec: VideoCodec,
    inner: DecoderInner,
    /// Já decodificou um keyframe (inter frames antes disso falham).
    pub ready: bool,
}

impl VideoDecoder {
    pub fn new(codec: VideoCodec) -> Self {
        let inner = match codec {
            VideoCodec::Vp8 => DecoderInner::Vp8(Box::new(vp8_decoder::Decoder::new())),
            VideoCodec::Vp9 => DecoderInner::Vp9(Box::new(rusty_vp9::Vp9Decoder::new())),
        };
        Self {
            codec,
            inner,
            ready: false,
        }
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Decodifica um frame codificado completo. `Ok(None)` = frame
    /// invisível (alt-ref) ou ainda sem keyframe.
    pub fn decode(&mut self, data: &[u8], timestamp_us: i64) -> Result<Option<VideoFrame>> {
        match &mut self.inner {
            DecoderInner::Vp8(dec) => {
                let info = vp8_decoder::frame_info(data)
                    .map_err(|e| MediaError::Codec(format!("vp8 frame_info: {e}")))?;
                if !info.keyframe && !self.ready {
                    return Ok(None);
                }
                match dec
                    .decode(data)
                    .map_err(|e| MediaError::Codec(format!("vp8 decode: {e}")))?
                {
                    Some(picture) => {
                        self.ready = true;
                        if !info.show_frame {
                            return Ok(None);
                        }
                        let mut frame =
                            VideoFrame::new(picture.width, picture.height, timestamp_us)?;
                        let cw = frame.chroma_width();
                        let ch = frame.chroma_height();
                        let (w, h) = (picture.width as usize, picture.height as usize);
                        let (y, u, v) = frame.planes_mut();
                        copy_plane(picture.y, picture.y_stride, y, w, h);
                        copy_plane(picture.u, picture.uv_stride, u, cw, ch);
                        copy_plane(picture.v, picture.uv_stride, v, cw, ch);
                        Ok(Some(frame))
                    }
                    None => Ok(None),
                }
            }
            DecoderInner::Vp9(dec) => {
                let keyframe = is_vp9_keyframe(data);
                if !keyframe && !self.ready {
                    return Ok(None);
                }
                dec.push(data, Some(timestamp_us))
                    .map_err(|e| MediaError::Codec(format!("vp9 decode: {e}")))?;
                match dec.next_frame() {
                    Ok(decoded) => {
                        self.ready = true;
                        if decoded.bit_depth != 8
                            || decoded.subsampling_x != 1
                            || decoded.subsampling_y != 1
                            || decoded.planes.len() < 3
                            || decoded.strides.len() < 3
                        {
                            return Err(MediaError::Codec(format!(
                                "vp9: formato não suportado ({} bits, subsampling {}x{})",
                                decoded.bit_depth, decoded.subsampling_x, decoded.subsampling_y
                            )));
                        }
                        let mut frame =
                            VideoFrame::new(decoded.width, decoded.height, timestamp_us)?;
                        let cw = frame.chroma_width();
                        let ch = frame.chroma_height();
                        let (w, h) = (decoded.width as usize, decoded.height as usize);
                        let (y, u, v) = frame.planes_mut();
                        copy_plane(&decoded.planes[0], decoded.strides[0], y, w, h);
                        copy_plane(&decoded.planes[1], decoded.strides[1], u, cw, ch);
                        copy_plane(&decoded.planes[2], decoded.strides[2], v, cw, ch);
                        Ok(Some(frame))
                    }
                    Err(rusty_vp9::Error::Again) => Ok(None),
                    Err(e) => {
                        self.ready = false;
                        Err(MediaError::Codec(format!("vp9 decode: {e}")))
                    }
                }
            }
        }
    }

    /// Esquece as referências (perda de pacotes): próximo frame útil
    /// é um keyframe; quem chama pede PLI.
    pub fn reset(&mut self) {
        *self = Self::new(self.codec);
    }
}

fn copy_plane(src: &[u8], src_stride: usize, dst: &mut [u8], width: usize, height: usize) {
    for row in 0..height {
        let src_start = row * src_stride;
        let dst_start = row * width;
        if src_start + width <= src.len() && dst_start + width <= dst.len() {
            dst[dst_start..dst_start + width].copy_from_slice(&src[src_start..src_start + width]);
        }
    }
}

/// VP9 keyframe pelo cabeçalho não-comprimido (profile 0: bits
/// show_existing/frame_type em 3..2 do byte 0; profile 1/2/3 desloca
/// — tratamos o caso comum e o decoder valida o resto).
pub fn is_vp9_keyframe(data: &[u8]) -> bool {
    data.first().is_some_and(|b| b & 0x0c == 0)
}

/// VP8 keyframe pelo frame tag (bit 0 = 0).
pub fn is_vp8_keyframe(data: &[u8]) -> bool {
    data.first().is_some_and(|b| b & 1 == 0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn pattern_frames(n: usize, w: u32, h: u32) -> Vec<VideoFrame> {
        let mut src = TestPatternSource::new(w, h, 30);
        (0..n).map(|_| src.next_frame().unwrap().unwrap()).collect()
    }

    #[test]
    fn vp8_roundtrip_keyframe_e_pli() {
        let frames = pattern_frames(30, 320, 240);
        let mut enc =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp8, 320, 240)).unwrap();
        let mut dec = VideoDecoder::new(VideoCodec::Vp8);
        let mut decoded = 0;
        let mut total = 0usize;
        for (i, frame) in frames.iter().enumerate() {
            if i == 15 {
                enc.request_keyframe();
            }
            let encoded = enc.encode(frame).unwrap().expect("frame codificado");
            total += encoded.data.len();
            if i == 0 || i == 15 {
                assert!(encoded.keyframe, "frame {i} devia ser keyframe");
                assert!(is_vp8_keyframe(&encoded.data));
            }
            let out = dec.decode(&encoded.data, frame.timestamp_us).unwrap();
            if let Some(out) = out {
                assert_eq!((out.width, out.height), (320, 240));
                decoded += 1;
            }
        }
        assert!(decoded >= 28, "decodificados: {decoded}");
        println!("vp8 320x240 30 frames: {total}B total, {decoded} decodificados");
    }

    #[test]
    fn vp9_roundtrip_e_pli_recria_encoder() {
        let frames = pattern_frames(20, 320, 240);
        let mut enc =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp9, 320, 240)).unwrap();
        let mut dec = VideoDecoder::new(VideoCodec::Vp9);
        let mut decoded = 0;
        for (i, frame) in frames.iter().enumerate() {
            if i == 10 {
                enc.request_keyframe();
            }
            let encoded = enc.encode(frame).unwrap().expect("frame codificado");
            if i == 0 || i == 10 {
                assert!(encoded.keyframe, "frame {i} devia ser keyframe");
            }
            if dec
                .decode(&encoded.data, frame.timestamp_us)
                .unwrap()
                .is_some()
            {
                decoded += 1;
            }
        }
        assert!(decoded >= 18, "decodificados: {decoded}");
        println!("vp9 320x240 20 frames: {decoded} decodificados");
    }

    #[test]
    fn decoder_sem_keyframe_espera_e_reset() {
        let frames = pattern_frames(3, 160, 120);
        let mut enc =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp8, 160, 120)).unwrap();
        let _key = enc.encode(&frames[0]).unwrap().unwrap();
        let inter = enc.encode(&frames[1]).unwrap().unwrap();
        assert!(!inter.keyframe);
        let mut dec = VideoDecoder::new(VideoCodec::Vp8);
        assert!(dec.decode(&inter.data, 0).unwrap().is_none());
        assert!(!dec.ready);
    }

    #[test]
    fn conversoes_rgba_yuyv_e_scale() {
        // Vermelho puro RGBA -> I420 -> RGBA volta perto do original.
        let rgba = [255u8, 0, 0, 255].repeat(64 * 64);
        let frame = rgba_to_i420(&rgba, 64, 64, 0).unwrap();
        let back = frame.to_rgba();
        assert!(
            back[0] > 240 && back[1] < 20 && back[2] < 20,
            "{:?}",
            &back[..4]
        );
        // YUYV cinza.
        let yuyv = [128u8, 128, 128, 128].repeat(32 * 32);
        let frame = yuyv_to_i420(&yuyv, 64, 32, 0).unwrap();
        assert!(frame.i420.iter().all(|&b| b == 128));
        // Scale 640x360 -> 320x180.
        let big = pattern_frames(1, 640, 360).remove(0);
        let small = big.scaled(320, 180).unwrap();
        assert_eq!(small.i420.len(), i420_len(320, 180).unwrap());
    }

    #[test]
    fn medicao_vp8_640x360() {
        let frames = pattern_frames(10, 640, 360);
        let mut enc =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp8, 640, 360)).unwrap();
        let mut dec = VideoDecoder::new(VideoCodec::Vp8);
        let t0 = Instant::now();
        let mut total = 0usize;
        for frame in &frames {
            let encoded = enc.encode(frame).unwrap().unwrap();
            total += encoded.data.len();
            let _ = dec.decode(&encoded.data, frame.timestamp_us).unwrap();
        }
        let elapsed = t0.elapsed();
        println!(
            "vp8 640x360 enc+dec: {:?}/frame, {}B/10 frames ({:.0} kbps @30fps)",
            elapsed / 10,
            total,
            total as f64 * 8.0 * 30.0 / 10.0 / 1000.0
        );
        // Realtime é 33ms/frame; em release medimos ~9ms nesta VM.
        // Debug é ~100x mais lento: teto só vale em release.
        #[cfg(not(debug_assertions))]
        assert!(elapsed / 10 < std::time::Duration::from_millis(100));
    }
}

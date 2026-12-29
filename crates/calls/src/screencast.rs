//! Screencast 1:1: negociação (segundo conteúdo `video`, ver
//! [`crate::p2p::ChannelNegotiation::set_local_screencast`]) e
//! captura de tela desktop em Rust puro.
//!
//! Fontes:
//! - [`X11ScreenSource`]: protocolo X11 cru sobre socket Unix
//!   (`GetImage` ZPixmap da root, auth MIT-MAGIC-COOKIE do
//!   `~/.Xauthority`) — sem libX11, sem FFI. Provado contra Xvfb.
//! - [`wayland::WaylandScreenSource`] (feature
//!   `screencast-wayland`): `zwlr_screencopy_manager_v1` cru
//!   (wlroots: Sway/Hyprland) com buffer `wl_shm` (memfd).
//! - [`portal::PortalScreenCast`] (feature `screencast-portal`):
//!   cliente D-Bus cru do `org.freedesktop.portal.ScreenCast`
//!   (GNOME/KDE): CreateSession → SelectSources → Start →
//!   OpenPipeWireRemote, devolve node id + fd do PipeWire.
//! - [`SyntheticScreenSource`]: padrão de teste (simulação).
//!
//! O frame sai em RGBA/BGRA; quem codifica é o VP8 existente do
//! `telegram-callmedia` (`video::rgba_to_i420` +
//! `VideoEncoder`), dirigido pela UI — este crate não depende da
//! mídia. Parâmetros de encode de tela: [`ScreencastParams`].

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use crate::{CallError, Result};

#[cfg(feature = "screencast-portal")]
pub mod pipewire;
#[cfg(feature = "screencast-portal")]
pub mod portal;
#[cfg(feature = "screencast-v4l2")]
pub mod v4l2;
#[cfg(feature = "screencast-wayland")]
pub mod wayland;

/// Formato de pixel de um [`ScreenFrame`] (4 bytes/px).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba,
    Bgra,
    Rgbx,
    Bgrx,
}

impl PixelFormat {
    fn swizzle_rb(self) -> bool {
        matches!(self, Self::Bgra | Self::Bgrx)
    }
}

/// Frame de tela capturado (tightly packed por linha via `stride`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
    pub timestamp_us: i64,
}

impl ScreenFrame {
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        data: Vec<u8>,
        timestamp_us: i64,
    ) -> Result<Self> {
        let stride = width as usize * 4;
        if data.len() < stride * height as usize {
            return Err(CallError::InvalidField(
                "screen_frame",
                format!(
                    "{width}x{height}: esperado {} bytes, veio {}",
                    stride * height as usize,
                    data.len()
                ),
            ));
        }
        Ok(Self {
            width,
            height,
            stride,
            format,
            data,
            timestamp_us,
        })
    }

    /// RGBA8 tightly packed (entrada do `rgba_to_i420` da mídia).
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        for row in 0..h {
            let src = &self.data[row * self.stride..row * self.stride + w * 4];
            let dst = &mut out[row * w * 4..(row + 1) * w * 4];
            if self.format.swizzle_rb() {
                for (s, d) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0)
                {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            } else {
                dst.copy_from_slice(src);
                for px in dst.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        out
    }

    /// I420 (BT.601 limited) direto, sem passar por RGBA alocado
    /// duas vezes — mesma conversão do `callmedia::video`.
    pub fn to_i420(&self) -> Vec<u8> {
        let rgba = self.to_rgba();
        rgba_to_i420(&rgba, self.width, self.height)
    }

    /// Redimensiona p/ caber em `max_width`×`max_height` mantendo
    /// aspecto, dimensões pares (VP8), vizinho mais próximo.
    /// Já cabendo, devolve clone.
    pub fn scaled_to_fit(&self, max_width: u32, max_height: u32) -> ScreenFrame {
        if self.width <= max_width && self.height <= max_height {
            return self.clone();
        }
        let scale = f64::from(max_width) / f64::from(self.width);
        let scale = scale.min(f64::from(max_height) / f64::from(self.height));
        let w = (((f64::from(self.width) * scale) as u32) & !1).max(2);
        let h = (((f64::from(self.height) * scale) as u32) & !1).max(2);
        let rgba = self.to_rgba();
        let (sw, sh) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w as usize * h as usize * 4];
        for row in 0..h as usize {
            let src_row = row * sh / h as usize;
            for col in 0..w as usize {
                let src_col = col * sw / w as usize;
                let s = (src_row * sw + src_col) * 4;
                let d = (row * w as usize + col) * 4;
                out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
            }
        }
        ScreenFrame {
            width: w,
            height: h,
            stride: w as usize * 4,
            format: PixelFormat::Rgba,
            data: out,
            timestamp_us: self.timestamp_us,
        }
    }
}

/// RGBA8 → I420 BT.601 limited (idêntico ao callmedia).
pub fn rgba_to_i420(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let mut out = vec![0u8; w * h + 2 * cw * ch];
    let (y_plane, rest) = out.split_at_mut(w * h);
    let (u_plane, v_plane) = rest.split_at_mut(cw * ch);
    let clamp = |v: f32| v.clamp(0.0, 255.0) as u8;
    for row in 0..h {
        for col in 0..w {
            let i = (row * w + col) * 4;
            let (r, g, b) = (
                f32::from(rgba[i]),
                f32::from(rgba[i + 1]),
                f32::from(rgba[i + 2]),
            );
            y_plane[row * w + col] = clamp(16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0);
            if row % 2 == 0 && col % 2 == 0 {
                let cidx = (row / 2) * cw + col / 2;
                u_plane[cidx] = clamp(128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0);
                v_plane[cidx] = clamp(128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0);
            }
        }
    }
    out
}

/// Parâmetros de encode do screencast (tela pede texto legível:
/// resolução alta, fps moderado, bitrate maior que câmera).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreencastParams {
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl Default for ScreencastParams {
    fn default() -> Self {
        Self {
            max_width: 1920,
            max_height: 1080,
            fps: 30,
            bitrate_bps: 2_500_000,
        }
    }
}

impl ScreencastParams {
    /// Bitrate por resolução (tela parada comprime bem; texto
    /// precisa de bits no keyframe).
    pub fn for_size(width: u32, height: u32) -> Self {
        let pixels = u64::from(width) * u64::from(height);
        let bitrate_bps = match pixels {
            0..=921_600 => 1_200_000,         // até 720p
            921_601..=2_073_600 => 2_500_000, // até 1080p
            _ => 4_000_000,
        };
        Self {
            bitrate_bps,
            ..Self::default()
        }
    }
}

/// Fonte de captura de tela. `next_frame` bloqueia até o próximo
/// frame (ou devolve `None` se a fonte acabou).
pub trait ScreenSource {
    fn next_frame(&mut self) -> Result<Option<ScreenFrame>>;
    fn dimensions(&self) -> (u32, u32);
    fn kind(&self) -> &'static str;
}

/// Padrão sintético animado (simulação/teste sem desktop).
pub struct SyntheticScreenSource {
    width: u32,
    height: u32,
    frame_no: u64,
    started: Instant,
}

impl SyntheticScreenSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            frame_no: 0,
            started: Instant::now(),
        }
    }
}

impl ScreenSource for SyntheticScreenSource {
    fn next_frame(&mut self) -> Result<Option<ScreenFrame>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut data = vec![0u8; w * h * 4];
        let shift = (self.frame_no as usize * 8) % w.max(1);
        for row in 0..h {
            for col in 0..w {
                let i = (row * w + col) * 4;
                data[i] = ((col + shift) * 255 / w.max(1)) as u8;
                data[i + 1] = (row * 255 / h.max(1)) as u8;
                data[i + 2] = 128;
                data[i + 3] = 255;
            }
        }
        self.frame_no += 1;
        Ok(Some(ScreenFrame {
            width: self.width,
            height: self.height,
            stride: w * 4,
            format: PixelFormat::Rgba,
            data,
            timestamp_us: self.started.elapsed().as_micros() as i64,
        }))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn kind(&self) -> &'static str {
        "synthetic"
    }
}

// -------------------------------------------------------------------- X11

fn x11_error(msg: impl Into<String>) -> CallError {
    CallError::UnsupportedMode(format!("captura X11: {}", msg.into()))
}

/// Socket do display X11 (`:0` → `/tmp/.X11-unix/X0`; host:display
/// via TCP não é suportado — desktop local é Unix).
fn x11_socket_path(display: &str) -> Result<PathBuf> {
    let name = display
        .rsplit(':')
        .next()
        .ok_or_else(|| x11_error(format!("DISPLAY inválido: {display:?}")))?;
    let number = name.split('.').next().unwrap_or(name);
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(x11_error(format!("DISPLAY inválido: {display:?}")));
    }
    Ok(PathBuf::from(format!("/tmp/.X11-unix/X{number}")))
}

/// Cookie MIT-MAGIC-COOKIE-1 do `~/.Xauthority` p/ o display dado
/// (formato Xauth: família u16 BE, endereço, número, nome, dado).
fn x11_cookie(display: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let number = display.rsplit(':').next()?.split('.').next()?;
    let path = std::env::var_os("XAUTHORITY")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".Xauthority")))?;
    let data = std::fs::read(path).ok()?;
    let mut pos = 0usize;
    let read_field = |data: &[u8], pos: &mut usize| -> Option<Vec<u8>> {
        let len = usize::from(u16::from_be_bytes([*data.get(*pos)?, *data.get(*pos + 1)?]));
        *pos += 2;
        let field = data.get(*pos..*pos + len)?.to_vec();
        *pos += len;
        Some(field)
    };
    while pos < data.len() {
        pos += 2; // família
        let _address = read_field(&data, &mut pos)?;
        let num = read_field(&data, &mut pos)?;
        let name = read_field(&data, &mut pos)?;
        let value = read_field(&data, &mut pos)?;
        if num == number.as_bytes() && name == b"MIT-MAGIC-COOKIE-1" {
            return Some((name, value));
        }
    }
    None
}

/// Captura X11 crua: handshake + `GetImage` da root em faixas de
/// linhas (bound de memória por reply). Sem cursor (o X não o
/// compõe no GetImage; cursor é overlay — limitação conhecida,
/// igual ao caminho sem XFixes).
pub struct X11ScreenSource {
    stream: UnixStream,
    root: u32,
    width: u32,
    height: u32,
    depth: u8,
    sequence: u16,
    started: Instant,
}

impl X11ScreenSource {
    /// Conecta no `$DISPLAY` (ou `display` explícito).
    pub fn open(display: Option<&str>) -> Result<Self> {
        let display = match display {
            Some(d) => d.to_string(),
            None => std::env::var("DISPLAY")
                .map_err(|_| x11_error("sem $DISPLAY (não é sessão X11)"))?,
        };
        let path = x11_socket_path(&display)?;
        let mut stream = UnixStream::connect(&path)
            .map_err(|e| x11_error(format!("conectar {}: {e}", path.display())))?;
        let (auth_name, auth_data) = x11_cookie(&display).unwrap_or_default();
        // Setup request: little-endian ('l'), protocolo 11.0.
        let pad = |len: usize| (4 - (len % 4)) % 4;
        let mut request = vec![b'l', 0];
        request.extend_from_slice(&11u16.to_le_bytes());
        request.extend_from_slice(&0u16.to_le_bytes());
        request.extend_from_slice(&(auth_name.len() as u16).to_le_bytes());
        request.extend_from_slice(&(auth_data.len() as u16).to_le_bytes());
        request.extend_from_slice(&[0, 0]);
        request.extend_from_slice(&auth_name);
        request.resize(request.len() + pad(auth_name.len()), 0);
        request.extend_from_slice(&auth_data);
        request.resize(request.len() + pad(auth_data.len()), 0);
        stream
            .write_all(&request)
            .map_err(|e| x11_error(format!("handshake: {e}")))?;
        let mut head = [0u8; 8];
        stream
            .read_exact(&mut head)
            .map_err(|e| x11_error(format!("handshake: {e}")))?;
        if head[0] != 1 {
            let reason_len = usize::from(head[1]);
            let mut reason = vec![0u8; reason_len];
            let _ = stream.read_exact(&mut reason);
            return Err(x11_error(format!(
                "servidor recusou: {}",
                String::from_utf8_lossy(&reason)
            )));
        }
        let extra_len = usize::from(u16::from_le_bytes([head[6], head[7]])) * 4;
        let mut setup = vec![0u8; extra_len];
        stream
            .read_exact(&mut setup)
            .map_err(|e| x11_error(format!("setup: {e}")))?;
        // Setup: release(4) rid-base(4) rid-mask(4) motion(4)
        // vendor-len(2) max-req(2) roots(1) formats(1) image-bo(1)
        // bitmap-bo(1) scanline-unit(1) scanline-pad(1) min-key(1)
        // max-key(1) pad(4) vendor(padded) formats(8 cada) roots...
        if setup.len() < 32 {
            return Err(x11_error("setup truncado"));
        }
        let vendor_len = usize::from(u16::from_le_bytes([setup[16], setup[17]]));
        let num_formats = usize::from(setup[21]);
        let roots_at = 32 + vendor_len + pad(vendor_len) + num_formats * 8;
        // Screen: root(4) colormap(4) white(4) black(4) masks(4)
        // width-px(2) height-px(2) width-mm(2) height-mm(2)
        // min-maps(2) max-maps(2) root-visual(4) backing(1)
        // save-unders(1) root-depth(1) depths(1)
        let screen = setup
            .get(roots_at..roots_at + 40)
            .ok_or_else(|| x11_error("sem screen no setup"))?;
        let root = u32::from_le_bytes([screen[0], screen[1], screen[2], screen[3]]);
        let width = u32::from(u16::from_le_bytes([screen[20], screen[21]]));
        let height = u32::from(u16::from_le_bytes([screen[22], screen[23]]));
        let depth = screen[38];
        if width == 0 || height == 0 {
            return Err(x11_error("screen com dimensão zero"));
        }
        Ok(Self {
            stream,
            root,
            width,
            height,
            depth,
            sequence: 0,
            started: Instant::now(),
        })
    }

    fn get_image_rows(&mut self, y: u32, rows: u32, out: &mut Vec<u8>) -> Result<()> {
        // GetImage: opcode 73, formato 2 (ZPixmap), len 5.
        let mut request = Vec::with_capacity(20);
        request.push(73);
        request.push(2);
        request.extend_from_slice(&5u16.to_le_bytes());
        request.extend_from_slice(&self.root.to_le_bytes());
        request.extend_from_slice(&0i16.to_le_bytes());
        request.extend_from_slice(&(y as i16).to_le_bytes());
        request.extend_from_slice(&(self.width as u16).to_le_bytes());
        request.extend_from_slice(&(rows as u16).to_le_bytes());
        request.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        self.sequence = self.sequence.wrapping_add(1);
        self.stream
            .write_all(&request)
            .map_err(|e| x11_error(format!("GetImage: {e}")))?;
        // Reply: 1, depth, seq(2), length(4, unidades de 4B além
        // dos 32), visual(4), pad(20), dados.
        let mut head = [0u8; 32];
        self.stream
            .read_exact(&mut head)
            .map_err(|e| x11_error(format!("GetImage reply: {e}")))?;
        if head[0] == 0 {
            return Err(x11_error(format!(
                "erro X11 código {} no GetImage",
                head[1]
            )));
        }
        if head[0] != 1 {
            return Err(x11_error(format!("reply inesperado {}", head[0])));
        }
        let extra = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize * 4;
        let start = out.len();
        out.resize(start + extra, 0);
        self.stream
            .read_exact(&mut out[start..])
            .map_err(|e| x11_error(format!("GetImage dados: {e}")))?;
        Ok(())
    }
}

impl ScreenSource for X11ScreenSource {
    fn next_frame(&mut self) -> Result<Option<ScreenFrame>> {
        if self.depth != 24 && self.depth != 32 {
            return Err(x11_error(format!(
                "root depth {} não suportado (esperado 24/32)",
                self.depth
            )));
        }
        let mut data = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        let rows_per_request = 256u32;
        let mut y = 0;
        while y < self.height {
            let rows = rows_per_request.min(self.height - y);
            self.get_image_rows(y, rows, &mut data)?;
            y += rows;
        }
        // ZPixmap depth 24/32 em little-endian = BGRX/BGRA.
        Ok(Some(ScreenFrame {
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            format: PixelFormat::Bgrx,
            data,
            timestamp_us: self.started.elapsed().as_micros() as i64,
        }))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn kind(&self) -> &'static str {
        "x11"
    }
}

/// Abre a melhor fonte disponível p/ a sessão: Wayland (wlr) se
/// `$WAYLAND_DISPLAY`, senão X11 se `$DISPLAY`. Portal (GNOME/KDE)
/// é fluxo interativo próprio ([`portal`]), não entra aqui.
pub fn open_desktop_source() -> Result<Box<dyn ScreenSource>> {
    #[cfg(feature = "screencast-wayland")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match wayland::WaylandScreenSource::open(None) {
            Ok(source) => return Ok(Box::new(source)),
            Err(e) => {
                if std::env::var_os("DISPLAY").is_none() {
                    return Err(e);
                }
            }
        }
    }
    Ok(Box::new(X11ScreenSource::open(None)?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn frame_conversoes_e_escala() {
        let mut source = SyntheticScreenSource::new(64, 48);
        let frame = source.next_frame().unwrap().unwrap();
        assert_eq!(frame.to_rgba().len(), 64 * 48 * 4);
        assert_eq!(frame.to_i420().len(), 64 * 48 * 3 / 2);
        let scaled = frame.scaled_to_fit(32, 32);
        assert_eq!((scaled.width, scaled.height), (32, 24));
        assert_eq!(scaled.to_i420().len(), 32 * 24 * 3 / 2);
        // BGRA -> RGBA troca R/B e força alpha.
        let bgra = ScreenFrame::new(1, 1, PixelFormat::Bgra, vec![10, 20, 30, 40], 0).unwrap();
        assert_eq!(bgra.to_rgba(), vec![30, 20, 10, 255]);
        assert!(ScreenFrame::new(4, 4, PixelFormat::Rgba, vec![0; 8], 0).is_err());
    }

    #[test]
    fn parametros_por_resolucao() {
        assert_eq!(ScreencastParams::for_size(1280, 720).bitrate_bps, 1_200_000);
        assert_eq!(
            ScreencastParams::for_size(1920, 1080).bitrate_bps,
            2_500_000
        );
        assert_eq!(
            ScreencastParams::for_size(3840, 2160).bitrate_bps,
            4_000_000
        );
    }

    #[test]
    fn x11_sem_display_erro_limpo() {
        assert!(X11ScreenSource::open(Some("lixo")).is_err());
        assert_eq!(
            x11_socket_path(":0").unwrap(),
            PathBuf::from("/tmp/.X11-unix/X0")
        );
        assert_eq!(
            x11_socket_path("host:10.0").unwrap(),
            PathBuf::from("/tmp/.X11-unix/X10")
        );
    }
}

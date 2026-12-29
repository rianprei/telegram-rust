//! Player de stickers animados na UI (egui), 100% Rust puro.
//!
//! - TGS: Lottie gzipado renderizado sob demanda ([`super::sticker_tgs`]).
//! - WebM: VP9 + alpha decodificado p/ frames RGBA
//!   ([`super::sticker_webm`]).
//! - Estático (WebP/PNG/JPEG): um frame só.
//!
//! Frames rasterizados viram texturas egui num cache LRU limitado;
//! o relógio é global (o mesmo sticker anima em fase em todo lugar)
//! e o repaint só é pedido quando o widget está visível na tela —
//! sticker fora da tela não gasta CPU nem GPU.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use telegram_core::model::StickerKind;

use crate::sticker_tgs::{RgbaFrame, TgsAnimation};
use crate::sticker_webm;

/// Teto de texturas de frame em cache (256px ≈ 256 KiB cada).
const MAX_TEXTURES: usize = 160;
/// Lado maior ao decodificar WebM/estático (sticker é 512; na UI
/// ele aparece com no máximo ~192pt, 256px cobre retina 1.33x).
const DECODE_SIZE: u32 = 256;

enum Loaded {
    Tgs(TgsAnimation),
    Frames { fps: f32, frames: Vec<RgbaFrame> },
}

impl Loaded {
    fn fps(&self) -> f32 {
        match self {
            Loaded::Tgs(tgs) => tgs.fps(),
            Loaded::Frames { fps, .. } => *fps,
        }
    }

    fn frame_count(&self) -> usize {
        match self {
            Loaded::Tgs(tgs) => (tgs.frame_count().round() as usize).max(1),
            Loaded::Frames { frames, .. } => frames.len().max(1),
        }
    }

    fn is_animated(&self) -> bool {
        self.frame_count() > 1 && self.fps() > 0.0
    }

    fn render(&self, frame: usize, size: u32) -> Result<RgbaFrame, String> {
        match self {
            Loaded::Tgs(tgs) => tgs.render(frame as f32, size),
            Loaded::Frames { frames, .. } => frames
                .get(frame % frames.len().max(1))
                .cloned()
                .ok_or_else(|| "sticker sem frames".to_string()),
        }
    }
}

enum State {
    /// Pedido de download já feito ao serviço; aguardando o arquivo.
    Loading,
    Ready(Loaded),
    Failed(String),
}

pub struct StickerPlayer {
    epoch: Instant,
    states: HashMap<String, State>,
    /// (sticker_id, frame, tamanho) → textura.
    textures: HashMap<(String, usize, u32), egui::TextureHandle>,
    lru: VecDeque<(String, usize, u32)>,
    /// Ids que a UI quer e ainda não pediu ao serviço.
    wanted: HashSet<String>,
}

impl Default for StickerPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl StickerPlayer {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            states: HashMap::new(),
            textures: HashMap::new(),
            lru: VecDeque::new(),
            wanted: HashSet::new(),
        }
    }

    /// Marca o sticker como desejado; retorna `true` se a UI deve
    /// pedir o arquivo ao serviço agora (uma vez por sticker).
    pub fn want(&mut self, sticker_id: &str) -> bool {
        if self.states.contains_key(sticker_id) {
            return false;
        }
        self.states.insert(sticker_id.to_string(), State::Loading);
        self.wanted.insert(sticker_id.to_string());
        true
    }

    /// Arquivo baixado pelo serviço: decodifica e fica pronto.
    pub fn load_file(&mut self, sticker_id: &str, path: &str, kind: StickerKind) {
        match std::fs::read(path) {
            Ok(bytes) => self.load_bytes(sticker_id, &bytes, kind),
            Err(e) => {
                self.states.insert(
                    sticker_id.to_string(),
                    State::Failed(format!("ler sticker: {e}")),
                );
            }
        }
    }

    /// Decodifica bytes crus (arquivo do cache ou fixture do demo).
    pub fn load_bytes(&mut self, sticker_id: &str, bytes: &[u8], kind: StickerKind) {
        let loaded = decode(bytes, kind);
        let state = match loaded {
            Ok(loaded) => State::Ready(loaded),
            Err(e) => State::Failed(e),
        };
        self.states.insert(sticker_id.to_string(), state);
        self.wanted.remove(sticker_id);
    }

    /// Erro de decodificação, se houve (p/ tooltip honesto).
    pub fn error(&self, sticker_id: &str) -> Option<&str> {
        match self.states.get(sticker_id) {
            Some(State::Failed(e)) => Some(e),
            _ => None,
        }
    }

    /// Textura do frame atual p/ desenhar com `display_px` de lado.
    /// Só chame com o widget visível: é aqui que o repaint do
    /// próximo frame é agendado (fora da tela = pausado).
    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        sticker_id: &str,
        display_px: f32,
    ) -> Option<egui::TextureHandle> {
        let Some(State::Ready(loaded)) = self.states.get(sticker_id) else {
            return None;
        };
        let fps = loaded.fps();
        let count = loaded.frame_count();
        let frame = if loaded.is_animated() {
            let elapsed = self.epoch.elapsed().as_secs_f32();
            ((elapsed * fps) as usize) % count
        } else {
            0
        };
        let size = size_bucket(display_px * ctx.pixels_per_point());
        let key = (sticker_id.to_string(), frame, size);
        if let Some(tex) = self.textures.get(&key) {
            let tex = tex.clone();
            self.touch(&key);
            if count > 1 && fps > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f32(1.0 / fps));
            }
            return Some(tex);
        }
        let rgba = match loaded.render(frame, size) {
            Ok(rgba) => rgba,
            Err(e) => {
                self.states.insert(sticker_id.to_string(), State::Failed(e));
                return None;
            }
        };
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width as usize, rgba.height as usize],
            &rgba.rgba,
        );
        let tex = ctx.load_texture(
            format!("sticker-{sticker_id}-{frame}-{size}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.textures.insert(key.clone(), tex.clone());
        self.touch(&key);
        self.evict();
        if count > 1 && fps > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f32(1.0 / fps));
        }
        Some(tex)
    }

    fn touch(&mut self, key: &(String, usize, u32)) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key.clone());
    }

    fn evict(&mut self) {
        while self.textures.len() > MAX_TEXTURES {
            let Some(old) = self.lru.pop_front() else {
                break;
            };
            self.textures.remove(&old);
        }
    }
}

/// Tamanhos de rasterização (potências que cobrem painel e bolha).
fn size_bucket(px: f32) -> u32 {
    match px {
        p if p <= 72.0 => 72,
        p if p <= 128.0 => 128,
        p if p <= 192.0 => 192,
        _ => 256,
    }
}

fn convert_frame(frame: sticker_webm::RgbaFrame) -> RgbaFrame {
    RgbaFrame {
        width: frame.width,
        height: frame.height,
        rgba: frame.rgba,
    }
}

fn decode(bytes: &[u8], kind: StickerKind) -> Result<Loaded, String> {
    match kind {
        StickerKind::AnimatedTgs => Ok(Loaded::Tgs(TgsAnimation::from_bytes(bytes)?)),
        StickerKind::VideoWebm => {
            let anim = sticker_webm::decode_webm(bytes, DECODE_SIZE)?;
            if anim.frames.is_empty() {
                return Err("WebM sem frames decodificáveis".into());
            }
            Ok(Loaded::Frames {
                fps: anim.fps,
                frames: anim.frames.into_iter().map(convert_frame).collect(),
            })
        }
        StickerKind::Static | StickerKind::Unknown => {
            // Unknown pode ser TGS/WebM disfarçado: tenta pelo conteúdo.
            if bytes.starts_with(&[0x1f, 0x8b]) {
                return Ok(Loaded::Tgs(TgsAnimation::from_bytes(bytes)?));
            }
            if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
                let anim = sticker_webm::decode_webm(bytes, DECODE_SIZE)?;
                return Ok(Loaded::Frames {
                    fps: anim.fps,
                    frames: anim.frames.into_iter().map(convert_frame).collect(),
                });
            }
            let img = image::load_from_memory(bytes)
                .map_err(|e| format!("sticker estático: {e}"))?
                .to_rgba8();
            let (w, h) = (img.width(), img.height());
            let img = if w.max(h) > DECODE_SIZE {
                image::imageops::resize(
                    &img,
                    DECODE_SIZE * w / w.max(h),
                    DECODE_SIZE * h / w.max(h),
                    image::imageops::FilterType::Triangle,
                )
            } else {
                img
            };
            Ok(Loaded::Frames {
                fps: 0.0,
                frames: vec![RgbaFrame {
                    width: img.width(),
                    height: img.height(),
                    rgba: img.into_raw(),
                }],
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEMO_TGS: &[u8] = include_bytes!("../assets/demo-sticker.tgs");
    const DEMO_WEBM: &[u8] = include_bytes!("../assets/demo-sticker.webm");

    #[test]
    fn demo_tgs_decodifica_e_anima() {
        let loaded = decode(DEMO_TGS, StickerKind::AnimatedTgs).expect("tgs demo");
        assert!(loaded.is_animated());
        assert!(loaded.frame_count() >= 60);
        let a = loaded.render(0, 128).expect("frame 0");
        let b = loaded.render(30, 128).expect("frame 30");
        assert_eq!((a.width, a.height), (128, 128));
        assert_ne!(a.rgba, b.rgba, "frames diferentes têm que diferir");
        // Canto transparente, centro com tinta em algum frame.
        assert_eq!(a.rgba[3], 0);
        let painted = b.rgba.chunks(4).filter(|px| px[3] > 200).count();
        assert!(painted > 500, "pouca tinta no frame: {painted}");
    }

    #[test]
    fn demo_webm_decodifica_com_alpha_e_anima() {
        let loaded = decode(DEMO_WEBM, StickerKind::VideoWebm).expect("webm demo");
        assert!(loaded.is_animated());
        assert!(
            loaded.frame_count() >= 30,
            "frames: {}",
            loaded.frame_count()
        );
        let a = loaded.render(0, 256).expect("frame 0");
        let b = loaded.render(15, 256).expect("frame 15");
        assert_ne!(a.rgba, b.rgba);
        let transparent = a.rgba.chunks(4).filter(|px| px[3] < 10).count();
        let opaque = a.rgba.chunks(4).filter(|px| px[3] > 200).count();
        assert!(transparent > 1000, "alpha perdido: {transparent}");
        assert!(opaque > 500, "sem desenho: {opaque}");
    }

    #[test]
    fn lixo_vira_erro_nao_panic() {
        assert!(decode(b"nada", StickerKind::AnimatedTgs).is_err());
        assert!(decode(b"nada", StickerKind::VideoWebm).is_err());
        assert!(decode(b"nada", StickerKind::Static).is_err());
    }
}

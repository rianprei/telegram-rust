//! Renderização inline de mídia das mensagens + viewer (wave 2B).
//!
//! Helpers egui p/ o `MediaInfo` do modelo v2 (`telegram-core`):
//! foto, vídeo, GIF, voz, áudio/música, documento, vídeo redondo,
//! álbum (grade agrupada) e o overlay de visualização em tela cheia.
//! Decoders são os que já existem na árvore, sem dep nova:
//! - imagem: crate `image` (png/jpeg/webp) → textura egui em cache LRU
//!   com teto de bytes ([`TextureCache`]);
//! - MP4/H.264+AAC: `telegram_miniapp::video::spawn_mp4_decode`
//!   (rusty_h264 + symphonia, o mesmo das histórias/`<video>`);
//! - voz/áudio: [`crate::voice`] (OGG-Opus próprio + symphonia).
//!
//! Contrato com a wave de integração (`main.rs`): guardar um
//! [`MediaUiState`] no app, chamar [`media_widget`] dentro da bolha
//! (ou [`album_widget`] p/ mensagens com o mesmo `grouped_id`),
//! [`viewer_overlay`] uma vez por frame no topo, e tratar o
//! [`MediaEvent`] devolvido (download/cancelar/abrir/encaminhar/…).
//! Arquivo local já baixado entra como `local_path`; sem ele, foto/
//! vídeo mostram a miniatura embutida (`MediaInfo::thumbnail`) e o
//! clique pede download via evento — nada é inventado.

// API pública p/ a wave de integração ligar no main.rs; até lá parte
// dela ainda não tem chamador (não é código morto p/ apagar).
#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use telegram_core::model::{MediaInfo, MediaKind, MessageItem};
use telegram_miniapp::video::{self, Mp4Msg};

use crate::icons::Icon;
use crate::theme::Palette;
use crate::voice::{self, AudioPlayer};

/// Lado máximo da mídia dentro da bolha (tdesktop usa ~430pt).
pub const MAX_BUBBLE_MEDIA: f32 = 430.0;
/// Teto padrão do cache de texturas de mídia (RGBA na GPU).
pub const TEXTURE_CACHE_CAP_BYTES: usize = 128 * 1024 * 1024;
/// Lado maior ao decodificar foto p/ bolha (viewer usa o dobro).
const DECODE_MAX_DIM: u32 = 1024;
const VIEWER_MAX_DIM: u32 = 2048;

// ---------------------------------------------------------------------
// Helpers puros
// ---------------------------------------------------------------------

/// Encaixa `w×h` dentro de `max_w×max_h` mantendo o aspecto. Dimensão
/// desconhecida (0) vira quadrado; resultado nunca é zero.
pub fn aspect_fit(w: f32, h: f32, max_w: f32, max_h: f32) -> Vec2 {
    let (w, h) = if w > 0.0 && h > 0.0 {
        (w, h)
    } else {
        (1.0, 1.0)
    };
    let scale = ((max_w / w).min(max_h / h)).clamp(0.01, 1.0);
    // Mídia pequena não estica além do natural, mas foto minúscula
    // ganha um piso legível (como o oficial faz com thumbs).
    let fitted = Vec2::new(w * scale, h * scale);
    if fitted.x < 100.0 && max_w >= 100.0 {
        let grow = (100.0 / fitted.x).min(max_h / fitted.y.max(1.0));
        return Vec2::new(fitted.x * grow, fitted.y * grow);
    }
    fitted
}

/// Tamanho da mídia na bolha a partir do `MediaInfo` (usa dimensões
/// reais, senão as da miniatura, senão 4:3).
pub fn bubble_media_size(media: &MediaInfo, max_width: f32) -> Vec2 {
    let w = media
        .width
        .or(media.thumb_width)
        .map(|v| v as f32)
        .unwrap_or(640.0);
    let h = media
        .height
        .or(media.thumb_height)
        .map(|v| v as f32)
        .unwrap_or(480.0);
    let cap = max_width.clamp(80.0, MAX_BUBBLE_MEDIA);
    // GIF tem o mesmo teto de foto/vídeo (430), sem teto próprio.
    let fitted = aspect_fit(w, h, cap, MAX_BUBBLE_MEDIA);
    // Aspecto extremo recorta na bolha (cover na pintura): retrato
    // mais alto que 1:2 vira 1:2, panorama mais largo que 2.5:1
    // vira 2.5:1 — como o oficial, que não mostra filete de foto.
    if fitted.y > fitted.x * 2.0 {
        Vec2::new(
            fitted.x.max(160.0).min(cap),
            fitted.x.max(160.0).min(cap) * 2.0,
        )
    } else if fitted.x > fitted.y * 2.5 {
        Vec2::new(fitted.x, fitted.x / 2.5)
    } else {
        fitted
    }
}

/// `1.5 KB`, `3.2 MB`… (base 1000, como o oficial).
pub fn format_file_size(bytes: i64) -> String {
    if bytes < 0 {
        return "—".to_string();
    }
    let b = bytes as f64;
    if b < 1000.0 {
        format!("{bytes} B")
    } else if b < 1_000_000.0 {
        format!("{:.1} KB", b / 1e3)
    } else if b < 1_000_000_000.0 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.2} GB", b / 1e9)
    }
}

/// Categoria visual do cartão de documento (ícone + cor do selo).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocIcon {
    Pdf,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Text,
    Spreadsheet,
    Presentation,
    Executable,
    Generic,
}

impl DocIcon {
    /// Selo curto desenhado no ícone (extensão normalizada).
    pub fn badge(self) -> &'static str {
        match self {
            DocIcon::Pdf => "PDF",
            DocIcon::Image => "IMG",
            DocIcon::Video => "VID",
            DocIcon::Audio => "AUD",
            DocIcon::Archive => "ZIP",
            DocIcon::Code => "</>",
            DocIcon::Text => "TXT",
            DocIcon::Spreadsheet => "XLS",
            DocIcon::Presentation => "PPT",
            DocIcon::Executable => "EXE",
            DocIcon::Generic => "FILE",
        }
    }
    pub fn color(self) -> Color32 {
        match self {
            DocIcon::Pdf => Color32::from_rgb(0xe5, 0x39, 0x35),
            DocIcon::Image => Color32::from_rgb(0x43, 0xa0, 0x47),
            DocIcon::Video => Color32::from_rgb(0x5e, 0x35, 0xb1),
            DocIcon::Audio => Color32::from_rgb(0xfb, 0x8c, 0x00),
            DocIcon::Archive => Color32::from_rgb(0x6d, 0x4c, 0x41),
            DocIcon::Code => Color32::from_rgb(0x1e, 0x88, 0xe5),
            DocIcon::Text => Color32::from_rgb(0x54, 0x6e, 0x7a),
            DocIcon::Spreadsheet => Color32::from_rgb(0x2e, 0x7d, 0x32),
            DocIcon::Presentation => Color32::from_rgb(0xef, 0x6c, 0x00),
            DocIcon::Executable => Color32::from_rgb(0x37, 0x47, 0x4f),
            DocIcon::Generic => Color32::from_rgb(0x78, 0x90, 0x9c),
        }
    }
}

/// Ícone do documento pelo MIME e/ou extensão do nome.
pub fn mime_icon(mime: Option<&str>, file_name: Option<&str>) -> DocIcon {
    let ext = file_name
        .and_then(|n| n.rsplit('.').next())
        .filter(|e| e.len() <= 5 && !e.contains('/'))
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = mime.unwrap_or("").to_ascii_lowercase();
    if mime == "application/pdf" || ext == "pdf" {
        DocIcon::Pdf
    } else if mime.starts_with("image/")
        || matches!(
            ext.as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "svg"
        )
    {
        DocIcon::Image
    } else if mime.starts_with("video/")
        || matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "webm" | "avi")
    {
        DocIcon::Video
    } else if mime.starts_with("audio/")
        || matches!(
            ext.as_str(),
            "mp3" | "ogg" | "opus" | "flac" | "wav" | "m4a"
        )
    {
        DocIcon::Audio
    } else if matches!(
        ext.as_str(),
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2"
    ) || mime.contains("zip")
        || mime.contains("compressed")
    {
        DocIcon::Archive
    } else if matches!(
        ext.as_str(),
        "rs" | "py"
            | "js"
            | "ts"
            | "c"
            | "cpp"
            | "h"
            | "java"
            | "go"
            | "json"
            | "toml"
            | "html"
            | "css"
            | "sh"
    ) {
        DocIcon::Code
    } else if matches!(ext.as_str(), "xls" | "xlsx" | "csv" | "ods") || mime.contains("spreadsheet")
    {
        DocIcon::Spreadsheet
    } else if matches!(ext.as_str(), "ppt" | "pptx" | "odp") || mime.contains("presentation") {
        DocIcon::Presentation
    } else if matches!(
        ext.as_str(),
        "exe" | "apk" | "dmg" | "deb" | "msi" | "appimage"
    ) {
        DocIcon::Executable
    } else if mime.starts_with("text/")
        || matches!(
            ext.as_str(),
            "txt" | "md" | "doc" | "docx" | "odt" | "rtf" | "log"
        )
    {
        DocIcon::Text
    } else {
        DocIcon::Generic
    }
}

/// Chave estável de uma mídia (cache/downloads/player): document/photo
/// id quando há, senão `chat:msg`.
pub fn media_key(chat_id: &str, msg: &MessageItem) -> String {
    if let Some(media) = &msg.media {
        if let Some(id) = media.document_id {
            return format!("doc:{id}");
        }
        if let Some(id) = media.photo_id {
            return format!("photo:{id}");
        }
    }
    format!("{chat_id}:{}", msg.id)
}

/// Layout de álbum (mosaico): devolve retângulos `(x, y, w, h)` em
/// coordenadas locais p/ `count` itens numa largura `max_w`, com
/// `gap` entre células. Padrões por quantidade (2 lado a lado,
/// 3 = 1 grande + 2, 4 = grade, 5+ = linhas de 2/3 alternadas).
pub fn album_layout(count: usize, max_w: f32, gap: f32) -> Vec<(f32, f32, f32, f32)> {
    if count == 0 || max_w <= 0.0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![(0.0, 0.0, max_w, max_w * 0.75)];
    }
    if count == 3 {
        let big_w = (max_w - gap) * 0.62;
        let small_w = max_w - gap - big_w;
        let total_h = big_w * 0.9;
        let small_h = (total_h - gap) / 2.0;
        return vec![
            (0.0, 0.0, big_w, total_h),
            (big_w + gap, 0.0, small_w, small_h),
            (big_w + gap, small_h + gap, small_w, small_h),
        ];
    }
    // Linhas: reparte em linhas de 2 e 3 (4=2+2, 5=2+3, 6=3+3,
    // 7=2+2+3, 8=3+3+2, 9=3+3+3, 10=3+3+2+2).
    let mut rows: Vec<usize> = Vec::new();
    let mut rest = count;
    while rest > 0 {
        let take = match rest {
            1 => 1,
            2 | 4 => 2,
            _ => 3,
        };
        rows.push(take);
        rest -= take;
    }
    let mut rects = Vec::with_capacity(count);
    let mut y = 0.0f32;
    for &cols in &rows {
        let cell_w = (max_w - gap * (cols as f32 - 1.0)) / cols as f32;
        let cell_h = if cols == 1 { cell_w * 0.6 } else { cell_w };
        for col in 0..cols {
            rects.push((col as f32 * (cell_w + gap), y, cell_w, cell_h));
        }
        y += cell_h + gap;
    }
    rects
}

/// Altura total de um layout de álbum.
pub fn album_height(rects: &[(f32, f32, f32, f32)]) -> f32 {
    rects.iter().map(|r| r.1 + r.3).fold(0.0, f32::max)
}

/// Aspectos (w/h) dos itens de um álbum, clampados p/ o mosaico
/// não virar filete (0.5..=2.0, como o recorte do oficial).
pub fn album_aspects(items: &[(String, MediaInfo, Option<PathBuf>)]) -> Vec<f32> {
    items
        .iter()
        .map(|(_, m, _)| {
            let w = m.width.or(m.thumb_width).unwrap_or(4) as f32;
            let h = m.height.or(m.thumb_height).unwrap_or(3) as f32;
            (w / h.max(1.0)).clamp(0.5, 2.0)
        })
        .collect()
}

/// Layout de álbum justificado pelos aspectos reais: linhas de
/// 2/3 (3 = 1 grande + 2 empilhadas quando a 1ª é retrato, senão
/// linha de 3), cada linha com altura única derivada dos
/// aspectos, gap 2. É o mosaico do oficial — célula quadrada
/// fixa recortava foto paisagem/retrato sem necessidade.
pub fn album_layout_aspects(aspects: &[f32], max_w: f32, gap: f32) -> Vec<(f32, f32, f32, f32)> {
    let count = aspects.len();
    if count == 0 || max_w <= 0.0 {
        return Vec::new();
    }
    if count == 1 {
        let h = (max_w / aspects[0]).clamp(80.0, MAX_BUBBLE_MEDIA);
        return vec![(0.0, 0.0, max_w, h)];
    }
    if count == 3 && aspects[0] < 1.0 {
        // 1 retrato grande à esquerda + 2 empilhadas à direita.
        let total_h = (max_w * 0.72).clamp(160.0, 360.0);
        let big_w = (total_h * aspects[0]).min(max_w * 0.62);
        let small_w = max_w - gap - big_w;
        let small_h = (total_h - gap) / 2.0;
        return vec![
            (0.0, 0.0, big_w, total_h),
            (big_w + gap, 0.0, small_w, small_h),
            (big_w + gap, small_h + gap, small_w, small_h),
        ];
    }
    let mut rows: Vec<usize> = Vec::new();
    let mut rest = count;
    while rest > 0 {
        let take = match rest {
            1 => 1,
            2 | 4 => 2,
            _ => 3,
        };
        rows.push(take);
        rest -= take;
    }
    let mut rects = Vec::with_capacity(count);
    let mut y = 0.0f32;
    let mut idx = 0usize;
    for &cols in &rows {
        let row_aspects = &aspects[idx..idx + cols];
        let sum: f32 = row_aspects.iter().sum();
        let avail_w = max_w - gap * (cols as f32 - 1.0);
        // Altura justificada, com teto/piso p/ linha não explodir.
        let row_h = (avail_w / sum.max(0.1)).clamp(70.0, 320.0);
        let mut x = 0.0f32;
        for (j, &aspect) in row_aspects.iter().enumerate() {
            let w = if j + 1 == cols {
                max_w - x
            } else {
                (row_h * aspect).min(max_w - x)
            };
            rects.push((x, y, w, row_h));
            x += w + gap;
        }
        y += row_h + gap;
        idx += cols;
    }
    rects
}

/// Nome de arquivo seguro p/ salvar (sem path traversal, sem
/// caracteres de controle; vazio vira `arquivo`).
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "arquivo".to_string()
    } else {
        trimmed.chars().take(180).collect()
    }
}

/// Caminho de destino sem sobrescrever: `nome (1).ext`, `(2)`…
pub fn unique_save_path(dir: &Path, file_name: &str) -> PathBuf {
    let safe = sanitize_file_name(file_name);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (safe.clone(), String::new()),
    };
    for n in 1..1000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(safe)
}

// ---------------------------------------------------------------------
// Cache de texturas (LRU com teto de bytes)
// ---------------------------------------------------------------------

struct TextureEntry {
    handle: egui::TextureHandle,
    bytes: usize,
    last_used: u64,
}

/// Cache LRU de texturas de mídia com teto de bytes RGBA. Evicta a
/// menos usada recentemente até caber; a textura recém-inserida nunca
/// é evictada na própria inserção (foto maior que o teto fica sozinha).
pub struct TextureCache {
    entries: HashMap<String, TextureEntry>,
    cap_bytes: usize,
    used_bytes: usize,
    tick: u64,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self::new(TEXTURE_CACHE_CAP_BYTES)
    }
}

impl TextureCache {
    pub fn new(cap_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            cap_bytes,
            used_bytes: 0,
            tick: 0,
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Busca e marca como usada agora.
    pub fn get(&mut self, key: &str) -> Option<egui::TextureHandle> {
        self.tick += 1;
        let tick = self.tick;
        self.entries.get_mut(key).map(|e| {
            e.last_used = tick;
            e.handle.clone()
        })
    }

    /// Insere (ou substitui) uma textura já criada.
    pub fn insert(&mut self, key: &str, handle: egui::TextureHandle, bytes: usize) {
        self.tick += 1;
        if let Some(old) = self.entries.remove(key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
        self.entries.insert(
            key.to_string(),
            TextureEntry {
                handle,
                bytes,
                last_used: self.tick,
            },
        );
        self.used_bytes += bytes;
        self.evict_except(key);
    }

    fn evict_except(&mut self, keep: &str) {
        while self.used_bytes > self.cap_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != keep)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            match victim {
                Some(key) => {
                    if let Some(entry) = self.entries.remove(&key) {
                        self.used_bytes = self.used_bytes.saturating_sub(entry.bytes);
                    }
                }
                None => break,
            }
        }
    }

    /// Decodifica bytes de imagem (jpeg/png/webp) reduzindo p/
    /// `max_dim` e cacheia. `blurred` decodifica minúsculo (24px) —
    /// ao ampliar com filtro linear vira o borrão do spoiler.
    pub fn image_from_bytes(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        bytes: &[u8],
        max_dim: u32,
        blurred: bool,
    ) -> Option<egui::TextureHandle> {
        if let Some(hit) = self.get(key) {
            return Some(hit);
        }
        let img = image::load_from_memory(bytes).ok()?;
        let limit = if blurred { 24 } else { max_dim };
        let img = if img.width() > limit || img.height() > limit {
            img.thumbnail(limit, limit)
        } else {
            img
        };
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let byte_count = size[0] * size[1] * 4;
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        let handle = ctx.load_texture(key, color, egui::TextureOptions::LINEAR);
        self.insert(key, handle.clone(), byte_count);
        Some(handle)
    }

    /// Textura a partir de RGBA cru (frame de vídeo/poster).
    pub fn image_from_rgba(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Option<egui::TextureHandle> {
        if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
            return None;
        }
        let size = [width as usize, height as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
        let handle = ctx.load_texture(key, color, egui::TextureOptions::LINEAR);
        self.insert(key, handle.clone(), size[0] * size[1] * 4);
        Some(handle)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }
}

// ---------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadState {
    NotDownloaded,
    Downloading { done: i64, total: Option<i64> },
    Paused { done: i64, total: Option<i64> },
    Done { path: PathBuf },
    Failed(String),
}

impl DownloadState {
    /// Fração 0..=1 quando o total é conhecido.
    pub fn fraction(&self) -> Option<f32> {
        match self {
            DownloadState::Downloading { done, total } | DownloadState::Paused { done, total } => {
                total
                    .filter(|t| *t > 0)
                    .map(|t| (*done as f32 / t as f32).clamp(0.0, 1.0))
            }
            DownloadState::Done { .. } => Some(1.0),
            _ => None,
        }
    }
    pub fn is_active(&self) -> bool {
        matches!(self, DownloadState::Downloading { .. })
    }
}

#[derive(Clone, Debug)]
pub struct DownloadEntry {
    pub state: DownloadState,
    pub file_name: String,
    /// Destino escolhido (pasta de downloads + nome único).
    pub save_path: PathBuf,
}

/// Estado dos downloads de mídia (quem baixa de fato é o serviço/core;
/// aqui fica o estado p/ UI: progresso, cancelar, abrir, salvar em).
#[derive(Default)]
pub struct DownloadManager {
    entries: HashMap<String, DownloadEntry>,
    pub download_dir: PathBuf,
}

impl DownloadManager {
    pub fn new(download_dir: PathBuf) -> Self {
        Self {
            entries: HashMap::new(),
            download_dir,
        }
    }

    pub fn state(&self, key: &str) -> DownloadState {
        self.entries
            .get(key)
            .map(|e| e.state.clone())
            .unwrap_or(DownloadState::NotDownloaded)
    }

    pub fn entry(&self, key: &str) -> Option<&DownloadEntry> {
        self.entries.get(key)
    }

    /// Registra o início; devolve o caminho onde salvar.
    pub fn start(&mut self, key: &str, file_name: &str, total: Option<i64>) -> PathBuf {
        let save_path = unique_save_path(&self.download_dir, file_name);
        self.entries.insert(
            key.to_string(),
            DownloadEntry {
                state: DownloadState::Downloading { done: 0, total },
                file_name: sanitize_file_name(file_name),
                save_path: save_path.clone(),
            },
        );
        save_path
    }

    pub fn progress(&mut self, key: &str, done: i64, total: Option<i64>) {
        if let Some(entry) = self.entries.get_mut(key) {
            if entry.state.is_active() {
                entry.state = DownloadState::Downloading { done, total };
            }
        }
    }

    pub fn pause(&mut self, key: &str) {
        if let Some(entry) = self.entries.get_mut(key) {
            if let DownloadState::Downloading { done, total } = entry.state {
                entry.state = DownloadState::Paused { done, total };
            }
        }
    }

    pub fn resume(&mut self, key: &str) {
        if let Some(entry) = self.entries.get_mut(key) {
            if let DownloadState::Paused { done, total } = entry.state {
                entry.state = DownloadState::Downloading { done, total };
            }
        }
    }

    /// Cancelar volta a "não baixado" (o chamador apaga o parcial).
    pub fn cancel(&mut self, key: &str) {
        self.entries.remove(key);
    }

    pub fn complete(&mut self, key: &str, path: PathBuf) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.save_path = path.clone();
            entry.state = DownloadState::Done { path };
        } else {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.entries.insert(
                key.to_string(),
                DownloadEntry {
                    state: DownloadState::Done { path: path.clone() },
                    file_name,
                    save_path: path,
                },
            );
        }
    }

    pub fn fail(&mut self, key: &str, error: String) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.state = DownloadState::Failed(error);
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.state.is_active())
            .count()
    }
}

/// Abre o arquivo no app padrão do SO. Android: sem intent aqui —
/// erro honesto p/ a wave de integração ligar o `ACTION_VIEW`.
pub fn open_file(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = path;
        Err("abrir arquivo no Android depende do intent da integração".to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("xdg-open: {e}"))
    }
}

// ---------------------------------------------------------------------
// Eventos p/ a integração
// ---------------------------------------------------------------------

/// O que o usuário fez num widget de mídia (a integração executa).
#[derive(Clone, Debug, PartialEq)]
pub enum MediaEvent {
    None,
    /// Abrir o viewer nesta mídia (índice dentro do álbum/conversa).
    OpenViewer {
        key: String,
    },
    /// Baixar o arquivo completo desta mídia.
    Download {
        key: String,
    },
    CancelDownload {
        key: String,
    },
    PauseDownload {
        key: String,
    },
    ResumeDownload {
        key: String,
    },
    /// Abrir o arquivo local no app padrão.
    OpenFile {
        path: PathBuf,
    },
    /// Salvar como… (a integração abre o seletor de destino).
    SaveAs {
        key: String,
    },
    Forward {
        key: String,
    },
    Delete {
        key: String,
    },
    /// Pedir transcrição da voz (API Premium ou local — hook).
    Transcribe {
        key: String,
    },
    /// Spoiler revelado localmente (só p/ a integração saber).
    SpoilerRevealed {
        key: String,
    },
}

/// Estado da transcrição de uma voz (`messages.transcribeAudio`
/// via core): pedida, parcial do servidor, pronta ou falha
/// honesta (ex.: sem Premium).
#[derive(Clone, Debug, PartialEq)]
pub enum TranscriptionState {
    Idle,
    Loading,
    /// Texto parcial enquanto o servidor ainda processa.
    Partial(String),
    Done(String),
    Failed(String),
}

// ---------------------------------------------------------------------
// Player de vídeo inline (MP4/H.264+AAC via miniapp::video)
// ---------------------------------------------------------------------

/// Player MP4 inline: decode em thread (`spawn_mp4_decode`, canal com
/// backpressure), frames viram textura ao vencer o PTS, áudio mono
/// 48 kHz vai p/ o ring do callmedia (mesmo caminho das histórias).
/// Seek = reinicia o decode e descarta até o PTS (o decoder atual não
/// expõe seek por keyframe — honesto e suficiente p/ clipes).
/// GIF usa o mesmo player com `looping=true, muted=true`.
pub struct InlineVideoPlayer {
    rx: Option<Receiver<Mp4Msg>>,
    path: PathBuf,
    pub playing: bool,
    pub looping: bool,
    pub muted: bool,
    pub volume: f32,
    pub speed: f32,
    duration: f64,
    /// Relógio: posição ancorada + instante da âncora.
    anchor_pos: f64,
    anchor_at: Option<Instant>,
    /// Frames já decodificados aguardando o PTS (fila curta).
    pending: VecDeque<(f64, video::VideoFrame)>,
    current: Option<egui::TextureHandle>,
    current_pts: f64,
    audio_buf: Vec<f32>,
    audio_buf_pts: f64,
    audio_fed: usize,
    audio_out: Option<telegram_callmedia::audio_cpal::CpalPlayback>,
    audio_tried: bool,
    pub error: Option<String>,
    pub finished: bool,
    decode_done: bool,
    /// Descarta frames/áudio com PTS menor que isto (seek).
    skip_until: f64,
}

impl InlineVideoPlayer {
    pub fn new(path: PathBuf) -> Self {
        Self {
            rx: None,
            path,
            playing: false,
            looping: false,
            muted: false,
            volume: 1.0,
            speed: 1.0,
            duration: 0.0,
            anchor_pos: 0.0,
            anchor_at: None,
            pending: VecDeque::new(),
            current: None,
            current_pts: -1.0,
            audio_buf: Vec::new(),
            audio_buf_pts: 0.0,
            audio_fed: 0,
            audio_out: None,
            audio_tried: false,
            error: None,
            finished: false,
            decode_done: false,
            skip_until: 0.0,
        }
    }

    pub fn duration_secs(&self) -> f64 {
        self.duration
    }

    pub fn position_secs(&self) -> f64 {
        let pos = match (self.playing, self.anchor_at) {
            (true, Some(at)) => {
                self.anchor_pos + at.elapsed().as_secs_f64() * f64::from(self.speed)
            }
            _ => self.anchor_pos,
        };
        if self.duration > 0.0 {
            pos.clamp(0.0, self.duration)
        } else {
            pos.max(0.0)
        }
    }

    fn spawn(&mut self, from_secs: f64) {
        self.rx = Some(video::spawn_mp4_decode(
            self.path.to_string_lossy().into_owned(),
            854,
        ));
        self.pending.clear();
        self.audio_buf.clear();
        self.audio_fed = 0;
        self.audio_buf_pts = from_secs;
        self.skip_until = from_secs;
        self.decode_done = false;
        self.finished = false;
        self.error = None;
    }

    pub fn play(&mut self) {
        if self.finished {
            self.seek(0.0);
        }
        if self.rx.is_none() && !self.decode_done {
            self.spawn(self.anchor_pos);
        }
        self.anchor_at = Some(Instant::now());
        self.playing = true;
    }

    pub fn pause(&mut self) {
        self.anchor_pos = self.position_secs();
        self.anchor_at = None;
        self.playing = false;
        self.drain_audio();
    }

    pub fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Seek absoluto: reinicia o decode descartando até o PTS.
    pub fn seek(&mut self, secs: f64) {
        let target = if self.duration > 0.0 {
            secs.clamp(0.0, self.duration)
        } else {
            secs.max(0.0)
        };
        self.anchor_pos = target;
        self.current_pts = -1.0;
        self.drain_audio();
        self.spawn(target);
        if self.playing {
            self.anchor_at = Some(Instant::now());
        }
    }

    pub fn set_speed(&mut self, speed: f32) {
        self.anchor_pos = self.position_secs();
        self.speed = speed.clamp(0.25, 2.0);
        self.drain_audio();
        // Áudio já bufferizado continua válido; só o relógio muda e o
        // feed reamostra pela velocidade.
        self.audio_fed = self.audio_fed.min(self.audio_buf.len());
        if self.playing {
            self.anchor_at = Some(Instant::now());
        }
    }

    fn drain_audio(&mut self) {
        if let Some(out) = &self.audio_out {
            let mut scratch = [0.0f32; 8192];
            let mut drained = 0usize;
            loop {
                let n = out.ring.pop_into(&mut scratch);
                drained += n;
                if n < scratch.len() {
                    break;
                }
            }
            self.audio_fed = self.audio_fed.saturating_sub(drained);
        }
    }

    /// Avança decode/relógio/áudio. Devolve `true` se quer repaint.
    pub fn poll(&mut self, ctx: &egui::Context, cache: &mut TextureCache, key: &str) -> bool {
        // Drena o canal sem bloquear (backpressure segura a thread).
        if let Some(rx) = &self.rx {
            for _ in 0..64 {
                match rx.try_recv() {
                    Ok(Mp4Msg::Header(header)) => {
                        self.duration = header.duration_secs;
                    }
                    Ok(Mp4Msg::AudioNote(note)) => {
                        self.error = Some(note);
                    }
                    Ok(Mp4Msg::Audio { pts_secs, mono48 }) => {
                        if pts_secs + mono48.len() as f64 / 48_000.0 >= self.skip_until {
                            if self.audio_buf.is_empty() {
                                self.audio_buf_pts = pts_secs;
                                self.audio_fed = 0;
                            }
                            self.audio_buf.extend(mono48);
                        }
                    }
                    Ok(Mp4Msg::Frame { pts_secs, frame }) => {
                        if pts_secs >= self.skip_until - 0.05 {
                            self.pending.push_back((pts_secs, frame));
                        }
                    }
                    Ok(Mp4Msg::Done) => {
                        self.decode_done = true;
                    }
                    Ok(Mp4Msg::Error(e)) => {
                        self.error = Some(e);
                        self.decode_done = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.decode_done = true;
                        break;
                    }
                }
            }
            if self.decode_done {
                self.rx = None;
            }
        }

        if !self.playing {
            // Pausado: mostra o primeiro frame disponível (poster real).
            if self.current.is_none() {
                if let Some((pts, frame)) = self.pending.pop_front() {
                    self.current_pts = pts;
                    self.current = cache.image_from_rgba(
                        ctx,
                        &format!("{key}:frame"),
                        frame.width,
                        frame.height,
                        &frame.rgba,
                    );
                }
            }
            return false;
        }

        let pos = self.position_secs();
        // Frame devido: o último com PTS <= posição.
        let mut due: Option<(f64, video::VideoFrame)> = None;
        while let Some((pts, _)) = self.pending.front() {
            if *pts <= pos + 0.02 {
                due = self.pending.pop_front();
            } else {
                break;
            }
        }
        if let Some((pts, frame)) = due {
            if (pts - self.current_pts).abs() > f64::EPSILON {
                self.current_pts = pts;
                self.current = cache.image_from_rgba(
                    ctx,
                    &format!("{key}:frame"),
                    frame.width,
                    frame.height,
                    &frame.rgba,
                );
            }
        }
        self.feed_audio(pos);

        let ended = self.decode_done
            && self.pending.is_empty()
            && self.duration > 0.0
            && pos >= self.duration - 0.05;
        if ended {
            if self.looping {
                self.seek(0.0);
            } else {
                self.playing = false;
                self.finished = true;
                self.anchor_pos = self.duration;
                self.anchor_at = None;
                return false;
            }
        }
        ctx.request_repaint();
        true
    }

    fn feed_audio(&mut self, pos: f64) {
        if self.muted {
            return;
        }
        if !self.audio_tried {
            self.audio_tried = true;
            match telegram_callmedia::audio_cpal::start_playback() {
                Ok(pb) => self.audio_out = Some(pb),
                Err(e) => {
                    self.error = Some(format!("sem saída de áudio ({e}); vídeo sem som"));
                }
            }
        }
        let Some(out) = &self.audio_out else {
            return;
        };
        const RATE: f64 = 48_000.0;
        // Áudio muito atrás do relógio: pula p/ sincronizar.
        let next_pts = self.audio_buf_pts + self.audio_fed as f64 / RATE;
        if next_pts < pos - 0.35 && self.audio_fed < self.audio_buf.len() {
            let skip =
                (((pos - next_pts) * RATE) as usize).min(self.audio_buf.len() - self.audio_fed);
            self.audio_fed += skip;
        }
        let target = pos + 0.18 * f64::from(self.speed);
        let target_idx =
            (((target - self.audio_buf_pts) * RATE) as usize).min(self.audio_buf.len());
        if self.audio_fed < target_idx {
            let src = &self.audio_buf[self.audio_fed..target_idx];
            let gain = self.volume;
            let chunk: Vec<f32> = if (self.speed - 1.0).abs() < 0.01 {
                src.iter().map(|s| s * gain).collect()
            } else {
                let step = f64::from(self.speed);
                let n = (src.len() as f64 / step) as usize;
                (0..n)
                    .map(|i| {
                        let idx = (i as f64 * step) as usize;
                        src.get(idx).copied().unwrap_or(0.0) * gain
                    })
                    .collect()
            };
            out.ring.push(&chunk);
            self.audio_fed = target_idx;
        }
        // Evicta o já tocado (mantém 2 s p/ pausa/seek curto).
        let keep_from = pos - 2.0;
        if self.audio_buf_pts < keep_from {
            let evict = (((keep_from - self.audio_buf_pts) * RATE) as usize).min(self.audio_fed);
            if evict > 0 {
                self.audio_buf.drain(..evict);
                self.audio_buf_pts += evict as f64 / RATE;
                self.audio_fed -= evict;
            }
        }
    }

    /// Textura do frame atual (poster quando pausado no início).
    pub fn texture(&self) -> Option<egui::TextureHandle> {
        self.current.clone()
    }
}

// ---------------------------------------------------------------------
// Estado compartilhado da UI de mídia
// ---------------------------------------------------------------------

/// Item do viewer (foto/vídeo de um álbum ou da conversa).
#[derive(Clone, Debug)]
pub struct ViewerItem {
    pub key: String,
    pub media: MediaInfo,
    pub caption: String,
    pub local_path: Option<PathBuf>,
}

/// Estado do overlay de visualização.
pub struct ViewerState {
    pub items: Vec<ViewerItem>,
    pub index: usize,
    pub zoom: f32,
    pub pan: Vec2,
    pub fullscreen: bool,
    /// Espelhar foto/vídeo (atalhos oficiais H/V).
    pub flip_h: bool,
    pub flip_v: bool,
}

impl ViewerState {
    pub fn new(items: Vec<ViewerItem>, index: usize) -> Self {
        let index = index.min(items.len().saturating_sub(1));
        Self {
            items,
            index,
            zoom: 1.0,
            pan: Vec2::ZERO,
            fullscreen: false,
            flip_h: false,
            flip_v: false,
        }
    }
    pub fn current(&self) -> Option<&ViewerItem> {
        self.items.get(self.index)
    }
    pub fn next(&mut self) {
        if self.index + 1 < self.items.len() {
            self.index += 1;
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
            self.flip_h = false;
            self.flip_v = false;
        }
    }
    pub fn prev(&mut self) {
        if self.index > 0 {
            self.index -= 1;
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
            self.flip_h = false;
            self.flip_v = false;
        }
    }
}

/// Tudo que a UI de mídia guarda entre frames. Um por app.
pub struct MediaUiState {
    pub textures: TextureCache,
    pub downloads: DownloadManager,
    /// Spoilers já revelados (chaves).
    pub revealed_spoilers: HashSet<String>,
    /// Players de vídeo/GIF inline por chave.
    pub video_players: HashMap<String, InlineVideoPlayer>,
    /// Player único de voz/áudio + chave que está tocando.
    pub audio_player: AudioPlayer,
    pub audio_key: Option<String>,
    /// Transcrições pedidas/prontas por chave.
    pub transcriptions: HashMap<String, TranscriptionState>,
    pub viewer: Option<ViewerState>,
}

impl Default for MediaUiState {
    fn default() -> Self {
        Self::new(PathBuf::from("Downloads"))
    }
}

impl MediaUiState {
    pub fn new(download_dir: PathBuf) -> Self {
        Self {
            textures: TextureCache::default(),
            downloads: DownloadManager::new(download_dir),
            revealed_spoilers: HashSet::new(),
            video_players: HashMap::new(),
            audio_player: AudioPlayer::new(),
            audio_key: None,
            transcriptions: HashMap::new(),
            viewer: None,
        }
    }

    /// Abre o viewer (a integração monta os itens do álbum/conversa).
    pub fn open_viewer(&mut self, items: Vec<ViewerItem>, index: usize) {
        if !items.is_empty() {
            self.viewer = Some(ViewerState::new(items, index));
        }
    }

    pub fn close_viewer(&mut self) {
        self.viewer = None;
    }

    /// Entrega o estado de transcrição que o core obteve.
    /// Estado novo limpa o erro antigo da mesma chave.
    pub fn set_transcription(&mut self, key: &str, state: TranscriptionState) {
        self.transcriptions.remove(&format!("{key}:error"));
        self.transcriptions.insert(key.to_string(), state);
    }
}

// ---------------------------------------------------------------------
// Pintura (cantos arredondados / círculo com textura)
// ---------------------------------------------------------------------

/// Pinta imagem recortada num retângulo com raio por canto
/// (mídia bleed na bolha: superiores 6, inferiores conforme
/// legenda/cauda). Leque de triângulos com UV linear.
pub fn paint_rounded_image(
    painter: &egui::Painter,
    rect: Rect,
    radius: CornerRadius,
    texture: egui::TextureId,
    tint: Color32,
) {
    paint_rounded_image_cover(painter, rect, radius, texture, tint, rect.size())
}

/// Como [`paint_rounded_image`], mas cover-crop pelo aspecto real
/// da textura: célula de álbum/foto extrema recorta no centro em
/// vez de esticar (sol oval era o sintoma).
pub fn paint_rounded_image_cover(
    painter: &egui::Painter,
    rect: Rect,
    radius: CornerRadius,
    texture: egui::TextureId,
    tint: Color32,
    tex_size: Vec2,
) {
    let clamp_r = |r: u8| {
        f32::from(r)
            .min(rect.width() / 2.0)
            .min(rect.height() / 2.0)
            .max(0.0)
    };
    // (centro do arco, ângulo inicial, raio) por canto, em ordem.
    let corners = [
        (
            Pos2::new(
                rect.max.x - clamp_r(radius.ne),
                rect.min.y + clamp_r(radius.ne),
            ),
            -90.0f32,
            clamp_r(radius.ne),
        ),
        (
            Pos2::new(
                rect.max.x - clamp_r(radius.se),
                rect.max.y - clamp_r(radius.se),
            ),
            0.0,
            clamp_r(radius.se),
        ),
        (
            Pos2::new(
                rect.min.x + clamp_r(radius.sw),
                rect.max.y - clamp_r(radius.sw),
            ),
            90.0,
            clamp_r(radius.sw),
        ),
        (
            Pos2::new(
                rect.min.x + clamp_r(radius.nw),
                rect.min.y + clamp_r(radius.nw),
            ),
            180.0,
            clamp_r(radius.nw),
        ),
    ];
    let mut perimeter: Vec<Pos2> = Vec::new();
    for (center, start_deg, r) in corners {
        if r <= 0.0 {
            perimeter.push(Pos2::new(
                if start_deg == -90.0 || start_deg == 0.0 {
                    rect.max.x
                } else {
                    rect.min.x
                },
                if start_deg == -90.0 || start_deg == 180.0 {
                    rect.min.y
                } else {
                    rect.max.y
                },
            ));
            continue;
        }
        for step in 0..=6 {
            let ang = (start_deg + step as f32 * 15.0).to_radians();
            perimeter.push(Pos2::new(
                center.x + r * ang.cos(),
                center.y + r * ang.sin(),
            ));
        }
    }
    // UV cover: retângulo da textura inteira, centrado e maior
    // que a célula no eixo que sobra.
    let tex_aspect = (tex_size.x / tex_size.y.max(1.0)).max(0.05);
    let rect_aspect = rect.width() / rect.height().max(1.0);
    let uv_size = if tex_aspect > rect_aspect {
        Vec2::new(rect.height() * tex_aspect, rect.height())
    } else {
        Vec2::new(rect.width(), rect.width() / tex_aspect)
    };
    let uv_rect = Rect::from_center_size(rect.center(), uv_size);
    paint_fan(painter, uv_rect, rect.center(), &perimeter, texture, tint);
}

/// Pinta imagem recortada em círculo (vídeo redondo/avatar).
pub fn paint_circle_image(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    texture: egui::TextureId,
    tint: Color32,
    tex_size: Vec2,
) {
    // Cover: UV recortado no centro, sem esticar o aspecto.
    let aspect = (tex_size.x / tex_size.y.max(1.0)).max(0.05);
    let uv_size = if aspect >= 1.0 {
        Vec2::new(radius * 2.0 * aspect, radius * 2.0)
    } else {
        Vec2::new(radius * 2.0, radius * 2.0 / aspect)
    };
    let rect = Rect::from_center_size(center, uv_size);
    let perimeter: Vec<Pos2> = (0..48)
        .map(|i| {
            let ang = i as f32 / 48.0 * std::f32::consts::TAU;
            Pos2::new(center.x + radius * ang.cos(), center.y + radius * ang.sin())
        })
        .collect();
    paint_fan(painter, rect, center, &perimeter, texture, tint);
}

fn paint_fan(
    painter: &egui::Painter,
    uv_rect: Rect,
    center: Pos2,
    perimeter: &[Pos2],
    texture: egui::TextureId,
    tint: Color32,
) {
    if perimeter.len() < 3 || uv_rect.width() <= 0.0 || uv_rect.height() <= 0.0 {
        return;
    }
    let uv = |p: Pos2| {
        egui::pos2(
            (p.x - uv_rect.min.x) / uv_rect.width(),
            (p.y - uv_rect.min.y) / uv_rect.height(),
        )
    };
    let mut mesh = egui::Mesh::with_texture(texture);
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: uv(center),
        color: tint,
    });
    for p in perimeter {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *p,
            uv: uv(*p),
            color: tint,
        });
    }
    let n = perimeter.len() as u32;
    for i in 0..n {
        let a = 1 + i;
        let b = 1 + (i + 1) % n;
        mesh.add_triangle(0, a, b);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Selo de duração (canto inferior esquerdo, fundo translúcido).
fn paint_duration_badge(painter: &egui::Painter, rect: Rect, text: &str) {
    // Mesmo selo do meta sobre mídia: h18, raio 9, padding x6,
    // inset 6 do canto (`msgDateImgPadding` 8/2 no texto 11).
    let font = egui::FontId::proportional(11.0);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let size = Vec2::new(galley.size().x + 12.0, 18.0);
    let badge = Rect::from_min_size(Pos2::new(rect.min.x + 6.0, rect.max.y - size.y - 6.0), size);
    painter.rect_filled(badge, CornerRadius::same(9), Color32::from_black_alpha(140));
    painter.galley(badge.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// Botão redondo de play/pause desenhado (centro do rect).
fn paint_play_button(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    playing: bool,
    bg: Color32,
) {
    painter.circle_filled(center, radius, bg);
    let icon_rect = Rect::from_center_size(center, Vec2::splat(radius * 1.1));
    if playing {
        Icon::Pause.draw(painter, icon_rect, Color32::WHITE);
    } else {
        Icon::Play.draw(painter, icon_rect, Color32::WHITE);
    }
}

// ---------------------------------------------------------------------
// Widgets inline (dentro da bolha)
// ---------------------------------------------------------------------

/// Textura da mídia: arquivo local (se houver) ou miniatura embutida.
/// Só lê/decodifica em cache miss.
fn texture_for(
    state: &mut MediaUiState,
    ctx: &egui::Context,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    blurred: bool,
    max_dim: u32,
) -> Option<egui::TextureHandle> {
    let cache_key = if blurred {
        format!("{key}:spoiler")
    } else if max_dim > DECODE_MAX_DIM {
        format!("{key}:full")
    } else {
        key.to_string()
    };
    if let Some(hit) = state.textures.get(&cache_key) {
        return Some(hit);
    }
    if let Some(path) = local_path {
        if let Ok(bytes) = std::fs::read(path) {
            if let Some(tex) = state
                .textures
                .image_from_bytes(ctx, &cache_key, &bytes, max_dim, blurred)
            {
                return Some(tex);
            }
        }
    }
    if let Some(thumb) = &media.thumbnail {
        return state
            .textures
            .image_from_bytes(ctx, &cache_key, thumb, max_dim, blurred);
    }
    None
}

/// Placeholder quando não há nem miniatura (ícone + rótulo).
fn paint_placeholder(
    painter: &egui::Painter,
    rect: Rect,
    palette: Palette,
    icon: Icon,
    label: &str,
) {
    painter.rect_filled(rect, CornerRadius::same(6), palette.chip);
    let icon_rect = Rect::from_center_size(rect.center() - Vec2::new(0.0, 10.0), Vec2::splat(36.0));
    icon.draw(painter, icon_rect, palette.muted);
    painter.text(
        rect.center() + Vec2::new(0.0, 22.0),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(12.0),
        palette.muted,
    );
}

/// Overlay de download sobre foto/vídeo: botão baixar, ou progresso
/// com cancelar. Devolve evento se clicado.
fn download_overlay(ui: &mut egui::Ui, state: &DownloadState, rect: Rect, key: &str) -> MediaEvent {
    let painter = ui.painter().clone();
    match state {
        DownloadState::Downloading { .. } | DownloadState::Paused { .. } => {
            painter.rect_filled(rect, CornerRadius::same(6), Color32::from_black_alpha(90));
            let center = rect.center();
            paint_play_button(
                &painter,
                center,
                24.0,
                false,
                Color32::from_black_alpha(160),
            );
            Icon::Close.draw(
                &painter,
                Rect::from_center_size(center, Vec2::splat(24.0)),
                Color32::WHITE,
            );
            if let Some(frac) = state.fraction() {
                let bar = Rect::from_min_size(
                    Pos2::new(rect.min.x + 10.0, rect.max.y - 14.0),
                    Vec2::new(rect.width() - 20.0, 4.0),
                );
                painter.rect_filled(bar, CornerRadius::same(2), Color32::from_white_alpha(70));
                let filled = Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, 4.0));
                painter.rect_filled(filled, CornerRadius::same(2), Color32::WHITE);
                painter.text(
                    center + Vec2::new(0.0, 40.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{}%", (frac * 100.0).round() as i32),
                    egui::FontId::proportional(12.0),
                    Color32::WHITE,
                );
            }
            let resp = ui.interact(
                Rect::from_center_size(center, Vec2::splat(56.0)),
                ui.id().with(("dl-cancel", key)),
                Sense::click(),
            );
            if resp.clicked() {
                return MediaEvent::CancelDownload {
                    key: key.to_string(),
                };
            }
            MediaEvent::None
        }
        DownloadState::Failed(error) => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("falha no download: {error}"),
                egui::FontId::proportional(12.0),
                Color32::WHITE,
            );
            MediaEvent::None
        }
        _ => MediaEvent::None,
    }
}

/// Foto inline: miniatura→arquivo local, cantos arredondados, spoiler
/// borrado com clique p/ revelar, clique abre o viewer (ou pede o
/// download se ainda não baixou).
#[allow(clippy::too_many_arguments)]
pub fn photo_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    corner: CornerRadius,
) -> MediaEvent {
    let size = bubble_media_size(media, max_width);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let ctx = ui.ctx().clone();
    let spoiler_hidden = media.spoiler && !state.revealed_spoilers.contains(key);
    let texture = texture_for(
        state,
        &ctx,
        key,
        media,
        local_path,
        spoiler_hidden,
        DECODE_MAX_DIM,
    );
    let painter = ui.painter().clone();
    match &texture {
        Some(tex) => paint_rounded_image_cover(
            &painter,
            rect,
            corner,
            tex.id(),
            Color32::WHITE,
            tex.size_vec2(),
        ),
        None => paint_placeholder(&painter, rect, palette, Icon::Image, "foto"),
    }
    if spoiler_hidden {
        // Pontos sobre a miniatura borrada, sem véu preto.
        let t = ui.input(|i| i.time);
        crate::widgets::paint_spoiler_cover(&painter, rect, t, 7, Color32::WHITE);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
        if resp.clicked() {
            state.revealed_spoilers.insert(key.to_string());
            return MediaEvent::SpoilerRevealed {
                key: key.to_string(),
            };
        }
        return MediaEvent::None;
    }
    let dl = state.downloads.state(key);
    let event = download_overlay(ui, &dl, rect, key);
    if event != MediaEvent::None {
        return event;
    }
    if resp.clicked() {
        if local_path.is_some() {
            return MediaEvent::OpenViewer {
                key: key.to_string(),
            };
        }
        return MediaEvent::Download {
            key: key.to_string(),
        };
    }
    MediaEvent::None
}

/// Vídeo inline: poster + play + duração; com arquivo local toca na
/// bolha (clique pausa/continua, botão expandir abre o viewer).
#[allow(clippy::too_many_arguments)]
pub fn video_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    corner: CornerRadius,
) -> MediaEvent {
    video_like_widget(
        ui, state, palette, key, media, local_path, max_width, false, corner,
    )
}

/// GIF: autoplay mudo em loop quando baixado; senão poster + baixar.
#[allow(clippy::too_many_arguments)]
pub fn gif_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    corner: CornerRadius,
) -> MediaEvent {
    video_like_widget(
        ui, state, palette, key, media, local_path, max_width, true, corner,
    )
}

#[allow(clippy::too_many_arguments)]
fn video_like_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    is_gif: bool,
    corner: CornerRadius,
) -> MediaEvent {
    let size = bubble_media_size(media, max_width);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let ctx = ui.ctx().clone();
    let spoiler_hidden = media.spoiler && !state.revealed_spoilers.contains(key);

    // Player (só com arquivo local e sem spoiler escondido).
    let mut frame_texture = None;
    let mut playing = false;
    let mut progress: Option<f32> = None;
    if let Some(path) = local_path.filter(|_| !spoiler_hidden) {
        let player = state
            .video_players
            .entry(key.to_string())
            .or_insert_with(|| InlineVideoPlayer::new(path.to_path_buf()));
        if is_gif {
            player.looping = true;
            player.muted = true;
            if !player.playing && !player.finished {
                player.play();
            }
        }
        // Borrow dividido: player e cache são campos distintos.
        let MediaUiState {
            textures,
            video_players,
            ..
        } = state;
        if let Some(player) = video_players.get_mut(key) {
            player.poll(&ctx, textures, key);
            frame_texture = player.texture();
            playing = player.playing;
            let dur = player.duration_secs();
            if dur > 0.0 && (playing || player.position_secs() > 0.0) {
                progress = Some((player.position_secs() / dur).clamp(0.0, 1.0) as f32);
            }
        }
    }

    let poster = if frame_texture.is_none() {
        texture_for(
            state,
            &ctx,
            key,
            media,
            None,
            spoiler_hidden,
            DECODE_MAX_DIM,
        )
    } else {
        None
    };
    let painter = ui.painter().clone();
    match frame_texture.as_ref().or(poster.as_ref()) {
        Some(tex) => paint_rounded_image_cover(
            &painter,
            rect,
            corner,
            tex.id(),
            Color32::WHITE,
            tex.size_vec2(),
        ),
        None => paint_placeholder(
            &painter,
            rect,
            palette,
            if is_gif { Icon::Gif } else { Icon::Video },
            if is_gif { "GIF" } else { "vídeo" },
        ),
    }

    if spoiler_hidden {
        let t = ui.input(|i| i.time);
        crate::widgets::paint_spoiler_cover(&painter, rect, t, 11, Color32::WHITE);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
        if resp.clicked() {
            state.revealed_spoilers.insert(key.to_string());
            return MediaEvent::SpoilerRevealed {
                key: key.to_string(),
            };
        }
        return MediaEvent::None;
    }

    // Selo GIF / duração.
    if is_gif {
        paint_duration_badge(&painter, rect, "GIF");
    } else if let Some(dur) = media.duration_secs {
        paint_duration_badge(&painter, rect, &voice::format_duration(dur));
    }
    if let Some(frac) = progress {
        let bar = Rect::from_min_size(
            Pos2::new(rect.min.x, rect.max.y - 3.0),
            Vec2::new(rect.width(), 3.0),
        );
        painter.rect_filled(bar, CornerRadius::ZERO, Color32::from_white_alpha(60));
        let filled = Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, 3.0));
        painter.rect_filled(filled, CornerRadius::ZERO, palette.accent);
    }

    let dl = state.downloads.state(key);
    let event = download_overlay(ui, &dl, rect, key);
    if event != MediaEvent::None {
        return event;
    }

    if local_path.is_none() {
        // Sem arquivo: só o botão de download no centro (⌀44) —
        // nunca play+download sobrepostos.
        painter.circle_filled(rect.center(), 22.0, Color32::from_black_alpha(150));
        Icon::Download.draw(
            &painter,
            Rect::from_center_size(rect.center(), Vec2::splat(24.0)),
            Color32::WHITE,
        );
        if resp.clicked() {
            return MediaEvent::Download {
                key: key.to_string(),
            };
        }
        return MediaEvent::None;
    }

    if !playing && !is_gif {
        paint_play_button(
            &painter,
            rect.center(),
            22.0,
            false,
            Color32::from_black_alpha(150),
        );
    }
    // Expandir abre o viewer — só no hover, nunca permanente.
    if !resp.hovered() {
        if resp.clicked() {
            if let Some(player) = state.video_players.get_mut(key) {
                player.toggle();
            }
        }
        return MediaEvent::None;
    }
    let expand_rect = Rect::from_min_size(
        Pos2::new(rect.max.x - 34.0, rect.min.y + 6.0),
        Vec2::splat(28.0),
    );
    painter.rect_filled(
        expand_rect,
        CornerRadius::same(7),
        Color32::from_black_alpha(120),
    );
    Icon::ScreenShare.draw(&painter, expand_rect.shrink(5.0), Color32::WHITE);
    let expand = ui.interact(expand_rect, ui.id().with(("expand", key)), Sense::click());
    if expand.clicked() {
        return MediaEvent::OpenViewer {
            key: key.to_string(),
        };
    }
    if resp.clicked() {
        if let Some(player) = state.video_players.get_mut(key) {
            player.toggle();
        }
    }
    MediaEvent::None
}

/// Vídeo redondo: círculo com play, anel de progresso tocando.
#[allow(clippy::too_many_arguments)]
pub fn round_video_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
) -> MediaEvent {
    let diameter = max_width.clamp(120.0, 240.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let ctx = ui.ctx().clone();
    let center = rect.center();
    let radius = diameter / 2.0;

    let mut frame_texture = None;
    let mut playing = false;
    let mut progress = 0.0f32;
    if let Some(path) = local_path {
        state
            .video_players
            .entry(key.to_string())
            .or_insert_with(|| InlineVideoPlayer::new(path.to_path_buf()));
        let MediaUiState {
            textures,
            video_players,
            ..
        } = state;
        if let Some(player) = video_players.get_mut(key) {
            player.poll(&ctx, textures, key);
            frame_texture = player.texture();
            playing = player.playing;
            let dur = player.duration_secs();
            if dur > 0.0 {
                progress = (player.position_secs() / dur).clamp(0.0, 1.0) as f32;
            }
        }
    }
    let poster = if frame_texture.is_none() {
        texture_for(state, &ctx, key, media, None, false, DECODE_MAX_DIM)
    } else {
        None
    };
    let painter = ui.painter().clone();
    match frame_texture.as_ref().or(poster.as_ref()) {
        Some(tex) => paint_circle_image(
            &painter,
            center,
            radius,
            tex.id(),
            Color32::WHITE,
            tex.size_vec2(),
        ),
        None => {
            painter.circle_filled(center, radius, palette.chip);
            Icon::Video.draw(
                &painter,
                Rect::from_center_size(center, Vec2::splat(44.0)),
                palette.muted,
            );
        }
    }
    if progress > 0.0 {
        // Anel de progresso (arco amostrado).
        let steps = 64;
        let mut prev: Option<Pos2> = None;
        for i in 0..=(steps as f32 * progress) as usize {
            let ang =
                -std::f32::consts::FRAC_PI_2 + i as f32 / steps as f32 * std::f32::consts::TAU;
            let p = Pos2::new(
                center.x + (radius - 2.0) * ang.cos(),
                center.y + (radius - 2.0) * ang.sin(),
            );
            if let Some(prev) = prev {
                painter.line_segment([prev, p], Stroke::new(3.0_f32, palette.accent));
            }
            prev = Some(p);
        }
    }
    if !playing {
        paint_play_button(
            &painter,
            center,
            24.0,
            false,
            Color32::from_black_alpha(140),
        );
    }
    if let Some(dur) = media.duration_secs {
        // Selo dentro do círculo (inset da curva), não no canto
        // do quadrado envolvente.
        paint_duration_badge(
            &painter,
            rect.shrink2(Vec2::new(26.0, 8.0)),
            &voice::format_duration(dur),
        );
    }
    if resp.clicked() {
        if local_path.is_some() {
            if let Some(player) = state.video_players.get_mut(key) {
                player.toggle();
            }
        } else {
            return MediaEvent::Download {
                key: key.to_string(),
            };
        }
    }
    MediaEvent::None
}

/// Garante que o player de áudio está com esta mídia carregada.
/// Devolve `Err` honesto (sem arquivo / decode falhou).
fn ensure_audio_loaded(
    state: &mut MediaUiState,
    key: &str,
    local_path: Option<&Path>,
) -> Result<(), String> {
    if state.audio_key.as_deref() == Some(key) && state.audio_player.is_loaded() {
        return Ok(());
    }
    let path = local_path.ok_or_else(|| "áudio ainda não baixado".to_string())?;
    let bytes = std::fs::read(path).map_err(|e| format!("ler áudio: {e}"))?;
    state.audio_player.load_bytes(&bytes)?;
    state.audio_key = Some(key.to_string());
    Ok(())
}

/// Botãozinho de texto (velocidade/transcrição) sem widget stock.
fn mini_chip(ui: &mut egui::Ui, palette: Palette, label: &str) -> bool {
    let w = crate::widgets::measure_text(ui.painter(), label, crate::theme::semibold(11.0)) + 14.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::click());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(9),
        Color32::from_rgba_unmultiplied(140, 170, 205, 48),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        crate::theme::semibold(11.0),
        palette.text,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Círculo de play/arquivo ⌀44 nas cores `msgFileIn/OutBg`
/// (+Over no hover), ícone `historyFileIn/OutIconFg`.
fn file_circle(ui: &mut egui::Ui, palette: Palette, outgoing: bool, icon: Icon) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::click());
    let bg = match (outgoing, resp.hovered()) {
        (true, true) => palette.file_out_over,
        (true, false) => palette.file_out_bg,
        (false, true) => palette.file_in_over,
        (false, false) => palette.file_in_bg,
    };
    ui.painter().circle_filled(rect.center(), 22.0, bg);
    let fg = if outgoing && !palette.dark {
        palette.bubble_out
    } else {
        Color32::WHITE
    };
    icon.draw(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(22.0)),
        fg,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Mensagem de voz: círculo ⌀44, waveform nos tokens
/// `msgWaveformIn/Out*` com progresso e seek, duração. Velocidade
/// e transcrição (A→) só aparecem na voz atual tocando/pausada —
/// nunca permanentes em repouso. `max_width` é a largura exata do
/// conteúdo (quem chama fez shrink-wrap).
#[allow(clippy::too_many_arguments)]
pub fn voice_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    outgoing: bool,
) -> MediaEvent {
    let width = max_width;
    let mut event = MediaEvent::None;
    let is_current = state.audio_key.as_deref() == Some(key);
    if is_current {
        state.audio_player.poll();
        if state.audio_player.is_playing() {
            ui.ctx().request_repaint();
        }
    }
    let playing = is_current && state.audio_player.is_playing();
    let progress = if is_current {
        state.audio_player.progress()
    } else {
        0.0
    };
    let duration = media.duration_secs.unwrap_or_else(|| {
        if is_current {
            state.audio_player.duration_secs()
        } else {
            0.0
        }
    });

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.set_width(width);
        let btn_resp = file_circle(
            ui,
            palette,
            outgoing,
            if playing { Icon::Pause } else { Icon::Play },
        );
        if btn_resp.clicked() {
            if local_path.is_none() {
                event = MediaEvent::Download {
                    key: key.to_string(),
                };
            } else {
                match ensure_audio_loaded(state, key, local_path) {
                    Ok(()) => {
                        let _ = state.audio_player.toggle();
                    }
                    Err(e) => {
                        state
                            .transcriptions
                            .insert(format!("{key}:error"), TranscriptionState::Failed(e));
                    }
                }
            }
        }
        ui.add_space(11.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let wave_w = (width - 55.0).max(90.0);
            let (wave_rect, wave_resp) =
                ui.allocate_exact_size(Vec2::new(wave_w, 24.0), Sense::click());
            let bars = ((wave_w + 1.0) / 3.0) as usize;
            let heights = voice::waveform_heights(media.waveform.as_deref(), bars.max(8));
            crate::widgets::paint_waveform(
                ui.painter(),
                wave_rect,
                palette,
                &heights,
                progress,
                outgoing,
            );
            if wave_resp.clicked() {
                if let Some(pos) = wave_resp.interact_pointer_pos() {
                    let frac = ((pos.x - wave_rect.min.x) / wave_rect.width()).clamp(0.0, 1.0);
                    if ensure_audio_loaded(state, key, local_path).is_ok() {
                        let dur = state.audio_player.duration_secs();
                        state.audio_player.seek(f64::from(frac) * dur);
                    } else if local_path.is_none() {
                        event = MediaEvent::Download {
                            key: key.to_string(),
                        };
                    }
                }
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                let label = if playing || progress > 0.0 {
                    let pos = if is_current {
                        state.audio_player.position_secs()
                    } else {
                        0.0
                    };
                    format!(
                        "{} / {}",
                        voice::format_duration(pos),
                        voice::format_duration(duration)
                    )
                } else {
                    voice::format_duration(duration)
                };
                let date_color = if outgoing {
                    palette.msg_date_out
                } else {
                    palette.msg_date_in
                };
                ui.label(egui::RichText::new(label).size(11.0).color(date_color));
                // Chips (velocidade/transcrição) encostados à
                // direita da waveform, como o botão de transcrição
                // do oficial — não colados na duração.
                let chips_w = 44.0
                    + if is_current && (playing || progress > 0.0) {
                        44.0
                    } else {
                        0.0
                    };
                ui.add_space((wave_w - 60.0 - chips_w).max(6.0));
                // Velocidade só na voz atual ativa; transcrição
                // (A→) sempre acessível, com estado visível.
                if is_current && (playing || progress > 0.0) {
                    let speed = state.audio_player.speed();
                    if mini_chip(ui, palette, &voice::speed_label(speed)) {
                        state.audio_player.cycle_speed();
                    }
                }
                match state.transcriptions.get(key) {
                    Some(TranscriptionState::Loading) | Some(TranscriptionState::Partial(_)) => {
                        ui.label(
                            egui::RichText::new("transcrevendo…")
                                .size(11.0)
                                .color(palette.muted),
                        );
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(500));
                    }
                    Some(TranscriptionState::Done(_)) => {}
                    _ => {
                        if mini_chip(ui, palette, "A→") {
                            state.set_transcription(key, TranscriptionState::Loading);
                            event = MediaEvent::Transcribe {
                                key: key.to_string(),
                            };
                        }
                    }
                }
            });
            if let Some(TranscriptionState::Done(text) | TranscriptionState::Partial(text)) =
                state.transcriptions.get(key)
            {
                if !text.is_empty() {
                    ui.label(
                        egui::RichText::new(text.clone())
                            .size(13.0)
                            .color(palette.text),
                    );
                }
            }
            if let Some(TranscriptionState::Failed(e)) = state
                .transcriptions
                .get(key)
                .or_else(|| state.transcriptions.get(&format!("{key}:error")))
            {
                ui.label(
                    egui::RichText::new(e.clone())
                        .size(11.0)
                        .color(palette.danger),
                );
            }
        });
    });
    event
}

/// Áudio/música: círculo ⌀44 (capa se houver, senão play nas
/// cores msgFile), título semibold 13 elidido, artista/duração,
/// progresso com seek quando atual. Largura exata do chamador.
#[allow(clippy::too_many_arguments)]
pub fn audio_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    outgoing: bool,
) -> MediaEvent {
    let width = max_width;
    let mut event = MediaEvent::None;
    let is_current = state.audio_key.as_deref() == Some(key);
    if is_current {
        state.audio_player.poll();
        if state.audio_player.is_playing() {
            ui.ctx().request_repaint();
        }
    }
    let playing = is_current && state.audio_player.is_playing();
    let progress = if is_current {
        state.audio_player.progress()
    } else {
        0.0
    };
    let duration = media.duration_secs.unwrap_or(0.0);
    let title = media
        .title
        .clone()
        .or_else(|| media.file_name.clone())
        .unwrap_or_else(|| "Áudio".to_string());
    let performer = media.performer.clone().unwrap_or_default();
    let text_w = (width - 55.0).max(80.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.set_width(width);
        let ctx = ui.ctx().clone();
        let cover = texture_for(state, &ctx, key, media, None, false, 256);
        let resp = match &cover {
            Some(tex) => {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::click());
                paint_rounded_image(
                    ui.painter(),
                    rect,
                    CornerRadius::same(22),
                    tex.id(),
                    Color32::WHITE,
                );
                if playing {
                    ui.painter()
                        .circle_filled(rect.center(), 22.0, Color32::from_black_alpha(90));
                    Icon::Pause.draw(
                        ui.painter(),
                        Rect::from_center_size(rect.center(), Vec2::splat(22.0)),
                        Color32::WHITE,
                    );
                }
                resp
            }
            None => file_circle(
                ui,
                palette,
                outgoing,
                if playing { Icon::Pause } else { Icon::Play },
            ),
        };
        if resp.clicked() {
            if local_path.is_none() {
                event = MediaEvent::Download {
                    key: key.to_string(),
                };
            } else if ensure_audio_loaded(state, key, local_path).is_ok() {
                let _ = state.audio_player.toggle();
            }
        }
        ui.add_space(11.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let title_elided = crate::widgets::elide_text(
                ui.painter(),
                &title,
                crate::theme::semibold(13.0),
                text_w,
            );
            ui.label(
                egui::RichText::new(title_elided)
                    .font(crate::theme::semibold(13.0))
                    .color(if outgoing {
                        palette.text_out
                    } else {
                        palette.text
                    }),
            );
            let sub = if performer.is_empty() {
                voice::format_duration(duration)
            } else {
                format!("{performer} · {}", voice::format_duration(duration))
            };
            let sub_elided = crate::widgets::elide_text(
                ui.painter(),
                &sub,
                egui::FontId::proportional(12.0),
                text_w,
            );
            ui.label(
                egui::RichText::new(sub_elided)
                    .size(12.0)
                    .color(if outgoing {
                        palette.msg_date_out
                    } else {
                        palette.msg_date_in
                    }),
            );
            if is_current && (playing || progress > 0.0) {
                let (bar_rect, bar_resp) =
                    ui.allocate_exact_size(Vec2::new(text_w, 12.0), Sense::click());
                let painter = ui.painter().clone();
                let track = Rect::from_min_size(
                    Pos2::new(bar_rect.min.x, bar_rect.center().y - 2.0),
                    Vec2::new(bar_rect.width(), 4.0),
                );
                let (active, inactive) = if outgoing {
                    (palette.wave_out_active, palette.wave_out_inactive)
                } else {
                    (palette.wave_in_active, palette.wave_in_inactive)
                };
                painter.rect_filled(track, CornerRadius::same(2), inactive);
                let filled =
                    Rect::from_min_size(track.min, Vec2::new(track.width() * progress, 4.0));
                painter.rect_filled(filled, CornerRadius::same(2), active);
                painter.circle_filled(
                    Pos2::new(track.min.x + track.width() * progress, track.center().y),
                    5.0,
                    active,
                );
                if bar_resp.clicked() {
                    if let Some(pos) = bar_resp.interact_pointer_pos() {
                        let frac = ((pos.x - track.min.x) / track.width()).clamp(0.0, 1.0);
                        if ensure_audio_loaded(state, key, local_path).is_ok() {
                            let dur = state.audio_player.duration_secs();
                            state.audio_player.seek(f64::from(frac) * dur);
                        }
                    }
                }
            }
        });
    });
    event
}

/// Documento: círculo ⌀44 `msgFileIn/OutBg`, nome semibold 13,
/// tamanho/estado secundário. Sem botão "Baixar/Abrir": clique no
/// cartão baixa (ou cancela baixando, ou abre se já baixado).
/// Largura exata do chamador (shrink-wrap com mín. 268 na bolha).
#[allow(clippy::too_many_arguments)]
pub fn document_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    outgoing: bool,
) -> MediaEvent {
    let name = media
        .file_name
        .clone()
        .or_else(|| media.title.clone())
        .unwrap_or_else(|| "documento".to_string());
    let dl = state.downloads.state(key);
    let done_path = match &dl {
        DownloadState::Done { path } => Some(path.clone()),
        _ => local_path.map(Path::to_path_buf),
    };
    let size_label = media
        .file_size
        .map(format_file_size)
        .unwrap_or_else(|| media.mime_type.clone().unwrap_or_default());
    let state_label = match &dl {
        DownloadState::Downloading { done, total } => format!(
            "{} de {}",
            format_file_size(*done),
            total
                .map(format_file_size)
                .unwrap_or_else(|| "?".to_string())
        ),
        DownloadState::Paused { .. } => format!("{size_label} · pausado"),
        DownloadState::Failed(e) => format!("falha: {e}"),
        _ => size_label,
    };
    let progress = dl.fraction().filter(|_| dl.is_active());
    ui.set_width(max_width);
    let resp = crate::widgets::document_card(ui, palette, &name, &state_label, outgoing, progress);
    if resp.clicked() {
        return match (&dl, &done_path) {
            (DownloadState::Downloading { .. }, _) => MediaEvent::CancelDownload {
                key: key.to_string(),
            },
            (_, Some(path)) => MediaEvent::OpenFile { path: path.clone() },
            _ => MediaEvent::Download {
                key: key.to_string(),
            },
        };
    }
    MediaEvent::None
}

/// Álbum agrupado: grade mosaico de fotos/vídeos; clique numa célula
/// abre o viewer nela (ou pede download).
#[allow(clippy::too_many_arguments)]
pub fn album_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    items: &[(String, MediaInfo, Option<PathBuf>)],
    max_width: f32,
    corner: CornerRadius,
) -> MediaEvent {
    if items.is_empty() {
        return MediaEvent::None;
    }
    if items.len() == 1 {
        let (key, media, path) = &items[0];
        return media_widget_for(
            ui,
            state,
            palette,
            key,
            media,
            path.as_deref(),
            max_width,
            false,
            corner,
        );
    }
    let width = max_width.clamp(160.0, MAX_BUBBLE_MEDIA);
    let rects = album_layout_aspects(&album_aspects(items), width, 2.0);
    let height = album_height(&rects);
    let (area, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let ctx = ui.ctx().clone();
    let mut event = MediaEvent::None;
    for ((key, media, path), (x, y, w, h)) in items.iter().zip(rects.iter()) {
        let cell = Rect::from_min_size(area.min + Vec2::new(*x, *y), Vec2::new(*w, *h));
        let spoiler_hidden = media.spoiler && !state.revealed_spoilers.contains(key);
        let texture = texture_for(
            state,
            &ctx,
            key,
            media,
            if spoiler_hidden {
                None
            } else {
                path.as_deref()
            },
            spoiler_hidden,
            512,
        );
        let painter = ui.painter().clone();
        match &texture {
            Some(tex) => {
                // Cover com os cantos externos da bolha (bleed).
                let cell_corner = CornerRadius {
                    nw: if (cell.min.x - area.min.x).abs() < 0.5
                        && (cell.min.y - area.min.y).abs() < 0.5
                    {
                        corner.nw
                    } else {
                        0
                    },
                    ne: if (cell.max.x - area.max.x).abs() < 0.5
                        && (cell.min.y - area.min.y).abs() < 0.5
                    {
                        corner.ne
                    } else {
                        0
                    },
                    sw: if (cell.min.x - area.min.x).abs() < 0.5
                        && (cell.max.y - area.max.y).abs() < 0.5
                    {
                        corner.sw
                    } else {
                        0
                    },
                    se: if (cell.max.x - area.max.x).abs() < 0.5
                        && (cell.max.y - area.max.y).abs() < 0.5
                    {
                        corner.se
                    } else {
                        0
                    },
                };
                paint_rounded_image_cover(
                    &painter,
                    cell,
                    cell_corner,
                    tex.id(),
                    Color32::WHITE,
                    tex.size_vec2(),
                );
            }
            None => paint_placeholder(&painter, cell, palette, Icon::Image, ""),
        }
        if matches!(media.kind, MediaKind::Video | MediaKind::Gif) {
            paint_play_button(
                &painter,
                cell.center(),
                18.0,
                false,
                Color32::from_black_alpha(140),
            );
            if let Some(dur) = media.duration_secs {
                paint_duration_badge(&painter, cell, &voice::format_duration(dur));
            }
        }
        if spoiler_hidden {
            let t = ui.input(|i| i.time);
            crate::widgets::paint_spoiler_cover(&painter, cell, t, 13, Color32::WHITE);
        }
        let resp = ui.interact(cell, ui.id().with(("album", key)), Sense::click());
        if resp.clicked() && event == MediaEvent::None {
            event = if spoiler_hidden {
                state.revealed_spoilers.insert(key.clone());
                MediaEvent::SpoilerRevealed { key: key.clone() }
            } else if path.is_some() {
                MediaEvent::OpenViewer { key: key.clone() }
            } else {
                MediaEvent::Download { key: key.clone() }
            };
        }
    }
    event
}

/// Despacha p/ o widget certo pelo tipo da mídia.
#[allow(clippy::too_many_arguments)]
pub fn media_widget_for(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    key: &str,
    media: &MediaInfo,
    local_path: Option<&Path>,
    max_width: f32,
    outgoing: bool,
    corner: CornerRadius,
) -> MediaEvent {
    match media.kind {
        MediaKind::Photo => photo_widget(
            ui, state, palette, key, media, local_path, max_width, corner,
        ),
        MediaKind::Video => {
            if media.round {
                round_video_widget(ui, state, palette, key, media, local_path, max_width)
            } else {
                video_widget(
                    ui, state, palette, key, media, local_path, max_width, corner,
                )
            }
        }
        MediaKind::RoundVideo => {
            round_video_widget(ui, state, palette, key, media, local_path, max_width)
        }
        MediaKind::Gif => gif_widget(
            ui, state, palette, key, media, local_path, max_width, corner,
        ),
        MediaKind::Voice => voice_widget(
            ui, state, palette, key, media, local_path, max_width, outgoing,
        ),
        MediaKind::Audio => audio_widget(
            ui, state, palette, key, media, local_path, max_width, outgoing,
        ),
        MediaKind::Document => document_widget(
            ui, state, palette, key, media, local_path, max_width, outgoing,
        ),
        // Sticker/poll/webpage/geo/etc. têm render próprio fora daqui;
        // cai no cartão de documento p/ nunca sumir da conversa.
        _ => document_widget(
            ui, state, palette, key, media, local_path, max_width, outgoing,
        ),
    }
}

/// Atalho a partir da mensagem (chave derivada de chat+msg/ids).
#[allow(clippy::too_many_arguments)]
pub fn media_widget(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    chat_id: &str,
    msg: &MessageItem,
    local_path: Option<&Path>,
    max_width: f32,
    corner: CornerRadius,
) -> MediaEvent {
    let Some(media) = &msg.media else {
        return MediaEvent::None;
    };
    let key = media_key(chat_id, msg);
    media_widget_for(
        ui,
        state,
        palette,
        &key,
        media,
        local_path,
        max_width,
        msg.outgoing,
        corner,
    )
}

// ---------------------------------------------------------------------
// Viewer (overlay em tela cheia)
// ---------------------------------------------------------------------

/// Overlay do viewer: fundo escuro, imagem/vídeo encaixado, zoom com
/// scroll + pan arrastando (duplo clique alterna), anterior/próxima
/// (botões e setas), legenda, ações (baixar/encaminhar/excluir) e, p/
/// vídeo, controles de seek/volume/velocidade/tela cheia. Esc fecha.
/// Chamar uma vez por frame; devolve o evento de ação, se houver.
pub fn viewer_overlay(
    ctx: &egui::Context,
    state: &mut MediaUiState,
    palette: Palette,
) -> MediaEvent {
    if state.viewer.is_none() {
        return MediaEvent::None;
    }
    let mut event = MediaEvent::None;
    let screen = ctx.content_rect();

    // Teclado oficial do viewer: Esc, ←/→, Espaço/K play-pause,
    // H/V espelhar, Ctrl+0 zoom reset, Ctrl+F tela cheia,
    // Ctrl+S salvar (download). Seek J/L, 0–9 e ,/. no vídeo.
    let (esc, left, right, space, flip_h, flip_v, zoom_reset, fullscreen_key, save_key) = ctx
        .input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::K),
                !i.modifiers.command && i.key_pressed(egui::Key::H),
                !i.modifiers.command && i.key_pressed(egui::Key::V),
                i.modifiers.command && i.key_pressed(egui::Key::Num0),
                i.modifiers.command && i.key_pressed(egui::Key::F),
                i.modifiers.command && i.key_pressed(egui::Key::S),
            )
        });
    if esc {
        state.viewer = None;
        return MediaEvent::None;
    }
    if save_key {
        if let Some(item) = state.viewer.as_ref().and_then(|v| v.current()) {
            return MediaEvent::Download {
                key: item.key.clone(),
            };
        }
    }
    if let Some(viewer) = &mut state.viewer {
        if left {
            viewer.prev();
        }
        if right {
            viewer.next();
        }
        if flip_h {
            viewer.flip_h = !viewer.flip_h;
        }
        if flip_v {
            viewer.flip_v = !viewer.flip_v;
        }
        if zoom_reset {
            viewer.zoom = 1.0;
            viewer.pan = Vec2::ZERO;
        }
        if fullscreen_key {
            viewer.fullscreen = !viewer.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(viewer.fullscreen));
        }
    }

    egui::Area::new(egui::Id::new("media-viewer"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.set_min_size(screen.size());
            let painter = ui.painter().clone();
            painter.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(235));

            // Snapshot do item atual (evita borrow longo do viewer).
            let (item, index, total, zoom, pan, flip_h, flip_v) = match &state.viewer {
                Some(v) => match v.current() {
                    Some(item) => (
                        item.clone(),
                        v.index,
                        v.items.len(),
                        v.zoom,
                        v.pan,
                        v.flip_h,
                        v.flip_v,
                    ),
                    None => return,
                },
                None => return,
            };
            let is_video = matches!(
                item.media.kind,
                MediaKind::Video | MediaKind::Gif | MediaKind::RoundVideo
            );

            // Barra superior: fechar, contador, ações.
            let top = Rect::from_min_size(screen.min, Vec2::new(screen.width(), 52.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    if crate::icons::icon_button(
                        ui,
                        Icon::Close,
                        36.0,
                        Color32::WHITE,
                        Color32::from_white_alpha(30),
                    )
                    .clicked()
                    {
                        state.viewer = None;
                    }
                    if total > 1 {
                        ui.label(
                            egui::RichText::new(format!("{} de {}", index + 1, total))
                                .color(Color32::WHITE),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(8.0);
                        if crate::icons::icon_button(
                            ui,
                            Icon::Trash,
                            36.0,
                            Color32::WHITE,
                            Color32::from_white_alpha(30),
                        )
                        .on_hover_text("excluir")
                        .clicked()
                        {
                            event = MediaEvent::Delete {
                                key: item.key.clone(),
                            };
                        }
                        if crate::icons::icon_button(
                            ui,
                            Icon::Forward,
                            36.0,
                            Color32::WHITE,
                            Color32::from_white_alpha(30),
                        )
                        .on_hover_text("encaminhar")
                        .clicked()
                        {
                            event = MediaEvent::Forward {
                                key: item.key.clone(),
                            };
                        }
                        if crate::icons::icon_button(
                            ui,
                            Icon::Download,
                            36.0,
                            Color32::WHITE,
                            Color32::from_white_alpha(30),
                        )
                        .on_hover_text("baixar / salvar")
                        .clicked()
                        {
                            event = if item.local_path.is_some() {
                                MediaEvent::SaveAs {
                                    key: item.key.clone(),
                                }
                            } else {
                                MediaEvent::Download {
                                    key: item.key.clone(),
                                }
                            };
                        }
                    });
                });
            });
            if state.viewer.is_none() {
                return;
            }

            // Área da mídia (entre barra superior e legenda/controles).
            let bottom_reserve = if is_video { 118.0 } else { 64.0 };
            let stage = Rect::from_min_max(
                Pos2::new(screen.min.x + 56.0, screen.min.y + 56.0),
                Pos2::new(screen.max.x - 56.0, screen.max.y - bottom_reserve),
            );

            if is_video {
                event = viewer_video(ui, state, palette, &item, stage, space);
            } else {
                let texture = texture_for(
                    state,
                    ctx,
                    &item.key,
                    &item.media,
                    item.local_path.as_deref(),
                    false,
                    VIEWER_MAX_DIM,
                );
                match &texture {
                    Some(tex) => {
                        let tex_size = tex.size_vec2();
                        let fit = aspect_fit(tex_size.x, tex_size.y, stage.width(), stage.height());
                        // aspect_fit tem piso de bolha; no viewer o
                        // encaixe é puro (sem piso, pode ampliar).
                        let scale = (stage.width() / tex_size.x).min(stage.height() / tex_size.y);
                        let base = if scale.is_finite() && scale > 0.0 {
                            tex_size * scale
                        } else {
                            fit
                        };
                        let draw_size = base * zoom;
                        let draw_rect = Rect::from_center_size(stage.center() + pan, draw_size);
                        let resp = ui.interact(
                            stage,
                            ui.id().with("viewer-image"),
                            Sense::click_and_drag(),
                        );
                        // Zoom com scroll sobre a imagem.
                        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                        if resp.hovered() && scroll.abs() > 0.0 {
                            if let Some(viewer) = &mut state.viewer {
                                viewer.zoom =
                                    (viewer.zoom * (1.0 + scroll * 0.0015)).clamp(1.0, 6.0);
                                if viewer.zoom <= 1.01 {
                                    viewer.zoom = 1.0;
                                    viewer.pan = Vec2::ZERO;
                                }
                            }
                        }
                        if resp.dragged() && zoom > 1.0 {
                            if let Some(viewer) = &mut state.viewer {
                                viewer.pan += resp.drag_delta();
                            }
                        }
                        if resp.double_clicked() {
                            if let Some(viewer) = &mut state.viewer {
                                if viewer.zoom > 1.0 {
                                    viewer.zoom = 1.0;
                                    viewer.pan = Vec2::ZERO;
                                } else {
                                    viewer.zoom = 2.5;
                                }
                            }
                        }
                        let clipped = painter.with_clip_rect(stage);
                        // H/V: UV espelhado.
                        let uv = Rect::from_min_max(
                            Pos2::new(
                                if flip_h { 1.0 } else { 0.0 },
                                if flip_v { 1.0 } else { 0.0 },
                            ),
                            Pos2::new(
                                if flip_h { 0.0 } else { 1.0 },
                                if flip_v { 0.0 } else { 1.0 },
                            ),
                        );
                        clipped.image(tex.id(), draw_rect, uv, Color32::WHITE);
                    }
                    None => {
                        paint_placeholder(&painter, stage, palette, Icon::Image, "sem prévia");
                        if item.local_path.is_none()
                            && ui
                                .interact(stage, ui.id().with("viewer-dl"), Sense::click())
                                .clicked()
                        {
                            event = MediaEvent::Download {
                                key: item.key.clone(),
                            };
                        }
                    }
                }
            }

            // Anterior / próxima.
            if total > 1 {
                for (side, icon, enabled) in [
                    (0, Icon::ChevronLeft, index > 0),
                    (1, Icon::ChevronRight, index + 1 < total),
                ] {
                    let x = if side == 0 {
                        screen.min.x + 8.0
                    } else {
                        screen.max.x - 48.0
                    };
                    let btn = Rect::from_min_size(
                        Pos2::new(x, screen.center().y - 20.0),
                        Vec2::splat(40.0),
                    );
                    let color = if enabled {
                        Color32::WHITE
                    } else {
                        Color32::from_white_alpha(60)
                    };
                    painter.circle_filled(btn.center(), 20.0, Color32::from_black_alpha(120));
                    icon.draw(&painter, btn.shrink(8.0), color);
                    if enabled
                        && ui
                            .interact(btn, ui.id().with(("viewer-nav", side)), Sense::click())
                            .clicked()
                    {
                        if let Some(viewer) = &mut state.viewer {
                            if side == 0 {
                                viewer.prev();
                            } else {
                                viewer.next();
                            }
                        }
                    }
                }
            }

            // Legenda.
            if !item.caption.is_empty() {
                let caption_rect = Rect::from_min_max(
                    Pos2::new(screen.min.x + 24.0, screen.max.y - bottom_reserve),
                    Pos2::new(screen.max.x - 24.0, screen.max.y - bottom_reserve + 40.0),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(caption_rect), |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new(item.caption.clone())
                                .color(Color32::WHITE)
                                .size(14.0),
                        );
                    });
                });
            }
        });
    event
}

/// Vídeo dentro do viewer + controles (seek/volume/velocidade/full).
fn viewer_video(
    ui: &mut egui::Ui,
    state: &mut MediaUiState,
    palette: Palette,
    item: &ViewerItem,
    stage: Rect,
    space_pressed: bool,
) -> MediaEvent {
    let ctx = ui.ctx().clone();
    let painter = ui.painter().clone();
    let Some(path) = &item.local_path else {
        let poster = texture_for(
            state,
            &ctx,
            &item.key,
            &item.media,
            None,
            false,
            VIEWER_MAX_DIM,
        );
        match &poster {
            Some(tex) => {
                let tex_size = tex.size_vec2();
                let scale = (stage.width() / tex_size.x).min(stage.height() / tex_size.y);
                let draw = Rect::from_center_size(stage.center(), tex_size * scale);
                painter.image(
                    tex.id(),
                    draw,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => paint_placeholder(&painter, stage, palette, Icon::Video, "vídeo"),
        }
        paint_play_button(
            &painter,
            stage.center(),
            32.0,
            false,
            Color32::from_black_alpha(150),
        );
        Icon::Download.draw(
            &painter,
            Rect::from_center_size(stage.center(), Vec2::splat(32.0)),
            Color32::WHITE,
        );
        if ui
            .interact(stage, ui.id().with("viewer-video-dl"), Sense::click())
            .clicked()
        {
            return MediaEvent::Download {
                key: item.key.clone(),
            };
        }
        return MediaEvent::None;
    };

    state
        .video_players
        .entry(item.key.clone())
        .or_insert_with(|| InlineVideoPlayer::new(path.clone()));
    let (playing, position, duration, volume, speed, frame_texture, error) = {
        let MediaUiState {
            textures,
            video_players,
            ..
        } = state;
        match video_players.get_mut(&item.key) {
            Some(player) => {
                if space_pressed {
                    player.toggle();
                }
                // Seek oficial: J/L ∓10s, 0–9 = 0–90%, ,/. frame.
                let (seek_back, seek_fwd, frame_back, frame_fwd, percent) = ctx.input(|i| {
                    let percent = [
                        egui::Key::Num0,
                        egui::Key::Num1,
                        egui::Key::Num2,
                        egui::Key::Num3,
                        egui::Key::Num4,
                        egui::Key::Num5,
                        egui::Key::Num6,
                        egui::Key::Num7,
                        egui::Key::Num8,
                        egui::Key::Num9,
                    ]
                    .iter()
                    .position(|k| !i.modifiers.command && i.key_pressed(*k));
                    (
                        i.key_pressed(egui::Key::J),
                        i.key_pressed(egui::Key::L),
                        i.key_pressed(egui::Key::Comma),
                        i.key_pressed(egui::Key::Period),
                        percent,
                    )
                });
                let pos = player.position_secs();
                let dur = player.duration_secs();
                if seek_back {
                    player.seek(pos - 10.0);
                }
                if seek_fwd {
                    player.seek(pos + 10.0);
                }
                if !player.playing && frame_back {
                    player.seek(pos - 1.0 / 30.0);
                }
                if !player.playing && frame_fwd {
                    player.seek(pos + 1.0 / 30.0);
                }
                if let Some(pct) = percent {
                    if dur > 0.0 {
                        player.seek(dur * pct as f64 / 10.0);
                    }
                }
                player.poll(&ctx, textures, &item.key);
                (
                    player.playing,
                    player.position_secs(),
                    player.duration_secs(),
                    player.volume,
                    player.speed,
                    player.texture(),
                    player.error.clone(),
                )
            }
            None => (false, 0.0, 0.0, 1.0, 1.0, None, None),
        }
    };
    let duration = if duration > 0.0 {
        duration
    } else {
        item.media.duration_secs.unwrap_or(0.0)
    };

    match &frame_texture {
        Some(tex) => {
            let tex_size = tex.size_vec2();
            let scale = (stage.width() / tex_size.x).min(stage.height() / tex_size.y);
            let draw = Rect::from_center_size(stage.center(), tex_size * scale);
            painter.image(
                tex.id(),
                draw,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            let poster = texture_for(
                state,
                &ctx,
                &item.key,
                &item.media,
                None,
                false,
                VIEWER_MAX_DIM,
            );
            match &poster {
                Some(tex) => {
                    let tex_size = tex.size_vec2();
                    let scale = (stage.width() / tex_size.x).min(stage.height() / tex_size.y);
                    let draw = Rect::from_center_size(stage.center(), tex_size * scale);
                    painter.image(
                        tex.id(),
                        draw,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                None => paint_placeholder(&painter, stage, palette, Icon::Video, "vídeo"),
            }
        }
    }
    if !playing {
        paint_play_button(
            &painter,
            stage.center(),
            32.0,
            false,
            Color32::from_black_alpha(150),
        );
    }
    if ui
        .interact(stage, ui.id().with("viewer-video"), Sense::click())
        .clicked()
    {
        if let Some(player) = state.video_players.get_mut(&item.key) {
            player.toggle();
        }
    }
    if let Some(error) = error {
        painter.text(
            Pos2::new(stage.center().x, stage.max.y - 12.0),
            egui::Align2::CENTER_BOTTOM,
            error,
            egui::FontId::proportional(12.0),
            Color32::from_rgb(0xff, 0xb0, 0x74),
        );
    }

    // Controles embaixo do palco.
    let controls = Rect::from_min_max(
        Pos2::new(stage.min.x, stage.max.y + 8.0),
        Pos2::new(stage.max.x, stage.max.y + 52.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(controls), |ui| {
        ui.horizontal(|ui| {
            let icon = if playing { Icon::Pause } else { Icon::Play };
            if crate::icons::icon_button(
                ui,
                icon,
                34.0,
                Color32::WHITE,
                Color32::from_white_alpha(30),
            )
            .clicked()
            {
                if let Some(player) = state.video_players.get_mut(&item.key) {
                    player.toggle();
                }
            }
            ui.label(
                egui::RichText::new(format!(
                    "{} / {}",
                    voice::format_duration(position),
                    voice::format_duration(duration)
                ))
                .color(Color32::WHITE)
                .size(12.0),
            );
            // Seek.
            let mut frac = if duration > 0.0 {
                (position / duration) as f32
            } else {
                0.0
            };
            let slider_w = (controls.width() - 340.0).max(120.0);
            let resp = crate::widgets::slider_sized(
                ui,
                crate::theme::DARK,
                &mut frac,
                0.0..=1.0,
                slider_w,
            );
            if resp.changed() && duration > 0.0 {
                if let Some(player) = state.video_players.get_mut(&item.key) {
                    player.seek(f64::from(frac) * duration);
                }
            }
            // Volume.
            Icon::VoiceWave.draw(
                ui.painter(),
                Rect::from_min_size(ui.cursor().min, Vec2::splat(20.0)),
                Color32::WHITE,
            );
            ui.add_space(22.0);
            let mut vol = volume;
            if crate::widgets::slider_sized(ui, crate::theme::DARK, &mut vol, 0.0..=1.0, 70.0)
                .changed()
            {
                if let Some(player) = state.video_players.get_mut(&item.key) {
                    player.volume = vol;
                    player.muted = vol <= 0.01;
                }
            }
            if mini_chip(ui, crate::theme::DARK, &voice::speed_label(speed)) {
                if let Some(player) = state.video_players.get_mut(&item.key) {
                    player.set_speed(voice::next_speed(speed));
                }
            }
            // Tela cheia da janela (viewport).
            let fullscreen = state.viewer.as_ref().map(|v| v.fullscreen).unwrap_or(false);
            if crate::icons::icon_button(
                ui,
                Icon::ScreenShare,
                34.0,
                Color32::WHITE,
                Color32::from_white_alpha(30),
            )
            .on_hover_text("tela cheia")
            .clicked()
            {
                if let Some(viewer) = &mut state.viewer {
                    viewer.fullscreen = !fullscreen;
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
            }
        });
    });
    MediaEvent::None
}

// ---------------------------------------------------------------------
// Demo (dados p/ integração testar sem servidor)
// ---------------------------------------------------------------------

/// Miniatura PNG gerada (gradiente) p/ demo/testes.
pub fn demo_thumbnail_png(width: u32, height: u32, hue: u8) -> Vec<u8> {
    // Paisagem procedural (céu, sol, montanhas) — fixture de demo
    // com cara de foto, sem asset externo.
    let mut img = image::RgbaImage::new(width, height);
    let shift = f32::from(hue) / 255.0;
    for (x, y, px) in img.enumerate_pixels_mut() {
        let fx = x as f32 / width.max(1) as f32;
        let fy = y as f32 / height.max(1) as f32;
        // Céu: azul profundo no topo → claro no horizonte.
        let mut r = 38.0 + 90.0 * fy + 30.0 * shift;
        let mut g = 84.0 + 80.0 * fy;
        let mut b = 140.0 + 60.0 * fy - 30.0 * shift;
        // Sol.
        let dx = fx - 0.72;
        let dy = (fy - 0.30) * (height as f32 / width.max(1) as f32);
        if dx * dx + dy * dy < 0.012 {
            r = 252.0;
            g = 214.0;
            b = 120.0;
        }
        // Montanhas (duas cristas senoidais).
        let ridge1 = 0.58 + 0.10 * (fx * 9.0 + shift * 6.0).sin();
        let ridge2 = 0.74 + 0.08 * (fx * 13.0 + 2.0).cos();
        if fy > ridge2 {
            r = 34.0;
            g = 74.0;
            b = 58.0;
        } else if fy > ridge1 {
            r = 52.0;
            g = 96.0;
            b = 84.0;
        }
        *px = image::Rgba([
            r.clamp(0.0, 255.0) as u8,
            g.clamp(0.0, 255.0) as u8,
            b.clamp(0.0, 255.0) as u8,
            255,
        ]);
    }
    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    let _ = img.write_to(&mut cursor, image::ImageFormat::Png);
    bytes
}

fn demo_media(kind: MediaKind) -> MediaInfo {
    MediaInfo {
        kind,
        width: Some(1280),
        height: Some(800),
        duration_secs: Some(42.0),
        file_size: Some(3_400_000),
        thumbnail: Some(demo_thumbnail_png(160, 100, 140)),
        thumb_width: Some(160),
        thumb_height: Some(100),
        ..Default::default()
    }
}

/// Mensagens de demo com cada tipo de mídia (foto com legenda,
/// vídeo, voz, documento, GIF, redondo, áudio, spoiler) p/
/// screenshot `TG_DEMO_VIEW=media`.
pub fn demo_media_messages() -> Vec<MessageItem> {
    let voice_demo = crate::voice::demo_recorded_voice();
    let mut voice_media = demo_media(MediaKind::Voice);
    voice_media.voice = true;
    voice_media.duration_secs = Some(voice_demo.duration_secs);
    voice_media.waveform = Some(voice_demo.waveform);
    voice_media.mime_type = Some("audio/ogg".to_string());

    let mut audio_media = demo_media(MediaKind::Audio);
    audio_media.title = Some("Faixa de demo".to_string());
    audio_media.performer = Some("Artista Demo".to_string());
    audio_media.duration_secs = Some(187.0);
    audio_media.mime_type = Some("audio/mpeg".to_string());
    audio_media.thumbnail = None;

    let mut doc_media = demo_media(MediaKind::Document);
    doc_media.file_name = Some("relatorio-final.pdf".to_string());
    doc_media.mime_type = Some("application/pdf".to_string());
    doc_media.thumbnail = None;

    let mut spoiler_media = demo_media(MediaKind::Photo);
    spoiler_media.spoiler = true;

    let mut round_media = demo_media(MediaKind::RoundVideo);
    round_media.round = true;
    round_media.width = Some(400);
    round_media.height = Some(400);
    round_media.duration_secs = Some(18.0);

    let mut photo_media = demo_media(MediaKind::Photo);
    photo_media.width = Some(1280);
    photo_media.height = Some(720);
    photo_media.thumbnail = Some(demo_thumbnail_png(320, 180, 140));
    photo_media.thumb_width = Some(320);
    photo_media.thumb_height = Some(180);

    // (mídia, legenda, outgoing)
    [
        (photo_media, "foto do protótipo, legenda na bolha", false),
        (demo_media(MediaKind::Video), "", true),
        (voice_media, "", false),
        (doc_media, "", true),
        (demo_media(MediaKind::Gif), "", false),
        (round_media, "", true),
        (audio_media, "", false),
        (spoiler_media, "spoiler acima", false),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (media, caption, outgoing))| MessageItem {
        id: 1000 + i as i32,
        text: caption.to_string(),
        outgoing,
        media_label: Some(media.kind.label().to_string()),
        media: Some(media),
        ..Default::default()
    })
    .collect()
}

/// Álbum de demo (5 fotos agrupadas).
pub fn demo_album_items() -> Vec<(String, MediaInfo, Option<PathBuf>)> {
    (0..5)
        .map(|i| {
            let mut media = demo_media(MediaKind::Photo);
            media.thumbnail = Some(demo_thumbnail_png(160, 120, 40 + i * 40));
            (format!("demo-album-{i}"), media, None)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_cases() {
        // Paisagem larga encaixa na largura.
        let s = aspect_fit(1600.0, 900.0, 430.0, 430.0);
        assert!((s.x - 430.0).abs() < 1.0);
        assert!((s.y - 241.9).abs() < 1.0);
        // Retrato encaixa na altura.
        let s = aspect_fit(900.0, 1600.0, 430.0, 430.0);
        assert!((s.y - 430.0).abs() < 1.0);
        // Desconhecido vira quadrado; nunca zero.
        let s = aspect_fit(0.0, 0.0, 430.0, 430.0);
        assert!(s.x > 0.0 && s.y > 0.0);
        // Pequena ganha piso legível sem passar do teto.
        let s = aspect_fit(40.0, 40.0, 430.0, 430.0);
        assert!(s.x >= 100.0 && s.x <= 430.0);
    }

    #[test]
    fn album_layout_counts() {
        assert_eq!(album_layout(0, 430.0, 3.0).len(), 0);
        assert_eq!(album_layout(1, 430.0, 3.0).len(), 1);
        let two = album_layout(2, 430.0, 3.0);
        assert_eq!(two.len(), 2);
        assert!((two[0].2 + two[1].2 + 3.0 - 430.0).abs() < 0.5);
        let three = album_layout(3, 430.0, 3.0);
        assert_eq!(three.len(), 3);
        assert!(three[0].3 > three[1].3); // grande à esquerda
        for n in 4..=10 {
            let rects = album_layout(n, 430.0, 3.0);
            assert_eq!(rects.len(), n, "count {n}");
            for r in &rects {
                assert!(r.0 + r.2 <= 430.5, "estoura largura: {r:?}");
                assert!(r.2 > 0.0 && r.3 > 0.0);
            }
            assert!(album_height(&rects) > 0.0);
        }
    }

    #[test]
    fn album_layout_justified_by_aspect() {
        // 2 paisagens 16:9 lado a lado: altura justificada
        // (430-2)/(2*1.78) ≈ 120, células iguais, gap 2.
        let rects = album_layout_aspects(&[16.0 / 9.0, 16.0 / 9.0], 430.0, 2.0);
        assert_eq!(rects.len(), 2);
        assert!((rects[0].3 - 120.4).abs() < 1.5, "{rects:?}");
        assert!((rects[0].2 + 2.0 + rects[1].2 - 430.0).abs() < 0.5);
        assert_eq!(rects[0].3, rects[1].3);
        // 3 com a 1ª retrato: grande à esquerda + 2 empilhadas.
        let rects = album_layout_aspects(&[0.6, 1.3, 1.3], 430.0, 2.0);
        assert_eq!(rects.len(), 3);
        assert!(rects[0].3 > rects[1].3);
        assert!((rects[1].1 + rects[1].3 + 2.0 - rects[2].1).abs() < 0.5);
        // 5: linhas 2+3 sem estourar a largura.
        let rects = album_layout_aspects(&[1.3; 5], 430.0, 2.0);
        assert_eq!(rects.len(), 5);
        for r in &rects {
            assert!(r.0 + r.2 <= 430.5 && r.2 > 0.0 && r.3 > 0.0, "{r:?}");
        }
        // Foto extrema recorta p/ 1:2 / 2.5:1 na bolha.
        let mut tall = demo_media(MediaKind::Photo);
        tall.width = Some(500);
        tall.height = Some(4000);
        let s = bubble_media_size(&tall, 430.0);
        assert!((s.y / s.x - 2.0).abs() < 0.01, "{s:?}");
        let mut wide = demo_media(MediaKind::Photo);
        wide.width = Some(4000);
        wide.height = Some(500);
        let s = bubble_media_size(&wide, 430.0);
        assert!((s.x / s.y - 2.5).abs() < 0.01, "{s:?}");
    }

    #[test]
    fn mime_icon_cases() {
        assert_eq!(mime_icon(Some("application/pdf"), None), DocIcon::Pdf);
        assert_eq!(mime_icon(None, Some("foto.JPG")), DocIcon::Image);
        assert_eq!(mime_icon(Some("video/mp4"), None), DocIcon::Video);
        assert_eq!(mime_icon(None, Some("musica.flac")), DocIcon::Audio);
        assert_eq!(mime_icon(None, Some("backup.tar.gz")), DocIcon::Archive);
        assert_eq!(mime_icon(None, Some("main.rs")), DocIcon::Code);
        assert_eq!(mime_icon(None, Some("planilha.xlsx")), DocIcon::Spreadsheet);
        assert_eq!(mime_icon(None, Some("app.apk")), DocIcon::Executable);
        assert_eq!(mime_icon(Some("text/plain"), None), DocIcon::Text);
        assert_eq!(mime_icon(None, Some("sem-extensao")), DocIcon::Generic);
    }

    #[test]
    fn file_size_format() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(1500), "1.5 KB");
        assert_eq!(format_file_size(3_400_000), "3.4 MB");
        assert_eq!(format_file_size(-1), "—");
    }

    #[test]
    fn save_path_sanitize_and_unique() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("a<b>:c?.pdf"), "a_b__c_.pdf");
        assert_eq!(sanitize_file_name(""), "arquivo");
        let dir = std::env::temp_dir().join("telegram-rust-media-test");
        let _ = std::fs::create_dir_all(&dir);
        let first = unique_save_path(&dir, "demo-unique.txt");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_save_path(&dir, "demo-unique.txt");
        assert_ne!(first, second);
        assert!(second.to_string_lossy().contains("(1)"));
        let _ = std::fs::remove_file(&first);
    }

    #[test]
    fn texture_cache_eviction_lru() {
        let ctx = egui::Context::default();
        // Teto p/ ~2 texturas 10x10 (400 B cada).
        let mut cache = TextureCache::new(900);
        let img = |ctx: &egui::Context, name: &str| {
            ctx.load_texture(
                name,
                egui::ColorImage::filled([10, 10], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            )
        };
        cache.insert("a", img(&ctx, "a"), 400);
        cache.insert("b", img(&ctx, "b"), 400);
        assert_eq!(cache.len(), 2);
        // Toca "a" (vira a mais recente); inserir "c" evicta "b".
        assert!(cache.get("a").is_some());
        cache.insert("c", img(&ctx, "c"), 400);
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());
        assert!(cache.used_bytes() <= 900);
    }

    #[test]
    fn download_manager_transitions() {
        let mut dm = DownloadManager::new(PathBuf::from("/tmp"));
        assert_eq!(dm.state("k"), DownloadState::NotDownloaded);
        let path = dm.start("k", "foto.jpg", Some(1000));
        assert!(path.ends_with("foto.jpg"));
        dm.progress("k", 500, Some(1000));
        assert_eq!(dm.state("k").fraction(), Some(0.5));
        assert_eq!(dm.active_count(), 1);
        dm.pause("k");
        assert!(matches!(dm.state("k"), DownloadState::Paused { .. }));
        dm.resume("k");
        assert!(dm.state("k").is_active());
        dm.complete("k", PathBuf::from("/tmp/foto.jpg"));
        assert_eq!(dm.state("k").fraction(), Some(1.0));
        dm.cancel("k");
        assert_eq!(dm.state("k"), DownloadState::NotDownloaded);
    }

    #[test]
    fn demo_data_builds() {
        let msgs = demo_media_messages();
        assert_eq!(msgs.len(), 8);
        assert!(msgs.iter().all(|m| m.media.is_some()));
        assert_eq!(demo_album_items().len(), 5);
        assert!(demo_thumbnail_png(8, 8, 1).starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn viewer_navigation_clamps() {
        let items = demo_album_items()
            .into_iter()
            .map(|(key, media, path)| ViewerItem {
                key,
                media,
                caption: String::new(),
                local_path: path,
            })
            .collect();
        let mut viewer = ViewerState::new(items, 99);
        assert_eq!(viewer.index, 4);
        viewer.next();
        assert_eq!(viewer.index, 4);
        viewer.prev();
        assert_eq!(viewer.index, 3);
    }
}

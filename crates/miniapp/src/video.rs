//! Vídeo MP4 (H.264 + AAC) em Rust puro: demux ISO-BMFF próprio,
//! decode de vídeo via `rusty_h264` (BSD-2, `forbid(unsafe)` no
//! core, build escalar sem a feature `asm`) e AAC-LC via
//! `symphonia` (MPL-2.0, `forbid(unsafe)`, sem `opt-simd`).
//!
//! Dois consumidores, um decoder só:
//! - Histórias do app: [`spawn_mp4_decode`] decodifica inteiro
//!   numa thread (header/áudio mono 48 kHz/frames RGBA em ordem
//!   de apresentação por canal limitado).
//! - Elemento `<video>` do mini app: [`VideoPlayer`] seekável
//!   (play/pause/seek/rate/loop, frame corrente RGBA p/
//!   `texImage2D(video)` e `drawImage(video)`, áudio AAC estéreo
//!   p/ o grafo WebAudio) + shim JS [`VIDEO_JS_SHIM`].
//!
//! Suporte real do demux: boxes `ftyp`/`moov`/`mvhd`/`trak`/
//! `tkhd`/`edts`+`elst`/`mdia`/`mdhd`/`hdlr`/`minf`/`stbl`/
//! `stsd` (`avc1`/`avc3`+`avcC`+`colr`, `mp4a`+`esds`), `stts`,
//! `ctts` (v0/v1), `stss`, `stsc`, `stsz`, `stco`/`co64`;
//! tamanhos de box 32/64 bits e `size==0`. Samples AVCC
//! convertidas p/ Annex-B com SPS/PPS nos sync samples, PTS com
//! reordenação B-frame, rotação do `tkhd` e matriz de cor do
//! `colr` (BT.601/709/2020, limited/full).
//!
//! Limitações honestas:
//! - MP4 fragmentado (`moof`/`mvex`, DASH/HLS/MSE) não é
//!   suportado: erro claro. Vídeo só H.264; HEVC/VP9/AV1 dão
//!   erro nomeando o codec. Áudio só AAC-LC ≤2 canais sem SBR.
//! - Anti-DoS do demux: entrada ≤ 64 MiB, ≤ 20 000
//!   samples/trilha, dimensões ≤ 4096×4096, duração ≤ 600 s.
//!   O `<video>` aperta mais (ver `MAX_VIDEO_*`): entrada
//!   ≤ 32 MiB, ≤ 2560×1440, frame ≤ 1280 de lado, áudio
//!   decodificado ≤ 90 s, orçamento de decode por tick.

use std::collections::VecDeque;
use std::io::Read;
use std::sync::mpsc::{sync_channel, Receiver};

const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_SAMPLES_PER_TRACK: usize = 20_000;
const MAX_BOXES: usize = 100_000;
const MAX_DIM: u32 = 4096;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_DURATION_SECS: f64 = 600.0;
/// Taxa do ring de reprodução (pipeline do callmedia).
pub const AUDIO_RATE_HZ: u32 = 48_000;

// ---------------------------------------------------------------------
// Tipos públicos
// ---------------------------------------------------------------------

/// Uma sample da sample table, em ordem de decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mp4Sample {
    pub offset: usize,
    pub size: usize,
    /// Tempo de apresentação em segundos (normalizado, ≥ 0).
    pub pts_secs: f64,
    /// Tempo de decode em segundos.
    pub dts_secs: f64,
    pub duration_secs: f64,
    pub is_sync: bool,
}

/// Trilha de vídeo H.264 demuxada.
#[derive(Clone, Debug)]
pub struct VideoTrack {
    pub width: u32,
    pub height: u32,
    /// Rotação de exibição do `tkhd`: 0, 90, 180 ou 270 (horário).
    pub rotation_deg: u16,
    // Informativo p/ UI/testes; tempos já vêm em segundos.
    #[allow(dead_code)]
    pub timescale: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    /// Bytes do prefixo de tamanho AVCC (1, 2 ou 4).
    pub nal_length_size: usize,
    /// Matriz de cor: 1 = BT.709, 6 = BT.601, 9 = BT.2020.
    pub matrix_coefficients: u16,
    pub full_range: bool,
    pub samples: Vec<Mp4Sample>,
}

/// Trilha de áudio AAC demuxada.
#[derive(Clone, Debug)]
pub struct AudioTrack {
    pub sample_rate: u32,
    pub channels: u16,
    /// AudioSpecificConfig (do `esds`), p/ o decoder AAC.
    pub asc: Vec<u8>,
    #[allow(dead_code)]
    pub timescale: u32,
    pub duration_secs: f64,
    pub samples: Vec<Mp4Sample>,
}

/// Resultado do demux.
#[derive(Clone, Debug)]
pub struct Mp4File {
    pub video: VideoTrack,
    pub audio: Option<AudioTrack>,
    /// Por que não há áudio decodificável (trilha ausente = `None`
    /// sem nota; codec não-AAC = nota p/ a UI mostrar).
    pub audio_note: Option<String>,
    pub duration_secs: f64,
}

/// Cabeçalho enviado antes dos frames (duração real p/ o relógio do
/// player, dimensões já com rotação aplicada).
#[derive(Clone, Debug)]
pub struct Mp4Header {
    // Informativos p/ UI/testes.
    #[allow(dead_code)]
    pub width: u32,
    #[allow(dead_code)]
    pub height: u32,
    pub duration_secs: f64,
    #[allow(dead_code)]
    pub fps: f64,
    pub has_audio: bool,
}

/// Mensagens da thread de decode, em ordem: header, áudio (chunks
/// mono 48 kHz com PTS), frames em ordem de apresentação, fim.
#[derive(Debug)]
pub enum Mp4Msg {
    Header(Mp4Header),
    /// Áudio presente mas não decodificável (vídeo segue sem som).
    AudioNote(String),
    Audio {
        pts_secs: f64,
        mono48: Vec<f32>,
    },
    Frame {
        pts_secs: f64,
        frame: VideoFrame,
    },
    Done,
    Error(String),
}

/// Vídeo+áudio decodificados inteiros (testes e usos síncronos).
#[derive(Debug, Default)]
pub struct DecodedMp4 {
    pub header: Option<Mp4Header>,
    pub audio_note: Option<String>,
    /// (pts, mono 48 kHz) em ordem.
    pub audio: Vec<(f64, Vec<f32>)>,
    /// (pts, frame) em ordem de apresentação.
    pub frames: Vec<(f64, VideoFrame)>,
}

// ---------------------------------------------------------------------
// Leitura de boxes
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct BoxRef {
    typ: [u8; 4],
    /// Início do payload.
    start: usize,
    /// Fim do box (exclusivo).
    end: usize,
}

impl BoxRef {
    fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.start..self.end]
    }
    fn is(&self, typ: &[u8; 4]) -> bool {
        &self.typ == typ
    }
}

fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}
fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
fn be_i32(b: &[u8], at: usize) -> Option<i32> {
    be_u32(b, at).map(|v| v as i32)
}
fn be_u64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8)
        .map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// Lista os boxes filhos de `[start, end)`. Erro em tamanho inválido
/// (truncado/menor que o header) — nunca lê fora dos limites.
fn parse_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    budget: &mut usize,
) -> Result<Vec<BoxRef>, String> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end {
        if end - pos < 8 {
            return Err(format!("box truncado em {pos}"));
        }
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| "boxes demais no MP4".to_string())?;
        let size32 = be_u32(bytes, pos).ok_or("box truncado")? as u64;
        let typ = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        let (size, header) = match size32 {
            1 => (be_u64(bytes, pos + 8).ok_or("largesize truncado")?, 16usize),
            0 => ((end - pos) as u64, 8usize),
            n => (n, 8usize),
        };
        if size < header as u64 {
            return Err(format!(
                "box {} com tamanho inválido {size}",
                String::from_utf8_lossy(&typ)
            ));
        }
        let box_end = pos
            .checked_add(size as usize)
            .filter(|&e| e <= end)
            .ok_or_else(|| {
                format!(
                    "box {} estoura o pai/arquivo",
                    String::from_utf8_lossy(&typ)
                )
            })?;
        out.push(BoxRef {
            typ,
            start: pos + header,
            end: box_end,
        });
        pos = box_end;
    }
    Ok(out)
}

fn find<'a>(boxes: &'a [BoxRef], typ: &[u8; 4]) -> Option<&'a BoxRef> {
    boxes.iter().find(|b| b.is(typ))
}

fn children(bytes: &[u8], parent: &BoxRef, budget: &mut usize) -> Result<Vec<BoxRef>, String> {
    parse_boxes(bytes, parent.start, parent.end, budget)
}

// ---------------------------------------------------------------------
// Demux
// ---------------------------------------------------------------------

/// Demuxa um MP4 progressivo inteiro em memória.
pub fn demux_mp4(bytes: &[u8]) -> Result<Mp4File, String> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "arquivo MP4 grande demais: {} bytes (limite {MAX_INPUT_BYTES})",
            bytes.len()
        ));
    }
    if bytes.len() < 8 {
        return Err("arquivo MP4 vazio/truncado".to_string());
    }
    let mut budget = MAX_BOXES;
    let top = parse_boxes(bytes, 0, bytes.len(), &mut budget)?;
    let moov = find(&top, b"moov").ok_or_else(|| {
        if find(&top, b"moof").is_some() {
            "MP4 fragmentado (moof) não suportado".to_string()
        } else {
            "MP4 sem moov".to_string()
        }
    })?;
    let moov_children = children(bytes, moov, &mut budget)?;
    // mvhd: timescale do filme (p/ empty-edit do elst).
    let movie_timescale = find(&moov_children, b"mvhd")
        .and_then(|mvhd| {
            let p = mvhd.payload(bytes);
            let version = *p.first()?;
            if version == 1 {
                be_u32(p, 20)
            } else {
                be_u32(p, 12)
            }
        })
        .filter(|&t| t > 0)
        .unwrap_or(1000);

    let mut video: Option<VideoTrack> = None;
    let mut audio: Option<AudioTrack> = None;
    let mut audio_note: Option<String> = None;
    let mut video_codec_err: Option<String> = None;

    for trak in moov_children.iter().filter(|b| b.is(b"trak")) {
        let track = parse_track(bytes, trak, movie_timescale, &mut budget)?;
        match track {
            TrackKind::Video(v) => {
                if video.is_none() {
                    video = Some(v);
                }
            }
            TrackKind::Audio(a) => {
                if audio.is_none() {
                    audio = Some(a);
                }
            }
            TrackKind::UnsupportedVideo(codec) => {
                video_codec_err.get_or_insert_with(|| {
                    format!("vídeo {codec} em MP4 sem decoder puro (só H.264/avc1)")
                });
            }
            TrackKind::UnsupportedAudio(codec) => {
                audio_note.get_or_insert_with(|| {
                    format!("áudio {codec} sem decoder puro; tocando sem som")
                });
            }
            TrackKind::Other => {}
        }
    }

    let video = match video {
        Some(v) => v,
        None => {
            return Err(
                video_codec_err.unwrap_or_else(|| "MP4 sem trilha de vídeo H.264".to_string())
            )
        }
    };
    if video.samples.is_empty() {
        return Err("trilha de vídeo sem samples".to_string());
    }
    let duration_secs = video
        .duration_secs
        .max(audio.as_ref().map_or(0.0, |a| a.duration_secs));
    if duration_secs > MAX_DURATION_SECS {
        return Err(format!(
            "vídeo longo demais: {duration_secs:.0}s (limite {MAX_DURATION_SECS:.0}s)"
        ));
    }
    Ok(Mp4File {
        video,
        audio,
        audio_note,
        duration_secs,
    })
}

enum TrackKind {
    Video(VideoTrack),
    Audio(AudioTrack),
    UnsupportedVideo(String),
    UnsupportedAudio(String),
    Other,
}

/// Sample table crua antes de virar offsets/tempos.
struct SampleTable {
    sizes: Vec<u32>,
    durations: Vec<u32>,
    ctts: Vec<i64>,
    sync: Option<Vec<bool>>,
    chunk_offsets: Vec<u64>,
    stsc: Vec<(u32, u32)>, // (first_chunk 1-based, samples_per_chunk)
}

fn parse_track(
    bytes: &[u8],
    trak: &BoxRef,
    movie_timescale: u32,
    budget: &mut usize,
) -> Result<TrackKind, String> {
    let trak_children = children(bytes, trak, budget)?;
    let rotation_deg = find(&trak_children, b"tkhd")
        .map(|tkhd| tkhd_rotation(tkhd.payload(bytes)))
        .unwrap_or(0);
    let empty_edit_delay = find(&trak_children, b"edts")
        .and_then(|edts| children(bytes, edts, budget).ok())
        .and_then(|edts_children| {
            find(&edts_children, b"elst")
                .map(|elst| elst_empty_delay(elst.payload(bytes), movie_timescale))
        })
        .unwrap_or(0.0);

    let Some(mdia) = find(&trak_children, b"mdia") else {
        return Ok(TrackKind::Other);
    };
    let mdia_children = children(bytes, mdia, budget)?;
    let (timescale, _md_duration) = match find(&mdia_children, b"mdhd") {
        Some(mdhd) => {
            let p = mdhd.payload(bytes);
            if p.first() == Some(&1) {
                (be_u32(p, 20).unwrap_or(0), be_u64(p, 24).unwrap_or(0))
            } else {
                (
                    be_u32(p, 12).unwrap_or(0),
                    u64::from(be_u32(p, 16).unwrap_or(0)),
                )
            }
        }
        None => (0, 0),
    };
    if timescale == 0 {
        return Err("trilha com timescale zero".to_string());
    }
    let handler = find(&mdia_children, b"hdlr")
        .and_then(|hdlr| hdlr.payload(bytes).get(8..12))
        .map(|s| [s[0], s[1], s[2], s[3]]);
    let Some(minf) = find(&mdia_children, b"minf") else {
        return Ok(TrackKind::Other);
    };
    let minf_children = children(bytes, minf, budget)?;
    let Some(stbl) = find(&minf_children, b"stbl") else {
        return Ok(TrackKind::Other);
    };
    let stbl_children = children(bytes, stbl, budget)?;
    let Some(stsd) = find(&stbl_children, b"stsd") else {
        return Ok(TrackKind::Other);
    };
    // stsd: version/flags + entry_count, depois as entries (boxes).
    let entry_boxes = parse_boxes(bytes, stsd.start + 8, stsd.end, budget)?;
    let Some(entry) = entry_boxes.first() else {
        return Ok(TrackKind::Other);
    };
    let codec = String::from_utf8_lossy(&entry.typ).into_owned();
    let is_video = handler == Some(*b"vide")
        || matches!(
            entry.typ,
            [b'a', b'v', b'c', b'1'] | [b'h', b'v', b'c', b'1']
        );
    let is_audio = handler == Some(*b"soun") || entry.is(b"mp4a");

    if is_video && !entry.is(b"avc1") && !entry.is(b"avc3") {
        return Ok(TrackKind::UnsupportedVideo(codec));
    }
    if is_audio && !entry.is(b"mp4a") {
        return Ok(TrackKind::UnsupportedAudio(codec));
    }
    if !is_video && !is_audio {
        return Ok(TrackKind::Other);
    }

    let table = parse_sample_table(bytes, &stbl_children, budget)?;
    let samples = build_samples(bytes.len(), &table, timescale, empty_edit_delay)?;
    let duration_secs = samples
        .iter()
        .map(|s| s.pts_secs + s.duration_secs)
        .fold(0.0f64, f64::max);

    if is_video {
        // VisualSampleEntry: filhos começam 78 bytes após o payload
        // (SampleEntry 8 + campos visuais 70).
        let p = entry.payload(bytes);
        let width = u32::from(be_u16(p, 24).unwrap_or(0));
        let height = u32::from(be_u16(p, 26).unwrap_or(0));
        if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
            return Err(format!("dimensões de vídeo inválidas: {width}x{height}"));
        }
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err(format!("vídeo grande demais: {width}x{height}"));
        }
        let child_start = (entry.start + 78).min(entry.end);
        let entry_children = parse_boxes(bytes, child_start, entry.end, budget)?;
        let avcc =
            find(&entry_children, b"avcC").ok_or_else(|| "avc1 sem avcC (SPS/PPS)".to_string())?;
        let (sps, pps, nal_length_size) = parse_avcc(avcc.payload(bytes))?;
        let (matrix_coefficients, full_range) = match find(&entry_children, b"colr") {
            Some(colr) => parse_colr(colr.payload(bytes), width, height),
            None => default_color(width, height),
        };
        let fps = if duration_secs > 0.0 {
            samples.len() as f64 / duration_secs
        } else {
            0.0
        };
        Ok(TrackKind::Video(VideoTrack {
            width,
            height,
            rotation_deg,
            timescale,
            duration_secs,
            fps,
            sps,
            pps,
            nal_length_size,
            matrix_coefficients,
            full_range,
            samples,
        }))
    } else {
        // AudioSampleEntry v0: filhos em +36 da entry; v1 tem 16
        // bytes extras (samplesPerPacket etc.).
        let p = entry.payload(bytes);
        let version = be_u16(p, 8).unwrap_or(0);
        let channels = be_u16(p, 16).unwrap_or(0);
        let sample_rate = be_u32(p, 24).unwrap_or(0) >> 16;
        let entry_start = entry.start - 8;
        let child_offset = if version == 1 { 52 } else { 36 };
        let child_start = (entry_start + child_offset).min(entry.end);
        let entry_children = parse_boxes(bytes, child_start, entry.end, budget)?;
        let Some(esds) = find(&entry_children, b"esds") else {
            return Ok(TrackKind::UnsupportedAudio("mp4a sem esds".to_string()));
        };
        let (object_type, asc) = parse_esds(esds.payload(bytes))?;
        // 0x40 = AAC (ISO 14496-3); 0x67/0x68 = AAC legado MPEG-2.
        if !matches!(object_type, 0x40 | 0x67 | 0x68) {
            return Ok(TrackKind::UnsupportedAudio(format!(
                "mp4a objeto 0x{object_type:02x}"
            )));
        }
        let asc = asc.ok_or_else(|| "esds sem AudioSpecificConfig".to_string())?;
        Ok(TrackKind::Audio(AudioTrack {
            sample_rate: if sample_rate > 0 {
                sample_rate
            } else {
                timescale
            },
            channels,
            asc,
            timescale,
            duration_secs,
            samples,
        }))
    }
}

/// Rotação (graus horários) da matriz do tkhd.
fn tkhd_rotation(p: &[u8]) -> u16 {
    let matrix_at = if p.first() == Some(&1) { 52 } else { 40 };
    let get = |i: usize| be_i32(p, matrix_at + i * 4).unwrap_or(0);
    // Matriz 3x3 em 16.16 (última coluna 2.30): a,b,u / c,d,v / x,y,w.
    let (a, b, c, d) = (get(0), get(1), get(3), get(4));
    let one = 1 << 16;
    match (a, b, c, d) {
        (x, 0, 0, y) if x == one && y == one => 0,
        (0, x, y, 0) if x == one && y == -one => 90,
        (x, 0, 0, y) if x == -one && y == -one => 180,
        (0, x, y, 0) if x == -one && y == one => 270,
        _ => 0,
    }
}

/// Atraso (s) dos empty-edits iniciais do elst (media_time == -1).
/// O media_time de edits normais é absorvido pela normalização do
/// PTS mínimo em [`build_samples`].
fn elst_empty_delay(p: &[u8], movie_timescale: u32) -> f64 {
    let version = p.first().copied().unwrap_or(0);
    let count = be_u32(p, 4).unwrap_or(0) as usize;
    let mut delay = 0.0;
    let mut at = 8usize;
    for _ in 0..count.min(1024) {
        let (segment_duration, media_time) = if version == 1 {
            (
                be_u64(p, at).unwrap_or(0),
                be_u64(p, at + 8).map(|v| v as i64).unwrap_or(0),
            )
        } else {
            (
                u64::from(be_u32(p, at).unwrap_or(0)),
                i64::from(be_i32(p, at + 4).unwrap_or(0)),
            )
        };
        if media_time == -1 {
            delay += segment_duration as f64 / f64::from(movie_timescale.max(1));
        } else {
            break;
        }
        at += if version == 1 { 20 } else { 12 };
    }
    delay.min(MAX_DURATION_SECS)
}

fn parse_sample_table(
    bytes: &[u8],
    stbl: &[BoxRef],
    budget: &mut usize,
) -> Result<SampleTable, String> {
    let _ = budget;
    // stsz
    let stsz = find(stbl, b"stsz").ok_or("stbl sem stsz")?;
    let p = stsz.payload(bytes);
    let fixed_size = be_u32(p, 4).unwrap_or(0);
    let count = be_u32(p, 8).unwrap_or(0) as usize;
    if count > MAX_SAMPLES_PER_TRACK {
        return Err(format!(
            "samples demais na trilha: {count} (limite {MAX_SAMPLES_PER_TRACK})"
        ));
    }
    let mut sizes = Vec::with_capacity(count);
    for i in 0..count {
        let size = if fixed_size > 0 {
            fixed_size
        } else {
            be_u32(p, 12 + i * 4).ok_or("stsz truncado")?
        };
        sizes.push(size);
    }
    // stts -> durações por sample
    let mut durations = vec![0u32; count];
    if let Some(stts) = find(stbl, b"stts") {
        let p = stts.payload(bytes);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        let mut idx = 0usize;
        for e in 0..entries {
            let run = be_u32(p, 8 + e * 8).ok_or("stts truncado")? as usize;
            let delta = be_u32(p, 12 + e * 8).ok_or("stts truncado")?;
            for _ in 0..run {
                if idx >= count {
                    break;
                }
                durations[idx] = delta;
                idx += 1;
            }
        }
    }
    // ctts -> offsets de apresentação
    let mut ctts = vec![0i64; count];
    if let Some(ctts_box) = find(stbl, b"ctts") {
        let p = ctts_box.payload(bytes);
        let version = p.first().copied().unwrap_or(0);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        let mut idx = 0usize;
        for e in 0..entries {
            let run = be_u32(p, 8 + e * 8).ok_or("ctts truncado")? as usize;
            let raw = be_u32(p, 12 + e * 8).ok_or("ctts truncado")?;
            let offset = if version == 1 {
                i64::from(raw as i32)
            } else {
                i64::from(raw)
            };
            for _ in 0..run {
                if idx >= count {
                    break;
                }
                ctts[idx] = offset;
                idx += 1;
            }
        }
    }
    // stss -> sync samples (ausente = todas sync)
    let sync = find(stbl, b"stss").map(|stss| {
        let p = stss.payload(bytes);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        let mut flags = vec![false; count];
        for e in 0..entries {
            if let Some(n) = be_u32(p, 8 + e * 4) {
                if n >= 1 && (n as usize) <= count {
                    flags[n as usize - 1] = true;
                }
            }
        }
        flags
    });
    // stsc
    let mut stsc = Vec::new();
    if let Some(stsc_box) = find(stbl, b"stsc") {
        let p = stsc_box.payload(bytes);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        if entries > MAX_SAMPLES_PER_TRACK {
            return Err("stsc grande demais".to_string());
        }
        for e in 0..entries {
            let first_chunk = be_u32(p, 8 + e * 12).ok_or("stsc truncado")?;
            let per_chunk = be_u32(p, 12 + e * 12).ok_or("stsc truncado")?;
            stsc.push((first_chunk, per_chunk));
        }
    }
    // stco/co64
    let mut chunk_offsets = Vec::new();
    if let Some(stco) = find(stbl, b"stco") {
        let p = stco.payload(bytes);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        if entries > MAX_SAMPLES_PER_TRACK {
            return Err("stco grande demais".to_string());
        }
        for e in 0..entries {
            chunk_offsets.push(u64::from(be_u32(p, 8 + e * 4).ok_or("stco truncado")?));
        }
    } else if let Some(co64) = find(stbl, b"co64") {
        let p = co64.payload(bytes);
        let entries = be_u32(p, 4).unwrap_or(0) as usize;
        if entries > MAX_SAMPLES_PER_TRACK {
            return Err("co64 grande demais".to_string());
        }
        for e in 0..entries {
            chunk_offsets.push(be_u64(p, 8 + e * 8).ok_or("co64 truncado")?);
        }
    }
    if chunk_offsets.is_empty() && count > 0 {
        return Err("stbl sem stco/co64".to_string());
    }
    Ok(SampleTable {
        sizes,
        durations,
        ctts,
        sync,
        chunk_offsets,
        stsc,
    })
}

/// Junta stsc+stco+stsz em offsets e stts+ctts em tempos.
fn build_samples(
    file_len: usize,
    table: &SampleTable,
    timescale: u32,
    empty_edit_delay: f64,
) -> Result<Vec<Mp4Sample>, String> {
    let count = table.sizes.len();
    let mut offsets = vec![0usize; count];
    let mut sample_idx = 0usize;
    for (chunk_idx, &chunk_offset) in table.chunk_offsets.iter().enumerate() {
        let chunk_no = chunk_idx as u32 + 1;
        // Última entrada stsc com first_chunk <= chunk_no.
        let per_chunk = table
            .stsc
            .iter()
            .rev()
            .find(|&&(first, _)| first <= chunk_no)
            .map(|&(_, per)| per)
            .unwrap_or(0) as usize;
        let mut at = chunk_offset;
        for _ in 0..per_chunk {
            if sample_idx >= count {
                break;
            }
            offsets[sample_idx] =
                usize::try_from(at).map_err(|_| "offset de sample grande demais".to_string())?;
            at += u64::from(table.sizes[sample_idx]);
            sample_idx += 1;
        }
        if sample_idx >= count {
            break;
        }
    }
    if sample_idx < count {
        return Err(format!(
            "sample table cobre {sample_idx} de {count} samples"
        ));
    }
    let ts = f64::from(timescale);
    let mut dts_ticks: i64 = 0;
    let mut raw: Vec<(i64, i64, u32)> = Vec::with_capacity(count); // (dts, pts, dur)
    let mut min_pts: i64 = i64::MAX;
    for i in 0..count {
        let pts = dts_ticks + table.ctts[i];
        min_pts = min_pts.min(pts);
        raw.push((dts_ticks, pts, table.durations[i]));
        dts_ticks += i64::from(table.durations[i]);
    }
    if count == 0 {
        min_pts = 0;
    }
    let mut samples = Vec::with_capacity(count);
    for (i, &(dts, pts, dur)) in raw.iter().enumerate() {
        let offset = offsets[i];
        let size = table.sizes[i] as usize;
        if offset.checked_add(size).is_none_or(|end| end > file_len) {
            return Err(format!("sample {i} fora do arquivo"));
        }
        samples.push(Mp4Sample {
            offset,
            size,
            pts_secs: (pts - min_pts) as f64 / ts + empty_edit_delay,
            dts_secs: (dts - min_pts) as f64 / ts + empty_edit_delay,
            duration_secs: f64::from(dur) / ts,
            is_sync: table.sync.as_ref().is_none_or(|flags| flags[i]),
        });
    }
    Ok(samples)
}

/// avcC -> (SPSs, PPSs, nal_length_size).
type AvccParams = (Vec<Vec<u8>>, Vec<Vec<u8>>, usize);

fn parse_avcc(p: &[u8]) -> Result<AvccParams, String> {
    if p.len() < 7 {
        return Err("avcC truncado".to_string());
    }
    let nal_length_size = usize::from(p[4] & 0x03) + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(format!("nal_length_size {nal_length_size} não suportado"));
    }
    let mut at = 5usize;
    let num_sps = usize::from(p[at] & 0x1f);
    at += 1;
    let mut sps = Vec::new();
    for _ in 0..num_sps {
        let len = usize::from(be_u16(p, at).ok_or("avcC SPS truncado")?);
        at += 2;
        let nal = p
            .get(at..at + len)
            .ok_or("avcC SPS estoura o box")?
            .to_vec();
        at += len;
        sps.push(nal);
    }
    let num_pps = usize::from(*p.get(at).ok_or("avcC sem PPS")?);
    at += 1;
    let mut pps = Vec::new();
    for _ in 0..num_pps {
        let len = usize::from(be_u16(p, at).ok_or("avcC PPS truncado")?);
        at += 2;
        let nal = p
            .get(at..at + len)
            .ok_or("avcC PPS estoura o box")?
            .to_vec();
        at += len;
        pps.push(nal);
    }
    if sps.is_empty() || pps.is_empty() {
        return Err("avcC sem SPS/PPS".to_string());
    }
    Ok((sps, pps, nal_length_size))
}

fn default_color(width: u32, height: u32) -> (u16, bool) {
    // Sem colr/VUI: convenção dos players — 709 p/ HD, 601 p/ SD.
    if width >= 1280 || height >= 720 {
        (1, false)
    } else {
        (6, false)
    }
}

/// colr nclx -> (matrix_coefficients, full_range).
fn parse_colr(p: &[u8], width: u32, height: u32) -> (u16, bool) {
    if p.len() >= 11 && &p[0..4] == b"nclx" {
        let matrix = be_u16(p, 8).unwrap_or(2);
        let full_range = p[10] >> 7 == 1;
        if matches!(matrix, 1 | 5 | 6 | 9) {
            return (matrix, full_range);
        }
    }
    default_color(width, height)
}

/// esds -> (objectTypeIndication, AudioSpecificConfig).
fn parse_esds(p: &[u8]) -> Result<(u8, Option<Vec<u8>>), String> {
    // version/flags (4) + descritores aninhados tag+len.
    fn read_desc(p: &[u8], at: &mut usize) -> Option<(u8, usize, usize)> {
        let tag = *p.get(*at)?;
        *at += 1;
        let mut len: usize = 0;
        for _ in 0..4 {
            let b = *p.get(*at)?;
            *at += 1;
            len = (len << 7) | usize::from(b & 0x7f);
            if b & 0x80 == 0 {
                break;
            }
        }
        let start = *at;
        if start.checked_add(len).is_none_or(|end| end > p.len()) {
            return None;
        }
        *at = start + len;
        Some((tag, start, len))
    }
    fn walk(p: &[u8], start: usize, end: usize, depth: usize) -> (Option<u8>, Option<Vec<u8>>) {
        let mut object_type = None;
        let mut asc = None;
        let mut at = start;
        while at < end && depth < 6 {
            let Some((tag, dstart, dlen)) = read_desc(&p[..end], &mut at) else {
                break;
            };
            match tag {
                0x03 => {
                    // ES_Descriptor: ES_ID(2) + flags(1) [+ campos] + filhos.
                    let mut inner = dstart + 3;
                    if let Some(flags) = p.get(dstart + 2) {
                        if flags & 0x80 != 0 {
                            inner += 2; // streamDependence
                        }
                        if flags & 0x40 != 0 {
                            // URL: len(1) + bytes
                            inner += 1 + usize::from(p.get(inner).copied().unwrap_or(0));
                        }
                        if flags & 0x20 != 0 {
                            inner += 2; // OCR
                        }
                    }
                    let (ot, a) = walk(p, inner.min(dstart + dlen), dstart + dlen, depth + 1);
                    object_type = object_type.or(ot);
                    asc = asc.or(a);
                }
                0x04 => {
                    // DecoderConfigDescriptor: objectType(1) + streamType(1)
                    // + bufferSizeDB(3) + maxBitrate(4) + avgBitrate(4)
                    // + filhos (0x05).
                    object_type = p.get(dstart).copied();
                    let (ot, a) = walk(
                        p,
                        (dstart + 13).min(dstart + dlen),
                        dstart + dlen,
                        depth + 1,
                    );
                    object_type = object_type.or(ot);
                    asc = asc.or(a);
                }
                0x05 => {
                    asc = Some(p[dstart..dstart + dlen].to_vec());
                }
                _ => {}
            }
        }
        (object_type, asc)
    }
    if p.len() < 5 {
        return Err("esds truncado".to_string());
    }
    let (object_type, asc) = walk(p, 4, p.len(), 0);
    Ok((object_type.unwrap_or(0), asc))
}

/// Converte uma sample AVCC p/ Annex-B; prepende SPS/PPS se pedido
/// (sync samples, p/ o decoder sempre ter os parâmetros).
pub fn sample_annex_b(
    bytes: &[u8],
    track: &VideoTrack,
    sample: &Mp4Sample,
    prepend_params: bool,
) -> Result<Vec<u8>, String> {
    let data = bytes
        .get(sample.offset..sample.offset + sample.size)
        .ok_or("sample fora do arquivo")?;
    let mut out = Vec::with_capacity(data.len() + 64);
    if prepend_params {
        for nal in track.sps.iter().chain(track.pps.iter()) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
    let mut at = 0usize;
    while at < data.len() {
        let len = match track.nal_length_size {
            1 => usize::from(*data.get(at).ok_or("NAL truncado")?),
            2 => usize::from(be_u16(data, at).ok_or("NAL truncado")?),
            _ => be_u32(data, at).ok_or("NAL truncado")? as usize,
        };
        at += track.nal_length_size;
        let nal = data.get(at..at + len).ok_or("NAL estoura a sample")?;
        if !nal.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        at += len;
    }
    Ok(out)
}

// ---------------------------------------------------------------------
// Decode (thread + síncrono p/ testes)
// ---------------------------------------------------------------------

/// Sobe a thread de decode de um arquivo local. Canal limitado: se a
/// UI parar de consumir (pausa/fechou), a thread bloqueia no envio e
/// morre limpa quando o receiver é dropado.
pub fn spawn_mp4_decode(path: String, max_size: u32) -> Receiver<Mp4Msg> {
    let (tx, rx) = sync_channel::<Mp4Msg>(16);
    std::thread::spawn(move || {
        let result = read_capped(&path)
            .and_then(|bytes| decode_mp4_with(&bytes, max_size, &mut |msg| tx.send(msg).is_ok()));
        match result {
            Ok(()) => {
                let _ = tx.send(Mp4Msg::Done);
            }
            Err(e) => {
                let _ = tx.send(Mp4Msg::Error(e));
            }
        }
    });
    rx
}

fn read_capped(path: &str) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("ler vídeo: {e}"))?;
    let mut bytes = Vec::new();
    file.take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("ler vídeo: {e}"))?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "arquivo MP4 grande demais (limite {MAX_INPUT_BYTES} bytes)"
        ));
    }
    Ok(bytes)
}

/// Decodifica inteiro de forma síncrona (testes).
pub fn decode_mp4(bytes: &[u8], max_size: u32) -> Result<DecodedMp4, String> {
    let mut out = DecodedMp4::default();
    decode_mp4_with(bytes, max_size, &mut |msg| {
        match msg {
            Mp4Msg::Header(h) => out.header = Some(h),
            Mp4Msg::AudioNote(n) => out.audio_note = Some(n),
            Mp4Msg::Audio { pts_secs, mono48 } => out.audio.push((pts_secs, mono48)),
            Mp4Msg::Frame { pts_secs, frame } => out.frames.push((pts_secs, frame)),
            Mp4Msg::Done | Mp4Msg::Error(_) => {}
        }
        true
    })?;
    Ok(out)
}

/// Núcleo: demux + áudio + vídeo, emitindo pelo `sink` (retornar
/// `false` aborta limpo — receiver fechado).
fn decode_mp4_with(
    bytes: &[u8],
    max_size: u32,
    sink: &mut dyn FnMut(Mp4Msg) -> bool,
) -> Result<(), String> {
    let file = demux_mp4(bytes)?;
    let (disp_w, disp_h) = if matches!(file.video.rotation_deg, 90 | 270) {
        (file.video.height, file.video.width)
    } else {
        (file.video.width, file.video.height)
    };
    if !sink(Mp4Msg::Header(Mp4Header {
        width: disp_w,
        height: disp_h,
        duration_secs: file.duration_secs,
        fps: file.video.fps,
        has_audio: file.audio.is_some(),
    })) {
        return Ok(());
    }
    if let Some(note) = &file.audio_note {
        if !sink(Mp4Msg::AudioNote(note.clone())) {
            return Ok(());
        }
    }
    if let Some(audio) = &file.audio {
        match decode_aac_track(bytes, audio, sink) {
            Ok(true) => {}
            Ok(false) => return Ok(()), // sink fechou
            Err(e) => {
                if !sink(Mp4Msg::AudioNote(format!(
                    "áudio AAC não decodificou ({e}); tocando sem som"
                ))) {
                    return Ok(());
                }
            }
        }
    }
    decode_video_track(bytes, &file.video, max_size, sink)
}

/// AAC-LC -> chunks mono 48 kHz com PTS. `Ok(false)` = sink fechou.
fn decode_aac_track(
    bytes: &[u8],
    track: &AudioTrack,
    sink: &mut dyn FnMut(Mp4Msg) -> bool,
) -> Result<bool, String> {
    use symphonia::core::audio::{Channels, Position};
    use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
    use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
    use symphonia::core::packet::PacketRef;
    use symphonia::core::units::{Duration as SymDuration, Timestamp};
    use symphonia::default::codecs::AacDecoder;

    let channels = match track.channels {
        1 => Channels::Positioned(Position::FRONT_CENTER),
        2 => Channels::Positioned(Position::FRONT_LEFT | Position::FRONT_RIGHT),
        n => return Err(format!("{n} canais (só mono/estéreo)")),
    };
    let mut params = AudioCodecParameters::new();
    params
        .for_codec(CODEC_ID_AAC)
        .with_sample_rate(track.sample_rate)
        .with_channels(channels)
        .with_extra_data(track.asc.clone().into_boxed_slice());
    let mut decoder = AacDecoder::try_new(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("AAC: {e}"))?;

    // Resampler linear com estado (mesma qualidade da borda cpal do
    // callmedia) p/ a taxa do ring, já em mono.
    let mut resampler = LinearResampler::new(track.sample_rate, AUDIO_RATE_HZ);
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut out48: Vec<f32> = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        let data = bytes
            .get(sample.offset..sample.offset + sample.size)
            .ok_or("sample de áudio fora do arquivo")?;
        let packet = PacketRef::new(
            0,
            Timestamp::new(i as i64 * 1024),
            SymDuration::new(1024),
            data,
        );
        use symphonia::core::codecs::audio::AudioDecoder;
        let buffer = decoder
            .decode_ref(&packet)
            .map_err(|e| format!("AAC frame {i}: {e}"))?;
        interleaved.clear();
        buffer.copy_to_vec_interleaved::<f32>(&mut interleaved);
        let chans = buffer.spec().channels().count().max(1);
        mono.clear();
        for frame in interleaved.chunks(chans) {
            mono.push(frame.iter().sum::<f32>() / frame.len() as f32);
        }
        out48.clear();
        resampler.process(&mono, &mut out48);
        if !out48.is_empty()
            && !sink(Mp4Msg::Audio {
                pts_secs: sample.pts_secs,
                mono48: std::mem::take(&mut out48),
            })
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Resample linear mono com fase contínua entre chunks.
struct LinearResampler {
    step: f64,
    pos: f64,
    last: f32,
}

impl LinearResampler {
    fn new(from_hz: u32, to_hz: u32) -> Self {
        LinearResampler {
            step: f64::from(from_hz.max(1)) / f64::from(to_hz.max(1)),
            pos: 0.0,
            last: 0.0,
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < f64::EPSILON {
            out.extend_from_slice(input);
            if let Some(&last) = input.last() {
                self.last = last;
            }
            return;
        }
        // Amostras de entrada indexadas a partir de -1 (= `last`).
        let mut x = self.pos;
        while x < input.len() as f64 {
            let i = x.floor() as i64;
            let frac = (x - i as f64) as f32;
            let a = if i < 0 { self.last } else { input[i as usize] };
            let b = input.get((i + 1) as usize).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
            x += self.step;
        }
        self.pos = x - input.len() as f64;
        if let Some(&last) = input.last() {
            self.last = last;
        }
    }
}

/// H.264 -> frames RGBA em ordem de apresentação, com buffer de
/// reordenação limitado pelo watermark de DTS.
fn decode_video_track(
    bytes: &[u8],
    track: &VideoTrack,
    max_size: u32,
    sink: &mut dyn FnMut(Mp4Msg) -> bool,
) -> Result<(), String> {
    let mut decoder = rusty_h264::Decoder::new();
    // PTS (ordem de decode) das samples ainda sem frame devolvido.
    let mut pending_pts: VecDeque<f64> = VecDeque::new();
    // Frames decodificados aguardando o watermark, ordenados por PTS.
    let mut reorder: Vec<(f64, VideoFrame)> = Vec::new();
    let min_offset = track
        .samples
        .iter()
        .map(|s| s.pts_secs - s.dts_secs)
        .fold(f64::INFINITY, f64::min);
    let mut emitted = 0usize;

    let mut emit_ready = |reorder: &mut Vec<(f64, VideoFrame)>,
                          watermark: f64,
                          sink: &mut dyn FnMut(Mp4Msg) -> bool|
     -> bool {
        reorder.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut split = 0;
        while split < reorder.len() && reorder[split].0 < watermark - 1e-9 {
            split += 1;
        }
        for (pts_secs, frame) in reorder.drain(..split) {
            emitted += 1;
            if !sink(Mp4Msg::Frame { pts_secs, frame }) {
                return false;
            }
        }
        true
    };

    for (i, sample) in track.samples.iter().enumerate() {
        // Qualquer frame futuro tem PTS >= dts_atual + min_offset:
        // o que está abaixo disso já pode sair em ordem.
        if !emit_ready(&mut reorder, sample.dts_secs + min_offset, sink) {
            return Ok(());
        }
        let annex_b = sample_annex_b(bytes, track, sample, sample.is_sync || i == 0)?;
        pending_pts.push_back(sample.pts_secs);
        let decoded = decoder
            .decode(&annex_b)
            .map_err(|e| format!("H.264 frame {i}: {e:?}"))?;
        if let Some(yuv) = decoded {
            let pts = pending_pts.pop_front().unwrap_or(sample.pts_secs);
            reorder.push((pts, yuv_to_rgba(&yuv, track, max_size)?));
        }
    }
    while let Some(yuv) = decoder.flush() {
        let pts = pending_pts.pop_front().unwrap_or(track.duration_secs);
        reorder.push((pts, yuv_to_rgba(&yuv, track, max_size)?));
    }
    if !emit_ready(&mut reorder, f64::INFINITY, sink) {
        return Ok(());
    }
    if emitted == 0 {
        return Err("H.264 não produziu nenhum frame".to_string());
    }
    Ok(())
}

/// YUV 4:2:0 -> RGBA (matriz/range da trilha), rotação e downscale.
fn yuv_to_rgba(
    yuv: &rusty_h264::YuvFrame,
    track: &VideoTrack,
    max_size: u32,
) -> Result<VideoFrame, String> {
    let (w, h) = (yuv.width, yuv.height);
    if w == 0 || h == 0 || w > MAX_DIM as usize || h > MAX_DIM as usize {
        return Err(format!("frame H.264 com dimensões inválidas: {w}x{h}"));
    }
    if yuv.y.len() < w * h || yuv.u.len() < (w / 2) * (h / 2) || yuv.v.len() < (w / 2) * (h / 2) {
        return Err("frame H.264 com planos curtos".to_string());
    }
    // Coeficientes Kr/Kb por matriz.
    let (kr, kb): (f32, f32) = match track.matrix_coefficients {
        1 => (0.2126, 0.0722), // BT.709
        9 => (0.2627, 0.0593), // BT.2020
        _ => (0.299, 0.114),   // BT.601 (5/6 e fallback)
    };
    let mut rgba = vec![0u8; w * h * 4];
    for row in 0..h {
        for col in 0..w {
            let yv = f32::from(yuv.y[row * w + col]);
            let ci = (row / 2) * (w / 2) + col / 2;
            let (uv, vv) = (f32::from(yuv.u[ci]), f32::from(yuv.v[ci]));
            let (y, u, v) = if track.full_range {
                (yv / 255.0, (uv - 128.0) / 255.0, (vv - 128.0) / 255.0)
            } else {
                (
                    (yv - 16.0) / 219.0,
                    (uv - 128.0) / 224.0,
                    (vv - 128.0) / 224.0,
                )
            };
            let r = y + 2.0 * (1.0 - kr) * v;
            let b = y + 2.0 * (1.0 - kb) * u;
            let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
            let at = (row * w + col) * 4;
            rgba[at] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[at + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[at + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[at + 3] = 255;
        }
    }
    let frame = VideoFrame {
        width: w as u32,
        height: h as u32,
        rgba,
    };
    let frame = rotate_rgba(frame, track.rotation_deg);
    Ok(downscale_rgba(frame, max_size))
}

fn rotate_rgba(frame: VideoFrame, rotation_deg: u16) -> VideoFrame {
    if !matches!(rotation_deg, 90 | 180 | 270) {
        return frame;
    }
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (nw, nh) = if rotation_deg == 180 { (w, h) } else { (h, w) };
    let mut rgba = vec![0u8; nw * nh * 4];
    for row in 0..h {
        for col in 0..w {
            let (ncol, nrow) = match rotation_deg {
                90 => (h - 1 - row, col),
                180 => (w - 1 - col, h - 1 - row),
                _ => (row, w - 1 - col), // 270
            };
            let src = (row * w + col) * 4;
            let dst = (nrow * nw + ncol) * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    VideoFrame {
        width: nw as u32,
        height: nh as u32,
        rgba,
    }
}

/// Downscale bilinear p/ o lado maior caber em `max_size`
/// (0 = sem downscale, nunca upscale).
fn downscale_rgba(frame: VideoFrame, max_size: u32) -> VideoFrame {
    if max_size == 0 || frame.width.max(frame.height) <= max_size {
        return frame;
    }
    let scale = f64::from(max_size) / f64::from(frame.width.max(frame.height));
    let nw = ((f64::from(frame.width) * scale).round() as u32).max(1);
    let nh = ((f64::from(frame.height) * scale).round() as u32).max(1);
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut rgba = vec![0u8; nw as usize * nh as usize * 4];
    for row in 0..nh as usize {
        let sy = (row as f64 + 0.5) * h as f64 / nh as f64 - 0.5;
        let y0 = sy.floor().clamp(0.0, (h - 1) as f64) as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = (sy - y0 as f64).clamp(0.0, 1.0) as f32;
        for col in 0..nw as usize {
            let sx = (col as f64 + 0.5) * w as f64 / nw as f64 - 0.5;
            let x0 = sx.floor().clamp(0.0, (w - 1) as f64) as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = (sx - x0 as f64).clamp(0.0, 1.0) as f32;
            let dst = (row * nw as usize + col) * 4;
            for ch in 0..4 {
                let p = |x: usize, y: usize| f32::from(frame.rgba[(y * w + x) * 4 + ch]);
                let top = p(x0, y0) + (p(x1, y0) - p(x0, y0)) * fx;
                let bottom = p(x0, y1) + (p(x1, y1) - p(x0, y1)) * fx;
                rgba[dst + ch] = (top + (bottom - top) * fy).round() as u8;
            }
        }
    }
    VideoFrame {
        width: nw,
        height: nh,
        rgba,
    }
}

// ---------------------------------------------------------------------
// Player seekável p/ o elemento <video> do mini app
// ---------------------------------------------------------------------

/// Tetos do `<video>` do mini app (menores que os das histórias:
/// a página é código de terceiro e pode ter vários vídeos).
pub const MAX_VIDEO_INPUT_BYTES: usize = 32 * 1024 * 1024;
/// Lado maior do frame entregue (downscale bilinear acima disso;
/// `videoWidth`/`videoHeight` reportam o tamanho intrínseco).
pub const MAX_VIDEO_FRAME_SIDE: u32 = 1280;
/// Pixels intrínsecos máximos (2560×1440): decode H.264 software
/// acima disso travaria o tick do motor.
pub const MAX_VIDEO_PIXELS: u64 = 2560 * 1440;
/// Áudio AAC decodificado inteiro p/ o grafo WebAudio: acima
/// disso o vídeo toca sem som (nota em [`VideoPlayer::audio_note`]).
pub const MAX_VIDEO_AUDIO_SECS: f64 = 90.0;
/// Orçamento de decode por avanço, em pixels de frame: a 720p
/// são ~9 samples/tick, a 1440p o mínimo de 2 — o frame pode
/// atrasar em vídeo pesado, mas o tick nunca trava.
const DECODE_PIXEL_BUDGET: u64 = 8_388_608;
const MIN_DECODE_PER_ADVANCE: usize = 2;
const MAX_DECODE_PER_ADVANCE: usize = 90;
/// Seek pode decodificar mais (descartando até o alvo), mas com
/// teto: seek p/ longe num GOP gigante completa nos ticks
/// seguintes em vez de travar a página.
const MAX_DECODE_PER_SEEK: usize = 900;

/// Frame RGBA decodificado (origem no topo, alpha opaco).
#[derive(Clone, Debug, PartialEq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl VideoFrame {
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = ((y * self.width + x) * 4) as usize;
        let px = self.rgba.get(at..at + 4)?;
        Some([px[0], px[1], px[2], px[3]])
    }
}

/// Áudio AAC do vídeo decodificado p/ o grafo WebAudio (canais
/// separados na taxa nativa, silêncio inicial do PTS aplicado).
#[derive(Clone, Debug)]
pub struct VideoAudio {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

/// Eventos do player p/ o motor traduzir p/ o JS do elemento.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEvent {
    Play,
    Playing,
    Pause,
    Seeking,
    Seeked,
    TimeUpdate,
    Ended,
    RateChange,
    VolumeChange,
    Frame,
}

impl VideoEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            VideoEvent::Play => "play",
            VideoEvent::Playing => "playing",
            VideoEvent::Pause => "pause",
            VideoEvent::Seeking => "seeking",
            VideoEvent::Seeked => "seeked",
            VideoEvent::TimeUpdate => "timeupdate",
            VideoEvent::Ended => "ended",
            VideoEvent::RateChange => "ratechange",
            VideoEvent::VolumeChange => "volumechange",
            VideoEvent::Frame => "frame",
        }
    }
}

/// Snapshot do estado do `<video>` (o motor empurra p/ o JS).
#[derive(Clone, Debug, PartialEq)]
pub struct VideoState {
    pub current_time: f64,
    pub duration: f64,
    pub paused: bool,
    pub ended: bool,
    pub ready_state: u8,
    pub video_width: u32,
    pub video_height: u32,
    pub frame_version: u64,
    pub presented_frames: u64,
    pub playback_rate: f64,
    pub volume: f64,
    pub muted: bool,
    pub loop_: bool,
}

/// Player MP4/H.264 seekável sobre os bytes em memória.
///
/// Decode é sequencial com reordenação B-frame limitada: só o
/// frame corrente + os prontos até o próximo PTS ficam em
/// memória (nunca o vídeo inteiro decodificado). Seek p/ trás
/// (ou salto p/ frente além do já decodificado) reinicia o
/// decoder no sync sample anterior ao alvo e decodifica
/// descartando até o frame do alvo, com teto por chamada.
pub struct VideoPlayer {
    bytes: Vec<u8>,
    file: Mp4File,
    decoder: rusty_h264::Decoder,
    /// Próxima sample (ordem de decode) a alimentar.
    next_sample: usize,
    pending_pts: VecDeque<f64>,
    /// Frames decodificados em ordem de apresentação ainda não
    /// apresentados (limitado pela reordenação + 1).
    ready: VecDeque<(f64, VideoFrame)>,
    flushed: bool,
    current: Option<(f64, VideoFrame)>,
    time: f64,
    playing: bool,
    ended: bool,
    loop_: bool,
    rate: f64,
    volume: f64,
    muted: bool,
    frame_version: u64,
    presented_frames: u64,
    audio: Option<VideoAudio>,
    audio_note: Option<String>,
    error: Option<String>,
}

impl VideoPlayer {
    /// Demuxa, valida os tetos do mini app, decodifica o áudio
    /// AAC (se houver e couber) e o primeiro frame — ao voltar,
    /// `readyState` já é 4 e o frame corrente existe.
    pub fn load(bytes: Vec<u8>) -> Result<VideoPlayer, String> {
        if bytes.len() > MAX_VIDEO_INPUT_BYTES {
            return Err(format!(
                "vídeo grande demais: {} bytes (limite {MAX_VIDEO_INPUT_BYTES})",
                bytes.len()
            ));
        }
        let file = demux_mp4(&bytes)?;
        let pixels = u64::from(file.video.width) * u64::from(file.video.height);
        if pixels > MAX_VIDEO_PIXELS {
            return Err(format!(
                "vídeo {}x{} acima do teto do mini app ({MAX_VIDEO_PIXELS} pixels)",
                file.video.width, file.video.height
            ));
        }
        let mut audio = None;
        let mut audio_note = file.audio_note.clone();
        if let Some(track) = &file.audio {
            if track.duration_secs > MAX_VIDEO_AUDIO_SECS {
                audio_note = Some(format!(
                    "áudio de {:.0}s acima do teto de {MAX_VIDEO_AUDIO_SECS:.0}s; tocando sem som",
                    track.duration_secs
                ));
            } else {
                match decode_aac_channels(&bytes, track) {
                    Ok(decoded) => audio = Some(decoded),
                    Err(e) => {
                        audio_note = Some(format!("áudio AAC não decodificou ({e}); sem som"))
                    }
                }
            }
        }
        let mut player = VideoPlayer {
            bytes,
            file,
            decoder: rusty_h264::Decoder::new(),
            next_sample: 0,
            pending_pts: VecDeque::new(),
            ready: VecDeque::new(),
            flushed: false,
            current: None,
            time: 0.0,
            playing: false,
            ended: false,
            loop_: false,
            rate: 1.0,
            volume: 1.0,
            muted: false,
            frame_version: 0,
            presented_frames: 0,
            audio,
            audio_note,
            error: None,
        };
        player.ensure_frame_at(0.0, MAX_DECODE_PER_SEEK)?;
        if player.current.is_none() {
            return Err("H.264 não produziu o primeiro frame".to_string());
        }
        Ok(player)
    }

    pub fn duration(&self) -> f64 {
        self.file.duration_secs
    }
    pub fn fps(&self) -> f64 {
        self.file.video.fps
    }
    /// Dimensões intrínsecas já com a rotação do `tkhd`.
    pub fn video_width(&self) -> u32 {
        if matches!(self.file.video.rotation_deg, 90 | 270) {
            self.file.video.height
        } else {
            self.file.video.width
        }
    }
    pub fn video_height(&self) -> u32 {
        if matches!(self.file.video.rotation_deg, 90 | 270) {
            self.file.video.width
        } else {
            self.file.video.height
        }
    }
    pub fn current_time(&self) -> f64 {
        self.time
    }
    pub fn paused(&self) -> bool {
        !self.playing
    }
    pub fn ended(&self) -> bool {
        self.ended
    }
    pub fn loop_(&self) -> bool {
        self.loop_
    }
    pub fn playback_rate(&self) -> f64 {
        self.rate
    }
    pub fn volume(&self) -> f64 {
        self.volume
    }
    pub fn muted(&self) -> bool {
        self.muted
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn audio_note(&self) -> Option<&str> {
        self.audio_note.as_deref()
    }
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }
    /// Tira o áudio decodificado (o motor liga no grafo WebAudio
    /// uma vez; depois disso o player não guarda cópia).
    pub fn take_audio(&mut self) -> Option<VideoAudio> {
        self.audio.take()
    }
    pub fn input_bytes(&self) -> usize {
        self.bytes.len()
    }
    /// Frame corrente decodificado (o que `texImage2D(video)` e
    /// `drawImage(video)` sobem). `None` só antes do load.
    pub fn current_frame(&self) -> Option<&VideoFrame> {
        self.current.as_ref().map(|(_, frame)| frame)
    }
    pub fn frame_version(&self) -> u64 {
        self.frame_version
    }
    pub fn state(&self) -> VideoState {
        VideoState {
            current_time: self.time,
            duration: self.duration(),
            paused: self.paused(),
            ended: self.ended,
            ready_state: if self.current.is_some() { 4 } else { 1 },
            video_width: self.video_width(),
            video_height: self.video_height(),
            frame_version: self.frame_version,
            presented_frames: self.presented_frames,
            playback_rate: self.rate,
            volume: self.volume,
            muted: self.muted,
            loop_: self.loop_,
        }
    }

    pub fn play(&mut self) -> Vec<VideoEvent> {
        let mut events = Vec::new();
        if self.ended || self.time >= self.duration() {
            events.extend(self.seek(0.0));
        }
        if !self.playing {
            self.playing = true;
            self.ended = false;
            events.push(VideoEvent::Play);
            events.push(VideoEvent::Playing);
        }
        events
    }
    pub fn pause(&mut self) -> Vec<VideoEvent> {
        if self.playing {
            self.playing = false;
            vec![VideoEvent::Pause]
        } else {
            Vec::new()
        }
    }
    pub fn set_loop(&mut self, loop_: bool) {
        self.loop_ = loop_;
    }
    pub fn set_rate(&mut self, rate: f64) -> Vec<VideoEvent> {
        if !rate.is_finite() || rate <= 0.0 {
            return Vec::new();
        }
        // Teto declarado: rate absurdo vira 4x (decode não acompanha).
        let rate = rate.clamp(0.0625, 4.0);
        if (rate - self.rate).abs() < f64::EPSILON {
            return Vec::new();
        }
        self.rate = rate;
        vec![VideoEvent::RateChange]
    }
    pub fn set_volume(&mut self, volume: f64) -> Vec<VideoEvent> {
        if !volume.is_finite() {
            return Vec::new();
        }
        let volume = volume.clamp(0.0, 1.0);
        if (volume - self.volume).abs() < f64::EPSILON {
            return Vec::new();
        }
        self.volume = volume;
        vec![VideoEvent::VolumeChange]
    }
    pub fn set_muted(&mut self, muted: bool) -> Vec<VideoEvent> {
        if muted == self.muted {
            return Vec::new();
        }
        self.muted = muted;
        vec![VideoEvent::VolumeChange]
    }

    /// Seek absoluto (s). Reinicia o decoder no sync anterior
    /// quando o alvo está atrás do já decodificado.
    pub fn seek(&mut self, target: f64) -> Vec<VideoEvent> {
        if !target.is_finite() {
            return Vec::new();
        }
        let target = target.clamp(0.0, self.duration());
        let mut events = vec![VideoEvent::Seeking];
        self.time = target;
        self.ended = false;
        let current_pts = self.current.as_ref().map(|(pts, _)| *pts);
        let decoded_until = self
            .ready
            .back()
            .map(|(pts, _)| *pts)
            .or(current_pts)
            .unwrap_or(-1.0);
        if target < current_pts.unwrap_or(0.0) - 1e-9 || target > decoded_until + 2.0 {
            self.restart_decoder_at(target);
        }
        match self.ensure_frame_at(target, MAX_DECODE_PER_SEEK) {
            Ok(frame_changed) => {
                if frame_changed {
                    events.push(VideoEvent::Frame);
                }
            }
            Err(e) => self.error = Some(e),
        }
        events.push(VideoEvent::Seeked);
        events.push(VideoEvent::TimeUpdate);
        events
    }

    /// Avança o relógio de reprodução (chamado no tick do motor
    /// com o tempo real decorrido, já limitado pelo chamador).
    pub fn advance(&mut self, dt_secs: f64) -> Vec<VideoEvent> {
        if !self.playing || dt_secs <= 0.0 || !dt_secs.is_finite() {
            return Vec::new();
        }
        let mut events = Vec::new();
        self.time += dt_secs * self.rate;
        let duration = self.duration();
        if self.time >= duration {
            if self.loop_ && duration > 0.0 {
                let wrapped = self.time % duration;
                events.extend(self.seek(wrapped));
                return events;
            }
            self.time = duration;
            self.playing = false;
            self.ended = true;
            // Garante o último frame apresentado.
            if let Ok(true) = self.ensure_frame_at(duration, MAX_DECODE_PER_SEEK) {
                events.push(VideoEvent::Frame);
            }
            events.push(VideoEvent::TimeUpdate);
            events.push(VideoEvent::Ended);
            return events;
        }
        let budget = self.decode_budget();
        match self.ensure_frame_at(self.time, budget) {
            Ok(true) => events.push(VideoEvent::Frame),
            Ok(false) => {}
            Err(e) => {
                self.error = Some(e);
                self.playing = false;
            }
        }
        events.push(VideoEvent::TimeUpdate);
        events
    }

    fn decode_budget(&self) -> usize {
        let pixels = u64::from(self.file.video.width) * u64::from(self.file.video.height);
        let by_pixels = (DECODE_PIXEL_BUDGET / pixels.max(1)) as usize;
        by_pixels.clamp(MIN_DECODE_PER_ADVANCE, MAX_DECODE_PER_ADVANCE)
    }

    fn restart_decoder_at(&mut self, target: f64) {
        self.decoder = rusty_h264::Decoder::new();
        self.pending_pts.clear();
        self.ready.clear();
        self.flushed = false;
        // Último sync com PTS <= alvo (sem stss, toda sample é sync).
        let mut start = 0usize;
        for (i, sample) in self.file.video.samples.iter().enumerate() {
            if sample.is_sync && sample.pts_secs <= target + 1e-9 {
                start = i;
            }
            if sample.pts_secs > target && sample.is_sync {
                break;
            }
        }
        self.next_sample = start;
        // O frame corrente só sobrevive se já é o do alvo; senão o
        // ensure abaixo apresenta o frame certo (ou o mais próximo
        // já decodificado dentro do orçamento).
        if self
            .current
            .as_ref()
            .is_some_and(|(pts, _)| *pts > target + 1e-9)
        {
            self.current = None;
        }
    }

    /// Decodifica (com teto de samples) até o frame corrente ser
    /// o último com PTS <= `target`. Devolve se o frame mudou.
    fn ensure_frame_at(&mut self, target: f64, max_samples: usize) -> Result<bool, String> {
        let mut decoded = 0usize;
        let mut changed = false;
        loop {
            // Apresenta tudo que já venceu, guardando o mais recente.
            while self
                .ready
                .front()
                .is_some_and(|(pts, _)| *pts <= target + 1e-9)
            {
                if let Some(frame) = self.ready.pop_front() {
                    let is_new = self
                        .current
                        .as_ref()
                        .is_none_or(|(pts, _)| (pts - frame.0).abs() > 1e-9);
                    self.current = Some(frame);
                    if is_new {
                        changed = true;
                        self.frame_version += 1;
                        self.presented_frames += 1;
                    }
                }
            }
            // Já temos o frame do alvo se o próximo pronto está no
            // futuro, ou se acabou o stream.
            let next_ready_pts = self.ready.front().map(|(pts, _)| *pts);
            if next_ready_pts.is_some_and(|pts| pts > target + 1e-9) {
                return Ok(changed);
            }
            if self.flushed {
                return Ok(changed);
            }
            if decoded >= max_samples {
                // Orçamento estourado: fica o frame mais recente já
                // decodificado; o próximo tick continua daqui.
                return Ok(changed);
            }
            if !self.decode_next_sample()? {
                // Fim das samples: flush entrega os B-frames finais.
                self.flushed = true;
                while let Some(yuv) = self.decoder.flush() {
                    let pts = self
                        .pending_pts
                        .pop_front()
                        .unwrap_or_else(|| self.duration());
                    let frame = yuv_to_rgba(&yuv, &self.file.video, MAX_VIDEO_FRAME_SIDE)?;
                    self.push_ready(pts, frame);
                }
            }
            decoded += 1;
        }
    }

    fn push_ready(&mut self, pts: f64, frame: VideoFrame) {
        // Mantém ordem de apresentação (B-frames saem reordenados
        // do decoder em alguns streams; inserção ordenada é barata
        // porque a fila é curta).
        let at = self
            .ready
            .iter()
            .position(|(p, _)| *p > pts)
            .unwrap_or(self.ready.len());
        self.ready.insert(at, (pts, frame));
    }

    /// Alimenta uma sample. `Ok(false)` = não há mais samples.
    fn decode_next_sample(&mut self) -> Result<bool, String> {
        let Some(sample) = self.file.video.samples.get(self.next_sample).copied() else {
            return Ok(false);
        };
        let annex_b = sample_annex_b(
            &self.bytes,
            &self.file.video,
            &sample,
            sample.is_sync || self.next_sample == 0,
        )?;
        self.pending_pts.push_back(sample.pts_secs);
        self.next_sample += 1;
        let decoded = self
            .decoder
            .decode(&annex_b)
            .map_err(|e| format!("H.264 sample {}: {e:?}", self.next_sample - 1))?;
        if let Some(yuv) = decoded {
            let pts = self.pending_pts.pop_front().unwrap_or(sample.pts_secs);
            let frame = yuv_to_rgba(&yuv, &self.file.video, MAX_VIDEO_FRAME_SIDE)?;
            self.push_ready(pts, frame);
        }
        Ok(true)
    }
}

/// AAC-LC -> canais separados na taxa nativa (p/ o grafo
/// WebAudio, que reamostra no render). Silêncio inicial conforme
/// o PTS da primeira sample (edit list/priming).
fn decode_aac_channels(bytes: &[u8], track: &AudioTrack) -> Result<VideoAudio, String> {
    use symphonia::core::audio::{Channels, Position};
    use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
    use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
    use symphonia::core::packet::PacketRef;
    use symphonia::core::units::{Duration as SymDuration, Timestamp};
    use symphonia::default::codecs::AacDecoder;

    let channels = match track.channels {
        1 => Channels::Positioned(Position::FRONT_CENTER),
        2 => Channels::Positioned(Position::FRONT_LEFT | Position::FRONT_RIGHT),
        n => return Err(format!("{n} canais (só mono/estéreo)")),
    };
    let mut params = AudioCodecParameters::new();
    params
        .for_codec(CODEC_ID_AAC)
        .with_sample_rate(track.sample_rate)
        .with_channels(channels)
        .with_extra_data(track.asc.clone().into_boxed_slice());
    let mut decoder = AacDecoder::try_new(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("AAC: {e}"))?;
    let channel_count = usize::from(track.channels.max(1));
    let lead_silence = track
        .samples
        .first()
        .map(|s| (s.pts_secs * f64::from(track.sample_rate)) as usize)
        .unwrap_or(0)
        .min(track.sample_rate as usize * 2);
    let mut out: Vec<Vec<f32>> = (0..channel_count)
        .map(|_| vec![0.0f32; lead_silence])
        .collect();
    let mut interleaved: Vec<f32> = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        let data = bytes
            .get(sample.offset..sample.offset + sample.size)
            .ok_or("sample de áudio fora do arquivo")?;
        let packet = PacketRef::new(
            0,
            Timestamp::new(i as i64 * 1024),
            SymDuration::new(1024),
            data,
        );
        use symphonia::core::codecs::audio::AudioDecoder;
        let buffer = decoder
            .decode_ref(&packet)
            .map_err(|e| format!("AAC frame {i}: {e}"))?;
        interleaved.clear();
        buffer.copy_to_vec_interleaved::<f32>(&mut interleaved);
        let chans = buffer.spec().channels().count().max(1);
        for frame in interleaved.chunks(chans) {
            for (ch, slot) in out.iter_mut().enumerate() {
                slot.push(frame.get(ch).copied().unwrap_or(frame[0]));
            }
        }
    }
    if out.iter().all(|c| c.len() <= lead_silence) {
        return Err("AAC não produziu amostras".to_string());
    }
    Ok(VideoAudio {
        sample_rate: track.sample_rate,
        channels: out,
    })
}

/// Shim JS do elemento `<video>` (motor injeta depois do DOM e
/// do WebAudio; `__video_enhance` também é chamado pelo
/// `dom_extra.js` p/ `createElement("video")`).
///
/// Contrato com o motor (mutações drenadas no sync):
/// - `{kind:"videoSrc", node, value:src}` — carregar (data:/blob:/
///   same-host via rede do host; preload do HTML via `resource`).
/// - `{kind:"videoCtl", node, value:JSON{action,value}}` —
///   play/pause/seek/rate/volume/muted/loop.
/// - `{kind:"videoPoster", node, value:src}` — poster dinâmico.
///
/// O motor devolve estado+eventos por `__video_state(node, json)`.
/// Só MP4/H.264+AAC (decoder puro do motor); WebM/VP9/HEVC/AV1
/// dão `error` honesto e `canPlayType` vazio.
pub const VIDEO_JS_SHIM: &str = r##"
var __video_elements = {};
function __video_fire(el, type) {
  var event = { type: type, target: el, currentTarget: el,
    preventDefault: function () {}, stopPropagation: function () {} };
  var list = (el._listeners[type] || []).slice();
  list.forEach(function (fn) { try { fn.call(el, event); } catch (e) {} });
  var handler = el["on" + type];
  if (typeof handler === "function") {
    try { handler.call(el, event); } catch (e) {}
  }
}
function __video_ctl(el, action, value) {
  __dom_record({ kind: "videoCtl", node: el._node,
    value: JSON.stringify({ action: action, value: value }) });
}
function __video_enhance(el) {
  if (!el || el.tagName !== "VIDEO" || el._videoEnhanced) return el;
  el._videoEnhanced = true;
  __video_elements[el._node] = el;
  var attrs = el._attrs || {};
  el._listeners = el._listeners || {};
  el.videoWidth = 0;
  el.videoHeight = 0;
  el.duration = NaN;
  el.paused = true;
  el.ended = false;
  el.seeking = false;
  el.readyState = 0;
  el.networkState = 0;
  el.error = null;
  el._currentTime = 0;
  el._frameVersion = 0;
  el._presentedFrames = 0;
  el._rvfc = [];
  el._rvfcSeq = 1;
  var src = el.src || attrs.src || "";
  var poster = attrs.poster || "";
  var autoplay = "autoplay" in attrs;
  var loop = "loop" in attrs;
  var muted = "muted" in attrs;
  var controls = "controls" in attrs;
  var playsInline = "playsinline" in attrs || "playsInline" in attrs;
  var preload = attrs.preload || "metadata";
  var rate = 1;
  var volume = 1;
  // <source src type> filho quando não há src próprio: primeiro
  // MP4/H.264 (ou sem type) vence, igual à seleção do navegador
  // restrita ao que o decoder puro toca.
  if (!src && typeof __dom_all === "function") {
    var sources = __dom_all().filter(function (child) {
      return child.tagName === "SOURCE" && child._parent === el._node;
    });
    for (var i = 0; i < sources.length; i++) {
      var sAttrs = sources[i]._attrs || {};
      var sSrc = sources[i].src || sAttrs.src || "";
      var sType = sAttrs.type || "";
      if (sSrc && (!sType || /video\/mp4/.test(sType))) { src = sSrc; break; }
    }
  }
  el.currentSrc = src;
  function boolProp(name, get, set) {
    Object.defineProperty(el, name, { get: get, set: set });
  }
  Object.defineProperty(el, "src", {
    get: function () { return src; },
    set: function (v) {
      src = String(v || "");
      el.currentSrc = src;
      el.readyState = 0;
      el.duration = NaN;
      el.videoWidth = 0;
      el.videoHeight = 0;
      el.ended = false;
      el.error = null;
      el.networkState = src ? 2 : 0;
      if (src) {
        __dom_record({ kind: "videoSrc", node: el._node, value: src });
      } else {
        __dom_record({ kind: "videoSrc", node: el._node, value: "" });
      }
    }
  });
  Object.defineProperty(el, "poster", {
    get: function () { return poster; },
    set: function (v) {
      poster = String(v || "");
      if (poster) {
        __dom_record({ kind: "videoPoster", node: el._node, value: poster });
      }
    }
  });
  Object.defineProperty(el, "currentTime", {
    get: function () { return el._currentTime; },
    set: function (v) {
      var t = Number(v);
      if (!isFinite(t) || t < 0) t = 0;
      el._currentTime = t;
      el.seeking = true;
      __video_ctl(el, "seek", t);
    }
  });
  Object.defineProperty(el, "playbackRate", {
    get: function () { return rate; },
    set: function (v) {
      rate = Number(v) || 1;
      __video_ctl(el, "rate", rate);
    }
  });
  Object.defineProperty(el, "defaultPlaybackRate", {
    get: function () { return rate; },
    set: function (v) { el.playbackRate = v; }
  });
  Object.defineProperty(el, "volume", {
    get: function () { return volume; },
    set: function (v) {
      volume = Math.max(0, Math.min(1, Number(v) || 0));
      __video_ctl(el, "volume", volume);
    }
  });
  boolProp("muted",
    function () { return muted; },
    function (v) { muted = !!v; __video_ctl(el, "muted", muted); });
  boolProp("defaultMuted",
    function () { return muted; },
    function (v) { el.muted = v; });
  boolProp("loop",
    function () { return loop; },
    function (v) { loop = !!v; __video_ctl(el, "loop", loop); });
  boolProp("autoplay",
    function () { return autoplay; },
    function (v) { autoplay = !!v; });
  boolProp("controls",
    function () { return controls; },
    function (v) { controls = !!v; });
  boolProp("playsInline",
    function () { return playsInline; },
    function (v) { playsInline = !!v; });
  Object.defineProperty(el, "preload", {
    get: function () { return preload; },
    set: function (v) { preload = String(v || ""); }
  });
  el.width = parseInt(attrs.width || "0", 10) || 0;
  el.height = parseInt(attrs.height || "0", 10) || 0;
  el.play = function () {
    if (!src) {
      var err = new Error("video sem src");
      err.name = "NotSupportedError";
      return Promise.reject(err);
    }
    if (el.error) {
      var err2 = new Error(el.error.message || "video com erro");
      err2.name = "NotSupportedError";
      return Promise.reject(err2);
    }
    el.paused = false;
    el.ended = false;
    __video_ctl(el, "play", null);
    return Promise.resolve();
  };
  el.pause = function () {
    el.paused = true;
    __video_ctl(el, "pause", null);
  };
  el.load = function () {
    if (src) {
      el.readyState = 0;
      __dom_record({ kind: "videoSrc", node: el._node, value: src });
    }
  };
  el.canPlayType = function (type) {
    var t = String(type || "");
    if (/video\/mp4/.test(t)) {
      return /avc1|mp4a/.test(t) ? "probably" : "maybe";
    }
    return "";
  };
  el.requestVideoFrameCallback = function (cb) {
    var id = el._rvfcSeq++;
    el._rvfc.push({ id: id, cb: cb });
    return id;
  };
  el.cancelVideoFrameCallback = function (id) {
    el._rvfc = el._rvfc.filter(function (entry) { return entry.id !== id; });
  };
  el.getVideoPlaybackQuality = function () {
    return { totalVideoFrames: el._presentedFrames,
      droppedVideoFrames: 0, corruptedVideoFrames: 0,
      creationTime: Date.now() };
  };
  function ranges() {
    var loaded = el.readyState > 0 && isFinite(el.duration);
    return {
      length: loaded ? 1 : 0,
      start: function () { return 0; },
      end: function () { return loaded ? el.duration : 0; }
    };
  }
  Object.defineProperty(el, "buffered", { get: ranges });
  Object.defineProperty(el, "seekable", { get: ranges });
  Object.defineProperty(el, "played", {
    get: function () {
      return { length: 0, start: function () { return 0; },
        end: function () { return 0; } };
    }
  });
  el._fire = function (type) { __video_fire(el, type); };
  if (poster) {
    __dom_record({ kind: "videoPoster", node: el._node, value: poster });
  }
  if (src) {
    // Dispara a carga no motor (mesmo caminho do <audio src>).
    var initial = src;
    src = "";
    el.src = initial;
    if (loop) __video_ctl(el, "loop", true);
    if (muted) __video_ctl(el, "muted", true);
    if (autoplay) el.play();
  }
  return el;
}
function __video_state(node, json) {
  var el = __video_elements[node];
  if (!el) return;
  var state = null;
  try { state = JSON.parse(json); } catch (e) { return; }
  if (!state) return;
  var frameChanged = state.frameVersion !== el._frameVersion;
  el._currentTime = state.currentTime;
  if (isFinite(state.duration)) el.duration = state.duration;
  el.paused = !!state.paused;
  el.ended = !!state.ended;
  el.readyState = state.readyState;
  el.videoWidth = state.videoWidth;
  el.videoHeight = state.videoHeight;
  el._frameVersion = state.frameVersion;
  el._presentedFrames = state.presentedFrames || el._presentedFrames;
  el.networkState = state.error ? 3 : (el.readyState > 0 ? 1 : el.networkState);
  if (state.error) {
    el.error = { code: 4, message: String(state.error) };
  }
  var events = state.events || [];
  events.forEach(function (type) {
    if (type === "seeked") el.seeking = false;
    if (type !== "frame") __video_fire(el, type);
  });
  if (frameChanged && el._rvfc.length) {
    var callbacks = el._rvfc;
    el._rvfc = [];
    var metadata = {
      mediaTime: el._currentTime,
      presentedFrames: el._presentedFrames,
      width: el.videoWidth,
      height: el.videoHeight,
      expectedDisplayTime: Date.now()
    };
    callbacks.forEach(function (entry) {
      try { entry.cb(Date.now(), metadata); } catch (e) {}
    });
  }
}
function __video_blob_b64(url) {
  var blob = (globalThis.__tg_blob_urls || {})[String(url)];
  if (!blob || typeof __blob_bytes !== "function") return null;
  var bytes = __blob_bytes(blob);
  if (bytes.length > 32 * 1024 * 1024) return null;
  var out = "";
  for (var i = 0; i < bytes.length; i += 0x8000) {
    out += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  }
  return btoa(out);
}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- builder de MP4 sintético ----------

    fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(payload);
        out
    }

    fn full_bx(typ: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![version, 0, 0, 0];
        p.extend_from_slice(payload);
        bx(typ, &p)
    }

    fn u32s(vals: &[u32]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    struct SynthVideo {
        samples: Vec<Vec<u8>>, // AVCC já length-prefixed
        sps: Vec<u8>,
        pps: Vec<u8>,
        width: u16,
        height: u16,
        timescale: u32,
        delta: u32,
        ctts: Vec<i64>,
        sync_first_only: bool,
        chunks: Vec<usize>, // samples por chunk
        nal_length_size: usize,
        rotation_deg: u16,
        empty_edit_ms: u32,
        use_co64: bool,
        codec: [u8; 4],
    }

    struct SynthAudio {
        asc: Vec<u8>,
        sample_rate: u32,
        channels: u16,
        samples: Vec<Vec<u8>>,
        delta: u32,
    }

    fn desc(tag: u8, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < 128);
        let mut out = vec![tag, payload.len() as u8];
        out.extend_from_slice(payload);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn stbl_boxes(
        sizes: &[u32],
        delta: u32,
        ctts: &[i64],
        sync_first_only: bool,
        chunks: &[usize],
        chunk_offsets: &[u64],
        use_co64: bool,
        stsd: Vec<u8>,
    ) -> Vec<u8> {
        let mut stbl = stsd;
        // stts: um run só.
        stbl.extend(full_bx(b"stts", 0, &u32s(&[1, sizes.len() as u32, delta])));
        if ctts.iter().any(|&c| c != 0) {
            let version = if ctts.iter().any(|&c| c < 0) { 1 } else { 0 };
            let mut payload = u32s(&[ctts.len() as u32]);
            for &c in ctts {
                payload.extend(u32s(&[1, c as i32 as u32]));
            }
            stbl.extend(full_bx(b"ctts", version, &payload));
        }
        if sync_first_only {
            stbl.extend(full_bx(b"stss", 0, &u32s(&[1, 1])));
        }
        // stsc comprimido.
        let mut stsc_entries: Vec<(u32, u32)> = Vec::new();
        for (i, &per) in chunks.iter().enumerate() {
            if stsc_entries.last().map(|&(_, p)| p) != Some(per as u32) {
                stsc_entries.push((i as u32 + 1, per as u32));
            }
        }
        let mut payload = u32s(&[stsc_entries.len() as u32]);
        for (first, per) in stsc_entries {
            payload.extend(u32s(&[first, per, 1]));
        }
        stbl.extend(full_bx(b"stsc", 0, &payload));
        let mut payload = u32s(&[0, sizes.len() as u32]);
        payload.extend(u32s(sizes));
        stbl.extend(full_bx(b"stsz", 0, &payload));
        if use_co64 {
            let mut payload = u32s(&[chunk_offsets.len() as u32]);
            for &off in chunk_offsets {
                payload.extend(off.to_be_bytes());
            }
            stbl.extend(full_bx(b"co64", 0, &payload));
        } else {
            let mut payload = u32s(&[chunk_offsets.len() as u32]);
            payload.extend(u32s(
                &chunk_offsets.iter().map(|&o| o as u32).collect::<Vec<_>>(),
            ));
            stbl.extend(full_bx(b"stco", 0, &payload));
        }
        bx(b"stbl", &stbl)
    }

    #[allow(clippy::too_many_arguments)]
    fn trak_box(
        track_id: u32,
        handler: &[u8; 4],
        timescale: u32,
        duration_ticks: u32,
        width: u16,
        height: u16,
        rotation_deg: u16,
        empty_edit_ms: u32,
        stbl: Vec<u8>,
    ) -> Vec<u8> {
        let one: i32 = 1 << 16;
        let matrix: [i32; 9] = match rotation_deg {
            90 => [0, one, 0, -one, 0, 0, 0, 0, 0x4000_0000],
            180 => [-one, 0, 0, 0, -one, 0, 0, 0, 0x4000_0000],
            270 => [0, -one, 0, one, 0, 0, 0, 0, 0x4000_0000],
            _ => [one, 0, 0, 0, one, 0, 0, 0, 0x4000_0000],
        };
        let mut tkhd = Vec::new();
        tkhd.extend(u32s(&[0, 0, track_id, 0, duration_ticks]));
        tkhd.extend([0u8; 8]);
        tkhd.extend([0u8; 8]); // layer/altgroup/volume/reserved
        for v in matrix {
            tkhd.extend(v.to_be_bytes());
        }
        tkhd.extend(u32s(&[u32::from(width) << 16, u32::from(height) << 16]));
        let mut trak = full_bx(b"tkhd", 0, &tkhd);
        if empty_edit_ms > 0 {
            let mut elst = u32s(&[1, empty_edit_ms]);
            elst.extend((-1i32).to_be_bytes());
            elst.extend([0u8; 4]); // rate
            trak.extend(bx(b"edts", &full_bx(b"elst", 0, &elst)));
        }
        let mdhd = full_bx(
            b"mdhd",
            0,
            &[
                u32s(&[0, 0, timescale, duration_ticks]),
                vec![0x55, 0xc4, 0, 0],
            ]
            .concat(),
        );
        let mut hdlr_payload = u32s(&[0]);
        hdlr_payload.extend(handler);
        hdlr_payload.extend([0u8; 12]);
        hdlr_payload.extend(b"handler\0");
        let hdlr = full_bx(b"hdlr", 0, &hdlr_payload);
        let minf = bx(b"minf", &stbl);
        trak.extend(bx(b"mdia", &[mdhd, hdlr, minf].concat()));
        bx(b"trak", &trak)
    }

    fn build_mp4(video: &SynthVideo, audio: Option<&SynthAudio>) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41");
        // mdat: chunks de vídeo, depois o chunk único de áudio.
        let mut mdat_payload = Vec::new();
        let mut video_chunk_offsets = Vec::new();
        let mdat_data_start = ftyp.len() + 8;
        let mut idx = 0usize;
        for &per in &video.chunks {
            video_chunk_offsets.push((mdat_data_start + mdat_payload.len()) as u64);
            for _ in 0..per {
                mdat_payload.extend_from_slice(&video.samples[idx]);
                idx += 1;
            }
        }
        let audio_chunk_offset = (mdat_data_start + mdat_payload.len()) as u64;
        if let Some(audio) = audio {
            for sample in &audio.samples {
                mdat_payload.extend_from_slice(sample);
            }
        }
        let mdat = bx(b"mdat", &mdat_payload);

        // stsd de vídeo.
        let mut avcc = vec![
            1,
            video.sps.get(1).copied().unwrap_or(66),
            video.sps.get(2).copied().unwrap_or(0),
            video.sps.get(3).copied().unwrap_or(30),
            0xfc | (video.nal_length_size as u8 - 1),
            0xe1,
        ];
        avcc.extend((video.sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&video.sps);
        avcc.push(1);
        avcc.extend((video.pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&video.pps);
        let mut entry_payload = vec![0u8; 78];
        entry_payload[24..26].copy_from_slice(&video.width.to_be_bytes());
        entry_payload[26..28].copy_from_slice(&video.height.to_be_bytes());
        entry_payload.extend(bx(b"avcC", &avcc));
        let entry = bx(&video.codec, &entry_payload);
        let mut stsd_payload = u32s(&[1]);
        stsd_payload.extend(entry);
        let video_stsd = full_bx(b"stsd", 0, &stsd_payload);
        let video_sizes: Vec<u32> = video.samples.iter().map(|s| s.len() as u32).collect();
        let video_stbl = stbl_boxes(
            &video_sizes,
            video.delta,
            &video.ctts,
            video.sync_first_only,
            &video.chunks,
            &video_chunk_offsets,
            video.use_co64,
            video_stsd,
        );
        let video_trak = trak_box(
            1,
            b"vide",
            video.timescale,
            video.delta * video.samples.len() as u32,
            video.width,
            video.height,
            video.rotation_deg,
            video.empty_edit_ms,
            video_stbl,
        );

        let mut moov_payload = full_bx(
            b"mvhd",
            0,
            &u32s(&[0, 0, 1000, 1000, 0x0001_0000, 0x0100_0000]),
        );
        moov_payload.extend(video_trak);

        if let Some(audio) = audio {
            let dec_specific = desc(0x05, &audio.asc);
            let mut dec_config = vec![0x40, 0x15, 0, 0, 0];
            dec_config.extend(u32s(&[128_000, 96_000]));
            dec_config.extend(dec_specific);
            let mut es = vec![0, 2, 0];
            es.extend(desc(0x04, &dec_config));
            es.extend(desc(0x06, &[0x02]));
            let esds = full_bx(b"esds", 0, &desc(0x03, &es));
            let mut entry_payload = vec![0u8; 28];
            entry_payload[16..18].copy_from_slice(&audio.channels.to_be_bytes());
            entry_payload[18..20].copy_from_slice(&16u16.to_be_bytes());
            entry_payload[24..28].copy_from_slice(&(audio.sample_rate << 16).to_be_bytes());
            entry_payload.extend(esds);
            let entry = bx(b"mp4a", &entry_payload);
            let mut stsd_payload = u32s(&[1]);
            stsd_payload.extend(entry);
            let audio_stsd = full_bx(b"stsd", 0, &stsd_payload);
            let audio_sizes: Vec<u32> = audio.samples.iter().map(|s| s.len() as u32).collect();
            let audio_stbl = stbl_boxes(
                &audio_sizes,
                audio.delta,
                &[],
                false,
                &[audio.samples.len()],
                &[audio_chunk_offset],
                false,
                audio_stsd,
            );
            moov_payload.extend(trak_box(
                2,
                b"soun",
                audio.sample_rate,
                audio.delta * audio.samples.len() as u32,
                0,
                0,
                0,
                0,
                audio_stbl,
            ));
        }
        [ftyp, mdat, bx(b"moov", &moov_payload)].concat()
    }

    /// Stream H.264 do encoder do próprio rusty_h264: frames sólidos
    /// de brilho crescente. Devolve (sps, pps, samples AVCC len=4).
    fn encoded_samples(frames: usize) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
        let mut enc =
            rusty_h264::Encoder::new(rusty_h264::EncoderConfig::new(64, 48)).expect("encoder");
        let mut stream = Vec::new();
        for i in 0..frames {
            let mut frame = rusty_h264::YuvFrame::black(64, 48);
            frame.y.fill(40 + (i as u8) * 30);
            stream.extend_from_slice(&enc.encode(&frame));
        }
        stream.extend_from_slice(&enc.flush());
        // Split Annex-B em NALs.
        let mut nals: Vec<&[u8]> = Vec::new();
        let mut at = 0usize;
        while at + 4 <= stream.len() {
            assert_eq!(&stream[at..at + 4], &[0, 0, 0, 1], "start code");
            let start = at + 4;
            let mut end = stream.len();
            let mut scan = start;
            while scan + 4 <= stream.len() {
                if stream[scan..scan + 4] == [0, 0, 0, 1] {
                    end = scan;
                    break;
                }
                scan += 1;
            }
            nals.push(&stream[start..end]);
            at = end;
        }
        let sps = nals
            .iter()
            .find(|n| n[0] & 0x1f == 7)
            .expect("SPS")
            .to_vec();
        let pps = nals
            .iter()
            .find(|n| n[0] & 0x1f == 8)
            .expect("PPS")
            .to_vec();
        // Uma sample por slice NAL (1/5), sem SPS/PPS.
        let samples = nals
            .iter()
            .filter(|n| matches!(n[0] & 0x1f, 1 | 5))
            .map(|nal| {
                let mut sample = (nal.len() as u32).to_be_bytes().to_vec();
                sample.extend_from_slice(nal);
                sample
            })
            .collect::<Vec<_>>();
        assert_eq!(samples.len(), frames, "uma sample por frame");
        (sps, pps, samples)
    }

    fn synth_video(samples: Vec<Vec<u8>>, sps: Vec<u8>, pps: Vec<u8>) -> SynthVideo {
        let n = samples.len();
        SynthVideo {
            samples,
            sps,
            pps,
            width: 64,
            height: 48,
            timescale: 1000,
            delta: 100,
            ctts: vec![0; n],
            sync_first_only: true,
            chunks: vec![n],
            nal_length_size: 4,
            rotation_deg: 0,
            empty_edit_ms: 0,
            use_co64: false,
            codec: *b"avc1",
        }
    }

    fn mean_r(frame: &VideoFrame) -> f64 {
        let sum: u64 = frame.rgba.iter().step_by(4).map(|&v| u64::from(v)).sum();
        sum as f64 / (frame.width * frame.height) as f64
    }

    // ---------- testes ----------

    #[test]
    fn demux_e_decode_sintetico_com_reordenacao_ctts() {
        let (sps, pps, samples) = encoded_samples(6);
        let mut video = synth_video(samples, sps, pps);
        // PTS desejado por sample (decode order): 200,0,100,500,300,400
        // ticks -> ctts v1 com negativos, como B-frames reais.
        video.ctts = vec![200, -100, -100, 200, -100, -100];
        video.chunks = vec![2, 2, 2];
        let mp4 = build_mp4(&video, None);

        let demuxed = demux_mp4(&mp4).expect("demux");
        assert_eq!(demuxed.video.width, 64);
        assert_eq!(demuxed.video.height, 48);
        assert_eq!(demuxed.video.samples.len(), 6);
        assert!(demuxed.video.samples[0].is_sync);
        assert!(!demuxed.video.samples[1].is_sync);
        assert!((demuxed.duration_secs - 0.6).abs() < 1e-9);
        assert!((demuxed.video.fps - 10.0).abs() < 1e-9);
        let pts: Vec<f64> = demuxed.video.samples.iter().map(|s| s.pts_secs).collect();
        assert_eq!(pts, vec![0.2, 0.0, 0.1, 0.5, 0.3, 0.4]);
        // Offsets apontam p/ as samples AVCC originais.
        for (sample, original) in demuxed.video.samples.iter().zip(&video.samples) {
            assert_eq!(
                &mp4[sample.offset..sample.offset + sample.size],
                original.as_slice()
            );
        }
        // Annex-B do sync sample começa com SPS/PPS prependidos.
        let annex =
            sample_annex_b(&mp4, &demuxed.video, &demuxed.video.samples[0], true).expect("annex-b");
        assert_eq!(&annex[0..4], &[0, 0, 0, 1]);
        assert_eq!(annex[4] & 0x1f, 7, "SPS primeiro");

        let decoded = decode_mp4(&mp4, 720).expect("decode");
        assert_eq!(decoded.frames.len(), 6);
        let frame_pts: Vec<f64> = decoded.frames.iter().map(|(pts, _)| *pts).collect();
        assert_eq!(
            frame_pts,
            vec![0.0, 0.1, 0.2, 0.3, 0.4, 0.5],
            "ordem de apresentação"
        );
        // Brilho segue o PTS: pts 0.0 = sample 1 (Y=70), 0.2 = sample 0
        // (Y=40), 0.5 = sample 3 (Y=130).
        assert!(mean_r(&decoded.frames[0].1) > mean_r(&decoded.frames[2].1));
        assert!(mean_r(&decoded.frames[5].1) > mean_r(&decoded.frames[0].1));
        assert_eq!(
            (decoded.frames[0].1.width, decoded.frames[0].1.height),
            (64, 48)
        );
        assert!(decoded.audio.is_empty());
        assert!(!decoded.header.expect("header").has_audio);
    }

    #[test]
    fn demux_co64_stsc_rotacao_elst_e_audio() {
        let (sps, pps, samples) = encoded_samples(6);
        // Reembala as samples com prefixo de 2 bytes.
        let samples2: Vec<Vec<u8>> = samples
            .iter()
            .map(|s| {
                let nal = &s[4..];
                let mut out = (nal.len() as u16).to_be_bytes().to_vec();
                out.extend_from_slice(nal);
                out
            })
            .collect();
        let mut video = synth_video(samples2, sps, pps);
        video.chunks = vec![1, 3, 2];
        video.use_co64 = true;
        video.nal_length_size = 2;
        video.rotation_deg = 90;
        video.empty_edit_ms = 500;
        let audio = SynthAudio {
            asc: vec![0x12, 0x10], // AAC-LC 44.1k estéreo
            sample_rate: 44_100,
            channels: 2,
            samples: vec![vec![0xaa; 10], vec![0xbb; 12]],
            delta: 1024,
        };
        let mp4 = build_mp4(&video, Some(&audio));
        let demuxed = demux_mp4(&mp4).expect("demux");
        assert_eq!(demuxed.video.rotation_deg, 90);
        assert_eq!(demuxed.video.nal_length_size, 2);
        // Empty-edit de 500 ms desloca o PTS inicial.
        assert!((demuxed.video.samples[0].pts_secs - 0.5).abs() < 1e-9);
        for (sample, original) in demuxed.video.samples.iter().zip(&video.samples) {
            assert_eq!(
                &mp4[sample.offset..sample.offset + sample.size],
                original.as_slice(),
                "offset via co64+stsc"
            );
        }
        let audio_track = demuxed.audio.expect("trilha de áudio");
        assert_eq!(audio_track.sample_rate, 44_100);
        assert_eq!(audio_track.channels, 2);
        assert_eq!(audio_track.asc, vec![0x12, 0x10]);
        assert_eq!(audio_track.samples.len(), 2);
        assert_eq!(audio_track.samples[1].size, 12);

        // Decode com rotação: 64x48 -> 48x64.
        let decoded = decode_mp4(&mp4, 720).expect("decode");
        assert_eq!(decoded.frames.len(), 6);
        assert_eq!(
            (decoded.frames[0].1.width, decoded.frames[0].1.height),
            (48, 64)
        );
        let header = decoded.header.expect("header");
        assert_eq!((header.width, header.height), (48, 64));
        assert!(header.has_audio);
        // Samples de áudio falsas: nota, sem derrubar o vídeo.
        assert!(decoded.audio_note.is_some());
    }

    #[test]
    fn demux_erros_claros() {
        assert!(demux_mp4(&[]).is_err());
        assert!(demux_mp4(b"lixo lixo lixo").is_err());
        // Fragmentado: ftyp + moof, sem moov.
        let fragmented = [bx(b"ftyp", b"isom\0\0\0\0isom"), bx(b"moof", &[0u8; 16])].concat();
        let err = demux_mp4(&fragmented).expect_err("fragmentado");
        assert!(err.contains("fragmentado"), "{err}");
        // HEVC nomeado no erro.
        let (sps, pps, samples) = encoded_samples(2);
        let mut video = synth_video(samples, sps, pps);
        video.codec = *b"hvc1";
        let err = demux_mp4(&build_mp4(&video, None)).expect_err("hevc");
        assert!(err.contains("hvc1"), "{err}");
        // Truncado no meio do moov.
        let (sps, pps, samples) = encoded_samples(2);
        let mp4 = build_mp4(&synth_video(samples, sps, pps), None);
        assert!(demux_mp4(&mp4[..mp4.len() - 10]).is_err());
    }

    #[test]
    fn resampler_e_downscale() {
        let mut resampler = LinearResampler::new(44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..10 {
            resampler.process(&vec![0.5f32; 4410], &mut out);
        }
        // 1 s de 44.1k -> ~48000 amostras de 48k.
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6));

        let frame = VideoFrame {
            width: 100,
            height: 200,
            rgba: vec![128; 100 * 200 * 4],
        };
        let small = downscale_rgba(frame, 50);
        assert_eq!((small.width, small.height), (25, 50));
        assert_eq!(small.rgba.len(), 25 * 50 * 4);
    }

    fn b64_decode(text: &str) -> Vec<u8> {
        let mut table = [255u8; 256];
        for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .enumerate()
        {
            table[*c as usize] = i as u8;
        }
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits = 0;
        for &c in text.as_bytes() {
            if c == b'=' || c.is_ascii_whitespace() {
                continue;
            }
            acc = (acc << 6) | u32::from(table[c as usize]);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    /// Fixture real gerada com ffmpeg (libx264 High/CABAC/B-frames
    /// 96x128@10fps 1 s + AAC-LC estéreo 44.1 kHz seno 440 Hz),
    /// faststart. Prova o caminho de arquivos reais de história.
    #[test]
    fn fixture_real_h264_high_e_aac() {
        let mp4 = b64_decode(FIXTURE_B64);
        let demuxed = demux_mp4(&mp4).expect("demux fixture");
        assert_eq!((demuxed.video.width, demuxed.video.height), (96, 128));
        assert_eq!(demuxed.video.samples.len(), 10);
        let audio = demuxed.audio.as_ref().expect("áudio na fixture");
        assert_eq!(audio.sample_rate, 44_100);
        assert_eq!(audio.channels, 2);

        let decoded = decode_mp4(&mp4, 720).expect("decode fixture");
        assert_eq!(decoded.frames.len(), 10);
        let frame_pts: Vec<f64> = decoded.frames.iter().map(|(pts, _)| *pts).collect();
        let mut sorted = frame_pts.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).expect("pts finito"));
        assert_eq!(frame_pts, sorted, "frames em ordem de apresentação");
        assert!((frame_pts[0]).abs() < 0.05);
        assert!((decoded.header.expect("header").duration_secs - 1.0).abs() < 0.15);
        // Áudio: ~1 s de mono 48k com energia do seno.
        let total: usize = decoded.audio.iter().map(|(_, chunk)| chunk.len()).sum();
        assert!(
            (total as i64 - 48_000).abs() < 4_096,
            "amostras de áudio: {total}"
        );
        let energy: f64 = decoded
            .audio
            .iter()
            .flat_map(|(_, chunk)| chunk.iter())
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
            / total as f64;
        assert!(energy.sqrt() > 0.05, "RMS {}", energy.sqrt());
        assert!(decoded.audio_note.is_none());
    }

    const FIXTURE_B64: &str = concat!(
        "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAcibW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAACsRAAArEQAAQAAAQAA",
        "AAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwAA",
        "Av90cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAArEQAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAA",
        "AAAAAAAAAAAAAABAAAAAAGAAAACAAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAKxEAAAIAAABAAAAAAJ3bWRpYQAAACBtZGhk",
        "AAAAAAAAAAAAAAAAAAAoAAAAKABVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAACIm1p",
        "bmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAAeJzdGJsAAAAvnN0c2QA",
        "AAAAAAAAAQAAAK5hdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAGAAgABIAAAASAAAAAAAAAABFUxhdmM2My4yNC4xMDAgbGli",
        "eDI2NAAAAAAAAAAAAAAAGP//AAAANGF2Y0MBZAAK/+EAGGdkAAqs2UYRsBEAAAMAAQAAAwAUDxIllgEABWjvghyw/fj4AAAAABBw",
        "YXNwAAAAAQAAAAEAAAAUYnRydAAAAAAAAItgAAAAAAAAABhzdHRzAAAAAAAAAAEAAAAKAAAEAAAAABRzdHNzAAAAAAAAAAEAAAAB",
        "AAAAWGN0dHMAAAAAAAAACQAAAAEAAAgAAAAAAQAADAAAAAABAAAEAAAAAAEAAAwAAAAAAQAABAAAAAABAAAIAAAAAAEAABAAAAAA",
        "AgAABAAAAAABAAAIAAAAAChzdHNjAAAAAAAAAAIAAAABAAAAAgAAAAEAAAACAAAAAQAAAAEAAAA8c3RzegAAAAAAAAAAAAAACgAA",
        "B38AAAH6AAAAhwAAAc0AAAB6AAABEwAAAecAAACnAAAAnwAAAOUAAAA0c3RjbwAAAAAAAAAJAAAHUgAAEUQAABN0AAAWmwAAGG4A",
        "ABtHAAAemgAAIKkAACMRAAADTXRyYWsAAABcdGtoZAAAAAMAAAAAAAAAAAAAAAIAAAAAAACsRAAAAAAAAAAAAAAAAQEAAAAAAQAA",
        "AAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAACRlZHRzAAAAHGVsc3QAAAAAAAAAAQAArEQAAAQAAAEA",
        "AAAAAsVtZGlhAAAAIG1kaGQAAAAAAAAAAAAAAAAAAKxEAAC0AFXEAAAAAAAtaGRscgAAAAAAAAAAc291bgAAAAAAAAAAAAAAAFNv",
        "dW5kSGFuZGxlcgAAAAJwbWluZgAAABBzbWhkAAAAAAAAAAAAAAAkZGluZgAAABxkcmVmAAAAAAAAAAEAAAAMdXJsIAAAAAEAAAI0",
        "c3RibAAAAH5zdHNkAAAAAAAAAAEAAABubXA0YQAAAAAAAAABAAAAAAAAAAAAAgAQAAAAAKxEAAAAAAA2ZXNkcwAAAAADgICAJQAC",
        "AASAgIAXQBUAAAAAALuAAAB92QWAgIAFEhBW5QAGgICAAQIAAAAUYnRydAAAAAAAALuAAAB92QAAABhzdHRzAAAAAAAAAAEAAAAt",
        "AAAEAAAAAGRzdHNjAAAAAAAAAAcAAAABAAAAAQAAAAEAAAACAAAABQAAAAEAAAADAAAABAAAAAEAAAAFAAAABQAAAAEAAAAGAAAA",
        "BAAAAAEAAAAIAAAABQAAAAEAAAAJAAAADQAAAAEAAADIc3RzegAAAAAAAAAAAAAALQAAAHkAAABBAAAAXgAAAFcAAABZAAAAWgAA",
        "AFUAAABVAAAAXQAAAFMAAABVAAAAVAAAAFcAAABZAAAAWgAAAFoAAABbAAAAWgAAAF0AAABcAAAAWwAAAFwAAABZAAAAWwAAAFgA",
        "AABbAAAAWgAAAFoAAABeAAAAWQAAAF4AAABaAAAAXQAAAFwAAABhAAAAXAAAAGEAAABhAAAAXQAAAF8AAABiAAAAXgAAAGgAAACz",
        "AAAAaQAAADRzdGNvAAAAAAAAAAkAABDLAAARywAAFUEAABcVAAAZgQAAHS4AAB9BAAAhSAAAI/YAAAAac2dwZAEAAAByb2xsAAAA",
        "AgAAAAH//wAAABxzYmdwAAAAAHJvbGwAAAABAAAALQAAAAEAAABidWR0YQAAAFptZXRhAAAAAAAAACFoZGxyAAAAAAAAAABtZGly",
        "YXBwbAAAAAAAAAAAAAAAAC1pbHN0AAAAJal0b28AAAAdZGF0YQAAAAEAAAAATGF2ZjYzLjE2LjEwMAAAAAhmcmVlAAAh5G1kYXQA",
        "AAKtBgX//6ncRem95tlIt5Ys2CDZI+7veDI2NCAtIGNvcmUgMTY0IHIzMTA4IDMxZTE5ZjkgLSBILjI2NC9NUEVHLTQgQVZDIGNv",
        "ZGVjIC0gQ29weWxlZnQgMjAwMy0yMDIzIC0gaHR0cDovL3d3dy52aWRlb2xhbi5vcmcveDI2NC5odG1sIC0gb3B0aW9uczogY2Fi",
        "YWM9MSByZWY9MSBkZWJsb2NrPTE6MDowIGFuYWx5c2U9MHgzOjB4MTEzIG1lPWhleCBzdWJtZT0yIHBzeT0xIHBzeV9yZD0xLjAw",
        "OjAuMDAgbWl4ZWRfcmVmPTAgbWVfcmFuZ2U9MTYgY2hyb21hX21lPTEgdHJlbGxpcz0wIDh4OGRjdD0xIGNxbT0wIGRlYWR6b25l",
        "PTIxLDExIGZhc3RfcHNraXA9MSBjaHJvbWFfcXBfb2Zmc2V0PTAgdGhyZWFkcz00IGxvb2thaGVhZF90aHJlYWRzPTEgc2xpY2Vk",
        "X3RocmVhZHM9MCBucj0wIGRlY2ltYXRlPTEgaW50ZXJsYWNlZD0wIGJsdXJheV9jb21wYXQ9MCBjb25zdHJhaW5lZF9pbnRyYT0w",
        "IGJmcmFtZXM9MiBiX3B5cmFtaWQ9MiBiX2FkYXB0PTEgYl9iaWFzPTAgZGlyZWN0PTEgd2VpZ2h0Yj0xIG9wZW5fZ29wPTAgd2Vp",
        "Z2h0cD0xIGtleWludD0yNTAga2V5aW50X21pbj0xMCBzY2VuZWN1dD00MCBpbnRyYV9yZWZyZXNoPTAgcmNfbG9va2FoZWFkPTEw",
        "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",
    );
}
/// Fixture MP4 real (ffmpeg/libx264 High, B-frames, GOP 5):
/// 64×48@10fps, 1 s — vermelho 0–0,5 s, azul 0,5–1 s — +
/// AAC-LC estéreo 44,1 kHz seno 440 Hz, faststart. Compartilhada
/// com os testes do motor (`engine.rs`) p/ provar o caminho
/// `<video>` → texImage2D/drawImage com pixel conferido.
#[cfg(test)]
pub(crate) const VIDEO_FIXTURE_B64: &str = concat!(
    "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAcYbW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAACsRAAArEQAAQAAAQAA",
    "AAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwAA",
    "AvV0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAArEQAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAA",
    "AAAAAAAAAAAAAABAAAAAAEAAAAAwAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAKxEAAAIAAABAAAAAAJtbWRpYQAAACBtZGhk",
    "AAAAAAAAAAAAAAAAAAAoAAAAKABVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAACGG1p",
    "bmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAAdhzdGJsAAAAwHN0c2QA",
    "AAAAAAAAAQAAALBhdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAEAAMABIAAAASAAAAAAAAAABFUxhdmM2My4yNC4xMDAgbGli",
    "eDI2NAAAAAAAAAAAAAAAGP//AAAANmF2Y0MBZAAK/+EAGGdkAAqsdhER7ARAAAADAEAAAAUDxIlhGAEAB2joQ4RLIsD9+PgAAAAA",
    "EHBhc3AAAAABAAAAAQAAABRidHJ0AAAAAAAAG2AAAAAAAAAAGHN0dHMAAAAAAAAAAQAAAAoAAAQAAAAAGHN0c3MAAAAAAAAAAgAA",
    "AAEAAAAGAAAASGN0dHMAAAAAAAAABwAAAAEAAAgAAAAAAQAAEAAAAAACAAAEAAAAAAIAAAgAAAAAAQAAEAAAAAACAAAEAAAAAAEA",
    "AAgAAAAAKHN0c2MAAAAAAAAAAgAAAAEAAAACAAAAAQAAAAIAAAABAAAAAQAAADxzdHN6AAAAAAAAAAAAAAAKAAAC1gAAAA0AAAAM",
    "AAAADAAAABMAAAAmAAAADQAAAAwAAAAMAAAAEwAAADRzdGNvAAAAAAAAAAkAAAdIAAAKhAAAC+wAAA0LAAAOKwAAD7gAABDuAAAS",
    "IAAAE6EAAANNdHJhawAAAFx0a2hkAAAAAwAAAAAAAAAAAAAAAgAAAAAAAKxEAAAAAAAAAAAAAAABAQAAAAABAAAAAAAAAAAAAAAA",
    "AAAAAQAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAJGVkdHMAAAAcZWxzdAAAAAAAAAABAACsRAAABAAAAQAAAAACxW1kaWEA",
    "AAAgbWRoZAAAAAAAAAAAAAAAAAAArEQAALQAVcQAAAAAAC1oZGxyAAAAAAAAAABzb3VuAAAAAAAAAAAAAAAAU291bmRIYW5kbGVy",
    "AAAAAnBtaW5mAAAAEHNtaGQAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAAjRzdGJsAAAAfnN0",
    "c2QAAAAAAAAAAQAAAG5tcDRhAAAAAAAAAAEAAAAAAAAAAAACABAAAAAArEQAAAAAADZlc2RzAAAAAAOAgIAlAAIABICAgBdAFQAA",
    "AAAAfQAAAGW+BYCAgAUSEFblAAaAgIABAgAAABRidHJ0AAAAAAAAfQAAAGW+AAAAGHN0dHMAAAAAAAAAAQAAAC0AAAQAAAAAZHN0",
    "c2MAAAAAAAAABwAAAAEAAAABAAAAAQAAAAIAAAAFAAAAAQAAAAMAAAAEAAAAAQAAAAUAAAAFAAAAAQAAAAYAAAAEAAAAAQAAAAgA",
    "AAAFAAAAAQAAAAkAAAANAAAAAQAAAMhzdHN6AAAAAAAAAAAAAAAtAAAAWQAAAEEAAABMAAAARQAAAEQAAABGAAAARAAAAEQAAABI",
    "AAAAQwAAAEMAAABCAAAAQwAAAEUAAABHAAAASQAAAEcAAABGAAAASgAAAEsAAABKAAAASwAAAEkAAABKAAAARwAAAEoAAABLAAAA",
    "SAAAAE0AAABJAAAATQAAAEoAAABKAAAATAAAAE0AAABMAAAAUwAAAFIAAABOAAAAUAAAAE4AAABSAAAAVQAAAJYAAABNAAAANHN0",
    "Y28AAAAAAAAACQAACisAAAqQAAAL+AAADR4AAA5RAAAPxQAAEPoAABIsAAATtAAAABpzZ3BkAQAAAHJvbGwAAAACAAAAAf//AAAA",
    "HHNiZ3AAAAAAcm9sbAAAAAEAAAAtAAAAAQAAAGJ1ZHRhAAAAWm1ldGEAAAAAAAAAIWhkbHIAAAAAAAAAAG1kaXJhcHBsAAAAAAAA",
    "AAAAAAAALWlsc3QAAAAlqXRvbwAAAB1kYXRhAAAAAQAAAABMYXZmNjMuMTYuMTAwAAAACGZyZWUAABC+bWRhdAAAAqwGBf//qNxF",
    "6b3m2Ui3lizYINkj7u94MjY0IC0gY29yZSAxNjQgcjMxMDggMzFlMTlmOSAtIEguMjY0L01QRUctNCBBVkMgY29kZWMgLSBDb3B5",
    "bGVmdCAyMDAzLTIwMjMgLSBodHRwOi8vd3d3LnZpZGVvbGFuLm9yZy94MjY0Lmh0bWwgLSBvcHRpb25zOiBjYWJhYz0xIHJlZj0x",
    "NiBkZWJsb2NrPTE6MDowIGFuYWx5c2U9MHgzOjB4MTMzIG1lPXVtaCBzdWJtZT0xMCBwc3k9MSBwc3lfcmQ9MS4wMDowLjAwIG1p",
    "eGVkX3JlZj0xIG1lX3JhbmdlPTI0IGNocm9tYV9tZT0xIHRyZWxsaXM9MiA4eDhkY3Q9MSBjcW09MCBkZWFkem9uZT0yMSwxMSBm",
    "YXN0X3Bza2lwPTEgY2hyb21hX3FwX29mZnNldD0tMiB0aHJlYWRzPTEgbG9va2FoZWFkX3RocmVhZHM9MSBzbGljZWRfdGhyZWFk",
    "cz0wIG5yPTAgZGVjaW1hdGU9MSBpbnRlcmxhY2VkPTAgYmx1cmF5X2NvbXBhdD0wIGNvbnN0cmFpbmVkX2ludHJhPTAgYmZyYW1l",
    "cz0yIGJfcHlyYW1pZD0yIGJfYWRhcHQ9MiBiX2JpYXM9MCBkaXJlY3Q9MyB3ZWlnaHRiPTEgb3Blbl9nb3A9MCB3ZWlnaHRwPTIg",
    "a2V5aW50PTUga2V5aW50X21pbj0xIHNjZW5lY3V0PTQwIGludHJhX3JlZnJlc2g9MCByY19sb29rYWhlYWQ9NSByYz1jcmYgbWJ0",
    "cmVlPTEgY3JmPTMwLjAgcWNvbXA9MC42MCBxcG1pbj0wIHFwbWF4PTY5IHFwc3RlcD00IGlwX3JhdGlvPTEuNDAgYXE9MToxLjAw",
    "AIAAAAAiZYiBAA///sdv5lkArBAvU+Bwc2TLC1uy3L7yR0+wox8LgQAAAAlBmgjbEN/6abDeAgBMYXZjNjMuMjQuMTAwAEJYn///",
    "/+AABUoYchIPR+IudJLXLSWktBTXUqVPt99Om/OEHn06SEFa1IQVqrCEIFRCArCEIKhABAKwhCFa1AVAAAfB8gAABwAAAAhBnhBO",
    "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",
);

#[cfg(test)]
mod video_player_tests {
    use super::*;

    fn fixture_bytes() -> Vec<u8> {
        // Mesmo decoder base64 dos testes do demux (sem crate nova).
        let mut table = [255u8; 256];
        for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .enumerate()
        {
            table[*c as usize] = i as u8;
        }
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits = 0;
        for &c in VIDEO_FIXTURE_B64.as_bytes() {
            if c == b'=' || c.is_ascii_whitespace() {
                continue;
            }
            acc = (acc << 6) | u32::from(table[c as usize]);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    fn center(player: &VideoPlayer) -> [u8; 4] {
        player
            .current_frame()
            .expect("frame corrente")
            .pixel(32, 24)
            .expect("pixel central")
    }

    #[test]
    fn player_frame_muda_com_tempo_e_pixel_bate() {
        let mut player = VideoPlayer::load(fixture_bytes()).expect("load fixture");
        assert_eq!((player.video_width(), player.video_height()), (64, 48));
        assert!(
            (player.duration() - 1.0).abs() < 0.15,
            "{}",
            player.duration()
        );
        assert!((player.fps() - 10.0).abs() < 1.0, "{}", player.fps());
        assert_eq!(player.state().ready_state, 4);
        // t=0: vermelho (R alto, B baixo), alpha opaco.
        let first = center(&player);
        assert!(
            first[0] > 180 && first[2] < 80 && first[3] == 255,
            "{first:?}"
        );
        let version0 = player.frame_version();

        // Play + avanço de relógio: frame avança e vira azul.
        let events = player.play();
        assert!(events.contains(&VideoEvent::Play));
        assert!(!player.paused());
        let mut saw_frame_event = false;
        for _ in 0..8 {
            let events = player.advance(0.1);
            saw_frame_event |= events.contains(&VideoEvent::Frame);
        }
        assert!(saw_frame_event, "frame precisa avançar tocando");
        assert!(player.frame_version() > version0);
        assert!((player.current_time() - 0.8).abs() < 1e-9);
        let later = center(&player);
        assert!(later[2] > 180 && later[0] < 80, "{later:?}");
        assert_ne!(first, later);

        // Pause congela relógio e frame.
        player.pause();
        let frozen_version = player.frame_version();
        assert!(player.advance(0.1).is_empty());
        assert_eq!(player.frame_version(), frozen_version);
        assert!((player.current_time() - 0.8).abs() < 1e-9);
    }

    #[test]
    fn player_seek_para_tras_e_para_frente() {
        let mut player = VideoPlayer::load(fixture_bytes()).expect("load");
        // Seek p/ frente (sync em 0,5 s): azul.
        let events = player.seek(0.7);
        assert!(events.contains(&VideoEvent::Seeked));
        let blue = center(&player);
        assert!(blue[2] > 180 && blue[0] < 80, "{blue:?}");
        // Seek p/ trás reinicia o decoder no sync anterior: vermelho.
        player.seek(0.1);
        let red = center(&player);
        assert!(red[0] > 180 && red[2] < 80, "{red:?}");
        // Seek além do fim clamp na duração; play depois de ended
        // rebobina p/ 0.
        player.seek(99.0);
        assert!((player.current_time() - player.duration()).abs() < 1e-9);
    }

    #[test]
    fn player_fim_loop_e_rate() {
        let mut player = VideoPlayer::load(fixture_bytes()).expect("load");
        player.play();
        let mut ended = false;
        for _ in 0..20 {
            ended |= player.advance(0.1).contains(&VideoEvent::Ended);
        }
        assert!(ended && player.ended() && player.paused());
        assert!((player.current_time() - player.duration()).abs() < 1e-9);
        // Último frame continua apresentado depois do fim.
        assert!(center(&player)[2] > 180);
        // Play de novo rebobina.
        player.play();
        assert!(player.current_time() < 0.01 && !player.ended());
        assert!(center(&player)[0] > 180);
        // Loop: passar do fim volta p/ o começo sem ended.
        player.set_loop(true);
        player.seek(0.95);
        player.advance(0.2);
        assert!(
            !player.ended() && player.current_time() < 0.3,
            "{}",
            player.current_time()
        );
        assert!(center(&player)[0] > 180);
        // Rate dobra o avanço do relógio; teto de 4x.
        player.set_loop(false);
        player.seek(0.0);
        player.set_rate(2.0);
        player.advance(0.1);
        assert!((player.current_time() - 0.2).abs() < 1e-9);
        player.set_rate(100.0);
        assert_eq!(player.playback_rate(), 4.0);
    }

    #[test]
    fn player_audio_aac_estereo_decodifica() {
        let mut player = VideoPlayer::load(fixture_bytes()).expect("load");
        assert!(player.has_audio(), "nota: {:?}", player.audio_note());
        let audio = player.take_audio().expect("áudio");
        assert_eq!(audio.sample_rate, 44_100);
        assert_eq!(audio.channels.len(), 2);
        let frames = audio.channels[0].len();
        assert!((frames as i64 - 44_100).abs() < 4_096, "{frames}");
        let energy: f64 = audio.channels[0]
            .iter()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
            / frames as f64;
        assert!(energy.sqrt() > 0.05, "RMS {}", energy.sqrt());
        // take_audio não deixa cópia no player.
        assert!(!player.has_audio());
    }

    #[test]
    fn player_caps_e_erros_honestos() {
        assert!(VideoPlayer::load(Vec::new()).is_err());
        assert!(VideoPlayer::load(b"lixo lixo lixo".to_vec()).is_err());
        let big = vec![0u8; MAX_VIDEO_INPUT_BYTES + 1];
        let err = VideoPlayer::load(big).err().expect("grande demais");
        assert!(err.contains("grande demais"), "{err}");
        // Volume/muted clamp + eventos só quando muda.
        let mut player = VideoPlayer::load(fixture_bytes()).expect("load");
        assert!(player.set_volume(0.5).contains(&VideoEvent::VolumeChange));
        assert!(player.set_volume(2.0).contains(&VideoEvent::VolumeChange));
        assert_eq!(player.volume(), 1.0);
        assert!(player.set_volume(1.0).is_empty());
        assert!(player.set_muted(true).contains(&VideoEvent::VolumeChange));
        assert!(player.set_muted(true).is_empty());
    }

    #[test]
    fn shim_video_contem_superficie() {
        for name in [
            "__video_enhance",
            "__video_state",
            "requestVideoFrameCallback",
            "canPlayType",
            "videoWidth",
            "readyState",
            "currentTime",
            "playbackRate",
            "playsInline",
            "buffered",
            "getVideoPlaybackQuality",
        ] {
            assert!(VIDEO_JS_SHIM.contains(name), "shim sem {name}");
        }
    }
}

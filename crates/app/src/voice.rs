//! Mensagens de voz e reprodução de áudio (wave 2B).
//!
//! Sem dependência nova e sem C novo: a borda de áudio do SO é a que
//! já existe no `telegram-callmedia` (feature `audio`: cpal no desktop,
//! AAudio direto no Android — ver `callmedia/src/audio_cpal.rs`), o
//! codec Opus é o `rusty-opus` puro já usado nas chamadas
//! (`callmedia::codec::{VoiceEncoder, VoiceDecoder}`) e o decode de
//! MP3/FLAC/AAC/Vorbis/WAV é o symphonia puro já ligado no mini-app
//! (`telegram_miniapp::webaudio::decode_audio`).
//!
//! O que faltava e mora aqui:
//! - mux/demux **OGG-Opus** próprio (formato das mensagens de voz do
//!   Telegram; o symphonia da árvore não tem decoder Opus), com CRC
//!   OGG, `OpusHead`/`OpusTags`, preskip e granulepos;
//! - waveform no formato do Telegram (100 barras, 0..=31);
//! - gravador press-and-hold ([`VoiceRecorder`]) com medidor de nível;
//! - player ([`AudioPlayer`]) com seek, velocidade 1×/1.5×/2× e volume,
//!   alimentando o ring mono 48 kHz do callmedia.
//!
//! Estados de erro são honestos: sem microfone/permissão/device o
//! `start`/`play` devolve `Err` e o estado guarda a mensagem — nunca
//! fingimos gravar/tocar (relógio de posição só anda com device aberto).

// Idem media_ui: API p/ a wave de integração.
#![allow(dead_code)]

use std::time::{Duration, Instant};

use telegram_callmedia::audio_cpal::{start_capture, start_playback, CpalCapture, CpalPlayback};
use telegram_callmedia::codec::{
    packet_duration_samples, EncoderConfig, VoiceDecoder, VoiceEncoder,
};
use telegram_callmedia::FRAME_20MS;

/// Taxa de todo o pipeline de voz (Opus/ring do callmedia).
pub const SAMPLE_RATE_HZ: u32 = 48_000;
/// Barras da waveform de mensagem de voz do Telegram.
pub const WAVEFORM_BARS: usize = 100;
/// Valor máximo de uma barra no formato do Telegram (5 bits).
pub const WAVEFORM_MAX: u8 = 31;
/// Preskip do OpusHead (atraso do encoder a 48 kHz, RFC 7845 §5.1).
const OPUS_PRESKIP: u16 = 312;
/// Duração máxima de uma gravação (o Telegram aceita bem mais; o teto
/// aqui protege a memória: 10 min mono f32 ≈ 115 MiB de PCM cru).
pub const MAX_RECORD_SECS: f64 = 600.0;
/// Abaixo disto o press-and-hold é tratado como toque acidental.
pub const MIN_RECORD_SECS: f64 = 0.4;

// ---------------------------------------------------------------------
// Helpers puros
// ---------------------------------------------------------------------

/// Duração `m:ss` (ou `h:mm:ss` a partir de 1 h), como nos players.
pub fn format_duration(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.round() as u64
    } else {
        0
    };
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Waveform estilo Telegram a partir de PCM mono: `bars` barras com
/// pico por janela, normalizadas p/ 0..=31 (escala log suave p/ voz
/// baixa continuar visível). Silêncio total = barras em 0.
pub fn waveform_bars(samples: &[f32], bars: usize) -> Vec<u8> {
    if bars == 0 {
        return Vec::new();
    }
    if samples.is_empty() {
        return vec![0; bars];
    }
    let mut peaks = vec![0.0f32; bars];
    for (i, peak) in peaks.iter_mut().enumerate() {
        let start = i * samples.len() / bars;
        let end = ((i + 1) * samples.len() / bars)
            .max(start + 1)
            .min(samples.len());
        *peak = samples[start..end]
            .iter()
            .fold(0.0f32, |acc, s| acc.max(s.abs()));
    }
    let max = peaks.iter().fold(0.0f32, |a, p| a.max(*p));
    if max <= f32::EPSILON {
        return vec![0; bars];
    }
    peaks
        .iter()
        .map(|p| {
            // sqrt comprime a dinâmica (voz sussurrada ainda aparece).
            let v = (p / max).sqrt() * f32::from(WAVEFORM_MAX);
            v.round().clamp(0.0, f32::from(WAVEFORM_MAX)) as u8
        })
        .collect()
}

/// Normaliza a waveform que o servidor manda (bytes 0..=31, qualquer
/// quantidade) p/ `bars` alturas 0..=1 p/ desenho: downsample por pico
/// quando há mais barras que o alvo, upsample por vizinho quando há
/// menos. Sem waveform (`None`/vazia) devolve barras baixas uniformes
/// — a UI desenha uma linha honesta em vez de inventar forma.
pub fn waveform_heights(waveform: Option<&[u8]>, bars: usize) -> Vec<f32> {
    if bars == 0 {
        return Vec::new();
    }
    let Some(wf) = waveform.filter(|w| !w.is_empty()) else {
        return vec![0.18; bars];
    };
    (0..bars)
        .map(|i| {
            let start = i * wf.len() / bars;
            let end = ((i + 1) * wf.len() / bars).max(start + 1).min(wf.len());
            let peak = wf[start..end].iter().copied().max().unwrap_or(0);
            (f32::from(peak.min(WAVEFORM_MAX)) / f32::from(WAVEFORM_MAX)).clamp(0.06, 1.0)
        })
        .collect()
}

/// Nível 0..=1 p/ medidor (RMS em dBFS mapeado de -60..0 dB).
pub fn level_from_samples(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    if mean_sq <= 0.0 {
        return 0.0;
    }
    let db = 10.0 * mean_sq.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Reamostra mono linear (suficiente p/ voz e p/ velocidade do player;
/// o device resampla o ring de 48 kHz p/ a taxa dele no callmedia).
pub fn resample_linear(samples: &[f32], from_hz: u32, to_hz: u32) -> Vec<f32> {
    if samples.is_empty() || from_hz == 0 || to_hz == 0 {
        return Vec::new();
    }
    if from_hz == to_hz {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to_hz) / u64::from(from_hz)) as usize;
    let step = f64::from(from_hz) / f64::from(to_hz);
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let a = samples.get(idx).copied().unwrap_or(0.0);
            let b = samples.get(idx + 1).copied().unwrap_or(a);
            a + (b - a) * frac
        })
        .collect()
}

/// Ciclo de velocidade do botão de voz: 1× → 1.5× → 2× → 1×.
pub fn next_speed(speed: f32) -> f32 {
    if speed < 1.25 {
        1.5
    } else if speed < 1.75 {
        2.0
    } else {
        1.0
    }
}

/// Rótulo do botão de velocidade ("1×", "1.5×", "2×").
pub fn speed_label(speed: f32) -> String {
    if (speed - speed.round()).abs() < 0.01 {
        format!("{}×", speed.round() as i32)
    } else {
        format!("{speed:.1}×")
    }
}

// ---------------------------------------------------------------------
// OGG-Opus (mux/demux próprios sobre o rusty-opus do callmedia)
// ---------------------------------------------------------------------

/// CRC OGG (polinômio 0x04c11db7, sem reflexão — RFC 3533 §6).
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn ogg_page(
    out: &mut Vec<u8>,
    header_type: u8,
    granule: u64,
    serial: u32,
    seq: u32,
    packets: &[&[u8]],
) {
    // Segmentos de 255: pacote múltiplo de 255 ganha segmento 0 final.
    let mut segments: Vec<u8> = Vec::new();
    for packet in packets {
        let mut rest = packet.len();
        while rest >= 255 {
            segments.push(255);
            rest -= 255;
        }
        segments.push(rest as u8);
    }
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0); // versão
    out.push(header_type);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]); // CRC (preenchido abaixo)
    out.push(segments.len() as u8);
    out.extend_from_slice(&segments);
    for packet in packets {
        out.extend_from_slice(packet);
    }
    let crc = ogg_crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

/// Codifica PCM mono 48 kHz como OGG-Opus (mensagem de voz do
/// Telegram: VoIP, ~32 kbps). Entrada é zerada até múltiplo de 20 ms.
pub fn encode_ogg_opus(pcm48_mono: &[f32]) -> Result<Vec<u8>, String> {
    if pcm48_mono.is_empty() {
        return Err("gravação vazia".to_string());
    }
    let mut encoder = VoiceEncoder::new(EncoderConfig {
        bitrate_bps: 32_000,
        complexity: 9,
        use_inband_fec: false,
        use_dtx: false,
    })
    .map_err(|e| format!("encoder Opus: {e}"))?;
    let serial: u32 = 0x5447_5658; // "TGVX" — serial arbitrário fixo
    let mut out = Vec::new();
    let mut seq = 0u32;

    // OpusHead: versão 1, mono, preskip, 48 kHz, ganho 0, família 0.
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(1);
    head.extend_from_slice(&OPUS_PRESKIP.to_le_bytes());
    head.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    ogg_page(&mut out, 0x02, 0, serial, seq, &[&head]); // BOS
    seq += 1;

    let vendor = b"telegram-rust";
    let mut tags = Vec::new();
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes()); // sem comentários
    ogg_page(&mut out, 0x00, 0, serial, seq, &[&tags]);
    seq += 1;

    // Páginas de áudio: até 50 pacotes (1 s) por página.
    let frames = pcm48_mono.len().div_ceil(FRAME_20MS);
    let total_samples = (frames * FRAME_20MS) as u64;
    let mut packet_buf: Vec<Vec<u8>> = Vec::new();
    let mut padded = vec![0.0f32; FRAME_20MS];
    for frame in 0..frames {
        let chunk =
            &pcm48_mono[frame * FRAME_20MS..((frame + 1) * FRAME_20MS).min(pcm48_mono.len())];
        padded.fill(0.0);
        padded[..chunk.len()].copy_from_slice(chunk);
        let packet = encoder
            .encode_20ms(&padded)
            .map_err(|e| format!("encode Opus: {e}"))?
            .to_vec();
        packet_buf.push(packet);
        let last = frame + 1 == frames;
        if packet_buf.len() == 50 || last {
            let done_samples = ((frame + 1) * FRAME_20MS) as u64;
            let granule = u64::from(OPUS_PRESKIP) + done_samples.min(total_samples);
            let refs: Vec<&[u8]> = packet_buf.iter().map(Vec::as_slice).collect();
            ogg_page(
                &mut out,
                if last { 0x04 } else { 0x00 }, // EOS na última
                granule,
                serial,
                seq,
                &refs,
            );
            seq += 1;
            packet_buf.clear();
        }
    }
    Ok(out)
}

/// `true` se os bytes são OGG com `OpusHead` (mensagem de voz).
pub fn is_ogg_opus(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS") && bytes.windows(8).take(64).any(|w| w == b"OpusHead")
}

/// Áudio decodificado pronto p/ o player (mono; estéreo é downmixado
/// — a saída do callmedia é o ring mono 48 kHz).
#[derive(Clone, Debug)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub mono: Vec<f32>,
}

impl DecodedAudio {
    pub fn duration_secs(&self) -> f64 {
        self.mono.len() as f64 / f64::from(self.sample_rate.max(1))
    }
    /// PCM já na taxa do ring (48 kHz).
    pub fn mono48(&self) -> Vec<f32> {
        resample_linear(&self.mono, self.sample_rate, SAMPLE_RATE_HZ)
    }
}

/// Demux + decode OGG-Opus → PCM mono 48 kHz (aplica preskip e o
/// corte final pelo granulepos quando presentes).
pub fn decode_ogg_opus(bytes: &[u8]) -> Result<DecodedAudio, String> {
    if !bytes.starts_with(b"OggS") {
        return Err("não é OGG".to_string());
    }
    let mut decoder = VoiceDecoder::new().map_err(|e| format!("decoder Opus: {e}"))?;
    let mut pcm: Vec<f32> = Vec::new();
    let mut preskip = 0usize;
    let mut final_granule: Option<u64> = None;
    let mut packet: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    let mut saw_head = false;
    let mut frame_out = vec![0.0f32; 5760]; // 120 ms, maior pacote Opus

    while pos + 27 <= bytes.len() {
        if &bytes[pos..pos + 4] != b"OggS" {
            // Ressincroniza na próxima página (arquivo com lixo no meio).
            match bytes[pos + 1..].windows(4).position(|w| w == b"OggS") {
                Some(off) => {
                    pos += 1 + off;
                    continue;
                }
                None => break,
            }
        }
        let granule = u64::from_le_bytes(
            bytes[pos + 6..pos + 14]
                .try_into()
                .map_err(|_| "página OGG truncada".to_string())?,
        );
        let n_segments = usize::from(bytes[pos + 26]);
        let seg_start = pos + 27;
        if seg_start + n_segments > bytes.len() {
            return Err("página OGG truncada".to_string());
        }
        let segments = &bytes[seg_start..seg_start + n_segments];
        let mut cursor = seg_start + n_segments;
        for &seg in segments {
            let seg = usize::from(seg);
            if cursor + seg > bytes.len() {
                return Err("página OGG truncada".to_string());
            }
            packet.extend_from_slice(&bytes[cursor..cursor + seg]);
            cursor += seg;
            if seg < 255 {
                // Pacote completo.
                if packet.starts_with(b"OpusHead") {
                    saw_head = true;
                    if packet.len() >= 12 {
                        preskip = usize::from(u16::from_le_bytes([packet[10], packet[11]]));
                    }
                } else if packet.starts_with(b"OpusTags") {
                    // metadados: ignora
                } else if !packet.is_empty() {
                    let want = packet_duration_samples(&packet).unwrap_or(FRAME_20MS);
                    let out_len = want.min(frame_out.len());
                    match decoder.decode(&packet, &mut frame_out[..out_len]) {
                        Ok(n) => pcm.extend_from_slice(&frame_out[..n.min(out_len)]),
                        Err(_) => {
                            // Pacote ruim vira silêncio do mesmo tamanho
                            // (PLC manual) em vez de matar a mensagem.
                            pcm.extend(std::iter::repeat_n(0.0, out_len));
                        }
                    }
                }
                packet.clear();
            }
        }
        if granule != u64::MAX {
            final_granule = Some(granule);
        }
        pos = cursor;
    }
    if !saw_head {
        return Err("OGG sem OpusHead (Vorbis? use decode_audio_bytes)".to_string());
    }
    if pcm.is_empty() {
        return Err("OGG-Opus sem áudio".to_string());
    }
    // Preskip sai do começo; granule final corta o padding do fim.
    let skip = preskip.min(pcm.len());
    let mut mono = pcm.split_off(skip);
    if let Some(granule) = final_granule {
        let want = (granule as usize).saturating_sub(preskip);
        if want > 0 && want < mono.len() {
            mono.truncate(want);
        }
    }
    Ok(DecodedAudio {
        sample_rate: SAMPLE_RATE_HZ,
        mono,
    })
}

/// Decode genérico p/ voz/áudio: OGG-Opus pelo caminho próprio;
/// MP3/FLAC/AAC/Ogg-Vorbis/WAV pelo symphonia do mini-app.
pub fn decode_audio_bytes(bytes: &[u8]) -> Result<DecodedAudio, String> {
    if is_ogg_opus(bytes) {
        return decode_ogg_opus(bytes);
    }
    let decoded = telegram_miniapp::webaudio::decode_audio(bytes)?;
    let mono = match decoded.channels.len() {
        0 => return Err("áudio sem canais".to_string()),
        1 => decoded.channels.into_iter().next().unwrap_or_default(),
        _ => {
            let (l, r) = (&decoded.channels[0], &decoded.channels[1]);
            l.iter().zip(r.iter()).map(|(a, b)| (a + b) * 0.5).collect()
        }
    };
    if mono.is_empty() {
        return Err("áudio vazio".to_string());
    }
    Ok(DecodedAudio {
        sample_rate: decoded.sample_rate,
        mono,
    })
}

/// WAV PCM16 mono (fallback declarado p/ exportar/debug; o envio de
/// voz usa OGG-Opus de [`encode_ogg_opus`]).
pub fn encode_wav(pcm: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------
// Gravador (press-and-hold)
// ---------------------------------------------------------------------

/// Resultado de uma gravação pronta p/ enviar como mensagem de voz.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedVoice {
    /// OGG-Opus (formato que o Telegram espera p/ voice note).
    pub ogg_opus: Vec<u8>,
    /// Waveform 100 barras 0..=31 p/ o `documentAttributeAudio`.
    pub waveform: Vec<u8>,
    pub duration_secs: f64,
    /// PCM mono 48 kHz (preview local sem re-decodificar).
    pub pcm48: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecorderState {
    Idle,
    Recording,
    /// Sem microfone/permissão/device — mensagem p/ mostrar ao usuário.
    Error(String),
}

/// Gravador de mensagem de voz. Uso press-and-hold: [`Self::start`] no
/// apertar, [`Self::poll`] a cada frame (nível + drena o ring),
/// [`Self::stop`] no soltar (devolve a gravação ou `None` se foi um
/// toque curto demais), [`Self::cancel`] p/ descartar (arrastar p/ o
/// lado / Esc). A captura é a borda do callmedia (cpal/AAudio).
pub struct VoiceRecorder {
    capture: Option<CpalCapture>,
    pcm: Vec<f32>,
    started: Option<Instant>,
    level: f32,
    state: RecorderState,
}

impl Default for VoiceRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceRecorder {
    pub fn new() -> Self {
        Self {
            capture: None,
            pcm: Vec::new(),
            started: None,
            level: 0.0,
            state: RecorderState::Idle,
        }
    }

    pub fn state(&self) -> &RecorderState {
        &self.state
    }

    pub fn is_recording(&self) -> bool {
        self.state == RecorderState::Recording
    }

    /// Gravador fictício p/ demo/screenshot da barra de gravação
    /// (sem microfone): PCM sintético + timer em andamento.
    pub fn demo_recording() -> Self {
        Self {
            capture: None,
            pcm: demo_voice_pcm(),
            started: Instant::now().checked_sub(Duration::from_secs(7)),
            level: 0.5,
            state: RecorderState::Recording,
        }
    }

    /// Nível atual 0..=1 p/ o medidor (atualizado no [`Self::poll`]).
    pub fn level(&self) -> f32 {
        self.level
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.started
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Abre o microfone e começa. Erro (sem device/permissão) fica no
    /// estado e também volta como `Err` — nada é fingido.
    pub fn start(&mut self) -> Result<(), String> {
        if self.is_recording() {
            return Ok(());
        }
        match start_capture() {
            Ok(capture) => {
                self.capture = Some(capture);
                self.pcm.clear();
                self.level = 0.0;
                self.started = Some(Instant::now());
                self.state = RecorderState::Recording;
                Ok(())
            }
            Err(e) => {
                let msg = format!("sem acesso ao microfone: {e}");
                self.state = RecorderState::Error(msg.clone());
                Err(msg)
            }
        }
    }

    /// Drena o ring p/ o buffer e atualiza o nível. Chamar por frame
    /// enquanto grava. Para sozinho ao bater [`MAX_RECORD_SECS`]
    /// (a UI então chama [`Self::stop`] p/ colher).
    pub fn poll(&mut self) {
        if !self.is_recording() {
            return;
        }
        if let Some(capture) = &self.capture {
            if capture.is_disconnected() {
                self.state = RecorderState::Error("microfone desconectado".to_string());
                self.capture = None;
                return;
            }
            let mut scratch = [0.0f32; 4096];
            let mut last_level = 0.0f32;
            loop {
                let n = capture.ring.pop_into(&mut scratch);
                if n == 0 {
                    break;
                }
                last_level = level_from_samples(&scratch[..n]);
                self.pcm.extend_from_slice(&scratch[..n]);
                if n < scratch.len() {
                    break;
                }
            }
            // Decay suave p/ o medidor não piscar entre frames.
            self.level = (self.level * 0.6).max(last_level);
        }
        if self.elapsed_secs() >= MAX_RECORD_SECS {
            // Fecha a captura mas mantém o PCM p/ o stop() colher.
            self.capture = None;
        }
    }

    /// Waveform parcial (preview enquanto grava).
    pub fn preview_waveform(&self) -> Vec<u8> {
        waveform_bars(&self.pcm, WAVEFORM_BARS)
    }

    /// Termina e codifica. `Ok(None)` = toque curto demais (descartado,
    /// como no oficial). `Err` = falha de encode/sem gravação.
    pub fn stop(&mut self) -> Result<Option<RecordedVoice>, String> {
        self.poll();
        self.capture = None;
        self.started = None;
        self.level = 0.0;
        let was_error = matches!(self.state, RecorderState::Error(_));
        self.state = RecorderState::Idle;
        let pcm = std::mem::take(&mut self.pcm);
        let duration = pcm.len() as f64 / f64::from(SAMPLE_RATE_HZ);
        if was_error && pcm.is_empty() {
            return Err("gravação interrompida (microfone)".to_string());
        }
        if duration < MIN_RECORD_SECS {
            return Ok(None);
        }
        let ogg_opus = encode_ogg_opus(&pcm)?;
        Ok(Some(RecordedVoice {
            waveform: waveform_bars(&pcm, WAVEFORM_BARS),
            duration_secs: duration,
            ogg_opus,
            pcm48: pcm,
        }))
    }

    /// Descarta a gravação em andamento (sem codificar).
    pub fn cancel(&mut self) {
        self.capture = None;
        self.pcm.clear();
        self.started = None;
        self.level = 0.0;
        self.state = RecorderState::Idle;
    }
}

// ---------------------------------------------------------------------
// Player (voz + áudio/música)
// ---------------------------------------------------------------------

/// Player mono 48 kHz sobre o ring do callmedia, com seek e
/// velocidade. A posição vem de um relógio ancorado (o ring é
/// alimentado ~0.25 s à frente); pausar drena o ring, seek limpa e
/// reancora. Sem device de saída, `play` devolve `Err` e a posição
/// fica congelada (honesto: nada toca).
pub struct AudioPlayer {
    playback: Option<CpalPlayback>,
    pcm48: Vec<f32>,
    /// Posição (segundos na fonte) quando o relógio foi ancorado.
    anchor_pos: f64,
    anchor_at: Option<Instant>,
    /// Amostras da fonte já empurradas p/ o ring desde a âncora.
    fed: usize,
    playing: bool,
    finished: bool,
    speed: f32,
    volume: f32,
    error: Option<String>,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    pub fn new() -> Self {
        Self {
            playback: None,
            pcm48: Vec::new(),
            anchor_pos: 0.0,
            anchor_at: None,
            fed: 0,
            playing: false,
            finished: false,
            speed: 1.0,
            volume: 1.0,
            error: None,
        }
    }

    /// Carrega bytes de arquivo (OGG-Opus/MP3/FLAC/AAC/Vorbis/WAV).
    pub fn load_bytes(&mut self, bytes: &[u8]) -> Result<f64, String> {
        let decoded = decode_audio_bytes(bytes)?;
        Ok(self.load_decoded(&decoded))
    }

    /// Carrega áudio já decodificado; devolve a duração em segundos.
    pub fn load_decoded(&mut self, decoded: &DecodedAudio) -> f64 {
        self.stop();
        self.pcm48 = decoded.mono48();
        self.error = None;
        self.duration_secs()
    }

    /// Carrega PCM mono 48 kHz direto (preview da própria gravação).
    pub fn load_pcm48(&mut self, pcm48: Vec<f32>) -> f64 {
        self.stop();
        self.pcm48 = pcm48;
        self.error = None;
        self.duration_secs()
    }

    pub fn duration_secs(&self) -> f64 {
        self.pcm48.len() as f64 / f64::from(SAMPLE_RATE_HZ)
    }

    pub fn is_loaded(&self) -> bool {
        !self.pcm48.is_empty()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Posição atual na fonte (segundos), limitada à duração.
    pub fn position_secs(&self) -> f64 {
        let pos = match (self.playing, self.anchor_at) {
            (true, Some(at)) => {
                self.anchor_pos + at.elapsed().as_secs_f64() * f64::from(self.speed)
            }
            _ => self.anchor_pos,
        };
        pos.clamp(0.0, self.duration_secs())
    }

    /// Fração tocada 0..=1 (p/ waveform/progresso).
    pub fn progress(&self) -> f32 {
        let dur = self.duration_secs();
        if dur <= 0.0 {
            0.0
        } else {
            (self.position_secs() / dur).clamp(0.0, 1.0) as f32
        }
    }

    fn ensure_device(&mut self) -> Result<(), String> {
        if self.playback.is_none() {
            match start_playback() {
                Ok(pb) => self.playback = Some(pb),
                Err(e) => {
                    let msg = format!("sem saída de áudio: {e}");
                    self.error = Some(msg.clone());
                    return Err(msg);
                }
            }
        }
        Ok(())
    }

    fn drain_ring(&mut self) {
        if let Some(pb) = &self.playback {
            let mut scratch = [0.0f32; 8192];
            loop {
                let n = pb.ring.pop_into(&mut scratch);
                if n < scratch.len() {
                    break;
                }
            }
        }
    }

    pub fn play(&mut self) -> Result<(), String> {
        if !self.is_loaded() {
            return Err("nada carregado p/ tocar".to_string());
        }
        if self.finished || self.position_secs() >= self.duration_secs() {
            self.anchor_pos = 0.0;
            self.finished = false;
        }
        self.ensure_device()?;
        self.error = None;
        self.anchor_at = Some(Instant::now());
        self.fed = (self.anchor_pos * f64::from(SAMPLE_RATE_HZ)) as usize;
        self.playing = true;
        Ok(())
    }

    pub fn pause(&mut self) {
        if self.playing {
            self.anchor_pos = self.position_secs();
        }
        self.playing = false;
        self.anchor_at = None;
        self.drain_ring();
    }

    pub fn toggle(&mut self) -> Result<(), String> {
        if self.playing {
            self.pause();
            Ok(())
        } else {
            self.play()
        }
    }

    /// Para e volta ao início (troca de mensagem).
    pub fn stop(&mut self) {
        self.playing = false;
        self.finished = false;
        self.anchor_pos = 0.0;
        self.anchor_at = None;
        self.fed = 0;
        self.drain_ring();
    }

    /// Seek absoluto (segundos na fonte). Funciona tocando ou pausado.
    pub fn seek(&mut self, secs: f64) {
        let target = secs.clamp(0.0, self.duration_secs());
        self.anchor_pos = target;
        self.finished = false;
        self.drain_ring();
        self.fed = (target * f64::from(SAMPLE_RATE_HZ)) as usize;
        if self.playing {
            self.anchor_at = Some(Instant::now());
        }
    }

    /// Velocidade (0.5..=2.0; o botão de voz usa 1/1.5/2). Reancora o
    /// relógio e limpa o ring p/ a troca valer já.
    pub fn set_speed(&mut self, speed: f32) {
        let pos = self.position_secs();
        self.speed = speed.clamp(0.5, 2.0);
        self.anchor_pos = pos;
        self.drain_ring();
        self.fed = (pos * f64::from(SAMPLE_RATE_HZ)) as usize;
        if self.playing {
            self.anchor_at = Some(Instant::now());
        }
    }

    pub fn cycle_speed(&mut self) -> f32 {
        self.set_speed(next_speed(self.speed));
        self.speed
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    /// Alimenta o ring e detecta o fim. Chamar a cada frame enquanto
    /// a mensagem está visível; pede repaint via retorno `true`
    /// enquanto toca.
    pub fn poll(&mut self) -> bool {
        if !self.playing {
            return false;
        }
        if let Some(pb) = &self.playback {
            if pb.is_disconnected() {
                self.error = Some("saída de áudio desconectada".to_string());
                self.pause();
                self.playback = None;
                return false;
            }
        }
        let pos = self.position_secs();
        if pos >= self.duration_secs() {
            self.playing = false;
            self.finished = true;
            self.anchor_pos = self.duration_secs();
            self.anchor_at = None;
            return false;
        }
        // Empurra até posição + 0.25 s (na fonte), reamostrando pela
        // velocidade e aplicando o volume.
        let target = ((pos + 0.25 * f64::from(self.speed)) * f64::from(SAMPLE_RATE_HZ)) as usize;
        let target = target.min(self.pcm48.len());
        if self.fed < target {
            if let Some(pb) = &self.playback {
                let src = &self.pcm48[self.fed..target];
                let out: Vec<f32> = if (self.speed - 1.0).abs() < 0.01 {
                    src.iter().map(|s| s * self.volume).collect()
                } else {
                    // step = speed: consome a fonte mais rápido.
                    let step = f64::from(self.speed);
                    let n = (src.len() as f64 / step) as usize;
                    (0..n)
                        .map(|i| {
                            let p = i as f64 * step;
                            let idx = p.floor() as usize;
                            let frac = (p - idx as f64) as f32;
                            let a = src.get(idx).copied().unwrap_or(0.0);
                            let b = src.get(idx + 1).copied().unwrap_or(a);
                            (a + (b - a) * frac) * self.volume
                        })
                        .collect()
                };
                pb.ring.push(&out);
            }
            self.fed = target;
        }
        true
    }
}

// ---------------------------------------------------------------------
// Demo (dados p/ a wave de integração testar sem servidor)
// ---------------------------------------------------------------------

/// PCM de demo: varredura senoidal 220→440 Hz, 2 s, com envelope.
pub fn demo_voice_pcm() -> Vec<f32> {
    let n = SAMPLE_RATE_HZ as usize * 2;
    let mut phase = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / f64::from(SAMPLE_RATE_HZ);
            let freq = 220.0 + 110.0 * t;
            phase += std::f64::consts::TAU * freq / f64::from(SAMPLE_RATE_HZ);
            let env = (t * 4.0).min(1.0) * (1.0 - (t - 1.6).max(0.0) / 0.4).clamp(0.0, 1.0);
            (phase.sin() * 0.5 * env) as f32
        })
        .collect()
}

/// Gravação de demo já codificada (OGG-Opus + waveform).
pub fn demo_recorded_voice() -> RecordedVoice {
    let pcm = demo_voice_pcm();
    RecordedVoice {
        ogg_opus: encode_ogg_opus(&pcm).unwrap_or_default(),
        waveform: waveform_bars(&pcm, WAVEFORM_BARS),
        duration_secs: pcm.len() as f64 / f64::from(SAMPLE_RATE_HZ),
        pcm48: pcm,
    }
}

/// Duração formatada de uma gravação/áudio p/ rótulos (atalho).
pub fn duration_label(secs: f64) -> String {
    format_duration(secs)
}

/// `Duration` → segundos (atalho p/ chamadores com relógio próprio).
pub fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn duration_format() {
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(7.4), "0:07");
        assert_eq!(format_duration(65.0), "1:05");
        assert_eq!(format_duration(3725.0), "1:02:05");
        assert_eq!(format_duration(-3.0), "0:00");
        assert_eq!(format_duration(f64::NAN), "0:00");
    }

    #[test]
    fn waveform_downsample_and_scale() {
        // 1000 amostras: primeira metade silêncio, segunda pico 1.0.
        let mut samples = vec![0.0f32; 500];
        samples.extend(std::iter::repeat_n(1.0, 500));
        let bars = waveform_bars(&samples, 100);
        assert_eq!(bars.len(), 100);
        assert_eq!(bars[0], 0);
        assert_eq!(bars[99], WAVEFORM_MAX);
        assert!(waveform_bars(&[], 10).iter().all(|b| *b == 0));
        assert_eq!(waveform_bars(&[0.5], 0).len(), 0);
    }

    #[test]
    fn waveform_heights_from_telegram_bytes() {
        let wf: Vec<u8> = (0..100).map(|i| (i % 32) as u8).collect();
        let h = waveform_heights(Some(&wf), 50);
        assert_eq!(h.len(), 50);
        assert!(h.iter().all(|v| (0.06..=1.0).contains(v)));
        // Sem waveform: linha baixa uniforme, sem inventar forma.
        assert!(waveform_heights(None, 4).iter().all(|v| *v == 0.18));
        // Upsample (menos barras que o alvo) não quebra.
        assert_eq!(waveform_heights(Some(&[31]), 8).len(), 8);
    }

    #[test]
    fn level_and_resample() {
        assert_eq!(level_from_samples(&[]), 0.0);
        assert_eq!(level_from_samples(&[0.0; 100]), 0.0);
        assert!(level_from_samples(&[0.9; 100]) > 0.8);
        let half = resample_linear(&vec![1.0; 480], 48_000, 24_000);
        assert_eq!(half.len(), 240);
        assert_eq!(resample_linear(&[0.5; 10], 48_000, 48_000).len(), 10);
    }

    #[test]
    fn speed_cycle() {
        assert_eq!(next_speed(1.0), 1.5);
        assert_eq!(next_speed(1.5), 2.0);
        assert_eq!(next_speed(2.0), 1.0);
        assert_eq!(speed_label(1.0), "1×");
        assert_eq!(speed_label(1.5), "1.5×");
    }

    #[test]
    fn ogg_opus_roundtrip() {
        let pcm = demo_voice_pcm(); // 2 s
        let ogg = encode_ogg_opus(&pcm).expect("encode");
        assert!(is_ogg_opus(&ogg));
        let decoded = decode_ogg_opus(&ogg).expect("decode");
        let dur = decoded.duration_secs();
        assert!((dur - 2.0).abs() < 0.1, "duração {dur}");
        assert!(decoded.mono.iter().any(|s| s.abs() > 0.05));
        // Caminho genérico também reconhece.
        assert!(decode_audio_bytes(&ogg).is_ok());
        assert!(decode_ogg_opus(b"lixo").is_err());
        assert!(!is_ogg_opus(b"RIFF....WAVE"));
    }

    #[test]
    fn wav_fallback_roundtrip() {
        let pcm = demo_voice_pcm();
        let wav = encode_wav(&pcm, SAMPLE_RATE_HZ);
        assert!(wav.starts_with(b"RIFF"));
        let decoded = decode_audio_bytes(&wav).expect("wav decode");
        assert!((decoded.duration_secs() - 2.0).abs() < 0.05);
    }

    #[test]
    fn player_state_without_device() {
        let mut player = AudioPlayer::new();
        assert!(!player.is_loaded());
        assert!(player.play().is_err()); // nada carregado: erro honesto
        player.load_pcm48(demo_voice_pcm());
        assert!((player.duration_secs() - 2.0).abs() < 0.01);
        player.seek(1.0);
        assert!((player.position_secs() - 1.0).abs() < 0.01);
        assert!((player.progress() - 0.5).abs() < 0.01);
        player.set_speed(1.5);
        assert_eq!(player.speed(), 1.5);
        player.stop();
        assert_eq!(player.position_secs(), 0.0);
    }

    #[test]
    fn recorder_idle_stop_is_none() {
        let mut rec = VoiceRecorder::new();
        assert_eq!(rec.stop().unwrap(), None);
        rec.cancel();
        assert!(!rec.is_recording());
    }
}

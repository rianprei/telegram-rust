//! Opus mono 48 kHz via `rusty-opus` (puro, zero deps).
//!
//! Encoder VoIP 20 ms com FEC in-band ligado (o envelope do Telegram
//! anuncia `useinbandfec=1`), DTX desligado por padrão (group call:
//! silêncio contínuo mantém ICE/SRTP vivos e o SFU mede nível).
//! Decoder com PLC (pacote vazio) e FEC (`decode_fec`).

use rusty_opus::{Application, OpusDecoder, OpusEncoder};

use crate::{MediaError, Result, FRAME_20MS};

/// Tamanho máximo de um pacote Opus de 20 ms que alocamos.
pub const MAX_PACKET_BYTES: usize = 1275;

/// Config do encoder (defaults = voz de group call).
#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub bitrate_bps: i32,
    pub complexity: i32,
    pub use_inband_fec: bool,
    pub use_dtx: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            // tgcalls usa ~32-64 kbps p/ voz mono; 48k é o meio-termo.
            bitrate_bps: 48_000,
            complexity: 9,
            use_inband_fec: true,
            use_dtx: false,
        }
    }
}

pub struct VoiceEncoder {
    inner: OpusEncoder,
    buf: Vec<u8>,
}

impl VoiceEncoder {
    pub fn new(config: EncoderConfig) -> Result<Self> {
        let mut inner = OpusEncoder::new(48_000, 1, Application::Voip)
            .map_err(|e| MediaError::Codec(format!("encoder init: {e:?}")))?;
        inner.bitrate_bps = config.bitrate_bps.clamp(6_000, 510_000);
        inner.complexity = config.complexity.clamp(0, 10);
        inner.use_inband_fec = config.use_inband_fec;
        inner.use_dtx = config.use_dtx;
        Ok(Self {
            inner,
            buf: vec![0u8; MAX_PACKET_BYTES],
        })
    }

    /// Codifica um frame de 20 ms (960 amostras). Devolve o pacote.
    pub fn encode_20ms(&mut self, pcm: &[f32]) -> Result<&[u8]> {
        crate::pcm::check_frame(pcm, FRAME_20MS)?;
        let n = self
            .inner
            .encode(pcm, FRAME_20MS, &mut self.buf)
            .map_err(|e| MediaError::Codec(format!("encode: {e:?}")))?;
        Ok(&self.buf[..n])
    }

    /// Codifica p/ um buffer do chamador (evita cópia no pipeline).
    pub fn encode_20ms_into(&mut self, pcm: &[f32], out: &mut Vec<u8>) -> Result<()> {
        let packet = self.encode_20ms(pcm)?.to_vec();
        out.clear();
        out.extend_from_slice(&packet);
        Ok(())
    }
}

pub struct VoiceDecoder {
    inner: OpusDecoder,
}

impl VoiceDecoder {
    pub fn new() -> Result<Self> {
        let inner = OpusDecoder::new(48_000, 1)
            .map_err(|e| MediaError::Codec(format!("decoder init: {e:?}")))?;
        Ok(Self { inner })
    }

    /// Decodifica um pacote p/ `out`; devolve amostras escritas.
    /// Pacote vazio = PLC do tamanho de `out` (múltiplo válido Opus).
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize> {
        if out.is_empty() {
            return Err(MediaError::BadFrameSize {
                expected: FRAME_20MS,
                got: 0,
            });
        }
        self.inner
            .decode(packet, out.len(), out)
            .map_err(|e| MediaError::Codec(format!("decode: {e:?}")))
    }

    /// PLC explícito de `samples` (480/960/...).
    pub fn plc(&mut self, out: &mut [f32]) -> Result<usize> {
        self.decode(&[], out)
    }

    /// Recupera o frame anterior a partir do FEC in-band deste pacote.
    pub fn decode_fec(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize> {
        if out.is_empty() {
            return Err(MediaError::BadFrameSize {
                expected: FRAME_20MS,
                got: 0,
            });
        }
        self.inner
            .decode_fec(packet, out.len(), out)
            .map_err(|e| MediaError::Codec(format!("decode_fec: {e:?}")))
    }

    /// Recria o estado (troca de SSRC / flush do jitter).
    pub fn reset(&mut self) -> Result<()> {
        *self = Self::new()?;
        Ok(())
    }
}

/// Duração de um pacote Opus em amostras/canal a 48 kHz, só pelo TOC
/// (RFC 6716 §3.1). `None` = pacote malformado. O NetEq precisa disto
/// no parse, antes de decodificar.
pub fn packet_duration_samples(packet: &[u8]) -> Option<usize> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    // Duração de um frame em ms*10 (2.5ms -> 25) por config 0..=31.
    const FRAME_MS_X10: [usize; 32] = [
        100, 200, 400, 600, // SILK NB
        100, 200, 400, 600, // SILK MB
        100, 200, 400, 600, // SILK WB
        100, 200, // Hybrid SWB
        100, 200, // Hybrid FB
        25, 50, 100, 200, // CELT NB
        25, 50, 100, 200, // CELT WB
        25, 50, 100, 200, // CELT SWB
        25, 50, 100, 200, // CELT FB
    ];
    let frame_ms_x10 = FRAME_MS_X10[config as usize];
    let frames = match toc & 0x03 {
        0 => 1,
        1 | 2 => 2,
        _ => {
            let count = *packet.get(1)? & 0x3f;
            if count == 0 {
                return None;
            }
            count as usize
        }
    };
    let total_ms_x10 = frame_ms_x10 * frames;
    if total_ms_x10 > 1200 {
        return None; // > 120 ms não é pacote Opus válido
    }
    // ms*10 -> amostras a 48 kHz: ms * 48 = ms_x10 * 48 / 10.
    Some(total_ms_x10 * 48 / 10)
}

/// Senoidal de teste (440 Hz padrão) com fase contínua entre frames.
pub fn sine_frame(freq_hz: f32, amplitude: f32, start_sample: u64, out: &mut [f32]) {
    for (i, s) in out.iter_mut().enumerate() {
        let t = (start_sample + i as u64) as f32 / 48_000.0;
        *s = amplitude * (2.0 * std::f32::consts::PI * freq_hz * t).sin();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn energy(samples: &[f32]) -> f64 {
        samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum()
    }

    #[test]
    fn loopback_senoidal_energia_e_correlacao() {
        let mut enc = VoiceEncoder::new(EncoderConfig::default()).unwrap();
        let mut dec = VoiceDecoder::new().unwrap();
        let frames = 50; // 1 s
        let mut input = vec![0.0f32; frames * FRAME_20MS];
        sine_frame(440.0, 0.5, 0, &mut input);
        let mut output = vec![0.0f32; frames * FRAME_20MS];
        let mut packet_bytes = 0usize;
        for f in 0..frames {
            let pcm = &input[f * FRAME_20MS..(f + 1) * FRAME_20MS];
            let packet = enc.encode_20ms(pcm).unwrap().to_vec();
            packet_bytes += packet.len();
            assert_eq!(packet_duration_samples(&packet), Some(FRAME_20MS));
            let out = &mut output[f * FRAME_20MS..(f + 1) * FRAME_20MS];
            let n = dec.decode(&packet, out).unwrap();
            assert_eq!(n, FRAME_20MS);
        }
        // Descarta 100 ms de warm-up (lookahead do codec).
        let skip = 5 * FRAME_20MS;
        let (inp, outp) = (&input[skip..], &output[skip..]);
        let (e_in, e_out) = (energy(inp), energy(outp));
        let ratio = e_out / e_in;
        assert!(
            (0.5..=1.6).contains(&ratio),
            "energia saída/entrada = {ratio:.3}"
        );
        // Correlação com busca de atraso (codec tem delay próprio).
        let mut best = 0.0f64;
        for lag in 0..960isize {
            let mut dot = 0.0f64;
            let mut norm = 0.0f64;
            for i in 0..(inp.len() as isize - 960) {
                let a = f64::from(inp[i as usize]);
                let b = f64::from(outp[(i + lag) as usize]);
                dot += a * b;
                norm += a * a;
            }
            if norm > 0.0 {
                best = best.max(dot / norm);
            }
        }
        assert!(best > 0.7, "correlação máxima = {best:.3}");
        // Bitrate efetivo perto do alvo (48 kbps = 6000 B/s, VBR folga).
        let bps = packet_bytes as f64 * 8.0;
        assert!(
            (20_000.0..=90_000.0).contains(&bps),
            "bitrate efetivo {bps:.0} bps ({packet_bytes} B em 1 s)"
        );
        println!("opus loopback: {packet_bytes} B/s, energia x{ratio:.3}, corr {best:.3}");
    }

    #[test]
    fn plc_e_pacote_malformado() {
        let mut enc = VoiceEncoder::new(EncoderConfig::default()).unwrap();
        let mut dec = VoiceDecoder::new().unwrap();
        let mut pcm = [0.0f32; FRAME_20MS];
        sine_frame(440.0, 0.5, 0, &mut pcm);
        for _ in 0..10 {
            let packet = enc.encode_20ms(&pcm).unwrap().to_vec();
            let mut out = [0.0f32; FRAME_20MS];
            dec.decode(&packet, &mut out).unwrap();
        }
        let mut plc = [0.0f32; FRAME_20MS];
        assert_eq!(dec.plc(&mut plc).unwrap(), FRAME_20MS);
        assert!(plc.iter().all(|s| s.is_finite() && s.abs() <= 1.5));
        assert_eq!(packet_duration_samples(&[]), None);
        assert_eq!(packet_duration_samples(&[0xff]), None); // code 3 sem count
    }

    #[test]
    fn duracao_toc_tabela() {
        // config 16 (CELT 2.5ms) code 0 -> 120 amostras
        assert_eq!(packet_duration_samples(&[16 << 3]), Some(120));
        // config 3 (SILK 60ms) code 1 -> 2 frames = 120ms = 5760
        assert_eq!(packet_duration_samples(&[(3 << 3) | 1]), Some(5760));
        // config 31 (CELT FB 20ms) code 3 count 3 -> 60ms = 2880
        assert_eq!(packet_duration_samples(&[(31 << 3) | 3, 3]), Some(2880));
    }
}

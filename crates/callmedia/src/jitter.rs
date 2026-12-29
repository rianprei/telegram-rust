//! Jitter buffer de recepção, por SSRC remoto.
//!
//! Dois níveis:
//! - [`SimpleJitter`]: reordenação por seq + PLC sinalizado, sem
//!   dependência de algoritmo adaptativo (fallback e teste).
//! - [`NetEqReceiver`]: NetEq real (crate `neteq`, port do WebRTC:
//!   delay adaptativo, time-stretch, PLC) com o decoder Opus **nosso**
//!   (rusty-opus) injetado via `AudioDecoderFactory` — o codec ropus
//!   do neteq fica fora da árvore.

use std::collections::BTreeMap;
use std::sync::Arc;

use neteq::api::audio_decoder::{AudioDecoder, AudioDecoderFactory, SpeechType};
use neteq::{AudioFrame, Config as NetEqConfig, NetEq, RtpHeader, RtpPacketInfo, SdpAudioFormat};

use crate::codec::{packet_duration_samples, VoiceDecoder};
use crate::{MediaError, Result, FRAME_10MS, FRAME_20MS};

// ---------------------------------------------------------------------
// SimpleJitter
// ---------------------------------------------------------------------

/// Pacote Opus recebido (payload sem header RTP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpAudioPacket {
    pub ssrc: u32,
    pub payload_type: u8,
    pub sequence_number: u16,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: Vec<u8>,
}

/// Saída de um tick do jitter simples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitterOutput {
    Packet(RtpAudioPacket),
    /// Buraco: gerar PLC de um frame.
    Plc,
    /// Ainda enchendo / nada p/ tocar.
    Empty,
}

/// Reordenador com profundidade-alvo em pacotes. Seq estendido p/
/// atravessar o wrap de u16; duplicados e atrasados são descartados
/// e contados.
#[derive(Debug)]
pub struct SimpleJitter {
    target_depth: usize,
    max_depth: usize,
    buffer: BTreeMap<i64, RtpAudioPacket>,
    next_seq: Option<i64>,
    highest_seq: Option<i64>,
    pub received: u64,
    pub duplicates: u64,
    pub late: u64,
    pub lost: u64,
}

impl SimpleJitter {
    pub fn new(target_depth: usize, max_depth: usize) -> Self {
        Self {
            target_depth: target_depth.max(1),
            max_depth: max_depth.max(target_depth).max(2),
            buffer: BTreeMap::new(),
            next_seq: None,
            highest_seq: None,
            received: 0,
            duplicates: 0,
            late: 0,
            lost: 0,
        }
    }

    fn extend(&self, seq: u16) -> i64 {
        match self.highest_seq {
            None => i64::from(seq),
            Some(high) => {
                let base = high & !0xffff;
                let mut cand = base | i64::from(seq);
                if cand < high - 0x8000 {
                    cand += 0x1_0000;
                } else if cand > high + 0x8000 {
                    cand -= 0x1_0000;
                }
                cand
            }
        }
    }

    pub fn push(&mut self, packet: RtpAudioPacket) {
        self.received += 1;
        let ext = self.extend(packet.sequence_number);
        if let Some(next) = self.next_seq {
            if ext < next {
                self.late += 1;
                return;
            }
        }
        if self.buffer.contains_key(&ext) {
            self.duplicates += 1;
            return;
        }
        self.highest_seq = Some(self.highest_seq.map_or(ext, |h| h.max(ext)));
        self.buffer.insert(ext, packet);
        // Teto duro: pula o relógio de reprodução p/ o mais novo.
        while self.buffer.len() > self.max_depth {
            if let Some((&first, _)) = self.buffer.iter().next() {
                self.buffer.remove(&first);
                self.next_seq = Some(first + 1);
            } else {
                break;
            }
        }
    }

    /// Um tick de reprodução (chamar a cada 20 ms).
    pub fn pop(&mut self) -> JitterOutput {
        let next = match self.next_seq {
            Some(n) => n,
            None => {
                if self.buffer.len() < self.target_depth {
                    return JitterOutput::Empty;
                }
                match self.buffer.iter().next() {
                    Some((&first, _)) => {
                        self.next_seq = Some(first);
                        first
                    }
                    None => return JitterOutput::Empty,
                }
            }
        };
        self.next_seq = Some(next + 1);
        match self.buffer.remove(&next) {
            Some(packet) => JitterOutput::Packet(packet),
            None => {
                if self.buffer.is_empty() {
                    // Sem nada à frente: volta a encher em vez de PLC infinito.
                    self.next_seq = None;
                    JitterOutput::Empty
                } else {
                    self.lost += 1;
                    JitterOutput::Plc
                }
            }
        }
    }

    pub fn depth(&self) -> usize {
        self.buffer.len()
    }
}

// ---------------------------------------------------------------------
// NetEq com decoder Opus nosso
// ---------------------------------------------------------------------

struct OpusNetEqDecoder {
    decoder: Option<VoiceDecoder>,
    scratch: Vec<f32>,
}

impl OpusNetEqDecoder {
    fn new() -> Self {
        Self {
            decoder: VoiceDecoder::new().ok(),
            scratch: vec![0.0; 5760],
        }
    }
}

impl AudioDecoder for OpusNetEqDecoder {
    fn decode_internal(
        &mut self,
        encoded: &[u8],
        _sample_rate_hz: i32,
        decoded: &mut [i16],
        speech_type: &mut SpeechType,
    ) -> i32 {
        let Some(decoder) = self.decoder.as_mut() else {
            return -1;
        };
        let duration = match packet_duration_samples(encoded) {
            Some(d) if d <= decoded.len() && d <= self.scratch.len() => d,
            _ => return -1,
        };
        match decoder.decode(encoded, &mut self.scratch[..duration]) {
            Ok(n) => {
                crate::pcm::f32_to_i16(&self.scratch[..n], &mut decoded[..n]);
                *speech_type = SpeechType::Speech;
                n as i32
            }
            Err(_) => -1,
        }
    }

    fn has_decode_plc(&self) -> bool {
        true
    }

    fn decode_plc(&mut self, num_frames: usize, decoded: &mut [i16]) -> usize {
        // Frame de PLC do Opus aqui = 10 ms (480 amostras).
        let Some(decoder) = self.decoder.as_mut() else {
            return 0;
        };
        let mut written = 0;
        for _ in 0..num_frames {
            if written + FRAME_10MS > decoded.len() {
                break;
            }
            match decoder.plc(&mut self.scratch[..FRAME_10MS]) {
                Ok(n) => {
                    crate::pcm::f32_to_i16(&self.scratch[..n], &mut decoded[written..written + n]);
                    written += n;
                }
                Err(_) => break,
            }
        }
        written
    }

    fn reset(&mut self) {
        self.decoder = VoiceDecoder::new().ok();
    }

    fn packet_duration(&self, encoded: &[u8]) -> i32 {
        packet_duration_samples(encoded)
            .and_then(|d| i32::try_from(d).ok())
            .unwrap_or(-2)
    }

    fn sample_rate_hz(&self) -> i32 {
        48_000
    }

    fn channels(&self) -> usize {
        1
    }
}

struct OpusFactory;

impl AudioDecoderFactory for OpusFactory {
    fn make_decoder(&self, format: &SdpAudioFormat) -> Option<Box<dyn AudioDecoder>> {
        if format.name.eq_ignore_ascii_case("opus") && format.clockrate_hz == 48_000 {
            Some(Box::new(OpusNetEqDecoder::new()))
        } else {
            None
        }
    }
}

/// Recepção de um SSRC: NetEq + decoder Opus, saída 10 ms mono.
pub struct NetEqReceiver {
    neteq: NetEq,
    frame: AudioFrame,
    payload_type: u8,
    pub inserted: u64,
    pub insert_errors: u64,
}

impl NetEqReceiver {
    pub fn new(payload_type: u8) -> Result<Self> {
        let config = NetEqConfig {
            sample_rate_hz: 48_000,
            ..NetEqConfig::default()
        };
        let mut neteq = NetEq::builder(config)
            .decoder_factory(Arc::new(OpusFactory))
            .build();
        // SDP diz opus/48000/2; nosso decoder entrega mono (group call
        // de voz é mono; estéreo do SFU é downmix no decoder Opus).
        let format = SdpAudioFormat::new("opus", 48_000, 2);
        if !neteq.register_payload_type(i32::from(payload_type), &format) {
            return Err(MediaError::Jitter(format!(
                "neteq recusou PT {payload_type}"
            )));
        }
        Ok(Self {
            neteq,
            frame: AudioFrame::new(),
            payload_type,
            inserted: 0,
            insert_errors: 0,
        })
    }

    pub fn payload_type(&self) -> u8 {
        self.payload_type
    }

    /// Insere um pacote RTP Opus. `receive_time_us` monotônico (µs).
    pub fn insert(&mut self, packet: &RtpAudioPacket, receive_time_us: i64) -> Result<()> {
        let header = RtpHeader {
            marker_bit: packet.marker,
            payload_type: packet.payload_type,
            sequence_number: packet.sequence_number,
            timestamp: packet.timestamp,
            ssrc: packet.ssrc,
        };
        let info = RtpPacketInfo::new(&header, Some(receive_time_us));
        match self.neteq.insert_packet(&header, &packet.payload, info) {
            Ok(()) => {
                self.inserted += 1;
                Ok(())
            }
            Err(e) => {
                self.insert_errors += 1;
                Err(MediaError::Jitter(format!("insert_packet: {e:?}")))
            }
        }
    }

    /// Puxa 10 ms (480 amostras mono f32). Devolve `false` se o NetEq
    /// está em mute (silêncio escrito mesmo assim).
    pub fn pull_10ms(&mut self, out: &mut [f32]) -> Result<bool> {
        crate::pcm::check_frame(out, FRAME_10MS)?;
        let result = self
            .neteq
            .get_audio(&mut self.frame, None)
            .map_err(|e| MediaError::Jitter(format!("get_audio: {e:?}")))?;
        if result.muted || self.frame.muted() {
            out.fill(0.0);
            return Ok(false);
        }
        let data = self.frame.data();
        let n = data.len().min(FRAME_10MS);
        crate::pcm::i16_to_f32(&data[..n], &mut out[..n]);
        out[n..].fill(0.0);
        Ok(true)
    }

    /// Delay alvo atual do NetEq (ms) — telemetria p/ UI/log.
    pub fn target_delay_ms(&self) -> i32 {
        self.neteq.target_delay_ms()
    }

    pub fn flush(&mut self) {
        self.neteq.flush_buffers();
    }
}

/// Duração padrão de um tick de envio (20 ms em amostras RTP).
pub const RTP_TICK_SAMPLES: u32 = FRAME_20MS as u32;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::codec::{sine_frame, EncoderConfig, VoiceEncoder};

    fn packet(seq: u16) -> RtpAudioPacket {
        RtpAudioPacket {
            ssrc: 42,
            payload_type: 111,
            sequence_number: seq,
            timestamp: u32::from(seq) * 960,
            marker: false,
            payload: vec![0xf8, 0xff, 0xfe],
        }
    }

    #[test]
    fn jitter_reordena_descarta_dup_e_sinaliza_plc() {
        let mut j = SimpleJitter::new(2, 10);
        assert_eq!(j.pop(), JitterOutput::Empty);
        j.push(packet(10));
        assert_eq!(j.pop(), JitterOutput::Empty); // ainda enchendo
        j.push(packet(12)); // fora de ordem, falta o 11
        j.push(packet(12)); // duplicado
        assert_eq!(j.duplicates, 1);
        match j.pop() {
            JitterOutput::Packet(p) => assert_eq!(p.sequence_number, 10),
            other => panic!("esperado pacote 10, veio {other:?}"),
        }
        assert_eq!(j.pop(), JitterOutput::Plc); // buraco do 11
        assert_eq!(j.lost, 1);
        j.push(packet(11)); // atrasado
        assert_eq!(j.late, 1);
        match j.pop() {
            JitterOutput::Packet(p) => assert_eq!(p.sequence_number, 12),
            other => panic!("esperado pacote 12, veio {other:?}"),
        }
        assert_eq!(j.pop(), JitterOutput::Empty);
    }

    #[test]
    fn jitter_atravessa_wrap_u16() {
        let mut j = SimpleJitter::new(1, 10);
        for seq in [65534u16, 65535, 0, 1] {
            j.push(packet(seq));
        }
        let mut got = Vec::new();
        for _ in 0..4 {
            if let JitterOutput::Packet(p) = j.pop() {
                got.push(p.sequence_number);
            }
        }
        assert_eq!(got, vec![65534, 65535, 0, 1]);
    }

    #[test]
    fn neteq_recebe_opus_e_entrega_pcm() {
        let mut enc = VoiceEncoder::new(EncoderConfig::default()).unwrap();
        let mut rx = NetEqReceiver::new(111).unwrap();
        let mut pcm = [0.0f32; FRAME_20MS];
        let mut energy_out = 0.0f64;
        let mut audible_frames = 0;
        // 50 pacotes de 20 ms, puxando 10 ms a cada pacote inserido
        // (relógio simulado: insert em t, pull em t).
        for i in 0..50u64 {
            sine_frame(440.0, 0.5, i * FRAME_20MS as u64, &mut pcm);
            let payload = enc.encode_20ms(&pcm).unwrap().to_vec();
            let pkt = RtpAudioPacket {
                ssrc: 777,
                payload_type: 111,
                sequence_number: 1000 + i as u16,
                timestamp: (i as u32) * 960,
                marker: i == 0,
                payload,
            };
            rx.insert(&pkt, (i * 20_000) as i64).unwrap();
            for _ in 0..2 {
                let mut out = [0.0f32; FRAME_10MS];
                if rx.pull_10ms(&mut out).unwrap() {
                    audible_frames += 1;
                    energy_out += out
                        .iter()
                        .map(|s| f64::from(*s) * f64::from(*s))
                        .sum::<f64>();
                }
            }
        }
        println!(
            "neteq: inserted={} audible_10ms={audible_frames}/100 energia={energy_out:.1} delay_alvo={}ms",
            rx.inserted,
            rx.target_delay_ms()
        );
        assert_eq!(rx.inserted, 50);
        assert!(
            audible_frames > 50,
            "poucos frames audíveis: {audible_frames}"
        );
        assert!(energy_out > 10.0, "energia baixa: {energy_out}");
    }
}

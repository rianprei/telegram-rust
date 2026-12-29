//! Pipeline de mídia: captura -> AEC -> Opus (envio) e
//! NetEq por SSRC -> mix -> sink + referência AEC (recepção).
//!
//! Relógio é do chamador: `tick_send()` a cada 20 ms,
//! `tick_receive()` a cada 10 ms. Nada aqui abre thread/socket.

use std::collections::BTreeMap;

use crate::aec::EchoCanceller;
use crate::codec::{EncoderConfig, VoiceEncoder};
use crate::jitter::{NetEqReceiver, RtpAudioPacket};
use crate::pcm::{audio_level, mix_into, PcmSink, PcmSource};
use crate::{Result, FRAME_10MS, FRAME_20MS};

/// Pacote pronto p/ o transporte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingPacket {
    pub payload: Vec<u8>,
    pub marker: bool,
    /// (-dBov, voz) p/ a header extension ssrc-audio-level.
    pub audio_level: (i8, bool),
}

/// Lado de envio: fonte PCM + AEC + encoder.
pub struct SendPipeline<S: PcmSource, A: EchoCanceller> {
    source: S,
    aec: A,
    encoder: VoiceEncoder,
    muted: bool,
    talkspurt_start: bool,
    pub frames_sent: u64,
    pub frames_silence_filled: u64,
}

impl<S: PcmSource, A: EchoCanceller> SendPipeline<S, A> {
    pub fn new(source: S, aec: A, config: EncoderConfig) -> Result<Self> {
        Ok(Self {
            source,
            aec,
            encoder: VoiceEncoder::new(config)?,
            muted: false,
            talkspurt_start: true,
            frames_sent: 0,
            frames_silence_filled: 0,
        })
    }

    pub fn set_muted(&mut self, muted: bool) {
        if self.muted != muted {
            self.talkspurt_start = true;
        }
        self.muted = muted;
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Referência de render p/ o AEC (chamar com o mix de saída,
    /// 10 ms por vez, antes do tick de envio correspondente).
    pub fn feed_render_reference(&mut self, frame_10ms: &[f32]) -> Result<()> {
        self.aec.process_render(frame_10ms)
    }

    pub fn aec_mut(&mut self) -> &mut A {
        &mut self.aec
    }

    /// Um tick de 20 ms: lê captura, limpa (2x10 ms de AEC), codifica.
    /// Fonte sem dados ou mute = silêncio codificado (mantém o fluxo;
    /// DTX é decisão do encoder, desligado por padrão).
    pub fn tick_send(&mut self) -> Result<OutgoingPacket> {
        let mut pcm = [0.0f32; FRAME_20MS];
        if !self.muted {
            let read = self.source.read(&mut pcm);
            if read < FRAME_20MS {
                self.frames_silence_filled += 1;
                pcm[read.min(FRAME_20MS)..].fill(0.0);
            }
            let (first, second) = pcm.split_at_mut(FRAME_10MS);
            self.aec.process_capture(first)?;
            self.aec.process_capture(second)?;
        }
        let level = audio_level(&pcm);
        let mut payload = Vec::new();
        self.encoder.encode_20ms_into(&pcm, &mut payload)?;
        self.frames_sent += 1;
        let marker = self.talkspurt_start;
        self.talkspurt_start = false;
        Ok(OutgoingPacket {
            payload,
            marker,
            audio_level: level,
        })
    }
}

/// Lado de recepção: um NetEq por SSRC remoto + mix.
pub struct ReceivePipeline {
    receivers: BTreeMap<u32, NetEqReceiver>,
    payload_type: u8,
    gains: BTreeMap<u32, f32>,
    pub packets_in: u64,
    pub packets_unknown_pt: u64,
}

impl ReceivePipeline {
    pub fn new(payload_type: u8) -> Self {
        Self {
            receivers: BTreeMap::new(),
            payload_type,
            gains: BTreeMap::new(),
            packets_in: 0,
            packets_unknown_pt: 0,
        }
    }

    pub fn set_payload_type(&mut self, payload_type: u8) {
        self.payload_type = payload_type;
        self.receivers.clear();
    }

    /// Volume por participante (1.0 = normal; envelope usa 10000=100%).
    pub fn set_gain(&mut self, ssrc: u32, gain: f32) {
        self.gains.insert(ssrc, gain.clamp(0.0, 4.0));
    }

    pub fn remove_participant(&mut self, ssrc: u32) {
        self.receivers.remove(&ssrc);
        self.gains.remove(&ssrc);
    }

    pub fn participant_count(&self) -> usize {
        self.receivers.len()
    }

    /// Pacote RTP vindo do transporte. SSRC novo cria NetEq na hora.
    pub fn insert(&mut self, packet: &RtpAudioPacket, receive_time_us: i64) -> Result<()> {
        if packet.payload_type != self.payload_type {
            self.packets_unknown_pt += 1;
            return Ok(());
        }
        self.packets_in += 1;
        if !self.receivers.contains_key(&packet.ssrc) {
            let receiver = NetEqReceiver::new(self.payload_type)?;
            self.receivers.insert(packet.ssrc, receiver);
        }
        match self.receivers.get_mut(&packet.ssrc) {
            Some(receiver) => receiver.insert(packet, receive_time_us),
            None => Ok(()),
        }
    }

    /// Um tick de 10 ms: mix de todos os participantes p/ `out`
    /// (480 amostras). Devolve quantos estavam audíveis.
    pub fn tick_receive(&mut self, out: &mut [f32]) -> Result<usize> {
        crate::pcm::check_frame(out, FRAME_10MS)?;
        out.fill(0.0);
        let mut audible = 0;
        let mut frame = [0.0f32; FRAME_10MS];
        for (ssrc, receiver) in self.receivers.iter_mut() {
            if receiver.pull_10ms(&mut frame)? {
                audible += 1;
                let gain = self.gains.get(ssrc).copied().unwrap_or(1.0);
                mix_into(out, &frame, gain);
            }
        }
        Ok(audible)
    }

    /// Tick + escreve no sink + devolve o mix (p/ referência do AEC).
    pub fn tick_receive_to_sink<K: PcmSink>(
        &mut self,
        sink: &mut K,
        mix_out: &mut [f32],
    ) -> Result<usize> {
        let audible = self.tick_receive(mix_out)?;
        sink.write(mix_out);
        Ok(audible)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::aec::NoAec;
    use crate::codec::sine_frame;
    use crate::pcm::VecSink;

    struct SineSource {
        sample: u64,
    }
    impl PcmSource for SineSource {
        fn read(&mut self, out: &mut [f32]) -> usize {
            sine_frame(440.0, 0.5, self.sample, out);
            self.sample += out.len() as u64;
            out.len()
        }
    }

    #[test]
    fn pipeline_envio_recebimento_loopback() {
        let mut send =
            SendPipeline::new(SineSource { sample: 0 }, NoAec, EncoderConfig::default()).unwrap();
        let mut receive = ReceivePipeline::new(111);
        let mut sink = VecSink::default();
        let mut mix = [0.0f32; FRAME_10MS];
        for i in 0..50u64 {
            let packet = send.tick_send().unwrap();
            assert_eq!(packet.marker, i == 0);
            assert!(packet.audio_level.1, "seno devia ser voz ativa");
            receive
                .insert(
                    &RtpAudioPacket {
                        ssrc: 555,
                        payload_type: 111,
                        sequence_number: 2000 + i as u16,
                        timestamp: (i as u32) * 960,
                        marker: packet.marker,
                        payload: packet.payload,
                    },
                    (i * 20_000) as i64,
                )
                .unwrap();
            for _ in 0..2 {
                receive.tick_receive_to_sink(&mut sink, &mut mix).unwrap();
            }
        }
        assert_eq!(send.frames_sent, 50);
        assert_eq!(receive.packets_in, 50);
        assert_eq!(sink.0.len(), 100 * FRAME_10MS);
        let energy: f64 = sink.0.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
        println!("pipeline loopback: energia sink={energy:.1}");
        assert!(energy > 10.0);
    }

    #[test]
    fn mute_gera_silencio_e_pt_errado_e_ignorado() {
        let mut send =
            SendPipeline::new(SineSource { sample: 0 }, NoAec, EncoderConfig::default()).unwrap();
        send.set_muted(true);
        let packet = send.tick_send().unwrap();
        assert!(!packet.audio_level.1);
        let mut receive = ReceivePipeline::new(111);
        receive
            .insert(
                &RtpAudioPacket {
                    ssrc: 1,
                    payload_type: 96,
                    sequence_number: 1,
                    timestamp: 0,
                    marker: false,
                    payload: vec![1, 2, 3],
                },
                0,
            )
            .unwrap();
        assert_eq!(receive.packets_unknown_pt, 1);
        assert_eq!(receive.participant_count(), 0);
    }
}

//! Packetização RTP de vídeo: VP8 (RFC 7741), VP9 (RFC 9628) e RTX
//! (RFC 4588), com depacketizer que remonta frames e detecta perda.
//!
//! Emitimos descritores mínimos mas completos p/ libwebrtc/tgcalls:
//! - VP8: `X=1, I=1` + PictureID de 15 bits (2 bytes), `S` no início
//!   da partição, `PartID=0` (frame inteiro é uma partição lógica;
//!   fragmentação RTP não muda PartID).
//! - VP9: `I=1, P=!keyframe, B/E` nas pontas + PictureID de 15 bits.
//! - RTX: payload = OSN (seq original, 2 bytes BE) + payload original
//!   (com descritor), PT/SSRC próprios do FID.
//!
//! O depacketizer aceita descritores completos dos peers (VP8 com
//! L/T/K, VP9 com L/F/V), remonta por timestamp RTP, exige seq
//! contígua e sinaliza perda (quem chama pede PLI e reseta o
//! decoder). RTX recebido é desembrulhado p/ o fluxo primário.

use crate::video::{is_vp8_keyframe, is_vp9_keyframe, EncodedVideoFrame, VideoCodec};
use crate::{MediaError, Result};

/// MTU alvo do payload RTP (sem header RTP/SRTP/UDP/IP): conservador
/// p/ não fragmentar IP atrás de NAT/reflector (+24B de header).
pub const VIDEO_RTP_MTU: usize = 1100;

/// Pacote RTP de vídeo (payload com descritor VP8/VP9 ou RTX, sem
/// header RTP). Na saída do packetizer `ssrc` é 0 (quem envia sabe
/// a camada); na recepção vem preenchido.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRtpPacket {
    pub ssrc: u32,
    pub payload_type: u8,
    pub sequence_number: u16,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: Vec<u8>,
}

/// Packetizer de um stream de vídeo (seq/PictureID próprios).
pub struct VideoPacketizer {
    codec: VideoCodec,
    payload_type: u8,
    seq: u16,
    picture_id: u16,
    mtu: usize,
}

impl VideoPacketizer {
    pub fn new(codec: VideoCodec, payload_type: u8, initial_seq: u16) -> Self {
        Self {
            codec,
            payload_type,
            seq: initial_seq,
            picture_id: 0,
            mtu: VIDEO_RTP_MTU,
        }
    }

    pub fn set_mtu(&mut self, mtu: usize) {
        self.mtu = mtu.clamp(200, 8000);
    }

    /// Próximo seq RTP que o packetizer vai emitir.
    pub fn sequence_number(&self) -> u16 {
        self.seq
    }

    /// Codec/PT negociados mudaram no meio da chamada: troca sem
    /// resetar seq/PictureID (reusar seq faria o jitter do peer
    /// descartar os pacotes como duplicados).
    pub fn reconfigure(&mut self, codec: VideoCodec, payload_type: u8) {
        self.codec = codec;
        self.payload_type = payload_type;
    }

    /// Fragmenta um frame codificado em pacotes RTP com o timestamp
    /// dado (clock 90 kHz). Marker só no último pacote do frame.
    pub fn packetize(
        &mut self,
        frame: &EncodedVideoFrame,
        rtp_timestamp: u32,
    ) -> Result<Vec<VideoRtpPacket>> {
        if frame.codec != self.codec {
            return Err(MediaError::Codec(format!(
                "packetizer {} recebeu frame {}",
                self.codec.name(),
                frame.codec.name()
            )));
        }
        if frame.data.is_empty() {
            return Err(MediaError::Codec("frame de vídeo vazio".into()));
        }
        // VP8: flags + ext + PictureID 15 bits = 4; VP9: flags +
        // PictureID 15 bits = 3.
        let descriptor_len = match self.codec {
            VideoCodec::Vp8 => 4,
            VideoCodec::Vp9 => 3,
        };
        let chunk = self.mtu.saturating_sub(descriptor_len).max(1);
        let mut out = Vec::new();
        let mut offset = 0usize;
        let mut first = true;
        while offset < frame.data.len() {
            let end = (offset + chunk).min(frame.data.len());
            let last = end == frame.data.len();
            let mut payload = Vec::with_capacity(descriptor_len + (end - offset));
            match self.codec {
                VideoCodec::Vp8 => {
                    // X=1, N=0, S=first, PartID=0; ext: I=1,L=0,T=0,K=0.
                    payload.push(0x80 | if first { 0x10 } else { 0x00 });
                    payload.push(0x80);
                    // PictureID 15 bits: M=1 + 7 bits, depois 8 bits.
                    payload.push(0x80 | ((self.picture_id >> 8) as u8 & 0x7f));
                    payload.push((self.picture_id & 0xff) as u8);
                }
                VideoCodec::Vp9 => {
                    // I=1, P=!key, L=0, F=0, B=first, E=last, V=0, Z=0.
                    let mut flags = 0x80u8;
                    if !frame.keyframe {
                        flags |= 0x40;
                    }
                    if first {
                        flags |= 0x08;
                    }
                    if last {
                        flags |= 0x04;
                    }
                    payload.push(flags);
                    payload.push(0x80 | ((self.picture_id >> 8) as u8 & 0x7f));
                    payload.push((self.picture_id & 0xff) as u8);
                }
            }
            payload.extend_from_slice(&frame.data[offset..end]);
            out.push(VideoRtpPacket {
                ssrc: 0,
                payload_type: self.payload_type,
                sequence_number: self.seq,
                timestamp: rtp_timestamp,
                marker: last,
                payload,
            });
            self.seq = self.seq.wrapping_add(1);
            offset = end;
            first = false;
        }
        self.picture_id = self.picture_id.wrapping_add(1) & 0x7fff;
        Ok(out)
    }
}

/// Desembrulha um payload RTX: devolve (seq original, payload
/// primário com descritor).
pub fn unwrap_rtx(payload: &[u8]) -> Option<(u16, &[u8])> {
    if payload.len() < 3 {
        return None;
    }
    Some((u16::from_be_bytes([payload[0], payload[1]]), &payload[2..]))
}

/// Embrulha um pacote primário como RTX (p/ responder NACK).
pub fn wrap_rtx(original: &VideoRtpPacket, rtx_payload_type: u8, rtx_seq: u16) -> VideoRtpPacket {
    let mut payload = Vec::with_capacity(2 + original.payload.len());
    payload.extend_from_slice(&original.sequence_number.to_be_bytes());
    payload.extend_from_slice(&original.payload);
    VideoRtpPacket {
        ssrc: original.ssrc,
        payload_type: rtx_payload_type,
        sequence_number: rtx_seq,
        timestamp: original.timestamp,
        marker: original.marker,
        payload,
    }
}

/// Tamanho do descritor VP8 no início do payload (RFC 7741 §4.2).
pub fn vp8_descriptor_len(payload: &[u8]) -> Option<usize> {
    let first = *payload.first()?;
    if first & 0x80 == 0 {
        return Some(1);
    }
    let ext = *payload.get(1)?;
    let mut len = 2usize;
    if ext & 0x80 != 0 {
        // I: PictureID 7 ou 15 bits.
        let m = *payload.get(len)? & 0x80 != 0;
        len += if m { 2 } else { 1 };
    }
    if ext & 0x40 != 0 {
        len += 1; // L: TL0PICIDX
    }
    if ext & 0x20 != 0 || ext & 0x10 != 0 {
        len += 1; // T/K byte compartilhado
    }
    if payload.len() < len {
        return None;
    }
    Some(len)
}

/// Tamanho do descritor VP9 no início do payload (RFC 9628 §4.2).
pub fn vp9_descriptor_len(payload: &[u8]) -> Option<usize> {
    let first = *payload.first()?;
    let mut len = 1usize;
    if first & 0x80 != 0 {
        // I: PictureID 7 ou 15 bits.
        let m = *payload.get(len)? & 0x80 != 0;
        len += if m { 2 } else { 1 };
    }
    if first & 0x20 != 0 {
        // L: layer indices (+ TL0PICIDX se F=0).
        len += 1;
        if first & 0x10 == 0 {
            len += 1;
        }
    }
    if first & 0x02 != 0 {
        // V: scalability structure.
        let n_s = (*payload.get(len)? >> 5) & 0x07;
        let y = *payload.get(len)? & 0x10 != 0;
        let g = *payload.get(len)? & 0x08 != 0;
        len += 1;
        if y {
            len += 4 * (usize::from(n_s) + 1);
        }
        if g {
            let n_g = *payload.get(len)? as usize;
            len += 1;
            for _ in 0..n_g {
                let byte = *payload.get(len)?;
                len += 1;
                if byte & 0x80 != 0 {
                    let r = ((byte >> 2) & 0x03) as usize;
                    len += r;
                }
            }
        }
    }
    if payload.len() < len {
        return None;
    }
    Some(len)
}

pub fn descriptor_len(codec: VideoCodec, payload: &[u8]) -> Option<usize> {
    match codec {
        VideoCodec::Vp8 => vp8_descriptor_len(payload),
        VideoCodec::Vp9 => vp9_descriptor_len(payload),
    }
}

/// Frame remontado pelo depacketizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepacketizedFrame {
    pub codec: VideoCodec,
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub rtp_timestamp: u32,
}

/// Resultado de inserir um pacote no depacketizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepacketizeOutput {
    /// Frame completo remontado.
    Frame(DepacketizedFrame),
    /// Pacote aceito, frame ainda incompleto.
    Pending,
    /// Perda detectada (seq/timestamp quebrou): descartar até o
    /// próximo keyframe e pedir PLI.
    Loss,
    /// Pacote inválido/duplicado/atrasado, ignorado.
    Ignored,
}

/// Depacketizer de um SSRC de vídeo.
pub struct VideoDepacketizer {
    codec: VideoCodec,
    /// Frame em montagem: (timestamp, próximo seq esperado, dados,
    /// viu início).
    assembling: Option<(u32, u16, Vec<u8>, bool)>,
    /// Timestamp do último frame entregue (p/ ignorar atrasados).
    last_delivered_ts: Option<u32>,
    /// Aguardando keyframe após perda.
    needs_keyframe: bool,
}

impl VideoDepacketizer {
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            assembling: None,
            last_delivered_ts: None,
            needs_keyframe: true,
        }
    }

    pub fn needs_keyframe(&self) -> bool {
        self.needs_keyframe
    }

    pub fn reset(&mut self) {
        self.assembling = None;
        self.needs_keyframe = true;
    }

    /// Insere um pacote RTP primário (descritor incluso). Pacotes
    /// RTX devem passar por [`unwrap_rtx`] antes, com o seq original.
    pub fn insert(
        &mut self,
        seq: u16,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
    ) -> DepacketizeOutput {
        let Some(desc_len) = descriptor_len(self.codec, payload) else {
            return DepacketizeOutput::Ignored;
        };
        if payload.len() <= desc_len {
            return DepacketizeOutput::Ignored;
        }
        let chunk = &payload[desc_len..];
        let is_start = match self.codec {
            VideoCodec::Vp8 => payload[0] & 0x10 != 0,
            VideoCodec::Vp9 => payload[0] & 0x08 != 0,
        };

        // Frame novo (timestamp diferente do em montagem).
        let new_frame = match &self.assembling {
            None => true,
            Some((ts, _, _, _)) => *ts != timestamp,
        };
        if new_frame {
            // Timestamp atrasado (já entregue um mais novo): ignora.
            if let Some(last) = self.last_delivered_ts {
                if timestamp.wrapping_sub(last) as i32 <= 0 && timestamp != last {
                    return DepacketizeOutput::Ignored;
                }
            }
            if !is_start {
                // Começou no meio: perda.
                self.assembling = None;
                self.needs_keyframe = true;
                return DepacketizeOutput::Loss;
            }
            // Frame anterior incompleto foi abandonado = perda, a
            // menos que este seja keyframe (aí recupera sozinho).
            let abandoned = self.assembling.is_some();
            self.assembling = Some((timestamp, seq, Vec::new(), true));
            if abandoned && !self.chunk_is_keyframe(chunk) {
                self.needs_keyframe = true;
                // Segue montando; a entrega é barrada até keyframe.
            }
        }

        let Some((ts, expected_seq, data, _)) = &mut self.assembling else {
            return DepacketizeOutput::Ignored;
        };
        if *ts != timestamp {
            return DepacketizeOutput::Ignored;
        }
        if seq != *expected_seq {
            // Buraco ou duplicado. Duplicado do último aceito é
            // inofensivo; buraco é perda.
            if seq == expected_seq.wrapping_sub(1) {
                return DepacketizeOutput::Ignored;
            }
            self.assembling = None;
            self.needs_keyframe = true;
            return DepacketizeOutput::Loss;
        }
        *expected_seq = seq.wrapping_add(1);
        data.extend_from_slice(chunk);

        if !marker {
            return DepacketizeOutput::Pending;
        }
        let (_, _, data, _) = self.assembling.take().unwrap_or((0, 0, Vec::new(), false));
        let keyframe = self.chunk_is_keyframe(&data);
        if self.needs_keyframe && !keyframe {
            return DepacketizeOutput::Loss;
        }
        if keyframe {
            self.needs_keyframe = false;
        }
        self.last_delivered_ts = Some(timestamp);
        DepacketizeOutput::Frame(DepacketizedFrame {
            codec: self.codec,
            data,
            keyframe,
            rtp_timestamp: timestamp,
        })
    }

    fn chunk_is_keyframe(&self, data: &[u8]) -> bool {
        match self.codec {
            VideoCodec::Vp8 => is_vp8_keyframe(data),
            VideoCodec::Vp9 => is_vp9_keyframe(data),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::video::{TestPatternSource, VideoEncoder, VideoEncoderConfig, VideoSource};

    fn encoded_frames(codec: VideoCodec, n: usize) -> Vec<EncodedVideoFrame> {
        let mut src = TestPatternSource::new(640, 360, 30);
        let mut enc = VideoEncoder::new(VideoEncoderConfig::new(codec, 640, 360)).unwrap();
        (0..n)
            .filter_map(|_| {
                let frame = src.next_frame().unwrap().unwrap();
                enc.encode(&frame).unwrap()
            })
            .collect()
    }

    #[test]
    fn vp8_packetize_depacketize_roundtrip() {
        let frames = encoded_frames(VideoCodec::Vp8, 10);
        let mut packetizer = VideoPacketizer::new(VideoCodec::Vp8, 96, 1000);
        packetizer.set_mtu(300); // força fragmentação
        let mut depacketizer = VideoDepacketizer::new(VideoCodec::Vp8);
        let mut delivered = 0;
        for (i, frame) in frames.iter().enumerate() {
            let ts = (i as u32) * 3000;
            let packets = packetizer.packetize(frame, ts).unwrap();
            assert!(packets.len() > 1, "fragmentação esperada");
            assert!(packets[..packets.len() - 1].iter().all(|p| !p.marker));
            assert!(packets[packets.len() - 1].marker);
            for packet in packets {
                if let DepacketizeOutput::Frame(out) = depacketizer.insert(
                    packet.sequence_number,
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                ) {
                    assert_eq!(out.data, frame.data);
                    assert_eq!(out.keyframe, frame.keyframe);
                    delivered += 1;
                }
            }
        }
        assert_eq!(delivered, frames.len());
    }

    #[test]
    fn vp9_packetize_depacketize_roundtrip() {
        let frames = encoded_frames(VideoCodec::Vp9, 6);
        let mut packetizer = VideoPacketizer::new(VideoCodec::Vp9, 98, 7);
        let mut depacketizer = VideoDepacketizer::new(VideoCodec::Vp9);
        let mut delivered = 0;
        for (i, frame) in frames.iter().enumerate() {
            let packets = packetizer.packetize(frame, (i as u32) * 3000).unwrap();
            for packet in packets {
                if let DepacketizeOutput::Frame(out) = depacketizer.insert(
                    packet.sequence_number,
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                ) {
                    assert_eq!(out.data, frame.data);
                    delivered += 1;
                }
            }
        }
        assert_eq!(delivered, frames.len());
    }

    #[test]
    fn perda_detectada_e_recupera_no_keyframe() {
        let frames = encoded_frames(VideoCodec::Vp8, 5);
        let mut packetizer = VideoPacketizer::new(VideoCodec::Vp8, 96, 0);
        packetizer.set_mtu(200);
        let mut depacketizer = VideoDepacketizer::new(VideoCodec::Vp8);
        // Frame 0 (key) inteiro.
        for packet in packetizer.packetize(&frames[0], 0).unwrap() {
            let _ = depacketizer.insert(
                packet.sequence_number,
                packet.timestamp,
                packet.marker,
                &packet.payload,
            );
        }
        assert!(!depacketizer.needs_keyframe());
        // Frame 1 com um pacote removido -> Loss.
        let packets = packetizer.packetize(&frames[1], 3000).unwrap();
        let mut saw_loss = false;
        for (i, packet) in packets.iter().enumerate() {
            if i == 1 {
                continue;
            }
            if depacketizer.insert(
                packet.sequence_number,
                packet.timestamp,
                packet.marker,
                &packet.payload,
            ) == DepacketizeOutput::Loss
            {
                saw_loss = true;
            }
        }
        assert!(saw_loss && depacketizer.needs_keyframe());
        // Inter frames seguintes não entregam; keyframe recupera.
        let mut src = TestPatternSource::new(640, 360, 30);
        let mut enc =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp8, 640, 360)).unwrap();
        let frame = src.next_frame().unwrap().unwrap();
        let key = enc.encode(&frame).unwrap().unwrap();
        assert!(key.keyframe);
        let mut delivered = false;
        for packet in packetizer.packetize(&key, 9000).unwrap() {
            if let DepacketizeOutput::Frame(out) = depacketizer.insert(
                packet.sequence_number,
                packet.timestamp,
                packet.marker,
                &packet.payload,
            ) {
                assert!(out.keyframe);
                delivered = true;
            }
        }
        assert!(delivered && !depacketizer.needs_keyframe());
    }

    #[test]
    fn rtx_wrap_unwrap() {
        let original = VideoRtpPacket {
            ssrc: 0,
            payload_type: 96,
            sequence_number: 4242,
            timestamp: 9000,
            marker: true,
            payload: vec![0x90, 0x80, 0x80, 0x01, 0xaa, 0xbb],
        };
        let rtx = wrap_rtx(&original, 97, 100);
        assert_eq!(rtx.payload_type, 97);
        let (osn, payload) = unwrap_rtx(&rtx.payload).unwrap();
        assert_eq!(osn, 4242);
        assert_eq!(payload, original.payload.as_slice());
        assert!(unwrap_rtx(&[1]).is_none());
    }

    #[test]
    fn descritores_de_peer_completos() {
        // VP8 com I(15bit)+L+T/K: 1+1+2+1+1 = 6.
        let vp8 = [0x80, 0xf0, 0x80, 0x01, 0x02, 0x03, 0xaa];
        assert_eq!(vp8_descriptor_len(&vp8), Some(6));
        // VP8 mínimo sem extensão.
        assert_eq!(vp8_descriptor_len(&[0x10, 0xaa]), Some(1));
        // VP9 com I(15bit)+L (F=0: +1+1) = 1+2+2 = 5.
        let vp9 = [0xa8, 0x80, 0x01, 0x00, 0x02, 0xaa];
        assert_eq!(vp9_descriptor_len(&vp9), Some(5));
        assert_eq!(vp9_descriptor_len(&[]), None);
    }
}

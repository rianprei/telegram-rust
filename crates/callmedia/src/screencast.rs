//! Segundo conteúdo de vídeo (screencast) com SSRC próprio, ao lado
//! da câmera: TX/RX demultiplexados por SSRC (primário + RTX/FID),
//! jitter de reordenação, decode e PLI/keyframe independentes por
//! conteúdo. É a metade de mídia do que a sinalização
//! (`telegram-calls::p2p`) negocia como segundo conteúdo `video` +
//! `MediaState.screencastState`; o transporte declara o segundo
//! stream em mid próprio ([`crate::transport::SCREEN_MID`]) p/ o PLI
//! do str0m (que só carrega o mid) não se confundir com o da câmera.
//!
//! Tudo sans-I/O e com relógio injetado (`now_ms`): quem captura a
//! tela (X11/Wayland/portal no crate de sinalização, test pattern
//! aqui), dirige socket e desenha é o chamador.

use std::collections::BTreeMap;

use crate::envelope::VideoPayloadTypes;
use crate::rtp_video::{
    unwrap_rtx, DepacketizeOutput, VideoDepacketizer, VideoPacketizer, VideoRtpPacket,
};
use crate::video::{
    TestPatternSource, VideoCodec, VideoDecoder, VideoEncoder, VideoEncoderConfig, VideoFrame,
};
use crate::{MediaError, Result};

/// Qual conteúdo de vídeo um stream carrega.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Camera,
    Screen,
}

impl ContentKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Screen => "screencast",
        }
    }
}

/// Parâmetros do encoder de tela (VP8). Tela pede texto legível:
/// resolução alta (até 1080p por padrão), fps moderado e bitrate
/// maior que o da câmera na mesma resolução — tela parada comprime
/// bem, o gasto é o keyframe quando a tela muda. Espelha os tiers
/// de `telegram-calls::screencast::ScreencastParams` p/ a integração
/// não ter duas tabelas divergentes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenEncoderParams {
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl Default for ScreenEncoderParams {
    fn default() -> Self {
        Self {
            max_width: 1920,
            max_height: 1080,
            fps: 30,
            bitrate_bps: 2_500_000,
        }
    }
}

impl ScreenEncoderParams {
    /// Bitrate alvo por resolução da fonte (tiers do screencast).
    pub fn bitrate_for_size(width: u32, height: u32) -> u32 {
        let pixels = u64::from(width) * u64::from(height);
        match pixels {
            0..=921_600 => 1_200_000,         // até 720p
            921_601..=2_073_600 => 2_500_000, // até 1080p
            _ => 4_000_000,
        }
    }

    /// Params com o bitrate do tier da fonte (teto 1080p/30 fps).
    pub fn for_size(width: u32, height: u32) -> Self {
        Self {
            bitrate_bps: Self::bitrate_for_size(width, height),
            ..Self::default()
        }
    }

    /// Dimensões de encode p/ uma fonte `width`x`height`: cabe no
    /// teto sem upscale, preserva o aspecto e sai par (VP8/I420).
    pub fn fit_dimensions(&self, width: u32, height: u32) -> (u32, u32) {
        let (max_w, max_h) = (self.max_width.max(2), self.max_height.max(2));
        let (w, h) = (width.max(2), height.max(2));
        let (mut out_w, mut out_h) = (w, h);
        if w > max_w || h > max_h {
            // Escala pelo lado que mais estoura, em inteiros.
            if u64::from(max_w) * u64::from(h) <= u64::from(max_h) * u64::from(w) {
                out_w = max_w;
                out_h = ((u64::from(h) * u64::from(max_w)) / u64::from(w)) as u32;
            } else {
                out_h = max_h;
                out_w = ((u64::from(w) * u64::from(max_h)) / u64::from(h)) as u32;
            }
        }
        (even(out_w), even(out_h))
    }

    /// Config VP8 de tela p/ a fonte dada. Keyframe periódico longo
    /// (10 s): keyframe de tela é caro e o PLI cobre a recuperação;
    /// o da câmera é 5 s (150 @30).
    pub fn encoder_config(&self, source_width: u32, source_height: u32) -> VideoEncoderConfig {
        let (width, height) = self.fit_dimensions(source_width, source_height);
        VideoEncoderConfig {
            codec: VideoCodec::Vp8,
            width,
            height,
            fps: self.fps.max(1),
            bitrate_bps: self.bitrate_bps.max(10_000),
            keyframe_interval: self.fps.max(1).saturating_mul(10),
        }
    }
}

fn even(v: u32) -> u32 {
    (v & !1).max(2)
}

fn validate_ssrc_pair(kind: ContentKind, ssrc: u32, rtx_ssrc: u32) -> Result<()> {
    if ssrc == 0 || rtx_ssrc == 0 || ssrc == rtx_ssrc {
        return Err(MediaError::Transport(format!(
            "{}: ssrc/rtx inválidos ({ssrc}/{rtx_ssrc})",
            kind.name()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// TX: um stream por conteúdo, SSRC/seq/PictureID próprios
// ---------------------------------------------------------------------------

/// Envio de um conteúdo de vídeo: encoder + packetizer próprios.
/// Os pacotes saem carimbados com o SSRC primário do conteúdo —
/// é ele que o transporte usa p/ escolher o `stream_tx`.
pub struct VideoTxStream {
    kind: ContentKind,
    ssrc: u32,
    rtx_ssrc: u32,
    encoder: VideoEncoder,
    packetizer: VideoPacketizer,
    /// Só tela: params p/ reconstruir o encoder se a fonte mudar
    /// de resolução (monitor trocou, janela redimensionou).
    screen_params: Option<ScreenEncoderParams>,
    frames_sent: u64,
    keyframes_sent: u64,
}

impl VideoTxStream {
    /// Câmera: resolução fixa da camada (simulcast = vários destes,
    /// um por camada, como o driver já fazia).
    pub fn new_camera(
        ssrc: u32,
        rtx_ssrc: u32,
        codec: VideoCodec,
        payload_type: u8,
        width: u32,
        height: u32,
        initial_seq: u16,
    ) -> Result<Self> {
        validate_ssrc_pair(ContentKind::Camera, ssrc, rtx_ssrc)?;
        Ok(Self {
            kind: ContentKind::Camera,
            ssrc,
            rtx_ssrc,
            encoder: VideoEncoder::new(VideoEncoderConfig::new(codec, width, height))?,
            packetizer: VideoPacketizer::new(codec, payload_type, initial_seq),
            screen_params: None,
            frames_sent: 0,
            keyframes_sent: 0,
        })
    }

    /// Tela: VP8 com [`ScreenEncoderParams`] (codec forçado: é o que
    /// o tgcalls negocia p/ screencast; `set_codec_pt` troca se o
    /// peer só falar VP9).
    pub fn new_screen(
        ssrc: u32,
        rtx_ssrc: u32,
        payload_type: u8,
        params: ScreenEncoderParams,
        source_width: u32,
        source_height: u32,
        initial_seq: u16,
    ) -> Result<Self> {
        validate_ssrc_pair(ContentKind::Screen, ssrc, rtx_ssrc)?;
        let config = params.encoder_config(source_width, source_height);
        Ok(Self {
            kind: ContentKind::Screen,
            ssrc,
            rtx_ssrc,
            encoder: VideoEncoder::new(config)?,
            packetizer: VideoPacketizer::new(VideoCodec::Vp8, payload_type, initial_seq),
            screen_params: Some(params),
            frames_sent: 0,
            keyframes_sent: 0,
        })
    }

    pub fn kind(&self) -> ContentKind {
        self.kind
    }

    pub fn ssrc(&self) -> u32 {
        self.ssrc
    }

    pub fn rtx_ssrc(&self) -> u32 {
        self.rtx_ssrc
    }

    pub fn encoder_config(&self) -> VideoEncoderConfig {
        self.encoder.config()
    }

    pub fn frames_sent(&self) -> u64 {
        self.frames_sent
    }

    pub fn keyframes_sent(&self) -> u64 {
        self.keyframes_sent
    }

    /// PLI/FIR recebido deste conteúdo: próximo frame é keyframe.
    /// Não toca no outro conteúdo.
    pub fn request_keyframe(&mut self) {
        self.encoder.request_keyframe();
    }

    pub fn set_bitrate(&mut self, bitrate_bps: u32) {
        self.encoder.set_bitrate(bitrate_bps);
    }

    /// MTU do payload RTP (default conservador p/ NAT/reflector).
    pub fn set_mtu(&mut self, mtu: usize) {
        self.packetizer.set_mtu(mtu);
    }

    /// Codec/PT negociados mudaram: recria o encoder (keyframe no
    /// próximo frame) mantendo SSRC, dimensões e o seq/PictureID
    /// do packetizer.
    pub fn set_codec_pt(&mut self, codec: VideoCodec, payload_type: u8) -> Result<()> {
        let mut config = self.encoder.config();
        if config.codec != codec {
            config.codec = codec;
            self.encoder = VideoEncoder::new(config)?;
        }
        self.packetizer.reconfigure(codec, payload_type);
        Ok(())
    }

    /// Codifica + packetiza um frame. Tela cuja fonte mudou de
    /// tamanho a ponto de mudar o `fit` reconstrói o encoder (e o
    /// frame sai keyframe, como manda a troca de resolução).
    /// `Ok(vec![])` = rate control pulou o frame.
    pub fn encode_frame(
        &mut self,
        frame: &VideoFrame,
        rtp_timestamp: u32,
    ) -> Result<Vec<VideoRtpPacket>> {
        if let Some(params) = self.screen_params {
            let fit = params.fit_dimensions(frame.width, frame.height);
            let config = self.encoder.config();
            if fit != (config.width, config.height) {
                let mut rebuilt = params.encoder_config(frame.width, frame.height);
                rebuilt.codec = config.codec;
                rebuilt.bitrate_bps = config.bitrate_bps;
                self.encoder = VideoEncoder::new(rebuilt)?;
            }
        }
        let Some(encoded) = self.encoder.encode(frame)? else {
            return Ok(Vec::new());
        };
        let mut packets = self.packetizer.packetize(&encoded, rtp_timestamp)?;
        for packet in &mut packets {
            packet.ssrc = self.ssrc;
        }
        self.frames_sent += 1;
        if encoded.keyframe {
            self.keyframes_sent += 1;
        }
        Ok(packets)
    }
}

/// TX dos dois conteúdos: câmera e/ou tela, SSRCs sempre distintos.
#[derive(Default)]
pub struct DualVideoTx {
    camera: Option<VideoTxStream>,
    screen: Option<VideoTxStream>,
}

impl DualVideoTx {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_camera(&mut self, stream: VideoTxStream) -> Result<()> {
        self.check_distinct(&stream)?;
        self.camera = Some(stream);
        Ok(())
    }

    pub fn set_screen(&mut self, stream: VideoTxStream) -> Result<()> {
        self.check_distinct(&stream)?;
        self.screen = Some(stream);
        Ok(())
    }

    /// Desliga a tela (renegociação sem o segundo conteúdo).
    pub fn clear_screen(&mut self) -> Option<VideoTxStream> {
        self.screen.take()
    }

    pub fn clear_camera(&mut self) -> Option<VideoTxStream> {
        self.camera.take()
    }

    fn check_distinct(&self, candidate: &VideoTxStream) -> Result<()> {
        let other = match candidate.kind {
            ContentKind::Camera => &self.screen,
            ContentKind::Screen => &self.camera,
        };
        if let Some(other) = other {
            let mine = [candidate.ssrc, candidate.rtx_ssrc];
            if mine.contains(&other.ssrc) || mine.contains(&other.rtx_ssrc) {
                return Err(MediaError::Transport(format!(
                    "ssrc de {} colide com {} ({}/{})",
                    candidate.kind.name(),
                    other.kind.name(),
                    candidate.ssrc,
                    other.ssrc
                )));
            }
        }
        Ok(())
    }

    pub fn stream(&self, kind: ContentKind) -> Option<&VideoTxStream> {
        match kind {
            ContentKind::Camera => self.camera.as_ref(),
            ContentKind::Screen => self.screen.as_ref(),
        }
    }

    pub fn stream_mut(&mut self, kind: ContentKind) -> Option<&mut VideoTxStream> {
        match kind {
            ContentKind::Camera => self.camera.as_mut(),
            ContentKind::Screen => self.screen.as_mut(),
        }
    }

    /// PLI de um conteúdo só. `false` = conteúdo não está ligado.
    pub fn request_keyframe(&mut self, kind: ContentKind) -> bool {
        match self.stream_mut(kind) {
            Some(stream) => {
                stream.request_keyframe();
                true
            }
            None => false,
        }
    }

    pub fn encode(
        &mut self,
        kind: ContentKind,
        frame: &VideoFrame,
        rtp_timestamp: u32,
    ) -> Result<Vec<VideoRtpPacket>> {
        match self.stream_mut(kind) {
            Some(stream) => stream.encode_frame(frame, rtp_timestamp),
            None => Err(MediaError::NotReady(match kind {
                ContentKind::Camera => "câmera não ligada",
                ContentKind::Screen => "screencast não ligado",
            })),
        }
    }
}

// ---------------------------------------------------------------------------
// RX: jitter de reordenação + depacketizer + decoder + PLI por conteúdo
// ---------------------------------------------------------------------------

/// Janela padrão do jitter de vídeo: pacote fora de ordem espera
/// até isto pelo antecessor antes de declarar perda (e pedir PLI).
pub const DEFAULT_VIDEO_JITTER_MS: i64 = 120;
/// Intervalo mínimo entre PLIs do mesmo conteúdo.
pub const PLI_INTERVAL_MS: i64 = 1_000;
/// Teto de pacotes no jitter (frame 1080p fragmentado cabe folgado).
const MAX_JITTER_PACKETS: usize = 256;

/// Contadores de um conteúdo recebido.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxStats {
    pub packets: u64,
    pub frames_decoded: u64,
    pub losses: u64,
    pub pli_sent: u64,
    pub ignored: u64,
}

/// Evento da recepção de vídeo (um insert pode gerar vários).
#[derive(Debug)]
pub enum RxEvent {
    /// Frame decodificado pronto p/ desenhar.
    Frame {
        kind: ContentKind,
        ssrc: u32,
        keyframe: bool,
        rtp_timestamp: u32,
        frame: VideoFrame,
    },
    /// Pedir PLI deste SSRC no transporte (perda ou início sem
    /// keyframe; no máximo 1×/s por conteúdo).
    KeyframeNeeded { kind: ContentKind, ssrc: u32 },
    /// Perda detectada (o PLI vem junto quando devido).
    Loss { kind: ContentKind, ssrc: u32 },
    /// Pacote de SSRC/PT desconhecido ou duplicado/atrasado.
    Ignored { ssrc: u32 },
}

struct BufferedPacket {
    seq: u16,
    timestamp: u32,
    marker: bool,
    payload: Vec<u8>,
}

/// Recepção de um conteúdo: jitter (reordenação por seq, RTX
/// desembrulhado p/ o seq primário) -> depacketizer -> decoder,
/// com PLI throttled e re-PLI via [`Self::poll`] se o keyframe não
/// vier (PLI perdido no caminho).
pub struct VideoRxStream {
    kind: ContentKind,
    ssrc: u32,
    rtx_ssrc: Option<u32>,
    codec: Option<VideoCodec>,
    depacketizer: Option<VideoDepacketizer>,
    decoder: Option<VideoDecoder>,
    jitter_ms: i64,
    buffered: BTreeMap<u16, BufferedPacket>,
    next_seq: Option<u16>,
    gap_since_ms: Option<i64>,
    received_any: bool,
    needs_keyframe: bool,
    last_pli_ms: Option<i64>,
    stats: RxStats,
}

impl VideoRxStream {
    pub fn new(kind: ContentKind, ssrc: u32, rtx_ssrc: Option<u32>) -> Self {
        Self {
            kind,
            ssrc,
            rtx_ssrc,
            codec: None,
            depacketizer: None,
            decoder: None,
            jitter_ms: DEFAULT_VIDEO_JITTER_MS,
            buffered: BTreeMap::new(),
            next_seq: None,
            gap_since_ms: None,
            received_any: false,
            needs_keyframe: true,
            last_pli_ms: None,
            stats: RxStats::default(),
        }
    }

    pub fn kind(&self) -> ContentKind {
        self.kind
    }

    pub fn ssrc(&self) -> u32 {
        self.ssrc
    }

    pub fn rtx_ssrc(&self) -> Option<u32> {
        self.rtx_ssrc
    }

    pub fn set_rtx_ssrc(&mut self, rtx_ssrc: Option<u32>) {
        self.rtx_ssrc = rtx_ssrc;
    }

    pub fn set_jitter_ms(&mut self, jitter_ms: i64) {
        self.jitter_ms = jitter_ms.max(0);
    }

    pub fn needs_keyframe(&self) -> bool {
        self.needs_keyframe
    }

    pub fn stats(&self) -> RxStats {
        self.stats
    }

    /// Este SSRC (primário ou RTX) pertence a este conteúdo?
    pub fn owns(&self, ssrc: u32) -> bool {
        ssrc == self.ssrc || self.rtx_ssrc == Some(ssrc)
    }

    fn reset_codec(&mut self, codec: VideoCodec) {
        self.codec = Some(codec);
        self.depacketizer = Some(VideoDepacketizer::new(codec));
        self.decoder = Some(VideoDecoder::new(codec));
        self.buffered.clear();
        self.next_seq = None;
        self.gap_since_ms = None;
        self.needs_keyframe = true;
    }

    /// Insere um pacote RTP (primário ou RTX) deste conteúdo.
    pub fn insert(
        &mut self,
        packet: &VideoRtpPacket,
        pts: VideoPayloadTypes,
        now_ms: i64,
    ) -> Vec<RxEvent> {
        let mut events = Vec::new();
        let Some((codec, is_rtx)) = pts.codec_for_pt(packet.payload_type) else {
            self.stats.ignored += 1;
            events.push(RxEvent::Ignored { ssrc: packet.ssrc });
            return events;
        };
        let (seq, payload): (u16, &[u8]) = if is_rtx {
            match unwrap_rtx(&packet.payload) {
                Some(pair) => pair,
                None => {
                    self.stats.ignored += 1;
                    events.push(RxEvent::Ignored { ssrc: packet.ssrc });
                    return events;
                }
            }
        } else {
            (packet.sequence_number, &packet.payload)
        };
        if self.codec != Some(codec) {
            self.reset_codec(codec);
        }
        self.received_any = true;
        self.stats.packets += 1;

        // Duplicado/atrasado: já passou do seq esperado ou já está
        // no buffer.
        if let Some(next) = self.next_seq {
            if (seq.wrapping_sub(next) as i16) < 0 {
                self.stats.ignored += 1;
                events.push(RxEvent::Ignored { ssrc: packet.ssrc });
                return events;
            }
        }
        if self.buffered.contains_key(&seq) {
            self.stats.ignored += 1;
            events.push(RxEvent::Ignored { ssrc: packet.ssrc });
            return events;
        }
        let is_start = is_frame_start(codec, payload);
        self.buffered.insert(
            seq,
            BufferedPacket {
                seq,
                timestamp: packet.timestamp,
                marker: packet.marker,
                payload: payload.to_vec(),
            },
        );
        if self.next_seq.is_none() && is_start {
            self.next_seq = Some(seq);
        }
        self.drain_contiguous(now_ms, &mut events);
        self.update_gap(now_ms);
        // Buraco velho demais ou buffer cheio: desiste do pacote
        // faltante (o depacketizer declara a perda e sai o PLI).
        if self.gap_expired(now_ms) || self.buffered.len() > MAX_JITTER_PACKETS {
            self.flush_gap(now_ms, &mut events);
        }
        events
    }

    /// Relógio do chamador: expira buraco do jitter e re-pede PLI
    /// (1×/s) enquanto faltar keyframe.
    pub fn poll(&mut self, now_ms: i64) -> Vec<RxEvent> {
        let mut events = Vec::new();
        if self.gap_expired(now_ms) {
            self.flush_gap(now_ms, &mut events);
        }
        if self.needs_keyframe && self.received_any {
            self.maybe_pli(now_ms, &mut events);
        }
        events
    }

    fn gap_expired(&self, now_ms: i64) -> bool {
        match self.gap_since_ms {
            Some(since) => now_ms.saturating_sub(since) >= self.jitter_ms,
            None => false,
        }
    }

    fn update_gap(&mut self, now_ms: i64) {
        let has_gap = !self.buffered.is_empty()
            && match self.next_seq {
                Some(next) => !self.buffered.contains_key(&next),
                None => true,
            };
        if has_gap {
            if self.gap_since_ms.is_none() {
                self.gap_since_ms = Some(now_ms);
            }
        } else {
            self.gap_since_ms = None;
        }
    }

    /// Pula o buraco: o próximo seq vira o menor offset positivo
    /// presente (ou o pacote mais antigo se ainda nem houve início
    /// de frame) e drena o que der.
    fn flush_gap(&mut self, now_ms: i64, events: &mut Vec<RxEvent>) {
        if self.buffered.is_empty() {
            self.gap_since_ms = None;
            return;
        }
        let target = match self.next_seq {
            Some(next) => self
                .buffered
                .keys()
                .copied()
                .filter(|seq| (*seq).wrapping_sub(next) as i16 > 0)
                .min_by_key(|seq| (*seq).wrapping_sub(next) as i16),
            None => self.buffered.keys().next().copied(),
        };
        if let Some(target) = target {
            self.next_seq = Some(target);
        }
        self.gap_since_ms = None;
        self.drain_contiguous(now_ms, events);
        self.update_gap(now_ms);
    }

    fn drain_contiguous(&mut self, now_ms: i64, events: &mut Vec<RxEvent>) {
        while let Some(next) = self.next_seq {
            let Some(packet) = self.buffered.remove(&next) else {
                break;
            };
            self.next_seq = Some(next.wrapping_add(1));
            self.feed(packet, now_ms, events);
        }
    }

    fn feed(&mut self, packet: BufferedPacket, now_ms: i64, events: &mut Vec<RxEvent>) {
        let Some(depacketizer) = &mut self.depacketizer else {
            return;
        };
        match depacketizer.insert(packet.seq, packet.timestamp, packet.marker, &packet.payload) {
            DepacketizeOutput::Frame(frame) => {
                let keyframe = frame.keyframe;
                let decoded = match &mut self.decoder {
                    Some(decoder) => decoder.decode(&frame.data, 0),
                    None => Ok(None),
                };
                match decoded {
                    Ok(Some(video_frame)) => {
                        self.needs_keyframe = false;
                        self.stats.frames_decoded += 1;
                        events.push(RxEvent::Frame {
                            kind: self.kind,
                            ssrc: self.ssrc,
                            keyframe,
                            rtp_timestamp: frame.rtp_timestamp,
                            frame: video_frame,
                        });
                    }
                    Ok(None) => {
                        // Invisível (alt-ref) ou inter sem referência:
                        // keyframe remontado já destrava o decoder.
                        if keyframe {
                            self.needs_keyframe = false;
                        } else if self.needs_keyframe {
                            self.maybe_pli(now_ms, events);
                        }
                    }
                    Err(_) => {
                        self.on_loss(now_ms, events);
                    }
                }
            }
            DepacketizeOutput::Loss => self.on_loss(now_ms, events),
            DepacketizeOutput::Pending | DepacketizeOutput::Ignored => {}
        }
    }

    fn on_loss(&mut self, now_ms: i64, events: &mut Vec<RxEvent>) {
        self.needs_keyframe = true;
        self.stats.losses += 1;
        if let Some(decoder) = &mut self.decoder {
            decoder.reset();
        }
        events.push(RxEvent::Loss {
            kind: self.kind,
            ssrc: self.ssrc,
        });
        self.maybe_pli(now_ms, events);
    }

    fn maybe_pli(&mut self, now_ms: i64, events: &mut Vec<RxEvent>) {
        let due = match self.last_pli_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= PLI_INTERVAL_MS,
        };
        if due {
            self.last_pli_ms = Some(now_ms);
            self.stats.pli_sent += 1;
            events.push(RxEvent::KeyframeNeeded {
                kind: self.kind,
                ssrc: self.ssrc,
            });
        }
    }
}

fn is_frame_start(codec: VideoCodec, payload: &[u8]) -> bool {
    match payload.first() {
        Some(first) => match codec {
            VideoCodec::Vp8 => first & 0x10 != 0,
            VideoCodec::Vp9 => first & 0x08 != 0,
        },
        None => false,
    }
}

/// RX dos dois conteúdos do peer: demux por SSRC (primário/RTX).
/// SSRC desconhecido vira [`RxEvent::Ignored`] — nunca cai no
/// decoder errado.
#[derive(Default)]
pub struct DualVideoRx {
    camera: Option<VideoRxStream>,
    screen: Option<VideoRxStream>,
    unknown_packets: u64,
}

impl DualVideoRx {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registra os conteúdos do peer a partir da negociação (câmera
    /// primeiro, tela segundo — ordem do fio). Renegociação com o
    /// mesmo SSRC preserva jitter/decoder; SSRC novo recomeça;
    /// `None` desliga o conteúdo.
    pub fn set_peer_contents(
        &mut self,
        camera: Option<(u32, Option<u32>)>,
        screen: Option<(u32, Option<u32>)>,
    ) {
        Self::sync_slot(&mut self.camera, ContentKind::Camera, camera);
        Self::sync_slot(&mut self.screen, ContentKind::Screen, screen);
    }

    fn sync_slot(
        slot: &mut Option<VideoRxStream>,
        kind: ContentKind,
        wanted: Option<(u32, Option<u32>)>,
    ) {
        match wanted {
            None => *slot = None,
            Some((ssrc, rtx)) => match slot {
                Some(existing) if existing.ssrc == ssrc => existing.set_rtx_ssrc(rtx),
                _ => *slot = Some(VideoRxStream::new(kind, ssrc, rtx)),
            },
        }
    }

    pub fn stream(&self, kind: ContentKind) -> Option<&VideoRxStream> {
        match kind {
            ContentKind::Camera => self.camera.as_ref(),
            ContentKind::Screen => self.screen.as_ref(),
        }
    }

    pub fn unknown_packets(&self) -> u64 {
        self.unknown_packets
    }

    /// Demux + insert. O conteúdo dono é quem tem o SSRC (primário
    /// ou RTX) registrado.
    pub fn insert(
        &mut self,
        packet: &VideoRtpPacket,
        pts: VideoPayloadTypes,
        now_ms: i64,
    ) -> Vec<RxEvent> {
        if self
            .camera
            .as_ref()
            .is_some_and(|stream| stream.owns(packet.ssrc))
        {
            if let Some(stream) = &mut self.camera {
                return stream.insert(packet, pts, now_ms);
            }
        }
        if self
            .screen
            .as_ref()
            .is_some_and(|stream| stream.owns(packet.ssrc))
        {
            if let Some(stream) = &mut self.screen {
                return stream.insert(packet, pts, now_ms);
            }
        }
        self.unknown_packets += 1;
        vec![RxEvent::Ignored { ssrc: packet.ssrc }]
    }

    pub fn poll(&mut self, now_ms: i64) -> Vec<RxEvent> {
        let mut events = Vec::new();
        if let Some(stream) = &mut self.camera {
            events.extend(stream.poll(now_ms));
        }
        if let Some(stream) = &mut self.screen {
            events.extend(stream.poll(now_ms));
        }
        events
    }
}

/// Fonte de tela sintética (simulação/demo sem desktop): padrão de
/// teste em resolução de tela. A captura real mora fora do crate.
pub fn synthetic_screen_source(width: u32, height: u32, fps: u32) -> TestPatternSource {
    TestPatternSource::new(width, height, fps)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::video::VideoSource;

    fn pattern_frame(source: &mut TestPatternSource) -> VideoFrame {
        source.next_frame().unwrap().unwrap()
    }

    fn count_frames(events: &[RxEvent], kind: ContentKind) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, RxEvent::Frame { kind: k, .. } if *k == kind))
            .count()
    }

    #[test]
    fn params_tela_tiers_fit_e_config_vp8() {
        assert_eq!(ScreenEncoderParams::bitrate_for_size(1280, 720), 1_200_000);
        assert_eq!(ScreenEncoderParams::bitrate_for_size(1920, 1080), 2_500_000);
        assert_eq!(ScreenEncoderParams::bitrate_for_size(3840, 2160), 4_000_000);
        let params = ScreenEncoderParams::default();
        assert_eq!(params.fit_dimensions(1280, 720), (1280, 720));
        assert_eq!(params.fit_dimensions(3840, 2160), (1920, 1080));
        assert_eq!(params.fit_dimensions(2560, 1080), (1920, 810));
        assert_eq!(params.fit_dimensions(1080, 1920), (606, 1080));
        assert_eq!(params.fit_dimensions(1365, 767), (1364, 766));
        let config = params.encoder_config(3840, 2160);
        assert_eq!(config.codec, VideoCodec::Vp8);
        assert_eq!((config.width, config.height), (1920, 1080));
        assert_eq!(config.keyframe_interval, 300);
        // Em resolução de câmera a tela pede mais bitrate (texto);
        // em 720p+ a tela estática comprime e o tier fica abaixo.
        assert!(
            crate::video::default_bitrate_bps(640, 360)
                < ScreenEncoderParams::bitrate_for_size(640, 360)
        );
    }

    #[test]
    fn tx_dual_ssrc_distintos_e_pli_so_na_tela() {
        let mut tx = DualVideoTx::new();
        tx.set_camera(
            VideoTxStream::new_camera(1002, 1003, VideoCodec::Vp8, 96, 320, 240, 10).unwrap(),
        )
        .unwrap();
        tx.set_screen(
            VideoTxStream::new_screen(
                1004,
                1005,
                96,
                ScreenEncoderParams::for_size(640, 360),
                640,
                360,
                5000,
            )
            .unwrap(),
        )
        .unwrap();
        // SSRC colidindo com a câmera é recusado.
        assert!(tx
            .set_screen(
                VideoTxStream::new_screen(
                    1003,
                    1006,
                    96,
                    ScreenEncoderParams::default(),
                    640,
                    360,
                    0
                )
                .unwrap()
            )
            .is_err());

        let mut cam_src = TestPatternSource::new(320, 240, 30);
        let mut scr_src = synthetic_screen_source(640, 360, 30);
        for i in 0..6u32 {
            if i == 3 {
                assert!(tx.request_keyframe(ContentKind::Screen));
            }
            let cam_packets = tx
                .encode(ContentKind::Camera, &pattern_frame(&mut cam_src), i * 3000)
                .unwrap();
            let scr_packets = tx
                .encode(ContentKind::Screen, &pattern_frame(&mut scr_src), i * 3000)
                .unwrap();
            assert!(cam_packets.iter().all(|p| p.ssrc == 1002));
            assert!(scr_packets.iter().all(|p| p.ssrc == 1004));
            assert!(!cam_packets.is_empty() && !scr_packets.is_empty());
        }
        let screen = tx.stream(ContentKind::Screen).unwrap();
        assert_eq!(screen.frames_sent(), 6);
        assert_eq!(screen.keyframes_sent(), 2, "inicial + PLI");
        let camera = tx.stream(ContentKind::Camera).unwrap();
        assert_eq!(camera.keyframes_sent(), 1, "PLI da tela não vaza");
        // Tela desligada: encode é NotReady, câmera segue.
        assert!(tx.clear_screen().is_some());
        assert!(!tx.request_keyframe(ContentKind::Screen));
        assert!(tx
            .encode(ContentKind::Screen, &pattern_frame(&mut scr_src), 0)
            .is_err());
    }

    #[test]
    fn tx_tela_fonte_mudou_de_resolucao_reconstroi_com_keyframe() {
        let mut stream = VideoTxStream::new_screen(
            2004,
            2005,
            96,
            ScreenEncoderParams::for_size(640, 360),
            640,
            360,
            0,
        )
        .unwrap();
        let mut small = synthetic_screen_source(640, 360, 30);
        let packets = stream.encode_frame(&pattern_frame(&mut small), 0).unwrap();
        assert!(!packets.is_empty());
        assert_eq!(
            (
                stream.encoder_config().width,
                stream.encoder_config().height
            ),
            (640, 360)
        );
        let mut big = synthetic_screen_source(1280, 720, 30);
        let packets = stream.encode_frame(&pattern_frame(&mut big), 3000).unwrap();
        assert_eq!(
            (
                stream.encoder_config().width,
                stream.encoder_config().height
            ),
            (1280, 720)
        );
        assert_eq!(stream.keyframes_sent(), 2, "troca de resolução = keyframe");
        assert!(packets.iter().all(|p| p.ssrc == 2004));
    }

    /// TX câmera+tela -> pacotes intercalados -> RX demux decodifica
    /// os dois, cada um no seu SSRC/resolução.
    #[test]
    fn rx_demux_camera_e_tela_intercalados_com_rtx() {
        let mut tx = DualVideoTx::new();
        tx.set_camera(
            VideoTxStream::new_camera(1002, 1003, VideoCodec::Vp8, 96, 320, 240, 100).unwrap(),
        )
        .unwrap();
        tx.set_screen(
            VideoTxStream::new_screen(
                1004,
                1005,
                96,
                ScreenEncoderParams::for_size(640, 360),
                640,
                360,
                9000,
            )
            .unwrap(),
        )
        .unwrap();
        let mut rx = DualVideoRx::new();
        rx.set_peer_contents(Some((1002, Some(1003))), Some((1004, Some(1005))));
        let pts = VideoPayloadTypes::defaults();
        let mut cam_src = TestPatternSource::new(320, 240, 30);
        let mut scr_src = synthetic_screen_source(640, 360, 30);
        let (mut cam_frames, mut scr_frames) = (0usize, 0usize);
        let mut now_ms = 0i64;
        for i in 0..10u32 {
            let cam = tx
                .encode(ContentKind::Camera, &pattern_frame(&mut cam_src), i * 3000)
                .unwrap();
            let scr = tx
                .encode(ContentKind::Screen, &pattern_frame(&mut scr_src), i * 3000)
                .unwrap();
            // Intercala pacote a pacote; um pacote da tela vai como
            // RTX (SSRC/PT do FID) p/ provar o demux pelo par.
            let mut scr_iter = scr.into_iter();
            for (index, packet) in cam.into_iter().enumerate() {
                cam_frames += count_frames(&rx.insert(&packet, pts, now_ms), ContentKind::Camera);
                if let Some(mut packet) = scr_iter.next() {
                    if i == 0 && index == 0 {
                        packet = crate::rtp_video::wrap_rtx(&packet, 97, 77);
                        packet.ssrc = 1005;
                    }
                    scr_frames +=
                        count_frames(&rx.insert(&packet, pts, now_ms), ContentKind::Screen);
                }
                now_ms += 1;
            }
            for packet in scr_iter {
                scr_frames += count_frames(&rx.insert(&packet, pts, now_ms), ContentKind::Screen);
                now_ms += 1;
            }
        }
        assert!(cam_frames >= 9, "câmera decodificou {cam_frames}");
        assert!(scr_frames >= 9, "tela decodificou {scr_frames}");
        assert_eq!(rx.unknown_packets(), 0);
        // SSRC desconhecido não cai em decoder nenhum.
        let stray = VideoRtpPacket {
            ssrc: 9999,
            payload_type: 96,
            sequence_number: 1,
            timestamp: 0,
            marker: true,
            payload: vec![0x90, 0x80, 0x80, 0x01, 0x00],
        };
        let events = rx.insert(&stray, pts, now_ms);
        assert!(matches!(events[0], RxEvent::Ignored { ssrc: 9999 }));
        assert_eq!(rx.unknown_packets(), 1);
    }

    #[test]
    fn rx_jitter_reordena_e_perda_gera_pli_throttled_e_recupera() {
        let mut tx = VideoTxStream::new_screen(
            3004,
            3005,
            96,
            ScreenEncoderParams::for_size(640, 360),
            640,
            360,
            1000,
        )
        .unwrap();
        tx.set_mtu(300); // fragmentação garantida p/ o jitter
        let mut rx = DualVideoRx::new();
        rx.set_peer_contents(None, Some((3004, Some(3005))));
        let pts = VideoPayloadTypes::defaults();
        let mut src = synthetic_screen_source(640, 360, 30);
        let mut now_ms = 0i64;

        // Frame 0 (keyframe) com pacotes embaralhados (reverso):
        // jitter reordena e decodifica sem PLI.
        let packets = tx.encode_frame(&pattern_frame(&mut src), 0).unwrap();
        assert!(
            packets.len() > 2,
            "fragmentação esperada: {}",
            packets.len()
        );
        let mut events = Vec::new();
        for packet in packets.iter().rev() {
            events.extend(rx.insert(packet, pts, now_ms));
            now_ms += 1;
        }
        assert_eq!(count_frames(&events, ContentKind::Screen), 1);
        assert!(!events
            .iter()
            .any(|e| matches!(e, RxEvent::KeyframeNeeded { .. })));

        // Frame 1 com um pacote removido: buraco expira no poll ->
        // Loss + PLI (um só, mesmo com polls repetidos).
        let packets = tx.encode_frame(&pattern_frame(&mut src), 3000).unwrap();
        for (index, packet) in packets.iter().enumerate() {
            if index == 1 {
                continue;
            }
            let _ = rx.insert(packet, pts, now_ms);
        }
        let events = rx.poll(now_ms + DEFAULT_VIDEO_JITTER_MS + 1);
        assert!(events.iter().any(|e| matches!(
            e,
            RxEvent::Loss {
                kind: ContentKind::Screen,
                ssrc: 3004
            }
        )));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RxEvent::KeyframeNeeded { .. }))
                .count(),
            1
        );
        // Re-PLI só depois de 1 s.
        let events = rx.poll(now_ms + 500);
        assert!(!events
            .iter()
            .any(|e| matches!(e, RxEvent::KeyframeNeeded { .. })));
        let events = rx.poll(now_ms + DEFAULT_VIDEO_JITTER_MS + PLI_INTERVAL_MS + 2);
        assert!(events
            .iter()
            .any(|e| matches!(e, RxEvent::KeyframeNeeded { .. })));

        // Peer responde ao PLI com keyframe: recupera.
        tx.request_keyframe();
        let packets = tx.encode_frame(&pattern_frame(&mut src), 6000).unwrap();
        let mut events = Vec::new();
        for packet in &packets {
            events.extend(rx.insert(packet, pts, now_ms + 2000));
        }
        assert_eq!(count_frames(&events, ContentKind::Screen), 1);
        let stats = rx.stream(ContentKind::Screen).unwrap().stats();
        assert!(stats.losses >= 1 && stats.pli_sent >= 2);
        assert!(!rx.stream(ContentKind::Screen).unwrap().needs_keyframe());
    }

    #[test]
    fn rx_renegociacao_preserva_ssrc_e_desliga_tela() {
        let mut rx = DualVideoRx::new();
        rx.set_peer_contents(Some((1002, Some(1003))), Some((1004, Some(1005))));
        let pts = VideoPayloadTypes::defaults();
        let mut tx =
            VideoTxStream::new_camera(1002, 1003, VideoCodec::Vp8, 96, 320, 240, 0).unwrap();
        let mut src = TestPatternSource::new(320, 240, 30);
        let packets = tx.encode_frame(&pattern_frame(&mut src), 0).unwrap();
        let mut decoded = 0;
        for packet in &packets {
            decoded += count_frames(&rx.insert(packet, pts, 0), ContentKind::Camera);
        }
        assert_eq!(decoded, 1);
        // Mesma negociação de novo: estado preservado (sem PLI novo).
        rx.set_peer_contents(Some((1002, Some(1003))), Some((1004, Some(1005))));
        assert!(!rx.stream(ContentKind::Camera).unwrap().needs_keyframe());
        // Tela desligada pelo peer: slot some, pacote dela é ignorado.
        rx.set_peer_contents(Some((1002, Some(1003))), None);
        assert!(rx.stream(ContentKind::Screen).is_none());
        let stray = VideoRtpPacket {
            ssrc: 1004,
            payload_type: 96,
            sequence_number: 1,
            timestamp: 0,
            marker: true,
            payload: vec![0x90, 0x80, 0x80, 0x01, 0x00],
        };
        assert!(matches!(
            rx.insert(&stray, pts, 0)[0],
            RxEvent::Ignored { .. }
        ));
    }
}

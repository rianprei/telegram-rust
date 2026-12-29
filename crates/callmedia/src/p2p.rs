//! Transporte P2P 1:1 (tgcalls) sans-I/O: str0m RTP-mode + DirectApi.
//!
//! Diferenças p/ o group call ([`crate::transport`]):
//! - Sem envelope do SFU: a sinalização troca `initialSetup`
//!   (ufrag/pwd/fingerprint) e candidates SDP trickle entre os peers.
//! - Caller (`outgoing = true`) é ICE controlling + DTLS active +
//!   SCTP client e anuncia fingerprint `setup = "actpass"`; o callee
//!   é controlled/passive/server e anuncia `"passive"`.
//! - Há SCTP + datachannel negociado out-of-band no stream 0, label
//!   `""` (é onde o tgcalls manda o `MediaState` JSON em texto).
//! - Áudio Opus sem extensão audio-level (tgcalls 1:1 não negocia);
//!   seq/timestamp RTP próprios, iniciais aleatórios (RFC 3550).
//!
//! Ordem típica do coordenador (todas as ordens abaixo funcionam;
//! candidates remotos antes do setup ficam enfileirados):
//! ```text
//! let mut t = P2pTransport::new(outgoing, local_ssrc, now)?;
//! let (ufrag, pwd, fingerprint) = t.local_identity(); // -> initialSetup
//! let sdp = t.add_local_candidate(socket.local_addr()?)?; // -> sinaliza
//! // srflx via crate::stun: t.add_local_srflx(srflx, local_addr)?
//! t.apply_initial_setup(&peer_ufrag, &peer_pwd, &peer_fp, now)?;
//! t.add_remote_candidate(&peer_candidate_sdp)?; // trickle, repetível
//! t.declare_remote_audio(peer_ssrc, opus_pt, now)?;
//! // loop: poll() -> Transmit/Rtp/DataChannelText; datagrama ->
//! // handle_datagram(); timeout -> handle_timeout(); tick 20 ms ->
//! // send_opus(); MediaState -> send_data_text() (false = ainda não
//! // abriu, tentar de novo depois do DataChannelOpen).
//! ```
//!
//! Quem dirige socket UDP + relógio é o chamador, como no group call.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use str0m::channel::{ChannelConfig, ChannelId};
use str0m::crypto::{self, Fingerprint as Str0mFingerprint};
use str0m::media::{KeyframeRequestKind, MediaKind, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{RtpWrite, SeqNo, Ssrc};
use str0m::{Candidate, Event, IceConnectionState, IceCreds, Input, Output, Rtc};

use crate::envelope::{Fingerprint, VideoPayloadTypes};
use crate::jitter::RtpAudioPacket;
use crate::rtp_video::VideoRtpPacket;
use crate::transport::{
    build_rtc, generate_identity, CodecConfig, AUDIO_MID, SCREEN_MID, VIDEO_MID,
};
use crate::{MediaError, Result, DEFAULT_OPUS_PT};

/// Stream SCTP do datachannel negociado do tgcalls.
const DATA_CHANNEL_STREAM: u16 = 0;

/// Saída de um `poll()`: datagrama p/ o socket ou evento de mídia.
#[derive(Debug)]
pub enum P2pOutput {
    /// Enviar `contents` de `source` p/ `destination` (UDP).
    Transmit {
        source: SocketAddr,
        destination: SocketAddr,
        contents: Vec<u8>,
    },
    /// ICE+DTLS prontos: pode enviar mídia.
    Connected,
    IceState(IceConnectionState),
    /// Pacote RTP do peer (payload Opus, sem header).
    Rtp(RtpAudioPacket),
    /// Pacote RTP de vídeo do peer (VP8/VP9 ou RTX, sem header).
    RtpVideo(VideoRtpPacket),
    /// Peer pediu keyframe (PLI/FIR) da nossa câmera.
    KeyframeRequest,
    /// Peer pediu keyframe (PLI/FIR) do nosso screencast.
    ScreenKeyframeRequest,
    /// Nível de áudio do peer, quando a extensão veio no pacote
    /// (não negociamos audio-level no 1:1; fica p/ paridade c/ group).
    AudioLevel {
        ssrc: u32,
        level_dbov_neg: i8,
        voice: bool,
    },
    /// Datachannel (stream 0) aberto: `send_data_text` passa a aceitar.
    DataChannelOpen,
    /// Texto recebido no datachannel (ex.: `MediaState` JSON).
    DataChannelText(String),
    Closed,
}

/// Setup remoto já aplicado (guardado p/ reaplicar num rebuild de PT).
#[derive(Debug, Clone)]
struct RemoteSetup {
    ufrag: String,
    pwd: String,
    fingerprint: Fingerprint,
}

pub struct P2pTransport {
    rtc: Rtc,
    provider: crypto::CryptoProvider,
    cert: crypto::dtls::DtlsCert,
    local_creds: IceCreds,
    local_fingerprint: Fingerprint,
    outgoing: bool,
    local_ssrc: u32,
    local_candidates: Vec<Candidate>,
    remote_setup: Option<RemoteSetup>,
    /// Candidates remotos conhecidos (enfileirados antes do setup;
    /// reaplicados num rebuild de PT). Dedup pela forma SDP.
    remote_candidates: Vec<Candidate>,
    codecs: CodecConfig,
    peer_ssrc: Option<u32>,
    local_video_ssrc: Option<(u32, u32)>,
    peer_video_ssrc: Option<(u32, Option<u32>)>,
    local_screen_ssrc: Option<(u32, u32)>,
    peer_screen_ssrc: Option<(u32, Option<u32>)>,
    seq: u64,
    timestamp: u32,
    // Estado do `Rtc` atual (zerado a cada rebuild):
    media_declared: bool,
    tx_declared: bool,
    expected_peer_ssrc: Option<u32>,
    video_media_declared: bool,
    video_tx_declared: Option<(u32, u32)>,
    expected_peer_video_ssrc: Option<(u32, Option<u32>)>,
    screen_media_declared: bool,
    screen_tx_declared: Option<(u32, u32)>,
    expected_peer_screen_ssrc: Option<(u32, Option<u32>)>,
    dtls_started: bool,
    sctp_started: bool,
    channel_id: Option<ChannelId>,
    data_channel_open: bool,
    closed: bool,
    /// `Closed` já saiu num `poll()` (do str0m ou sintetizado).
    closed_emitted: bool,
}

impl P2pTransport {
    /// Cria a identidade local própria (cert DTLS + credenciais ICE,
    /// mesmo provider do group call) e o `Rtc` com PT default
    /// ([`DEFAULT_OPUS_PT`]; outro PT entra via
    /// [`Self::declare_remote_audio`]).
    pub fn new(outgoing: bool, local_ssrc: u32, now: Instant) -> Result<Self> {
        if local_ssrc == 0 {
            return Err(MediaError::Transport("ssrc local não pode ser 0".into()));
        }
        let setup = if outgoing { "actpass" } else { "passive" };
        let identity = generate_identity(now, DEFAULT_OPUS_PT, None, setup)?;
        // Seq/timestamp iniciais aleatórios (RFC 3550 §5.1); fallback
        // derivado do SSRC se o getrandom falhar (inalcançável).
        let mut rand = [0u8; 6];
        let (seq, timestamp) = if getrandom::fill(&mut rand).is_ok() {
            (
                u64::from(u16::from_be_bytes([rand[0], rand[1]])),
                u32::from_be_bytes([rand[2], rand[3], rand[4], rand[5]]),
            )
        } else {
            (
                u64::from((local_ssrc >> 8) as u16),
                local_ssrc.wrapping_mul(0x9e37_79b9),
            )
        };
        Ok(Self {
            rtc: identity.rtc,
            provider: identity.provider,
            cert: identity.cert,
            local_creds: identity.creds,
            local_fingerprint: identity.fingerprint,
            outgoing,
            local_ssrc,
            local_candidates: Vec::new(),
            remote_setup: None,
            remote_candidates: Vec::new(),
            codecs: CodecConfig {
                opus_pt: DEFAULT_OPUS_PT,
                audio_level_ext: None,
                video: VideoPayloadTypes::defaults(),
                extensions: Vec::new(),
            },
            peer_ssrc: None,
            local_video_ssrc: None,
            peer_video_ssrc: None,
            local_screen_ssrc: None,
            peer_screen_ssrc: None,
            seq,
            timestamp,
            media_declared: false,
            tx_declared: false,
            expected_peer_ssrc: None,
            video_media_declared: false,
            video_tx_declared: None,
            expected_peer_video_ssrc: None,
            screen_media_declared: false,
            screen_tx_declared: None,
            expected_peer_screen_ssrc: None,
            dtls_started: false,
            sctp_started: false,
            channel_id: None,
            data_channel_open: false,
            closed: false,
            closed_emitted: false,
        })
    }

    /// `(ufrag, pwd, fingerprint)` p/ o `initialSetup` da sinalização.
    /// `fingerprint.setup` é `"actpass"` (caller) ou `"passive"`
    /// (callee). Não muda nunca, nem num rebuild de PT.
    pub fn local_identity(&self) -> (String, String, Fingerprint) {
        (
            self.local_creds.ufrag.clone(),
            self.local_creds.pass.clone(),
            self.local_fingerprint.clone(),
        )
    }

    pub fn local_ssrc(&self) -> u32 {
        self.local_ssrc
    }

    pub fn outgoing(&self) -> bool {
        self.outgoing
    }

    pub fn opus_payload_type(&self) -> u8 {
        self.codecs.opus_pt
    }

    pub fn video_payload_types(&self) -> VideoPayloadTypes {
        self.codecs.video
    }

    /// Define nosso SSRC de vídeo (primário+RTX) anunciado no
    /// `NegotiateChannels`. Chamar antes do setup/conexão.
    pub fn set_local_video_ssrc(&mut self, primary: u32, rtx: u32) {
        self.local_video_ssrc = Some((primary, rtx));
        self.ensure_media_tx_rx();
    }

    pub fn local_video_ssrc(&self) -> Option<(u32, u32)> {
        self.local_video_ssrc
    }

    /// Liga nosso screencast: segundo conteúdo `video` com SSRC
    /// próprio (mid [`SCREEN_MID`], p/ o PLI não se confundir com o
    /// da câmera). Pode ligar no meio da chamada — a renegociação
    /// `NegotiateChannels` é da sinalização; aqui o stream tx é
    /// declarado na hora. SSRC tem de ser distinto de áudio/câmera.
    pub fn set_local_screencast_ssrc(&mut self, primary: u32, rtx: u32) -> Result<()> {
        if primary == 0 || rtx == 0 || primary == rtx {
            return Err(MediaError::Transport(format!(
                "ssrc de screencast inválido: {primary}/{rtx}"
            )));
        }
        let taken = [
            Some(self.local_ssrc),
            self.local_video_ssrc.map(|(p, _)| p),
            self.local_video_ssrc.map(|(_, r)| r),
        ];
        if taken.contains(&Some(primary)) || taken.contains(&Some(rtx)) {
            return Err(MediaError::Transport(
                "ssrc de screencast colide com áudio/câmera".into(),
            ));
        }
        if self.local_screen_ssrc != Some((primary, rtx)) {
            if let Some((old, _)) = self.screen_tx_declared.take() {
                self.rtc.direct_api().remove_stream_tx(Ssrc::from(old));
            }
            self.local_screen_ssrc = Some((primary, rtx));
            self.ensure_media_tx_rx();
        }
        Ok(())
    }

    /// Desliga nosso screencast (stream tx removido; renegociar sem
    /// o conteúdo é da sinalização).
    pub fn clear_local_screencast_ssrc(&mut self) {
        self.local_screen_ssrc = None;
        if let Some((old, _)) = self.screen_tx_declared.take() {
            self.rtc.direct_api().remove_stream_tx(Ssrc::from(old));
        }
    }

    pub fn local_screen_ssrc(&self) -> Option<(u32, u32)> {
        self.local_screen_ssrc
    }

    pub fn peer_screen_ssrc(&self) -> Option<(u32, Option<u32>)> {
        self.peer_screen_ssrc
    }

    pub fn is_connected(&self) -> bool {
        self.rtc.is_connected()
    }

    pub fn is_data_channel_open(&self) -> bool {
        self.data_channel_open
    }

    /// Adiciona candidate host local (endereço do socket UDP já
    /// bindado) e devolve a string SDP `candidate:...` p/ sinalizar.
    /// Repetir o mesmo endereço devolve a mesma string sem duplicar.
    pub fn add_local_candidate(&mut self, addr: SocketAddr) -> Result<String> {
        let candidate = Candidate::host(addr, "udp")
            .map_err(|e| MediaError::Transport(format!("candidate local {addr}: {e:?}")))?;
        self.add_local_candidate_inner(candidate)
    }

    /// Adiciona candidate server-reflexive: `addr` é o endereço
    /// público descoberto via STUN (ver [`crate::stun`]), `base` é o
    /// endereço local do socket que o descobriu. Devolve a string
    /// SDP `candidate:... typ srflx ...` p/ sinalizar.
    pub fn add_local_srflx(&mut self, addr: SocketAddr, base: SocketAddr) -> Result<String> {
        let candidate = Candidate::server_reflexive(addr, base, "udp").map_err(|e| {
            MediaError::Transport(format!("candidate srflx {addr} base {base}: {e:?}"))
        })?;
        self.add_local_candidate_inner(candidate)
    }

    /// Adiciona candidate relay local (TURN alocado ou sintético do
    /// reflector): `addr` é o endereço relay, `base` o socket local.
    /// Devolve a string SDP p/ sinalizar (no reflector o chamador
    /// sinaliza a forma hostname, não esta).
    pub fn add_local_relay(&mut self, addr: SocketAddr, base: SocketAddr) -> Result<String> {
        let candidate = Candidate::relayed(addr, base, "udp").map_err(|e| {
            MediaError::Transport(format!("candidate relay {addr} base {base}: {e:?}"))
        })?;
        self.add_local_candidate_inner(candidate)
    }

    /// Adiciona candidate remoto sintético do reflector (endereço
    /// TEST-NET-1 mapeado pelo mux; o fio real é o servidor
    /// reflector). Enfileira antes do setup como os demais.
    pub fn add_remote_synthetic_candidate(&mut self, addr: SocketAddr) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        let line = format!(
            "candidate:9 1 udp 16777215 {} {} typ relay raddr {} rport {}",
            addr.ip(),
            addr.port(),
            addr.ip(),
            addr.port()
        );
        let candidate = Candidate::from_sdp_string(&line)
            .map_err(|e| MediaError::Transport(format!("candidate sintético {addr}: {e:?}")))?;
        let normalized = candidate.to_sdp_string();
        if !self
            .remote_candidates
            .iter()
            .any(|c| c.to_sdp_string() == normalized)
        {
            self.remote_candidates.push(candidate.clone());
            if self.remote_setup.is_some() {
                self.rtc.add_remote_candidate(candidate);
            }
        }
        Ok(())
    }

    fn add_local_candidate_inner(&mut self, candidate: Candidate) -> Result<String> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        let sdp = candidate.to_sdp_string();
        if !self
            .local_candidates
            .iter()
            .any(|c| c.to_sdp_string() == sdp)
        {
            self.local_candidates.push(candidate.clone());
            self.rtc.add_local_candidate(candidate);
        }
        Ok(sdp)
    }

    /// Aplica o `initialSetup` do peer: credenciais ICE + fingerprint
    /// remotos, ICE controlling = caller, DTLS active = caller, SCTP
    /// client = caller + datachannel negociado stream 0 (label `""`),
    /// mídia de áudio tx declarada c/ nosso SSRC e candidates remotos
    /// enfileirados aplicados. Idempotente: segunda chamada devolve
    /// `Ok` sem refazer nada (mesmo c/ argumentos diferentes).
    pub fn apply_initial_setup(
        &mut self,
        ufrag: &str,
        pwd: &str,
        fingerprint: &Fingerprint,
        now: Instant,
    ) -> Result<()> {
        let _ = now; // relógio entra via handle_timeout/poll do chamador
        if self.remote_setup.is_some() {
            return Ok(());
        }
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        if ufrag.is_empty() || pwd.is_empty() {
            return Err(MediaError::Transport(
                "initialSetup: ufrag/pwd do peer vazios".into(),
            ));
        }
        // Valida forma/hash do fingerprint antes de tocar no Rtc.
        fingerprint.digest_bytes()?;
        let setup = RemoteSetup {
            ufrag: ufrag.to_string(),
            pwd: pwd.to_string(),
            fingerprint: fingerprint.clone(),
        };
        self.apply_setup_inner(&setup)?;
        self.remote_setup = Some(setup);
        Ok(())
    }

    /// Aplica (ou reaplica, após rebuild) um setup remoto no `Rtc`
    /// atual. Guardas por flag tornam a reaplicação segura.
    fn apply_setup_inner(&mut self, setup: &RemoteSetup) -> Result<()> {
        let need_dtls = !self.dtls_started;
        let need_sctp = !self.sctp_started;
        let need_channel = self.channel_id.is_none();
        let mut created_channel = None;
        let mut dtls_result = Ok(());
        {
            let mut api = self.rtc.direct_api();
            api.set_ice_controlling(self.outgoing);
            api.set_remote_ice_credentials(IceCreds {
                ufrag: setup.ufrag.clone(),
                pass: setup.pwd.clone(),
            });
            api.set_remote_fingerprint(Str0mFingerprint {
                hash_func: setup.fingerprint.hash.clone(),
                bytes: setup.fingerprint.digest_bytes()?,
            });
            if need_dtls {
                dtls_result = api
                    .start_dtls(self.outgoing)
                    .map_err(|e| MediaError::Transport(format!("start_dtls: {e:?}")));
            }
            if dtls_result.is_ok() {
                if need_sctp {
                    api.start_sctp(self.outgoing);
                }
                if need_channel {
                    created_channel = Some(api.create_data_channel(ChannelConfig {
                        label: String::new(),
                        negotiated: Some(DATA_CHANNEL_STREAM),
                        ..ChannelConfig::default()
                    }));
                }
            }
        }
        dtls_result?;
        self.dtls_started = true;
        if need_sctp {
            self.sctp_started = true;
        }
        if let Some(id) = created_channel {
            self.channel_id = Some(id);
        }
        self.ensure_media_tx_rx();
        for candidate in self.remote_candidates.clone() {
            self.rtc.add_remote_candidate(candidate);
        }
        Ok(())
    }

    /// Declara mídia de áudio + stream tx (nosso SSRC) + stream rx
    /// (SSRC do peer, se já conhecido) no `Rtc` atual, uma vez cada.
    fn ensure_media_tx_rx(&mut self) {
        let mid: Mid = AUDIO_MID.into();
        let need_media = !self.media_declared;
        let need_tx = !self.tx_declared;
        let old_peer = self.expected_peer_ssrc;
        let new_peer = self.peer_ssrc;
        // (mid, mídia já declarada, tx declarado, tx querido,
        //  rx esperado, rx querido) por conteúdo de vídeo.
        let contents = [
            (
                VIDEO_MID,
                self.video_media_declared,
                self.video_tx_declared,
                self.local_video_ssrc,
                self.expected_peer_video_ssrc,
                self.peer_video_ssrc,
            ),
            (
                SCREEN_MID,
                self.screen_media_declared,
                self.screen_tx_declared,
                self.local_screen_ssrc,
                self.expected_peer_screen_ssrc,
                self.peer_screen_ssrc,
            ),
        ];
        let mut declared = [false; 2];
        {
            let mut api = self.rtc.direct_api();
            if need_media {
                api.declare_media(mid, MediaKind::Audio);
            }
            if need_tx {
                api.declare_stream_tx(Ssrc::from(self.local_ssrc), None, mid, None);
            }
            if old_peer != new_peer {
                if let Some(old) = old_peer {
                    api.remove_stream_rx(Ssrc::from(old));
                }
                if let Some(peer) = new_peer {
                    api.expect_stream_rx(Ssrc::from(peer), None, mid, None);
                }
            }
            for (index, (mid_name, media_declared, old_tx, new_tx, old_rx, new_rx)) in
                contents.into_iter().enumerate()
            {
                if new_tx.is_none() && new_rx.is_none() {
                    declared[index] = media_declared;
                    continue;
                }
                let video_mid: Mid = mid_name.into();
                if !media_declared {
                    api.declare_media(video_mid, MediaKind::Video);
                }
                declared[index] = true;
                if old_tx != new_tx {
                    if let Some((primary, rtx)) = new_tx {
                        api.declare_stream_tx(
                            Ssrc::from(primary),
                            Some(Ssrc::from(rtx)),
                            video_mid,
                            None,
                        );
                    }
                }
                if old_rx != new_rx {
                    if let Some((old, _)) = old_rx {
                        api.remove_stream_rx(Ssrc::from(old));
                    }
                    if let Some((peer, rtx)) = new_rx {
                        api.expect_stream_rx(
                            Ssrc::from(peer),
                            rtx.map(Ssrc::from),
                            video_mid,
                            None,
                        );
                    }
                }
            }
        }
        self.media_declared = true;
        self.tx_declared = true;
        self.expected_peer_ssrc = new_peer;
        self.video_media_declared = declared[0];
        self.video_tx_declared = self.local_video_ssrc;
        self.expected_peer_video_ssrc = self.peer_video_ssrc;
        self.screen_media_declared = declared[1];
        self.screen_tx_declared = self.local_screen_ssrc;
        self.expected_peer_screen_ssrc = self.peer_screen_ssrc;
    }

    /// Candidate remoto trickle (string SDP, com ou sem prefixo
    /// `candidate:`/`a=`). Candidate inválido devolve erro tipado
    /// (o chamador pula e segue — um candidate TCP estranho não pode
    /// derrubar a chamada). Antes do `initialSetup`, enfileira e
    /// aplica quando ele chegar. Duplicado é `Ok` sem duplicar.
    pub fn add_remote_candidate(&mut self, sdp: &str) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        let trimmed = sdp.trim();
        let trimmed = trimmed.strip_prefix("a=").unwrap_or(trimmed);
        let line = if trimmed.starts_with("candidate:") {
            trimmed.to_string()
        } else {
            format!("candidate:{trimmed}")
        };
        let candidate = Candidate::from_sdp_string(&line)
            .map_err(|e| MediaError::Transport(format!("candidate remoto {sdp:?}: {e:?}")))?;
        let normalized = candidate.to_sdp_string();
        if self
            .remote_candidates
            .iter()
            .any(|c| c.to_sdp_string() == normalized)
        {
            return Ok(());
        }
        self.remote_candidates.push(candidate.clone());
        if self.remote_setup.is_some() {
            self.rtc.add_remote_candidate(candidate);
        }
        Ok(())
    }

    /// Declara o áudio do peer: passa a aceitar RTP de `peer_ssrc` e
    /// pina o PT Opus em `opus_pt` (envio e recepção).
    ///
    /// Se `opus_pt` difere do atual, reconstrói o `Rtc` com a **mesma
    /// identidade** (cert + credenciais ICE + candidates locais) e
    /// reaplica setup remoto/candidates/SCTP/datachannel — a
    /// identidade anunciada continua válida. Chamar antes de
    /// conectar: depois de conectado, o rebuild derruba a associação
    /// ICE/DTLS/SCTP e exige re-handshake que o peer não espera.
    pub fn declare_remote_audio(
        &mut self,
        peer_ssrc: u32,
        opus_pt: u8,
        now: Instant,
    ) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        if peer_ssrc == 0 || peer_ssrc == self.local_ssrc {
            return Err(MediaError::Transport(format!(
                "ssrc do peer inválido: {peer_ssrc}"
            )));
        }
        // PT é 7 bits; 72..=76 conflita com RTCP (RFC 5761).
        if opus_pt > 127 || (72..=76).contains(&opus_pt) {
            return Err(MediaError::Transport(format!(
                "payload type Opus inválido: {opus_pt}"
            )));
        }
        self.peer_ssrc = Some(peer_ssrc);
        if opus_pt != self.codecs.opus_pt {
            let mut codecs = self.codecs.clone();
            codecs.opus_pt = opus_pt;
            self.rebuild_rtc(codecs, now)
        } else {
            self.ensure_media_tx_rx();
            Ok(())
        }
    }

    /// Declara o vídeo do peer: SSRC primário (+RTX) e PTs
    /// negociados no `NegotiateChannels`. PT/ext diferente do atual
    /// reconstrói o `Rtc` com a mesma identidade (chamar antes de
    /// conectar, como [`Self::declare_remote_audio`]).
    pub fn declare_remote_video(
        &mut self,
        peer_ssrc: u32,
        peer_rtx_ssrc: Option<u32>,
        video: VideoPayloadTypes,
        extensions: Vec<(u8, String)>,
        now: Instant,
    ) -> Result<()> {
        self.declare_remote_video_content(false, peer_ssrc, peer_rtx_ssrc, video, extensions, now)
    }

    /// Declara o screencast do peer (segundo conteúdo, SSRC
    /// próprio). Mesmos PTs da câmera no tgcalls; chamar quando a
    /// renegociação trouxer o conteúdo — inclusive no meio da
    /// chamada, desde que os PTs não mudem (PT novo = rebuild, ver
    /// [`Self::declare_remote_video`]).
    pub fn declare_remote_screencast(
        &mut self,
        peer_ssrc: u32,
        peer_rtx_ssrc: Option<u32>,
        video: VideoPayloadTypes,
        extensions: Vec<(u8, String)>,
        now: Instant,
    ) -> Result<()> {
        self.declare_remote_video_content(true, peer_ssrc, peer_rtx_ssrc, video, extensions, now)
    }

    /// Peer desligou o screencast: para de aceitar o SSRC dele.
    pub fn clear_remote_screencast(&mut self) {
        self.peer_screen_ssrc = None;
        self.ensure_media_tx_rx();
    }

    #[allow(clippy::too_many_arguments)]
    fn declare_remote_video_content(
        &mut self,
        screen: bool,
        peer_ssrc: u32,
        peer_rtx_ssrc: Option<u32>,
        video: VideoPayloadTypes,
        extensions: Vec<(u8, String)>,
        now: Instant,
    ) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        if peer_ssrc == 0 {
            return Err(MediaError::Transport("ssrc de vídeo do peer é 0".into()));
        }
        let other = if screen {
            self.peer_video_ssrc
        } else {
            self.peer_screen_ssrc
        };
        if let Some((other_ssrc, other_rtx)) = other {
            if peer_ssrc == other_ssrc
                || peer_rtx_ssrc == Some(other_ssrc)
                || Some(peer_ssrc) == other_rtx
            {
                return Err(MediaError::Transport(
                    "ssrc de screencast do peer colide com o da câmera".into(),
                ));
            }
        }
        if screen {
            self.peer_screen_ssrc = Some((peer_ssrc, peer_rtx_ssrc));
        } else {
            self.peer_video_ssrc = Some((peer_ssrc, peer_rtx_ssrc));
        }
        let mut codecs = self.codecs.clone();
        codecs.video = video;
        for ext in extensions {
            if !codecs.extensions.contains(&ext) {
                codecs.extensions.push(ext);
            }
        }
        if codecs != self.codecs {
            self.rebuild_rtc(codecs, now)
        } else {
            self.ensure_media_tx_rx();
            Ok(())
        }
    }

    /// Pede keyframe (PLI) da câmera do peer.
    pub fn request_video_keyframe(&mut self) {
        self.request_keyframe_of(self.peer_video_ssrc);
    }

    /// Pede keyframe (PLI) do screencast do peer.
    pub fn request_screencast_keyframe(&mut self) {
        self.request_keyframe_of(self.peer_screen_ssrc);
    }

    fn request_keyframe_of(&mut self, peer: Option<(u32, Option<u32>)>) {
        if let Some((ssrc, _)) = peer {
            if let Some(stream) = self.rtc.direct_api().stream_rx(&Ssrc::from(ssrc)) {
                stream.request_keyframe(KeyframeRequestKind::Pli);
            }
        }
    }

    /// Envia pacote RTP da câmera já packetizado (descritor incluído).
    pub fn send_video_rtp(
        &mut self,
        payload_type: u8,
        sequence_number: u64,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
        wallclock: Instant,
    ) -> Result<()> {
        let (primary, _) = self
            .local_video_ssrc
            .ok_or(MediaError::NotReady("ssrc de vídeo local não definido"))?;
        self.send_video_rtp_to(
            primary,
            payload_type,
            sequence_number,
            timestamp,
            marker,
            payload,
            wallclock,
        )
    }

    /// Envia pacote RTP do screencast já packetizado (SSRC próprio).
    pub fn send_screencast_rtp(
        &mut self,
        payload_type: u8,
        sequence_number: u64,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
        wallclock: Instant,
    ) -> Result<()> {
        let (primary, _) = self
            .local_screen_ssrc
            .ok_or(MediaError::NotReady("screencast local não ligado"))?;
        self.send_video_rtp_to(
            primary,
            payload_type,
            sequence_number,
            timestamp,
            marker,
            payload,
            wallclock,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn send_video_rtp_to(
        &mut self,
        primary: u32,
        payload_type: u8,
        sequence_number: u64,
        timestamp: u32,
        marker: bool,
        payload: &[u8],
        wallclock: Instant,
    ) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        if self.remote_setup.is_none() {
            return Err(MediaError::NotReady("initialSetup não aplicado"));
        }
        let write = RtpWrite::new(
            Pt::from(payload_type),
            SeqNo::from(sequence_number),
            timestamp,
            wallclock,
            Arc::<[u8]>::from(payload),
        )
        .marker(marker);
        match self.rtc.direct_api().stream_tx(&Ssrc::from(primary)) {
            Some(stream) => stream.write_rtp(write),
            None => return Err(MediaError::NotReady("stream_tx de vídeo não declarado")),
        }
        Ok(())
    }

    /// Reconstrói o `Rtc` c/ novos codecs mantendo identidade,
    /// candidates e (se já aplicado) o setup remoto inteiro.
    fn rebuild_rtc(&mut self, codecs: CodecConfig, now: Instant) -> Result<()> {
        self.rtc = build_rtc(
            &self.provider,
            &self.cert,
            Some(self.local_creds.clone()),
            &codecs,
            now,
        );
        self.codecs = codecs;
        self.media_declared = false;
        self.tx_declared = false;
        self.expected_peer_ssrc = None;
        self.video_media_declared = false;
        self.video_tx_declared = None;
        self.expected_peer_video_ssrc = None;
        self.screen_media_declared = false;
        self.screen_tx_declared = None;
        self.expected_peer_screen_ssrc = None;
        self.dtls_started = false;
        self.sctp_started = false;
        self.channel_id = None;
        self.data_channel_open = false;
        for candidate in self.local_candidates.clone() {
            self.rtc.add_local_candidate(candidate);
        }
        match self.remote_setup.clone() {
            Some(setup) => self.apply_setup_inner(&setup),
            None => {
                if self.peer_ssrc.is_some()
                    || self.peer_video_ssrc.is_some()
                    || self.local_video_ssrc.is_some()
                    || self.peer_screen_ssrc.is_some()
                    || self.local_screen_ssrc.is_some()
                {
                    self.ensure_media_tx_rx();
                }
                Ok(())
            }
        }
    }

    /// Envia um pacote Opus (20 ms), sem extensão audio-level.
    /// Timestamp RTP avança 960 amostras/pacote; seq/timestamp são
    /// nossos e sobrevivem a um rebuild de PT.
    pub fn send_opus(&mut self, payload: &[u8], wallclock: Instant, marker: bool) -> Result<()> {
        if self.closed {
            return Err(MediaError::NotReady("transporte fechado"));
        }
        if self.remote_setup.is_none() {
            return Err(MediaError::NotReady("initialSetup não aplicado"));
        }
        let write = RtpWrite::new(
            Pt::from(self.codecs.opus_pt),
            SeqNo::from(self.seq),
            self.timestamp,
            wallclock,
            Arc::<[u8]>::from(payload),
        )
        .marker(marker);
        let ssrc = Ssrc::from(self.local_ssrc);
        match self.rtc.direct_api().stream_tx(&ssrc) {
            Some(stream) => stream.write_rtp(write),
            None => return Err(MediaError::NotReady("stream_tx não declarado")),
        }
        self.seq = self.seq.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(crate::FRAME_20MS as u32);
        Ok(())
    }

    /// Envia texto no datachannel (ex.: `MediaState` JSON). Devolve
    /// `Ok(false)` se o canal ainda não abriu ou o buffer SCTP está
    /// cheio — tentar de novo depois; `Ok(true)` = aceito.
    pub fn send_data_text(&mut self, text: &str) -> Result<bool> {
        if self.closed {
            return Ok(false);
        }
        let Some(id) = self.channel_id else {
            return Ok(false);
        };
        match self.rtc.channel(id) {
            Some(mut channel) => channel
                .write(false, text.as_bytes())
                .map_err(|e| MediaError::Transport(format!("datachannel write: {e:?}"))),
            None => Ok(false),
        }
    }

    /// Datagrama UDP recebido no socket local.
    pub fn handle_datagram(
        &mut self,
        now: Instant,
        source: SocketAddr,
        destination: SocketAddr,
        contents: &[u8],
    ) -> Result<()> {
        let receive = Receive::new(Protocol::Udp, source, destination, contents)
            .map_err(|e| MediaError::Transport(format!("datagrama inválido: {e:?}")))?;
        self.rtc
            .handle_input(Input::Receive(now, receive))
            .map_err(|e| MediaError::Transport(format!("handle_input: {e:?}")))
    }

    pub fn handle_timeout(&mut self, now: Instant) -> Result<()> {
        self.rtc
            .handle_input(Input::Timeout(now))
            .map_err(|e| MediaError::Transport(format!("timeout: {e:?}")))
    }

    /// Drena saídas até o próximo timeout; devolve (saídas, timeout).
    pub fn poll(&mut self) -> Result<(Vec<P2pOutput>, Instant)> {
        let mut out = Vec::new();
        loop {
            match self
                .rtc
                .poll_output()
                .map_err(|e| MediaError::Transport(format!("poll_output: {e:?}")))?
            {
                Output::Timeout(at) => {
                    // Disconnect antes de conectar nunca gera Closed
                    // no str0m; sintetiza uma única vez, depois de
                    // drenar os transmits restantes deste poll.
                    if self.closed && !self.closed_emitted {
                        self.closed_emitted = true;
                        out.push(P2pOutput::Closed);
                    }
                    return Ok((out, at));
                }
                Output::Transmit(t) => out.push(P2pOutput::Transmit {
                    source: t.source,
                    destination: t.destination,
                    contents: t.contents.to_vec(),
                }),
                Output::Event(event) => match event {
                    Event::Connected => out.push(P2pOutput::Connected),
                    Event::IceConnectionStateChange(state) => out.push(P2pOutput::IceState(state)),
                    Event::RtpPacket(packet) => {
                        let header = &packet.header;
                        let pt = *header.payload_type;
                        if pt == self.codecs.opus_pt {
                            if let (Some(level), Some(voice)) =
                                (header.ext_vals.audio_level, header.ext_vals.voice_activity)
                            {
                                out.push(P2pOutput::AudioLevel {
                                    ssrc: *header.ssrc,
                                    level_dbov_neg: level,
                                    voice,
                                });
                            }
                            out.push(P2pOutput::Rtp(RtpAudioPacket {
                                ssrc: *header.ssrc,
                                payload_type: pt,
                                sequence_number: header.sequence_number,
                                timestamp: header.timestamp,
                                marker: header.marker,
                                payload: packet.payload.to_vec(),
                            }));
                        } else {
                            out.push(P2pOutput::RtpVideo(VideoRtpPacket {
                                ssrc: *header.ssrc,
                                payload_type: pt,
                                sequence_number: header.sequence_number,
                                timestamp: header.timestamp,
                                marker: header.marker,
                                payload: packet.payload.to_vec(),
                            }));
                        }
                    }
                    Event::KeyframeRequest(req) => {
                        if &*req.mid == VIDEO_MID {
                            out.push(P2pOutput::KeyframeRequest);
                        } else if &*req.mid == SCREEN_MID {
                            out.push(P2pOutput::ScreenKeyframeRequest);
                        }
                    }
                    Event::ChannelOpen(id, _label) => {
                        self.channel_id = Some(id);
                        if !self.data_channel_open {
                            self.data_channel_open = true;
                            out.push(P2pOutput::DataChannelOpen);
                        }
                    }
                    Event::ChannelData(data) => {
                        // Só texto tem variante de saída; binário que
                        // não é UTF-8 é descartado (tgcalls manda JSON).
                        if let Ok(text) = String::from_utf8(data.data) {
                            out.push(P2pOutput::DataChannelText(text));
                        }
                    }
                    Event::ChannelClose(id) => {
                        if self.channel_id == Some(id) {
                            self.data_channel_open = false;
                        }
                    }
                    Event::Closed => {
                        self.data_channel_open = false;
                        self.closed = true;
                        if !self.closed_emitted {
                            self.closed_emitted = true;
                            out.push(P2pOutput::Closed);
                        }
                    }
                    _ => {}
                },
            }
        }
    }

    /// Encerra o transporte (terminal). O próximo `poll()` drena os
    /// transmits restantes e emite [`P2pOutput::Closed`] uma vez;
    /// depois disso, envios são recusados.
    pub fn disconnect(&mut self) {
        if !self.closed {
            self.closed = true;
            self.rtc.disconnect();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)
    }

    /// Bombeia datagramas entre os dois peers avançando o relógio
    /// simulado até `done` ou estourar o prazo. Sem socket real.
    fn pump(
        a: &mut P2pTransport,
        b: &mut P2pTransport,
        start: Instant,
        mut done: impl FnMut(&[P2pOutput], &[P2pOutput]) -> bool,
    ) -> (Vec<P2pOutput>, Vec<P2pOutput>) {
        let mut now = start;
        let deadline = start + Duration::from_secs(30);
        let (mut seen_a, mut seen_b) = (Vec::new(), Vec::new());
        loop {
            let (out_a, timeout_a) = a.poll().unwrap();
            let (out_b, timeout_b) = b.poll().unwrap();
            let mut next = timeout_a.min(timeout_b);
            for output in out_a {
                match output {
                    P2pOutput::Transmit {
                        source,
                        destination,
                        contents,
                    } => {
                        b.handle_datagram(now, source, destination, &contents)
                            .unwrap();
                    }
                    other => seen_a.push(other),
                }
            }
            for output in out_b {
                match output {
                    P2pOutput::Transmit {
                        source,
                        destination,
                        contents,
                    } => {
                        a.handle_datagram(now, source, destination, &contents)
                            .unwrap();
                    }
                    other => seen_b.push(other),
                }
            }
            if done(&seen_a, &seen_b) || now > deadline {
                return (seen_a, seen_b);
            }
            if next <= now {
                next = now + Duration::from_millis(1);
            }
            // Avanço limitado: pular direto p/ um timeout distante
            // (consent/keepalive) estourava o prazo simulado antes
            // do DTLS/pacer andar — flake de 0 pacotes.
            if next > now + Duration::from_millis(10) {
                next = now + Duration::from_millis(10);
            }
            now = next;
            a.handle_timeout(now).unwrap();
            b.handle_timeout(now).unwrap();
        }
    }

    fn has_connected(seen: &[P2pOutput]) -> bool {
        seen.iter().any(|o| matches!(o, P2pOutput::Connected))
    }

    fn has_channel_open(seen: &[P2pOutput]) -> bool {
        seen.iter().any(|o| matches!(o, P2pOutput::DataChannelOpen))
    }

    fn take_rtp(seen: &[P2pOutput]) -> Option<&RtpAudioPacket> {
        seen.iter().find_map(|o| match o {
            P2pOutput::Rtp(p) => Some(p),
            _ => None,
        })
    }

    #[test]
    fn loopback_caller_callee_conecta_opus_e_datachannel() {
        let start = Instant::now();
        let addr_a = addr([10, 0, 0, 1], 41_001);
        let addr_b = addr([10, 0, 0, 2], 41_002);
        let mut alice = P2pTransport::new(true, 111_111, start).unwrap();
        let mut bob = P2pTransport::new(false, 222_222, start).unwrap();

        // Identidade: caller actpass, callee passive.
        let (ufrag_a, pwd_a, fp_a) = alice.local_identity();
        let (ufrag_b, pwd_b, fp_b) = bob.local_identity();
        assert_eq!(fp_a.setup, "actpass");
        assert_eq!(fp_b.setup, "passive");
        assert_eq!(fp_a.hash, "sha-256");
        assert_eq!(fp_a.digest_bytes().unwrap().len(), 32);
        assert!(!ufrag_a.is_empty() && !pwd_a.is_empty());

        // Candidates locais -> SDP p/ sinalizar.
        let cand_a = alice.add_local_candidate(addr_a).unwrap();
        let cand_b = bob.add_local_candidate(addr_b).unwrap();
        assert!(cand_a.starts_with("candidate:"), "{cand_a}");
        assert!(cand_a.contains("10.0.0.1 41001 typ host"), "{cand_a}");
        assert!(cand_b.contains("10.0.0.2 41002 typ host"), "{cand_b}");
        // Repetir não duplica e devolve a mesma string.
        assert_eq!(alice.add_local_candidate(addr_a).unwrap(), cand_a);

        // Candidates remotos ANTES do initialSetup: enfileiram.
        alice.add_remote_candidate(&cand_b).unwrap();
        bob.add_remote_candidate(&cand_a).unwrap();

        // initialSetup cruzado + idempotência.
        alice
            .apply_initial_setup(&ufrag_b, &pwd_b, &fp_b, start)
            .unwrap();
        bob.apply_initial_setup(&ufrag_a, &pwd_a, &fp_a, start)
            .unwrap();
        alice
            .apply_initial_setup(&ufrag_b, &pwd_b, &fp_b, start)
            .unwrap();
        bob.apply_initial_setup("outro", "outra-senha-0123456789", &fp_a, start)
            .unwrap();

        // PT 96 (≠ default 111): rebuild com a MESMA identidade,
        // reaplicando setup/candidates/SCTP/datachannel.
        alice.declare_remote_audio(222_222, 96, start).unwrap();
        bob.declare_remote_audio(111_111, 96, start).unwrap();
        assert_eq!(alice.opus_payload_type(), 96);
        assert_eq!(bob.opus_payload_type(), 96);
        assert_eq!(
            alice.local_identity(),
            (ufrag_a.clone(), pwd_a.clone(), fp_a.clone())
        );
        assert_eq!(bob.local_identity(), (ufrag_b, pwd_b, fp_b));

        // Datachannel ainda não abriu: texto não é aceito (false).
        assert!(!alice.send_data_text("{}").unwrap());

        let (seen_a, seen_b) = pump(&mut alice, &mut bob, start, |sa, sb| {
            has_connected(sa) && has_connected(sb) && has_channel_open(sa) && has_channel_open(sb)
        });
        assert!(has_connected(&seen_a), "Alice não conectou: {seen_a:?}");
        assert!(has_connected(&seen_b), "Bob não conectou: {seen_b:?}");
        assert!(has_channel_open(&seen_a), "canal Alice: {seen_a:?}");
        assert!(has_channel_open(&seen_b), "canal Bob: {seen_b:?}");
        assert!(alice.is_connected() && bob.is_connected());
        assert!(alice.is_data_channel_open() && bob.is_data_channel_open());

        // Opus A -> B: payload idêntico pelo SRTP.
        let mut enc =
            crate::codec::VoiceEncoder::new(crate::codec::EncoderConfig::default()).unwrap();
        let mut pcm = [0.0f32; crate::FRAME_20MS];
        crate::codec::sine_frame(440.0, 0.5, 0, &mut pcm);
        let payload_a = enc.encode_20ms(&pcm).unwrap().to_vec();
        alice.send_opus(&payload_a, Instant::now(), true).unwrap();
        let (_sa, seen_b) = pump(&mut alice, &mut bob, Instant::now(), |_sa, sb| {
            take_rtp(sb).is_some()
        });
        let rtp = take_rtp(&seen_b).expect("Bob não recebeu RTP");
        assert_eq!(rtp.ssrc, 111_111);
        assert_eq!(rtp.payload_type, 96);
        assert_eq!(rtp.payload, payload_a);
        assert!(rtp.marker);

        // Opus B -> A.
        crate::codec::sine_frame(660.0, 0.5, 960, &mut pcm);
        let payload_b = enc.encode_20ms(&pcm).unwrap().to_vec();
        bob.send_opus(&payload_b, Instant::now(), false).unwrap();
        let (seen_a, _sb) = pump(&mut alice, &mut bob, Instant::now(), |sa, _sb| {
            take_rtp(sa).is_some()
        });
        let rtp = take_rtp(&seen_a).expect("Alice não recebeu RTP");
        assert_eq!(rtp.ssrc, 222_222);
        assert_eq!(rtp.payload_type, 96);
        assert_eq!(rtp.payload, payload_b);
        assert!(!rtp.marker);

        // Datachannel texto A -> B (MediaState JSON do tgcalls).
        let media_state = r#"{"@type":"MediaState","isMuted":false,"isVideoEnabled":false,"isScreencastEnabled":false}"#;
        assert!(alice.send_data_text(media_state).unwrap());
        let (_sa, seen_b) = pump(&mut alice, &mut bob, Instant::now(), |_sa, sb| {
            sb.iter()
                .any(|o| matches!(o, P2pOutput::DataChannelText(_)))
        });
        let text = seen_b.iter().find_map(|o| match o {
            P2pOutput::DataChannelText(t) => Some(t.as_str()),
            _ => None,
        });
        assert_eq!(text, Some(media_state));

        // E B -> A.
        assert!(bob
            .send_data_text(r#"{"@type":"MediaState","isMuted":true}"#)
            .unwrap());
        let (seen_a, _sb) = pump(&mut alice, &mut bob, Instant::now(), |sa, _sb| {
            sa.iter()
                .any(|o| matches!(o, P2pOutput::DataChannelText(_)))
        });
        assert!(seen_a.iter().any(|o| matches!(
            o,
            P2pOutput::DataChannelText(t) if t.contains("\"isMuted\":true")
        )));
        println!("loopback p2p: ICE/DTLS/SCTP ok, opus A<->B pt=96, MediaState A<->B");
    }

    #[test]
    fn srflx_sdp_e_candidate_remoto_formatos() {
        let now = Instant::now();
        let mut alice = P2pTransport::new(true, 111_111, now).unwrap();
        let mut bob = P2pTransport::new(false, 222_222, now).unwrap();
        let base = addr([192, 168, 0, 10], 50_000);
        let srflx = addr([203, 0, 113, 7], 60_000);
        let sdp = alice.add_local_srflx(srflx, base).unwrap();
        assert!(sdp.starts_with("candidate:"), "{sdp}");
        assert!(sdp.contains("203.0.113.7 60000 typ srflx"), "{sdp}");
        // O peer aceita a string como veio (enfileira pré-setup),
        // duplicado é Ok, e os formatos sem prefixo / com a= também.
        bob.add_remote_candidate(&sdp).unwrap();
        bob.add_remote_candidate(&sdp).unwrap();
        let sem_prefixo = sdp.strip_prefix("candidate:").unwrap();
        bob.add_remote_candidate(sem_prefixo).unwrap();
        bob.add_remote_candidate(&format!("a={sdp}")).unwrap();
        // Inválido: erro tipado, sem panicar nem envenenar o estado.
        assert!(bob.add_remote_candidate("candidate:lixo").is_err());
        assert!(bob.add_remote_candidate("").is_err());
        assert!(bob.add_remote_candidate(&sdp).is_ok());
    }

    #[test]
    fn declare_antes_do_setup_e_validacoes() {
        let now = Instant::now();
        assert!(P2pTransport::new(true, 0, now).is_err());
        let mut alice = P2pTransport::new(true, 111_111, now).unwrap();
        let identity_before = alice.local_identity();

        // Enviar antes do initialSetup é erro; datachannel é false.
        assert!(alice.send_opus(&[1, 2, 3], now, false).is_err());
        assert!(!alice.send_data_text("{}").unwrap());

        // Validações de declare_remote_audio.
        assert!(alice.declare_remote_audio(0, 111, now).is_err());
        assert!(alice.declare_remote_audio(111_111, 111, now).is_err());
        assert!(alice.declare_remote_audio(222_222, 200, now).is_err());
        assert!(alice.declare_remote_audio(222_222, 74, now).is_err());

        // Declare com PT != default ANTES do setup: rebuild mantém
        // identidade e o PT fica pinado p/ quando o setup chegar.
        alice.declare_remote_audio(222_222, 96, now).unwrap();
        assert_eq!(alice.opus_payload_type(), 96);
        assert_eq!(alice.local_identity(), identity_before);

        // initialSetup inválido é erro tipado e não marca aplicado.
        let (_u, _p, fp) = alice.local_identity();
        assert!(alice.apply_initial_setup("", "pwd", &fp, now).is_err());
        let bad_fp = Fingerprint {
            hash: "sha-256".into(),
            fingerprint: "zz:zz".into(),
            setup: "passive".into(),
        };
        assert!(alice
            .apply_initial_setup("ufrag", "pwd0123456789", &bad_fp, now)
            .is_err());
        // Depois do erro, um setup válido ainda entra.
        let mut bob = P2pTransport::new(false, 222_222, now).unwrap();
        let (ufrag_b, pwd_b, fp_b) = bob.local_identity();
        alice
            .apply_initial_setup(&ufrag_b, &pwd_b, &fp_b, now)
            .unwrap();
        let _ = &mut bob;
    }

    #[test]
    fn disconnect_emite_closed_e_bloqueia_envio() {
        let now = Instant::now();
        let mut alice = P2pTransport::new(true, 111_111, now).unwrap();
        alice.disconnect();
        alice.disconnect(); // repetido não panica
        let mut saw_closed = false;
        for _ in 0..10 {
            let (out, at) = alice.poll().unwrap();
            if out.iter().any(|o| matches!(o, P2pOutput::Closed)) {
                saw_closed = true;
                break;
            }
            alice.handle_timeout(at).unwrap();
        }
        assert!(saw_closed, "poll após disconnect sem Closed");
        // Closed sai uma vez só, mesmo com polls extras.
        let (out, _at) = alice.poll().unwrap();
        assert!(!out.iter().any(|o| matches!(o, P2pOutput::Closed)));
        assert!(alice.send_opus(&[1], now, false).is_err());
        assert!(!alice.send_data_text("{}").unwrap());
        assert!(alice
            .add_local_candidate(addr([10, 0, 0, 1], 41_001))
            .is_err());
        assert!(!alice.is_connected());
    }

    #[test]
    fn alice_bob_video_vp8_so_via_reflector() {
        use crate::reflector::ReflectorEndpoint;
        use crate::relay::{RelayMux, RelayServerConfig};
        use crate::rtp_video::{DepacketizeOutput, VideoDepacketizer, VideoPacketizer};
        use crate::video::{
            TestPatternSource, VideoCodec, VideoDecoder, VideoEncoder, VideoEncoderConfig,
            VideoSource,
        };

        let start = Instant::now();
        let server = addr([91, 108, 56, 10], 598);
        let mut alice_tag = [0u8; 16];
        alice_tag[..12].copy_from_slice(b"chamada12345");
        alice_tag[12..].copy_from_slice(&1111u32.to_le_bytes());
        let mut bob_tag = alice_tag;
        bob_tag[12..].copy_from_slice(&2222u32.to_le_bytes());
        let alice_base = addr([192, 168, 0, 10], 50000);
        let bob_base = addr([192, 168, 0, 11], 50000);
        let mut alice_mux = RelayMux::new(
            vec![RelayServerConfig::Reflector(
                ReflectorEndpoint::new(1, server, &alice_tag, false).unwrap(),
            )],
            alice_base,
        );
        let mut bob_mux = RelayMux::new(
            vec![RelayServerConfig::Reflector(
                ReflectorEndpoint::new(1, server, &bob_tag, false).unwrap(),
            )],
            bob_base,
        );
        let alice_candidate = alice_mux.local_candidates().remove(0);
        let bob_candidate = bob_mux.local_candidates().remove(0);
        // Sinalização: cada um recebe o candidate hostname do outro.
        let bob_synthetic = alice_mux
            .add_remote_reflector_candidate(&bob_candidate.sdp)
            .unwrap();
        let alice_synthetic = bob_mux
            .add_remote_reflector_candidate(&alice_candidate.sdp)
            .unwrap();

        let mut alice = P2pTransport::new(true, 1000, start).unwrap();
        let mut bob = P2pTransport::new(false, 2000, start).unwrap();
        alice.set_local_video_ssrc(1002, 1003);
        bob.set_local_video_ssrc(2002, 2003);
        // Só relay: nenhum candidate host (NAT restritivo simulado).
        alice
            .add_local_relay(alice_candidate.addr, alice_base)
            .unwrap();
        bob.add_local_relay(bob_candidate.addr, bob_base).unwrap();
        alice.add_remote_synthetic_candidate(bob_synthetic).unwrap();
        bob.add_remote_synthetic_candidate(alice_synthetic).unwrap();
        let (a_ufrag, a_pwd, a_fp) = alice.local_identity();
        let (b_ufrag, b_pwd, b_fp) = bob.local_identity();
        alice
            .apply_initial_setup(&b_ufrag, &b_pwd, &b_fp, start)
            .unwrap();
        bob.apply_initial_setup(&a_ufrag, &a_pwd, &a_fp, start)
            .unwrap();
        let extensions = vec![
            (
                2,
                "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time".to_string(),
            ),
            (
                3,
                "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01"
                    .to_string(),
            ),
            (13, "urn:3gpp:video-orientation".to_string()),
        ];
        alice.declare_remote_audio(2000, 111, start).unwrap();
        bob.declare_remote_audio(1000, 111, start).unwrap();
        alice
            .declare_remote_video(
                2002,
                Some(2003),
                VideoPayloadTypes::defaults(),
                extensions.clone(),
                start,
            )
            .unwrap();
        bob.declare_remote_video(
            1002,
            Some(1003),
            VideoPayloadTypes::defaults(),
            extensions,
            start,
        )
        .unwrap();

        // Bombeia via muxes: Transmit -> wrap -> "servidor" -> unwrap
        // do outro mux -> handle_datagram. Nada direto entre peers.
        fn pump_relay(
            alice: &mut P2pTransport,
            bob: &mut P2pTransport,
            alice_mux: &mut RelayMux,
            bob_mux: &mut RelayMux,
            server: SocketAddr,
            start: Instant,
            mut done: impl FnMut(&[P2pOutput], &[P2pOutput]) -> bool,
        ) -> (Vec<P2pOutput>, Vec<P2pOutput>) {
            let mut now = start;
            let deadline = start + Duration::from_secs(30);
            let (mut seen_a, mut seen_b) = (Vec::new(), Vec::new());
            loop {
                let (out_a, timeout_a) = alice.poll().unwrap();
                let (out_b, timeout_b) = bob.poll().unwrap();
                let mut next = timeout_a.min(timeout_b);
                for output in out_a {
                    match output {
                        P2pOutput::Transmit {
                            source,
                            destination,
                            contents,
                        } => {
                            let (_, wire, _) = alice_mux
                                .wrap_transmit(source, destination, &contents, now)
                                .expect("transmit fora do relay");
                            let outcome = bob_mux.handle_datagram(server, &wire, now);
                            let (src, dst, payload) = outcome.media.expect("reflector desembrulha");
                            bob.handle_datagram(now, src, dst, &payload).unwrap();
                        }
                        other => seen_a.push(other),
                    }
                }
                for output in out_b {
                    match output {
                        P2pOutput::Transmit {
                            source,
                            destination,
                            contents,
                        } => {
                            let (_, wire, _) = bob_mux
                                .wrap_transmit(source, destination, &contents, now)
                                .expect("transmit fora do relay");
                            let outcome = alice_mux.handle_datagram(server, &wire, now);
                            let (src, dst, payload) = outcome.media.expect("reflector desembrulha");
                            alice.handle_datagram(now, src, dst, &payload).unwrap();
                        }
                        other => seen_b.push(other),
                    }
                }
                if done(&seen_a, &seen_b) || now > deadline {
                    return (seen_a, seen_b);
                }
                if next <= now {
                    next = now + Duration::from_millis(1);
                }
                now = next;
                alice.handle_timeout(now).unwrap();
                bob.handle_timeout(now).unwrap();
            }
        }

        let (seen_a, seen_b) = pump_relay(
            &mut alice,
            &mut bob,
            &mut alice_mux,
            &mut bob_mux,
            server,
            start,
            |a, b| has_connected(a) && has_connected(b),
        );
        assert!(has_connected(&seen_a), "alice não conectou via reflector");
        assert!(has_connected(&seen_b), "bob não conectou via reflector");

        // Alice envia 15 frames VP8 reais (test pattern 320x240).
        let mut source = TestPatternSource::new(320, 240, 30);
        let mut encoder =
            VideoEncoder::new(VideoEncoderConfig::new(VideoCodec::Vp8, 320, 240)).unwrap();
        let mut packetizer = VideoPacketizer::new(VideoCodec::Vp8, 96, 1000);
        let mut seen_b = Vec::new();
        for i in 0..15u32 {
            let frame = source.next_frame().unwrap().unwrap();
            let encoded = encoder.encode(&frame).unwrap().unwrap();
            let timestamp = i * 3000;
            for packet in packetizer.packetize(&encoded, timestamp).unwrap() {
                alice
                    .send_video_rtp(
                        packet.payload_type,
                        u64::from(packet.sequence_number),
                        packet.timestamp,
                        packet.marker,
                        &packet.payload,
                        start + Duration::from_millis(u64::from(i) * 33),
                    )
                    .unwrap();
                // Poll entre pacotes, como o driver real faz no tick.
                let (_, mut got) = pump_relay(
                    &mut alice,
                    &mut bob,
                    &mut alice_mux,
                    &mut bob_mux,
                    server,
                    start + Duration::from_millis(u64::from(i) * 33),
                    |_, b| b.iter().any(|o| matches!(o, P2pOutput::RtpVideo(_))),
                );
                seen_b.append(&mut got);
            }
        }
        // Bob remonta e decodifica.
        let mut depacketizer = VideoDepacketizer::new(VideoCodec::Vp8);
        let mut decoder = VideoDecoder::new(VideoCodec::Vp8);
        let mut decoded = 0;
        for output in &seen_b {
            if let P2pOutput::RtpVideo(packet) = output {
                assert_eq!(packet.ssrc, 1002);
                if let DepacketizeOutput::Frame(frame) = depacketizer.insert(
                    packet.sequence_number,
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                ) {
                    if decoder.decode(&frame.data, 0).unwrap().is_some() {
                        decoded += 1;
                    }
                }
            }
        }
        assert!(
            decoded >= 10,
            "bob decodificou só {decoded} frames de {} pacotes",
            seen_b
                .iter()
                .filter(|o| matches!(o, P2pOutput::RtpVideo(_)))
                .count()
        );

        // PLI do Bob chega na Alice como KeyframeRequest.
        bob.request_video_keyframe();
        let (seen_a, _) = pump_relay(
            &mut alice,
            &mut bob,
            &mut alice_mux,
            &mut bob_mux,
            server,
            start,
            |a, _| a.iter().any(|o| matches!(o, P2pOutput::KeyframeRequest)),
        );
        assert!(
            seen_a
                .iter()
                .any(|o| matches!(o, P2pOutput::KeyframeRequest)),
            "PLI não chegou"
        );
    }

    #[test]
    fn alice_bob_camera_e_screencast_ssrc_separados_e_pli_da_tela() {
        use crate::envelope::VideoPayloadTypes;
        use crate::screencast::{
            ContentKind, DualVideoRx, DualVideoTx, RxEvent, ScreenEncoderParams, VideoTxStream,
        };
        use crate::video::{TestPatternSource, VideoCodec, VideoSource};

        let start = Instant::now();
        let addr_a = addr([10, 0, 0, 1], 41_011);
        let addr_b = addr([10, 0, 0, 2], 41_012);
        let mut alice = P2pTransport::new(true, 1000, start).unwrap();
        let mut bob = P2pTransport::new(false, 2000, start).unwrap();
        alice.set_local_video_ssrc(1002, 1003);
        bob.set_local_video_ssrc(2002, 2003);
        alice.add_local_candidate(addr_a).unwrap();
        bob.add_local_candidate(addr_b).unwrap();
        bob.add_remote_candidate(&alice.add_local_candidate(addr_a).unwrap())
            .unwrap();
        alice
            .add_remote_candidate(&bob.add_local_candidate(addr_b).unwrap())
            .unwrap();
        let (a_ufrag, a_pwd, a_fp) = alice.local_identity();
        let (b_ufrag, b_pwd, b_fp) = bob.local_identity();
        alice
            .apply_initial_setup(&b_ufrag, &b_pwd, &b_fp, start)
            .unwrap();
        bob.apply_initial_setup(&a_ufrag, &a_pwd, &a_fp, start)
            .unwrap();
        alice.declare_remote_audio(2000, 111, start).unwrap();
        bob.declare_remote_audio(1000, 111, start).unwrap();
        alice
            .declare_remote_video(
                2002,
                Some(2003),
                VideoPayloadTypes::defaults(),
                vec![],
                start,
            )
            .unwrap();
        bob.declare_remote_video(
            1002,
            Some(1003),
            VideoPayloadTypes::defaults(),
            vec![],
            start,
        )
        .unwrap();
        let (seen_a, seen_b) = pump(&mut alice, &mut bob, start, |a, b| {
            has_connected(a) && has_connected(b)
        });
        assert!(has_connected(&seen_a) && has_connected(&seen_b));

        // Screencast liga NO MEIO da chamada (renegociação): SSRC
        // novo nos dois lados, mesmos PTs, sem rebuild.
        alice.set_local_screencast_ssrc(1004, 1005).unwrap();
        assert!(alice.set_local_screencast_ssrc(1002, 1006).is_err());
        bob.declare_remote_screencast(
            1004,
            Some(1005),
            VideoPayloadTypes::defaults(),
            vec![],
            start,
        )
        .unwrap();
        assert_eq!(bob.peer_screen_ssrc(), Some((1004, Some(1005))));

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
        let mut cam_src = TestPatternSource::new(320, 240, 30);
        let mut scr_src = TestPatternSource::new(640, 360, 30);
        let (mut cam_decoded, mut scr_decoded, mut sent) = (0usize, 0usize, 0usize);
        let mut seen_b_all: Vec<P2pOutput> = Vec::new();
        for i in 0..8u32 {
            let wallclock = start + Duration::from_millis(u64::from(i) * 33);
            let cam_frame = cam_src.next_frame().unwrap().unwrap();
            for packet in tx
                .encode(ContentKind::Camera, &cam_frame, i * 3000)
                .unwrap()
            {
                alice
                    .send_video_rtp(
                        packet.payload_type,
                        u64::from(packet.sequence_number),
                        packet.timestamp,
                        packet.marker,
                        &packet.payload,
                        wallclock,
                    )
                    .unwrap();
                sent += 1;
                let (_, mut got) = pump(&mut alice, &mut bob, wallclock, |_, b| {
                    b.iter().any(|o| matches!(o, P2pOutput::RtpVideo(_)))
                });
                seen_b_all.append(&mut got);
            }
            let scr_frame = scr_src.next_frame().unwrap().unwrap();
            for packet in tx
                .encode(ContentKind::Screen, &scr_frame, i * 3000)
                .unwrap()
            {
                alice
                    .send_screencast_rtp(
                        packet.payload_type,
                        u64::from(packet.sequence_number),
                        packet.timestamp,
                        packet.marker,
                        &packet.payload,
                        wallclock,
                    )
                    .unwrap();
                sent += 1;
                let (_, mut got) = pump(&mut alice, &mut bob, wallclock, |_, b| {
                    b.iter().any(|o| matches!(o, P2pOutput::RtpVideo(_)))
                });
                seen_b_all.append(&mut got);
            }
        }
        let (_, mut late) = pump(&mut alice, &mut bob, start, |_, b| {
            b.iter()
                .filter(|o| matches!(o, P2pOutput::RtpVideo(_)))
                .count()
                >= 4
        });
        seen_b_all.append(&mut late);
        let mut now_ms = 0i64;
        for output in &seen_b_all {
            if let P2pOutput::RtpVideo(packet) = output {
                assert!(
                    packet.ssrc == 1002 || packet.ssrc == 1004,
                    "ssrc {}",
                    packet.ssrc
                );
                for event in rx.insert(packet, VideoPayloadTypes::defaults(), now_ms) {
                    match event {
                        RxEvent::Frame {
                            kind: ContentKind::Camera,
                            ..
                        } => cam_decoded += 1,
                        RxEvent::Frame {
                            kind: ContentKind::Screen,
                            ..
                        } => scr_decoded += 1,
                        _ => {}
                    }
                }
                now_ms += 1;
            }
        }
        assert!(
            cam_decoded >= 6,
            "câmera decodificou {cam_decoded} de {sent} pacotes"
        );
        assert!(
            scr_decoded >= 6,
            "tela decodificou {scr_decoded} de {sent} pacotes"
        );

        // PLI da tela chega como ScreenKeyframeRequest, sem PLI de câmera.
        bob.request_screencast_keyframe();
        let (seen_a, _) = pump(
            &mut alice,
            &mut bob,
            start + Duration::from_secs(2),
            |a, _| {
                a.iter()
                    .any(|o| matches!(o, P2pOutput::ScreenKeyframeRequest))
            },
        );
        assert!(
            seen_a
                .iter()
                .any(|o| matches!(o, P2pOutput::ScreenKeyframeRequest)),
            "PLI da tela não chegou: {seen_a:?}"
        );
        assert!(
            !seen_a
                .iter()
                .any(|o| matches!(o, P2pOutput::KeyframeRequest)),
            "PLI da tela vazou p/ câmera"
        );

        // Desligar a tela remove o stream tx; enviar vira erro limpo.
        alice.clear_local_screencast_ssrc();
        assert!(alice
            .send_screencast_rtp(96, 1, 0, true, &[0x90, 0x80], start)
            .is_err());
    }
}

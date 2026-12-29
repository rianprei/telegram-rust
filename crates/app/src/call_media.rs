//! Driver de mídia da group call: thread própria com socket UDP +
//! relógio dirigindo o `telegram-callmedia` (sans-I/O).
//!
//! Fluxo: `start()` cria transporte+socket e devolve o envelope de
//! join (`params_json`/`ssrc`) p/ a UI mandar no
//! `Command::GroupCallJoin`; quando o core entrega a resposta do SFU
//! (`Event::GroupCallConnection`), a UI chama
//! [`MediaCommand::ApplyRemote`] e a thread passa a trocar RTP:
//! captura cpal -> AEC -> Opus -> SRTP e volta por NetEq -> mix ->
//! reprodução. A borda de áudio é a mesma nos dois alvos
//! (desktop cpal, Android AAudio direto via callmedia, sem JNI):
//! sem dispositivo/permissão, silêncio na captura e sink nulo — o
//! transporte conecta igual, só não se ouve/fala, e o erro vai
//! p/ a UI em [`MediaEvent::Device`].
//!
//! Screencast 1:1 ([`MediaCommand::SetScreencast`]): fonte de tela
//! do `telegram-calls` (X11 cru; Wayland/portal atrás de features
//! do crate que o app ainda não liga no Cargo) + encoder VP8/VP9
//! do callmedia com parâmetros de tela, como **segundo conteúdo**
//! de vídeo (SSRC próprio, renegociação `NegotiateChannels`,
//! `send_screencast_rtp`) — câmera e tela simultâneas, dos dois
//! lados (`declare_remote_screencast`, PLI por conteúdo).
//!
//! Candidate local: host com o IP da rota padrão (truque do socket
//! UDP "conectado" sem tráfego). Sem srflx/STUN: atrás de NAT, os
//! checks ICE de saída p/ o SFU público (ice-lite) criam o mapeamento
//! e a resposta volta por ele — é o caminho que o tgcalls também usa
//! como base; NAT simétrico pode precisar de TURN (não no envelope
//! de group call).
//!
//! Chamada 1:1 ([`DirectCallMedia`]): mesma borda de áudio/pipelines,
//! transporte P2P do callmedia e JSON de controle do telegram-calls.
//! A sinalização cifrada é do core: o driver emite
//! [`MediaEvent::Signaling`] (UI -> `Command::CallSignaling`) e
//! recebe [`MediaCommand::ApplySignaling`] (de `Event::CallSignaling`).
//! Candidate srflx via STUN (servidores do `phoneCall` + Google) do
//! mesmo socket; host sozinho não atravessa NAT dos dois lados.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use telegram_callmedia::aec::SonoraAec;
use telegram_callmedia::codec::EncoderConfig;
use telegram_callmedia::envelope::VideoPayloadTypes;
use telegram_callmedia::envelope::{Fingerprint as MediaFingerprint, RemoteParams};
use telegram_callmedia::p2p::{P2pOutput, P2pTransport};
use telegram_callmedia::pcm::{self, NullSink, PcmSink, PcmSource, SampleRing, SilenceSource};
use telegram_callmedia::pipeline::{ReceivePipeline, SendPipeline};
use telegram_callmedia::reflector::ReflectorEndpoint;
use telegram_callmedia::relay::{RelayEvent, RelayMux, RelayServerConfig};
use telegram_callmedia::rtp_video::{
    unwrap_rtx, DepacketizeOutput, VideoDepacketizer, VideoPacketizer, VideoRtpPacket,
};
use telegram_callmedia::stun;
use telegram_callmedia::transport::{GroupCallTransport, TransportConfig, TransportOutput};
use telegram_callmedia::video::{
    TestPatternSource, VideoCodec, VideoDecoder, VideoEncoder, VideoEncoderConfig, VideoFrame,
    VideoSource,
};
use telegram_callmedia::{DEFAULT_OPUS_PT, FRAME_10MS};
use telegram_calls::group::Fingerprint as SigFingerprint;
use telegram_calls::p2p::{ChannelNegotiation, ControlMessage, IceCandidate};
use telegram_calls::screencast::{open_desktop_source, ScreenSource, ScreencastParams};
use telegram_calls::signaling::ClassifiedConnections;

pub enum MediaCommand {
    /// Resposta do SFU chegou: aplicar envelope + SSRCs conhecidos.
    ApplyRemote {
        params_json: String,
        sources: Vec<u32>,
    },
    /// Participantes mudaram: sincronizar SSRCs esperados.
    SyncSources(Vec<u32>),
    /// Vídeo de participantes (group): (SSRC primário, SSRC RTX).
    SyncVideoSources(Vec<(u32, Option<u32>)>),
    /// Ligar/desligar câmera (envio de vídeo + MediaState no 1:1).
    SetCamera(bool),
    /// Ligar/desligar compartilhamento de tela (só 1:1; grupo
    /// responde erro honesto em [`MediaEvent::Device`]).
    SetScreencast(bool),
    /// JSON de controle 1:1 decifrado pelo core (só driver direto).
    ApplySignaling {
        json: String,
    },
    SetMuted(bool),
    Stop,
}

#[derive(Debug)]
pub enum MediaEvent {
    /// ICE+DTLS prontos: mídia fluindo.
    Connected,
    /// Nível de áudio de um participante (quem fala, por SSRC).
    AudioLevel {
        ssrc: u32,
        level_dbov_neg: i8,
        voice: bool,
    },
    /// Nosso nível de captura (indicador de quem fala p/ nós).
    LocalLevel {
        level_dbov_neg: i8,
        voice: bool,
    },
    /// Nível do outro lado 1:1 (RMS do mix recebido).
    RemoteLevel {
        level_dbov_neg: i8,
        voice: bool,
    },
    /// JSON de controle 1:1 p/ o core cifrar e enviar.
    Signaling(String),
    /// Outro lado mutou/desmutou (mediaState, sinalização ou canal
    /// de dados).
    PeerMuted(bool),
    /// Frame de vídeo decodificado de um participante/peer (RGBA).
    VideoFrame {
        ssrc: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// Preview da nossa câmera (RGBA, camada maior).
    LocalVideoFrame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// Outro lado ligou/desligou a câmera (MediaState 1:1).
    PeerVideoState(bool),
    /// Nossa câmera ligou/desligou (confirmação p/ a UI).
    CameraState(bool),
    /// Preview da nossa tela compartilhada (RGBA reduzido).
    LocalScreenFrame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// Outro lado ligou/desligou a tela (MediaState 1:1).
    PeerScreencastState(bool),
    /// SSRC do conteúdo de tela do peer (p/ rotular o tile certo
    /// quando câmera e tela vêm juntas).
    PeerScreenSsrc(u32),
    /// Nossa tela ligou/desligou (confirmação p/ a UI).
    ScreencastState(bool),
    /// Sem microfone/alto-falante utilizável (segue sem áudio local).
    Device(String),
    Error(String),
    Closed,
}

pub struct CallMedia {
    commands: Sender<MediaCommand>,
    pub events: Receiver<MediaEvent>,
    /// SSRC anunciado no join.
    pub ssrc: u32,
    /// Envelope JSON de join p/ `Command::GroupCallJoin`.
    pub params_json: String,
}

impl CallMedia {
    pub fn start(muted: bool) -> Result<Self, String> {
        let ssrc = random_ssrc();
        // Vídeo anunciado já no join (2 camadas simulcast): ligar a
        // câmera depois não exige rejoin. O core deve mandar
        // `video_stopped: false` no joinGroupCall.
        let video_ssrc_base = random_ssrc();
        let mut transport = GroupCallTransport::new(
            TransportConfig::new(ssrc).with_video(video_ssrc_base, 2),
            Instant::now(),
        )
        .map_err(|e| e.to_string())?;
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|e| format!("socket UDP da chamada: {e}"))?;
        let local_port = socket
            .local_addr()
            .map_err(|e| format!("socket UDP da chamada: {e}"))?
            .port();
        let local_addr = SocketAddr::new(local_ip(), local_port);
        transport
            .add_local_candidate(local_addr)
            .map_err(|e| e.to_string())?;
        let params_json = transport
            .local_join()
            .to_json()
            .map_err(|e| e.to_string())?;

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<MediaCommand>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<MediaEvent>();
        std::thread::Builder::new()
            .name("telegram-call-media".into())
            .spawn(move || run(transport, socket, local_addr, muted, cmd_rx, evt_tx))
            .map_err(|e| format!("thread de mídia: {e}"))?;
        Ok(Self {
            commands: cmd_tx,
            events: evt_rx,
            ssrc,
            params_json,
        })
    }

    pub fn send(&self, command: MediaCommand) {
        let _ = self.commands.send(command);
    }

    pub fn stop(&self) {
        self.send(MediaCommand::Stop);
    }
}

impl Drop for CallMedia {
    fn drop(&mut self) {
        self.stop();
    }
}

fn random_ssrc() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9);
    let mixed = nanos ^ (u64::from(std::process::id()) << 32) ^ (nanos >> 32);
    let ssrc = mixed as u32;
    if ssrc == 0 {
        1
    } else {
        ssrc
    }
}

/// IP da interface da rota padrão, sem enviar pacote nenhum.
/// `TELEGRAM_RUST_CALL_IP` força o IP do candidate host (debug e
/// teste loopback Alice/Bob na mesma máquina).
fn local_ip() -> IpAddr {
    if let Ok(forced) = std::env::var("TELEGRAM_RUST_CALL_IP") {
        if let Ok(ip) = forced.parse::<IpAddr>() {
            return ip;
        }
    }
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0));
    if let Ok(probe) = probe {
        if probe.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).is_ok() {
            if let Ok(addr) = probe.local_addr() {
                return addr.ip();
            }
        }
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// Fonte de captura: ring do device ou silêncio.
enum Capture {
    Ring(SampleRing),
    Silence(SilenceSource),
}

impl PcmSource for Capture {
    fn read(&mut self, out: &mut [f32]) -> usize {
        match self {
            Capture::Ring(ring) => ring.read(out),
            Capture::Silence(silence) => silence.read(out),
        }
    }
}

/// Sink de reprodução: ring do device ou nulo.
enum Playback {
    Ring(SampleRing),
    Null(NullSink),
}

impl PcmSink for Playback {
    fn write(&mut self, samples: &[f32]) {
        match self {
            Playback::Ring(ring) => ring.write(samples),
            Playback::Null(null) => null.write(samples),
        }
    }
}

/// Streams do SO vivos enquanto a thread roda (desktop cpal /
/// Android AAudio, mesma API do callmedia).
type AudioStreams = (
    Option<telegram_callmedia::audio_cpal::CpalCapture>,
    Option<telegram_callmedia::audio_cpal::CpalPlayback>,
);

struct AudioEdge {
    capture: Capture,
    playback: Playback,
    _streams: AudioStreams,
}

/// Ponteiros da Activity Android p/ o hook de permissão JNI.
/// Guardados como `usize` (o `android_main` registra antes de o
/// runner tomar o `AndroidApp`); só o hook lê.
#[cfg(target_os = "android")]
static ANDROID_JNI_PTRS: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();

/// Registra JavaVM/Activity p/ pedir `RECORD_AUDIO` via JNI quando
/// a dependência `jni` entrar no app. Chamado no `android_main`.
#[cfg(target_os = "android")]
pub fn register_android_jni(vm: *mut std::ffi::c_void, activity: *mut std::ffi::c_void) {
    let _ = ANDROID_JNI_PTRS.set((vm as usize, activity as usize));
}

/// Estado da permissão de microfone antes da captura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordAudioPermission {
    /// Desktop: sem permissão runtime (device decide).
    NotApplicable,
    /// Android sem JNI nesta build: não dá p/ pedir nem conferir;
    /// sem concessão prévia o AAudio entrega silêncio.
    UnknownNoJni,
}

/// Hook de permissão `RECORD_AUDIO` (Android): o app ainda não tem
/// a crate `jni` como dependência direta (e o Cargo está fora do
/// escopo desta frente), então o pedido runtime não sai daqui —
/// hook exato: dep `jni = "0.22"` no app Android e, com os
/// ponteiros de [`register_android_jni`], na thread principal
/// Java: `checkSelfPermission("android.permission.RECORD_AUDIO")`
/// e, se negado, `requestPermissions(arrayOf(RECORD_AUDIO), code)`
/// na Activity, reabrindo a captura no resultado. Até lá devolve
/// `UnknownNoJni` e a UI avisa p/ conceder nas configurações —
/// nunca finge permissão concedida.
pub fn request_record_audio_permission() -> RecordAudioPermission {
    #[cfg(target_os = "android")]
    {
        let _registered = ANDROID_JNI_PTRS.get().is_some();
        RecordAudioPermission::UnknownNoJni
    }
    #[cfg(not(target_os = "android"))]
    {
        RecordAudioPermission::NotApplicable
    }
}

/// Borda de áudio do SO, igual nos dois alvos. Sem dispositivo:
/// silêncio na captura e sink nulo, erro p/ a UI. Reprodução de
/// chamada pede roteamento de voz (AAudio; desktop ignora).
fn open_audio(events: &Sender<MediaEvent>) -> AudioEdge {
    if request_record_audio_permission() == RecordAudioPermission::UnknownNoJni {
        let _ = events.send(MediaEvent::Device(
            "microfone: conceda RECORD_AUDIO nas configurações do app \
             (permissão ainda não concedida)"
                .into(),
        ));
    }
    let (capture, capture_stream) = match telegram_callmedia::audio_cpal::start_voice_capture() {
        Ok(capture) => {
            let ring = capture.ring.clone_handle();
            (Capture::Ring(ring), Some(capture))
        }
        Err(e) => {
            let _ = events.send(MediaEvent::Device(format!("microfone: {e}")));
            (Capture::Silence(SilenceSource), None)
        }
    };
    let (playback, playback_stream) = match telegram_callmedia::audio_cpal::start_playback_kind(
        telegram_callmedia::audio_cpal::PlaybackKind::VoiceCommunication,
    ) {
        Ok(playback) => {
            let ring = playback.ring.clone_handle();
            (Playback::Ring(ring), Some(playback))
        }
        Err(e) => {
            let _ = events.send(MediaEvent::Device(format!("alto-falante: {e}")));
            (Playback::Null(NullSink), None)
        }
    };
    AudioEdge {
        capture,
        playback,
        _streams: (capture_stream, playback_stream),
    }
}

// ---------------------------------------------------------------------
// Vídeo: envio (captura -> encode -> packetize) e recepção por SSRC
// ---------------------------------------------------------------------

struct VideoLayer {
    width: u32,
    height: u32,
    encoder: VideoEncoder,
    packetizer: VideoPacketizer,
}

/// Envio de vídeo: fonte (câmera V4L2 ou test pattern) + 1 camada
/// (1:1, 640×360) ou 2 camadas simulcast (group: 320×180 + 640×360,
/// camada 0 = menor). Codec/PT seguem o negociado (VP8 primário).
struct VideoSender {
    source: Option<Box<dyn VideoSource>>,
    layers: Vec<VideoLayer>,
    codec: VideoCodec,
    payload_type: u8,
    camera_on: bool,
    frame_no: u32,
}

impl VideoSender {
    fn new(layer_sizes: &[(u32, u32)]) -> Self {
        let codec = VideoCodec::Vp8;
        let payload_type = 96;
        let layers = layer_sizes
            .iter()
            .filter_map(|(width, height)| {
                let encoder =
                    VideoEncoder::new(VideoEncoderConfig::new(codec, *width, *height)).ok()?;
                Some(VideoLayer {
                    width: *width,
                    height: *height,
                    encoder,
                    packetizer: VideoPacketizer::new(codec, payload_type, random_ssrc() as u16),
                })
            })
            .collect();
        Self {
            source: None,
            layers,
            codec,
            payload_type,
            camera_on: false,
            frame_no: 0,
        }
    }

    /// Codec/PT negociados mudaram: recria encoders/packetizers.
    fn set_codec(&mut self, codec: VideoCodec, payload_type: u8) {
        if codec == self.codec && payload_type == self.payload_type {
            return;
        }
        self.codec = codec;
        self.payload_type = payload_type;
        for layer in &mut self.layers {
            if let Ok(encoder) =
                VideoEncoder::new(VideoEncoderConfig::new(codec, layer.width, layer.height))
            {
                layer.encoder = encoder;
            }
            layer.packetizer = VideoPacketizer::new(codec, payload_type, random_ssrc() as u16);
        }
    }

    fn set_camera(&mut self, on: bool, events: &Sender<MediaEvent>) {
        self.camera_on = on;
        if on && self.source.is_none() {
            match telegram_callmedia::open_camera_source() {
                Ok(source) => self.source = Some(source),
                Err(e) => {
                    let _ = events.send(MediaEvent::Device(format!(
                        "câmera: {e}; usando imagem de teste"
                    )));
                    self.source = Some(Box::new(TestPatternSource::new(640, 360, 30)));
                }
            }
            self.request_keyframe();
        }
        let _ = events.send(MediaEvent::CameraState(on));
    }

    fn request_keyframe(&mut self) {
        for layer in &mut self.layers {
            layer.encoder.request_keyframe();
        }
    }

    /// Um tick de vídeo (30 fps): devolve (camada, pacote) p/ enviar
    /// e emite o preview local. Vazio com câmera desligada.
    fn tick(&mut self, events: &Sender<MediaEvent>) -> Vec<(usize, VideoRtpPacket)> {
        if !self.camera_on {
            return Vec::new();
        }
        let Some(source) = &mut self.source else {
            return Vec::new();
        };
        let frame = match source.next_frame() {
            Ok(Some(frame)) => frame,
            _ => return Vec::new(),
        };
        self.frame_no = self.frame_no.wrapping_add(1);
        let rtp_timestamp = self.frame_no.wrapping_mul(3000);
        // Preview da camada maior (última).
        if let Some(layer) = self.layers.last() {
            if let Ok(preview) = frame.scaled(layer.width, layer.height) {
                let _ = events.send(MediaEvent::LocalVideoFrame {
                    width: preview.width,
                    height: preview.height,
                    rgba: preview.to_rgba(),
                });
            }
        }
        let mut out = Vec::new();
        for (index, layer) in self.layers.iter_mut().enumerate() {
            let scaled = match frame.scaled(layer.width, layer.height) {
                Ok(scaled) => scaled,
                Err(_) => continue,
            };
            if let Ok(Some(encoded)) = layer.encoder.encode(&scaled) {
                if let Ok(packets) = layer.packetizer.packetize(&encoded, rtp_timestamp) {
                    out.extend(packets.into_iter().map(|packet| (index, packet)));
                }
            }
        }
        out
    }
}

/// Envio de tela: fonte do `telegram-calls` (X11 cru nesta build;
/// Wayland wlr/portal PipeWire atrás das features
/// `screencast-wayland`/`screencast-portal` do crate, que o Cargo
/// do app ainda não liga) + encoder/packetizer do callmedia.
/// Teto 1280×720@15: VP8 puro em 1080p30 bloquearia a thread de
/// mídia (áudio junto); texto segue legível e o bitrate vem dos
/// parâmetros de tela do crate de chamadas.
struct ScreencastSender {
    source: Option<Box<dyn ScreenSource>>,
    encoder: Option<VideoEncoder>,
    packetizer: VideoPacketizer,
    codec: VideoCodec,
    payload_type: u8,
    params: ScreencastParams,
    size: (u32, u32),
    on: bool,
    frame_no: u32,
}

impl ScreencastSender {
    fn new() -> Self {
        let params = ScreencastParams {
            max_width: 1280,
            max_height: 720,
            fps: 15,
            ..ScreencastParams::default()
        };
        Self {
            source: None,
            encoder: None,
            packetizer: VideoPacketizer::new(VideoCodec::Vp8, 96, random_ssrc() as u16),
            codec: VideoCodec::Vp8,
            payload_type: 96,
            params,
            size: (0, 0),
            on: false,
            frame_no: 0,
        }
    }

    fn set_codec(&mut self, codec: VideoCodec, payload_type: u8) {
        if codec == self.codec && payload_type == self.payload_type {
            return;
        }
        self.codec = codec;
        self.payload_type = payload_type;
        self.packetizer = VideoPacketizer::new(codec, payload_type, random_ssrc() as u16);
        self.encoder = None;
        if self.on {
            self.build_encoder();
        }
    }

    fn build_encoder(&mut self) {
        let (width, height) = self.size;
        if width == 0 || height == 0 {
            self.encoder = None;
            return;
        }
        let mut config = VideoEncoderConfig::new(self.codec, width, height);
        config.fps = self.params.fps;
        config.bitrate_bps = ScreencastParams::for_size(width, height).bitrate_bps;
        config.keyframe_interval = self.params.fps * 5;
        self.encoder = VideoEncoder::new(config).ok();
        if let Some(encoder) = &mut self.encoder {
            encoder.request_keyframe();
        }
    }

    fn request_keyframe(&mut self) {
        if let Some(encoder) = &mut self.encoder {
            encoder.request_keyframe();
        }
    }

    /// Liga/desliga a captura. Falha ao abrir a fonte = desligado
    /// com erro p/ a UI (nunca finge compartilhando).
    fn set_on(&mut self, on: bool, events: &Sender<MediaEvent>) {
        if on && !self.on {
            match open_desktop_source() {
                Ok(source) => {
                    let (width, height) = source.dimensions();
                    // Dimensões pares dentro do teto, aspecto mantido.
                    let scale = (f64::from(self.params.max_width) / f64::from(width.max(1)))
                        .min(f64::from(self.params.max_height) / f64::from(height.max(1)))
                        .min(1.0);
                    let scaled_w = (((f64::from(width) * scale) as u32) & !1).max(2);
                    let scaled_h = (((f64::from(height) * scale) as u32) & !1).max(2);
                    self.size = (scaled_w, scaled_h);
                    self.source = Some(source);
                    self.build_encoder();
                    if self.encoder.is_none() {
                        let _ = events.send(MediaEvent::Device(
                            "tela: encoder de vídeo não abriu p/ o tamanho da tela".into(),
                        ));
                        self.source = None;
                        let _ = events.send(MediaEvent::ScreencastState(false));
                        return;
                    }
                    self.on = true;
                }
                Err(e) => {
                    let _ = events.send(MediaEvent::Device(format!(
                        "tela: {e} (Wayland/portal exigem as features screencast-* do telegram-calls no Cargo do app)"
                    )));
                    let _ = events.send(MediaEvent::ScreencastState(false));
                    return;
                }
            }
        } else if !on {
            self.on = false;
            self.source = None;
            self.encoder = None;
        }
        let _ = events.send(MediaEvent::ScreencastState(self.on));
    }

    /// Um tick de tela (15 fps): captura, reduz, codifica e
    /// packetiza; preview reduzido vai p/ a UI. Erro de fonte
    /// desliga com aviso (janela fechou, portal revogou…).
    fn tick(&mut self, events: &Sender<MediaEvent>) -> Vec<VideoRtpPacket> {
        if !self.on {
            return Vec::new();
        }
        // Captura com borrow curto: erro/fim desliga sem conflito.
        let captured = match self.source.as_mut() {
            Some(source) => source.next_frame(),
            None => return Vec::new(),
        };
        let frame = match captured {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                self.set_on(false, events);
                return Vec::new();
            }
            Err(e) => {
                let _ = events.send(MediaEvent::Device(format!("tela: captura falhou ({e})")));
                self.set_on(false, events);
                return Vec::new();
            }
        };
        let scaled = frame.scaled_to_fit(self.params.max_width, self.params.max_height);
        if (scaled.width, scaled.height) != self.size {
            self.size = (scaled.width, scaled.height);
            self.build_encoder();
        }
        // Preview p/ a UI (reduzido, RGBA).
        let preview = scaled.scaled_to_fit(640, 360);
        let _ = events.send(MediaEvent::LocalScreenFrame {
            width: preview.width,
            height: preview.height,
            rgba: preview.to_rgba(),
        });
        self.frame_no = self.frame_no.wrapping_add(1);
        let rtp_timestamp = self.frame_no.wrapping_mul(90_000 / self.params.fps.max(1));
        let Ok(video_frame) = VideoFrame::from_i420(
            scaled.width,
            scaled.height,
            scaled.to_i420(),
            i64::from(self.frame_no) * 1_000_000 / i64::from(self.params.fps.max(1)),
        ) else {
            return Vec::new();
        };
        let encoded = match self.encoder.as_mut() {
            Some(encoder) => encoder.encode(&video_frame).ok().flatten(),
            None => None,
        };
        match encoded {
            Some(encoded) => self
                .packetizer
                .packetize(&encoded, rtp_timestamp)
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

/// Recepção de vídeo por SSRC: depacketizer + decoder + PLI em perda.
struct VideoReceiver {
    codec: VideoCodec,
    depacketizer: VideoDepacketizer,
    decoder: VideoDecoder,
    last_pli: Option<Instant>,
}

impl VideoReceiver {
    fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            depacketizer: VideoDepacketizer::new(codec),
            decoder: VideoDecoder::new(codec),
            last_pli: None,
        }
    }
}

/// Processa um pacote RTP de vídeo; devolve `true` se deve pedir
/// PLI (perda ou início sem keyframe, no máximo 1×/s por SSRC).
fn receive_video_packet(
    receivers: &mut std::collections::HashMap<u32, VideoReceiver>,
    packet: &VideoRtpPacket,
    pts: VideoPayloadTypes,
    events: &Sender<MediaEvent>,
) -> bool {
    let Some((codec, is_rtx)) = pts.codec_for_pt(packet.payload_type) else {
        return false;
    };
    // RTX: desembrulha p/ o seq/payload primários; o SSRC que vale
    // p/ a UI é o primário (o do pacote RTX é o par FID).
    let (seq, payload): (u16, &[u8]) = if is_rtx {
        match unwrap_rtx(&packet.payload) {
            Some((seq, payload)) => (seq, payload),
            None => return false,
        }
    } else {
        (packet.sequence_number, &packet.payload)
    };
    let receiver = receivers
        .entry(packet.ssrc)
        .or_insert_with(|| VideoReceiver::new(codec));
    if receiver.codec != codec {
        *receiver = VideoReceiver::new(codec);
    }
    match receiver
        .depacketizer
        .insert(seq, packet.timestamp, packet.marker, payload)
    {
        DepacketizeOutput::Frame(frame) => {
            if let Ok(Some(decoded)) = receiver.decoder.decode(&frame.data, 0) {
                let _ = events.send(MediaEvent::VideoFrame {
                    ssrc: packet.ssrc,
                    width: decoded.width,
                    height: decoded.height,
                    rgba: decoded.to_rgba(),
                });
            }
            false
        }
        DepacketizeOutput::Loss => {
            receiver.decoder.reset();
            let now = Instant::now();
            let due = receiver
                .last_pli
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1));
            if due {
                receiver.last_pli = Some(now);
            }
            due
        }
        _ => false,
    }
}

fn run(
    mut transport: GroupCallTransport,
    socket: UdpSocket,
    local_addr: SocketAddr,
    muted: bool,
    commands: Receiver<MediaCommand>,
    events: Sender<MediaEvent>,
) {
    let mut audio = open_audio(&events);
    let mut send_pipeline =
        match SendPipeline::new(audio.capture, SonoraAec::new(), EncoderConfig::default()) {
            Ok(pipeline) => pipeline,
            Err(e) => {
                let _ = events.send(MediaEvent::Error(format!("pipeline de envio: {e}")));
                return;
            }
        };
    send_pipeline.set_muted(muted);
    let mut receive_pipeline = ReceivePipeline::new(transport.opus_payload_type());
    let mut expected_sources: Vec<u32> = Vec::new();
    let mut expected_video_sources: Vec<(u32, Option<u32>)> = Vec::new();
    let mut video_sender = VideoSender::new(&[(320, 180), (640, 360)]);
    let mut video_receivers: std::collections::HashMap<u32, VideoReceiver> =
        std::collections::HashMap::new();
    let mut connected = false;
    let started = Instant::now();
    let mut next_send = Instant::now();
    let mut next_video = Instant::now();
    let mut next_receive = Instant::now();
    let mut next_timeout = Instant::now();
    let mut error_reported = false;
    let _ = socket.set_read_timeout(Some(Duration::from_millis(1)));
    let mut buf = [0u8; 2048];

    'outer: loop {
        // Comandos da UI.
        loop {
            match commands.try_recv() {
                Ok(MediaCommand::ApplyRemote {
                    params_json,
                    sources,
                }) => {
                    let applied = RemoteParams::parse(&params_json).and_then(|remote| {
                        transport.apply_remote(remote, &sources, Instant::now())
                    });
                    match applied {
                        Ok(()) => {
                            receive_pipeline.set_payload_type(transport.opus_payload_type());
                            let pts = transport.video_payload_types();
                            if let Some(codec) = pts.preferred() {
                                if let Some(pt) = pts.pt_for(codec) {
                                    video_sender.set_codec(codec, pt);
                                }
                            }
                            expected_sources = sources;
                        }
                        Err(e) => {
                            let _ = events.send(MediaEvent::Error(format!("envelope do SFU: {e}")));
                        }
                    }
                }
                Ok(MediaCommand::SyncSources(sources)) => {
                    for source in &sources {
                        if !expected_sources.contains(source) {
                            transport.expect_remote_ssrc(*source);
                        }
                    }
                    for source in &expected_sources {
                        if !sources.contains(source) {
                            transport.remove_remote_ssrc(*source);
                            receive_pipeline.remove_participant(*source);
                        }
                    }
                    expected_sources = sources;
                }
                // Sinalização JSON é só do driver 1:1.
                Ok(MediaCommand::ApplySignaling { .. }) => {}
                Ok(MediaCommand::SyncVideoSources(sources)) => {
                    for (ssrc, rtx) in &sources {
                        if !expected_video_sources.iter().any(|(s, _)| s == ssrc) {
                            transport.expect_remote_video_ssrc(*ssrc, *rtx);
                        }
                    }
                    for (ssrc, _) in &expected_video_sources {
                        if !sources.iter().any(|(s, _)| s == ssrc) {
                            transport.remove_remote_video_ssrc(*ssrc);
                            video_receivers.remove(ssrc);
                        }
                    }
                    expected_video_sources = sources;
                }
                Ok(MediaCommand::SetCamera(on)) => video_sender.set_camera(on, &events),
                Ok(MediaCommand::SetScreencast(_)) => {
                    // Group call: screencast é endpoint próprio no
                    // SFU (join separado), ainda não exposto pelo
                    // transporte de grupo — erro honesto, sem fingir.
                    let _ = events.send(MediaEvent::Device(
                        "Compartilhar tela em chamada de grupo não está disponível".into(),
                    ));
                    let _ = events.send(MediaEvent::ScreencastState(false));
                }
                Ok(MediaCommand::SetMuted(muted)) => send_pipeline.set_muted(muted),
                Ok(MediaCommand::Stop) => {
                    transport.disconnect();
                    break 'outer;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    transport.disconnect();
                    break 'outer;
                }
            }
        }

        let now = Instant::now();
        if now >= next_timeout {
            if let Err(e) = transport.handle_timeout(now) {
                if !error_reported {
                    error_reported = true;
                    let _ = events.send(MediaEvent::Error(format!("transporte: {e}")));
                }
            }
        }
        // Saídas do transporte: datagramas, eventos, RTP recebido.
        match transport.poll() {
            Ok((outputs, timeout)) => {
                next_timeout = timeout;
                for output in outputs {
                    match output {
                        TransportOutput::Transmit {
                            destination,
                            contents,
                            ..
                        } => {
                            let _ = socket.send_to(&contents, destination);
                        }
                        TransportOutput::Connected => {
                            connected = true;
                            next_send = Instant::now();
                            let _ = events.send(MediaEvent::Connected);
                        }
                        TransportOutput::Rtp(packet) => {
                            let receive_us = started.elapsed().as_micros() as i64;
                            let _ = receive_pipeline.insert(&packet, receive_us);
                        }
                        TransportOutput::AudioLevel {
                            ssrc,
                            level_dbov_neg,
                            voice,
                        } => {
                            let _ = events.send(MediaEvent::AudioLevel {
                                ssrc,
                                level_dbov_neg,
                                voice,
                            });
                        }
                        TransportOutput::RtpVideo(packet) => {
                            let pts = transport.video_payload_types();
                            if receive_video_packet(&mut video_receivers, &packet, pts, &events) {
                                transport.request_video_keyframe(packet.ssrc);
                            }
                        }
                        TransportOutput::KeyframeRequest => {
                            video_sender.request_keyframe();
                        }
                        // Grupo não compartilha tela (endpoint SFU
                        // próprio seria necessário): nada a fazer.
                        TransportOutput::ScreenKeyframeRequest => {}
                        TransportOutput::IceState(_) => {}
                        TransportOutput::Closed => {
                            let _ = events.send(MediaEvent::Closed);
                            break 'outer;
                        }
                    }
                }
            }
            Err(e) => {
                let _ = events.send(MediaEvent::Error(format!("transporte: {e}")));
                break 'outer;
            }
        }
        // Datagramas recebidos (drena o que houver).
        while let Ok((len, source)) = socket.recv_from(&mut buf) {
            let _ = transport.handle_datagram(Instant::now(), source, local_addr, &buf[..len]);
        }

        let now = Instant::now();
        // Recepção a cada 10 ms: mix -> reprodução + referência AEC.
        if now >= next_receive {
            let mut mix = [0.0f32; FRAME_10MS];
            if receive_pipeline
                .tick_receive_to_sink(&mut audio.playback, &mut mix)
                .is_ok()
            {
                let _ = send_pipeline.feed_render_reference(&mix);
            }
            next_receive += Duration::from_millis(10);
            if next_receive < now {
                next_receive = now + Duration::from_millis(10);
            }
        }
        // Envio a cada 20 ms, só com ICE+DTLS de pé.
        if connected && now >= next_send {
            match send_pipeline.tick_send() {
                Ok(packet) => {
                    let (level, voice) = packet.audio_level;
                    let _ = events.send(MediaEvent::LocalLevel {
                        level_dbov_neg: level,
                        voice,
                    });
                    if let Err(e) = transport.send_opus(
                        &packet.payload,
                        now,
                        packet.marker,
                        Some(packet.audio_level),
                    ) {
                        if !error_reported {
                            error_reported = true;
                            let _ = events.send(MediaEvent::Error(format!("enviar áudio: {e}")));
                        }
                    }
                }
                Err(e) => {
                    if !error_reported {
                        error_reported = true;
                        let _ = events.send(MediaEvent::Error(format!("captura/opus: {e}")));
                    }
                }
            }
            next_send += Duration::from_millis(20);
            if next_send < now {
                next_send = now + Duration::from_millis(20);
            }
        }
        // Vídeo a 30 fps com câmera ligada: encode+packetize por
        // camada, poll entre pacotes p/ o pacer do str0m não segurar
        // fragmentos.
        if connected && video_sender.camera_on && now >= next_video {
            for (layer, packet) in video_sender.tick(&events) {
                let _ = transport.send_video_rtp(
                    layer,
                    packet.payload_type,
                    u64::from(packet.sequence_number),
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                    now,
                );
                if let Ok((outputs, _)) = transport.poll() {
                    for output in outputs {
                        if let TransportOutput::Transmit {
                            destination,
                            contents,
                            ..
                        } = output
                        {
                            let _ = socket.send_to(&contents, destination);
                        }
                    }
                }
            }
            next_video += Duration::from_millis(33);
            if next_video < now {
                next_video = now + Duration::from_millis(33);
            }
        }
    }
}

// ---------------------------------------------------------------------
// Chamada 1:1 (P2P V2): transporte direto + JSON de controle
// ---------------------------------------------------------------------

/// Driver de mídia da chamada 1:1. Nasce quando o core avisa
/// `DirectCallEstablished` (DH fechado); a sinalização JSON entra e
/// sai pelos comandos/eventos, cifrada pelo core.
pub struct DirectCallMedia {
    commands: Sender<MediaCommand>,
    pub events: Receiver<MediaEvent>,
}

impl DirectCallMedia {
    /// Atalho sem relay (testes/simulação); produção usa
    /// `start_with_servers` com TURN/reflector classificados.
    #[allow(dead_code)]
    pub fn start(
        outgoing: bool,
        muted: bool,
        stun_servers: Vec<(String, u16)>,
    ) -> Result<Self, String> {
        Self::start_with_servers(
            outgoing,
            muted,
            stun_servers,
            ClassifiedConnections::default(),
        )
    }

    /// Sobe o driver, com os endpoints do `phoneCall`
    /// classificados (`telegram_calls::signaling::classify_connections`):
    /// TURN RFC 5766 e reflector entram como candidates relay —
    /// é o que fecha a chamada atrás de NAT restritivo/simétrico.
    pub fn start_with_servers(
        outgoing: bool,
        muted: bool,
        stun_servers: Vec<(String, u16)>,
        servers: ClassifiedConnections,
    ) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<MediaCommand>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<MediaEvent>();
        std::thread::Builder::new()
            .name("telegram-direct-call-media".into())
            .spawn(move || run_direct(outgoing, muted, stun_servers, servers, cmd_rx, evt_tx))
            .map_err(|e| format!("thread de mídia 1:1: {e}"))?;
        Ok(Self {
            commands: cmd_tx,
            events: evt_rx,
        })
    }

    pub fn send(&self, command: MediaCommand) {
        let _ = self.commands.send(command);
    }

    pub fn stop(&self) {
        self.send(MediaCommand::Stop);
    }
}

impl Drop for DirectCallMedia {
    fn drop(&mut self) {
        self.stop();
    }
}

/// MediaState local: câmera e tela são conteúdos independentes.
fn media_state_message(muted: bool, camera_on: bool, screencast_on: bool) -> ControlMessage {
    ControlMessage::MediaState {
        muted,
        low_battery: false,
        video_state: if camera_on { "active" } else { "inactive" }.into(),
        screencast_state: if screencast_on { "active" } else { "inactive" }.into(),
        video_rotation: 0,
    }
}

fn emit_signaling(events: &Sender<MediaEvent>, message: &ControlMessage) {
    if let Ok(json) = message.to_json() {
        let _ = events.send(MediaEvent::Signaling(json));
    }
}

/// Fingerprint do transporte (callmedia) no formato da sinalização
/// (telegram-calls), com o `setup` do nosso papel: quem liga propõe
/// `actpass`, quem atende responde `passive`.
fn sig_fingerprint(local: &MediaFingerprint, setup: &str) -> SigFingerprint {
    SigFingerprint {
        hash: local.hash.clone(),
        fingerprint: local.fingerprint.clone(),
        setup: setup.to_string(),
    }
}

fn emit_initial_setup(
    events: &Sender<MediaEvent>,
    outgoing: bool,
    ufrag: &str,
    pwd: &str,
    fingerprint: &MediaFingerprint,
    host_sdp: Option<&str>,
) {
    emit_signaling(
        events,
        &ControlMessage::InitialSetup {
            ufrag: ufrag.to_string(),
            pwd: pwd.to_string(),
            renomination: true,
            fingerprints: vec![sig_fingerprint(
                fingerprint,
                if outgoing { "actpass" } else { "passive" },
            )],
        },
    );
    if let Some(sdp) = host_sdp {
        emit_signaling(
            events,
            &ControlMessage::Candidates {
                candidates: vec![IceCandidate {
                    sdp_string: sdp.to_string(),
                }],
            },
        );
    }
}

/// Candidate remoto aproveitável: UDP com IP literal. Reflector/
/// hostname (sem IP) e TCP ficam de fora — o transporte P2P só fala
/// UDP direto/srflx.
fn usable_remote_candidate(sdp: &str) -> bool {
    let candidate = IceCandidate {
        sdp_string: sdp.to_string(),
    };
    match candidate.parse() {
        Ok(parsed) => parsed.protocol == "udp" && parsed.ip.parse::<IpAddr>().is_ok(),
        Err(_) => false,
    }
}

/// Servidores STUN resolvidos (os do `phoneCall` + Google de
/// reserva), só IPv4: o socket da chamada é IPv4.
fn resolve_stun_servers(servers: Vec<(String, u16)>) -> Vec<SocketAddr> {
    let mut all = servers;
    all.push(("stun.l.google.com".to_string(), 19302));
    let mut resolved: Vec<SocketAddr> = Vec::new();
    for (host, port) in all {
        if let Ok(addrs) = (host.as_str(), port).to_socket_addrs() {
            for addr in addrs {
                if addr.is_ipv4() {
                    if !resolved.contains(&addr) {
                        resolved.push(addr);
                    }
                    break;
                }
            }
        }
    }
    resolved
}

/// Datagrama é resposta STUN a um binding nosso? Confere magic
/// cookie + transaction id (a resposta pode vir de outro IP anycast
/// do mesmo servidor; o txid de 96 bits é a prova).
fn stun_mapped_addr(data: &[u8], pending: &[(SocketAddr, [u8; 12])]) -> Option<SocketAddr> {
    if data.len() < 20 || data[0] & 0xc0 != 0 || data[4..8] != [0x21, 0x12, 0xa4, 0x42] {
        return None;
    }
    pending
        .iter()
        .find(|(_, txid)| data[8..20] == *txid)
        .and_then(|(_, txid)| stun::parse_binding_response(data, *txid))
}

/// Declara no transporte os conteúdos de vídeo do peer: câmera e
/// screencast como canais separados (SSRCs próprios), simultâneos.
/// PTs diferentes dos já declarados reconstruiriam o RTC e
/// derrubariam a chamada — nesse caso mantém o atual e avisa
/// (no tgcalls os dois conteúdos usam os mesmos PTs).
#[allow(clippy::too_many_arguments)]
fn declare_peer_video(
    transport: &mut P2pTransport,
    negotiation: &ChannelNegotiation,
    declared_ssrc: &mut Option<u32>,
    declared_screen_ssrc: &mut Option<u32>,
    video_sender: &mut VideoSender,
    screencast_sender: &mut ScreencastSender,
    events: &Sender<MediaEvent>,
) {
    let extensions: Vec<(u8, String)> = negotiation
        .peer_video_extensions()
        .iter()
        .map(|e| (e.id, e.uri.clone()))
        .collect();
    let declare = |transport: &mut P2pTransport,
                   screen: bool,
                   ssrc: u32,
                   rtx: Option<u32>,
                   vp8_pt: Option<u8>,
                   vp9_pt: Option<u8>,
                   declared: &mut Option<u32>,
                   any_declared: bool,
                   events: &Sender<MediaEvent>|
     -> Option<VideoPayloadTypes> {
        if *declared == Some(ssrc) {
            return None;
        }
        let pts = VideoPayloadTypes {
            vp8: vp8_pt,
            vp8_rtx: vp8_pt.map(|pt| pt.wrapping_add(1)),
            vp9: vp9_pt,
            vp9_rtx: vp9_pt.map(|pt| pt.wrapping_add(1)),
        };
        if any_declared && pts != transport.video_payload_types() {
            let _ = events.send(MediaEvent::Device(
                "vídeo do outro lado com payload types diferentes dos já negociados: \
                 mantendo o canal atual p/ não derrubar a chamada"
                    .into(),
            ));
            return None;
        }
        let result = if screen {
            transport.declare_remote_screencast(ssrc, rtx, pts, extensions.clone(), Instant::now())
        } else {
            transport.declare_remote_video(ssrc, rtx, pts, extensions.clone(), Instant::now())
        };
        match result {
            Ok(()) => {
                *declared = Some(ssrc);
                Some(pts)
            }
            Err(e) => {
                let _ = events.send(MediaEvent::Error(format!("declarar vídeo remoto: {e}")));
                None
            }
        }
    };
    let mut codec_pts = None;
    if let Some(ssrc) = negotiation.peer_video_ssrc() {
        codec_pts = declare(
            transport,
            false,
            ssrc,
            negotiation.peer_video_rtx_ssrc(),
            negotiation.peer_vp8_pt(),
            negotiation.peer_vp9_pt(),
            declared_ssrc,
            declared_ssrc.is_some() || declared_screen_ssrc.is_some(),
            events,
        )
        .or(codec_pts);
        if declared_ssrc.is_some() {
            transport.request_video_keyframe();
        }
    }
    match negotiation.peer_screencast_ssrc() {
        Some(ssrc) => {
            codec_pts = declare(
                transport,
                true,
                ssrc,
                negotiation.peer_screencast_rtx_ssrc(),
                negotiation.peer_screencast_vp8_pt(),
                negotiation.peer_screencast_vp9_pt(),
                declared_screen_ssrc,
                declared_ssrc.is_some() || declared_screen_ssrc.is_some(),
                events,
            )
            .or(codec_pts);
            if let Some(declared) = *declared_screen_ssrc {
                let _ = events.send(MediaEvent::PeerScreenSsrc(declared));
                transport.request_screencast_keyframe();
            }
        }
        None => {
            if declared_screen_ssrc.take().is_some() {
                transport.clear_remote_screencast();
            }
        }
    }
    if let Some(pts) = codec_pts {
        if let Some(codec) = pts.preferred() {
            if let Some(pt) = pts.pt_for(codec) {
                video_sender.set_codec(codec, pt);
                screencast_sender.set_codec(codec, pt);
            }
        }
    }
}

fn run_direct(
    outgoing: bool,
    muted: bool,
    stun_servers: Vec<(String, u16)>,
    servers: ClassifiedConnections,
    commands: Receiver<MediaCommand>,
    events: Sender<MediaEvent>,
) {
    let mut audio = open_audio(&events);
    let socket = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(socket) => socket,
        Err(e) => {
            let _ = events.send(MediaEvent::Error(format!("socket UDP da chamada: {e}")));
            return;
        }
    };
    let local_port = match socket.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            let _ = events.send(MediaEvent::Error(format!("socket UDP da chamada: {e}")));
            return;
        }
    };
    let local_addr = SocketAddr::new(local_ip(), local_port);
    let ssrc = random_ssrc();
    let mut transport = match P2pTransport::new(outgoing, ssrc, Instant::now()) {
        Ok(transport) => transport,
        Err(e) => {
            let _ = events.send(MediaEvent::Error(format!("transporte 1:1: {e}")));
            return;
        }
    };
    // Vídeo negociado desde o início (canal uma vez; câmera liga/
    // desliga via MediaState).
    let video_ssrc = random_ssrc();
    transport.set_local_video_ssrc(video_ssrc, video_ssrc.wrapping_add(1));
    let mut negotiation = ChannelNegotiation::new();
    negotiation.set_local_video(video_ssrc, video_ssrc.wrapping_add(1));
    // Relay (TURN + reflector) dos endpoints do phoneCall.
    let mut relay_configs: Vec<RelayServerConfig> = Vec::new();
    for (addr, username, password) in &servers.turn {
        relay_configs.push(RelayServerConfig::Turn {
            server: *addr,
            username: username.clone(),
            password: password.clone(),
        });
    }
    for (server_id, addr, peer_tag) in &servers.reflectors {
        if let Ok(endpoint) = ReflectorEndpoint::new(*server_id, *addr, peer_tag, false) {
            relay_configs.push(RelayServerConfig::Reflector(endpoint));
        }
    }
    let mut relay = RelayMux::new(relay_configs, local_addr);
    let mut relay_sdps: Vec<String> = Vec::new();
    let (ufrag, pwd, fingerprint) = transport.local_identity();
    let host_sdp = match transport.add_local_candidate(local_addr) {
        Ok(sdp) => Some(sdp),
        Err(e) => {
            let _ = events.send(MediaEvent::Error(format!("candidate local: {e}")));
            None
        }
    };
    // Quem liga abre a sinalização; quem atende só responde depois
    // do initialSetup do outro lado.
    let mut sent_initial = false;
    if outgoing {
        emit_initial_setup(
            &events,
            outgoing,
            &ufrag,
            &pwd,
            &fingerprint,
            host_sdp.as_deref(),
        );
        sent_initial = true;
    }

    // Reflector: candidate imediato (hostname sintético sinalizado).
    for candidate in relay.local_candidates() {
        let _ = transport.add_local_relay(candidate.addr, local_addr);
        relay_sdps.push(candidate.sdp.clone());
        emit_signaling(
            &events,
            &ControlMessage::Candidates {
                candidates: vec![IceCandidate {
                    sdp_string: candidate.sdp,
                }],
            },
        );
    }
    // TURN: Allocate em paralelo; candidate sai quando alocar.
    for (dest, datagram) in relay.start(Instant::now()) {
        let _ = socket.send_to(&datagram, dest);
    }

    let mut send_pipeline =
        match SendPipeline::new(audio.capture, SonoraAec::new(), EncoderConfig::default()) {
            Ok(pipeline) => pipeline,
            Err(e) => {
                let _ = events.send(MediaEvent::Error(format!("pipeline de envio: {e}")));
                return;
            }
        };
    let mut muted = muted;
    let mut camera_on = false;
    let mut screencast_on = false;
    let mut video_sender = VideoSender::new(&[(640, 360)]);
    let mut screencast_sender = ScreencastSender::new();
    let mut video_receivers: std::collections::HashMap<u32, VideoReceiver> =
        std::collections::HashMap::new();
    let mut declared_video_ssrc: Option<u32> = None;
    let mut declared_screen_ssrc: Option<u32> = None;
    let mut _peer_video_state = "inactive".to_string();
    let mut _peer_screencast_state = "inactive".to_string();
    send_pipeline.set_muted(muted);
    let mut receive_pipeline = ReceivePipeline::new(DEFAULT_OPUS_PT);

    // STUN p/ candidate srflx, do mesmo socket da mídia.
    let stun_addrs = resolve_stun_servers(stun_servers);
    let mut stun_pending: Vec<(SocketAddr, [u8; 12])> = Vec::new();
    let mut srflx_sdps: Vec<String> = Vec::new();
    let mut stun_attempts = 0u32;
    let mut next_stun = Instant::now();

    let mut connected = false;
    let mut data_open = false;
    let mut declared = false;
    let mut pending_remote: Vec<String> = Vec::new();
    let mut last_remote_voice = false;
    let started = Instant::now();
    let mut next_send = Instant::now();
    let mut next_receive = Instant::now();
    let mut next_timeout = Instant::now();
    let mut next_video = Instant::now();
    let mut next_screen = Instant::now();
    let mut error_reported = false;
    let _ = socket.set_read_timeout(Some(Duration::from_millis(1)));
    let mut buf = [0u8; 2048];

    'outer: loop {
        // Comandos da UI.
        loop {
            match commands.try_recv() {
                Ok(MediaCommand::ApplySignaling { json }) => {
                    let message = match ControlMessage::parse(&json) {
                        Ok(message) => message,
                        Err(e) => {
                            let _ = events
                                .send(MediaEvent::Error(format!("sinalização 1:1 inválida: {e}")));
                            continue;
                        }
                    };
                    match &message {
                        ControlMessage::InitialSetup {
                            ufrag: remote_ufrag,
                            pwd: remote_pwd,
                            fingerprints,
                            ..
                        } => {
                            let remote_fp = fingerprints
                                .iter()
                                .find(|fp| fp.hash.eq_ignore_ascii_case("sha-256"))
                                .or_else(|| fingerprints.first());
                            match remote_fp {
                                Some(fp) => {
                                    let media_fp = MediaFingerprint {
                                        hash: fp.hash.clone(),
                                        fingerprint: fp.fingerprint.clone(),
                                        setup: fp.setup.clone(),
                                    };
                                    if let Err(e) = transport.apply_initial_setup(
                                        remote_ufrag,
                                        remote_pwd,
                                        &media_fp,
                                        Instant::now(),
                                    ) {
                                        let _ = events.send(MediaEvent::Error(format!(
                                            "initialSetup do outro lado: {e}"
                                        )));
                                    }
                                }
                                None => {
                                    let _ = events.send(MediaEvent::Error(
                                        "initialSetup sem fingerprint".into(),
                                    ));
                                }
                            }
                            if !sent_initial {
                                emit_initial_setup(
                                    &events,
                                    outgoing,
                                    &ufrag,
                                    &pwd,
                                    &fingerprint,
                                    host_sdp.as_deref(),
                                );
                                sent_initial = true;
                            }
                            // Candidates que chegaram antes das
                            // credenciais remotas: tenta de novo agora.
                            for sdp in pending_remote.drain(..) {
                                let _ = transport.add_remote_candidate(&sdp);
                            }
                            if let Some(proposal) = negotiation.propose(ssrc) {
                                emit_signaling(&events, &proposal);
                            }
                        }
                        ControlMessage::Candidates { candidates } => {
                            for candidate in candidates {
                                // Reflector: hostname sintético vira
                                // candidate relay sintético no ICE.
                                if let Some(synthetic) =
                                    relay.add_remote_reflector_candidate(&candidate.sdp_string)
                                {
                                    let _ = transport.add_remote_synthetic_candidate(synthetic);
                                    continue;
                                }
                                if !usable_remote_candidate(&candidate.sdp_string) {
                                    continue;
                                }
                                if transport
                                    .add_remote_candidate(&candidate.sdp_string)
                                    .is_err()
                                    && !pending_remote.contains(&candidate.sdp_string)
                                {
                                    pending_remote.push(candidate.sdp_string.clone());
                                }
                            }
                        }
                        ControlMessage::NegotiateChannels { .. } => {
                            let (reply, ready) = negotiation.apply_remote(&message, ssrc);
                            if let Some(reply) = reply {
                                emit_signaling(&events, &reply);
                            }
                            if ready {
                                declare_peer_video(
                                    &mut transport,
                                    &negotiation,
                                    &mut declared_video_ssrc,
                                    &mut declared_screen_ssrc,
                                    &mut video_sender,
                                    &mut screencast_sender,
                                    &events,
                                );
                            }
                            if ready && !declared {
                                if let Some(peer_ssrc) = negotiation.peer_audio_ssrc() {
                                    let pt = negotiation.peer_opus_pt().unwrap_or(DEFAULT_OPUS_PT);
                                    match transport.declare_remote_audio(
                                        peer_ssrc,
                                        pt,
                                        Instant::now(),
                                    ) {
                                        Ok(()) => {
                                            declared = true;
                                            receive_pipeline.set_payload_type(pt);
                                        }
                                        Err(e) => {
                                            let _ = events.send(MediaEvent::Error(format!(
                                                "declarar áudio remoto: {e}"
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                        ControlMessage::MediaState {
                            muted: peer_muted,
                            video_state,
                            screencast_state,
                            ..
                        } => {
                            _peer_video_state = video_state.clone();
                            _peer_screencast_state = screencast_state.clone();
                            let _ = events.send(MediaEvent::PeerMuted(*peer_muted));
                            let _ =
                                events.send(MediaEvent::PeerVideoState(video_state == "active"));
                            let _ = events.send(MediaEvent::PeerScreencastState(
                                screencast_state == "active",
                            ));
                            declare_peer_video(
                                &mut transport,
                                &negotiation,
                                &mut declared_video_ssrc,
                                &mut declared_screen_ssrc,
                                &mut video_sender,
                                &mut screencast_sender,
                                &events,
                            );
                        }
                        ControlMessage::Unknown(_) => {}
                    }
                }
                // Envelope/SSRCs são só do driver de grupo.
                Ok(MediaCommand::ApplyRemote { .. })
                | Ok(MediaCommand::SyncSources(_))
                | Ok(MediaCommand::SyncVideoSources(_)) => {}
                Ok(MediaCommand::SetCamera(on)) => {
                    camera_on = on;
                    video_sender.set_camera(on, &events);
                    if data_open {
                        if let Ok(json) =
                            media_state_message(muted, camera_on, screencast_on).to_json()
                        {
                            let _ = transport.send_data_text(&json);
                        }
                    }
                }
                Ok(MediaCommand::SetScreencast(on)) => {
                    screencast_sender.set_on(on, &events);
                    screencast_on = screencast_sender.on;
                    if screencast_on {
                        // Segundo conteúdo: SSRC próprio +
                        // renegociação pela sinalização do core.
                        let mut screen_ssrc = random_ssrc();
                        while screen_ssrc == ssrc
                            || screen_ssrc == video_ssrc
                            || screen_ssrc == video_ssrc.wrapping_add(1)
                        {
                            screen_ssrc = random_ssrc();
                        }
                        match transport
                            .set_local_screencast_ssrc(screen_ssrc, screen_ssrc.wrapping_add(1))
                        {
                            Ok(()) => {
                                negotiation
                                    .set_local_screencast(screen_ssrc, screen_ssrc.wrapping_add(1));
                                if let Some(proposal) = negotiation.propose(ssrc) {
                                    emit_signaling(&events, &proposal);
                                }
                                screencast_sender.request_keyframe();
                            }
                            Err(e) => {
                                let _ = events.send(MediaEvent::Device(format!(
                                    "tela: transporte recusou o canal ({e})"
                                )));
                                screencast_sender.set_on(false, &events);
                                screencast_on = false;
                            }
                        }
                    } else {
                        transport.clear_local_screencast_ssrc();
                        negotiation.clear_local_screencast();
                        if let Some(proposal) = negotiation.propose(ssrc) {
                            emit_signaling(&events, &proposal);
                        }
                    }
                    if data_open {
                        if let Ok(json) =
                            media_state_message(muted, camera_on, screencast_on).to_json()
                        {
                            let _ = transport.send_data_text(&json);
                        }
                    }
                }
                Ok(MediaCommand::SetMuted(new_muted)) => {
                    muted = new_muted;
                    send_pipeline.set_muted(muted);
                    // A UI já manda mediaState pela sinalização do
                    // core; pelo canal de dados é o caminho rápido
                    // quando ele está aberto.
                    if data_open {
                        if let Ok(json) =
                            media_state_message(muted, camera_on, screencast_on).to_json()
                        {
                            let _ = transport.send_data_text(&json);
                        }
                    }
                }
                Ok(MediaCommand::Stop) => {
                    transport.disconnect();
                    break 'outer;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    transport.disconnect();
                    break 'outer;
                }
            }
        }

        let now = Instant::now();
        // Binding STUN até sair um srflx (ou conectar sem ele).
        if !connected && srflx_sdps.is_empty() && stun_attempts < 3 && now >= next_stun {
            for addr in &stun_addrs {
                let txid = stun::random_txid();
                let request = stun::binding_request(txid);
                if socket.send_to(&request, addr).is_ok() {
                    match stun_pending.iter_mut().find(|(server, _)| server == addr) {
                        Some(entry) => entry.1 = txid,
                        None => stun_pending.push((*addr, txid)),
                    }
                }
            }
            stun_attempts += 1;
            next_stun = now + Duration::from_secs(1 << stun_attempts.min(2));
        }
        if now >= next_timeout {
            if let Err(e) = transport.handle_timeout(now) {
                if !error_reported {
                    error_reported = true;
                    let _ = events.send(MediaEvent::Error(format!("transporte: {e}")));
                }
            }
        }
        // Saídas do transporte: datagramas, eventos, RTP recebido.
        let (outputs, timeout) = match transport.poll() {
            Ok(pair) => pair,
            Err(e) => {
                let _ = events.send(MediaEvent::Error(format!("transporte: {e}")));
                break 'outer;
            }
        };
        next_timeout = timeout;
        for output in outputs {
            match output {
                P2pOutput::Transmit {
                    source,
                    destination,
                    contents,
                } => match relay.wrap_transmit(source, destination, &contents, Instant::now()) {
                    Some((wire_dest, wire, extras)) => {
                        for (dest, datagram) in extras {
                            let _ = socket.send_to(&datagram, dest);
                        }
                        if !wire.is_empty() {
                            let _ = socket.send_to(&wire, wire_dest);
                        }
                    }
                    None => {
                        let _ = socket.send_to(&contents, destination);
                    }
                },
                P2pOutput::RtpVideo(packet) => {
                    let pts = transport.video_payload_types();
                    let is_screen = declared_screen_ssrc == Some(packet.ssrc);
                    if receive_video_packet(&mut video_receivers, &packet, pts, &events) {
                        if is_screen {
                            transport.request_screencast_keyframe();
                        } else {
                            transport.request_video_keyframe();
                        }
                    }
                }
                P2pOutput::KeyframeRequest => {
                    video_sender.request_keyframe();
                }
                P2pOutput::ScreenKeyframeRequest => {
                    screencast_sender.request_keyframe();
                }
                P2pOutput::Connected => {
                    connected = true;
                    next_send = Instant::now();
                    let _ = events.send(MediaEvent::Connected);
                    if let Ok(json) = media_state_message(muted, camera_on, screencast_on).to_json()
                    {
                        let _ = transport.send_data_text(&json);
                    }
                }
                P2pOutput::IceState(_) => {}
                P2pOutput::Rtp(packet) => {
                    let receive_us = started.elapsed().as_micros() as i64;
                    let _ = receive_pipeline.insert(&packet, receive_us);
                }
                P2pOutput::AudioLevel {
                    level_dbov_neg,
                    voice,
                    ..
                } => {
                    let _ = events.send(MediaEvent::RemoteLevel {
                        level_dbov_neg,
                        voice,
                    });
                }
                P2pOutput::DataChannelOpen => {
                    data_open = true;
                    if let Ok(json) = media_state_message(muted, camera_on, screencast_on).to_json()
                    {
                        let _ = transport.send_data_text(&json);
                    }
                }
                P2pOutput::DataChannelText(text) => {
                    if let Ok(ControlMessage::MediaState {
                        muted: peer_muted,
                        video_state,
                        screencast_state,
                        ..
                    }) = ControlMessage::parse(&text)
                    {
                        _peer_video_state = video_state.clone();
                        _peer_screencast_state = screencast_state.clone();
                        let _ = events.send(MediaEvent::PeerMuted(peer_muted));
                        let _ = events.send(MediaEvent::PeerVideoState(video_state == "active"));
                        let _ = events.send(MediaEvent::PeerScreencastState(
                            screencast_state == "active",
                        ));
                        declare_peer_video(
                            &mut transport,
                            &negotiation,
                            &mut declared_video_ssrc,
                            &mut declared_screen_ssrc,
                            &mut video_sender,
                            &mut screencast_sender,
                            &events,
                        );
                    }
                }
                P2pOutput::Closed => {
                    let _ = events.send(MediaEvent::Closed);
                    break 'outer;
                }
            }
        }
        // Datagramas recebidos: resposta STUN vira candidate srflx,
        // o resto é do transporte.
        for (dest, datagram) in relay.tick(Instant::now()) {
            let _ = socket.send_to(&datagram, dest);
        }
        while let Ok((len, _source)) = socket.recv_from(&mut buf) {
            let data = &buf[..len];
            // Relay (TURN/reflector) consome primeiro.
            let outcome = relay.handle_datagram(_source, data, Instant::now());
            if outcome.consumed {
                for (dest, datagram) in outcome.send {
                    let _ = socket.send_to(&datagram, dest);
                }
                for event in outcome.events {
                    match event {
                        RelayEvent::LocalCandidate(candidate) => {
                            let _ = transport.add_local_relay(candidate.addr, local_addr);
                            if !relay_sdps.contains(&candidate.sdp) {
                                relay_sdps.push(candidate.sdp.clone());
                                emit_signaling(
                                    &events,
                                    &ControlMessage::Candidates {
                                        candidates: vec![IceCandidate {
                                            sdp_string: candidate.sdp,
                                        }],
                                    },
                                );
                            }
                        }
                        RelayEvent::Failed(reason) => {
                            let _ = events.send(MediaEvent::Device(format!("relay: {reason}")));
                        }
                    }
                }
                if let Some((source, destination, payload)) = outcome.media {
                    let _ =
                        transport.handle_datagram(Instant::now(), source, destination, &payload);
                }
                continue;
            }
            if let Some(mapped) = stun_mapped_addr(data, &stun_pending) {
                if let Ok(sdp) = transport.add_local_srflx(mapped, local_addr) {
                    if !srflx_sdps.contains(&sdp) {
                        srflx_sdps.push(sdp.clone());
                        emit_signaling(
                            &events,
                            &ControlMessage::Candidates {
                                candidates: vec![IceCandidate { sdp_string: sdp }],
                            },
                        );
                    }
                }
                continue;
            }
            let _ = transport.handle_datagram(Instant::now(), _source, local_addr, data);
        }

        let now = Instant::now();
        // Recepção a cada 10 ms: mix -> reprodução + referência AEC
        // + nível do outro lado (RMS do mix).
        if now >= next_receive {
            let mut mix = [0.0f32; FRAME_10MS];
            if receive_pipeline
                .tick_receive_to_sink(&mut audio.playback, &mut mix)
                .is_ok()
            {
                let _ = send_pipeline.feed_render_reference(&mix);
                let (level, voice) = pcm::audio_level(&mix);
                if voice || last_remote_voice {
                    let _ = events.send(MediaEvent::RemoteLevel {
                        level_dbov_neg: level,
                        voice,
                    });
                }
                last_remote_voice = voice;
            }
            next_receive += Duration::from_millis(10);
            if next_receive < now {
                next_receive = now + Duration::from_millis(10);
            }
        }
        // Envio a cada 20 ms, só com ICE+DTLS de pé.
        if connected && now >= next_send {
            match send_pipeline.tick_send() {
                Ok(packet) => {
                    let (level, voice) = packet.audio_level;
                    let _ = events.send(MediaEvent::LocalLevel {
                        level_dbov_neg: level,
                        voice,
                    });
                    if let Err(e) = transport.send_opus(&packet.payload, now, packet.marker) {
                        if !error_reported {
                            error_reported = true;
                            let _ = events.send(MediaEvent::Error(format!("enviar áudio: {e}")));
                        }
                    }
                }
                Err(e) => {
                    if !error_reported {
                        error_reported = true;
                        let _ = events.send(MediaEvent::Error(format!("captura/opus: {e}")));
                    }
                }
            }
            next_send += Duration::from_millis(20);
            if next_send < now {
                next_send = now + Duration::from_millis(20);
            }
        }
        // Vídeo a 30 fps com câmera ligada (independente da tela).
        if connected && camera_on && now >= next_video {
            for (_layer, packet) in video_sender.tick(&events) {
                let _ = transport.send_video_rtp(
                    packet.payload_type,
                    u64::from(packet.sequence_number),
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                    now,
                );
                if let Ok((outputs, _)) = transport.poll() {
                    for output in outputs {
                        if let P2pOutput::Transmit {
                            source,
                            destination,
                            contents,
                        } = output
                        {
                            match relay.wrap_transmit(
                                source,
                                destination,
                                &contents,
                                Instant::now(),
                            ) {
                                Some((wire_dest, wire, extras)) => {
                                    for (dest, datagram) in extras {
                                        let _ = socket.send_to(&datagram, dest);
                                    }
                                    if !wire.is_empty() {
                                        let _ = socket.send_to(&wire, wire_dest);
                                    }
                                }
                                None => {
                                    let _ = socket.send_to(&contents, destination);
                                }
                            }
                        }
                    }
                }
            }
            next_video += Duration::from_millis(33);
            if next_video < now {
                next_video = now + Duration::from_millis(33);
            }
        }
        // Tela a 15 fps pelo canal próprio de screencast.
        if connected && screencast_on && now >= next_screen {
            for packet in screencast_sender.tick(&events) {
                let _ = transport.send_screencast_rtp(
                    packet.payload_type,
                    u64::from(packet.sequence_number),
                    packet.timestamp,
                    packet.marker,
                    &packet.payload,
                    now,
                );
                if let Ok((outputs, _)) = transport.poll() {
                    for output in outputs {
                        if let P2pOutput::Transmit {
                            source,
                            destination,
                            contents,
                        } = output
                        {
                            match relay.wrap_transmit(
                                source,
                                destination,
                                &contents,
                                Instant::now(),
                            ) {
                                Some((wire_dest, wire, extras)) => {
                                    for (dest, datagram) in extras {
                                        let _ = socket.send_to(&datagram, dest);
                                    }
                                    if !wire.is_empty() {
                                        let _ = socket.send_to(&wire, wire_dest);
                                    }
                                }
                                None => {
                                    let _ = socket.send_to(&contents, destination);
                                }
                            }
                        }
                    }
                }
            }
            // Fonte morreu no tick: fecha o canal e reflete no
            // estado/MediaState/renegociação.
            if screencast_on && !screencast_sender.on {
                screencast_on = false;
                transport.clear_local_screencast_ssrc();
                negotiation.clear_local_screencast();
                if let Some(proposal) = negotiation.propose(ssrc) {
                    emit_signaling(&events, &proposal);
                }
                if data_open {
                    if let Ok(json) = media_state_message(muted, camera_on, screencast_on).to_json()
                    {
                        let _ = transport.send_data_text(&json);
                    }
                }
            }
            next_screen += Duration::from_millis(66);
            if next_screen < now {
                next_screen = now + Duration::from_millis(66);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrc_nunca_zero_e_envelope_de_join() {
        for _ in 0..64 {
            assert_ne!(random_ssrc(), 0);
        }
        // start() abre socket UDP local e monta o envelope; sem SFU
        // ele só espera ApplyRemote (stop encerra a thread).
        let media = CallMedia::start(true).expect("mídia local");
        assert_ne!(media.ssrc, 0);
        let json: serde_json::Value =
            serde_json::from_str(&media.params_json).expect("envelope JSON");
        assert_eq!(json["ssrc"].as_u64(), Some(u64::from(media.ssrc)));
        assert!(json["ufrag"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(json["fingerprints"][0]["fingerprint"]
            .as_str()
            .is_some_and(|s| s.contains(':')));
        media.stop();
    }

    #[test]
    fn media_state_camera_e_tela_independentes() {
        let json = media_state_message(false, true, true)
            .to_json()
            .expect("json");
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(value["videoState"], "active");
        assert_eq!(value["screencastState"], "active");
        let json = media_state_message(true, true, false)
            .to_json()
            .expect("json");
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(value["videoState"], "active");
        assert_eq!(value["screencastState"], "inactive");
        assert_eq!(value["muted"], true);
    }

    #[test]
    fn permissao_record_audio_honesta() {
        // Desktop: sem permissão runtime. Android sem jni: unknown.
        #[cfg(not(target_os = "android"))]
        assert_eq!(
            request_record_audio_permission(),
            RecordAudioPermission::NotApplicable
        );
        #[cfg(target_os = "android")]
        assert_eq!(
            request_record_audio_permission(),
            RecordAudioPermission::UnknownNoJni
        );
    }

    #[test]
    fn candidate_remoto_so_udp_com_ip() {
        assert!(usable_remote_candidate(
            "candidate:1 1 udp 2130706431 192.168.0.10 54321 typ host"
        ));
        assert!(usable_remote_candidate(
            "candidate:2 1 udp 1694498815 91.108.56.1 14001 typ srflx raddr 192.168.0.10 rport 54321"
        ));
        // Reflector/hostname sem IP e TCP ficam de fora.
        assert!(!usable_remote_candidate(
            "candidate:3 1 udp 16777215 reflector.example 443 typ relay"
        ));
        assert!(!usable_remote_candidate(
            "candidate:4 1 tcp 1518280447 192.168.0.10 9 typ host tcptype active"
        ));
        assert!(!usable_remote_candidate("lixo"));
    }

    /// Coleta os `@type` de sinalização emitidos até ter os pedidos
    /// (ou estourar o prazo); devolve também o primeiro initialSetup.
    fn collect_signaling(
        media: &DirectCallMedia,
        wanted: &[&str],
        timeout: Duration,
    ) -> (Vec<String>, Option<serde_json::Value>) {
        let mut kinds: Vec<String> = Vec::new();
        let mut initial = None;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline
            && !wanted.iter().all(|kind| kinds.iter().any(|k| k == kind))
        {
            match media.events.recv_timeout(Duration::from_millis(250)) {
                Ok(MediaEvent::Signaling(json)) => {
                    let value: serde_json::Value =
                        serde_json::from_str(&json).expect("sinalização JSON");
                    let kind = value["@type"].as_str().unwrap_or_default().to_string();
                    if kind == "InitialSetup" && initial.is_none() {
                        initial = Some(value);
                    }
                    kinds.push(kind);
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        (kinds, initial)
    }

    #[test]
    fn direto_outgoing_abre_sinalizacao() {
        let media = DirectCallMedia::start(true, true, Vec::new()).expect("mídia 1:1 local");
        let (kinds, initial) = collect_signaling(
            &media,
            &["InitialSetup", "Candidates"],
            Duration::from_secs(5),
        );
        assert_eq!(kinds.first().map(String::as_str), Some("InitialSetup"));
        assert!(kinds.iter().any(|kind| kind == "Candidates"));
        let initial = initial.expect("initialSetup emitido");
        assert!(initial["ufrag"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(initial["fingerprints"][0]["setup"], "actpass");
        media.stop();
    }

    #[test]
    fn direto_callee_so_responde_apos_initial_setup() {
        let media = DirectCallMedia::start(false, false, Vec::new()).expect("mídia 1:1 local");
        // Sem initialSetup do outro lado, nenhuma sinalização sai.
        let (kinds, _) = collect_signaling(&media, &["InitialSetup"], Duration::from_secs(1));
        assert!(
            !kinds.iter().any(|kind| kind == "InitialSetup"),
            "callee não pode abrir a sinalização: {kinds:?}"
        );
        let fingerprint = (0..32).map(|_| "AB").collect::<Vec<_>>().join(":");
        let remote = serde_json::json!({
            "@type": "InitialSetup",
            "ufrag": "abcd",
            "pwd": "0123456789abcdefghijkl",
            "renomination": true,
            "fingerprints": [{
                "hash": "sha-256",
                "fingerprint": fingerprint,
                "setup": "actpass",
            }],
        });
        media.send(MediaCommand::ApplySignaling {
            json: remote.to_string(),
        });
        let (kinds, initial) = collect_signaling(
            &media,
            &["InitialSetup", "Candidates"],
            Duration::from_secs(5),
        );
        assert!(kinds.iter().any(|kind| kind == "InitialSetup"), "{kinds:?}");
        assert!(kinds.iter().any(|kind| kind == "Candidates"), "{kinds:?}");
        let initial = initial.expect("initialSetup de resposta");
        assert_eq!(initial["fingerprints"][0]["setup"], "passive");
        media.stop();
    }

    /// Simulação Alice/Bob da sinalização 1:1: dois drivers reais
    /// trocam InitialSetup/Candidates/NegotiateChannels (o que no
    /// fio real vai cifrado por `phone.sendSignalingData`, provado
    /// em `crates/calls`). ICE/DTLS/SRTP+opus+datachannel estão
    /// provados em memória no loopback de `crates/callmedia`; aqui
    /// não dá p/ fechar UDP porque a VM de build bloqueia
    /// `sendto` UDP (EPERM até p/ loopback) — no PC do Rian o
    /// mesmo driver usa o socket real.
    #[test]
    fn direto_alice_bob_troca_sinalizacao_completa() {
        std::env::set_var("TELEGRAM_RUST_CALL_IP", "127.0.0.1");
        let alice = DirectCallMedia::start(true, true, Vec::new()).expect("alice");
        let bob = DirectCallMedia::start(false, false, Vec::new()).expect("bob");
        let mut from_alice: Vec<String> = Vec::new();
        let mut from_bob: Vec<String> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let done = |kinds: &[String]| {
            ["InitialSetup", "Candidates", "NegotiateChannels"]
                .iter()
                .all(|wanted| kinds.iter().any(|kind| kind == wanted))
        };
        while Instant::now() < deadline && !(done(&from_alice) && done(&from_bob)) {
            while let Ok(event) = alice.events.try_recv() {
                if let MediaEvent::Signaling(json) = event {
                    let value: serde_json::Value =
                        serde_json::from_str(&json).expect("sinalização JSON");
                    from_alice.push(value["@type"].as_str().unwrap_or_default().to_string());
                    bob.send(MediaCommand::ApplySignaling { json });
                }
            }
            while let Ok(event) = bob.events.try_recv() {
                if let MediaEvent::Signaling(json) = event {
                    let value: serde_json::Value =
                        serde_json::from_str(&json).expect("sinalização JSON");
                    from_bob.push(value["@type"].as_str().unwrap_or_default().to_string());
                    alice.send(MediaCommand::ApplySignaling { json });
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        alice.stop();
        bob.stop();
        assert!(done(&from_alice), "alice emitiu: {from_alice:?}");
        assert!(done(&from_bob), "bob emitiu: {from_bob:?}");
    }
}

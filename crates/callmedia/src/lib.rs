//! Mídia de chamada (group call e 1:1 P2P) em Rust puro.
//!
//! O 1:1 mora em [`p2p`] (ICE/DTLS/SRTP + SCTP/datachannel stream 0
//! p/ o `MediaState`, sem envelope do SFU) com descoberta de srflx
//! via [`stun`]; o restante do pipeline é o mesmo do group call.
//!
//! Pipeline de áudio, todo sans-I/O e testável sem rede nem placa de som:
//!
//! ```text
//! captura (trait PcmSource, 48 kHz mono f32)
//!   -> AEC/NS (sonora, referência = mix de saída)   [aec]
//!   -> Opus encode 20 ms (rusty-opus, puro)          [codec]
//!   -> transporte str0m RTP-mode (ICE/DTLS/SRTP,     [transport]
//!      provider RustCrypto, sem SDP: envelope JSON)  [envelope]
//!   -> por SSRC remoto: NetEq (jitter + PLC)         [jitter]
//!      com decoder Opus nosso injetado no neteq
//!   -> mix -> sink (trait PcmSink) + referência AEC  [pipeline]
//! ```
//!
//! Vídeo: câmera e screencast são conteúdos separados com SSRC
//! próprio ([`screencast`]: TX/RX demux, jitter, PLI por conteúdo;
//! mid próprio no transporte p/ o PLI não se confundir).
//!
//! A borda de áudio do SO fica atrás da feature `audio`
//! ([`audio_cpal`]: desktop cpal, Android AAudio direto sem JNI —
//! chamada, story e hook de render do WebAudio); o default compila
//! sem nenhum C/FFI — ver README
//! (`cargo tree` provado). Quem dirige socket/relógio é o chamador:
//! este crate nunca abre socket nem thread por conta própria
//! (exceto as callbacks do cpal quando a feature está ligada).

pub mod aec;
#[cfg(feature = "audio")]
pub mod audio_cpal;
#[cfg(feature = "camera")]
pub mod camera;
pub mod codec;
pub mod crypto_provider;
pub mod envelope;
pub mod jitter;
pub mod p2p;
pub mod pcm;
pub mod pipeline;
pub mod reflector;
pub mod relay;
pub mod rtp_video;
pub mod screencast;
pub mod stun;
pub mod transport;
pub mod turn;
pub mod video;

/// Taxa de amostragem de todo o pipeline (Opus/RTP clock do Telegram).
pub const SAMPLE_RATE_HZ: u32 = 48_000;
/// Amostras por frame de 10 ms (unidade do AEC e do NetEq).
pub const FRAME_10MS: usize = 480;
/// Amostras por frame de 20 ms (unidade do encoder/geração RTP).
pub const FRAME_20MS: usize = 960;
/// Payload type Opus padrão do Telegram (o SFU pode pinar outro no
/// envelope; quem manda é `audio.payload-types` da resposta).
pub const DEFAULT_OPUS_PT: u8 = 111;
/// PT VP8 padrão (libwebrtc/tgcalls; SFU/peer pode pinar outro).
pub const DEFAULT_VP8_PT: u8 = 96;
/// PT VP9 padrão (libwebrtc/tgcalls).
pub const DEFAULT_VP9_PT: u8 = 98;
/// Clock RTP de vídeo.
pub const VIDEO_CLOCK_HZ: u32 = 90_000;

/// Abre a câmera do SO (feature `camera`, V4L2/YUYV). Sem a feature
/// ou sem device: erro limpo — o chamador usa
/// [`video::TestPatternSource`].
pub fn open_camera_source() -> Result<Box<dyn video::VideoSource>> {
    #[cfg(feature = "camera")]
    {
        for index in 0..4 {
            if let Ok(source) = camera::CameraSource::open(index) {
                return Ok(Box::new(source));
            }
        }
        Err(MediaError::Transport(
            "nenhuma câmera V4L2 utilizável (/dev/video*)".into(),
        ))
    }
    #[cfg(not(feature = "camera"))]
    {
        Err(MediaError::Transport(
            "captura de câmera fora desta build (feature camera)".into(),
        ))
    }
}

/// Erro único do crate (sem `unwrap` em produção; tudo vira isto).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// Frame PCM com tamanho errado p/ a operação.
    BadFrameSize { expected: usize, got: usize },
    /// Codec Opus recusou (encode/decode/PLC).
    Codec(String),
    /// Envelope JSON inválido ou incompleto.
    Envelope(String),
    /// Transporte (str0m) recusou a operação.
    Transport(String),
    /// Jitter/NetEq recusou o pacote.
    Jitter(String),
    /// AEC/NS (sonora) recusou o frame.
    Aec(String),
    /// Dispositivo de áudio do SO (feature `audio`).
    Device(String),
    /// Operação fora de ordem (ex.: enviar antes do envelope remoto).
    NotReady(&'static str),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadFrameSize { expected, got } => {
                write!(f, "frame PCM: esperado {expected} amostras, veio {got}")
            }
            Self::Codec(m) => write!(f, "opus: {m}"),
            Self::Envelope(m) => write!(f, "envelope: {m}"),
            Self::Transport(m) => write!(f, "transporte: {m}"),
            Self::Jitter(m) => write!(f, "jitter/neteq: {m}"),
            Self::Aec(m) => write!(f, "aec: {m}"),
            Self::Device(m) => write!(f, "dispositivo de áudio: {m}"),
            Self::NotReady(m) => write!(f, "não pronto: {m}"),
        }
    }
}

impl std::error::Error for MediaError {}

pub type Result<T> = std::result::Result<T, MediaError>;

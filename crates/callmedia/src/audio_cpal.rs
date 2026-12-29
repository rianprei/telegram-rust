//! Borda de áudio do SO (feature `audio` — único FFI do crate).
//!
//! - Desktop: cpal (ALSA/CoreAudio/WASAPI).
//! - Android: AAudio direto via crate `ndk` (bindings Rust da
//!   `libaaudio` do SO, API 26+ = minSdk do APK). Sem Oboe (C++),
//!   sem JNI e sem enumerar devices: o builder sem `device_id` abre
//!   o device primário, então não precisa de JavaVM/Context.
//!
//! Por que não cpal também no Android, se o cpal 0.18 já tem host
//! AAudio? Porque esse host enumera devices via JNI
//! (`AudioManager.getDevices`) lendo `ndk_context::android_context()`,
//! que dá `expect()` (panic) se ninguém inicializou — e ninguém
//! inicializa neste app: `android-activity` 0.6 não, runner/winit
//! não, `android_main` não. Ligar `webaudio-cpal`/`audio` como
//! estava no Android não daria "erro limpo sem device": daria crash
//! na primeira chamada/story/mini-app. A borda abaixo evita o JNI
//! por construção; o preço é não escolher device (sempre o primário
//! do sistema, que é o comportamento certo p/ chamada/mídia aqui).
//! Quem preferir cpal no Android precisa antes inicializar o
//! ndk-context no `android_main` (ver `android/README.md`).
//!
//! API pública igual nos dois: captura/reprodução 48 kHz mono f32
//! via [`SampleRing`] (pipeline de chamada e áudio de story) e
//! [`start_render_playback`] estéreo por callback (hook do WebAudio
//! do mini-app: o grafo renderiza direto no buffer do device).
//! Erros de dispositivo viram [`MediaError::Device`]; nada aqui
//! panica se não houver placa/permissão.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::pcm::{downmix_to_mono, upmix_from_mono, LinearResampler, SampleRing};
use crate::{MediaError, Result};

#[cfg(not(target_os = "android"))]
fn device_err(what: &str, e: impl std::fmt::Display) -> MediaError {
    MediaError::Device(format!("{what}: {e}"))
}

/// Roteamento da reprodução. Hoje seleciona o performance mode do
/// AAudio (mídia = sistema resampla p/ taxa pedida; voz = baixa
/// latência); usage/content_type do AAudio são API 28 e o minSdk é
/// 26, então volume/routing ficam nos defaults (Media). No desktop
/// o cpal não tem equivalente e o parâmetro é ignorado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackKind {
    /// Mídia (story, WebAudio): alto-falante, volume de mídia.
    Media,
    /// Chamada de voz: volume de comunicação, pode ir p/ earpiece.
    VoiceCommunication,
}

/// Captura rodando: leia do `ring` como [`crate::pcm::PcmSource`].
/// No Android exige `RECORD_AUDIO` concedida em runtime (manifest
/// declara; sem concessão o AAudio entrega silêncio, não erro).
pub struct CpalCapture {
    _stream: StreamHandle,
    pub ring: SampleRing,
    pub device_rate_hz: u32,
    pub device_channels: u16,
    disconnected: Arc<AtomicBool>,
    paused: AtomicBool,
}

impl CpalCapture {
    /// Device desconectou (ex.: fone removido): feche e reabra.
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed)
    }

    /// Pausa a captura no device (mute sem fechar o stream).
    pub fn pause(&self) -> Result<()> {
        backend::pause(&self._stream)?;
        self.paused.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn resume(&self) -> Result<()> {
        backend::resume(&self._stream)?;
        self.paused.store(false, Ordering::Relaxed);
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Descarta o áudio capturado ainda não consumido.
    pub fn flush(&self) -> usize {
        self.ring.clear()
    }
}

/// Reprodução rodando: escreva no `ring` como [`crate::pcm::PcmSink`].
pub struct CpalPlayback {
    _stream: StreamHandle,
    pub ring: SampleRing,
    pub device_rate_hz: u32,
    pub device_channels: u16,
    disconnected: Arc<AtomicBool>,
    paused: AtomicBool,
}

impl CpalPlayback {
    /// Device desconectou (ex.: fone removido): feche e reabra.
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed)
    }

    /// Pausa a reprodução no device (story pausada, chamada em
    /// espera) sem fechar o stream nem perder o ring.
    pub fn pause(&self) -> Result<()> {
        backend::pause(&self._stream)?;
        self.paused.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn resume(&self) -> Result<()> {
        backend::resume(&self._stream)?;
        self.paused.store(false, Ordering::Relaxed);
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Descarta o áudio enfileirado ainda não tocado (seek/pause de
    /// story: o que não tocou volta a ser alimentado pelo player).
    pub fn flush(&self) -> usize {
        self.ring.clear()
    }
}

/// Reprodução estéreo por callback (WebAudio): `render` recebe
/// interleaved L/R f32 na taxa do device e preenche o bloco.
/// Callback é thread de áudio do SO: sem bloquear, sem alocar
/// além do já reservado, lock ocupado = silêncio no bloco.
pub struct RenderPlayback {
    _stream: StreamHandle,
    pub device_rate_hz: u32,
    pub device_channels: u16,
    disconnected: Arc<AtomicBool>,
    paused: AtomicBool,
}

impl RenderPlayback {
    /// Device desconectou (ex.: fone removido): feche e reabra.
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Relaxed)
    }

    /// Pausa a saída do render (mini-app em segundo plano/chamada).
    pub fn pause(&self) -> Result<()> {
        backend::pause(&self._stream)?;
        self.paused.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn resume(&self) -> Result<()> {
        backend::resume(&self._stream)?;
        self.paused.store(false, Ordering::Relaxed);
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
}

pub type RenderFn = Box<dyn FnMut(&mut [f32]) + Send>;

pub fn start_capture() -> Result<CpalCapture> {
    backend::start_capture()
}

/// Captura p/ chamada de voz (mesma borda; no Android exige
/// `RECORD_AUDIO` concedida — sem ela o AAudio entrega silêncio).
pub fn start_voice_capture() -> Result<CpalCapture> {
    backend::start_capture()
}

/// Reprodução p/ chamada de voz ([`PlaybackKind::VoiceCommunication`]:
/// baixa latência no AAudio).
pub fn start_voice_playback() -> Result<CpalPlayback> {
    backend::start_playback(PlaybackKind::VoiceCommunication)
}

/// Reprodução p/ story/mídia ([`PlaybackKind::Media`]).
pub fn start_story_playback() -> Result<CpalPlayback> {
    backend::start_playback(PlaybackKind::Media)
}

/// Captura + reprodução de chamada abertas juntas. Se a reprodução
/// falhar, a captura é fechada (rollback) e o erro sobe — quem
/// prefere degradar um lado só usa as funções individuais.
pub struct CallAudio {
    pub capture: CpalCapture,
    pub playback: CpalPlayback,
}

pub fn start_call_audio() -> Result<CallAudio> {
    let capture = start_voice_capture()?;
    let playback = start_voice_playback()?;
    Ok(CallAudio { capture, playback })
}

/// Reprodução de mídia (story). P/ chamada use
/// [`start_playback_kind`] com [`PlaybackKind::VoiceCommunication`].
pub fn start_playback() -> Result<CpalPlayback> {
    backend::start_playback(PlaybackKind::Media)
}

pub fn start_playback_kind(kind: PlaybackKind) -> Result<CpalPlayback> {
    backend::start_playback(kind)
}

/// Taxa do device de saída padrão, p/ o host criar o grafo WebAudio
/// (e o `sampleRate` do shim JS) já na taxa certa antes de
/// [`start_render_playback`]. `None` = sem device.
pub fn default_output_sample_rate() -> Option<u32> {
    backend::default_output_sample_rate()
}

/// Abre a saída padrão pedindo `sample_rate_hz` estéreo f32 e chama
/// `render` por bloco. Se o device abrir noutra taxa, quem manda é
/// [`RenderPlayback::device_rate_hz`] (sonde antes com
/// [`default_output_sample_rate`] e crie o grafo nela).
pub fn start_render_playback(sample_rate_hz: u32, render: RenderFn) -> Result<RenderPlayback> {
    backend::start_render_playback(sample_rate_hz.max(1), render)
}

/// Adapta um estado compartilhado `Arc<Mutex<T>>` p/ [`RenderFn`]:
/// lock ocupado na callback de áudio = silêncio naquele bloco,
/// nunca bloqueio. É o hook do WebAudio do mini-app sem depender
/// dele: o grafo dele é `Arc<Mutex<AudioGraph>>` com
/// `render(&mut self, &mut [f32])` público, então o host liga
/// `start_shared_render_playback(rate, graph, |g, out| g.render(out))`
/// — no Android isso sai pelo AAudio direto (sem o host JNI do
/// cpal), no desktop pelo cpal.
pub fn shared_render_fn<T: Send + 'static>(
    shared: Arc<Mutex<T>>,
    render: impl Fn(&mut T, &mut [f32]) + Send + 'static,
) -> RenderFn {
    Box::new(move |out: &mut [f32]| match shared.try_lock() {
        Ok(mut guard) => render(&mut guard, out),
        Err(_) => out.fill(0.0),
    })
}

/// [`start_render_playback`] direto do estado compartilhado
/// (ver [`shared_render_fn`]).
pub fn start_shared_render_playback<T: Send + 'static>(
    sample_rate_hz: u32,
    shared: Arc<Mutex<T>>,
    render: impl Fn(&mut T, &mut [f32]) + Send + 'static,
) -> Result<RenderPlayback> {
    start_render_playback(sample_rate_hz, shared_render_fn(shared, render))
}

/// Saída real do WebAudio (mini-app): mesmo hook de
/// [`start_render_playback`], nome explícito p/ o host.
pub fn start_webaudio_render_playback(
    sample_rate_hz: u32,
    render: RenderFn,
) -> Result<RenderPlayback> {
    start_render_playback(sample_rate_hz, render)
}

/// Puxa mono 48k suficiente p/ encher `frames` do dispositivo.
fn fill_mono(
    frames: usize,
    rate: u32,
    ring: &SampleRing,
    resampler: &mut LinearResampler,
    mono48: &mut Vec<f32>,
    mono_dev: &mut Vec<f32>,
) {
    let need48 = ((frames as u64 * 48_000) / u64::from(rate.max(1))) as usize + 2;
    if mono48.len() < need48 {
        mono48.resize(need48, 0.0);
    }
    let got = ring.pop_into(&mut mono48[..need48]);
    mono48[got..need48].fill(0.0);
    mono_dev.clear();
    resampler.process(&mono48[..need48], mono_dev);
    mono_dev.resize(frames, 0.0);
}

/// Escreve estéreo interleaved num buffer do device com `channels`
/// canais convertendo cada amostra (canais extras = silêncio,
/// mono = média L/R).
fn write_stereo<T: Copy>(
    data: &mut [T],
    stereo: &[f32],
    channels: usize,
    zero: T,
    convert: impl Fn(f32) -> T,
) {
    let ch = channels.max(1);
    for (i, frame) in data.chunks_mut(ch).enumerate() {
        let left = stereo.get(i * 2).copied().unwrap_or(0.0);
        let right = stereo.get(i * 2 + 1).copied().unwrap_or(left);
        for (c, slot) in frame.iter_mut().enumerate() {
            *slot = match (ch, c) {
                (1, _) => convert((left + right) * 0.5),
                (_, 0) => convert(left),
                (_, 1) => convert(right),
                _ => zero,
            };
        }
    }
}

fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

// ---------------------------------------------------------------------------
// Desktop: cpal
// ---------------------------------------------------------------------------
#[cfg(not(target_os = "android"))]
use desktop as backend;
#[cfg(not(target_os = "android"))]
type StreamHandle = cpal::Stream;

#[cfg(not(target_os = "android"))]
mod desktop {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::SampleFormat;

    pub fn pause(stream: &StreamHandle) -> Result<()> {
        stream.pause().map_err(|e| device_err("pause", e))
    }

    pub fn resume(stream: &StreamHandle) -> Result<()> {
        stream.play().map_err(|e| device_err("play", e))
    }

    pub fn start_capture() -> Result<CpalCapture> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| MediaError::Device("sem dispositivo de entrada padrão".into()))?;
        let supported = device
            .default_input_config()
            .map_err(|e| device_err("config de entrada", e))?;
        let channels = supported.channels();
        let rate = supported.sample_rate();
        let ring = SampleRing::new(200);
        let ring_cb = ring.clone_handle();
        let config = supported.config();
        let mut mono = Vec::new();
        let mut resampled = Vec::new();
        let mut resampler = LinearResampler::new(rate, 48_000);
        let err_fn = |e| eprintln!("callmedia captura: {e}");
        let stream = match supported.sample_format() {
            SampleFormat::F32 => device.build_input_stream(
                config,
                move |data: &[f32], _| {
                    downmix_to_mono(data, channels as usize, &mut mono);
                    resampled.clear();
                    resampler.process(&mono, &mut resampled);
                    ring_cb.push(&resampled);
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    let floats: Vec<f32> = data.iter().map(|s| f32::from(*s) / 32768.0).collect();
                    downmix_to_mono(&floats, channels as usize, &mut mono);
                    resampled.clear();
                    resampler.process(&mono, &mut resampled);
                    ring_cb.push(&resampled);
                },
                err_fn,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    let floats: Vec<f32> = data
                        .iter()
                        .map(|s| (f32::from(*s) - 32768.0) / 32768.0)
                        .collect();
                    downmix_to_mono(&floats, channels as usize, &mut mono);
                    resampled.clear();
                    resampler.process(&mono, &mut resampled);
                    ring_cb.push(&resampled);
                },
                err_fn,
                None,
            ),
            other => {
                return Err(MediaError::Device(format!(
                    "formato de captura não suportado: {other:?}"
                )))
            }
        }
        .map_err(|e| device_err("build_input_stream", e))?;
        stream.play().map_err(|e| device_err("play captura", e))?;
        Ok(CpalCapture {
            _stream: stream,
            ring,
            device_rate_hz: rate,
            device_channels: channels,
            disconnected: Arc::new(AtomicBool::new(false)),
            paused: AtomicBool::new(false),
        })
    }

    pub fn start_playback(_kind: PlaybackKind) -> Result<CpalPlayback> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| MediaError::Device("sem dispositivo de saída padrão".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| device_err("config de saída", e))?;
        let channels = supported.channels();
        let rate = supported.sample_rate();
        let ring = SampleRing::new(200);
        let ring_cb = ring.clone_handle();
        let config = supported.config();
        let mut resampler = LinearResampler::new(48_000, rate);
        let mut mono48 = vec![0.0f32; 8192];
        let mut mono_dev = Vec::new();
        let mut interleaved = Vec::new();
        let err_fn = |e| eprintln!("callmedia reprodução: {e}");
        let stream = match supported.sample_format() {
            SampleFormat::F32 => device.build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    let frames = data.len() / channels.max(1) as usize;
                    fill_mono(
                        frames,
                        rate,
                        &ring_cb,
                        &mut resampler,
                        &mut mono48,
                        &mut mono_dev,
                    );
                    upmix_from_mono(&mono_dev, channels as usize, &mut interleaved);
                    let n = interleaved.len().min(data.len());
                    data[..n].copy_from_slice(&interleaved[..n]);
                    data[n..].fill(0.0);
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    let frames = data.len() / channels.max(1) as usize;
                    fill_mono(
                        frames,
                        rate,
                        &ring_cb,
                        &mut resampler,
                        &mut mono48,
                        &mut mono_dev,
                    );
                    upmix_from_mono(&mono_dev, channels as usize, &mut interleaved);
                    for (dst, src) in data.iter_mut().zip(interleaved.iter()) {
                        *dst = f32_to_i16(*src);
                    }
                },
                err_fn,
                None,
            ),
            other => {
                return Err(MediaError::Device(format!(
                    "formato de reprodução não suportado: {other:?}"
                )))
            }
        }
        .map_err(|e| device_err("build_output_stream", e))?;
        stream
            .play()
            .map_err(|e| device_err("play reprodução", e))?;
        Ok(CpalPlayback {
            _stream: stream,
            ring,
            device_rate_hz: rate,
            device_channels: channels,
            disconnected: Arc::new(AtomicBool::new(false)),
            paused: AtomicBool::new(false),
        })
    }

    pub fn default_output_sample_rate() -> Option<u32> {
        let device = cpal::default_host().default_output_device()?;
        let config = device.default_output_config().ok()?;
        Some(config.sample_rate())
    }

    pub fn start_render_playback(
        _sample_rate_hz: u32,
        mut render: RenderFn,
    ) -> Result<RenderPlayback> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| MediaError::Device("sem dispositivo de saída padrão".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| device_err("config de saída", e))?;
        let channels = supported.channels();
        let rate = supported.sample_rate();
        let config = supported.config();
        let err_fn = |e| eprintln!("callmedia render: {e}");
        let mut stereo: Vec<f32> = Vec::new();
        let stream = match supported.sample_format() {
            SampleFormat::F32 => device.build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    let frames = data.len() / channels.max(1) as usize;
                    stereo.clear();
                    stereo.resize(frames * 2, 0.0);
                    render(&mut stereo);
                    write_stereo(data, &stereo, channels as usize, 0.0, |s| s);
                },
                err_fn,
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    let frames = data.len() / channels.max(1) as usize;
                    stereo.clear();
                    stereo.resize(frames * 2, 0.0);
                    render(&mut stereo);
                    write_stereo(data, &stereo, channels as usize, 0, f32_to_i16);
                },
                err_fn,
                None,
            ),
            other => {
                return Err(MediaError::Device(format!(
                    "formato de reprodução não suportado: {other:?}"
                )))
            }
        }
        .map_err(|e| device_err("build_output_stream", e))?;
        stream.play().map_err(|e| device_err("play render", e))?;
        Ok(RenderPlayback {
            _stream: stream,
            device_rate_hz: rate,
            device_channels: channels,
            disconnected: Arc::new(AtomicBool::new(false)),
            paused: AtomicBool::new(false),
        })
    }
}

// ---------------------------------------------------------------------------
// Android: AAudio direto via crate `ndk` (libaaudio do SO, sem JNI)
// ---------------------------------------------------------------------------
#[cfg(target_os = "android")]
use aaudio_edge as backend;
#[cfg(target_os = "android")]
type StreamHandle = aaudio_edge::StreamHandle;

#[cfg(target_os = "android")]
mod aaudio_edge {
    use super::*;
    // Sem usage/content_type/input_preset: são setters API 28 da
    // libaaudio e o minSdk é 26 (símbolo ausente = .so não carrega
    // em API 26/27). Defaults do AAudio valem (Media/Music/Generic);
    // subir minSdk p/ 28 + feature api-level-28 do ndk libera os três.
    use ndk::audio::{
        AudioCallbackResult, AudioDirection, AudioError, AudioFormat, AudioPerformanceMode,
        AudioStream, AudioStreamBuilder,
    };
    use std::ffi::c_void;

    /// `AudioStream` do ndk não é `Send` (NonNull cru). As funções de
    /// controle do AAudio são chamáveis de qualquer thread (é o que
    /// o host AAudio do cpal assume também); aqui só o dono chama
    /// start/stop/close, e a callback nunca toca este handle.
    pub struct StreamHandle(AudioStream);
    // SAFETY: ver acima; sem `Sync` de propósito.
    unsafe impl Send for StreamHandle {}

    impl StreamHandle {
        fn pause(&self) -> Result<()> {
            self.0
                .request_pause()
                .map_err(|e| aaudio_err("requestPause", e))
        }

        fn resume(&self) -> Result<()> {
            self.0
                .request_start()
                .map_err(|e| aaudio_err("requestStart", e))
        }
    }

    pub fn pause(stream: &StreamHandle) -> Result<()> {
        stream.pause()
    }

    pub fn resume(stream: &StreamHandle) -> Result<()> {
        stream.resume()
    }

    impl Drop for StreamHandle {
        fn drop(&mut self) {
            // Parar antes do close do ndk (que dá unwrap no status):
            // stream parado fecha limpo mesmo após desconexão.
            let _ = self.0.request_stop();
        }
    }

    fn aaudio_err(what: &str, e: AudioError) -> MediaError {
        MediaError::Device(format!("{what}: AAudio {}", e.to_text()))
    }

    fn error_callback(
        disconnected: Arc<AtomicBool>,
        what: &'static str,
    ) -> ndk::audio::AudioStreamErrorCallback {
        Box::new(move |_stream, err| {
            eprintln!("callmedia {what} AAudio: {}", err.to_text());
            if err == AudioError::Disconnected {
                disconnected.store(true, Ordering::Relaxed);
            }
        })
    }

    /// Estado preguiçoso da callback: taxa/canais reais só existem
    /// depois do open, então o resampler nasce na 1ª callback a
    /// partir das propriedades do stream.
    struct CaptureState {
        ring: SampleRing,
        resampler: Option<LinearResampler>,
        mono: Vec<f32>,
        floats: Vec<f32>,
        resampled: Vec<f32>,
    }

    pub fn start_capture() -> Result<CpalCapture> {
        let ring = SampleRing::new(200);
        let disconnected = Arc::new(AtomicBool::new(false));
        let mut state = CaptureState {
            ring: ring.clone_handle(),
            resampler: None,
            mono: Vec::new(),
            floats: Vec::new(),
            resampled: Vec::new(),
        };
        let builder = AudioStreamBuilder::new()
            .map_err(|e| aaudio_err("createStreamBuilder captura", e))?
            .direction(AudioDirection::Input)
            .sample_rate(48_000)
            .channel_count(1)
            .format(AudioFormat::PCM_Float)
            .performance_mode(AudioPerformanceMode::LowLatency)
            .error_callback(error_callback(Arc::clone(&disconnected), "captura"))
            .data_callback(Box::new(move |stream, data, num_frames| {
                capture_callback(&mut state, stream, data, num_frames)
            }));
        let stream = builder
            .open_stream()
            .map_err(|e| aaudio_err("openStream captura (RECORD_AUDIO concedida?)", e))?;
        let (rate, channels) = stream_props(&stream)?;
        stream
            .request_start()
            .map_err(|e| aaudio_err("requestStart captura", e))?;
        Ok(CpalCapture {
            _stream: StreamHandle(stream),
            ring,
            device_rate_hz: rate,
            device_channels: channels,
            disconnected,
            paused: AtomicBool::new(false),
        })
    }

    fn capture_callback(
        state: &mut CaptureState,
        stream: &AudioStream,
        data: *mut c_void,
        num_frames: i32,
    ) -> AudioCallbackResult {
        let (frames, channels, format) = match callback_shape(stream, data, num_frames) {
            Some(shape) => shape,
            None => return AudioCallbackResult::Continue,
        };
        let resampler = state
            .resampler
            .get_or_insert_with(|| LinearResampler::new(stream_rate(stream), 48_000));
        match format {
            AudioFormat::PCM_Float => {
                // SAFETY: AAudio garante `frames*channels` f32 em
                // `data` durante a callback (formato conferido).
                let samples =
                    unsafe { std::slice::from_raw_parts(data.cast::<f32>(), frames * channels) };
                downmix_to_mono(samples, channels, &mut state.mono);
            }
            AudioFormat::PCM_I16 => {
                // SAFETY: idem, i16.
                let samples =
                    unsafe { std::slice::from_raw_parts(data.cast::<i16>(), frames * channels) };
                state.floats.clear();
                state
                    .floats
                    .extend(samples.iter().map(|s| f32::from(*s) / 32768.0));
                downmix_to_mono(&state.floats, channels, &mut state.mono);
            }
            _ => return AudioCallbackResult::Continue,
        }
        state.resampled.clear();
        resampler.process(&state.mono, &mut state.resampled);
        state.ring.push(&state.resampled);
        AudioCallbackResult::Continue
    }

    struct PlaybackState {
        ring: SampleRing,
        resampler: Option<LinearResampler>,
        mono48: Vec<f32>,
        mono_dev: Vec<f32>,
        interleaved: Vec<f32>,
    }

    pub fn start_playback(kind: PlaybackKind) -> Result<CpalPlayback> {
        let ring = SampleRing::new(200);
        let disconnected = Arc::new(AtomicBool::new(false));
        let mut state = PlaybackState {
            ring: ring.clone_handle(),
            resampler: None,
            mono48: vec![0.0; 8192],
            mono_dev: Vec::new(),
            interleaved: Vec::new(),
        };
        let performance = match kind {
            PlaybackKind::Media => AudioPerformanceMode::None,
            PlaybackKind::VoiceCommunication => AudioPerformanceMode::LowLatency,
        };
        let builder = AudioStreamBuilder::new()
            .map_err(|e| aaudio_err("createStreamBuilder reprodução", e))?
            .direction(AudioDirection::Output)
            .sample_rate(48_000)
            .channel_count(1)
            .format(AudioFormat::PCM_Float)
            .performance_mode(performance)
            .error_callback(error_callback(Arc::clone(&disconnected), "reprodução"))
            .data_callback(Box::new(move |stream, data, num_frames| {
                playback_callback(&mut state, stream, data, num_frames)
            }));
        let stream = builder
            .open_stream()
            .map_err(|e| aaudio_err("openStream reprodução", e))?;
        let (rate, channels) = stream_props(&stream)?;
        stream
            .request_start()
            .map_err(|e| aaudio_err("requestStart reprodução", e))?;
        Ok(CpalPlayback {
            _stream: StreamHandle(stream),
            ring,
            device_rate_hz: rate,
            device_channels: channels,
            disconnected,
            paused: AtomicBool::new(false),
        })
    }

    fn playback_callback(
        state: &mut PlaybackState,
        stream: &AudioStream,
        data: *mut c_void,
        num_frames: i32,
    ) -> AudioCallbackResult {
        let (frames, channels, format) = match callback_shape(stream, data, num_frames) {
            Some(shape) => shape,
            None => return AudioCallbackResult::Continue,
        };
        let rate = stream_rate(stream);
        let resampler = state
            .resampler
            .get_or_insert_with(|| LinearResampler::new(48_000, rate));
        fill_mono(
            frames,
            rate,
            &state.ring,
            resampler,
            &mut state.mono48,
            &mut state.mono_dev,
        );
        upmix_from_mono(&state.mono_dev, channels, &mut state.interleaved);
        write_device(data, frames, channels, format, &state.interleaved);
        AudioCallbackResult::Continue
    }

    pub fn default_output_sample_rate() -> Option<u32> {
        // Sonda abrindo e fechando um stream de saída sem callback:
        // AAudio não expõe a taxa nativa sem stream (sem JNI).
        let stream = AudioStreamBuilder::new()
            .ok()?
            .direction(AudioDirection::Output)
            .format(AudioFormat::PCM_Float)
            .open_stream()
            .ok()?;
        let rate = stream.sample_rate();
        if rate > 0 {
            Some(rate as u32)
        } else {
            None
        }
    }

    pub fn start_render_playback(
        sample_rate_hz: u32,
        mut render: RenderFn,
    ) -> Result<RenderPlayback> {
        let disconnected = Arc::new(AtomicBool::new(false));
        let mut stereo: Vec<f32> = Vec::new();
        let builder = AudioStreamBuilder::new()
            .map_err(|e| aaudio_err("createStreamBuilder render", e))?
            .direction(AudioDirection::Output)
            .sample_rate(sample_rate_hz.min(i32::MAX as u32) as i32)
            .channel_count(2)
            .format(AudioFormat::PCM_Float)
            .error_callback(error_callback(Arc::clone(&disconnected), "render"))
            .data_callback(Box::new(move |stream, data, num_frames| {
                let (frames, channels, format) = match callback_shape(stream, data, num_frames) {
                    Some(shape) => shape,
                    None => return AudioCallbackResult::Continue,
                };
                stereo.clear();
                stereo.resize(frames * 2, 0.0);
                render(&mut stereo);
                // SAFETY: AAudio garante `frames*channels` amostras
                // do formato conferido em `data` durante a callback.
                match format {
                    AudioFormat::PCM_Float => {
                        let out = unsafe {
                            std::slice::from_raw_parts_mut(data.cast::<f32>(), frames * channels)
                        };
                        write_stereo(out, &stereo, channels, 0.0, |s| s);
                    }
                    AudioFormat::PCM_I16 => {
                        let out = unsafe {
                            std::slice::from_raw_parts_mut(data.cast::<i16>(), frames * channels)
                        };
                        write_stereo(out, &stereo, channels, 0, f32_to_i16);
                    }
                    _ => {}
                }
                AudioCallbackResult::Continue
            }));
        let stream = builder
            .open_stream()
            .map_err(|e| aaudio_err("openStream render", e))?;
        let (rate, channels) = stream_props(&stream)?;
        stream
            .request_start()
            .map_err(|e| aaudio_err("requestStart render", e))?;
        Ok(RenderPlayback {
            _stream: StreamHandle(stream),
            device_rate_hz: rate,
            device_channels: channels,
            disconnected,
            paused: AtomicBool::new(false),
        })
    }

    fn stream_rate(stream: &AudioStream) -> u32 {
        let rate = stream.sample_rate();
        if rate > 0 {
            rate as u32
        } else {
            48_000
        }
    }

    fn stream_props(stream: &AudioStream) -> Result<(u32, u16)> {
        let channels = stream.channel_count();
        if channels <= 0 || channels > 64 {
            return Err(MediaError::Device(format!(
                "AAudio abriu com canais inválidos: {channels}"
            )));
        }
        match stream.format() {
            AudioFormat::PCM_Float | AudioFormat::PCM_I16 => {}
            other => {
                return Err(MediaError::Device(format!(
                    "AAudio abriu com formato não suportado: {other:?}"
                )))
            }
        }
        Ok((stream_rate(stream), channels as u16))
    }

    /// Forma do buffer da callback, ou `None` p/ ignorar o bloco
    /// (ponteiro nulo/frames inválidos nunca viram panic).
    fn callback_shape(
        stream: &AudioStream,
        data: *mut c_void,
        num_frames: i32,
    ) -> Option<(usize, usize, AudioFormat)> {
        if data.is_null() || num_frames <= 0 {
            return None;
        }
        let channels = stream.channel_count();
        if channels <= 0 || channels > 64 {
            return None;
        }
        Some((num_frames as usize, channels as usize, stream.format()))
    }

    fn write_device(
        data: *mut c_void,
        frames: usize,
        channels: usize,
        format: AudioFormat,
        interleaved: &[f32],
    ) {
        // SAFETY: AAudio garante `frames*channels` amostras do
        // formato conferido em `data` durante a callback.
        match format {
            AudioFormat::PCM_Float => {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<f32>(), frames * channels)
                };
                let n = interleaved.len().min(out.len());
                out[..n].copy_from_slice(&interleaved[..n]);
                out[n..].fill(0.0);
            }
            AudioFormat::PCM_I16 => {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(data.cast::<i16>(), frames * channels)
                };
                out.fill(0);
                for (dst, src) in out.iter_mut().zip(interleaved.iter()) {
                    *dst = f32_to_i16(*src);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_render_fn_renderiza_e_lock_ocupado_eh_silencio() {
        // Mesmo formato do SharedGraph do mini-app: Arc<Mutex<T>>
        // com render(&mut self, &mut [f32]).
        struct Graph(f32);
        impl Graph {
            fn render(&mut self, out: &mut [f32]) {
                out.fill(self.0);
            }
        }
        let graph = Arc::new(Mutex::new(Graph(0.5)));
        let mut render = shared_render_fn(Arc::clone(&graph), |g: &mut Graph, out| g.render(out));
        let mut out = [0.0f32; 4];
        render(&mut out);
        assert_eq!(out, [0.5; 4]);
        // UI segurando o lock: callback não bloqueia, sai silêncio.
        let _held = graph.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = [1.0f32; 4];
        render(&mut out);
        assert_eq!(out, [0.0; 4]);
    }

    #[test]
    fn write_stereo_mono_eh_media() {
        let mut out = [0.0f32; 2];
        write_stereo(&mut out, &[1.0, -1.0, 0.5, 0.5], 1, 0.0, |s| s);
        assert_eq!(out, [0.0, 0.5]);
    }

    #[test]
    fn write_stereo_canais_extras_silencio() {
        let mut out = [9i16; 8];
        write_stereo(&mut out, &[1.0, -1.0, 0.0, 0.0], 4, 0, f32_to_i16);
        assert_eq!(out, [32767, -32767, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn write_stereo_buffer_curto_nao_panica() {
        let mut out = [0.0f32; 3];
        write_stereo(&mut out, &[0.25], 2, 0.0, |s| s);
        assert_eq!(out, [0.25, 0.25, 0.0]);
    }

    #[test]
    fn fill_mono_sem_dados_eh_silencio_no_tamanho() {
        let ring = SampleRing::new(200);
        let mut resampler = LinearResampler::new(48_000, 44_100);
        let mut mono48 = vec![1.0; 16];
        let mut mono_dev = Vec::new();
        fill_mono(
            441,
            44_100,
            &ring,
            &mut resampler,
            &mut mono48,
            &mut mono_dev,
        );
        assert_eq!(mono_dev.len(), 441);
        assert!(mono_dev.iter().all(|s| *s == 0.0));
    }
}

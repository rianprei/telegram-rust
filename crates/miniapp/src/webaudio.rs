//! Web Audio (subset) + `<audio>` básico, 100% Rust puro.
//!
//! ## Por que não a crate `web-audio-api`
//! Avaliada (orottier/web-audio-api-rs): com `default-features = false`
//! e sem a feature `cubeb` ela **não** puxa C além do cpal/OS — é Rust
//! puro sobre cpal + symphonia. Mesmo assim foi rejeitada aqui:
//! ~786 mil linhas de dependências (creek/rubato/realfft/…), versões
//! próprias de cpal/symphonia (duplicaria as do workspace), decoders
//! symphonia todos incondicionais, e ela é dona do device/thread de
//! render — o que impede o ducking/mixagem com a chamada e o controle
//! de quando o grafo roda. Este módulo é o subset próprio: oscillator,
//! buffer source, gain, biquad (RBJ), analyser (FFT radix-2 própria),
//! stereo panner, delay, constant source, automação de `AudioParam`
//! e elemento `<audio>`, renderizando em blocos de 128 frames
//! (quantum da spec) sem nenhum device — testável offline.
//!
//! ## Modelo (igual ao canvas 2D)
//! O JS (shim em [`WEBAUDIO_JS_SHIM`]) grava comandos JSON e os manda
//! como mutação `kind:"audio"` no sync do motor; aqui eles são
//! validados (tetos, números finitos, ids conhecidos) e aplicados ao
//! grafo. O host renderiza chamando [`AudioGraph::render`] — direto,
//! ou via borda cpal atrás da feature `webaudio-cpal` (único FFI, o
//! mesmo já aceito no callmedia). Decode de `decodeAudioData`/`<audio>`:
//! WAV PCM/float com parser próprio (sempre), MP3/Ogg-Vorbis/FLAC/AAC
//! via symphonia (Rust puro, dependência obrigatória desde o `<video>`;
//! `default-features = false`, sem `opt-simd`).
//!
//! ## Ducking com chamada
//! [`AudioGraph::set_call_active`] abaixa o master com rampas
//! attack/release ([`Ducking`]) ou suspende o grafo, conforme a
//! política. O app/callmedia chama isso ao entrar/sair de chamada;
//! o mini app não percebe (currentTime congela só na política Pause).
//!
//! Nós: oscillator, buffer/constant source, gain, biquad, analyser,
//! stereo panner, delay, `<audio>`, **WaveShaper, DynamicsCompressor,
//! IIRFilter, Convolver** (convolução particionada overlap-save FFT,
//! ver [`PartitionedConvolver`]), **PannerNode 3D** (`equalpower` e
//! `HRTF` — convolução binaural com HRIR sintético paramétrico, ver
//! [`hrtf_hrir`]; não é dataset medido), **ChannelSplitter/Merger**
//! (com índices de saída/entrada no `connect`), `connect(AudioParam)`,
//! **MediaStreamSource/Destination** (filas host-fed/host-drained; sem
//! mic real) e **AudioWorklet** (ver abaixo).
//!
//! ## AudioWorklet
//! Um `AudioWorkletGlobalScope` Boa **isolado numa thread própria**
//! por grafo (sem DOM/window/fetch; só `sampleRate`, `currentTime`,
//! `currentFrame`, `registerProcessor`, `AudioWorkletProcessor`,
//! `console` mínimo). O render manda um quantum de 128 frames por
//! pedido e espera a resposta com timeout: processador que trava
//! (loop infinito morre no limite de iterações do Boa; estouro do
//! timeout envenena o escopo) vira silêncio + evento de erro, nunca
//! congela o grafo. `parameterDescriptors` (a-rate/k-rate), `port`
//! bidirecional e `processorOptions`/`parameterData` funcionam;
//! dados do `port` são JSON-safe (sem transfer de ArrayBuffer);
//! 1 entrada e 1 saída por nó (opções além disso são clampadas).
//! Posição/orientação do Panner e do listener são k-rate por bloco
//! de render (automação fina dentro do quantum não é interpolada).
//! `audioWorklet.addModule(data:...)` resolve pelo evento
//! [`AudioAuxEvent::WorkletModuleLoaded`]; URL http/blob exige o
//! hook do engine (abaixo).
//!
//! ## Hooks que o engine precisa ligar (não editados aqui)
//! 1. Drenar [`AudioGraph::take_aux_events`] no sync e entregar no
//!    JS: `__audio_worklet_message(nodeId, json)`,
//!    `__audio_worklet_error(nodeId, mensagem)`,
//!    `__audio_worklet_module(moduleId, ok, erro)`.
//! 2. Mutação `kind:"audioWorkletModule"`, `value` = JSON
//!    `{"id":N,"url":"..."}`: buscar o módulo same-host (mesma
//!    política do `audioSrc`; `blob:` pelo registro de Blob URLs) e
//!    aplicar `{"op":"workletModule","moduleId":N,"code":"..."}` no
//!    grafo — ou, em falha de rede, chamar
//!    `__audio_worklet_module(N, false, erro)` direto.
//! 3. Opcional: empurrar `__audio_reduction(nodeId, dB)` a partir de
//!    [`AudioGraph::compressor_reduction`] p/ `node.reduction` vivo.
//!
//! Não suportado (declarado, sem fingir): `OfflineAudioContext` (o
//! render offline existe aqui, o shim JS não expõe — um segundo
//! grafo/destination exigiria namespace próprio), ScriptProcessor
//! (deprecado na spec), mic real em MediaStreamSource (a fila é
//! alimentada pelo host via [`AudioGraph::push_media_stream_samples`]),
//! mais de 2 canais (splitter/merger e grafo são estéreo;
//! saídas/entradas além de 2 são silêncio/descartadas), feedback
//! com delay (ciclo
//! vira silêncio), `AudioListener` conectável via `connect(param)`
//! (automação dos params do listener funciona).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

pub const MAX_AUDIO_NODES: usize = 512;
pub const MAX_AUDIO_BUFFERS: usize = 64;
/// Teto de amostras por buffer (todos os canais): ~5,7 min estéreo 48k.
pub const MAX_BUFFER_SAMPLES: usize = 33_554_432;
pub const MAX_COMMANDS_PER_BATCH: usize = 4096;
pub const RENDER_QUANTUM: usize = 128;
pub const DESTINATION_ID: u32 = 0;
/// Teto de frames da resposta ao impulso do ConvolverNode (~2,7 s a
/// 48 kHz, já reamostrada p/ a taxa do contexto). Acima disso a IR é
/// truncada (declarado; reverb mais longo que isso é raro em mini app
/// e o custo de memória da convolução particionada é linear na IR).
pub const MAX_CONVOLVER_IR_FRAMES: usize = 131_072;
/// Teto do código de um módulo AudioWorklet e de módulos por grafo.
pub const MAX_WORKLET_MODULE_BYTES: usize = 1024 * 1024;
pub const MAX_WORKLET_MODULES: usize = 32;
/// Fila do MediaStreamDestination/Source (frames estéreo, ~10 s).
pub const MAX_MEDIA_STREAM_FRAMES: usize = 480_000;

fn finite(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}
fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    finite(v, lo).clamp(lo, hi)
}

// ---------------------------------------------------------------------------
// AudioParam + automação
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum AutomationEvent {
    SetValue {
        value: f64,
        time: f64,
    },
    LinearRamp {
        value: f64,
        end_time: f64,
    },
    ExponentialRamp {
        value: f64,
        end_time: f64,
    },
    SetTarget {
        target: f64,
        start_time: f64,
        time_constant: f64,
    },
    SetValueCurve {
        values: Vec<f64>,
        start_time: f64,
        duration: f64,
    },
}

impl AutomationEvent {
    fn time(&self) -> f64 {
        match *self {
            AutomationEvent::SetValue { time, .. } => time,
            AutomationEvent::LinearRamp { end_time, .. } => end_time,
            AutomationEvent::ExponentialRamp { end_time, .. } => end_time,
            AutomationEvent::SetTarget { start_time, .. } => start_time,
            AutomationEvent::SetValueCurve { start_time, .. } => start_time,
        }
    }
}

/// Parâmetro automatizável. `value` é o valor intrínseco (setter JS);
/// eventos têm precedência a partir dos seus tempos (spec, simplificada:
/// rampa sem evento anterior parte do valor intrínseco no tempo 0).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioParam {
    pub value: f64,
    pub default_value: f64,
    pub min_value: f64,
    pub max_value: f64,
    events: Vec<AutomationEvent>,
}

impl AudioParam {
    pub fn new(default_value: f64, min_value: f64, max_value: f64) -> Self {
        AudioParam {
            value: default_value,
            default_value,
            min_value,
            max_value,
            events: Vec::new(),
        }
    }
    fn norm(&self, v: f64) -> f64 {
        clamp(v, self.min_value, self.max_value)
    }
    pub fn set_value(&mut self, v: f64) {
        self.value = self.norm(v);
    }
    fn insert(&mut self, ev: AutomationEvent) {
        // Mantém ordenado por tempo; teto anti-abuso.
        if self.events.len() >= 1024 {
            self.events.remove(0);
        }
        let t = ev.time();
        let pos = self
            .events
            .iter()
            .position(|e| e.time() > t)
            .unwrap_or(self.events.len());
        self.events.insert(pos, ev);
    }
    pub fn set_value_at_time(&mut self, value: f64, time: f64) {
        let value = self.norm(value);
        self.insert(AutomationEvent::SetValue {
            value,
            time: finite(time, 0.0).max(0.0),
        });
    }
    pub fn linear_ramp_to_value_at_time(&mut self, value: f64, end_time: f64) {
        let value = self.norm(value);
        self.insert(AutomationEvent::LinearRamp {
            value,
            end_time: finite(end_time, 0.0).max(0.0),
        });
    }
    pub fn exponential_ramp_to_value_at_time(&mut self, value: f64, end_time: f64) {
        // Spec: valor 0 ou troca de sinal é erro; aqui clampa p/ epsilon
        // com o sinal do alvo (nunca NaN no render).
        let mut value = self.norm(value);
        if value == 0.0 {
            value = 0.000_001;
        }
        self.insert(AutomationEvent::ExponentialRamp {
            value,
            end_time: finite(end_time, 0.0).max(0.0),
        });
    }
    pub fn set_target_at_time(&mut self, target: f64, start_time: f64, time_constant: f64) {
        let target = self.norm(target);
        self.insert(AutomationEvent::SetTarget {
            target,
            start_time: finite(start_time, 0.0).max(0.0),
            time_constant: clamp(time_constant, 0.0, 60.0),
        });
    }
    pub fn set_value_curve_at_time(&mut self, values: Vec<f64>, start_time: f64, duration: f64) {
        if values.is_empty() || values.len() > 8192 {
            return;
        }
        let values: Vec<f64> = values.into_iter().map(|v| self.norm(v)).collect();
        self.insert(AutomationEvent::SetValueCurve {
            values,
            start_time: finite(start_time, 0.0).max(0.0),
            duration: clamp(duration, 0.0, 3600.0),
        });
    }
    pub fn cancel_scheduled_values(&mut self, start_time: f64) {
        self.events.retain(|e| e.time() < start_time);
    }
    pub fn cancel_and_hold_at_time(&mut self, time: f64) {
        let held = self.value_at(time);
        self.cancel_scheduled_values(time);
        self.set_value_at_time(held, time);
    }

    /// Valor no tempo `t` (segundos do contexto).
    pub fn value_at(&self, t: f64) -> f64 {
        let mut current = self.value;
        let mut current_time = 0.0f64;
        for ev in &self.events {
            match ev {
                AutomationEvent::SetValue { value, time } => {
                    if t < *time {
                        return current;
                    }
                    current = *value;
                    current_time = *time;
                }
                AutomationEvent::LinearRamp { value, end_time } => {
                    if t < *end_time {
                        if *end_time <= current_time {
                            return *value;
                        }
                        let f = (t - current_time) / (end_time - current_time);
                        return current + (value - current) * f.clamp(0.0, 1.0);
                    }
                    current = *value;
                    current_time = *end_time;
                }
                AutomationEvent::ExponentialRamp { value, end_time } => {
                    if t < *end_time {
                        if *end_time <= current_time || current == 0.0 {
                            return *value;
                        }
                        // Sinal trocado: spec proíbe; cai p/ linear.
                        if (current > 0.0) != (*value > 0.0) {
                            let f = (t - current_time) / (end_time - current_time);
                            return current + (value - current) * f.clamp(0.0, 1.0);
                        }
                        let f = (t - current_time) / (end_time - current_time);
                        return current * (value / current).powf(f.clamp(0.0, 1.0));
                    }
                    current = *value;
                    current_time = *end_time;
                }
                AutomationEvent::SetTarget {
                    target,
                    start_time,
                    time_constant,
                } => {
                    if t < *start_time {
                        return current;
                    }
                    if *time_constant <= 0.0 {
                        current = *target;
                    } else {
                        let k = (-(t - start_time) / time_constant).exp();
                        current = target + (current - target) * k;
                    }
                    current_time = t;
                    // Eventos seguintes partem daqui; continua o loop
                    // com `current` já avaliado em t (aproximação: um
                    // SetTarget seguido de rampa parte do valor em t).
                    if self.events.last().map(|e| e.time()) == Some(ev.time()) {
                        return current;
                    }
                }
                AutomationEvent::SetValueCurve {
                    values,
                    start_time,
                    duration,
                } => {
                    if t < *start_time {
                        return current;
                    }
                    if *duration <= 0.0 || t >= start_time + duration {
                        current = values.last().copied().unwrap_or(current);
                        current_time = start_time + duration;
                    } else {
                        let f = (t - start_time) / duration;
                        let pos = f * (values.len().saturating_sub(1)) as f64;
                        let i = pos.floor() as usize;
                        let frac = pos - i as f64;
                        let a = values.get(i).copied().unwrap_or(current);
                        let b = values.get(i + 1).copied().unwrap_or(a);
                        return a + (b - a) * frac;
                    }
                }
            }
        }
        current
    }
}

// ---------------------------------------------------------------------------
// Buffer decodificado
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct AudioBufferData {
    pub sample_rate: u32,
    /// Canais separados (1 = mono, 2 = estéreo; >2 é downmixado p/ 2
    /// na criação via comando, decode mantém até 2).
    pub channels: Vec<Vec<f32>>,
}

impl AudioBufferData {
    pub fn new(sample_rate: u32, channels: Vec<Vec<f32>>) -> Option<Self> {
        if sample_rate == 0 || channels.is_empty() || channels.len() > 2 {
            return None;
        }
        let frames = channels[0].len();
        if channels.iter().any(|c| c.len() != frames) {
            return None;
        }
        if frames.saturating_mul(channels.len()) > MAX_BUFFER_SAMPLES {
            return None;
        }
        Some(AudioBufferData {
            sample_rate,
            channels,
        })
    }
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
    pub fn duration(&self) -> f64 {
        self.frames() as f64 / f64::from(self.sample_rate.max(1))
    }
    fn sample(&self, channel: usize, pos: f64) -> f32 {
        let ch = match self.channels.get(channel).or_else(|| self.channels.first()) {
            Some(c) => c,
            None => return 0.0,
        };
        if ch.is_empty() || pos < 0.0 {
            return 0.0;
        }
        let i = pos.floor() as usize;
        let frac = (pos - i as f64) as f32;
        let a = ch.get(i).copied().unwrap_or(0.0);
        let b = ch.get(i + 1).copied().unwrap_or(0.0);
        a + (b - a) * frac
    }
}

// ---------------------------------------------------------------------------
// Nós
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscillatorType {
    Sine,
    Square,
    Sawtooth,
    Triangle,
    Custom,
}

impl OscillatorType {
    fn parse(s: &str) -> OscillatorType {
        match s {
            "square" => OscillatorType::Square,
            "sawtooth" => OscillatorType::Sawtooth,
            "triangle" => OscillatorType::Triangle,
            "custom" => OscillatorType::Custom,
            _ => OscillatorType::Sine,
        }
    }
    fn wave(self, phase: f64, custom: Option<&(Vec<f32>, Vec<f32>)>) -> f32 {
        let p = phase - phase.floor();
        match self {
            OscillatorType::Sine => (p * std::f64::consts::TAU).sin() as f32,
            OscillatorType::Square => {
                if p < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            OscillatorType::Sawtooth => (2.0 * p - 1.0) as f32,
            OscillatorType::Triangle => {
                if p < 0.5 {
                    (4.0 * p - 1.0) as f32
                } else {
                    (3.0 - 4.0 * p) as f32
                }
            }
            OscillatorType::Custom => match custom {
                // PeriodicWave: soma de Fourier real/imag (sem normalizar;
                // o shim manda coeficientes já normalizados se pediu).
                Some((real, imag)) => {
                    let mut sum = 0.0f64;
                    for (k, (re, im)) in real.iter().zip(imag.iter()).enumerate().skip(1) {
                        let ang = std::f64::consts::TAU * k as f64 * p;
                        sum += f64::from(*re) * ang.cos() - f64::from(*im) * ang.sin();
                    }
                    sum as f32
                }
                None => (p * std::f64::consts::TAU).sin() as f32,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiquadType {
    Lowpass,
    Highpass,
    Bandpass,
    Lowshelf,
    Highshelf,
    Peaking,
    Notch,
    Allpass,
}

impl BiquadType {
    fn parse(s: &str) -> BiquadType {
        match s {
            "highpass" => BiquadType::Highpass,
            "bandpass" => BiquadType::Bandpass,
            "lowshelf" => BiquadType::Lowshelf,
            "highshelf" => BiquadType::Highshelf,
            "peaking" => BiquadType::Peaking,
            "notch" => BiquadType::Notch,
            "allpass" => BiquadType::Allpass,
            _ => BiquadType::Lowpass,
        }
    }
    /// Coeficientes RBJ Audio EQ Cookbook normalizados (a0 = 1).
    fn coefficients(self, freq: f64, q: f64, gain_db: f64, sample_rate: f64) -> [f64; 5] {
        let freq = clamp(freq, 10.0, sample_rate * 0.49);
        let q = clamp(q, 0.0001, 1000.0);
        let w = std::f64::consts::TAU * freq / sample_rate;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let a = 10f64.powf(clamp(gain_db, -40.0, 40.0) / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match self {
            BiquadType::Lowpass => (
                (1.0 - cos_w) / 2.0,
                1.0 - cos_w,
                (1.0 - cos_w) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            ),
            BiquadType::Highpass => (
                (1.0 + cos_w) / 2.0,
                -(1.0 + cos_w),
                (1.0 + cos_w) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            ),
            BiquadType::Bandpass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w, 1.0 - alpha),
            BiquadType::Notch => (
                1.0,
                -2.0 * cos_w,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            ),
            BiquadType::Allpass => (
                1.0 - alpha,
                -2.0 * cos_w,
                1.0 + alpha,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            ),
            BiquadType::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w,
                1.0 - alpha / a,
            ),
            BiquadType::Lowshelf => {
                let sq = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w + sq),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w),
                    a * ((a + 1.0) - (a - 1.0) * cos_w - sq),
                    (a + 1.0) + (a - 1.0) * cos_w + sq,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w),
                    (a + 1.0) + (a - 1.0) * cos_w - sq,
                )
            }
            BiquadType::Highshelf => {
                let sq = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w + sq),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w),
                    a * ((a + 1.0) + (a - 1.0) * cos_w - sq),
                    (a + 1.0) - (a - 1.0) * cos_w + sq,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w),
                    (a + 1.0) - (a - 1.0) * cos_w - sq,
                )
            }
        };
        if a0 == 0.0 || !a0.is_finite() {
            return [1.0, 0.0, 0.0, 0.0, 0.0];
        }
        [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextState {
    Suspended,
    Running,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckPolicy {
    /// Abaixa o master (padrão: mini app segue tocando baixo).
    Duck,
    /// Suspende o grafo durante a chamada (currentTime congela).
    Pause,
}

/// Ducking do master quando há chamada de voz ativa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ducking {
    pub policy: DuckPolicy,
    /// Ganho alvo durante a chamada (0..1).
    pub duck_gain: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    current: f32,
    call_active: bool,
}

impl Default for Ducking {
    fn default() -> Self {
        Ducking {
            policy: DuckPolicy::Duck,
            duck_gain: 0.15,
            attack_ms: 50.0,
            release_ms: 300.0,
            current: 1.0,
            call_active: false,
        }
    }
}

impl Ducking {
    pub fn set_call_active(&mut self, active: bool) {
        self.call_active = active;
    }
    pub fn call_active(&self) -> bool {
        self.call_active
    }
    pub fn current_gain(&self) -> f32 {
        self.current
    }
    fn advance(&mut self, frames: usize, sample_rate: u32) -> (f32, f32) {
        let target = if self.call_active && self.policy == DuckPolicy::Duck {
            self.duck_gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let from = self.current;
        let ms = if target < from {
            self.attack_ms
        } else {
            self.release_ms
        };
        let tau = (f64::from(ms.max(1.0)) / 1000.0) * f64::from(sample_rate.max(1));
        let k = (-(frames as f64) / tau).exp() as f32;
        self.current = target + (from - target) * k;
        (from, self.current)
    }
}

/// Estado de um `<audio>` (MediaElementAudioSourceNode / elemento solto).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaElementState {
    pub buffer: Option<u32>,
    pub playing: bool,
    pub loop_: bool,
    pub volume: f64,
    pub playback_rate: f64,
    pub pos_frames: f64,
    pub ended: bool,
}

impl Default for MediaElementState {
    fn default() -> Self {
        MediaElementState {
            buffer: None,
            playing: false,
            loop_: false,
            volume: 1.0,
            playback_rate: 1.0,
            pos_frames: 0.0,
            ended: false,
        }
    }
}

#[derive(Debug, Clone)]
enum NodeKind {
    Destination,
    Gain {
        gain: AudioParam,
    },
    Oscillator {
        osc_type: OscillatorType,
        frequency: AudioParam,
        detune: AudioParam,
        phase: f64,
        custom: Option<(Vec<f32>, Vec<f32>)>,
    },
    BufferSource {
        buffer: Option<u32>,
        playback_rate: AudioParam,
        detune: AudioParam,
        loop_: bool,
        loop_start: f64,
        loop_end: f64,
        pos: f64,
        offset: f64,
    },
    ConstantSource {
        offset: AudioParam,
    },
    Biquad {
        filter_type: BiquadType,
        frequency: AudioParam,
        q: AudioParam,
        gain: AudioParam,
        detune: AudioParam,
        // estado por canal [x1,x2,y1,y2]
        state: [[f64; 4]; 2],
    },
    Analyser {
        fft_size: usize,
        smoothing: f64,
        min_db: f64,
        max_db: f64,
        history: Vec<f32>,
        freq_smoothed: Vec<f32>,
    },
    StereoPanner {
        pan: AudioParam,
    },
    Delay {
        delay_time: AudioParam,
        max_delay: f64,
        ring: Vec<[f32; 2]>,
        write: usize,
    },
    MediaElement {
        state: MediaElementState,
    },
    WaveShaper {
        curve: Vec<f32>,
        /// 1 (none), 2 ou 4.
        oversample: u32,
    },
    DynamicsCompressor {
        threshold: AudioParam,
        knee: AudioParam,
        ratio: AudioParam,
        attack: AudioParam,
        release: AudioParam,
        envelope: f64,
        reduction_db: f64,
    },
    IirFilter {
        feedforward: Vec<f64>,
        feedback: Vec<f64>,
        /// Históricos por canal (x e y), mais novo no fim.
        x_hist: [Vec<f64>; 2],
        y_hist: [Vec<f64>; 2],
    },
    Convolver {
        buffer: Option<u32>,
        normalize: bool,
        conv: Box<PartitionedConvolver>,
        /// (buffer, normalize, identidade do Arc) da IR já construída.
        built_for: Option<(u32, bool, usize)>,
    },
    Panner3d {
        position: [AudioParam; 3],
        orientation: [AudioParam; 3],
        panning_model: PanningModel,
        distance_model: DistanceModel,
        ref_distance: f64,
        max_distance: f64,
        rolloff_factor: f64,
        cone_inner_angle: f64,
        cone_outer_angle: f64,
        cone_outer_gain: f64,
        conv: Box<PartitionedConvolver>,
        /// (azimute, elevação) em graus inteiros da HRIR construída.
        hrtf_key: Option<(i32, i32)>,
    },
    ChannelSplitter {
        channels: u32,
    },
    ChannelMerger {
        channels: u32,
    },
    MediaStreamDestination {
        ring: VecDeque<f32>,
        dropped_frames: u64,
    },
    MediaStreamSource {
        queue: VecDeque<f32>,
    },
    Worklet {
        name: String,
        params: BTreeMap<String, WorkletParam>,
        active: bool,
        number_of_inputs: u32,
        output_channels: u32,
    },
}

/// Parâmetro de um AudioWorkletProcessor (`parameterDescriptors`).
#[derive(Debug, Clone)]
pub struct WorkletParam {
    pub param: AudioParam,
    pub a_rate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanningModel {
    EqualPower,
    Hrtf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistanceModel {
    Linear,
    Inverse,
    Exponential,
}

/// `AudioListener`: posição/orientação automatizáveis (k-rate por
/// bloco no render; `connect(param)` no listener não é suportado).
#[derive(Debug, Clone)]
pub struct AudioListenerState {
    pub position: [AudioParam; 3],
    pub forward: [AudioParam; 3],
    pub up: [AudioParam; 3],
}

impl Default for AudioListenerState {
    fn default() -> Self {
        let p = |v: f64| AudioParam::new(v, -1.0e6, 1.0e6);
        AudioListenerState {
            position: [p(0.0), p(0.0), p(0.0)],
            forward: [p(0.0), p(0.0), p(-1.0)],
            up: [p(0.0), p(1.0), p(0.0)],
        }
    }
}

impl AudioListenerState {
    fn param_mut(&mut self, name: &str) -> Option<&mut AudioParam> {
        match name {
            "positionX" => Some(&mut self.position[0]),
            "positionY" => Some(&mut self.position[1]),
            "positionZ" => Some(&mut self.position[2]),
            "forwardX" => Some(&mut self.forward[0]),
            "forwardY" => Some(&mut self.forward[1]),
            "forwardZ" => Some(&mut self.forward[2]),
            "upX" => Some(&mut self.up[0]),
            "upY" => Some(&mut self.up[1]),
            "upZ" => Some(&mut self.up[2]),
            _ => None,
        }
    }
    fn snapshot(&self, t: f64) -> ListenerSnapshot {
        let v = |params: &[AudioParam; 3]| {
            [
                params[0].value_at(t),
                params[1].value_at(t),
                params[2].value_at(t),
            ]
        };
        ListenerSnapshot {
            position: v(&self.position),
            forward: v(&self.forward),
            up: v(&self.up),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ListenerSnapshot {
    position: [f64; 3],
    forward: [f64; 3],
    up: [f64; 3],
}

#[derive(Debug, Clone)]
struct Node {
    kind: NodeKind,
    /// Fontes agendadas (oscillator/buffer/constant).
    start_time: Option<f64>,
    stop_time: Option<f64>,
    ended_fired: bool,
}

impl Node {
    fn new(kind: NodeKind) -> Self {
        Node {
            kind,
            start_time: None,
            stop_time: None,
            ended_fired: false,
        }
    }
    fn param_mut(&mut self, name: &str) -> Option<&mut AudioParam> {
        match (&mut self.kind, name) {
            (NodeKind::Gain { gain }, "gain") => Some(gain),
            (NodeKind::Oscillator { frequency, .. }, "frequency") => Some(frequency),
            (NodeKind::Oscillator { detune, .. }, "detune") => Some(detune),
            (NodeKind::BufferSource { playback_rate, .. }, "playbackRate") => Some(playback_rate),
            (NodeKind::BufferSource { detune, .. }, "detune") => Some(detune),
            (NodeKind::ConstantSource { offset }, "offset") => Some(offset),
            (NodeKind::Biquad { frequency, .. }, "frequency") => Some(frequency),
            (NodeKind::Biquad { q, .. }, "Q") => Some(q),
            (NodeKind::Biquad { gain, .. }, "gain") => Some(gain),
            (NodeKind::Biquad { detune, .. }, "detune") => Some(detune),
            (NodeKind::StereoPanner { pan }, "pan") => Some(pan),
            (NodeKind::Delay { delay_time, .. }, "delayTime") => Some(delay_time),
            (NodeKind::DynamicsCompressor { threshold, .. }, "threshold") => Some(threshold),
            (NodeKind::DynamicsCompressor { knee, .. }, "knee") => Some(knee),
            (NodeKind::DynamicsCompressor { ratio, .. }, "ratio") => Some(ratio),
            (NodeKind::DynamicsCompressor { attack, .. }, "attack") => Some(attack),
            (NodeKind::DynamicsCompressor { release, .. }, "release") => Some(release),
            (NodeKind::Panner3d { position, .. }, "positionX") => Some(&mut position[0]),
            (NodeKind::Panner3d { position, .. }, "positionY") => Some(&mut position[1]),
            (NodeKind::Panner3d { position, .. }, "positionZ") => Some(&mut position[2]),
            (NodeKind::Panner3d { orientation, .. }, "orientationX") => Some(&mut orientation[0]),
            (NodeKind::Panner3d { orientation, .. }, "orientationY") => Some(&mut orientation[1]),
            (NodeKind::Panner3d { orientation, .. }, "orientationZ") => Some(&mut orientation[2]),
            (NodeKind::Worklet { params, .. }, name) => params.get_mut(name).map(|p| &mut p.param),
            _ => None,
        }
    }
}

/// Evento p/ o host devolver ao JS (onended, statechange, `<audio>`).
#[derive(Debug, Clone, PartialEq)]
pub enum AudioEvent {
    NodeEnded { node: u32 },
    MediaEnded { node: u32 },
    StateChanged { state: ContextState },
}

/// Eventos fora do enum histórico (AudioWorklet): o host drena com
/// [`AudioGraph::take_aux_events`] e entrega ao JS pelos callbacks
/// `__audio_worklet_message`/`__audio_worklet_error`/
/// `__audio_worklet_module` do shim. Enum separado p/ não quebrar
/// matches exaustivos existentes sobre [`AudioEvent`].
#[derive(Debug, Clone, PartialEq)]
pub enum AudioAuxEvent {
    /// `processor.port.postMessage(data)`; `data_json` é JSON.
    WorkletMessage { node: u32, data_json: String },
    /// Erro de construção/processamento (`processorerror` no JS).
    WorkletError { node: u32, message: String },
    /// Resultado de `audioWorklet.addModule(...)`.
    WorkletModuleLoaded {
        module_id: u64,
        ok: bool,
        error: String,
    },
}

/// Aresta do grafo: saída `output` da origem p/ entrada `input` do
/// destino, ou p/ um `AudioParam` do destino (`param = Some(nome)`,
/// modulação a-rate somada ao valor do parâmetro).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    from: u32,
    to: u32,
    output: u32,
    input: u32,
    param: Option<String>,
}

// ---------------------------------------------------------------------------
// Grafo
// ---------------------------------------------------------------------------

pub struct AudioGraph {
    sample_rate: u32,
    nodes: HashMap<u32, Node>,
    /// Arestas do grafo. Sem duplicatas.
    edges: Vec<Edge>,
    buffers: HashMap<u32, Arc<AudioBufferData>>,
    state: ContextState,
    /// Frames já renderizados (relógio do contexto).
    frame_pos: u64,
    ducking: Ducking,
    pending_events: Vec<AudioEvent>,
    aux_events: Vec<AudioAuxEvent>,
    listener: AudioListenerState,
    /// Thread do AudioWorkletGlobalScope (criada no 1º módulo/nó).
    worklet: Option<WorkletHandle>,
    worklet_modules: usize,
}

impl AudioGraph {
    pub fn new(sample_rate: u32) -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(DESTINATION_ID, Node::new(NodeKind::Destination));
        AudioGraph {
            sample_rate: sample_rate.clamp(8_000, 192_000),
            nodes,
            edges: Vec::new(),
            buffers: HashMap::new(),
            state: ContextState::Suspended,
            frame_pos: 0,
            ducking: Ducking::default(),
            pending_events: Vec::new(),
            aux_events: Vec::new(),
            listener: AudioListenerState::default(),
            worklet: None,
            worklet_modules: 0,
        }
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn state(&self) -> ContextState {
        self.state
    }
    pub fn current_time(&self) -> f64 {
        self.frame_pos as f64 / f64::from(self.sample_rate)
    }
    pub fn resume(&mut self) {
        if self.state == ContextState::Suspended {
            self.state = ContextState::Running;
            self.pending_events
                .push(AudioEvent::StateChanged { state: self.state });
        }
    }
    pub fn suspend(&mut self) {
        if self.state == ContextState::Running {
            self.state = ContextState::Suspended;
            self.pending_events
                .push(AudioEvent::StateChanged { state: self.state });
        }
    }
    pub fn close(&mut self) {
        if self.state != ContextState::Closed {
            self.state = ContextState::Closed;
            self.pending_events
                .push(AudioEvent::StateChanged { state: self.state });
        }
    }
    /// Host (app/callmedia): chamada de voz entrou/saiu.
    pub fn set_call_active(&mut self, active: bool) {
        self.ducking.set_call_active(active);
    }
    pub fn ducking_mut(&mut self) -> &mut Ducking {
        &mut self.ducking
    }
    pub fn take_events(&mut self) -> Vec<AudioEvent> {
        std::mem::take(&mut self.pending_events)
    }
    /// Eventos AudioWorklet pendentes (mensagens do `port`, erros,
    /// resultado de `addModule`). Drena também a caixa de saída do
    /// escopo (mensagens postadas fora do `process`, ex.: no
    /// construtor ou num `onmessage`).
    pub fn take_aux_events(&mut self) -> Vec<AudioAuxEvent> {
        if let Some(handle) = &mut self.worklet {
            if !handle.poisoned {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                if handle
                    .tx
                    .send(WorkletRequest::Drain { reply: reply_tx })
                    .is_ok()
                {
                    if let Ok(messages) = reply_rx.recv_timeout(Duration::from_millis(50)) {
                        for (node, data_json) in messages {
                            self.aux_events
                                .push(AudioAuxEvent::WorkletMessage { node, data_json });
                        }
                    }
                }
            }
        }
        std::mem::take(&mut self.aux_events)
    }
    /// Nome do processador de um AudioWorkletNode.
    pub fn worklet_processor_name(&self, id: u32) -> Option<&str> {
        match self.nodes.get(&id).map(|n| &n.kind) {
            Some(NodeKind::Worklet { name, .. }) => Some(name),
            _ => None,
        }
    }
    pub fn listener_mut(&mut self) -> &mut AudioListenerState {
        &mut self.listener
    }
    /// `DynamicsCompressorNode.reduction` atual (dB, <= 0).
    pub fn compressor_reduction(&self, id: u32) -> Option<f64> {
        match self.nodes.get(&id).map(|n| &n.kind) {
            Some(NodeKind::DynamicsCompressor { reduction_db, .. }) => Some(*reduction_db),
            _ => None,
        }
    }
    /// Drena amostras capturadas por um MediaStreamDestination
    /// (estéreo interleaved, até `max_frames` frames).
    pub fn take_media_stream_samples(&mut self, id: u32, max_frames: usize) -> Vec<f32> {
        match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
            Some(NodeKind::MediaStreamDestination { ring, .. }) => {
                let take = (max_frames * 2).min(ring.len());
                ring.drain(..take).collect()
            }
            _ => Vec::new(),
        }
    }
    /// Frames descartados por estouro do MediaStreamDestination.
    pub fn media_stream_dropped_frames(&self, id: u32) -> u64 {
        match self.nodes.get(&id).map(|n| &n.kind) {
            Some(NodeKind::MediaStreamDestination { dropped_frames, .. }) => *dropped_frames,
            _ => 0,
        }
    }
    /// Alimenta um MediaStreamSource (host: mic/captura/chamada).
    /// Retorna quantos frames entraram (fila tem teto).
    pub fn push_media_stream_samples(&mut self, id: u32, samples: &[f32]) -> usize {
        match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
            Some(NodeKind::MediaStreamSource { queue }) => {
                let room = (MAX_MEDIA_STREAM_FRAMES * 2).saturating_sub(queue.len());
                let take = samples.len().min(room) & !1;
                queue.extend(
                    samples[..take]
                        .iter()
                        .map(|s| if s.is_finite() { *s } else { 0.0 }),
                );
                take / 2
            }
            _ => 0,
        }
    }
    pub fn buffer(&self, id: u32) -> Option<&Arc<AudioBufferData>> {
        self.buffers.get(&id)
    }
    pub fn insert_buffer(&mut self, id: u32, data: AudioBufferData) -> bool {
        if self.buffers.len() >= MAX_AUDIO_BUFFERS && !self.buffers.contains_key(&id) {
            return false;
        }
        self.buffers.insert(id, Arc::new(data));
        true
    }

    fn create_node(&mut self, id: u32, kind: NodeKind) -> bool {
        if id == DESTINATION_ID || self.nodes.len() >= MAX_AUDIO_NODES {
            return false;
        }
        self.nodes.insert(id, Node::new(kind));
        true
    }
    fn connect(&mut self, edge: Edge) -> bool {
        if edge.from == edge.to
            || !self.nodes.contains_key(&edge.from)
            || !self.nodes.contains_key(&edge.to)
        {
            return false;
        }
        // connect(AudioParam): o parâmetro precisa existir no destino
        // (listener não é conectável — declarado no topo do módulo).
        if let Some(param) = &edge.param {
            let exists = self
                .nodes
                .get_mut(&edge.to)
                .is_some_and(|n| n.param_mut(param).is_some());
            if !exists {
                return false;
            }
        }
        if !self.edges.contains(&edge) {
            if self.edges.len() >= MAX_AUDIO_NODES * 8 {
                return false;
            }
            self.edges.push(edge);
        }
        true
    }
    fn disconnect(
        &mut self,
        from: u32,
        to: Option<u32>,
        output: Option<u32>,
        input: Option<u32>,
        param: Option<&str>,
    ) {
        self.edges.retain(|e| {
            if e.from != from {
                return true;
            }
            if to.is_some_and(|want| e.to != want) {
                return true;
            }
            if output.is_some_and(|want| e.output != want) {
                return true;
            }
            if input.is_some_and(|want| e.input != want) {
                return true;
            }
            if param.is_some_and(|want| e.param.as_deref() != Some(want)) {
                return true;
            }
            false
        });
    }

    /// Renderiza `out` (estéreo interleaved). Suspenso/fechado ou
    /// política Pause em chamada: silêncio e relógio parado.
    pub fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        if frames == 0 {
            return;
        }
        let paused_by_call = self.ducking.call_active() && self.ducking.policy == DuckPolicy::Pause;
        if self.state != ContextState::Running || paused_by_call {
            out.fill(0.0);
            return;
        }
        let mut done = 0usize;
        while done < frames {
            let block = (frames - done).min(RENDER_QUANTUM);
            self.render_block(&mut out[done * 2..(done + block) * 2], block);
            done += block;
        }
    }

    fn render_block(&mut self, out: &mut [f32], frames: usize) {
        let t0 = self.current_time();
        let mut memo: HashMap<(u32, u32), Vec<f32>> = HashMap::new();
        let mut visiting: Vec<(u32, u32)> = Vec::new();
        let mix = self.render_node(DESTINATION_ID, 0, frames, t0, &mut memo, &mut visiting);
        let (g0, g1) = self.ducking.advance(frames, self.sample_rate);
        for i in 0..frames {
            let f = if frames > 1 {
                i as f32 / (frames - 1) as f32
            } else {
                0.0
            };
            let g = g0 + (g1 - g0) * f;
            out[i * 2] = mix.get(i * 2).copied().unwrap_or(0.0) * g;
            out[i * 2 + 1] = mix.get(i * 2 + 1).copied().unwrap_or(0.0) * g;
        }
        self.frame_pos += frames as u64;
        self.collect_ended(t0 + frames as f64 / f64::from(self.sample_rate));
    }

    fn collect_ended(&mut self, now: f64) {
        let mut ended = Vec::new();
        for (id, node) in self.nodes.iter_mut() {
            if node.ended_fired {
                continue;
            }
            let is_source = matches!(
                node.kind,
                NodeKind::Oscillator { .. }
                    | NodeKind::BufferSource { .. }
                    | NodeKind::ConstantSource { .. }
            );
            if is_source {
                if let Some(stop) = node.stop_time {
                    if now >= stop {
                        node.ended_fired = true;
                        ended.push(*id);
                    }
                }
            }
            if let NodeKind::MediaElement { state } = &node.kind {
                if state.ended && !node.ended_fired {
                    node.ended_fired = true;
                    ended.push(*id);
                }
            }
        }
        for id in ended {
            let is_media = self
                .nodes
                .get(&id)
                .is_some_and(|n| matches!(n.kind, NodeKind::MediaElement { .. }));
            if is_media {
                self.pending_events
                    .push(AudioEvent::MediaEnded { node: id });
            } else {
                self.pending_events.push(AudioEvent::NodeEnded { node: id });
            }
        }
    }

    /// Saída estéreo do nó neste bloco (pull recursivo com memo por
    /// (nó, saída); ciclo = silêncio naquele ramo, nunca trava).
    fn render_node(
        &mut self,
        id: u32,
        output: u32,
        frames: usize,
        t0: f64,
        memo: &mut HashMap<(u32, u32), Vec<f32>>,
        visiting: &mut Vec<(u32, u32)>,
    ) -> Vec<f32> {
        if let Some(buf) = memo.get(&(id, output)) {
            return buf.clone();
        }
        if visiting.contains(&(id, output)) || visiting.len() > 64 {
            return vec![0.0; frames * 2];
        }
        let Some(kind_is_splitter) = self
            .nodes
            .get(&id)
            .map(|n| matches!(n.kind, NodeKind::ChannelSplitter { .. }))
        else {
            return vec![0.0; frames * 2];
        };
        // Só o splitter tem saídas além da 0 (worklet: 1 saída).
        if output > 0 && !kind_is_splitter {
            let silence = vec![0.0; frames * 2];
            memo.insert((id, output), silence.clone());
            return silence;
        }
        visiting.push((id, output));
        let edges: Vec<Edge> = self.edges.iter().filter(|e| e.to == id).cloned().collect();
        let merger_channels = match self.nodes.get(&id).map(|n| &n.kind) {
            Some(NodeKind::ChannelMerger { channels }) => Some(*channels),
            _ => None,
        };
        let is_merger = merger_channels.is_some();
        let mut input = vec![0.0f32; frames * 2];
        let mut param_inputs: HashMap<String, Vec<f32>> = HashMap::new();
        let mut input_connected = false;
        for edge in &edges {
            let buf = self.render_node(edge.from, edge.output, frames, t0, memo, visiting);
            if let Some(param) = &edge.param {
                let slot = param_inputs
                    .entry(param.clone())
                    .or_insert_with(|| vec![0.0; frames * 2]);
                for (dst, src) in slot.iter_mut().zip(buf.iter()) {
                    *dst += src;
                }
            } else if is_merger {
                input_connected = true;
                // Entrada k do merger = canal k (mono da origem = L).
                if edge.input < 2 && edge.input < merger_channels.unwrap_or(0) {
                    for i in 0..frames {
                        input[i * 2 + edge.input as usize] += buf[i * 2];
                    }
                }
            } else if edge.input == 0 {
                input_connected = true;
                for (dst, src) in input.iter_mut().zip(buf.iter()) {
                    *dst += src;
                }
            }
        }
        visiting.retain(|v| *v != (id, output));
        let sr = f64::from(self.sample_rate);
        let listener = self.listener.snapshot(t0);
        let is_worklet = matches!(
            self.nodes.get(&id).map(|n| &n.kind),
            Some(NodeKind::Worklet { .. })
        );
        let out = if is_worklet {
            self.process_worklet_node(id, input, input_connected, frames, t0, &param_inputs)
        } else {
            match self.nodes.get_mut(&id) {
                Some(node) => process_node(
                    node,
                    input,
                    frames,
                    t0,
                    sr,
                    &self.buffers,
                    &ProcessCtx {
                        listener,
                        param_inputs: &param_inputs,
                        output,
                    },
                ),
                None => vec![0.0; frames * 2],
            }
        };
        // Sanitiza: NaN/inf de parâmetro hostil nunca chega ao device.
        let out: Vec<f32> = out
            .into_iter()
            .map(|s| {
                if s.is_finite() {
                    s.clamp(-4.0, 4.0)
                } else {
                    0.0
                }
            })
            .collect();
        memo.insert((id, output), out.clone());
        out
    }

    /// Snapshot do analyser p/ o host injetar no JS (`__audio_snapshot`).
    pub fn analyser_snapshot(&mut self, id: u32) -> Option<AnalyserSnapshot> {
        let node = self.nodes.get_mut(&id)?;
        match &mut node.kind {
            NodeKind::Analyser {
                fft_size,
                smoothing,
                min_db,
                max_db,
                history,
                freq_smoothed,
            } => Some(compute_analyser(
                *fft_size,
                *smoothing,
                *min_db,
                *max_db,
                history,
                freq_smoothed,
            )),
            _ => None,
        }
    }

    /// Estado de um `<audio>` p/ o host sincronizar currentTime/duration.
    pub fn media_state(&self, id: u32) -> Option<(f64, f64, bool, bool)> {
        let node = self.nodes.get(&id)?;
        match &node.kind {
            NodeKind::MediaElement { state } => {
                let (duration, rate) = state
                    .buffer
                    .and_then(|b| self.buffers.get(&b))
                    .map(|b| (b.duration(), f64::from(b.sample_rate)))
                    .unwrap_or((0.0, f64::from(self.sample_rate)));
                Some((
                    state.pos_frames / rate,
                    duration,
                    state.playing,
                    state.ended,
                ))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnalyserSnapshot {
    pub fft_size: usize,
    /// getFloatTimeDomainData (últimas fft_size amostras mono).
    pub time_domain: Vec<f32>,
    /// getByteFrequencyData (0..255, fft_size/2 bins).
    pub frequency_bytes: Vec<u8>,
    /// getFloatFrequencyData (dB).
    pub frequency_db: Vec<f32>,
}

fn compute_analyser(
    fft_size: usize,
    smoothing: f64,
    min_db: f64,
    max_db: f64,
    history: &[f32],
    freq_smoothed: &mut Vec<f32>,
) -> AnalyserSnapshot {
    let n = fft_size.clamp(32, 32768);
    let mut time_domain = vec![0.0f32; n];
    let avail = history.len().min(n);
    time_domain[n - avail..].copy_from_slice(&history[history.len() - avail..]);
    // Janela Blackman + FFT radix-2 iterativa (própria, pura).
    let mut re: Vec<f64> = Vec::with_capacity(n);
    let mut im: Vec<f64> = vec![0.0; n];
    for (i, s) in time_domain.iter().enumerate() {
        let x = i as f64 / (n - 1).max(1) as f64;
        let w = 0.42 - 0.5 * (std::f64::consts::TAU * x).cos()
            + 0.08 * (2.0 * std::f64::consts::TAU * x).cos();
        re.push(f64::from(*s) * w);
    }
    fft_radix2(&mut re, &mut im);
    let bins = n / 2;
    if freq_smoothed.len() != bins {
        freq_smoothed.clear();
        freq_smoothed.resize(bins, 0.0);
    }
    let tau = clamp(smoothing, 0.0, 1.0) as f32;
    let mut frequency_db = Vec::with_capacity(bins);
    let mut frequency_bytes = Vec::with_capacity(bins);
    for k in 0..bins {
        let mag = ((re[k] * re[k] + im[k] * im[k]).sqrt() / n as f64) as f32;
        let smoothed = tau * freq_smoothed[k] + (1.0 - tau) * mag;
        freq_smoothed[k] = smoothed;
        let db = if smoothed > 0.0 {
            20.0 * f64::from(smoothed).log10()
        } else {
            min_db
        };
        frequency_db.push(db as f32);
        let f = ((db - min_db) / (max_db - min_db).max(1.0)).clamp(0.0, 1.0);
        frequency_bytes.push((f * 255.0).round() as u8);
    }
    AnalyserSnapshot {
        fft_size: n,
        time_domain,
        frequency_bytes,
        frequency_db,
    }
}

fn fft_radix2(re: &mut [f64], im: &mut [f64]) {
    fft_radix2_signed(re, im, false);
}

fn fft_radix2_signed(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    if n < 2 || !n.is_power_of_two() {
        return;
    }
    if inverse {
        for v in im.iter_mut() {
            *v = -*v;
        }
    }
    // Bit-reversal.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let ang = -std::f64::consts::TAU / len as f64;
        let (wr, wi) = (ang.cos(), ang.sin());
        let mut i = 0usize;
        while i < n {
            let (mut cwr, mut cwi) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let (ur, ui) = (re[i + k], im[i + k]);
                let (vr, vi) = (
                    re[i + k + len / 2] * cwr - im[i + k + len / 2] * cwi,
                    re[i + k + len / 2] * cwi + im[i + k + len / 2] * cwr,
                );
                re[i + k] = ur + vr;
                im[i + k] = ui + vi;
                re[i + k + len / 2] = ur - vr;
                im[i + k + len / 2] = ui - vi;
                let next_wr = cwr * wr - cwi * wi;
                cwi = cwr * wi + cwi * wr;
                cwr = next_wr;
            }
            i += len;
        }
        len <<= 1;
    }
    if inverse {
        let scale = 1.0 / n as f64;
        for i in 0..n {
            re[i] *= scale;
            im[i] = -im[i] * scale;
        }
    }
}

/// Contexto de um bloco p/ `process_node`.
struct ProcessCtx<'a> {
    listener: ListenerSnapshot,
    /// Modulação a-rate por nome de parâmetro (estéreo interleaved).
    param_inputs: &'a HashMap<String, Vec<f32>>,
    /// Índice da saída pedida (splitter).
    output: u32,
}

/// Valor de um parâmetro no frame `i`: automação + modulação de
/// `connect(AudioParam)` (média dos canais da origem).
fn param_at(
    param: &AudioParam,
    name: &str,
    t: f64,
    i: usize,
    inputs: &HashMap<String, Vec<f32>>,
) -> f64 {
    let mut value = param.value_at(t);
    if let Some(buf) = inputs.get(name) {
        let l = buf.get(i * 2).copied().unwrap_or(0.0);
        let r = buf.get(i * 2 + 1).copied().unwrap_or(0.0);
        value += f64::from(l + r) * 0.5;
    }
    clamp(value, param.min_value, param.max_value)
}

// ---------------------------------------------------------------------------
// DSP: waveshaper, compressor, convolução particionada, espacialização
// ---------------------------------------------------------------------------

/// Curva do WaveShaper: entrada clampada em [-1, 1] mapeia p/ a curva
/// com interpolação linear (spec). Oversample 2x/4x: sobe por
/// interpolação linear, aplica a curva e desce com média (FIR caixa) —
/// aproximação documentada do filtro polifásico da spec; reduz o
/// aliasing da não-linearidade sem fingir o filtro exato.
fn waveshape(input: &[f32], curve: &[f32], oversample: u32) -> Vec<f32> {
    if curve.is_empty() {
        return input.to_vec();
    }
    let shape = |x: f32| -> f32 {
        let x = if x.is_finite() {
            x.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let pos = (x + 1.0) * 0.5 * (curve.len() - 1) as f32;
        let i = pos.floor() as usize;
        let frac = pos - i as f32;
        let a = curve.get(i).copied().unwrap_or(0.0);
        let b = curve.get(i + 1).copied().unwrap_or(a);
        a + (b - a) * frac
    };
    let factor = match oversample {
        2 => 2usize,
        4 => 4usize,
        _ => 1usize,
    };
    if factor == 1 {
        return input.iter().map(|s| shape(*s)).collect();
    }
    let frames = input.len() / 2;
    let mut out = vec![0.0f32; input.len()];
    for ch in 0..2 {
        let mut prev = 0.0f32;
        for i in 0..frames {
            let cur = input[i * 2 + ch];
            let mut acc = 0.0f32;
            for k in 0..factor {
                let f = (k + 1) as f32 / factor as f32;
                acc += shape(prev + (cur - prev) * f);
            }
            out[i * 2 + ch] = acc / factor as f32;
            prev = cur;
        }
    }
    out
}

/// Ganho (dB, <= 0) do compressor p/ um envelope linear: joelho suave
/// quadrático da spec (threshold/knee/ratio).
fn compressor_gain_db(envelope: f64, threshold: f64, knee: f64, ratio: f64) -> f64 {
    if envelope <= 0.0 || !envelope.is_finite() {
        return 0.0;
    }
    let x = 20.0 * envelope.log10();
    let over = x - threshold;
    let y = if knee > 0.0 && 2.0 * over.abs() <= knee {
        x + (1.0 / ratio - 1.0) * (over + knee / 2.0).powi(2) / (2.0 * knee)
    } else if over <= 0.0 {
        x
    } else {
        threshold + over / ratio
    };
    (y - x).min(0.0)
}

/// Convolução estéreo particionada uniforme (overlap-save, partição =
/// quantum de 128, FFT de 256). IR longa vira N partições; por bloco:
/// 1 FFT de entrada por canal, N multiplicações espectrais de 129
/// bins e 1 IFFT — custo ~linear na IR mas com constante pequena
/// (IR de 1 s a 48 kHz = 375 partições ≈ 48 mil MACs complexos por
/// bloco/canal). Entrada em fila: blocos alinhados ao quantum têm
/// latência zero; bloco parcial inicial introduz atraso igual ao
/// resto (o alinhamento da partição é preservado, nada se perde).
#[derive(Debug, Clone)]
pub struct PartitionedConvolver {
    /// Espectros da IR: [partição][canal][bin 0..=128] (re, im).
    ir_spectra: Vec<[[(f64, f64); 129]; 2]>,
    /// Espectros de entrada recentes (mais novo no fim), por canal.
    input_spectra: [VecDeque<Vec<(f64, f64)>>; 2],
    prev_input: [[f32; RENDER_QUANTUM]; 2],
    in_queue: VecDeque<f32>,
    out_queue: VecDeque<f32>,
}

impl Default for PartitionedConvolver {
    fn default() -> Self {
        PartitionedConvolver {
            ir_spectra: Vec::new(),
            input_spectra: [VecDeque::new(), VecDeque::new()],
            prev_input: [[0.0; RENDER_QUANTUM]; 2],
            in_queue: VecDeque::new(),
            out_queue: VecDeque::new(),
        }
    }
}

impl PartitionedConvolver {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn partitions(&self) -> usize {
        self.ir_spectra.len()
    }
    /// Troca a IR (1 canal = mesma IR nos dois; 2 = L/R). Com
    /// `preserve_state` e mesmo nº de partições, mantém o histórico
    /// espectral e as filas (troca de HRIR sem clique nem reset de
    /// latência); senão zera o estado.
    pub fn set_ir(&mut self, channels: &[Vec<f32>], preserve_state: bool) {
        let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
        let partitions = frames.div_ceil(RENDER_QUANTUM);
        let mut spectra = Vec::with_capacity(partitions);
        for part in 0..partitions {
            let mut per_channel = [[(0.0, 0.0); 129]; 2];
            for (ch, slot) in per_channel.iter_mut().enumerate() {
                let src = channels.get(ch).or_else(|| channels.first());
                let mut re = vec![0.0f64; RENDER_QUANTUM * 2];
                let mut im = vec![0.0f64; RENDER_QUANTUM * 2];
                if let Some(src) = src {
                    for (i, sample) in re.iter_mut().take(RENDER_QUANTUM).enumerate() {
                        let idx = part * RENDER_QUANTUM + i;
                        *sample = f64::from(src.get(idx).copied().unwrap_or(0.0));
                    }
                }
                fft_radix2(&mut re, &mut im);
                for (bin, target) in slot.iter_mut().enumerate() {
                    *target = (re[bin], im[bin]);
                }
            }
            spectra.push(per_channel);
        }
        let keep = preserve_state && partitions == self.ir_spectra.len() && partitions > 0;
        self.ir_spectra = spectra;
        if !keep {
            self.input_spectra = [VecDeque::new(), VecDeque::new()];
            self.prev_input = [[0.0; RENDER_QUANTUM]; 2];
            self.in_queue.clear();
            self.out_queue.clear();
        }
    }
    /// Processa `frames` frames estéreo e devolve o mesmo tanto.
    pub fn process(&mut self, input: &[f32], frames: usize) -> Vec<f32> {
        if self.ir_spectra.is_empty() {
            return vec![0.0; frames * 2];
        }
        self.in_queue.extend(input[..frames * 2].iter().copied());
        while self.in_queue.len() >= RENDER_QUANTUM * 2 {
            let chunk: Vec<f32> = self.in_queue.drain(..RENDER_QUANTUM * 2).collect();
            let out = self.process_chunk(&chunk);
            self.out_queue.extend(out.iter().copied());
        }
        let mut out = vec![0.0f32; frames * 2];
        for slot in out.iter_mut() {
            *slot = self.out_queue.pop_front().unwrap_or(0.0);
        }
        out
    }
    fn process_chunk(&mut self, chunk: &[f32]) -> Vec<f32> {
        let n = RENDER_QUANTUM * 2;
        let mut out = vec![0.0f32; RENDER_QUANTUM * 2];
        for ch in 0..2 {
            let mut re = vec![0.0f64; n];
            let mut im = vec![0.0f64; n];
            for i in 0..RENDER_QUANTUM {
                re[i] = f64::from(self.prev_input[ch][i]);
                re[RENDER_QUANTUM + i] = f64::from(chunk[i * 2 + ch]);
                self.prev_input[ch][i] = chunk[i * 2 + ch];
            }
            fft_radix2(&mut re, &mut im);
            let spectrum: Vec<(f64, f64)> = (0..129).map(|bin| (re[bin], im[bin])).collect();
            self.input_spectra[ch].push_back(spectrum);
            while self.input_spectra[ch].len() > self.ir_spectra.len() {
                self.input_spectra[ch].pop_front();
            }
            // Y = Σ_p X_{t-p} · H_p (overlap-save: metade nova no fim).
            let mut yre = vec![0.0f64; n];
            let mut yim = vec![0.0f64; n];
            let history = &self.input_spectra[ch];
            for (part, ir) in self.ir_spectra.iter().enumerate() {
                let Some(x) = history.get(history.len().saturating_sub(1 + part)) else {
                    continue;
                };
                if history.len() <= part {
                    continue;
                }
                for bin in 0..129 {
                    let (xr, xi) = x[bin];
                    let (hr, hi) = ir[ch][bin];
                    yre[bin] += xr * hr - xi * hi;
                    yim[bin] += xr * hi + xi * hr;
                }
            }
            // Reconstrói o espectro completo (simetria conjugada).
            for bin in 1..RENDER_QUANTUM {
                yre[n - bin] = yre[bin];
                yim[n - bin] = -yim[bin];
            }
            fft_radix2_signed(&mut yre, &mut yim, true);
            for i in 0..RENDER_QUANTUM {
                out[i * 2 + ch] = yre[RENDER_QUANTUM + i] as f32;
            }
        }
        out
    }
}

/// IR do ConvolverNode: reamostra p/ a taxa do contexto (linear),
/// trunca no teto e normaliza por energia se pedido
/// (`normalize`: escala `1/sqrt(Σh²)` sobre todos os canais — IR
/// impulso unitário sai intacta, IR difusa não estoura).
fn impulse_response(data: &AudioBufferData, sr: f64, normalize: bool) -> Vec<Vec<f32>> {
    let ratio = f64::from(data.sample_rate) / sr;
    let frames = ((data.frames() as f64 / ratio) as usize).min(MAX_CONVOLVER_IR_FRAMES);
    let mut channels: Vec<Vec<f32>> = Vec::new();
    for ch in 0..data.channels.len().min(2) {
        let mut ir = Vec::with_capacity(frames);
        for i in 0..frames {
            ir.push(data.sample(ch, i as f64 * ratio));
        }
        channels.push(ir);
    }
    if normalize {
        let energy: f64 = channels
            .iter()
            .flat_map(|c| c.iter())
            .map(|s| f64::from(*s).powi(2))
            .sum();
        if energy > 0.0 {
            let scale = (1.0 / energy.sqrt()) as f32;
            for channel in &mut channels {
                for s in channel.iter_mut() {
                    *s *= scale;
                }
            }
        }
    }
    channels
}

/// Ganho de distância dos modelos da spec.
pub fn distance_gain(
    model: DistanceModel,
    distance: f64,
    ref_distance: f64,
    max_distance: f64,
    rolloff: f64,
) -> f64 {
    let ref_d = ref_distance.max(0.0001);
    let d = distance.max(0.0);
    match model {
        DistanceModel::Linear => {
            let max_d = max_distance.max(ref_d + 0.0001);
            let clamped = d.clamp(ref_d, max_d);
            (1.0 - rolloff * (clamped - ref_d) / (max_d - ref_d)).clamp(0.0, 1.0)
        }
        DistanceModel::Inverse => {
            let clamped = d.max(ref_d);
            ref_d / (ref_d + rolloff * (clamped - ref_d))
        }
        DistanceModel::Exponential => {
            let clamped = d.max(ref_d);
            (clamped / ref_d).powf(-rolloff)
        }
    }
}

struct Spatial {
    azimuth_rad: f64,
    elevation_rad: f64,
    gain: f64,
}

fn normalize3(v: [f64; 3], fallback: [f64; 3]) -> [f64; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-9 || !len.is_finite() {
        fallback
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Azimute/elevação relativos ao listener + ganho distância×cone.
/// Convenção Web Audio: mão direita, frente padrão -Z, cima +Y,
/// azimute positivo = fonte à direita do listener.
#[allow(clippy::too_many_arguments)]
fn spatialize(
    pos: [f64; 3],
    orient: [f64; 3],
    listener: &ListenerSnapshot,
    distance_model: DistanceModel,
    ref_distance: f64,
    max_distance: f64,
    rolloff: f64,
    cone_inner: f64,
    cone_outer: f64,
    cone_outer_gain: f64,
) -> Spatial {
    let delta = [
        pos[0] - listener.position[0],
        pos[1] - listener.position[1],
        pos[2] - listener.position[2],
    ];
    let distance = dot3(delta, delta).sqrt();
    let dir = normalize3(delta, [0.0, 0.0, -1.0]);
    let forward = normalize3(listener.forward, [0.0, 0.0, -1.0]);
    let up_raw = normalize3(listener.up, [0.0, 1.0, 0.0]);
    let right = normalize3(cross3(forward, up_raw), [1.0, 0.0, 0.0]);
    let up = cross3(right, forward);
    let azimuth = dot3(dir, right).atan2(dot3(dir, forward));
    let elevation = dot3(dir, up).clamp(-1.0, 1.0).asin();
    let mut gain = distance_gain(
        distance_model,
        distance,
        ref_distance,
        max_distance,
        rolloff,
    );
    // Cone da fonte: ângulo entre orientação e direção p/ o listener.
    if cone_inner < 360.0 || cone_outer < 360.0 {
        let source_dir = normalize3(orient, [1.0, 0.0, 0.0]);
        let to_listener = [-dir[0], -dir[1], -dir[2]];
        let angle = dot3(source_dir, to_listener)
            .clamp(-1.0, 1.0)
            .acos()
            .to_degrees()
            * 2.0;
        let inner = cone_inner.clamp(0.0, 360.0);
        let outer = cone_outer.clamp(inner, 360.0);
        let cone_gain = if angle <= inner {
            1.0
        } else if angle >= outer {
            cone_outer_gain.clamp(0.0, 1.0)
        } else {
            let f = (angle - inner) / (outer - inner).max(0.0001);
            1.0 + (cone_outer_gain.clamp(0.0, 1.0) - 1.0) * f
        };
        gain *= cone_gain;
    }
    Spatial {
        azimuth_rad: azimuth,
        elevation_rad: elevation,
        gain: clamp(gain, 0.0, 4.0),
    }
}

/// HRIR binaural sintético (esquerdo, direito) p/ azimute/elevação em
/// graus — **convolução binaural documentada, não dataset medido**:
/// - ITD pelo modelo de Woodworth (cabeça esférica r=8,75 cm):
///   atraso fracionário entre ouvidos, máximo ~0,66 ms a 90°;
/// - ILD + sombra da cabeça: ganho e passa-baixas de 1 polo por
///   ouvido conforme o ângulo fonte–ouvido (contralateral mais baixo
///   e mais abafado: corte de ~4 kHz contra ~14 kHz ipsilateral);
/// - notch de pinna: tap invertido cujo atraso segue a elevação
///   (notch entre ~6–10 kHz) + reflexão de ombro a +0,4 ms.
///
/// Comprimento ~5,3 ms. Frente = simétrico; atrás = ITD ~0 e
/// espectro mais abafado nos dois ouvidos.
pub fn hrtf_hrir(azimuth_deg: f64, elevation_deg: f64, sample_rate: u32) -> (Vec<f32>, Vec<f32>) {
    let sr = f64::from(sample_rate.clamp(8_000, 192_000));
    let len = ((sr * 0.00533) as usize).clamp(64, 512);
    let azimuth = azimuth_deg.to_radians();
    let elevation = elevation_deg.clamp(-90.0, 90.0).to_radians();
    // Woodworth: à frente/lado usa θ; atrás, o complemento.
    let theta = azimuth.abs().min(std::f64::consts::PI);
    let itd_seconds = if theta <= std::f64::consts::FRAC_PI_2 {
        (0.0875 / 343.0) * (theta + theta.sin())
    } else {
        let behind = std::f64::consts::PI - theta;
        (0.0875 / 343.0) * (behind + behind.sin())
    } * azimuth.signum();
    // Fonte à direita (azimute +): ouvido direito chega antes.
    // Base maior que ITD/2 máximo (~0,33 ms): tap nunca negativo.
    let base_delay = sr * 0.00045;
    let delay_samples = [
        base_delay + itd_seconds * sr / 2.0,
        base_delay - itd_seconds * sr / 2.0,
    ];
    let ear_azimuth = [-std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2];
    // Atrás, os dois ouvidos ficam na sombra parcial.
    let behind_factor = if theta > std::f64::consts::FRAC_PI_2 {
        0.55
    } else {
        1.0
    };
    let mut ears: [Vec<f32>; 2] = [vec![0.0; len], vec![0.0; len]];
    for ear in 0..2 {
        let cosang = (azimuth - ear_azimuth[ear]).cos();
        let gain = ((1.0 + 0.8 * cosang).max(0.05)).sqrt() * behind_factor;
        let cutoff = (4_000.0 + 10_000.0 * (cosang + 1.0) / 2.0) * behind_factor.max(0.6);
        let alpha = 1.0 - (-std::f64::consts::TAU * cutoff / sr).exp();
        // Impulso fracionário + notch de pinna + ombro.
        let mut impulse = vec![0.0f64; len];
        let mut add_tap = |at: f64, amp: f64| {
            if at < 0.0 {
                return;
            }
            let i = at.floor() as usize;
            let frac = at - i as f64;
            if i < len {
                impulse[i] += amp * (1.0 - frac);
            }
            if i + 1 < len {
                impulse[i + 1] += amp * frac;
            }
        };
        add_tap(delay_samples[ear], 1.0);
        let notch_hz = 6_000.0 + 4_000.0 * elevation.sin().max(-0.5);
        add_tap(delay_samples[ear] + sr / (2.0 * notch_hz), -0.35);
        add_tap(delay_samples[ear] + sr * 0.0004, 0.18);
        // Passa-baixas de 1 polo (sombra da cabeça).
        let mut state = 0.0f64;
        let scale = gain / alpha.sqrt().max(0.2);
        for i in 0..len {
            state += alpha * (impulse[i] - state);
            ears[ear][i] = (state * scale) as f32;
        }
    }
    (ears[0].clone(), ears[1].clone())
}

/// Processa um nó: `input` é a soma das entradas (estéreo interleaved).
/// Fontes ignoram a entrada e geram; efeitos transformam.
fn process_node(
    node: &mut Node,
    input: Vec<f32>,
    frames: usize,
    t0: f64,
    sr: f64,
    buffers: &HashMap<u32, Arc<AudioBufferData>>,
    ctx: &ProcessCtx<'_>,
) -> Vec<f32> {
    let start = node.start_time;
    let stop = node.stop_time;
    let active_at =
        |t: f64| -> bool { start.is_some_and(|s| t >= s) && stop.is_none_or(|s| t < s) };
    let mut natural_end: Option<f64> = None;
    let out = match &mut node.kind {
        NodeKind::Destination | NodeKind::Analyser { .. } => {
            if let NodeKind::Analyser {
                history, fft_size, ..
            } = &mut node.kind
            {
                for i in 0..frames {
                    let mono = (input[i * 2] + input[i * 2 + 1]) * 0.5;
                    history.push(mono);
                }
                let keep = (*fft_size).max(32768);
                if history.len() > keep {
                    history.drain(..history.len() - keep);
                }
            }
            input
        }
        NodeKind::Gain { gain } => {
            let mut out = input;
            for i in 0..frames {
                let g = param_at(gain, "gain", t0 + i as f64 / sr, i, ctx.param_inputs) as f32;
                out[i * 2] *= g;
                out[i * 2 + 1] *= g;
            }
            out
        }
        NodeKind::StereoPanner { pan } => {
            let mut out = input;
            for i in 0..frames {
                // Lei equal-power da spec (mono->estéreo aproximada
                // sobre o par já estéreo: balanço).
                let p = clamp(
                    param_at(pan, "pan", t0 + i as f64 / sr, i, ctx.param_inputs),
                    -1.0,
                    1.0,
                );
                let angle = (p + 1.0) * std::f64::consts::FRAC_PI_4;
                out[i * 2] *= angle.cos() as f32 * std::f32::consts::SQRT_2;
                out[i * 2 + 1] *= angle.sin() as f32 * std::f32::consts::SQRT_2;
            }
            out
        }
        NodeKind::Oscillator {
            osc_type,
            frequency,
            detune,
            phase,
            custom,
        } => {
            let mut out = vec![0.0f32; frames * 2];
            for i in 0..frames {
                let t = t0 + i as f64 / sr;
                if !active_at(t) {
                    continue;
                }
                let freq = param_at(frequency, "frequency", t, i, ctx.param_inputs)
                    * 2f64.powf(param_at(detune, "detune", t, i, ctx.param_inputs) / 1200.0);
                let freq = clamp(freq, 0.0, sr * 0.5);
                let s = osc_type.wave(*phase, custom.as_ref());
                out[i * 2] = s;
                out[i * 2 + 1] = s;
                *phase += freq / sr;
                if *phase > 1.0e6 {
                    *phase -= phase.floor();
                }
            }
            out
        }
        NodeKind::ConstantSource { offset } => {
            let mut out = vec![0.0f32; frames * 2];
            for i in 0..frames {
                let t = t0 + i as f64 / sr;
                if active_at(t) {
                    let v = param_at(offset, "offset", t, i, ctx.param_inputs) as f32;
                    out[i * 2] = v;
                    out[i * 2 + 1] = v;
                }
            }
            out
        }
        NodeKind::BufferSource {
            buffer,
            playback_rate,
            detune,
            loop_,
            loop_start,
            loop_end,
            pos,
            offset,
        } => {
            let mut out = vec![0.0f32; frames * 2];
            let data = buffer.and_then(|b| buffers.get(&b));
            let data = match data {
                Some(d) => d.clone(),
                None => return out,
            };
            let total = data.frames() as f64;
            if total <= 0.0 {
                return out;
            }
            let rate_ratio = f64::from(data.sample_rate) / sr;
            for i in 0..frames {
                let t = t0 + i as f64 / sr;
                if !active_at(t) {
                    continue;
                }
                if *pos >= total {
                    if *loop_ {
                        let ls =
                            clamp(*loop_start, 0.0, data.duration()) * f64::from(data.sample_rate);
                        let le = if *loop_end > *loop_start {
                            clamp(*loop_end, 0.0, data.duration()) * f64::from(data.sample_rate)
                        } else {
                            total
                        };
                        *pos = ls + (*pos - ls).rem_euclid((le - ls).max(1.0));
                    } else {
                        // Fim natural: agenda stop p/ onended.
                        if stop.is_none() {
                            natural_end = Some(t);
                        }
                        break;
                    }
                }
                out[i * 2] = data.sample(0, *pos);
                out[i * 2 + 1] = data.sample(1, *pos);
                let rate = param_at(playback_rate, "playbackRate", t, i, ctx.param_inputs)
                    * 2f64.powf(param_at(detune, "detune", t, i, ctx.param_inputs) / 1200.0);
                *pos += clamp(rate, 0.0, 16.0) * rate_ratio;
            }
            let _ = offset;
            out
        }
        NodeKind::Biquad {
            filter_type,
            frequency,
            q,
            gain,
            detune,
            state,
        } => {
            // Coeficientes por bloco (k-rate); entrada é a-rate.
            let freq = param_at(frequency, "frequency", t0, 0, ctx.param_inputs)
                * 2f64.powf(param_at(detune, "detune", t0, 0, ctx.param_inputs) / 1200.0);
            let coef = filter_type.coefficients(
                freq,
                param_at(q, "Q", t0, 0, ctx.param_inputs),
                param_at(gain, "gain", t0, 0, ctx.param_inputs),
                sr,
            );
            let mut out = input;
            for ch in 0..2 {
                let st = &mut state[ch];
                for i in 0..frames {
                    let x = f64::from(out[i * 2 + ch]);
                    let y = coef[0] * x + coef[1] * st[0] + coef[2] * st[1]
                        - coef[3] * st[2]
                        - coef[4] * st[3];
                    st[1] = st[0];
                    st[0] = x;
                    st[3] = st[2];
                    st[2] = if y.is_finite() { y } else { 0.0 };
                    out[i * 2 + ch] = st[2] as f32;
                }
            }
            out
        }
        NodeKind::Delay {
            delay_time,
            max_delay,
            ring,
            write,
        } => {
            let cap = ((max_delay.max(0.0) * sr) as usize).clamp(1, 192_000 * 10);
            if ring.len() != cap {
                ring.clear();
                ring.resize(cap, [0.0, 0.0]);
                *write = 0;
            }
            let mut out = vec![0.0f32; frames * 2];
            for i in 0..frames {
                let t = t0 + i as f64 / sr;
                let d = (clamp(
                    param_at(delay_time, "delayTime", t, i, ctx.param_inputs),
                    0.0,
                    *max_delay,
                ) * sr) as usize;
                ring[*write] = [input[i * 2], input[i * 2 + 1]];
                let read = (*write + cap - d.min(cap - 1)) % cap;
                out[i * 2] = ring[read][0];
                out[i * 2 + 1] = ring[read][1];
                *write = (*write + 1) % cap;
            }
            out
        }
        NodeKind::MediaElement { state } => {
            let mut out = vec![0.0f32; frames * 2];
            if !state.playing {
                return out;
            }
            let data = state.buffer.and_then(|b| buffers.get(&b)).cloned();
            let data = match data {
                Some(d) => d,
                None => return out,
            };
            let total = data.frames() as f64;
            let rate_ratio = f64::from(data.sample_rate) / sr;
            let vol = clamp(state.volume, 0.0, 1.0) as f32;
            for i in 0..frames {
                if state.pos_frames >= total {
                    if state.loop_ && total > 0.0 {
                        state.pos_frames = state.pos_frames.rem_euclid(total);
                    } else {
                        state.playing = false;
                        state.ended = true;
                        break;
                    }
                }
                out[i * 2] = data.sample(0, state.pos_frames) * vol;
                out[i * 2 + 1] = data.sample(1, state.pos_frames) * vol;
                state.pos_frames += clamp(state.playback_rate, 0.0625, 16.0) * rate_ratio;
            }
            out
        }
        NodeKind::WaveShaper { curve, oversample } => waveshape(&input, curve, *oversample),
        NodeKind::DynamicsCompressor {
            threshold,
            knee,
            ratio,
            attack,
            release,
            envelope,
            reduction_db,
        } => {
            let mut out = input;
            for i in 0..frames {
                let t = t0 + i as f64 / sr;
                let thr = param_at(threshold, "threshold", t, i, ctx.param_inputs);
                let kn = param_at(knee, "knee", t, i, ctx.param_inputs).max(0.0);
                let rat = param_at(ratio, "ratio", t, i, ctx.param_inputs).max(1.0);
                let att = param_at(attack, "attack", t, i, ctx.param_inputs).max(0.0);
                let rel = param_at(release, "release", t, i, ctx.param_inputs).max(0.0);
                // Detector de pico ligado (linked stereo).
                let level = f64::from(out[i * 2].abs().max(out[i * 2 + 1].abs()));
                let tau = if level > *envelope { att } else { rel };
                let coeff = if tau <= 0.0 {
                    0.0
                } else {
                    (-1.0 / (tau * sr)).exp()
                };
                *envelope = coeff * *envelope + (1.0 - coeff) * level;
                let gain_db = compressor_gain_db(*envelope, thr, kn, rat);
                *reduction_db = gain_db;
                let g = 10f64.powf(gain_db / 20.0) as f32;
                out[i * 2] *= g;
                out[i * 2 + 1] *= g;
            }
            out
        }
        NodeKind::IirFilter {
            feedforward,
            feedback,
            x_hist,
            y_hist,
        } => {
            let mut out = input;
            let order = feedforward.len().max(feedback.len());
            for ch in 0..2 {
                if x_hist[ch].len() != order {
                    x_hist[ch].resize(order, 0.0);
                    y_hist[ch].resize(order, 0.0);
                }
                for i in 0..frames {
                    let x = f64::from(out[i * 2 + ch]);
                    x_hist[ch].push(x);
                    x_hist[ch].remove(0);
                    let mut y = 0.0f64;
                    for (k, b) in feedforward.iter().enumerate() {
                        y += b * x_hist[ch][order - 1 - k];
                    }
                    for (k, a) in feedback.iter().enumerate().skip(1) {
                        y -= a * y_hist[ch][order - 1 - (k - 1)];
                    }
                    // feedback[0] já normalizado p/ 1 na criação.
                    let y = if y.is_finite() { y } else { 0.0 };
                    y_hist[ch].push(y);
                    y_hist[ch].remove(0);
                    out[i * 2 + ch] = y as f32;
                }
            }
            out
        }
        NodeKind::Convolver {
            buffer,
            normalize,
            conv,
            built_for,
        } => {
            let data = buffer.and_then(|b| buffers.get(&b).map(|d| (b, d.clone())));
            match data {
                None => {
                    *built_for = None;
                    conv.clear();
                    vec![0.0; frames * 2]
                }
                Some((id, data)) => {
                    let key = (id, *normalize, Arc::as_ptr(&data) as usize);
                    if *built_for != Some(key) {
                        let ir = impulse_response(&data, sr, *normalize);
                        conv.set_ir(&ir, false);
                        *built_for = Some(key);
                    }
                    conv.process(&input, frames)
                }
            }
        }
        NodeKind::Panner3d {
            position,
            orientation,
            panning_model,
            distance_model,
            ref_distance,
            max_distance,
            rolloff_factor,
            cone_inner_angle,
            cone_outer_angle,
            cone_outer_gain,
            conv,
            hrtf_key,
        } => {
            let names = ["positionX", "positionY", "positionZ"];
            let onames = ["orientationX", "orientationY", "orientationZ"];
            let pos = [
                param_at(&position[0], names[0], t0, 0, ctx.param_inputs),
                param_at(&position[1], names[1], t0, 0, ctx.param_inputs),
                param_at(&position[2], names[2], t0, 0, ctx.param_inputs),
            ];
            let orient = [
                param_at(&orientation[0], onames[0], t0, 0, ctx.param_inputs),
                param_at(&orientation[1], onames[1], t0, 0, ctx.param_inputs),
                param_at(&orientation[2], onames[2], t0, 0, ctx.param_inputs),
            ];
            let spatial = spatialize(
                pos,
                orient,
                &ctx.listener,
                *distance_model,
                *ref_distance,
                *max_distance,
                *rolloff_factor,
                *cone_inner_angle,
                *cone_outer_angle,
                *cone_outer_gain,
            );
            // PannerNode reduz a entrada a mono antes de espacializar.
            let mut mono = vec![0.0f32; frames * 2];
            for i in 0..frames {
                let m = (input[i * 2] + input[i * 2 + 1]) * 0.5 * spatial.gain as f32;
                mono[i * 2] = m;
                mono[i * 2 + 1] = m;
            }
            match panning_model {
                PanningModel::EqualPower => {
                    let pan = spatial.azimuth_rad.sin().clamp(-1.0, 1.0);
                    let angle = (pan + 1.0) * std::f64::consts::FRAC_PI_4;
                    let (gl, gr) = (angle.cos() as f32, angle.sin() as f32);
                    for i in 0..frames {
                        mono[i * 2] *= gl * std::f32::consts::SQRT_2;
                        mono[i * 2 + 1] *= gr * std::f32::consts::SQRT_2;
                    }
                    mono
                }
                PanningModel::Hrtf => {
                    let key = (
                        spatial.azimuth_rad.to_degrees().round() as i32,
                        spatial.elevation_rad.to_degrees().round() as i32,
                    );
                    if *hrtf_key != Some(key) {
                        let (left, right) =
                            hrtf_hrir(f64::from(key.0), f64::from(key.1), sr as u32);
                        conv.set_ir(&[left, right], true);
                        *hrtf_key = Some(key);
                    }
                    conv.process(&mono, frames)
                }
            }
        }
        NodeKind::ChannelSplitter { channels } => {
            let mut out = vec![0.0f32; frames * 2];
            if ctx.output < (*channels).min(2) {
                for i in 0..frames {
                    let s = input[i * 2 + ctx.output as usize];
                    out[i * 2] = s;
                    out[i * 2 + 1] = s;
                }
            }
            out
        }
        NodeKind::ChannelMerger { .. } => input,
        NodeKind::MediaStreamDestination {
            ring,
            dropped_frames,
        } => {
            for frame in input.as_chunks::<2>().0 {
                if ring.len() >= MAX_MEDIA_STREAM_FRAMES * 2 {
                    ring.drain(..2);
                    *dropped_frames += 1;
                }
                ring.extend(frame.iter().copied());
            }
            input
        }
        NodeKind::MediaStreamSource { queue } => {
            let mut out = vec![0.0f32; frames * 2];
            let take = (frames * 2).min(queue.len());
            for slot in out.iter_mut().take(take) {
                *slot = queue.pop_front().unwrap_or(0.0);
            }
            out
        }
        // Worklet é processado em render_node (precisa da thread do
        // escopo); aqui nunca chega.
        NodeKind::Worklet { .. } => vec![0.0; frames * 2],
    };
    if let Some(t) = natural_end {
        if node.stop_time.is_none() {
            node.stop_time = Some(t);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// AudioWorklet: AudioWorkletGlobalScope Boa isolado em thread própria
// ---------------------------------------------------------------------------

/// Descritor de parâmetro vindo do `parameterDescriptors` do JS.
#[derive(Debug, Clone)]
struct WorkletParamDesc {
    name: String,
    default_value: f64,
    min_value: f64,
    max_value: f64,
    a_rate: bool,
}

enum WorkletRequest {
    LoadModule {
        code: String,
        reply: Sender<Result<(), String>>,
    },
    Create {
        id: u32,
        name: String,
        options_json: String,
        reply: Sender<Result<Vec<WorkletParamDesc>, String>>,
    },
    Process {
        id: u32,
        input: Vec<f32>,
        input_connected: bool,
        output_channels: u32,
        number_of_inputs: u32,
        /// (nome, valores a-rate[128] ou k-rate[1])
        params: Vec<(String, Vec<f64>)>,
        current_time: f64,
        current_frame: u64,
        reply: Sender<WorkletProcessReply>,
    },
    Message {
        id: u32,
        data_json: String,
    },
    Drain {
        reply: Sender<Vec<(u32, String)>>,
    },
}

struct WorkletProcessReply {
    samples: Vec<f32>,
    keep_alive: bool,
    messages: Vec<(u32, String)>,
    error: Option<String>,
}

struct WorkletHandle {
    tx: Sender<WorkletRequest>,
    /// Timeout/queda da thread: escopo morto, worklets viram silêncio.
    poisoned: bool,
}

/// Bootstrap do escopo: sem DOM/window/fetch — só a superfície da spec.
const WORKLET_SCOPE_JS: &str = r#"
var __wk_processors = {};
var __wk_instances = {};
var __wk_outbox = [];
var __wk_creating_id = 0;
var currentTime = 0;
var currentFrame = 0;
function registerProcessor(name, ctor) {
  name = String(name);
  if (__wk_processors[name]) {
    throw new Error("processador já registrado: " + name);
  }
  if (typeof ctor !== "function") {
    throw new Error("registerProcessor espera uma classe");
  }
  __wk_processors[name] = ctor;
}
function AudioWorkletProcessor(options) {
  var id = __wk_creating_id;
  this.port = {
    onmessage: null,
    postMessage: function (data) {
      var json;
      try { json = JSON.stringify(data === undefined ? null : data); }
      catch (e) { json = "null"; }
      if (__wk_outbox.length < 1024) __wk_outbox.push({ node: id, data: json });
    },
    start: function () {},
    close: function () {}
  };
}
var console = {
  log: function () {
    var parts = [];
    for (var i = 0; i < arguments.length; i++) parts.push(String(arguments[i]));
    if (__wk_outbox.length < 1024) {
      __wk_outbox.push({ node: 0, data: JSON.stringify({ __console: parts.join(" ") }) });
    }
  }
};
console.warn = console.log;
console.error = console.log;
function __wk_descriptors(ctor) {
  var list = ctor.parameterDescriptors || [];
  var out = [];
  for (var i = 0; i < list.length && i < 64; i++) {
    var d = list[i] || {};
    out.push({
      name: String(d.name || ""),
      defaultValue: typeof d.defaultValue === "number" ? d.defaultValue : 0,
      minValue: typeof d.minValue === "number" ? d.minValue : -3.4028235e38,
      maxValue: typeof d.maxValue === "number" ? d.maxValue : 3.4028235e38,
      automationRate: d.automationRate === "k-rate" ? "k-rate" : "a-rate"
    });
  }
  return out;
}
function __wk_create(id, name, optionsJson) {
  var ctor = __wk_processors[name];
  if (!ctor) throw new Error("processador não registrado: " + name);
  var options = {};
  try { options = JSON.parse(optionsJson || "{}"); } catch (e) {}
  __wk_creating_id = id;
  var processor;
  try { processor = new ctor(options); }
  finally { __wk_creating_id = 0; }
  if (!processor || typeof processor.process !== "function") {
    throw new Error("processador sem método process(): " + name);
  }
  __wk_instances[id] = processor;
  return JSON.stringify(__wk_descriptors(ctor));
}
function __wk_process(id, inL, inR, hasInput, numberOfInputs, outChannels,
                      params, time, frame) {
  currentTime = time;
  currentFrame = frame;
  var processor = __wk_instances[id];
  var outL = new Float32Array(128);
  var outR = new Float32Array(128);
  if (!processor) return [Array.from(outL), Array.from(outR), 0, "sem processador"];
  var inputs = [];
  if (numberOfInputs > 0) {
    inputs.push(hasInput
      ? [Float32Array.from(inL), Float32Array.from(inR)]
      : []);
  }
  var outputs = [outChannels > 1 ? [outL, outR] : [outL]];
  var parameters = {};
  for (var name in params) parameters[name] = Float32Array.from(params[name]);
  var keepAlive;
  try {
    keepAlive = processor.process(inputs, outputs, parameters);
  } catch (e) {
    return [Array.from(new Float32Array(128)), Array.from(new Float32Array(128)),
            0, String(e && e.message ? e.message : e)];
  }
  return [Array.from(outL), Array.from(outChannels > 1 ? outR : outL),
          keepAlive === false ? 0 : 1, ""];
}
function __wk_deliver(id, dataJson) {
  var processor = __wk_instances[id];
  if (!processor || !processor.port ||
      typeof processor.port.onmessage !== "function") return;
  var data = null;
  try { data = JSON.parse(dataJson); } catch (e) {}
  processor.port.onmessage({ data: data });
}
function __wk_take_outbox() {
  var out = __wk_outbox;
  __wk_outbox = [];
  return JSON.stringify(out);
}
"#;

fn worklet_thread(sample_rate: u32, rx: Receiver<WorkletRequest>) {
    use boa_engine::{js_string, Context, JsString, JsValue, Source};
    let mut ctx = Context::default();
    // Processador hostil não congela a thread: tetos do Boa.
    let mut limits = boa_engine::vm::RuntimeLimits::default();
    limits.set_loop_iteration_limit(1_000_000);
    limits.set_recursion_limit(512);
    limits.set_stack_size_limit(1024 * 1024);
    ctx.set_runtime_limits(limits);
    let bootstrap = format!("var sampleRate = {sample_rate};\n{WORKLET_SCOPE_JS}");
    if ctx.eval(Source::from_bytes(bootstrap.as_bytes())).is_err() {
        return;
    }
    let call = |ctx: &mut Context, name: &str, args: &[JsValue]| -> Result<JsValue, String> {
        let func = ctx
            .global_object()
            .get(JsString::from(name), ctx)
            .map_err(|e| e.to_string())?;
        let Some(func) = func.as_object() else {
            return Err(format!("{name} ausente no escopo"));
        };
        func.call(&JsValue::undefined(), args, ctx)
            .map_err(|e| e.to_string())
    };
    let take_outbox = |ctx: &mut Context| -> Vec<(u32, String)> {
        let Ok(value) = call(ctx, "__wk_take_outbox", &[]) else {
            return Vec::new();
        };
        let Some(text) = value.as_string().map(|s| s.to_std_string_lossy()) else {
            return Vec::new();
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
            return Vec::new();
        };
        parsed
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some((
                            item.get("node")?.as_u64()? as u32,
                            item.get("data")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let _ = js_string!("sampleRate");
    while let Ok(request) = rx.recv() {
        match request {
            WorkletRequest::LoadModule { code, reply } => {
                let result = ctx
                    .eval(Source::from_bytes(code.as_bytes()))
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let _ = reply.send(result);
            }
            WorkletRequest::Create {
                id,
                name,
                options_json,
                reply,
            } => {
                let result = call(
                    &mut ctx,
                    "__wk_create",
                    &[
                        JsValue::from(id),
                        JsValue::from(JsString::from(name.as_str())),
                        JsValue::from(JsString::from(options_json.as_str())),
                    ],
                )
                .and_then(|value| {
                    let text = value
                        .as_string()
                        .map(|s| s.to_std_string_lossy())
                        .ok_or_else(|| "descritores inválidos".to_string())?;
                    let parsed: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    let mut descs = Vec::new();
                    if let Some(items) = parsed.as_array() {
                        for item in items {
                            let Some(name) = item.get("name").and_then(Value::as_str) else {
                                continue;
                            };
                            if name.is_empty() || name.len() > 128 {
                                continue;
                            }
                            descs.push(WorkletParamDesc {
                                name: name.to_string(),
                                default_value: jnum(item.get("defaultValue")).unwrap_or(0.0),
                                min_value: jnum(item.get("minValue")).unwrap_or(-3.4e38),
                                max_value: jnum(item.get("maxValue")).unwrap_or(3.4e38),
                                a_rate: item.get("automationRate").and_then(Value::as_str)
                                    != Some("k-rate"),
                            });
                        }
                    }
                    Ok(descs)
                });
                let _ = reply.send(result);
            }
            WorkletRequest::Process {
                id,
                input,
                input_connected,
                output_channels,
                number_of_inputs,
                params,
                current_time,
                current_frame,
                reply,
            } => {
                let frames = input.len() / 2;
                let mut left = Vec::with_capacity(RENDER_QUANTUM);
                let mut right = Vec::with_capacity(RENDER_QUANTUM);
                for i in 0..RENDER_QUANTUM {
                    left.push(JsValue::from(f64::from(
                        input.get(i * 2).copied().unwrap_or(0.0),
                    )));
                    right.push(JsValue::from(f64::from(
                        input.get(i * 2 + 1).copied().unwrap_or(0.0),
                    )));
                }
                let params_obj = boa_engine::JsObject::with_object_proto(ctx.intrinsics());
                for (name, values) in &params {
                    let array = boa_engine::object::builtins::JsArray::from_iter(
                        values.iter().map(|v| JsValue::from(*v)),
                        &mut ctx,
                    );
                    let _ = params_obj.create_data_property_or_throw(
                        JsString::from(name.as_str()),
                        JsValue::from(array),
                        &mut ctx,
                    );
                }
                let args = [
                    JsValue::from(id),
                    JsValue::from(boa_engine::object::builtins::JsArray::from_iter(
                        left, &mut ctx,
                    )),
                    JsValue::from(boa_engine::object::builtins::JsArray::from_iter(
                        right, &mut ctx,
                    )),
                    JsValue::from(input_connected),
                    JsValue::from(number_of_inputs),
                    JsValue::from(output_channels),
                    JsValue::from(params_obj),
                    JsValue::from(current_time),
                    JsValue::from(current_frame as f64),
                ];
                let mut samples = vec![0.0f32; frames * 2];
                let mut keep_alive = false;
                let mut error = None;
                match call(&mut ctx, "__wk_process", &args) {
                    Ok(value) => {
                        if let Some(array) = value.as_object().and_then(|obj| {
                            boa_engine::object::builtins::JsArray::from_object(obj.clone()).ok()
                        }) {
                            let read_channel = |ctx: &mut Context, idx: i64| -> Vec<f32> {
                                let Ok(channel) = array.at(idx, ctx) else {
                                    return Vec::new();
                                };
                                let Some(channel) = channel.as_object().and_then(|obj| {
                                    boa_engine::object::builtins::JsArray::from_object(obj.clone())
                                        .ok()
                                }) else {
                                    return Vec::new();
                                };
                                (0..RENDER_QUANTUM as i64)
                                    .map(|i| {
                                        channel
                                            .at(i, ctx)
                                            .ok()
                                            .and_then(|v| v.as_number())
                                            .map(|n| n as f32)
                                            .unwrap_or(0.0)
                                    })
                                    .collect()
                            };
                            let out_l = read_channel(&mut ctx, 0);
                            let out_r = read_channel(&mut ctx, 1);
                            for i in 0..frames.min(RENDER_QUANTUM) {
                                samples[i * 2] = out_l.get(i).copied().unwrap_or(0.0);
                                samples[i * 2 + 1] = out_r.get(i).copied().unwrap_or(0.0);
                            }
                            keep_alive = array
                                .at(2, &mut ctx)
                                .ok()
                                .and_then(|v| v.as_number())
                                .is_some_and(|n| n != 0.0);
                            if let Ok(err) = array.at(3, &mut ctx) {
                                if let Some(text) = err.as_string().map(|s| s.to_std_string_lossy())
                                {
                                    if !text.is_empty() {
                                        error = Some(text);
                                    }
                                }
                            }
                        } else {
                            error = Some("retorno inválido do process()".to_string());
                        }
                    }
                    Err(e) => error = Some(e),
                }
                let messages = take_outbox(&mut ctx);
                let _ = reply.send(WorkletProcessReply {
                    samples,
                    keep_alive,
                    messages,
                    error,
                });
            }
            WorkletRequest::Message { id, data_json } => {
                let _ = call(
                    &mut ctx,
                    "__wk_deliver",
                    &[
                        JsValue::from(id),
                        JsValue::from(JsString::from(data_json.as_str())),
                    ],
                );
            }
            WorkletRequest::Drain { reply } => {
                let _ = reply.send(take_outbox(&mut ctx));
            }
        }
    }
}

impl AudioGraph {
    fn ensure_worklet(&mut self) -> Result<&mut WorkletHandle, String> {
        if self.worklet.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<WorkletRequest>();
            let sample_rate = self.sample_rate;
            std::thread::Builder::new()
                .name("miniapp-audioworklet".to_string())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || worklet_thread(sample_rate, rx))
                .map_err(|e| format!("thread do AudioWorklet: {e}"))?;
            self.worklet = Some(WorkletHandle {
                tx,
                poisoned: false,
            });
        }
        match self.worklet.as_mut() {
            Some(handle) if !handle.poisoned => Ok(handle),
            _ => Err("escopo AudioWorklet indisponível (envenenado)".to_string()),
        }
    }

    /// Carrega um módulo no escopo (comando `workletModule`).
    fn load_worklet_module(&mut self, module_id: u64, code: &str) -> bool {
        let result = if code.len() > MAX_WORKLET_MODULE_BYTES {
            Err("módulo AudioWorklet grande demais".to_string())
        } else if self.worklet_modules >= MAX_WORKLET_MODULES {
            Err("módulos AudioWorklet demais".to_string())
        } else {
            match self.ensure_worklet() {
                Ok(handle) => {
                    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                    if handle
                        .tx
                        .send(WorkletRequest::LoadModule {
                            code: code.to_string(),
                            reply: reply_tx,
                        })
                        .is_err()
                    {
                        handle.poisoned = true;
                        Err("thread do AudioWorklet morreu".to_string())
                    } else {
                        match reply_rx.recv_timeout(Duration::from_secs(5)) {
                            Ok(result) => result,
                            Err(_) => {
                                handle.poisoned = true;
                                Err("timeout carregando módulo AudioWorklet".to_string())
                            }
                        }
                    }
                }
                Err(e) => Err(e),
            }
        };
        let ok = result.is_ok();
        if ok {
            self.worklet_modules += 1;
        }
        self.aux_events.push(AudioAuxEvent::WorkletModuleLoaded {
            module_id,
            ok,
            error: result.err().unwrap_or_default(),
        });
        ok
    }

    fn process_worklet_node(
        &mut self,
        id: u32,
        input: Vec<f32>,
        input_connected: bool,
        frames: usize,
        t0: f64,
        param_inputs: &HashMap<String, Vec<f32>>,
    ) -> Vec<f32> {
        let silence = vec![0.0; frames * 2];
        // Coleta parâmetros e estado sem segurar o nó durante a espera.
        let (params, number_of_inputs, output_channels) = match self.nodes.get(&id) {
            Some(Node {
                kind:
                    NodeKind::Worklet {
                        params,
                        active,
                        number_of_inputs,
                        output_channels,
                        ..
                    },
                ..
            }) => {
                if !active {
                    return silence;
                }
                let sr = f64::from(self.sample_rate);
                let collected: Vec<(String, Vec<f64>)> = params
                    .iter()
                    .map(|(name, wp)| {
                        let values = if wp.a_rate {
                            (0..RENDER_QUANTUM)
                                .map(|i| {
                                    param_at(&wp.param, name, t0 + i as f64 / sr, i, param_inputs)
                                })
                                .collect()
                        } else {
                            vec![param_at(&wp.param, name, t0, 0, param_inputs)]
                        };
                        (name.clone(), values)
                    })
                    .collect();
                (collected, *number_of_inputs, *output_channels)
            }
            _ => return silence,
        };
        let current_frame = self.frame_pos;
        let reply = {
            let Some(handle) = self.worklet.as_mut() else {
                return silence;
            };
            if handle.poisoned {
                return silence;
            }
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let sent = handle.tx.send(WorkletRequest::Process {
                id,
                input,
                input_connected,
                output_channels,
                number_of_inputs,
                params,
                current_time: t0,
                current_frame,
                reply: reply_tx,
            });
            if sent.is_err() {
                handle.poisoned = true;
                self.aux_events.push(AudioAuxEvent::WorkletError {
                    node: id,
                    message: "thread do AudioWorklet morreu".to_string(),
                });
                return silence;
            }
            // Quantum é 128 frames: 1 s é folga enorme (mesmo com a
            // thread disputando CPU); estouro = processador travado,
            // escopo envenenado (silêncio daqui em diante) em vez de
            // congelar o render.
            match reply_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(reply) => reply,
                Err(_) => {
                    handle.poisoned = true;
                    self.aux_events.push(AudioAuxEvent::WorkletError {
                        node: id,
                        message: "process() estourou o timeout; escopo desativado".to_string(),
                    });
                    return silence;
                }
            }
        };
        for (node, data_json) in reply.messages {
            self.aux_events
                .push(AudioAuxEvent::WorkletMessage { node, data_json });
        }
        if let Some(error) = reply.error {
            if let Some(Node {
                kind: NodeKind::Worklet { active, .. },
                ..
            }) = self.nodes.get_mut(&id)
            {
                *active = false;
            }
            self.aux_events.push(AudioAuxEvent::WorkletError {
                node: id,
                message: error,
            });
            return silence;
        }
        // return false sem entrada conectada = processador acabou
        // (com entrada, segue sendo chamado: efeito pode ter cauda).
        if !reply.keep_alive && !input_connected {
            if let Some(Node {
                kind: NodeKind::Worklet { active, .. },
                ..
            }) = self.nodes.get_mut(&id)
            {
                *active = false;
            }
        }
        let mut out = reply.samples;
        out.resize(frames * 2, 0.0);
        out
    }
}

// ---------------------------------------------------------------------------
// Comandos JSON (shim JS -> grafo), validados como o canvas 2D
// ---------------------------------------------------------------------------

fn jnum(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}
fn jid(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64)
        .filter(|n| *n <= u64::from(u32::MAX))
        .map(|n| n as u32)
}
fn jstr(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}
fn jbool(v: Option<&Value>) -> bool {
    v.and_then(Value::as_bool).unwrap_or(false)
}

impl AudioGraph {
    /// Aplica um lote JSON: `{"commands":[{...}, ...]}` ou array puro.
    /// Comando inválido é ignorado (nunca derruba o lote nem o grafo).
    /// Retorna quantos comandos foram aceitos.
    pub fn apply_json(&mut self, raw: &str) -> usize {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return 0;
        };
        let commands = match value.get("commands").and_then(Value::as_array) {
            Some(arr) => arr.clone(),
            None => match value.as_array() {
                Some(arr) => arr.clone(),
                None => return 0,
            },
        };
        let mut accepted = 0usize;
        for cmd in commands.iter().take(MAX_COMMANDS_PER_BATCH) {
            if self.apply_command(cmd) {
                accepted += 1;
            }
        }
        accepted
    }

    fn apply_command(&mut self, cmd: &Value) -> bool {
        let Some(op) = jstr(cmd.get("op")) else {
            return false;
        };
        match op {
            "resume" => {
                self.resume();
                true
            }
            "suspend" => {
                self.suspend();
                true
            }
            "close" => {
                self.close();
                true
            }
            "create" => {
                let (Some(id), Some(kind)) = (jid(cmd.get("node")), jstr(cmd.get("kind"))) else {
                    return false;
                };
                if kind == "worklet" {
                    return self.create_worklet_node(id, cmd);
                }
                let node_kind = match kind {
                    "gain" => NodeKind::Gain {
                        gain: AudioParam::new(1.0, -1.0e6, 1.0e6),
                    },
                    "oscillator" => NodeKind::Oscillator {
                        osc_type: OscillatorType::parse(jstr(cmd.get("type")).unwrap_or("sine")),
                        frequency: AudioParam::new(440.0, 0.0, 100_000.0),
                        detune: AudioParam::new(0.0, -153_600.0, 153_600.0),
                        phase: 0.0,
                        custom: None,
                    },
                    "bufferSource" => NodeKind::BufferSource {
                        buffer: None,
                        playback_rate: AudioParam::new(1.0, 0.0, 16.0),
                        detune: AudioParam::new(0.0, -153_600.0, 153_600.0),
                        loop_: false,
                        loop_start: 0.0,
                        loop_end: 0.0,
                        pos: 0.0,
                        offset: 0.0,
                    },
                    "constant" => NodeKind::ConstantSource {
                        offset: AudioParam::new(1.0, -1.0e6, 1.0e6),
                    },
                    "biquad" => NodeKind::Biquad {
                        filter_type: BiquadType::parse(jstr(cmd.get("type")).unwrap_or("lowpass")),
                        frequency: AudioParam::new(350.0, 0.0, 100_000.0),
                        q: AudioParam::new(1.0, 0.0001, 1000.0),
                        gain: AudioParam::new(0.0, -40.0, 40.0),
                        detune: AudioParam::new(0.0, -153_600.0, 153_600.0),
                        state: [[0.0; 4]; 2],
                    },
                    "analyser" => NodeKind::Analyser {
                        fft_size: 2048,
                        smoothing: 0.8,
                        min_db: -100.0,
                        max_db: -30.0,
                        history: Vec::new(),
                        freq_smoothed: Vec::new(),
                    },
                    "panner" => NodeKind::StereoPanner {
                        pan: AudioParam::new(0.0, -1.0, 1.0),
                    },
                    "delay" => NodeKind::Delay {
                        delay_time: AudioParam::new(0.0, 0.0, 10.0),
                        max_delay: clamp(jnum(cmd.get("maxDelay")).unwrap_or(1.0), 0.0, 10.0),
                        ring: Vec::new(),
                        write: 0,
                    },
                    "media" => NodeKind::MediaElement {
                        state: MediaElementState::default(),
                    },
                    "waveshaper" => NodeKind::WaveShaper {
                        curve: Vec::new(),
                        oversample: 1,
                    },
                    "compressor" => NodeKind::DynamicsCompressor {
                        threshold: AudioParam::new(-24.0, -100.0, 0.0),
                        knee: AudioParam::new(30.0, 0.0, 40.0),
                        ratio: AudioParam::new(12.0, 1.0, 20.0),
                        attack: AudioParam::new(0.003, 0.0, 1.0),
                        release: AudioParam::new(0.25, 0.0, 1.0),
                        envelope: 0.0,
                        reduction_db: 0.0,
                    },
                    "iir" => {
                        let read = |key: &str| -> Vec<f64> {
                            cmd.get(key)
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .take(64)
                                        .filter_map(|v| v.as_f64().filter(|n| n.is_finite()))
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        let mut feedforward = read("feedforward");
                        let mut feedback = read("feedback");
                        if feedforward.is_empty() || feedback.is_empty() || feedback[0] == 0.0 {
                            return false;
                        }
                        let a0 = feedback[0];
                        for v in feedforward.iter_mut().chain(feedback.iter_mut()) {
                            *v /= a0;
                        }
                        let order = feedforward.len().max(feedback.len());
                        NodeKind::IirFilter {
                            feedforward,
                            feedback,
                            x_hist: [vec![0.0; order], vec![0.0; order]],
                            y_hist: [vec![0.0; order], vec![0.0; order]],
                        }
                    }
                    "convolver" => NodeKind::Convolver {
                        buffer: None,
                        normalize: true,
                        conv: Box::new(PartitionedConvolver::new()),
                        built_for: None,
                    },
                    "panner3d" => {
                        let p = |v: f64| AudioParam::new(v, -1.0e6, 1.0e6);
                        NodeKind::Panner3d {
                            position: [p(0.0), p(0.0), p(0.0)],
                            orientation: [p(1.0), p(0.0), p(0.0)],
                            panning_model: PanningModel::EqualPower,
                            distance_model: DistanceModel::Inverse,
                            ref_distance: 1.0,
                            max_distance: 10_000.0,
                            rolloff_factor: 1.0,
                            cone_inner_angle: 360.0,
                            cone_outer_angle: 360.0,
                            cone_outer_gain: 0.0,
                            conv: Box::new(PartitionedConvolver::new()),
                            hrtf_key: None,
                        }
                    }
                    "splitter" => NodeKind::ChannelSplitter {
                        channels: jid(cmd.get("channels")).unwrap_or(6).clamp(1, 32),
                    },
                    "merger" => NodeKind::ChannelMerger {
                        channels: jid(cmd.get("channels")).unwrap_or(6).clamp(1, 32),
                    },
                    "mediaStreamDestination" => NodeKind::MediaStreamDestination {
                        ring: VecDeque::new(),
                        dropped_frames: 0,
                    },
                    "mediaStreamSource" => NodeKind::MediaStreamSource {
                        queue: VecDeque::new(),
                    },
                    _ => return false,
                };
                self.create_node(id, node_kind)
            }
            "connect" => match (jid(cmd.get("from")), jid(cmd.get("to"))) {
                (Some(from), Some(to)) => self.connect(Edge {
                    from,
                    to,
                    output: jid(cmd.get("output")).unwrap_or(0),
                    input: jid(cmd.get("input")).unwrap_or(0),
                    param: jstr(cmd.get("param")).map(str::to_string),
                }),
                _ => false,
            },
            "disconnect" => match jid(cmd.get("from")) {
                Some(from) => {
                    self.disconnect(
                        from,
                        jid(cmd.get("to")),
                        jid(cmd.get("output")),
                        jid(cmd.get("input")),
                        jstr(cmd.get("param")),
                    );
                    true
                }
                None => false,
            },
            "param" => {
                // {node, name, value} — setter intrínseco.
                let (Some(id), Some(name), Some(value)) = (
                    jid(cmd.get("node")),
                    jstr(cmd.get("name")),
                    jnum(cmd.get("value")),
                ) else {
                    return false;
                };
                if id == DESTINATION_ID {
                    return match self.listener.param_mut(name) {
                        Some(param) => {
                            param.set_value(value);
                            true
                        }
                        None => false,
                    };
                }
                match self.nodes.get_mut(&id).and_then(|n| n.param_mut(name)) {
                    Some(param) => {
                        param.set_value(value);
                        true
                    }
                    None => false,
                }
            }
            "automation" => {
                let (Some(id), Some(name), Some(kind)) = (
                    jid(cmd.get("node")),
                    jstr(cmd.get("name")),
                    jstr(cmd.get("kind")),
                ) else {
                    return false;
                };
                let param = if id == DESTINATION_ID {
                    self.listener.param_mut(name)
                } else {
                    self.nodes.get_mut(&id).and_then(|n| n.param_mut(name))
                };
                let Some(param) = param else {
                    return false;
                };
                match kind {
                    "setValueAtTime" => match (jnum(cmd.get("value")), jnum(cmd.get("time"))) {
                        (Some(v), Some(t)) => {
                            param.set_value_at_time(v, t);
                            true
                        }
                        _ => false,
                    },
                    "linearRamp" => match (jnum(cmd.get("value")), jnum(cmd.get("time"))) {
                        (Some(v), Some(t)) => {
                            param.linear_ramp_to_value_at_time(v, t);
                            true
                        }
                        _ => false,
                    },
                    "exponentialRamp" => match (jnum(cmd.get("value")), jnum(cmd.get("time"))) {
                        (Some(v), Some(t)) => {
                            param.exponential_ramp_to_value_at_time(v, t);
                            true
                        }
                        _ => false,
                    },
                    "setTarget" => match (
                        jnum(cmd.get("value")),
                        jnum(cmd.get("time")),
                        jnum(cmd.get("timeConstant")),
                    ) {
                        (Some(v), Some(t), Some(tc)) => {
                            param.set_target_at_time(v, t, tc);
                            true
                        }
                        _ => false,
                    },
                    "setValueCurve" => {
                        let values: Vec<f64> = cmd
                            .get("values")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .take(8192)
                                    .filter_map(|v| v.as_f64().filter(|n| n.is_finite()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        match (jnum(cmd.get("time")), jnum(cmd.get("duration"))) {
                            (Some(t), Some(d)) if !values.is_empty() => {
                                param.set_value_curve_at_time(values, t, d);
                                true
                            }
                            _ => false,
                        }
                    }
                    "cancel" => {
                        param.cancel_scheduled_values(jnum(cmd.get("time")).unwrap_or(0.0));
                        true
                    }
                    "cancelAndHold" => {
                        param.cancel_and_hold_at_time(jnum(cmd.get("time")).unwrap_or(0.0));
                        true
                    }
                    _ => false,
                }
            }
            "start" => {
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                let when = jnum(cmd.get("when")).unwrap_or_else(|| self.current_time());
                let offset = jnum(cmd.get("offset")).unwrap_or(0.0).max(0.0);
                let buffer_rate = match self.nodes.get(&id).map(|n| &n.kind) {
                    Some(NodeKind::BufferSource { buffer, .. }) => buffer
                        .and_then(|b| self.buffers.get(&b))
                        .map(|b| f64::from(b.sample_rate))
                        .unwrap_or(f64::from(self.sample_rate)),
                    _ => f64::from(self.sample_rate),
                };
                match self.nodes.get_mut(&id) {
                    Some(node) => {
                        if node.start_time.is_some() {
                            return false; // spec: start duas vezes = erro
                        }
                        node.start_time = Some(when.max(0.0));
                        if let NodeKind::BufferSource {
                            pos, offset: off, ..
                        } = &mut node.kind
                        {
                            *off = offset;
                            *pos = offset * buffer_rate;
                        }
                        true
                    }
                    None => false,
                }
            }
            "stop" => {
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                let when = jnum(cmd.get("when")).unwrap_or_else(|| self.current_time());
                match self.nodes.get_mut(&id) {
                    Some(node) => {
                        node.stop_time = Some(when.max(0.0));
                        true
                    }
                    None => false,
                }
            }
            "setType" => {
                let (Some(id), Some(ty)) = (jid(cmd.get("node")), jstr(cmd.get("type"))) else {
                    return false;
                };
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::Oscillator { osc_type, .. }) => {
                        *osc_type = OscillatorType::parse(ty);
                        true
                    }
                    Some(NodeKind::Biquad { filter_type, .. }) => {
                        *filter_type = BiquadType::parse(ty);
                        true
                    }
                    _ => false,
                }
            }
            "setPeriodicWave" => {
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                let read = |key: &str| -> Vec<f32> {
                    cmd.get(key)
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .take(4096)
                                .filter_map(|v| v.as_f64().filter(|n| n.is_finite()))
                                .map(|n| n as f32)
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let (real, imag) = (read("real"), read("imag"));
                if real.is_empty() || real.len() != imag.len() {
                    return false;
                }
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::Oscillator {
                        osc_type, custom, ..
                    }) => {
                        *osc_type = OscillatorType::Custom;
                        *custom = Some((real, imag));
                        true
                    }
                    _ => false,
                }
            }
            "setBuffer" => {
                let (Some(id), Some(buffer)) = (jid(cmd.get("node")), jid(cmd.get("buffer")))
                else {
                    return false;
                };
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::BufferSource { buffer: slot, .. }) => {
                        *slot = Some(buffer);
                        true
                    }
                    Some(NodeKind::Convolver { buffer: slot, .. }) => {
                        *slot = Some(buffer);
                        true
                    }
                    Some(NodeKind::MediaElement { state }) => {
                        state.buffer = Some(buffer);
                        state.pos_frames = 0.0;
                        state.ended = false;
                        true
                    }
                    _ => false,
                }
            }
            "setLoop" => {
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::BufferSource {
                        loop_,
                        loop_start,
                        loop_end,
                        ..
                    }) => {
                        *loop_ = jbool(cmd.get("loop"));
                        *loop_start = jnum(cmd.get("loopStart")).unwrap_or(0.0).max(0.0);
                        *loop_end = jnum(cmd.get("loopEnd")).unwrap_or(0.0).max(0.0);
                        true
                    }
                    Some(NodeKind::MediaElement { state }) => {
                        state.loop_ = jbool(cmd.get("loop"));
                        true
                    }
                    _ => false,
                }
            }
            "analyserConfig" => {
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::Analyser {
                        fft_size,
                        smoothing,
                        min_db,
                        max_db,
                        ..
                    }) => {
                        if let Some(n) = cmd.get("fftSize").and_then(Value::as_u64) {
                            let n = n as usize;
                            if (32..=32768).contains(&n) && n.is_power_of_two() {
                                *fft_size = n;
                            }
                        }
                        if let Some(s) = jnum(cmd.get("smoothing")) {
                            *smoothing = clamp(s, 0.0, 1.0);
                        }
                        if let Some(s) = jnum(cmd.get("minDecibels")) {
                            *min_db = clamp(s, -200.0, 0.0);
                        }
                        if let Some(s) = jnum(cmd.get("maxDecibels")) {
                            *max_db = clamp(s, -200.0, 50.0);
                        }
                        true
                    }
                    _ => false,
                }
            }
            "createBuffer" => {
                // {buffer, sampleRate, channels: [[...], [...]]}
                let (Some(id), Some(rate)) = (
                    jid(cmd.get("buffer")),
                    cmd.get("sampleRate").and_then(Value::as_u64),
                ) else {
                    return false;
                };
                let Some(channels_json) = cmd.get("channels").and_then(Value::as_array) else {
                    return false;
                };
                if channels_json.is_empty() || channels_json.len() > 2 {
                    return false;
                }
                let mut channels: Vec<Vec<f32>> = Vec::new();
                for ch in channels_json {
                    let Some(samples) = ch.as_array() else {
                        return false;
                    };
                    if samples.len() > MAX_BUFFER_SAMPLES {
                        return false;
                    }
                    channels.push(
                        samples
                            .iter()
                            .map(|v| {
                                v.as_f64()
                                    .filter(|n| n.is_finite())
                                    .map(|n| n.clamp(-4.0, 4.0) as f32)
                                    .unwrap_or(0.0)
                            })
                            .collect(),
                    );
                }
                match AudioBufferData::new(rate.clamp(8_000, 192_000) as u32, channels) {
                    Some(data) => self.insert_buffer(id, data),
                    None => false,
                }
            }
            "decodeBuffer" => {
                // {buffer, dataBase64} — decodeAudioData/<audio src>.
                let (Some(id), Some(b64)) = (jid(cmd.get("buffer")), jstr(cmd.get("dataBase64")))
                else {
                    return false;
                };
                if b64.len() > 64 * 1024 * 1024 {
                    return false;
                }
                let Some(bytes) = base64_decode(b64) else {
                    return false;
                };
                match decode_audio(&bytes) {
                    Ok(data) => self.insert_buffer(id, data),
                    Err(_) => false,
                }
            }
            "media" => {
                // <audio>: {node, action: play|pause|seek|volume|rate, value}
                let (Some(id), Some(action)) = (jid(cmd.get("node")), jstr(cmd.get("action")))
                else {
                    return false;
                };
                let sample_rate = self.sample_rate;
                let buffers = &self.buffers;
                let mut wake = false;
                let result = match self.nodes.get_mut(&id) {
                    Some(node) => match &mut node.kind {
                        NodeKind::MediaElement { state } => match action {
                            "play" => {
                                if state.ended {
                                    state.pos_frames = 0.0;
                                    state.ended = false;
                                    node.ended_fired = false;
                                }
                                state.playing = true;
                                wake = true;
                                true
                            }
                            "pause" => {
                                state.playing = false;
                                true
                            }
                            "seek" => {
                                let secs = jnum(cmd.get("value")).unwrap_or(0.0).max(0.0);
                                let rate = state
                                    .buffer
                                    .and_then(|b| buffers.get(&b))
                                    .map(|b| f64::from(b.sample_rate))
                                    .unwrap_or(f64::from(sample_rate));
                                state.pos_frames = secs * rate;
                                state.ended = false;
                                node.ended_fired = false;
                                true
                            }
                            "volume" => {
                                state.volume =
                                    clamp(jnum(cmd.get("value")).unwrap_or(1.0), 0.0, 1.0);
                                true
                            }
                            "rate" => {
                                state.playback_rate =
                                    clamp(jnum(cmd.get("value")).unwrap_or(1.0), 0.0625, 16.0);
                                true
                            }
                            _ => false,
                        },
                        _ => false,
                    },
                    None => false,
                };
                // <audio> tocando acorda o contexto.
                if wake && self.state == ContextState::Suspended {
                    self.resume();
                }
                result
            }
            "config" => {
                // Propriedades não-param: waveshaper/convolver/panner.
                let Some(id) = jid(cmd.get("node")) else {
                    return false;
                };
                match self.nodes.get_mut(&id).map(|n| &mut n.kind) {
                    Some(NodeKind::WaveShaper { curve, oversample }) => {
                        if let Some(values) = cmd.get("curve") {
                            if values.is_null() {
                                curve.clear();
                            } else if let Some(arr) = values.as_array() {
                                if arr.len() > 65_536 {
                                    return false;
                                }
                                *curve = arr
                                    .iter()
                                    .map(|v| {
                                        v.as_f64()
                                            .filter(|n| n.is_finite())
                                            .map(|n| n.clamp(-4.0, 4.0) as f32)
                                            .unwrap_or(0.0)
                                    })
                                    .collect();
                            }
                        }
                        if let Some(factor) = jid(cmd.get("oversample")) {
                            *oversample = match factor {
                                2 => 2,
                                4 => 4,
                                _ => 1,
                            };
                        }
                        true
                    }
                    Some(NodeKind::Convolver { normalize, .. }) => {
                        if let Some(value) = cmd.get("normalize").and_then(Value::as_bool) {
                            *normalize = value;
                        }
                        true
                    }
                    Some(NodeKind::Panner3d {
                        panning_model,
                        distance_model,
                        ref_distance,
                        max_distance,
                        rolloff_factor,
                        cone_inner_angle,
                        cone_outer_angle,
                        cone_outer_gain,
                        ..
                    }) => {
                        if let Some(model) = jstr(cmd.get("panningModel")) {
                            *panning_model = if model == "HRTF" {
                                PanningModel::Hrtf
                            } else {
                                PanningModel::EqualPower
                            };
                        }
                        if let Some(model) = jstr(cmd.get("distanceModel")) {
                            *distance_model = match model {
                                "linear" => DistanceModel::Linear,
                                "exponential" => DistanceModel::Exponential,
                                _ => DistanceModel::Inverse,
                            };
                        }
                        if let Some(v) = jnum(cmd.get("refDistance")) {
                            *ref_distance = clamp(v, 0.0001, 1.0e6);
                        }
                        if let Some(v) = jnum(cmd.get("maxDistance")) {
                            *max_distance = clamp(v, 0.0001, 1.0e9);
                        }
                        if let Some(v) = jnum(cmd.get("rolloffFactor")) {
                            *rolloff_factor = clamp(v, 0.0, 1.0e6);
                        }
                        if let Some(v) = jnum(cmd.get("coneInnerAngle")) {
                            *cone_inner_angle = clamp(v, 0.0, 360.0);
                        }
                        if let Some(v) = jnum(cmd.get("coneOuterAngle")) {
                            *cone_outer_angle = clamp(v, 0.0, 360.0);
                        }
                        if let Some(v) = jnum(cmd.get("coneOuterGain")) {
                            *cone_outer_gain = clamp(v, 0.0, 1.0);
                        }
                        true
                    }
                    _ => false,
                }
            }
            "listener" => {
                // setPosition/setOrientation legados (valores
                // intrínsecos dos params do listener).
                let set3 = |params: &mut [AudioParam; 3], key: &str| {
                    if let Some(arr) = cmd.get(key).and_then(Value::as_array) {
                        for (i, param) in params.iter_mut().enumerate() {
                            if let Some(v) = arr.get(i).and_then(Value::as_f64) {
                                if v.is_finite() {
                                    param.set_value(v);
                                }
                            }
                        }
                    }
                };
                set3(&mut self.listener.position, "position");
                set3(&mut self.listener.forward, "forward");
                set3(&mut self.listener.up, "up");
                true
            }
            "workletModule" => {
                let (Some(module_id), Some(code)) = (
                    cmd.get("moduleId").and_then(Value::as_u64),
                    jstr(cmd.get("code")),
                ) else {
                    return false;
                };
                self.load_worklet_module(module_id, code)
            }
            "workletMessage" => {
                // node.port.postMessage(data) da página -> processador.
                let (Some(id), Some(data)) = (jid(cmd.get("node")), jstr(cmd.get("data"))) else {
                    return false;
                };
                if data.len() > 256 * 1024 {
                    return false;
                }
                match self.worklet.as_mut() {
                    Some(handle) if !handle.poisoned => handle
                        .tx
                        .send(WorkletRequest::Message {
                            id,
                            data_json: data.to_string(),
                        })
                        .is_ok(),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn create_worklet_node(&mut self, id: u32, cmd: &Value) -> bool {
        let Some(name) = jstr(cmd.get("name")) else {
            return false;
        };
        if name.is_empty() || name.len() > 128 || id == DESTINATION_ID {
            return false;
        }
        let options = serde_json::json!({
            "numberOfInputs": jid(cmd.get("numberOfInputs")).unwrap_or(1),
            "numberOfOutputs": 1,
            "outputChannelCount": [jid(cmd.get("outputChannels")).unwrap_or(2)],
            "processorOptions": cmd.get("processorOptions").cloned().unwrap_or(Value::Null),
            "parameterData": cmd.get("parameterData").cloned().unwrap_or(Value::Null),
        });
        let descriptors = {
            let handle = match self.ensure_worklet() {
                Ok(handle) => handle,
                Err(e) => {
                    self.aux_events.push(AudioAuxEvent::WorkletError {
                        node: id,
                        message: e,
                    });
                    return false;
                }
            };
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if handle
                .tx
                .send(WorkletRequest::Create {
                    id,
                    name: name.to_string(),
                    options_json: options.to_string(),
                    reply: reply_tx,
                })
                .is_err()
            {
                handle.poisoned = true;
                self.aux_events.push(AudioAuxEvent::WorkletError {
                    node: id,
                    message: "thread do AudioWorklet morreu".to_string(),
                });
                return false;
            }
            match reply_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(descriptors)) => descriptors,
                Ok(Err(e)) => {
                    self.aux_events.push(AudioAuxEvent::WorkletError {
                        node: id,
                        message: e,
                    });
                    return false;
                }
                Err(_) => {
                    handle.poisoned = true;
                    self.aux_events.push(AudioAuxEvent::WorkletError {
                        node: id,
                        message: "timeout criando processador AudioWorklet".to_string(),
                    });
                    return false;
                }
            }
        };
        let mut params = BTreeMap::new();
        for desc in descriptors {
            let (min, max) = if desc.min_value <= desc.max_value {
                (desc.min_value, desc.max_value)
            } else {
                (desc.max_value, desc.min_value)
            };
            let mut param = AudioParam::new(clamp(desc.default_value, min, max), min, max);
            if let Some(value) = cmd
                .get("parameterData")
                .and_then(|data| data.get(desc.name.as_str()))
                .and_then(Value::as_f64)
            {
                if value.is_finite() {
                    param.set_value(value);
                }
            }
            params.insert(
                desc.name,
                WorkletParam {
                    param,
                    a_rate: desc.a_rate,
                },
            );
        }
        self.create_node(
            id,
            NodeKind::Worklet {
                name: name.to_string(),
                params,
                active: true,
                number_of_inputs: jid(cmd.get("numberOfInputs")).unwrap_or(1).min(1),
                output_channels: jid(cmd.get("outputChannels")).unwrap_or(2).clamp(1, 2),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Decode: WAV próprio (sempre) + symphonia (feature `webaudio-decode`)
// ---------------------------------------------------------------------------

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0.iter() {
        let pad = chunk.iter().filter(|c| **c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = if *c == b'=' { 0 } else { val(*c)? };
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

/// Decodifica áudio completo p/ memória (decodeAudioData / `<audio>`).
/// WAV PCM 8/16/24/32 e float32/64 com parser próprio; demais formatos
/// exigem a feature `webaudio-decode` (symphonia puro) — sem ela o
/// erro é honesto, nada de fingir sucesso.
pub fn decode_audio(bytes: &[u8]) -> Result<AudioBufferData, String> {
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("arquivo de áudio grande demais".to_string());
    }
    if bytes.starts_with(b"RIFF") {
        return decode_wav(bytes);
    }
    #[cfg(feature = "webaudio-decode")]
    {
        decode_symphonia(bytes)
    }
    #[cfg(not(feature = "webaudio-decode"))]
    {
        Err("formato não-WAV sem feature webaudio-decode (symphonia)".to_string())
    }
}

fn decode_wav(bytes: &[u8]) -> Result<AudioBufferData, String> {
    let u16le = |b: &[u8], at: usize| -> Option<u16> {
        b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    };
    let u32le = |b: &[u8], at: usize| -> Option<u32> {
        b.get(at..at + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    if bytes.get(8..12) != Some(b"WAVE".as_slice()) {
        return Err("RIFF sem WAVE".to_string());
    }
    let mut format = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits = 0u16;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32le(bytes, pos + 4).ok_or("chunk truncado")? as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(bytes.len());
        match id {
            b"fmt " => {
                format = u16le(bytes, start).ok_or("fmt truncado")?;
                channels = u16le(bytes, start + 2).ok_or("fmt truncado")?;
                sample_rate = u32le(bytes, start + 4).ok_or("fmt truncado")?;
                bits = u16le(bytes, start + 14).ok_or("fmt truncado")?;
                // WAVE_FORMAT_EXTENSIBLE: subformato nos primeiros 2 bytes do GUID.
                if format == 0xFFFE {
                    format = u16le(bytes, start + 24).unwrap_or(1);
                }
            }
            b"data" => data = Some(&bytes[start..end]),
            _ => {}
        }
        pos = start + size + (size % 2);
    }
    let data = data.ok_or("WAV sem chunk data")?;
    if channels == 0 || channels > 8 || sample_rate == 0 {
        return Err("WAV com canais/taxa inválidos".to_string());
    }
    let bytes_per_sample = usize::from(bits.div_ceil(8));
    if bytes_per_sample == 0 {
        return Err("WAV com bits inválidos".to_string());
    }
    let frame_bytes = bytes_per_sample * usize::from(channels);
    let frames = data.len() / frame_bytes;
    if frames.saturating_mul(usize::from(channels.min(2))) > MAX_BUFFER_SAMPLES {
        return Err("WAV longo demais".to_string());
    }
    let out_channels = usize::from(channels.min(2));
    let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(frames); out_channels];
    for f in 0..frames {
        for ch in 0..usize::from(channels) {
            let at = f * frame_bytes + ch * bytes_per_sample;
            let raw = &data[at..at + bytes_per_sample];
            let sample = match (format, bits) {
                (1, 8) => (f32::from(raw[0]) - 128.0) / 128.0,
                (1, 16) => f32::from(i16::from_le_bytes([raw[0], raw[1]])) / 32768.0,
                (1, 24) => {
                    let v = i32::from_le_bytes([0, raw[0], raw[1], raw[2]]) >> 8;
                    v as f32 / 8_388_608.0
                }
                (1, 32) => {
                    i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 / 2_147_483_648.0
                }
                (3, 32) => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                (3, 64) => f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32,
                _ => return Err(format!("WAV formato {format}/{bits}bits não suportado")),
            };
            let sample = if sample.is_finite() {
                sample.clamp(-4.0, 4.0)
            } else {
                0.0
            };
            if ch < out_channels {
                out[ch].push(sample);
            } else if out_channels == 2 {
                // Downmix simples dos canais extras no par estéreo.
                let idx = out[0].len() - 1;
                out[ch % 2][idx] = (out[ch % 2][idx] + sample) * 0.5;
            }
        }
    }
    AudioBufferData::new(sample_rate, out).ok_or_else(|| "WAV inválido".to_string())
}

#[cfg(feature = "webaudio-decode")]
fn decode_symphonia(bytes: &[u8]) -> Result<AudioBufferData, String> {
    use std::io::Cursor;

    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("symphonia probe: {e}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "sem trilha de áudio".to_string())?;
    let track_id = track.id;
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => return Err("trilha sem parâmetros de codec de áudio".to_string()),
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("symphonia codec: {e}"))?;
    let mut sample_rate = 0u32;
    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(_)) => break, // EOF
            Err(e) => return Err(format!("symphonia pacote: {e}")),
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue, // pacote ruim: pula
            Err(e) => return Err(format!("symphonia decode: {e}")),
        };
        let spec = decoded.spec();
        sample_rate = spec.rate();
        let src_channels = spec.channels().count().max(1);
        let nch = src_channels.clamp(1, 2);
        if channels.is_empty() {
            channels = vec![Vec::new(); nch];
        }
        interleaved.clear();
        decoded.copy_to_vec_interleaved::<f32>(&mut interleaved);
        for frame in interleaved.chunks_exact(src_channels) {
            if channels[0].len() >= MAX_BUFFER_SAMPLES / 2 {
                return Err("áudio longo demais".to_string());
            }
            for (ch, slot) in channels.iter_mut().enumerate() {
                let s = frame.get(ch).copied().unwrap_or(0.0);
                slot.push(if s.is_finite() {
                    s.clamp(-4.0, 4.0)
                } else {
                    0.0
                });
            }
        }
    }
    if sample_rate == 0 || channels.is_empty() || channels[0].is_empty() {
        return Err("nenhuma amostra decodificada".to_string());
    }
    AudioBufferData::new(sample_rate, channels).ok_or_else(|| "buffer inválido".to_string())
}

// ---------------------------------------------------------------------------
// Borda cpal (feature `webaudio-cpal` — único FFI, igual ao callmedia)
// ---------------------------------------------------------------------------

/// Grafo compartilhado entre UI (comandos) e callback de áudio.
pub type SharedGraph = std::sync::Arc<std::sync::Mutex<AudioGraph>>;

#[cfg(feature = "webaudio-cpal")]
pub struct CpalOutput {
    _stream: cpal::Stream,
    pub device_rate_hz: u32,
    pub device_channels: u16,
}

/// Abre o device de saída padrão e renderiza o grafo na callback.
/// O grafo deve nascer com a taxa do device (use
/// [`CpalOutput::device_rate_hz`] de uma sondagem, ou recrie o grafo
/// com ela — o shim JS recebe `sampleRate` do host na integração).
/// Lock ocupado na callback = silêncio naquele bloco, nunca bloqueio.
/// Taxa do device de saída padrão, p/ o host criar o grafo (e o
/// `sampleRate` que o shim JS enxerga) já na taxa certa antes de
/// [`start_cpal_output`]. `None` = sem device/host sem cpal.
#[cfg(feature = "webaudio-cpal")]
pub fn default_output_sample_rate() -> Option<u32> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let device = cpal::default_host().default_output_device()?;
    let config = device.default_output_config().ok()?;
    Some(config.sample_rate())
}

#[cfg(feature = "webaudio-cpal")]
pub fn start_cpal_output(graph: SharedGraph) -> Result<CpalOutput, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::SampleFormat;

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "sem dispositivo de saída padrão".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("config de saída: {e}"))?;
    let channels = supported.channels();
    let rate = supported.sample_rate();
    let config = supported.config();
    let err_fn = |e| eprintln!("miniapp webaudio cpal: {e}");
    let mut stereo: Vec<f32> = Vec::new();
    let fill = |graph: &SharedGraph, stereo: &mut Vec<f32>, frames: usize| {
        stereo.clear();
        stereo.resize(frames * 2, 0.0);
        if let Ok(mut g) = graph.try_lock() {
            g.render(stereo);
        }
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => {
            let graph = graph.clone();
            device.build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    let frames = data.len() / usize::from(channels.max(1));
                    fill(&graph, &mut stereo, frames);
                    write_interleaved(data, &stereo, channels, |s| s);
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let graph = graph.clone();
            device.build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    let frames = data.len() / usize::from(channels.max(1));
                    fill(&graph, &mut stereo, frames);
                    write_interleaved(data, &stereo, channels, |s| {
                        (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let graph = graph.clone();
            device.build_output_stream(
                config,
                move |data: &mut [u16], _| {
                    let frames = data.len() / usize::from(channels.max(1));
                    fill(&graph, &mut stereo, frames);
                    write_interleaved(data, &stereo, channels, |s| {
                        ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0).round() as u16
                    });
                },
                err_fn,
                None,
            )
        }
        other => return Err(format!("formato de saída não suportado: {other:?}")),
    }
    .map_err(|e| format!("build_output_stream: {e}"))?;
    stream.play().map_err(|e| format!("play: {e}"))?;
    Ok(CpalOutput {
        _stream: stream,
        device_rate_hz: rate,
        device_channels: channels,
    })
}

#[cfg(feature = "webaudio-cpal")]
fn write_interleaved<T: Copy>(
    data: &mut [T],
    stereo: &[f32],
    channels: u16,
    convert: impl Fn(f32) -> T,
) {
    let ch = usize::from(channels.max(1));
    for (i, frame) in data.chunks_mut(ch).enumerate() {
        let left = stereo.get(i * 2).copied().unwrap_or(0.0);
        let right = stereo.get(i * 2 + 1).copied().unwrap_or(left);
        for (c, slot) in frame.iter_mut().enumerate() {
            *slot = convert(match c {
                0 => left,
                1 => right,
                _ => 0.0,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Shim JS (Boa) — o host injeta antes dos scripts da página, depois do
// bootstrap DOM (usa __dom_record). Ver relatório de integração.
// ---------------------------------------------------------------------------

/// Shim `AudioContext`/`webkitAudioContext` + `Audio`/`<audio>`.
/// Host deve fornecer: `__audio_sample_rate` (número), `__audio_now`
/// (segundos do grafo, atualizado a cada tick) e chamar
/// `__audio_flush()` dentro do `__dom_take_mutations` (igual canvas).
/// Callbacks do host p/ o JS: `__audio_decoded(id, ok, metaJson)`,
/// `__audio_snapshot(nodeId, json)`, `__audio_event(nodeId, "ended")`,
/// `__audio_media_loaded(nodeId, duration)`,
/// `__audio_media_state(nodeId, currentTime, duration, playing, ended)`,
/// `__audio_worklet_message(nodeId, json)`,
/// `__audio_worklet_error(nodeId, mensagem)`,
/// `__audio_worklet_module(moduleId, ok, erro)`,
/// `__audio_reduction(nodeId, dB)`. Mutação extra p/ o engine:
/// `kind:"audioWorkletModule"` (ver hooks no topo do módulo).
pub const WEBAUDIO_JS_SHIM: &str = r##"
// ---- Web Audio (subset) + <audio> -------------------------------------------
var __audio_seq = 1;
var __audio_queue = [];
var __audio_flush_scheduled = false;
function __audio_send(cmd) {
  __audio_queue.push(cmd);
  if (!__audio_flush_scheduled && typeof queueMicrotask === "function") {
    __audio_flush_scheduled = true;
    queueMicrotask(function () { __audio_flush(); });
  }
}
function __audio_flush() {
  __audio_flush_scheduled = false;
  if (!__audio_queue.length) return;
  var batch = __audio_queue;
  __audio_queue = [];
  __dom_record({ kind: "audio", node: -1, value: JSON.stringify({ commands: batch }) });
}
var __audio_buffers = {};   // id -> AudioBuffer JS
var __audio_pending_decode = {};
var __audio_analysers = {}; // nodeId -> nó JS
var __audio_nodes = {};     // nodeId -> nó JS (onended)
var __audio_media = {};     // nodeId -> elemento <audio> JS
var __audio_compressors = {};
var __audio_worklets = {};  // nodeId -> AudioWorkletNode JS
var __audio_pending_modules = {};
function __audio_iir_response(ff, fb, sampleRate, freqs, mag, phase) {
  for (var i = 0; i < freqs.length; i++) {
    var w = 2 * Math.PI * freqs[i] / sampleRate;
    var nr = 0, ni = 0, dr = 0, di = 0, k;
    for (k = 0; k < ff.length; k++) {
      nr += ff[k] * Math.cos(-w * k); ni += ff[k] * Math.sin(-w * k);
    }
    for (k = 0; k < fb.length; k++) {
      dr += fb[k] * Math.cos(-w * k); di += fb[k] * Math.sin(-w * k);
    }
    var denom = dr * dr + di * di;
    var hr = denom ? (nr * dr + ni * di) / denom : 0;
    var hi = denom ? (ni * dr - nr * di) / denom : 0;
    mag[i] = Math.sqrt(hr * hr + hi * hi);
    if (phase) phase[i] = Math.atan2(hi, hr);
  }
}
function __audio_biquad_response(type, freq, q, gainDb, sampleRate,
                                 freqs, mag, phase) {
  var w = 2 * Math.PI * Math.min(freq, sampleRate * 0.49) / sampleRate;
  var alpha = Math.sin(w) / (2 * Math.max(q, 0.0001));
  var cos = Math.cos(w);
  var a = Math.pow(10, gainDb / 40);
  var b0, b1, b2, a0, a1, a2;
  if (type === "highpass") {
    b0 = (1 + cos) / 2; b1 = -(1 + cos); b2 = (1 + cos) / 2;
    a0 = 1 + alpha; a1 = -2 * cos; a2 = 1 - alpha;
  } else if (type === "bandpass") {
    b0 = alpha; b1 = 0; b2 = -alpha;
    a0 = 1 + alpha; a1 = -2 * cos; a2 = 1 - alpha;
  } else if (type === "notch") {
    b0 = 1; b1 = -2 * cos; b2 = 1;
    a0 = 1 + alpha; a1 = -2 * cos; a2 = 1 - alpha;
  } else if (type === "allpass") {
    b0 = 1 - alpha; b1 = -2 * cos; b2 = 1 + alpha;
    a0 = 1 + alpha; a1 = -2 * cos; a2 = 1 - alpha;
  } else if (type === "peaking") {
    b0 = 1 + alpha * a; b1 = -2 * cos; b2 = 1 - alpha * a;
    a0 = 1 + alpha / a; a1 = -2 * cos; a2 = 1 - alpha / a;
  } else if (type === "lowshelf") {
    var sq1 = 2 * Math.sqrt(a) * alpha;
    b0 = a * ((a + 1) - (a - 1) * cos + sq1);
    b1 = 2 * a * ((a - 1) - (a + 1) * cos);
    b2 = a * ((a + 1) - (a - 1) * cos - sq1);
    a0 = (a + 1) + (a - 1) * cos + sq1;
    a1 = -2 * ((a - 1) + (a + 1) * cos);
    a2 = (a + 1) + (a - 1) * cos - sq1;
  } else if (type === "highshelf") {
    var sq2 = 2 * Math.sqrt(a) * alpha;
    b0 = a * ((a + 1) + (a - 1) * cos + sq2);
    b1 = -2 * a * ((a - 1) + (a + 1) * cos);
    b2 = a * ((a + 1) + (a - 1) * cos - sq2);
    a0 = (a + 1) - (a - 1) * cos + sq2;
    a1 = 2 * ((a - 1) - (a + 1) * cos);
    a2 = (a + 1) - (a - 1) * cos - sq2;
  } else {
    b0 = (1 - cos) / 2; b1 = 1 - cos; b2 = (1 - cos) / 2;
    a0 = 1 + alpha; a1 = -2 * cos; a2 = 1 - alpha;
  }
  __audio_iir_response([b0 / a0, b1 / a0, b2 / a0], [1, a1 / a0, a2 / a0],
    sampleRate, freqs, mag, phase);
}
function AudioWorkletNode(ctx, name, options) {
  options = options || {};
  var outputChannels = (options.outputChannelCount &&
    options.outputChannelCount[0]) || 2;
  var n = __audio_node(ctx, "worklet", {
    name: String(name),
    numberOfInputs: options.numberOfInputs === undefined
      ? 1 : options.numberOfInputs,
    outputChannels: outputChannels,
    processorOptions: options.processorOptions || null,
    parameterData: options.parameterData || null
  });
  n.numberOfInputs = options.numberOfInputs === undefined
    ? 1 : options.numberOfInputs;
  n.onprocessorerror = null;
  var params = {};
  // Descritores só o grafo conhece (após instanciar); parameters.get
  // cria o AudioParam sob demanda com o mesmo nome — o comando
  // param/automation casa pelo nome no Rust.
  n.parameters = {
    get: function (paramName) {
      if (!params[paramName]) {
        var initial = (options.parameterData &&
          typeof options.parameterData[paramName] === "number")
          ? options.parameterData[paramName] : 0;
        params[paramName] = __audio_param(n._id, paramName, initial,
          -3.4e38, 3.4e38);
      }
      return params[paramName];
    },
    has: function (paramName) { return !!params[paramName]; },
    forEach: function (fn) {
      Object.keys(params).forEach(function (k) { fn(params[k], k); });
    }
  };
  n.port = {
    onmessage: null,
    postMessage: function (data) {
      __audio_send({ op: "workletMessage", node: n._id,
        data: JSON.stringify(data === undefined ? null : data) });
      __audio_flush();
    },
    start: function () {},
    close: function () {}
  };
  __audio_worklets[n._id] = n;
  return n;
}
window.AudioWorkletNode = AudioWorkletNode;
function __audio_b64(bytes) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var out = "";
  for (var i = 0; i < bytes.length; i += 3) {
    var a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0,
        c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += chars[a >> 2] + chars[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < bytes.length ? chars[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < bytes.length ? chars[c & 63] : "=");
  }
  return out;
}
function __audio_b64_decode(text) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var out = "";
  var clean = text.replace(/=+$/, "");
  var acc = 0, bits = 0;
  for (var i = 0; i < clean.length; i++) {
    acc = (acc << 6) | chars.indexOf(clean[i]);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out += String.fromCharCode((acc >> bits) & 255);
    }
  }
  return out;
}
function __audio_param(nodeId, name, value, min, max) {
  var current = value;
  var param = {
    _isAudioParam: true, _nodeId: nodeId, _name: name,
    defaultValue: value, minValue: min, maxValue: max,
    setValueAtTime: function (v, t) {
      current = v;
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "setValueAtTime", value: v, time: t });
      return param;
    },
    linearRampToValueAtTime: function (v, t) {
      current = v;
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "linearRamp", value: v, time: t });
      return param;
    },
    exponentialRampToValueAtTime: function (v, t) {
      current = v;
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "exponentialRamp", value: v, time: t });
      return param;
    },
    setTargetAtTime: function (v, t, tc) {
      current = v;
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "setTarget", value: v, time: t, timeConstant: tc });
      return param;
    },
    setValueCurveAtTime: function (values, t, duration) {
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "setValueCurve",
        values: Array.prototype.slice.call(values), time: t, duration: duration });
      return param;
    },
    cancelScheduledValues: function (t) {
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "cancel", time: t || 0 });
      return param;
    },
    cancelAndHoldAtTime: function (t) {
      __audio_send({ op: "automation", node: nodeId, name: name, kind: "cancelAndHold", time: t || 0 });
      return param;
    }
  };
  Object.defineProperty(param, "value", {
    get: function () { return current; },
    set: function (v) {
      current = v;
      __audio_send({ op: "param", node: nodeId, name: name, value: v });
    }
  });
  return param;
}
function __audio_node(ctx, kind, extra) {
  var id = __audio_seq++;
  var cmd = { op: "create", node: id, kind: kind };
  if (extra) for (var k in extra) cmd[k] = extra[k];
  __audio_send(cmd);
  var node = {
    _id: id, context: ctx, numberOfInputs: 1, numberOfOutputs: 1,
    channelCount: 2, channelCountMode: "max", channelInterpretation: "speakers",
    onended: null,
    connect: function (dest, output, input) {
      if (dest && dest._isAudioParam) {
        __audio_send({ op: "connect", from: id, to: dest._nodeId,
          output: output || 0, param: dest._name });
        return undefined;
      }
      if (dest && typeof dest._id === "number") {
        __audio_send({ op: "connect", from: id, to: dest._id,
          output: output || 0, input: input || 0 });
      }
      return dest;
    },
    disconnect: function (dest, output, input) {
      if (typeof dest === "number") {
        __audio_send({ op: "disconnect", from: id, output: dest });
      } else if (dest && dest._isAudioParam) {
        __audio_send({ op: "disconnect", from: id, to: dest._nodeId,
          output: output || 0, param: dest._name });
      } else {
        __audio_send({ op: "disconnect", from: id,
          to: dest ? dest._id : undefined,
          output: output, input: input });
      }
    },
    addEventListener: function (type, fn) { if (type === "ended") node.onended = fn; },
    removeEventListener: function () {}
  };
  __audio_nodes[id] = node;
  return node;
}
function __audio_source(node) {
  node.start = function (when, offset) {
    __audio_send({ op: "start", node: node._id, when: when || 0, offset: offset || 0 });
  };
  node.stop = function (when) {
    __audio_send({ op: "stop", node: node._id, when: when || 0 });
  };
  return node;
}
function AudioBuffer(channels, length, sampleRate, id) {
  this.numberOfChannels = channels;
  this.length = length;
  this.sampleRate = sampleRate;
  this.duration = sampleRate ? length / sampleRate : 0;
  this._id = id;
  this._data = null;
}
AudioBuffer.prototype.getChannelData = function (ch) {
  if (this._data && this._data[ch]) return this._data[ch];
  return new Float32Array(this.length);
};
AudioBuffer.prototype.copyFromChannel = function (dest, ch) {
  var src = this.getChannelData(ch || 0);
  dest.set(src.subarray(0, dest.length));
};
AudioBuffer.prototype.copyToChannel = function (src, ch) {
  if (!this._data) {
    this._data = [];
    for (var i = 0; i < this.numberOfChannels; i++) this._data.push(new Float32Array(this.length));
  }
  this._data[ch || 0].set(src);
};
function AudioContext(options) {
  var ctx = this;
  ctx.sampleRate = (typeof __audio_sample_rate === "number" && __audio_sample_rate) ||
    (options && options.sampleRate) || 48000;
  ctx.state = "suspended";
  ctx.baseLatency = 128 / ctx.sampleRate;
  ctx.outputLatency = 0;
  ctx.destination = { _id: 0, context: ctx, numberOfInputs: 1, numberOfOutputs: 0,
    maxChannelCount: 2, channelCount: 2 };
  ctx.listener = {
    positionX: __audio_param(0, "positionX", 0, -3.4e38, 3.4e38),
    positionY: __audio_param(0, "positionY", 0, -3.4e38, 3.4e38),
    positionZ: __audio_param(0, "positionZ", 0, -3.4e38, 3.4e38),
    forwardX: __audio_param(0, "forwardX", 0, -3.4e38, 3.4e38),
    forwardY: __audio_param(0, "forwardY", 0, -3.4e38, 3.4e38),
    forwardZ: __audio_param(0, "forwardZ", -1, -3.4e38, 3.4e38),
    upX: __audio_param(0, "upX", 0, -3.4e38, 3.4e38),
    upY: __audio_param(0, "upY", 1, -3.4e38, 3.4e38),
    upZ: __audio_param(0, "upZ", 0, -3.4e38, 3.4e38),
    setPosition: function (x, y, z) {
      __audio_send({ op: "listener", position: [x, y, z] });
    },
    setOrientation: function (fx, fy, fz, ux, uy, uz) {
      __audio_send({ op: "listener", forward: [fx, fy, fz], up: [ux, uy, uz] });
    }
  };
  Object.defineProperty(ctx, "currentTime", {
    get: function () {
      return (typeof __audio_now === "number") ? __audio_now : 0;
    }
  });
  ctx.resume = function () {
    ctx.state = "running";
    __audio_send({ op: "resume" });
    __audio_flush();
    return Promise.resolve();
  };
  ctx.suspend = function () {
    ctx.state = "suspended";
    __audio_send({ op: "suspend" });
    return Promise.resolve();
  };
  ctx.close = function () {
    ctx.state = "closed";
    __audio_send({ op: "close" });
    return Promise.resolve();
  };
  ctx.createGain = function () {
    var n = __audio_node(ctx, "gain");
    n.gain = __audio_param(n._id, "gain", 1, -3.4e38, 3.4e38);
    return n;
  };
  ctx.createOscillator = function () {
    var n = __audio_source(__audio_node(ctx, "oscillator", { type: "sine" }));
    n.frequency = __audio_param(n._id, "frequency", 440, 0, ctx.sampleRate / 2);
    n.detune = __audio_param(n._id, "detune", 0, -153600, 153600);
    var type = "sine";
    Object.defineProperty(n, "type", {
      get: function () { return type; },
      set: function (v) {
        type = String(v);
        __audio_send({ op: "setType", node: n._id, type: type });
      }
    });
    n.setPeriodicWave = function (wave) {
      type = "custom";
      __audio_send({ op: "setPeriodicWave", node: n._id,
        real: Array.prototype.slice.call(wave._real || []),
        imag: Array.prototype.slice.call(wave._imag || []) });
    };
    return n;
  };
  ctx.createPeriodicWave = function (real, imag) {
    return { _real: real, _imag: imag };
  };
  ctx.createBufferSource = function () {
    var n = __audio_source(__audio_node(ctx, "bufferSource"));
    n.playbackRate = __audio_param(n._id, "playbackRate", 1, 0, 16);
    n.detune = __audio_param(n._id, "detune", 0, -153600, 153600);
    var buffer = null, loop = false, loopStart = 0, loopEnd = 0;
    function sendLoop() {
      __audio_send({ op: "setLoop", node: n._id, loop: loop, loopStart: loopStart, loopEnd: loopEnd });
    }
    Object.defineProperty(n, "buffer", {
      get: function () { return buffer; },
      set: function (b) {
        buffer = b;
        if (b) {
          if (b._flush) { b._sent = false; b._flush(); }
          __audio_send({ op: "setBuffer", node: n._id, buffer: b._id });
        }
      }
    });
    Object.defineProperty(n, "loop", {
      get: function () { return loop; },
      set: function (v) { loop = !!v; sendLoop(); }
    });
    Object.defineProperty(n, "loopStart", {
      get: function () { return loopStart; },
      set: function (v) { loopStart = v; sendLoop(); }
    });
    Object.defineProperty(n, "loopEnd", {
      get: function () { return loopEnd; },
      set: function (v) { loopEnd = v; sendLoop(); }
    });
    return n;
  };
  ctx.createConstantSource = function () {
    var n = __audio_source(__audio_node(ctx, "constant"));
    n.offset = __audio_param(n._id, "offset", 1, -3.4e38, 3.4e38);
    return n;
  };
  ctx.createBiquadFilter = function () {
    var n = __audio_node(ctx, "biquad", { type: "lowpass" });
    n.frequency = __audio_param(n._id, "frequency", 350, 0, ctx.sampleRate / 2);
    n.Q = __audio_param(n._id, "Q", 1, 0.0001, 1000);
    n.gain = __audio_param(n._id, "gain", 0, -40, 40);
    n.detune = __audio_param(n._id, "detune", 0, -153600, 153600);
    var type = "lowpass";
    Object.defineProperty(n, "type", {
      get: function () { return type; },
      set: function (v) {
        type = String(v);
        __audio_send({ op: "setType", node: n._id, type: type });
      }
    });
    n.getFrequencyResponse = function (freqs, mag, phase) {
      __audio_biquad_response(type, n.frequency.value, n.Q.value, n.gain.value,
        ctx.sampleRate, freqs, mag, phase);
    };
    return n;
  };
  ctx.createAnalyser = function () {
    var n = __audio_node(ctx, "analyser");
    n._snapshot = null;
    var fftSize = 2048, smoothing = 0.8, minDb = -100, maxDb = -30;
    function sendConfig() {
      __audio_send({ op: "analyserConfig", node: n._id, fftSize: fftSize,
        smoothing: smoothing, minDecibels: minDb, maxDecibels: maxDb });
    }
    Object.defineProperty(n, "fftSize", {
      get: function () { return fftSize; },
      set: function (v) { fftSize = v; sendConfig(); }
    });
    Object.defineProperty(n, "frequencyBinCount", {
      get: function () { return fftSize / 2; }
    });
    Object.defineProperty(n, "smoothingTimeConstant", {
      get: function () { return smoothing; },
      set: function (v) { smoothing = v; sendConfig(); }
    });
    Object.defineProperty(n, "minDecibels", {
      get: function () { return minDb; },
      set: function (v) { minDb = v; sendConfig(); }
    });
    Object.defineProperty(n, "maxDecibels", {
      get: function () { return maxDb; },
      set: function (v) { maxDb = v; sendConfig(); }
    });
    n.getByteFrequencyData = function (arr) {
      var data = n._snapshot && n._snapshot.frequencyBytes;
      for (var i = 0; i < arr.length; i++) arr[i] = data && i < data.length ? data[i] : 0;
    };
    n.getFloatFrequencyData = function (arr) {
      var data = n._snapshot && n._snapshot.frequencyDb;
      for (var i = 0; i < arr.length; i++) arr[i] = data && i < data.length ? data[i] : -100;
    };
    n.getFloatTimeDomainData = function (arr) {
      var data = n._snapshot && n._snapshot.timeDomain;
      for (var i = 0; i < arr.length; i++) arr[i] = data && i < data.length ? data[i] : 0;
    };
    n.getByteTimeDomainData = function (arr) {
      var tmp = new Float32Array(arr.length);
      n.getFloatTimeDomainData(tmp);
      for (var i = 0; i < arr.length; i++) {
        arr[i] = Math.max(0, Math.min(255, Math.round((tmp[i] + 1) * 128)));
      }
    };
    __audio_analysers[n._id] = n;
    return n;
  };
  ctx.createStereoPanner = function () {
    var n = __audio_node(ctx, "panner");
    n.pan = __audio_param(n._id, "pan", 0, -1, 1);
    return n;
  };
  ctx.createDelay = function (maxDelay) {
    var n = __audio_node(ctx, "delay", { maxDelay: maxDelay || 1 });
    n.delayTime = __audio_param(n._id, "delayTime", 0, 0, maxDelay || 1);
    return n;
  };
  ctx.createBuffer = function (channels, length, sampleRate) {
    var id = __audio_seq++;
    var buf = new AudioBuffer(channels, length, sampleRate, id);
    buf._data = [];
    for (var i = 0; i < channels; i++) buf._data.push(new Float32Array(length));
    buf._sent = false;
    buf._flush = function () {
      if (buf._sent) return;
      buf._sent = true;
      __audio_send({ op: "createBuffer", buffer: id, sampleRate: sampleRate,
        channels: buf._data.map(function (ch) { return Array.prototype.slice.call(ch); }) });
    };
    __audio_buffers[id] = buf;
    return buf;
  };
  ctx.decodeAudioData = function (arrayBuffer, onSuccess, onError) {
    var id = __audio_seq++;
    var bytes = new Uint8Array(arrayBuffer);
    var promise = new Promise(function (resolve, reject) {
      __audio_pending_decode[id] = { resolve: resolve, reject: reject,
        onSuccess: onSuccess, onError: onError };
    });
    __audio_send({ op: "decodeBuffer", buffer: id, dataBase64: __audio_b64(bytes) });
    __audio_flush();
    return promise;
  };
  ctx.createMediaElementSource = function (el) {
    return el._audioNode(ctx);
  };
  ctx.createWaveShaper = function () {
    var n = __audio_node(ctx, "waveshaper");
    var curve = null, oversample = "none";
    function send() {
      __audio_send({ op: "config", node: n._id,
        curve: curve ? Array.prototype.slice.call(curve) : null,
        oversample: oversample === "2x" ? 2 : (oversample === "4x" ? 4 : 1) });
    }
    Object.defineProperty(n, "curve", {
      get: function () { return curve; },
      set: function (v) { curve = v; send(); }
    });
    Object.defineProperty(n, "oversample", {
      get: function () { return oversample; },
      set: function (v) { oversample = String(v); send(); }
    });
    return n;
  };
  ctx.createDynamicsCompressor = function () {
    var n = __audio_node(ctx, "compressor");
    n.threshold = __audio_param(n._id, "threshold", -24, -100, 0);
    n.knee = __audio_param(n._id, "knee", 30, 0, 40);
    n.ratio = __audio_param(n._id, "ratio", 12, 1, 20);
    n.attack = __audio_param(n._id, "attack", 0.003, 0, 1);
    n.release = __audio_param(n._id, "release", 0.25, 0, 1);
    n.reduction = 0;
    __audio_compressors[n._id] = n;
    return n;
  };
  ctx.createIIRFilter = function (feedforward, feedback) {
    var ff = Array.prototype.slice.call(feedforward || []);
    var fb = Array.prototype.slice.call(feedback || []);
    if (!ff.length || !fb.length || !fb[0]) {
      throw new Error("createIIRFilter: coeficientes inválidos");
    }
    var n = __audio_node(ctx, "iir", { feedforward: ff, feedback: fb });
    n.getFrequencyResponse = function (freqs, mag, phase) {
      __audio_iir_response(ff, fb, ctx.sampleRate, freqs, mag, phase);
    };
    return n;
  };
  ctx.createConvolver = function () {
    var n = __audio_node(ctx, "convolver");
    var buffer = null, normalize = true;
    Object.defineProperty(n, "buffer", {
      get: function () { return buffer; },
      set: function (b) {
        buffer = b;
        if (b) {
          if (b._flush) { b._sent = false; b._flush(); }
          __audio_send({ op: "setBuffer", node: n._id, buffer: b._id });
        }
      }
    });
    Object.defineProperty(n, "normalize", {
      get: function () { return normalize; },
      set: function (v) {
        normalize = !!v;
        __audio_send({ op: "config", node: n._id, normalize: normalize });
      }
    });
    return n;
  };
  ctx.createPanner = function () {
    var n = __audio_node(ctx, "panner3d");
    n.positionX = __audio_param(n._id, "positionX", 0, -3.4e38, 3.4e38);
    n.positionY = __audio_param(n._id, "positionY", 0, -3.4e38, 3.4e38);
    n.positionZ = __audio_param(n._id, "positionZ", 0, -3.4e38, 3.4e38);
    n.orientationX = __audio_param(n._id, "orientationX", 1, -3.4e38, 3.4e38);
    n.orientationY = __audio_param(n._id, "orientationY", 0, -3.4e38, 3.4e38);
    n.orientationZ = __audio_param(n._id, "orientationZ", 0, -3.4e38, 3.4e38);
    var cfg = { panningModel: "equalpower", distanceModel: "inverse",
      refDistance: 1, maxDistance: 10000, rolloffFactor: 1,
      coneInnerAngle: 360, coneOuterAngle: 360, coneOuterGain: 0 };
    function send() {
      var cmd = { op: "config", node: n._id };
      for (var k in cfg) cmd[k] = cfg[k];
      __audio_send(cmd);
    }
    Object.keys(cfg).forEach(function (key) {
      Object.defineProperty(n, key, {
        get: function () { return cfg[key]; },
        set: function (v) { cfg[key] = v; send(); }
      });
    });
    n.setPosition = function (x, y, z) {
      n.positionX.value = x; n.positionY.value = y; n.positionZ.value = z;
    };
    n.setOrientation = function (x, y, z) {
      n.orientationX.value = x; n.orientationY.value = y; n.orientationZ.value = z;
    };
    return n;
  };
  ctx.createChannelSplitter = function (channels) {
    var n = __audio_node(ctx, "splitter", { channels: channels || 6 });
    n.numberOfOutputs = channels || 6;
    return n;
  };
  ctx.createChannelMerger = function (channels) {
    var n = __audio_node(ctx, "merger", { channels: channels || 6 });
    n.numberOfInputs = channels || 6;
    return n;
  };
  ctx.createMediaStreamDestination = function () {
    var n = __audio_node(ctx, "mediaStreamDestination");
    n.numberOfOutputs = 0;
    n.stream = {
      id: "tg-media-stream-" + n._id, active: true,
      getAudioTracks: function () { return [{ kind: "audio", enabled: true }]; },
      getTracks: function () { return this.getAudioTracks(); }
    };
    return n;
  };
  ctx.createMediaStreamSource = function (stream) {
    var n = __audio_node(ctx, "mediaStreamSource");
    n.numberOfInputs = 0;
    n.mediaStream = stream || null;
    return n;
  };
  ctx.createMediaStreamTrackSource = function (track) {
    var n = __audio_node(ctx, "mediaStreamSource");
    n.numberOfInputs = 0;
    n.mediaStreamTrack = track || null;
    return n;
  };
  // AudioWorklet: addModule(data:) vai direto ao grafo; http/blob
  // exige o hook do engine (mutação audioWorkletModule). A Promise
  // resolve no callback __audio_worklet_module do host.
  ctx.audioWorklet = {
    addModule: function (url) {
      var moduleId = __audio_seq++;
      var promise = new Promise(function (resolve, reject) {
        __audio_pending_modules[moduleId] = { resolve: resolve, reject: reject };
      });
      var text = String(url);
      if (text.indexOf("data:") === 0) {
        var comma = text.indexOf(",");
        var meta = text.slice(0, comma);
        var data = text.slice(comma + 1);
        var code;
        if (/;base64$/.test(meta)) {
          var bin = typeof atob === "function" ? atob(data)
            : __audio_b64_decode(data);
          code = "";
          for (var i = 0; i < bin.length; i++) code += bin[i];
          try { code = decodeURIComponent(escape(code)); } catch (e) {}
        } else {
          code = decodeURIComponent(data);
        }
        __audio_send({ op: "workletModule", moduleId: moduleId, code: code });
        __audio_flush();
      } else {
        __dom_record({ kind: "audioWorkletModule", node: -1,
          value: JSON.stringify({ id: moduleId, url: text }) });
      }
      return promise;
    }
  };

  ctx.getOutputTimestamp = function () {
    return { contextTime: ctx.currentTime, outputTimestamp: performance.now() };
  };
}
window.AudioContext = AudioContext;
window.webkitAudioContext = AudioContext;
window.AudioBuffer = AudioBuffer;
// Callbacks do host ------------------------------------------------------------
function __audio_decoded(id, ok, metaJson) {
  var pending = __audio_pending_decode[id];
  if (!pending) return;
  delete __audio_pending_decode[id];
  if (ok) {
    var meta = {};
    try { meta = JSON.parse(metaJson || "{}"); } catch (e) {}
    var buf = new AudioBuffer(meta.channels || 2, meta.length || 0,
      meta.sampleRate || 48000, id);
    __audio_buffers[id] = buf;
    if (pending.onSuccess) pending.onSuccess(buf);
    pending.resolve(buf);
  } else {
    var err = new Error("decodeAudioData falhou");
    if (pending.onError) pending.onError(err);
    pending.reject(err);
  }
}
function __audio_worklet_message(nodeId, json) {
  var n = __audio_worklets[nodeId];
  if (!n || typeof n.port.onmessage !== "function") return;
  var data = null;
  try { data = JSON.parse(json); } catch (e) {}
  try { n.port.onmessage({ data: data }); } catch (e) {}
}
function __audio_worklet_error(nodeId, message) {
  var n = __audio_worklets[nodeId];
  if (n && typeof n.onprocessorerror === "function") {
    try { n.onprocessorerror({ message: message }); } catch (e) {}
  }
}
function __audio_worklet_module(moduleId, ok, error) {
  var pending = __audio_pending_modules[moduleId];
  if (!pending) return;
  delete __audio_pending_modules[moduleId];
  if (ok) pending.resolve();
  else pending.reject(new Error(error || "addModule falhou"));
}
function __audio_reduction(nodeId, db) {
  var n = __audio_compressors[nodeId];
  if (n) n.reduction = db;
}
function __audio_snapshot(nodeId, json) {
  var n = __audio_analysers[nodeId];
  if (!n) return;
  try { n._snapshot = JSON.parse(json); } catch (e) {}
}
function __audio_event(nodeId, type) {
  var n = __audio_nodes[nodeId];
  if (n && type === "ended" && typeof n.onended === "function") {
    try { n.onended({ type: "ended", target: n }); } catch (e) {}
  }
  var el = __audio_media[nodeId];
  if (el && type === "ended") {
    el.paused = true;
    el.ended = true;
    el._fire("ended");
  }
}
// ---- <audio> básico -----------------------------------------------------------
var __audio_shared_ctx = null;
function __audio_ctx() {
  if (!__audio_shared_ctx) __audio_shared_ctx = new AudioContext();
  return __audio_shared_ctx;
}
function __audio_enhance(el) {
  var ctx = __audio_ctx();
  var node = __audio_node(ctx, "media");
  node.connect(ctx.destination);
  el._mediaNode = node._id;
  el.paused = true;
  el.ended = false;
  el.duration = NaN;
  var volume = 1, rate = 1, loop = false, muted = false;
  Object.defineProperty(el, "volume", {
    get: function () { return volume; },
    set: function (v) {
      volume = Math.max(0, Math.min(1, v));
      __audio_send({ op: "media", node: node._id, action: "volume",
        value: muted ? 0 : volume });
    }
  });
  Object.defineProperty(el, "muted", {
    get: function () { return muted; },
    set: function (v) {
      muted = !!v;
      __audio_send({ op: "media", node: node._id, action: "volume",
        value: muted ? 0 : volume });
    }
  });
  Object.defineProperty(el, "playbackRate", {
    get: function () { return rate; },
    set: function (v) {
      rate = v;
      __audio_send({ op: "media", node: node._id, action: "rate", value: v });
    }
  });
  Object.defineProperty(el, "loop", {
    get: function () { return loop; },
    set: function (v) {
      loop = !!v;
      __audio_send({ op: "setLoop", node: node._id, loop: loop });
    }
  });
  el.readyState = 0;
  el._currentTime = 0;
  el._listeners = el._listeners || {};
  el._fire = function (type) {
    var list = (el._listeners[type] || []).slice();
    list.forEach(function (fn) { try { fn({ type: type, target: el }); } catch (e) {} });
    var handler = el["on" + type];
    if (typeof handler === "function") {
      try { handler({ type: type, target: el }); } catch (e) {}
    }
  };
  el.addEventListener = function (type, fn) {
    (el._listeners[type] = el._listeners[type] || []).push(fn);
  };
  el.removeEventListener = function () {};
  el._audioNode = function () { return node; };
  var src = el.src || (el._attrs && el._attrs.src) || "";
  Object.defineProperty(el, "src", {
    get: function () { return src; },
    set: function (v) {
      src = String(v);
      el.readyState = 0;
      el.duration = NaN;
      if (src) {
        __dom_record({ kind: "audioSrc", node: node._id, value: src });
      }
    }
  });
  Object.defineProperty(el, "currentTime", {
    get: function () { return el._currentTime; },
    set: function (v) {
      el._currentTime = v;
      __audio_send({ op: "media", node: node._id, action: "seek", value: v });
    }
  });
  el.play = function () {
    el.paused = false;
    el.ended = false;
    __audio_send({ op: "media", node: node._id, action: "play" });
    __audio_flush();
    el._fire("play");
    return Promise.resolve();
  };
  el.pause = function () {
    el.paused = true;
    __audio_send({ op: "media", node: node._id, action: "pause" });
    el._fire("pause");
  };
  el.load = function () { if (src) el.src = src; };
  el.canPlayType = function (type) {
    return /audio\/(mpeg|mp3|ogg|wav|flac|mp4|aac)/.test(String(type)) ? "maybe" : "";
  };
  __audio_media[node._id] = el;
  if (src) el.src = src;
  return el;
}
function __audio_media_loaded(nodeId, duration) {
  var el = __audio_media[nodeId];
  if (!el) return;
  el.duration = duration;
  el.readyState = 4;
  el._fire("loadedmetadata");
  el._fire("canplay");
}
function __audio_media_state(nodeId, currentTime, duration, playing, ended) {
  var el = __audio_media[nodeId];
  if (!el) return;
  el._currentTime = currentTime;
  if (duration > 0) el.duration = duration;
  el.paused = !playing;
  el.ended = !!ended;
}
function Audio(src) {
  var el = document.createElement("audio");
  __audio_enhance(el);
  if (src) el.src = src;
  return el;
}
window.Audio = Audio;
"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn graph_running() -> AudioGraph {
        let mut g = AudioGraph::new(48_000);
        g.resume();
        g
    }
    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn automacao_linear_exponencial_e_target() {
        let mut p = AudioParam::new(0.0, 0.0, 10.0);
        p.set_value_at_time(0.0, 0.0);
        p.linear_ramp_to_value_at_time(1.0, 1.0);
        assert!((p.value_at(0.5) - 0.5).abs() < 1e-9);
        assert!((p.value_at(2.0) - 1.0).abs() < 1e-9);

        let mut p = AudioParam::new(100.0, 0.0, 10_000.0);
        p.set_value_at_time(100.0, 0.0);
        p.exponential_ramp_to_value_at_time(1000.0, 1.0);
        assert!((p.value_at(0.5) - 316.227).abs() < 0.01);

        let mut p = AudioParam::new(0.0, 0.0, 1.0);
        p.set_target_at_time(1.0, 0.0, 0.1);
        // 1 - e^-1 ≈ 0.632 em t = tau.
        assert!((p.value_at(0.1) - 0.6321).abs() < 0.001);

        let mut p = AudioParam::new(0.0, 0.0, 1.0);
        p.set_value_curve_at_time(vec![0.0, 1.0, 0.0], 0.0, 2.0);
        assert!((p.value_at(1.0) - 1.0).abs() < 1e-9);
        p.cancel_scheduled_values(0.0);
        assert_eq!(p.value_at(1.0), 0.0);
    }

    #[test]
    fn oscillator_gain_destination_sem_device() {
        let mut g = graph_running();
        let accepted = g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"oscillator","type":"sine"},
              {"op":"create","node":2,"kind":"gain"},
              {"op":"param","node":1,"name":"frequency","value":440},
              {"op":"param","node":2,"name":"gain","value":0.5},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        assert_eq!(accepted, 7);
        let mut out = vec![0.0f32; 4800 * 2];
        g.render(&mut out);
        // Senoide amplitude 0.5: RMS ≈ 0.3535.
        assert!((rms(&out) - 0.3535).abs() < 0.01, "rms {}", rms(&out));
        assert!((g.current_time() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn buffer_source_loop_e_ended() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"createBuffer","buffer":10,"sampleRate":48000,
               "channels":[[1,1,1,1]]},
              {"op":"create","node":1,"kind":"bufferSource"},
              {"op":"setBuffer","node":1,"buffer":10},
              {"op":"connect","from":1,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 16 * 2];
        g.render(&mut out);
        assert_eq!(out[0], 1.0);
        assert_eq!(out[8], 0.0, "depois do fim é silêncio");
        assert!(g.take_events().contains(&AudioEvent::NodeEnded { node: 1 }));
    }

    #[test]
    fn biquad_lowpass_attenua_agudo() {
        let render_with = |freq: f64| -> f32 {
            let mut g = graph_running();
            g.apply_json(&format!(
                r#"{{"commands":[
                  {{"op":"create","node":1,"kind":"oscillator","type":"sine"}},
                  {{"op":"param","node":1,"name":"frequency","value":{freq}}},
                  {{"op":"create","node":2,"kind":"biquad","type":"lowpass"}},
                  {{"op":"param","node":2,"name":"frequency","value":500}},
                  {{"op":"connect","from":1,"to":2}},
                  {{"op":"connect","from":2,"to":0}},
                  {{"op":"start","node":1,"when":0}}
                ]}}"#
            ));
            let mut out = vec![0.0f32; 4800 * 2];
            g.render(&mut out);
            rms(&out[out.len() / 2..])
        };
        let grave = render_with(100.0);
        let agudo = render_with(10_000.0);
        assert!(grave > 0.5, "grave passa: {grave}");
        assert!(agudo < 0.05, "agudo cortado: {agudo}");
    }

    #[test]
    fn analyser_acha_o_bin_do_tom() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"oscillator","type":"sine"},
              {"op":"param","node":1,"name":"frequency","value":1500},
              {"op":"create","node":2,"kind":"analyser"},
              {"op":"analyserConfig","node":2,"fftSize":2048,"smoothing":0},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 8192 * 2];
        g.render(&mut out);
        let snap = g.analyser_snapshot(2).expect("snapshot");
        assert_eq!(snap.frequency_bytes.len(), 1024);
        let peak = snap
            .frequency_bytes
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| **v)
            .map(|(i, _)| i)
            .expect("pico");
        // 1500 Hz / (48000/2048) = bin 64.
        assert!((peak as i64 - 64).abs() <= 1, "pico no bin {peak}");
    }

    #[test]
    fn ducking_abaixa_e_recupera() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"connect","from":1,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 4800 * 2];
        g.render(&mut out);
        assert!((out[out.len() - 1] - 1.0).abs() < 0.01);
        g.set_call_active(true);
        g.render(&mut out); // 100ms > attack 50ms
        g.render(&mut out);
        let ducked = out[out.len() - 1];
        assert!(ducked < 0.25, "ducked p/ ~0.15: {ducked}");
        g.set_call_active(false);
        for _ in 0..10 {
            g.render(&mut out);
        }
        assert!(out[out.len() - 1] > 0.9, "recuperou");
    }

    #[test]
    fn media_element_play_pause_seek_ended() {
        let mut g = graph_running();
        // Buffer de 0,1s constante 0,5.
        let data = AudioBufferData::new(48_000, vec![vec![0.5; 4800]]).expect("buffer");
        assert!(g.insert_buffer(7, data));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"media"},
              {"op":"setBuffer","node":1,"buffer":7},
              {"op":"connect","from":1,"to":0},
              {"op":"media","node":1,"action":"play"}
            ]}"#,
        );
        let mut out = vec![0.0f32; 2400 * 2];
        g.render(&mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        let (t, dur, playing, _) = g.media_state(1).expect("estado");
        assert!(playing && (dur - 0.1).abs() < 1e-9 && t > 0.04);
        g.render(&mut out);
        g.render(&mut out);
        assert!(g
            .take_events()
            .contains(&AudioEvent::MediaEnded { node: 1 }));
    }

    #[test]
    fn comandos_hostis_nao_derrubam() {
        let mut g = graph_running();
        let accepted = g.apply_json(
            r#"{"commands":[
              {"op":"create","node":0,"kind":"gain"},
              {"op":"connect","from":99,"to":0},
              {"op":"param","node":1,"name":"gain","value":1e308},
              {"op":"lixo"},
              {"op":"create","node":1,"kind":"oscillator"},
              {"op":"connect","from":1,"to":1},
              {"op":"connect","from":1,"to":0},
              {"op":"start","node":1,"when":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        assert_eq!(accepted, 3);
        let mut out = vec![0.0f32; 256 * 2];
        g.render(&mut out);
        assert!(out.iter().all(|s| s.is_finite()));
        assert_eq!(g.apply_json("não é json"), 0);
    }

    #[test]
    fn ciclo_vira_silencio_sem_travar() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"gain"},
              {"op":"create","node":2,"kind":"gain"},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":1},
              {"op":"connect","from":1,"to":0}
            ]}"#,
        );
        let mut out = vec![1.0f32; 128 * 2];
        g.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn wav_pcm16_decodifica() {
        // WAV mono 8kHz, 4 amostras: 0, 16384, -16384, 32767.
        let mut wav: Vec<u8> = Vec::new();
        let samples: [i16; 4] = [0, 16384, -16384, 32767];
        let data_len = (samples.len() * 2) as u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let decoded = decode_audio(&wav).expect("wav");
        assert_eq!(decoded.sample_rate, 8000);
        assert_eq!(decoded.channels[0][1], 0.5);
        assert_eq!(decoded.channels[0][2], -0.5);
        assert!(decode_audio(b"lixo").is_err());
    }

    #[test]
    fn suspenso_e_silencio_e_relogio_parado() {
        let mut g = AudioGraph::new(48_000);
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"connect","from":1,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![1.0f32; 128 * 2];
        g.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(g.current_time(), 0.0);
    }

    #[test]
    fn convolver_impulso_atrasado_e_cauda() {
        let mut g = graph_running();
        // IR: impulso atrasado 10 frames (mono), normalize desligado.
        let mut ir = vec![0.0f32; 64];
        ir[10] = 0.5;
        assert!(g.insert_buffer(10, AudioBufferData::new(48_000, vec![ir]).expect("ir")));
        assert!(g.insert_buffer(
            11,
            AudioBufferData::new(48_000, vec![vec![1.0, 0.0, 0.0, 0.0]]).expect("in")
        ));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"bufferSource"},
              {"op":"setBuffer","node":1,"buffer":11},
              {"op":"create","node":2,"kind":"convolver"},
              {"op":"config","node":2,"normalize":false},
              {"op":"setBuffer","node":2,"buffer":10},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        assert!(out[..20].iter().all(|s| s.abs() < 1e-6), "antes do atraso");
        assert!((out[20] - 0.5).abs() < 1e-5, "impulso em 10: {}", out[20]);
        assert!((out[21] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn convolver_particionado_bate_com_direto() {
        // IR longa determinística (1000 taps) x entrada pseudo-ruído:
        // compara com a convolução direta calculada aqui.
        let mut seed = 0x1234_5678u32;
        let mut rand = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0 - 0.5
        };
        let ir: Vec<f32> = (0..1000).map(|_| rand() * 0.02).collect();
        let input: Vec<f32> = (0..2048).map(|_| rand()).collect();
        let mut conv = PartitionedConvolver::new();
        conv.set_ir(std::slice::from_ref(&ir), false);
        assert_eq!(conv.partitions(), 8);
        let mut stereo_in = Vec::new();
        for s in &input {
            stereo_in.push(*s);
            stereo_in.push(*s);
        }
        let mut got = Vec::new();
        for chunk in stereo_in.chunks(256) {
            got.extend(conv.process(chunk, chunk.len() / 2));
        }
        for n in 0..input.len() {
            let mut want = 0.0f64;
            for k in 0..ir.len().min(n + 1) {
                want += f64::from(input[n - k]) * f64::from(ir[k]);
            }
            let diff = (f64::from(got[n * 2]) - want).abs();
            assert!(diff < 1e-4, "frame {n}: diff {diff}");
        }
    }

    #[test]
    fn convolver_normalize_energia() {
        let data = AudioBufferData::new(48_000, vec![vec![0.5, 0.5]]).expect("ir");
        let ir = impulse_response(&data, 48_000.0, true);
        // energia 0.5 -> escala sqrt(2): taps viram ~0.7071.
        assert!((f64::from(ir[0][0]) - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        let ir = impulse_response(&data, 48_000.0, false);
        assert_eq!(ir[0][0], 0.5);
    }

    #[test]
    fn waveshaper_e_oversample() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"param","node":1,"name":"offset","value":0.5},
              {"op":"create","node":2,"kind":"waveshaper"},
              {"op":"config","node":2,"curve":[-1,0,1],"oversample":4},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        // Curva identidade nos pontos: 0.5 -> 0.5 (oversample converge).
        assert!((out[out.len() - 1] - 0.5).abs() < 0.01);
        // Curva de saturação dura.
        let shaped = waveshape(&[2.0, -2.0, 0.0, 0.0], &[-1.0, 1.0], 1);
        assert_eq!(shaped[0], 1.0);
        assert_eq!(shaped[1], -1.0);
    }

    #[test]
    fn compressor_reduz_alto_e_passa_baixo() {
        let render = |level: f64| -> (f32, f64) {
            let mut g = graph_running();
            g.apply_json(&format!(
                r#"{{"commands":[
                  {{"op":"create","node":1,"kind":"constant"}},
                  {{"op":"param","node":1,"name":"offset","value":{level}}},
                  {{"op":"create","node":2,"kind":"compressor"}},
                  {{"op":"param","node":2,"name":"threshold","value":-24}},
                  {{"op":"param","node":2,"name":"knee","value":0}},
                  {{"op":"param","node":2,"name":"ratio","value":4}},
                  {{"op":"param","node":2,"name":"attack","value":0.001}},
                  {{"op":"connect","from":1,"to":2}},
                  {{"op":"connect","from":2,"to":0}},
                  {{"op":"start","node":1,"when":0}}
                ]}}"#
            ));
            let mut out = vec![0.0f32; 4800 * 2];
            g.render(&mut out);
            (
                out[out.len() - 1],
                g.compressor_reduction(2).expect("reduction"),
            )
        };
        // 0 dBFS, threshold -24, ratio 4: saída ≈ -24 + 24/4 = -18 dB.
        let (loud, reduction) = render(1.0);
        assert!((loud - 0.1259).abs() < 0.01, "loud {loud}");
        assert!(reduction < -17.0, "reduction {reduction}");
        // -40 dBFS: abaixo do threshold, passa intacto.
        let (quiet, reduction) = render(0.01);
        assert!((quiet - 0.01).abs() < 0.001, "quiet {quiet}");
        assert!(reduction.abs() < 0.1);
    }

    #[test]
    fn iir_media_movel() {
        let mut g = graph_running();
        assert!(g.insert_buffer(
            10,
            AudioBufferData::new(48_000, vec![vec![1.0, 1.0, 1.0, 1.0]]).expect("in")
        ));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"bufferSource"},
              {"op":"setBuffer","node":1,"buffer":10},
              {"op":"create","node":2,"kind":"iir",
               "feedforward":[0.5,0.5],"feedback":[1]},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 16 * 2];
        g.render(&mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[2] - 1.0).abs() < 1e-6);
        assert!((out[8] - 0.5).abs() < 1e-6, "cauda da média");
    }

    #[test]
    fn splitter_merger_e_indices() {
        let mut g = graph_running();
        // Fonte estéreo L=1, R=-1 via buffer; splitter troca os canais
        // no merger (saída 0 -> entrada 1, saída 1 -> entrada 0).
        assert!(g.insert_buffer(
            10,
            AudioBufferData::new(48_000, vec![vec![1.0; 128], vec![-1.0; 128]]).expect("in")
        ));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"bufferSource"},
              {"op":"setBuffer","node":1,"buffer":10},
              {"op":"create","node":2,"kind":"splitter","channels":2},
              {"op":"create","node":3,"kind":"merger","channels":2},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":3,"output":0,"input":1},
              {"op":"connect","from":2,"to":3,"output":1,"input":0},
              {"op":"connect","from":3,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        assert!((out[0] + 1.0).abs() < 1e-6, "L virou R: {}", out[0]);
        assert!((out[1] - 1.0).abs() < 1e-6, "R virou L: {}", out[1]);
    }

    #[test]
    fn connect_audio_param_modula() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"param","node":1,"name":"offset","value":1},
              {"op":"create","node":2,"kind":"gain"},
              {"op":"param","node":2,"name":"gain","value":0},
              {"op":"create","node":3,"kind":"constant"},
              {"op":"param","node":3,"name":"offset","value":0.25},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":3,"to":2,"param":"gain"},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0},
              {"op":"start","node":3,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        assert!((out[0] - 0.25).abs() < 1e-6, "gain modulado: {}", out[0]);
    }

    #[test]
    fn panner_equalpower_distancia_e_cone() {
        let render = |extra: &str| -> (f32, f32) {
            let mut g = graph_running();
            g.apply_json(&format!(
                r#"{{"commands":[
                  {{"op":"create","node":1,"kind":"constant"}},
                  {{"op":"create","node":2,"kind":"panner3d"}},
                  {{"op":"connect","from":1,"to":2}},
                  {extra}
                  {{"op":"connect","from":2,"to":0}},
                  {{"op":"start","node":1,"when":0}}
                ]}}"#
            ));
            let mut out = vec![0.0f32; 128 * 2];
            g.render(&mut out);
            (out[0], out[1])
        };
        // À direita, distância 1 (= ref): R cheio, L ~0.
        let (l, r) = render(r#"{"op":"param","node":2,"name":"positionX","value":1},"#);
        assert!(r > 0.9 && l.abs() < 0.1, "direita L={l} R={r}");
        // Frente a 2 m, inverse rolloff 1: ganho 1/2, canais iguais.
        let (l, r) = render(r#"{"op":"param","node":2,"name":"positionZ","value":-2},"#);
        assert!(
            (l - 0.5).abs() < 0.01 && (r - 0.5).abs() < 0.01,
            "frente {l} {r}"
        );
        // Cone estreito apontando p/ longe do listener: outerGain 0.
        let (l, r) = render(
            r#"{"op":"param","node":2,"name":"positionZ","value":-1},
               {"op":"param","node":2,"name":"orientationZ","value":-1},
               {"op":"param","node":2,"name":"orientationX","value":0},
               {"op":"config","node":2,"coneInnerAngle":30,
                "coneOuterAngle":60,"coneOuterGain":0},"#,
        );
        assert!(l.abs() < 0.01 && r.abs() < 0.01, "cone fechado {l} {r}");
        // Modelos de distância (fórmulas da spec).
        assert!((distance_gain(DistanceModel::Inverse, 2.0, 1.0, 100.0, 1.0) - 0.5).abs() < 1e-9);
        assert!(
            (distance_gain(DistanceModel::Exponential, 4.0, 1.0, 100.0, 1.0) - 0.25).abs() < 1e-9
        );
        assert!((distance_gain(DistanceModel::Linear, 5.0, 1.0, 9.0, 1.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn hrtf_frente_simetrico_direita_atrasa_esquerda() {
        let (l, r) = hrtf_hrir(0.0, 0.0, 48_000);
        assert_eq!(l.len(), r.len());
        for (a, b) in l.iter().zip(r.iter()) {
            assert!((a - b).abs() < 1e-6, "frente simétrico");
        }
        let (l, r) = hrtf_hrir(90.0, 0.0, 48_000);
        let peak_at = |h: &[f32]| {
            h.iter()
                .enumerate()
                .max_by(|a, b| {
                    a.1.abs()
                        .partial_cmp(&b.1.abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        };
        let energy = |h: &[f32]| h.iter().map(|s| s * s).sum::<f32>();
        assert!(peak_at(&l) > peak_at(&r), "ITD: esquerda atrasa");
        assert!(energy(&r) > energy(&l) * 1.5, "ILD: direita mais forte");
        // Atrás: ITD ~0 (picos alinhados).
        let (l, r) = hrtf_hrir(180.0, 0.0, 48_000);
        assert_eq!(peak_at(&l), peak_at(&r));
    }

    #[test]
    fn panner_hrtf_render_direita() {
        let mut g = graph_running();
        assert!(g.insert_buffer(
            10,
            AudioBufferData::new(
                48_000,
                vec![{
                    let mut v = vec![0.0f32; 4096];
                    v[0] = 1.0;
                    v
                }]
            )
            .expect("in")
        ));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"bufferSource"},
              {"op":"setBuffer","node":1,"buffer":10},
              {"op":"create","node":2,"kind":"panner3d"},
              {"op":"config","node":2,"panningModel":"HRTF"},
              {"op":"param","node":2,"name":"positionX","value":1},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 4096 * 2];
        g.render(&mut out);
        let energy = |ch: usize| out.iter().skip(ch).step_by(2).map(|s| s * s).sum::<f32>();
        assert!(
            energy(1) > energy(0) * 1.5,
            "R domina: {} vs {}",
            energy(1),
            energy(0)
        );
        let first = |ch: usize| {
            out.iter()
                .skip(ch)
                .step_by(2)
                .position(|s| s.abs() > 0.01)
                .unwrap_or(usize::MAX)
        };
        assert!(first(1) < first(0), "R chega antes");
    }

    #[test]
    fn media_stream_destino_e_fonte() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"param","node":1,"name":"offset","value":0.3},
              {"op":"create","node":2,"kind":"mediaStreamDestination"},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        let captured = g.take_media_stream_samples(2, 128);
        assert_eq!(captured.len(), 256);
        assert!((captured[0] - 0.3).abs() < 1e-6);

        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"mediaStreamSource"},
              {"op":"connect","from":1,"to":0}
            ]}"#,
        );
        assert_eq!(g.push_media_stream_samples(1, &[0.7, -0.7, 0.7, -0.7]), 2);
        let mut out = vec![0.0f32; 8 * 2];
        g.render(&mut out);
        assert!((out[0] - 0.7).abs() < 1e-6 && (out[1] + 0.7).abs() < 1e-6);
        assert_eq!(out[4], 0.0, "fila vazia = silêncio");
    }

    #[test]
    fn worklet_gain_param_port_e_isolamento() {
        let mut g = graph_running();
        let code = r#"
          class Gain extends AudioWorkletProcessor {
            static get parameterDescriptors() {
              return [{ name: "gain", defaultValue: 0.5,
                        minValue: 0, maxValue: 2, automationRate: "a-rate" },
                      { name: "bias", defaultValue: 0,
                        automationRate: "k-rate" }];
            }
            constructor(options) {
              super(options);
              this.port.onmessage = (e) => {
                this.port.postMessage({
                  echo: e.data,
                  hasDocument: typeof document !== "undefined",
                  hasWindow: typeof window !== "undefined",
                  sampleRate: sampleRate,
                  opt: options.processorOptions && options.processorOptions.tag
                });
              };
            }
            process(inputs, outputs, parameters) {
              const input = inputs[0];
              const output = outputs[0];
              for (let ch = 0; ch < output.length; ch++) {
                for (let i = 0; i < output[ch].length; i++) {
                  const s = input.length ? input[ch][i] : 0;
                  output[ch][i] = s * parameters.gain[i] + parameters.bias[0];
                }
              }
              return true;
            }
          }
          registerProcessor("gain", Gain);
        "#;
        let module = serde_json::json!({"commands":[
            {"op":"workletModule","moduleId":1,"code":code}
        ]});
        assert_eq!(g.apply_json(&module.to_string()), 1);
        assert!(g
            .take_aux_events()
            .contains(&AudioAuxEvent::WorkletModuleLoaded {
                module_id: 1,
                ok: true,
                error: String::new(),
            }));
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"create","node":2,"kind":"worklet","name":"gain",
               "processorOptions":{"tag":"oi"}},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0}
            ]}"#,
        );
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        assert!((out[0] - 0.5).abs() < 1e-6, "gain default 0.5: {}", out[0]);
        // Param via comando + bias k-rate.
        g.apply_json(
            r#"{"commands":[
              {"op":"param","node":2,"name":"gain","value":0.25},
              {"op":"param","node":2,"name":"bias","value":0.1},
              {"op":"workletMessage","node":2,"data":"{\"ping\":42}"}
            ]}"#,
        );
        g.render(&mut out);
        assert!((out[0] - 0.35).abs() < 1e-5, "0.25+0.1: {}", out[0]);
        let events = g.take_aux_events();
        let message = events.iter().find_map(|e| match e {
            AudioAuxEvent::WorkletMessage { node: 2, data_json } => Some(data_json.clone()),
            _ => None,
        });
        let message = message.expect("resposta do port");
        assert!(message.contains("\"ping\":42"), "{message}");
        assert!(message.contains("\"hasDocument\":false"), "{message}");
        assert!(message.contains("\"hasWindow\":false"), "{message}");
        assert!(message.contains("\"sampleRate\":48000"), "{message}");
        assert!(message.contains("\"opt\":\"oi\""), "{message}");
    }

    #[test]
    fn worklet_erro_e_retorno_false() {
        let mut g = graph_running();
        let code = r#"
          class Boom extends AudioWorkletProcessor {
            process() { throw new Error("explodiu"); }
          }
          registerProcessor("boom", Boom);
          class Once extends AudioWorkletProcessor {
            constructor() { super(); this.done = false; }
            process(inputs, outputs) {
              if (!this.done) {
                outputs[0][0].fill(0.9);
                outputs[0][1].fill(0.9);
                this.done = true;
                return false;
              }
              outputs[0][0].fill(0.9);
              return false;
            }
          }
          registerProcessor("once", Once);
        "#;
        let module = serde_json::json!({"commands":[
            {"op":"workletModule","moduleId":7,"code":code}
        ]});
        g.apply_json(&module.to_string());
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"worklet","name":"boom",
               "numberOfInputs":0},
              {"op":"connect","from":1,"to":0}
            ]}"#,
        );
        let mut out = vec![1.0f32; 128 * 2];
        g.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0), "erro = silêncio");
        assert!(g.take_aux_events().iter().any(|e| matches!(
            e,
            AudioAuxEvent::WorkletError { node: 1, message } if message.contains("explodiu")
        )));
        // Gerador que retorna false sem entrada: toca 1 quantum e para.
        g.apply_json(
            r#"{"commands":[
              {"op":"disconnect","from":1},
              {"op":"create","node":2,"kind":"worklet","name":"once",
               "numberOfInputs":0},
              {"op":"connect","from":2,"to":0}
            ]}"#,
        );
        g.render(&mut out);
        assert!((out[0] - 0.9).abs() < 1e-6);
        g.render(&mut out);
        assert!(out.iter().all(|s| *s == 0.0), "parou depois do false");
        // Processador inexistente: erro, sem nó.
        let accepted = g.apply_json(
            r#"{"commands":[
              {"op":"create","node":3,"kind":"worklet","name":"nada"}
            ]}"#,
        );
        assert_eq!(accepted, 0);
        assert!(g
            .take_aux_events()
            .iter()
            .any(|e| matches!(e, AudioAuxEvent::WorkletError { node: 3, .. })));
    }

    #[test]
    fn listener_automacao_move_a_cena() {
        let mut g = graph_running();
        g.apply_json(
            r#"{"commands":[
              {"op":"create","node":1,"kind":"constant"},
              {"op":"create","node":2,"kind":"panner3d"},
              {"op":"param","node":2,"name":"positionX","value":1},
              {"op":"connect","from":1,"to":2},
              {"op":"connect","from":2,"to":0},
              {"op":"start","node":1,"when":0},
              {"op":"listener","position":[1,0,0]}
            ]}"#,
        );
        // Listener em cima da fonte: distância 0, frente (azimute 0).
        let mut out = vec![0.0f32; 128 * 2];
        g.render(&mut out);
        assert!(
            (out[0] - out[1]).abs() < 0.01,
            "centrado {} {}",
            out[0],
            out[1]
        );
    }
}

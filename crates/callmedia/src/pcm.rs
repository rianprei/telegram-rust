//! PCM 48 kHz mono `f32` em `[-1, 1]`: traits de fonte/sink, ring
//! buffer SPSC simples (ponte p/ callbacks do cpal) e conversões
//! (downmix, resample linear, nível de áudio p/ header extension).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::{Result, FRAME_10MS};

/// Fonte de captura: preenche `out` (mono 48 kHz) e devolve quantas
/// amostras escreveu. `0` = sem dados agora (o pipeline gera silêncio).
pub trait PcmSource: Send {
    fn read(&mut self, out: &mut [f32]) -> usize;
}

/// Sink de reprodução: consome mono 48 kHz.
pub trait PcmSink: Send {
    fn write(&mut self, samples: &[f32]);
}

/// Fonte de silêncio (mute / teste).
#[derive(Debug, Default)]
pub struct SilenceSource;

impl PcmSource for SilenceSource {
    fn read(&mut self, out: &mut [f32]) -> usize {
        out.fill(0.0);
        out.len()
    }
}

/// Sink que descarta (teste / chamada sem saída).
#[derive(Debug, Default)]
pub struct NullSink;

impl PcmSink for NullSink {
    fn write(&mut self, _samples: &[f32]) {}
}

/// Sink que acumula em memória (teste e gravação).
#[derive(Debug, Default)]
pub struct VecSink(pub Vec<f32>);

impl PcmSink for VecSink {
    fn write(&mut self, samples: &[f32]) {
        self.0.extend_from_slice(samples);
    }
}

/// Ring buffer de amostras com teto: produtor (callback do SO) nunca
/// bloqueia; se encher, descarta as amostras mais antigas e conta.
#[derive(Debug)]
pub struct SampleRing {
    inner: Arc<Mutex<RingInner>>,
}

#[derive(Debug)]
struct RingInner {
    buf: VecDeque<f32>,
    capacity: usize,
    dropped: u64,
}

impl SampleRing {
    /// `capacity_ms` de folga (ex.: 200 ms = 9600 amostras).
    pub fn new(capacity_ms: u32) -> Self {
        let capacity = (capacity_ms as usize * 48).max(FRAME_10MS);
        Self {
            inner: Arc::new(Mutex::new(RingInner {
                buf: VecDeque::with_capacity(capacity),
                capacity,
                dropped: 0,
            })),
        }
    }

    /// Handle p/ o outro lado (callback). Clone barato (Arc).
    pub fn clone_handle(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn push(&self, samples: &[f32]) {
        if let Ok(mut g) = self.inner.lock() {
            for &s in samples {
                if g.buf.len() >= g.capacity {
                    g.buf.pop_front();
                    g.dropped += 1;
                }
                g.buf.push_back(s);
            }
        }
    }

    /// Tira até `out.len()` amostras; devolve quantas tirou.
    pub fn pop_into(&self, out: &mut [f32]) -> usize {
        let mut n = 0;
        if let Ok(mut g) = self.inner.lock() {
            while n < out.len() {
                match g.buf.pop_front() {
                    Some(s) => {
                        out[n] = s;
                        n += 1;
                    }
                    None => break,
                }
            }
        }
        n
    }

    /// Descarta tudo que está no ring (pausa/seek de story, mute);
    /// devolve quantas amostras saíram.
    pub fn clear(&self) -> usize {
        match self.inner.lock() {
            Ok(mut g) => {
                let n = g.buf.len();
                g.buf.clear();
                n
            }
            Err(_) => 0,
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.buf.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dropped(&self) -> u64 {
        self.inner.lock().map(|g| g.dropped).unwrap_or(0)
    }
}

impl PcmSource for SampleRing {
    fn read(&mut self, out: &mut [f32]) -> usize {
        self.pop_into(out)
    }
}

impl PcmSink for SampleRing {
    fn write(&mut self, samples: &[f32]) {
        self.push(samples);
    }
}

/// Downmix interleaved -> mono (média dos canais).
pub fn downmix_to_mono(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    if channels <= 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    let inv = 1.0 / channels as f32;
    for frame in interleaved.chunks_exact(channels) {
        out.push(frame.iter().sum::<f32>() * inv);
    }
}

/// Upsample mono -> interleaved duplicando canais.
pub fn upmix_from_mono(mono: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    if channels <= 1 {
        out.extend_from_slice(mono);
        return;
    }
    out.reserve(mono.len() * channels);
    for &s in mono {
        for _ in 0..channels {
            out.push(s);
        }
    }
}

/// Resampler linear com estado (borda cpal 44,1k <-> 48k). Qualidade
/// propositalmente simples: voz, não música; sem aliasing audível
/// relevante p/ fala e zero dependência. Fase fracionária preservada
/// entre chamadas p/ não clicar nas emendas.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    from_hz: u32,
    to_hz: u32,
    /// Posição fracionária (em amostras de entrada) do próximo output.
    phase: f64,
    last: f32,
    primed: bool,
}

impl LinearResampler {
    pub fn new(from_hz: u32, to_hz: u32) -> Self {
        Self {
            from_hz: from_hz.max(1),
            to_hz: to_hz.max(1),
            phase: 0.0,
            last: 0.0,
            primed: false,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.from_hz == self.to_hz
    }

    /// Converte `input` (mono) anexando a `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        if input.is_empty() {
            return;
        }
        let step = f64::from(self.from_hz) / f64::from(self.to_hz);
        // Amostra "anterior" virtual em phase=-1 p/ interpolar a emenda.
        let prev = if self.primed { self.last } else { input[0] };
        let mut pos = self.phase;
        while pos < input.len() as f64 {
            let idx = pos.floor();
            let frac = (pos - idx) as f32;
            let i = idx as isize;
            let a = if i < 0 {
                prev
            } else {
                input.get(i as usize).copied().unwrap_or(prev)
            };
            let b = input.get((i + 1) as usize).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
            pos += step;
        }
        self.phase = pos - input.len() as f64;
        self.last = input[input.len() - 1];
        self.primed = true;
    }
}

/// RMS em dBFS (negativo; silêncio = -inf -> clamp -127).
pub fn rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -127.0;
    }
    let mean_sq = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    if mean_sq <= 0.0 {
        return -127.0;
    }
    (10.0 * mean_sq.log10()).max(-127.0)
}

/// Nível p/ a header extension `ssrc-audio-level` (RFC 6464):
/// `-dBov` 0..=127 + flag de atividade de voz.
pub fn audio_level(samples: &[f32]) -> (i8, bool) {
    let db = rms_dbfs(samples);
    let level = (-db).round().clamp(0.0, 127.0) as i8;
    (level, db > -60.0)
}

/// Mistura `src` em `dst` com ganho e clamp suave (tanh-ish via clamp).
pub fn mix_into(dst: &mut [f32], src: &[f32], gain: f32) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = (*d + s * gain).clamp(-1.0, 1.0);
    }
}

/// Converte i16 -> f32 normalizado.
pub fn i16_to_f32(input: &[i16], out: &mut [f32]) -> usize {
    let n = input.len().min(out.len());
    for i in 0..n {
        out[i] = f32::from(input[i]) / 32768.0;
    }
    n
}

/// Converte f32 -> i16 saturando.
pub fn f32_to_i16(input: &[f32], out: &mut [i16]) -> usize {
    let n = input.len().min(out.len());
    for i in 0..n {
        out[i] = (input[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
    }
    n
}

/// Garante frame exato ou erro (sem panic).
pub fn check_frame(samples: &[f32], expected: usize) -> Result<()> {
    if samples.len() == expected {
        Ok(())
    } else {
        Err(crate::MediaError::BadFrameSize {
            expected,
            got: samples.len(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn ring_descarta_antigas_e_conta() {
        let ring = SampleRing::new(10); // 480 amostras
        ring.push(&vec![1.0; 600]);
        assert_eq!(ring.len(), 480);
        assert_eq!(ring.dropped(), 120);
        let mut out = [0.0f32; 10];
        assert_eq!(ring.pop_into(&mut out), 10);
        assert_eq!(ring.len(), 470);
    }

    #[test]
    fn downmix_upmix_e_nivel() {
        let mut mono = Vec::new();
        downmix_to_mono(&[1.0, 0.0, 0.5, 0.5], 2, &mut mono);
        assert_eq!(mono, vec![0.5, 0.5]);
        let mut inter = Vec::new();
        upmix_from_mono(&[0.25], 2, &mut inter);
        assert_eq!(inter, vec![0.25, 0.25]);
        let (level, voice) = audio_level(&[0.5; 480]);
        assert!((5..=7).contains(&level), "level={level}"); // -6 dBFS
        assert!(voice);
        let (level, voice) = audio_level(&[0.0; 480]);
        assert_eq!(level, 127);
        assert!(!voice);
    }

    #[test]
    fn resampler_44k_para_48k_contagem_e_continuidade() {
        let mut rs = LinearResampler::new(44_100, 48_000);
        let input: Vec<f32> = (0..4410).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut out = Vec::new();
        // Em duas metades: emenda não pode duplicar/perder bloco.
        rs.process(&input[..2205], &mut out);
        rs.process(&input[2205..], &mut out);
        assert!(
            (out.len() as i64 - 4800).abs() <= 2,
            "out={} esperado ~4800",
            out.len()
        );
        assert!(out.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn conversao_i16_roundtrip() {
        let src = [0.0f32, 0.5, -0.5, 1.0, -1.0];
        let mut i = [0i16; 5];
        f32_to_i16(&src, &mut i);
        let mut back = [0.0f32; 5];
        i16_to_f32(&i, &mut back);
        for (a, b) in src.iter().zip(back.iter()) {
            assert!((a - b).abs() < 0.001, "{a} vs {b}");
        }
    }
}

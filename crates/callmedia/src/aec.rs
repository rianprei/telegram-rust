//! Cancelamento de eco / supressão de ruído / AGC.
//!
//! Trait própria ([`EchoCanceller`]) p/ o pipeline não conhecer a
//! implementação; a implementação real é o `sonora` (port puro do
//! WebRTC AudioProcessing: AEC3 + NS + AGC2), que compila sem C —
//! provado no README. Unidade: frames de 10 ms mono 48 kHz, com a
//! referência de render (o que vai p/ o alto-falante) alimentada
//! antes da captura do mesmo instante.

use sonora::config::{EchoCanceller as SonoraAecCfg, GainController2, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::{MediaError, Result, FRAME_10MS};

/// Processador de captura com referência de render.
pub trait EchoCanceller: Send {
    /// Referência: frame de 10 ms que está sendo reproduzido.
    fn process_render(&mut self, frame_10ms: &[f32]) -> Result<()>;
    /// Captura: frame de 10 ms do microfone, limpo in-place.
    fn process_capture(&mut self, frame_10ms: &mut [f32]) -> Result<()>;
    /// Atraso estimado render->captura em ms (0 = desconhecido/auto).
    fn set_stream_delay_ms(&mut self, _delay_ms: i32) {}
}

/// Passthrough (headset / teste / AEC desligado pelo usuário).
#[derive(Debug, Default)]
pub struct NoAec;

impl EchoCanceller for NoAec {
    fn process_render(&mut self, _frame_10ms: &[f32]) -> Result<()> {
        Ok(())
    }
    fn process_capture(&mut self, _frame_10ms: &mut [f32]) -> Result<()> {
        Ok(())
    }
}

/// AEC3 + NS + AGC2 do sonora, mono 48 kHz.
pub struct SonoraAec {
    apm: AudioProcessing,
    scratch: Vec<f32>,
}

impl SonoraAec {
    pub fn new() -> Self {
        Self::with_options(true, true)
    }

    pub fn with_options(noise_suppression: bool, gain_control: bool) -> Self {
        let stream = StreamConfig::new(48_000, 1);
        let config = Config {
            echo_canceller: Some(SonoraAecCfg::default()),
            noise_suppression: noise_suppression.then(NoiseSuppression::default),
            gain_controller2: gain_control.then(GainController2::default),
            ..Config::default()
        };
        let apm = AudioProcessing::builder()
            .config(config)
            .capture_config(stream)
            .render_config(stream)
            .build();
        Self {
            apm,
            scratch: vec![0.0; FRAME_10MS],
        }
    }
}

impl Default for SonoraAec {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoCanceller for SonoraAec {
    fn process_render(&mut self, frame_10ms: &[f32]) -> Result<()> {
        crate::pcm::check_frame(frame_10ms, FRAME_10MS)?;
        self.apm
            .process_render_f32(&[frame_10ms], &mut [&mut self.scratch])
            .map_err(|e| MediaError::Aec(format!("render: {e:?}")))
    }

    fn process_capture(&mut self, frame_10ms: &mut [f32]) -> Result<()> {
        crate::pcm::check_frame(frame_10ms, FRAME_10MS)?;
        let input: Vec<f32> = frame_10ms.to_vec();
        self.apm
            .process_capture_f32(&[&input], &mut [frame_10ms])
            .map_err(|e| MediaError::Aec(format!("capture: {e:?}")))
    }

    fn set_stream_delay_ms(&mut self, delay_ms: i32) {
        let _ = self.apm.set_stream_delay_ms(delay_ms);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::codec::sine_frame;

    #[test]
    fn sonora_processa_e_atenuia_eco() {
        // Render = seno 440Hz; captura = mesmo seno atenuado (eco puro,
        // sem voz perto). Após convergir, a saída deve ter bem menos
        // energia que a captura crua.
        let mut aec = SonoraAec::with_options(false, false);
        let mut render = [0.0f32; FRAME_10MS];
        let mut last_in_energy = 0.0f32;
        let mut last_out_energy = 0.0f32;
        for frame in 0..300u64 {
            // 3 s p/ o AEC3 convergir.
            sine_frame(440.0, 0.5, frame * FRAME_10MS as u64, &mut render);
            aec.process_render(&render).unwrap();
            let mut capture: Vec<f32> = render.iter().map(|s| s * 0.5).collect();
            last_in_energy = capture.iter().map(|s| s * s).sum();
            aec.process_capture(&mut capture).unwrap();
            last_out_energy = capture.iter().map(|s| s * s).sum();
            assert!(capture.iter().all(|s| s.is_finite()));
        }
        let ratio = last_out_energy / last_in_energy;
        println!("aec eco residual: energia x{ratio:.4}");
        assert!(ratio < 0.5, "eco residual alto demais: x{ratio:.3}");
    }

    #[test]
    fn frame_errado_e_erro_nao_panic() {
        let mut aec = SonoraAec::new();
        assert!(aec.process_render(&[0.0; 100]).is_err());
        assert!(aec.process_capture(&mut [0.0; 100]).is_err());
    }
}

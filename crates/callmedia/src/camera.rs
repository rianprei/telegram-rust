//! Captura de câmera V4L2 (feature `camera`, Linux desktop).
//!
//! Pede YUYV (conversão p/ I420 é nossa, pura) em 1280×720 e cai
//! p/ resoluções menores se o device recusar. MJPEG fica de fora:
//! exigiria decoder JPEG no caminho (a maioria das webcams oferece
//! YUYV, ainda que em fps menor nas resoluções altas).
//!
//! Sem device (VM/servidor), [`CameraSource::open`] devolve erro
//! limpo e o chamador usa a fonte sintética
//! ([`crate::video::TestPatternSource`]). Runtime não provado
//! nesta VM (não há `/dev/video*`); compilação sim.

use std::time::Instant;

use v4l::buffer::Type;
use v4l::io::traits::CaptureStream;
use v4l::prelude::*;
use v4l::video::Capture;
use v4l::{Format, FourCC};

use crate::video::{yuyv_to_i420, VideoFrame, VideoSource};
use crate::{MediaError, Result};

const CANDIDATE_SIZES: [(u32, u32); 4] = [(1280, 720), (640, 480), (640, 360), (320, 240)];

pub struct CameraSource {
    stream: MmapStream<'static>,
    // Device precisa viver junto do stream (o mmap referencia o fd).
    _device: Box<Device>,
    width: u32,
    height: u32,
    started: Instant,
}

impl CameraSource {
    /// Abre `/dev/video<index>` em YUYV na maior resolução aceita.
    pub fn open(index: usize) -> Result<Self> {
        let device = Device::new(index)
            .map_err(|e| MediaError::Transport(format!("câmera /dev/video{index}: {e}")))?;
        let mut chosen = None;
        for (w, h) in CANDIDATE_SIZES {
            let wanted = Format::new(w, h, FourCC::new(b"YUYV"));
            if let Ok(actual) = device.set_format(&wanted) {
                if actual.fourcc == FourCC::new(b"YUYV") && actual.width >= 320 {
                    chosen = Some(actual);
                    break;
                }
            }
        }
        let format = chosen.ok_or_else(|| {
            MediaError::Transport(format!(
                "câmera /dev/video{index}: sem formato YUYV utilizável"
            ))
        })?;
        // SAFETY: o stream mmap referencia o device; guardamos o
        // Box<Device> no mesmo struct e o stream é dropado antes
        // (ordem de declaração). O endereço do Box é estável.
        let device = Box::new(device);
        let device_ref: &'static Device = unsafe { &*(&*device as *const Device) };
        let stream = MmapStream::with_buffers(device_ref, Type::VideoCapture, 4)
            .map_err(|e| MediaError::Transport(format!("câmera stream: {e}")))?;
        Ok(Self {
            stream,
            _device: device,
            width: format.width,
            height: format.height,
            started: Instant::now(),
        })
    }
}

impl VideoSource for CameraSource {
    fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        let (buf, _meta) = self
            .stream
            .next()
            .map_err(|e| MediaError::Transport(format!("câmera captura: {e}")))?;
        let timestamp_us = self.started.elapsed().as_micros() as i64;
        Ok(Some(yuyv_to_i420(
            buf,
            self.width,
            self.height,
            timestamp_us,
        )?))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Há algum `/dev/video*` presente?
pub fn camera_available() -> bool {
    (0..4).any(|i| std::path::Path::new(&format!("/dev/video{i}")).exists())
}

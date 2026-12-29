//! Fonte V4L2 loopback (v4l2loopback/OBS virtual camera): a tela
//! já chega como `/dev/videoN` YUYV. Mesmo padrão da câmera do
//! callmedia, mas devolvendo [`ScreenFrame`] RGBA.

use std::time::Instant;

use v4l::buffer::Type;
use v4l::io::traits::CaptureStream;
use v4l::prelude::*;
use v4l::video::Capture;
use v4l::{Format, FourCC};

use super::{PixelFormat, ScreenFrame, ScreenSource};
use crate::{CallError, Result};

fn v4l_error(msg: impl Into<String>) -> CallError {
    CallError::UnsupportedMode(format!("V4L2 loopback: {}", msg.into()))
}

pub struct V4l2ScreenSource {
    stream: MmapStream<'static>,
    _device: Box<Device>,
    width: u32,
    height: u32,
    started: Instant,
}

impl V4l2ScreenSource {
    /// Abre `/dev/video<index>` em YUYV na resolução pedida (o
    /// device pode ajustar; vale a que ele devolver).
    pub fn open(index: usize, width: u32, height: u32) -> Result<Self> {
        let device =
            Device::new(index).map_err(|e| v4l_error(format!("/dev/video{index}: {e}")))?;
        let wanted = Format::new(width, height, FourCC::new(b"YUYV"));
        let format = device
            .set_format(&wanted)
            .map_err(|e| v4l_error(format!("set_format YUYV: {e}")))?;
        if format.fourcc != FourCC::new(b"YUYV") {
            return Err(v4l_error(format!(
                "device devolveu {} em vez de YUYV",
                format.fourcc
            )));
        }
        let device = Box::new(device);
        // SAFETY: stream mmap referencia o device guardado no mesmo
        // struct (drop do stream antes, ordem de declaração; Box
        // tem endereço estável).
        let device_ref: &'static Device = unsafe { &*(&*device as *const Device) };
        let stream = MmapStream::with_buffers(device_ref, Type::VideoCapture, 4)
            .map_err(|e| v4l_error(format!("stream: {e}")))?;
        Ok(Self {
            stream,
            _device: device,
            width: format.width,
            height: format.height,
            started: Instant::now(),
        })
    }
}

/// YUYV (Y0 U Y1 V) → RGBA BT.601 limited.
pub fn yuyv_to_rgba(data: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0u8; (width * height * 4) as usize];
    let pixels = (width * height) as usize;
    for pair in 0..pixels / 2 {
        let src = &data[pair * 4..pair * 4 + 4.min(data.len().saturating_sub(pair * 4))];
        if src.len() < 4 {
            break;
        }
        let (y0, u, y1, v) = (
            i32::from(src[0]),
            i32::from(src[1]) - 128,
            i32::from(src[2]),
            i32::from(src[3]) - 128,
        );
        for (index, y) in [(pair * 2, y0), (pair * 2 + 1, y1)] {
            let yy = ((y - 16).max(0) * 76309) >> 16;
            let r = yy + ((v * 104595) >> 16);
            let g = yy - ((u * 25674) >> 16) - ((v * 53278) >> 16);
            let b = yy + ((u * 132252) >> 16);
            let dst = &mut out[index * 4..index * 4 + 4];
            dst[0] = r.clamp(0, 255) as u8;
            dst[1] = g.clamp(0, 255) as u8;
            dst[2] = b.clamp(0, 255) as u8;
            dst[3] = 255;
        }
    }
    out
}

impl ScreenSource for V4l2ScreenSource {
    fn next_frame(&mut self) -> Result<Option<ScreenFrame>> {
        let (buf, _meta) = self
            .stream
            .next()
            .map_err(|e| v4l_error(format!("captura: {e}")))?;
        Ok(Some(ScreenFrame {
            width: self.width,
            height: self.height,
            stride: (self.width * 4) as usize,
            format: PixelFormat::Rgba,
            data: yuyv_to_rgba(buf, self.width, self.height),
            timestamp_us: self.started.elapsed().as_micros() as i64,
        }))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn kind(&self) -> &'static str {
        "v4l2-loopback"
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn yuyv_cinza_vira_rgba() {
        // Y=128, U=V=128 → cinza ~130.
        let rgba = yuyv_to_rgba(&[128, 128, 128, 128], 2, 1);
        assert_eq!(rgba.len(), 8);
        assert!(rgba[0].abs_diff(rgba[1]) <= 1 && rgba[1].abs_diff(rgba[2]) <= 1);
        assert_eq!(rgba[3], 255);
    }
}

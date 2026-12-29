//! Histórias MP4 (H.264 + AAC): o demux/decoder puro mora no
//! motor mini-app (`telegram_miniapp::video`, compartilhado com
//! o elemento `<video>`); aqui só a tradução p/ o tipo de frame
//! dos stickers WebM que o player de histórias já usa.

use std::sync::mpsc::{sync_channel, Receiver};

use telegram_miniapp::video;

use crate::sticker_webm::RgbaFrame;

pub use video::{Mp4Header, AUDIO_RATE_HZ};

/// Mensagens da thread de decode, em ordem: header, áudio
/// (chunks mono 48 kHz com PTS), frames em ordem de
/// apresentação, fim.
#[derive(Debug)]
pub enum Mp4Msg {
    Header(Mp4Header),
    /// Áudio presente mas não decodificável (vídeo segue sem som).
    AudioNote(String),
    Audio {
        pts_secs: f64,
        mono48: Vec<f32>,
    },
    Frame {
        pts_secs: f64,
        frame: RgbaFrame,
    },
    Done,
    Error(String),
}

/// Sobe a thread de decode de um arquivo local. Canal limitado:
/// se a UI parar de consumir (pausa/fechou), a thread bloqueia
/// no envio e morre limpa quando o receiver é dropado.
pub fn spawn_mp4_decode(path: String, max_size: u32) -> Receiver<Mp4Msg> {
    let inner = video::spawn_mp4_decode(path, max_size);
    let (tx, rx) = sync_channel::<Mp4Msg>(16);
    std::thread::spawn(move || {
        while let Ok(msg) = inner.recv() {
            let translated = match msg {
                video::Mp4Msg::Header(header) => Mp4Msg::Header(header),
                video::Mp4Msg::AudioNote(note) => Mp4Msg::AudioNote(note),
                video::Mp4Msg::Audio { pts_secs, mono48 } => Mp4Msg::Audio { pts_secs, mono48 },
                video::Mp4Msg::Frame { pts_secs, frame } => Mp4Msg::Frame {
                    pts_secs,
                    frame: RgbaFrame {
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                    },
                },
                video::Mp4Msg::Done => Mp4Msg::Done,
                video::Mp4Msg::Error(e) => Mp4Msg::Error(e),
            };
            if tx.send(translated).is_err() {
                break;
            }
        }
    });
    rx
}

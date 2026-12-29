//! Captura Wayland via `zwlr_screencopy_manager_v1` (wlroots:
//! Sway, Hyprland, river) com protocolo cru sobre o socket do
//! compositor e buffer `wl_shm` em arquivo temporário
//! (sem libwayland, sem FFI além do `sendmsg` SCM_RIGHTS).
//! GNOME/KDE não expõem wlr-screencopy: lá é o portal
//! ([`super::portal`]).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use super::{PixelFormat, ScreenFrame, ScreenSource};
use crate::{CallError, Result};

fn wl_error(msg: impl Into<String>) -> CallError {
    CallError::UnsupportedMode(format!("captura Wayland: {}", msg.into()))
}

struct Message {
    object: u32,
    opcode: u16,
    body: Vec<u8>,
}

struct Connection {
    stream: UnixStream,
    next_id: u32,
    buffer: Vec<u8>,
}

impl Connection {
    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn send(&mut self, object: u32, opcode: u16, body: &[u8]) -> Result<()> {
        let mut message = Vec::with_capacity(8 + body.len());
        message.extend_from_slice(&object.to_le_bytes());
        message.extend_from_slice(&opcode.to_le_bytes());
        message.extend_from_slice(&((8 + body.len()) as u16).to_le_bytes());
        message.extend_from_slice(body);
        self.stream
            .write_all(&message)
            .map_err(|e| wl_error(format!("enviar: {e}")))
    }

    /// `wl_shm.create_pool` carrega o fd via SCM_RIGHTS.
    fn send_with_fd(&mut self, object: u32, opcode: u16, body: &[u8], fd: &File) -> Result<()> {
        let mut message = Vec::with_capacity(8 + body.len());
        message.extend_from_slice(&object.to_le_bytes());
        message.extend_from_slice(&opcode.to_le_bytes());
        message.extend_from_slice(&((8 + body.len()) as u16).to_le_bytes());
        message.extend_from_slice(body);
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = rustix::net::SendAncillaryBuffer::new(&mut space);
        let fds = [fd.as_fd()];
        if !ancillary.push(rustix::net::SendAncillaryMessage::ScmRights(&fds)) {
            return Err(wl_error("ancillary buffer pequeno demais"));
        }
        rustix::net::sendmsg(
            &self.stream,
            &[rustix::io::IoSlice::new(&message)],
            &mut ancillary,
            rustix::net::SendFlags::empty(),
        )
        .map_err(|e| wl_error(format!("sendmsg SCM_RIGHTS: {e}")))?;
        Ok(())
    }

    fn recv(&mut self) -> Result<Message> {
        loop {
            if self.buffer.len() >= 8 {
                let size = usize::from(u16::from_le_bytes([self.buffer[6], self.buffer[7]]));
                if size < 8 {
                    return Err(wl_error("mensagem com tamanho inválido"));
                }
                if self.buffer.len() >= size {
                    let raw: Vec<u8> = self.buffer.drain(..size).collect();
                    return Ok(Message {
                        object: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                        opcode: u16::from_le_bytes([raw[4], raw[5]]),
                        body: raw[8..].to_vec(),
                    });
                }
            }
            let mut chunk = [0u8; 8192];
            let read = self
                .stream
                .read(&mut chunk)
                .map_err(|e| wl_error(format!("receber: {e}")))?;
            if read == 0 {
                return Err(wl_error("compositor fechou a conexão"));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

fn put_u32(body: &mut Vec<u8>, value: u32) {
    body.extend_from_slice(&value.to_le_bytes());
}

fn put_string(body: &mut Vec<u8>, value: &str) {
    put_u32(body, (value.len() + 1) as u32);
    body.extend_from_slice(value.as_bytes());
    body.push(0);
    while !body.len().is_multiple_of(4) {
        body.push(0);
    }
}

fn get_u32(body: &[u8], pos: usize) -> Option<u32> {
    body.get(pos..pos + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn get_string(body: &[u8], pos: usize) -> Option<(String, usize)> {
    let len = get_u32(body, pos)? as usize;
    if len == 0 {
        return Some((String::new(), pos + 4));
    }
    let bytes = body.get(pos + 4..pos + 4 + len - 1)?;
    let padded = (len + 3) & !3;
    Some((
        String::from_utf8_lossy(bytes).into_owned(),
        pos + 4 + padded,
    ))
}

const WL_DISPLAY: u32 = 1;

/// Fonte wlr-screencopy: captura o primeiro output, um frame por
/// `next_frame` (copy → ready → lê o shm).
pub struct WaylandScreenSource {
    conn: Connection,
    registry: u32,
    shm: u32,
    manager: u32,
    output: u32,
    width: u32,
    height: u32,
    started: Instant,
}

impl WaylandScreenSource {
    pub fn open(display: Option<&str>) -> Result<Self> {
        let display = match display {
            Some(d) => d.to_string(),
            None => {
                std::env::var("WAYLAND_DISPLAY").map_err(|_| wl_error("sem $WAYLAND_DISPLAY"))?
            }
        };
        let path = if display.starts_with('/') {
            PathBuf::from(&display)
        } else {
            let runtime =
                std::env::var("XDG_RUNTIME_DIR").map_err(|_| wl_error("sem $XDG_RUNTIME_DIR"))?;
            PathBuf::from(runtime).join(&display)
        };
        let stream = UnixStream::connect(&path)
            .map_err(|e| wl_error(format!("conectar {}: {e}", path.display())))?;
        let mut conn = Connection {
            stream,
            next_id: 2,
            buffer: Vec::new(),
        };
        let registry = conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, registry);
        conn.send(WL_DISPLAY, 1, &body)?; // get_registry
        let callback = conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, callback);
        conn.send(WL_DISPLAY, 0, &body)?; // sync
                                          // Coleta globals até o callback done.
        let mut globals: Vec<(u32, String, u32)> = Vec::new();
        loop {
            let message = conn.recv()?;
            if message.object == WL_DISPLAY && message.opcode == 0 {
                return Err(wl_error("erro de protocolo do compositor"));
            }
            if message.object == registry && message.opcode == 0 {
                let name = get_u32(&message.body, 0).unwrap_or(0);
                let Some((interface, pos)) = get_string(&message.body, 4) else {
                    continue;
                };
                let version = get_u32(&message.body, pos).unwrap_or(1);
                globals.push((name, interface, version));
            }
            if message.object == callback && message.opcode == 0 {
                break;
            }
        }
        let bind = |conn: &mut Connection, interface: &str, max_version: u32| -> Result<u32> {
            let (name, version) = globals
                .iter()
                .find(|(_, i, _)| i == interface)
                .map(|(n, _, v)| (*n, (*v).min(max_version)))
                .ok_or_else(|| wl_error(format!("compositor sem {interface}")))?;
            let id = conn.alloc_id();
            let mut body = Vec::new();
            put_u32(&mut body, name);
            put_string(&mut body, interface);
            put_u32(&mut body, version);
            put_u32(&mut body, id);
            conn.send(registry, 0, &body)?;
            Ok(id)
        };
        let shm = bind(&mut conn, "wl_shm", 1)?;
        let manager = bind(&mut conn, "zwlr_screencopy_manager_v1", 3)?;
        let output = bind(&mut conn, "wl_output", 4)?;
        // Roundtrip p/ receber wl_output.mode (dimensões) e formatos shm.
        let callback = conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, callback);
        conn.send(WL_DISPLAY, 0, &body)?;
        let (mut width, mut height) = (0u32, 0u32);
        loop {
            let message = conn.recv()?;
            if message.object == output && message.opcode == 1 {
                // mode: flags, width, height, refresh
                let flags = get_u32(&message.body, 0).unwrap_or(0);
                if flags & 1 != 0 {
                    width = get_u32(&message.body, 4).unwrap_or(0);
                    height = get_u32(&message.body, 8).unwrap_or(0);
                }
            }
            if message.object == callback && message.opcode == 0 {
                break;
            }
        }
        if width == 0 || height == 0 {
            return Err(wl_error("output sem modo atual"));
        }
        Ok(Self {
            conn,
            registry,
            shm,
            manager,
            output,
            width,
            height,
            started: Instant::now(),
        })
    }

    fn capture(&mut self) -> Result<ScreenFrame> {
        let frame_id = self.conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, frame_id);
        put_u32(&mut body, 1); // overlay_cursor
        put_u32(&mut body, self.output);
        self.conn.send(self.manager, 0, &body)?; // capture_output
                                                 // Espera buffer + buffer_done (v3) ou buffer (v1/v2).
        let (mut format, mut width, mut height, mut stride) = (0u32, 0u32, 0u32, 0u32);
        let mut buffer_done = false;
        loop {
            let message = self.conn.recv()?;
            if message.object != frame_id {
                continue;
            }
            match message.opcode {
                0 => {
                    format = get_u32(&message.body, 0).unwrap_or(0);
                    width = get_u32(&message.body, 4).unwrap_or(0);
                    height = get_u32(&message.body, 8).unwrap_or(0);
                    stride = get_u32(&message.body, 12).unwrap_or(0);
                    // Sem buffer_done (manager v1/v2) o buffer já basta;
                    // com v3 ele vem logo depois — um roundtrip curto
                    // via sync decide.
                    let callback = self.conn.alloc_id();
                    let mut body = Vec::new();
                    put_u32(&mut body, callback);
                    self.conn.send(WL_DISPLAY, 0, &body)?;
                    loop {
                        let inner = self.conn.recv()?;
                        if inner.object == frame_id && inner.opcode == 6 {
                            buffer_done = true;
                        }
                        if inner.object == frame_id && inner.opcode == 3 {
                            return Err(wl_error("frame falhou (failed)"));
                        }
                        if inner.object == callback && inner.opcode == 0 {
                            break;
                        }
                    }
                    break;
                }
                3 => return Err(wl_error("frame falhou (failed)")),
                6 => buffer_done = true,
                _ => {}
            }
            if buffer_done && width > 0 {
                break;
            }
        }
        let _ = buffer_done;
        let pixel_format = match format {
            0 => PixelFormat::Bgra, // argb8888
            1 => PixelFormat::Bgrx, // xrgb8888
            other => {
                return Err(wl_error(format!(
                    "formato shm {other} não suportado (esperado argb/xrgb8888)"
                )))
            }
        };
        if width == 0 || height == 0 || stride < width * 4 {
            return Err(wl_error("buffer do frame inválido"));
        }
        let size = stride as usize * height as usize;
        // Arquivo shm temporário (pool wl_shm sobre ele).
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let path =
            PathBuf::from(runtime).join(format!("telegram-rust-screencast-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| wl_error(format!("shm {}: {e}", path.display())))?;
        file.set_len(size as u64)
            .map_err(|e| wl_error(format!("shm tamanho: {e}")))?;
        let pool = self.conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, pool);
        put_u32(&mut body, size as u32);
        self.conn.send_with_fd(self.shm, 0, &body, &file)?; // create_pool
        let buffer = self.conn.alloc_id();
        let mut body = Vec::new();
        put_u32(&mut body, buffer);
        put_u32(&mut body, 0); // offset
        put_u32(&mut body, width);
        put_u32(&mut body, height);
        put_u32(&mut body, stride);
        put_u32(&mut body, format);
        self.conn.send(pool, 0, &body)?; // create_buffer
        let mut body = Vec::new();
        put_u32(&mut body, buffer);
        self.conn.send(frame_id, 0, &body)?; // copy
                                             // Espera ready/failed.
        loop {
            let message = self.conn.recv()?;
            if message.object != frame_id {
                continue;
            }
            match message.opcode {
                2 => break, // ready
                3 => return Err(wl_error("copy falhou (failed)")),
                _ => {}
            }
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| wl_error(format!("shm seek: {e}")))?;
        let mut data = vec![0u8; size];
        file.read_exact(&mut data)
            .map_err(|e| wl_error(format!("shm ler: {e}")))?;
        // Destroy buffer/pool/frame (best-effort).
        let _ = self.conn.send(buffer, 0, &[]);
        let _ = self.conn.send(pool, 1, &[]);
        let _ = self.conn.send(frame_id, 2, &[]);
        let _ = std::fs::remove_file(&path);
        self.width = width;
        self.height = height;
        Ok(ScreenFrame {
            width,
            height,
            stride: stride as usize,
            format: pixel_format,
            data,
            timestamp_us: self.started.elapsed().as_micros() as i64,
        })
    }
}

impl ScreenSource for WaylandScreenSource {
    fn next_frame(&mut self) -> Result<Option<ScreenFrame>> {
        Ok(Some(self.capture()?))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn kind(&self) -> &'static str {
        "wayland-wlr-screencopy"
    }
}

impl Drop for WaylandScreenSource {
    fn drop(&mut self) {
        let _ = self.registry;
    }
}

//! Sessão persistente em arquivo JSON — Rust puro, sem SQLite/C.
//!
//! Implementa o trait `grammers_session::Session` sobre um
//! `SessionData` em memória, gravando atomicamente (0600) a cada
//! mutação. O arquivo guarda a auth key MTProto: trate como senha.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use grammers_session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture, Session, SessionData};
use serde::{Deserialize, Serialize};

use crate::config::write_private;

#[derive(Serialize, Deserialize)]
struct Stored {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peer_infos: Vec<PeerInfo>,
    updates_state: UpdatesState,
}

pub struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
}

#[derive(Debug)]
pub enum FileSessionError {
    Poisoned,
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for FileSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Poisoned => write!(f, "lock da sessão envenenado"),
            Self::Io(e) => write!(f, "io da sessão: {e}"),
            Self::Json(e) => write!(f, "json da sessão: {e}"),
        }
    }
}

impl std::error::Error for FileSessionError {}

impl FileSession {
    /// Abre a sessão existente ou começa uma nova (arquivo criado na
    /// primeira mutação). Arquivo corrompido = erro explícito, nunca
    /// apaga silenciosamente.
    pub fn open(path: PathBuf) -> Result<Self, FileSessionError> {
        let data = if path.exists() {
            let text = std::fs::read_to_string(&path).map_err(FileSessionError::Io)?;
            let stored: Stored = serde_json::from_str(&text).map_err(FileSessionError::Json)?;
            SessionData {
                home_dc: stored.home_dc,
                dc_options: stored
                    .dc_options
                    .into_iter()
                    .map(|dc| (dc.id, dc))
                    .collect::<HashMap<_, _>>(),
                peer_infos: stored
                    .peer_infos
                    .into_iter()
                    .map(|peer| (peer.id(), peer))
                    .collect::<HashMap<_, _>>(),
                updates_state: stored.updates_state,
            }
        } else {
            SessionData::default()
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
        })
    }

    fn persist(&self, data: &SessionData) -> Result<(), FileSessionError> {
        let stored = Stored {
            home_dc: data.home_dc,
            dc_options: data.dc_options.values().cloned().collect(),
            peer_infos: data.peer_infos.values().cloned().collect(),
            updates_state: data.updates_state.clone(),
        };
        let text = serde_json::to_string(&stored).map_err(FileSessionError::Json)?;
        write_private(&self.path, text.as_bytes()).map_err(FileSessionError::Io)
    }

    fn mutate<T>(&self, f: impl FnOnce(&mut SessionData) -> T) -> Result<T, FileSessionError> {
        let mut data = self.data.lock().map_err(|_| FileSessionError::Poisoned)?;
        let out = f(&mut data);
        self.persist(&data)?;
        Ok(out)
    }
}

impl Session for FileSession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, FileSessionError> {
        Ok(self
            .data
            .lock()
            .map_err(|_| FileSessionError::Poisoned)?
            .home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move { self.mutate(|d| d.home_dc = dc_id) })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, FileSessionError> {
        Ok(self
            .data
            .lock()
            .map_err(|_| FileSessionError::Poisoned)?
            .dc_options
            .get(&dc_id)
            .cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), FileSessionError>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.mutate(|d| {
                d.dc_options.insert(dc_option.id, dc_option);
            })
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, FileSessionError>> {
        Box::pin(async move {
            Ok(self
                .data
                .lock()
                .map_err(|_| FileSessionError::Poisoned)?
                .peer_infos
                .get(&peer)
                .cloned())
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            self.mutate(|d| {
                d.peer_infos
                    .entry(peer.id())
                    .or_insert_with(|| peer.clone())
                    .extend_info(&peer);
            })
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, FileSessionError>> {
        Box::pin(async move {
            Ok(self
                .data
                .lock()
                .map_err(|_| FileSessionError::Poisoned)?
                .updates_state
                .clone())
        })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), FileSessionError>> {
        Box::pin(async move {
            self.mutate(|d| match update {
                UpdateState::All(state) => d.updates_state = state,
                UpdateState::Primary { pts, date, seq } => {
                    d.updates_state.pts = pts;
                    d.updates_state.date = date;
                    d.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => d.updates_state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    d.updates_state.channels.retain(|c| c.id != id);
                    d.updates_state.channels.push(ChannelState { id, pts });
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sessao_persiste_e_reabre() {
        let dir = std::env::temp_dir().join(format!("tg-rust-test-{}", std::process::id()));
        let path = dir.join("session.json");
        {
            let session = FileSession::open(path.clone()).expect("abre");
            session.set_home_dc_id(4).await.expect("grava");
            assert_eq!(session.home_dc_id().expect("lê"), 4);
        }
        let reopened = FileSession::open(path.clone()).expect("reabre");
        assert_eq!(reopened.home_dc_id().expect("lê"), 4);
        assert!(reopened.dc_option(4).expect("dc").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

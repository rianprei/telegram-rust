//! Sinalização e protocolo de chamadas do Telegram em Rust puro.
//!
//! Duas frentes, sem TL/grammers e sem mídia (ICE/DTLS/SRTP/Opus são de
//! outra frente):
//!
//! - [`group`]: group call de áudio — envelope JSON que substitui o SDP
//!   no `phone.joinGroupCall`, parse da resposta (transport/candidates),
//!   participantes e estado/rejoin.
//! - [`p2p`]: chamada 1:1 V2 P2P — DH (`g_a`/`g_b`, fingerprint),
//!   derivação MTProto 2.0 de pacote + AES-CTR com o enquadramento
//!   de registros do tgcalls (custom/empty/ack), JSON de controle
//!   (`InitialSetup`/`Candidates`/`NegotiateChannels`/`MediaState`)
//!   e máquina de estados request/accept/confirm/discard.
//! - [`v3`]: sinalização V3 do Telegram Web (library 12/13): JSON
//!   gzip → pacote cru cifrado → SCTP próprio tunelado no
//!   `phone.sendSignalingData` (portas 5000, stream 0, PPID 53),
//!   com fast-path TGFP gated por custom parameter do servidor.
//! - [`screencast`]: captura de tela (X11 cru; Wayland
//!   wlr-screencopy e portal ScreenCast/PipeWire atrás de
//!   features) + conversão/escala p/ o encoder VP8 do callmedia.
//!   No fio, tela é um segundo conteúdo `video` do
//!   `NegotiateChannels` + `MediaState.screencastState`.
//! - [`signaling`]: tipos TL-agnósticos de pedidos/eventos; o core
//!   traduz de/para grammers. Anunciamos 13/12/9/8 (V3+V2); o
//!   servidor mescla e devolve a melhor versão comum.
//!
//! Referências de protocolo (ler/aprender, código próprio):
//! core.telegram.org/api/calls e /api/end-to-end/video-calls.

pub mod group;
pub mod p2p;
pub mod screencast;
pub mod signaling;
pub mod v3;

use std::fmt;

/// Erro único do crate (sem `unwrap`/`panic` em produção).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// JSON inválido ou fora do formato esperado.
    Json(String),
    /// Campo obrigatório ausente/inválido (nome do campo + motivo).
    InvalidField(&'static str, String),
    /// Modo que este crate não fala (ex.: RTMP/stream, conference E2E).
    UnsupportedMode(String),
    /// Transição de estado inválida na máquina de estados.
    InvalidTransition { state: String, event: &'static str },
    /// DH: parâmetro público/privado fora dos limites de segurança.
    Dh(String),
    /// Pacote cifrado rejeitado (msg_key, replay, tamanho).
    Crypto(String),
    /// RNG do SO falhou.
    Rng(String),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(m) => write!(f, "JSON inválido: {m}"),
            Self::InvalidField(field, m) => write!(f, "campo {field}: {m}"),
            Self::UnsupportedMode(m) => write!(f, "modo não suportado: {m}"),
            Self::InvalidTransition { state, event } => {
                write!(f, "transição inválida: {event} no estado {state}")
            }
            Self::Dh(m) => write!(f, "DH: {m}"),
            Self::Crypto(m) => write!(f, "cripto de pacote: {m}"),
            Self::Rng(m) => write!(f, "RNG do SO: {m}"),
        }
    }
}

impl std::error::Error for CallError {}

pub type Result<T> = std::result::Result<T, CallError>;

pub(crate) fn invalid(field: &'static str, msg: impl Into<String>) -> CallError {
    CallError::InvalidField(field, msg.into())
}

/// Bytes aleatórios do SO (getrandom, Rust puro).
pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|e| CallError::Rng(e.to_string()))?;
    Ok(buf)
}

/// SSRC aleatório não-zero (group call / mídia).
pub fn random_ssrc() -> Result<u32> {
    loop {
        let v = u32::from_le_bytes(random_bytes::<4>()?);
        if v != 0 {
            return Ok(v);
        }
    }
}

/// Credencial ICE (ufrag/pwd): alfabeto ICE, comprimento dado.
pub fn random_ice_credential(len: usize) -> Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for b in random_bytes::<32>()? {
            if out.len() >= len {
                break;
            }
            // 64 símbolos: b & 63 é uniforme, sem viés de módulo.
            out.push(ALPHABET[(b & 63) as usize] as char);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn ssrc_nunca_zero_e_credencial_ice() {
        for _ in 0..64 {
            assert_ne!(random_ssrc().unwrap(), 0);
        }
        let pwd = random_ice_credential(24).unwrap();
        assert_eq!(pwd.len(), 24);
        assert!(pwd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/'));
    }
}

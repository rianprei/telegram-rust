//! Reflector do Telegram (relay proprietário do tgcalls,
//! `ReflectorPort`) — não é RFC TURN.
//!
//! O que a documentação pública e implementações open source
//! (tgcalls LGPL, tdesktop GPL, libtgvoip domínio público) permitem
//! afirmar do fio:
//! - O servidor entrega endpoints `phoneConnection` (clássico, com
//!   `peer_tag` de 16 bytes) e/ou `phoneConnectionWebrtc` com
//!   `turn=true`. No tdesktop, o clássico vira um "TURN server" com
//!   username literal `"reflector"` e password = hex(peer_tag); é
//!   esse username que faz o tgcalls usar o `ReflectorPort` em vez
//!   de TURN de verdade.
//! - O candidate relay local é sintético:
//!   `reflector-<serverId>-<randomTag>.reflector` (hostname, porta =
//!   porta do servidor). `serverId` é o índice (1-based) do endpoint
//!   na lista; `randomTag` é um u32 decimal que identifica nosso
//!   lado no reflector. O peer sinaliza o candidate dele no mesmo
//!   formato; é do hostname que sai a tag de destino.
//! - Header de 24 bytes por datagrama. No envio (ReflectorPort::
//!   SendTo): `peer_tag[0..12] || ip(4) || targetTag(4) ||
//!   senderTag(4)` + payload, onde os últimos 4 bytes do nosso
//!   `peer_tag` são a nossa tag e o campo de IP vai
//!   zerado/resolvido pelo servidor. Na recepção o payload começa
//!   em `data + 16 + 4 + 4`, com a tag do remetente nos últimos 4
//!   bytes do header.
//!
//! Honestidade: o layout acima é reconstruído de fontes públicas,
//! não provado contra o servidor real (sem login nesta frente). O
//! TURN RFC 5766 de [`crate::turn`] cobre os endpoints Webrtc; este
//! módulo cobre o clássico e o candidate hostname que um peer
//! tgcalls sinaliza. Se o servidor real divergir num campo, o
//! ajuste é local a este arquivo.
//!
//! Integração com o str0m (que só conhece SocketAddr): cada lado do
//! reflector ganha um endereço sintético em TEST-NET-1
//! (192.0.2.0/24, RFC 5737 — nunca roteável) como candidate relay
//! local/remoto. O mux ([`crate::relay`]) intercepta transmits com
//! origem/destino sintético e embrulha/desembrulha aqui; nenhum
//! datagrama sintético chega ao fio.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::{MediaError, Result};

/// Tamanho do header do reflector no fio.
pub const REFLECTOR_HEADER_LEN: usize = 24;
/// Tamanho do `peer_tag` clássico.
pub const PEER_TAG_LEN: usize = 16;

/// Endpoint reflector clássico (`phoneConnection`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectorEndpoint {
    /// Índice 1-based na lista de endpoints (o `serverId` do
    /// hostname sintético).
    pub server_id: u8,
    pub server: SocketAddr,
    pub peer_tag: [u8; PEER_TAG_LEN],
    pub tcp: bool,
}

impl ReflectorEndpoint {
    pub fn new(server_id: u8, server: SocketAddr, peer_tag: &[u8], tcp: bool) -> Result<Self> {
        if peer_tag.len() != PEER_TAG_LEN {
            return Err(MediaError::Transport(format!(
                "reflector: peer_tag com {} bytes (esperado {PEER_TAG_LEN})",
                peer_tag.len()
            )));
        }
        let mut tag = [0u8; PEER_TAG_LEN];
        tag.copy_from_slice(peer_tag);
        Ok(Self {
            server_id,
            server,
            peer_tag: tag,
            tcp,
        })
    }

    /// Nossa tag (últimos 4 bytes do peer_tag, little-endian como no
    /// `uint32_t` do tgcalls em x86/ARM).
    pub fn local_tag(&self) -> u32 {
        u32::from_le_bytes([
            self.peer_tag[12],
            self.peer_tag[13],
            self.peer_tag[14],
            self.peer_tag[15],
        ])
    }

    /// Hostname sintético do nosso candidate relay.
    pub fn local_hostname(&self) -> String {
        reflector_hostname(self.server_id, self.local_tag())
    }

    /// Candidate SDP `typ relay` p/ sinalizar (forma hostname que o
    /// tgcalls espera), porta = porta do servidor.
    pub fn local_candidate_sdp(&self) -> String {
        let priority = (65535u32 << 8) | 255; // type pref relay=0
        format!(
            "candidate:4 1 udp {priority} {} {} typ relay",
            self.local_hostname(),
            self.server.port()
        )
    }

    /// Endereço sintético local p/ o ICE do str0m.
    pub fn local_synthetic_addr(&self) -> SocketAddr {
        synthetic_addr(self.server_id, self.local_tag(), self.server.port())
    }

    /// Embrulha um datagrama ICE/SRTP p/ o peer de tag `target_tag`:
    /// header de 24B + payload, p/ enviar ao servidor reflector.
    pub fn wrap(&self, target_tag: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(REFLECTOR_HEADER_LEN + payload.len());
        out.extend_from_slice(&self.peer_tag[..12]);
        // Campo de IP (4B): o servidor preenche com nosso IP ao
        // encaminhar; no envio vai zerado.
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&target_tag.to_le_bytes());
        out.extend_from_slice(&self.local_tag().to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Desembrulha um datagrama recebido do servidor: devolve
    /// (tag do remetente, payload). Valida o prefixo comum do
    /// peer_tag quando presente.
    pub fn unwrap<'a>(&self, data: &'a [u8]) -> Option<(u32, &'a [u8])> {
        if data.len() < REFLECTOR_HEADER_LEN {
            return None;
        }
        // Prefixo comum da chamada (12B) deve conferir; se o servidor
        // usar outra convenção, ainda aceitamos pelo tamanho/tag —
        // mas registramos a divergência recusando prefixo zerado
        // estranho só quando ele não é o nosso nem zeros.
        let prefix = &data[..12];
        if prefix != &self.peer_tag[..12] && prefix.iter().any(|b| *b != 0) {
            return None;
        }
        let sender_tag = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
        Some((sender_tag, &data[REFLECTOR_HEADER_LEN..]))
    }
}

/// Hostname sintético `reflector-<serverId>-<tag>.reflector`.
pub fn reflector_hostname(server_id: u8, tag: u32) -> String {
    format!("reflector-{server_id}-{tag}.reflector")
}

/// Parse do hostname sintético -> (serverId, tag).
pub fn parse_reflector_hostname(host: &str) -> Option<(u8, u32)> {
    let rest = host.strip_prefix("reflector-")?;
    let rest = rest.strip_suffix(".reflector")?;
    let (id, tag) = rest.split_once('-')?;
    Some((id.parse().ok()?, tag.parse().ok()?))
}

/// Candidate SDP remoto é do reflector? Devolve (serverId, tag,
/// porta) se o endereço for o hostname sintético.
pub fn parse_reflector_candidate(sdp: &str) -> Option<(u8, u32, u16)> {
    let raw = sdp.trim().strip_prefix("candidate:").unwrap_or(sdp.trim());
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() < 8 || parts[6] != "typ" || parts[7] != "relay" {
        return None;
    }
    let (server_id, tag) = parse_reflector_hostname(parts[4])?;
    let port: u16 = parts[5].parse().ok()?;
    Some((server_id, tag, port))
}

/// Endereço sintético TEST-NET-1 p/ um lado do reflector no ICE.
/// Determinístico por (serverId, tag) p/ os dois sentidos casarem.
pub fn synthetic_addr(server_id: u8, tag: u32, port: u16) -> SocketAddr {
    let host = (tag ^ (u32::from(server_id) << 24)) & 0x00ff_ffff;
    let ip = Ipv4Addr::new(
        192,
        0,
        2,
        // Último octeto nunca 0/255 p/ não parecer broadcast.
        ((host % 253) + 1) as u8,
    );
    // Porta sintética derivada da tag (a real vai no hostname/SDP);
    // mantém unicidade quando vários reflectors coexistem.
    let synthetic_port = if port != 0 {
        port
    } else {
        10_000 + (tag % 40_000) as u16
    };
    SocketAddr::new(IpAddr::V4(ip), synthetic_port)
}

/// O endereço é sintético do reflector (TEST-NET-1)?
pub fn is_synthetic_addr(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => ip.octets()[..3] == [192, 0, 2],
        IpAddr::V6(_) => false,
    }
}

/// Username que marca reflector disfarçado de TURN.
pub const REFLECTOR_USERNAME: &str = "reflector";

/// Decodifica o password hex do reflector disfarçado -> peer_tag.
pub fn peer_tag_from_hex_password(password: &str) -> Option<[u8; PEER_TAG_LEN]> {
    if password.len() != PEER_TAG_LEN * 2 {
        return None;
    }
    let mut out = [0u8; PEER_TAG_LEN];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(password.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn endpoint() -> ReflectorEndpoint {
        let mut tag = [0u8; 16];
        tag[..12].copy_from_slice(b"chamada12345");
        tag[12..].copy_from_slice(&4242u32.to_le_bytes());
        ReflectorEndpoint::new(1, "91.108.56.10:598".parse().unwrap(), &tag, false).unwrap()
    }

    #[test]
    fn hostname_e_candidate_roundtrip() {
        let ep = endpoint();
        assert_eq!(ep.local_tag(), 4242);
        assert_eq!(ep.local_hostname(), "reflector-1-4242.reflector");
        let sdp = ep.local_candidate_sdp();
        assert_eq!(parse_reflector_candidate(&sdp), Some((1, 4242, 598)));
        assert_eq!(
            parse_reflector_hostname("reflector-3-987654.reflector"),
            Some((3, 987654))
        );
        assert_eq!(parse_reflector_hostname("91.108.56.10"), None);
        assert_eq!(
            parse_reflector_candidate("candidate:1 1 udp 2130706431 192.168.0.10 54321 typ host"),
            None
        );
    }

    #[test]
    fn wrap_unwrap_header_24() {
        let alice = endpoint();
        // Bob: mesmo prefixo de chamada, tag dele nos últimos 4B.
        let mut bob_tag = alice.peer_tag;
        bob_tag[12..].copy_from_slice(&7777u32.to_le_bytes());
        let bob = ReflectorEndpoint::new(1, alice.server, &bob_tag, false).unwrap();

        // Alice -> reflector -> Bob: o servidor encaminha o header
        // como veio (tag de destino = Bob, remetente = Alice).
        let wire = alice.wrap(bob.local_tag(), b"pacote-ice");
        assert_eq!(wire.len(), REFLECTOR_HEADER_LEN + 10);
        let (sender, payload) = bob.unwrap(&wire).unwrap();
        assert_eq!(sender, alice.local_tag());
        assert_eq!(payload, b"pacote-ice");
        // Prefixo de outra chamada é recusado.
        let mut other = wire.clone();
        other[0] ^= 0xff;
        assert!(bob.unwrap(&other).is_none());
        assert!(bob.unwrap(&wire[..10]).is_none());
    }

    #[test]
    fn sintetico_e_hex_password() {
        let ep = endpoint();
        let addr = ep.local_synthetic_addr();
        assert!(is_synthetic_addr(addr));
        assert_eq!(addr, synthetic_addr(1, 4242, 598));
        assert!(!is_synthetic_addr("91.108.56.10:598".parse().unwrap()));
        let hex: String = ep.peer_tag.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(peer_tag_from_hex_password(&hex), Some(ep.peer_tag));
        assert_eq!(peer_tag_from_hex_password("zz"), None);
        assert!(ReflectorEndpoint::new(1, ep.server, &[1, 2, 3], false).is_err());
    }
}

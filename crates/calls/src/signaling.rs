//! Tipos de sinalização TL-agnósticos.
//!
//! O core traduz estes pedidos/eventos de/para os construtores TL do
//! grammers (`phone.requestCall`, `phone.joinGroupCall`, updates...).
//! Nada aqui conhece grammers.

use serde::{Deserialize, Serialize};

use crate::group::Participant;

/// Peer genérico (join_as, participante, chamado).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerRef {
    SelfPeer,
    User { id: i64, access_hash: i64 },
    Chat { id: i64 },
    Channel { id: i64, access_hash: i64 },
}

impl PeerRef {
    /// Chave estável p/ mapas de participantes.
    pub fn key(&self) -> String {
        match self {
            Self::SelfPeer => "self".to_string(),
            Self::User { id, .. } => format!("user:{id}"),
            Self::Chat { id } => format!("chat:{id}"),
            Self::Channel { id, .. } => format!("channel:{id}"),
        }
    }
}

/// `inputPhoneCall` (id + access_hash da chamada 1:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallRef {
    pub id: i64,
    pub access_hash: i64,
}

/// `inputGroupCall` (id + access_hash da group call).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCallRef {
    pub id: i64,
    pub access_hash: i64,
}

/// `phoneCallProtocol` da chamada 1:1 V2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallProtocol {
    pub udp_p2p: bool,
    pub udp_reflector: bool,
    pub min_layer: i32,
    pub max_layer: i32,
    pub library_versions: Vec<String>,
}

/// Versões de biblioteca que selecionam a sinalização V2 do tgcalls
/// (registros confiáveis sequenciados, sem compressão, direto no
/// `phone.sendSignalingData`): nativos atuais negociam `9.0.0`.
pub const LIBRARY_VERSIONS_V2: [&str; 2] = ["9.0.0", "8.0.0"];

/// Versão V2 preferida (a primeira anunciada).
pub const LIBRARY_VERSION_V2: &str = LIBRARY_VERSIONS_V2[0];

/// Versão legada do motor V2 antigo; ainda aceita ao ler o peer.
pub const LIBRARY_VERSION_V2_LEGACY: &str = "2.4.4";

/// Versões que selecionam a sinalização V3 (JSON gzipado dentro de
/// uma associação SCTP tunelada no `phone.sendSignalingData`, ver
/// [`crate::v3`]). É o que o Telegram Web (WebK/WebA) anuncia —
/// sem 12/13 na oferta ele recusa com
/// `CALL_PROTOCOL_COMPAT_LAYER_INVALID`.
pub const LIBRARY_VERSIONS_V3: [&str; 2] = ["13.0.0", "12.0.0"];

/// Tudo que falamos, na ordem de preferência (o servidor escolhe a
/// melhor versão comum aos dois lados e devolve só ela no
/// `phoneCallAccepted`/`phoneCall`): V3 p/ Web, V2 p/ nativos.
pub const LIBRARY_VERSIONS: [&str; 4] = ["13.0.0", "12.0.0", "9.0.0", "8.0.0"];

/// Enquadramento de sinalização que uma `library_version` seleciona
/// (mapa do tgcalls: 7=V1 cru, 8/9=V2 registros, 12/13=V3 gzip/SCTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignalingVersion {
    /// `7.0.0`: pacote cru `seq || JSON`, sem gzip, sem SCTP.
    V1,
    /// `8.0.0`/`9.0.0` (+ legado `2.4.4`): registros confiáveis.
    V2,
    /// `12.0.0`/`13.0.0`: gzip sobre SCTP (Telegram Web).
    V3,
    /// Versão que não conhecemos (ex.: 10/11 SDP, 14+ futuros).
    Unknown,
}

impl SignalingVersion {
    pub fn of_library_version(version: &str) -> Self {
        match version {
            "7.0.0" => Self::V1,
            "8.0.0" | "9.0.0" | LIBRARY_VERSION_V2_LEGACY => Self::V2,
            "12.0.0" | "13.0.0" => Self::V3,
            _ => Self::Unknown,
        }
    }
}

impl CallProtocol {
    /// Protocolo 1:1 completo: anuncia V3 (Web) e V2 (nativos),
    /// camadas 65..=92. `udp_reflector` ligado só p/ o servidor
    /// entregar endpoints STUN/TURN; a mídia é P2P via ICE.
    pub fn p2p() -> Self {
        Self {
            udp_p2p: true,
            udp_reflector: true,
            min_layer: 65,
            max_layer: 92,
            library_versions: LIBRARY_VERSIONS.iter().map(|v| v.to_string()).collect(),
        }
    }

    /// Protocolo 1:1 só V2 (camadas 65..=92), p/ forçar o
    /// enquadramento antigo.
    pub fn v2_p2p() -> Self {
        Self {
            udp_p2p: true,
            udp_reflector: true,
            min_layer: 65,
            max_layer: 92,
            library_versions: LIBRARY_VERSIONS_V2.iter().map(|v| v.to_string()).collect(),
        }
    }

    /// Versão negociada: a primeira da nossa lista que o outro lado
    /// também anunciou. O servidor já faz essa interseção e devolve
    /// um protocolo de uma versão só; isto cobre ler a oferta crua
    /// do peer (`phoneCallRequested`) antes do merge.
    pub fn negotiated_with(&self, peer: &CallProtocol) -> Option<String> {
        self.library_versions
            .iter()
            .find(|v| peer.library_versions.contains(v))
            .cloned()
    }

    /// Enquadramento da primeira versão anunciada (num protocolo já
    /// mesclado pelo servidor, é a versão negociada).
    pub fn signaling_version(&self) -> SignalingVersion {
        self.library_versions
            .first()
            .map(|v| SignalingVersion::of_library_version(v))
            .unwrap_or(SignalingVersion::Unknown)
    }

    fn supports(&self, wanted: SignalingVersion) -> bool {
        self.udp_p2p
            && self
                .library_versions
                .iter()
                .any(|v| SignalingVersion::of_library_version(v) == wanted)
    }

    /// O outro lado fala a sinalização V2 P2P? Aceita 8.x/9.x e o
    /// legado `2.4.4` (exato: `9.3.1` não é versão do tgcalls).
    pub fn supports_v2_p2p(&self) -> bool {
        self.supports(SignalingVersion::V2)
    }

    /// O outro lado fala V3 (gzip/SCTP, Telegram Web)?
    pub fn supports_v3_p2p(&self) -> bool {
        self.supports(SignalingVersion::V3)
    }

    /// Algum enquadramento que falamos (V2 ou V3)?
    pub fn supports_p2p(&self) -> bool {
        self.supports_v2_p2p() || self.supports_v3_p2p()
    }
}

/// Motivo de descarte (`phoneCallDiscardReason*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardReason {
    Missed,
    Disconnect,
    Hangup,
    Busy,
}

/// Endpoint de mídia devolvido no `phoneCall` confirmado
/// (`phoneConnection` / `phoneConnectionWebrtc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhoneConnection {
    /// Reflector UDP clássico (protocolo proprietário do tgcalls;
    /// transporte em `telegram-callmedia::reflector`).
    Reflector {
        id: i64,
        ip: String,
        ipv6: String,
        port: i32,
        peer_tag: Vec<u8>,
    },
    /// STUN/TURN p/ ICE do V2.
    Webrtc {
        id: i64,
        ip: String,
        ipv6: String,
        port: i32,
        username: String,
        password: String,
        turn: bool,
        stun: bool,
    },
}

impl PhoneConnection {
    pub fn id(&self) -> i64 {
        match self {
            Self::Reflector { id, .. } | Self::Webrtc { id, .. } => *id,
        }
    }

    /// Reflector disfarçado de TURN: `phoneConnectionWebrtc` com
    /// username literal `"reflector"` e password = hex(peer_tag)
    /// (é assim que o tdesktop converte o clássico p/ o tgcalls).
    /// Esses endpoints NÃO falam RFC 5766.
    pub fn is_reflector(&self) -> bool {
        match self {
            Self::Reflector { .. } => true,
            Self::Webrtc { username, turn, .. } => *turn && username == "reflector",
        }
    }

    /// `peer_tag` de 16 bytes (clássico ou hex do disfarçado).
    pub fn peer_tag(&self) -> Option<[u8; 16]> {
        match self {
            Self::Reflector { peer_tag, .. } => peer_tag.as_slice().try_into().ok(),
            Self::Webrtc {
                username, password, ..
            } if username == "reflector" => {
                if password.len() != 32 {
                    return None;
                }
                let mut out = [0u8; 16];
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(password.get(i * 2..i * 2 + 2)?, 16).ok()?;
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// Endereço `ip:port` (IPv4 preferido; IPv6 se só houver ele).
    pub fn socket_addr(&self) -> Option<std::net::SocketAddr> {
        let (ip, ipv6, port) = match self {
            Self::Reflector { ip, ipv6, port, .. } | Self::Webrtc { ip, ipv6, port, .. } => {
                (ip, ipv6, *port)
            }
        };
        let port = u16::try_from(port).ok()?;
        if let Ok(addr) = ip.parse::<std::net::IpAddr>() {
            return Some(std::net::SocketAddr::new(addr, port));
        }
        ipv6.parse::<std::net::IpAddr>()
            .ok()
            .map(|addr| std::net::SocketAddr::new(addr, port))
    }
}

/// Endpoints do `phoneCall` classificados p/ a mídia.
/// Debug redigido: TURN carrega username/password e reflector o
/// peer_tag — nunca aparecem em log.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClassifiedConnections {
    /// Servidores STUN (descoberta srflx).
    pub stun: Vec<std::net::SocketAddr>,
    /// Servidores TURN RFC 5766: (endereço, username, password).
    pub turn: Vec<(std::net::SocketAddr, String, String)>,
    /// Reflectors: (server_id 1-based na lista, endereço, peer_tag).
    /// O `server_id` é o índice que entra no hostname sintético
    /// `reflector-<id>-<tag>.reflector`.
    pub reflectors: Vec<(u8, std::net::SocketAddr, [u8; 16])>,
}

impl std::fmt::Debug for ClassifiedConnections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClassifiedConnections")
            .field("stun", &self.stun.len())
            .field("turn", &self.turn.len())
            .field("reflectors", &self.reflectors.len())
            .finish()
    }
}

/// Classifica os endpoints: reflector (clássico ou disfarçado) vai
/// p/ o protocolo proprietário; Webrtc `turn` restante é TURN de
/// verdade; `stun` é descoberta srflx. Endpoint sem endereço
/// parseável é pulado.
pub fn classify_connections(connections: &[PhoneConnection]) -> ClassifiedConnections {
    let mut out = ClassifiedConnections::default();
    for (index, conn) in connections.iter().enumerate() {
        let Some(addr) = conn.socket_addr() else {
            continue;
        };
        if conn.is_reflector() {
            if let Some(tag) = conn.peer_tag() {
                out.reflectors.push(((index + 1) as u8, addr, tag));
            }
            continue;
        }
        if let PhoneConnection::Webrtc {
            username,
            password,
            turn,
            stun,
            ..
        } = conn
        {
            if *turn {
                out.turn.push((addr, username.clone(), password.clone()));
            }
            if *stun {
                out.stun.push(addr);
            }
        }
    }
    out
}

/// Pedido que o core deve executar via MTProto.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum CallRequest {
    /// `messages.getDhConfig` (p, g p/ o DH 1:1).
    GetDhConfig,
    /// `phone.requestCall`.
    RequestCall {
        user: PeerRef,
        random_id: i32,
        g_a_hash: Vec<u8>,
        protocol: CallProtocol,
        video: bool,
    },
    /// `phone.acceptCall`.
    AcceptCall {
        call: CallRef,
        g_b: Vec<u8>,
        protocol: CallProtocol,
    },
    /// `phone.confirmCall`.
    ConfirmCall {
        call: CallRef,
        g_a: Vec<u8>,
        key_fingerprint: i64,
        protocol: CallProtocol,
    },
    /// `phone.discardCall`.
    DiscardCall {
        call: CallRef,
        duration_secs: i32,
        reason: DiscardReason,
        connection_id: i64,
    },
    /// `phone.sendSignalingData` (pacote já cifrado, ver `p2p`).
    SendSignalingData { call: CallRef, data: Vec<u8> },
    /// `phone.joinGroupCall` com o envelope JSON de `group`.
    JoinGroupCall {
        call: GroupCallRef,
        join_as: PeerRef,
        muted: bool,
        video_stopped: bool,
        invite_hash: Option<String>,
        params_json: String,
    },
    /// `phone.leaveGroupCall`.
    LeaveGroupCall { call: GroupCallRef, source: u32 },
    /// `phone.checkGroupCall` (fontes ainda reconhecidas?).
    CheckGroupCall {
        call: GroupCallRef,
        sources: Vec<u32>,
    },
    /// `phone.getGroupParticipants`.
    GetGroupParticipants {
        call: GroupCallRef,
        offset: String,
        limit: i32,
    },
    /// `phone.editGroupCallParticipant` (mute/volume de alguém).
    EditGroupParticipant {
        call: GroupCallRef,
        participant: PeerRef,
        muted: Option<bool>,
        volume: Option<i32>,
    },
}

/// Evento vindo de update/resposta MTProto, já traduzido pelo core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CallEvent {
    /// `phoneCallRequested` (chamada entrando; guardar `g_a_hash`).
    PhoneCallRequested {
        call: CallRef,
        admin_id: i64,
        participant_id: i64,
        g_a_hash: Vec<u8>,
        protocol: CallProtocol,
        video: bool,
    },
    /// `phoneCallWaiting` (resposta do requestCall; ainda tocando).
    PhoneCallWaiting { call: CallRef },
    /// `phoneCallAccepted` (o outro aceitou; vem `g_b`).
    PhoneCallAccepted {
        call: CallRef,
        g_b: Vec<u8>,
        protocol: CallProtocol,
    },
    /// `phoneCall` confirmado (p/ quem aceitou: vem `g_a` + fingerprint;
    /// p/ quem ligou: confirmação do confirmCall).
    PhoneCallConfirmed {
        call: CallRef,
        g_a_or_b: Vec<u8>,
        key_fingerprint: i64,
        protocol: CallProtocol,
        connections: Vec<PhoneConnection>,
        p2p_allowed: bool,
    },
    /// `phoneCallDiscarded`.
    PhoneCallDiscarded {
        call: CallRef,
        reason: Option<DiscardReason>,
        need_rating: bool,
        need_debug: bool,
    },
    /// `updatePhoneCallSignalingData` (pacote cifrado do peer).
    SignalingData { call: CallRef, data: Vec<u8> },
    /// `updateGroupCallConnection` (params JSON do servidor).
    GroupCallConnection { params_json: String },
    /// `updateGroupCallParticipants` / página de getGroupParticipants.
    GroupCallParticipants {
        participants: Vec<Participant>,
        next_offset: Option<String>,
    },
    /// `updateGroupCall` (contagem/estado mudou).
    GroupCallUpdated {
        call: GroupCallRef,
        participants_count: i32,
        schedule_date: Option<i32>,
    },
    /// Group call encerrada (`groupCallDiscarded`).
    GroupCallDiscarded { call: GroupCallRef },
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn protocolo_v2_anuncia_9_e_8_com_reflector() {
        let p = CallProtocol::v2_p2p();
        assert_eq!(p.library_versions, vec!["9.0.0", "8.0.0"]);
        assert!(p.udp_p2p && p.udp_reflector);
        assert_eq!((p.min_layer, p.max_layer), (65, 92));
        assert!(p.supports_v2_p2p());
    }

    #[test]
    fn supports_v2_aceita_8_9_e_legado_mas_nao_v3() {
        let proto = |versions: &[&str]| CallProtocol {
            udp_p2p: true,
            udp_reflector: true,
            min_layer: 65,
            max_layer: 92,
            library_versions: versions.iter().map(|v| v.to_string()).collect(),
        };
        assert!(proto(&["8.0.0"]).supports_v2_p2p());
        assert!(!proto(&["9.3.1"]).supports_v2_p2p());
        assert!(proto(&["2.4.4"]).supports_v2_p2p());
        assert!(proto(&["12.0.0", "8.0.0"]).supports_v2_p2p());
        // 12/13 sozinhos são V3 (gzip/SCTP, Telegram Web).
        assert!(!proto(&["12.0.0"]).supports_v2_p2p());
        assert!(proto(&["12.0.0"]).supports_v3_p2p());
        assert!(proto(&["13.0.0"]).supports_p2p());
        assert_eq!(proto(&["13.0.0"]).signaling_version(), SignalingVersion::V3);
        assert_eq!(
            CallProtocol::p2p().library_versions,
            vec!["13.0.0", "12.0.0", "9.0.0", "8.0.0"]
        );
        // Interseção na nossa ordem de preferência.
        assert_eq!(
            CallProtocol::p2p().negotiated_with(&proto(&["9.0.0", "13.0.0"])),
            Some("13.0.0".to_string())
        );
        assert_eq!(
            CallProtocol::p2p().negotiated_with(&proto(&["9.0.0"])),
            Some("9.0.0".to_string())
        );
        assert_eq!(
            CallProtocol::p2p().negotiated_with(&proto(&["7.0.0"])),
            None
        );
        assert!(!proto(&["2.4.3"]).supports_v2_p2p());
        assert!(!proto(&[]).supports_v2_p2p());
        // Sem udp_p2p não há V2 P2P, mesmo com versão certa.
        let mut no_p2p = proto(&["9.0.0"]);
        no_p2p.udp_p2p = false;
        assert!(!no_p2p.supports_v2_p2p());
    }

    #[test]
    fn classifica_reflector_turn_e_stun() {
        let mut tag = [0u8; 16];
        tag[..4].copy_from_slice(b"tag!");
        let hex: String = tag.iter().map(|b| format!("{b:02x}")).collect();
        let conns = vec![
            PhoneConnection::Reflector {
                id: 1,
                ip: "91.108.56.10".into(),
                ipv6: String::new(),
                port: 598,
                peer_tag: tag.to_vec(),
            },
            PhoneConnection::Webrtc {
                id: 2,
                ip: "91.108.56.11".into(),
                ipv6: String::new(),
                port: 3478,
                username: "reflector".into(),
                password: hex,
                turn: true,
                stun: false,
            },
            PhoneConnection::Webrtc {
                id: 3,
                ip: "91.108.56.12".into(),
                ipv6: String::new(),
                port: 3478,
                username: "user".into(),
                password: "pass".into(),
                turn: true,
                stun: true,
            },
        ];
        let classified = classify_connections(&conns);
        assert_eq!(classified.reflectors.len(), 2);
        assert_eq!(classified.reflectors[0].0, 1);
        assert_eq!(classified.reflectors[1].0, 2);
        assert_eq!(classified.reflectors[1].2, tag);
        assert_eq!(classified.turn.len(), 1);
        assert_eq!(classified.turn[0].1, "user");
        assert_eq!(classified.stun.len(), 1);
    }
}

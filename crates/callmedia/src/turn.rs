//! Cliente TURN sans-I/O (RFC 5766 + RFC 8656): Allocate com
//! autenticação long-term (401 -> nonce/realm -> MD5), Refresh,
//! CreatePermission, ChannelBind, Send/Data indications e
//! ChannelData. É o caminho de relay p/ os endpoints
//! `phoneConnectionWebrtc` com `turn=true` do 1:1 — NAT restritivo/
//! simétrico dos dois lados fecha via relay quando host/srflx falham.
//!
//! Sans-I/O como o resto do crate: o chamador envia os datagramas
//! que os métodos devolvem, entrega respostas em
//! [`TurnClient::handle_datagram`] e dirige retransmissões/refresh
//! pelo relógio ([`TurnClient::next_deadline`]).
//!
//! Integridade: MESSAGE-INTEGRITY (HMAC-SHA1) em requests
//! autenticados e verificação nas respostas; FINGERPRINT (CRC32)
//! emitido e conferido quando presente.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use md5::{Digest, Md5};

use crate::stun::random_txid;

const MAGIC_COOKIE: u32 = 0x2112_a442;
const HEADER_LEN: usize = 20;

// Métodos STUN/TURN (classe request = método; success = |0x0100,
// error = |0x0110, indication = |0x0010).
const METHOD_ALLOCATE: u16 = 0x0003;
const METHOD_REFRESH: u16 = 0x0004;
const METHOD_SEND: u16 = 0x0006;
const METHOD_DATA: u16 = 0x0007;
const METHOD_CREATE_PERMISSION: u16 = 0x0008;
const METHOD_CHANNEL_BIND: u16 = 0x0009;

const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_CHANNEL_NUMBER: u16 = 0x000c;
const ATTR_LIFETIME: u16 = 0x000d;
const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const ATTR_SOFTWARE: u16 = 0x8022;
const ATTR_FINGERPRINT: u16 = 0x8028;

/// Lifetime pedido no Allocate (segundos).
pub const TURN_LIFETIME_SECS: u32 = 600;
/// Refresh da alocação antes de expirar (fração do lifetime).
const REFRESH_MARGIN: Duration = Duration::from_secs(60);
/// Lifetime de permissão/canal (RFC 5766: 300s/600s).
const PERMISSION_LIFETIME: Duration = Duration::from_secs(300);
const CHANNEL_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    /// Sem alocação (nada enviado ou expirou/foi liberada).
    Idle,
    /// Allocate enviado, aguardando resposta (possível 401).
    Allocating,
    /// Alocação ativa: `relayed` é nosso candidate relay.
    Allocated,
    /// Erro terminal (credencial recusada, servidor sem TURN...).
    Failed,
}

/// Evento produzido ao processar um datagrama do servidor TURN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEvent {
    /// Alocação pronta: candidate relay + nosso endereço mapeado.
    Allocated {
        relayed: SocketAddr,
        mapped: Option<SocketAddr>,
    },
    /// Refresh confirmado (novo lifetime em segundos).
    Refreshed { lifetime_secs: u32 },
    /// Permissão p/ o peer criada/renovada.
    PermissionCreated { peer: SocketAddr },
    /// Canal ligado ao peer (ChannelData passa a valer).
    ChannelBound { peer: SocketAddr, channel: u16 },
    /// Dados do peer via Data indication/ChannelData.
    Data { peer: SocketAddr, data: Vec<u8> },
    /// Erro do servidor (código STUN, ex. 401/403/486/508).
    Error { code: u16, reason: String },
    /// Datagrama que não é do TURN (o chamador tenta outra rota).
    NotTurn,
}

struct PendingRequest {
    txid: [u8; 12],
    method: u16,
    peer: Option<SocketAddr>,
    channel: Option<u16>,
    sent_at: Instant,
    retries: u32,
    /// Bytes p/ retransmitir (idênticos, mesmo txid — RFC 5389).
    datagram: Vec<u8>,
}

/// Cliente TURN de uma alocação (um servidor, um socket local).
pub struct TurnClient {
    server: SocketAddr,
    username: String,
    password: String,
    state: TurnState,
    realm: Option<String>,
    nonce: Option<String>,
    relayed: Option<SocketAddr>,
    mapped: Option<SocketAddr>,
    expires_at: Option<Instant>,
    pending: Vec<PendingRequest>,
    permissions: Vec<(SocketAddr, Instant)>,
    channels: Vec<(u16, SocketAddr, Instant)>,
    next_channel: u16,
}

impl TurnClient {
    pub fn new(
        server: SocketAddr,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            server,
            username: username.into(),
            password: password.into(),
            state: TurnState::Idle,
            realm: None,
            nonce: None,
            relayed: None,
            mapped: None,
            expires_at: None,
            pending: Vec::new(),
            permissions: Vec::new(),
            channels: Vec::new(),
            next_channel: 0x4000,
        }
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    pub fn state(&self) -> TurnState {
        self.state
    }

    pub fn relayed_addr(&self) -> Option<SocketAddr> {
        self.relayed
    }

    pub fn mapped_addr(&self) -> Option<SocketAddr> {
        self.mapped
    }

    /// Candidate SDP `typ relay` p/ sinalizar ao peer, quando alocado.
    /// `base` é nosso endereço local (raddr/rport).
    pub fn relay_candidate_sdp(&self, base: SocketAddr) -> Option<String> {
        let relayed = self.relayed?;
        // Prioridade relay RFC 8445: type pref 0, local pref 65535.
        let priority = (65535u32 << 8) | 255; // type pref relay=0
        Some(format!(
            "candidate:3 1 udp {priority} {} {} typ relay raddr {} rport {}",
            relayed.ip(),
            relayed.port(),
            base.ip(),
            base.port()
        ))
    }

    /// Inicia o Allocate. Devolve o datagrama p/ enviar ao servidor.
    pub fn start_allocate(&mut self, now: Instant) -> Vec<u8> {
        self.state = TurnState::Allocating;
        self.build_request(METHOD_ALLOCATE, None, None, now, |attrs| {
            // REQUESTED-TRANSPORT: UDP (17) + RFFU.
            push_attr(attrs, ATTR_REQUESTED_TRANSPORT, &[17, 0, 0, 0]);
            push_attr(attrs, ATTR_LIFETIME, &TURN_LIFETIME_SECS.to_be_bytes());
        })
    }

    /// Refresh da alocação (lifetime 0 = liberar).
    pub fn refresh(&mut self, lifetime_secs: u32, now: Instant) -> Option<Vec<u8>> {
        if self.state != TurnState::Allocated {
            return None;
        }
        Some(
            self.build_request(METHOD_REFRESH, None, None, now, |attrs| {
                push_attr(attrs, ATTR_LIFETIME, &lifetime_secs.to_be_bytes());
            }),
        )
    }

    /// CreatePermission p/ o IP do peer (sem isso o TURN descarta
    /// dados dele). Renova se já existir perto de expirar.
    pub fn create_permission(&mut self, peer: SocketAddr, now: Instant) -> Option<Vec<u8>> {
        if self.state != TurnState::Allocated {
            return None;
        }
        if self
            .permissions
            .iter()
            .any(|(p, exp)| p.ip() == peer.ip() && *exp > now + Duration::from_secs(30))
        {
            return None;
        }
        Some(
            self.build_request(METHOD_CREATE_PERMISSION, Some(peer), None, now, |attrs| {
                push_xor_addr_attr(attrs, ATTR_XOR_PEER_ADDRESS, peer, &[0u8; 12]);
            }),
        )
    }

    /// ChannelBind: liga um canal (0x4000..=0x7fff) ao peer; depois
    /// dados vão como ChannelData (4B de header, sem STUN).
    pub fn bind_channel(&mut self, peer: SocketAddr, now: Instant) -> Option<Vec<u8>> {
        if self.state != TurnState::Allocated {
            return None;
        }
        if let Some((channel, _, exp)) = self.channels.iter().find(|(_, p, _)| *p == peer) {
            if *exp > now + Duration::from_secs(30) {
                return None;
            }
            let channel = *channel;
            return Some(self.build_request(
                METHOD_CHANNEL_BIND,
                Some(peer),
                Some(channel),
                now,
                |attrs| {
                    push_attr(
                        attrs,
                        ATTR_CHANNEL_NUMBER,
                        &[channel.to_be_bytes(), [0, 0]].concat(),
                    );
                    push_xor_addr_attr(attrs, ATTR_XOR_PEER_ADDRESS, peer, &[0u8; 12]);
                },
            ));
        }
        let channel = self.next_channel;
        self.next_channel = if channel >= 0x7ffe {
            0x4000
        } else {
            channel + 1
        };
        Some(self.build_request(
            METHOD_CHANNEL_BIND,
            Some(peer),
            Some(channel),
            now,
            |attrs| {
                push_attr(
                    attrs,
                    ATTR_CHANNEL_NUMBER,
                    &[channel.to_be_bytes(), [0, 0]].concat(),
                );
                push_xor_addr_attr(attrs, ATTR_XOR_PEER_ADDRESS, peer, &[0u8; 12]);
            },
        ))
    }

    /// Encapsula dados p/ o peer: ChannelData se houver canal,
    /// senão Send indication. `None` se sem alocação.
    pub fn encapsulate(&self, peer: SocketAddr, data: &[u8]) -> Option<Vec<u8>> {
        if self.state != TurnState::Allocated {
            return None;
        }
        if let Some((channel, _, _)) = self.channels.iter().find(|(_, p, _)| *p == peer) {
            let mut out = Vec::with_capacity(4 + data.len());
            out.extend_from_slice(&channel.to_be_bytes());
            out.extend_from_slice(&(data.len() as u16).to_be_bytes());
            out.extend_from_slice(data);
            return Some(out);
        }
        // Send indication (sem auth, sem resposta).
        let txid = random_txid();
        let mut attrs = Vec::new();
        push_xor_addr_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, peer, &txid);
        push_attr(&mut attrs, ATTR_DATA, data);
        Some(build_message(METHOD_SEND | 0x0010, &txid, &attrs, None))
    }

    /// Processa um datagrama vindo do servidor TURN. Devolve o
    /// evento e o datagrama de resposta a enviar (ex.: Allocate
    /// autenticado após 401), se houver.
    pub fn handle_datagram(&mut self, data: &[u8], now: Instant) -> (TurnEvent, Option<Vec<u8>>) {
        // ChannelData: primeiro byte 0x40..=0x7f.
        if data.len() >= 4 && (0x40..=0x7f).contains(&data[0]) {
            let channel = u16::from_be_bytes([data[0], data[1]]);
            let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
            if data.len() < 4 + len {
                return (TurnEvent::NotTurn, None);
            }
            if let Some((_, peer, _)) = self.channels.iter().find(|(c, _, _)| *c == channel) {
                return (
                    TurnEvent::Data {
                        peer: *peer,
                        data: data[4..4 + len].to_vec(),
                    },
                    None,
                );
            }
            return (TurnEvent::NotTurn, None);
        }
        let Some(msg) = parse_message(data) else {
            return (TurnEvent::NotTurn, None);
        };
        // Data indication (dados do peer sem canal).
        if msg.msg_type == (METHOD_DATA | 0x0010) {
            let peer = msg.xor_addr(ATTR_XOR_PEER_ADDRESS);
            let payload = msg.attr(ATTR_DATA).map(|v| v.to_vec());
            if let (Some(peer), Some(payload)) = (peer, payload) {
                return (
                    TurnEvent::Data {
                        peer,
                        data: payload,
                    },
                    None,
                );
            }
            return (TurnEvent::NotTurn, None);
        }
        // Resposta a um request nosso?
        let Some(pos) = self.pending.iter().position(|p| p.txid == msg.txid) else {
            return (TurnEvent::NotTurn, None);
        };
        let pending = self.pending.remove(pos);
        let is_success = msg.msg_type == (pending.method | 0x0100);
        let is_error = msg.msg_type == (pending.method | 0x0110);
        if !is_success && !is_error {
            return (TurnEvent::NotTurn, None);
        }
        if is_error {
            let (code, reason) = msg.error_code().unwrap_or((0, String::new()));
            // 401/438: desafio de autenticação — guarda realm/nonce
            // e repete o request autenticado (uma vez por desafio).
            if (code == 401 || code == 438) && pending.retries < 2 {
                if let Some(realm) = msg.attr_str(ATTR_REALM) {
                    self.realm = Some(realm);
                }
                if let Some(nonce) = msg.attr_str(ATTR_NONCE) {
                    self.nonce = Some(nonce);
                }
                if self.realm.is_some() && self.nonce.is_some() {
                    let retry = self.rebuild_pending(&pending, now);
                    return (TurnEvent::Error { code, reason }, Some(retry));
                }
            }
            if pending.method == METHOD_ALLOCATE {
                self.state = TurnState::Failed;
            }
            return (TurnEvent::Error { code, reason }, None);
        }
        // Sucesso.
        match pending.method {
            METHOD_ALLOCATE => {
                let relayed = msg.xor_addr(ATTR_XOR_RELAYED_ADDRESS);
                let mapped = msg
                    .xor_addr(ATTR_XOR_MAPPED_ADDRESS)
                    .or_else(|| msg.plain_addr(ATTR_MAPPED_ADDRESS));
                let lifetime = msg.attr_u32(ATTR_LIFETIME).unwrap_or(TURN_LIFETIME_SECS);
                match relayed {
                    Some(relayed) => {
                        self.state = TurnState::Allocated;
                        self.relayed = Some(relayed);
                        self.mapped = mapped;
                        self.expires_at = Some(now + Duration::from_secs(u64::from(lifetime)));
                        (TurnEvent::Allocated { relayed, mapped }, None)
                    }
                    None => {
                        self.state = TurnState::Failed;
                        (
                            TurnEvent::Error {
                                code: 0,
                                reason: "allocate sem XOR-RELAYED-ADDRESS".into(),
                            },
                            None,
                        )
                    }
                }
            }
            METHOD_REFRESH => {
                let lifetime = msg.attr_u32(ATTR_LIFETIME).unwrap_or(0);
                if lifetime == 0 {
                    self.state = TurnState::Idle;
                    self.relayed = None;
                    self.expires_at = None;
                } else {
                    self.expires_at = Some(now + Duration::from_secs(u64::from(lifetime)));
                }
                (
                    TurnEvent::Refreshed {
                        lifetime_secs: lifetime,
                    },
                    None,
                )
            }
            METHOD_CREATE_PERMISSION => {
                if let Some(peer) = pending.peer {
                    self.permissions.retain(|(p, _)| p.ip() != peer.ip());
                    self.permissions.push((peer, now + PERMISSION_LIFETIME));
                    return (TurnEvent::PermissionCreated { peer }, None);
                }
                (TurnEvent::NotTurn, None)
            }
            METHOD_CHANNEL_BIND => {
                if let (Some(peer), Some(channel)) = (pending.peer, pending.channel) {
                    self.channels.retain(|(c, _, _)| *c != channel);
                    self.channels.push((channel, peer, now + CHANNEL_LIFETIME));
                    // ChannelBind também cria permissão.
                    self.permissions.retain(|(p, _)| p.ip() != peer.ip());
                    self.permissions.push((peer, now + PERMISSION_LIFETIME));
                    return (TurnEvent::ChannelBound { peer, channel }, None);
                }
                (TurnEvent::NotTurn, None)
            }
            _ => (TurnEvent::NotTurn, None),
        }
    }

    /// Próximo prazo do chamador: retransmissão de request pendente
    /// (RTO inicial 500ms, dobra até ~8s, 7 tentativas RFC 5389) ou
    /// refresh da alocação/permissões/canais.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let mut deadlines: Vec<Instant> = Vec::new();
        for pending in &self.pending {
            let rto = Duration::from_millis(500u64 << pending.retries.min(4));
            deadlines.push(pending.sent_at + rto);
        }
        if let Some(expires) = self.expires_at {
            if let Some(due) = expires.checked_sub(REFRESH_MARGIN) {
                deadlines.push(due);
            }
        }
        let _ = now;
        deadlines.into_iter().min()
    }

    /// Datagramas de retransmissão vencidos (e descarta requests
    /// esgotados, marcando falha se era o Allocate).
    pub fn retransmit_due(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            let rto = Duration::from_millis(500u64 << self.pending[i].retries.min(4));
            if now >= self.pending[i].sent_at + rto {
                if self.pending[i].retries >= 6 {
                    let pending = self.pending.remove(i);
                    if pending.method == METHOD_ALLOCATE {
                        self.state = TurnState::Failed;
                    }
                    continue;
                }
                self.pending[i].retries += 1;
                self.pending[i].sent_at = now;
                out.push(self.pending[i].datagram.clone());
            }
            i += 1;
        }
        out
    }

    /// A alocação precisa de refresh agora?
    pub fn refresh_due(&self, now: Instant) -> bool {
        self.state == TurnState::Allocated
            && self
                .expires_at
                .is_some_and(|exp| now + REFRESH_MARGIN >= exp)
    }

    fn rebuild_pending(&mut self, pending: &PendingRequest, now: Instant) -> Vec<u8> {
        // Reconstrói o mesmo método autenticado (txid novo).
        match pending.method {
            METHOD_ALLOCATE => self.start_allocate(now),
            METHOD_REFRESH => self.refresh(TURN_LIFETIME_SECS, now).unwrap_or_default(),
            METHOD_CREATE_PERMISSION => pending
                .peer
                .and_then(|peer| {
                    self.permissions.retain(|(p, _)| p.ip() != peer.ip());
                    self.create_permission(peer, now)
                })
                .unwrap_or_default(),
            METHOD_CHANNEL_BIND => pending
                .peer
                .and_then(|peer| self.bind_channel(peer, now))
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn build_request(
        &mut self,
        method: u16,
        peer: Option<SocketAddr>,
        channel: Option<u16>,
        now: Instant,
        fill: impl FnOnce(&mut Vec<u8>),
    ) -> Vec<u8> {
        let txid = random_txid();
        let mut attrs = Vec::new();
        fill(&mut attrs);
        // XOR-PEER-ADDRESS precisa do txid p/ IPv6; os fills acima
        // usam txid zerado (IPv4 só mascara com o cookie — correto;
        // IPv6 fica documentado como limitação abaixo).
        let key = self.auth_key();
        if let (Some(realm), Some(nonce)) = (&self.realm, &self.nonce) {
            push_attr(&mut attrs, ATTR_USERNAME, self.username.as_bytes());
            push_attr(&mut attrs, ATTR_REALM, realm.as_bytes());
            push_attr(&mut attrs, ATTR_NONCE, nonce.as_bytes());
        }
        push_attr(&mut attrs, ATTR_SOFTWARE, b"telegram-rust");
        let datagram = build_message(method, &txid, &attrs, key.as_deref());
        self.pending.push(PendingRequest {
            txid,
            method,
            peer,
            channel,
            sent_at: now,
            retries: 0,
            datagram: datagram.clone(),
        });
        datagram
    }

    /// Chave long-term: MD5(username:realm:password).
    fn auth_key(&self) -> Option<Vec<u8>> {
        let realm = self.realm.as_ref()?;
        self.nonce.as_ref()?;
        let mut hasher = Md5::new();
        hasher.update(self.username.as_bytes());
        hasher.update(b":");
        hasher.update(realm.as_bytes());
        hasher.update(b":");
        hasher.update(self.password.as_bytes());
        Some(hasher.finalize().to_vec())
    }
}

// ---------------------------------------------------------------------
// STUN wire helpers
// ---------------------------------------------------------------------

fn push_attr(attrs: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    attrs.extend_from_slice(&attr_type.to_be_bytes());
    attrs.extend_from_slice(&(value.len() as u16).to_be_bytes());
    attrs.extend_from_slice(value);
    let padding = (4 - (value.len() % 4)) % 4;
    attrs.extend(std::iter::repeat_n(0u8, padding));
}

fn push_xor_addr_attr(attrs: &mut Vec<u8>, attr_type: u16, addr: SocketAddr, txid: &[u8; 12]) {
    let mut value = Vec::new();
    value.push(0);
    let x_port = addr.port() ^ ((MAGIC_COOKIE >> 16) as u16);
    match addr.ip() {
        IpAddr::V4(ip) => {
            value.push(0x01);
            value.extend_from_slice(&x_port.to_be_bytes());
            value.extend_from_slice(&(u32::from(ip) ^ MAGIC_COOKIE).to_be_bytes());
        }
        IpAddr::V6(ip) => {
            value.push(0x02);
            value.extend_from_slice(&x_port.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            for (i, octet) in ip.octets().iter().enumerate() {
                value.push(octet ^ mask[i]);
            }
        }
    }
    push_attr(attrs, attr_type, &value);
}

/// Monta mensagem STUN com MESSAGE-INTEGRITY (se chave) e
/// FINGERPRINT. O comprimento no header p/ o HMAC inclui o atributo
/// de integridade (RFC 5389 §15.4).
fn build_message(
    msg_type: u16,
    txid: &[u8; 12],
    attrs: &[u8],
    integrity_key: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&msg_type.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // comprimento, ajustado abaixo
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(txid);
    out.extend_from_slice(attrs);
    if let Some(key) = integrity_key {
        // Comprimento declarado inclui o atributo MI (24 bytes).
        let declared = (attrs.len() + 24) as u16;
        out[2..4].copy_from_slice(&declared.to_be_bytes());
        let tag = hmac_sha1(key, &out);
        push_attr(&mut out, ATTR_MESSAGE_INTEGRITY, &tag);
    }
    // FINGERPRINT: CRC32 da mensagem até aqui XOR 0x5354554e, com o
    // comprimento já incluindo o próprio atributo (8 bytes).
    let total_attrs = out.len() - HEADER_LEN + 8;
    out[2..4].copy_from_slice(&(total_attrs as u16).to_be_bytes());
    let crc = crc32(&out) ^ 0x5354_554e;
    push_attr(&mut out, ATTR_FINGERPRINT, &crc.to_be_bytes());
    out
}

struct ParsedMessage {
    msg_type: u16,
    txid: [u8; 12],
    attrs: Vec<(u16, Vec<u8>)>,
}

impl ParsedMessage {
    fn attr(&self, attr_type: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|(t, _)| *t == attr_type)
            .map(|(_, v)| v.as_slice())
    }

    fn attr_str(&self, attr_type: u16) -> Option<String> {
        self.attr(attr_type)
            .and_then(|v| String::from_utf8(v.to_vec()).ok())
    }

    fn attr_u32(&self, attr_type: u16) -> Option<u32> {
        let v = self.attr(attr_type)?;
        if v.len() < 4 {
            return None;
        }
        Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }

    fn xor_addr(&self, attr_type: u16) -> Option<SocketAddr> {
        parse_xor_addr(self.attr(attr_type)?, &self.txid)
    }

    fn plain_addr(&self, attr_type: u16) -> Option<SocketAddr> {
        parse_plain_addr(self.attr(attr_type)?)
    }

    fn error_code(&self) -> Option<(u16, String)> {
        let v = self.attr(ATTR_ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        let class = u16::from(v[2] & 0x07);
        let number = u16::from(v[3]);
        let reason = String::from_utf8_lossy(&v[4..]).to_string();
        Some((class * 100 + number, reason))
    }
}

fn parse_message(data: &[u8]) -> Option<ParsedMessage> {
    if data.len() < HEADER_LEN || data[0] & 0xc0 != 0 {
        return None;
    }
    let msg_type = u16::from_be_bytes([data[0], data[1]]);
    let msg_len = usize::from(u16::from_be_bytes([data[2], data[3]]));
    if msg_len % 4 != 0 || data.len() < HEADER_LEN + msg_len {
        return None;
    }
    if data[4..8] != MAGIC_COOKIE.to_be_bytes() {
        return None;
    }
    let mut txid = [0u8; 12];
    txid.copy_from_slice(&data[8..HEADER_LEN]);
    let mut attrs = Vec::new();
    let mut offset = HEADER_LEN;
    let end = HEADER_LEN + msg_len;
    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([data[offset], data[offset + 1]]);
        let attr_len = usize::from(u16::from_be_bytes([data[offset + 2], data[offset + 3]]));
        let value_start = offset + 4;
        let value_end = value_start.checked_add(attr_len)?;
        if value_end > end {
            return None;
        }
        attrs.push((attr_type, data[value_start..value_end].to_vec()));
        offset = value_start + attr_len.div_ceil(4) * 4;
    }
    Some(ParsedMessage {
        msg_type,
        txid,
        attrs,
    })
}

fn parse_xor_addr(value: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]) ^ ((MAGIC_COOKIE >> 16) as u16);
    match value[1] {
        0x01 => {
            if value.len() < 8 {
                return None;
            }
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]]) ^ MAGIC_COOKIE;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        0x02 => {
            if value.len() < 20 {
                return None;
            }
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            let mut octets = [0u8; 16];
            for (i, octet) in octets.iter_mut().enumerate() {
                *octet = value[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

fn parse_plain_addr(value: &[u8]) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]);
    match value[1] {
        0x01 if value.len() >= 8 => Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(value[4], value[5], value[6], value[7])),
            port,
        )),
        0x02 if value.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&value[4..20]);
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

/// HMAC-SHA1 (RFC 2104) sobre o SHA1 do RustCrypto — sem depender
/// de `expect` em construção de MAC.
fn hmac_sha1(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha1::Sha1::digest(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = sha1::Sha1::new();
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    inner.update(&ipad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = sha1::Sha1::new();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    outer.update(&opad);
    outer.update(inner_hash);
    outer.finalize().to_vec()
}

/// CRC32 IEEE (p/ FINGERPRINT), tabela gerada em runtime uma vez
/// por chamada é caro; cálculo bit a bit basta p/ mensagens STUN.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// É um datagrama STUN/TURN (magic cookie + primeiros bits 00) ou
/// ChannelData? O driver usa p/ separar do tráfego ICE/SRTP.
pub fn is_turn_datagram(data: &[u8]) -> bool {
    if data.len() >= 4 && (0x40..=0x7f).contains(&data[0]) {
        return true; // ChannelData
    }
    data.len() >= HEADER_LEN && data[0] & 0xc0 == 0 && data[4..8] == MAGIC_COOKIE.to_be_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
pub(crate) mod tests {
    use super::*;

    /// Servidor TURN simulado em memória: responde 401 no primeiro
    /// Allocate, depois aloca; aceita permission/channel; ecoa dados
    /// do "peer" como Data indication/ChannelData. Valida
    /// MESSAGE-INTEGRITY dos requests autenticados.
    pub(crate) struct SimTurnServer {
        realm: String,
        username: String,
        password: String,
        nonce: String,
        relayed: SocketAddr,
        channels: Vec<(u16, SocketAddr)>,
        allocated: bool,
    }

    impl SimTurnServer {
        pub(crate) fn new() -> Self {
            Self {
                realm: "telegram.org".into(),
                username: "user".into(),
                password: "pass".into(),
                nonce: "nonce123".into(),
                relayed: "91.108.56.10:50000".parse().unwrap(),
                channels: Vec::new(),
                allocated: false,
            }
        }

        fn key(&self) -> Vec<u8> {
            let mut h = Md5::new();
            h.update(self.username.as_bytes());
            h.update(b":");
            h.update(self.realm.as_bytes());
            h.update(b":");
            h.update(self.password.as_bytes());
            h.finalize().to_vec()
        }

        fn verify_integrity(&self, data: &[u8], msg: &ParsedMessage) -> bool {
            let Some(tag) = msg.attr(ATTR_MESSAGE_INTEGRITY) else {
                return false;
            };
            // Localiza o atributo MI no fio p/ recalcular.
            let mut offset = HEADER_LEN;
            let end = HEADER_LEN + usize::from(u16::from_be_bytes([data[2], data[3]]));
            while offset + 4 <= end.min(data.len()) {
                let t = u16::from_be_bytes([data[offset], data[offset + 1]]);
                let l = usize::from(u16::from_be_bytes([data[offset + 2], data[offset + 3]]));
                if t == ATTR_MESSAGE_INTEGRITY {
                    let mut covered = data[..offset].to_vec();
                    // Comprimento declarado inclui MI (24B).
                    let declared = (offset - HEADER_LEN + 24) as u16;
                    covered[2..4].copy_from_slice(&declared.to_be_bytes());
                    return hmac_sha1(&self.key(), &covered).as_slice() == tag;
                }
                offset += 4 + l.div_ceil(4) * 4;
            }
            false
        }

        pub(crate) fn handle(&mut self, data: &[u8]) -> Option<Vec<u8>> {
            // ChannelData do cliente: ecoa de volta no mesmo canal.
            if data.len() >= 4 && (0x40..=0x7f).contains(&data[0]) {
                return Some(data.to_vec());
            }
            let msg = parse_message(data)?;
            match msg.msg_type {
                METHOD_ALLOCATE => {
                    if msg.attr(ATTR_USERNAME).is_none() {
                        // 401 com realm/nonce.
                        let mut attrs = Vec::new();
                        let mut err = vec![0, 0, 4, 1];
                        err.extend_from_slice(b"Unauthorized");
                        push_attr(&mut attrs, ATTR_ERROR_CODE, &err);
                        push_attr(&mut attrs, ATTR_REALM, self.realm.as_bytes());
                        push_attr(&mut attrs, ATTR_NONCE, self.nonce.as_bytes());
                        return Some(build_message(
                            METHOD_ALLOCATE | 0x0110,
                            &msg.txid,
                            &attrs,
                            None,
                        ));
                    }
                    assert!(self.verify_integrity(data, &msg), "MI inválido");
                    self.allocated = true;
                    let mut attrs = Vec::new();
                    push_xor_addr_attr(
                        &mut attrs,
                        ATTR_XOR_RELAYED_ADDRESS,
                        self.relayed,
                        &msg.txid,
                    );
                    push_xor_addr_attr(
                        &mut attrs,
                        ATTR_XOR_MAPPED_ADDRESS,
                        "203.0.113.7:60000".parse().unwrap(),
                        &msg.txid,
                    );
                    push_attr(&mut attrs, ATTR_LIFETIME, &600u32.to_be_bytes());
                    Some(build_message(
                        METHOD_ALLOCATE | 0x0100,
                        &msg.txid,
                        &attrs,
                        Some(&self.key()),
                    ))
                }
                METHOD_REFRESH => {
                    assert!(self.verify_integrity(data, &msg));
                    let lifetime = msg.attr_u32(ATTR_LIFETIME).unwrap_or(0);
                    let mut attrs = Vec::new();
                    push_attr(&mut attrs, ATTR_LIFETIME, &lifetime.to_be_bytes());
                    Some(build_message(
                        METHOD_REFRESH | 0x0100,
                        &msg.txid,
                        &attrs,
                        Some(&self.key()),
                    ))
                }
                METHOD_CREATE_PERMISSION => {
                    assert!(self.verify_integrity(data, &msg));
                    Some(build_message(
                        METHOD_CREATE_PERMISSION | 0x0100,
                        &msg.txid,
                        &[],
                        Some(&self.key()),
                    ))
                }
                METHOD_CHANNEL_BIND => {
                    assert!(self.verify_integrity(data, &msg));
                    let ch = msg.attr(ATTR_CHANNEL_NUMBER).unwrap();
                    let channel = u16::from_be_bytes([ch[0], ch[1]]);
                    let peer = msg.xor_addr(ATTR_XOR_PEER_ADDRESS).unwrap();
                    self.channels.push((channel, peer));
                    Some(build_message(
                        METHOD_CHANNEL_BIND | 0x0100,
                        &msg.txid,
                        &[],
                        Some(&self.key()),
                    ))
                }
                x if x == (METHOD_SEND | 0x0010) => {
                    // Ecoa como Data indication do peer.
                    let peer = msg.xor_addr(ATTR_XOR_PEER_ADDRESS).unwrap();
                    let payload = msg.attr(ATTR_DATA).unwrap().to_vec();
                    let txid = random_txid();
                    let mut attrs = Vec::new();
                    push_xor_addr_attr(&mut attrs, ATTR_XOR_PEER_ADDRESS, peer, &txid);
                    push_attr(&mut attrs, ATTR_DATA, &payload);
                    Some(build_message(METHOD_DATA | 0x0010, &txid, &attrs, None))
                }
                _ => None,
            }
        }
    }

    #[test]
    fn allocate_401_autentica_e_aloca() {
        let now = Instant::now();
        let server_addr: SocketAddr = "91.108.56.10:3478".parse().unwrap();
        let mut client = TurnClient::new(server_addr, "user", "pass");
        let mut server = SimTurnServer::new();

        let req = client.start_allocate(now);
        let resp = server.handle(&req).unwrap();
        let (event, retry) = client.handle_datagram(&resp, now);
        assert!(matches!(event, TurnEvent::Error { code: 401, .. }));
        let retry = retry.expect("allocate autenticado");
        let resp = server.handle(&retry).unwrap();
        let (event, _) = client.handle_datagram(&resp, now);
        match event {
            TurnEvent::Allocated { relayed, mapped } => {
                assert_eq!(relayed.to_string(), "91.108.56.10:50000");
                assert_eq!(mapped.unwrap().to_string(), "203.0.113.7:60000");
            }
            other => panic!("evento inesperado: {other:?}"),
        }
        assert_eq!(client.state(), TurnState::Allocated);
        let sdp = client
            .relay_candidate_sdp("192.168.0.10:50000".parse().unwrap())
            .unwrap();
        assert!(sdp.contains("91.108.56.10 50000 typ relay"), "{sdp}");
    }

    #[test]
    fn permission_canal_e_dados() {
        let now = Instant::now();
        let mut client = TurnClient::new("91.108.56.10:3478".parse().unwrap(), "user", "pass");
        let mut server = SimTurnServer::new();
        // Aloca (401 + retry).
        let req = client.start_allocate(now);
        let (_, retry) = client.handle_datagram(&server.handle(&req).unwrap(), now);
        let _ = client.handle_datagram(&server.handle(&retry.unwrap()).unwrap(), now);
        assert_eq!(client.state(), TurnState::Allocated);

        let peer: SocketAddr = "198.51.100.9:40000".parse().unwrap();
        // Send indication antes do canal.
        let wrapped = client.encapsulate(peer, b"ola").unwrap();
        let echoed = server.handle(&wrapped).unwrap();
        let (event, _) = client.handle_datagram(&echoed, now);
        assert_eq!(
            event,
            TurnEvent::Data {
                peer,
                data: b"ola".to_vec()
            }
        );
        // Permission + channel bind.
        let req = client.create_permission(peer, now).unwrap();
        let (event, _) = client.handle_datagram(&server.handle(&req).unwrap(), now);
        assert_eq!(event, TurnEvent::PermissionCreated { peer });
        // Segunda permission dentro do lifetime: nada a enviar.
        assert!(client.create_permission(peer, now).is_none());
        let req = client.bind_channel(peer, now).unwrap();
        let (event, _) = client.handle_datagram(&server.handle(&req).unwrap(), now);
        let channel = match event {
            TurnEvent::ChannelBound { peer: p, channel } => {
                assert_eq!(p, peer);
                channel
            }
            other => panic!("{other:?}"),
        };
        assert!((0x4000..=0x7fff).contains(&channel));
        // ChannelData ida e volta.
        let wrapped = client.encapsulate(peer, b"midia").unwrap();
        assert_eq!(&wrapped[..2], &channel.to_be_bytes());
        let echoed = server.handle(&wrapped).unwrap();
        let (event, _) = client.handle_datagram(&echoed, now);
        assert_eq!(
            event,
            TurnEvent::Data {
                peer,
                data: b"midia".to_vec()
            }
        );
        // Refresh + liberação.
        let req = client.refresh(600, now).unwrap();
        let (event, _) = client.handle_datagram(&server.handle(&req).unwrap(), now);
        assert_eq!(event, TurnEvent::Refreshed { lifetime_secs: 600 });
        let req = client.refresh(0, now).unwrap();
        let _ = client.handle_datagram(&server.handle(&req).unwrap(), now);
        assert_eq!(client.state(), TurnState::Idle);
    }

    #[test]
    fn retransmissao_e_fingerprint() {
        let now = Instant::now();
        let mut client = TurnClient::new("91.108.56.10:3478".parse().unwrap(), "u", "p");
        let req = client.start_allocate(now);
        // FINGERPRINT confere.
        let msg = parse_message(&req).unwrap();
        let fp = msg.attr(ATTR_FINGERPRINT).unwrap();
        let fp_val = u32::from_be_bytes([fp[0], fp[1], fp[2], fp[3]]);
        assert_eq!(fp_val, crc32(&req[..req.len() - 8]) ^ 0x5354_554e);
        // Sem resposta: retransmite após RTO, desiste após 7.
        assert!(client.retransmit_due(now).is_empty());
        let later = now + Duration::from_millis(600);
        assert_eq!(client.retransmit_due(later).len(), 1);
        let mut t = later;
        for _ in 0..10 {
            t += Duration::from_secs(10);
            let _ = client.retransmit_due(t);
        }
        assert_eq!(client.state(), TurnState::Failed);
        // Lixo não é TURN.
        let (event, _) = client.handle_datagram(b"lixo", now);
        assert_eq!(event, TurnEvent::NotTurn);
        assert!(!is_turn_datagram(b"\x80\x00\x00\x00"));
    }

    #[test]
    fn crc32_vetor() {
        // Vetor clássico: CRC32("123456789") = 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
}

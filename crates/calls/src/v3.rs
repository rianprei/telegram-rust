//! Sinalização V3 (Telegram Web, `library_versions` 12/13):
//! JSON de controle gzipado, cifrado como pacote cru
//! (`seq_be || gzip(JSON)` sob msg_key/AES-CTR, igual ao
//! `encryptRawPacket` do tgcalls) e carregado como mensagem
//! binária ordenada (stream 0, PPID 53) de uma associação SCTP
//! (RFC 9260, portas 5000/5000) tunelada no
//! `phone.sendSignalingData` — não é o datachannel WebRTC da
//! mídia, é SCTP sobre o canal de sinalização MTProto.
//!
//! Sans-I/O: quem manda/recebe os pacotes SCTP (bytes opacos p/ o
//! MTProto) e dirige o relógio (`now_ms` monotônico) é o chamador
//! (core). Retransmissão INIT/COOKIE/DATA sai por [`V3Signaling::tick`].
//!
//! Referências (fatos de protocolo, código próprio): tgcalls
//! `InstanceV2Impl`/`SignalingSctpConnection` (LGPL, só leitura),
//! RFC 9260 (SCTP), RFC 8831/8832 (PPID binário), RFC 1952 (gzip),
//! core.telegram.org/api/calls.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};

use sha2::{Digest as _, Sha256};

use crate::p2p::{aes_ctr_xor, derive_packet_keys, CallKey, ControlMessage};
use crate::{CallError, Result};

// ------------------------------------------------------------------ gzip

/// Teto do JSON descomprimido (o tgcalls usa 2 MiB: zip-bomb bound).
pub const MAX_SIGNALING_JSON: usize = 2 * 1024 * 1024;
/// Teto de uma mensagem SCTP (max_message_size do tgcalls).
pub const MAX_MESSAGE_SIZE: usize = 262_144;

/// Magic gzip (`1f 8b`) ou zlib (`78 9c`), como o `isGzip` do tgcalls.
pub fn is_gzip(data: &[u8]) -> bool {
    data.len() >= 2
        && ((data[0] == 0x1f && data[1] == 0x8b) || (data[0] == 0x78 && data[1] == 0x9c))
}

/// gzip (RFC 1952) em compressão máxima, mtime 0 (determinístico).
pub fn gzip_data(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(data)
        .map_err(|e| CallError::Json(format!("gzip: {e}")))?;
    encoder
        .finish()
        .map_err(|e| CallError::Json(format!("gzip: {e}")))
}

/// Descomprime gzip ou zlib com teto de saída.
pub fn gunzip_data(data: &[u8], size_limit: usize) -> Result<Vec<u8>> {
    if !is_gzip(data) {
        return Err(CallError::Json("não é gzip/zlib".to_string()));
    }
    let mut out = Vec::new();
    let read_result = if data[0] == 0x1f {
        flate2::read::GzDecoder::new(data)
            .take(size_limit as u64 + 1)
            .read_to_end(&mut out)
    } else {
        flate2::read::ZlibDecoder::new(data)
            .take(size_limit as u64 + 1)
            .read_to_end(&mut out)
    };
    read_result.map_err(|e| CallError::Json(format!("gunzip: {e}")))?;
    if out.len() > size_limit {
        return Err(CallError::Json(format!(
            "JSON descomprimido acima de {size_limit} bytes"
        )));
    }
    Ok(out)
}

// ------------------------------------------------------- pacote cru (V1/V3)

/// Cripto do pacote cru de sinalização: corpo =
/// `seq_be(u32, a partir de 1, sem bits de flag) || payload`,
/// pacote = `msg_key || AES-CTR(corpo)` com `x` de sinalização
/// (128 nossa direção / 136 inversa p/ quem ligou). Anti-replay
/// por janela de 64 contadores, igual ao V2.
pub struct RawPacketCrypto {
    key: [u8; 256],
    outgoing_call: bool,
    send_counter: u32,
    max_received: u32,
    received: std::collections::BTreeSet<u32>,
}

impl std::fmt::Debug for RawPacketCrypto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RawPacketCrypto {{ send_counter: {} }}",
            self.send_counter
        )
    }
}

impl Drop for RawPacketCrypto {
    fn drop(&mut self) {
        self.key.fill(0);
    }
}

impl RawPacketCrypto {
    pub fn new(key: &CallKey, outgoing_call: bool) -> Self {
        Self {
            key: key.0,
            outgoing_call,
            send_counter: 0,
            max_received: 0,
            received: std::collections::BTreeSet::new(),
        }
    }

    fn x(&self, encrypting: bool) -> usize {
        // Sinalização: base 128; +8 na direção de quem atendeu.
        if self.outgoing_call == encrypting {
            128
        } else {
            136
        }
    }

    pub fn seal(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        if self.send_counter == u32::MAX {
            return Err(CallError::Crypto(
                "contador de seq esgotado: chamada deve ser abortada".to_string(),
            ));
        }
        self.send_counter += 1;
        let mut body = Vec::with_capacity(4 + payload.len());
        body.extend_from_slice(&self.send_counter.to_be_bytes());
        body.extend_from_slice(payload);
        let (msg_key, aes_key, aes_iv) = derive_packet_keys(&self.key, self.x(true), &body)?;
        let mut encrypted = body;
        aes_ctr_xor(&aes_key, &aes_iv, &mut encrypted);
        let mut packet = Vec::with_capacity(16 + encrypted.len());
        packet.extend_from_slice(&msg_key);
        packet.extend_from_slice(&encrypted);
        Ok(packet)
    }

    pub fn open(&mut self, packet: &[u8]) -> Result<Vec<u8>> {
        // msg_key(16) + seq(4) + pelo menos 1 byte de payload; teto
        // de 128 KiB do EncryptedConnection do tgcalls.
        if packet.len() < 21 || packet.len() > 128 * 1024 {
            return Err(CallError::Crypto(format!(
                "pacote cru com {} bytes",
                packet.len()
            )));
        }
        let (msg_key, encrypted) = packet.split_at(16);
        let x = self.x(false);
        let mut hasher = Sha256::new();
        hasher.update(msg_key);
        hasher.update(&self.key[x..x + 36]);
        let sha256_a = hasher.finalize();
        let mut hasher = Sha256::new();
        hasher.update(&self.key[40 + x..40 + x + 36]);
        hasher.update(msg_key);
        let sha256_b = hasher.finalize();
        let mut aes_key = [0u8; 32];
        aes_key[0..8].copy_from_slice(&sha256_a[0..8]);
        aes_key[8..24].copy_from_slice(&sha256_b[8..24]);
        aes_key[24..32].copy_from_slice(&sha256_a[24..32]);
        let mut aes_iv = [0u8; 16];
        aes_iv[0..4].copy_from_slice(&sha256_b[0..4]);
        aes_iv[4..12].copy_from_slice(&sha256_a[8..16]);
        aes_iv[12..16].copy_from_slice(&sha256_b[24..28]);
        let mut body = encrypted.to_vec();
        aes_ctr_xor(&aes_key, &aes_iv, &mut body);
        let (expected, _, _) = derive_packet_keys(&self.key, x, &body)?;
        if expected.as_slice() != msg_key {
            return Err(CallError::Crypto("msg_key não confere".to_string()));
        }
        let counter = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        if counter == 0 {
            return Err(CallError::Crypto("contador de seq zero".to_string()));
        }
        if self.max_received >= 64 && counter <= self.max_received - 64 {
            return Err(CallError::Crypto(format!(
                "contador {counter} fora da janela"
            )));
        }
        if self.received.contains(&counter) {
            return Err(CallError::Crypto(format!(
                "contador {counter} repetido (replay)"
            )));
        }
        self.received.insert(counter);
        if counter > self.max_received {
            self.max_received = counter;
            let floor = self.max_received.saturating_sub(64);
            self.received.retain(|c| *c > floor);
        }
        Ok(body[4..].to_vec())
    }
}

// ------------------------------------------------------------------- SCTP

/// Porta SCTP dos dois lados (o tgcalls fixa 5000/5000).
pub const SCTP_PORT: u16 = 5000;
/// Stream das mensagens de sinalização.
pub const SCTP_STREAM: u16 = 0;
/// PPID de mensagem binária WebRTC (RFC 8832).
pub const SCTP_PPID_BINARY: u32 = 53;
/// Teto de um pacote SCTP nosso (dcsctp usa MTU ~1191; o canal
/// MTProto não tem MTU de IP, mas o peer espera pacotes desse porte).
pub const SCTP_MAX_PACKET: usize = 1200;
const MAX_DATA_PAYLOAD: usize = SCTP_MAX_PACKET - 12 - 16;
const ADVERTISED_RWND: u32 = 1024 * 1024;
const OUTBOUND_STREAMS: u16 = 1024;
const INBOUND_STREAMS: u16 = 1024;

/// Timers/opções da associação (defaults do tgcalls; o servidor pode
/// sobrescrever via `phoneCall.custom_parameters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SctpOptions {
    pub t1_init_ms: u64,
    pub t1_cookie_ms: u64,
    pub max_backoff_ms: u64,
    pub rto_initial_ms: u64,
    /// Mandar mensagem antes da associação subir (vai no pacote do
    /// COOKIE-ECHO / fila): sempre fazemos fila; o flag só é lido.
    pub send_before_connected: bool,
    /// Fast-path do servidor (`network_sctp_fast_path`): envelope
    /// TGFP ao lado do SCTP até a associação subir, dedup por posição.
    pub fast_path: bool,
}

impl Default for SctpOptions {
    fn default() -> Self {
        Self {
            t1_init_ms: 400,
            t1_cookie_ms: 400,
            max_backoff_ms: 750,
            rto_initial_ms: 500,
            send_before_connected: false,
            fast_path: false,
        }
    }
}

impl SctpOptions {
    /// Lê `network_sctp_t1_init_ms` / `_t1_cookie_ms` /
    /// `_max_backoff_ms` (1..=60000, fora disso mantém default),
    /// `network_sctp_send_before_connected` e
    /// `network_sctp_fast_path` do DataJSON de custom_parameters.
    pub fn from_custom_parameters(json: Option<&str>) -> Self {
        let mut options = Self::default();
        let Some(json) = json else { return options };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
            return options;
        };
        let timer = |name: &str, slot: &mut u64| {
            if let Some(v) = value.get(name).and_then(serde_json::Value::as_i64) {
                if (1..=60_000).contains(&v) {
                    *slot = v as u64;
                }
            }
        };
        timer("network_sctp_t1_init_ms", &mut options.t1_init_ms);
        timer("network_sctp_t1_cookie_ms", &mut options.t1_cookie_ms);
        timer("network_sctp_max_backoff_ms", &mut options.max_backoff_ms);
        if let Some(v) = value
            .get("network_sctp_send_before_connected")
            .and_then(serde_json::Value::as_bool)
        {
            options.send_before_connected = v;
        }
        if let Some(v) = value
            .get("network_sctp_fast_path")
            .and_then(serde_json::Value::as_bool)
        {
            options.fast_path = v;
        }
        options
    }
}

/// CRC32c (Castagnoli, RFC 9260 §6.8) — tabela gerada em const.
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82f6_3b78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc = CRC32C_TABLE[((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

const CHUNK_DATA: u8 = 0;
const CHUNK_INIT: u8 = 1;
const CHUNK_INIT_ACK: u8 = 2;
const CHUNK_SACK: u8 = 3;
const CHUNK_HEARTBEAT: u8 = 4;
const CHUNK_HEARTBEAT_ACK: u8 = 5;
const CHUNK_ABORT: u8 = 6;
const CHUNK_SHUTDOWN: u8 = 7;
const CHUNK_SHUTDOWN_ACK: u8 = 8;
const CHUNK_ERROR: u8 = 9;
const CHUNK_COOKIE_ECHO: u8 = 10;
const CHUNK_COOKIE_ACK: u8 = 11;
const CHUNK_SHUTDOWN_COMPLETE: u8 = 14;

fn pad4(len: usize) -> usize {
    (4 - (len % 4)) % 4
}

/// Um chunk SCTP já quebrado (valor sem o padding).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Chunk {
    kind: u8,
    flags: u8,
    value: Vec<u8>,
}

fn encode_chunk(out: &mut Vec<u8>, kind: u8, flags: u8, value: &[u8]) {
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&((value.len() + 4) as u16).to_be_bytes());
    out.extend_from_slice(value);
    out.resize(out.len() + pad4(value.len() + 4), 0);
}

/// Pacote SCTP: header comum (portas, vtag, CRC32c little-endian
/// com o campo zerado no cálculo) + chunks com padding de 4.
fn encode_packet(vtag: u32, chunks: &[Chunk]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(SCTP_MAX_PACKET);
    packet.extend_from_slice(&SCTP_PORT.to_be_bytes());
    packet.extend_from_slice(&SCTP_PORT.to_be_bytes());
    packet.extend_from_slice(&vtag.to_be_bytes());
    packet.extend_from_slice(&[0, 0, 0, 0]);
    for chunk in chunks {
        encode_chunk(&mut packet, chunk.kind, chunk.flags, &chunk.value);
    }
    let crc = crc32c(&packet);
    packet[8..12].copy_from_slice(&crc.to_le_bytes());
    packet
}

fn decode_packet(packet: &[u8]) -> Result<(u32, Vec<Chunk>)> {
    if packet.len() < 12 + 4 {
        return Err(CallError::Crypto("pacote SCTP curto demais".to_string()));
    }
    let src = u16::from_be_bytes([packet[0], packet[1]]);
    let dst = u16::from_be_bytes([packet[2], packet[3]]);
    if src != SCTP_PORT || dst != SCTP_PORT {
        return Err(CallError::Crypto(format!(
            "portas SCTP {src}/{dst} (esperado 5000/5000)"
        )));
    }
    let vtag = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let stored = u32::from_le_bytes([packet[8], packet[9], packet[10], packet[11]]);
    let mut zeroed = packet.to_vec();
    zeroed[8..12].fill(0);
    if crc32c(&zeroed) != stored {
        return Err(CallError::Crypto("CRC32c SCTP não confere".to_string()));
    }
    let mut chunks = Vec::new();
    let mut pos = 12;
    while pos < packet.len() {
        if pos + 4 > packet.len() {
            return Err(CallError::Crypto("chunk SCTP truncado".to_string()));
        }
        let kind = packet[pos];
        let flags = packet[pos + 1];
        let len = usize::from(u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]));
        if len < 4 || pos + len > packet.len() {
            return Err(CallError::Crypto(
                "comprimento de chunk SCTP inválido".into(),
            ));
        }
        chunks.push(Chunk {
            kind,
            flags,
            value: packet[pos + 4..pos + len].to_vec(),
        });
        pos += len + pad4(len);
    }
    Ok((vtag, chunks))
}

fn be_u16(data: &[u8], pos: usize) -> Option<u16> {
    data.get(pos..pos + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn be_u32(data: &[u8], pos: usize) -> Option<u32> {
    data.get(pos..pos + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parâmetros INIT/INIT-ACK (tag, rwnd, OS/MIS, TSN inicial) e o
/// cookie, se INIT-ACK.
struct InitParams {
    tag: u32,
    rwnd: u32,
    initial_tsn: u32,
    cookie: Option<Vec<u8>>,
}

fn parse_init(value: &[u8]) -> Result<InitParams> {
    let tag = be_u32(value, 0).ok_or_else(|| CallError::Crypto("INIT truncado".into()))?;
    let rwnd = be_u32(value, 4).ok_or_else(|| CallError::Crypto("INIT truncado".into()))?;
    let initial_tsn = be_u32(value, 12).ok_or_else(|| CallError::Crypto("INIT truncado".into()))?;
    if tag == 0 {
        return Err(CallError::Crypto("INIT com initiate tag zero".into()));
    }
    let mut cookie = None;
    let mut pos = 16;
    while pos + 4 <= value.len() {
        let kind = be_u16(value, pos).unwrap_or(0);
        let len = usize::from(be_u16(value, pos + 2).unwrap_or(0));
        if len < 4 || pos + len > value.len() {
            break;
        }
        if kind == 7 {
            cookie = Some(value[pos + 4..pos + len].to_vec());
        }
        pos += len + pad4(len);
    }
    Ok(InitParams {
        tag,
        rwnd,
        initial_tsn,
        cookie,
    })
}

fn init_value(tag: u32, initial_tsn: u32, cookie: Option<&[u8]>) -> Vec<u8> {
    let mut value = Vec::with_capacity(16 + cookie.map_or(0, |c| c.len() + 4));
    value.extend_from_slice(&tag.to_be_bytes());
    value.extend_from_slice(&ADVERTISED_RWND.to_be_bytes());
    value.extend_from_slice(&OUTBOUND_STREAMS.to_be_bytes());
    value.extend_from_slice(&INBOUND_STREAMS.to_be_bytes());
    value.extend_from_slice(&initial_tsn.to_be_bytes());
    if let Some(cookie) = cookie {
        value.extend_from_slice(&7u16.to_be_bytes());
        value.extend_from_slice(&((cookie.len() + 4) as u16).to_be_bytes());
        value.extend_from_slice(cookie);
        value.resize(value.len() + pad4(cookie.len() + 4), 0);
    }
    value
}

/// TSN com wrap (comparação serial RFC 1982).
fn tsn_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SctpState {
    Closed,
    CookieWait,
    CookieEchoed,
    Established,
    ShutdownSent,
    Failed,
}

impl SctpState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::CookieWait => "cookie_wait",
            Self::CookieEchoed => "cookie_echoed",
            Self::Established => "established",
            Self::ShutdownSent => "shutdown_sent",
            Self::Failed => "failed",
        }
    }
}

/// Saída de um `receive`: pacotes p/ mandar de volta e mensagens
/// completas entregues em ordem.
#[derive(Debug, Default)]
pub struct SctpOutput {
    pub packets: Vec<Vec<u8>>,
    pub messages: Vec<Vec<u8>>,
}

struct SentChunk {
    ssn: u16,
    flags: u8,
    data: Vec<u8>,
    last_sent_ms: u64,
    retransmits: u32,
}

struct RecvChunk {
    flags: u8,
    data: Vec<u8>,
}

/// Associação SCTP mínima p/ sinalização: um stream ordenado
/// confiável, fragmentação/reassembly, SACK com gap blocks,
/// retransmissão por RTO + fast retransmit (3 SACKs duplicados),
/// heartbeat. Sem multihoming, sem PR-SCTP, sem I-DATA (não
/// anunciamos extensões, então o dcsctp do peer usa DATA comum).
pub struct SctpAssociation {
    initiator: bool,
    options: SctpOptions,
    state: SctpState,
    local_tag: u32,
    local_initial_tsn: u32,
    peer_tag: Option<u32>,
    peer_rwnd: u32,
    next_tsn: u32,
    next_ssn: u16,
    cookie_to_echo: Option<Vec<u8>>,
    cookie_secret: [u8; 32],
    send_queue: VecDeque<Vec<u8>>,
    unacked: BTreeMap<u32, SentChunk>,
    /// Próximo TSN esperado do peer (cumulativo = este - 1).
    recv_next_tsn: Option<u32>,
    recv_buffer: BTreeMap<u32, RecvChunk>,
    recv_partial: Vec<u8>,
    dup_tsns: Vec<u32>,
    last_init_ms: u64,
    init_attempts: u32,
    init_backoff_ms: u64,
    last_cookie_ms: u64,
    cookie_attempts: u32,
    cookie_backoff_ms: u64,
    rto_ms: u64,
    last_sack_cum: Option<u32>,
    dup_sack_count: u32,
    last_activity_ms: u64,
}

impl std::fmt::Debug for SctpAssociation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SctpAssociation {{ state: {}, initiator: {} }}",
            self.state.name(),
            self.initiator
        )
    }
}

impl SctpAssociation {
    pub fn new(initiator: bool, options: SctpOptions) -> Result<Self> {
        let tag = loop {
            let v = u32::from_be_bytes(crate::random_bytes::<4>()?);
            if v != 0 {
                break v;
            }
        };
        let tsn = u32::from_be_bytes(crate::random_bytes::<4>()?);
        let secret = crate::random_bytes::<32>()?;
        Ok(Self::with_params(initiator, options, tag, tsn, secret))
    }

    /// Parâmetros fixos (testes/simulação determinística).
    pub fn with_params(
        initiator: bool,
        options: SctpOptions,
        local_tag: u32,
        local_initial_tsn: u32,
        cookie_secret: [u8; 32],
    ) -> Self {
        Self {
            initiator,
            options,
            state: SctpState::Closed,
            local_tag: if local_tag == 0 { 1 } else { local_tag },
            local_initial_tsn,
            peer_tag: None,
            peer_rwnd: ADVERTISED_RWND,
            next_tsn: local_initial_tsn,
            next_ssn: 0,
            cookie_to_echo: None,
            cookie_secret,
            send_queue: VecDeque::new(),
            unacked: BTreeMap::new(),
            recv_next_tsn: None,
            recv_buffer: BTreeMap::new(),
            recv_partial: Vec::new(),
            dup_tsns: Vec::new(),
            last_init_ms: 0,
            init_attempts: 0,
            init_backoff_ms: options.t1_init_ms,
            last_cookie_ms: 0,
            cookie_attempts: 0,
            cookie_backoff_ms: options.t1_cookie_ms,
            rto_ms: options.rto_initial_ms,
            last_sack_cum: None,
            dup_sack_count: 0,
            last_activity_ms: 0,
        }
    }

    pub fn state(&self) -> SctpState {
        self.state
    }

    pub fn is_established(&self) -> bool {
        self.state == SctpState::Established
    }

    /// Quem ligou inicia (INIT); quem atendeu espera o INIT.
    /// Se o peer também iniciar (simultaneous open), respondemos
    /// INIT-ACK e seguimos o nosso handshake em paralelo.
    pub fn start(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        self.last_activity_ms = now_ms;
        if self.initiator && self.state == SctpState::Closed {
            self.state = SctpState::CookieWait;
            self.init_attempts = 1;
            self.last_init_ms = now_ms;
            return vec![self.init_packet()];
        }
        Vec::new()
    }

    fn init_packet(&self) -> Vec<u8> {
        encode_packet(
            0,
            &[Chunk {
                kind: CHUNK_INIT,
                flags: 0,
                value: init_value(self.local_tag, self.local_initial_tsn, None),
            }],
        )
    }

    fn make_cookie(&self, peer: &InitParams) -> Vec<u8> {
        let mut body = Vec::with_capacity(24);
        body.extend_from_slice(b"TGR1");
        body.extend_from_slice(&peer.tag.to_be_bytes());
        body.extend_from_slice(&peer.initial_tsn.to_be_bytes());
        body.extend_from_slice(&self.local_tag.to_be_bytes());
        body.extend_from_slice(&self.local_initial_tsn.to_be_bytes());
        body.extend_from_slice(&peer.rwnd.to_be_bytes());
        let mut hasher = Sha256::new();
        hasher.update(self.cookie_secret);
        hasher.update(&body);
        let mac = hasher.finalize();
        body.extend_from_slice(&mac[..16]);
        body
    }

    fn check_cookie(&self, cookie: &[u8]) -> Option<InitParams> {
        if cookie.len() != 40 || &cookie[0..4] != b"TGR1" {
            return None;
        }
        let mut hasher = Sha256::new();
        hasher.update(self.cookie_secret);
        hasher.update(&cookie[..24]);
        let mac = hasher.finalize();
        if mac[..16] != cookie[24..40] {
            return None;
        }
        let local_tag = be_u32(cookie, 12)?;
        if local_tag != self.local_tag {
            return None;
        }
        Some(InitParams {
            tag: be_u32(cookie, 4)?,
            initial_tsn: be_u32(cookie, 8)?,
            rwnd: be_u32(cookie, 20)?,
            cookie: None,
        })
    }

    fn adopt_peer(&mut self, peer: &InitParams) {
        self.peer_tag = Some(peer.tag);
        self.peer_rwnd = peer.rwnd;
        if self.recv_next_tsn.is_none() {
            self.recv_next_tsn = Some(peer.initial_tsn);
        }
    }

    /// Enfileira uma mensagem (stream 0, ordenada, binária) e
    /// devolve os pacotes que já podem sair. Antes da associação
    /// subir, fica na fila (sai com o COOKIE-ECHO/ao estabelecer).
    pub fn send_message(&mut self, data: &[u8], now_ms: u64) -> Result<Vec<Vec<u8>>> {
        if data.len() > MAX_MESSAGE_SIZE {
            return Err(CallError::Crypto(format!(
                "mensagem SCTP de {} bytes acima de {MAX_MESSAGE_SIZE}",
                data.len()
            )));
        }
        if self.state == SctpState::Failed {
            return Err(CallError::Crypto("associação SCTP falhou".into()));
        }
        self.send_queue.push_back(data.to_vec());
        Ok(self.flush(now_ms))
    }

    fn in_flight_bytes(&self) -> usize {
        self.unacked.values().map(|c| c.data.len() + 16).sum()
    }

    fn data_chunk(&mut self, tsn: u32, ssn: u16, flags: u8, data: &[u8], now_ms: u64) -> Chunk {
        self.unacked.insert(
            tsn,
            SentChunk {
                ssn,
                flags,
                data: data.to_vec(),
                last_sent_ms: now_ms,
                retransmits: 0,
            },
        );
        let mut value = Vec::with_capacity(12 + data.len());
        value.extend_from_slice(&tsn.to_be_bytes());
        value.extend_from_slice(&SCTP_STREAM.to_be_bytes());
        value.extend_from_slice(&ssn.to_be_bytes());
        value.extend_from_slice(&SCTP_PPID_BINARY.to_be_bytes());
        value.extend_from_slice(data);
        Chunk {
            kind: CHUNK_DATA,
            flags,
            value,
        }
    }

    /// Fragmenta a fila em pacotes, respeitando rwnd do peer.
    fn flush(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        if self.state != SctpState::Established {
            return packets;
        }
        let Some(peer_tag) = self.peer_tag else {
            return packets;
        };
        while let Some(message) = self.send_queue.front().cloned() {
            let fragments: Vec<&[u8]> = if message.is_empty() {
                vec![&[][..]]
            } else {
                message.chunks(MAX_DATA_PAYLOAD).collect()
            };
            let needed: usize = fragments.iter().map(|f| f.len() + 16).sum();
            if self.in_flight_bytes() > 0
                && self.in_flight_bytes() + needed > (self.peer_rwnd as usize).max(needed)
            {
                break;
            }
            self.send_queue.pop_front();
            let ssn = self.next_ssn;
            self.next_ssn = self.next_ssn.wrapping_add(1);
            let mut chunks: Vec<Chunk> = Vec::new();
            let mut size = 12usize;
            for (i, fragment) in fragments.iter().enumerate() {
                let mut flags = 0u8;
                if i == 0 {
                    flags |= 0x02; // B
                }
                if i + 1 == fragments.len() {
                    flags |= 0x04; // E
                }
                let tsn = self.next_tsn;
                self.next_tsn = self.next_tsn.wrapping_add(1);
                let chunk = self.data_chunk(tsn, ssn, flags, fragment, now_ms);
                let chunk_size = 4 + chunk.value.len() + pad4(4 + chunk.value.len());
                if size + chunk_size > SCTP_MAX_PACKET && !chunks.is_empty() {
                    packets.push(encode_packet(peer_tag, &chunks));
                    chunks = Vec::new();
                    size = 12;
                }
                size += chunk_size;
                chunks.push(chunk);
            }
            if !chunks.is_empty() {
                packets.push(encode_packet(peer_tag, &chunks));
            }
        }
        packets
    }

    fn sack_chunk(&mut self) -> Option<Chunk> {
        let next = self.recv_next_tsn?;
        let cum = next.wrapping_sub(1);
        let buffered: usize = self.recv_buffer.values().map(|c| c.data.len()).sum();
        let rwnd = ADVERTISED_RWND.saturating_sub(buffered as u32);
        // Gap blocks: intervalos contíguos bufferizados acima do cum.
        let mut gaps: Vec<(u16, u16)> = Vec::new();
        for tsn in self.recv_buffer.keys() {
            let offset = tsn.wrapping_sub(cum);
            if offset == 0 || offset > u32::from(u16::MAX) {
                continue;
            }
            let offset = offset as u16;
            match gaps.last_mut() {
                Some((_, end)) if *end + 1 == offset => *end = offset,
                _ => gaps.push((offset, offset)),
            }
        }
        let dups: Vec<u32> = std::mem::take(&mut self.dup_tsns);
        let mut value = Vec::with_capacity(12 + gaps.len() * 4 + dups.len() * 4);
        value.extend_from_slice(&cum.to_be_bytes());
        value.extend_from_slice(&rwnd.to_be_bytes());
        value.extend_from_slice(&(gaps.len() as u16).to_be_bytes());
        value.extend_from_slice(&(dups.len() as u16).to_be_bytes());
        for (start, end) in gaps {
            value.extend_from_slice(&start.to_be_bytes());
            value.extend_from_slice(&end.to_be_bytes());
        }
        for dup in dups {
            value.extend_from_slice(&dup.to_be_bytes());
        }
        Some(Chunk {
            kind: CHUNK_SACK,
            flags: 0,
            value,
        })
    }

    fn on_data(&mut self, chunk: &Chunk, messages: &mut Vec<Vec<u8>>) {
        let Some(tsn) = be_u32(&chunk.value, 0) else {
            return;
        };
        let Some(sid) = be_u16(&chunk.value, 4) else {
            return;
        };
        if sid != SCTP_STREAM || chunk.value.len() < 12 {
            return;
        }
        let Some(next) = self.recv_next_tsn else {
            return;
        };
        if tsn_before(tsn, next) || self.recv_buffer.contains_key(&tsn) {
            self.dup_tsns.push(tsn);
            return;
        }
        self.recv_buffer.insert(
            tsn,
            RecvChunk {
                flags: chunk.flags,
                data: chunk.value[12..].to_vec(),
            },
        );
        // Entrega contígua a partir do próximo TSN esperado.
        while let Some(next) = self.recv_next_tsn {
            let Some(recv) = self.recv_buffer.remove(&next) else {
                break;
            };
            self.recv_next_tsn = Some(next.wrapping_add(1));
            if recv.flags & 0x02 != 0 {
                self.recv_partial.clear();
            }
            self.recv_partial.extend_from_slice(&recv.data);
            if recv.flags & 0x04 != 0 {
                messages.push(std::mem::take(&mut self.recv_partial));
            }
            if self.recv_partial.len() > MAX_MESSAGE_SIZE {
                self.recv_partial.clear();
            }
        }
    }

    fn on_sack(&mut self, chunk: &Chunk, now_ms: u64, packets: &mut Vec<Vec<u8>>) {
        let Some(cum) = be_u32(&chunk.value, 0) else {
            return;
        };
        if let Some(rwnd) = be_u32(&chunk.value, 4) {
            self.peer_rwnd = rwnd;
        }
        let num_gaps = usize::from(be_u16(&chunk.value, 8).unwrap_or(0));
        let mut acked: Vec<u32> = Vec::new();
        for tsn in self.unacked.keys() {
            if !tsn_before(cum, *tsn) {
                acked.push(*tsn);
            }
        }
        for i in 0..num_gaps {
            let pos = 12 + i * 4;
            let (Some(start), Some(end)) =
                (be_u16(&chunk.value, pos), be_u16(&chunk.value, pos + 2))
            else {
                break;
            };
            for offset in u32::from(start)..=u32::from(end) {
                let tsn = cum.wrapping_add(offset);
                if self.unacked.contains_key(&tsn) {
                    acked.push(tsn);
                }
            }
        }
        for tsn in acked {
            self.unacked.remove(&tsn);
        }
        // Fast retransmit: 3 SACKs com o mesmo cumulativo e buraco.
        if self.last_sack_cum == Some(cum) {
            self.dup_sack_count += 1;
        } else {
            self.last_sack_cum = Some(cum);
            self.dup_sack_count = 0;
        }
        if self.dup_sack_count >= 3 {
            self.dup_sack_count = 0;
            let missing = cum.wrapping_add(1);
            if let Some(sent) = self.unacked.get_mut(&missing) {
                sent.last_sent_ms = now_ms;
                sent.retransmits += 1;
                let (ssn, flags, data) = (sent.ssn, sent.flags, sent.data.clone());
                if let Some(peer_tag) = self.peer_tag {
                    let mut value = Vec::with_capacity(12 + data.len());
                    value.extend_from_slice(&missing.to_be_bytes());
                    value.extend_from_slice(&SCTP_STREAM.to_be_bytes());
                    value.extend_from_slice(&ssn.to_be_bytes());
                    value.extend_from_slice(&SCTP_PPID_BINARY.to_be_bytes());
                    value.extend_from_slice(&data);
                    packets.push(encode_packet(
                        peer_tag,
                        &[Chunk {
                            kind: CHUNK_DATA,
                            flags,
                            value,
                        }],
                    ));
                }
            }
        }
        packets.extend(self.flush(now_ms));
    }

    /// Um pacote SCTP do peer (bytes do `updatePhoneCallSignalingData`).
    pub fn receive(&mut self, packet: &[u8], now_ms: u64) -> Result<SctpOutput> {
        let (vtag, chunks) = decode_packet(packet)?;
        self.last_activity_ms = now_ms;
        let mut out = SctpOutput::default();
        let mut need_sack = false;
        for chunk in &chunks {
            match chunk.kind {
                CHUNK_INIT => {
                    if vtag != 0 {
                        continue;
                    }
                    let peer = parse_init(&chunk.value)?;
                    match self.state {
                        SctpState::Closed | SctpState::CookieWait => {
                            // Responder ou simultaneous open.
                            self.adopt_peer(&peer);
                            let cookie = self.make_cookie(&peer);
                            out.packets.push(encode_packet(
                                peer.tag,
                                &[Chunk {
                                    kind: CHUNK_INIT_ACK,
                                    flags: 0,
                                    value: init_value(
                                        self.local_tag,
                                        self.local_initial_tsn,
                                        Some(&cookie),
                                    ),
                                }],
                            ));
                        }
                        SctpState::Established | SctpState::CookieEchoed
                            if self.peer_tag == Some(peer.tag) =>
                        {
                            // INIT repetido (nossa INIT-ACK se perdeu).
                            let cookie = self.make_cookie(&peer);
                            out.packets.push(encode_packet(
                                peer.tag,
                                &[Chunk {
                                    kind: CHUNK_INIT_ACK,
                                    flags: 0,
                                    value: init_value(
                                        self.local_tag,
                                        self.local_initial_tsn,
                                        Some(&cookie),
                                    ),
                                }],
                            ));
                        }
                        _ => {}
                    }
                }
                CHUNK_INIT_ACK => {
                    if vtag != self.local_tag {
                        continue;
                    }
                    if self.state != SctpState::CookieWait {
                        continue;
                    }
                    let peer = parse_init(&chunk.value)?;
                    let Some(cookie) = peer.cookie.clone() else {
                        continue;
                    };
                    self.adopt_peer(&peer);
                    self.cookie_to_echo = Some(cookie.clone());
                    self.state = SctpState::CookieEchoed;
                    self.cookie_attempts = 1;
                    self.last_cookie_ms = now_ms;
                    // COOKIE-ECHO + primeiras mensagens no mesmo
                    // pacote (RFC 9260 §5.1; o dcsctp faz igual).
                    let mut bundle = vec![Chunk {
                        kind: CHUNK_COOKIE_ECHO,
                        flags: 0,
                        value: cookie,
                    }];
                    let mut size = 12 + 4 + bundle[0].value.len();
                    size += pad4(4 + bundle[0].value.len());
                    while let Some(message) = self.send_queue.front().cloned() {
                        let fragments: Vec<&[u8]> = if message.is_empty() {
                            vec![&[][..]]
                        } else {
                            message.chunks(MAX_DATA_PAYLOAD).collect()
                        };
                        let needed: usize = fragments
                            .iter()
                            .map(|f| 4 + 12 + f.len() + pad4(4 + 12 + f.len()))
                            .sum();
                        if size + needed > SCTP_MAX_PACKET {
                            break;
                        }
                        self.send_queue.pop_front();
                        let ssn = self.next_ssn;
                        self.next_ssn = self.next_ssn.wrapping_add(1);
                        for (i, fragment) in fragments.iter().enumerate() {
                            let mut flags = 0u8;
                            if i == 0 {
                                flags |= 0x02;
                            }
                            if i + 1 == fragments.len() {
                                flags |= 0x04;
                            }
                            let tsn = self.next_tsn;
                            self.next_tsn = self.next_tsn.wrapping_add(1);
                            bundle.push(self.data_chunk(tsn, ssn, flags, fragment, now_ms));
                        }
                        size += needed;
                    }
                    if let Some(peer_tag) = self.peer_tag {
                        out.packets.push(encode_packet(peer_tag, &bundle));
                    }
                }
                CHUNK_COOKIE_ECHO => {
                    if vtag != self.local_tag {
                        continue;
                    }
                    let Some(peer) = self.check_cookie(&chunk.value) else {
                        continue;
                    };
                    self.adopt_peer(&peer);
                    let was = self.state;
                    self.state = SctpState::Established;
                    out.packets.push(encode_packet(
                        peer.tag,
                        &[Chunk {
                            kind: CHUNK_COOKIE_ACK,
                            flags: 0,
                            value: Vec::new(),
                        }],
                    ));
                    if was != SctpState::Established {
                        out.packets.extend(self.flush(now_ms));
                    }
                }
                CHUNK_COOKIE_ACK => {
                    if vtag != self.local_tag {
                        continue;
                    }
                    if self.state == SctpState::CookieEchoed {
                        self.state = SctpState::Established;
                        out.packets.extend(self.flush(now_ms));
                    }
                }
                CHUNK_DATA => {
                    if vtag != self.local_tag {
                        continue;
                    }
                    if self.recv_next_tsn.is_none() {
                        continue;
                    }
                    self.on_data(chunk, &mut out.messages);
                    need_sack = true;
                }
                CHUNK_SACK => {
                    if vtag == self.local_tag {
                        self.on_sack(chunk, now_ms, &mut out.packets);
                    }
                }
                CHUNK_HEARTBEAT => {
                    if vtag == self.local_tag {
                        if let Some(peer_tag) = self.peer_tag {
                            out.packets.push(encode_packet(
                                peer_tag,
                                &[Chunk {
                                    kind: CHUNK_HEARTBEAT_ACK,
                                    flags: 0,
                                    value: chunk.value.clone(),
                                }],
                            ));
                        }
                    }
                }
                CHUNK_HEARTBEAT_ACK | CHUNK_ERROR => {}
                CHUNK_SHUTDOWN => {
                    if vtag == self.local_tag {
                        if let Some(peer_tag) = self.peer_tag {
                            out.packets.push(encode_packet(
                                peer_tag,
                                &[Chunk {
                                    kind: CHUNK_SHUTDOWN_ACK,
                                    flags: 0,
                                    value: Vec::new(),
                                }],
                            ));
                        }
                        self.state = SctpState::Closed;
                    }
                }
                CHUNK_SHUTDOWN_ACK => {
                    if let Some(peer_tag) = self.peer_tag {
                        out.packets.push(encode_packet(
                            peer_tag,
                            &[Chunk {
                                kind: CHUNK_SHUTDOWN_COMPLETE,
                                flags: 0,
                                value: Vec::new(),
                            }],
                        ));
                    }
                    self.state = SctpState::Closed;
                }
                CHUNK_SHUTDOWN_COMPLETE => {
                    self.state = SctpState::Closed;
                }
                CHUNK_ABORT => {
                    self.state = SctpState::Failed;
                }
                other => {
                    // Ação dos 2 bits altos (RFC 9260 §3.2): 00/01
                    // para de processar o pacote, 10/11 pula o chunk.
                    if other & 0xc0 == 0 || other & 0xc0 == 0x40 {
                        break;
                    }
                }
            }
        }
        if need_sack && self.state == SctpState::Established {
            if let (Some(peer_tag), Some(sack)) = (self.peer_tag, self.sack_chunk()) {
                out.packets.push(encode_packet(peer_tag, &[sack]));
            }
        }
        Ok(out)
    }

    /// Retransmissões (INIT/COOKIE-ECHO/DATA por RTO, backoff com
    /// teto) e heartbeat de ociosidade. Chamar periodicamente
    /// (ex.: a cada 100–400 ms enquanto a chamada vive).
    pub fn tick(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        match self.state {
            SctpState::CookieWait => {
                if now_ms.saturating_sub(self.last_init_ms) >= self.init_backoff_ms {
                    if self.init_attempts >= 8 {
                        self.state = SctpState::Failed;
                        return packets;
                    }
                    self.init_attempts += 1;
                    self.last_init_ms = now_ms;
                    self.init_backoff_ms = (self.init_backoff_ms * 2)
                        .min(self.options.max_backoff_ms.max(self.options.t1_init_ms));
                    packets.push(self.init_packet());
                }
            }
            SctpState::CookieEchoed => {
                if now_ms.saturating_sub(self.last_cookie_ms) >= self.cookie_backoff_ms {
                    if self.cookie_attempts >= 8 {
                        self.state = SctpState::Failed;
                        return packets;
                    }
                    self.cookie_attempts += 1;
                    self.last_cookie_ms = now_ms;
                    self.cookie_backoff_ms = (self.cookie_backoff_ms * 2)
                        .min(self.options.max_backoff_ms.max(self.options.t1_cookie_ms));
                    if let (Some(peer_tag), Some(cookie)) =
                        (self.peer_tag, self.cookie_to_echo.clone())
                    {
                        packets.push(encode_packet(
                            peer_tag,
                            &[Chunk {
                                kind: CHUNK_COOKIE_ECHO,
                                flags: 0,
                                value: cookie,
                            }],
                        ));
                    }
                }
            }
            SctpState::Established => {
                // DATA não confirmado além do RTO: retransmite.
                let expired: Vec<u32> = self
                    .unacked
                    .iter()
                    .filter(|(_, c)| now_ms.saturating_sub(c.last_sent_ms) >= self.rto_ms)
                    .map(|(tsn, _)| *tsn)
                    .collect();
                if !expired.is_empty() {
                    if let Some(peer_tag) = self.peer_tag {
                        let mut chunks: Vec<Chunk> = Vec::new();
                        let mut size = 12usize;
                        for tsn in expired {
                            let Some(sent) = self.unacked.get_mut(&tsn) else {
                                continue;
                            };
                            sent.last_sent_ms = now_ms;
                            sent.retransmits += 1;
                            let mut value = Vec::with_capacity(12 + sent.data.len());
                            value.extend_from_slice(&tsn.to_be_bytes());
                            value.extend_from_slice(&SCTP_STREAM.to_be_bytes());
                            value.extend_from_slice(&sent.ssn.to_be_bytes());
                            value.extend_from_slice(&SCTP_PPID_BINARY.to_be_bytes());
                            value.extend_from_slice(&sent.data);
                            let chunk = Chunk {
                                kind: CHUNK_DATA,
                                flags: sent.flags,
                                value,
                            };
                            let chunk_size = 4 + chunk.value.len() + pad4(4 + chunk.value.len());
                            if size + chunk_size > SCTP_MAX_PACKET && !chunks.is_empty() {
                                packets.push(encode_packet(peer_tag, &chunks));
                                chunks = Vec::new();
                                size = 12;
                            }
                            size += chunk_size;
                            chunks.push(chunk);
                        }
                        if !chunks.is_empty() {
                            packets.push(encode_packet(peer_tag, &chunks));
                        }
                    }
                    self.rto_ms = (self.rto_ms * 2).min(10_000);
                } else if self.rto_ms > self.options.rto_initial_ms {
                    self.rto_ms = self.options.rto_initial_ms;
                }
                // Heartbeat se ocioso há 30 s.
                if now_ms.saturating_sub(self.last_activity_ms) >= 30_000 {
                    self.last_activity_ms = now_ms;
                    if let Some(peer_tag) = self.peer_tag {
                        let mut info = Vec::with_capacity(8);
                        info.extend_from_slice(&1u16.to_be_bytes());
                        info.extend_from_slice(&8u16.to_be_bytes());
                        info.extend_from_slice(&(now_ms as u32).to_be_bytes());
                        packets.push(encode_packet(
                            peer_tag,
                            &[Chunk {
                                kind: CHUNK_HEARTBEAT,
                                flags: 0,
                                value: info,
                            }],
                        ));
                    }
                }
                packets.extend(self.flush(now_ms));
            }
            _ => {}
        }
        packets
    }

    /// Fecha a associação (SHUTDOWN com o cumulativo recebido).
    pub fn close(&mut self, _now_ms: u64) -> Vec<Vec<u8>> {
        if self.state != SctpState::Established {
            self.state = SctpState::Closed;
            return Vec::new();
        }
        self.state = SctpState::ShutdownSent;
        let cum = self
            .recv_next_tsn
            .map(|next| next.wrapping_sub(1))
            .unwrap_or(0);
        match self.peer_tag {
            Some(peer_tag) => vec![encode_packet(
                peer_tag,
                &[Chunk {
                    kind: CHUNK_SHUTDOWN,
                    flags: 0,
                    value: cum.to_be_bytes().to_vec(),
                }],
            )],
            None => Vec::new(),
        }
    }
}

// ------------------------------------------------- fast-path (TGFP)

/// Envelope do fast-path (`network_sctp_fast_path`): a mesma
/// mensagem cifrada vai também fora do SCTP até a associação
/// subir, p/ o primeiro offer/answer não esperar o handshake.
/// Layout BE: portas 0/0, magic `TGFP`, checksum fixo, chunk
/// inválido (len 0), posição na ordem de envio, mensagem.
/// Peer sem fast-path descarta como SCTP malformado; a cópia
/// SCTP continua sendo a confiável.
const FAST_PATH_HEADER: usize = 20;
const FAST_PATH_MAX_POSITION: u32 = 64;

fn fast_path_encode(position: u32, message: &[u8]) -> Vec<u8> {
    let mut packet = vec![0u8; FAST_PATH_HEADER + message.len()];
    packet[4..8].copy_from_slice(b"TGFP");
    packet[8..12].copy_from_slice(&0x5447_4650u32.to_be_bytes());
    packet[12] = 0xff;
    packet[13] = 1;
    packet[16..20].copy_from_slice(&position.to_be_bytes());
    packet[FAST_PATH_HEADER..].copy_from_slice(message);
    packet
}

fn fast_path_decode(packet: &[u8]) -> Option<(u32, Vec<u8>)> {
    if packet.len() < FAST_PATH_HEADER
        || packet[0..4] != [0, 0, 0, 0]
        || &packet[4..8] != b"TGFP"
        || packet[12] != 0xff
        || packet[13] != 1
        || packet[14] != 0
        || packet[15] != 0
    {
        return None;
    }
    let position = be_u32(packet, 16)?;
    Some((position, packet[FAST_PATH_HEADER..].to_vec()))
}

/// Dedup envelope × SCTP por posição (entrega uma vez, em ordem).
#[derive(Default)]
struct FastPathReceiver {
    next_position: u32,
    sctp_count: u32,
    held: BTreeMap<u32, Vec<u8>>,
    delivered_from_envelopes: BTreeMap<u32, Vec<u8>>,
    broken: bool,
}

impl FastPathReceiver {
    fn deliver_held(&mut self, out: &mut Vec<Vec<u8>>) {
        while let Some(message) = self.held.remove(&self.next_position) {
            self.delivered_from_envelopes
                .insert(self.next_position, message.clone());
            out.push(message);
            self.next_position += 1;
        }
    }

    fn on_envelope(&mut self, position: u32, message: Vec<u8>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.broken || position >= FAST_PATH_MAX_POSITION || position < self.next_position {
            return out;
        }
        self.held.entry(position).or_insert(message);
        self.deliver_held(&mut out);
        out
    }

    fn on_sctp_message(&mut self, message: Vec<u8>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.broken {
            out.push(message);
            return out;
        }
        let position = self.sctp_count;
        self.sctp_count += 1;
        if position < self.next_position
            && self.delivered_from_envelopes.get(&position) == Some(&message)
        {
            self.delivered_from_envelopes.remove(&position);
            return out;
        }
        if position != self.next_position {
            self.broken = true;
            self.held.clear();
            self.delivered_from_envelopes.clear();
            out.push(message);
            return out;
        }
        out.push(message);
        self.next_position += 1;
        self.deliver_held(&mut out);
        out
    }
}

// ------------------------------------------------------------ V3Signaling

/// Sinalização V3 completa: JSON → gzip → pacote cru cifrado →
/// mensagem SCTP binária ordenada. Pacotes SCTP saem/entram como
/// bytes opacos do `phone.sendSignalingData` /
/// `updatePhoneCallSignalingData`.
pub struct V3Signaling {
    crypto: RawPacketCrypto,
    sctp: SctpAssociation,
    options: SctpOptions,
    send_position: u32,
    fast_receiver: FastPathReceiver,
    peer_fast_path: bool,
    sent_without_envelope: Vec<(u32, Vec<u8>)>,
}

impl std::fmt::Debug for V3Signaling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "V3Signaling {{ sctp: {:?} }}", self.sctp)
    }
}

impl V3Signaling {
    pub fn new(key: &CallKey, outgoing_call: bool, options: SctpOptions) -> Result<Self> {
        Ok(Self {
            crypto: RawPacketCrypto::new(key, outgoing_call),
            sctp: SctpAssociation::new(outgoing_call, options)?,
            options,
            send_position: 0,
            fast_receiver: FastPathReceiver::default(),
            peer_fast_path: false,
            sent_without_envelope: Vec::new(),
        })
    }

    pub fn is_established(&self) -> bool {
        self.sctp.is_established()
    }

    pub fn sctp_state(&self) -> SctpState {
        self.sctp.state()
    }

    /// Começa o handshake SCTP (quem ligou manda INIT).
    pub fn start(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        self.sctp.start(now_ms)
    }

    /// Manda um JSON de controle. Devolve pacotes p/
    /// `phone.sendSignalingData` (pode ser vazio se ainda está na
    /// fila do handshake — sai no `receive`/`tick` seguinte).
    pub fn send_json(&mut self, json: &str, now_ms: u64) -> Result<Vec<Vec<u8>>> {
        let compressed = gzip_data(json.as_bytes())?;
        let sealed = self.crypto.seal(&compressed)?;
        let position = self.send_position;
        self.send_position += 1;
        let mut packets = Vec::new();
        if self.options.fast_path
            && !self.sctp.is_established()
            && position < FAST_PATH_MAX_POSITION
        {
            // Quem atendeu só manda envelope depois de ver o peer
            // usar fast-path (senão guarda p/ mandar retroativo).
            if self.sctp.initiator || self.peer_fast_path {
                packets.push(fast_path_encode(position, &sealed));
            } else {
                self.sent_without_envelope.push((position, sealed.clone()));
            }
        }
        packets.extend(self.sctp.send_message(&sealed, now_ms)?);
        Ok(packets)
    }

    pub fn send_message(&mut self, message: &ControlMessage, now_ms: u64) -> Result<Vec<Vec<u8>>> {
        self.send_json(&message.to_json()?, now_ms)
    }

    fn open_message(&mut self, sealed: &[u8]) -> Result<String> {
        let payload = self.crypto.open(sealed)?;
        let json = if is_gzip(&payload) {
            gunzip_data(&payload, MAX_SIGNALING_JSON)?
        } else {
            payload
        };
        String::from_utf8(json).map_err(|_| CallError::Json("sinalização V3 não é UTF-8".into()))
    }

    /// Um pacote do peer: devolve (JSONs de controle entregues,
    /// pacotes p/ mandar de volta). Pacote inválido = erro, sem
    /// derrubar a associação (o chamador loga e segue).
    pub fn receive_packet(
        &mut self,
        packet: &[u8],
        now_ms: u64,
    ) -> Result<(Vec<String>, Vec<Vec<u8>>)> {
        let mut packets = Vec::new();
        let mut sealed_messages: Vec<Vec<u8>> = Vec::new();
        if self.options.fast_path {
            if let Some((position, message)) = fast_path_decode(packet) {
                if !self.peer_fast_path {
                    self.peer_fast_path = true;
                    if !self.sctp.is_established() {
                        for (pos, msg) in std::mem::take(&mut self.sent_without_envelope) {
                            packets.push(fast_path_encode(pos, &msg));
                        }
                    } else {
                        self.sent_without_envelope.clear();
                    }
                }
                sealed_messages.extend(self.fast_receiver.on_envelope(position, message));
                let jsons = self.open_all(sealed_messages)?;
                return Ok((jsons, packets));
            }
        }
        let output = self.sctp.receive(packet, now_ms)?;
        packets.extend(output.packets);
        if self.sctp.is_established() {
            self.sent_without_envelope.clear();
        }
        if self.options.fast_path {
            for message in output.messages {
                sealed_messages.extend(self.fast_receiver.on_sctp_message(message));
            }
        } else {
            sealed_messages = output.messages;
        }
        let jsons = self.open_all(sealed_messages)?;
        Ok((jsons, packets))
    }

    fn open_all(&mut self, sealed: Vec<Vec<u8>>) -> Result<Vec<String>> {
        let mut jsons = Vec::with_capacity(sealed.len());
        for message in &sealed {
            jsons.push(self.open_message(message)?);
        }
        Ok(jsons)
    }

    /// Retransmissões/heartbeat do SCTP.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        self.sctp.tick(now_ms)
    }

    pub fn close(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        self.sctp.close(now_ms)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn test_key() -> CallKey {
        let mut raw = [0u8; 256];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = i as u8;
        }
        CallKey(raw)
    }

    #[test]
    fn gzip_roundtrip_magic_e_teto() {
        let data = br#"{"@type":"InitialSetup","ufrag":"abcd"}"#;
        let compressed = gzip_data(data).unwrap();
        assert!(is_gzip(&compressed));
        assert_eq!(&compressed[0..2], &[0x1f, 0x8b]);
        assert_eq!(gunzip_data(&compressed, MAX_SIGNALING_JSON).unwrap(), data);
        // zlib (78 9c) também abre.
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        let zlib = encoder.finish().unwrap();
        assert_eq!(&zlib[0..2], &[0x78, 0x9c]);
        assert_eq!(gunzip_data(&zlib, MAX_SIGNALING_JSON).unwrap(), data);
        // Teto e lixo.
        assert!(gunzip_data(&compressed, 4).is_err());
        assert!(gunzip_data(b"nao gzip", MAX_SIGNALING_JSON).is_err());
        assert!(!is_gzip(b"{}"));
    }

    #[test]
    fn pacote_cru_seq_replay_e_direcao() {
        let key = test_key();
        let mut alice = RawPacketCrypto::new(&key, true);
        let mut bob = RawPacketCrypto::new(&key, false);
        let packet = alice.seal(b"gzip-bytes").unwrap();
        assert_eq!(bob.open(&packet).unwrap(), b"gzip-bytes");
        assert!(bob.open(&packet).is_err(), "replay");
        let packet2 = alice.seal(b"outro").unwrap();
        let mut wrong = RawPacketCrypto::new(&key, true);
        assert!(wrong.open(&packet2).is_err(), "direção errada");
        assert_eq!(bob.open(&packet2).unwrap(), b"outro");
        // Resposta de bob abre em alice (x inverso).
        let reply = bob.seal(b"resposta").unwrap();
        assert_eq!(alice.open(&reply).unwrap(), b"resposta");
    }

    #[test]
    fn crc32c_vetor_conhecido() {
        // RFC 3720 B.4: CRC32c("123456789") = 0xe3069283.
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        assert_eq!(crc32c(&[]), 0);
    }

    #[test]
    fn opcoes_dos_custom_parameters() {
        let options = SctpOptions::from_custom_parameters(Some(
            r#"{"network_sctp_t1_init_ms":250,"network_sctp_t1_cookie_ms":0,
                "network_sctp_max_backoff_ms":999999,
                "network_sctp_send_before_connected":true,
                "network_sctp_fast_path":true}"#,
        ));
        assert_eq!(options.t1_init_ms, 250);
        assert_eq!(options.t1_cookie_ms, 400, "0 mantém default");
        assert_eq!(options.max_backoff_ms, 750, "acima do teto mantém");
        assert!(options.send_before_connected && options.fast_path);
        assert_eq!(
            SctpOptions::from_custom_parameters(None),
            SctpOptions::default()
        );
        assert_eq!(
            SctpOptions::from_custom_parameters(Some("lixo")),
            SctpOptions::default()
        );
    }

    #[test]
    fn fast_path_envelope_roundtrip_e_dedup() {
        let packet = fast_path_encode(3, b"mensagem");
        assert_eq!(fast_path_decode(&packet), Some((3, b"mensagem".to_vec())));
        assert_eq!(fast_path_decode(b"curto"), None);
        let mut receiver = FastPathReceiver::default();
        // Envelope da posição 1 antes da 0: segura.
        assert!(receiver.on_envelope(1, b"um".to_vec()).is_empty());
        assert_eq!(
            receiver.on_envelope(0, b"zero".to_vec()),
            vec![b"zero".to_vec(), b"um".to_vec()]
        );
        // Cópias SCTP das mesmas posições: dedup.
        assert!(receiver.on_sctp_message(b"zero".to_vec()).is_empty());
        assert!(receiver.on_sctp_message(b"um".to_vec()).is_empty());
        assert_eq!(
            receiver.on_sctp_message(b"dois".to_vec()),
            vec![b"dois".to_vec()]
        );
    }
}

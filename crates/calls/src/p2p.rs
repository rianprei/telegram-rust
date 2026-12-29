//! Chamada 1:1 V2 P2P: DH, cripto de pacote, JSON de controle e
//! máquina de estados. (`udp_reflector` só é anunciado p/ o
//! servidor entregar endpoints STUN/TURN; reflector em si não é
//! implementado.)
//!
//! Fluxo (core.telegram.org/api/end-to-end/video-calls):
//! A liga com `g_a_hash = SHA256(g_a)`; B aceita com `g_b`; A confirma
//! com `g_a` + `key_fingerprint` (64 bits baixos de SHA1(key), LE);
//! B confere hash e fingerprint. Daí em diante, pacotes de sinalização
//! (e transporte) são `msg_key || AES-CTR(decrypted_body)` com a
//! derivação MTProto 2.0 e `x` por direção/canal. Mídia ICE/DTLS/SRTP
//! é de outra frente; aqui vão os endpoints e o JSON de controle.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use num_bigint::BigUint;
use num_traits::{One, Zero};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::group::{Fingerprint, RtpHdrExt};
use crate::signaling::{
    CallProtocol, CallRef, CallRequest, DiscardReason, PeerRef, PhoneConnection, SignalingVersion,
};
use crate::{invalid, CallError, Result};

// ---------------------------------------------------------------- DH

/// Parâmetros DH do `messages.getDhConfig` (primo de 2048 bits + g).
#[derive(Clone, PartialEq, Eq)]
pub struct DhConfig {
    pub p: [u8; 256],
    pub g: i32,
}

impl fmt::Debug for DhConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DhConfig {{ g: {}, p: <256 bytes> }}", self.g)
    }
}

fn is_probable_prime(n: &BigUint) -> bool {
    // Miller-Rabin determinístico nas primeiras bases primas; p/ um
    // primo seguro de 2048 bits vindo do servidor é a checagem usual
    // dos clientes (falso positivo desprezível com 12 bases).
    if *n < BigUint::from(2u32) {
        return false;
    }
    for small in [2u32, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let s = BigUint::from(small);
        if *n == s {
            return true;
        }
        if n % &s == BigUint::zero() {
            return false;
        }
    }
    let one = BigUint::one();
    let n_minus_1 = n - &one;
    let mut d = n_minus_1.clone();
    let mut r = 0u32;
    while &d % 2u32 == BigUint::zero() {
        d /= 2u32;
        r += 1;
    }
    'bases: for base in [2u32, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let mut x = BigUint::from(base).modpow(&d, n);
        if x == one || x == n_minus_1 {
            continue;
        }
        for _ in 1..r {
            x = x.modpow(&BigUint::from(2u32), n);
            if x == n_minus_1 {
                continue 'bases;
            }
        }
        return false;
    }
    true
}

impl DhConfig {
    /// Valida: p de 2048 bits, primo seguro ((p-1)/2 primo) e g com o
    /// resíduo quadrático exigido pela spec de secret chats/chamadas.
    /// Caro (Miller-Rabin 2048b): rodar uma vez por getDhConfig.
    pub fn validate(&self) -> Result<()> {
        let p = BigUint::from_bytes_be(&self.p);
        if p.bits() != 2048 {
            return Err(CallError::Dh("primo não tem 2048 bits".to_string()));
        }
        let residue_ok = match self.g {
            2 => &p % 8u32 == BigUint::from(7u32),
            3 => &p % 3u32 == BigUint::from(2u32),
            4 => true,
            5 => {
                let m = &p % 5u32;
                m == BigUint::one() || m == BigUint::from(4u32)
            }
            6 => {
                let m = &p % 24u32;
                m == BigUint::from(19u32) || m == BigUint::from(23u32)
            }
            7 => {
                let m = &p % 7u32;
                m == BigUint::from(3u32) || m == BigUint::from(5u32) || m == BigUint::from(6u32)
            }
            _ => false,
        };
        if !residue_ok {
            return Err(CallError::Dh(format!("g={} inválido p/ este p", self.g)));
        }
        if !is_probable_prime(&p) {
            return Err(CallError::Dh("p não é primo".to_string()));
        }
        let q = (&p - BigUint::one()) / 2u32;
        if !is_probable_prime(&q) {
            return Err(CallError::Dh("p não é primo seguro".to_string()));
        }
        Ok(())
    }

    fn prime(&self) -> BigUint {
        BigUint::from_bytes_be(&self.p)
    }
}

fn to_256(n: &BigUint) -> Result<[u8; 256]> {
    let bytes = n.to_bytes_be();
    if bytes.len() > 256 {
        return Err(CallError::Dh("valor maior que 256 bytes".to_string()));
    }
    let mut out = [0u8; 256];
    out[256 - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}

/// Valor público DH dentro dos limites: 2^1984 <= v <= p - 2^1984.
fn check_public(p: &BigUint, v: &[u8]) -> Result<BigUint> {
    if v.len() != 256 {
        return Err(CallError::Dh(format!(
            "valor público com {} bytes (esperado 256)",
            v.len()
        )));
    }
    let value = BigUint::from_bytes_be(v);
    let bound = BigUint::one() << 1984u32;
    if value <= BigUint::one() || value >= p - BigUint::one() || value < bound || value > p - &bound
    {
        return Err(CallError::Dh("valor público fora dos limites".to_string()));
    }
    Ok(value)
}

/// Uma ponta do DH (expoente privado nunca sai daqui).
pub struct DhExchange {
    config: DhConfig,
    private: [u8; 256],
    public: [u8; 256],
}

impl fmt::Debug for DhExchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DhExchange {{ private: <redacted> }}")
    }
}

impl Drop for DhExchange {
    fn drop(&mut self) {
        self.private.fill(0);
    }
}

impl DhExchange {
    /// Gera expoente aleatório até o público cair nos limites.
    pub fn generate(config: DhConfig) -> Result<Self> {
        loop {
            let private = crate::random_bytes::<256>()?;
            match Self::with_private(config.clone(), private) {
                Ok(exchange) => return Ok(exchange),
                Err(CallError::Dh(_)) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Expoente fixo (testes/vetores; produção usa `generate`).
    pub fn with_private(config: DhConfig, private: [u8; 256]) -> Result<Self> {
        let p = config.prime();
        let a = BigUint::from_bytes_be(&private);
        if a <= BigUint::one() || a >= &p - BigUint::one() {
            return Err(CallError::Dh(
                "expoente privado fora de (1, p-1)".to_string(),
            ));
        }
        let public = BigUint::from(config.g as u32).modpow(&a, &p);
        let public = to_256(&public)?;
        check_public(&p, &public)?;
        Ok(Self {
            config,
            private,
            public,
        })
    }

    /// `g_a` ou `g_b` (256 bytes BE).
    pub fn public(&self) -> [u8; 256] {
        self.public
    }

    /// `SHA256(g_a)` — o que vai no requestCall.
    pub fn public_hash(&self) -> [u8; 32] {
        Sha256::digest(self.public).into()
    }

    /// Fecha o DH com o público do peer e devolve a chave da chamada.
    pub fn finish(&self, remote_public: &[u8]) -> Result<CallKey> {
        let p = self.config.prime();
        let remote = check_public(&p, remote_public)?;
        let a = BigUint::from_bytes_be(&self.private);
        let shared = remote.modpow(&a, &p);
        if shared.is_zero() || shared == BigUint::one() {
            return Err(CallError::Dh(
                "segredo compartilhado degenerado".to_string(),
            ));
        }
        Ok(CallKey(to_256(&shared)?))
    }
}

/// Chave E2E da chamada (256 bytes). Debug redigido, zerada no drop.
pub struct CallKey(pub [u8; 256]);

impl fmt::Debug for CallKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CallKey(<redacted>)")
    }
}

impl Drop for CallKey {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl CallKey {
    /// `key_fingerprint`: 64 bits baixos de SHA1(key), little-endian
    /// (bytes 12..20 do hash) — igual a secret chats.
    pub fn fingerprint(&self) -> i64 {
        let hash = Sha1::digest(self.0);
        let mut tail = [0u8; 8];
        tail.copy_from_slice(&hash[12..20]);
        i64::from_le_bytes(tail)
    }

    /// `SHA256(key || g_a)` p/ os 4 emojis de verificação (core exibe).
    pub fn verification_hash(&self, g_a: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.0);
        hasher.update(g_a);
        hasher.finalize().into()
    }
}

// ------------------------------------------------------- cripto pacote

/// Canal do pacote (muda o `x` da derivação).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketChannel {
    Transport,
    Signaling,
}

/// Derivação MTProto 2.0 de pacote de chamada: devolve
/// (msg_key, aes_key, aes_iv) p/ `body` já com seq, dado o `x`.
pub fn derive_packet_keys(
    key: &[u8; 256],
    x: usize,
    body: &[u8],
) -> Result<([u8; 16], [u8; 32], [u8; 16])> {
    if x + 120 > 256 {
        return Err(CallError::Crypto(format!("x={x} fora da chave")));
    }
    let mut hasher = Sha256::new();
    hasher.update(&key[88 + x..88 + x + 32]);
    hasher.update(body);
    let msg_key_large = hasher.finalize();
    let mut msg_key = [0u8; 16];
    msg_key.copy_from_slice(&msg_key_large[8..24]);

    let mut hasher = Sha256::new();
    hasher.update(msg_key);
    hasher.update(&key[x..x + 36]);
    let sha256_a = hasher.finalize();

    let mut hasher = Sha256::new();
    hasher.update(&key[40 + x..40 + x + 36]);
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

    Ok((msg_key, aes_key, aes_iv))
}

/// AES-256-CTR (contador BE de 128 bits), in-place.
pub fn aes_ctr_xor(key: &[u8; 32], iv: &[u8; 16], data: &mut [u8]) {
    let cipher = Aes256::new(key.into());
    let mut counter = *iv;
    for chunk in data.chunks_mut(16) {
        let mut block = counter.into();
        cipher.encrypt_block(&mut block);
        for (byte, stream) in chunk.iter_mut().zip(block.iter()) {
            *byte ^= stream;
        }
        // Incrementa o contador de 128 bits (big-endian).
        for i in (0..16).rev() {
            counter[i] = counter[i].wrapping_add(1);
            if counter[i] != 0 {
                break;
            }
        }
    }
}

/// Tags de registro e bits do seq no fio do tgcalls
/// (`EncryptedConnection`): o corpo decifrado é uma sequência de
/// registros `seq_be || tag || ...`.
const RECORD_CUSTOM: u8 = 0x7f; // payload (JSON) com len u32 BE a seguir
const RECORD_EMPTY: u8 = 0xfe; // registro vazio (cabeça do pacote de acks)
const RECORD_ACK: u8 = 0xff; // ack do seq que o precede
/// Bit: pacote de mensagem única (nada pode vir depois do registro).
const SEQ_SINGLE_BIT: u32 = 1 << 31;
/// Bit: o peer deve confirmar (ack) este seq.
const SEQ_REQUIRES_ACK_BIT: u32 = 1 << 30;
/// Contador do seq: os 30 bits baixos (os dois altos são flags).
const SEQ_COUNTER_MASK: u32 = !(SEQ_SINGLE_BIT | SEQ_REQUIRES_ACK_BIT);

/// Cifra/decifra pacotes de um canal, com seq e janela anti-replay.
///
/// `outgoing_call` = nós ligamos. Cifrar usa x da nossa direção;
/// decifrar, o x inverso (spec: transport 0/8, signaling 128/136).
///
/// Fio (tgcalls): pacote = `msg_key || AES-CTR(corpo)`, corpo =
/// registros `seq_be || tag || ...`. [`Self::seal`] manda um registro
/// custom pedindo ack; [`Self::open`] devolve os payloads custom e
/// enfileira os acks devidos, que saem via [`Self::drain_acks`] +
/// [`Self::seal_acks`].
pub struct PacketCrypto {
    key: [u8; 256],
    outgoing_call: bool,
    channel: PacketChannel,
    send_counter: u32,
    max_received_counter: u32,
    received: BTreeSet<u32>,
    pending_acks: Vec<u32>,
}

impl fmt::Debug for PacketCrypto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PacketCrypto {{ channel: {:?}, send_counter: {} }}",
            self.channel, self.send_counter
        )
    }
}

impl Drop for PacketCrypto {
    fn drop(&mut self) {
        self.key.fill(0);
    }
}

impl PacketCrypto {
    pub fn new(key: &CallKey, outgoing_call: bool, channel: PacketChannel) -> Self {
        Self {
            key: key.0,
            outgoing_call,
            channel,
            send_counter: 0,
            max_received_counter: 0,
            received: BTreeSet::new(),
            pending_acks: Vec::new(),
        }
    }

    fn x(&self, encrypting: bool) -> usize {
        let ours = self.outgoing_call == encrypting;
        let base = match self.channel {
            PacketChannel::Transport => 0,
            PacketChannel::Signaling => 128,
        };
        base + if ours { 0 } else { 8 }
    }

    /// Próximo contador de envio (começa em 1, nunca invade os bits
    /// de flag: estourar 2^30-1 aborta a chamada).
    fn next_counter(&mut self) -> Result<u32> {
        if self.send_counter >= SEQ_COUNTER_MASK {
            return Err(CallError::Crypto(
                "contador de seq esgotado: chamada deve ser abortada".to_string(),
            ));
        }
        self.send_counter += 1;
        Ok(self.send_counter)
    }

    /// `msg_key || AES-CTR(body)` p/ um corpo já enquadrado.
    fn encrypt_body(&self, body: &[u8]) -> Result<Vec<u8>> {
        let (msg_key, aes_key, aes_iv) = derive_packet_keys(&self.key, self.x(true), body)?;
        let mut encrypted = body.to_vec();
        aes_ctr_xor(&aes_key, &aes_iv, &mut encrypted);
        let mut packet = Vec::with_capacity(16 + encrypted.len());
        packet.extend_from_slice(&msg_key);
        packet.extend_from_slice(&encrypted);
        Ok(packet)
    }

    /// Um payload custom pedindo ack:
    /// corpo = `(contador|requires-ack)_be || 0x7f || len_be || payload`.
    pub fn seal(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let len = u32::try_from(payload.len())
            .map_err(|_| CallError::Crypto("payload maior que u32".to_string()))?;
        let seq = self.next_counter()? | SEQ_REQUIRES_ACK_BIT;
        let mut body = Vec::with_capacity(9 + payload.len());
        body.extend_from_slice(&seq.to_be_bytes());
        body.push(RECORD_CUSTOM);
        body.extend_from_slice(&len.to_be_bytes());
        body.extend_from_slice(payload);
        self.encrypt_body(&body)
    }

    /// Acks enfileirados pelo [`Self::open`] (seqs completos, com o
    /// bit requires-ack, como vieram). Limpa a fila.
    pub fn drain_acks(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.pending_acks)
    }

    /// Pacote só de acks: corpo = `contador_be || 0xfe ||
    /// (seq_be || 0xff)*`, cabeça sem bits de flag. Lista vazia não
    /// manda nada (`Ok(None)`) e não consome contador.
    pub fn seal_acks(&mut self, seqs: &[u32]) -> Result<Option<Vec<u8>>> {
        if seqs.is_empty() {
            return Ok(None);
        }
        let head = self.next_counter()?;
        let mut body = Vec::with_capacity(5 + seqs.len() * 5);
        body.extend_from_slice(&head.to_be_bytes());
        body.push(RECORD_EMPTY);
        for seq in seqs {
            body.extend_from_slice(&seq.to_be_bytes());
            body.push(RECORD_ACK);
        }
        Ok(Some(self.encrypt_body(&body)?))
    }

    /// Decifra, confere msg_key, anti-replay pelo contador do seq de
    /// cabeça (janela de 64) e parseia os registros. Devolve os
    /// payloads custom na ordem; registros empty/ack não geram
    /// payload. Custom com requires-ack enfileira o ack do seq dele.
    /// Pacote inválido = erro, sem payload parcial, sem queimar o
    /// contador nem enfileirar ack.
    pub fn open(&mut self, packet: &[u8]) -> Result<Vec<Vec<u8>>> {
        // Mínimo: msg_key(16) + seq(4) + tag(1).
        if packet.len() < 16 + 4 + 1 {
            return Err(CallError::Crypto("pacote curto demais".to_string()));
        }
        let (msg_key, encrypted) = packet.split_at(16);
        let (aes_key, aes_iv) = self.keys_from_msg_key(msg_key)?;
        let mut body = encrypted.to_vec();
        aes_ctr_xor(&aes_key, &aes_iv, &mut body);
        let (expected, _, _) = derive_packet_keys(&self.key, self.x(false), &body)?;
        if expected.as_slice() != msg_key {
            return Err(CallError::Crypto("msg_key não confere".to_string()));
        }
        let head_seq = read_seq(&body, 0)?;
        let head_counter = head_seq & SEQ_COUNTER_MASK;
        if head_counter == 0 {
            return Err(CallError::Crypto("contador de seq zero".to_string()));
        }
        if self.max_received_counter >= 64 && head_counter <= self.max_received_counter - 64 {
            return Err(CallError::Crypto(format!(
                "contador {head_counter} fora da janela"
            )));
        }
        if self.received.contains(&head_counter) {
            return Err(CallError::Crypto(format!(
                "contador {head_counter} repetido (replay)"
            )));
        }
        // Parseia tudo antes de registrar o contador/enfileirar acks.
        let (payloads, acks) = parse_records(&body)?;
        self.received.insert(head_counter);
        if head_counter > self.max_received_counter {
            self.max_received_counter = head_counter;
            let floor = self.max_received_counter.saturating_sub(64);
            self.received.retain(|c| *c > floor);
        }
        self.pending_acks.extend(acks);
        Ok(payloads)
    }

    fn keys_from_msg_key(&self, msg_key: &[u8]) -> Result<([u8; 32], [u8; 16])> {
        if msg_key.len() != 16 {
            return Err(CallError::Crypto("msg_key sem 16 bytes".to_string()));
        }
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
        Ok((aes_key, aes_iv))
    }
}

/// Seq BE de 4 bytes em `pos` (erro se truncado).
fn read_seq(body: &[u8], pos: usize) -> Result<u32> {
    let bytes = body
        .get(pos..pos + 4)
        .ok_or_else(|| CallError::Crypto("seq truncado".to_string()))?;
    let mut raw = [0u8; 4];
    raw.copy_from_slice(bytes);
    Ok(u32::from_be_bytes(raw))
}

/// Registros do corpo: `(seq_be || tag || [len_be || payload])`.
/// Devolve (payloads custom, seqs a confirmar). O bit single do seq
/// de cabeça proíbe qualquer registro depois do primeiro.
fn parse_records(body: &[u8]) -> Result<(Vec<Vec<u8>>, Vec<u32>)> {
    let mut payloads = Vec::new();
    let mut acks = Vec::new();
    let mut seq = read_seq(body, 0)?;
    let single = seq & SEQ_SINGLE_BIT != 0;
    let mut pos = 4;
    loop {
        let tag = *body
            .get(pos)
            .ok_or_else(|| CallError::Crypto("registro truncado (sem tag)".to_string()))?;
        pos += 1;
        match tag {
            RECORD_EMPTY | RECORD_ACK => {}
            RECORD_CUSTOM => {
                let len = read_seq(body, pos)? as usize;
                pos += 4;
                let end = pos
                    .checked_add(len)
                    .filter(|end| *end <= body.len())
                    .ok_or_else(|| CallError::Crypto("payload custom truncado".to_string()))?;
                payloads.push(body[pos..end].to_vec());
                pos = end;
                if seq & SEQ_REQUIRES_ACK_BIT != 0 {
                    acks.push(seq);
                }
            }
            other => {
                return Err(CallError::Crypto(format!(
                    "tag de registro desconhecida: 0x{other:02x}"
                )));
            }
        }
        if pos >= body.len() {
            return Ok((payloads, acks));
        }
        if single {
            return Err(CallError::Crypto(
                "dados após registro em pacote single".to_string(),
            ));
        }
        seq = read_seq(body, pos)?;
        pos += 4;
    }
}

// -------------------------------------------------------- JSON controle

/// Candidate ICE em string SDP (`candidate:...`), como o V2 troca.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidate {
    #[serde(rename = "sdpString")]
    pub sdp_string: String,
}

/// Candidate SDP já quebrado nos campos que a mídia precisa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCandidate {
    pub foundation: String,
    pub component: u32,
    pub protocol: String,
    pub priority: u64,
    pub ip: String,
    pub port: u16,
    pub kind: String,
}

impl IceCandidate {
    pub fn parse(&self) -> Result<ParsedCandidate> {
        let raw = self
            .sdp_string
            .strip_prefix("candidate:")
            .unwrap_or(&self.sdp_string);
        let parts: Vec<&str> = raw.split_whitespace().collect();
        if parts.len() < 8 || parts[6] != "typ" {
            return Err(invalid(
                "candidate",
                format!("SDP inválido: {:?}", self.sdp_string),
            ));
        }
        let parse_num = |s: &str, field: &'static str| {
            s.parse::<u64>()
                .map_err(|_| invalid(field, format!("número inválido: {s:?}")))
        };
        Ok(ParsedCandidate {
            foundation: parts[0].to_string(),
            component: parse_num(parts[1], "candidate.component")? as u32,
            protocol: parts[2].to_lowercase(),
            priority: parse_num(parts[3], "candidate.priority")?,
            ip: parts[4].to_string(),
            port: u16::try_from(parse_num(parts[5], "candidate.port")?)
                .map_err(|_| invalid("candidate.port", "porta fora de u16"))?,
            kind: parts[7].to_string(),
        })
    }
}

/// Feedback RTCP de um payload type de canal. `subtype` sai sempre,
/// mesmo vazio: o parser do tgcalls rejeita a mensagem inteira se a
/// chave faltar, e o peer ignoraria nossa negociação.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelFeedback {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subtype: String,
}

/// Payload type de um canal negociado (ex.: opus 111/48000/2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPayloadType {
    pub id: u8,
    pub name: String,
    pub clockrate: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub channels: u32,
    #[serde(
        rename = "feedbackTypes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub feedback_types: Vec<ChannelFeedback>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Grupo de SSRCs de um canal (ex.: FID vídeo+RTX). SSRCs são
/// strings decimais no fio do tgcalls, não números.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSsrcGroup {
    #[serde(default)]
    pub semantics: String,
    #[serde(default)]
    pub ssrcs: Vec<String>,
}

/// Conteúdo de mídia negociado (`NegotiateChannels.contents[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContent {
    #[serde(rename = "type")]
    pub kind: String,
    /// SSRC como string decimal (formato do fio).
    pub ssrc: String,
    #[serde(rename = "ssrcGroups", default, skip_serializing_if = "Vec::is_empty")]
    pub ssrc_groups: Vec<ChannelSsrcGroup>,
    #[serde(rename = "payloadTypes", default)]
    pub payload_types: Vec<ChannelPayloadType>,
    #[serde(
        rename = "rtpExtensions",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub rtp_extensions: Vec<RtpHdrExt>,
}

impl ChannelContent {
    /// SSRC numérico, se a string do fio parseia como u32.
    pub fn ssrc_u32(&self) -> Option<u32> {
        self.ssrc.parse().ok()
    }

    /// Payload type do opus deste conteúdo, se houver.
    pub fn opus_payload_type(&self) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case("opus"))
            .map(|p| p.id)
    }

    /// Id da extensão ssrc-audio-level, se o peer a anunciou.
    pub fn audio_level_ext_id(&self) -> Option<u8> {
        self.rtp_extensions
            .iter()
            .find(|e| e.uri.ends_with("ssrc-audio-level"))
            .map(|e| e.id)
    }

    fn pt_named(&self, name: &str) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.id)
    }

    pub fn vp8_payload_type(&self) -> Option<u8> {
        self.pt_named("VP8")
    }

    pub fn vp9_payload_type(&self) -> Option<u8> {
        self.pt_named("VP9")
    }

    /// PT RTX que repara `apt` (`parameters.apt`).
    pub fn rtx_payload_type(&self, apt: u8) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| {
                p.name.eq_ignore_ascii_case("rtx")
                    && p.parameters.get("apt").and_then(|v| v.parse::<u8>().ok()) == Some(apt)
            })
            .map(|p| p.id)
    }

    /// SSRC RTX do grupo FID deste conteúdo, se houver.
    pub fn rtx_ssrc(&self) -> Option<u32> {
        self.ssrc_groups
            .iter()
            .filter(|g| g.semantics.eq_ignore_ascii_case("FID"))
            .find_map(|g| g.ssrcs.get(1).and_then(|v| v.parse().ok()))
    }
}

/// Extensões RTP que o tgcalls anuncia no canal de áudio:
/// abs-send-time (id 2) e transport-wide-cc (id 3).
fn audio_rtp_extensions() -> Vec<RtpHdrExt> {
    vec![
        RtpHdrExt {
            id: 2,
            uri: "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time".to_string(),
        },
        RtpHdrExt {
            id: 3,
            uri: "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01"
                .to_string(),
        },
    ]
}

/// Conteúdo de áudio que anunciamos: opus 111/48000/2 com
/// transport-cc, `minptime=10`/`useinbandfec=1` e as extensões do
/// tgcalls.
pub fn audio_content(ssrc: u32) -> ChannelContent {
    let mut parameters = BTreeMap::new();
    parameters.insert("minptime".to_string(), "10".to_string());
    parameters.insert("useinbandfec".to_string(), "1".to_string());
    ChannelContent {
        kind: "audio".to_string(),
        ssrc: ssrc.to_string(),
        ssrc_groups: Vec::new(),
        payload_types: vec![ChannelPayloadType {
            id: 111,
            name: "opus".to_string(),
            clockrate: 48_000,
            channels: 2,
            feedback_types: vec![ChannelFeedback {
                kind: "transport-cc".to_string(),
                subtype: String::new(),
            }],
            parameters,
        }],
        rtp_extensions: audio_rtp_extensions(),
    }
}

/// Conteúdo de vídeo que anunciamos: VP8 96/rtx 97 + VP9 98/rtx 99
/// (PTs libwebrtc que o tgcalls usa), grupo FID primário+RTX e
/// extensões abs-send-time/transport-cc/video-orientation. O canal
/// é negociado uma vez; ligar/desligar câmera depois é
/// `MediaState.videoState` active/inactive + parar de enviar.
pub fn video_content(ssrc: u32, rtx_ssrc: u32) -> ChannelContent {
    let fb = |kind: &str, subtype: &str| ChannelFeedback {
        kind: kind.to_string(),
        subtype: subtype.to_string(),
    };
    let video_fbs = vec![
        fb("goog-remb", ""),
        fb("transport-cc", ""),
        fb("ccm", "fir"),
        fb("nack", ""),
        fb("nack", "pli"),
    ];
    let rtx = |id: u8, apt: u8| {
        let mut parameters = BTreeMap::new();
        parameters.insert("apt".to_string(), apt.to_string());
        ChannelPayloadType {
            id,
            name: "rtx".to_string(),
            clockrate: 90_000,
            channels: 0,
            feedback_types: Vec::new(),
            parameters,
        }
    };
    let video = |id: u8, name: &str| ChannelPayloadType {
        id,
        name: name.to_string(),
        clockrate: 90_000,
        channels: 0,
        feedback_types: video_fbs.clone(),
        parameters: BTreeMap::new(),
    };
    let mut extensions = audio_rtp_extensions();
    extensions.push(RtpHdrExt {
        id: 13,
        uri: "urn:3gpp:video-orientation".to_string(),
    });
    ChannelContent {
        kind: "video".to_string(),
        ssrc: ssrc.to_string(),
        ssrc_groups: vec![ChannelSsrcGroup {
            semantics: "FID".to_string(),
            ssrcs: vec![ssrc.to_string(), rtx_ssrc.to_string()],
        }],
        payload_types: vec![video(96, "VP8"), rtx(97, 96), video(98, "VP9"), rtx(99, 98)],
        rtp_extensions: extensions,
    }
}

/// Conteúdo de screencast: no fio é um **segundo** conteúdo
/// `video` (o tgcalls não tem tipo próprio; quem distingue é a
/// ordem em `contents` — câmera primeiro, tela depois — junto do
/// `MediaState.screencastState`). Mesmos PTs da câmera; o encoder
/// de tela usa bitrate/fps próprios (ver `screencast`).
pub fn screencast_content(ssrc: u32, rtx_ssrc: u32) -> ChannelContent {
    video_content(ssrc, rtx_ssrc)
}

/// Mensagem JSON de controle do V2 (dentro do pacote cifrado de
/// sinalização). `@type` capitalizado no fio (`InitialSetup` etc.);
/// o parse também aceita o minúsculo legado. Tipos desconhecidos são
/// preservados em `Unknown` — peer mais novo não pode derrubar a
/// chamada.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    InitialSetup {
        ufrag: String,
        pwd: String,
        renomination: bool,
        fingerprints: Vec<Fingerprint>,
    },
    Candidates {
        candidates: Vec<IceCandidate>,
    },
    NegotiateChannels {
        exchange_id: String,
        contents: Vec<ChannelContent>,
    },
    MediaState {
        muted: bool,
        low_battery: bool,
        video_state: String,
        screencast_state: String,
        video_rotation: i32,
    },
    Unknown(Value),
}

impl ControlMessage {
    pub fn to_json(&self) -> Result<String> {
        let value = match self {
            Self::InitialSetup {
                ufrag,
                pwd,
                renomination,
                fingerprints,
            } => json!({
                "@type": "InitialSetup",
                "ufrag": ufrag, "pwd": pwd,
                "renomination": renomination,
                "fingerprints": fingerprints,
            }),
            Self::Candidates { candidates } => json!({
                "@type": "Candidates", "candidates": candidates,
            }),
            Self::NegotiateChannels {
                exchange_id,
                contents,
            } => json!({
                "@type": "NegotiateChannels",
                "exchangeId": exchange_id, "contents": contents,
            }),
            Self::MediaState {
                muted,
                low_battery,
                video_state,
                screencast_state,
                video_rotation,
            } => json!({
                "@type": "MediaState", "muted": muted,
                "lowBattery": low_battery,
                "videoState": video_state,
                "screencastState": screencast_state,
                "videoRotation": video_rotation,
            }),
            Self::Unknown(v) => v.clone(),
        };
        serde_json::to_string(&value).map_err(|e| CallError::Json(e.to_string()))
    }

    pub fn parse(json_str: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(json_str).map_err(|e| CallError::Json(e.to_string()))?;
        let kind = value
            .get("@type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let field = |name: &'static str| -> Result<Value> {
            value
                .get(name)
                .cloned()
                .ok_or_else(|| invalid(name, "campo ausente na mensagem de controle"))
        };
        fn de<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
            serde_json::from_value(v).map_err(|e| CallError::Json(e.to_string()))
        }
        // Capitalizado é o fio real; minúsculo é legado nosso, aceito
        // só na leitura. Campos extras (ex.: `ssrcs` antigo no
        // InitialSetup) são ignorados.
        match kind.as_str() {
            "InitialSetup" | "initialSetup" => Ok(Self::InitialSetup {
                ufrag: de(field("ufrag")?)?,
                pwd: de(field("pwd")?)?,
                renomination: value
                    .get("renomination")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                fingerprints: de(field("fingerprints")?)?,
            }),
            "Candidates" | "candidates" => Ok(Self::Candidates {
                candidates: de(field("candidates")?)?,
            }),
            "NegotiateChannels" | "negotiateChannels" => Ok(Self::NegotiateChannels {
                exchange_id: value
                    .get("exchangeId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                contents: de(field("contents")?)?,
            }),
            "MediaState" | "mediaState" => Ok(Self::MediaState {
                muted: value.get("muted").and_then(Value::as_bool).unwrap_or(false),
                low_battery: value
                    .get("lowBattery")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                video_state: value
                    .get("videoState")
                    .and_then(Value::as_str)
                    .unwrap_or("inactive")
                    .to_string(),
                screencast_state: value
                    .get("screencastState")
                    .and_then(Value::as_str)
                    .unwrap_or("inactive")
                    .to_string(),
                video_rotation: value
                    .get("videoRotation")
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32,
            }),
            _ => Ok(Self::Unknown(value)),
        }
    }
}

/// Negociação de canais (`NegotiateChannels`), espelho do
/// `ContentNegotiationContext` do tgcalls (áudio + vídeo).
///
/// Cada lado propõe uma vez com um `exchangeId` aleatório; quem
/// recebe proposta alheia responde com o mesmo `exchangeId` e o seu
/// conteúdo; quem recebe a resposta do próprio `exchangeId` não
/// responde de novo. Nos dois casos a negociação fica pronta e o
/// SSRC/PT/extensão de áudio do peer ficam capturados (primeiro
/// valor vence, como no tgcalls).
#[derive(Debug, Clone, Default)]
pub struct ChannelNegotiation {
    local_exchange_id: Option<String>,
    /// Conteúdo local mudou desde a última proposta (screencast
    /// ligou/desligou): `propose` emite renegociação nova.
    dirty: bool,
    peer_audio_ssrc: Option<u32>,
    peer_opus_pt: Option<u8>,
    peer_audio_level_ext: Option<u8>,
    local_video_ssrc: Option<(u32, u32)>,
    local_screencast_ssrc: Option<(u32, u32)>,
    peer_video_ssrc: Option<u32>,
    peer_video_rtx_ssrc: Option<u32>,
    peer_vp8_pt: Option<u8>,
    peer_vp9_pt: Option<u8>,
    peer_video_extensions: Vec<RtpHdrExt>,
    peer_screencast_ssrc: Option<u32>,
    peer_screencast_rtx_ssrc: Option<u32>,
    peer_screencast_vp8_pt: Option<u8>,
    peer_screencast_vp9_pt: Option<u8>,
    /// Conteúdos `video` do peer na ordem do fio (câmera, tela).
    peer_video_contents: Vec<ChannelContent>,
}

impl ChannelNegotiation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Define nosso vídeo (primário+RTX) p/ entrar na proposta/reply.
    /// Chamar antes de `propose`/`apply_remote`; mudar depois marca
    /// renegociação pendente.
    pub fn set_local_video(&mut self, ssrc: u32, rtx_ssrc: u32) {
        if self.local_video_ssrc != Some((ssrc, rtx_ssrc)) {
            self.local_video_ssrc = Some((ssrc, rtx_ssrc));
            self.dirty = true;
        }
    }

    /// Liga nosso screencast (segundo conteúdo `video`). Se a
    /// negociação inicial já saiu, a próxima `propose` renegocia —
    /// é assim que o tgcalls adiciona o canal de tela no meio da
    /// chamada (`addOutgoingChannel` + novo `NegotiateChannels`).
    pub fn set_local_screencast(&mut self, ssrc: u32, rtx_ssrc: u32) {
        if self.local_screencast_ssrc != Some((ssrc, rtx_ssrc)) {
            self.local_screencast_ssrc = Some((ssrc, rtx_ssrc));
            self.dirty = true;
        }
    }

    /// Desliga nosso screencast (renegociação sem o conteúdo).
    pub fn clear_local_screencast(&mut self) {
        if self.local_screencast_ssrc.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn local_screencast_ssrc(&self) -> Option<(u32, u32)> {
        self.local_screencast_ssrc
    }

    fn local_contents(&self, audio_ssrc: u32) -> Vec<ChannelContent> {
        let mut contents = vec![audio_content(audio_ssrc)];
        if let Some((ssrc, rtx)) = self.local_video_ssrc {
            contents.push(video_content(ssrc, rtx));
        }
        if let Some((ssrc, rtx)) = self.local_screencast_ssrc {
            contents.push(screencast_content(ssrc, rtx));
        }
        contents
    }

    /// Nossa proposta: a primeira, e de novo quando o conteúdo
    /// local mudou (screencast on/off) — cada uma com `exchangeId`
    /// novo. `None` se nada mudou ou o RNG do SO falhar (retry).
    pub fn propose(&mut self, audio_ssrc: u32) -> Option<ControlMessage> {
        if self.local_exchange_id.is_some() && !self.dirty {
            return None;
        }
        let raw = u32::from_be_bytes(crate::random_bytes::<4>().ok()?) & 0x7fff_ffff;
        let exchange_id = if raw == 0 { 1 } else { raw }.to_string();
        self.local_exchange_id = Some(exchange_id.clone());
        self.dirty = false;
        Some(ControlMessage::NegotiateChannels {
            exchange_id,
            contents: self.local_contents(audio_ssrc),
        })
    }

    /// Processa um `NegotiateChannels` do peer: captura áudio/vídeo/
    /// screencast dele e devolve `(resposta a enviar, negociação
    /// pronta)`. Resposta ao nosso `exchangeId` não gera reply;
    /// proposta alheia gera reply com o `exchangeId` dela e o nosso
    /// conteúdo atual. Vídeo/screencast refletem o conteúdo mais
    /// recente (remover o conteúdo limpa o SSRC — screencast
    /// desligado do outro lado); áudio mantém o primeiro valor.
    /// Mensagem de outro tipo devolve `(None, false)`.
    pub fn apply_remote(
        &mut self,
        msg: &ControlMessage,
        audio_ssrc: u32,
    ) -> (Option<ControlMessage>, bool) {
        let ControlMessage::NegotiateChannels {
            exchange_id,
            contents,
        } = msg
        else {
            return (None, false);
        };
        if let Some(audio) = contents.iter().find(|c| c.kind == "audio") {
            if self.peer_audio_ssrc.is_none() {
                self.peer_audio_ssrc = audio.ssrc_u32();
            }
            if self.peer_opus_pt.is_none() {
                self.peer_opus_pt = audio.opus_payload_type();
            }
            if self.peer_audio_level_ext.is_none() {
                self.peer_audio_level_ext = audio.audio_level_ext_id();
            }
        }
        let videos: Vec<ChannelContent> = contents
            .iter()
            .filter(|c| c.kind == "video")
            .cloned()
            .collect();
        self.peer_video_contents = videos.clone();
        let camera = videos.first();
        self.peer_video_ssrc = camera.and_then(|c| c.ssrc_u32());
        self.peer_video_rtx_ssrc = camera.and_then(|c| c.rtx_ssrc());
        self.peer_vp8_pt = camera.and_then(|c| c.vp8_payload_type());
        self.peer_vp9_pt = camera.and_then(|c| c.vp9_payload_type());
        self.peer_video_extensions = camera.map(|c| c.rtp_extensions.clone()).unwrap_or_default();
        let screen = videos.get(1);
        self.peer_screencast_ssrc = screen.and_then(|c| c.ssrc_u32());
        self.peer_screencast_rtx_ssrc = screen.and_then(|c| c.rtx_ssrc());
        self.peer_screencast_vp8_pt = screen.and_then(|c| c.vp8_payload_type());
        self.peer_screencast_vp9_pt = screen.and_then(|c| c.vp9_payload_type());
        if self.local_exchange_id.as_deref() == Some(exchange_id.as_str()) {
            (None, true)
        } else {
            (
                Some(ControlMessage::NegotiateChannels {
                    exchange_id: exchange_id.clone(),
                    contents: self.local_contents(audio_ssrc),
                }),
                true,
            )
        }
    }

    pub fn peer_audio_ssrc(&self) -> Option<u32> {
        self.peer_audio_ssrc
    }

    pub fn peer_opus_pt(&self) -> Option<u8> {
        self.peer_opus_pt
    }

    pub fn peer_audio_level_ext(&self) -> Option<u8> {
        self.peer_audio_level_ext
    }

    pub fn peer_video_ssrc(&self) -> Option<u32> {
        self.peer_video_ssrc
    }

    pub fn peer_video_rtx_ssrc(&self) -> Option<u32> {
        self.peer_video_rtx_ssrc
    }

    pub fn peer_vp8_pt(&self) -> Option<u8> {
        self.peer_vp8_pt
    }

    pub fn peer_vp9_pt(&self) -> Option<u8> {
        self.peer_vp9_pt
    }

    /// Extensões RTP que o peer anunciou no canal de vídeo.
    pub fn peer_video_extensions(&self) -> &[RtpHdrExt] {
        &self.peer_video_extensions
    }

    /// SSRC do screencast do peer (segundo conteúdo `video`).
    pub fn peer_screencast_ssrc(&self) -> Option<u32> {
        self.peer_screencast_ssrc
    }

    pub fn peer_screencast_rtx_ssrc(&self) -> Option<u32> {
        self.peer_screencast_rtx_ssrc
    }

    pub fn peer_screencast_vp8_pt(&self) -> Option<u8> {
        self.peer_screencast_vp8_pt
    }

    pub fn peer_screencast_vp9_pt(&self) -> Option<u8> {
        self.peer_screencast_vp9_pt
    }

    /// Conteúdos `video` do peer na ordem do fio. Com um só e
    /// `MediaState.screencastState=active` + `videoState=inactive`,
    /// esse conteúdo é a tela (peer sem câmera) — ver
    /// [`Self::peer_screen_content`].
    pub fn peer_video_contents(&self) -> &[ChannelContent] {
        &self.peer_video_contents
    }

    /// Conteúdo de tela do peer, desempatando pelo `MediaState`:
    /// segundo conteúdo, ou o único se só a tela está ativa.
    pub fn peer_screen_content(
        &self,
        video_state: &str,
        screencast_state: &str,
    ) -> Option<&ChannelContent> {
        if self.peer_video_contents.len() >= 2 {
            return self.peer_video_contents.get(1);
        }
        if screencast_state == "active" && video_state != "active" {
            return self.peer_video_contents.first();
        }
        None
    }
}

// ------------------------------------------------------ máquina estados

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum P2pRole {
    Caller,
    Callee,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P2pState {
    Idle,
    /// Ligamos, esperando accept (phoneCallWaiting).
    Requesting,
    /// Chamada entrando, esperando decisão local.
    Ringing,
    /// Aceitamos, esperando o confirm do outro.
    Accepting,
    /// DH fechado localmente, confirm enviado (caller).
    ExchangingKeys,
    /// Chave conferida dos dois lados; sinalização pode fluir.
    Established,
    Discarding,
    Discarded {
        reason: Option<DiscardReason>,
    },
    Failed {
        reason: String,
    },
}

impl P2pState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Requesting => "requesting",
            Self::Ringing => "ringing",
            Self::Accepting => "accepting",
            Self::ExchangingKeys => "exchanging_keys",
            Self::Established => "established",
            Self::Discarding => "discarding",
            Self::Discarded { .. } => "discarded",
            Self::Failed { .. } => "failed",
        }
    }
}

/// Uma chamada 1:1 V2. Sem I/O: métodos devolvem o [`CallRequest`] que
/// o core executa e consomem os eventos já traduzidos.
pub struct P2pCall {
    role: P2pRole,
    state: P2pState,
    protocol: CallProtocol,
    call: Option<CallRef>,
    dh: Option<DhExchange>,
    key: Option<CallKey>,
    peer_g_a_hash: Option<[u8; 32]>,
    endpoints: Vec<PhoneConnection>,
    p2p_allowed: bool,
    /// Versão mesclada pelo servidor (`phoneCallAccepted`/`phoneCall`
    /// trazem só a melhor comum) — decide V2 × V3.
    negotiated_version: Option<String>,
    /// `phoneCall.custom_parameters` (DataJSON do servidor: timers
    /// SCTP `network_sctp_*` etc.), cru p/ o V3 parsear.
    custom_parameters_json: Option<String>,
}

impl fmt::Debug for P2pCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "P2pCall {{ role: {:?}, state: {} }}",
            self.role,
            self.state.name()
        )
    }
}

impl P2pCall {
    fn new(role: P2pRole, protocol: CallProtocol) -> Self {
        Self {
            role,
            state: P2pState::Idle,
            protocol,
            call: None,
            dh: None,
            key: None,
            peer_g_a_hash: None,
            endpoints: Vec::new(),
            p2p_allowed: false,
            negotiated_version: None,
            custom_parameters_json: None,
        }
    }

    pub fn state(&self) -> &P2pState {
        &self.state
    }

    pub fn role(&self) -> P2pRole {
        self.role
    }

    pub fn is_outgoing(&self) -> bool {
        self.role == P2pRole::Caller
    }

    pub fn call_ref(&self) -> Option<CallRef> {
        self.call
    }

    pub fn endpoints(&self) -> &[PhoneConnection] {
        &self.endpoints
    }

    pub fn p2p_allowed(&self) -> bool {
        self.p2p_allowed
    }

    /// Registra o protocolo já mesclado pelo servidor (e os
    /// `custom_parameters`, se vieram). Chamar com o `protocol` do
    /// `phoneCallAccepted` (caller) / `phoneCall` (ambos) antes de
    /// montar a sinalização: é ele que diz se o fio é V2 ou V3.
    /// Protocolo de uma versão só vence; com várias, vale a
    /// interseção com o que anunciamos.
    pub fn set_negotiated_protocol(
        &mut self,
        protocol: &CallProtocol,
        custom_parameters_json: Option<String>,
    ) {
        self.negotiated_version = if protocol.library_versions.len() == 1 {
            protocol.library_versions.first().cloned()
        } else {
            self.protocol.negotiated_with(protocol)
        };
        if custom_parameters_json.is_some() {
            self.custom_parameters_json = custom_parameters_json;
        }
    }

    pub fn negotiated_version(&self) -> Option<&str> {
        self.negotiated_version.as_deref()
    }

    pub fn custom_parameters_json(&self) -> Option<&str> {
        self.custom_parameters_json.as_deref()
    }

    /// Enquadramento negociado (V2 registros × V3 gzip/SCTP).
    /// Sem merge registrado, cai p/ a primeira versão anunciada.
    pub fn signaling_version(&self) -> SignalingVersion {
        match &self.negotiated_version {
            Some(v) => SignalingVersion::of_library_version(v),
            None => self.protocol.signaling_version(),
        }
    }

    /// Chave estabelecida (p/ montar `PacketCrypto` e emojis).
    pub fn key(&self) -> Option<&CallKey> {
        self.key.as_ref()
    }

    fn expect(&self, states: &[&str], event: &'static str) -> Result<()> {
        if states.contains(&self.state.name()) {
            Ok(())
        } else {
            Err(CallError::InvalidTransition {
                state: self.state.name().to_string(),
                event,
            })
        }
    }

    /// Caller: gera DH e devolve o `phone.requestCall` (só o hash!).
    pub fn start_outgoing(
        user: PeerRef,
        config: DhConfig,
        protocol: CallProtocol,
        video: bool,
    ) -> Result<(Self, CallRequest)> {
        let dh = DhExchange::generate(config)?;
        let random_id = i32::from_le_bytes(crate::random_bytes::<4>()?);
        let request = CallRequest::RequestCall {
            user,
            random_id,
            g_a_hash: dh.public_hash().to_vec(),
            protocol: protocol.clone(),
            video,
        };
        let mut call = Self::new(P2pRole::Caller, protocol);
        call.dh = Some(dh);
        call.state = P2pState::Requesting;
        Ok((call, request))
    }

    /// Callee: registra a chamada entrando (guardar o `g_a_hash`).
    /// `protocol` é o anunciado pelo peer; a resposta anuncia a
    /// nossa lista completa (V3+V2) e a interseção fica como
    /// negociação provisória até o merge do servidor.
    pub fn incoming(call: CallRef, g_a_hash: &[u8], protocol: CallProtocol) -> Result<Self> {
        if g_a_hash.len() != 32 {
            return Err(CallError::Dh(format!(
                "g_a_hash com {} bytes (esperado 32)",
                g_a_hash.len()
            )));
        }
        let mut hash = [0u8; 32];
        hash.copy_from_slice(g_a_hash);
        let ours = CallProtocol::p2p();
        let negotiated = ours.negotiated_with(&protocol);
        let mut this = Self::new(P2pRole::Callee, ours);
        this.negotiated_version = negotiated;
        this.call = Some(call);
        this.peer_g_a_hash = Some(hash);
        this.state = P2pState::Ringing;
        Ok(this)
    }

    /// Resposta do requestCall / update waiting: guarda o CallRef.
    pub fn on_waiting(&mut self, call: CallRef) -> Result<()> {
        self.expect(&["requesting"], "on_waiting")?;
        self.call = Some(call);
        Ok(())
    }

    /// Callee aceita: gera DH e devolve o `phone.acceptCall` (g_b).
    pub fn accept(&mut self, config: DhConfig) -> Result<CallRequest> {
        self.expect(&["ringing"], "accept")?;
        let call = self
            .call
            .ok_or_else(|| invalid("call", "sem CallRef na chamada entrando"))?;
        let dh = DhExchange::generate(config)?;
        let request = CallRequest::AcceptCall {
            call,
            g_b: dh.public().to_vec(),
            protocol: self.protocol.clone(),
        };
        self.dh = Some(dh);
        self.state = P2pState::Accepting;
        Ok(request)
    }

    /// Caller recebe `phoneCallAccepted` (g_b): fecha DH e devolve o
    /// `phone.confirmCall` (g_a + fingerprint).
    pub fn on_accepted(&mut self, call: CallRef, g_b: &[u8]) -> Result<CallRequest> {
        self.expect(&["requesting"], "on_accepted")?;
        let dh = self
            .dh
            .as_ref()
            .ok_or_else(|| invalid("dh", "sem DH local"))?;
        let key = dh.finish(g_b)?;
        let request = CallRequest::ConfirmCall {
            call,
            g_a: dh.public().to_vec(),
            key_fingerprint: key.fingerprint(),
            protocol: self.protocol.clone(),
        };
        self.call = Some(call);
        self.key = Some(key);
        self.state = P2pState::ExchangingKeys;
        Ok(request)
    }

    /// Caller: confirmCall respondido com `phoneCall` (endpoints).
    pub fn on_confirm_response(
        &mut self,
        connections: Vec<PhoneConnection>,
        p2p_allowed: bool,
    ) -> Result<()> {
        self.expect(&["exchanging_keys"], "on_confirm_response")?;
        self.endpoints = connections;
        self.p2p_allowed = p2p_allowed;
        self.state = P2pState::Established;
        Ok(())
    }

    /// Callee recebe `phoneCall` (g_a + fingerprint): confere o hash
    /// comprometido e o fingerprint antes de estabelecer.
    pub fn on_confirmed(
        &mut self,
        g_a: &[u8],
        key_fingerprint: i64,
        connections: Vec<PhoneConnection>,
        p2p_allowed: bool,
    ) -> Result<()> {
        self.expect(&["accepting"], "on_confirmed")?;
        let expected_hash = self
            .peer_g_a_hash
            .ok_or_else(|| invalid("g_a_hash", "sem hash comprometido"))?;
        let actual: [u8; 32] = Sha256::digest(g_a).into();
        if actual != expected_hash {
            self.state = P2pState::Failed {
                reason: "SHA256(g_a) != g_a_hash".to_string(),
            };
            return Err(CallError::Dh("SHA256(g_a) != g_a_hash".to_string()));
        }
        let dh = self
            .dh
            .as_ref()
            .ok_or_else(|| invalid("dh", "sem DH local"))?;
        let key = dh.finish(g_a)?;
        if key.fingerprint() != key_fingerprint {
            self.state = P2pState::Failed {
                reason: "key_fingerprint não confere".to_string(),
            };
            return Err(CallError::Dh("key_fingerprint não confere".to_string()));
        }
        self.key = Some(key);
        self.endpoints = connections;
        self.p2p_allowed = p2p_allowed;
        self.state = P2pState::Established;
        Ok(())
    }

    /// Encerra localmente: devolve o `phone.discardCall`, se já há
    /// CallRef. Sem CallRef (ainda no request), só marca descartada.
    pub fn discard(
        &mut self,
        reason: DiscardReason,
        duration_secs: i32,
    ) -> Result<Option<CallRequest>> {
        self.expect(
            &[
                "requesting",
                "ringing",
                "accepting",
                "exchanging_keys",
                "established",
            ],
            "discard",
        )?;
        let connection_id = self.endpoints.first().map(|c| c.id()).unwrap_or(0);
        let request = self.call.map(|call| CallRequest::DiscardCall {
            call,
            duration_secs,
            reason,
            connection_id,
        });
        self.state = if request.is_some() {
            P2pState::Discarding
        } else {
            P2pState::Discarded {
                reason: Some(reason),
            }
        };
        Ok(request)
    }

    /// `phoneCallDiscarded` (do servidor ou confirmação do nosso).
    pub fn on_discarded(&mut self, reason: Option<DiscardReason>) {
        self.state = P2pState::Discarded { reason };
        self.key = None;
        self.dh = None;
    }

    /// Crypto do canal de sinalização (só com chave estabelecida).
    pub fn signaling_crypto(&self) -> Result<PacketCrypto> {
        let key = self
            .key
            .as_ref()
            .ok_or_else(|| invalid("key", "chave ainda não estabelecida"))?;
        Ok(PacketCrypto::new(
            key,
            self.is_outgoing(),
            PacketChannel::Signaling,
        ))
    }

    /// Sinalização V3 (gzip/SCTP, Telegram Web) com os timers dos
    /// `custom_parameters` do servidor, se vieram. Só com chave
    /// estabelecida e versão negociada V3.
    pub fn v3_signaling(&self) -> Result<crate::v3::V3Signaling> {
        let key = self
            .key
            .as_ref()
            .ok_or_else(|| invalid("key", "chave ainda não estabelecida"))?;
        if self.signaling_version() != SignalingVersion::V3 {
            return Err(invalid(
                "library_version",
                "versão negociada não é V3 (12/13)",
            ));
        }
        let options =
            crate::v3::SctpOptions::from_custom_parameters(self.custom_parameters_json.as_deref());
        crate::v3::V3Signaling::new(key, self.is_outgoing(), options)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn aes_ctr_vetor_nist() {
        // NIST SP 800-38A F.5.5 (CTR-AES256), primeiro bloco.
        let mut key = [0u8; 32];
        let mut iv = [0u8; 16];
        let mut data = [0u8; 16];
        for (dst, src) in [
            (
                &mut key[..],
                "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
            ),
            (&mut iv[..], "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"),
            (&mut data[..], "6bc1bee22e409f96e93d7e117393172a"),
        ] {
            for (i, chunk) in src.as_bytes().chunks(2).enumerate() {
                dst[i] = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap();
            }
        }
        aes_ctr_xor(&key, &iv, &mut data);
        assert_eq!(hex(&data), "601ec313775789a5b7a7f504bbf3d228");
    }

    #[test]
    fn derivacao_msg_key_vetores() {
        // Vetores calculados independentemente (hashlib) p/ key[i]=i,
        // body = seq(1) || "hello", nos 4 valores de x da spec.
        let mut key = [0u8; 256];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend_from_slice(b"hello");
        let expected = [
            (
                0,
                "c039db94b59f832a431cfc646b182955",
                "729604d9145034aec103a69b5ac0cbef73e9e21e346a4fa35f0a4ec558abd91b",
                "4718682bccb46538c39acd5fc5fd3671",
            ),
            (
                8,
                "499bec1228972e372037763a6ff2bad7",
                "f89243df34b22803069bb16d1f34a057fc266be83d5d429f0335e585219278e2",
                "86b7810bbb4848792111e8d0ed5754a7",
            ),
            (
                128,
                "81d826938d7699b5d31a1b05a4c160cb",
                "f2497b6979c5da34f8ffaff7c3c3799e9a23be3e423fa2e8e80ce48c94612b86",
                "5191e4e8c44d3b099cf36f4f727c7e98",
            ),
            (
                136,
                "05109f5f1e28e266db0937dcf0d8c9b5",
                "0f21c5274589a02ccc1bfc8f2ab9e4abc9138b329fea23d0927d3293b44cedca",
                "f60fc78e0a824193fe8b645a365f187e",
            ),
        ];
        for (x, mk, ak, iv) in expected {
            let (msg_key, aes_key, aes_iv) = derive_packet_keys(&key, x, &body).unwrap();
            assert_eq!(hex(&msg_key), mk, "msg_key x={x}");
            assert_eq!(hex(&aes_key), ak, "aes_key x={x}");
            assert_eq!(hex(&aes_iv), iv, "aes_iv x={x}");
        }
        assert_eq!(CallKey(key).fingerprint(), -3_972_359_982_579_920_590);
    }

    fn test_key() -> CallKey {
        // Chave não-uniforme: com bytes iguais, x=128 e x=136 derivam
        // o mesmo e a direção errada "decifraria".
        let mut raw = [0u8; 256];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = i as u8;
        }
        CallKey(raw)
    }

    #[test]
    fn pacote_roundtrip_ack_replay_e_adulteracao() {
        let key = test_key();
        let mut caller = PacketCrypto::new(&key, true, PacketChannel::Signaling);
        let mut callee = PacketCrypto::new(&key, false, PacketChannel::Signaling);
        let packet = caller.seal(b"{\"@type\":\"Candidates\"}").unwrap();
        let payloads = callee.open(&packet).unwrap();
        assert_eq!(payloads, vec![b"{\"@type\":\"Candidates\"}".to_vec()]);
        // seal pede ack: seq completo (contador 1 | requires-ack).
        assert_eq!(callee.drain_acks(), vec![1 | SEQ_REQUIRES_ACK_BIT]);
        assert!(callee.drain_acks().is_empty());
        // Replay do mesmo pacote: rejeitado pelo contador.
        assert!(callee.open(&packet).is_err());
        // Adulterado: msg_key não confere.
        let mut bad = caller.seal(b"outro").unwrap();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(callee.open(&bad).is_err());
        // Direção errada (mesmo x) não decifra.
        let mut wrong = PacketCrypto::new(&key, true, PacketChannel::Signaling);
        let packet2 = caller.seal(b"terceiro").unwrap();
        assert!(wrong.open(&packet2).is_err());
    }

    #[test]
    fn pacote_de_acks_abre_vazio_e_nao_pede_ack() {
        let key = test_key();
        let mut caller = PacketCrypto::new(&key, true, PacketChannel::Signaling);
        let mut callee = PacketCrypto::new(&key, false, PacketChannel::Signaling);
        // Sem acks: nada a mandar, contador não é consumido.
        assert_eq!(callee.seal_acks(&[]).unwrap(), None);

        let packet = caller.seal(b"oi").unwrap();
        assert_eq!(callee.open(&packet).unwrap().len(), 1);
        let acks = callee.drain_acks();
        let ack_packet = callee.seal_acks(&acks).unwrap().unwrap();
        // Ack não carrega payload custom nem pede ack de volta.
        assert!(caller.open(&ack_packet).unwrap().is_empty());
        assert!(caller.drain_acks().is_empty());
        // Replay do pacote de acks também é rejeitado (contador cabeça).
        assert!(caller.open(&ack_packet).is_err());
        // Contadores de seal e seal_acks dividem a mesma sequência:
        // o próximo seal do callee abre sem colidir com o ack.
        let reply = callee.seal(b"resposta").unwrap();
        assert_eq!(caller.open(&reply).unwrap(), vec![b"resposta".to_vec()]);
    }

    #[test]
    fn registros_multiplos_single_e_malformados() {
        let key = test_key();
        let caller = PacketCrypto::new(&key, true, PacketChannel::Signaling);
        let mut callee = PacketCrypto::new(&key, false, PacketChannel::Signaling);
        // Dois customs empacotados + um ack no meio (forma do tgcalls
        // ao agrupar): payloads na ordem, ack só de quem pediu.
        let mut body = Vec::new();
        body.extend_from_slice(&(7 | SEQ_REQUIRES_ACK_BIT).to_be_bytes());
        body.push(RECORD_CUSTOM);
        body.extend_from_slice(&2u32.to_be_bytes());
        body.extend_from_slice(b"um");
        body.extend_from_slice(&3u32.to_be_bytes());
        body.push(RECORD_ACK);
        body.extend_from_slice(&8u32.to_be_bytes());
        body.push(RECORD_CUSTOM);
        body.extend_from_slice(&4u32.to_be_bytes());
        body.extend_from_slice(b"dois");
        let packet = caller.encrypt_body(&body).unwrap();
        assert_eq!(
            callee.open(&packet).unwrap(),
            vec![b"um".to_vec(), b"dois".to_vec()]
        );
        assert_eq!(callee.drain_acks(), vec![7 | SEQ_REQUIRES_ACK_BIT]);

        // Single com dado depois do registro: erro, contador livre.
        let mut body = Vec::new();
        body.extend_from_slice(&(9 | SEQ_SINGLE_BIT).to_be_bytes());
        body.push(RECORD_EMPTY);
        body.push(0);
        let packet = caller.encrypt_body(&body).unwrap();
        assert!(callee.open(&packet).is_err());
        // Tag desconhecida, custom truncado e contador zero: erro.
        for body in [
            [10u32.to_be_bytes().as_slice(), &[0x42]].concat(),
            [
                11u32.to_be_bytes().as_slice(),
                &[RECORD_CUSTOM],
                99u32.to_be_bytes().as_slice(),
                b"curto",
            ]
            .concat(),
            [0u32.to_be_bytes().as_slice(), &[RECORD_EMPTY]].concat(),
        ] {
            let packet = caller.encrypt_body(&body).unwrap();
            assert!(callee.open(&packet).is_err());
        }
        assert!(callee.drain_acks().is_empty());
    }

    #[test]
    fn controle_json_fio_capitalizado_e_legado() {
        let msg = ControlMessage::Candidates {
            candidates: vec![IceCandidate {
                sdp_string: "candidate:1 1 udp 2130706431 192.168.0.2 54321 typ host".to_string(),
            }],
        };
        let json = msg.to_json().unwrap();
        assert!(json.contains(r#""@type":"Candidates""#), "{json}");
        let parsed = ControlMessage::parse(&json).unwrap();
        assert_eq!(parsed, msg);
        if let ControlMessage::Candidates { candidates } = &parsed {
            let c = candidates[0].parse().unwrap();
            assert_eq!(c.port, 54321);
            assert_eq!(c.kind, "host");
            assert_eq!(c.protocol, "udp");
        } else {
            panic!("tipo errado");
        }
        // Legado minúsculo ainda parseia.
        let legacy =
            ControlMessage::parse(r#"{"@type":"mediaState","muted":true,"videoState":"active"}"#)
                .unwrap();
        assert!(matches!(
            legacy,
            ControlMessage::MediaState {
                muted: true,
                low_battery: false,
                ..
            }
        ));

        let setup = ControlMessage::InitialSetup {
            ufrag: "abcd".to_string(),
            pwd: "efghijklmnopqrstuvwx".to_string(),
            renomination: true,
            fingerprints: vec![Fingerprint::new_sha256("AA:BB", "active")],
        };
        let json = setup.to_json().unwrap();
        assert!(json.contains(r#""@type":"InitialSetup""#), "{json}");
        assert!(json.contains(r#""renomination":true"#), "{json}");
        assert!(!json.contains("ssrcs"), "{json}");
        assert_eq!(ControlMessage::parse(&json).unwrap(), setup);
        // Extras no parse são ignorados (ssrcs do formato antigo).
        let with_extra = ControlMessage::parse(
            r#"{"@type":"InitialSetup","ufrag":"u","pwd":"p","ssrcs":[1,2],
                "fingerprints":[{"hash":"sha-256","setup":"passive","fingerprint":"AA:BB"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            with_extra,
            ControlMessage::InitialSetup {
                renomination: false,
                ..
            }
        ));

        let state = ControlMessage::MediaState {
            muted: false,
            low_battery: true,
            video_state: "inactive".to_string(),
            screencast_state: "inactive".to_string(),
            video_rotation: 90,
        };
        let json = state.to_json().unwrap();
        assert!(json.contains(r#""@type":"MediaState""#), "{json}");
        assert!(json.contains(r#""lowBattery":true"#), "{json}");
        assert!(json.contains(r#""screencastState":"inactive""#), "{json}");
        assert!(json.contains(r#""videoRotation":90"#), "{json}");
        assert_eq!(ControlMessage::parse(&json).unwrap(), state);

        let future = ControlMessage::parse(r#"{"@type":"AlgoNovo","x":1}"#).unwrap();
        assert!(matches!(future, ControlMessage::Unknown(_)));
        assert_eq!(future.to_json().unwrap(), r#"{"@type":"AlgoNovo","x":1}"#);
    }

    #[test]
    fn audio_content_forma_do_fio_e_helpers() {
        let content = audio_content(0x1122_3344);
        assert_eq!(content.ssrc_u32(), Some(0x1122_3344));
        assert_eq!(content.opus_payload_type(), Some(111));
        assert_eq!(content.audio_level_ext_id(), None);

        let msg = ControlMessage::NegotiateChannels {
            exchange_id: "424242".to_string(),
            contents: vec![content],
        };
        let json = msg.to_json().unwrap();
        for needle in [
            r#""@type":"NegotiateChannels""#,
            r#""exchangeId":"424242""#,
            r#""type":"audio""#,
            r#""ssrc":"287454020""#,
            r#""payloadTypes":[{"channels":2,"clockrate":48000"#,
            r#""id":111,"name":"opus""#,
            r#""feedbackTypes":[{"subtype":"","type":"transport-cc"}]"#,
            r#""minptime":"10""#,
            r#""useinbandfec":"1""#,
            r#""rtpExtensions":[{"id":2,"uri":"http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time"},{"id":3,"uri":"http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01"}]"#,
        ] {
            assert!(json.contains(needle), "faltou {needle} em {json}");
        }
        assert!(!json.contains("ssrcGroups"), "{json}");
        assert_eq!(ControlMessage::parse(&json).unwrap(), msg);

        // Conteúdo do peer com ssrcGroups e audio-level: helpers leem.
        let peer: ChannelContent = serde_json::from_value(json!({
            "type": "audio", "ssrc": "999",
            "ssrcGroups": [{"semantics": "FID", "ssrcs": ["999", "1000"]}],
            "payloadTypes": [{"id": 109, "name": "opus", "clockrate": 48000,
                              "channels": 2,
                              "feedbackTypes": [{"type": "transport-cc", "subtype": ""}]}],
            "rtpExtensions": [{"id": 1, "uri": "urn:ietf:params:rtp-hdrext:ssrc-audio-level"}]
        }))
        .unwrap();
        assert_eq!(peer.ssrc_u32(), Some(999));
        assert_eq!(peer.opus_payload_type(), Some(109));
        assert_eq!(peer.audio_level_ext_id(), Some(1));
        assert_eq!(peer.ssrc_groups[0].ssrcs, vec!["999", "1000"]);
    }

    #[test]
    fn negociacao_offer_answer_e_glare() {
        let mut alice = ChannelNegotiation::new();
        let mut bob = ChannelNegotiation::new();
        let offer = alice.propose(1111).unwrap();
        // Proposta é uma vez só.
        assert!(alice.propose(1111).is_none());
        let (reply, ready) = bob.apply_remote(&offer, 2222);
        assert!(ready);
        assert_eq!(bob.peer_audio_ssrc(), Some(1111));
        assert_eq!(bob.peer_opus_pt(), Some(111));
        let reply = reply.unwrap();
        // Reply carrega o exchangeId da proposta.
        let (
            ControlMessage::NegotiateChannels { exchange_id: a, .. },
            ControlMessage::NegotiateChannels { exchange_id: b, .. },
        ) = (&offer, &reply)
        else {
            panic!("tipo errado");
        };
        assert_eq!(a, b);
        // Resposta ao nosso exchangeId: sem reply, pronta.
        let (none, ready) = alice.apply_remote(&reply, 1111);
        assert!(none.is_none() && ready);
        assert_eq!(alice.peer_audio_ssrc(), Some(2222));
        assert_eq!(alice.peer_opus_pt(), Some(111));
        assert_eq!(alice.peer_audio_level_ext(), None);
        // Glare: os dois propõem ao mesmo tempo; cada um responde à
        // proposta alheia e fecha ao receber a resposta da sua.
        let mut alice = ChannelNegotiation::new();
        let mut bob = ChannelNegotiation::new();
        let offer_a = alice.propose(1111).unwrap();
        let offer_b = bob.propose(2222).unwrap();
        let (reply_b, ready) = bob.apply_remote(&offer_a, 2222);
        assert!(ready);
        let (reply_a, ready) = alice.apply_remote(&offer_b, 1111);
        assert!(ready);
        let (none, ready) = alice.apply_remote(&reply_b.unwrap(), 1111);
        assert!(none.is_none() && ready);
        let (none, ready) = bob.apply_remote(&reply_a.unwrap(), 2222);
        assert!(none.is_none() && ready);
        assert_eq!(alice.peer_audio_ssrc(), Some(2222));
        assert_eq!(bob.peer_audio_ssrc(), Some(1111));

        // Mensagem de outro tipo não mexe na negociação.
        let other = ControlMessage::Candidates { candidates: vec![] };
        assert_eq!(alice.apply_remote(&other, 1111), (None, false));
    }

    #[test]
    fn negociacao_audio_e_video() {
        let mut alice = ChannelNegotiation::new();
        alice.set_local_video(2000, 2001);
        let mut bob = ChannelNegotiation::new();
        bob.set_local_video(3000, 3001);
        let proposal = alice.propose(1000).unwrap();
        // JSON do fio: contents audio+video, FID com strings.
        let json = proposal.to_json().unwrap();
        let parsed = ControlMessage::parse(&json).unwrap();
        let (reply, ready) = bob.apply_remote(&parsed, 1500);
        assert!(ready);
        assert_eq!(bob.peer_audio_ssrc(), Some(1000));
        assert_eq!(bob.peer_video_ssrc(), Some(2000));
        assert_eq!(bob.peer_video_rtx_ssrc(), Some(2001));
        assert_eq!(bob.peer_vp8_pt(), Some(96));
        assert_eq!(bob.peer_vp9_pt(), Some(98));
        let (none, ready) = alice.apply_remote(&reply.unwrap(), 1000);
        assert!(ready && none.is_none());
        assert_eq!(alice.peer_video_ssrc(), Some(3000));
        assert_eq!(alice.peer_video_rtx_ssrc(), Some(3001));
        assert!(!alice.peer_video_extensions().is_empty());
    }
}

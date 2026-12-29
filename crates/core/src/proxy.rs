//! Proxy de verdade no transporte MTProto: SOCKS5, HTTP CONNECT e
//! MTProxy (obfuscated2 com secret `dd`/`ee`/plain + fake-TLS).
//!
//! Por que um relay local? O `SenderPool` do grammers conecta direto
//! no IP do DC (a feature `proxy` dele só faz SOCKS5 e puxa
//! tokio-socks + hickory-resolver). Em vez de fork, o core:
//!
//! 1. sobe listeners loopback, um por DC (1..=5);
//! 2. envolve a sessão ([`ProxySession`]) para `dc_option()` devolver
//!    `127.0.0.1:<porta do relay>` — a sessão em disco guarda sempre
//!    o endereço real do DC e a auth key;
//! 3. o relay, sabendo qual DC é pela porta, disca o proxy real
//!    (SOCKS5/HTTP CONNECT até o DC, ou MTProxy) e faz pipe.
//!
//! Para MTProxy a cifra obfuscated2 mora no transporte
//! ([`MtProxyTransport`], via `ConnectionParams::transport`), porque
//! o padding do modo `dd` só pode ser aparado por quem conhece o
//! payload MTProto. O relay só corrige o `dc_id` dentro do init de
//! 64 bytes (a factory do transporte não sabe o DC da conexão).
//!
//! Nada aqui usa C: AES-CTR é nosso sobre o `aes` (RustCrypto, já na
//! árvore), SHA-256/HMAC idem, sockets são tokio.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use grammers_mtproto::transport::{Error as TransportError, Transport, UnpackedOffset};
use grammers_mtproto::DequeBuffer;
use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::session::{FileSession, FileSessionError};

/// DCs conhecidos (mesmos endereços estáticos do grammers-session),
/// usados como alvo do relay/probe antes do `help.getConfig`.
pub const KNOWN_DCS: [(i32, [u8; 4]); 5] = [
    (1, [149, 154, 175, 53]),
    (2, [149, 154, 167, 41]),
    (3, [149, 154, 175, 100]),
    (4, [149, 154, 167, 92]),
    (5, [91, 108, 56, 104]),
];

pub fn known_dc_addr(dc_id: i32) -> Option<SocketAddr> {
    KNOWN_DCS
        .iter()
        .find(|(id, _)| *id == dc_id)
        .map(|(_, ip)| SocketAddr::from((Ipv4Addr::from(*ip), 443)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    Socks5,
    Http,
    MtProxy,
}

impl ProxyKind {
    pub fn label(self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "SOCKS5",
            ProxyKind::Http => "HTTP",
            ProxyKind::MtProxy => "MTProxy",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "socks5" | "socks" => Some(ProxyKind::Socks5),
            "http" | "https" => Some(ProxyKind::Http),
            "mtproxy" | "mtproto" => Some(ProxyKind::MtProxy),
            _ => None,
        }
    }
}

/// Configuração de proxy vinda da UI. `password` é a senha do
/// SOCKS5/HTTP ou o secret do MTProxy — nunca logar (Debug redige).
#[derive(Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// Se a conexão via proxy falhar, tentar direto (declarado na UI).
    #[serde(default)]
    pub fallback_direct: bool,
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field(
                "password",
                &if self.password.is_empty() {
                    "<vazio>"
                } else {
                    "<redigido>"
                },
            )
            .field("fallback_direct", &self.fallback_direct)
            .finish()
    }
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("proxy sem servidor".into());
        }
        if self.port == 0 {
            return Err("proxy sem porta".into());
        }
        if self.kind == ProxyKind::MtProxy {
            parse_secret(&self.password)?;
        }
        if self.username.len() > 255 || self.password.len() > 255 && self.kind != ProxyKind::MtProxy
        {
            return Err("usuário/senha do proxy longos demais (máx. 255)".into());
        }
        Ok(())
    }

    pub fn describe(&self) -> String {
        format!("{} {}:{}", self.kind.label(), self.host.trim(), self.port)
    }
}

/// Modo de framing que o secret do MTProxy seleciona.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretMode {
    /// 16 bytes sem prefixo: abridged obfuscated (tag efefefef).
    Abridged,
    /// `ee` + 16 bytes: intermediate obfuscated (tag eeeeeeee).
    Intermediate,
    /// `dd` + 16 bytes: padded intermediate (tag dddddddd).
    Padded,
    /// `ee` + 16 bytes + domínio: fake-TLS (ClientHello com SNI).
    FakeTls { domain: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MtSecret {
    pub key: [u8; 16],
    pub mode: SecretMode,
}

impl MtSecret {
    pub fn tag(&self) -> [u8; 4] {
        match self.mode {
            SecretMode::Abridged => [0xef, 0xef, 0xef, 0xef],
            SecretMode::Intermediate | SecretMode::FakeTls { .. } => [0xee, 0xee, 0xee, 0xee],
            SecretMode::Padded => [0xdd, 0xdd, 0xdd, 0xdd],
        }
    }
}

/// Aceita secret em hex (forma usual dos links tg://proxy) ou
/// base64/base64url (forma que alguns painéis distribuem).
pub fn parse_secret(text: &str) -> Result<MtSecret, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("MTProxy sem secret".into());
    }
    let bytes = decode_hex(text)
        .or_else(|| decode_base64(text))
        .ok_or_else(|| "secret do MTProxy não é hex nem base64 válido".to_string())?;
    secret_from_bytes(&bytes)
}

pub fn secret_from_bytes(bytes: &[u8]) -> Result<MtSecret, String> {
    let key_of = |slice: &[u8]| -> [u8; 16] {
        let mut key = [0u8; 16];
        key.copy_from_slice(slice);
        key
    };
    match bytes.len() {
        16 => Ok(MtSecret {
            key: key_of(bytes),
            mode: SecretMode::Abridged,
        }),
        17.. => match bytes[0] {
            0xdd if bytes.len() == 17 => Ok(MtSecret {
                key: key_of(&bytes[1..17]),
                mode: SecretMode::Padded,
            }),
            0xee if bytes.len() == 17 => Ok(MtSecret {
                key: key_of(&bytes[1..17]),
                mode: SecretMode::Intermediate,
            }),
            0xee => {
                let domain = std::str::from_utf8(&bytes[17..])
                    .map_err(|_| "domínio do secret ee não é UTF-8".to_string())?
                    .trim()
                    .to_string();
                if domain.is_empty()
                    || !domain
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                {
                    return Err("domínio do secret ee inválido".into());
                }
                Ok(MtSecret {
                    key: key_of(&bytes[1..17]),
                    mode: SecretMode::FakeTls { domain },
                })
            }
            _ => Err("secret do MTProxy deve ter 16 bytes, ou dd/ee + 16 bytes".into()),
        },
        _ => Err("secret do MTProxy deve ter 16 bytes, ou dd/ee + 16 bytes".into()),
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.strip_prefix("0x").unwrap_or(text);
    if !text.len().is_multiple_of(2) || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let clean: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
    if clean.is_empty() || clean.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::new();
    for chunk in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            acc |= val(*b)? << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------
// AES-256-CTR próprio (contador big-endian de 128 bits, como manda o
// obfuscated2). O `ctr` já está na árvore, mas seek/offset p/ o patch
// do dc_id no relay fica trivial com a implementação explícita.
// ---------------------------------------------------------------------

pub struct Ctr256 {
    cipher: aes::Aes256,
    counter: u128,
    keystream: [u8; 16],
    pos: usize,
}

impl Ctr256 {
    pub fn new(key: &[u8; 32], iv: &[u8; 16]) -> Self {
        Self {
            cipher: aes::Aes256::new(&Array::from(*key)),
            counter: u128::from_be_bytes(*iv),
            keystream: [0; 16],
            pos: 16,
        }
    }

    pub fn apply(&mut self, buf: &mut [u8]) {
        for byte in buf.iter_mut() {
            if self.pos >= 16 {
                let mut block = Array::from(self.counter.to_be_bytes());
                self.cipher.encrypt_block(&mut block);
                self.keystream.copy_from_slice(&block);
                self.counter = self.counter.wrapping_add(1);
                self.pos = 0;
            }
            *byte ^= self.keystream[self.pos];
            self.pos += 1;
        }
    }

    /// Keystream num offset absoluto do fluxo (p/ patch do init).
    pub fn keystream_at(key: &[u8; 32], iv: &[u8; 16], offset: usize, out: &mut [u8]) {
        let mut ctr = Self::new(key, iv);
        ctr.counter = ctr.counter.wrapping_add((offset / 16) as u128);
        ctr.pos = 16;
        let skip = offset % 16;
        let mut sink = [0u8; 16];
        ctr.apply(&mut sink[..skip]);
        ctr.apply(out);
    }
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        key_block[..32].copy_from_slice(&sha256(&[key]));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    sha256(&[&opad, &sha256(&[&ipad, msg])])
}

fn random_bytes(buf: &mut [u8]) {
    // getrandom já é dependência do core (secret chats).
    let _ = getrandom::fill(buf);
}

// ---------------------------------------------------------------------
// Transporte MTProxy (obfuscated2 + secret)
// ---------------------------------------------------------------------

const FORBIDDEN_FIRST: [[u8; 4]; 7] = [
    *b"HEAD",
    *b"POST",
    *b"GET ",
    *b"OPTI",
    [0x16, 0x03, 0x01, 0x02],
    [0xdd, 0xdd, 0xdd, 0xdd],
    [0xee, 0xee, 0xee, 0xee],
];

/// Deriva (chave, iv) de um sentido a partir do init de 64 bytes.
/// `reversed` = sentido servidor→cliente (init invertido).
fn derive(init: &[u8; 64], secret_key: &[u8; 16], reversed: bool) -> ([u8; 32], [u8; 16]) {
    let mut material = *init;
    if reversed {
        material.reverse();
    }
    let key = sha256(&[&material[8..40], secret_key]);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&material[40..56]);
    (key, iv)
}

/// Gera o init de 64 bytes já com a cauda (tag + dc_id) cifrada e
/// devolve os CTRs posicionados após os 64 bytes do init.
fn make_init(secret: &MtSecret, dc_id: i16) -> ([u8; 64], Ctr256, Ctr256) {
    let mut init = [0u8; 64];
    loop {
        random_bytes(&mut init);
        if init[0] != 0xef
            && init[4..8] != [0; 4]
            && !FORBIDDEN_FIRST.iter().any(|f| f == &init[..4])
        {
            break;
        }
    }
    init[56..60].copy_from_slice(&secret.tag());
    init[60..62].copy_from_slice(&dc_id.to_le_bytes());
    let (tx_key, tx_iv) = derive(&init, &secret.key, false);
    let (rx_key, rx_iv) = derive(&init, &secret.key, true);
    let mut tx = Ctr256::new(&tx_key, &tx_iv);
    let mut encrypted = init;
    tx.apply(&mut encrypted);
    init[56..64].copy_from_slice(&encrypted[56..64]);
    (init, tx, Ctr256::new(&rx_key, &rx_iv))
}

/// Corrige o dc_id dentro de um init já gerado (relay): decifra a
/// cauda com o keystream do offset 56, troca os 2 bytes, recifra.
pub fn patch_init_dc(init: &mut [u8; 64], secret: &MtSecret, dc_id: i16) {
    let (tx_key, tx_iv) = derive(init, &secret.key, false);
    let mut tail = [0u8; 8];
    tail.copy_from_slice(&init[56..64]);
    let mut plain = tail;
    let mut ks = [0u8; 8];
    Ctr256::keystream_at(&tx_key, &tx_iv, 56, &mut ks);
    for i in 0..8 {
        plain[i] ^= ks[i];
    }
    plain[4..6].copy_from_slice(&dc_id.to_le_bytes());
    for i in 0..8 {
        tail[i] = plain[i] ^ ks[i];
    }
    init[56..64].copy_from_slice(&tail);
}

/// Lê tag/dc de um init (lado servidor do mock e diagnóstico).
pub fn read_init(init: &[u8; 64], secret: &MtSecret) -> ([u8; 4], i16) {
    let (tx_key, tx_iv) = derive(init, &secret.key, false);
    let mut ks = [0u8; 8];
    Ctr256::keystream_at(&tx_key, &tx_iv, 56, &mut ks);
    let mut plain = [0u8; 8];
    for i in 0..8 {
        plain[i] = init[56 + i] ^ ks[i];
    }
    (
        plain[..4].try_into().unwrap_or([0; 4]),
        i16::from_le_bytes([plain[4], plain[5]]),
    )
}

/// Transporte do grammers falando obfuscated2 com secret. O dc_id do
/// init nasce 0 quando quem cria é a factory do SenderPool; o relay
/// corrige antes de entregar ao MTProxy.
pub struct MtProxyTransport {
    mode: SecretMode,
    head: Option<[u8; 64]>,
    tx: Ctr256,
    rx: Ctr256,
    decrypt_tail: usize,
}

impl MtProxyTransport {
    pub fn new(secret: &MtSecret, dc_id: i16) -> Self {
        let (init, tx, rx) = make_init(secret, dc_id);
        Self {
            mode: secret.mode.clone(),
            head: Some(init),
            tx,
            rx,
            decrypt_tail: 0,
        }
    }
}

impl Transport for MtProxyTransport {
    fn pack(&mut self, buffer: &mut DequeBuffer<u8>) {
        let payload_len = buffer.len();
        match self.mode {
            SecretMode::Abridged => {
                let words = payload_len / 4;
                if words < 127 {
                    buffer.extend_front(&[words as u8]);
                } else {
                    buffer.extend_front(&(0x7f | ((words as u32) << 8)).to_le_bytes());
                }
            }
            SecretMode::Padded => {
                let mut pad = [0u8; 1];
                random_bytes(&mut pad);
                let pad_len = (pad[0] % 16) as usize;
                if pad_len > 0 {
                    let mut padding = vec![0u8; pad_len];
                    random_bytes(&mut padding);
                    buffer.extend_back(&padding);
                }
                let total = (payload_len + pad_len) as i32;
                buffer.extend_front(&total.to_le_bytes());
            }
            SecretMode::Intermediate | SecretMode::FakeTls { .. } => {
                buffer.extend_front(&(payload_len as i32).to_le_bytes());
            }
        }
        self.tx.apply(buffer.as_mut());
        if let Some(head) = self.head.take() {
            buffer.extend_front(&head);
        }
    }

    fn unpack(&mut self, buffer: &mut [u8]) -> Result<UnpackedOffset, TransportError> {
        if buffer.len() < self.decrypt_tail {
            return Err(TransportError::BadLen { got: -1 });
        }
        self.rx.apply(&mut buffer[self.decrypt_tail..]);
        self.decrypt_tail = buffer.len();
        let result = unpack_frame(&self.mode, buffer);
        if let Ok(offset) = &result {
            self.decrypt_tail -= offset.next_offset;
        }
        result
    }
}

/// Desmonta um frame já decifrado. No modo padded apara o padding:
/// payload cifrado MTProto tem `len % 16 == 8` (auth_key_id 8 +
/// msg_key 16 + múltiplo de 16) e o plain declara o tamanho no
/// offset 16 — com padding < 16 o resíduo resolve sem ambiguidade.
pub fn unpack_frame(mode: &SecretMode, buffer: &[u8]) -> Result<UnpackedOffset, TransportError> {
    match mode {
        SecretMode::Abridged => {
            if buffer.is_empty() {
                return Err(TransportError::MissingBytes);
            }
            let (header_len, words) = if buffer[0] < 127 {
                (1usize, buffer[0] as usize)
            } else {
                if buffer.len() < 4 {
                    return Err(TransportError::MissingBytes);
                }
                (
                    4usize,
                    (u32::from_le_bytes(buffer[..4].try_into().unwrap_or([0; 4])) >> 8) as usize,
                )
            };
            let len = words * 4;
            if buffer.len() < header_len + len {
                return Err(TransportError::MissingBytes);
            }
            if header_len == 1 && len >= 4 {
                let data = i32::from_le_bytes(buffer[1..5].try_into().unwrap_or([0; 4]));
                if data < 0 {
                    return Err(TransportError::BadStatus {
                        status: data.unsigned_abs(),
                    });
                }
            }
            Ok(UnpackedOffset {
                data_range: header_len..header_len + len,
                next_offset: header_len + len,
            })
        }
        _ => {
            if buffer.len() < 4 {
                return Err(TransportError::MissingBytes);
            }
            let len = i32::from_le_bytes(buffer[..4].try_into().unwrap_or([0; 4]));
            if len < 0 {
                return Err(TransportError::BadStatus {
                    status: len.unsigned_abs(),
                });
            }
            let len = len as usize;
            if buffer.len() < 4 + len {
                return Err(TransportError::MissingBytes);
            }
            let mut data_len = len;
            if matches!(mode, SecretMode::Padded) && len >= 20 {
                let payload = &buffer[4..4 + len];
                if payload[..8] == [0; 8] {
                    // Plain: auth_key_id(8) + msg_id(8) + len(4) + dados.
                    let declared =
                        u32::from_le_bytes(payload[16..20].try_into().unwrap_or([0; 4])) as usize;
                    if 20 + declared <= len {
                        data_len = 20 + declared;
                    }
                } else {
                    // Cifrado: maior comprimento <= len com resíduo 8 mod 16.
                    let rem = (len % 16 + 16 - 8) % 16;
                    if rem < len {
                        data_len = len - rem;
                    }
                }
            }
            if data_len == 4 {
                let data = i32::from_le_bytes(buffer[4..8].try_into().unwrap_or([0; 4]));
                if data < 0 {
                    return Err(TransportError::BadStatus {
                        status: data.unsigned_abs(),
                    });
                }
            }
            Ok(UnpackedOffset {
                data_range: 4..4 + data_len,
                next_offset: 4 + len,
            })
        }
    }
}

// ---------------------------------------------------------------------
// Discagem: SOCKS5 / HTTP CONNECT / MTProxy (+ fake-TLS)
// ---------------------------------------------------------------------

const DIAL_TIMEOUT: Duration = Duration::from_secs(15);

async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    tokio::net::lookup_host((host, port))
        .await
        .map(|addrs| addrs.collect())
        .map_err(|e| format!("resolver {host}: {e}"))
}

async fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = resolve(host, port).await?;
    let mut last_err = String::from("sem endereços");
    for addr in addrs {
        match tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(e)) => last_err = format!("conectar {addr}: {e}"),
            Err(_) => last_err = format!("conectar {addr}: timeout"),
        }
    }
    Err(last_err)
}

/// SOCKS5 (RFC 1928) + auth usuário/senha (RFC 1929). Alvo por IP
/// (o DC já é IP; hostname também é suportado p/ o probe).
pub async fn socks5_connect(config: &ProxyConfig, target: SocketAddr) -> Result<TcpStream, String> {
    let mut stream = tcp_connect(&config.host, config.port).await?;
    let has_auth = !config.username.is_empty();
    let greeting: &[u8] = if has_auth {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream
        .write_all(greeting)
        .await
        .map_err(|e| format!("SOCKS5 saudação: {e}"))?;
    let mut reply = [0u8; 2];
    read_exact_timeout(&mut stream, &mut reply, "SOCKS5 saudação").await?;
    if reply[0] != 0x05 {
        return Err(format!("SOCKS5: versão inesperada {}", reply[0]));
    }
    match reply[1] {
        0x00 => {}
        0x02 => {
            let user = config.username.as_bytes();
            let pass = config.password.as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5: usuário/senha longos demais".into());
            }
            let mut auth = vec![0x01, user.len() as u8];
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            stream
                .write_all(&auth)
                .await
                .map_err(|e| format!("SOCKS5 auth: {e}"))?;
            let mut auth_reply = [0u8; 2];
            read_exact_timeout(&mut stream, &mut auth_reply, "SOCKS5 auth").await?;
            if auth_reply[1] != 0x00 {
                return Err("SOCKS5: usuário/senha recusados".into());
            }
        }
        0xff => return Err("SOCKS5: nenhum método de auth aceito".into()),
        other => return Err(format!("SOCKS5: método inesperado {other}")),
    }
    let mut request = vec![0x05, 0x01, 0x00];
    match target.ip() {
        IpAddr::V4(ip) => {
            request.push(0x01);
            request.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            request.push(0x04);
            request.extend_from_slice(&ip.octets());
        }
    }
    request.extend_from_slice(&target.port().to_be_bytes());
    stream
        .write_all(&request)
        .await
        .map_err(|e| format!("SOCKS5 CONNECT: {e}"))?;
    let mut head = [0u8; 4];
    read_exact_timeout(&mut stream, &mut head, "SOCKS5 CONNECT").await?;
    if head[1] != 0x00 {
        return Err(format!("SOCKS5: CONNECT recusado (código {})", head[1]));
    }
    // Consome o endereço de bind da resposta.
    let addr_len = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            read_exact_timeout(&mut stream, &mut len, "SOCKS5 CONNECT").await?;
            len[0] as usize
        }
        other => return Err(format!("SOCKS5: ATYP inesperado {other}")),
    };
    let mut rest = vec![0u8; addr_len + 2];
    read_exact_timeout(&mut stream, &mut rest, "SOCKS5 CONNECT").await?;
    Ok(stream)
}

/// HTTP CONNECT com Proxy-Authorization Basic opcional.
pub async fn http_connect(config: &ProxyConfig, target: SocketAddr) -> Result<TcpStream, String> {
    let mut stream = tcp_connect(&config.host, config.port).await?;
    let authority = match target.ip() {
        IpAddr::V6(ip) => format!("[{ip}]:{}", target.port()),
        IpAddr::V4(ip) => format!("{ip}:{}", target.port()),
    };
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if !config.username.is_empty() {
        let creds = format!("{}:{}", config.username, config.password);
        request.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64_encode(creds.as_bytes())
        ));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| format!("HTTP CONNECT: {e}"))?;
    // Lê o cabeçalho da resposta até CRLFCRLF (com teto).
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        if buf.len() > 16 * 1024 {
            return Err("HTTP CONNECT: resposta grande demais".into());
        }
        let n = tokio::time::timeout(DIAL_TIMEOUT, stream.read(&mut byte))
            .await
            .map_err(|_| "HTTP CONNECT: timeout".to_string())?
            .map_err(|e| format!("HTTP CONNECT: {e}"))?;
        if n == 0 {
            return Err("HTTP CONNECT: proxy fechou a conexão".into());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let status = text.lines().next().unwrap_or_default().to_string();
    let code: u32 = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    if code != 200 {
        return Err(format!("HTTP CONNECT recusado: {status}"));
    }
    Ok(stream)
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let acc = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(TABLE[(acc >> 18) as usize & 63] as char);
        out.push(TABLE[(acc >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(acc >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[acc as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

async fn read_exact_timeout(
    stream: &mut TcpStream,
    buf: &mut [u8],
    what: &str,
) -> Result<(), String> {
    tokio::time::timeout(DIAL_TIMEOUT, stream.read_exact(buf))
        .await
        .map_err(|_| format!("{what}: timeout"))?
        .map_err(|e| format!("{what}: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------
// Fake-TLS (secret ee + domínio), esquema do MTProxy oficial/mtg:
// ClientHello com SNI do domínio e `random` = HMAC-SHA256(secret,
// hello com random zerado), últimos 4 bytes XOR timestamp. Depois do
// voo do servidor, o fluxo obfuscated2 vai em records ApplicationData.
// ---------------------------------------------------------------------

pub fn build_client_hello(secret_key: &[u8; 16], domain: &str, timestamp: u32) -> Vec<u8> {
    let mut session_id = [0u8; 32];
    random_bytes(&mut session_id);
    let mut key_share = [0u8; 32];
    random_bytes(&mut key_share);

    let mut extensions = Vec::new();
    let mut ext = |kind: u16, body: &[u8]| {
        extensions.extend_from_slice(&kind.to_be_bytes());
        extensions.extend_from_slice(&(body.len() as u16).to_be_bytes());
        extensions.extend_from_slice(body);
    };
    // server_name
    let mut sni = Vec::new();
    sni.extend_from_slice(&((domain.len() + 3) as u16).to_be_bytes());
    sni.push(0);
    sni.extend_from_slice(&(domain.len() as u16).to_be_bytes());
    sni.extend_from_slice(domain.as_bytes());
    ext(0x0000, &sni);
    // ec_point_formats
    ext(0x000b, &[1, 0]);
    // supported_groups: x25519, secp256r1, secp384r1
    ext(0x000a, &[0, 6, 0, 0x1d, 0, 0x17, 0, 0x18]);
    // session_ticket (vazio)
    ext(0x0023, &[]);
    // signature_algorithms
    ext(
        0x000d,
        &[
            0, 20, 0x04, 0x03, 0x08, 0x04, 0x04, 0x01, 0x05, 0x03, 0x08, 0x05, 0x05, 0x01, 0x08,
            0x06, 0x06, 0x01, 0x02, 0x01,
        ],
    );
    // supported_versions: TLS 1.3, 1.2
    ext(0x002b, &[4, 0x03, 0x04, 0x03, 0x03]);
    // psk_key_exchange_modes: psk_dhe_ke
    ext(0x002d, &[1, 1]);
    // key_share: x25519
    let mut ks = Vec::new();
    ks.extend_from_slice(&36u16.to_be_bytes());
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(&key_share);
    ext(0x0033, &ks);

    let cipher_suites: [u8; 6] = [0x13, 0x01, 0x13, 0x02, 0x13, 0x03];
    let mut hello = Vec::new();
    hello.extend_from_slice(&[0x03, 0x03]); // legacy_version
    let random_offset = hello.len();
    hello.extend_from_slice(&[0u8; 32]); // random (preenchido abaixo)
    hello.push(32);
    hello.extend_from_slice(&session_id);
    hello.extend_from_slice(&(cipher_suites.len() as u16).to_be_bytes());
    hello.extend_from_slice(&cipher_suites);
    hello.extend_from_slice(&[1, 0]); // compression: null
    hello.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
    hello.extend_from_slice(&extensions);

    // Handshake header + record header.
    let mut record = Vec::with_capacity(hello.len() + 9);
    record.extend_from_slice(&[0x16, 0x03, 0x01]);
    record.extend_from_slice(&((hello.len() + 4) as u16).to_be_bytes());
    record.push(0x01);
    record.extend_from_slice(&(hello.len() as u32).to_be_bytes()[1..]);
    record.extend_from_slice(&hello);

    let digest = hmac_sha256(secret_key, &record);
    let random_at = 5 + 4 + random_offset;
    record[random_at..random_at + 28].copy_from_slice(&digest[..28]);
    let tail = u32::from_le_bytes(digest[28..32].try_into().unwrap_or([0; 4])) ^ timestamp;
    record[random_at + 28..random_at + 32].copy_from_slice(&tail.to_le_bytes());
    record
}

/// Confere o HMAC de um ClientHello/ServerHello fake-TLS (mock e
/// diagnóstico): devolve o timestamp embutido se o HMAC confere.
pub fn verify_fake_tls_random(secret_key: &[u8; 16], record: &[u8]) -> Option<u32> {
    // random fica em record[11..43] (5 record + 4 handshake + 2 versão).
    if record.len() < 43 {
        return None;
    }
    let mut zeroed = record.to_vec();
    let random: Vec<u8> = zeroed[11..43].to_vec();
    zeroed[11..43].fill(0);
    let digest = hmac_sha256(secret_key, &zeroed);
    if random[..28] != digest[..28] {
        return None;
    }
    Some(
        u32::from_le_bytes(random[28..32].try_into().ok()?)
            ^ u32::from_le_bytes(digest[28..32].try_into().ok()?),
    )
}

async fn read_tls_record(stream: &mut TcpStream) -> Result<(u8, Vec<u8>), String> {
    let mut head = [0u8; 5];
    read_exact_timeout(stream, &mut head, "fake-TLS record").await?;
    let len = u16::from_be_bytes([head[3], head[4]]) as usize;
    if len > 18 * 1024 {
        return Err("fake-TLS: record grande demais".into());
    }
    let mut body = vec![0u8; len];
    read_exact_timeout(stream, &mut body, "fake-TLS record").await?;
    Ok((head[0], body))
}

/// Handshake fake-TLS do cliente: manda ClientHello, consome o voo do
/// servidor (ServerHello + ChangeCipherSpec + ApplicationData) e
/// manda o nosso ChangeCipherSpec. Depois disso o chamador embrulha
/// o fluxo em records ApplicationData.
pub async fn fake_tls_handshake(
    stream: &mut TcpStream,
    secret_key: &[u8; 16],
    domain: &str,
) -> Result<(), String> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let hello = build_client_hello(secret_key, domain, timestamp);
    stream
        .write_all(&hello)
        .await
        .map_err(|e| format!("fake-TLS ClientHello: {e}"))?;
    // Voo do servidor: ServerHello, depois CCS e/ou AppData até o
    // primeiro AppData (o voo cifrado falso). Teto de records p/ não
    // pendurar num servidor que não é MTProxy.
    let mut seen_app_data = false;
    for i in 0..8 {
        let (kind, body) = read_tls_record(stream).await?;
        match kind {
            0x16 if i == 0 => {
                // ServerHello: o random também carrega HMAC no mtg;
                // se não conferir, o servidor não conhece o secret.
                let mut record = vec![0x16, 0x03, 0x03];
                record.extend_from_slice(&(body.len() as u16).to_be_bytes());
                record.extend_from_slice(&body);
                if verify_fake_tls_random(secret_key, &record).is_none() {
                    return Err(
                        "fake-TLS: ServerHello sem HMAC do secret (proxy/domínio errado?)".into(),
                    );
                }
            }
            0x14 => {} // ChangeCipherSpec
            0x17 => {
                seen_app_data = true;
                break;
            }
            other => return Err(format!("fake-TLS: record inesperado {other:#x}")),
        }
    }
    if !seen_app_data {
        return Err("fake-TLS: servidor não completou o voo".into());
    }
    stream
        .write_all(&[0x14, 0x03, 0x03, 0x00, 0x01, 0x01])
        .await
        .map_err(|e| format!("fake-TLS CCS: {e}"))?;
    Ok(())
}

pub fn tls_app_record(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.extend_from_slice(&[0x17, 0x03, 0x03]);
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

// ---------------------------------------------------------------------
// Relay local por DC + sessão que aponta p/ ele
// ---------------------------------------------------------------------

type DcTargets = Arc<RwLock<HashMap<i32, SocketAddr>>>;

/// Relay loopback: um listener por DC. Vive enquanto o SenderPool
/// viver; `shutdown` aborta os accept loops.
pub struct ProxyRelay {
    ports: HashMap<i32, u16>,
    targets: DcTargets,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ProxyRelay {
    pub async fn start(config: ProxyConfig) -> Result<Self, String> {
        config.validate()?;
        let targets: DcTargets = Arc::new(RwLock::new(
            KNOWN_DCS
                .iter()
                .filter_map(|(id, _)| known_dc_addr(*id).map(|addr| (*id, addr)))
                .collect(),
        ));
        let mut ports = HashMap::new();
        let mut tasks = Vec::new();
        for (dc_id, _) in KNOWN_DCS {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(|e| format!("relay DC{dc_id}: {e}"))?;
            let port = listener
                .local_addr()
                .map_err(|e| format!("relay DC{dc_id}: {e}"))?
                .port();
            ports.insert(dc_id, port);
            let config = config.clone();
            let targets = Arc::clone(&targets);
            tasks.push(tokio::spawn(async move {
                while let Ok((client, _)) = listener.accept().await {
                    {
                        let config = config.clone();
                        let target = targets
                            .read()
                            .ok()
                            .and_then(|map| map.get(&dc_id).copied())
                            .or_else(|| known_dc_addr(dc_id));
                        tokio::spawn(async move {
                            if let Some(target) = target {
                                let _ = relay_connection(client, &config, dc_id, target).await;
                            }
                        });
                    }
                }
            }));
        }
        Ok(Self {
            ports,
            targets,
            tasks,
        })
    }

    pub fn port_for(&self, dc_id: i32) -> Option<u16> {
        self.ports.get(&dc_id).copied()
    }

    pub fn targets(&self) -> DcTargets {
        Arc::clone(&self.targets)
    }

    pub fn shutdown(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}

async fn relay_connection(
    mut client: TcpStream,
    config: &ProxyConfig,
    dc_id: i32,
    target: SocketAddr,
) -> Result<(), String> {
    let _ = client.set_nodelay(true);
    match config.kind {
        ProxyKind::Socks5 => {
            let mut upstream = socks5_connect(config, target).await?;
            tokio::io::copy_bidirectional(&mut client, &mut upstream)
                .await
                .map_err(|e| format!("relay SOCKS5: {e}"))?;
        }
        ProxyKind::Http => {
            let mut upstream = http_connect(config, target).await?;
            tokio::io::copy_bidirectional(&mut client, &mut upstream)
                .await
                .map_err(|e| format!("relay HTTP: {e}"))?;
        }
        ProxyKind::MtProxy => {
            let secret = parse_secret(&config.password)?;
            let mut upstream = tcp_connect(&config.host, config.port).await?;
            match &secret.mode {
                SecretMode::FakeTls { domain } => {
                    fake_tls_handshake(&mut upstream, &secret.key, domain).await?;
                    relay_fake_tls(client, upstream, &secret, dc_id).await?;
                }
                _ => {
                    // Primeiro bloco do cliente é o init de 64 bytes:
                    // corrige o dc_id antes de entregar ao proxy.
                    let mut init = [0u8; 64];
                    read_exact_timeout(&mut client, &mut init, "MTProxy init").await?;
                    patch_init_dc(&mut init, &secret, dc_id as i16);
                    upstream
                        .write_all(&init)
                        .await
                        .map_err(|e| format!("MTProxy init: {e}"))?;
                    tokio::io::copy_bidirectional(&mut client, &mut upstream)
                        .await
                        .map_err(|e| format!("relay MTProxy: {e}"))?;
                }
            }
        }
    }
    Ok(())
}

/// Pipe com embrulho/desembrulho de records ApplicationData e patch
/// do dc_id nos primeiros 64 bytes do fluxo do cliente.
async fn relay_fake_tls(
    client: TcpStream,
    upstream: TcpStream,
    secret: &MtSecret,
    dc_id: i32,
) -> Result<(), String> {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut upstream_read, mut upstream_write) = upstream.into_split();
    let secret = secret.clone();
    let to_upstream = tokio::spawn(async move {
        let mut head = [0u8; 64];
        if client_read.read_exact(&mut head).await.is_err() {
            return;
        }
        patch_init_dc(&mut head, &secret, dc_id as i16);
        if upstream_write
            .write_all(&tls_app_record(&head))
            .await
            .is_err()
        {
            return;
        }
        let mut buf = vec![0u8; 8192];
        loop {
            match client_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if upstream_write
                        .write_all(&tls_app_record(&buf[..n]))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = upstream_write.shutdown().await;
    });
    let to_client = tokio::spawn(async move {
        let mut head = [0u8; 5];
        loop {
            if upstream_read.read_exact(&mut head).await.is_err() {
                break;
            }
            let len = u16::from_be_bytes([head[3], head[4]]) as usize;
            if len > 18 * 1024 {
                break;
            }
            let mut body = vec![0u8; len];
            if upstream_read.read_exact(&mut body).await.is_err() {
                break;
            }
            // Só ApplicationData carrega MTProto; CCS/alert são do disfarce.
            if head[0] == 0x17 && client_write.write_all(&body).await.is_err() {
                break;
            }
        }
        let _ = client_write.shutdown().await;
    });
    let _ = tokio::join!(to_upstream, to_client);
    Ok(())
}

/// Sessão que mascara os endereços dos DCs com os do relay. A sessão
/// em disco nunca vê endereço de relay: `set_dc_option` com endereço
/// de relay só atualiza a auth key, preservando o endereço real; com
/// endereço real (update do `help.getConfig`) atualiza disco e o mapa
/// de alvos do relay.
pub struct ProxySession {
    inner: Arc<FileSession>,
    ports: HashMap<i32, u16>,
    targets: DcTargets,
}

impl ProxySession {
    pub fn new(inner: Arc<FileSession>, relay: &ProxyRelay) -> Self {
        Self {
            inner,
            ports: relay.ports.clone(),
            targets: relay.targets(),
        }
    }

    fn is_relay_addr(&self, dc_id: i32, addr: &SocketAddrV4) -> bool {
        addr.ip() == &Ipv4Addr::LOCALHOST && self.ports.get(&dc_id) == Some(&addr.port())
    }
}

impl Session for ProxySession {
    type Error = FileSessionError;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        self.inner.home_dc_id()
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.inner.set_home_dc_id(dc_id)
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        let Some(mut option) = self.inner.dc_option(dc_id)? else {
            return Ok(None);
        };
        if let Some(port) = self.ports.get(&dc_id) {
            // Alvo real do relay acompanha o que a sessão sabe.
            if let Ok(mut targets) = self.targets.write() {
                targets.insert(dc_id, SocketAddr::V4(option.ipv4));
            }
            option.ipv4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, *port);
            option.ipv6 = SocketAddrV6::new(Ipv4Addr::LOCALHOST.to_ipv6_mapped(), *port, 0, 0);
        }
        Ok(Some(option))
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            if self.is_relay_addr(dc_option.id, &dc_option.ipv4) {
                // Veio do SenderPool após conectar pelo relay: só a
                // auth key é nova; endereço real fica o da sessão.
                if let Some(mut stored) = self.inner.dc_option(dc_option.id)? {
                    stored.auth_key = dc_option.auth_key;
                    return self.inner.set_dc_option(&stored).await;
                }
                return Ok(());
            }
            if let Ok(mut targets) = self.targets.write() {
                targets.insert(dc_option.id, SocketAddr::V4(dc_option.ipv4));
            }
            self.inner.set_dc_option(&dc_option).await
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        self.inner.peer(peer)
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.inner.cache_peer(peer)
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        self.inner.updates_state()
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.inner.set_update_state(update)
    }
}

// ---------------------------------------------------------------------
// Probe: req_pq_multi de verdade pelo proxy até um DC
// ---------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ProxyProbe {
    pub latency_ms: u64,
    pub detail: String,
}

fn req_pq_plain() -> Vec<u8> {
    // auth_key_id=0, msg_id (tempo), len, req_pq_multi#be7e8ef1 + nonce.
    let mut nonce = [0u8; 16];
    random_bytes(&mut nonce);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(40);
    out.extend_from_slice(&0i64.to_le_bytes());
    out.extend_from_slice(&((now << 32) as i64).to_le_bytes());
    out.extend_from_slice(&20i32.to_le_bytes());
    out.extend_from_slice(&0xbe7e_8ef1u32.to_le_bytes());
    out.extend_from_slice(&nonce);
    out
}

fn is_res_pq(payload: &[u8]) -> bool {
    // Plain: auth_key_id(8) + msg_id(8) + len(4) + resPQ#05162463.
    payload.len() >= 24
        && payload[..8] == [0; 8]
        && u32::from_le_bytes(payload[20..24].try_into().unwrap_or([0; 4])) == 0x0516_2463
}

/// Testa o proxy de ponta a ponta: disca, manda `req_pq_multi` plain
/// ao DC2 (ou `dc_id`) e exige um `resPQ` de volta. Não usa a sessão
/// nem a auth key — é o mesmo primeiro passo do handshake MTProto.
pub async fn test_proxy(config: &ProxyConfig, dc_id: i32) -> Result<ProxyProbe, String> {
    let target = known_dc_addr(dc_id).ok_or_else(|| format!("DC{dc_id} desconhecido"))?;
    test_proxy_to(config, dc_id, target).await
}

/// Igual a [`test_proxy`], com alvo explícito (testes com mock local).
pub async fn test_proxy_to(
    config: &ProxyConfig,
    dc_id: i32,
    target: SocketAddr,
) -> Result<ProxyProbe, String> {
    config.validate()?;
    let started = Instant::now();
    let payload = req_pq_plain();
    match config.kind {
        ProxyKind::Socks5 | ProxyKind::Http => {
            let mut stream = if config.kind == ProxyKind::Socks5 {
                socks5_connect(config, target).await?
            } else {
                http_connect(config, target).await?
            };
            // Intermediate com tag, como um cliente MTProto faria.
            let mut frame = Vec::new();
            frame.extend_from_slice(&[0xee, 0xee, 0xee, 0xee]);
            frame.extend_from_slice(&(payload.len() as i32).to_le_bytes());
            frame.extend_from_slice(&payload);
            stream
                .write_all(&frame)
                .await
                .map_err(|e| format!("probe: {e}"))?;
            let mut head = [0u8; 4];
            read_exact_timeout(&mut stream, &mut head, "probe resPQ").await?;
            let len = i32::from_le_bytes(head);
            if len <= 0 || len > 64 * 1024 {
                return Err(format!("probe: resposta inválida (len {len})"));
            }
            let mut body = vec![0u8; len as usize];
            read_exact_timeout(&mut stream, &mut body, "probe resPQ").await?;
            if !is_res_pq(&body) {
                return Err("probe: DC não respondeu resPQ".into());
            }
        }
        ProxyKind::MtProxy => {
            let secret = parse_secret(&config.password)?;
            let mut stream = tcp_connect(&config.host, config.port).await?;
            let fake_tls = matches!(secret.mode, SecretMode::FakeTls { .. });
            if let SecretMode::FakeTls { domain } = &secret.mode {
                fake_tls_handshake(&mut stream, &secret.key, domain).await?;
            }
            let mut transport = MtProxyTransport::new(&secret, dc_id as i16);
            let mut buffer = DequeBuffer::with_capacity(payload.len(), 80);
            buffer.extend_back(&payload);
            transport.pack(&mut buffer);
            let bytes: Vec<u8> = buffer[..].to_vec();
            if fake_tls {
                stream
                    .write_all(&tls_app_record(&bytes))
                    .await
                    .map_err(|e| format!("probe: {e}"))?;
            } else {
                stream
                    .write_all(&bytes)
                    .await
                    .map_err(|e| format!("probe: {e}"))?;
            }
            // Lê até desembrulhar um frame completo (com teto).
            let mut received: Vec<u8> = Vec::new();
            let deadline = Instant::now() + DIAL_TIMEOUT;
            loop {
                if Instant::now() > deadline {
                    return Err("probe: timeout esperando resPQ".into());
                }
                let chunk = if fake_tls {
                    let (kind, body) = read_tls_record(&mut stream).await?;
                    if kind != 0x17 {
                        continue;
                    }
                    body
                } else {
                    let mut buf = vec![0u8; 4096];
                    let n = tokio::time::timeout(DIAL_TIMEOUT, stream.read(&mut buf))
                        .await
                        .map_err(|_| "probe: timeout".to_string())?
                        .map_err(|e| format!("probe: {e}"))?;
                    if n == 0 {
                        return Err("probe: MTProxy fechou a conexão".into());
                    }
                    buf.truncate(n);
                    buf
                };
                received.extend_from_slice(&chunk);
                if received.len() > 256 * 1024 {
                    return Err("probe: resposta grande demais".into());
                }
                // Mesmo buffer entre chamadas: o transporte decifra
                // no lugar e lembra quanto já decifrou.
                match transport.unpack(&mut received) {
                    Ok(offset) => {
                        let body = &received[offset.data_range];
                        if !is_res_pq(body) {
                            return Err("probe: MTProxy não devolveu resPQ do DC".into());
                        }
                        break;
                    }
                    Err(TransportError::MissingBytes) => continue,
                    Err(e) => return Err(format!("probe: {e}")),
                }
            }
        }
    }
    Ok(ProxyProbe {
        latency_ms: started.elapsed().as_millis() as u64,
        detail: format!("{} respondeu resPQ do DC{dc_id}", config.describe()),
    })
}

/// Transporte p/ `ConnectionParams::transport` conforme o proxy:
/// MTProxy fala obfuscated2; SOCKS5/HTTP mantêm o Full padrão do
/// grammers (o relay já redirecionou o socket).
pub fn transport_factory(
    config: &ProxyConfig,
) -> Result<Box<dyn Fn() -> Box<dyn Transport + Send> + Send + Sync>, String> {
    match config.kind {
        ProxyKind::MtProxy => {
            let secret = parse_secret(&config.password)?;
            Ok(Box::new(move || {
                Box::new(MtProxyTransport::new(&secret, 0)) as Box<dyn Transport + Send>
            }))
        }
        _ => Ok(Box::new(|| {
            Box::new(grammers_mtproto::transport::Full::new()) as Box<dyn Transport + Send>
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn res_pq_plain() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0i64.to_le_bytes());
        out.extend_from_slice(&0i64.to_le_bytes());
        let mut body = Vec::new();
        body.extend_from_slice(&0x0516_2463u32.to_le_bytes());
        body.extend_from_slice(&[7u8; 16]); // nonce
        body.extend_from_slice(&[9u8; 16]); // server_nonce
        body.extend_from_slice(&[8, 0x17, 0x48, 0x79, 0x41, 0x08, 0x7f, 0xa1, 0x15]); // pq
        out.extend_from_slice(&(body.len() as i32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// DC mock: lê um frame intermediate (com tag) e responde resPQ.
    async fn mock_dc() -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut tag = [0u8; 4];
            stream.read_exact(&mut tag).await.unwrap();
            assert_eq!(tag, [0xee, 0xee, 0xee, 0xee]);
            let mut head = [0u8; 4];
            stream.read_exact(&mut head).await.unwrap();
            let len = i32::from_le_bytes(head) as usize;
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            assert_eq!(
                u32::from_le_bytes(body[20..24].try_into().unwrap()),
                0xbe7e_8ef1,
                "mock DC esperava req_pq_multi"
            );
            let payload = res_pq_plain();
            let mut frame = Vec::new();
            frame.extend_from_slice(&(payload.len() as i32).to_le_bytes());
            frame.extend_from_slice(&payload);
            stream.write_all(&frame).await.unwrap();
        });
        addr
    }

    #[test]
    fn secret_dd_ee_plain_e_fake_tls() {
        let key = [0xabu8; 16];
        let plain = parse_secret(&hex(&key)).unwrap();
        assert_eq!(plain.mode, SecretMode::Abridged);
        let mut dd = vec![0xddu8];
        dd.extend_from_slice(&key);
        assert_eq!(parse_secret(&hex(&dd)).unwrap().mode, SecretMode::Padded);
        let mut ee = vec![0xeeu8];
        ee.extend_from_slice(&key);
        assert_eq!(
            parse_secret(&hex(&ee)).unwrap().mode,
            SecretMode::Intermediate
        );
        ee.extend_from_slice(b"www.google.com");
        assert_eq!(
            parse_secret(&hex(&ee)).unwrap().mode,
            SecretMode::FakeTls {
                domain: "www.google.com".into()
            }
        );
        assert!(parse_secret("zz").is_err());
        assert!(parse_secret("aabb").is_err());
        // Debug nunca vaza o secret.
        let cfg = ProxyConfig {
            kind: ProxyKind::MtProxy,
            host: "p".into(),
            port: 443,
            username: String::new(),
            password: hex(&dd),
            fallback_direct: false,
        };
        assert!(!format!("{cfg:?}").contains(&hex(&key)));
    }

    #[test]
    fn transporte_padded_apara_padding() {
        let secret = parse_secret(&format!("dd{}", hex(&[3u8; 16]))).unwrap();
        // Payload "cifrado" MTProto: len % 16 == 8.
        let payload = vec![0x55u8; 24 + 32];
        let mut transport = MtProxyTransport::new(&secret, 2);
        let mut buffer = DequeBuffer::with_capacity(payload.len(), 80);
        buffer.extend_back(&payload);
        transport.pack(&mut buffer);
        let wire: Vec<u8> = buffer[..].to_vec();
        let (tag, dc) = read_init(wire[..64].try_into().unwrap(), &secret);
        assert_eq!(tag, [0xdd; 4]);
        assert_eq!(dc, 2);
        // Lado servidor: decifra e confere frame + padding aparado.
        let init: [u8; 64] = wire[..64].try_into().unwrap();
        let (key, iv) = derive(&init, &secret.key, false);
        let mut ctr = Ctr256::new(&key, &iv);
        let mut sink = [0u8; 64];
        ctr.apply(&mut sink);
        let mut frame = wire[64..].to_vec();
        ctr.apply(&mut frame);
        let offset = unpack_frame(&secret.mode, &frame).unwrap();
        assert_eq!(&frame[offset.data_range], &payload[..]);
        assert!(offset.next_offset >= 4 + payload.len());
        assert!(offset.next_offset < 4 + payload.len() + 16);
    }

    #[test]
    fn patch_init_dc_troca_so_o_dc() {
        let secret = parse_secret(&format!("ee{}", hex(&[4u8; 16]))).unwrap();
        let mut transport = MtProxyTransport::new(&secret, 0);
        let mut buffer = DequeBuffer::with_capacity(40, 80);
        buffer.extend_back(&req_pq_plain());
        transport.pack(&mut buffer);
        let mut init: [u8; 64] = buffer[..64].try_into().unwrap();
        assert_eq!(read_init(&init, &secret).1, 0);
        patch_init_dc(&mut init, &secret, 4);
        let (tag, dc) = read_init(&init, &secret);
        assert_eq!(tag, [0xee; 4]);
        assert_eq!(dc, 4);
    }

    /// MTProxy mock: valida init/secret, decifra o frame, responde
    /// resPQ cifrado no sentido inverso. Devolve (addr, dc recebido).
    async fn mock_mtproxy(secret: MtSecret) -> (SocketAddr, Arc<Mutex<Option<i16>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_dc = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&seen_dc);
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let fake_tls = matches!(secret.mode, SecretMode::FakeTls { .. });
            if fake_tls {
                // ClientHello -> confere HMAC, voo falso do servidor.
                let (kind, body) = read_tls_record(&mut stream).await.unwrap();
                assert_eq!(kind, 0x16);
                let mut record = vec![0x16, 0x03, 0x01];
                record.extend_from_slice(&(body.len() as u16).to_be_bytes());
                record.extend_from_slice(&body);
                assert!(
                    verify_fake_tls_random(&secret.key, &record).is_some(),
                    "HMAC do ClientHello não confere"
                );
                // ServerHello com random HMAC (mesma construção).
                let mut sh_body = vec![0x02, 0, 0, 0x46, 0x03, 0x03];
                sh_body.extend_from_slice(&[0u8; 32]);
                sh_body.push(32);
                sh_body.extend_from_slice(&[1u8; 32]);
                sh_body.extend_from_slice(&[0x13, 0x01, 0x00]);
                sh_body.extend_from_slice(&[0, 0x2e, 0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]);
                let mut sh = vec![0x16, 0x03, 0x03];
                sh.extend_from_slice(&(sh_body.len() as u16).to_be_bytes());
                sh.extend_from_slice(&sh_body);
                let digest = hmac_sha256(&secret.key, &sh);
                sh[11..39].copy_from_slice(&digest[..28]);
                sh[39..43].copy_from_slice(&digest[28..32]);
                stream.write_all(&sh).await.unwrap();
                stream
                    .write_all(&[0x14, 0x03, 0x03, 0, 1, 1])
                    .await
                    .unwrap();
                stream
                    .write_all(&tls_app_record(&[0xaa; 64]))
                    .await
                    .unwrap();
                // CCS do cliente.
                let (kind, _) = read_tls_record(&mut stream).await.unwrap();
                assert_eq!(kind, 0x14);
            }
            // Fluxo obfuscated2 (desembrulhando records se fake-TLS).
            let mut wire: Vec<u8> = Vec::new();
            let mut init: Option<[u8; 64]> = None;
            let mut rx: Option<Ctr256> = None;
            let mut tx: Option<Ctr256> = None;
            let plain = loop {
                let chunk = if fake_tls {
                    let (kind, body) = read_tls_record(&mut stream).await.unwrap();
                    assert_eq!(kind, 0x17);
                    body
                } else {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0, "cliente fechou antes do frame");
                    buf.truncate(n);
                    buf
                };
                wire.extend_from_slice(&chunk);
                if init.is_none() && wire.len() >= 64 {
                    let head: [u8; 64] = wire[..64].try_into().unwrap();
                    let (tag, dc) = read_init(&head, &secret);
                    assert_eq!(tag, secret.tag(), "tag do init");
                    *seen.lock().unwrap() = Some(dc);
                    let (rx_key, rx_iv) = derive(&head, &secret.key, false);
                    let mut ctr = Ctr256::new(&rx_key, &rx_iv);
                    let mut sink = [0u8; 64];
                    ctr.apply(&mut sink);
                    rx = Some(ctr);
                    let (tx_key, tx_iv) = derive(&head, &secret.key, true);
                    tx = Some(Ctr256::new(&tx_key, &tx_iv));
                    init = Some(head);
                    wire.drain(..64);
                }
                if let Some(ctr) = rx.as_mut() {
                    let mut frame = wire.clone();
                    // Decifra só o que ainda não foi decifrado: aqui o
                    // frame chega inteiro; recomeça do estado salvo.
                    // (Mock simples: um único frame por conexão.)
                    ctr.apply(&mut frame);
                    if let Ok(offset) = unpack_frame(&secret.mode, &frame) {
                        break frame[offset.data_range].to_vec();
                    }
                    // Frame incompleto: desfaz o consumo do CTR.
                    let head = init.unwrap();
                    let (rx_key, rx_iv) = derive(&head, &secret.key, false);
                    let mut ctr = Ctr256::new(&rx_key, &rx_iv);
                    let mut sink = [0u8; 64];
                    ctr.apply(&mut sink);
                    rx = Some(ctr);
                }
            };
            assert_eq!(
                u32::from_le_bytes(plain[20..24].try_into().unwrap()),
                0xbe7e_8ef1,
                "mock MTProxy esperava req_pq_multi decifrado"
            );
            // Resposta resPQ no framing do modo, cifrada no inverso.
            let payload = res_pq_plain();
            let mut frame = Vec::new();
            match secret.mode {
                SecretMode::Abridged => {
                    frame.push((payload.len() / 4) as u8);
                    frame.extend_from_slice(&payload);
                }
                SecretMode::Padded => {
                    let pad = 7usize;
                    frame.extend_from_slice(&((payload.len() + pad) as i32).to_le_bytes());
                    frame.extend_from_slice(&payload);
                    frame.extend_from_slice(&[0x99; 7]);
                }
                _ => {
                    frame.extend_from_slice(&(payload.len() as i32).to_le_bytes());
                    frame.extend_from_slice(&payload);
                }
            }
            tx.as_mut().unwrap().apply(&mut frame);
            if fake_tls {
                stream.write_all(&tls_app_record(&frame)).await.unwrap();
            } else {
                stream.write_all(&frame).await.unwrap();
            }
        });
        (addr, seen_dc)
    }

    fn mtproxy_config(addr: SocketAddr, secret_hex: String) -> ProxyConfig {
        ProxyConfig {
            kind: ProxyKind::MtProxy,
            host: addr.ip().to_string(),
            port: addr.port(),
            username: String::new(),
            password: secret_hex,
            fallback_direct: false,
        }
    }

    #[tokio::test]
    async fn probe_mtproxy_dd_ee_plain_e_fake_tls() {
        for secret_hex in [
            format!("dd{}", hex(&[1u8; 16])),
            format!("ee{}", hex(&[2u8; 16])),
            hex(&[3u8; 16]),
            format!("ee{}{}", hex(&[4u8; 16]), hex(b"example.com")),
        ] {
            let secret = parse_secret(&secret_hex).unwrap();
            let (addr, seen_dc) = mock_mtproxy(secret).await;
            let config = mtproxy_config(addr, secret_hex);
            let probe = test_proxy_to(&config, 2, known_dc_addr(2).unwrap())
                .await
                .expect("probe MTProxy");
            assert!(probe.detail.contains("resPQ"));
            assert_eq!(*seen_dc.lock().unwrap(), Some(2));
        }
    }

    #[tokio::test]
    async fn probe_socks5_com_auth_e_http() {
        // SOCKS5 mock com auth, ligando no DC mock.
        let dc = mock_dc().await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let socks_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 4];
            stream.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [5, 2, 0, 2]);
            stream.write_all(&[5, 2]).await.unwrap();
            let mut head = [0u8; 2];
            stream.read_exact(&mut head).await.unwrap();
            let mut user = vec![0u8; head[1] as usize];
            stream.read_exact(&mut user).await.unwrap();
            assert_eq!(user, b"rian");
            let mut plen = [0u8; 1];
            stream.read_exact(&mut plen).await.unwrap();
            let mut pass = vec![0u8; plen[0] as usize];
            stream.read_exact(&mut pass).await.unwrap();
            assert_eq!(pass, b"senha");
            stream.write_all(&[1, 0]).await.unwrap();
            let mut req = [0u8; 10];
            stream.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[..4], &[5, 1, 0, 1]);
            let target = SocketAddr::from((
                Ipv4Addr::new(req[4], req[5], req[6], req[7]),
                u16::from_be_bytes([req[8], req[9]]),
            ));
            assert_eq!(target, dc);
            let mut upstream = TcpStream::connect(target).await.unwrap();
            stream
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            tokio::io::copy_bidirectional(&mut stream, &mut upstream)
                .await
                .unwrap();
        });
        let config = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".into(),
            port: socks_addr.port(),
            username: "rian".into(),
            password: "senha".into(),
            fallback_direct: false,
        };
        test_proxy_to(&config, 2, dc).await.expect("probe SOCKS5");

        // HTTP CONNECT mock.
        let dc = mock_dc().await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let http_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                buf.push(byte[0]);
            }
            let text = String::from_utf8_lossy(&buf).to_string();
            assert!(
                text.starts_with(&format!("CONNECT {dc} HTTP/1.1")),
                "{text}"
            );
            assert!(text.contains("Proxy-Authorization: Basic "));
            let mut upstream = TcpStream::connect(dc).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            tokio::io::copy_bidirectional(&mut stream, &mut upstream)
                .await
                .unwrap();
        });
        let config = ProxyConfig {
            kind: ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: http_addr.port(),
            username: "rian".into(),
            password: "senha".into(),
            fallback_direct: false,
        };
        test_proxy_to(&config, 2, dc).await.expect("probe HTTP");
    }

    #[tokio::test]
    async fn relay_mtproxy_corrige_dc_e_sessao_mascara() {
        let secret_hex = format!("dd{}", hex(&[9u8; 16]));
        let secret = parse_secret(&secret_hex).unwrap();
        let (addr, seen_dc) = mock_mtproxy(secret.clone()).await;
        let config = mtproxy_config(addr, secret_hex);
        let relay = ProxyRelay::start(config).await.unwrap();
        let port = relay.port_for(4).unwrap();

        // Cliente como o grammers: transporte com dc 0, socket no relay.
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let mut transport = MtProxyTransport::new(&secret, 0);
        let payload = req_pq_plain();
        let mut buffer = DequeBuffer::with_capacity(payload.len(), 80);
        buffer.extend_back(&payload);
        transport.pack(&mut buffer);
        stream.write_all(&buffer[..]).await.unwrap();
        let mut received = Vec::new();
        let mut buf = [0u8; 4096];
        let offset = loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0);
            received.extend_from_slice(&buf[..n]);
            match transport.unpack(&mut received) {
                Ok(offset) => break offset,
                Err(TransportError::MissingBytes) => continue,
                Err(e) => panic!("unpack: {e}"),
            }
        };
        assert!(is_res_pq(&received[offset.data_range]));
        assert_eq!(*seen_dc.lock().unwrap(), Some(4), "relay corrigiu o dc_id");

        // Sessão: dc_option mascara p/ relay; disco guarda o real.
        let dir = std::env::temp_dir().join(format!("tg-proxy-test-{}", std::process::id()));
        let path = dir.join("session.json");
        let inner = Arc::new(FileSession::open(path.clone()).unwrap());
        let session = ProxySession::new(Arc::clone(&inner), &relay);
        let masked = session.dc_option(4).unwrap().unwrap();
        assert_eq!(masked.ipv4, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        // SenderPool grava de volta com endereço de relay + auth key.
        let mut back = masked.clone();
        back.auth_key = Some([7u8; 256]);
        session.set_dc_option(&back).await.unwrap();
        let stored = inner.dc_option(4).unwrap().unwrap();
        assert_eq!(
            stored.ipv4,
            SocketAddrV4::new(Ipv4Addr::new(149, 154, 167, 92), 443)
        );
        assert!(stored.auth_key.is_some());
        relay.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Secret chats (E2E) em Rust puro, sobre o MTProto do grammers.
//!
//! Implementação própria a partir da documentação pública do
//! protocolo (core.telegram.org/api/end-to-end e /schema/end-to-end),
//! com a abordagem conferida contra o ferogram-e2e (MIT/Apache-2.0,
//! Ankit Chaubey — a tabela de emojis do fingerprint vem dele, que a
//! tirou do Telegram Desktop). Nenhum código GPL foi usado.
//!
//! Diferença de segurança deliberada: o estado persistido (chaves
//! `auth_key` de cada chat, histórico local) vai **cifrado em disco**
//! (AES-256-CTR + HMAC-SHA256, chave derivada do `api_hash` do
//! próprio usuário via PBKDF2, arquivo 0600) — nunca em claro.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use num_traits::{One, Zero};
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::cloud_secret_ext::{self, DocAttr, SecretMediaExt, SecretTextExt, StickerSetRef};
use crate::config::write_private;

/// Layer secreta que anunciamos ao outro lado. 101 é a maior layer
/// com construtores que serializamos por completo; clientes oficiais
/// atuais falam layers maiores, mas o protocolo negocia para baixo
/// (o outro lado usa a menor das duas para o que nos manda).
pub const SECRET_LAYER: i32 = 101;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretError(pub String);

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SecretError {}

fn err<T>(msg: impl Into<String>) -> Result<T, SecretError> {
    Err(SecretError(msg.into()))
}

pub type SecretResult<T> = Result<T, SecretError>;

/// Bytes aleatórios do sistema operacional (getrandom).
pub fn random_bytes(n: usize) -> SecretResult<Vec<u8>> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| SecretError(format!("rng do SO: {e}")))?;
    Ok(buf)
}

pub fn random_i64() -> SecretResult<i64> {
    let b = random_bytes(8)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(&b);
    // random_id 0 é inválido no Telegram; força não-zero.
    Ok(i64::from_le_bytes(a) | 1)
}

pub fn random_i32() -> SecretResult<i32> {
    let b = random_bytes(4)?;
    let mut a = [0u8; 4];
    a.copy_from_slice(&b);
    Ok(i32::from_le_bytes(a) | 1)
}

// ---------------------------------------------------------------------
// AES-256-IGE (modo do MTProto; não existe crate pronto, é curto)
// ---------------------------------------------------------------------

fn xor16(a: &mut [u8], b: &[u8; 16]) {
    for i in 0..16 {
        a[i] ^= b[i];
    }
}

/// Cifra no lugar; `buf.len()` precisa ser múltiplo de 16.
pub fn ige_encrypt(buf: &mut [u8], key: &[u8; 32], iv: &[u8; 32]) {
    debug_assert_eq!(buf.len() % 16, 0);
    let cipher = Aes256::new(&Array::from(*key));
    let mut iv1: [u8; 16] = iv[..16].try_into().unwrap_or([0; 16]);
    let mut iv2: [u8; 16] = iv[16..].try_into().unwrap_or([0; 16]);
    for block in buf.chunks_mut(16) {
        let plain: [u8; 16] = block.try_into().unwrap_or([0; 16]);
        xor16(block, &iv1);
        let mut b = Array::from(<[u8; 16]>::try_from(&*block).unwrap_or([0; 16]));
        cipher.encrypt_block(&mut b);
        block.copy_from_slice(&b);
        xor16(block, &iv2);
        iv1.copy_from_slice(block);
        iv2 = plain;
    }
}

/// Decifra no lugar; `buf.len()` precisa ser múltiplo de 16.
pub fn ige_decrypt(buf: &mut [u8], key: &[u8; 32], iv: &[u8; 32]) {
    debug_assert_eq!(buf.len() % 16, 0);
    let cipher = Aes256::new(&Array::from(*key));
    let mut iv1: [u8; 16] = iv[..16].try_into().unwrap_or([0; 16]);
    let mut iv2: [u8; 16] = iv[16..].try_into().unwrap_or([0; 16]);
    for block in buf.chunks_mut(16) {
        let cipher_block: [u8; 16] = block.try_into().unwrap_or([0; 16]);
        xor16(block, &iv2);
        let mut b = Array::from(<[u8; 16]>::try_from(&*block).unwrap_or([0; 16]));
        cipher.decrypt_block(&mut b);
        block.copy_from_slice(&b);
        xor16(block, &iv1);
        iv1 = cipher_block;
        iv2.copy_from_slice(block);
    }
}

/// AES-256-CTR (para o cofre local; simétrico).
fn ctr_crypt(buf: &mut [u8], key: &[u8; 32], iv: &[u8; 16]) {
    let cipher = Aes256::new(&Array::from(*key));
    let mut counter = u128::from_be_bytes(*iv);
    for chunk in buf.chunks_mut(16) {
        let mut b = Array::from(counter.to_be_bytes());
        cipher.encrypt_block(&mut b);
        for (i, byte) in chunk.iter_mut().enumerate() {
            *byte ^= b[i];
        }
        counter = counter.wrapping_add(1);
    }
}

// ---------------------------------------------------------------------
// MTProto 2.0: cifra de mensagem secreta
// ---------------------------------------------------------------------

fn derive_key_iv(auth_key: &[u8; 256], msg_key: &[u8; 16], x: usize) -> ([u8; 32], [u8; 32]) {
    let mut a_in = Vec::with_capacity(52);
    a_in.extend_from_slice(msg_key);
    a_in.extend_from_slice(&auth_key[x..x + 36]);
    let sha_a: [u8; 32] = Sha256::digest(&a_in).into();
    let mut b_in = Vec::with_capacity(52);
    b_in.extend_from_slice(&auth_key[40 + x..40 + x + 36]);
    b_in.extend_from_slice(msg_key);
    let sha_b: [u8; 32] = Sha256::digest(&b_in).into();
    let mut aes_key = [0u8; 32];
    aes_key[..8].copy_from_slice(&sha_a[..8]);
    aes_key[8..24].copy_from_slice(&sha_b[8..24]);
    aes_key[24..].copy_from_slice(&sha_a[24..]);
    let mut aes_iv = [0u8; 32];
    aes_iv[..8].copy_from_slice(&sha_b[..8]);
    aes_iv[8..24].copy_from_slice(&sha_a[8..24]);
    aes_iv[24..].copy_from_slice(&sha_b[24..]);
    (aes_key, aes_iv)
}

/// Fingerprint da chave: últimos 64 bits do SHA1(auth_key), LE.
/// É o sanity check do handshake, não a visualização p/ o usuário.
pub fn key_fingerprint(auth_key: &[u8; 256]) -> i64 {
    let hash: [u8; 20] = Sha1::digest(auth_key).into();
    let mut b = [0u8; 8];
    b.copy_from_slice(&hash[12..20]);
    i64::from_le_bytes(b)
}

/// Cifra o TL interno. `admin` = nós criamos o chat (x=0 na ida).
/// Saída: key_fingerprint(8 LE) || msg_key(16) || ciphertext.
pub fn encrypt_message(
    auth_key: &[u8; 256],
    plaintext: &[u8],
    admin: bool,
) -> SecretResult<Vec<u8>> {
    let x = if admin { 0 } else { 8 };
    let body_len = 4 + plaintext.len();
    // Padding aleatório 12..=27 p/ fechar múltiplo de 16 (spec: 12..1024).
    let rem = (body_len + 12) % 16;
    let pad_len = if rem == 0 { 12 } else { 12 + (16 - rem) };
    let mut buf = Vec::with_capacity(body_len + pad_len);
    buf.extend_from_slice(&(plaintext.len() as u32).to_le_bytes());
    buf.extend_from_slice(plaintext);
    buf.extend_from_slice(&random_bytes(pad_len)?);

    let mut key_in = Vec::with_capacity(32 + buf.len());
    key_in.extend_from_slice(&auth_key[88 + x..88 + x + 32]);
    key_in.extend_from_slice(&buf);
    let large: [u8; 32] = Sha256::digest(&key_in).into();
    let mut msg_key = [0u8; 16];
    msg_key.copy_from_slice(&large[8..24]);

    let (aes_key, aes_iv) = derive_key_iv(auth_key, &msg_key, x);
    ige_encrypt(&mut buf, &aes_key, &aes_iv);

    let mut out = Vec::with_capacity(24 + buf.len());
    out.extend_from_slice(&key_fingerprint(auth_key).to_le_bytes());
    out.extend_from_slice(&msg_key);
    out.extend_from_slice(&buf);
    Ok(out)
}

/// Decifra e verifica fingerprint, msg_key, comprimento e padding.
pub fn decrypt_message(auth_key: &[u8; 256], data: &[u8], admin: bool) -> SecretResult<Vec<u8>> {
    // Na volta o x é o oposto do da ida.
    let x = if admin { 8 } else { 0 };
    if data.len() < 24 + 16 {
        return err("mensagem secreta curta demais");
    }
    let mut fp = [0u8; 8];
    fp.copy_from_slice(&data[..8]);
    if i64::from_le_bytes(fp) != key_fingerprint(auth_key) {
        return err("key_fingerprint não confere (chave trocou?)");
    }
    let mut msg_key = [0u8; 16];
    msg_key.copy_from_slice(&data[8..24]);
    let ciphertext = &data[24..];
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return err("ciphertext fora do múltiplo de 16");
    }
    let (aes_key, aes_iv) = derive_key_iv(auth_key, &msg_key, x);
    let mut plain = ciphertext.to_vec();
    ige_decrypt(&mut plain, &aes_key, &aes_iv);

    let mut verify = Vec::with_capacity(32 + plain.len());
    verify.extend_from_slice(&auth_key[88 + x..88 + x + 32]);
    verify.extend_from_slice(&plain);
    let large: [u8; 32] = Sha256::digest(&verify).into();
    if msg_key != large[8..24] {
        return err("msg_key não confere: mensagem adulterada ou chave errada");
    }
    if plain.len() < 4 {
        return err("plaintext curto demais");
    }
    let mut len_b = [0u8; 4];
    len_b.copy_from_slice(&plain[..4]);
    let msg_len = u32::from_le_bytes(len_b) as usize;
    if 4 + msg_len > plain.len() || !msg_len.is_multiple_of(4) {
        return err("comprimento interno inválido");
    }
    let padding = plain.len() - 4 - msg_len;
    if !(12..=1024).contains(&padding) {
        return err("padding fora de 12..=1024");
    }
    Ok(plain[4..4 + msg_len].to_vec())
}

// ---------------------------------------------------------------------
// Arquivo secreto: chave de uso único por arquivo
// ---------------------------------------------------------------------

/// Cifra arquivo com chave/IV novos. Retorna (key, iv, ciphertext).
pub fn file_encrypt(plaintext: &[u8]) -> SecretResult<([u8; 32], [u8; 32], Vec<u8>)> {
    let mut key = [0u8; 32];
    let mut iv = [0u8; 32];
    key.copy_from_slice(&random_bytes(32)?);
    iv.copy_from_slice(&random_bytes(32)?);
    let pad = (16 - plaintext.len() % 16) % 16;
    let mut buf = plaintext.to_vec();
    if pad > 0 {
        buf.extend_from_slice(&random_bytes(pad)?);
    }
    if buf.is_empty() {
        buf.extend_from_slice(&random_bytes(16)?);
    }
    ige_encrypt(&mut buf, &key, &iv);
    Ok((key, iv, buf))
}

pub fn file_decrypt(
    ciphertext: &[u8],
    key: &[u8],
    iv: &[u8],
    size: usize,
) -> SecretResult<Vec<u8>> {
    if key.len() < 32 || iv.len() < 32 {
        return err("chave/iv do arquivo curtos");
    }
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return err("arquivo cifrado fora do múltiplo de 16");
    }
    let key32: [u8; 32] = key[..32].try_into().unwrap_or([0; 32]);
    let iv32: [u8; 32] = iv[..32].try_into().unwrap_or([0; 32]);
    let mut buf = ciphertext.to_vec();
    ige_decrypt(&mut buf, &key32, &iv32);
    if size > buf.len() {
        return err("tamanho do arquivo maior que o decifrado");
    }
    buf.truncate(size);
    Ok(buf)
}

/// Fingerprint da chave do arquivo (spec: MD5(key||iv), xor dos
/// dois primeiros i32 LE). MD5 aqui é só o formato do protocolo.
pub fn file_key_fingerprint(key: &[u8; 32], iv: &[u8; 32]) -> i32 {
    let mut input = [0u8; 64];
    input[..32].copy_from_slice(key);
    input[32..].copy_from_slice(iv);
    let digest: [u8; 16] = md5::compute(input).into();
    let a = i32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let b = i32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]]);
    a ^ b
}

/// 4 emojis do fingerprint visual (o que os dois lados comparam
/// fora de banda). Deriva do SHA1 da chave inicial, como o oficial.
pub fn fingerprint_emojis(auth_key: &[u8; 256]) -> Vec<String> {
    let hash: [u8; 20] = Sha1::digest(auth_key).into();
    (0..4)
        .map(|i| {
            let v = u16::from_le_bytes([hash[i * 2], hash[i * 2 + 1]]) % 333;
            EMOJI_FINGERPRINT_TABLE[v as usize].to_string()
        })
        .collect()
}

/// Hash curto p/ conferência manual (primeiros 16 bytes do SHA256
/// da chave, em hex agrupado). Complementa os emojis.
pub fn fingerprint_hex(auth_key: &[u8; 256]) -> String {
    let hash: [u8; 32] = Sha256::digest(auth_key).into();
    hash[..16]
        .chunks(4)
        .map(|c| c.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Tabela de 333 emojis do fingerprint (Telegram Desktop, via
/// ferogram-e2e MIT). A ordem não pode mudar.
pub const EMOJI_FINGERPRINT_TABLE: [&str; 333] = [
    "\u{1F601}",
    "\u{1F602}",
    "\u{1F603}",
    "\u{1F604}",
    "\u{1F605}",
    "\u{1F606}",
    "\u{1F609}",
    "\u{1F60A}",
    "\u{1F60B}",
    "\u{1F60C}",
    "\u{1F60D}",
    "\u{1F60E}",
    "\u{1F60F}",
    "\u{1F610}",
    "\u{1F612}",
    "\u{1F613}",
    "\u{1F614}",
    "\u{1F616}",
    "\u{1F618}",
    "\u{1F61A}",
    "\u{1F61C}",
    "\u{1F61D}",
    "\u{1F61E}",
    "\u{1F620}",
    "\u{1F621}",
    "\u{1F622}",
    "\u{1F623}",
    "\u{1F624}",
    "\u{1F625}",
    "\u{1F628}",
    "\u{1F629}",
    "\u{1F62A}",
    "\u{1F62B}",
    "\u{1F62D}",
    "\u{1F630}",
    "\u{1F631}",
    "\u{1F632}",
    "\u{1F633}",
    "\u{1F635}",
    "\u{1F637}",
    "\u{1F638}",
    "\u{1F639}",
    "\u{1F63A}",
    "\u{1F63B}",
    "\u{1F63C}",
    "\u{1F63D}",
    "\u{1F63E}",
    "\u{1F63F}",
    "\u{1F640}",
    "\u{1F645}",
    "\u{1F646}",
    "\u{1F647}",
    "\u{1F648}",
    "\u{1F649}",
    "\u{1F64A}",
    "\u{1F64B}",
    "\u{1F64C}",
    "\u{1F64D}",
    "\u{1F64E}",
    "\u{1F64F}",
    "\u{1F40C}",
    "\u{1F40D}",
    "\u{1F40E}",
    "\u{1F414}",
    "\u{1F417}",
    "\u{1F418}",
    "\u{1F419}",
    "\u{1F41A}",
    "\u{1F41B}",
    "\u{1F41C}",
    "\u{1F41D}",
    "\u{1F41E}",
    "\u{1F41F}",
    "\u{1F420}",
    "\u{1F421}",
    "\u{1F422}",
    "\u{1F423}",
    "\u{1F424}",
    "\u{1F425}",
    "\u{1F426}",
    "\u{1F427}",
    "\u{1F428}",
    "\u{1F429}",
    "\u{1F42B}",
    "\u{1F42C}",
    "\u{1F42D}",
    "\u{1F42E}",
    "\u{1F42F}",
    "\u{1F430}",
    "\u{1F431}",
    "\u{1F432}",
    "\u{1F433}",
    "\u{1F434}",
    "\u{1F435}",
    "\u{1F436}",
    "\u{1F437}",
    "\u{1F438}",
    "\u{1F439}",
    "\u{1F43A}",
    "\u{1F43B}",
    "\u{1F43C}",
    "\u{1F43D}",
    "\u{1F43E}",
    "\u{1F340}",
    "\u{1F341}",
    "\u{1F342}",
    "\u{1F343}",
    "\u{1F344}",
    "\u{1F345}",
    "\u{1F346}",
    "\u{1F347}",
    "\u{1F348}",
    "\u{1F349}",
    "\u{1F34A}",
    "\u{1F34B}",
    "\u{1F34C}",
    "\u{1F34D}",
    "\u{1F34E}",
    "\u{1F34F}",
    "\u{1F351}",
    "\u{1F352}",
    "\u{1F353}",
    "\u{1F354}",
    "\u{1F355}",
    "\u{1F356}",
    "\u{1F357}",
    "\u{1F358}",
    "\u{1F359}",
    "\u{1F35A}",
    "\u{1F35B}",
    "\u{1F35C}",
    "\u{1F35D}",
    "\u{1F35E}",
    "\u{1F35F}",
    "\u{1F360}",
    "\u{1F361}",
    "\u{1F362}",
    "\u{1F363}",
    "\u{1F364}",
    "\u{1F365}",
    "\u{1F366}",
    "\u{1F367}",
    "\u{1F368}",
    "\u{1F369}",
    "\u{1F36A}",
    "\u{1F36B}",
    "\u{1F36C}",
    "\u{1F36D}",
    "\u{1F36E}",
    "\u{1F36F}",
    "\u{1F370}",
    "\u{1F371}",
    "\u{1F372}",
    "\u{1F373}",
    "\u{1F374}",
    "\u{1F375}",
    "\u{1F376}",
    "\u{1F377}",
    "\u{1F378}",
    "\u{1F379}",
    "\u{1F37A}",
    "\u{1F37B}",
    "\u{1F380}",
    "\u{1F381}",
    "\u{1F382}",
    "\u{1F383}",
    "\u{1F384}",
    "\u{1F385}",
    "\u{1F386}",
    "\u{1F387}",
    "\u{1F388}",
    "\u{1F389}",
    "\u{1F38A}",
    "\u{1F38B}",
    "\u{1F38C}",
    "\u{1F38D}",
    "\u{1F38E}",
    "\u{1F38F}",
    "\u{1F390}",
    "\u{1F391}",
    "\u{1F392}",
    "\u{1F393}",
    "\u{1F3A0}",
    "\u{1F3A1}",
    "\u{1F3A2}",
    "\u{1F3A3}",
    "\u{1F3A4}",
    "\u{1F3A5}",
    "\u{1F3A6}",
    "\u{1F3A7}",
    "\u{1F3A8}",
    "\u{1F3A9}",
    "\u{1F3AA}",
    "\u{1F3AB}",
    "\u{1F3AC}",
    "\u{1F3AD}",
    "\u{1F3AE}",
    "\u{1F3AF}",
    "\u{1F3B0}",
    "\u{1F3B1}",
    "\u{1F3B2}",
    "\u{1F3B3}",
    "\u{1F3B4}",
    "\u{1F3B5}",
    "\u{1F3B6}",
    "\u{1F3B7}",
    "\u{1F3B8}",
    "\u{1F3B9}",
    "\u{1F3BA}",
    "\u{1F3BB}",
    "\u{1F3BC}",
    "\u{1F3BD}",
    "\u{1F3BE}",
    "\u{1F3BF}",
    "\u{1F3C0}",
    "\u{1F3C1}",
    "\u{1F3C2}",
    "\u{1F3C3}",
    "\u{1F3C4}",
    "\u{1F3C5}",
    "\u{1F3C6}",
    "\u{1F3C7}",
    "\u{1F3C8}",
    "\u{1F3C9}",
    "\u{1F3CA}",
    "\u{1F3E0}",
    "\u{1F3E1}",
    "\u{1F3E2}",
    "\u{1F3E3}",
    "\u{1F3E4}",
    "\u{1F3E5}",
    "\u{1F3E6}",
    "\u{1F3E7}",
    "\u{1F3E8}",
    "\u{1F3E9}",
    "\u{1F3EA}",
    "\u{1F3EB}",
    "\u{1F3EC}",
    "\u{1F3ED}",
    "\u{1F3EF}",
    "\u{1F3F0}",
    "\u{1F400}",
    "\u{1F401}",
    "\u{1F402}",
    "\u{1F403}",
    "\u{1F404}",
    "\u{1F405}",
    "\u{1F406}",
    "\u{1F407}",
    "\u{1F408}",
    "\u{1F409}",
    "\u{1F40A}",
    "\u{1F40B}",
    "\u{1F480}",
    "\u{1F484}",
    "\u{1F485}",
    "\u{1F486}",
    "\u{1F487}",
    "\u{1F488}",
    "\u{1F489}",
    "\u{1F48A}",
    "\u{1F48B}",
    "\u{1F48C}",
    "\u{1F48D}",
    "\u{1F48E}",
    "\u{1F48F}",
    "\u{1F490}",
    "\u{1F491}",
    "\u{1F492}",
    "\u{1F493}",
    "\u{1F494}",
    "\u{1F495}",
    "\u{1F496}",
    "\u{1F497}",
    "\u{1F498}",
    "\u{1F499}",
    "\u{1F49A}",
    "\u{1F49B}",
    "\u{1F49C}",
    "\u{1F49D}",
    "\u{1F49E}",
    "\u{1F49F}",
    "\u{1F4A0}",
    "\u{1F4A1}",
    "\u{1F4A2}",
    "\u{1F4A3}",
    "\u{1F4A4}",
    "\u{1F4A5}",
    "\u{1F4A6}",
    "\u{1F4A7}",
    "\u{1F4A8}",
    "\u{1F4A9}",
    "\u{1F4AA}",
    "\u{1F4AB}",
    "\u{1F4AC}",
    "\u{1F4AD}",
    "\u{1F4AE}",
    "\u{1F4AF}",
    "\u{1F4B0}",
    "\u{1F4B1}",
    "\u{1F4B2}",
    "\u{1F4B3}",
    "\u{1F4B4}",
    "\u{1F4B5}",
    "\u{1F4B6}",
    "\u{1F4B7}",
    "\u{1F4B8}",
    "\u{1F4B9}",
    "\u{1F4BA}",
    "\u{1F4BB}",
    "\u{1F4BC}",
    "\u{1F4BD}",
    "\u{1F4BE}",
    "\u{1F4BF}",
    "\u{1F4C0}",
    "\u{1F4C1}",
    "\u{1F4C2}",
    "\u{1F4C3}",
    "\u{1F4C4}",
    "\u{1F4C5}",
    "\u{1F4C6}",
    "\u{1F4C7}",
    "\u{1F4C8}",
    "\u{1F4C9}",
    "\u{1F4CA}",
    "\u{1F4CB}",
    "\u{1F4CC}",
    "\u{1F4CD}",
    "\u{1F4CE}",
    "\u{1F4CF}",
    "\u{1F4D0}",
    "\u{1F4D1}",
    "\u{1F4D2}",
];

// ---------------------------------------------------------------------
// Diffie-Hellman (2048 bits, primo seguro do messages.getDhConfig)
// ---------------------------------------------------------------------

fn to_256(n: &BigUint) -> [u8; 256] {
    let raw = n.to_bytes_be();
    let mut out = [0u8; 256];
    let take = raw.len().min(256);
    out[256 - take..].copy_from_slice(&raw[raw.len() - take..]);
    out
}

/// Miller-Rabin determinístico o bastante p/ conferir o primo do
/// servidor (12 primeiras bases; primo seguro de 2048 bits falso
/// passaria com probabilidade desprezível).
fn is_probable_prime(n: &BigUint) -> bool {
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
        for _ in 0..r - 1 {
            x = (&x * &x) % n;
            if x == n_minus_1 {
                continue 'bases;
            }
        }
        return false;
    }
    true
}

/// Confere os parâmetros DH do servidor como manda a spec: p primo
/// seguro de 2048 bits (2^2047 < p < 2^2048, (p-1)/2 primo) e g
/// gerador do subgrupo (condição em p mod 4g).
pub fn validate_dh_params(g: i32, p_bytes: &[u8]) -> SecretResult<()> {
    if !(2..=7).contains(&g) {
        return err(format!("g DH fora de 2..=7: {g}"));
    }
    let p = BigUint::from_bytes_be(p_bytes);
    if p.bits() != 2048 {
        return err("primo DH não tem 2048 bits");
    }
    let cond_ok = match g {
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
    if !cond_ok {
        return err("g não gera o subgrupo para este p");
    }
    if !is_probable_prime(&p) {
        return err("p DH não é primo");
    }
    let q = (&p - BigUint::one()) / 2u32;
    if !is_probable_prime(&q) {
        return err("p DH não é primo seguro");
    }
    Ok(())
}

/// g_a/g_b precisa estar em (1, p-1) e longe das pontas por
/// 2^(2048-64), como recomenda a spec.
pub fn validate_dh_value(value: &[u8], p_bytes: &[u8]) -> SecretResult<()> {
    let v = BigUint::from_bytes_be(value);
    let p = BigUint::from_bytes_be(p_bytes);
    let bound = BigUint::one() << 1984u32;
    if v <= BigUint::one() || v >= &p - BigUint::one() || v < bound || v > &p - &bound {
        return err("valor DH público fora da faixa segura");
    }
    Ok(())
}

/// Um lado do handshake: expoente privado + valor público.
pub struct DhExchange {
    pub private: [u8; 256],
    pub public: Vec<u8>,
}

impl DhExchange {
    /// Gera expoente aleatório (misturando a entropia do servidor,
    /// se vier, via XOR — nunca usando ela crua) e g^priv mod p.
    /// Pré-condição: parâmetros já conferidos com
    /// [`validate_dh_params`] (é caro: Miller-Rabin 2048 bits).
    pub fn generate(g: i32, p_bytes: &[u8], server_random: &[u8]) -> SecretResult<Self> {
        let p = BigUint::from_bytes_be(p_bytes);
        for _ in 0..8 {
            let mut private = [0u8; 256];
            private.copy_from_slice(&random_bytes(256)?);
            if !server_random.is_empty() {
                let extra: [u8; 32] = Sha256::digest(server_random).into();
                for i in 0..256 {
                    private[i] ^= extra[i % 32];
                }
            }
            let a = BigUint::from_bytes_be(&private);
            let public = BigUint::from(g as u32).modpow(&a, &p);
            let public_bytes = to_256(&public).to_vec();
            if validate_dh_value(&public_bytes, p_bytes).is_ok() {
                return Ok(Self {
                    private,
                    public: public_bytes,
                });
            }
        }
        err("não gerou valor DH válido")
    }

    /// Chave compartilhada: remoto^priv mod p, exatamente 256 bytes.
    pub fn shared_secret(&self, remote_public: &[u8], p_bytes: &[u8]) -> SecretResult<[u8; 256]> {
        shared_from_private(&self.private, remote_public, p_bytes)
    }
}

pub fn shared_from_private(
    private: &[u8; 256],
    remote_public: &[u8],
    p_bytes: &[u8],
) -> SecretResult<[u8; 256]> {
    validate_dh_value(remote_public, p_bytes)?;
    let p = BigUint::from_bytes_be(p_bytes);
    let remote = BigUint::from_bytes_be(remote_public);
    let a = BigUint::from_bytes_be(private);
    let shared = remote.modpow(&a, &p);
    if shared.is_zero() || shared == BigUint::one() {
        return err("segredo compartilhado degenerado");
    }
    Ok(to_256(&shared))
}

// ---------------------------------------------------------------------
// TL interno (schema end-to-end): decryptedMessageLayer e cia.
// ---------------------------------------------------------------------

const TL_VECTOR: u32 = 0x1cb5_c415;
const ID_MESSAGE: u32 = 0x91cc_4674; // decryptedMessage (layer >= 73)
const ID_MESSAGE_OLD: u32 = 0x36b0_91de; // decryptedMessage (layer < 73)
const ID_SERVICE: u32 = 0x7316_4160; // decryptedMessageService (layer >= 17)
const ID_SERVICE8: u32 = 0xaa48_327d; // decryptedMessageService (layer 8)
const ID_LAYER: u32 = 0x1be3_1789; // decryptedMessageLayer

#[derive(Debug, Clone, PartialEq)]
pub enum SecretAction {
    NotifyLayer {
        layer: i32,
    },
    RequestKey {
        exchange_id: i64,
        g_a: Vec<u8>,
    },
    AcceptKey {
        exchange_id: i64,
        g_b: Vec<u8>,
        key_fingerprint: i64,
    },
    AbortKey {
        exchange_id: i64,
    },
    CommitKey {
        exchange_id: i64,
        key_fingerprint: i64,
    },
    Noop,
    SetTtl {
        ttl_seconds: i32,
    },
    Resend {
        start_seq_no: i32,
        end_seq_no: i32,
    },
    ReadMessages {
        random_ids: Vec<i64>,
    },
    DeleteMessages {
        random_ids: Vec<i64>,
    },
    ScreenshotMessages {
        random_ids: Vec<i64>,
    },
    FlushHistory,
    Typing {
        action_ctor: u32,
    },
    /// Reação da extensão negociada (não existe no schema E2E
    /// oficial — ver `cloud_secret_ext`): só sai p/ par que já
    /// mandou uma ou com opt-in do usuário; senão o service usa
    /// fallback oficial (emoji como reply) ou não manda.
    Reaction {
        target_random_id: i64,
        emoji: String,
        custom_emoji_id: i64,
        removed: bool,
    },
    Unknown {
        ctor: u32,
    },
}

/// Info de sticker em documento secreto (atributo oficial
/// `documentAttributeSticker`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretSticker {
    pub alt: String,
    #[serde(default)]
    pub set_short_name: Option<String>,
    /// `inputStickerSetID` (id, access_hash), quando veio assim.
    #[serde(default)]
    pub set_id: Option<(i64, i64)>,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
}

/// Reação guardada/exibida numa mensagem secreta (uma por lado).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretReactionItem {
    pub emoji: String,
    #[serde(default)]
    pub custom_emoji_id: i64,
    /// `true` = nossa; `false` = do outro lado.
    pub outgoing: bool,
}

// Variantes grandes são o próprio payload da mensagem (documento
// com chave/thumb); boxear só espalharia alocação pela API.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum SecretMedia {
    Empty,
    Photo {
        thumb: Vec<u8>,
        thumb_w: i32,
        thumb_h: i32,
        w: i32,
        h: i32,
        size: i32,
        key: Vec<u8>,
        iv: Vec<u8>,
        caption: String,
    },
    Document {
        thumb: Vec<u8>,
        thumb_w: i32,
        thumb_h: i32,
        mime_type: String,
        size: i64,
        key: Vec<u8>,
        iv: Vec<u8>,
        file_name: Option<String>,
        caption: String,
        /// Presente = este documento é um sticker oficial.
        sticker: Option<SecretSticker>,
        /// Vetor de atributos cru como veio do par (re-serialização
        /// fiel de atributos que não modelamos); `None` ao montar
        /// localmente (atributos sintetizados de file_name/sticker).
        attrs_raw: Option<Vec<u8>>,
    },
    /// Documento externo encaminhado (sticker de chat normal etc.),
    /// `decryptedMessageMediaExternalDocument` oficial.
    ExternalDocument {
        id: i64,
        access_hash: i64,
        date: i32,
        mime_type: String,
        size: i32,
        thumb_raw: Vec<u8>,
        dc_id: i32,
        file_name: Option<String>,
        sticker: Option<SecretSticker>,
        attrs_raw: Option<Vec<u8>>,
    },
    GeoPoint {
        lat: f64,
        long: f64,
    },
    Contact {
        phone_number: String,
        first_name: String,
        last_name: String,
        user_id: i32,
    },
    Venue {
        lat: f64,
        long: f64,
        title: String,
        address: String,
        provider: String,
        venue_id: String,
    },
    WebPage {
        url: String,
    },
    Unknown {
        ctor: u32,
        /// Bytes crus após o construtor (preservados p/ reenvio).
        rest: Vec<u8>,
    },
}

impl SecretMedia {
    pub fn label(&self) -> Option<String> {
        match self {
            SecretMedia::Empty => None,
            SecretMedia::Photo { .. } => Some("foto".into()),
            SecretMedia::Document {
                mime_type,
                file_name,
                sticker,
                ..
            } => Some(match sticker {
                Some(st) if !st.alt.is_empty() => format!("sticker {}", st.alt),
                Some(_) => "sticker".into(),
                None => file_name
                    .clone()
                    .unwrap_or_else(|| format!("documento ({mime_type})")),
            }),
            SecretMedia::ExternalDocument {
                mime_type,
                file_name,
                sticker,
                ..
            } => Some(match sticker {
                Some(st) if !st.alt.is_empty() => format!("sticker {}", st.alt),
                Some(_) => "sticker".into(),
                None => file_name
                    .clone()
                    .unwrap_or_else(|| format!("documento ({mime_type})")),
            }),
            SecretMedia::GeoPoint { .. } => Some("localização".into()),
            SecretMedia::Venue { title, .. } => Some(format!("local {title}")),
            SecretMedia::WebPage { url } => Some(url.clone()),
            SecretMedia::Contact { first_name, .. } => Some(format!("contato {first_name}")),
            SecretMedia::Unknown { .. } => Some("mídia".into()),
        }
    }

    /// Emoji do sticker, se a mídia for sticker (documento ou externo).
    pub fn sticker_alt(&self) -> Option<&str> {
        match self {
            SecretMedia::Document { sticker, .. }
            | SecretMedia::ExternalDocument { sticker, .. } => {
                sticker.as_ref().map(|st| st.alt.as_str())
            }
            _ => None,
        }
    }

    pub fn is_sticker(&self) -> bool {
        self.sticker_alt().is_some()
    }

    /// (key, iv, tamanho) do arquivo cifrado, se houver arquivo.
    pub fn file_key_iv_size(&self) -> Option<(&[u8], &[u8], usize)> {
        match self {
            SecretMedia::Photo { key, iv, size, .. } => Some((key, iv, (*size).max(0) as usize)),
            SecretMedia::Document { key, iv, size, .. } => Some((key, iv, (*size).max(0) as usize)),
            _ => None,
        }
    }
}

// Text carrega a mídia inteira; Service é pequeno. Boxear o Text
// espalharia alocação por todos os call sites sem ganho real
// (uma mensagem por vez no caminho E2E).
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum SecretInner {
    Text {
        random_id: i64,
        ttl: i32,
        text: String,
        media: SecretMedia,
        /// Reply oficial (`reply_to_random_id`, flags.3).
        reply_to_random_id: Option<i64>,
        silent: bool,
        no_webpage: bool,
        grouped_id: Option<i64>,
        /// `Vector<MessageEntity>` cru, preservado sem interpretar.
        entities_raw: Option<Vec<u8>>,
        via_bot_name: Option<String>,
    },
    Service {
        random_id: i64,
        action: SecretAction,
    },
    Unknown {
        ctor: u32,
    },
}

impl SecretInner {
    /// Texto/mídia simples (sem reply/entidades), o caso comum.
    pub fn text(random_id: i64, ttl: i32, text: String, media: SecretMedia) -> Self {
        SecretInner::Text {
            random_id,
            ttl,
            text,
            media,
            reply_to_random_id: None,
            silent: false,
            no_webpage: false,
            grouped_id: None,
            entities_raw: None,
            via_bot_name: None,
        }
    }

    /// Mesma mensagem citando outra (reply oficial).
    pub fn with_reply(mut self, target_random_id: i64) -> Self {
        if let SecretInner::Text {
            reply_to_random_id, ..
        } = &mut self
        {
            *reply_to_random_id = Some(target_random_id);
        }
        self
    }

    pub fn random_id(&self) -> i64 {
        match self {
            SecretInner::Text { random_id, .. } | SecretInner::Service { random_id, .. } => {
                *random_id
            }
            SecretInner::Unknown { .. } => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SecretLayer {
    pub layer: i32,
    pub in_seq_no: i32,
    pub out_seq_no: i32,
    pub message: SecretInner,
}

struct Writer(Vec<u8>);
impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, data: &[u8]) {
        let len = data.len();
        if len < 254 {
            self.0.push(len as u8);
            self.0.extend_from_slice(data);
            let pad = (4 - (1 + len) % 4) % 4;
            self.0.resize(self.0.len() + pad, 0);
        } else {
            self.0.push(0xfe);
            self.0.push((len & 0xff) as u8);
            self.0.push(((len >> 8) & 0xff) as u8);
            self.0.push(((len >> 16) & 0xff) as u8);
            self.0.extend_from_slice(data);
            let pad = (4 - (4 + len) % 4) % 4;
            self.0.resize(self.0.len() + pad, 0);
        }
    }
    fn vector_long(&mut self, values: &[i64]) {
        self.u32(TL_VECTOR);
        self.i32(values.len() as i32);
        for v in values {
            self.i64(*v);
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn need(&self, n: usize) -> SecretResult<()> {
        if self.offset + n > self.data.len() {
            err("TL interno truncado")
        } else {
            Ok(())
        }
    }
    fn u32(&mut self) -> SecretResult<u32> {
        self.need(4)?;
        let mut b = [0u8; 4];
        b.copy_from_slice(&self.data[self.offset..self.offset + 4]);
        self.offset += 4;
        Ok(u32::from_le_bytes(b))
    }
    fn i32(&mut self) -> SecretResult<i32> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> SecretResult<i64> {
        self.need(8)?;
        let mut b = [0u8; 8];
        b.copy_from_slice(&self.data[self.offset..self.offset + 8]);
        self.offset += 8;
        Ok(i64::from_le_bytes(b))
    }
    fn bytes(&mut self) -> SecretResult<Vec<u8>> {
        self.need(1)?;
        let first = self.data[self.offset];
        if first < 254 {
            let len = first as usize;
            self.offset += 1;
            self.need(len)?;
            let out = self.data[self.offset..self.offset + len].to_vec();
            self.offset += len + (4 - (1 + len) % 4) % 4;
            Ok(out)
        } else if first == 0xfe {
            self.need(4)?;
            let len = self.data[self.offset + 1] as usize
                | (self.data[self.offset + 2] as usize) << 8
                | (self.data[self.offset + 3] as usize) << 16;
            self.offset += 4;
            self.need(len)?;
            let out = self.data[self.offset..self.offset + len].to_vec();
            self.offset += len + (4 - (4 + len) % 4) % 4;
            Ok(out)
        } else {
            err("bytes TL com marcador inválido")
        }
    }
    fn vector_long(&mut self) -> SecretResult<Vec<i64>> {
        if self.u32()? != TL_VECTOR {
            return err("vector TL esperado");
        }
        let count = self.i32()?;
        if !(0..=65536).contains(&count) {
            return err("vector TL grande demais");
        }
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            out.push(self.i64()?);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------
// Ponte SecretMedia <-> codec oficial (cloud_secret_ext)
// ---------------------------------------------------------------------

fn sticker_from_attrs(attrs: &[DocAttr]) -> Option<SecretSticker> {
    let (mut width, mut height) = (0, 0);
    for attr in attrs {
        if let DocAttr::ImageSize { w, h } = attr {
            width = *w;
            height = *h;
        }
    }
    attrs.iter().find_map(|attr| match attr {
        DocAttr::Sticker { alt, stickerset } => Some(SecretSticker {
            alt: alt.clone(),
            set_short_name: match stickerset {
                StickerSetRef::ShortName(name) => Some(name.clone()),
                _ => None,
            },
            set_id: match stickerset {
                StickerSetRef::Id { id, access_hash } => Some((*id, *access_hash)),
                _ => None,
            },
            width,
            height,
        }),
        _ => None,
    })
}

fn file_name_from_attrs(attrs: &[DocAttr]) -> Option<String> {
    attrs.iter().find_map(|attr| match attr {
        DocAttr::Filename(name) => Some(name.clone()),
        _ => None,
    })
}

/// Atributos sintetizados ao montar localmente (sem `attrs_raw`).
fn synth_attrs(file_name: &Option<String>, sticker: &Option<SecretSticker>) -> Vec<DocAttr> {
    let mut attrs = Vec::new();
    if let Some(st) = sticker {
        if st.width > 0 && st.height > 0 {
            attrs.push(DocAttr::ImageSize {
                w: st.width,
                h: st.height,
            });
        }
        let stickerset = match (&st.set_short_name, st.set_id) {
            (Some(name), _) => StickerSetRef::ShortName(name.clone()),
            (None, Some((id, access_hash))) => StickerSetRef::Id { id, access_hash },
            (None, None) => StickerSetRef::Empty,
        };
        attrs.push(DocAttr::Sticker {
            alt: st.alt.clone(),
            stickerset,
        });
    }
    if let Some(name) = file_name {
        attrs.push(DocAttr::Filename(name.clone()));
    }
    attrs
}

/// `Empty` vira `None`: flags.9 desligado é o texto puro oficial
/// (escrever mídia vazia com flags=0 era o bug de compatibilidade).
fn media_to_ext(media: &SecretMedia) -> Option<SecretMediaExt> {
    Some(match media {
        SecretMedia::Empty => return None,
        SecretMedia::Photo {
            thumb,
            thumb_w,
            thumb_h,
            w,
            h,
            size,
            key,
            iv,
            caption,
        } => SecretMediaExt::Photo {
            thumb: thumb.clone(),
            thumb_w: *thumb_w,
            thumb_h: *thumb_h,
            w: *w,
            h: *h,
            size: *size,
            key: key.clone(),
            iv: iv.clone(),
            caption: caption.clone(),
        },
        SecretMedia::Document {
            thumb,
            thumb_w,
            thumb_h,
            mime_type,
            size,
            key,
            iv,
            file_name,
            caption,
            sticker,
            attrs_raw,
        } => SecretMediaExt::Document {
            thumb: thumb.clone(),
            thumb_w: *thumb_w,
            thumb_h: *thumb_h,
            mime_type: mime_type.clone(),
            size: *size,
            key: key.clone(),
            iv: iv.clone(),
            attrs: synth_attrs(file_name, sticker),
            attrs_raw: attrs_raw.clone(),
            caption: caption.clone(),
        },
        SecretMedia::ExternalDocument {
            id,
            access_hash,
            date,
            mime_type,
            size,
            thumb_raw,
            dc_id,
            file_name,
            sticker,
            attrs_raw,
        } => SecretMediaExt::ExternalDocument {
            id: *id,
            access_hash: *access_hash,
            date: *date,
            mime_type: mime_type.clone(),
            size: *size,
            thumb_raw: thumb_raw.clone(),
            dc_id: *dc_id,
            attrs: synth_attrs(file_name, sticker),
            attrs_raw: attrs_raw.clone(),
        },
        SecretMedia::GeoPoint { lat, long } => SecretMediaExt::GeoPoint {
            lat: *lat,
            long: *long,
        },
        SecretMedia::Contact {
            phone_number,
            first_name,
            last_name,
            user_id,
        } => SecretMediaExt::Contact {
            phone_number: phone_number.clone(),
            first_name: first_name.clone(),
            last_name: last_name.clone(),
            user_id: *user_id,
        },
        SecretMedia::Venue {
            lat,
            long,
            title,
            address,
            provider,
            venue_id,
        } => SecretMediaExt::Venue {
            lat: *lat,
            long: *long,
            title: title.clone(),
            address: address.clone(),
            provider: provider.clone(),
            venue_id: venue_id.clone(),
        },
        SecretMedia::WebPage { url } => SecretMediaExt::WebPage { url: url.clone() },
        SecretMedia::Unknown { ctor, rest } => SecretMediaExt::Unknown {
            ctor: *ctor,
            rest: rest.clone(),
        },
    })
}

fn media_from_ext(media: Option<SecretMediaExt>) -> SecretMedia {
    match media {
        None | Some(SecretMediaExt::Empty) => SecretMedia::Empty,
        Some(SecretMediaExt::Photo {
            thumb,
            thumb_w,
            thumb_h,
            w,
            h,
            size,
            key,
            iv,
            caption,
        }) => SecretMedia::Photo {
            thumb,
            thumb_w,
            thumb_h,
            w,
            h,
            size,
            key,
            iv,
            caption,
        },
        Some(SecretMediaExt::Document {
            thumb,
            thumb_w,
            thumb_h,
            mime_type,
            size,
            key,
            iv,
            attrs,
            attrs_raw,
            caption,
        }) => SecretMedia::Document {
            thumb,
            thumb_w,
            thumb_h,
            mime_type,
            size,
            key,
            iv,
            file_name: file_name_from_attrs(&attrs),
            caption,
            sticker: sticker_from_attrs(&attrs),
            attrs_raw,
        },
        Some(SecretMediaExt::ExternalDocument {
            id,
            access_hash,
            date,
            mime_type,
            size,
            thumb_raw,
            dc_id,
            attrs,
            attrs_raw,
        }) => SecretMedia::ExternalDocument {
            id,
            access_hash,
            date,
            mime_type,
            size,
            thumb_raw,
            dc_id,
            file_name: file_name_from_attrs(&attrs),
            sticker: sticker_from_attrs(&attrs),
            attrs_raw,
        },
        Some(SecretMediaExt::GeoPoint { lat, long }) => SecretMedia::GeoPoint { lat, long },
        Some(SecretMediaExt::Contact {
            phone_number,
            first_name,
            last_name,
            user_id,
        }) => SecretMedia::Contact {
            phone_number,
            first_name,
            last_name,
            user_id,
        },
        Some(SecretMediaExt::Venue {
            lat,
            long,
            title,
            address,
            provider,
            venue_id,
        }) => SecretMedia::Venue {
            lat,
            long,
            title,
            address,
            provider,
            venue_id,
        },
        Some(SecretMediaExt::WebPage { url }) => SecretMedia::WebPage { url },
        Some(SecretMediaExt::Unknown { ctor, rest }) => SecretMedia::Unknown { ctor, rest },
    }
}

fn write_action(w: &mut Writer, action: &SecretAction) {
    match action {
        SecretAction::NotifyLayer { layer } => {
            w.u32(0xf304_8883);
            w.i32(*layer);
        }
        SecretAction::RequestKey { exchange_id, g_a } => {
            w.u32(0xf3c9_611b);
            w.i64(*exchange_id);
            w.bytes(g_a);
        }
        SecretAction::AcceptKey {
            exchange_id,
            g_b,
            key_fingerprint,
        } => {
            w.u32(0x6fe1_735b);
            w.i64(*exchange_id);
            w.bytes(g_b);
            w.i64(*key_fingerprint);
        }
        SecretAction::AbortKey { exchange_id } => {
            w.u32(0xdd05_ec6b);
            w.i64(*exchange_id);
        }
        SecretAction::CommitKey {
            exchange_id,
            key_fingerprint,
        } => {
            w.u32(0xec2e_0b9b);
            w.i64(*exchange_id);
            w.i64(*key_fingerprint);
        }
        SecretAction::Noop => w.u32(0xa82f_dd63),
        SecretAction::SetTtl { ttl_seconds } => {
            w.u32(0xa173_3aec);
            w.i32(*ttl_seconds);
        }
        SecretAction::Resend {
            start_seq_no,
            end_seq_no,
        } => {
            w.u32(0x5111_10b0);
            w.i32(*start_seq_no);
            w.i32(*end_seq_no);
        }
        SecretAction::ReadMessages { random_ids } => {
            w.u32(0x0c4f_40be);
            w.vector_long(random_ids);
        }
        SecretAction::DeleteMessages { random_ids } => {
            w.u32(0x6561_4304);
            w.vector_long(random_ids);
        }
        SecretAction::ScreenshotMessages { random_ids } => {
            w.u32(0x8ac1_f475);
            w.vector_long(random_ids);
        }
        SecretAction::FlushHistory => w.u32(0x6719_e45c),
        SecretAction::Typing { action_ctor } => {
            w.u32(0xccb2_7641);
            w.u32(*action_ctor);
        }
        // Reação nunca passa por aqui: write_inner a serializa pelo
        // codec da extensão. Cair aqui seria bug; escreve noop
        // oficial em vez de inventar bytes.
        SecretAction::Reaction { .. } => w.u32(0xa82f_dd63),
        SecretAction::Unknown { ctor } => w.u32(*ctor),
    }
}

fn read_action(r: &mut Reader) -> SecretResult<SecretAction> {
    let ctor = r.u32()?;
    Ok(match ctor {
        0xf304_8883 => SecretAction::NotifyLayer { layer: r.i32()? },
        0xf3c9_611b => SecretAction::RequestKey {
            exchange_id: r.i64()?,
            g_a: r.bytes()?,
        },
        0x6fe1_735b => SecretAction::AcceptKey {
            exchange_id: r.i64()?,
            g_b: r.bytes()?,
            key_fingerprint: r.i64()?,
        },
        0xdd05_ec6b => SecretAction::AbortKey {
            exchange_id: r.i64()?,
        },
        0xec2e_0b9b => SecretAction::CommitKey {
            exchange_id: r.i64()?,
            key_fingerprint: r.i64()?,
        },
        0xa82f_dd63 => SecretAction::Noop,
        0xa173_3aec => SecretAction::SetTtl {
            ttl_seconds: r.i32()?,
        },
        0x5111_10b0 => SecretAction::Resend {
            start_seq_no: r.i32()?,
            end_seq_no: r.i32()?,
        },
        0x0c4f_40be => SecretAction::ReadMessages {
            random_ids: r.vector_long()?,
        },
        0x6561_4304 => SecretAction::DeleteMessages {
            random_ids: r.vector_long()?,
        },
        0x8ac1_f475 => SecretAction::ScreenshotMessages {
            random_ids: r.vector_long()?,
        },
        0x6719_e45c => SecretAction::FlushHistory,
        0xccb2_7641 => SecretAction::Typing {
            action_ctor: r.u32()?,
        },
        _ => SecretAction::Unknown { ctor },
    })
}

/// Escreve a mensagem interna pelo codec oficial
/// (`cloud_secret_ext`): flags corretas (mídia só com flags.9,
/// reply flags.3, entidades/grouped/silent preservados) e reação
/// pela extensão negociada. Antes: flags=0 + mídia incondicional,
/// que um par oficial lia sem mídia e texto puro oficial quebrava
/// a nossa leitura.
fn write_inner(w: &mut Writer, message: &SecretInner) -> SecretResult<()> {
    match message {
        SecretInner::Text {
            random_id,
            ttl,
            text,
            media,
            reply_to_random_id,
            silent,
            no_webpage,
            grouped_id,
            entities_raw,
            via_bot_name,
        } => {
            let ext = SecretTextExt {
                random_id: *random_id,
                ttl: *ttl,
                text: text.clone(),
                media: media_to_ext(media),
                entities_raw: entities_raw.clone(),
                via_bot_name: via_bot_name.clone(),
                reply_to_random_id: *reply_to_random_id,
                grouped_id: *grouped_id,
                silent: *silent,
                no_webpage: *no_webpage,
            };
            let bytes = cloud_secret_ext::serialize_decrypted_message(&ext)
                .map_err(|e| SecretError(e.to_string()))?;
            w.0.extend_from_slice(&bytes);
        }
        SecretInner::Service {
            random_id,
            action:
                SecretAction::Reaction {
                    target_random_id,
                    emoji,
                    custom_emoji_id,
                    removed,
                },
        } => {
            let reaction = cloud_secret_ext::SecretReaction {
                target_random_id: *target_random_id,
                emoji: emoji.clone(),
                custom_emoji_id: *custom_emoji_id,
                removed: *removed,
            };
            let bytes = cloud_secret_ext::serialize_reaction_service(*random_id, &reaction);
            w.0.extend_from_slice(&bytes);
        }
        SecretInner::Service { random_id, action } => {
            w.u32(ID_SERVICE);
            w.i64(*random_id);
            write_action(w, action);
        }
        SecretInner::Unknown { ctor } => w.u32(*ctor),
    }
    Ok(())
}

fn read_inner(r: &mut Reader) -> SecretResult<SecretInner> {
    let start = r.offset;
    let ctor = r.u32()?;
    match ctor {
        ID_MESSAGE | ID_MESSAGE_OLD => {
            // Codec oficial respeita as flags: texto puro sem mídia
            // lê certo; mídia/sticker/reply/entidades vêm junto.
            // (Bytes legados nossos flags=0 + mídia vazia no fim
            // também leem: mídia extra é ignorada, como no oficial.)
            let parsed = cloud_secret_ext::parse_decrypted_message(&r.data[start..])
                .map_err(|e| SecretError(e.to_string()))?;
            r.offset = r.data.len();
            Ok(SecretInner::Text {
                random_id: parsed.random_id,
                ttl: parsed.ttl,
                text: parsed.text,
                media: media_from_ext(parsed.media),
                reply_to_random_id: parsed.reply_to_random_id,
                silent: parsed.silent,
                no_webpage: parsed.no_webpage,
                grouped_id: parsed.grouped_id,
                entities_raw: parsed.entities_raw,
                via_bot_name: parsed.via_bot_name,
            })
        }
        ID_SERVICE => {
            // Extensão de reação primeiro; ação oficial cai no
            // parser de sempre.
            match cloud_secret_ext::parse_reaction_service(&r.data[start..]) {
                Ok(Some((random_id, reaction))) => {
                    r.offset = r.data.len();
                    return Ok(SecretInner::Service {
                        random_id,
                        action: SecretAction::Reaction {
                            target_random_id: reaction.target_random_id,
                            emoji: reaction.emoji,
                            custom_emoji_id: reaction.custom_emoji_id,
                            removed: reaction.removed,
                        },
                    });
                }
                Ok(None) => {}
                Err(e) => return err(e.to_string()),
            }
            let random_id = r.i64()?;
            let action = read_action(r)?;
            Ok(SecretInner::Service { random_id, action })
        }
        ID_SERVICE8 => {
            let random_id = r.i64()?;
            let action = read_action(r)?;
            Ok(SecretInner::Service { random_id, action })
        }
        _ => Ok(SecretInner::Unknown { ctor }),
    }
}

/// Serializa a camada completa (random_bytes de 15/19/23, layer,
/// seq_nos, mensagem), pronta p/ [`encrypt_message`].
pub fn serialize_layer(layer: &SecretLayer) -> SecretResult<Vec<u8>> {
    let mut w = Writer(Vec::new());
    w.u32(ID_LAYER);
    let filler = [15usize, 19, 23][(random_bytes(1)?[0] % 3) as usize];
    w.bytes(&random_bytes(filler)?);
    w.i32(layer.layer);
    w.i32(layer.in_seq_no);
    w.i32(layer.out_seq_no);
    write_inner(&mut w, &layer.message)?;
    Ok(w.0)
}

pub fn deserialize_layer(data: &[u8]) -> SecretResult<SecretLayer> {
    let mut r = Reader { data, offset: 0 };
    let ctor = r.u32()?;
    if ctor == ID_SERVICE8 {
        // notify_layer antigo, sem envelope de camada:
        // random_id, random_bytes, action.
        let random_id = r.i64()?;
        let _random = r.bytes()?;
        let action = read_action(&mut r)?;
        return Ok(SecretLayer {
            layer: 8,
            in_seq_no: 0,
            out_seq_no: 0,
            message: SecretInner::Service { random_id, action },
        });
    }
    if ctor != ID_LAYER {
        return err(format!("envelope secreto desconhecido {ctor:#x}"));
    }
    let _random = r.bytes()?;
    let layer = r.i32()?;
    let in_seq_no = r.i32()?;
    let out_seq_no = r.i32()?;
    let message = read_inner(&mut r)?;
    Ok(SecretLayer {
        layer,
        in_seq_no,
        out_seq_no,
        message,
    })
}

/// notify_layer no formato layer-8 (é assim que o oficial anuncia a
/// layer logo após o handshake, p/ cliente antigo entender).
pub fn serialize_notify_layer8(layer: i32) -> SecretResult<Vec<u8>> {
    let mut w = Writer(Vec::new());
    w.u32(ID_SERVICE8);
    w.i64(random_i64()?);
    w.bytes(&random_bytes(15)?);
    write_action(&mut w, &SecretAction::NotifyLayer { layer });
    Ok(w.0)
}

// ---------------------------------------------------------------------
// Estado de um chat secreto + cofre cifrado em disco
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretChatStatus {
    /// Pedimos e o outro lado ainda não aceitou.
    Waiting,
    /// O outro lado pediu; falta aceitar/recusar aqui.
    Requested,
    /// Chave estabelecida: pode conversar.
    Ready,
    /// Encerrado (por nós ou pelo outro lado).
    Discarded,
}

/// Mensagem secreta guardada só localmente (histórico não existe no
/// servidor). Vai dentro do cofre cifrado.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecretStoredMessage {
    pub random_id: i64,
    pub text: String,
    pub outgoing: bool,
    pub date: i64,
    pub ttl: i32,
    #[serde(default)]
    pub media_label: Option<String>,
    /// Arquivo cifrado no servidor p/ baixar depois (id/hash/dc) e
    /// a chave de uso único que veio dentro da mensagem.
    #[serde(default)]
    pub file: Option<SecretStoredFile>,
    #[serde(default)]
    pub read: bool,
    /// Reply oficial: random_id citado, se houver.
    #[serde(default)]
    pub reply_to_random_id: Option<i64>,
    /// Emoji do sticker, quando a mídia é sticker.
    #[serde(default)]
    pub sticker_alt: Option<String>,
    /// Reações (extensão negociada; no máximo uma por lado).
    #[serde(default)]
    pub reactions: Vec<SecretReactionItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecretStoredFile {
    pub file_id: i64,
    pub access_hash: i64,
    pub dc_id: i32,
    pub key_hex: String,
    pub iv_hex: String,
    pub size: usize,
    pub file_name: String,
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Estado completo de um chat. Serializado só dentro do cofre
/// cifrado — `auth_key` e expoente privado nunca vão em claro.
#[derive(Clone, Serialize, Deserialize)]
pub struct SecretChatState {
    pub id: i32,
    pub access_hash: i64,
    pub peer_user_id: i64,
    pub peer_name: String,
    /// Nós criamos o chat (admin = originador no protocolo).
    pub admin: bool,
    pub status: SecretChatStatus,
    /// Chave compartilhada atual (hex, 256 bytes), quando Ready.
    #[serde(default)]
    pub auth_key_hex: Option<String>,
    /// Chave inicial (hex) — o fingerprint visual deriva dela e não
    /// muda com re-keying, igual ao oficial.
    #[serde(default)]
    pub initial_key_hex: Option<String>,
    /// Expoente privado pendente do handshake (hex), só até o Ready.
    #[serde(default)]
    pub pending_private_hex: Option<String>,
    /// g_a recebido num pedido ainda não aceito (hex).
    #[serde(default)]
    pub pending_g_a_hex: Option<String>,
    /// Contadores crus de seq_no (o fio é raw*2 + x).
    #[serde(default)]
    pub in_seq: i32,
    #[serde(default)]
    pub out_seq: i32,
    #[serde(default = "default_remote_layer")]
    pub remote_layer: i32,
    #[serde(default)]
    pub ttl: i32,
    #[serde(default)]
    pub unread: i32,
    #[serde(default)]
    pub created_at: i64,
    /// PFS: mensagens cifradas/decifradas com a chave atual e desde
    /// quando ela vale. Re-keying após 100 msgs ou 1 semana de uso.
    #[serde(default)]
    pub msgs_with_key: i32,
    #[serde(default)]
    pub key_since: i64,
    /// Re-keying em andamento: (exchange_id, expoente privado hex).
    #[serde(default)]
    pub rekey_exchange_id: Option<i64>,
    #[serde(default)]
    pub rekey_private_hex: Option<String>,
    /// Nova chave aguardando commit (hex) + fingerprint dela.
    #[serde(default)]
    pub rekey_new_key_hex: Option<String>,
    /// Wire seq_nos que faltam (gap aguardando resend).
    #[serde(default)]
    pub missing_seqs: Vec<i32>,
    #[serde(default)]
    pub messages: Vec<SecretStoredMessage>,
    /// O par já mandou reação da extensão (negociação provada).
    #[serde(default)]
    pub ext_peer_sent_reaction: bool,
    /// Usuário ligou a reação estendida neste chat (opt-in).
    #[serde(default)]
    pub ext_reaction_user_enabled: bool,
}

fn default_remote_layer() -> i32 {
    46
}

impl std::fmt::Debug for SecretChatState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretChatState")
            .field("id", &self.id)
            .field("peer_name", &self.peer_name)
            .field("admin", &self.admin)
            .field("status", &self.status)
            .field(
                "auth_key",
                &self.auth_key_hex.as_ref().map(|_| "<redigido>"),
            )
            .finish_non_exhaustive()
    }
}

impl SecretChatState {
    pub fn new_waiting(
        id: i32,
        access_hash: i64,
        peer_user_id: i64,
        peer_name: String,
        private: &[u8; 256],
        now: i64,
    ) -> Self {
        Self {
            id,
            access_hash,
            peer_user_id,
            peer_name,
            admin: true,
            status: SecretChatStatus::Waiting,
            auth_key_hex: None,
            initial_key_hex: None,
            pending_private_hex: Some(to_hex(private)),
            pending_g_a_hex: None,
            in_seq: 0,
            out_seq: 0,
            remote_layer: 46,
            ttl: 0,
            unread: 0,
            created_at: now,
            msgs_with_key: 0,
            key_since: 0,
            rekey_exchange_id: None,
            rekey_private_hex: None,
            rekey_new_key_hex: None,
            missing_seqs: Vec::new(),
            messages: Vec::new(),
            ext_peer_sent_reaction: false,
            ext_reaction_user_enabled: false,
        }
    }

    pub fn new_requested(
        id: i32,
        access_hash: i64,
        peer_user_id: i64,
        peer_name: String,
        g_a: &[u8],
        now: i64,
    ) -> Self {
        Self {
            id,
            access_hash,
            peer_user_id,
            peer_name,
            admin: false,
            status: SecretChatStatus::Requested,
            auth_key_hex: None,
            initial_key_hex: None,
            pending_private_hex: None,
            pending_g_a_hex: Some(to_hex(g_a)),
            in_seq: 0,
            out_seq: 0,
            remote_layer: 46,
            ttl: 0,
            unread: 0,
            created_at: now,
            msgs_with_key: 0,
            key_since: 0,
            rekey_exchange_id: None,
            rekey_private_hex: None,
            rekey_new_key_hex: None,
            missing_seqs: Vec::new(),
            messages: Vec::new(),
            ext_peer_sent_reaction: false,
            ext_reaction_user_enabled: false,
        }
    }

    pub fn auth_key(&self) -> Option<[u8; 256]> {
        let bytes = from_hex(self.auth_key_hex.as_deref()?)?;
        bytes.try_into().ok()
    }

    pub fn set_ready(&mut self, key: [u8; 256], now: i64) {
        self.auth_key_hex = Some(to_hex(&key));
        if self.initial_key_hex.is_none() {
            self.initial_key_hex = Some(to_hex(&key));
        }
        self.pending_private_hex = None;
        self.pending_g_a_hex = None;
        self.status = SecretChatStatus::Ready;
        self.key_since = now;
        self.msgs_with_key = 0;
    }

    /// Paridade do nosso out_seq_no no fio: originador ímpar.
    fn out_x(&self) -> i32 {
        if self.admin {
            1
        } else {
            0
        }
    }
    fn in_x(&self) -> i32 {
        if self.admin {
            0
        } else {
            1
        }
    }
    pub fn wire_out_seq(&self) -> i32 {
        self.out_seq * 2 + self.out_x()
    }
    pub fn wire_in_seq(&self) -> i32 {
        self.in_seq * 2 + self.in_x()
    }

    /// Monta e cifra uma mensagem de saída, avançando o out_seq.
    /// O in_seq_no anunciado é o próximo esperado do outro lado.
    pub fn encrypt_outgoing(&mut self, message: SecretInner) -> SecretResult<Vec<u8>> {
        let key = self
            .auth_key()
            .ok_or_else(|| SecretError("chat sem chave".into()))?;
        let layer = SecretLayer {
            layer: SECRET_LAYER,
            in_seq_no: self.wire_in_seq(),
            out_seq_no: self.wire_out_seq(),
            message,
        };
        let blob = encrypt_message(&key, &serialize_layer(&layer)?, self.admin)?;
        self.out_seq += 1;
        self.msgs_with_key += 1;
        Ok(blob)
    }

    /// Decifra uma mensagem de entrada e valida o seq_no.
    /// Retorna a camada e, se houve salto (mensagens perdidas), o
    /// intervalo cru que falta p/ pedir resend.
    pub fn decrypt_incoming(
        &mut self,
        data: &[u8],
    ) -> SecretResult<(SecretLayer, Option<(i32, i32)>)> {
        let key = self
            .auth_key()
            .ok_or_else(|| SecretError("chat sem chave".into()))?;
        // Re-keying: durante a troca, o outro lado pode já estar
        // usando a chave nova (commit) ou ainda a velha. Tenta a
        // atual e, se falhar, a nova pendente — promovendo-a.
        let plain = match decrypt_message(&key, data, self.admin) {
            Ok(p) => p,
            Err(e) => {
                let promoted = self
                    .rekey_new_key_hex
                    .as_deref()
                    .and_then(from_hex)
                    .and_then(|b| <[u8; 256]>::try_from(b).ok())
                    .and_then(|new_key| {
                        decrypt_message(&new_key, data, self.admin)
                            .ok()
                            .map(|p| (new_key, p))
                    });
                match promoted {
                    Some((new_key, p)) => {
                        self.auth_key_hex = Some(to_hex(&new_key));
                        self.rekey_new_key_hex = None;
                        self.rekey_exchange_id = None;
                        self.rekey_private_hex = None;
                        self.msgs_with_key = 0;
                        p
                    }
                    None => return Err(e),
                }
            }
        };
        let layer = deserialize_layer(&plain)?;
        if layer.layer > self.remote_layer {
            self.remote_layer = layer.layer;
        }
        // Validação de seq_no (mensagens layer-8 não têm seq).
        let mut gap = None;
        if layer.layer >= 17 {
            if (layer.out_seq_no - self.in_x()) % 2 != 0 || layer.out_seq_no < 0 {
                return err("seq_no com paridade errada");
            }
            let expected = self.wire_in_seq();
            if layer.out_seq_no < expected {
                // Reenvio preenchendo gap é bem-vindo; duplicado
                // fora do gap é replay e é descartado.
                if let Some(pos) = self
                    .missing_seqs
                    .iter()
                    .position(|s| *s == layer.out_seq_no)
                {
                    self.missing_seqs.remove(pos);
                } else {
                    return err("seq_no repetido/antigo: possível replay");
                }
            } else {
                if layer.out_seq_no > expected {
                    let mut seq = expected;
                    while seq < layer.out_seq_no {
                        if !self.missing_seqs.contains(&seq) {
                            self.missing_seqs.push(seq);
                        }
                        seq += 2;
                    }
                    gap = Some((expected, layer.out_seq_no - 2));
                }
                self.in_seq = (layer.out_seq_no - self.in_x()) / 2 + 1;
            }
        }
        self.msgs_with_key += 1;
        Ok((layer, gap))
    }

    /// PFS: hora de trocar a chave? (100+ msgs ou 1 semana de uso,
    /// tendo cifrado ao menos uma mensagem — regra do oficial.)
    pub fn should_rekey(&self, now: i64) -> bool {
        self.status == SecretChatStatus::Ready
            && self.rekey_exchange_id.is_none()
            && self.out_seq > 0
            && (self.msgs_with_key > 100
                || (self.key_since > 0 && now - self.key_since > 7 * 24 * 3600))
    }

    /// Capacidade negociada da extensão de reação neste chat.
    pub fn ext_capability(&self) -> cloud_secret_ext::ExtCapability {
        cloud_secret_ext::ExtCapability {
            peer_sent_extension: self.ext_peer_sent_reaction,
            user_enabled: self.ext_reaction_user_enabled,
        }
    }

    /// Aplica/remove a reação de um lado numa mensagem guardada
    /// (uma por lado: nova substitui a anterior do mesmo lado).
    /// Devolve `false` se a mensagem alvo não está no histórico.
    pub fn apply_reaction(
        &mut self,
        target_random_id: i64,
        reaction: SecretReactionItem,
        removed: bool,
    ) -> bool {
        let Some(msg) = self
            .messages
            .iter_mut()
            .find(|m| m.random_id == target_random_id)
        else {
            return false;
        };
        msg.reactions.retain(|r| r.outgoing != reaction.outgoing);
        if !removed {
            msg.reactions.push(reaction);
        }
        true
    }

    pub fn summary(&self) -> SecretChatSummary {
        let initial = self
            .initial_key_hex
            .as_deref()
            .and_then(from_hex)
            .and_then(|b| <[u8; 256]>::try_from(b).ok());
        let last = self.messages.last();
        SecretChatSummary {
            id: self.id,
            peer_user_id: self.peer_user_id,
            peer_name: self.peer_name.clone(),
            admin: self.admin,
            status: self.status,
            ttl: self.ttl,
            unread: self.unread,
            preview: last
                .map(|m| {
                    if m.text.is_empty() {
                        m.media_label.clone().unwrap_or_default()
                    } else {
                        m.text.clone()
                    }
                })
                .unwrap_or_default(),
            last_date: last.map(|m| m.date).unwrap_or(self.created_at),
            fingerprint_emojis: initial.as_ref().map(fingerprint_emojis).unwrap_or_default(),
            fingerprint_hex: initial.as_ref().map(fingerprint_hex).unwrap_or_default(),
        }
    }
}

/// Visão p/ a UI (sem nenhum material de chave).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecretChatSummary {
    pub id: i32,
    pub peer_user_id: i64,
    pub peer_name: String,
    pub admin: bool,
    pub status: SecretChatStatus,
    pub ttl: i32,
    pub unread: i32,
    pub preview: String,
    pub last_date: i64,
    pub fingerprint_emojis: Vec<String>,
    pub fingerprint_hex: String,
}

/// Mensagem secreta p/ a UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecretMessageItem {
    pub random_id: i64,
    pub text: String,
    pub outgoing: bool,
    pub date: i64,
    pub ttl: i32,
    pub media_label: Option<String>,
    pub has_file: bool,
    pub read: bool,
    /// Reply oficial: random_id citado, se houver.
    #[serde(default)]
    pub reply_to_random_id: Option<i64>,
    /// Emoji do sticker, quando a mídia é sticker.
    #[serde(default)]
    pub sticker_alt: Option<String>,
    /// Reações (no máximo uma por lado).
    #[serde(default)]
    pub reactions: Vec<SecretReactionItem>,
}

impl From<&SecretStoredMessage> for SecretMessageItem {
    fn from(m: &SecretStoredMessage) -> Self {
        Self {
            random_id: m.random_id,
            text: m.text.clone(),
            outgoing: m.outgoing,
            date: m.date,
            ttl: m.ttl,
            media_label: m.media_label.clone(),
            has_file: m.file.is_some(),
            read: m.read,
            reply_to_random_id: m.reply_to_random_id,
            sticker_alt: m.sticker_alt.clone(),
            reactions: m.reactions.clone(),
        }
    }
}

// ---------------------------------------------------------------------
// Cofre: JSON cifrado (AES-256-CTR + HMAC-SHA256, PBKDF2 do api_hash)
// ---------------------------------------------------------------------

const VAULT_MAGIC: &[u8; 8] = b"TGRSEC01";
const VAULT_ITERATIONS: u32 = 120_000;

#[derive(Default, Serialize, Deserialize)]
pub struct SecretVault {
    pub chats: HashMap<i32, SecretChatState>,
    /// Parâmetros DH cacheados (g, p hex, versão).
    #[serde(default)]
    pub dh_g: i32,
    #[serde(default)]
    pub dh_p_hex: String,
    #[serde(default)]
    pub dh_version: i32,
    /// Maior qts já confirmado ao servidor (receivedQueue).
    #[serde(default)]
    pub max_qts: i32,
}

fn vault_keys(api_hash: &str, salt: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut derived = [0u8; 64];
    // pbkdf2 0.13: pbkdf2::<Hmac<Sha256>>(senha, salt, iters, out)
    let _ =
        pbkdf2::pbkdf2::<Hmac<Sha256>>(api_hash.as_bytes(), salt, VAULT_ITERATIONS, &mut derived);
    let mut enc = [0u8; 32];
    let mut mac = [0u8; 32];
    enc.copy_from_slice(&derived[..32]);
    mac.copy_from_slice(&derived[32..]);
    (enc, mac)
}

impl SecretVault {
    pub fn path() -> PathBuf {
        crate::config::data_dir().join("secret-vault.bin")
    }

    /// Abre o cofre; arquivo inexistente = cofre vazio. Senha
    /// (api_hash) errada ou arquivo adulterado = erro, sem vazar nada.
    pub fn load(api_hash: &str) -> SecretResult<Self> {
        Self::load_from(&Self::path(), api_hash)
    }

    pub fn load_from(path: &Path, api_hash: &str) -> SecretResult<Self> {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return err(format!("ler cofre secreto: {e}")),
        };
        // magic(8) || salt(16) || iv(16) || hmac(32) || ciphertext
        if data.len() < 8 + 16 + 16 + 32 || &data[..8] != VAULT_MAGIC {
            return err("cofre secreto corrompido ou de outra versão");
        }
        let salt = &data[8..24];
        let iv: [u8; 16] = data[24..40].try_into().unwrap_or([0; 16]);
        let tag = &data[40..72];
        let ciphertext = &data[72..];
        let (enc_key, mac_key) = vault_keys(api_hash, salt);
        let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key)
            .map_err(|e| SecretError(format!("hmac: {e}")))?;
        mac.update(&data[..40]);
        mac.update(ciphertext);
        mac.verify_slice(tag).map_err(|_| {
            SecretError("cofre secreto: api_hash não confere ou arquivo adulterado".into())
        })?;
        let mut plain = ciphertext.to_vec();
        ctr_crypt(&mut plain, &enc_key, &iv);
        serde_json::from_slice(&plain)
            .map_err(|e| SecretError(format!("cofre secreto ilegível: {e}")))
    }

    pub fn save(&self, api_hash: &str) -> SecretResult<()> {
        self.save_to(&Self::path(), api_hash)
    }

    pub fn save_to(&self, path: &Path, api_hash: &str) -> SecretResult<()> {
        let plain =
            serde_json::to_vec(self).map_err(|e| SecretError(format!("serializar cofre: {e}")))?;
        let salt = random_bytes(16)?;
        let iv_bytes = random_bytes(16)?;
        let iv: [u8; 16] = iv_bytes.try_into().unwrap_or([0; 16]);
        let (enc_key, mac_key) = vault_keys(api_hash, &salt);
        let mut ciphertext = plain;
        ctr_crypt(&mut ciphertext, &enc_key, &iv);
        let mut out = Vec::with_capacity(72 + ciphertext.len());
        out.extend_from_slice(VAULT_MAGIC);
        out.extend_from_slice(&salt);
        out.extend_from_slice(&iv);
        let mut mac = Hmac::<Sha256>::new_from_slice(&mac_key)
            .map_err(|e| SecretError(format!("hmac: {e}")))?;
        mac.update(&out);
        mac.update(&ciphertext);
        out.extend_from_slice(&mac.finalize().into_bytes());
        out.extend_from_slice(&ciphertext);
        write_private(path, &out).map_err(|e| SecretError(format!("gravar cofre: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Primo seguro de 2048 bits do RFC 3526 (grupo 14), g=2 —
    /// mesmo formato do que o getDhConfig entrega.
    fn test_prime() -> Vec<u8> {
        from_hex(concat!(
            "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74",
            "020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f1437",
            "4fe1356d6d51c245e485b576625e7ec6f44c42e9a637ed6b0bff5cb6f406b7ed",
            "ee386bfb5a899fa5ae9f24117c4b1fe649286651ece45b3dc2007cb8a163bf05",
            "98da48361c55d39a69163fa8fd24cf5f83655d23dca3ad961c62f356208552bb",
            "9ed529077096966d670c354e4abc9804f1746c08ca18217c32905e462e36ce3b",
            "e39e772c180e86039b2783a2ec07a28fb5c55df06f4c52c9de2bcbf695581718",
            "3995497cea956ae515d2261898fa051015728e5a8aacaa68ffffffffffffffff"
        ))
        .expect("hex do primo")
    }

    #[test]
    fn dh_valida_e_rejeita() {
        let p = test_prime();
        validate_dh_params(2, &p).expect("primo RFC3526 válido p/ g=2");
        assert!(validate_dh_params(9, &p).is_err());
        assert!(validate_dh_params(2, &[0xff; 128]).is_err());
        // g_a degenerado (1, p-1, pequeno) é rejeitado.
        assert!(
            validate_dh_value(&[0u8; 255].into_iter().chain([1]).collect::<Vec<_>>(), &p).is_err()
        );
        let mut small = vec![0u8; 256];
        small[255] = 42;
        assert!(validate_dh_value(&small, &p).is_err());
    }

    #[test]
    fn alice_bob_handshake_e_mensagens() {
        let p = test_prime();
        // Alice pede, Bob aceita: os dois chegam na mesma chave.
        let alice_dh = DhExchange::generate(2, &p, b"entropia-servidor").expect("dh alice");
        let bob_dh = DhExchange::generate(2, &p, &[]).expect("dh bob");
        let bob_key = bob_dh
            .shared_secret(&alice_dh.public, &p)
            .expect("chave bob");
        let alice_key = alice_dh
            .shared_secret(&bob_dh.public, &p)
            .expect("chave alice");
        assert_eq!(alice_key, bob_key);
        assert_eq!(key_fingerprint(&alice_key), key_fingerprint(&bob_key));
        assert_eq!(fingerprint_emojis(&alice_key).len(), 4);
        assert_eq!(fingerprint_emojis(&alice_key), fingerprint_emojis(&bob_key));

        // Estados completos trocando mensagens nos dois sentidos.
        let mut alice =
            SecretChatState::new_waiting(1, 10, 200, "Bob".into(), &alice_dh.private, 1000);
        alice.set_ready(alice_key, 1000);
        let mut bob =
            SecretChatState::new_requested(1, 10, 100, "Alice".into(), &alice_dh.public, 1000);
        bob.set_ready(bob_key, 1000);

        for i in 0..3 {
            let blob = alice
                .encrypt_outgoing(SecretInner::text(
                    100 + i,
                    60,
                    format!("oi bob {i} 🔒"),
                    SecretMedia::Empty,
                ))
                .expect("alice cifra");
            let (layer, gap) = bob.decrypt_incoming(&blob).expect("bob decifra");
            assert_eq!(gap, None);
            match layer.message {
                SecretInner::Text { text, ttl, .. } => {
                    assert_eq!(text, format!("oi bob {i} 🔒"));
                    assert_eq!(ttl, 60);
                }
                other => panic!("esperava texto, veio {other:?}"),
            }
            // Replay do mesmo blob é rejeitado.
            assert!(bob.decrypt_incoming(&blob).is_err());
        }
        let blob = bob
            .encrypt_outgoing(SecretInner::Service {
                random_id: 7,
                action: SecretAction::SetTtl { ttl_seconds: 30 },
            })
            .expect("bob cifra service");
        let (layer, _) = alice.decrypt_incoming(&blob).expect("alice decifra");
        assert_eq!(
            layer.message,
            SecretInner::Service {
                random_id: 7,
                action: SecretAction::SetTtl { ttl_seconds: 30 }
            }
        );
        // Blob adulterado não decifra.
        let mut bad = alice
            .encrypt_outgoing(SecretInner::text(999, 0, "x".into(), SecretMedia::Empty))
            .expect("cifra");
        let n = bad.len();
        bad[n - 1] ^= 0xff;
        assert!(bob.decrypt_incoming(&bad).is_err());
    }

    #[test]
    fn gap_e_resend_preenchendo() {
        let p = test_prime();
        let a_dh = DhExchange::generate(2, &p, &[]).expect("dh a");
        let b_dh = DhExchange::generate(2, &p, &[]).expect("dh b");
        let key = a_dh.shared_secret(&b_dh.public, &p).expect("chave");
        let mut alice = SecretChatState::new_waiting(2, 10, 200, "Bob".into(), &a_dh.private, 0);
        alice.set_ready(key, 0);
        let mut bob = SecretChatState::new_requested(2, 10, 100, "Alice".into(), &a_dh.public, 0);
        bob.set_ready(key, 0);

        let mk = |alice: &mut SecretChatState, id: i64| {
            alice
                .encrypt_outgoing(SecretInner::text(
                    id,
                    0,
                    format!("m{id}"),
                    SecretMedia::Empty,
                ))
                .expect("cifra")
        };
        let m1 = mk(&mut alice, 1);
        let m2 = mk(&mut alice, 2);
        let m3 = mk(&mut alice, 3);
        // m2 chega antes: gap sinalizado, mensagem aceita.
        let (_, gap) = bob.decrypt_incoming(&m2).expect("m2");
        assert_eq!(gap, Some((1, 1)));
        // Resend de m1 preenche o gap; m3 segue normal.
        bob.decrypt_incoming(&m1).expect("m1 resend");
        let (_, gap) = bob.decrypt_incoming(&m3).expect("m3");
        assert_eq!(gap, None);
        assert!(bob.missing_seqs.is_empty());
    }

    #[test]
    fn tl_interno_roundtrip() {
        let cases = vec![
            SecretInner::text(
                -5,
                0,
                "texto com acento e emoji 🦀".into(),
                SecretMedia::Document {
                    thumb: vec![1, 2, 3],
                    thumb_w: 10,
                    thumb_h: 10,
                    mime_type: "application/pdf".into(),
                    size: 12345,
                    key: vec![7; 32],
                    iv: vec![9; 32],
                    file_name: Some("doc.pdf".into()),
                    caption: "legenda".into(),
                    sticker: None,
                    attrs_raw: None,
                },
            ),
            SecretInner::text(
                6,
                10,
                String::new(),
                SecretMedia::Photo {
                    thumb: vec![],
                    thumb_w: 0,
                    thumb_h: 0,
                    w: 800,
                    h: 600,
                    size: 999,
                    key: vec![1; 32],
                    iv: vec![2; 32],
                    caption: "foto".into(),
                },
            ),
            SecretInner::Service {
                random_id: 7,
                action: SecretAction::ReadMessages {
                    random_ids: vec![1, 2, 3],
                },
            },
            SecretInner::Service {
                random_id: 8,
                action: SecretAction::RequestKey {
                    exchange_id: 42,
                    g_a: vec![3; 256],
                },
            },
        ];
        for message in cases {
            let layer = SecretLayer {
                layer: SECRET_LAYER,
                in_seq_no: 4,
                out_seq_no: 5,
                message: message.clone(),
            };
            let bytes = serialize_layer(&layer).expect("serializa");
            let parsed = deserialize_layer(&bytes).expect("desserializa");
            assert_eq!(parsed.message.random_id(), layer.message.random_id());
            // Segunda volta é idempotente (attrs_raw preservado).
            let bytes2 = serialize_layer(&parsed).expect("re-serializa");
            assert_eq!(deserialize_layer(&bytes2).expect("re-desserializa"), parsed);
        }
        // notify_layer formato layer-8 também parseia.
        let bytes = serialize_notify_layer8(SECRET_LAYER).expect("notify");
        let layer = deserialize_layer(&bytes).expect("parse notify");
        assert_eq!(
            layer.message,
            SecretInner::Service {
                random_id: layer.message.random_id(),
                action: SecretAction::NotifyLayer {
                    layer: SECRET_LAYER
                }
            }
        );
    }

    #[test]
    fn arquivo_secreto_roundtrip() {
        let plain = b"conteudo secreto do arquivo".repeat(100);
        let (key, iv, cipher) = file_encrypt(&plain).expect("cifra arquivo");
        assert_ne!(cipher[..plain.len()], plain[..]);
        let back = file_decrypt(&cipher, &key, &iv, plain.len()).expect("decifra arquivo");
        assert_eq!(back, plain);
        assert_ne!(file_key_fingerprint(&key, &iv), 0);
    }

    #[test]
    fn cofre_cifrado_roundtrip_e_senha_errada() {
        let dir = std::env::temp_dir().join(format!("tgr-vault-test-{}", std::process::id()));
        let path = dir.join("vault.bin");
        let mut vault = SecretVault::default();
        let mut chat = SecretChatState::new_waiting(9, 55, 777, "Ana".into(), &[3u8; 256], 100);
        chat.set_ready([9u8; 256], 100);
        chat.messages.push(SecretStoredMessage {
            random_id: 1,
            text: "segredo".into(),
            outgoing: false,
            date: 100,
            ttl: 0,
            media_label: None,
            file: None,
            read: false,
            reply_to_random_id: None,
            sticker_alt: None,
            reactions: Vec::new(),
        });
        vault.chats.insert(9, chat);
        vault
            .save_to(&path, "api-hash-do-usuario")
            .expect("salva cofre");

        // Em disco não aparece nem a chave nem o texto.
        let raw = std::fs::read(&path).expect("lê raw");
        assert!(!raw.windows(7).any(|w| w == b"segredo"));
        assert!(!raw.windows(16).any(|w| w == [9u8; 16]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let loaded = SecretVault::load_from(&path, "api-hash-do-usuario").expect("abre cofre");
        let chat = loaded.chats.get(&9).expect("chat no cofre");
        assert_eq!(chat.auth_key(), Some([9u8; 256]));
        assert_eq!(chat.messages[0].text, "segredo");
        // api_hash errado não abre.
        assert!(SecretVault::load_from(&path, "outro-hash").is_err());
        // Adulterado também não.
        let mut raw2 = raw.clone();
        let n = raw2.len();
        raw2[n - 1] ^= 1;
        std::fs::write(&path, &raw2).expect(" adultera");
        assert!(SecretVault::load_from(&path, "api-hash-do-usuario").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn flags_oficiais_texto_reply_sticker_reacao() {
        let layer_of = |message: SecretInner| SecretLayer {
            layer: SECRET_LAYER,
            in_seq_no: 0,
            out_seq_no: 1,
            message,
        };
        // Texto puro: flags=0 e NENHUMA mídia depois (oficial).
        let bytes = serialize_layer(&layer_of(SecretInner::text(
            11,
            0,
            "oi".into(),
            SecretMedia::Empty,
        )))
        .expect("serializa texto");
        let parsed = deserialize_layer(&bytes).expect("parse texto");
        assert_eq!(
            parsed.message,
            SecretInner::text(11, 0, "oi".into(), SecretMedia::Empty)
        );
        // Legado nosso (flags=0 + mídia vazia no fim) ainda lê.
        let mut legacy = bytes.clone();
        legacy.extend_from_slice(&0x089f_5c4a_u32.to_le_bytes());
        assert_eq!(
            deserialize_layer(&legacy).expect("parse legado").message,
            parsed.message
        );

        // Reply oficial sobrevive e marca flags.3.
        let reply = SecretInner::text(12, 0, "resposta".into(), SecretMedia::Empty).with_reply(11);
        let bytes = serialize_layer(&layer_of(reply.clone())).expect("serializa reply");
        assert_eq!(
            deserialize_layer(&bytes).expect("parse reply").message,
            reply
        );

        // Sticker = documento com atributo oficial; alt/set voltam.
        let sticker = SecretInner::text(
            13,
            0,
            String::new(),
            SecretMedia::Document {
                thumb: vec![],
                thumb_w: 0,
                thumb_h: 0,
                mime_type: "image/webp".into(),
                size: 42,
                key: vec![7; 32],
                iv: vec![9; 32],
                file_name: None,
                caption: String::new(),
                sticker: Some(SecretSticker {
                    alt: "🔥".into(),
                    set_short_name: Some("HotCherry".into()),
                    set_id: None,
                    width: 512,
                    height: 512,
                }),
                attrs_raw: None,
            },
        );
        let bytes = serialize_layer(&layer_of(sticker)).expect("serializa sticker");
        match deserialize_layer(&bytes).expect("parse sticker").message {
            SecretInner::Text { media, .. } => {
                assert!(media.is_sticker());
                assert_eq!(media.sticker_alt(), Some("🔥"));
                assert_eq!(media.label().as_deref(), Some("sticker 🔥"));
            }
            other => panic!("esperava texto/sticker, veio {other:?}"),
        }

        // Reação da extensão roundtrip como ação de serviço.
        let reaction = SecretInner::Service {
            random_id: 14,
            action: SecretAction::Reaction {
                target_random_id: 11,
                emoji: "❤️".into(),
                custom_emoji_id: 0,
                removed: false,
            },
        };
        let bytes = serialize_layer(&layer_of(reaction.clone())).expect("serializa reação");
        assert_eq!(
            deserialize_layer(&bytes).expect("parse reação").message,
            reaction
        );

        // apply_reaction: uma por lado, remoção limpa só o lado.
        let mut chat = SecretChatState::new_waiting(3, 10, 200, "Bob".into(), &[1u8; 256], 0);
        chat.messages.push(SecretStoredMessage {
            random_id: 11,
            text: "oi".into(),
            outgoing: true,
            date: 0,
            ttl: 0,
            media_label: None,
            file: None,
            read: false,
            reply_to_random_id: None,
            sticker_alt: None,
            reactions: Vec::new(),
        });
        let ours = SecretReactionItem {
            emoji: "👍".into(),
            custom_emoji_id: 0,
            outgoing: true,
        };
        let theirs = SecretReactionItem {
            emoji: "❤️".into(),
            custom_emoji_id: 0,
            outgoing: false,
        };
        assert!(chat.apply_reaction(11, ours.clone(), false));
        assert!(chat.apply_reaction(11, theirs, false));
        assert_eq!(chat.messages[0].reactions.len(), 2);
        assert!(chat.apply_reaction(11, ours, true));
        assert_eq!(chat.messages[0].reactions.len(), 1);
        assert!(!chat.apply_reaction(999, theirs_clone(), false));
        fn theirs_clone() -> SecretReactionItem {
            SecretReactionItem {
                emoji: "❤️".into(),
                custom_emoji_id: 0,
                outgoing: false,
            }
        }
        // Negociação começa fechada.
        assert_eq!(
            chat.ext_capability(),
            cloud_secret_ext::ExtCapability::default()
        );
    }
}

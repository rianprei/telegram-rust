//! Provider de cripto RustCrypto p/ o str0m, sem C.
//!
//! Por que próprio: no str0m 0.26, a feature `rust-crypto` puxa
//! `str0m-rust-crypto`, que liga `dimpl/rcgen`, e no dimpl 0.9 a
//! feature `rcgen` força `aws-lc-rs` (C) — provado com
//! `cargo tree -i aws-lc-rs`. O dimpl 0.10 corrigiu, mas o str0m
//! 0.26 fixa dimpl 0.9. Então implementamos os traits do
//! `str0m-proto` aqui: SRTP (AES-CM/GCM), SHA-1/256, HMAC-SHA1 e
//! DTLS via dimpl `rust-crypto` (sem rcgen), com certificado
//! autoassinado gerado por p256 + encoder X.509 do rcgen (sem
//! backend crypto). Adaptado do `str0m-rust-crypto` 0.7
//! (MIT OR Apache-2.0, mesmo autor do str0m); quando o str0m subir
//! p/ dimpl >= 0.10, este arquivo pode ser apagado e a feature
//! `rust-crypto` volta.

use std::sync::Arc;
use std::time::Instant;

use aes::cipher::Array;
use aes_gcm::aead::{Aead, KeyInit as AeadKeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use str0m_proto::crypto::dtls::{
    DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion,
};
use str0m_proto::crypto::{
    AeadAes128Gcm, AeadAes128GcmCipher, AeadAes256Gcm, AeadAes256GcmCipher, Aes128CmSha1_80Cipher,
    CryptoError, CryptoProvider, DtlsVersion, Sha1HmacProvider, Sha1Provider, Sha256Provider,
    SrtpProvider, SupportedAeadAes128Gcm, SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
};

/// Provider completo p/ `RtcConfig::set_crypto_provider`.
pub fn provider() -> CryptoProvider {
    static SRTP: Srtp = Srtp;
    static SHA1_HMAC: Sha1Hmac = Sha1Hmac;
    static SHA1: Sha1P = Sha1P;
    static SHA256: Sha256P = Sha256P;
    static DTLS: DtlsP = DtlsP;
    CryptoProvider {
        srtp_provider: &SRTP,
        sha1_hmac_provider: &SHA1_HMAC,
        sha1_provider: &SHA1,
        sha256_provider: &SHA256,
        dtls_provider: &DTLS,
    }
}

// SHA / HMAC ---------------------------------------------------------

#[derive(Debug)]
struct Sha1P;
impl Sha1Provider for Sha1P {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }
}

#[derive(Debug)]
struct Sha256P;
impl Sha256Provider for Sha256P {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
    }
}

#[derive(Debug)]
struct Sha1Hmac;
impl Sha1HmacProvider for Sha1Hmac {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        // HMAC aceita chave de qualquer tamanho; o erro é inalcançável,
        // mas sem unwrap: chave vazia de fallback nunca é usada na prática.
        let mut mac = match Hmac::<Sha1>::new_from_slice(key) {
            Ok(m) => m,
            Err(_) => return [0u8; 20],
        };
        for payload in payloads {
            mac.update(payload);
        }
        mac.finalize().into_bytes().into()
    }
}

// SRTP ---------------------------------------------------------------

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

#[derive(Debug)]
struct CmCipher {
    key: [u8; 16],
}
impl Aes128CmSha1_80Cipher for CmCipher {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        if output.len() < input.len() {
            return Err(CryptoError::Other("srtp cm: output curto".into()));
        }
        let mut cipher = Aes128Ctr::new(&self.key.into(), iv.into());
        output[..input.len()].copy_from_slice(input);
        cipher.apply_keystream(&mut output[..input.len()]);
        Ok(())
    }
    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.encrypt(iv, input, output)
    }
}

macro_rules! gcm_cipher {
    ($name:ident, $cipher:ty, $trait:ident, $params:ty) => {
        #[derive(Debug)]
        struct $name {
            cipher: $cipher,
        }
        impl $trait for $name {
            fn encrypt(
                &mut self,
                iv: &[u8; <$params>::IV_LEN],
                aad: &[u8],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<(), CryptoError> {
                let nonce = Nonce::from(*iv);
                let ciphertext = self
                    .cipher
                    .encrypt(&nonce, Payload { msg: input, aad })
                    .map_err(|e| CryptoError::Other(format!("aes-gcm encrypt: {e:?}")))?;
                if output.len() < ciphertext.len() {
                    return Err(CryptoError::Other("aes-gcm: output curto".into()));
                }
                output[..ciphertext.len()].copy_from_slice(&ciphertext);
                Ok(())
            }
            fn decrypt(
                &mut self,
                iv: &[u8; <$params>::IV_LEN],
                aads: &[&[u8]],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<usize, CryptoError> {
                if input.len() < <$params>::TAG_LEN {
                    return Err(CryptoError::Other("aes-gcm: input sem tag".into()));
                }
                let nonce = Nonce::from(*iv);
                let aad_vec: Vec<u8>;
                let aad: &[u8] = if aads.len() == 1 {
                    aads[0]
                } else {
                    aad_vec = aads.concat();
                    &aad_vec
                };
                let plaintext = self
                    .cipher
                    .decrypt(&nonce, Payload { msg: input, aad })
                    .map_err(|e| CryptoError::Other(format!("aes-gcm decrypt: {e:?}")))?;
                if output.len() < plaintext.len() {
                    return Err(CryptoError::Other("aes-gcm: output curto".into()));
                }
                output[..plaintext.len()].copy_from_slice(&plaintext);
                Ok(plaintext.len())
            }
        }
    };
}

gcm_cipher!(Gcm128Cipher, Aes128Gcm, AeadAes128GcmCipher, AeadAes128Gcm);
gcm_cipher!(Gcm256Cipher, Aes256Gcm, AeadAes256GcmCipher, AeadAes256Gcm);

#[derive(Debug)]
struct SupportedCm;
impl SupportedAes128CmSha1_80 for SupportedCm {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(CmCipher { key })
    }
}

#[derive(Debug)]
struct SupportedGcm128;
impl SupportedAeadAes128Gcm for SupportedGcm128 {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn AeadAes128GcmCipher> {
        Box::new(Gcm128Cipher {
            cipher: Aes128Gcm::new(&key.into()),
        })
    }
}

#[derive(Debug)]
struct SupportedGcm256;
impl SupportedAeadAes256Gcm for SupportedGcm256 {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(Gcm256Cipher {
            cipher: Aes256Gcm::new(&key.into()),
        })
    }
}

#[derive(Debug)]
struct Srtp;
impl SrtpProvider for Srtp {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &SupportedCm
    }
    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &SupportedGcm128
    }
    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &SupportedGcm256
    }
    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        ecb_round_128(key, input, output);
    }
    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        ecb_round_256(key, input, output);
    }
}

/// Rodada ECB da derivação de chave SRTP: bloco + bloco de padding
/// PKCS7 (contrato do str0m: input 16 B, output >= 32 B).
macro_rules! ecb_round {
    ($name:ident, $cipher:ty, $key_len:expr) => {
        fn $name(key: &[u8], input: &[u8], output: &mut [u8]) {
            use aes::cipher::{BlockCipherEncrypt as _, KeyInit as _};
            if key.len() != $key_len || input.len() != 16 || output.len() < 32 {
                return;
            }
            let Ok(cipher) = <$cipher>::new_from_slice(key) else {
                return;
            };
            let Ok(mut block1) = Array::<u8, aes::cipher::consts::U16>::try_from(&input[0..16])
            else {
                return;
            };
            cipher.encrypt_block(&mut block1);
            output[0..16].copy_from_slice(&block1);
            let mut block2 = Array::from([0x10u8; 16]);
            cipher.encrypt_block(&mut block2);
            output[16..32].copy_from_slice(&block2);
        }
    };
}
ecb_round!(ecb_round_128, aes::Aes128, 16);
ecb_round!(ecb_round_256, aes::Aes256, 32);

// DTLS (dimpl rust-crypto, sem rcgen) --------------------------------

#[derive(Debug)]
struct DtlsP;

impl DtlsProvider for DtlsP {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        generate_certificate().ok()
    }

    fn new_dtls(
        &self,
        cert: &DtlsCert,
        now: Instant,
        dtls_version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        let dimpl_cert = dimpl::DtlsCertificate {
            certificate: cert.certificate.clone(),
            private_key: cert.private_key.clone(),
        };
        // ICE já verificou routability; cookie de servidor é redundante.
        let mut builder = dimpl::Config::builder().use_server_cookie(false);
        if let Some(mtu) = mtu {
            builder = builder.mtu(mtu);
        }
        let config = builder
            .build()
            .map_err(|e| CryptoError::Other(format!("dimpl config: {e}")))?;
        let config = Arc::new(config);
        let dtls = match dtls_version {
            DtlsVersion::Dtls12 => dimpl::Dtls::new_12(config, dimpl_cert, now),
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(config, dimpl_cert, now),
            DtlsVersion::Auto => dimpl::Dtls::new_auto(config, dimpl_cert, now),
            _ => {
                return Err(CryptoError::Other(format!(
                    "versão DTLS não suportada: {dtls_version}"
                )))
            }
        };
        Ok(Box::new(DtlsInst { dtls }))
    }
}

struct DtlsInst {
    dtls: dimpl::Dtls,
}
impl std::fmt::Debug for DtlsInst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DtlsInst").finish()
    }
}
impl DtlsInstance for DtlsInst {
    fn set_active(&mut self, active: bool) {
        self.dtls.set_active(active);
    }
    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.dtls.handle_packet(packet)
    }
    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        self.dtls.poll_output(buf)
    }
    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.dtls.handle_timeout(now)
    }
    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.dtls.send_application_data(data)
    }
    fn is_active(&self) -> bool {
        self.dtls.is_active()
    }
    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.dtls.protocol_version()
    }
    fn is_closing(&self) -> bool {
        self.dtls.is_closing()
    }
    fn is_closed(&self) -> bool {
        self.dtls.is_closed()
    }
    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.dtls.close()
    }
}

// Certificado autoassinado P-256 (p256 assina, rcgen só codifica) ---

struct P256Signer {
    key: p256::ecdsa::SigningKey,
    public_point: Vec<u8>,
}

impl rcgen::PublicKeyData for P256Signer {
    fn der_bytes(&self) -> &[u8] {
        &self.public_point
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for P256Signer {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        use p256::ecdsa::signature::Signer as _;
        let signature: p256::ecdsa::Signature = self.key.sign(msg);
        Ok(signature.to_der().as_bytes().to_vec())
    }
}

fn generate_certificate() -> Result<DtlsCert, String> {
    // Escalar aleatório válido (rejeição: prob. de inválido ~2^-32).
    let mut scalar = [0u8; 32];
    let key = loop {
        getrandom::fill(&mut scalar).map_err(|e| format!("getrandom: {e}"))?;
        if let Ok(key) = p256::ecdsa::SigningKey::from_slice(&scalar) {
            break key;
        }
    };
    let public_point = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
    let signer = P256Signer {
        key: key.clone(),
        public_point,
    };

    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())
        .map_err(|e| format!("rcgen params: {e}"))?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::OrganizationName, "DTLS".to_string());
    dn.push(rcgen::DnType::CommonName, "DTLS Peer".to_string());
    params.distinguished_name = dn;
    params.is_ca = rcgen::IsCa::NoCa;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now;
    params.not_after = now + time::Duration::days(365);
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).map_err(|e| format!("getrandom serial: {e}"))?;
    params.serial_number = Some(serial.to_vec().into());

    let cert = params
        .self_signed(&signer)
        .map_err(|e| format!("rcgen self_signed: {e}"))?;
    use p256::pkcs8::EncodePrivateKey as _;
    let private_key = key
        .to_pkcs8_der()
        .map_err(|e| format!("pkcs8: {e}"))?
        .as_bytes()
        .to_vec();
    Ok(DtlsCert {
        certificate: cert.der().to_vec(),
        private_key,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn certificado_gera_e_tem_forma() {
        let cert = generate_certificate().unwrap();
        assert!(
            cert.certificate.len() > 200,
            "cert {}B",
            cert.certificate.len()
        );
        assert!(!cert.private_key.is_empty());
        // Dois certs nunca iguais (chave/serial aleatórios).
        let other = generate_certificate().unwrap();
        assert_ne!(cert.certificate, other.certificate);
        println!(
            "cert DTLS: {}B cert, {}B chave PKCS8",
            cert.certificate.len(),
            cert.private_key.len()
        );
    }

    #[test]
    fn sha_e_hmac_vetores_conhecidos() {
        assert_eq!(
            provider().sha256_provider.sha256(b"abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
        assert_eq!(
            provider().sha1_provider.sha1(b"abc")[..4],
            [0xa9, 0x99, 0x3e, 0x36]
        );
    }
}

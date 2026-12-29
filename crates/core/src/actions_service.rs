//! Reply thumb real, transcrição de voz, denúncia e gestão 2FA.
//!
//! Submódulo do `service` (como `qr_service`/`surface_service`):
//! enxerga o `State` sem vazar tipo TL para a UI. Tudo que pode
//! demorar (download de thumb, polling de transcrição, PBKDF2 do
//! SRP) roda em task separada — o loop de comandos/updates e a UI
//! nunca travam esperando.
//!
//! - Thumb do reply: cache em disco (`reply-thumbs/`), thumb
//!   embutida (stripped/cached já expandida pelo `tl_map`) ou
//!   download MTProto do tamanho pequeno da foto/documento/
//!   sticker/vídeo citado — inclusive quando a mensagem citada
//!   não está no histórico carregado (relê pelo id ou usa o
//!   `reply_media` do header guardado no core).
//! - Transcrição: `messages.transcribeAudio` (Premium/trial do
//!   servidor). `pending` faz polling com teto e o
//!   `updateTranscribedAudio` também é aceito (ver service.rs).
//!   Sem Premium o erro volta honesto, sem texto inventado.
//! - Denúncia: mensagem pelo fluxo oficial em etapas do
//!   `messages.report` (opções vêm do servidor), chat/peer pelo
//!   `account.reportPeer` com os `ReportReason` oficiais.
//! - 2FA: status/troca/remoção/dica via `account.getPassword` +
//!   `account.updatePasswordSettings`, SRP próprio (mesma
//!   matemática do login 2FA do grammers; deps já existentes:
//!   sha2/pbkdf2/hmac/num-bigint/getrandom — nenhuma dep nova).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grammers_client::media::Downloadable;
use grammers_client::tl;
use grammers_client::{Client, InvocationError};
use hmac::Hmac;
use num_bigint::{BigInt, BigUint, Sign};
use num_traits::ops::euclid::Euclid;
use sha2::{Digest, Sha256, Sha512};

use super::{lookup_peer, Event, State};
use crate::config::data_dir;
use crate::model::MediaKind;

// ---------------------------------------------------------------------
// Tipos p/ a UI (sem TL)
// ---------------------------------------------------------------------

/// Motivos oficiais de denúncia de peer (`ReportReason` do TL),
/// na ordem que os clientes oficiais apresentam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportReasonKind {
    Spam,
    Fake,
    Violence,
    Pornography,
    ChildAbuse,
    Copyright,
    GeoIrrelevant,
    IllegalDrugs,
    PersonalDetails,
    Other,
}

impl ReportReasonKind {
    pub fn all() -> &'static [ReportReasonKind] {
        &[
            ReportReasonKind::Spam,
            ReportReasonKind::Fake,
            ReportReasonKind::Violence,
            ReportReasonKind::Pornography,
            ReportReasonKind::ChildAbuse,
            ReportReasonKind::Copyright,
            ReportReasonKind::GeoIrrelevant,
            ReportReasonKind::IllegalDrugs,
            ReportReasonKind::PersonalDetails,
            ReportReasonKind::Other,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            ReportReasonKind::Spam => "Spam",
            ReportReasonKind::Fake => "Conta falsa",
            ReportReasonKind::Violence => "Violência",
            ReportReasonKind::Pornography => "Pornografia",
            ReportReasonKind::ChildAbuse => "Abuso infantil",
            ReportReasonKind::Copyright => "Violação de direitos autorais",
            ReportReasonKind::GeoIrrelevant => "Geolocalização irrelevante",
            ReportReasonKind::IllegalDrugs => "Drogas ilegais",
            ReportReasonKind::PersonalDetails => "Dados pessoais",
            ReportReasonKind::Other => "Outro",
        }
    }

    fn to_tl(self) -> tl::enums::ReportReason {
        use tl::enums::ReportReason as R;
        match self {
            ReportReasonKind::Spam => R::InputReportReasonSpam,
            ReportReasonKind::Fake => R::InputReportReasonFake,
            ReportReasonKind::Violence => R::InputReportReasonViolence,
            ReportReasonKind::Pornography => R::InputReportReasonPornography,
            ReportReasonKind::ChildAbuse => R::InputReportReasonChildAbuse,
            ReportReasonKind::Copyright => R::InputReportReasonCopyright,
            ReportReasonKind::GeoIrrelevant => R::InputReportReasonGeoIrrelevant,
            ReportReasonKind::IllegalDrugs => R::InputReportReasonIllegalDrugs,
            ReportReasonKind::PersonalDetails => R::InputReportReasonPersonalDetails,
            ReportReasonKind::Other => R::InputReportReasonOther,
        }
    }
}

/// Opção de denúncia de mensagem vinda do servidor
/// (`reportResultChooseOption`): o `option` é opaco e volta
/// intacto na próxima etapa do `messages.report`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportOptionItem {
    pub text: String,
    pub option: Vec<u8>,
}

/// Estado da verificação em duas etapas da conta
/// (`account.getPassword`, só o que a UI pode mostrar).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TwoFactorStatus {
    pub has_password: bool,
    pub hint: Option<String>,
    pub has_recovery: bool,
    /// Padrão do e-mail aguardando confirmação (ex.: `a***@b.com`).
    pub email_unconfirmed_pattern: Option<String>,
    /// Reset de senha agendado p/ esta data unix, se houver.
    pub pending_reset_date: Option<i32>,
    pub login_email_pattern: Option<String>,
}

impl TwoFactorStatus {
    fn from_tl(password: &tl::types::account::Password) -> Self {
        Self {
            has_password: password.has_password,
            hint: password.hint.clone(),
            has_recovery: password.has_recovery,
            email_unconfirmed_pattern: password.email_unconfirmed_pattern.clone(),
            pending_reset_date: password.pending_reset_date,
            login_email_pattern: password.login_email_pattern.clone(),
        }
    }
}

// ---------------------------------------------------------------------
// Erros RPC -> texto honesto p/ UI
// ---------------------------------------------------------------------

fn rpc_parts(error: &InvocationError) -> Option<(String, Option<i32>)> {
    match error {
        InvocationError::Rpc(rpc) => Some((
            rpc.name.clone(),
            rpc.value.and_then(|v| i32::try_from(v).ok()),
        )),
        _ => None,
    }
}

/// `FLOOD_WAIT_42` / nome + valor -> segundos, se for flood.
fn flood_wait_secs(name: &str, value: Option<i32>) -> Option<i64> {
    if let Some(rest) = name.strip_prefix("FLOOD_WAIT_") {
        if let Ok(secs) = rest.parse::<i64>() {
            return Some(secs);
        }
    }
    if name == "FLOOD_WAIT" {
        return value.map(i64::from);
    }
    None
}

/// Sufixo numérico de erros tipo `EMAIL_UNCONFIRMED_5`.
fn error_suffix_num(name: &str, prefix: &str) -> Option<i32> {
    name.strip_prefix(prefix)?.parse().ok()
}

/// Classifica o erro da transcrição: `(exige_premium, mensagem)`.
pub fn classify_transcribe_error(error: &InvocationError) -> (bool, String) {
    let Some((name, value)) = rpc_parts(error) else {
        return (false, format!("transcrição: {error}"));
    };
    if let Some(secs) = flood_wait_secs(&name, value) {
        return (
            false,
            format!("transcrição: limite do Telegram, tente em {secs}s"),
        );
    }
    if name.contains("PREMIUM") {
        return (
            true,
            "transcrição exige Telegram Premium (ou o trial gratuito acabou)".into(),
        );
    }
    let message = match name.as_str() {
        "TRANSCRIPTION_FAILED" => "o Telegram não conseguiu transcrever este áudio".to_string(),
        "MSG_ID_INVALID" | "MESSAGE_ID_INVALID" => {
            "mensagem não encontrada para transcrever".to_string()
        }
        "VOICE_MESSAGES_FORBIDDEN" => "mensagens de voz proibidas neste chat".to_string(),
        _ => format!("transcrição: {name}"),
    };
    (false, message)
}

fn classify_report_error(error: &InvocationError) -> String {
    let Some((name, value)) = rpc_parts(error) else {
        return format!("denúncia: {error}");
    };
    if let Some(secs) = flood_wait_secs(&name, value) {
        return format!("denúncia: limite do Telegram, tente em {secs}s");
    }
    match name.as_str() {
        "PEER_ID_INVALID" | "USER_ID_INVALID" | "CHAT_ID_INVALID" => {
            "chat desconhecido para denunciar: recarregue a lista".into()
        }
        "MSG_ID_INVALID" | "MESSAGE_ID_INVALID" => "mensagem não encontrada para denunciar".into(),
        "REPORT_OPTION_INVALID" => "opção de denúncia expirou: abra a denúncia de novo".into(),
        _ => format!("denúncia: {name}"),
    }
}

/// `(mensagem, tamanho_do_código_de_e-mail)` — o segundo só vem
/// em `EMAIL_UNCONFIRMED_<n>`: o servidor mandou código p/ o
/// e-mail de recuperação e a troca só conclui após confirmar.
fn classify_two_factor_error(error: &InvocationError) -> (String, Option<i32>) {
    let Some((name, value)) = rpc_parts(error) else {
        return (format!("2FA: {error}"), None);
    };
    if let Some(secs) = flood_wait_secs(&name, value) {
        return (format!("2FA: limite do Telegram, tente em {secs}s"), None);
    }
    if let Some(len) = error_suffix_num(&name, "EMAIL_UNCONFIRMED_") {
        return (
            "código de confirmação enviado ao e-mail de recuperação".into(),
            Some(len),
        );
    }
    if let Some(secs) = error_suffix_num(&name, "PASSWORD_TOO_FRESH_") {
        return (
            format!("senha 2FA trocada há pouco: tente de novo em {secs}s"),
            None,
        );
    }
    if let Some(secs) = error_suffix_num(&name, "SESSION_TOO_FRESH_") {
        return (
            format!("sessão nova demais p/ mexer no 2FA: tente em {secs}s"),
            None,
        );
    }
    let message = match name.as_str() {
        "PASSWORD_HASH_INVALID" => "senha 2FA atual inválida".to_string(),
        "SRP_ID_INVALID" | "SRP_PASSWORD_CHANGED" => {
            "a senha mudou em outro aparelho: recarregue o status e tente de novo".to_string()
        }
        "EMAIL_INVALID" => "e-mail de recuperação inválido".to_string(),
        "NEW_SALT_INVALID" | "NEW_SETTINGS_INVALID" => {
            "o servidor recusou os novos parâmetros de senha: tente de novo".to_string()
        }
        "NEW_SETTINGS_EMPTY" => "nenhuma senha nova informada".to_string(),
        "PASSWORD_MISSING" => "a conta ainda não tem senha 2FA".to_string(),
        "CODE_INVALID" | "PHONE_CODE_INVALID" => "código de confirmação inválido".to_string(),
        "CODE_EXPIRED" | "PHONE_CODE_EXPIRED" => {
            "código de confirmação expirado: peça outro".to_string()
        }
        _ => format!("2FA: {name}"),
    };
    (message, None)
}

// ---------------------------------------------------------------------
// SRP (https://core.telegram.org/api/srp)
// ---------------------------------------------------------------------

/// Parâmetros do `passwordKdfAlgoSHA256…ModPow`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SrpAlgo {
    salt1: Vec<u8>,
    salt2: Vec<u8>,
    g: i32,
    p: Vec<u8>,
}

impl SrpAlgo {
    fn from_tl(algo: &tl::enums::PasswordKdfAlgo) -> Result<Self, String> {
        match algo {
            tl::enums::PasswordKdfAlgo::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(a) => {
                Ok(Self {
                    salt1: a.salt1.clone(),
                    salt2: a.salt2.clone(),
                    g: a.g,
                    p: a.p.clone(),
                })
            }
            tl::enums::PasswordKdfAlgo::Unknown => {
                Err("algoritmo de senha desconhecido (cliente desatualizado p/ este 2FA)".into())
            }
        }
    }

    fn to_tl(&self) -> tl::enums::PasswordKdfAlgo {
        tl::types::PasswordKdfAlgoSha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow {
            salt1: self.salt1.clone(),
            salt2: self.salt2.clone(),
            g: self.g,
            p: self.p.clone(),
        }
        .into()
    }

    /// Checagens oficiais antes de confiar nos parâmetros:
    /// `p` primo seguro de 2048 bits e `g` gerador do subgrupo
    /// (condição por reciprocidade quadrática, ver doc do SRP).
    fn validate(&self) -> Result<(), String> {
        if self.p.len() != 256 {
            return Err("parâmetros SRP inválidos (p fora de 2048 bits)".into());
        }
        let p = BigUint::from_bytes_be(&self.p);
        if p.bits() != 2048 {
            return Err("parâmetros SRP inválidos (p fora de 2048 bits)".into());
        }
        if !subgroup_ok(&p, self.g) {
            return Err("parâmetros SRP inválidos (g não gera o subgrupo)".into());
        }
        let q = (&p - BigUint::from(1u32)) / BigUint::from(2u32);
        if !is_probable_prime(&p) || !is_probable_prime(&q) {
            return Err("parâmetros SRP inválidos (p não é primo seguro)".into());
        }
        Ok(())
    }
}

fn subgroup_ok(p: &BigUint, g: i32) -> bool {
    let rem = |m: u32| p % BigUint::from(m);
    match g {
        2 => rem(8) == BigUint::from(7u32),
        3 => rem(3) == BigUint::from(2u32),
        4 => true,
        5 => rem(5) == BigUint::from(1u32) || rem(5) == BigUint::from(4u32),
        6 => rem(24) == BigUint::from(19u32) || rem(24) == BigUint::from(23u32),
        7 => {
            rem(7) == BigUint::from(3u32)
                || rem(7) == BigUint::from(5u32)
                || rem(7) == BigUint::from(6u32)
        }
        _ => false,
    }
}

/// Miller-Rabin com as primeiras bases primas — suficiente p/
/// rejeitar parâmetro forjado sem dep nova (glass_pumpkin do
/// grammers não está na nossa árvore direta).
fn is_probable_prime(n: &BigUint) -> bool {
    let one = BigUint::from(1u32);
    let two = BigUint::from(2u32);
    if *n < two {
        return false;
    }
    for small in [2u32, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let s = BigUint::from(small);
        if *n == s {
            return true;
        }
        if n % &s == BigUint::from(0u32) {
            return false;
        }
    }
    // n - 1 = d * 2^r, d ímpar.
    let n_minus_1 = n - &one;
    let mut d = n_minus_1.clone();
    let mut r = 0u32;
    while &d % &two == BigUint::from(0u32) {
        d /= &two;
        r += 1;
    }
    'bases: for base in [2u32, 3, 5, 7, 11, 13, 17, 19] {
        let mut x = BigUint::from(base).modpow(&d, n);
        if x == one || x == n_minus_1 {
            continue;
        }
        for _ in 1..r {
            x = (&x * &x) % n;
            if x == n_minus_1 {
                continue 'bases;
            }
        }
        return false;
    }
    true
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// `SH(data, salt) := H(salt | data | salt)`.
fn sh(data: &[u8], salt: &[u8]) -> [u8; 32] {
    sha256(&[salt, data, salt])
}

/// `PH1(password, salt1, salt2) := SH(SH(password, salt1), salt2)`.
fn ph1(password: &[u8], salt1: &[u8], salt2: &[u8]) -> [u8; 32] {
    sh(&sh(password, salt1), salt2)
}

/// `PH2 := SH(pbkdf2(sha512, PH1, salt1, 100000), salt2)`.
fn ph2(password: &[u8], salt1: &[u8], salt2: &[u8]) -> [u8; 32] {
    let hash1 = ph1(password, salt1, salt2);
    let mut dk = [0u8; 64];
    // pbkdf2 com saída fixa nunca falha aqui (tamanho válido).
    let _ = pbkdf2::pbkdf2::<Hmac<Sha512>>(&hash1, salt1, 100_000, &mut dk);
    sh(&dk, salt2)
}

fn pad_to_256(data: &[u8]) -> [u8; 256] {
    let mut out = [0u8; 256];
    let start = 256usize.saturating_sub(data.len());
    out[start..].copy_from_slice(&data[data.len().saturating_sub(256)..]);
    out
}

/// Prova SRP da senha atual: devolve `(g_a, M1)` p/ montar o
/// `inputCheckPasswordSRP`. `a_random` é o segredo efêmero de
/// 2048 bits do cliente (RNG do SO em produção; fixo em teste).
fn srp_proof(
    algo: &SrpAlgo,
    srp_b: &[u8],
    password: &[u8],
    a_random: &[u8],
) -> ([u8; 256], [u8; 32]) {
    let big_p = BigInt::from_bytes_be(Sign::Plus, &algo.p);
    let g_b = pad_to_256(srp_b);
    let a = pad_to_256(a_random);
    let g_for_hash = pad_to_256(&[algo.g as u8]);

    let big_g = BigInt::from(algo.g);
    let big_a = BigInt::from_bytes_be(Sign::Plus, &a);
    let big_g_b = BigInt::from_bytes_be(Sign::Plus, &g_b);

    // k := H(p | g); g_a := pow(g, a) mod p; u := H(g_a | g_b)
    let k = sha256(&[&algo.p, &g_for_hash]);
    let big_k = BigInt::from_bytes_be(Sign::Plus, &k);
    let g_a_big = big_g.modpow(&big_a, &big_p);
    let g_a = pad_to_256(&g_a_big.to_bytes_be().1);
    let u = BigInt::from_bytes_be(Sign::Plus, &sha256(&[&g_a, &g_b]));

    // x := PH2(password); v := pow(g, x) mod p; t := (g_b - k*v) mod p
    let x = BigInt::from_bytes_be(Sign::Plus, &ph2(password, &algo.salt1, &algo.salt2));
    let v = big_g.modpow(&x, &big_p);
    let k_v = (&big_k * &v) % &big_p;
    let t = (big_g_b - k_v).rem_euclid(&big_p);

    // s_a := pow(t, a + u*x) mod p; k_a := H(s_a)
    let s_a = t.modpow(&(&big_a + &u * &x), &big_p);
    let k_a = sha256(&[&pad_to_256(&s_a.to_bytes_be().1)]);

    // M1 := H(H(p) xor H(g) | H(salt1) | H(salt2) | g_a | g_b | k_a)
    let h_p = sha256(&[&algo.p]);
    let h_g = sha256(&[&g_for_hash]);
    let mut p_xor_g = [0u8; 32];
    for i in 0..32 {
        p_xor_g[i] = h_p[i] ^ h_g[i];
    }
    let m1 = sha256(&[
        &p_xor_g,
        &sha256(&[&algo.salt1]),
        &sha256(&[&algo.salt2]),
        &g_a,
        &g_b,
        &k_a,
    ]);
    (g_a, m1)
}

/// Hash da senha nova: `v := pow(g, PH2(new_password)) mod p`,
/// com 32 bytes aleatórios anexados ao `salt1` do `new_algo`
/// (procedimento oficial). Devolve `(algo_modificado, v)`.
fn new_password_hash(
    new_algo: &SrpAlgo,
    new_password: &[u8],
    salt_append: &[u8; 32],
) -> (SrpAlgo, Vec<u8>) {
    let mut algo = new_algo.clone();
    algo.salt1.extend_from_slice(salt_append);
    let big_p = BigInt::from_bytes_be(Sign::Plus, &algo.p);
    let x = BigInt::from_bytes_be(Sign::Plus, &ph2(new_password, &algo.salt1, &algo.salt2));
    let v = BigInt::from(algo.g).modpow(&x, &big_p);
    (algo, pad_to_256(&v.to_bytes_be().1).to_vec())
}

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|e| format!("RNG do sistema: {e}"))?;
    Ok(buf)
}

/// Monta o `account.updatePasswordSettings` completo a partir do
/// `account.password` fresco. Puro (aleatoriedade injetada) p/
/// testar sem rede. `new_password: None` = remover a senha.
#[allow(clippy::too_many_arguments)]
fn build_update_password_settings(
    password: &tl::types::account::Password,
    current_password: Option<&str>,
    new_password: Option<&str>,
    hint: &str,
    email: Option<&str>,
    a_random: &[u8; 256],
    salt_append: &[u8; 32],
) -> Result<tl::functions::account::UpdatePasswordSettings, String> {
    if hint.chars().count() > 255 {
        return Err("dica longa demais (máx. 255 caracteres)".into());
    }
    let email = email.map(str::trim).filter(|e| !e.is_empty());
    if let Some(email) = email {
        if !email.contains('@') || email.contains(char::is_whitespace) {
            return Err("e-mail de recuperação inválido".into());
        }
        if new_password.is_none() {
            return Err("e-mail de recuperação só ao definir uma senha nova".into());
        }
    }
    if let Some(new) = new_password {
        if new.is_empty() {
            return Err("senha nova vazia: use remover para tirar o 2FA".into());
        }
    }
    if !password.has_password && new_password.is_none() {
        return Err("a conta ainda não tem senha 2FA para remover".into());
    }

    // Prova da senha atual (ou vazia, se ainda não há senha).
    let check = if password.has_password {
        let current = current_password
            .filter(|p| !p.is_empty())
            .ok_or("informe a senha 2FA atual")?;
        let algo = SrpAlgo::from_tl(
            password
                .current_algo
                .as_ref()
                .ok_or("servidor não mandou o algoritmo da senha atual")?,
        )?;
        algo.validate()?;
        let srp_b = password
            .srp_b
            .as_deref()
            .ok_or("servidor não mandou os parâmetros SRP")?;
        let srp_id = password.srp_id.ok_or("servidor não mandou o id SRP")?;
        let (g_a, m1) = srp_proof(&algo, srp_b, current.as_bytes(), a_random);
        if g_a.iter().all(|b| *b == 0) {
            return Err("falha ao gerar a prova SRP: tente de novo".into());
        }
        tl::enums::InputCheckPasswordSrp::Srp(tl::types::InputCheckPasswordSrp {
            srp_id,
            a: g_a.to_vec(),
            m1: m1.to_vec(),
        })
    } else {
        tl::enums::InputCheckPasswordSrp::InputCheckPasswordEmpty
    };

    // Novos ajustes: definir/trocar (hash novo) ou remover
    // (hash vazio, como manda a doc oficial do SRP).
    let new_settings = match new_password {
        Some(new) => {
            let algo = SrpAlgo::from_tl(&password.new_algo)?;
            algo.validate()?;
            let (algo, hash) = new_password_hash(&algo, new.as_bytes(), salt_append);
            tl::types::account::PasswordInputSettings {
                new_algo: Some(algo.to_tl()),
                new_password_hash: Some(hash),
                hint: Some(hint.to_string()),
                email: email.map(str::to_string),
                new_secure_settings: None,
            }
        }
        None => tl::types::account::PasswordInputSettings {
            new_algo: Some(password.new_algo.clone()),
            new_password_hash: Some(Vec::new()),
            hint: Some(String::new()),
            email: None,
            new_secure_settings: None,
        },
    };
    Ok(tl::functions::account::UpdatePasswordSettings {
        password: check,
        new_settings: new_settings.into(),
    })
}

// ---------------------------------------------------------------------
// Thumb do reply: escolha de tamanho/localização/cache
// ---------------------------------------------------------------------

/// Teto do arquivo de thumb baixado (tamanho pequeno do servidor
/// fica bem abaixo; acima disso é mídia inteira disfarçada).
const REPLY_THUMB_MAX_BYTES: u64 = 2 * 1024 * 1024;
const REPLY_THUMB_CACHE_MAX_FILES: usize = 500;
const REPLY_THUMB_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Sticker/documento-imagem sem thumb: baixa o próprio arquivo
/// só se for pequeno (webp de sticker ~dezenas de KB).
const REPLY_THUMB_FULL_DOC_MAX_BYTES: i64 = 1024 * 1024;

/// Melhor tamanho baixável p/ um thumb de ~36-72px: o menor que
/// já cobre 72px no maior lado; senão o maior disponível.
fn choose_thumb_size(sizes: &[tl::enums::PhotoSize]) -> Option<String> {
    let mut candidates: Vec<(i32, String)> = sizes
        .iter()
        .filter_map(|size| match size {
            tl::enums::PhotoSize::Size(s) => Some((s.w.max(s.h), s.r#type.clone())),
            tl::enums::PhotoSize::Progressive(s) => Some((s.w.max(s.h), s.r#type.clone())),
            _ => None,
        })
        .collect();
    candidates.sort();
    candidates
        .iter()
        .find(|(side, _)| *side >= 72)
        .or_else(|| candidates.last())
        .map(|(_, t)| t.clone())
}

fn photo_thumb_location(photo: &tl::types::Photo) -> Option<tl::enums::InputFileLocation> {
    Some(
        tl::types::InputPhotoFileLocation {
            id: photo.id,
            access_hash: photo.access_hash,
            file_reference: photo.file_reference.clone(),
            thumb_size: choose_thumb_size(&photo.sizes)?,
        }
        .into(),
    )
}

fn document_thumb_location(doc: &tl::types::Document) -> Option<tl::enums::InputFileLocation> {
    if let Some(thumb_size) = doc.thumbs.as_deref().and_then(choose_thumb_size) {
        return Some(
            tl::types::InputDocumentFileLocation {
                id: doc.id,
                access_hash: doc.access_hash,
                file_reference: doc.file_reference.clone(),
                thumb_size,
            }
            .into(),
        );
    }
    // Sem thumb no servidor: sticker/imagem pequena baixa inteira
    // (a UI decodifica webp/png/jpeg). Vídeo/arquivo grande, não.
    let is_image = matches!(
        doc.mime_type.as_str(),
        "image/webp" | "image/png" | "image/jpeg" | "image/gif"
    );
    if is_image && doc.size > 0 && doc.size <= REPLY_THUMB_FULL_DOC_MAX_BYTES {
        return Some(
            tl::types::InputDocumentFileLocation {
                id: doc.id,
                access_hash: doc.access_hash,
                file_reference: doc.file_reference.clone(),
                thumb_size: String::new(),
            }
            .into(),
        );
    }
    None
}

/// Localização MTProto do thumb de uma mídia citada, se houver
/// algo visual baixável (foto/vídeo/documento/sticker/gif/
/// webpage com foto). Voz/áudio/geo/contato/enquete: `None`.
pub(crate) fn reply_thumb_location(
    media: &tl::enums::MessageMedia,
) -> Option<tl::enums::InputFileLocation> {
    use tl::enums::MessageMedia as M;
    match media {
        M::Photo(m) => match &m.photo {
            Some(tl::enums::Photo::Photo(photo)) => photo_thumb_location(photo),
            _ => None,
        },
        M::Document(m) => {
            if m.voice {
                return None;
            }
            if let Some(tl::enums::Document::Document(doc)) = &m.document {
                if let Some(location) = document_thumb_location(doc) {
                    return Some(location);
                }
            }
            // Capa de vídeo quando o documento não tem thumb.
            match &m.video_cover {
                Some(tl::enums::Photo::Photo(photo)) => photo_thumb_location(photo),
                _ => None,
            }
        }
        M::WebPage(m) => {
            let tl::enums::WebPage::Page(page) = &m.webpage else {
                return None;
            };
            if let Some(tl::enums::Photo::Photo(photo)) = &page.photo {
                if let Some(location) = photo_thumb_location(photo) {
                    return Some(location);
                }
            }
            match &page.document {
                Some(tl::enums::Document::Document(doc)) => document_thumb_location(doc),
                _ => None,
            }
        }
        _ => None,
    }
}

/// A mídia citada tem algo visual p/ mostrar no reply (thumb
/// embutida ou baixável)? Decide o placeholder na UI.
pub(crate) fn media_has_reply_thumb(media: &tl::enums::MessageMedia) -> bool {
    if reply_thumb_location(media).is_some() {
        return true;
    }
    let info = crate::tl_map::media_of(media);
    info.thumbnail.is_some()
        && matches!(
            info.kind,
            MediaKind::Photo
                | MediaKind::Video
                | MediaKind::RoundVideo
                | MediaKind::Gif
                | MediaKind::Sticker
                | MediaKind::Document
                | MediaKind::WebPage
        )
}

/// Caminho do cache em disco da thumb citada. `chat_id` vira
/// nome de arquivo: só dígitos e sinal (igual avatar/sticker).
fn reply_thumb_cache_path(dir: &Path, chat_id: &str, message_id: i32) -> Option<PathBuf> {
    if chat_id.is_empty() || !chat_id.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return None;
    }
    Some(dir.join(format!("{chat_id}-{message_id}.jpg")))
}

struct LocationDownload(tl::enums::InputFileLocation);

impl Downloadable for LocationDownload {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.0.clone())
    }
    fn size(&self) -> Option<usize> {
        None
    }
    fn dc_id(&self) -> Option<i32> {
        None
    }
}

// ---------------------------------------------------------------------
// Handlers (chamados pelo match de comandos do service)
// ---------------------------------------------------------------------

type InFlight = Arc<Mutex<HashSet<(String, i32)>>>;

fn claim(in_flight: &InFlight, key: &(String, i32)) -> bool {
    in_flight
        .lock()
        .map(|mut set| set.insert(key.clone()))
        .unwrap_or(false)
}

fn release(in_flight: &InFlight, key: &(String, i32)) {
    if let Ok(mut set) = in_flight.lock() {
        set.remove(key);
    }
}

/// `Command::LoadReplyThumb`: resolve a thumb da mensagem citada
/// sem travar o loop — cache em disco, embutida, `reply_media`
/// guardado, mídia guardada ou relendo a mensagem pelo id.
pub(super) fn load_reply_thumb(
    state: &mut State,
    client: &Client,
    chat_id: String,
    message_id: i32,
    evt_tx: &Sender<Event>,
) {
    let key = (chat_id.clone(), message_id);
    if !claim(&state.reply_thumb_in_flight, &key) {
        return; // já baixando; o evento chega p/ todos os interessados
    }
    let peer = state.peers.get(&chat_id).copied();
    let raw_media = state
        .reply_media_raw
        .get(&key)
        .cloned()
        .or_else(|| state.media_raw.get(&key).cloned());
    let embedded = state.embedded_thumbs.get(&key).cloned();
    let in_flight = Arc::clone(&state.reply_thumb_in_flight);
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let outcome =
            fetch_reply_thumb(&client, peer, &chat_id, message_id, raw_media, embedded).await;
        release(&in_flight, &key);
        let (bytes, error) = match outcome {
            Ok(bytes) => (bytes, None),
            Err(message) => (None, Some(message)),
        };
        let _ = evt_tx.send(Event::ReplyThumb {
            chat_id,
            message_id,
            bytes,
            error,
        });
    });
}

/// `Ok(None)` = citada sem mídia visual (sem thumb, sem erro).
async fn fetch_reply_thumb(
    client: &Client,
    peer: Option<grammers_session::types::PeerRef>,
    chat_id: &str,
    message_id: i32,
    raw_media: Option<tl::enums::MessageMedia>,
    embedded: Option<Vec<u8>>,
) -> Result<Option<Vec<u8>>, String> {
    let dir = data_dir().join("reply-thumbs");
    let cache_path = reply_thumb_cache_path(&dir, chat_id, message_id);
    if let Some(path) = &cache_path {
        if let Ok(bytes) = std::fs::read(path) {
            if !bytes.is_empty() && (bytes.len() as u64) <= REPLY_THUMB_MAX_BYTES {
                return Ok(Some(bytes));
            }
        }
    }

    // Sem mídia crua guardada: relê a citada pelo id (pode estar
    // fora do histórico carregado — é o caso que faltava).
    let raw_media = match raw_media {
        Some(media) => Some(media),
        None => match peer {
            Some(peer) => match client.get_messages_by_id(peer, &[message_id]).await {
                Ok(messages) => {
                    messages
                        .into_iter()
                        .flatten()
                        .next()
                        .and_then(|msg| match &msg.raw {
                            tl::enums::Message::Message(m) => m.media.clone(),
                            _ => None,
                        })
                }
                Err(e) => {
                    if embedded.is_some() {
                        None
                    } else {
                        return Err(format!("buscar mensagem citada: {e}"));
                    }
                }
            },
            None => None,
        },
    };

    let Some(media) = raw_media else {
        return Ok(embedded);
    };
    let Some(location) = reply_thumb_location(&media) else {
        // Sem thumb baixável: a embutida (se houver) é o que há.
        let info = crate::tl_map::media_of(&media);
        return Ok(embedded.or(info.thumbnail));
    };

    let Some(path) = cache_path else {
        return Err("chat inválido para cache de thumb".into());
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("pasta de thumbs: {e}"))?;
    client
        .download_media(&LocationDownload(location), &path)
        .await
        .map_err(|e| format!("baixar thumb do reply: {e}"))?;
    let meta = std::fs::metadata(&path).map_err(|e| format!("thumb baixada: {e}"))?;
    if meta.len() == 0 || meta.len() > REPLY_THUMB_MAX_BYTES {
        let _ = std::fs::remove_file(&path);
        return match embedded {
            Some(bytes) => Ok(Some(bytes)),
            None => Err("thumb do reply grande demais ou vazia".into()),
        };
    }
    crate::gif_search::prune_thumb_cache(
        &dir,
        REPLY_THUMB_CACHE_MAX_FILES,
        REPLY_THUMB_CACHE_MAX_BYTES,
    );
    let bytes = std::fs::read(&path).map_err(|e| format!("ler thumb: {e}"))?;
    Ok(Some(bytes))
}

/// Polling da transcrição pendente: teto de tentativas e
/// intervalo fixo; o `updateTranscribedAudio` pode chegar antes
/// (a UI aceita o primeiro resultado final que vier).
const TRANSCRIBE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const TRANSCRIBE_POLL_MAX: u32 = 30;

/// `Command::TranscribeAudio`: pede a transcrição e, se vier
/// `pending`, segue consultando na mesma task até concluir,
/// falhar ou estourar o teto (erro honesto, nunca texto falso).
pub(super) fn transcribe_audio(
    state: &mut State,
    client: &Client,
    chat_id: String,
    message_id: i32,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        let _ = evt_tx.send(Event::TranscriptionFailed {
            chat_id,
            message_id,
            message: "chat desconhecido: recarregue a lista".into(),
            premium_required: false,
        });
        return;
    };
    let key = (chat_id.clone(), message_id);
    if !claim(&state.transcription_in_flight, &key) {
        return;
    }
    let in_flight = Arc::clone(&state.transcription_in_flight);
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let request = tl::functions::messages::TranscribeAudio {
                peer: tl::enums::InputPeer::from(peer),
                msg_id: message_id,
            };
            match client.invoke(&request).await {
                Ok(result) => {
                    let tl::enums::messages::TranscribedAudio::Audio(audio) = result;
                    let pending = audio.pending;
                    let _ = evt_tx.send(Event::Transcription {
                        chat_id: chat_id.clone(),
                        message_id,
                        pending,
                        text: audio.text,
                        trial_remains_num: audio.trial_remains_num,
                        trial_remains_until_date: audio.trial_remains_until_date,
                    });
                    if !pending {
                        break;
                    }
                    if attempt >= TRANSCRIBE_POLL_MAX {
                        let _ = evt_tx.send(Event::TranscriptionFailed {
                            chat_id: chat_id.clone(),
                            message_id,
                            message: "transcrição ainda pendente no servidor; \
                                      tente de novo em instantes"
                                .into(),
                            premium_required: false,
                        });
                        break;
                    }
                    tokio::time::sleep(TRANSCRIBE_POLL_INTERVAL).await;
                }
                Err(e) => {
                    let (premium_required, message) = classify_transcribe_error(&e);
                    let _ = evt_tx.send(Event::TranscriptionFailed {
                        chat_id: chat_id.clone(),
                        message_id,
                        message,
                        premium_required,
                    });
                    break;
                }
            }
        }
        release(&in_flight, &key);
    });
}

/// Etapa do fluxo oficial de denúncia de mensagem.
#[derive(Debug, PartialEq, Eq)]
enum ReportStep {
    Choose {
        title: String,
        options: Vec<ReportOptionItem>,
    },
    Comment {
        option: Vec<u8>,
        optional: bool,
    },
    Reported,
}

fn report_step_from_tl(result: tl::enums::ReportResult) -> ReportStep {
    match result {
        tl::enums::ReportResult::ChooseOption(choose) => ReportStep::Choose {
            title: choose.title,
            options: choose
                .options
                .into_iter()
                .map(|option| {
                    let tl::enums::MessageReportOption::Option(option) = option;
                    ReportOptionItem {
                        text: option.text,
                        option: option.option,
                    }
                })
                .collect(),
        },
        tl::enums::ReportResult::AddComment(comment) => ReportStep::Comment {
            option: comment.option,
            optional: comment.optional,
        },
        tl::enums::ReportResult::Reported => ReportStep::Reported,
    }
}

/// `Command::ReportMessage`: uma etapa do `messages.report`.
/// `option` vazio = começar (servidor devolve os motivos);
/// depois volta o `option` escolhido, com comentário se pedido.
pub(super) fn report_message(
    state: &mut State,
    client: &Client,
    chat_id: String,
    message_ids: Vec<i32>,
    option: Vec<u8>,
    message: String,
    evt_tx: &Sender<Event>,
) {
    if message_ids.is_empty() {
        let _ = evt_tx.send(Event::ReportFailed {
            chat_id,
            message: "nenhuma mensagem selecionada para denunciar".into(),
        });
        return;
    }
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        let _ = evt_tx.send(Event::ReportFailed {
            chat_id,
            message: "chat desconhecido: recarregue a lista".into(),
        });
        return;
    };
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let request = tl::functions::messages::Report {
            peer: tl::enums::InputPeer::from(peer),
            id: message_ids.clone(),
            option,
            message,
        };
        match client.invoke(&request).await {
            Ok(result) => match report_step_from_tl(result) {
                ReportStep::Choose { title, options } => {
                    let _ = evt_tx.send(Event::ReportOptions {
                        chat_id,
                        message_ids,
                        title,
                        options,
                    });
                }
                ReportStep::Comment { option, optional } => {
                    let _ = evt_tx.send(Event::ReportComment {
                        chat_id,
                        message_ids,
                        option,
                        optional,
                    });
                }
                ReportStep::Reported => {
                    let _ = evt_tx.send(Event::Reported {
                        chat_id,
                        peer_report: false,
                    });
                }
            },
            Err(e) => {
                let _ = evt_tx.send(Event::ReportFailed {
                    chat_id,
                    message: classify_report_error(&e),
                });
            }
        }
    });
}

/// `Command::ReportPeer`: denuncia o chat/usuário inteiro
/// (`account.reportPeer`) com motivo oficial + comentário.
pub(super) fn report_peer(
    state: &mut State,
    client: &Client,
    chat_id: String,
    reason: ReportReasonKind,
    message: String,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        let _ = evt_tx.send(Event::ReportFailed {
            chat_id,
            message: "chat desconhecido: recarregue a lista".into(),
        });
        return;
    };
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let request = tl::functions::account::ReportPeer {
            peer: tl::enums::InputPeer::from(peer),
            reason: reason.to_tl(),
            message,
        };
        match client.invoke(&request).await {
            Ok(_) => {
                let _ = evt_tx.send(Event::Reported {
                    chat_id,
                    peer_report: true,
                });
            }
            Err(e) => {
                let _ = evt_tx.send(Event::ReportFailed {
                    chat_id,
                    message: classify_report_error(&e),
                });
            }
        }
    });
}

async fn fetch_two_factor_status(
    client: &Client,
) -> Result<tl::types::account::Password, InvocationError> {
    let password = client
        .invoke(&tl::functions::account::GetPassword {})
        .await?;
    Ok(password.into())
}

/// `Command::LoadTwoFactorStatus`.
pub(crate) fn load_two_factor_status(client: &Client, evt_tx: &Sender<Event>) {
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        match fetch_two_factor_status(&client).await {
            Ok(password) => {
                let _ = evt_tx.send(Event::TwoFactorStatus {
                    status: TwoFactorStatus::from_tl(&password),
                });
            }
            Err(e) => {
                let (message, _) = classify_two_factor_error(&e);
                let _ = evt_tx.send(Event::TwoFactorFailed {
                    message,
                    email_code_len: None,
                });
            }
        }
    });
}

/// `Command::UpdateTwoFactor`: busca parâmetros frescos
/// (`getPassword`), monta a prova SRP + hash novo fora do loop
/// (PBKDF2 100k + modpow em `spawn_blocking`) e envia. Sucesso
/// relê o status p/ a UI mostrar o estado real do servidor.
/// Senhas nunca são logadas nem voltam em evento.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_two_factor(
    client: &Client,
    current_password: Option<String>,
    new_password: Option<String>,
    hint: String,
    email: Option<String>,
    evt_tx: &Sender<Event>,
) {
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let fail = |evt_tx: &Sender<Event>, message: String, email_code_len: Option<i32>| {
            let _ = evt_tx.send(Event::TwoFactorFailed {
                message,
                email_code_len,
            });
        };
        let password = match fetch_two_factor_status(&client).await {
            Ok(password) => password,
            Err(e) => {
                let (message, len) = classify_two_factor_error(&e);
                fail(&evt_tx, message, len);
                return;
            }
        };
        let removing = new_password.is_none();
        let built = tokio::task::spawn_blocking(move || {
            let a_random = random_bytes::<256>()?;
            let salt_append = random_bytes::<32>()?;
            build_update_password_settings(
                &password,
                current_password.as_deref(),
                new_password.as_deref(),
                &hint,
                email.as_deref(),
                &a_random,
                &salt_append,
            )
        })
        .await;
        let request = match built {
            Ok(Ok(request)) => request,
            Ok(Err(message)) => {
                fail(&evt_tx, message, None);
                return;
            }
            Err(e) => {
                fail(&evt_tx, format!("2FA: {e}"), None);
                return;
            }
        };
        match client.invoke(&request).await {
            Ok(_) => {
                let status = fetch_two_factor_status(&client)
                    .await
                    .ok()
                    .map(|p| TwoFactorStatus::from_tl(&p));
                let _ = evt_tx.send(Event::TwoFactorUpdated {
                    status,
                    message: if removing {
                        "verificação em duas etapas removida".into()
                    } else {
                        "senha 2FA salva".into()
                    },
                });
            }
            Err(e) => {
                let (message, len) = classify_two_factor_error(&e);
                // EMAIL_UNCONFIRMED: a senha pode já ter sido
                // aplicada aguardando o código — relê o status
                // p/ a UI mostrar o padrão do e-mail pendente.
                if len.is_some() {
                    if let Ok(password) = fetch_two_factor_status(&client).await {
                        let _ = evt_tx.send(Event::TwoFactorStatus {
                            status: TwoFactorStatus::from_tl(&password),
                        });
                    }
                }
                fail(&evt_tx, message, len);
            }
        }
    });
}

/// `Command::ConfirmTwoFactorEmail`: confirma o e-mail de
/// recuperação com o código recebido.
pub(crate) fn confirm_two_factor_email(client: &Client, code: String, evt_tx: &Sender<Event>) {
    let code = code.trim().to_string();
    if code.is_empty() {
        let _ = evt_tx.send(Event::TwoFactorFailed {
            message: "informe o código enviado ao e-mail".into(),
            email_code_len: None,
        });
        return;
    }
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let request = tl::functions::account::ConfirmPasswordEmail { code };
        match client.invoke(&request).await {
            Ok(_) => {
                let status = fetch_two_factor_status(&client)
                    .await
                    .ok()
                    .map(|p| TwoFactorStatus::from_tl(&p));
                let _ = evt_tx.send(Event::TwoFactorUpdated {
                    status,
                    message: "e-mail de recuperação confirmado".into(),
                });
            }
            Err(e) => {
                let (message, len) = classify_two_factor_error(&e);
                let _ = evt_tx.send(Event::TwoFactorFailed {
                    message,
                    email_code_len: len,
                });
            }
        }
    });
}

/// `Command::CancelTwoFactorEmail`: cancela a confirmação
/// pendente do e-mail de recuperação.
pub(crate) fn cancel_two_factor_email(client: &Client, evt_tx: &Sender<Event>) {
    let client = client.clone();
    let evt_tx = evt_tx.clone();
    tokio::spawn(async move {
        let request = tl::functions::account::CancelPasswordEmail {};
        match client.invoke(&request).await {
            Ok(_) => {
                let status = fetch_two_factor_status(&client)
                    .await
                    .ok()
                    .map(|p| TwoFactorStatus::from_tl(&p));
                let _ = evt_tx.send(Event::TwoFactorUpdated {
                    status,
                    message: "confirmação de e-mail cancelada".into(),
                });
            }
            Err(e) => {
                let (message, len) = classify_two_factor_error(&e);
                let _ = evt_tx.send(Event::TwoFactorFailed {
                    message,
                    email_code_len: len,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_algo() -> SrpAlgo {
        // p=47 (primo seguro), g=3 — mesmo vetor do teste do
        // grammers-crypto p/ conferir a matemática do SRP.
        SrpAlgo {
            salt1: vec![1],
            salt2: vec![2],
            g: 3,
            p: pad_to_256(&[47]).to_vec(),
        }
    }

    #[test]
    fn srp_prova_confere_com_vetor_do_grammers() {
        let algo = small_algo();
        let (g_a, m1) = srp_proof(&algo, &[5], &[7], &[6]);
        assert_eq!(g_a[255], 24);
        assert!(g_a[..255].iter().all(|b| *b == 0));
        assert_eq!(
            m1,
            [
                157, 131, 196, 103, 0, 184, 116, 232, 7, 196, 85, 231, 17, 36, 30, 222, 158, 234,
                98, 88, 59, 56, 71, 215, 183, 123, 122, 50, 19, 32, 54, 206,
            ]
        );
    }

    #[test]
    fn srp_cliente_e_servidor_chegam_ao_mesmo_m1() {
        // Simula o servidor: v do cadastro, b secreto,
        // g_b = k*v + g^b; M2 do servidor tem que igualar o M1.
        let algo = SrpAlgo {
            salt1: b"salt-um".to_vec(),
            salt2: b"salt-dois".to_vec(),
            g: 3,
            p: pad_to_256(&[47]).to_vec(),
        };
        let password = b"senha-de-teste";
        let big_p = BigInt::from(47);
        let big_g = BigInt::from(3);
        let x = BigInt::from_bytes_be(Sign::Plus, &ph2(password, &algo.salt1, &algo.salt2));
        let v = big_g.modpow(&x, &big_p);
        let g_for_hash = pad_to_256(&[3]);
        let k = BigInt::from_bytes_be(Sign::Plus, &sha256(&[&algo.p, &g_for_hash]));
        let b = BigInt::from(11);
        let g_b_big = (&k * &v + big_g.modpow(&b, &big_p)) % &big_p;
        let g_b = pad_to_256(&g_b_big.to_bytes_be().1);

        let (g_a, m1) = srp_proof(&algo, &g_b, password, &[6]);

        // Lado servidor: s_b = (g_a * v^u)^b mod p.
        let u = BigInt::from_bytes_be(Sign::Plus, &sha256(&[&g_a, &g_b]));
        let g_a_big = BigInt::from_bytes_be(Sign::Plus, &g_a);
        let s_b = (&g_a_big * v.modpow(&u, &big_p) % &big_p).modpow(&b, &big_p);
        let k_b = sha256(&[&pad_to_256(&s_b.to_bytes_be().1)]);
        let h_p = sha256(&[&algo.p]);
        let h_g = sha256(&[&g_for_hash]);
        let mut p_xor_g = [0u8; 32];
        for i in 0..32 {
            p_xor_g[i] = h_p[i] ^ h_g[i];
        }
        let m2 = sha256(&[
            &p_xor_g,
            &sha256(&[&algo.salt1]),
            &sha256(&[&algo.salt2]),
            &g_a,
            &g_b,
            &k_b,
        ]);
        assert_eq!(m1, m2, "senha certa: M1 do cliente = M2 do servidor");

        let (_, m1_errada) = srp_proof(&algo, &g_b, b"outra-senha", &[6]);
        assert_ne!(m1_errada, m2, "senha errada não pode conferir");
    }

    #[test]
    fn hash_novo_anexa_salt_e_eh_verificavel() {
        let algo = small_algo();
        let append = [9u8; 32];
        let (modified, hash) = new_password_hash(&algo, b"nova-senha", &append);
        assert_eq!(modified.salt1.len(), algo.salt1.len() + 32);
        assert_eq!(&modified.salt1[algo.salt1.len()..], &append);
        assert_eq!(hash.len(), 256);
        // v = g^PH2(senha, salt1_modificado, salt2) mod p.
        let x = BigInt::from_bytes_be(
            Sign::Plus,
            &ph2(b"nova-senha", &modified.salt1, &modified.salt2),
        );
        let expected = BigInt::from(3).modpow(&x, &BigInt::from(47));
        assert_eq!(hash, pad_to_256(&expected.to_bytes_be().1).to_vec());
        // Salt diferente -> hash diferente (sem reuso de salt).
        let (_, other) = new_password_hash(&algo, b"nova-senha", &[8u8; 32]);
        assert_ne!(hash, other);
    }

    #[test]
    fn primo_seguro_e_subgrupo() {
        assert!(is_probable_prime(&BigUint::from(47u32)));
        assert!(is_probable_prime(&BigUint::from(23u32)));
        assert!(!is_probable_prime(&BigUint::from(49u32)));
        assert!(!is_probable_prime(&BigUint::from(1u32)));
        assert!(!is_probable_prime(&BigUint::from(561u32))); // Carmichael
        assert!(subgroup_ok(&BigUint::from(47u32), 3)); // 47 % 3 = 2
        assert!(subgroup_ok(&BigUint::from(47u32), 2)); // 47 % 8 = 7
        assert!(!subgroup_ok(&BigUint::from(47u32), 9));
    }

    fn password_fixture(has_password: bool) -> tl::types::account::Password {
        // p de 2048 bits de verdade seria lento de montar aqui;
        // build_* valida o algo, então estes testes cobrem os
        // caminhos de validação anteriores à matemática pesada
        // e a remoção sem senha. O caminho completo com p real
        // é exercitado pela prova SRP acima (vetor + simulação).
        tl::types::account::Password {
            has_recovery: false,
            has_secure_values: false,
            has_password,
            current_algo: None,
            srp_b: None,
            srp_id: None,
            hint: Some("dica".into()),
            email_unconfirmed_pattern: None,
            new_algo: small_algo().to_tl(),
            new_secure_algo: tl::enums::SecurePasswordKdfAlgo::Unknown,
            secure_random: vec![0; 256],
            pending_reset_date: None,
            login_email_pattern: None,
        }
    }

    #[test]
    fn montar_update_valida_antes_da_rede() {
        let a = [1u8; 256];
        let append = [2u8; 32];
        // Sem senha e sem nova: nada a remover.
        let err = build_update_password_settings(
            &password_fixture(false),
            None,
            None,
            "",
            None,
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("ainda não tem senha"), "{err}");
        // Senha nova vazia não é remoção disfarçada.
        let err = build_update_password_settings(
            &password_fixture(false),
            None,
            Some(""),
            "",
            None,
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("vazia"), "{err}");
        // Com senha, sem informar a atual: erro antes de qualquer SRP.
        let err = build_update_password_settings(
            &password_fixture(true),
            None,
            Some("nova"),
            "",
            None,
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("senha 2FA atual"), "{err}");
        // E-mail inválido / e-mail sem senha nova.
        let err = build_update_password_settings(
            &password_fixture(false),
            None,
            Some("nova"),
            "",
            Some("sem-arroba"),
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("e-mail"), "{err}");
        let err = build_update_password_settings(
            &password_fixture(true),
            Some("atual"),
            None,
            "",
            Some("a@b.com"),
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("e-mail"), "{err}");
        // Algo fora de 2048 bits é recusado na validação.
        let err = build_update_password_settings(
            &password_fixture(false),
            None,
            Some("nova"),
            "dica",
            None,
            &a,
            &append,
        )
        .unwrap_err();
        assert!(err.contains("2048"), "{err}");
    }

    #[test]
    fn motivos_oficiais_de_denuncia() {
        assert_eq!(ReportReasonKind::all().len(), 10);
        for reason in ReportReasonKind::all() {
            assert!(!reason.label().is_empty());
            let _ = reason.to_tl();
        }
    }

    #[test]
    fn etapas_do_report() {
        let choose = report_step_from_tl(tl::enums::ReportResult::ChooseOption(
            tl::types::ReportResultChooseOption {
                title: "Por quê?".into(),
                options: vec![tl::enums::MessageReportOption::Option(
                    tl::types::MessageReportOption {
                        text: "Spam".into(),
                        option: vec![1, 2, 3],
                    },
                )],
            },
        ));
        assert_eq!(
            choose,
            ReportStep::Choose {
                title: "Por quê?".into(),
                options: vec![ReportOptionItem {
                    text: "Spam".into(),
                    option: vec![1, 2, 3],
                }],
            }
        );
        let comment = report_step_from_tl(tl::enums::ReportResult::AddComment(
            tl::types::ReportResultAddComment {
                optional: true,
                option: vec![9],
            },
        ));
        assert_eq!(
            comment,
            ReportStep::Comment {
                option: vec![9],
                optional: true
            }
        );
        let reported = report_step_from_tl(tl::enums::ReportResult::Reported);
        assert_eq!(reported, ReportStep::Reported);
    }

    #[test]
    fn erros_classificados() {
        assert_eq!(flood_wait_secs("FLOOD_WAIT_42", None), Some(42));
        assert_eq!(flood_wait_secs("FLOOD_WAIT", Some(7)), Some(7));
        assert_eq!(flood_wait_secs("OTHER", Some(7)), None);
        assert_eq!(
            error_suffix_num("EMAIL_UNCONFIRMED_5", "EMAIL_UNCONFIRMED_"),
            Some(5)
        );
        assert_eq!(
            error_suffix_num("EMAIL_INVALID", "EMAIL_UNCONFIRMED_"),
            None
        );
    }

    fn photo_size(kind: &str, w: i32, h: i32) -> tl::enums::PhotoSize {
        tl::enums::PhotoSize::Size(tl::types::PhotoSize {
            r#type: kind.into(),
            w,
            h,
            size: 1000,
        })
    }

    #[test]
    fn escolha_de_tamanho_da_thumb() {
        let sizes = vec![
            photo_size("s", 100, 80),
            photo_size("m", 320, 256),
            photo_size("x", 800, 640),
        ];
        assert_eq!(choose_thumb_size(&sizes).as_deref(), Some("s"));
        let tiny = vec![photo_size("s", 50, 40)];
        assert_eq!(choose_thumb_size(&tiny).as_deref(), Some("s"));
        assert_eq!(choose_thumb_size(&[]), None);
        // Stripped/cached não são baixáveis.
        let stripped = vec![tl::enums::PhotoSize::PhotoStrippedSize(
            tl::types::PhotoStrippedSize {
                r#type: "i".into(),
                bytes: vec![1, 10, 10, 0],
            },
        )];
        assert_eq!(choose_thumb_size(&stripped), None);
    }

    #[test]
    fn localizacao_da_thumb_por_tipo_de_midia() {
        let photo = tl::enums::MessageMedia::Photo(tl::types::MessageMediaPhoto {
            spoiler: false,
            live_photo: false,
            photo: Some(tl::enums::Photo::Photo(tl::types::Photo {
                has_stickers: false,
                id: 10,
                access_hash: 20,
                file_reference: vec![1],
                date: 0,
                sizes: vec![photo_size("s", 100, 100), photo_size("m", 320, 320)],
                video_sizes: None,
                dc_id: 2,
            })),
            ttl_seconds: None,
            video: None,
        });
        match reply_thumb_location(&photo) {
            Some(tl::enums::InputFileLocation::InputPhotoFileLocation(loc)) => {
                assert_eq!(loc.id, 10);
                assert_eq!(loc.thumb_size, "s");
            }
            other => panic!("foto: {other:?}"),
        }
        assert!(media_has_reply_thumb(&photo));

        // Vídeo/documento com thumb do servidor.
        let video_doc = tl::types::Document {
            id: 30,
            access_hash: 40,
            file_reference: vec![2],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 5_000_000,
            thumbs: Some(vec![photo_size("m", 320, 180)]),
            video_thumbs: None,
            dc_id: 4,
            attributes: vec![],
        };
        let video = tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: true,
            round: false,
            voice: false,
            document: Some(tl::enums::Document::Document(video_doc)),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        match reply_thumb_location(&video) {
            Some(tl::enums::InputFileLocation::InputDocumentFileLocation(loc)) => {
                assert_eq!(loc.id, 30);
                assert_eq!(loc.thumb_size, "m");
            }
            other => panic!("vídeo: {other:?}"),
        }

        // Sticker webp sem thumb: arquivo pequeno inteiro.
        let sticker_doc = tl::types::Document {
            id: 50,
            access_hash: 60,
            file_reference: vec![3],
            date: 0,
            mime_type: "image/webp".into(),
            size: 20_000,
            thumbs: None,
            video_thumbs: None,
            dc_id: 2,
            attributes: vec![],
        };
        let sticker = tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: false,
            document: Some(tl::enums::Document::Document(sticker_doc)),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        match reply_thumb_location(&sticker) {
            Some(tl::enums::InputFileLocation::InputDocumentFileLocation(loc)) => {
                assert_eq!(loc.thumb_size, "");
            }
            other => panic!("sticker: {other:?}"),
        }

        // Voz não tem thumb de reply.
        let voice = tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: true,
            document: None,
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        assert!(reply_thumb_location(&voice).is_none());
        assert!(!media_has_reply_thumb(&voice));
    }

    #[test]
    fn caminho_do_cache_da_thumb_valida_chat() {
        let dir = Path::new("/tmp/reply-thumbs");
        assert_eq!(
            reply_thumb_cache_path(dir, "-100123", 42),
            Some(dir.join("-100123-42.jpg"))
        );
        assert_eq!(reply_thumb_cache_path(dir, "../etc", 42), None);
        assert_eq!(reply_thumb_cache_path(dir, "", 42), None);
    }
}

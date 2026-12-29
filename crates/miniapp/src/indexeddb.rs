//! IndexedDB (subset honesto) em Rust puro, sobre o codec de
//! [`crate::structured_clone`].
//!
//! Tier 1 (KV): `open`/upgrade de versão, `put`/`add`/`get`/`delete`/
//! `clear`/`getAll`/`getAllKeys`/`count`, transações com lote atômico
//! (cópia de trabalho; `abort` ou erro de persistência descarta tudo).
//! Tier 2: `keyPath` (simples, aninhado `a.b` e composto `["a","b"]`),
//! `autoIncrement`, índices (únicos e `multiEntry`, derivados por
//! varredura — não há índice persistido para dessincronizar),
//! `IDBKeyRange` e cursor (snapshot ordenado; declarado: não é cursor
//! vivo sobre mutações concorrentes).
//!
//! **Namespace por origem é obrigatório**: toda instância nasce com uma
//! [`Origin`] validada (`https://host[:porta]`), o arquivo cifrado é
//! um por origem (nome = SHA-256 da origem, chave derivada com a
//! origem e AAD = origem) — um mini app não enxerga o banco de outro
//! nem trocando o arquivo de lugar. Persistência: arquivo próprio
//! ChaCha20-Poly1305 no mesmo padrão de `storage.rs` (magic + nonce
//! aleatório + escrita atômica tmp/rename 0600); o `WebAppStorage`
//! existente é KV de strings com teto de 1024 itens, inadequado para
//! registros binários, por isso arquivo separado com o mesmo material
//! de chave do host. Sem caminho+chave, memória da sessão.
//!
//! ## Blob/File
//! `Blob`/`File` são valores de primeira classe (raiz ou aninhados
//! em objeto/array/Map/Set, com ciclos e identidade compartilhada):
//! o shim transforma cada um num *marker* structured-clone
//! (`{__tg_idb_blob_v1:{type,name,lastModified,bytes:ArrayBuffer}}`,
//! ver [`BlobData`]/[`blob_to_clone`]) antes do codec — que recusa
//! Blob/File crus — e restaura na leitura. Os bytes viajam dentro do
//! valor, logo herdam a persistência cifrada do arquivo da origem
//! (ChaCha20-Poly1305, AAD=origem); não há arquivo lateral em claro.
//! O shim também instala `Blob`/`File` byte-exatos (partes
//! string/ArrayBuffer/view/Blob, `slice`, `text`, `arrayBuffer`,
//! `stream` se houver `ReadableStream`) interceptando a atribuição
//! ao global — o `Blob` do `dom_extra.js` guarda só `_text` e
//! corrompe partes binárias; instâncias estrangeiras antigas são
//! recuperadas pelo `_text` (partes binárias já perdidas lá não têm
//! como voltar). Teto por Blob: [`MAX_IDB_BLOB_BYTES`].
//!
//! ## Hooks que engine/dom_extra/structured_clone precisam ligar
//! (não editados aqui)
//! 1. `dom_extra.js`: não sobrescrever `Blob`/`File` (ou delegar p/
//!    `globalThis.__tg_idb_blob_hooks.Blob/File`) e fazer
//!    `fetch`/`XHR`/`WebSocket.send`/`URL.createObjectURL` lerem
//!    `_bytes`/
//!    `arrayBuffer()` em vez de `_text` — hoje corpo binário de
//!    fetch com Blob sai como texto latin1.
//! 2. `structured_clone.rs`: o nó nativo `CloneNode::Blob/File`
//!    lê/grava só `_text` UTF-8 (binário degrada); p/ byte-exato,
//!    `build_blob_node` deve preferir `_bytes` (Uint8Array) quando
//!    presente e `make_blob_js` construir com parte Uint8Array —
//!    ou reusar `__tg_idb_blob_hooks.prepare/restore` (mesmo marker
//!    do IndexedDB). Sem isso, `structuredClone()`/`postMessage`
//!    de Blob binário perde bytes, embora o IndexedDB preserve.
//! 3. `engine.rs`: instalar o IndexedDB depois do bootstrap DOM (ou
//!    manter a interceptação do shim, que já cobre a ordem atual).
//!
//! Diferenças declaradas: uma transação `readwrite` aberta por banco
//! de cada vez (o shim JS enfileira as demais, como o `blocked` da
//! spec); keyPath/índice sobre propriedades de Blob/File
//! (`file.name`) não extrai chave (o valor guardado é o marker);
//! tetos próprios abaixo (quota real de navegador é maior).

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use boa_engine::{js_string, Context, JsObject, JsString, JsValue, Source};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::structured_clone::{CloneLimits, CloneNode, StructuredClone};

/// Bancos por origem.
pub const MAX_DATABASES_PER_ORIGIN: usize = 32;
/// Object stores por banco.
pub const MAX_STORES_PER_DATABASE: usize = 64;
/// Índices por store.
pub const MAX_INDEXES_PER_STORE: usize = 32;
/// Registros por store.
pub const MAX_RECORDS_PER_STORE: usize = 100_000;
/// Teto do arquivo cifrado por origem.
pub const MAX_IDB_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Teto de um valor (binário structured-clone).
pub const MAX_IDB_VALUE_BYTES: usize = 2 * 1024 * 1024;
/// Nome de banco/store/índice.
pub const MAX_IDB_NAME_BYTES: usize = 256;
/// Teto de bytes de um `Blob`/`File` (cabe no teto de valor com a
/// folga do marker structured-clone).
pub const MAX_IDB_BLOB_BYTES: usize = MAX_IDB_VALUE_BYTES - 4096;
/// Chave do marker structured-clone de Blob/File (formato v1).
pub const BLOB_MARKER_KEY: &str = "__tg_idb_blob_v1";

/// Erro IndexedDB com o nome DOM que o shim expõe (`error.name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdbError {
    pub name: &'static str,
    pub message: String,
}

impl IdbError {
    fn new(name: &'static str, message: impl Into<String>) -> Self {
        IdbError {
            name,
            message: message.into(),
        }
    }
    pub fn version(m: impl Into<String>) -> Self {
        Self::new("VersionError", m)
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::new("NotFoundError", m)
    }
    pub fn constraint(m: impl Into<String>) -> Self {
        Self::new("ConstraintError", m)
    }
    pub fn data(m: impl Into<String>) -> Self {
        Self::new("DataError", m)
    }
    pub fn invalid_state(m: impl Into<String>) -> Self {
        Self::new("InvalidStateError", m)
    }
    pub fn quota(m: impl Into<String>) -> Self {
        Self::new("QuotaExceededError", m)
    }
    pub fn abort(m: impl Into<String>) -> Self {
        Self::new("AbortError", m)
    }
    pub fn unknown(m: impl Into<String>) -> Self {
        Self::new("UnknownError", m)
    }
}

impl std::fmt::Display for IdbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "indexedDB {}: {}", self.name, self.message)
    }
}

impl std::error::Error for IdbError {}

type IdbResult<T> = Result<T, IdbError>;

/// Origem canônica do mini app (`https://host` ou
/// `https://host:porta`). Sem origem válida não há IndexedDB.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin(String);

impl Origin {
    pub fn parse(raw: &str) -> IdbResult<Self> {
        let raw = raw.trim();
        let rest = raw
            .strip_prefix("https://")
            .ok_or_else(|| IdbError::data("origem deve ser https://host[:porta]"))?;
        if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ', '\\']) || rest.len() > 512 {
            return Err(IdbError::data(format!("origem inválida: {raw:?}")));
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                let port: u32 = port
                    .parse()
                    .map_err(|_| IdbError::data("porta inválida na origem"))?;
                if port == 0 || port > 65_535 {
                    return Err(IdbError::data("porta inválida na origem"));
                }
                (host, Some(port))
            }
            _ => (rest, None),
        };
        let host = host.to_ascii_lowercase();
        if host.is_empty()
            || host.starts_with(['.', '-'])
            || host.ends_with(['.', '-'])
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            || !host.contains('.')
        {
            return Err(IdbError::data(format!("host inválido na origem: {raw:?}")));
        }
        // Porta padrão some na forma canônica (mesma origem, mesmo arquivo).
        Ok(Origin(match port {
            Some(443) | None => format!("https://{host}"),
            Some(port) => format!("https://{host}:{port}"),
        }))
    }

    /// Extrai a origem de uma URL de página (descarta caminho/query/
    /// fragmento — o fragmento pode carregar initData, nunca persiste).
    pub fn from_url(url: &str) -> IdbResult<Self> {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| IdbError::data("URL da página deve ser https"))?;
        let authority = rest
            .split(['/', '?', '#'])
            .next()
            .ok_or_else(|| IdbError::data("URL sem host"))?;
        Self::parse(&format!("https://{authority}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn file_stem(&self) -> String {
        let digest = Sha256::digest(self.0.as_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Chave IndexedDB. Ordem da spec: number < date < string < binary <
/// array. `NaN` nunca é chave; `-0` e `0` são a mesma chave.
#[derive(Debug, Clone, PartialEq)]
pub enum IdbKey {
    Number(f64),
    Date(f64),
    Str(String),
    Binary(Vec<u8>),
    Array(Vec<IdbKey>),
}

impl IdbKey {
    fn rank(&self) -> u8 {
        match self {
            IdbKey::Number(_) => 0,
            IdbKey::Date(_) => 1,
            IdbKey::Str(_) => 2,
            IdbKey::Binary(_) => 3,
            IdbKey::Array(_) => 4,
        }
    }

    pub fn validate(&self, depth: usize) -> IdbResult<()> {
        if depth > 16 {
            return Err(IdbError::data("chave aninhada demais"));
        }
        match self {
            IdbKey::Number(n) | IdbKey::Date(n) => {
                if n.is_nan() {
                    Err(IdbError::data("NaN não é chave válida"))
                } else {
                    Ok(())
                }
            }
            IdbKey::Str(s) => {
                if s.len() > 8192 {
                    Err(IdbError::data("chave string longa demais"))
                } else {
                    Ok(())
                }
            }
            IdbKey::Binary(bytes) => {
                if bytes.len() > 8192 {
                    Err(IdbError::data("chave binária longa demais"))
                } else {
                    Ok(())
                }
            }
            IdbKey::Array(items) => {
                if items.len() > 64 {
                    return Err(IdbError::data("chave array longa demais"));
                }
                for item in items {
                    item.validate(depth + 1)?;
                }
                Ok(())
            }
        }
    }

    /// Converte o nó (e filhos) de um structured-clone em chave.
    pub fn from_clone(clone: &StructuredClone) -> IdbResult<Self> {
        Self::from_node(clone, clone.root(), 0)
    }

    fn from_node(clone: &StructuredClone, id: u32, depth: usize) -> IdbResult<Self> {
        if depth > 16 {
            return Err(IdbError::data("chave aninhada demais"));
        }
        let node = clone
            .node(id)
            .ok_or_else(|| IdbError::data("nó de chave ausente"))?;
        let key = match node {
            CloneNode::Number(n) => IdbKey::Number(if *n == 0.0 { 0.0 } else { *n }),
            CloneNode::Date(ms) => IdbKey::Date(*ms),
            CloneNode::Str(s) => IdbKey::Str(s.clone()),
            CloneNode::ArrayBuffer(bytes) => IdbKey::Binary(bytes.clone()),
            CloneNode::Array { items, .. } => {
                let mut keys = Vec::with_capacity(items.len());
                for item in items {
                    let Some(item) = item else {
                        return Err(IdbError::data("buraco em chave array"));
                    };
                    keys.push(Self::from_node(clone, *item, depth + 1)?);
                }
                IdbKey::Array(keys)
            }
            _ => {
                return Err(IdbError::data(
                    "valor não é chave IndexedDB válida (number/date/string/binary/array)",
                ))
            }
        };
        key.validate(depth)?;
        Ok(key)
    }

    pub fn from_js(ctx: &mut Context, value: &JsValue) -> IdbResult<Self> {
        let clone = StructuredClone::from_js(ctx, value, &CloneLimits::default())
            .map_err(|e| IdbError::data(e.to_string()))?;
        Self::from_clone(&clone)
    }

    /// Reconstrói a chave como valor JS (binary vira `Uint8Array`?
    /// Não: chave binária na spec é ArrayBuffer — devolve ArrayBuffer).
    pub fn to_js(&self, ctx: &mut Context) -> IdbResult<JsValue> {
        let node = self.to_clone_node();
        // Array/binary precisam de grafo com filhos; monta via clone.
        let clone = self.to_structured_clone();
        let _ = node;
        clone
            .to_js(ctx)
            .map_err(|e| IdbError::unknown(e.to_string()))
    }

    fn to_clone_node(&self) -> CloneNode {
        match self {
            IdbKey::Number(n) => CloneNode::Number(*n),
            IdbKey::Date(ms) => CloneNode::Date(*ms),
            IdbKey::Str(s) => CloneNode::Str(s.clone()),
            IdbKey::Binary(bytes) => CloneNode::ArrayBuffer(bytes.clone()),
            IdbKey::Array(_) => CloneNode::Undefined,
        }
    }

    fn to_structured_clone(&self) -> StructuredClone {
        fn build(key: &IdbKey, clone: &mut StructuredClone) -> u32 {
            match key {
                IdbKey::Array(items) => {
                    let mut ids = Vec::with_capacity(items.len());
                    for item in items {
                        ids.push(Some(build(item, clone)));
                    }
                    clone.push_node(CloneNode::Array {
                        items: ids,
                        props: Vec::new(),
                    })
                }
                _ => clone.push_node(key.to_clone_node()),
            }
        }
        let mut clone = StructuredClone::undefined();
        let root = build(self, &mut clone);
        // Raiz é o último nó construído; reconstrói com raiz certa
        // reusando encode/decode seria desperdício — troca direta:
        clone.set_root_for_key(root);
        clone
    }

    /// JSON etiquetado para o protocolo do shim (bits preservam
    /// `Infinity`/precisão que JSON number perderia).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            IdbKey::Number(n) => {
                serde_json::json!({"t": "n", "v": n.to_bits().to_string()})
            }
            IdbKey::Date(ms) => {
                serde_json::json!({"t": "d", "v": ms.to_bits().to_string()})
            }
            IdbKey::Str(s) => serde_json::json!({"t": "s", "v": s}),
            IdbKey::Binary(bytes) => {
                serde_json::json!({"t": "b", "v": base64_encode(bytes)})
            }
            IdbKey::Array(items) => {
                serde_json::json!({"t": "a", "v": items.iter().map(IdbKey::to_json).collect::<Vec<_>>()})
            }
        }
    }

    pub fn from_json(value: &serde_json::Value) -> IdbResult<Self> {
        let tag = value
            .get("t")
            .and_then(|v| v.as_str())
            .ok_or_else(|| IdbError::data("chave JSON sem tipo"))?;
        let v = value
            .get("v")
            .ok_or_else(|| IdbError::data("chave JSON sem valor"))?;
        let key = match tag {
            "n" | "d" => {
                let bits: u64 = v
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| IdbError::data("chave numérica inválida"))?;
                let n = f64::from_bits(bits);
                if tag == "n" {
                    IdbKey::Number(if n == 0.0 { 0.0 } else { n })
                } else {
                    IdbKey::Date(n)
                }
            }
            "s" => IdbKey::Str(
                v.as_str()
                    .ok_or_else(|| IdbError::data("chave string inválida"))?
                    .to_string(),
            ),
            "b" => IdbKey::Binary(base64_decode(
                v.as_str()
                    .ok_or_else(|| IdbError::data("chave binária inválida"))?,
            )?),
            "a" => {
                let items = v
                    .as_array()
                    .ok_or_else(|| IdbError::data("chave array inválida"))?;
                let mut keys = Vec::with_capacity(items.len());
                for item in items {
                    keys.push(Self::from_json(item)?);
                }
                IdbKey::Array(keys)
            }
            _ => return Err(IdbError::data("tipo de chave desconhecido")),
        };
        key.validate(0)?;
        Ok(key)
    }
}

impl Eq for IdbKey {}

impl PartialOrd for IdbKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IdbKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match self.rank().cmp(&other.rank()) {
            Ordering::Equal => {}
            diff => return diff,
        }
        match (self, other) {
            (IdbKey::Number(a), IdbKey::Number(b)) | (IdbKey::Date(a), IdbKey::Date(b)) => {
                a.partial_cmp(b).unwrap_or(Ordering::Equal)
            }
            (IdbKey::Str(a), IdbKey::Str(b)) => a.cmp(b),
            (IdbKey::Binary(a), IdbKey::Binary(b)) => a.cmp(b),
            (IdbKey::Array(a), IdbKey::Array(b)) => a.cmp(b),
            _ => Ordering::Equal,
        }
    }
}

/// `IDBKeyRange` validado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRange {
    pub lower: Option<(IdbKey, bool)>, // (chave, aberto)
    pub upper: Option<(IdbKey, bool)>,
}

impl KeyRange {
    pub fn all() -> Self {
        KeyRange {
            lower: None,
            upper: None,
        }
    }
    pub fn only(key: IdbKey) -> Self {
        KeyRange {
            lower: Some((key.clone(), false)),
            upper: Some((key, false)),
        }
    }
    pub fn lower_bound(key: IdbKey, open: bool) -> Self {
        KeyRange {
            lower: Some((key, open)),
            upper: None,
        }
    }
    pub fn upper_bound(key: IdbKey, open: bool) -> Self {
        KeyRange {
            lower: None,
            upper: Some((key, open)),
        }
    }
    pub fn bound(lower: IdbKey, upper: IdbKey, lower_open: bool, upper_open: bool) -> Self {
        KeyRange {
            lower: Some((lower, lower_open)),
            upper: Some((upper, upper_open)),
        }
    }

    pub fn includes(&self, key: &IdbKey) -> bool {
        if let Some((lower, open)) = &self.lower {
            if key < lower || (*open && key == lower) {
                return false;
            }
        }
        if let Some((upper, open)) = &self.upper {
            if key > upper || (*open && key == upper) {
                return false;
            }
        }
        true
    }

    pub fn from_json(value: &serde_json::Value) -> IdbResult<Self> {
        if value.is_null() {
            return Ok(Self::all());
        }
        // Chave crua (sem envelope de range) = only().
        if value.get("t").is_some() {
            return Ok(Self::only(IdbKey::from_json(value)?));
        }
        let side = |name: &str| -> IdbResult<Option<(IdbKey, bool)>> {
            match value.get(name) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => Ok(Some((
                    IdbKey::from_json(v)?,
                    value
                        .get(format!("{name}Open"))
                        .and_then(|o| o.as_bool())
                        .unwrap_or(false),
                ))),
            }
        };
        Ok(KeyRange {
            lower: side("lower")?,
            upper: side("upper")?,
        })
    }
}

/// `Blob`/`File` como dado Rust (host/testes): bytes + metadados.
/// `name = Some(..)` distingue `File` de `Blob` (com `last_modified`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobData {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub name: Option<String>,
    pub last_modified: Option<i64>,
}

impl BlobData {
    pub fn blob(bytes: Vec<u8>, mime_type: impl Into<String>) -> IdbResult<Self> {
        let data = BlobData {
            bytes,
            mime_type: mime_type.into(),
            name: None,
            last_modified: None,
        };
        data.validate()?;
        Ok(data)
    }
    pub fn file(
        bytes: Vec<u8>,
        name: impl Into<String>,
        mime_type: impl Into<String>,
        last_modified: i64,
    ) -> IdbResult<Self> {
        let data = BlobData {
            bytes,
            mime_type: mime_type.into(),
            name: Some(name.into()),
            last_modified: Some(last_modified),
        };
        data.validate()?;
        Ok(data)
    }
    pub fn is_file(&self) -> bool {
        self.name.is_some()
    }
    fn validate(&self) -> IdbResult<()> {
        if self.bytes.len() > MAX_IDB_BLOB_BYTES {
            return Err(IdbError::quota(format!(
                "Blob/File acima de {MAX_IDB_BLOB_BYTES} bytes"
            )));
        }
        if self.mime_type.len() > 256 {
            return Err(IdbError::data("type de Blob longo demais"));
        }
        if self.name.as_ref().is_some_and(|n| n.len() > 1024) {
            return Err(IdbError::data("name de File longo demais"));
        }
        Ok(())
    }
}

/// Codifica um Blob/File como marker structured-clone — a mesma
/// forma que o shim JS produz em `prepare` e consome em `restore`.
/// É o hook p/ quem tem o valor em Rust (host) ou p/ o codec de
/// structured clone adotar sem conhecer Blob/File.
pub fn blob_to_clone(data: &BlobData) -> IdbResult<StructuredClone> {
    data.validate()?;
    let mut clone = StructuredClone::undefined();
    let type_id = clone.push_node(CloneNode::Str(data.mime_type.clone()));
    let name_id = clone.push_node(match &data.name {
        Some(name) => CloneNode::Str(name.clone()),
        None => CloneNode::Null,
    });
    let modified_id = clone.push_node(match data.last_modified {
        Some(ms) => CloneNode::Number(ms as f64),
        None => CloneNode::Null,
    });
    let bytes_id = clone.push_node(CloneNode::ArrayBuffer(data.bytes.clone()));
    let inner_id = clone.push_node(CloneNode::Object(vec![
        ("type".to_string(), type_id),
        ("name".to_string(), name_id),
        ("lastModified".to_string(), modified_id),
        ("bytes".to_string(), bytes_id),
    ]));
    let root = clone.push_node(CloneNode::Object(vec![(
        BLOB_MARKER_KEY.to_string(),
        inner_id,
    )]));
    clone.set_root_for_key(root);
    Ok(clone)
}

/// Se a raiz do valor é um marker de Blob/File válido, devolve o
/// dado. Marker forjado/malformado = `None` (valor comum).
pub fn blob_from_clone(clone: &StructuredClone) -> Option<BlobData> {
    blob_from_node(clone, clone.root())
}

fn blob_from_node(clone: &StructuredClone, id: u32) -> Option<BlobData> {
    let CloneNode::Object(props) = clone.node(id)? else {
        return None;
    };
    if props.len() != 1 || props[0].0 != BLOB_MARKER_KEY {
        return None;
    }
    let CloneNode::Object(fields) = clone.node(props[0].1)? else {
        return None;
    };
    let field = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
    let mime_type = match clone.node(field("type")?)? {
        CloneNode::Str(s) if s.len() <= 256 => s.clone(),
        _ => return None,
    };
    let name = match clone.node(field("name")?)? {
        CloneNode::Null => None,
        CloneNode::Str(s) if s.len() <= 1024 => Some(s.clone()),
        _ => return None,
    };
    let last_modified = match clone.node(field("lastModified")?)? {
        CloneNode::Null => None,
        CloneNode::Number(n) if n.is_finite() => Some(*n as i64),
        _ => return None,
    };
    let bytes = match clone.node(field("bytes")?)? {
        CloneNode::ArrayBuffer(bytes) if bytes.len() <= MAX_IDB_BLOB_BYTES => bytes.clone(),
        _ => return None,
    };
    Some(BlobData {
        bytes,
        mime_type,
        name,
        last_modified,
    })
}

/// O valor contém algum Blob/File (marker) em qualquer profundidade?
pub fn clone_contains_blob(clone: &StructuredClone) -> bool {
    (0..clone.nodes().len() as u32).any(|id| blob_from_node(clone, id).is_some())
}

/// Caminho de chave: nenhum (out-of-line), simples/aninhado ou composto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path")]
pub enum KeyPath {
    None,
    Single(String),
    Compound(Vec<String>),
}

impl KeyPath {
    pub fn validate(&self) -> IdbResult<()> {
        let check = |path: &str| -> IdbResult<()> {
            if path.is_empty() || path.len() > 512 {
                return Err(IdbError::data("keyPath vazio ou longo demais"));
            }
            for segment in path.split('.') {
                let mut chars = segment.chars();
                let first_ok = chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$');
                if !first_ok
                    || !segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    return Err(IdbError::data(format!("keyPath inválido: {path:?}")));
                }
            }
            Ok(())
        };
        match self {
            KeyPath::None => Ok(()),
            KeyPath::Single(path) => check(path),
            KeyPath::Compound(paths) => {
                if paths.is_empty() || paths.len() > 8 {
                    return Err(IdbError::data("keyPath composto deve ter 1..=8 caminhos"));
                }
                for path in paths {
                    check(path)?;
                }
                Ok(())
            }
        }
    }

    pub fn from_json(value: &serde_json::Value) -> IdbResult<Self> {
        let key_path = match value {
            serde_json::Value::Null => KeyPath::None,
            serde_json::Value::String(s) => KeyPath::Single(s.clone()),
            serde_json::Value::Array(items) => {
                let mut paths = Vec::new();
                for item in items {
                    paths.push(
                        item.as_str()
                            .ok_or_else(|| IdbError::data("keyPath composto não é string"))?
                            .to_string(),
                    );
                }
                KeyPath::Compound(paths)
            }
            _ => return Err(IdbError::data("keyPath deve ser string, array ou null")),
        };
        key_path.validate()?;
        Ok(key_path)
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            KeyPath::None => serde_json::Value::Null,
            KeyPath::Single(path) => serde_json::Value::String(path.clone()),
            KeyPath::Compound(paths) => serde_json::json!(paths),
        }
    }

    fn segments(path: &str) -> Vec<&str> {
        path.split('.').collect()
    }

    /// Extrai a chave do valor; `None` se o caminho não existe ou o
    /// valor no caminho não é chave válida.
    fn extract(&self, value: &StructuredClone) -> Option<IdbKey> {
        match self {
            KeyPath::None => None,
            KeyPath::Single(path) => {
                let node = value.get_path(&Self::segments(path))?;
                // Reconstrói um clone só do subgrafo? Não: from_node
                // precisa do id; get_path devolve o nó, então procura
                // o id pelo caminho de novo via ids.
                let id = value.path_node_id(&Self::segments(path))?;
                let _ = node;
                IdbKey::from_node(value, id, 0).ok()
            }
            KeyPath::Compound(paths) => {
                let mut keys = Vec::with_capacity(paths.len());
                for path in paths {
                    let id = value.path_node_id(&Self::segments(path))?;
                    keys.push(IdbKey::from_node(value, id, 0).ok()?);
                }
                Some(IdbKey::Array(keys))
            }
        }
    }
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn base64_decode(text: &str) -> IdbResult<Vec<u8>> {
    fn value(byte: u8) -> IdbResult<u8> {
        Ok(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(IdbError::data("base64 inválido")),
        })
    }
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(IdbError::data("base64 com comprimento inválido"));
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        let mut acc: u32 = 0;
        for (i, byte) in chunk.iter().enumerate() {
            let v = if *byte == b'=' {
                if i < 2 {
                    return Err(IdbError::data("base64 com padding inválido"));
                }
                0
            } else {
                value(*byte)?
            };
            acc = (acc << 6) | u32::from(v);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Schema + registros (forma persistida; chaves/valores em JSON/base64)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexDef {
    name: String,
    key_path: KeyPath,
    unique: bool,
    multi_entry: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    key: serde_json::Value,
    /// Binário structured-clone em base64.
    value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ObjectStore {
    name: String,
    key_path: KeyPath,
    auto_increment: bool,
    next_key: u64,
    indexes: Vec<IndexDef>,
    /// Ordenados por chave primária (invariante mantida nas escritas).
    records: Vec<Record>,
}

impl ObjectStore {
    fn new(name: String, key_path: KeyPath, auto_increment: bool) -> Self {
        ObjectStore {
            name,
            key_path,
            auto_increment,
            next_key: 1,
            indexes: Vec::new(),
            records: Vec::new(),
        }
    }

    fn record_keys(&self) -> IdbResult<Vec<IdbKey>> {
        self.records
            .iter()
            .map(|r| IdbKey::from_json(&r.key))
            .collect()
    }

    fn find(&self, keys: &[IdbKey], key: &IdbKey) -> Result<usize, usize> {
        keys.binary_search(key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Database {
    name: String,
    version: u64,
    stores: Vec<ObjectStore>,
}

impl Database {
    fn store(&self, name: &str) -> Option<&ObjectStore> {
        self.stores.iter().find(|s| s.name == name)
    }
    fn store_mut(&mut self, name: &str) -> Option<&mut ObjectStore> {
        self.stores.iter_mut().find(|s| s.name == name)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct OriginState {
    origin: String,
    databases: Vec<Database>,
}

/// Descrição pública de um store/índice (para o shim montar objetos).
#[derive(Debug, Clone, PartialEq)]
pub struct StoreInfo {
    pub name: String,
    pub key_path: KeyPath,
    pub auto_increment: bool,
    pub indexes: Vec<IndexInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    pub key_path: KeyPath,
    pub unique: bool,
    pub multi_entry: bool,
}

fn store_info(store: &ObjectStore) -> StoreInfo {
    StoreInfo {
        name: store.name.clone(),
        key_path: store.key_path.clone(),
        auto_increment: store.auto_increment,
        indexes: store
            .indexes
            .iter()
            .map(|i| IndexInfo {
                name: i.name.clone(),
                key_path: i.key_path.clone(),
                unique: i.unique,
                multi_entry: i.multi_entry,
            })
            .collect(),
    }
}

fn check_name(name: &str, what: &str) -> IdbResult<()> {
    if name.is_empty() || name.len() > MAX_IDB_NAME_BYTES {
        return Err(IdbError::data(format!(
            "nome de {what} vazio ou acima de {MAX_IDB_NAME_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Modo de transação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxMode {
    ReadOnly,
    ReadWrite,
}

/// Direção de cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorDirection {
    Next,
    Prev,
    NextUnique,
    PrevUnique,
}

impl CursorDirection {
    pub fn parse(raw: &str) -> IdbResult<Self> {
        Ok(match raw {
            "next" => CursorDirection::Next,
            "prev" => CursorDirection::Prev,
            "nextunique" => CursorDirection::NextUnique,
            "prevunique" => CursorDirection::PrevUnique,
            _ => return Err(IdbError::data(format!("direção de cursor inválida: {raw}"))),
        })
    }
    fn reverse(&self) -> bool {
        matches!(self, CursorDirection::Prev | CursorDirection::PrevUnique)
    }
    fn unique(&self) -> bool {
        matches!(
            self,
            CursorDirection::NextUnique | CursorDirection::PrevUnique
        )
    }
}

/// Operação dentro de uma transação.
#[derive(Debug, Clone)]
pub enum Op {
    Put {
        store: String,
        key: Option<IdbKey>,
        value: StructuredClone,
    },
    Add {
        store: String,
        key: Option<IdbKey>,
        value: StructuredClone,
    },
    Get {
        store: String,
        key: IdbKey,
    },
    Delete {
        store: String,
        key: IdbKey,
    },
    Clear {
        store: String,
    },
    GetAll {
        store: String,
        range: KeyRange,
        limit: Option<usize>,
    },
    GetAllKeys {
        store: String,
        range: KeyRange,
        limit: Option<usize>,
    },
    Count {
        store: String,
        range: KeyRange,
    },
    IndexGet {
        store: String,
        index: String,
        key: IdbKey,
    },
    IndexGetAll {
        store: String,
        index: String,
        range: KeyRange,
        limit: Option<usize>,
    },
    IndexGetAllKeys {
        store: String,
        index: String,
        range: KeyRange,
        limit: Option<usize>,
    },
    IndexCount {
        store: String,
        index: String,
        range: KeyRange,
    },
    Cursor {
        store: String,
        index: Option<String>,
        range: KeyRange,
        direction: CursorDirection,
        limit: Option<usize>,
    },
}

impl Op {
    fn store_name(&self) -> &str {
        match self {
            Op::Put { store, .. }
            | Op::Add { store, .. }
            | Op::Get { store, .. }
            | Op::Delete { store, .. }
            | Op::Clear { store }
            | Op::GetAll { store, .. }
            | Op::GetAllKeys { store, .. }
            | Op::Count { store, .. }
            | Op::IndexGet { store, .. }
            | Op::IndexGetAll { store, .. }
            | Op::IndexGetAllKeys { store, .. }
            | Op::IndexCount { store, .. }
            | Op::Cursor { store, .. } => store,
        }
    }
    fn is_write(&self) -> bool {
        matches!(
            self,
            Op::Put { .. } | Op::Add { .. } | Op::Delete { .. } | Op::Clear { .. }
        )
    }
}

/// Resultado de uma [`Op`].
#[derive(Debug, Clone, PartialEq)]
pub enum OpResult {
    /// Chave efetiva do put/add.
    Key(IdbKey),
    /// Valor (ou `None` = ausente).
    Value(Option<StructuredClone>),
    /// Pares (chave primária, valor) em ordem de chave/range.
    Entries(Vec<(IdbKey, StructuredClone)>),
    Keys(Vec<IdbKey>),
    Count(u64),
    Cursor(Vec<CursorEntry>),
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CursorEntry {
    /// Chave do cursor (primária, ou do índice).
    pub key: IdbKey,
    pub primary_key: IdbKey,
    pub value: StructuredClone,
}

/// Identificador de transação aberta (inclui upgrade pendente).
pub type TxId = u64;

struct OpenTx {
    db_name: String,
    mode: TxMode,
    scope: Vec<String>,
    working: Database,
    base_version: u64,
    upgrade: bool,
}

/// Resultado de [`IndexedDb::begin_open`].
#[derive(Debug, Clone, PartialEq)]
pub enum OpenBegin {
    Ready {
        version: u64,
        stores: Vec<StoreInfo>,
    },
    Upgrade {
        tx: TxId,
        old_version: u64,
        new_version: u64,
        stores: Vec<StoreInfo>,
    },
}

/// IndexedDB de **uma origem**. Compartilhe entre página e Workers com
/// [`SharedIndexedDb`] (o mutex serializa; transações de escrita são
/// uma por banco, como o lock da spec).
pub struct IndexedDb {
    origin: Origin,
    databases: BTreeMap<String, Database>,
    path: Option<PathBuf>,
    cipher: Option<ChaCha20Poly1305>,
    write_counter: u64,
    open_txs: HashMap<TxId, OpenTx>,
    next_tx: TxId,
}

/// Handle compartilhável (página + Workers, mesmo banco da origem).
pub type SharedIndexedDb = Arc<Mutex<IndexedDb>>;

impl IndexedDb {
    pub fn in_memory(origin: Origin) -> Self {
        IndexedDb {
            origin,
            databases: BTreeMap::new(),
            path: None,
            cipher: None,
            write_counter: 0,
            open_txs: HashMap::new(),
            next_tx: 1,
        }
    }

    /// Abre o arquivo cifrado da origem dentro de `dir` (cria na
    /// primeira escrita). `key_material` é segredo do host, o mesmo
    /// padrão do `WebAppStorage`; a chave real mistura domínio +
    /// origem, e a origem vai como AAD.
    pub fn open_encrypted(dir: PathBuf, origin: Origin, key_material: &[u8]) -> IdbResult<Self> {
        if key_material.is_empty() {
            return Err(IdbError::unknown("material de chave vazio"));
        }
        let mut hasher = Sha256::new();
        hasher.update(b"telegram-rust-miniapp-indexeddb-v1\0");
        hasher.update(origin.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(key_material);
        let key_bytes: [u8; 32] = hasher.finalize().into();
        let cipher = ChaCha20Poly1305::new_from_slice(&key_bytes)
            .map_err(|_| IdbError::unknown("chave inválida"))?;
        let path = dir.join(format!("{}.idb.enc", origin.file_stem()));
        let mut store = IndexedDb {
            origin,
            databases: BTreeMap::new(),
            path: Some(path),
            cipher: Some(cipher),
            write_counter: 0,
            open_txs: HashMap::new(),
            next_tx: 1,
        };
        store.load_from_disk()?;
        Ok(store)
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    pub fn is_persistent(&self) -> bool {
        self.path.is_some()
    }

    pub fn into_shared(self) -> SharedIndexedDb {
        Arc::new(Mutex::new(self))
    }

    fn load_from_disk(&mut self) -> IdbResult<()> {
        let (Some(path), Some(cipher)) = (&self.path, &self.cipher) else {
            return Ok(());
        };
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(IdbError::unknown(format!("ler arquivo: {e}"))),
        };
        if raw.len() > MAX_IDB_FILE_BYTES {
            return Err(IdbError::quota("arquivo acima do teto"));
        }
        if raw.len() < 8 + 12 + 16 || &raw[..8] != b"TGMINII1" {
            return Err(IdbError::unknown("arquivo em formato desconhecido"));
        }
        let nonce =
            Nonce::try_from(&raw[8..20]).map_err(|_| IdbError::unknown("nonce inválido"))?;
        let plain = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &raw[20..],
                    aad: self.origin.as_str().as_bytes(),
                },
            )
            .map_err(|_| {
                IdbError::unknown("decifragem falhou (chave/origem errada ou arquivo corrompido)")
            })?;
        let state: OriginState = serde_json::from_slice(&plain)
            .map_err(|_| IdbError::unknown("conteúdo decifrado inválido"))?;
        if state.origin != self.origin.as_str() {
            return Err(IdbError::unknown(
                "arquivo pertence a outra origem; recusado",
            ));
        }
        if state.databases.len() > MAX_DATABASES_PER_ORIGIN {
            return Err(IdbError::quota("bancos demais no arquivo"));
        }
        for db in state.databases {
            validate_database(&db)?;
            self.databases.insert(db.name.clone(), db);
        }
        Ok(())
    }

    fn persist(&mut self) -> IdbResult<()> {
        let (Some(path), Some(cipher)) = (self.path.clone(), &self.cipher) else {
            return Ok(());
        };
        let state = OriginState {
            origin: self.origin.as_str().to_string(),
            databases: self.databases.values().cloned().collect(),
        };
        let plain = serde_json::to_vec(&state)
            .map_err(|e| IdbError::unknown(format!("serializar: {e}")))?;
        if plain.len() > MAX_IDB_FILE_BYTES {
            return Err(IdbError::quota(format!(
                "conteúdo acima de {MAX_IDB_FILE_BYTES} bytes"
            )));
        }
        self.write_counter += 1;
        let nonce_bytes = random_nonce(self.write_counter);
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plain.as_slice(),
                    aad: self.origin.as_str().as_bytes(),
                },
            )
            .map_err(|_| IdbError::unknown("cifragem falhou"))?;
        let mut out = Vec::with_capacity(20 + ciphertext.len());
        out.extend_from_slice(b"TGMINII1");
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| IdbError::unknown(format!("criar diretório: {e}")))?;
            }
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &out).map_err(|e| IdbError::unknown(format!("escrever: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path).map_err(|e| IdbError::unknown(format!("renomear: {e}")))?;
        Ok(())
    }

    /// `indexedDB.databases()`.
    pub fn databases(&self) -> Vec<(String, u64)> {
        self.databases
            .values()
            .map(|db| (db.name.clone(), db.version))
            .collect()
    }

    /// `indexedDB.deleteDatabase(name)`. Recusa com transação aberta
    /// no banco (o shim traduz para `blocked` + retry).
    pub fn delete_database(&mut self, name: &str) -> IdbResult<bool> {
        check_name(name, "banco")?;
        if self.open_txs.values().any(|tx| tx.db_name == name) {
            return Err(IdbError::invalid_state(
                "banco com transação aberta (blocked)",
            ));
        }
        let removed = self.databases.remove(name);
        let existed = removed.is_some();
        if existed {
            if let Err(e) = self.persist() {
                if let Some(db) = removed {
                    self.databases.insert(name.to_string(), db);
                }
                return Err(e);
            }
        }
        Ok(existed)
    }

    /// Inicia `indexedDB.open(name, version)`. Se precisa upgrade,
    /// devolve uma transação de upgrade para o chamador aplicar o
    /// schema (`create_object_store` etc.) e depois
    /// [`IndexedDb::commit_tx`]/[`IndexedDb::abort_tx`].
    pub fn begin_open(&mut self, name: &str, version: Option<u64>) -> IdbResult<OpenBegin> {
        check_name(name, "banco")?;
        if let Some(version) = version {
            if version == 0 {
                return Err(IdbError::data("versão deve ser >= 1"));
            }
        }
        let existing = self.databases.get(name);
        let old_version = existing.map(|db| db.version).unwrap_or(0);
        let new_version = version.unwrap_or(if old_version == 0 { 1 } else { old_version });
        if new_version < old_version {
            return Err(IdbError::version(format!(
                "versão pedida {new_version} menor que a atual {old_version}"
            )));
        }
        if new_version == old_version && existing.is_some() {
            let db = existing.ok_or_else(|| IdbError::unknown("banco sumiu"))?;
            return Ok(OpenBegin::Ready {
                version: db.version,
                stores: db.stores.iter().map(store_info).collect(),
            });
        }
        // Upgrade (inclui criação): lock de escrita do banco.
        if self
            .open_txs
            .values()
            .any(|tx| tx.db_name == name && tx.mode == TxMode::ReadWrite)
        {
            return Err(IdbError::invalid_state(
                "upgrade bloqueado por transação aberta (blocked)",
            ));
        }
        if existing.is_none() && self.databases.len() >= MAX_DATABASES_PER_ORIGIN {
            return Err(IdbError::quota("bancos demais nesta origem"));
        }
        let mut working = existing.cloned().unwrap_or(Database {
            name: name.to_string(),
            version: 0,
            stores: Vec::new(),
        });
        working.version = new_version;
        let stores = working.stores.iter().map(store_info).collect();
        let tx = self.alloc_tx(OpenTx {
            db_name: name.to_string(),
            mode: TxMode::ReadWrite,
            scope: Vec::new(),
            working,
            base_version: old_version,
            upgrade: true,
        });
        Ok(OpenBegin::Upgrade {
            tx,
            old_version,
            new_version,
            stores,
        })
    }

    fn alloc_tx(&mut self, tx: OpenTx) -> TxId {
        let id = self.next_tx;
        self.next_tx += 1;
        self.open_txs.insert(id, tx);
        id
    }

    fn upgrade_tx(&mut self, tx: TxId) -> IdbResult<&mut OpenTx> {
        let open = self
            .open_txs
            .get_mut(&tx)
            .ok_or_else(|| IdbError::invalid_state("transação inexistente ou já encerrada"))?;
        if !open.upgrade {
            return Err(IdbError::invalid_state(
                "schema só muda na transação de upgrade",
            ));
        }
        Ok(open)
    }

    pub fn create_object_store(
        &mut self,
        tx: TxId,
        name: &str,
        key_path: KeyPath,
        auto_increment: bool,
    ) -> IdbResult<StoreInfo> {
        check_name(name, "object store")?;
        key_path.validate()?;
        if auto_increment && matches!(key_path, KeyPath::Compound(_)) {
            return Err(IdbError::data(
                "autoIncrement não combina com keyPath composto",
            ));
        }
        let open = self.upgrade_tx(tx)?;
        if open.working.store(name).is_some() {
            return Err(IdbError::constraint(format!(
                "object store já existe: {name}"
            )));
        }
        if open.working.stores.len() >= MAX_STORES_PER_DATABASE {
            return Err(IdbError::quota("object stores demais"));
        }
        let store = ObjectStore::new(name.to_string(), key_path, auto_increment);
        let info = store_info(&store);
        open.working.stores.push(store);
        Ok(info)
    }

    pub fn delete_object_store(&mut self, tx: TxId, name: &str) -> IdbResult<()> {
        let open = self.upgrade_tx(tx)?;
        let before = open.working.stores.len();
        open.working.stores.retain(|s| s.name != name);
        if open.working.stores.len() == before {
            return Err(IdbError::not_found(format!(
                "object store inexistente: {name}"
            )));
        }
        Ok(())
    }

    pub fn create_index(
        &mut self,
        tx: TxId,
        store_name: &str,
        index_name: &str,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> IdbResult<IndexInfo> {
        check_name(index_name, "índice")?;
        key_path.validate()?;
        if matches!(key_path, KeyPath::None) {
            return Err(IdbError::data("índice exige keyPath"));
        }
        if multi_entry && matches!(key_path, KeyPath::Compound(_)) {
            return Err(IdbError::data(
                "multiEntry não combina com keyPath composto",
            ));
        }
        let open = self.upgrade_tx(tx)?;
        let store = open
            .working
            .store_mut(store_name)
            .ok_or_else(|| IdbError::not_found(format!("store inexistente: {store_name}")))?;
        if store.indexes.iter().any(|i| i.name == index_name) {
            return Err(IdbError::constraint(format!(
                "índice já existe: {index_name}"
            )));
        }
        if store.indexes.len() >= MAX_INDEXES_PER_STORE {
            return Err(IdbError::quota("índices demais"));
        }
        // Índice único novo sobre dados existentes que violam = erro,
        // como na spec (upgrade aborta).
        if unique {
            let def = IndexDef {
                name: index_name.to_string(),
                key_path: key_path.clone(),
                unique,
                multi_entry,
            };
            let entries = index_entries(store, &def)?;
            for pair in entries.windows(2) {
                if pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1 {
                    return Err(IdbError::constraint("dados existentes violam índice único"));
                }
            }
        }
        store.indexes.push(IndexDef {
            name: index_name.to_string(),
            key_path: key_path.clone(),
            unique,
            multi_entry,
        });
        Ok(IndexInfo {
            name: index_name.to_string(),
            key_path,
            unique,
            multi_entry,
        })
    }

    pub fn delete_index(&mut self, tx: TxId, store_name: &str, index_name: &str) -> IdbResult<()> {
        let open = self.upgrade_tx(tx)?;
        let store = open
            .working
            .store_mut(store_name)
            .ok_or_else(|| IdbError::not_found(format!("store inexistente: {store_name}")))?;
        let before = store.indexes.len();
        store.indexes.retain(|i| i.name != index_name);
        if store.indexes.len() == before {
            return Err(IdbError::not_found(format!(
                "índice inexistente: {index_name}"
            )));
        }
        Ok(())
    }

    /// Abre transação sobre stores existentes. `readwrite` recusa se
    /// já houver escrita aberta no banco (shim enfileira/`blocked`).
    pub fn begin_tx(&mut self, db_name: &str, stores: &[String], mode: TxMode) -> IdbResult<TxId> {
        let db = self
            .databases
            .get(db_name)
            .ok_or_else(|| IdbError::not_found(format!("banco inexistente: {db_name}")))?;
        if stores.is_empty() {
            return Err(IdbError::data("transação sem object stores"));
        }
        for store in stores {
            if db.store(store).is_none() {
                return Err(IdbError::not_found(format!(
                    "object store inexistente: {store}"
                )));
            }
        }
        if mode == TxMode::ReadWrite
            && self
                .open_txs
                .values()
                .any(|tx| tx.db_name == db_name && tx.mode == TxMode::ReadWrite)
        {
            return Err(IdbError::invalid_state(
                "já há transação de escrita aberta neste banco (blocked)",
            ));
        }
        let working = db.clone();
        let base_version = db.version;
        Ok(self.alloc_tx(OpenTx {
            db_name: db_name.to_string(),
            mode,
            scope: stores.to_vec(),
            working,
            base_version,
            upgrade: false,
        }))
    }

    /// Executa uma operação na cópia de trabalho da transação.
    pub fn tx_op(&mut self, tx: TxId, op: Op) -> IdbResult<OpResult> {
        let open = self
            .open_txs
            .get_mut(&tx)
            .ok_or_else(|| IdbError::invalid_state("transação inexistente ou já encerrada"))?;
        if !open.upgrade && !open.scope.iter().any(|s| s == op.store_name()) {
            return Err(IdbError::not_found(format!(
                "store fora do escopo da transação: {}",
                op.store_name()
            )));
        }
        if op.is_write() && open.mode == TxMode::ReadOnly {
            return Err(IdbError::invalid_state(
                "escrita em transação readonly (ReadOnlyError)",
            ));
        }
        execute_op(&mut open.working, op)
    }

    /// Commit atômico: troca o banco pela cópia e persiste; se a
    /// persistência falhar, restaura o banco anterior e erra.
    pub fn commit_tx(&mut self, tx: TxId) -> IdbResult<()> {
        let open = self
            .open_txs
            .remove(&tx)
            .ok_or_else(|| IdbError::invalid_state("transação inexistente ou já encerrada"))?;
        if open.mode == TxMode::ReadOnly {
            return Ok(());
        }
        // Schema mudou por baixo (outro upgrade commitou)? Aborta.
        if !open.upgrade {
            match self.databases.get(&open.db_name) {
                Some(db) if db.version == open.base_version => {}
                _ => return Err(IdbError::abort("banco mudou de versão durante a transação")),
            }
        }
        let previous = self.databases.insert(open.db_name.clone(), open.working);
        if let Err(e) = self.persist() {
            match previous {
                Some(db) => {
                    self.databases.insert(open.db_name, db);
                }
                None => {
                    self.databases.remove(&open.db_name);
                }
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn abort_tx(&mut self, tx: TxId) -> IdbResult<()> {
        self.open_txs
            .remove(&tx)
            .map(|_| ())
            .ok_or_else(|| IdbError::invalid_state("transação inexistente ou já encerrada"))
    }

    /// Lote atômico de conveniência (host/testes): begin + ops +
    /// commit; qualquer erro aborta o lote inteiro.
    pub fn execute(
        &mut self,
        db_name: &str,
        stores: &[String],
        mode: TxMode,
        ops: Vec<Op>,
    ) -> IdbResult<Vec<OpResult>> {
        let tx = self.begin_tx(db_name, stores, mode)?;
        let mut results = Vec::with_capacity(ops.len());
        for op in ops {
            match self.tx_op(tx, op) {
                Ok(result) => results.push(result),
                Err(e) => {
                    let _ = self.abort_tx(tx);
                    return Err(e);
                }
            }
        }
        self.commit_tx(tx)?;
        Ok(results)
    }

    /// Schema atual de um banco (para montar `IDBDatabase` no shim).
    pub fn schema(&self, db_name: &str) -> Option<(u64, Vec<StoreInfo>)> {
        self.databases
            .get(db_name)
            .map(|db| (db.version, db.stores.iter().map(store_info).collect()))
    }
}

fn validate_database(db: &Database) -> IdbResult<()> {
    check_name(&db.name, "banco")?;
    if db.stores.len() > MAX_STORES_PER_DATABASE {
        return Err(IdbError::quota("stores demais no arquivo"));
    }
    for store in &db.stores {
        check_name(&store.name, "object store")?;
        store.key_path.validate()?;
        if store.records.len() > MAX_RECORDS_PER_STORE
            || store.indexes.len() > MAX_INDEXES_PER_STORE
        {
            return Err(IdbError::quota("store acima dos tetos no arquivo"));
        }
        let keys = store.record_keys()?;
        for pair in keys.windows(2) {
            if pair[0] >= pair[1] {
                return Err(IdbError::unknown(
                    "registros fora de ordem/duplicados no arquivo",
                ));
            }
        }
        for index in &store.indexes {
            index.key_path.validate()?;
        }
    }
    Ok(())
}

fn random_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut nonce).is_ok() {
            return nonce;
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = Sha256::new();
    hasher.update(counter.to_be_bytes());
    hasher.update(now.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    nonce.copy_from_slice(&hasher.finalize()[..12]);
    nonce
}

// ---------------------------------------------------------------------------
// Execução de operações sobre a cópia de trabalho
// ---------------------------------------------------------------------------

fn decode_value(record: &Record) -> IdbResult<StructuredClone> {
    let bytes = base64_decode(&record.value)?;
    StructuredClone::decode(&bytes, &CloneLimits::default())
        .map_err(|e| IdbError::unknown(format!("valor persistido inválido: {e}")))
}

fn encode_value(value: &StructuredClone) -> IdbResult<String> {
    let limits = CloneLimits {
        max_encoded_bytes: MAX_IDB_VALUE_BYTES,
        ..CloneLimits::default()
    };
    let bytes = value
        .encode(&limits)
        .map_err(|e| IdbError::quota(e.to_string()))?;
    Ok(base64_encode(&bytes))
}

/// Chaves de índice de um valor (multiEntry expande array, sem repetir).
fn index_keys_for(def: &IndexDef, value: &StructuredClone) -> Vec<IdbKey> {
    if def.multi_entry {
        if let KeyPath::Single(path) = &def.key_path {
            if let Some(id) = value.path_node_id(&KeyPath::segments(path)) {
                if let Some(CloneNode::Array { items, .. }) = value.node(id) {
                    let mut keys: Vec<IdbKey> = Vec::new();
                    for item in items.iter().flatten() {
                        if let Ok(key) = IdbKey::from_node(value, *item, 0) {
                            if !keys.contains(&key) {
                                keys.push(key);
                            }
                        }
                    }
                    return keys;
                }
            }
        }
    }
    def.key_path.extract(value).into_iter().collect()
}

/// Entradas de índice ordenadas: (chave do índice, chave primária, idx
/// do registro). Derivado por varredura a cada consulta.
fn index_entries(store: &ObjectStore, def: &IndexDef) -> IdbResult<Vec<(IdbKey, IdbKey, usize)>> {
    let primary_keys = store.record_keys()?;
    let mut entries = Vec::new();
    for (i, record) in store.records.iter().enumerate() {
        let value = decode_value(record)?;
        for key in index_keys_for(def, &value) {
            if let Some(primary) = primary_keys.get(i) {
                entries.push((key, primary.clone(), i));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(entries)
}

fn find_index<'a>(store: &'a ObjectStore, name: &str) -> IdbResult<&'a IndexDef> {
    store
        .indexes
        .iter()
        .find(|i| i.name == name)
        .ok_or_else(|| IdbError::not_found(format!("índice inexistente: {name}")))
}

fn limited<T>(mut items: Vec<T>, limit: Option<usize>) -> Vec<T> {
    if let Some(limit) = limit {
        items.truncate(limit);
    }
    items
}

fn execute_op(db: &mut Database, op: Op) -> IdbResult<OpResult> {
    match op {
        Op::Put { store, key, value } => {
            put_record(db, &store, key, value, false).map(OpResult::Key)
        }
        Op::Add { store, key, value } => {
            put_record(db, &store, key, value, true).map(OpResult::Key)
        }
        Op::Get { store, key } => {
            let store = require_store(db, &store)?;
            let keys = store.record_keys()?;
            match store.find(&keys, &key) {
                Ok(i) => Ok(OpResult::Value(Some(decode_value(&store.records[i])?))),
                Err(_) => Ok(OpResult::Value(None)),
            }
        }
        Op::Delete { store, key } => {
            let store = require_store_mut(db, &store)?;
            let keys = store.record_keys()?;
            if let Ok(i) = store.find(&keys, &key) {
                store.records.remove(i);
            }
            Ok(OpResult::Done)
        }
        Op::Clear { store } => {
            require_store_mut(db, &store)?.records.clear();
            Ok(OpResult::Done)
        }
        Op::GetAll {
            store,
            range,
            limit,
        } => {
            let store = require_store(db, &store)?;
            let keys = store.record_keys()?;
            let mut entries = Vec::new();
            for (key, record) in keys.iter().zip(store.records.iter()) {
                if range.includes(key) {
                    entries.push((key.clone(), decode_value(record)?));
                    if limit.is_some_and(|l| entries.len() >= l) {
                        break;
                    }
                }
            }
            Ok(OpResult::Entries(entries))
        }
        Op::GetAllKeys {
            store,
            range,
            limit,
        } => {
            let store = require_store(db, &store)?;
            let keys: Vec<IdbKey> = store
                .record_keys()?
                .into_iter()
                .filter(|k| range.includes(k))
                .collect();
            Ok(OpResult::Keys(limited(keys, limit)))
        }
        Op::Count { store, range } => {
            let store = require_store(db, &store)?;
            let count = store
                .record_keys()?
                .iter()
                .filter(|k| range.includes(k))
                .count();
            Ok(OpResult::Count(count as u64))
        }
        Op::IndexGet { store, index, key } => {
            let store = require_store(db, &store)?;
            let def = find_index(store, &index)?.clone();
            let entries = index_entries(store, &def)?;
            match entries.iter().find(|(k, _, _)| *k == key) {
                Some((_, _, i)) => Ok(OpResult::Value(Some(decode_value(&store.records[*i])?))),
                None => Ok(OpResult::Value(None)),
            }
        }
        Op::IndexGetAll {
            store,
            index,
            range,
            limit,
        } => {
            let store = require_store(db, &store)?;
            let def = find_index(store, &index)?.clone();
            let mut entries = Vec::new();
            for (key, primary, i) in index_entries(store, &def)? {
                if range.includes(&key) {
                    entries.push((primary, decode_value(&store.records[i])?));
                    if limit.is_some_and(|l| entries.len() >= l) {
                        break;
                    }
                }
            }
            Ok(OpResult::Entries(entries))
        }
        Op::IndexGetAllKeys {
            store,
            index,
            range,
            limit,
        } => {
            let store = require_store(db, &store)?;
            let def = find_index(store, &index)?.clone();
            let keys: Vec<IdbKey> = index_entries(store, &def)?
                .into_iter()
                .filter(|(k, _, _)| range.includes(k))
                .map(|(_, primary, _)| primary)
                .collect();
            Ok(OpResult::Keys(limited(keys, limit)))
        }
        Op::IndexCount {
            store,
            index,
            range,
        } => {
            let store = require_store(db, &store)?;
            let def = find_index(store, &index)?.clone();
            let count = index_entries(store, &def)?
                .iter()
                .filter(|(k, _, _)| range.includes(k))
                .count();
            Ok(OpResult::Count(count as u64))
        }
        Op::Cursor {
            store,
            index,
            range,
            direction,
            limit,
        } => {
            let store = require_store(db, &store)?;
            let mut entries: Vec<CursorEntry> = match &index {
                None => {
                    let keys = store.record_keys()?;
                    let mut out = Vec::new();
                    for (key, record) in keys.iter().zip(store.records.iter()) {
                        if range.includes(key) {
                            out.push(CursorEntry {
                                key: key.clone(),
                                primary_key: key.clone(),
                                value: decode_value(record)?,
                            });
                        }
                    }
                    out
                }
                Some(index_name) => {
                    let def = find_index(store, index_name)?.clone();
                    let mut out = Vec::new();
                    for (key, primary, i) in index_entries(store, &def)? {
                        if range.includes(&key) {
                            out.push(CursorEntry {
                                key,
                                primary_key: primary,
                                value: decode_value(&store.records[i])?,
                            });
                        }
                    }
                    out
                }
            };
            if direction.reverse() {
                entries.reverse();
            }
            if direction.unique() {
                let mut seen: Vec<IdbKey> = Vec::new();
                entries.retain(|entry| {
                    if seen.contains(&entry.key) {
                        false
                    } else {
                        seen.push(entry.key.clone());
                        true
                    }
                });
            }
            Ok(OpResult::Cursor(limited(entries, limit)))
        }
    }
}

fn require_store<'a>(db: &'a Database, name: &str) -> IdbResult<&'a ObjectStore> {
    db.store(name)
        .ok_or_else(|| IdbError::not_found(format!("object store inexistente: {name}")))
}

fn require_store_mut<'a>(db: &'a mut Database, name: &str) -> IdbResult<&'a mut ObjectStore> {
    db.store_mut(name)
        .ok_or_else(|| IdbError::not_found(format!("object store inexistente: {name}")))
}

/// Injeta a chave gerada no valor (keyPath simples/aninhado +
/// autoIncrement), criando objetos intermediários se preciso.
fn inject_generated_key(
    value: &mut StructuredClone,
    key_path: &KeyPath,
    key: &IdbKey,
) -> IdbResult<()> {
    let KeyPath::Single(path) = key_path else {
        return Ok(());
    };
    let segments: Vec<String> = path.split('.').map(str::to_string).collect();
    let key_node = match key {
        IdbKey::Number(n) => CloneNode::Number(*n),
        _ => return Ok(()),
    };
    // Garante que a raiz é objeto.
    if !matches!(value.root_node(), CloneNode::Object(_)) {
        return Err(IdbError::data(
            "valor com keyPath precisa ser objeto para autoIncrement",
        ));
    }
    let mut current = value.root();
    for (i, segment) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        let next = {
            let Some(CloneNode::Object(props)) = value.node_mut(current) else {
                return Err(IdbError::data("caminho do keyPath não é objeto"));
            };
            props.iter().find(|(k, _)| k == segment).map(|(_, v)| *v)
        };
        if last {
            let key_id = value.push_node(key_node);
            if let Some(CloneNode::Object(props)) = value.node_mut(current) {
                if let Some(slot) = props.iter_mut().find(|(k, _)| k == segment) {
                    slot.1 = key_id;
                } else {
                    props.push((segment.clone(), key_id));
                }
            }
            return Ok(());
        }
        match next {
            Some(id) if matches!(value.node(id), Some(CloneNode::Object(_))) => {
                current = id;
            }
            _ => {
                let child = value.push_node(CloneNode::Object(Vec::new()));
                if let Some(CloneNode::Object(props)) = value.node_mut(current) {
                    if let Some(slot) = props.iter_mut().find(|(k, _)| k == segment) {
                        slot.1 = child;
                    } else {
                        props.push((segment.clone(), child));
                    }
                }
                current = child;
            }
        }
    }
    Ok(())
}

fn put_record(
    db: &mut Database,
    store_name: &str,
    explicit_key: Option<IdbKey>,
    mut value: StructuredClone,
    add_only: bool,
) -> IdbResult<IdbKey> {
    let store = require_store_mut(db, store_name)?;
    // Resolve a chave: explícita (só out-of-line), keyPath, ou gerada.
    let key = match (&store.key_path, explicit_key) {
        (KeyPath::None, Some(key)) => key,
        (KeyPath::None, None) => {
            if store.auto_increment {
                let key = IdbKey::Number(store.next_key as f64);
                store.next_key += 1;
                key
            } else {
                return Err(IdbError::data("store sem keyPath exige chave explícita"));
            }
        }
        (_, Some(_)) => {
            return Err(IdbError::data(
                "store com keyPath não aceita chave explícita",
            ))
        }
        (key_path, None) => match key_path.extract(&value) {
            Some(key) => key,
            None => {
                if store.auto_increment {
                    let key = IdbKey::Number(store.next_key as f64);
                    store.next_key += 1;
                    inject_generated_key(&mut value, key_path, &key)?;
                    key
                } else {
                    return Err(IdbError::data("valor sem chave no keyPath do store"));
                }
            }
        },
    };
    key.validate(0)?;
    // autoIncrement acompanha chaves numéricas maiores (spec).
    if store.auto_increment {
        if let IdbKey::Number(n) = key {
            if n >= store.next_key as f64 && n < (u64::MAX as f64) {
                store.next_key = (n.floor() as u64).saturating_add(1);
            }
        }
    }
    let keys = store.record_keys()?;
    let position = store.find(&keys, &key);
    if add_only && position.is_ok() {
        return Err(IdbError::constraint("chave já existe (add)"));
    }
    if position.is_err() && store.records.len() >= MAX_RECORDS_PER_STORE {
        return Err(IdbError::quota("registros demais no store"));
    }
    // Índices únicos: nenhum outro registro pode ter a mesma chave.
    for def in store.indexes.clone() {
        if !def.unique {
            continue;
        }
        let new_keys = index_keys_for(&def, &value);
        if new_keys.is_empty() {
            continue;
        }
        for (index_key, primary, _) in index_entries(store, &def)? {
            if primary != key && new_keys.contains(&index_key) {
                return Err(IdbError::constraint(format!(
                    "índice único violado: {}",
                    def.name
                )));
            }
        }
    }
    let record = Record {
        key: key.to_json(),
        value: encode_value(&value)?,
    };
    match position {
        Ok(i) => store.records[i] = record,
        Err(i) => store.records.insert(i, record),
    }
    Ok(key)
}

// ---------------------------------------------------------------------------
// Ponte nativa + shim JS
// ---------------------------------------------------------------------------

struct IdbCapture(SharedIndexedDb);

impl boa_engine::Finalize for IdbCapture {}

// SAFETY: só guarda Arc<Mutex<..>> com dados Rust; nenhum objeto GC.
unsafe impl boa_engine::Trace for IdbCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

fn store_info_json(info: &StoreInfo) -> serde_json::Value {
    serde_json::json!({
        "name": info.name,
        "keyPath": info.key_path.to_json(),
        "autoIncrement": info.auto_increment,
        "indexes": info.indexes.iter().map(|i| serde_json::json!({
            "name": i.name,
            "keyPath": i.key_path.to_json(),
            "unique": i.unique,
            "multiEntry": i.multi_entry,
        })).collect::<Vec<_>>(),
    })
}

fn response_object(
    ctx: &mut Context,
    ok: bool,
    json: serde_json::Value,
    value: Option<JsValue>,
    values: Option<Vec<JsValue>>,
    error: Option<&IdbError>,
) -> JsValue {
    let obj = JsObject::with_object_proto(ctx.intrinsics());
    let values = values
        .map(|items| JsValue::from(boa_engine::object::builtins::JsArray::from_iter(items, ctx)));
    let mut set = |key: &str, v: JsValue| {
        let _ = obj.create_data_property_or_throw(JsString::from(key), v, ctx);
    };
    set("ok", JsValue::from(ok));
    set(
        "json",
        JsValue::from(JsString::from(json.to_string().as_str())),
    );
    set("value", value.unwrap_or_else(JsValue::undefined));
    set("values", values.unwrap_or_else(JsValue::undefined));
    if let Some(error) = error {
        set("errorName", JsValue::from(JsString::from(error.name)));
        set(
            "errorMessage",
            JsValue::from(JsString::from(error.message.as_str())),
        );
    }
    JsValue::from(obj)
}

fn req_str<'a>(req: &'a serde_json::Value, field: &str) -> IdbResult<&'a str> {
    req.get(field)
        .and_then(|v| v.as_str())
        .ok_or_else(|| IdbError::data(format!("campo ausente: {field}")))
}

fn req_u64(req: &serde_json::Value, field: &str) -> IdbResult<u64> {
    req.get(field)
        .and_then(|v| v.as_u64())
        .ok_or_else(|| IdbError::data(format!("campo ausente: {field}")))
}

fn req_bool(req: &serde_json::Value, field: &str) -> bool {
    req.get(field).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Executa um pedido do shim. Nunca lança por erro de domínio: devolve
/// `{ok:false, errorName, errorMessage}` e o shim vira request error.
fn handle_idb_request(
    shared: &SharedIndexedDb,
    ctx: &mut Context,
    req: &serde_json::Value,
    value_arg: &JsValue,
    key_arg: &JsValue,
) -> JsValue {
    match handle_idb_inner(shared, ctx, req, value_arg, key_arg) {
        Ok((json, value, values)) => response_object(ctx, true, json, value, values, None),
        Err(error) => response_object(ctx, false, serde_json::json!({}), None, None, Some(&error)),
    }
}

type IdbResponse = (serde_json::Value, Option<JsValue>, Option<Vec<JsValue>>);

fn handle_idb_inner(
    shared: &SharedIndexedDb,
    ctx: &mut Context,
    req: &serde_json::Value,
    value_arg: &JsValue,
    key_arg: &JsValue,
) -> IdbResult<IdbResponse> {
    let op = req_str(req, "op")?;
    let mut db = shared
        .lock()
        .map_err(|_| IdbError::unknown("lock do IndexedDB envenenado"))?;
    let empty = serde_json::json!({});
    Ok(match op {
        "databases" => (
            serde_json::json!({
                "databases": db.databases().iter()
                    .map(|(name, version)| serde_json::json!({"name": name, "version": version}))
                    .collect::<Vec<_>>()
            }),
            None,
            None,
        ),
        "deleteDatabase" => {
            db.delete_database(req_str(req, "name")?)?;
            (empty, None, None)
        }
        "open" => {
            let version = req.get("version").and_then(|v| v.as_u64());
            match db.begin_open(req_str(req, "name")?, version)? {
                OpenBegin::Ready { version, stores } => (
                    serde_json::json!({
                        "status": "ready", "version": version,
                        "stores": stores.iter().map(store_info_json).collect::<Vec<_>>(),
                    }),
                    None,
                    None,
                ),
                OpenBegin::Upgrade {
                    tx,
                    old_version,
                    new_version,
                    stores,
                } => (
                    serde_json::json!({
                        "status": "upgrade", "tx": tx,
                        "oldVersion": old_version, "newVersion": new_version,
                        "stores": stores.iter().map(store_info_json).collect::<Vec<_>>(),
                    }),
                    None,
                    None,
                ),
            }
        }
        "createStore" => {
            let info = db.create_object_store(
                req_u64(req, "tx")?,
                req_str(req, "name")?,
                KeyPath::from_json(req.get("keyPath").unwrap_or(&serde_json::Value::Null))?,
                req_bool(req, "autoIncrement"),
            )?;
            (
                serde_json::json!({"store": store_info_json(&info)}),
                None,
                None,
            )
        }
        "deleteStore" => {
            db.delete_object_store(req_u64(req, "tx")?, req_str(req, "name")?)?;
            (empty, None, None)
        }
        "createIndex" => {
            let info = db.create_index(
                req_u64(req, "tx")?,
                req_str(req, "store")?,
                req_str(req, "name")?,
                KeyPath::from_json(req.get("keyPath").unwrap_or(&serde_json::Value::Null))?,
                req_bool(req, "unique"),
                req_bool(req, "multiEntry"),
            )?;
            (
                serde_json::json!({"index": {
                    "name": info.name, "keyPath": info.key_path.to_json(),
                    "unique": info.unique, "multiEntry": info.multi_entry,
                }}),
                None,
                None,
            )
        }
        "deleteIndex" => {
            db.delete_index(
                req_u64(req, "tx")?,
                req_str(req, "store")?,
                req_str(req, "name")?,
            )?;
            (empty, None, None)
        }
        "begin" => {
            let stores: Vec<String> = req
                .get("stores")
                .and_then(|v| v.as_array())
                .ok_or_else(|| IdbError::data("stores ausente"))?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let mode = if req_str(req, "mode")? == "readwrite" {
                TxMode::ReadWrite
            } else {
                TxMode::ReadOnly
            };
            let tx = db.begin_tx(req_str(req, "db")?, &stores, mode)?;
            (serde_json::json!({"tx": tx}), None, None)
        }
        "commit" => {
            db.commit_tx(req_u64(req, "tx")?)?;
            (empty, None, None)
        }
        "abort" => {
            db.abort_tx(req_u64(req, "tx")?)?;
            (empty, None, None)
        }
        "tx" => {
            let tx = req_u64(req, "tx")?;
            let action = req_str(req, "action")?;
            let store = req_str(req, "store")?.to_string();
            let range = KeyRange::from_json(req.get("range").unwrap_or(&serde_json::Value::Null))?;
            let limit = req
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let explicit_key = if req_bool(req, "hasKey") {
                Some(IdbKey::from_js(ctx, key_arg)?)
            } else {
                None
            };
            let operation = match action {
                "put" | "add" => {
                    let value = StructuredClone::from_js(ctx, value_arg, &CloneLimits::default())
                        .map_err(|e| IdbError::data(e.to_string()))?;
                    if action == "put" {
                        Op::Put {
                            store,
                            key: explicit_key,
                            value,
                        }
                    } else {
                        Op::Add {
                            store,
                            key: explicit_key,
                            value,
                        }
                    }
                }
                "get" => Op::Get {
                    store,
                    key: explicit_key.ok_or_else(|| IdbError::data("get sem chave"))?,
                },
                "delete" => Op::Delete {
                    store,
                    key: explicit_key.ok_or_else(|| IdbError::data("delete sem chave"))?,
                },
                "clear" => Op::Clear { store },
                "getAll" => Op::GetAll {
                    store,
                    range,
                    limit,
                },
                "getAllKeys" => Op::GetAllKeys {
                    store,
                    range,
                    limit,
                },
                "count" => Op::Count { store, range },
                "indexGet" => Op::IndexGet {
                    store,
                    index: req_str(req, "index")?.to_string(),
                    key: explicit_key.ok_or_else(|| IdbError::data("index get sem chave"))?,
                },
                "indexGetAll" => Op::IndexGetAll {
                    store,
                    index: req_str(req, "index")?.to_string(),
                    range,
                    limit,
                },
                "indexGetAllKeys" => Op::IndexGetAllKeys {
                    store,
                    index: req_str(req, "index")?.to_string(),
                    range,
                    limit,
                },
                "indexCount" => Op::IndexCount {
                    store,
                    index: req_str(req, "index")?.to_string(),
                    range,
                },
                "cursor" => Op::Cursor {
                    store,
                    index: req
                        .get("index")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    range,
                    direction: CursorDirection::parse(
                        req.get("direction")
                            .and_then(|v| v.as_str())
                            .unwrap_or("next"),
                    )?,
                    limit,
                },
                _ => return Err(IdbError::data(format!("ação desconhecida: {action}"))),
            };
            let result = db.tx_op(tx, operation)?;
            // Solta o lock antes de reconstruir valores JS (getters da
            // página não rodam aqui, mas o lock não precisa segurar).
            drop(db);
            return op_result_response(ctx, result);
        }
        _ => return Err(IdbError::data(format!("op desconhecida: {op}"))),
    })
}

fn op_result_response(ctx: &mut Context, result: OpResult) -> IdbResult<IdbResponse> {
    Ok(match result {
        OpResult::Key(key) => (serde_json::json!({"key": key.to_json()}), None, None),
        OpResult::Value(Some(value)) => {
            let js = value
                .to_js(ctx)
                .map_err(|e| IdbError::unknown(e.to_string()))?;
            (serde_json::json!({"found": true}), Some(js), None)
        }
        OpResult::Value(None) => (serde_json::json!({"found": false}), None, None),
        OpResult::Entries(entries) => {
            let mut keys = Vec::with_capacity(entries.len());
            let mut values = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                keys.push(key.to_json());
                values.push(
                    value
                        .to_js(ctx)
                        .map_err(|e| IdbError::unknown(e.to_string()))?,
                );
            }
            (serde_json::json!({"keys": keys}), None, Some(values))
        }
        OpResult::Keys(keys) => (
            serde_json::json!({"keys": keys.iter().map(IdbKey::to_json).collect::<Vec<_>>()}),
            None,
            None,
        ),
        OpResult::Count(count) => (serde_json::json!({"count": count}), None, None),
        OpResult::Cursor(entries) => {
            let mut meta = Vec::with_capacity(entries.len());
            let mut values = Vec::with_capacity(entries.len());
            for entry in entries {
                meta.push(serde_json::json!({
                    "key": entry.key.to_json(),
                    "primaryKey": entry.primary_key.to_json(),
                }));
                values.push(
                    entry
                        .value
                        .to_js(ctx)
                        .map_err(|e| IdbError::unknown(e.to_string()))?,
                );
            }
            (serde_json::json!({"entries": meta}), None, Some(values))
        }
        OpResult::Done => (serde_json::json!({}), None, None),
    })
}

/// Registra `__tg_idb` + shim `indexedDB`/`IDBKeyRange` num contexto
/// (página ou Worker; mesmo [`SharedIndexedDb`] = mesmo banco). O
/// shim também instala `Blob`/`File` byte-exatos e expõe
/// `__tg_idb_blob_hooks` (prepare/restore) p/ o structured clone.
pub fn install_indexed_db(ctx: &mut Context, shared: SharedIndexedDb) -> IdbResult<()> {
    use boa_engine::{JsNativeError, NativeFunction};
    let native = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &IdbCapture, ctx| {
            let raw = args
                .first()
                .and_then(|v| match v {
                    JsValue::String(s) => Some(s.to_std_string_lossy()),
                    _ => None,
                })
                .ok_or_else(|| JsNativeError::typ().with_message("__tg_idb espera JSON string"))?;
            let req: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|_| JsNativeError::typ().with_message("__tg_idb: JSON inválido"))?;
            let value = args.get(1).cloned().unwrap_or_else(JsValue::undefined);
            let key = args.get(2).cloned().unwrap_or_else(JsValue::undefined);
            Ok(handle_idb_request(&capture.0, ctx, &req, &value, &key))
        },
        IdbCapture(shared),
    );
    ctx.register_global_builtin_callable(js_string!("__tg_idb"), 3, native)
        .map_err(|e| IdbError::unknown(e.to_string()))?;
    ctx.eval(Source::from_bytes(INDEXEDDB_SHIM_JS.as_bytes()))
        .map_err(|e| IdbError::unknown(e.to_string()))?;
    Ok(())
}

/// Shim JS do IndexedDB (+ Blob/File e marker structured-clone).
/// Fala com a função nativa `__tg_idb(json,
/// value, key)` (capturada e apagada do global). Requests executam na
/// cópia de trabalho Rust e o sucesso/erro é entregue em microtask;
/// a transação commita quando não há request pendente (auto-commit da
/// spec), aborta em erro não-prevenido. Transação de escrita
/// bloqueada por outra é enfileirada com retry (`blocked`).
pub const INDEXEDDB_SHIM_JS: &str = r#"
(function () {
  var native = globalThis.__tg_idb;
  delete globalThis.__tg_idb;
  function call(req, value, key) {
    var res = native(JSON.stringify(req), value, key);
    res.parsed = JSON.parse(res.json || "{}");
    return res;
  }
  function micro(fn) {
    if (typeof queueMicrotask === "function") queueMicrotask(fn);
    else Promise.resolve().then(fn);
  }
  function domError(name, message) {
    var e = new Error(message || name);
    e.name = name || "UnknownError";
    return e;
  }


  // --- Blob/File byte-exatos + marker structured-clone ---------------
  // O Blob do dom_extra guarda só _text (parte binária vira lixo);
  // este guarda _bytes e mantém _text de compatibilidade (UTF-8
  // decodificado quando válido, senão latin1) p/ fetch/Worker atuais.
  function utf8Encode(text) {
    var out = [];
    for (var i = 0; i < text.length; i++) {
      var cp = text.codePointAt(i);
      if (cp > 0xffff) i++;
      if (cp < 0x80) out.push(cp);
      else if (cp < 0x800) out.push(0xc0 | (cp >> 6), 0x80 | (cp & 63));
      else if (cp < 0x10000) {
        out.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63));
      } else {
        out.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 63),
          0x80 | ((cp >> 6) & 63), 0x80 | (cp & 63));
      }
    }
    return new Uint8Array(out);
  }
  function utf8Decode(bytes) {
    if (typeof TextDecoder === "function") {
      return new TextDecoder("utf-8").decode(bytes);
    }
    var bin = "";
    for (var i = 0; i < bytes.length; i += 8192) {
      bin += String.fromCharCode.apply(null,
        Array.prototype.slice.call(bytes.subarray(i, i + 8192)));
    }
    try { return decodeURIComponent(escape(bin)); }
    catch (e) { return bin; }
  }
  function compatText(bytes) {
    // _text p/ consumidores legados: texto real se UTF-8 válido.
    if (typeof TextDecoder === "function") {
      try {
        return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      } catch (e) { /* binário: latin1 abaixo */ }
    }
    var out = "";
    for (var i = 0; i < bytes.length; i += 8192) {
      out += String.fromCharCode.apply(null,
        Array.prototype.slice.call(bytes.subarray(i, i + 8192)));
    }
    return out;
  }
  function blobBytesOf(value) {
    if (!value || typeof value !== "object") return null;
    if (value._bytes instanceof Uint8Array) return value._bytes;
    var ctor = value.constructor;
    var name = ctor && ctor.name;
    if ((name === "Blob" || name === "File") &&
        typeof value._text === "string") {
      return utf8Encode(value._text);
    }
    return null;
  }
  function isBlobLike(value) {
    if (!value || typeof value !== "object") return false;
    if (value instanceof TgBlob) return true;
    var ctor = value.constructor;
    return !!ctor && (ctor.name === "Blob" || ctor.name === "File") &&
      blobBytesOf(value) !== null;
  }
  function partBytes(part) {
    if (typeof part === "string") return utf8Encode(part);
    if (part instanceof ArrayBuffer) return new Uint8Array(part);
    if (ArrayBuffer.isView(part)) {
      return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    }
    if (isBlobLike(part)) return blobBytesOf(part);
    return utf8Encode(String(part));
  }
  function TgBlob(parts, options) {
    var chunks = [];
    var total = 0;
    if (parts) {
      for (var i = 0; i < parts.length; i++) {
        var chunk = partBytes(parts[i]);
        chunks.push(chunk);
        total += chunk.length;
      }
    }
    var bytes = new Uint8Array(total);
    var offset = 0;
    chunks.forEach(function (chunk) {
      bytes.set(chunk, offset);
      offset += chunk.length;
    });
    this._bytes = bytes;
    this.size = total;
    this.type = options && options.type
      ? String(options.type).toLowerCase() : "";
    this._text = compatText(bytes);
  }
  TgBlob.prototype.__tgBlob = true;
  TgBlob.prototype.slice = function (start, end, contentType) {
    var size = this.size;
    var from = start === undefined ? 0
      : (start < 0 ? Math.max(size + start, 0) : Math.min(start, size));
    var to = end === undefined ? size
      : (end < 0 ? Math.max(size + end, 0) : Math.min(end, size));
    if (to < from) to = from;
    return new TgBlob([this._bytes.subarray(from, to)],
      { type: contentType || "" });
  };
  TgBlob.prototype.text = function () {
    return Promise.resolve(utf8Decode(this._bytes));
  };
  TgBlob.prototype.arrayBuffer = function () {
    return Promise.resolve(this._bytes.slice().buffer);
  };
  TgBlob.prototype.stream = function () {
    if (typeof ReadableStream !== "function") {
      throw domError("NotSupportedError", "ReadableStream indisponível");
    }
    var bytes = this._bytes;
    return new ReadableStream({
      start: function (controller) {
        controller.enqueue(bytes.slice());
        controller.close();
      }
    });
  };
  function TgFile(parts, name, options) {
    TgBlob.call(this, parts, options);
    this.name = String(name);
    this.lastModified = options && typeof options.lastModified === "number"
      ? options.lastModified : Date.now();
    this.webkitRelativePath = "";
  }
  TgFile.prototype = Object.create(TgBlob.prototype);
  TgFile.prototype.constructor = TgFile;
  // Intercepta a atribuição ao global: dom_extra/worker definem o
  // Blob deles depois do install do IDB; o getter devolve o nosso
  // (byte-exato) e o estrangeiro fica guardado p/ prepare().
  var foreignBlob = null;
  var foreignFile = null;
  function installBlobFile() {
    try {
      Object.defineProperty(globalThis, "Blob", {
        configurable: true, enumerable: true,
        get: function () { return TgBlob; },
        set: function (v) { foreignBlob = v; }
      });
      Object.defineProperty(globalThis, "File", {
        configurable: true, enumerable: true,
        get: function () { return TgFile; },
        set: function (v) { foreignFile = v; }
      });
    } catch (e) {
      globalThis.Blob = TgBlob;
      globalThis.File = TgFile;
    }
  }
  installBlobFile();

  var BLOB_MARKER = "__tg_idb_blob_v1";
  function blobToMarker(value) {
    var bytes = blobBytesOf(value) || new Uint8Array(0);
    var isFile = value instanceof TgFile ||
      (value.constructor && value.constructor.name === "File") ||
      typeof value.name === "string" && typeof value.lastModified === "number";
    return { __tg_idb_blob_v1: {
      type: typeof value.type === "string" ? value.type : "",
      name: isFile ? String(value.name || "") : null,
      lastModified: isFile && typeof value.lastModified === "number"
        ? value.lastModified : null,
      bytes: bytes.slice().buffer
    } };
  }
  function markerToBlob(value) {
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return null;
    }
    var keys = Object.keys(value);
    if (keys.length !== 1 || keys[0] !== BLOB_MARKER) return null;
    var inner = value[BLOB_MARKER];
    if (!inner || typeof inner !== "object") return null;
    var bytes = null;
    if (inner.bytes instanceof ArrayBuffer) bytes = new Uint8Array(inner.bytes);
    else if (ArrayBuffer.isView(inner.bytes)) {
      bytes = new Uint8Array(inner.bytes.buffer, inner.bytes.byteOffset,
        inner.bytes.byteLength);
    }
    if (!bytes || typeof inner.type !== "string") return null;
    if (inner.name === null || inner.name === undefined) {
      return new TgBlob([bytes], { type: inner.type });
    }
    if (typeof inner.name !== "string") return null;
    return new TgFile([bytes], inner.name, {
      type: inner.type,
      lastModified: typeof inner.lastModified === "number"
        ? inner.lastModified : 0
    });
  }
  function isLeafObject(value) {
    return value instanceof Date || value instanceof RegExp ||
      value instanceof ArrayBuffer || ArrayBuffer.isView(value) ||
      value instanceof Error || value instanceof Boolean ||
      value instanceof Number || value instanceof String ||
      (typeof Promise === "function" && value instanceof Promise) ||
      (typeof WeakMap === "function" && value instanceof WeakMap) ||
      (typeof WeakSet === "function" && value instanceof WeakSet);
  }
  // prepare: Blob/File -> marker (cópia profunda do resto, ciclos e
  // identidade preservados; folhas clonáveis e não-clonáveis passam
  // intactas p/ o codec Rust aceitar/recusar como na spec).
  function prepareValue(value, memo) {
    if (!value || typeof value !== "object") return value;
    if (memo.has(value)) return memo.get(value);
    if (isBlobLike(value)) {
      var marker = blobToMarker(value);
      memo.set(value, marker);
      return marker;
    }
    if (isLeafObject(value)) return value;
    var out;
    var i;
    if (Array.isArray(value)) {
      out = [];
      memo.set(value, out);
      out.length = value.length;
      for (i = 0; i < value.length; i++) {
        if (i in value) out[i] = prepareValue(value[i], memo);
      }
      Object.keys(value).forEach(function (key) {
        if (!/^(0|[1-9]\d*)$/.test(key)) {
          out[key] = prepareValue(value[key], memo);
        }
      });
      return out;
    }
    if (typeof Map === "function" && value instanceof Map) {
      out = new Map();
      memo.set(value, out);
      value.forEach(function (v, k) {
        out.set(prepareValue(k, memo), prepareValue(v, memo));
      });
      return out;
    }
    if (typeof Set === "function" && value instanceof Set) {
      out = new Set();
      memo.set(value, out);
      value.forEach(function (v) { out.add(prepareValue(v, memo)); });
      return out;
    }
    out = {};
    memo.set(value, out);
    Object.keys(value).forEach(function (key) {
      var prepared = prepareValue(value[key], memo);
      if (key === "__proto__") {
        Object.defineProperty(out, key, {
          value: prepared, enumerable: true, writable: true,
          configurable: true
        });
      } else {
        out[key] = prepared;
      }
    });
    return out;
  }
  function restoreValue(value, memo) {
    if (!value || typeof value !== "object") return value;
    if (memo.has(value)) return memo.get(value);
    var blob = markerToBlob(value);
    if (blob) {
      memo.set(value, blob);
      return blob;
    }
    if (isLeafObject(value)) return value;
    var out;
    var i;
    if (Array.isArray(value)) {
      out = [];
      memo.set(value, out);
      out.length = value.length;
      for (i = 0; i < value.length; i++) {
        if (i in value) out[i] = restoreValue(value[i], memo);
      }
      Object.keys(value).forEach(function (key) {
        if (!/^(0|[1-9]\d*)$/.test(key)) {
          out[key] = restoreValue(value[key], memo);
        }
      });
      return out;
    }
    if (typeof Map === "function" && value instanceof Map) {
      out = new Map();
      memo.set(value, out);
      value.forEach(function (v, k) {
        out.set(restoreValue(k, memo), restoreValue(v, memo));
      });
      return out;
    }
    if (typeof Set === "function" && value instanceof Set) {
      out = new Set();
      memo.set(value, out);
      value.forEach(function (v) { out.add(restoreValue(v, memo)); });
      return out;
    }
    out = {};
    memo.set(value, out);
    Object.keys(value).forEach(function (key) {
      var restored = restoreValue(value[key], memo);
      if (key === "__proto__") {
        Object.defineProperty(out, key, {
          value: restored, enumerable: true, writable: true,
          configurable: true
        });
      } else {
        out[key] = restored;
      }
    });
    return out;
  }
  function prepare(value) { return prepareValue(value, new WeakMap()); }
  function restore(value) { return restoreValue(value, new WeakMap()); }
  // Hook p/ structured_clone/postMessage adotarem o mesmo marker.
  globalThis.__tg_idb_blob_hooks = {
    prepare: prepare, restore: restore, Blob: TgBlob, File: TgFile,
    markerKey: BLOB_MARKER
  };

  var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  function bytesToBase64(bytes) {
    var out = "";
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i], b = bytes[i + 1] || 0, c = bytes[i + 2] || 0;
      out += B64[a >> 2] + B64[((a & 3) << 4) | (b >> 4)];
      out += i + 1 < bytes.length ? B64[((b & 15) << 2) | (c >> 6)] : "=";
      out += i + 2 < bytes.length ? B64[c & 63] : "=";
    }
    return out;
  }
  function base64ToBytes(text) {
    var clean = text.replace(/=+$/, "");
    var bytes = new Uint8Array(Math.floor(clean.length * 3 / 4));
    var acc = 0, bits = 0, pos = 0;
    for (var i = 0; i < clean.length; i++) {
      acc = (acc << 6) | B64.indexOf(clean[i]); bits += 6;
      if (bits >= 8) { bits -= 8; bytes[pos++] = (acc >> bits) & 255; }
    }
    return bytes;
  }
  // --- chaves JS <-> JSON etiquetado (espelha IdbKey) ---
  function keyToJson(key) {
    if (typeof key === "number") {
      if (Number.isNaN(key)) throw domError("DataError", "NaN não é chave");
      var buf = new DataView(new ArrayBuffer(8));
      buf.setFloat64(0, key === 0 ? 0 : key);
      var bits = buf.getBigUint64(0);
      return { t: "n", v: bits.toString() };
    }
    if (key instanceof Date) {
      var buf2 = new DataView(new ArrayBuffer(8));
      buf2.setFloat64(0, key.getTime());
      return { t: "d", v: buf2.getBigUint64(0).toString() };
    }
    if (typeof key === "string") return { t: "s", v: key };
    if (key instanceof ArrayBuffer || ArrayBuffer.isView(key)) {
      var bytes = key instanceof ArrayBuffer ? new Uint8Array(key)
        : new Uint8Array(key.buffer, key.byteOffset, key.byteLength);
      return { t: "b", v: bytesToBase64(bytes) };
    }
    if (Array.isArray(key)) return { t: "a", v: key.map(keyToJson) };
    throw domError("DataError", "valor não é chave IndexedDB válida");
  }
  function keyFromJson(json) {
    if (!json) return undefined;
    if (json.t === "n" || json.t === "d") {
      var buf = new DataView(new ArrayBuffer(8));
      buf.setBigUint64(0, BigInt(json.v));
      var n = buf.getFloat64(0);
      return json.t === "n" ? n : new Date(n);
    }
    if (json.t === "s") return json.v;
    if (json.t === "b") {
      return base64ToBytes(json.v).buffer;
    }
    if (json.t === "a") return json.v.map(keyFromJson);
    return undefined;
  }
  function rangeToJson(range) {
    if (range === undefined || range === null) return null;
    if (range && range.__isKeyRange) {
      return {
        lower: range.lower === undefined ? null : keyToJson(range.lower),
        lowerOpen: !!range.lowerOpen,
        upper: range.upper === undefined ? null : keyToJson(range.upper),
        upperOpen: !!range.upperOpen
      };
    }
    return keyToJson(range);
  }
  function KeyRange(lower, upper, lowerOpen, upperOpen) {
    this.__isKeyRange = true;
    this.lower = lower; this.upper = upper;
    this.lowerOpen = !!lowerOpen; this.upperOpen = !!upperOpen;
  }
  KeyRange.only = function (v) { return new KeyRange(v, v, false, false); };
  KeyRange.lowerBound = function (v, open) { return new KeyRange(v, undefined, open, false); };
  KeyRange.upperBound = function (v, open) { return new KeyRange(undefined, v, false, open); };
  KeyRange.bound = function (l, u, lo, uo) { return new KeyRange(l, u, lo, uo); };
  KeyRange.prototype.includes = function (key) {
    // Comparação simples p/ number/string/date (ordem completa é do Rust).
    function cmp(a, b) { return a < b ? -1 : (a > b ? 1 : 0); }
    if (this.lower !== undefined) {
      var c = cmp(key, this.lower);
      if (c < 0 || (this.lowerOpen && c === 0)) return false;
    }
    if (this.upper !== undefined) {
      var c2 = cmp(key, this.upper);
      if (c2 > 0 || (this.upperOpen && c2 === 0)) return false;
    }
    return true;
  };
  globalThis.IDBKeyRange = KeyRange;

  function nameList(names) {
    var list = names.slice();
    list.contains = function (n) { return names.indexOf(n) >= 0; };
    list.item = function (i) { return names[i] || null; };
    return list;
  }
  function makeRequest(tx) {
    var req = {
      result: undefined, error: null, source: null, transaction: tx || null,
      readyState: "pending", onsuccess: null, onerror: null, _listeners: {},
      addEventListener: function (t, fn) { (this._listeners[t] = this._listeners[t] || []).push(fn); },
      removeEventListener: function (t, fn) {
        this._listeners[t] = (this._listeners[t] || []).filter(function (f) { return f !== fn; });
      }
    };
    req._fire = function (type) {
      var event = { type: type, target: req, currentTarget: req,
        preventDefault: function () { event.defaultPrevented = true; },
        defaultPrevented: false };
      var handler = type === "success" ? req.onsuccess : req.onerror;
      if (handler) handler.call(req, event);
      (req._listeners[type] || []).slice().forEach(function (fn) { fn.call(req, event); });
      return event;
    };
    return req;
  }
  function succeed(req, result) {
    req.result = result; req.readyState = "done";
    micro(function () { req._fire("success"); });
  }
  function fail(req, error) {
    req.error = error; req.readyState = "done";
    micro(function () {
      var event = req._fire("error");
      if (req.transaction && !event.defaultPrevented) req.transaction._abortFromError(error);
    });
  }

  function Transaction(db, storeNames, mode) {
    this.db = db; this.mode = mode; this.error = null;
    this.objectStoreNames = nameList(storeNames);
    this.oncomplete = null; this.onerror = null; this.onabort = null;
    this._storeNames = storeNames; this._pending = 0; this._txId = null;
    this._finished = false; this._queued = []; this._listeners = {};
    var self = this;
    this._begin = function (attempt) {
      if (self._finished) return;
      var res = call({ op: "begin", db: db.name, stores: storeNames, mode: mode });
      if (res.ok) {
        self._txId = res.parsed.tx;
        var queued = self._queued; self._queued = [];
        queued.forEach(function (fn) { fn(); });
        self._maybeCommit();
      } else if (attempt < 1000 && typeof setTimeout === "function") {
        setTimeout(function () { self._begin(attempt + 1); }, 10);
      } else {
        self.error = domError(res.errorName, res.errorMessage);
        self._finished = true;
        var queued2 = self._queued; self._queued = [];
        queued2.forEach(function (fn) { fn(); });
        micro(function () { if (self.onerror) self.onerror({ type: "error", target: self }); });
      }
    };
    micro(function () { self._begin(0); });
  }
  Transaction.prototype.addEventListener = function (t, fn) {
    (this._listeners[t] = this._listeners[t] || []).push(fn);
  };
  Transaction.prototype._fireTx = function (type) {
    var handler = type === "complete" ? this.oncomplete
      : type === "error" ? this.onerror : this.onabort;
    var event = { type: type, target: this, currentTarget: this };
    if (handler) handler.call(this, event);
    (this._listeners[type] || []).slice().forEach(function (fn) { fn.call(this, event); });
  };
  Transaction.prototype.objectStore = function (name) {
    if (this._storeNames.indexOf(name) < 0) {
      throw domError("NotFoundError", "store fora da transação: " + name);
    }
    return new ObjectStore(this, this.db._storeInfo(name));
  };
  Transaction.prototype._request = function (buildReq, value, key, mapResult) {
    var req = makeRequest(this);
    if (this._finished) {
      fail(req, domError("TransactionInactiveError", "transação encerrada"));
      return req;
    }
    this._pending++;
    var self = this;
    var run = function () {
      if (self._finished) {
        self._pending--;
        req.error = self.error || domError("AbortError", "transação abortada");
        req.readyState = "done";
        micro(function () { req._fire("error"); });
        return;
      }
      var res;
      try {
        res = call(buildReq(self._txId), value, key);
      } catch (e) {
        res = { ok: false, errorName: e.name || "DataError", errorMessage: e.message };
      }
      self._pending--;
      if (res.ok) {
        var result;
        try { result = mapResult ? mapResult(res) : undefined; }
        catch (e2) { fail(req, e2); self._maybeCommit(); return; }
        succeed(req, result);
      } else {
        fail(req, domError(res.errorName, res.errorMessage));
      }
      self._maybeCommit();
    };
    if (this._txId === null) this._queued.push(run);
    else run();
    return req;
  };
  Transaction.prototype._maybeCommit = function () {
    var self = this;
    micro(function () {
      if (self._finished || self._txId === null || self._pending > 0 || self._queued.length) return;
      self._finished = true;
      var res = call({ op: "commit", tx: self._txId });
      self._txId = null;
      if (res.ok) self._fireTx("complete");
      else {
        self.error = domError(res.errorName, res.errorMessage);
        self._fireTx("error");
        self._fireTx("abort");
      }
    });
  };
  Transaction.prototype._abortFromError = function (error) {
    if (this._finished) return;
    this._finished = true;
    this.error = error;
    if (this._txId !== null) { call({ op: "abort", tx: this._txId }); this._txId = null; }
    this._fireTx("error");
    this._fireTx("abort");
  };
  Transaction.prototype.abort = function () {
    this._abortFromError(domError("AbortError", "transação abortada"));
  };

  function ObjectStore(tx, info) {
    this.transaction = tx; this.name = info.name;
    this.keyPath = info.keyPath; this.autoIncrement = info.autoIncrement;
    this.indexNames = nameList(info.indexes.map(function (i) { return i.name; }));
    this._info = info;
  }
  function txOp(store, action, extra, value, key, mapResult) {
    return store.transaction._request(function (txId) {
      var req = { op: "tx", tx: txId, action: action, store: store.name };
      for (var k in extra) req[k] = extra[k];
      return req;
    }, value, key, mapResult);
  }
  ObjectStore.prototype.put = function (value, key) {
    return txOp(this, "put", { hasKey: key !== undefined },
      prepare(value), key,
      function (res) { return keyFromJson(res.parsed.key); });
  };
  ObjectStore.prototype.add = function (value, key) {
    return txOp(this, "add", { hasKey: key !== undefined },
      prepare(value), key,
      function (res) { return keyFromJson(res.parsed.key); });
  };
  ObjectStore.prototype.get = function (key) {
    return txOp(this, "get", { hasKey: true }, undefined, key,
      function (res) {
        return res.parsed.found ? restore(res.value) : undefined;
      });
  };
  ObjectStore.prototype.delete = function (key) {
    return txOp(this, "delete", { hasKey: true }, undefined, key);
  };
  ObjectStore.prototype.clear = function () { return txOp(this, "clear", {}); };
  ObjectStore.prototype.getAll = function (range, count) {
    return txOp(this, "getAll",
      { range: rangeToJson(range), limit: count || null }, undefined, undefined,
      function (res) { return (res.values || []).map(restore); });
  };
  ObjectStore.prototype.getAllKeys = function (range, count) {
    return txOp(this, "getAllKeys",
      { range: rangeToJson(range), limit: count || null }, undefined, undefined,
      function (res) { return (res.parsed.keys || []).map(keyFromJson); });
  };
  ObjectStore.prototype.count = function (range) {
    return txOp(this, "count", { range: rangeToJson(range) }, undefined, undefined,
      function (res) { return res.parsed.count; });
  };
  ObjectStore.prototype.index = function (name) {
    var info = null;
    this._info.indexes.forEach(function (i) { if (i.name === name) info = i; });
    if (!info) throw domError("NotFoundError", "índice inexistente: " + name);
    return new Index(this, info);
  };
  ObjectStore.prototype.openCursor = function (range, direction) {
    return openCursor(this, null, range, direction);
  };
  ObjectStore.prototype.openKeyCursor = function (range, direction) {
    return openCursor(this, null, range, direction);
  };
  ObjectStore.prototype.createIndex = function (name, keyPath, options) {
    var db = this.transaction.db;
    if (!db._upgradeTx) throw domError("InvalidStateError", "createIndex só no upgrade");
    options = options || {};
    var res = call({ op: "createIndex", tx: db._upgradeTx, store: this.name,
      name: name, keyPath: keyPath, unique: !!options.unique,
      multiEntry: !!options.multiEntry });
    if (!res.ok) throw domError(res.errorName, res.errorMessage);
    this._info.indexes.push(res.parsed.index);
    this.indexNames = nameList(this._info.indexes.map(function (i) { return i.name; }));
    return new Index(this, res.parsed.index);
  };
  ObjectStore.prototype.deleteIndex = function (name) {
    var db = this.transaction.db;
    if (!db._upgradeTx) throw domError("InvalidStateError", "deleteIndex só no upgrade");
    var res = call({ op: "deleteIndex", tx: db._upgradeTx, store: this.name, name: name });
    if (!res.ok) throw domError(res.errorName, res.errorMessage);
    this._info.indexes = this._info.indexes.filter(function (i) { return i.name !== name; });
  };

  function Index(store, info) {
    this.objectStore = store; this.name = info.name;
    this.keyPath = info.keyPath; this.unique = info.unique;
    this.multiEntry = info.multiEntry; this._info = info;
  }
  Index.prototype.get = function (key) {
    return txOp(this.objectStore, "indexGet",
      { index: this.name, hasKey: true }, undefined, key,
      function (res) {
        return res.parsed.found ? restore(res.value) : undefined;
      });
  };
  Index.prototype.getKey = function (key) {
    var store = this.objectStore;
    return txOp(store, "cursor",
      { index: this.name, range: keyToJson(key), direction: "next", limit: 1 },
      undefined, undefined,
      function (res) {
        var e = (res.parsed.entries || [])[0];
        return e ? keyFromJson(e.primaryKey) : undefined;
      });
  };
  Index.prototype.getAll = function (range, count) {
    return txOp(this.objectStore, "indexGetAll",
      { index: this.name, range: rangeToJson(range), limit: count || null },
      undefined, undefined,
      function (res) { return (res.values || []).map(restore); });
  };
  Index.prototype.getAllKeys = function (range, count) {
    return txOp(this.objectStore, "indexGetAllKeys",
      { index: this.name, range: rangeToJson(range), limit: count || null },
      undefined, undefined,
      function (res) { return (res.parsed.keys || []).map(keyFromJson); });
  };
  Index.prototype.count = function (range) {
    return txOp(this.objectStore, "indexCount",
      { index: this.name, range: rangeToJson(range) }, undefined, undefined,
      function (res) { return res.parsed.count; });
  };
  Index.prototype.openCursor = function (range, direction) {
    return openCursor(this.objectStore, this.name, range, direction);
  };
  Index.prototype.openKeyCursor = function (range, direction) {
    return openCursor(this.objectStore, this.name, range, direction);
  };

  function openCursor(store, indexName, range, direction) {
    var req = makeRequest(store.transaction);
    var inner = txOp(store, "cursor", {
      index: indexName, range: rangeToJson(range),
      direction: direction || "next", limit: null
    }, undefined, undefined, function (res) { return res; });
    inner.onsuccess = function () {
      var res = inner.result;
      var entries = res.parsed.entries || [];
      var values = res.values || [];
      var pos = 0;
      function deliver() {
        if (pos >= entries.length) { succeed(req, null); return; }
        var entry = entries[pos];
        var cursor = {
          key: keyFromJson(entry.key),
          primaryKey: keyFromJson(entry.primaryKey),
          value: restore(values[pos]),
          direction: direction || "next",
          source: store,
          continue: function () { pos++; micro(deliver); },
          advance: function (n) { pos += Math.max(1, n | 0); micro(deliver); },
          delete: function () { return store.delete(cursor.primaryKey); },
          update: function (value) {
            return store.keyPath ? store.put(value)
              : store.put(value, cursor.primaryKey);
          }
        };
        succeed(req, cursor);
      }
      deliver();
    };
    inner.onerror = function () { fail(req, inner.error); };
    return req;
  }

  function Database(name, version, stores, upgradeTx) {
    this.name = name; this.version = version;
    this._stores = stores; this._upgradeTx = upgradeTx || null;
    this.onclose = null; this.onversionchange = null; this.onerror = null;
    this._refreshNames();
  }
  Database.prototype._refreshNames = function () {
    this.objectStoreNames = nameList(this._stores.map(function (s) { return s.name; }));
  };
  Database.prototype._storeInfo = function (name) {
    var found = null;
    this._stores.forEach(function (s) { if (s.name === name) found = s; });
    if (!found) throw domError("NotFoundError", "object store inexistente: " + name);
    return found;
  };
  Database.prototype.transaction = function (storeNames, mode) {
    var names = Array.isArray(storeNames) ? storeNames.slice() : [storeNames];
    names.forEach(function (n) { this._storeInfo(n); }.bind(this));
    return new Transaction(this, names, mode || "readonly");
  };
  Database.prototype.createObjectStore = function (name, options) {
    if (!this._upgradeTx) {
      throw domError("InvalidStateError", "createObjectStore só no onupgradeneeded");
    }
    options = options || {};
    var res = call({ op: "createStore", tx: this._upgradeTx, name: name,
      keyPath: options.keyPath === undefined ? null : options.keyPath,
      autoIncrement: !!options.autoIncrement });
    if (!res.ok) throw domError(res.errorName, res.errorMessage);
    this._stores.push(res.parsed.store);
    this._refreshNames();
    var fakeTx = { db: this, mode: "versionchange" };
    return new ObjectStore(fakeTx, res.parsed.store);
  };
  Database.prototype.deleteObjectStore = function (name) {
    if (!this._upgradeTx) {
      throw domError("InvalidStateError", "deleteObjectStore só no onupgradeneeded");
    }
    var res = call({ op: "deleteStore", tx: this._upgradeTx, name: name });
    if (!res.ok) throw domError(res.errorName, res.errorMessage);
    this._stores = this._stores.filter(function (s) { return s.name !== name; });
    this._refreshNames();
  };
  Database.prototype.close = function () {};

  function openRequest(name, version) {
    var req = makeRequest(null);
    req.onupgradeneeded = null; req.onblocked = null;
    var attempt = function (tries) {
      var res = call({ op: "open", name: name,
        version: version === undefined ? null : version });
      if (!res.ok) {
        if (tries < 1000 && /blocked/.test(res.errorMessage || "")
            && typeof setTimeout === "function") {
          if (req.onblocked) req.onblocked({ type: "blocked", target: req });
          setTimeout(function () { attempt(tries + 1); }, 10);
          return;
        }
        fail(req, domError(res.errorName, res.errorMessage));
        return;
      }
      if (res.parsed.status === "ready") {
        succeed(req, new Database(name, res.parsed.version, res.parsed.stores, null));
        return;
      }
      var db = new Database(name, res.parsed.newVersion, res.parsed.stores, res.parsed.tx);
      req.result = db;
      micro(function () {
        var event = { type: "upgradeneeded", target: req, currentTarget: req,
          oldVersion: res.parsed.oldVersion, newVersion: res.parsed.newVersion };
        try {
          if (req.onupgradeneeded) req.onupgradeneeded.call(req, event);
          (req._listeners.upgradeneeded || []).slice().forEach(function (fn) {
            fn.call(req, event);
          });
        } catch (e) {
          call({ op: "abort", tx: res.parsed.tx });
          db._upgradeTx = null;
          fail(req, e && e.name ? e : domError("AbortError", String(e)));
          return;
        }
        var commit = call({ op: "commit", tx: res.parsed.tx });
        db._upgradeTx = null;
        if (!commit.ok) {
          fail(req, domError(commit.errorName, commit.errorMessage));
          return;
        }
        succeed(req, db);
      });
    };
    micro(function () { attempt(0); });
    return req;
  }

  globalThis.indexedDB = {
    open: function (name, version) { return openRequest(String(name), version); },
    deleteDatabase: function (name) {
      var req = makeRequest(null);
      req.onblocked = null;
      var attempt = function (tries) {
        var res = call({ op: "deleteDatabase", name: String(name) });
        if (res.ok) { succeed(req, undefined); return; }
        if (tries < 1000 && /blocked/.test(res.errorMessage || "")
            && typeof setTimeout === "function") {
          if (req.onblocked) req.onblocked({ type: "blocked", target: req });
          setTimeout(function () { attempt(tries + 1); }, 10);
          return;
        }
        fail(req, domError(res.errorName, res.errorMessage));
      };
      micro(function () { attempt(0); });
      return req;
    },
    databases: function () {
      var res = call({ op: "databases" });
      if (!res.ok) return Promise.reject(domError(res.errorName, res.errorMessage));
      return Promise.resolve(res.parsed.databases);
    },
    cmp: function (a, b) {
      // Ordem simplificada (number/date/string); a ordem completa é do Rust.
      return a < b ? -1 : (a > b ? 1 : 0);
    }
  };
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structured_clone::CloneNode;

    fn origin() -> Origin {
        Origin::parse("https://loja.example.com").expect("origem")
    }

    fn text(s: &str) -> StructuredClone {
        StructuredClone::from_node(CloneNode::Str(s.to_string()))
    }

    fn object(pairs: Vec<(&str, CloneNode)>) -> StructuredClone {
        // Monta grafo: raiz objeto com filhos primitivos.
        let mut clone = StructuredClone::undefined();
        let mut props = Vec::new();
        for (key, node) in pairs {
            let id = clone.push_node(node);
            props.push((key.to_string(), id));
        }
        let root = clone.push_node(CloneNode::Object(props));
        clone.set_root_for_key(root);
        clone
    }

    fn setup() -> IndexedDb {
        let mut db = IndexedDb::in_memory(origin());
        let begin = db.begin_open("app", Some(1)).expect("open");
        let OpenBegin::Upgrade { tx, .. } = begin else {
            panic!("esperava upgrade");
        };
        db.create_object_store(tx, "kv", KeyPath::None, false)
            .expect("kv");
        db.create_object_store(tx, "itens", KeyPath::Single("id".into()), true)
            .expect("itens");
        db.create_index(
            tx,
            "itens",
            "porNome",
            KeyPath::Single("nome".into()),
            true,
            false,
        )
        .expect("índice");
        db.create_index(
            tx,
            "itens",
            "porTag",
            KeyPath::Single("tags".into()),
            false,
            true,
        )
        .expect("índice multi");
        db.commit_tx(tx).expect("commit upgrade");
        db
    }

    #[test]
    fn origem_obrigatoria_e_canonica() {
        assert_eq!(
            Origin::parse("https://Loja.Example.com:443")
                .expect("ok")
                .as_str(),
            "https://loja.example.com"
        );
        assert_eq!(
            Origin::from_url("https://loja.example.com/app?x=1#tgWebAppData=segredo")
                .expect("ok")
                .as_str(),
            "https://loja.example.com"
        );
        for bad in [
            "",
            "http://loja.example.com",
            "https://loja",
            "https://user@loja.example.com",
            "https://loja.example.com/caminho",
            "file:///etc",
        ] {
            assert!(Origin::parse(bad).is_err(), "deveria recusar {bad:?}");
        }
    }

    #[test]
    fn kv_tier1_e_transacao_atomica() {
        let mut db = setup();
        let results = db
            .execute(
                "app",
                &["kv".into()],
                TxMode::ReadWrite,
                vec![
                    Op::Put {
                        store: "kv".into(),
                        key: Some(IdbKey::Str("tema".into())),
                        value: text("escuro"),
                    },
                    Op::Get {
                        store: "kv".into(),
                        key: IdbKey::Str("tema".into()),
                    },
                ],
            )
            .expect("lote");
        assert_eq!(results[1], OpResult::Value(Some(text("escuro"))));
        // Lote com erro no meio: nada aplica.
        let err = db.execute(
            "app",
            &["kv".into()],
            TxMode::ReadWrite,
            vec![
                Op::Put {
                    store: "kv".into(),
                    key: Some(IdbKey::Str("tema".into())),
                    value: text("claro"),
                },
                Op::Add {
                    store: "kv".into(),
                    key: Some(IdbKey::Str("tema".into())),
                    value: text("dup"),
                },
            ],
        );
        assert_eq!(err.expect_err("add duplicado").name, "ConstraintError");
        let results = db
            .execute(
                "app",
                &["kv".into()],
                TxMode::ReadOnly,
                vec![Op::Get {
                    store: "kv".into(),
                    key: IdbKey::Str("tema".into()),
                }],
            )
            .expect("get");
        assert_eq!(results[0], OpResult::Value(Some(text("escuro"))));
        // Escrita em readonly recusa.
        assert!(db
            .execute(
                "app",
                &["kv".into()],
                TxMode::ReadOnly,
                vec![Op::Clear { store: "kv".into() }],
            )
            .is_err());
    }

    #[test]
    fn keypath_autoincrement_indices_e_cursor() {
        let mut db = setup();
        let item = |nome: &str, tags: Vec<&str>| {
            let mut clone = StructuredClone::undefined();
            let nome_id = clone.push_node(CloneNode::Str(nome.to_string()));
            let mut tag_ids = Vec::new();
            for tag in tags {
                tag_ids.push(Some(clone.push_node(CloneNode::Str(tag.to_string()))));
            }
            let tags_id = clone.push_node(CloneNode::Array {
                items: tag_ids,
                props: Vec::new(),
            });
            let root = clone.push_node(CloneNode::Object(vec![
                ("nome".into(), nome_id),
                ("tags".into(), tags_id),
            ]));
            clone.set_root_for_key(root);
            clone
        };
        let results = db
            .execute(
                "app",
                &["itens".into()],
                TxMode::ReadWrite,
                vec![
                    Op::Put {
                        store: "itens".into(),
                        key: None,
                        value: item("banana", vec!["fruta", "amarela"]),
                    },
                    Op::Put {
                        store: "itens".into(),
                        key: None,
                        value: item("abacaxi", vec!["fruta"]),
                    },
                ],
            )
            .expect("puts");
        assert_eq!(results[0], OpResult::Key(IdbKey::Number(1.0)));
        assert_eq!(results[1], OpResult::Key(IdbKey::Number(2.0)));
        // id injetado no valor guardado.
        let results = db
            .execute(
                "app",
                &["itens".into()],
                TxMode::ReadOnly,
                vec![
                    Op::IndexGet {
                        store: "itens".into(),
                        index: "porNome".into(),
                        key: IdbKey::Str("banana".into()),
                    },
                    Op::IndexCount {
                        store: "itens".into(),
                        index: "porTag".into(),
                        range: KeyRange::only(IdbKey::Str("fruta".into())),
                    },
                    Op::Cursor {
                        store: "itens".into(),
                        index: Some("porNome".into()),
                        range: KeyRange::all(),
                        direction: CursorDirection::Prev,
                        limit: None,
                    },
                ],
            )
            .expect("consultas");
        let OpResult::Value(Some(value)) = &results[0] else {
            panic!("index get vazio: {:?}", results[0]);
        };
        assert_eq!(value.get_path(&["id"]), Some(&CloneNode::Number(1.0)));
        assert_eq!(results[1], OpResult::Count(2));
        let OpResult::Cursor(entries) = &results[2] else {
            panic!("cursor");
        };
        assert_eq!(entries[0].key, IdbKey::Str("banana".into()));
        assert_eq!(entries[1].key, IdbKey::Str("abacaxi".into()));
        // Índice único barra nome repetido.
        let err = db.execute(
            "app",
            &["itens".into()],
            TxMode::ReadWrite,
            vec![Op::Put {
                store: "itens".into(),
                key: None,
                value: item("banana", vec![]),
            }],
        );
        assert_eq!(err.expect_err("único").name, "ConstraintError");
    }

    #[test]
    fn upgrade_versao_e_delete() {
        let mut db = setup();
        assert!(matches!(
            db.begin_open("app", Some(1)).expect("reopen"),
            OpenBegin::Ready { version: 1, .. }
        ));
        assert_eq!(
            db.begin_open("app", Some(0)).expect_err("v0").name,
            "DataError"
        );
        // Upgrade abortado não muda a versão.
        let OpenBegin::Upgrade {
            tx, old_version, ..
        } = db.begin_open("app", Some(2)).expect("upgrade")
        else {
            panic!("upgrade");
        };
        assert_eq!(old_version, 1);
        db.create_object_store(tx, "novo", KeyPath::None, false)
            .expect("store");
        db.abort_tx(tx).expect("abort");
        assert_eq!(db.databases(), vec![("app".to_string(), 1)]);
        assert!(db.delete_database("app").expect("delete"));
        assert!(db.databases().is_empty());
    }

    #[test]
    fn persistencia_cifrada_por_origem() {
        let dir = std::env::temp_dir().join(format!("tgmini-idb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut db =
                IndexedDb::open_encrypted(dir.clone(), origin(), b"segredo-host").expect("abre");
            let OpenBegin::Upgrade { tx, .. } = db.begin_open("app", Some(1)).expect("open") else {
                panic!("upgrade");
            };
            db.create_object_store(tx, "kv", KeyPath::None, false)
                .expect("kv");
            db.commit_tx(tx).expect("commit");
            db.execute(
                "app",
                &["kv".into()],
                TxMode::ReadWrite,
                vec![Op::Put {
                    store: "kv".into(),
                    key: Some(IdbKey::Str("pontos".into())),
                    value: object(vec![("total", CloneNode::Number(42.0))]),
                }],
            )
            .expect("put");
        }
        // Arquivo não vaza plaintext e outra origem não lê o mesmo dir
        // como se fosse dela (arquivo dela nem existe ainda).
        let other = Origin::parse("https://outra.example.com").expect("origem");
        let db_other =
            IndexedDb::open_encrypted(dir.clone(), other, b"segredo-host").expect("outra");
        assert!(db_other.databases().is_empty());
        let raw = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(|e| e.ok())
            .map(|e| std::fs::read(e.path()).expect("arquivo"))
            .collect::<Vec<_>>();
        assert!(raw
            .iter()
            .all(|bytes| !bytes.windows(6).any(|w| w == b"pontos")));
        let mut db =
            IndexedDb::open_encrypted(dir.clone(), origin(), b"segredo-host").expect("reabre");
        let results = db
            .execute(
                "app",
                &["kv".into()],
                TxMode::ReadOnly,
                vec![Op::Get {
                    store: "kv".into(),
                    key: IdbKey::Str("pontos".into()),
                }],
            )
            .expect("get");
        let OpResult::Value(Some(value)) = &results[0] else {
            panic!("valor sumiu");
        };
        assert_eq!(value.get_path(&["total"]), Some(&CloneNode::Number(42.0)));
        assert!(IndexedDb::open_encrypted(dir.clone(), origin(), b"chave-errada").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordem_de_chaves_da_spec() {
        let mut keys = vec![
            IdbKey::Str("a".into()),
            IdbKey::Number(2.0),
            IdbKey::Date(0.0),
            IdbKey::Binary(vec![1]),
            IdbKey::Array(vec![IdbKey::Number(1.0)]),
            IdbKey::Number(-1.0),
        ];
        keys.sort();
        assert_eq!(
            keys,
            vec![
                IdbKey::Number(-1.0),
                IdbKey::Number(2.0),
                IdbKey::Date(0.0),
                IdbKey::Str("a".into()),
                IdbKey::Binary(vec![1]),
                IdbKey::Array(vec![IdbKey::Number(1.0)]),
            ]
        );
        assert!(IdbKey::Number(f64::NAN).validate(0).is_err());
    }

    #[test]
    fn shim_js_fluxo_completo() {
        // Roda o shim num Boa de verdade, com timers/microtasks do
        // próprio contexto (queueMicrotask via Promise).
        let shared = IndexedDb::in_memory(origin()).into_shared();
        let mut ctx = Context::default();
        crate::structured_clone::install_structured_clone(&mut ctx).expect("sc");
        install_indexed_db(&mut ctx, shared).expect("idb");
        let code = r#"
          globalThis.__out = "pendente";
          const open = indexedDB.open("app", 1);
          open.onupgradeneeded = (e) => {
            const db = e.target.result;
            const store = db.createObjectStore("itens", { keyPath: "id", autoIncrement: true });
            store.createIndex("porNome", "nome", { unique: true });
          };
          open.onerror = () => { globalThis.__out = "erro-open:" + open.error.name; };
          open.onsuccess = () => {
            const db = open.result;
            const tx = db.transaction("itens", "readwrite");
            const store = tx.objectStore("itens");
            store.put({ nome: "banana", preco: 3 });
            store.put({ nome: "abacaxi", preco: 5 });
            tx.oncomplete = () => {
              const tx2 = db.transaction("itens", "readonly");
              const req = tx2.objectStore("itens").index("porNome").get("banana");
              req.onsuccess = () => {
                globalThis.__out = req.result.nome + ":" + req.result.id + ":" + req.result.preco;
              };
              req.onerror = () => { globalThis.__out = "erro-get"; };
            };
            tx.onerror = () => { globalThis.__out = "erro-tx:" + (tx.error && tx.error.name); };
          };
        "#;
        ctx.eval(Source::from_bytes(code.as_bytes())).expect("eval");
        // Drena microtasks algumas rodadas (open -> upgrade -> tx -> get).
        for _ in 0..20 {
            ctx.run_jobs();
            let out = ctx
                .eval(Source::from_bytes(b"globalThis.__out"))
                .expect("ler");
            if let JsValue::String(s) = out {
                if s.to_std_string_lossy() != "pendente" {
                    break;
                }
            }
        }
        let out = ctx
            .eval(Source::from_bytes(b"globalThis.__out"))
            .expect("ler final");
        assert_eq!(
            match out {
                JsValue::String(s) => s.to_std_string_lossy(),
                other => format!("{other:?}"),
            },
            "banana:1:3"
        );
    }

    #[test]
    fn blob_marker_roundtrip_rust() {
        let data = BlobData::file(
            vec![0, 1, 2, 250, 255],
            "foto.png",
            "image/png",
            1_700_000_000_000,
        )
        .expect("file");
        let clone = blob_to_clone(&data).expect("marker");
        assert!(clone_contains_blob(&clone));
        assert_eq!(blob_from_clone(&clone), Some(data));
        // Marker forjado/malformado não vira Blob.
        let fake = StructuredClone::from_node(CloneNode::Str("x".to_string()));
        assert_eq!(blob_from_clone(&fake), None);
        assert!(!clone_contains_blob(&fake));
        // Teto.
        assert!(BlobData::blob(vec![0; MAX_IDB_BLOB_BYTES + 1], "a/b").is_err());
    }

    #[test]
    fn blob_persiste_cifrado_e_reabre() {
        let dir = std::env::temp_dir().join(format!("tg-idb-blob-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let secret_bytes: Vec<u8> = (0..512u32).map(|i| (i % 251) as u8).collect();
        let data = BlobData::file(
            secret_bytes.clone(),
            "segredo.bin",
            "application/octet-stream",
            42,
        )
        .expect("file");
        {
            let mut db =
                IndexedDb::open_encrypted(dir.clone(), origin(), b"chave-host").expect("abre");
            let OpenBegin::Upgrade { tx, .. } = db.begin_open("app", Some(1)).expect("open") else {
                panic!("esperava upgrade");
            };
            db.create_object_store(tx, "arquivos", KeyPath::None, false)
                .expect("store");
            db.commit_tx(tx).expect("commit");
            db.execute(
                "app",
                &["arquivos".to_string()],
                TxMode::ReadWrite,
                vec![Op::Put {
                    store: "arquivos".to_string(),
                    key: Some(IdbKey::Str("f1".to_string())),
                    value: blob_to_clone(&data).expect("marker"),
                }],
            )
            .expect("put blob");
        }
        // Arquivo em disco não contém os bytes nem o nome em claro.
        let raw = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(|e| e.ok())
            .map(|e| std::fs::read(e.path()).expect("arquivo"))
            .collect::<Vec<_>>()
            .concat();
        assert!(
            !raw.windows(64).any(|w| w == &secret_bytes[..64]),
            "bytes do Blob vazaram em claro"
        );
        assert!(
            !raw.windows(11).any(|w| w == b"segredo.bin"),
            "nome do File vazou em claro"
        );
        // Reabre com a mesma chave: Blob volta idêntico.
        let mut db =
            IndexedDb::open_encrypted(dir.clone(), origin(), b"chave-host").expect("reabre");
        let results = db
            .execute(
                "app",
                &["arquivos".to_string()],
                TxMode::ReadOnly,
                vec![Op::Get {
                    store: "arquivos".to_string(),
                    key: IdbKey::Str("f1".to_string()),
                }],
            )
            .expect("get");
        let OpResult::Value(Some(value)) = &results[0] else {
            panic!("blob sumiu: {:?}", results[0]);
        };
        assert_eq!(blob_from_clone(value), Some(data));
        // Chave errada não abre.
        assert!(IndexedDb::open_encrypted(dir.clone(), origin(), b"outra").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shim_blob_file_aninhado_ciclo_e_identidade() {
        let shared = IndexedDb::in_memory(origin()).into_shared();
        let mut ctx = Context::default();
        install_indexed_db(&mut ctx, shared).expect("idb");
        // Blob do dom_extra (só _text) é interceptado: o global vira
        // o byte-exato mesmo atribuindo depois do install.
        let code = r#"
          globalThis.__out = "pendente";
          window = globalThis;
          function BlobEstrangeiro(parts, options) {
            this._text = (parts || []).map(String).join("");
            this.type = (options && options.type) || "";
            this.size = this._text.length;
          }
          window.Blob = BlobEstrangeiro;
          const bin = new Uint8Array([0, 1, 2, 250, 255, 10]);
          const blob = new Blob([bin, "olá"], { type: "application/x-teste" });
          const file = new File([blob], "dados.bin",
            { type: "application/octet-stream", lastModified: 123456789 });
          const sharedBlob = new Blob(["compartilhado"]);
          const value = { blob, file, a: sharedBlob, b: sharedBlob,
                          lista: [file], mapa: new Map([["k", blob]]) };
          value.self = value;
          const open = indexedDB.open("app", 1);
          open.onupgradeneeded = () => {
            open.result.createObjectStore("s");
          };
          open.onsuccess = () => {
            const db = open.result;
            const tx = db.transaction("s", "readwrite");
            tx.objectStore("s").put(value, "v");
            tx.oncomplete = () => {
              const req = db.transaction("s").objectStore("s").get("v");
              req.onsuccess = () => {
                const r = req.result;
                r.blob.arrayBuffer().then((buf) => {
                  const bytes = Array.from(new Uint8Array(buf)).join(",");
                  globalThis.__out = [
                    r.blob instanceof Blob,
                    r.file instanceof File,
                    r.file instanceof Blob,
                    r.file.name, r.file.lastModified, r.file.type,
                    r.blob.size, bytes,
                    r.a === r.b,
                    r.lista[0] instanceof File,
                    r.mapa.get("k") instanceof Blob,
                    r.self === r,
                    blob.size
                  ].join("|");
                });
              };
              req.onerror = () => { globalThis.__out = "erro-get"; };
            };
            tx.onerror = () => {
              globalThis.__out = "erro-tx:" + (tx.error && tx.error.name);
            };
          };
          open.onerror = () => { globalThis.__out = "erro-open"; };
        "#;
        ctx.eval(Source::from_bytes(code.as_bytes())).expect("eval");
        for _ in 0..30 {
            ctx.run_jobs();
            let out = ctx
                .eval(Source::from_bytes(b"globalThis.__out"))
                .expect("ler");
            if let JsValue::String(s) = out {
                if s.to_std_string_lossy() != "pendente" {
                    break;
                }
            }
        }
        let out = ctx
            .eval(Source::from_bytes(b"globalThis.__out"))
            .expect("ler final");
        let text = match out {
            JsValue::String(s) => s.to_std_string_lossy(),
            other => format!("{other:?}"),
        };
        // "olá" em UTF-8 = 111,108,195,161; blob.size = 6 + 4 = 10.
        assert_eq!(
            text,
            "true|true|true|dados.bin|123456789|application/octet-stream|\
             10|0,1,2,250,255,10,111,108,195,161|true|true|true|true|10"
        );
    }

    #[test]
    fn shim_blob_texto_slice_e_hooks() {
        let shared = IndexedDb::in_memory(origin()).into_shared();
        let mut ctx = Context::default();
        install_indexed_db(&mut ctx, shared).expect("idb");
        let code = r#"
          globalThis.__out = "pendente";
          const blob = new Blob(["abcdef"], { type: "text/plain" });
          const slice = blob.slice(2, 4, "text/x");
          Promise.all([blob.text(), slice.text(), slice.arrayBuffer()])
            .then(([text, sliceText, buf]) => {
              const hooks = globalThis.__tg_idb_blob_hooks;
              const prepared = hooks.prepare({ b: blob });
              const restored = hooks.restore(prepared);
              globalThis.__out = [text, sliceText, slice.type, slice.size,
                new Uint8Array(buf).length,
                restored.b instanceof Blob, restored.b.size,
                typeof hooks.prepare, typeof hooks.restore].join("|");
            });
        "#;
        ctx.eval(Source::from_bytes(code.as_bytes())).expect("eval");
        for _ in 0..20 {
            ctx.run_jobs();
            let out = ctx
                .eval(Source::from_bytes(b"globalThis.__out"))
                .expect("ler");
            if let JsValue::String(s) = out {
                if s.to_std_string_lossy() != "pendente" {
                    break;
                }
            }
        }
        let out = ctx
            .eval(Source::from_bytes(b"globalThis.__out"))
            .expect("ler final");
        assert_eq!(
            match out {
                JsValue::String(s) => s.to_std_string_lossy(),
                other => format!("{other:?}"),
            },
            "abcdef|cd|text/x|2|2|true|6|function|function"
        );
    }
}

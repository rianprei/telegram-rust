//! Codec de *structured clone* (HTML spec) em Rust puro.
//!
//! É a base de `postMessage` (Worker), dos valores do IndexedDB e do
//! global `structuredClone()`: um valor JS vira um **grafo de nós**
//! ([`StructuredClone`]) que é `Send`, serializável em binário próprio
//! ([`StructuredClone::encode`]/[`StructuredClone::decode`]) e
//! reconstruível em outro contexto Boa ([`StructuredClone::to_js`]).
//! Ciclos e identidade compartilhada sobrevivem: dois campos que
//! apontam para o mesmo objeto apontam para o mesmo [`NodeId`].
//!
//! Suportado: `undefined`, `null`, boolean, number (bits exatos,
//! `-0`/`NaN`/`±Infinity`), BigInt, string, Array (com buracos e
//! propriedades extras), objeto simples (só propriedades próprias
//! enumeráveis, como na spec; instância de classe vira objeto simples),
//! `Date`, `RegExp` (source+flags; `lastIndex` não clona, como na
//! spec), `ArrayBuffer`, TypedArrays e `DataView` (o buffer é um nó
//! próprio: duas views do mesmo buffer continuam compartilhando),
//! `Map`, `Set`, `Error` (name+message), wrappers
//! `Boolean`/`Number`/`String`/`BigInt`, `Blob`/`File` (bytes do
//! `_text` do shim DOM, UTF-8 — o modelo de Blob deste motor é
//! texto) e, só com transfer, `MessagePort`/`OffscreenCanvas`.
//!
//! `SharedArrayBuffer` e `WebAssembly.Memory` **shared** clonam por
//! compartilhamento, não por cópia (threads-spec): o nó carrega o
//! handle (`SharedArrayBuffer` do Boa / `Arc<SharedMemory>`), então
//! `postMessage` entre página e Worker aliasa os mesmos bytes e o
//! mesmo futex — `Atomics.*`/wait/notify enxergam o outro lado.
//! View (TypedArray/DataView) sobre SAB continua view do mesmo
//! backing (o nó do buffer é o nó SAB). Memória shared é detectada
//! por token opaco não-enumerável no objeto (registro global
//! token -> `Weak<SharedMemory>` em `wasm.rs`; token aleatório de
//! 128 bits, ver lá) e reconstruída no destino por hook
//! thread-local que `install_webassembly` registra por contexto
//! ([`register_wasm_memory_hook`]); sem hook (contexto sem
//! WebAssembly) é `DataCloneError`. O binário
//! `encode`/`decode` (IndexedDB) recusa SAB/Memory com erro
//! declarado: compartilhar não é persistível. Limite declarado:
//! num grafo `{ mem, buf: mem.buffer }`, os dois aliasam os mesmos
//! bytes no destino, mas `buf` e `mem.buffer` reconstruídos são
//! objetos SAB distintos (identidade de objeto nesse caso não é
//! preservada; o backing é).
//!
//! Transfer ([`StructuredClone::from_js_with_transfer`]): ArrayBuffer
//! é **detached** no remetente (semântica real do Boa), MessagePort e
//! OffscreenCanvas são neutered e o endpoint/estado viaja ao lado do
//! grafo ([`TransferMessage`]); sem transfer, port/canvas no valor é
//! `DataCloneError` (como na spec). Falha de clone não detacha nada
//! (atômico). [`install_structured_clone`] também instala
//! `MessageChannel`/`MessagePort`/`OffscreenCanvas`/`Blob`/`File`
//! (se ausentes) e o `structuredClone(v, {transfer})`.
//!
//! Recusado com `DataCloneError` (como no navegador): função, símbolo,
//! `Promise`, `WeakMap`/`WeakSet`/`WeakRef`, `WebAssembly.Memory`
//! não-shared e qualquer objeto host/DOM. **Diferenças declaradas**: string com
//! surrogate solto perde o code unit (vira U+FFFD, pois o nó guarda
//! `String` Rust); propriedades extras de `Map`/`Date`/etc. não são
//! copiadas (igual à spec); Blob binário não-UTF-8 degrada para o
//! `_text` do shim; OffscreenCanvas 2D só registra ops (sem raster:
//! `convertToBlob` devolve Blob vazio, `transferToImageBitmap` lança
//! `NotSupportedError`); fila de MessagePort é limitada
//! ([`MAX_PORT_MESSAGES`], cheia descarta, como postMessage de port
//! neutered na spec descarta em silêncio).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Arc;

use boa_engine::builtins::array_buffer::SharedArrayBuffer;
use boa_engine::object::builtins::{
    JsArray, JsArrayBuffer, JsDataView, JsDate, JsMap, JsRegExp, JsSet, JsSharedArrayBuffer,
    JsTypedArray,
};

use crate::shared_memory::SharedMemory;
use boa_engine::{
    js_string, Context, Finalize, JsBigInt, JsNativeError, JsObject, JsString, JsValue,
    NativeFunction, Source, Trace,
};

/// Identificador de nó dentro de um [`StructuredClone`].
pub type NodeId = u32;

/// Tetos anti-abuso do codec (página é não-confiável).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloneLimits {
    /// Tamanho máximo do binário codificado.
    pub max_encoded_bytes: usize,
    /// Número máximo de nós do grafo.
    pub max_nodes: usize,
    /// Profundidade máxima de aninhamento.
    pub max_depth: usize,
    /// Bytes máximos de uma string (ou chave).
    pub max_string_bytes: usize,
    /// Bytes máximos de um `ArrayBuffer`.
    pub max_buffer_bytes: usize,
    /// Itens máximos de um Array/Map/Set ou chaves de um objeto.
    pub max_container_items: usize,
}

impl Default for CloneLimits {
    fn default() -> Self {
        CloneLimits {
            max_encoded_bytes: 4 * 1024 * 1024,
            max_nodes: 65_536,
            max_depth: 128,
            max_string_bytes: 1024 * 1024,
            max_buffer_bytes: 4 * 1024 * 1024,
            max_container_items: 65_536,
        }
    }
}

/// Erro do codec. `name()` é o nome DOM que o shim JS expõe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloneError {
    /// Valor não clonável (função, símbolo, Promise...).
    DataClone(String),
    /// Algum teto de [`CloneLimits`] estourado.
    TooLarge(String),
    /// Binário/grafo inválido (decode ou validação).
    Invalid(String),
    /// Erro JS durante a conversão (getter que lança, etc.).
    Js(String),
}

impl CloneError {
    pub fn name(&self) -> &'static str {
        match self {
            CloneError::DataClone(_) => "DataCloneError",
            CloneError::TooLarge(_) => "QuotaExceededError",
            CloneError::Invalid(_) => "DataError",
            CloneError::Js(_) => "Error",
        }
    }
}

impl std::fmt::Display for CloneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CloneError::DataClone(m) => write!(f, "structuredClone: {m}"),
            CloneError::TooLarge(m) => write!(f, "structuredClone: limite excedido: {m}"),
            CloneError::Invalid(m) => write!(f, "structuredClone: dado inválido: {m}"),
            CloneError::Js(m) => write!(f, "structuredClone: erro JS: {m}"),
        }
    }
}

impl std::error::Error for CloneError {}

type CloneResult<T> = Result<T, CloneError>;

/// Tipo de TypedArray clonado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    BigInt64,
    BigUint64,
    Float32,
    Float64,
}

impl TypedArrayKind {
    pub fn name(&self) -> &'static str {
        match self {
            TypedArrayKind::Int8 => "Int8Array",
            TypedArrayKind::Uint8 => "Uint8Array",
            TypedArrayKind::Uint8Clamped => "Uint8ClampedArray",
            TypedArrayKind::Int16 => "Int16Array",
            TypedArrayKind::Uint16 => "Uint16Array",
            TypedArrayKind::Int32 => "Int32Array",
            TypedArrayKind::Uint32 => "Uint32Array",
            TypedArrayKind::BigInt64 => "BigInt64Array",
            TypedArrayKind::BigUint64 => "BigUint64Array",
            TypedArrayKind::Float32 => "Float32Array",
            TypedArrayKind::Float64 => "Float64Array",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Int8Array" => TypedArrayKind::Int8,
            "Uint8Array" => TypedArrayKind::Uint8,
            "Uint8ClampedArray" => TypedArrayKind::Uint8Clamped,
            "Int16Array" => TypedArrayKind::Int16,
            "Uint16Array" => TypedArrayKind::Uint16,
            "Int32Array" => TypedArrayKind::Int32,
            "Uint32Array" => TypedArrayKind::Uint32,
            "BigInt64Array" => TypedArrayKind::BigInt64,
            "BigUint64Array" => TypedArrayKind::BigUint64,
            "Float32Array" => TypedArrayKind::Float32,
            "Float64Array" => TypedArrayKind::Float64,
            _ => return None,
        })
    }

    pub fn element_size(&self) -> usize {
        match self {
            TypedArrayKind::Int8 | TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => 1,
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 => 2,
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 | TypedArrayKind::Float32 => 4,
            TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64 | TypedArrayKind::Float64 => 8,
        }
    }

    fn tag(&self) -> u8 {
        match self {
            TypedArrayKind::Int8 => 0,
            TypedArrayKind::Uint8 => 1,
            TypedArrayKind::Uint8Clamped => 2,
            TypedArrayKind::Int16 => 3,
            TypedArrayKind::Uint16 => 4,
            TypedArrayKind::Int32 => 5,
            TypedArrayKind::Uint32 => 6,
            TypedArrayKind::BigInt64 => 7,
            TypedArrayKind::BigUint64 => 8,
            TypedArrayKind::Float32 => 9,
            TypedArrayKind::Float64 => 10,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => TypedArrayKind::Int8,
            1 => TypedArrayKind::Uint8,
            2 => TypedArrayKind::Uint8Clamped,
            3 => TypedArrayKind::Int16,
            4 => TypedArrayKind::Uint16,
            5 => TypedArrayKind::Int32,
            6 => TypedArrayKind::Uint32,
            7 => TypedArrayKind::BigInt64,
            8 => TypedArrayKind::BigUint64,
            9 => TypedArrayKind::Float32,
            10 => TypedArrayKind::Float64,
            _ => return None,
        })
    }
}

/// Um nó do grafo clonado. Containers referenciam outros nós por
/// [`NodeId`] — é isso que preserva ciclos e identidade.
#[derive(Clone)]
pub enum CloneNode {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    /// Decimal canônico (ex.: `"-123"`), validado.
    BigInt(String),
    Str(String),
    /// Milissegundos desde epoch (`NaN` = Invalid Date).
    Date(f64),
    RegExp {
        source: String,
        flags: String,
    },
    ArrayBuffer(Vec<u8>),
    /// `SharedArrayBuffer`: handle compartilhado, **sem cópia** —
    /// o clone aliasa os mesmos bytes/futex (threads-spec). Só
    /// viaja em memória (`postMessage`); `encode` recusa.
    SharedArrayBuffer(SharedArrayBuffer),
    /// `WebAssembly.Memory` shared: o mesmo `Arc<SharedMemory>`
    /// (clone compartilha a memória linear, não copia). Idem:
    /// só em memória, `encode` recusa.
    WasmMemory(Arc<SharedMemory>),
    TypedArray {
        kind: TypedArrayKind,
        buffer: NodeId,
        byte_offset: usize,
        length: usize,
    },
    DataView {
        buffer: NodeId,
        byte_offset: usize,
        byte_length: usize,
    },
    Array {
        /// `None` = buraco (hole), distinto de `undefined`.
        items: Vec<Option<NodeId>>,
        /// Propriedades próprias enumeráveis não-índice.
        props: Vec<(String, NodeId)>,
    },
    Object(Vec<(String, NodeId)>),
    Map(Vec<(NodeId, NodeId)>),
    Set(Vec<NodeId>),
    Error {
        name: String,
        message: String,
    },
    BoolObject(bool),
    NumberObject(f64),
    StringObject(String),
    BigIntObject(String),
    /// Blob do shim (bytes UTF-8 do `_text` + MIME normalizado).
    Blob {
        mime: String,
        bytes: Vec<u8>,
    },
    /// File do shim (Blob + nome + `lastModified` ms).
    File {
        name: String,
        mime: String,
        last_modified: f64,
        bytes: Vec<u8>,
    },
    /// Só via transfer: índice em [`TransferMessage::ports`].
    /// Não serializável (encode recusa; IndexedDB não guarda port).
    MessagePort(u32),
    /// Só via transfer: índice em [`TransferMessage::canvases`].
    OffscreenCanvas(u32),
}

impl std::fmt::Debug for CloneNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use CloneNode::*;
        match self {
            Undefined => f.write_str("Undefined"),
            Null => f.write_str("Null"),
            Bool(b) => write!(f, "Bool({b})"),
            Number(n) => write!(f, "Number({n})"),
            BigInt(s) => write!(f, "BigInt({s})"),
            Str(s) => write!(f, "Str({s:?})"),
            Date(ms) => write!(f, "Date({ms})"),
            RegExp { source, flags } => write!(f, "RegExp({source:?}, {flags:?})"),
            ArrayBuffer(bytes) => write!(f, "ArrayBuffer({} bytes)", bytes.len()),
            SharedArrayBuffer(sab) => {
                write!(f, "SharedArrayBuffer({} bytes)", sab.byte_length())
            }
            WasmMemory(memory) => {
                write!(f, "WasmMemory({} bytes)", memory.len_bytes())
            }
            TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } => write!(
                f,
                "TypedArray({kind:?}, buffer={buffer}, offset={byte_offset}, len={length})"
            ),
            DataView {
                buffer,
                byte_offset,
                byte_length,
            } => write!(
                f,
                "DataView(buffer={buffer}, offset={byte_offset}, len={byte_length})"
            ),
            Array { items, props } => {
                write!(f, "Array({} itens, {} props)", items.len(), props.len())
            }
            Object(props) => write!(f, "Object({} props)", props.len()),
            Map(pairs) => write!(f, "Map({} pares)", pairs.len()),
            Set(items) => write!(f, "Set({} itens)", items.len()),
            Error { name, message } => write!(f, "Error({name}: {message})"),
            BoolObject(b) => write!(f, "BoolObject({b})"),
            NumberObject(n) => write!(f, "NumberObject({n})"),
            StringObject(s) => write!(f, "StringObject({s:?})"),
            BigIntObject(s) => write!(f, "BigIntObject({s})"),
            Blob { mime, bytes } => write!(f, "Blob({mime}, {} bytes)", bytes.len()),
            File { name, bytes, .. } => write!(f, "File({name}, {} bytes)", bytes.len()),
            MessagePort(i) => write!(f, "MessagePort({i})"),
            OffscreenCanvas(i) => write!(f, "OffscreenCanvas({i})"),
        }
    }
}

/// Igualdade por bits nos f64: `NaN == NaN` e `-0 != 0` aqui, que é
/// a igualdade que importa para um codec.
impl PartialEq for CloneNode {
    fn eq(&self, other: &Self) -> bool {
        use CloneNode::*;
        match (self, other) {
            (Undefined, Undefined) | (Null, Null) => true,
            (Bool(a), Bool(b)) | (BoolObject(a), BoolObject(b)) => a == b,
            (Number(a), Number(b)) | (Date(a), Date(b)) | (NumberObject(a), NumberObject(b)) => {
                a.to_bits() == b.to_bits()
            }
            (BigInt(a), BigInt(b))
            | (Str(a), Str(b))
            | (StringObject(a), StringObject(b))
            | (BigIntObject(a), BigIntObject(b)) => a == b,
            (
                RegExp {
                    source: s1,
                    flags: f1,
                },
                RegExp {
                    source: s2,
                    flags: f2,
                },
            ) => s1 == s2 && f1 == f2,
            (ArrayBuffer(a), ArrayBuffer(b)) => a == b,
            // SAB/Memory: igualdade é identidade do backing
            // (mesmo ponteiro base), não conteúdo.
            (SharedArrayBuffer(a), SharedArrayBuffer(b)) => {
                std::ptr::eq(a.as_ptr(), b.as_ptr()) && a.max_byte_length() == b.max_byte_length()
            }
            (WasmMemory(a), WasmMemory(b)) => Arc::ptr_eq(a, b),
            (
                TypedArray {
                    kind: k1,
                    buffer: b1,
                    byte_offset: o1,
                    length: l1,
                },
                TypedArray {
                    kind: k2,
                    buffer: b2,
                    byte_offset: o2,
                    length: l2,
                },
            ) => k1 == k2 && b1 == b2 && o1 == o2 && l1 == l2,
            (
                DataView {
                    buffer: b1,
                    byte_offset: o1,
                    byte_length: l1,
                },
                DataView {
                    buffer: b2,
                    byte_offset: o2,
                    byte_length: l2,
                },
            ) => b1 == b2 && o1 == o2 && l1 == l2,
            (
                Array {
                    items: i1,
                    props: p1,
                },
                Array {
                    items: i2,
                    props: p2,
                },
            ) => i1 == i2 && p1 == p2,
            (Object(a), Object(b)) => a == b,
            (Map(a), Map(b)) => a == b,
            (Set(a), Set(b)) => a == b,
            (
                Error {
                    name: n1,
                    message: m1,
                },
                Error {
                    name: n2,
                    message: m2,
                },
            ) => n1 == n2 && m1 == m2,
            (
                Blob {
                    mime: t1,
                    bytes: b1,
                },
                Blob {
                    mime: t2,
                    bytes: b2,
                },
            ) => t1 == t2 && b1 == b2,
            (
                File {
                    name: n1,
                    mime: t1,
                    last_modified: l1,
                    bytes: b1,
                },
                File {
                    name: n2,
                    mime: t2,
                    last_modified: l2,
                    bytes: b2,
                },
            ) => n1 == n2 && t1 == t2 && l1.to_bits() == l2.to_bits() && b1 == b2,
            (MessagePort(a), MessagePort(b)) | (OffscreenCanvas(a), OffscreenCanvas(b)) => a == b,
            _ => false,
        }
    }
}

impl PartialEq for StructuredClone {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.nodes == other.nodes
    }
}

impl CloneNode {
    fn children(&self, out: &mut Vec<NodeId>) {
        match self {
            CloneNode::TypedArray { buffer, .. } | CloneNode::DataView { buffer, .. } => {
                out.push(*buffer)
            }
            CloneNode::Array { items, props } => {
                out.extend(items.iter().flatten());
                out.extend(props.iter().map(|(_, v)| *v));
            }
            CloneNode::Object(props) => out.extend(props.iter().map(|(_, v)| *v)),
            CloneNode::Map(pairs) => {
                for (k, v) in pairs {
                    out.push(*k);
                    out.push(*v);
                }
            }
            CloneNode::Set(items) => out.extend(items.iter().copied()),
            _ => {}
        }
    }
}

/// Valor clonado completo: grafo + raiz. `Send` (cruza threads) e
/// persistível via [`StructuredClone::encode`].
#[derive(Debug, Clone)]
pub struct StructuredClone {
    nodes: Vec<CloneNode>,
    root: NodeId,
}

impl StructuredClone {
    /// Grafo de um único nó primitivo.
    pub fn from_node(node: CloneNode) -> Self {
        StructuredClone {
            nodes: vec![node],
            root: 0,
        }
    }

    pub fn undefined() -> Self {
        Self::from_node(CloneNode::Undefined)
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn nodes(&self) -> &[CloneNode] {
        &self.nodes
    }

    pub fn node(&self, id: NodeId) -> Option<&CloneNode> {
        self.nodes.get(id as usize)
    }

    pub fn root_node(&self) -> &CloneNode {
        // Invariante: root sempre válido (construção validada).
        match self.nodes.get(self.root as usize) {
            Some(node) => node,
            None => &CloneNode::Undefined,
        }
    }

    pub(crate) fn node_mut(&mut self, id: NodeId) -> Option<&mut CloneNode> {
        self.nodes.get_mut(id as usize)
    }

    pub(crate) fn push_node(&mut self, node: CloneNode) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(node);
        id
    }

    pub(crate) fn set_root_for_key(&mut self, root: NodeId) {
        if (root as usize) < self.nodes.len() {
            self.root = root;
        }
    }

    /// Id do nó no fim de um caminho de propriedades (keyPath).
    pub(crate) fn path_node_id(&self, path: &[&str]) -> Option<NodeId> {
        let mut current = self.root;
        for key in path {
            let Some(CloneNode::Object(props)) = self.node(current) else {
                return None;
            };
            current = props.iter().find(|(k, _)| k == key).map(|(_, v)| *v)?;
        }
        Some(current)
    }

    /// Segue um caminho de propriedades (`a.b.c`) a partir da raiz;
    /// usado pelo keyPath do IndexedDB. Só atravessa objetos simples.
    pub fn get_path(&self, path: &[&str]) -> Option<&CloneNode> {
        let mut current = self.root_node();
        for key in path {
            let CloneNode::Object(props) = current else {
                return None;
            };
            let id = props.iter().find(|(k, _)| k == key).map(|(_, v)| *v)?;
            current = self.node(id)?;
        }
        Some(current)
    }

    /// Valida tetos e integridade do grafo (refs, flags, tamanhos).
    pub fn validate(&self, limits: &CloneLimits) -> CloneResult<()> {
        if self.nodes.is_empty() || self.root as usize >= self.nodes.len() {
            return Err(CloneError::Invalid("raiz fora do grafo".into()));
        }
        if self.nodes.len() > limits.max_nodes {
            return Err(CloneError::TooLarge(format!(
                "{} nós (máx {})",
                self.nodes.len(),
                limits.max_nodes
            )));
        }
        let mut total: usize = 0;
        let mut children = Vec::new();
        for node in &self.nodes {
            children.clear();
            node.children(&mut children);
            for child in &children {
                if *child as usize >= self.nodes.len() {
                    return Err(CloneError::Invalid("referência fora do grafo".into()));
                }
            }
            total = total.saturating_add(node_estimated_bytes(node, limits)?);
            if total > limits.max_encoded_bytes {
                return Err(CloneError::TooLarge(format!(
                    "valor acima de {} bytes",
                    limits.max_encoded_bytes
                )));
            }
        }
        if self.depth() > limits.max_depth {
            return Err(CloneError::TooLarge(format!(
                "profundidade acima de {}",
                limits.max_depth
            )));
        }
        Ok(())
    }

    /// Profundidade do grafo a partir da raiz (ciclos não contam duas
    /// vezes no mesmo caminho). Iterativo: grafo hostil não estoura a
    /// pilha Rust.
    pub fn depth(&self) -> usize {
        // DFS com estado: (nó, próximo filho a visitar).
        let mut best = 0usize;
        let mut on_path: Vec<NodeId> = Vec::new();
        let mut stack: Vec<(NodeId, Vec<NodeId>, usize)> = Vec::new();
        let mut root_children = Vec::new();
        if let Some(node) = self.node(self.root) {
            node.children(&mut root_children);
        }
        stack.push((self.root, root_children, 0));
        on_path.push(self.root);
        while !stack.is_empty() {
            best = best.max(stack.len());
            let child = {
                let Some((_, children, idx)) = stack.last_mut() else {
                    break;
                };
                if *idx >= children.len() {
                    stack.pop();
                    on_path.pop();
                    continue;
                }
                let child = children[*idx];
                *idx += 1;
                child
            };
            if on_path.contains(&child) {
                continue;
            }
            let mut grandchildren = Vec::new();
            if let Some(node) = self.node(child) {
                node.children(&mut grandchildren);
            }
            stack.push((child, grandchildren, 0));
            on_path.push(child);
            // Grafo patológico (cadeia maior que os nós) é impossível
            // sem repetir nó no caminho, então isto é só cinto extra.
            if stack.len() > self.nodes.len() + 1 {
                break;
            }
        }
        best
    }
}

fn check_string(s: &str, limits: &CloneLimits) -> CloneResult<()> {
    if s.len() > limits.max_string_bytes {
        return Err(CloneError::TooLarge(format!(
            "string de {} bytes (máx {})",
            s.len(),
            limits.max_string_bytes
        )));
    }
    Ok(())
}

fn check_bigint(s: &str) -> CloneResult<()> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
        || s == "-0"
    {
        return Err(CloneError::Invalid(format!("BigInt não-canônico: {s:?}")));
    }
    Ok(())
}

fn node_estimated_bytes(node: &CloneNode, limits: &CloneLimits) -> CloneResult<usize> {
    let container = |n: usize| -> CloneResult<usize> {
        if n > limits.max_container_items {
            Err(CloneError::TooLarge(format!(
                "container com {n} itens (máx {})",
                limits.max_container_items
            )))
        } else {
            Ok(8 + n.saturating_mul(8))
        }
    };
    Ok(match node {
        CloneNode::Undefined | CloneNode::Null | CloneNode::Bool(_) | CloneNode::BoolObject(_) => 2,
        CloneNode::Number(_) | CloneNode::Date(_) | CloneNode::NumberObject(_) => 10,
        CloneNode::BigInt(s) | CloneNode::BigIntObject(s) => {
            check_bigint(s)?;
            check_string(s, limits)?;
            8 + s.len()
        }
        CloneNode::Str(s) | CloneNode::StringObject(s) => {
            check_string(s, limits)?;
            8 + s.len()
        }
        CloneNode::RegExp { source, flags } => {
            check_string(source, limits)?;
            let mut seen = [false; 128];
            for b in flags.bytes() {
                if !matches!(b, b'd' | b'g' | b'i' | b'm' | b's' | b'u' | b'v' | b'y')
                    || seen[b as usize]
                {
                    return Err(CloneError::Invalid(format!("flags de RegExp: {flags:?}")));
                }
                seen[b as usize] = true;
            }
            if flags.contains('u') && flags.contains('v') {
                return Err(CloneError::Invalid("flags u+v juntas".into()));
            }
            16 + source.len() + flags.len()
        }
        CloneNode::ArrayBuffer(bytes) => {
            if bytes.len() > limits.max_buffer_bytes {
                return Err(CloneError::TooLarge(format!(
                    "ArrayBuffer de {} bytes (máx {})",
                    bytes.len(),
                    limits.max_buffer_bytes
                )));
            }
            8 + bytes.len()
        }
        CloneNode::TypedArray { .. } | CloneNode::DataView { .. } => 24,
        CloneNode::Array { items, props } => {
            let mut n = container(items.len())? + container(props.len())?;
            for (k, _) in props {
                check_string(k, limits)?;
                n += k.len();
            }
            n
        }
        CloneNode::Object(props) => {
            let mut n = container(props.len())?;
            for (k, _) in props {
                check_string(k, limits)?;
                n += k.len();
            }
            n
        }
        CloneNode::Map(pairs) => container(pairs.len())?,
        CloneNode::Set(items) => container(items.len())?,
        CloneNode::Error { name, message } => {
            check_string(name, limits)?;
            check_string(message, limits)?;
            16 + name.len() + message.len()
        }
        CloneNode::Blob { mime, bytes } => {
            check_string(mime, limits)?;
            if bytes.len() > limits.max_buffer_bytes {
                return Err(CloneError::TooLarge(format!(
                    "Blob de {} bytes",
                    bytes.len()
                )));
            }
            16 + mime.len() + bytes.len()
        }
        CloneNode::File {
            name, mime, bytes, ..
        } => {
            check_string(name, limits)?;
            check_string(mime, limits)?;
            if bytes.len() > limits.max_buffer_bytes {
                return Err(CloneError::TooLarge(format!(
                    "File de {} bytes",
                    bytes.len()
                )));
            }
            24 + name.len() + mime.len() + bytes.len()
        }
        CloneNode::MessagePort(_) | CloneNode::OffscreenCanvas(_) => 8,
        // SAB/Memory shared não copiam bytes: o custo do nó é o
        // handle. Contar o comprimento barraria postMessage de
        // memória WASM > teto do codec sem proteger nada (a
        // alocação já existe e é teto do dono dela).
        CloneNode::SharedArrayBuffer(_) | CloneNode::WasmMemory(_) => 32,
    })
}

// ---------------------------------------------------------------------------
// Binário próprio: "TGSC" + versão(1) + varints LEB128. Sem serde: o
// formato é estável entre versões do cliente e o decode valida cada
// comprimento contra os bytes restantes ANTES de alocar.
// ---------------------------------------------------------------------------

const MAGIC: &[u8; 4] = b"TGSC";
const VERSION: u8 = 1;

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn byte(&mut self) -> CloneResult<u8> {
        let b = self
            .data
            .get(self.pos)
            .copied()
            .ok_or_else(|| CloneError::Invalid("fim inesperado".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn varint(&mut self) -> CloneResult<u64> {
        let mut value: u64 = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(CloneError::Invalid("varint estoura u64".into()));
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(CloneError::Invalid("varint longo demais".into()))
    }

    fn count(&mut self, max: usize, what: &str) -> CloneResult<usize> {
        let n = self.varint()?;
        // Cada item custa pelo menos 1 byte no binário: contagem maior
        // que os bytes restantes é mentira, recusa sem alocar.
        if n > max as u64 || n > self.remaining() as u64 {
            return Err(CloneError::TooLarge(format!(
                "{what}: {n} itens implausíveis"
            )));
        }
        Ok(n as usize)
    }

    fn bytes(&mut self, max: usize) -> CloneResult<Vec<u8>> {
        let len = self.varint()?;
        if len > max as u64 || len > self.remaining() as u64 {
            return Err(CloneError::TooLarge(format!(
                "bloco de {len} bytes implausível"
            )));
        }
        let len = len as usize;
        let slice = self
            .data
            .get(self.pos..self.pos + len)
            .ok_or_else(|| CloneError::Invalid("bloco truncado".into()))?;
        self.pos += len;
        Ok(slice.to_vec())
    }

    fn string(&mut self, limits: &CloneLimits) -> CloneResult<String> {
        let bytes = self.bytes(limits.max_string_bytes)?;
        String::from_utf8(bytes).map_err(|_| CloneError::Invalid("string não é UTF-8".into()))
    }

    fn f64(&mut self) -> CloneResult<f64> {
        let slice = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| CloneError::Invalid("f64 truncado".into()))?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(slice);
        self.pos += 8;
        Ok(f64::from_bits(u64::from_le_bytes(buf)))
    }

    fn node_id(&mut self) -> CloneResult<NodeId> {
        let id = self.varint()?;
        u32::try_from(id).map_err(|_| CloneError::Invalid("NodeId grande demais".into()))
    }
}

impl StructuredClone {
    /// Serializa (validando antes). Formato versionado `TGSC1`.
    pub fn encode(&self, limits: &CloneLimits) -> CloneResult<Vec<u8>> {
        self.validate(limits)?;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        put_varint(&mut out, self.nodes.len() as u64);
        put_varint(&mut out, u64::from(self.root));
        for node in &self.nodes {
            encode_node(&mut out, node)?;
        }
        if out.len() > limits.max_encoded_bytes {
            return Err(CloneError::TooLarge(format!(
                "binário de {} bytes (máx {})",
                out.len(),
                limits.max_encoded_bytes
            )));
        }
        Ok(out)
    }

    /// Desserializa com tetos; qualquer inconsistência é erro, nunca
    /// alocação proporcional a um comprimento mentiroso.
    pub fn decode(data: &[u8], limits: &CloneLimits) -> CloneResult<Self> {
        if data.len() > limits.max_encoded_bytes {
            return Err(CloneError::TooLarge(format!(
                "binário de {} bytes (máx {})",
                data.len(),
                limits.max_encoded_bytes
            )));
        }
        let mut reader = Reader { data, pos: 0 };
        let mut head = [0u8; 5];
        for slot in &mut head {
            *slot = reader.byte()?;
        }
        if &head[..4] != MAGIC || head[4] != VERSION {
            return Err(CloneError::Invalid("magic/versão desconhecidos".into()));
        }
        let node_count = reader.count(limits.max_nodes, "nós")?;
        if node_count == 0 {
            return Err(CloneError::Invalid("grafo vazio".into()));
        }
        let root = reader.node_id()?;
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            nodes.push(decode_node(&mut reader, limits)?);
        }
        if reader.remaining() != 0 {
            return Err(CloneError::Invalid("bytes sobrando no fim".into()));
        }
        let clone = StructuredClone { nodes, root };
        clone.validate(limits)?;
        Ok(clone)
    }
}

fn encode_node(out: &mut Vec<u8>, node: &CloneNode) -> CloneResult<()> {
    match node {
        CloneNode::Undefined => out.push(0),
        CloneNode::Null => out.push(1),
        CloneNode::Bool(false) => out.push(2),
        CloneNode::Bool(true) => out.push(3),
        CloneNode::Number(n) => {
            out.push(4);
            out.extend_from_slice(&n.to_bits().to_le_bytes());
        }
        CloneNode::BigInt(s) => {
            out.push(5);
            put_str(out, s);
        }
        CloneNode::Str(s) => {
            out.push(6);
            put_str(out, s);
        }
        CloneNode::Date(ms) => {
            out.push(7);
            out.extend_from_slice(&ms.to_bits().to_le_bytes());
        }
        CloneNode::RegExp { source, flags } => {
            out.push(8);
            put_str(out, source);
            put_str(out, flags);
        }
        CloneNode::ArrayBuffer(bytes) => {
            out.push(9);
            put_bytes(out, bytes);
        }
        CloneNode::TypedArray {
            kind,
            buffer,
            byte_offset,
            length,
        } => {
            out.push(10);
            out.push(kind.tag());
            put_varint(out, u64::from(*buffer));
            put_varint(out, *byte_offset as u64);
            put_varint(out, *length as u64);
        }
        CloneNode::DataView {
            buffer,
            byte_offset,
            byte_length,
        } => {
            out.push(11);
            put_varint(out, u64::from(*buffer));
            put_varint(out, *byte_offset as u64);
            put_varint(out, *byte_length as u64);
        }
        CloneNode::Array { items, props } => {
            out.push(12);
            put_varint(out, items.len() as u64);
            for item in items {
                match item {
                    None => out.push(0),
                    Some(id) => {
                        out.push(1);
                        put_varint(out, u64::from(*id));
                    }
                }
            }
            put_varint(out, props.len() as u64);
            for (k, v) in props {
                put_str(out, k);
                put_varint(out, u64::from(*v));
            }
        }
        CloneNode::Object(props) => {
            out.push(13);
            put_varint(out, props.len() as u64);
            for (k, v) in props {
                put_str(out, k);
                put_varint(out, u64::from(*v));
            }
        }
        CloneNode::Map(pairs) => {
            out.push(14);
            put_varint(out, pairs.len() as u64);
            for (k, v) in pairs {
                put_varint(out, u64::from(*k));
                put_varint(out, u64::from(*v));
            }
        }
        CloneNode::Set(items) => {
            out.push(15);
            put_varint(out, items.len() as u64);
            for id in items {
                put_varint(out, u64::from(*id));
            }
        }
        CloneNode::Error { name, message } => {
            out.push(16);
            put_str(out, name);
            put_str(out, message);
        }
        CloneNode::BoolObject(b) => {
            out.push(17);
            out.push(u8::from(*b));
        }
        CloneNode::NumberObject(n) => {
            out.push(18);
            out.extend_from_slice(&n.to_bits().to_le_bytes());
        }
        CloneNode::StringObject(s) => {
            out.push(19);
            put_str(out, s);
        }
        CloneNode::BigIntObject(s) => {
            out.push(20);
            put_str(out, s);
        }
        CloneNode::Blob { mime, bytes } => {
            out.push(21);
            put_str(out, mime);
            put_bytes(out, bytes);
        }
        CloneNode::File {
            name,
            mime,
            last_modified,
            bytes,
        } => {
            out.push(22);
            put_str(out, name);
            put_str(out, mime);
            out.extend_from_slice(&last_modified.to_bits().to_le_bytes());
            put_bytes(out, bytes);
        }
        CloneNode::MessagePort(_) | CloneNode::OffscreenCanvas(_) => {
            return Err(CloneError::DataClone(
                "MessagePort/OffscreenCanvas não é persistível".into(),
            ));
        }
        CloneNode::SharedArrayBuffer(_) | CloneNode::WasmMemory(_) => {
            return Err(CloneError::DataClone(
                "SharedArrayBuffer/WebAssembly.Memory shared não é persistível \
                 (compartilhar não serializa; IndexedDB recusa)"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn decode_node(reader: &mut Reader<'_>, limits: &CloneLimits) -> CloneResult<CloneNode> {
    let tag = reader.byte()?;
    Ok(match tag {
        0 => CloneNode::Undefined,
        1 => CloneNode::Null,
        2 => CloneNode::Bool(false),
        3 => CloneNode::Bool(true),
        4 => CloneNode::Number(reader.f64()?),
        5 => CloneNode::BigInt(reader.string(limits)?),
        6 => CloneNode::Str(reader.string(limits)?),
        7 => CloneNode::Date(reader.f64()?),
        8 => CloneNode::RegExp {
            source: reader.string(limits)?,
            flags: reader.string(limits)?,
        },
        9 => CloneNode::ArrayBuffer(reader.bytes(limits.max_buffer_bytes)?),
        10 => {
            let kind = TypedArrayKind::from_tag(reader.byte()?)
                .ok_or_else(|| CloneError::Invalid("TypedArrayKind desconhecido".into()))?;
            CloneNode::TypedArray {
                kind,
                buffer: reader.node_id()?,
                byte_offset: usize::try_from(reader.varint()?)
                    .map_err(|_| CloneError::Invalid("byte_offset grande".into()))?,
                length: usize::try_from(reader.varint()?)
                    .map_err(|_| CloneError::Invalid("length grande".into()))?,
            }
        }
        11 => CloneNode::DataView {
            buffer: reader.node_id()?,
            byte_offset: usize::try_from(reader.varint()?)
                .map_err(|_| CloneError::Invalid("byte_offset grande".into()))?,
            byte_length: usize::try_from(reader.varint()?)
                .map_err(|_| CloneError::Invalid("byte_length grande".into()))?,
        },
        12 => {
            let count = reader.count(limits.max_container_items, "array")?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(match reader.byte()? {
                    0 => None,
                    1 => Some(reader.node_id()?),
                    _ => return Err(CloneError::Invalid("marcador de buraco inválido".into())),
                });
            }
            let prop_count = reader.count(limits.max_container_items, "props")?;
            let mut props = Vec::with_capacity(prop_count);
            for _ in 0..prop_count {
                props.push((reader.string(limits)?, reader.node_id()?));
            }
            CloneNode::Array { items, props }
        }
        13 => {
            let count = reader.count(limits.max_container_items, "objeto")?;
            let mut props = Vec::with_capacity(count);
            for _ in 0..count {
                props.push((reader.string(limits)?, reader.node_id()?));
            }
            CloneNode::Object(props)
        }
        14 => {
            let count = reader.count(limits.max_container_items, "map")?;
            let mut pairs = Vec::with_capacity(count);
            for _ in 0..count {
                pairs.push((reader.node_id()?, reader.node_id()?));
            }
            CloneNode::Map(pairs)
        }
        15 => {
            let count = reader.count(limits.max_container_items, "set")?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(reader.node_id()?);
            }
            CloneNode::Set(items)
        }
        16 => CloneNode::Error {
            name: reader.string(limits)?,
            message: reader.string(limits)?,
        },
        17 => CloneNode::BoolObject(reader.byte()? != 0),
        18 => CloneNode::NumberObject(reader.f64()?),
        19 => CloneNode::StringObject(reader.string(limits)?),
        20 => CloneNode::BigIntObject(reader.string(limits)?),
        21 => CloneNode::Blob {
            mime: reader.string(limits)?,
            bytes: reader.bytes(limits.max_buffer_bytes)?,
        },
        22 => CloneNode::File {
            name: reader.string(limits)?,
            mime: reader.string(limits)?,
            last_modified: reader.f64()?,
            bytes: reader.bytes(limits.max_buffer_bytes)?,
        },
        _ => return Err(CloneError::Invalid(format!("tag desconhecida {tag}"))),
    })
}

// ---------------------------------------------------------------------------
// Transfer: MessagePort / OffscreenCanvas / ArrayBuffer detached
// ---------------------------------------------------------------------------

/// Mensagens pendentes por MessagePort (anti-flood; cheia descarta).
pub const MAX_PORT_MESSAGES: usize = 64;
/// Ports vivos por contexto (registry).
pub const MAX_PORTS_PER_CONTEXT: usize = 256;

/// Estado transferível de um OffscreenCanvas (ops 2D registradas,
/// sem raster — ver doc do módulo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasTransfer {
    pub width: u32,
    pub height: u32,
    /// Ops 2D registradas pelo shim (`["fillRect",1,2,3,4]` JSON).
    pub ops: Vec<String>,
}

/// Uma ponta de MessageChannel. `Send`: cruza threads dentro de um
/// [`TransferMessage`] (página <-> Worker, port dentro de port).
pub struct PortEndpoint {
    tx: SyncSender<TransferMessage>,
    rx: Receiver<TransferMessage>,
}

impl std::fmt::Debug for PortEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PortEndpoint")
    }
}

impl PortEndpoint {
    /// Par entangled (port1 <-> port2 de um MessageChannel).
    pub fn pair() -> (Self, Self) {
        let (tx1, rx1) = std::sync::mpsc::sync_channel(MAX_PORT_MESSAGES);
        let (tx2, rx2) = std::sync::mpsc::sync_channel(MAX_PORT_MESSAGES);
        (
            PortEndpoint { tx: tx1, rx: rx2 },
            PortEndpoint { tx: tx2, rx: rx1 },
        )
    }

    /// Envia sem bloquear; fila cheia ou outra ponta fechada
    /// devolve a mensagem (o chamador descarta, como a spec faz com
    /// port neutered/fechado).
    pub fn try_send(&self, message: TransferMessage) -> Result<(), TransferMessage> {
        self.tx.try_send(message).map_err(|e| match e {
            std::sync::mpsc::TrySendError::Full(m)
            | std::sync::mpsc::TrySendError::Disconnected(m) => m,
        })
    }
}

/// Valor clonado + transferíveis que viajam ao lado do grafo.
/// Nós `MessagePort(i)`/`OffscreenCanvas(i)` indexam `ports`/
/// `canvases`. É o payload de postMessage (Worker e MessagePort).
pub struct TransferMessage {
    pub clone: StructuredClone,
    pub ports: Vec<PortEndpoint>,
    pub canvases: Vec<CanvasTransfer>,
}

impl std::fmt::Debug for TransferMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferMessage")
            .field("clone", &self.clone)
            .field("ports", &self.ports.len())
            .field("canvases", &self.canvases)
            .finish()
    }
}

impl TransferMessage {
    pub fn from_clone(clone: StructuredClone) -> Self {
        TransferMessage {
            clone,
            ports: Vec::new(),
            canvases: Vec::new(),
        }
    }

    /// Reconstrói o valor neste contexto: registra os ports no
    /// registry local (ids novos), cria os shells JS e devolve
    /// `(data, ports_do_evento)` para o `event.ports` do dispatch.
    pub fn materialize(
        self,
        ctx: &mut Context,
        registry: &SharedPortRegistry,
    ) -> CloneResult<(JsValue, Vec<JsValue>)> {
        let mut port_shells = Vec::with_capacity(self.ports.len());
        let mut registered: Vec<u64> = Vec::new();
        for endpoint in self.ports {
            let Some(id) = registry.borrow_mut().register(endpoint) else {
                for id in registered {
                    registry.borrow_mut().close(id);
                }
                return Err(CloneError::TooLarge(format!(
                    "mais de {MAX_PORTS_PER_CONTEXT} ports"
                )));
            };
            registered.push(id);
            match make_port_shell(ctx, id) {
                Ok(shell) => port_shells.push(shell),
                Err(e) => {
                    for id in registered {
                        registry.borrow_mut().close(id);
                    }
                    return Err(e);
                }
            }
        }
        let mut canvas_shells = Vec::with_capacity(self.canvases.len());
        for canvas in &self.canvases {
            canvas_shells.push(make_canvas_shell(ctx, canvas)?);
        }
        let value = self
            .clone
            .to_js_with_shells(ctx, &port_shells, &canvas_shells)?;
        Ok((value, port_shells))
    }
}

/// Ports vivos de um contexto (página ou Worker). O token impede
/// forjar um port de outro contexto com `{_tg_port_id: N}`: o shell
/// carrega o token do registry que o criou e a extração confere.
pub struct PortRegistry {
    token: u64,
    next_id: u64,
    ports: HashMap<u64, PortEndpoint>,
    started: std::collections::HashSet<u64>,
}

/// Handle do registry (thread do contexto; endpoints são `Send` e
/// saem dele ao serem transferidos).
pub type SharedPortRegistry = Rc<RefCell<PortRegistry>>;

impl Default for PortRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PortRegistry {
    pub fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
        let seq = SEQ.fetch_add(0x2545_f491_4f6c_dd1d, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        PortRegistry {
            token: (seq ^ nanos ^ u64::from(std::process::id()).rotate_left(32))
                & ((1u64 << 53) - 1)
                | 1,
            next_id: 1,
            ports: HashMap::new(),
            started: std::collections::HashSet::new(),
        }
    }

    pub fn into_shared(self) -> SharedPortRegistry {
        Rc::new(RefCell::new(self))
    }

    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn len(&self) -> usize {
        self.ports.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }

    pub fn contains(&self, id: u64) -> bool {
        self.ports.contains_key(&id)
    }

    /// Registra um endpoint (MessageChannel novo ou transferido).
    /// `None` = teto atingido (endpoint devolvido via drop).
    pub fn register(&mut self, endpoint: PortEndpoint) -> Option<u64> {
        if self.ports.len() >= MAX_PORTS_PER_CONTEXT {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.ports.insert(id, endpoint);
        Some(id)
    }

    /// Extrai o endpoint para transfer (neuter do lado de cá).
    pub fn take(&mut self, id: u64) -> Option<PortEndpoint> {
        self.started.remove(&id);
        self.ports.remove(&id)
    }

    /// `port.close()`: endpoint some; a outra ponta passa a descartar.
    pub fn close(&mut self, id: u64) {
        self.started.remove(&id);
        self.ports.remove(&id);
    }

    /// `port.start()` / atribuir `onmessage`.
    pub fn start(&mut self, id: u64) {
        if self.ports.contains_key(&id) {
            self.started.insert(id);
        }
    }

    /// `port.postMessage`: `false` = port fechado/neutered/fila cheia
    /// (descarta em silêncio, como a spec).
    pub fn post(&self, id: u64, message: TransferMessage) -> bool {
        match self.ports.get(&id) {
            Some(endpoint) => endpoint.try_send(message).is_ok(),
            None => false,
        }
    }

    /// Drena mensagens dos ports started (sem bloquear).
    fn drain_started(&mut self, budget: usize) -> Vec<(u64, TransferMessage)> {
        let mut out = Vec::new();
        let started: Vec<u64> = self.started.iter().copied().collect();
        for id in started {
            let Some(endpoint) = self.ports.get(&id) else {
                continue;
            };
            while out.len() < budget {
                match endpoint.rx.try_recv() {
                    Ok(message) => out.push((id, message)),
                    Err(_) => break,
                }
            }
            if out.len() >= budget {
                break;
            }
        }
        out
    }
}

thread_local! {
    /// Registry do contexto instalado nesta thread. Liga
    /// `install_structured_clone` (que cria) a
    /// `install_worker_globals` (que reutiliza) sem mudar a ordem de
    /// instalação do engine; instalações explícitas com registry
    /// próprio também publicam aqui. Só é lido na instalação e em
    /// `deliver_event` — os natives capturam o `Rc` direto.
    static CURRENT_REGISTRY: RefCell<Option<SharedPortRegistry>> =
        const { RefCell::new(None) };
}

/// Registry corrente desta thread (cria e publica se não houver).
pub fn current_port_registry() -> SharedPortRegistry {
    CURRENT_REGISTRY.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(registry) = slot.as_ref() {
            return Rc::clone(registry);
        }
        let registry = PortRegistry::new().into_shared();
        *slot = Some(Rc::clone(&registry));
        registry
    })
}

/// Hook que reconstrói um `WebAssembly.Memory` shared no contexto
/// destino a partir do `Arc<SharedMemory>` do nó clonado.
/// Instalado por `crate::wasm::install_webassembly` (o dono do
/// registro de memórias daquele contexto).
pub(crate) type WasmMemoryHook =
    Rc<dyn Fn(&mut Context, Arc<SharedMemory>) -> CloneResult<JsValue>>;

/// Propriedade (não-enumerável) que carrega o token opaco de uma
/// memória shared no objeto JS `WebAssembly.Memory`. O shim de
/// `wasm.rs` grava o mesmo nome; o registro token -> memória vive
/// lá ([`crate::wasm::shared_memory_for_token`]).
pub(crate) const WASM_MEMORY_TOKEN_PROP: &str = "__tg_wasm_memory_token";

thread_local! {
    /// Hooks de memória WASM por contexto desta thread, chaveados
    /// pelo token de contexto que `install_webassembly` grava no
    /// global (`__tg_wasm_ctx_token`). Mapa (não slot único) p/
    /// dois contextos na mesma thread não adotarem a memória no
    /// registro um do outro; contexto sem WebAssembly não tem
    /// hook e o clone de Memory nele é `DataCloneError`.
    static WASM_MEMORY_HOOKS: RefCell<HashMap<String, WasmMemoryHook>> =
        RefCell::new(HashMap::new());
}

/// Registra o hook de reconstrução de `WebAssembly.Memory` shared
/// do contexto identificado por `context_token`.
pub(crate) fn register_wasm_memory_hook(context_token: &str, hook: WasmMemoryHook) {
    WASM_MEMORY_HOOKS.with(|hooks| {
        hooks.borrow_mut().insert(context_token.to_string(), hook);
    });
}

fn wasm_memory_hook(ctx: &mut Context) -> Option<WasmMemoryHook> {
    let global = ctx.global_object();
    let token = global.get(js_string!("__tg_wasm_ctx_token"), ctx).ok()?;
    let JsValue::String(token) = token else {
        return None;
    };
    let token = token.to_std_string_lossy();
    WASM_MEMORY_HOOKS.with(|hooks| hooks.borrow().get(&token).cloned())
}

fn set_current_port_registry(registry: &SharedPortRegistry) {
    CURRENT_REGISTRY.with(|slot| {
        *slot.borrow_mut() = Some(Rc::clone(registry));
    });
}

/// Entrega mensagens pendentes dos MessagePorts started deste
/// contexto (chamar no tick do host, ao lado da entrega de eventos
/// de Worker). Devolve quantas entregou; erro de handler vira
/// `Err` depois de entregar as demais do lote.
pub fn poll_message_ports(
    ctx: &mut Context,
    registry: &SharedPortRegistry,
) -> Result<usize, String> {
    let mut delivered = 0usize;
    let mut first_error: Option<String> = None;
    // Lotes: handler pode postar de volta; teto evita starvation.
    for _ in 0..16 {
        let batch = registry.borrow_mut().drain_started(64);
        if batch.is_empty() {
            break;
        }
        for (id, message) in batch {
            delivered += 1;
            let (data, ports) = match message.materialize(ctx, registry) {
                Ok(pair) => pair,
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e.to_string());
                    }
                    continue;
                }
            };
            if let Err(e) = dispatch_port_event(ctx, id, data, ports) {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(delivered),
    }
}

fn call_global(ctx: &mut Context, name: &str, args: &[JsValue]) -> CloneResult<JsValue> {
    let global = ctx.global_object();
    let func = global.get(JsString::from(name), ctx).map_err(js_err)?;
    let Some(func) = func.as_object() else {
        return Err(CloneError::Js(format!(
            "{name} ausente (install_structured_clone não rodou neste contexto)"
        )));
    };
    func.call(&JsValue::undefined(), args, ctx).map_err(js_err)
}

fn make_port_shell(ctx: &mut Context, id: u64) -> CloneResult<JsValue> {
    call_global(ctx, "__tg_make_port", &[JsValue::from(id)])
}

fn make_canvas_shell(ctx: &mut Context, canvas: &CanvasTransfer) -> CloneResult<JsValue> {
    let ops = JsArray::new(ctx);
    for op in &canvas.ops {
        ops.push(JsValue::from(JsString::from(op.as_str())), ctx)
            .map_err(js_err)?;
    }
    call_global(
        ctx,
        "__tg_make_offscreen",
        &[
            JsValue::from(canvas.width),
            JsValue::from(canvas.height),
            JsValue::from(ops),
        ],
    )
}

fn dispatch_port_event(
    ctx: &mut Context,
    id: u64,
    data: JsValue,
    ports: Vec<JsValue>,
) -> Result<(), String> {
    let ports_array = JsArray::new(ctx);
    for port in ports {
        ports_array.push(port, ctx).map_err(|e| e.to_string())?;
    }
    let result = call_global(
        ctx,
        "__tg_port_dispatch",
        &[JsValue::from(id), data, JsValue::from(ports_array)],
    )
    .map_err(|e| e.to_string())?;
    match value_string(&result) {
        Some(message) if !message.is_empty() => Err(message),
        _ => Ok(()),
    }
}

/// O objeto está na cadeia de protótipos do global `name`?
/// (Blob/File/MessagePort/OffscreenCanvas do shim.)
fn proto_chain_contains(ctx: &mut Context, obj: &JsObject, name: &str) -> bool {
    let global = ctx.global_object();
    let Ok(ctor) = global.get(JsString::from(name), ctx) else {
        return false;
    };
    let Some(ctor) = ctor.as_object() else {
        return false;
    };
    let Ok(proto) = ctor.get(js_string!("prototype"), ctx) else {
        return false;
    };
    let Some(proto) = proto.as_object().cloned() else {
        return false;
    };
    let mut current = obj.prototype();
    for _ in 0..16 {
        match current {
            Some(candidate) => {
                if JsObject::equals(&candidate, &proto) {
                    return true;
                }
                current = candidate.prototype();
            }
            None => return false,
        }
    }
    false
}

fn prop_u64(obj: &JsObject, key: &str, ctx: &mut Context) -> Option<u64> {
    let value = obj.get(JsString::from(key), ctx).ok()?;
    let n = value.as_number()?;
    if n >= 0.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0 {
        Some(n as u64)
    } else {
        None
    }
}

fn prop_bool(obj: &JsObject, key: &str, ctx: &mut Context) -> bool {
    obj.get(JsString::from(key), ctx)
        .map(|v| v.to_boolean())
        .unwrap_or(false)
}

/// Id do port se o objeto é um MessagePort vivo deste registry.
fn live_port_id(ctx: &mut Context, obj: &JsObject, registry: &SharedPortRegistry) -> Option<u64> {
    if !proto_chain_contains(ctx, obj, "MessagePort") || prop_bool(obj, "_tg_neutered", ctx) {
        return None;
    }
    let id = prop_u64(obj, "_tg_port_id", ctx)?;
    let token = prop_u64(obj, "_tg_port_token", ctx)?;
    let reg = registry.borrow();
    if token != reg.token() || !reg.contains(id) {
        return None;
    }
    Some(id)
}

/// Estado do canvas se o objeto é um OffscreenCanvas não-neutered.
fn live_canvas_state(ctx: &mut Context, obj: &JsObject) -> Option<CanvasTransfer> {
    if !proto_chain_contains(ctx, obj, "OffscreenCanvas") || prop_bool(obj, "_tg_neutered", ctx) {
        return None;
    }
    let width = prop_u64(obj, "width", ctx).unwrap_or(0).min(16_384) as u32;
    let height = prop_u64(obj, "height", ctx).unwrap_or(0).min(16_384) as u32;
    let mut ops = Vec::new();
    if let Ok(raw) = obj.get(js_string!("_ops"), ctx) {
        if let Some(array) = raw.as_object() {
            if let Ok(array) = JsArray::from_object(array.clone()) {
                let len = array.length(ctx).unwrap_or(0).min(65_536);
                let mut total = 0usize;
                for i in 0..len {
                    if let Ok(item) = array.at(i as i64, ctx) {
                        if let Some(op) = value_string(&item) {
                            total += op.len();
                            if op.len() <= 4096 && total <= 1024 * 1024 {
                                ops.push(op);
                            }
                        }
                    }
                }
            }
        }
    }
    Some(CanvasTransfer { width, height, ops })
}

fn normalize_mime(raw: &str) -> String {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() || !lowered.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        String::new()
    } else {
        lowered
    }
}

// ---------------------------------------------------------------------------
// Conversão Boa <-> grafo
// ---------------------------------------------------------------------------

fn js_err(e: boa_engine::JsError) -> CloneError {
    CloneError::Js(e.to_string())
}

fn value_string(value: &JsValue) -> Option<String> {
    match value {
        JsValue::String(s) => Some(s.to_std_string_lossy()),
        _ => None,
    }
}

/// `Object.prototype.toString.call(obj)` via intrinsics (a página pode
/// ter substituído o global `Object`, não o intrinsic).
fn object_tag(ctx: &mut Context, obj: &JsObject) -> CloneResult<String> {
    let proto = ctx.intrinsics().constructors().object().prototype();
    let to_string = proto.get(js_string!("toString"), ctx).map_err(js_err)?;
    let Some(func) = to_string.as_object() else {
        return Err(CloneError::Js("Object.prototype.toString ausente".into()));
    };
    let result = func
        .call(&JsValue::from(obj.clone()), &[], ctx)
        .map_err(js_err)?;
    value_string(&result).ok_or_else(|| CloneError::Js("tag não é string".into()))
}

/// Chaves próprias enumeráveis (`Object.keys` do intrinsic).
fn enumerable_keys(ctx: &mut Context, obj: &JsObject) -> CloneResult<Vec<String>> {
    let ctor = ctx.intrinsics().constructors().object().constructor();
    let keys_fn = ctor.get(js_string!("keys"), ctx).map_err(js_err)?;
    let Some(func) = keys_fn.as_object() else {
        return Err(CloneError::Js("Object.keys ausente".into()));
    };
    let result = func
        .call(&JsValue::undefined(), &[JsValue::from(obj.clone())], ctx)
        .map_err(js_err)?;
    let Some(array) = result.as_object() else {
        return Err(CloneError::Js("Object.keys não devolveu array".into()));
    };
    let array = JsArray::from_object(array.clone()).map_err(js_err)?;
    let len = array.length(ctx).map_err(js_err)?;
    let mut keys = Vec::new();
    for i in 0..len {
        let item = array.at(i as i64, ctx).map_err(js_err)?;
        if let Some(key) = value_string(&item) {
            keys.push(key);
        }
    }
    Ok(keys)
}

fn get_prop(ctx: &mut Context, obj: &JsObject, key: &str) -> CloneResult<JsValue> {
    obj.get(JsString::from(key), ctx).map_err(js_err)
}

/// Marca port/canvas como neutered no objeto JS do remetente.
fn neuter_object(ctx: &mut Context, obj: &JsObject, canvas: bool) {
    let _ = obj.set(js_string!("_tg_neutered"), JsValue::from(true), true, ctx);
    if canvas {
        let _ = obj.set(js_string!("width"), JsValue::from(0), true, ctx);
        let _ = obj.set(js_string!("height"), JsValue::from(0), true, ctx);
        let _ = obj.set(
            js_string!("_ops"),
            JsValue::from(JsArray::new(ctx)),
            true,
            ctx,
        );
    }
}

struct Encoder {
    nodes: Vec<CloneNode>,
    memo: Vec<(JsObject, NodeId)>,
    limits: CloneLimits,
    /// Transfer list validada (identidades); vazia = clone comum.
    transfer: Vec<JsObject>,
    /// Registry para validar MessagePorts (None = sem transfer).
    registry: Option<SharedPortRegistry>,
    /// Ids de ports referenciados no grafo, na ordem dos índices.
    port_ids: Vec<u64>,
    /// Estados de canvas referenciados no grafo, idem.
    canvas_states: Vec<CanvasTransfer>,
}

impl Encoder {
    fn in_transfer(&self, obj: &JsObject) -> bool {
        self.transfer.iter().any(|t| JsObject::equals(t, obj))
    }
}

impl Encoder {
    fn push(&mut self, node: CloneNode) -> CloneResult<NodeId> {
        if self.nodes.len() >= self.limits.max_nodes {
            return Err(CloneError::TooLarge(format!(
                "mais de {} nós",
                self.limits.max_nodes
            )));
        }
        let id = self.nodes.len() as NodeId;
        self.nodes.push(node);
        Ok(id)
    }

    fn encode(&mut self, ctx: &mut Context, value: &JsValue, depth: usize) -> CloneResult<NodeId> {
        if depth > self.limits.max_depth {
            return Err(CloneError::TooLarge(format!(
                "profundidade acima de {}",
                self.limits.max_depth
            )));
        }
        match value {
            JsValue::Undefined => self.push(CloneNode::Undefined),
            JsValue::Null => self.push(CloneNode::Null),
            JsValue::Boolean(b) => self.push(CloneNode::Bool(*b)),
            JsValue::Integer(i) => self.push(CloneNode::Number(f64::from(*i))),
            JsValue::Rational(n) => self.push(CloneNode::Number(*n)),
            JsValue::String(s) => {
                let s = s.to_std_string_lossy();
                check_string(&s, &self.limits)?;
                self.push(CloneNode::Str(s))
            }
            JsValue::BigInt(n) => {
                let s = n.to_string();
                check_string(&s, &self.limits)?;
                self.push(CloneNode::BigInt(s))
            }
            JsValue::Symbol(_) => Err(CloneError::DataClone("símbolo não é clonável".into())),
            JsValue::Object(obj) => self.encode_object(ctx, obj, depth),
        }
    }

    fn encode_object(
        &mut self,
        ctx: &mut Context,
        obj: &JsObject,
        depth: usize,
    ) -> CloneResult<NodeId> {
        if let Some((_, id)) = self
            .memo
            .iter()
            .find(|(seen, _)| JsObject::equals(seen, obj))
        {
            return Ok(*id);
        }
        if obj.is_callable() {
            return Err(CloneError::DataClone("função não é clonável".into()));
        }
        // Reserva o nó antes dos filhos: ciclo aponta para cá.
        let id = self.push(CloneNode::Undefined)?;
        self.memo.push((obj.clone(), id));
        let node = self.build_object_node(ctx, obj, depth)?;
        if let Some(slot) = self.nodes.get_mut(id as usize) {
            *slot = node;
        }
        Ok(id)
    }

    fn build_object_node(
        &mut self,
        ctx: &mut Context,
        obj: &JsObject,
        depth: usize,
    ) -> CloneResult<CloneNode> {
        // Tipos com wrapper tipado do Boa: checagem por slot interno,
        // não por tag (página não forja com Symbol.toStringTag).
        if obj.is_array() {
            return self.build_array(ctx, obj, depth);
        }
        if let Ok(date) = JsDate::from_object(obj.clone()) {
            let ms = date
                .get_time(ctx)
                .map_err(js_err)?
                .as_number()
                .unwrap_or(f64::NAN);
            return Ok(CloneNode::Date(ms));
        }
        if let Ok(regexp) = JsRegExp::from_object(obj.clone()) {
            let source = regexp.source(ctx).map_err(js_err)?;
            let flags = regexp.flags(ctx).map_err(js_err)?;
            check_string(&source, &self.limits)?;
            return Ok(CloneNode::RegExp { source, flags });
        }
        if let Ok(sab) = JsSharedArrayBuffer::from_object(obj.clone()) {
            // Compartilha, não copia: o nó carrega o handle do Boa
            // (clone do inner aliasa bytes + futex). Vale p/ SAB
            // comum e p/ `memory.buffer` de memória shared.
            return Ok(CloneNode::SharedArrayBuffer(sab.inner()));
        }
        if let Ok(token_value) = get_prop(ctx, obj, WASM_MEMORY_TOKEN_PROP) {
            if let Some(token) = value_string(&token_value) {
                if token.starts_with("tgmem:") {
                    return match crate::wasm::shared_memory_for_token(&token) {
                        Some(memory) => Ok(CloneNode::WasmMemory(memory)),
                        None => Err(CloneError::DataClone(
                            "WebAssembly.Memory shared: token desconhecido, \
                             expirado ou forjado"
                                .into(),
                        )),
                    };
                }
            }
        }
        if let Ok(buffer) = JsArrayBuffer::from_object(obj.clone()) {
            let Some(data) = buffer.data() else {
                return Err(CloneError::DataClone(
                    "ArrayBuffer detached não é clonável".into(),
                ));
            };
            if data.len() > self.limits.max_buffer_bytes {
                return Err(CloneError::TooLarge(format!(
                    "ArrayBuffer de {} bytes",
                    data.len()
                )));
            }
            return Ok(CloneNode::ArrayBuffer(data.to_vec()));
        }
        if let Ok(view) = JsTypedArray::from_object(obj.clone()) {
            let tag = view.to_string_tag(ctx).map_err(js_err)?;
            let name = value_string(&tag).unwrap_or_default();
            let kind = TypedArrayKind::from_name(&name)
                .ok_or_else(|| CloneError::DataClone(format!("TypedArray desconhecido: {name}")))?;
            let buffer_value = view.buffer(ctx).map_err(js_err)?;
            let buffer = self.encode(ctx, &buffer_value, depth + 1)?;
            return Ok(CloneNode::TypedArray {
                kind,
                buffer,
                byte_offset: view.byte_offset(ctx).map_err(js_err)?,
                length: view.length(ctx).map_err(js_err)?,
            });
        }
        if let Ok(view) = JsDataView::from_object(obj.clone()) {
            let buffer_value = view.buffer(ctx).map_err(js_err)?;
            let buffer = self.encode(ctx, &buffer_value, depth + 1)?;
            return Ok(CloneNode::DataView {
                buffer,
                byte_offset: view.byte_offset(ctx).map_err(js_err)? as usize,
                byte_length: view.byte_length(ctx).map_err(js_err)? as usize,
            });
        }
        if let Ok(map) = JsMap::from_object(obj.clone()) {
            let max = self.limits.max_container_items;
            let mut pairs: Vec<(JsValue, JsValue)> = Vec::new();
            map.for_each_native(|k, v| {
                if pairs.len() >= max {
                    return Err(boa_engine::JsNativeError::typ()
                        .with_message("map grande demais")
                        .into());
                }
                pairs.push((k, v));
                Ok(())
            })
            .map_err(js_err)?;
            let mut encoded = Vec::with_capacity(pairs.len());
            for (k, v) in &pairs {
                let key = self.encode(ctx, k, depth + 1)?;
                let value = self.encode(ctx, v, depth + 1)?;
                encoded.push((key, value));
            }
            return Ok(CloneNode::Map(encoded));
        }
        if let Ok(set) = JsSet::from_object(obj.clone()) {
            let size = set.size().map_err(js_err)?;
            if size > self.limits.max_container_items {
                return Err(CloneError::TooLarge(format!("set com {size} itens")));
            }
            let iterator = set.values(ctx).map_err(js_err)?;
            let mut values = Vec::new();
            loop {
                let step = iterator.next(ctx).map_err(js_err)?;
                let Some(step_obj) = step.as_object() else {
                    break;
                };
                if get_prop(ctx, step_obj, "done")?.to_boolean() {
                    break;
                }
                values.push(get_prop(ctx, step_obj, "value")?);
                if values.len() > self.limits.max_container_items {
                    return Err(CloneError::TooLarge("set grande demais".into()));
                }
            }
            let mut encoded = Vec::with_capacity(values.len());
            for value in &values {
                encoded.push(self.encode(ctx, value, depth + 1)?);
            }
            return Ok(CloneNode::Set(encoded));
        }

        // Transferíveis e Blob/File do shim (protótipo do global).
        if proto_chain_contains(ctx, obj, "MessagePort") {
            let Some(registry) = &self.registry else {
                return Err(CloneError::DataClone(
                    "MessagePort exige transfer (postMessage/structuredClone)".into(),
                ));
            };
            let registry = Rc::clone(registry);
            let Some(id) = live_port_id(ctx, obj, &registry) else {
                return Err(CloneError::DataClone(
                    "MessagePort neutered ou de outro contexto".into(),
                ));
            };
            if !self.in_transfer(obj) {
                return Err(CloneError::DataClone(
                    "MessagePort exige transfer (postMessage/structuredClone)".into(),
                ));
            }
            let index = self.port_ids.len() as u32;
            self.port_ids.push(id);
            return Ok(CloneNode::MessagePort(index));
        }
        if proto_chain_contains(ctx, obj, "OffscreenCanvas") {
            let Some(state) = live_canvas_state(ctx, obj) else {
                return Err(CloneError::DataClone("OffscreenCanvas neutered".into()));
            };
            if !self.in_transfer(obj) {
                return Err(CloneError::DataClone(
                    "OffscreenCanvas exige transfer (postMessage/structuredClone)".into(),
                ));
            }
            let index = self.canvas_states.len() as u32;
            self.canvas_states.push(state);
            return Ok(CloneNode::OffscreenCanvas(index));
        }
        if proto_chain_contains(ctx, obj, "File") || proto_chain_contains(ctx, obj, "Blob") {
            return self.build_blob_node(ctx, obj);
        }

        // Restante por tag (Error, wrappers, recusados conhecidos).
        let tag = object_tag(ctx, obj)?;
        match tag.as_str() {
            "[object Error]" => {
                let name = value_string(&get_prop(ctx, obj, "name")?)
                    .unwrap_or_else(|| "Error".to_string());
                let message = value_string(&get_prop(ctx, obj, "message")?).unwrap_or_default();
                check_string(&message, &self.limits)?;
                Ok(CloneNode::Error { name, message })
            }
            "[object Boolean]" => {
                let value = self.call_value_of(ctx, obj)?;
                match value {
                    JsValue::Boolean(b) => Ok(CloneNode::BoolObject(b)),
                    _ => Err(CloneError::DataClone("Boolean wrapper inválido".into())),
                }
            }
            "[object Number]" => {
                let value = self.call_value_of(ctx, obj)?;
                match value.as_number() {
                    Some(n) => Ok(CloneNode::NumberObject(n)),
                    None => Err(CloneError::DataClone("Number wrapper inválido".into())),
                }
            }
            "[object String]" => {
                let value = self.call_value_of(ctx, obj)?;
                match value_string(&value) {
                    Some(s) => {
                        check_string(&s, &self.limits)?;
                        Ok(CloneNode::StringObject(s))
                    }
                    None => Err(CloneError::DataClone("String wrapper inválido".into())),
                }
            }
            "[object BigInt]" => {
                let value = self.call_value_of(ctx, obj)?;
                match value {
                    JsValue::BigInt(n) => Ok(CloneNode::BigIntObject(n.to_string())),
                    _ => Err(CloneError::DataClone("BigInt wrapper inválido".into())),
                }
            }
            "[object Promise]"
            | "[object WeakMap]"
            | "[object WeakSet]"
            | "[object WeakRef]"
            | "[object Symbol]"
            | "[object SharedArrayBuffer]"
            | "[object WebAssembly.Memory]"
            | "[object Generator]"
            | "[object AsyncGenerator]" => {
                Err(CloneError::DataClone(format!("{tag} não é clonável")))
            }
            _ => {
                let props = self.encode_props(ctx, obj, depth, &[])?;
                Ok(CloneNode::Object(props))
            }
        }
    }

    fn build_blob_node(&mut self, ctx: &mut Context, obj: &JsObject) -> CloneResult<CloneNode> {
        let Some(text) = value_string(&get_prop(ctx, obj, "_text")?) else {
            return Err(CloneError::DataClone(
                "Blob/File sem bytes (_text) neste motor".into(),
            ));
        };
        let bytes = text.into_bytes();
        if bytes.len() > self.limits.max_buffer_bytes {
            return Err(CloneError::TooLarge(format!(
                "Blob de {} bytes",
                bytes.len()
            )));
        }
        let mime = normalize_mime(&value_string(&get_prop(ctx, obj, "type")?).unwrap_or_default());
        if proto_chain_contains(ctx, obj, "File") {
            let name = value_string(&get_prop(ctx, obj, "name")?).unwrap_or_default();
            check_string(&name, &self.limits)?;
            let last_modified = get_prop(ctx, obj, "lastModified")?
                .as_number()
                .unwrap_or(0.0);
            Ok(CloneNode::File {
                name,
                mime,
                last_modified,
                bytes,
            })
        } else {
            Ok(CloneNode::Blob { mime, bytes })
        }
    }

    fn call_value_of(&mut self, ctx: &mut Context, obj: &JsObject) -> CloneResult<JsValue> {
        let func = get_prop(ctx, obj, "valueOf")?;
        let Some(func) = func.as_object() else {
            return Err(CloneError::DataClone("wrapper sem valueOf".into()));
        };
        func.call(&JsValue::from(obj.clone()), &[], ctx)
            .map_err(js_err)
    }

    fn encode_props(
        &mut self,
        ctx: &mut Context,
        obj: &JsObject,
        depth: usize,
        skip: &[String],
    ) -> CloneResult<Vec<(String, NodeId)>> {
        let keys = enumerable_keys(ctx, obj)?;
        if keys.len() > self.limits.max_container_items {
            return Err(CloneError::TooLarge(format!(
                "objeto com {} chaves",
                keys.len()
            )));
        }
        let mut props = Vec::new();
        for key in keys {
            if skip.contains(&key) {
                continue;
            }
            check_string(&key, &self.limits)?;
            let value = get_prop(ctx, obj, &key)?;
            let id = self.encode(ctx, &value, depth + 1)?;
            props.push((key, id));
        }
        Ok(props)
    }

    fn build_array(
        &mut self,
        ctx: &mut Context,
        obj: &JsObject,
        depth: usize,
    ) -> CloneResult<CloneNode> {
        let array = JsArray::from_object(obj.clone()).map_err(js_err)?;
        let len = array.length(ctx).map_err(js_err)?;
        if len > self.limits.max_container_items as u64 {
            return Err(CloneError::TooLarge(format!("array com {len} itens")));
        }
        let mut items = Vec::with_capacity(len as usize);
        let mut index_keys = Vec::new();
        for i in 0..len {
            let present = obj
                .has_own_property(usize::try_from(i).unwrap_or(usize::MAX), ctx)
                .map_err(js_err)?;
            if present {
                index_keys.push(i.to_string());
                let value = array.at(i as i64, ctx).map_err(js_err)?;
                items.push(Some(self.encode(ctx, &value, depth + 1)?));
            } else {
                items.push(None);
            }
        }
        let props = self.encode_props(ctx, obj, depth, &index_keys)?;
        Ok(CloneNode::Array { items, props })
    }
}

impl StructuredClone {
    /// Clona um valor JS para o grafo (getters rodam, como na spec).
    pub fn from_js(ctx: &mut Context, value: &JsValue, limits: &CloneLimits) -> CloneResult<Self> {
        let mut encoder = Encoder {
            nodes: Vec::new(),
            memo: Vec::new(),
            limits: *limits,
            transfer: Vec::new(),
            registry: None,
            port_ids: Vec::new(),
            canvas_states: Vec::new(),
        };
        let root = encoder.encode(ctx, value, 0)?;
        let clone = StructuredClone {
            nodes: encoder.nodes,
            root,
        };
        clone.validate(limits)?;
        Ok(clone)
    }

    /// Structured serialize com transfer (postMessage/structuredClone
    /// com `{transfer}`): valida a lista, clona e só então detacha
    /// ArrayBuffers e neutera ports/canvas — falha não detacha nada.
    /// Item da lista não referenciado no valor também é detached/
    /// neutered e descartado (spec). Duplicado, detached, não-
    /// transferível ou port de outro contexto: `DataCloneError`.
    pub fn from_js_with_transfer(
        ctx: &mut Context,
        value: &JsValue,
        transfer: &[JsValue],
        limits: &CloneLimits,
        registry: &SharedPortRegistry,
    ) -> CloneResult<TransferMessage> {
        // 1) Valida a transfer list inteira antes de clonar.
        let mut items: Vec<JsObject> = Vec::with_capacity(transfer.len());
        for item in transfer {
            let Some(obj) = item.as_object() else {
                return Err(CloneError::DataClone(
                    "transfer list: item não é objeto".into(),
                ));
            };
            if items.iter().any(|seen| JsObject::equals(seen, obj)) {
                return Err(CloneError::DataClone(
                    "transfer list: item duplicado".into(),
                ));
            }
            let transferable = if let Ok(buffer) = JsArrayBuffer::from_object(obj.clone()) {
                if buffer.data().is_none() {
                    return Err(CloneError::DataClone(
                        "ArrayBuffer já detached na transfer list".into(),
                    ));
                }
                true
            } else if proto_chain_contains(ctx, obj, "MessagePort") {
                live_port_id(ctx, obj, registry).is_some()
            } else if proto_chain_contains(ctx, obj, "OffscreenCanvas") {
                live_canvas_state(ctx, obj).is_some()
            } else {
                false
            };
            if !transferable {
                return Err(CloneError::DataClone(
                    "transfer list: objeto não transferível (ou neutered)".into(),
                ));
            }
            items.push(obj.clone());
        }

        // 2) Clona (port/canvas no valor exigem estar na lista).
        let mut encoder = Encoder {
            nodes: Vec::new(),
            memo: Vec::new(),
            limits: *limits,
            transfer: items.clone(),
            registry: Some(Rc::clone(registry)),
            port_ids: Vec::new(),
            canvas_states: Vec::new(),
        };
        let root = encoder.encode(ctx, value, 0)?;
        let clone = StructuredClone {
            nodes: encoder.nodes,
            root,
        };
        clone.validate(limits)?;
        let port_ids = encoder.port_ids;
        let canvases = encoder.canvas_states;

        // 3) Sucesso: detach/neuter de toda a lista e extrai os
        // endpoints referenciados (os demais são descartados).
        let mut ports: Vec<PortEndpoint> = Vec::with_capacity(port_ids.len());
        for item in &items {
            if let Ok(buffer) = JsArrayBuffer::from_object(item.clone()) {
                let _ = buffer.detach(&JsValue::undefined());
            } else if let Some(id) = live_port_id(ctx, item, registry) {
                let endpoint = registry.borrow_mut().take(id);
                neuter_object(ctx, item, false);
                if let Some(position) = port_ids.iter().position(|pid| *pid == id) {
                    // Garante ordem dos índices mesmo se a lista
                    // vier em outra ordem que o grafo.
                    while ports.len() <= position {
                        ports.push(PortEndpoint::pair().0);
                    }
                    if let Some(endpoint) = endpoint {
                        ports[position] = endpoint;
                    }
                }
            } else if live_canvas_state(ctx, item).is_some() {
                neuter_object(ctx, item, true);
            }
        }
        // Port referenciado sempre estava na lista (validado no
        // encode), então ports tem exatamente port_ids.len().
        debug_assert_eq!(ports.len(), port_ids.len());
        Ok(TransferMessage {
            clone,
            ports,
            canvases,
        })
    }

    /// Reconstrói o valor neste contexto (objetos novos; identidade e
    /// ciclos internos preservados). Construtores vêm dos intrinsics,
    /// não dos globais que a página pode ter substituído.
    pub fn to_js(&self, ctx: &mut Context) -> CloneResult<JsValue> {
        self.to_js_with_shells(ctx, &[], &[])
    }

    /// Como [`StructuredClone::to_js`], com shells já criados para
    /// nós `MessagePort(i)`/`OffscreenCanvas(i)` (transfer).
    pub fn to_js_with_shells(
        &self,
        ctx: &mut Context,
        port_shells: &[JsValue],
        canvas_shells: &[JsValue],
    ) -> CloneResult<JsValue> {
        self.validate(&CloneLimits::default())?;
        let mut shells: Vec<Option<JsValue>> = vec![None; self.nodes.len()];
        // Buffers primeiro: views apontam para eles.
        for (i, node) in self.nodes.iter().enumerate() {
            match node {
                CloneNode::ArrayBuffer(bytes) => {
                    let buffer =
                        JsArrayBuffer::from_byte_block(bytes.clone(), ctx).map_err(js_err)?;
                    shells[i] = Some(JsValue::from(buffer));
                }
                CloneNode::SharedArrayBuffer(sab) => {
                    // Mesmo backing: from_buffer aliasa o handle.
                    shells[i] = Some(JsValue::from(JsSharedArrayBuffer::from_buffer(
                        sab.clone(),
                        ctx,
                    )));
                }
                _ => {}
            }
        }
        for (i, node) in self.nodes.iter().enumerate() {
            if shells[i].is_none() {
                shells[i] =
                    Some(self.make_shell(ctx, node, &shells, port_shells, canvas_shells)?);
            }
        }
        // Preenche containers (cascos já existem: ciclo fecha).
        for (i, node) in self.nodes.iter().enumerate() {
            let Some(shell) = shells[i].clone() else {
                continue;
            };
            let Some(obj) = shell.as_object() else {
                continue;
            };
            match node {
                CloneNode::Array { items, props } => {
                    obj.set(
                        js_string!("length"),
                        JsValue::from(items.len() as u64),
                        true,
                        ctx,
                    )
                    .map_err(js_err)?;
                    for (index, item) in items.iter().enumerate() {
                        if let Some(id) = item {
                            let value = shell_value(&shells, *id)?;
                            obj.create_data_property_or_throw(index, value, ctx)
                                .map_err(js_err)?;
                        }
                    }
                    for (key, id) in props {
                        let value = shell_value(&shells, *id)?;
                        obj.create_data_property_or_throw(JsString::from(key.as_str()), value, ctx)
                            .map_err(js_err)?;
                    }
                }
                CloneNode::Object(props) => {
                    for (key, id) in props {
                        let value = shell_value(&shells, *id)?;
                        // create_data_property: "__proto__" vira chave
                        // própria, não troca o protótipo.
                        obj.create_data_property_or_throw(JsString::from(key.as_str()), value, ctx)
                            .map_err(js_err)?;
                    }
                }
                CloneNode::Map(pairs) => {
                    let map = JsMap::from_object(obj.clone()).map_err(js_err)?;
                    for (k, v) in pairs {
                        map.set(shell_value(&shells, *k)?, shell_value(&shells, *v)?, ctx)
                            .map_err(js_err)?;
                    }
                }
                CloneNode::Set(items) => {
                    let set = JsSet::from_object(obj.clone()).map_err(js_err)?;
                    for id in items {
                        set.add(shell_value(&shells, *id)?, ctx).map_err(js_err)?;
                    }
                }
                _ => {}
            }
        }
        shell_value(&shells, self.root)
    }

    fn make_shell(
        &self,
        ctx: &mut Context,
        node: &CloneNode,
        shells: &[Option<JsValue>],
        port_shells: &[JsValue],
        canvas_shells: &[JsValue],
    ) -> CloneResult<JsValue> {
        let ctors = ctx.intrinsics().constructors();
        Ok(match node {
            CloneNode::Undefined => JsValue::undefined(),
            CloneNode::Null => JsValue::null(),
            CloneNode::Bool(b) => JsValue::from(*b),
            CloneNode::NumberObject(n) => JsValue::from(
                ctors
                    .number()
                    .constructor()
                    .construct(&[JsValue::from(*n)], None, ctx)
                    .map_err(js_err)?,
            ),
            CloneNode::Number(n) => JsValue::from(*n),
            CloneNode::BigInt(s) => JsValue::from(parse_bigint(s)?),
            CloneNode::Str(s) => JsValue::from(JsString::from(s.as_str())),
            CloneNode::Date(ms) => {
                let date = JsDate::new(ctx);
                date.set_time(JsValue::from(*ms), ctx).map_err(js_err)?;
                JsValue::from(date)
            }
            CloneNode::RegExp { source, flags } => {
                let regexp = JsRegExp::new(
                    JsString::from(source.as_str()),
                    JsString::from(flags.as_str()),
                    ctx,
                )
                .map_err(js_err)?;
                JsValue::from(regexp)
            }
            CloneNode::ArrayBuffer(_) | CloneNode::SharedArrayBuffer(_) => {
                return Err(CloneError::Invalid("buffer sem casco".into()))
            }
            CloneNode::WasmMemory(memory) => {
                let Some(hook) = wasm_memory_hook(ctx) else {
                    return Err(CloneError::DataClone(
                        "WebAssembly.Memory shared sem hook no contexto destino \
                         (WebAssembly não instalado nele)"
                            .into(),
                    ));
                };
                hook(ctx, Arc::clone(memory))?
            }
            CloneNode::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } => {
                let ctor = match kind {
                    TypedArrayKind::Int8 => ctors.typed_int8_array().constructor(),
                    TypedArrayKind::Uint8 => ctors.typed_uint8_array().constructor(),
                    TypedArrayKind::Uint8Clamped => ctors.typed_uint8clamped_array().constructor(),
                    TypedArrayKind::Int16 => ctors.typed_int16_array().constructor(),
                    TypedArrayKind::Uint16 => ctors.typed_uint16_array().constructor(),
                    TypedArrayKind::Int32 => ctors.typed_int32_array().constructor(),
                    TypedArrayKind::Uint32 => ctors.typed_uint32_array().constructor(),
                    TypedArrayKind::BigInt64 => ctors.typed_bigint64_array().constructor(),
                    TypedArrayKind::BigUint64 => ctors.typed_biguint64_array().constructor(),
                    TypedArrayKind::Float32 => ctors.typed_float32_array().constructor(),
                    TypedArrayKind::Float64 => ctors.typed_float64_array().constructor(),
                };
                let buffer_value = shell_value(shells, *buffer)?;
                JsValue::from(
                    ctor.construct(
                        &[
                            buffer_value,
                            JsValue::from(*byte_offset as u64),
                            JsValue::from(*length as u64),
                        ],
                        None,
                        ctx,
                    )
                    .map_err(js_err)?,
                )
            }
            CloneNode::DataView {
                buffer,
                byte_offset,
                byte_length,
            } => {
                let buffer_value = shell_value(shells, *buffer)?;
                let Some(buffer_obj) = buffer_value.as_object() else {
                    return Err(CloneError::Invalid("DataView sem buffer".into()));
                };
                if let Ok(buffer) = JsArrayBuffer::from_object(buffer_obj.clone()) {
                    let view = JsDataView::from_js_array_buffer(
                        buffer,
                        Some(*byte_offset as u64),
                        Some(*byte_length as u64),
                        ctx,
                    )
                    .map_err(js_err)?;
                    JsValue::from(view)
                } else {
                    // DataView sobre SAB: construtor intrínseco
                    // (from_js_array_buffer só aceita ArrayBuffer).
                    JsValue::from(
                        ctors
                            .data_view()
                            .constructor()
                            .construct(
                                &[
                                    buffer_value,
                                    JsValue::from(*byte_offset as u64),
                                    JsValue::from(*byte_length as u64),
                                ],
                                None,
                                ctx,
                            )
                            .map_err(js_err)?,
                    )
                }
            }
            CloneNode::Array { .. } => JsValue::from(JsArray::new(ctx)),
            CloneNode::Object(_) => JsValue::from(JsObject::with_object_proto(ctx.intrinsics())),
            CloneNode::Map(_) => JsValue::from(JsMap::new(ctx)),
            CloneNode::Set(_) => JsValue::from(JsSet::new(ctx)),
            CloneNode::Error { name, message } => {
                let ctor = match name.as_str() {
                    "TypeError" => ctors.type_error().constructor(),
                    "RangeError" => ctors.range_error().constructor(),
                    "ReferenceError" => ctors.reference_error().constructor(),
                    "SyntaxError" => ctors.syntax_error().constructor(),
                    "EvalError" => ctors.eval_error().constructor(),
                    "URIError" => ctors.uri_error().constructor(),
                    _ => ctors.error().constructor(),
                };
                let obj = ctor
                    .construct(
                        &[JsValue::from(JsString::from(message.as_str()))],
                        None,
                        ctx,
                    )
                    .map_err(js_err)?;
                obj.set(
                    js_string!("name"),
                    JsValue::from(JsString::from(name.as_str())),
                    true,
                    ctx,
                )
                .map_err(js_err)?;
                JsValue::from(obj)
            }
            CloneNode::BoolObject(b) => JsValue::from(
                ctors
                    .boolean()
                    .constructor()
                    .construct(&[JsValue::from(*b)], None, ctx)
                    .map_err(js_err)?,
            ),
            CloneNode::StringObject(s) => JsValue::from(
                ctors
                    .string()
                    .constructor()
                    .construct(&[JsValue::from(JsString::from(s.as_str()))], None, ctx)
                    .map_err(js_err)?,
            ),
            CloneNode::BigIntObject(s) => {
                // BigInt não é construtor: Object(10n) faz o wrapper.
                let object_ctor = ctors.object().constructor();
                object_ctor
                    .call(
                        &JsValue::undefined(),
                        &[JsValue::from(parse_bigint(s)?)],
                        ctx,
                    )
                    .map_err(js_err)?
            }
            CloneNode::Blob { mime, bytes } => make_blob_js(ctx, mime, bytes, None)?,
            CloneNode::File {
                name,
                mime,
                last_modified,
                bytes,
            } => make_blob_js(ctx, mime, bytes, Some((name, *last_modified)))?,
            CloneNode::MessagePort(index) => {
                port_shells.get(*index as usize).cloned().ok_or_else(|| {
                    CloneError::DataClone(
                        "MessagePort sem shell (use TransferMessage::materialize)".into(),
                    )
                })?
            }
            CloneNode::OffscreenCanvas(index) => {
                canvas_shells.get(*index as usize).cloned().ok_or_else(|| {
                    CloneError::DataClone(
                        "OffscreenCanvas sem shell (use TransferMessage::materialize)".into(),
                    )
                })?
            }
        })
    }
}

/// Reconstrói Blob/File via construtor global do contexto (shim
/// DOM na página, shim deste módulo no Worker). Sem construtor
/// (contexto pelado), devolve objeto com `_text`/`type`/`size`.
fn make_blob_js(
    ctx: &mut Context,
    mime: &str,
    bytes: &[u8],
    file: Option<(&str, f64)>,
) -> CloneResult<JsValue> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let ctor_name = if file.is_some() { "File" } else { "Blob" };
    let global = ctx.global_object();
    let ctor = global
        .get(JsString::from(ctor_name), ctx)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .filter(|o| o.is_constructor());
    let options = JsObject::with_object_proto(ctx.intrinsics());
    options
        .set(
            js_string!("type"),
            JsValue::from(JsString::from(mime)),
            true,
            ctx,
        )
        .map_err(js_err)?;
    if let Some((_, last_modified)) = file {
        options
            .set(
                js_string!("lastModified"),
                JsValue::from(last_modified),
                true,
                ctx,
            )
            .map_err(js_err)?;
    }
    let parts = JsArray::new(ctx);
    parts
        .push(JsValue::from(JsString::from(text.as_str())), ctx)
        .map_err(js_err)?;
    let obj = match ctor {
        Some(ctor) => {
            let args: Vec<JsValue> = match file {
                Some((name, _)) => vec![
                    JsValue::from(parts),
                    JsValue::from(JsString::from(name)),
                    JsValue::from(options),
                ],
                None => vec![JsValue::from(parts), JsValue::from(options)],
            };
            ctor.construct(&args, None, ctx).map_err(js_err)?
        }
        None => JsObject::with_object_proto(ctx.intrinsics()),
    };
    // Força o estado exato (o ctor do shim DOM pode normalizar).
    obj.set(
        js_string!("_text"),
        JsValue::from(JsString::from(text.as_str())),
        true,
        ctx,
    )
    .map_err(js_err)?;
    obj.set(
        js_string!("type"),
        JsValue::from(JsString::from(mime)),
        true,
        ctx,
    )
    .map_err(js_err)?;
    obj.set(
        js_string!("size"),
        JsValue::from(bytes.len() as u64),
        true,
        ctx,
    )
    .map_err(js_err)?;
    if let Some((name, last_modified)) = file {
        obj.set(
            js_string!("name"),
            JsValue::from(JsString::from(name)),
            true,
            ctx,
        )
        .map_err(js_err)?;
        obj.set(
            js_string!("lastModified"),
            JsValue::from(last_modified),
            true,
            ctx,
        )
        .map_err(js_err)?;
    }
    Ok(JsValue::from(obj))
}

fn shell_value(shells: &[Option<JsValue>], id: NodeId) -> CloneResult<JsValue> {
    shells
        .get(id as usize)
        .cloned()
        .flatten()
        .ok_or_else(|| CloneError::Invalid("nó sem casco".into()))
}

fn parse_bigint(s: &str) -> CloneResult<JsBigInt> {
    JsBigInt::from_string(s).ok_or_else(|| CloneError::Invalid(format!("BigInt inválido: {s:?}")))
}

/// Shim JS: `structuredClone` com transfer, `MessageChannel`/
/// `MessagePort`, `OffscreenCanvas` e `Blob`/`File` (se ausentes —
/// na página o Blob do shim DOM, instalado depois, prevalece).
/// `__TG_PORT_TOKEN__` é substituído pelo token do registry.
pub const STRUCTURED_CLONE_SHIM_JS: &str = r##"
(function () {
  var cloneNative = globalThis.__tg_sc_clone;
  var channelNative = globalThis.__tg_port_channel;
  var portPostNative = globalThis.__tg_port_post;
  var portStartNative = globalThis.__tg_port_start;
  var portCloseNative = globalThis.__tg_port_close;
  var portExistsNative = globalThis.__tg_port_exists;
  delete globalThis.__tg_sc_clone;
  delete globalThis.__tg_port_channel;
  delete globalThis.__tg_port_post;
  delete globalThis.__tg_port_start;
  delete globalThis.__tg_port_close;
  delete globalThis.__tg_port_exists;
  var TOKEN = __TG_PORT_TOKEN__;
  function rethrow(e) {
    var msg = String((e && e.message) || e);
    var match = /^([A-Za-z]+Error): (.*)$/.exec(msg);
    var out = new Error(match ? match[2] : msg);
    out.name = match ? match[1] : "DataCloneError";
    throw out;
  }
  function normalizeTransfer(options) {
    if (!options) return [];
    if (Array.isArray(options)) return options;
    return options.transfer || [];
  }

  // ---- TextEncoder/TextDecoder (Worker não tem; página sobrescreve) ----
  if (typeof globalThis.TextEncoder !== "function") {
    function TextEncoder() { this.encoding = "utf-8"; }
    TextEncoder.prototype.encode = function (text) {
      var str = String(text === undefined ? "" : text);
      var bytes = [];
      for (var i = 0; i < str.length; i++) {
        var cp = str.codePointAt(i);
        if (cp > 0xffff) i++;
        if (cp >= 0xd800 && cp <= 0xdfff) cp = 0xfffd;
        if (cp < 0x80) bytes.push(cp);
        else if (cp < 0x800) bytes.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));
        else if (cp < 0x10000) {
          bytes.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f),
            0x80 | (cp & 0x3f));
        } else {
          bytes.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f),
            0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
        }
      }
      return new Uint8Array(bytes);
    };
    globalThis.TextEncoder = TextEncoder;
  }
  if (typeof globalThis.TextDecoder !== "function") {
    function TextDecoder() { this.encoding = "utf-8"; }
    TextDecoder.prototype.decode = function (input) {
      if (!input) return "";
      var bytes = input instanceof Uint8Array ? input
        : ArrayBuffer.isView(input)
          ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
          : new Uint8Array(input);
      var out = "";
      var i = 0;
      while (i < bytes.length) {
        var b = bytes[i];
        var cp, extra;
        if (b < 0x80) { cp = b; extra = 0; }
        else if ((b & 0xe0) === 0xc0) { cp = b & 0x1f; extra = 1; }
        else if ((b & 0xf0) === 0xe0) { cp = b & 0x0f; extra = 2; }
        else if ((b & 0xf8) === 0xf0) { cp = b & 0x07; extra = 3; }
        else { cp = 0xfffd; extra = 0; }
        var valid = cp !== 0xfffd || b < 0x80;
        for (var j = 0; j < extra; j++) {
          var cont = bytes[i + 1 + j];
          if (cont === undefined || (cont & 0xc0) !== 0x80) { valid = false; break; }
          cp = (cp << 6) | (cont & 0x3f);
        }
        if (!valid || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) {
          out += "\ufffd";
          i += 1;
        } else {
          out += String.fromCodePoint(cp);
          i += 1 + extra;
        }
      }
      return out;
    };
    globalThis.TextDecoder = TextDecoder;
  }

  // ---- Blob/File (só se o contexto ainda não tem) ----
  function partText(part) {
    if (typeof part === "string") return part;
    if (part && typeof part._text === "string") return part._text;
    if (part instanceof ArrayBuffer || ArrayBuffer.isView(part)) {
      return new TextDecoder().decode(part);
    }
    return String(part);
  }
  function blobInit(blob, parts, options) {
    blob._text = (parts || []).map(partText).join("");
    var type = String((options && options.type) || "").toLowerCase();
    blob.type = /^[\x20-\x7e]*$/.test(type) ? type : "";
    blob.size = new TextEncoder().encode(blob._text).length;
  }
  if (typeof globalThis.Blob !== "function") {
    function Blob(parts, options) { blobInit(this, parts, options); }
    Blob.prototype.text = function () { return Promise.resolve(this._text); };
    Blob.prototype.arrayBuffer = function () {
      return Promise.resolve(new TextEncoder().encode(this._text).buffer);
    };
    Blob.prototype.slice = function (start, end, type) {
      var bytes = new TextEncoder().encode(this._text);
      var len = bytes.length;
      var from = start === undefined ? 0
        : start < 0 ? Math.max(len + start, 0) : Math.min(start, len);
      var to = end === undefined ? len
        : end < 0 ? Math.max(len + end, 0) : Math.min(end, len);
      var text = new TextDecoder().decode(bytes.slice(from, Math.max(from, to)));
      return new Blob([text], { type: type || "" });
    };
    globalThis.Blob = Blob;
  }
  if (typeof globalThis.File !== "function") {
    function File(parts, name, options) {
      blobInit(this, parts, options);
      this.name = String(name === undefined ? "" : name);
      this.lastModified = (options && options.lastModified) || Date.now();
    }
    if (typeof globalThis.Blob === "function") {
      Object.setPrototypeOf(File.prototype, globalThis.Blob.prototype);
    }
    globalThis.File = File;
  }

  // ---- MessagePort/MessageChannel ----
  var portShells = {};
  function MessagePort() {
    throw new TypeError("MessagePort: construtor ilegal (use MessageChannel)");
  }
  MessagePort.prototype.postMessage = function (value, options) {
    if (this._tg_neutered || this._closed) return;
    try {
      portPostNative(this._tg_port_id, value, normalizeTransfer(options));
    } catch (e) { rethrow(e); }
  };
  MessagePort.prototype.start = function () {
    if (!this._tg_neutered && !this._closed) portStartNative(this._tg_port_id);
  };
  MessagePort.prototype.close = function () {
    this._closed = true;
    delete portShells[this._tg_port_id];
    portCloseNative(this._tg_port_id);
  };
  MessagePort.prototype.addEventListener = function (type, fn) {
    if (type === "message") this._listeners.push(fn);
  };
  MessagePort.prototype.removeEventListener = function (type, fn) {
    this._listeners = this._listeners.filter(function (f) { return f !== fn; });
  };
  globalThis.MessagePort = MessagePort;
  globalThis.__tg_make_port = function (id) {
    if (portShells[id]) return portShells[id];
    if (!portExistsNative(id)) throw new Error("MessagePort desconhecido");
    var port = Object.create(MessagePort.prototype);
    port._tg_port_id = id;
    port._tg_port_token = TOKEN;
    port._listeners = [];
    port._onmessage = null;
    port.onmessageerror = null;
    Object.defineProperty(port, "onmessage", {
      get: function () { return port._onmessage; },
      set: function (fn) {
        port._onmessage = typeof fn === "function" ? fn : null;
        if (port._onmessage) port.start();
      }
    });
    portShells[id] = port;
    return port;
  };
  globalThis.__tg_port_dispatch = function (id, data, ports) {
    var port = portShells[id];
    if (!port || port._closed || port._tg_neutered) return "";
    var event = { type: "message", data: data, ports: ports || [],
      origin: "", target: port, currentTarget: port };
    try {
      if (port._onmessage) port._onmessage(event);
      port._listeners.slice().forEach(function (fn) { fn(event); });
    } catch (e) {
      return String((e && e.message) || e);
    }
    return "";
  };
  function MessageChannel() {
    var ids;
    try { ids = channelNative(); } catch (e) { rethrow(e); }
    this.port1 = globalThis.__tg_make_port(ids[0]);
    this.port2 = globalThis.__tg_make_port(ids[1]);
  }
  globalThis.MessageChannel = MessageChannel;

  // ---- OffscreenCanvas (2D registra ops; sem raster) ----
  function make2d(canvas) {
    var ctx = { canvas: canvas, fillStyle: "#000", strokeStyle: "#000",
      lineWidth: 1, font: "10px sans-serif", textAlign: "start",
      globalAlpha: 1 };
    ["fillRect", "clearRect", "strokeRect", "fillText", "strokeText",
     "beginPath", "closePath", "moveTo", "lineTo", "arc", "ellipse",
     "rect", "fill", "stroke", "clip", "save", "restore", "translate",
     "scale", "rotate", "setTransform", "resetTransform", "drawImage",
     "putImageData", "quadraticCurveTo", "bezierCurveTo"].forEach(function (name) {
      ctx[name] = function () {
        var args = Array.prototype.slice.call(arguments).map(function (a) {
          return (typeof a === "number" || typeof a === "string" ||
                  typeof a === "boolean") ? a : null;
        });
        canvas._ops.push(JSON.stringify([name].concat(args)));
      };
    });
    ctx.measureText = function (text) {
      return { width: String(text).length * 6 };
    };
    ctx.getImageData = function (x, y, w, h) {
      return { width: w, height: h,
        data: new Uint8ClampedArray(Math.max(0, w * h * 4)) };
    };
    ctx.createLinearGradient = function () {
      return { addColorStop: function () {} };
    };
    ctx.createRadialGradient = ctx.createLinearGradient;
    return ctx;
  }
  function OffscreenCanvas(width, height) {
    this.width = Math.max(0, width | 0);
    this.height = Math.max(0, height | 0);
    this._ops = [];
    this._ctx = null;
  }
  OffscreenCanvas.prototype.getContext = function (kind) {
    if (kind !== "2d" || this._tg_neutered) return null;
    if (!this._ctx) this._ctx = make2d(this);
    return this._ctx;
  };
  OffscreenCanvas.prototype.convertToBlob = function (options) {
    var type = (options && options.type) || "image/png";
    return Promise.resolve(new globalThis.Blob([], { type: type }));
  };
  OffscreenCanvas.prototype.transferToImageBitmap = function () {
    var err = new Error("transferToImageBitmap não suportado (sem raster)");
    err.name = "NotSupportedError";
    throw err;
  };
  globalThis.OffscreenCanvas = OffscreenCanvas;
  globalThis.__tg_make_offscreen = function (width, height, ops) {
    var canvas = new OffscreenCanvas(width, height);
    canvas._ops = (ops || []).slice();
    return canvas;
  };

  globalThis.structuredClone = function structuredClone(value, options) {
    try {
      return cloneNative(value, normalizeTransfer(options));
    } catch (e) { rethrow(e); }
  };
})();
"##;

struct RegistryCapture(SharedPortRegistry);

impl Finalize for RegistryCapture {}

// SAFETY: só Rc<RefCell<..>> com dados Rust; nenhum objeto GC.
unsafe impl Trace for RegistryCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

pub(crate) fn transfer_list_from_js(
    value: Option<&JsValue>,
    ctx: &mut Context,
) -> CloneResult<Vec<JsValue>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if matches!(value, JsValue::Undefined | JsValue::Null) {
        return Ok(Vec::new());
    }
    let Some(obj) = value.as_object() else {
        return Err(CloneError::DataClone("transfer não é array".into()));
    };
    let array = JsArray::from_object(obj.clone())
        .map_err(|_| CloneError::DataClone("transfer não é array".into()))?;
    let len = array.length(ctx).map_err(js_err)?;
    if len > 1024 {
        return Err(CloneError::TooLarge("transfer list grande demais".into()));
    }
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        out.push(array.at(i as i64, ctx).map_err(js_err)?);
    }
    Ok(out)
}

fn clone_js_error(error: &CloneError) -> boa_engine::JsError {
    JsNativeError::typ()
        .with_message(format!("{}: {error}", error.name()))
        .into()
}

/// Registra structuredClone/MessageChannel/OffscreenCanvas/Blob/File
/// com um registry novo (publicado como corrente da thread para
/// `install_worker_globals` reutilizar). Chamar uma vez por contexto,
/// antes dos scripts da página.
pub fn install_structured_clone(ctx: &mut Context) -> CloneResult<()> {
    let registry = PortRegistry::new().into_shared();
    install_structured_clone_with_registry(ctx, &registry)
}

/// Como [`install_structured_clone`], com registry do host (para o
/// tick chamar [`poll_message_ports`] com o mesmo handle).
pub fn install_structured_clone_with_registry(
    ctx: &mut Context,
    registry: &SharedPortRegistry,
) -> CloneResult<()> {
    set_current_port_registry(registry);
    let clone_native = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &RegistryCapture, ctx| {
            let value = args.first().cloned().unwrap_or_else(JsValue::undefined);
            let transfer =
                transfer_list_from_js(args.get(1), ctx).map_err(|e| clone_js_error(&e))?;
            let message = StructuredClone::from_js_with_transfer(
                ctx,
                &value,
                &transfer,
                &CloneLimits::default(),
                &capture.0,
            )
            .map_err(|e| clone_js_error(&e))?;
            let (data, _ports) = message
                .materialize(ctx, &capture.0)
                .map_err(|e| clone_js_error(&e))?;
            Ok(data)
        },
        RegistryCapture(Rc::clone(registry)),
    );
    let channel_native = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, capture: &RegistryCapture, ctx| {
            let (a, b) = PortEndpoint::pair();
            let mut reg = capture.0.borrow_mut();
            let id_a = reg.register(a);
            let id_b = reg.register(b);
            let (Some(id_a), Some(id_b)) = (id_a, id_b) else {
                if let Some(id) = id_a {
                    reg.close(id);
                }
                if let Some(id) = id_b {
                    reg.close(id);
                }
                return Err(JsNativeError::typ()
                    .with_message(format!(
                        "QuotaExceededError: mais de {MAX_PORTS_PER_CONTEXT} ports"
                    ))
                    .into());
            };
            drop(reg);
            let ids = JsArray::new(ctx);
            ids.push(JsValue::from(id_a), ctx)?;
            ids.push(JsValue::from(id_b), ctx)?;
            Ok(JsValue::from(ids))
        },
        RegistryCapture(Rc::clone(registry)),
    );
    let port_post = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &RegistryCapture, ctx| {
            let id = args.first().and_then(|v| v.as_number()).unwrap_or(-1.0);
            let value = args.get(1).cloned().unwrap_or_else(JsValue::undefined);
            let transfer =
                transfer_list_from_js(args.get(2), ctx).map_err(|e| clone_js_error(&e))?;
            // Serializa antes (erro de clone lança mesmo com port
            // fechado, como na spec); entrega é best-effort.
            let message = StructuredClone::from_js_with_transfer(
                ctx,
                &value,
                &transfer,
                &CloneLimits::default(),
                &capture.0,
            )
            .map_err(|e| clone_js_error(&e))?;
            let sent = id >= 0.0 && capture.0.borrow().post(id as u64, message);
            Ok(JsValue::from(sent))
        },
        RegistryCapture(Rc::clone(registry)),
    );
    let port_start = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &RegistryCapture, _ctx| {
            if let Some(id) = args.first().and_then(|v| v.as_number()) {
                if id >= 0.0 {
                    capture.0.borrow_mut().start(id as u64);
                }
            }
            Ok(JsValue::undefined())
        },
        RegistryCapture(Rc::clone(registry)),
    );
    let port_close = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &RegistryCapture, _ctx| {
            if let Some(id) = args.first().and_then(|v| v.as_number()) {
                if id >= 0.0 {
                    capture.0.borrow_mut().close(id as u64);
                }
            }
            Ok(JsValue::undefined())
        },
        RegistryCapture(Rc::clone(registry)),
    );
    let port_exists = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &RegistryCapture, _ctx| {
            let exists = args
                .first()
                .and_then(|v| v.as_number())
                .is_some_and(|id| id >= 0.0 && capture.0.borrow().contains(id as u64));
            Ok(JsValue::from(exists))
        },
        RegistryCapture(Rc::clone(registry)),
    );
    for (global, func, len) in [
        ("__tg_sc_clone", clone_native, 2usize),
        ("__tg_port_channel", channel_native, 0),
        ("__tg_port_post", port_post, 3),
        ("__tg_port_start", port_start, 1),
        ("__tg_port_close", port_close, 1),
        ("__tg_port_exists", port_exists, 1),
    ] {
        ctx.register_global_builtin_callable(JsString::from(global), len, func)
            .map_err(js_err)?;
    }
    let shim = STRUCTURED_CLONE_SHIM_JS
        .replace("__TG_PORT_TOKEN__", &registry.borrow().token().to_string());
    ctx.eval(Source::from_bytes(shim.as_bytes()))
        .map_err(js_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(ctx: &mut Context, code: &str) -> JsValue {
        ctx.eval(Source::from_bytes(code.as_bytes()))
            .expect("eval de teste")
    }

    fn roundtrip(code: &str) -> (Context, JsValue) {
        let mut ctx = Context::default();
        let value = eval(&mut ctx, code);
        let clone =
            StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default()).expect("clone");
        let bytes = clone.encode(&CloneLimits::default()).expect("encode");
        let decoded = StructuredClone::decode(&bytes, &CloneLimits::default()).expect("decode");
        assert_eq!(clone, decoded);
        let mut ctx2 = Context::default();
        let value2 = decoded.to_js(&mut ctx2).expect("to_js");
        (ctx2, value2)
    }

    fn check(code: &str, assertion: &str) {
        let (mut ctx, value) = roundtrip(code);
        ctx.register_global_property(
            js_string!("__v"),
            value,
            boa_engine::property::Attribute::all(),
        )
        .expect("registra __v");
        let ok = eval(&mut ctx, assertion);
        assert_eq!(ok, JsValue::from(true), "assert falhou: {assertion}");
    }

    #[test]
    fn primitivos_e_especiais() {
        check("undefined", "__v === undefined");
        check("null", "__v === null");
        check("-0", "Object.is(__v, -0)");
        check("NaN", "Number.isNaN(__v)");
        check("Infinity", "__v === Infinity");
        check(
            "123456789012345678901234567890n",
            "__v === 123456789012345678901234567890n",
        );
        check("'olá \\u{1F600}'", "__v === 'olá \\u{1F600}'");
    }

    #[test]
    fn ciclo_e_identidade() {
        check(
            "(() => { const a = { nome: 'a' }; a.eu = a; const b = { x: a, y: a }; return b; })()",
            "__v.x === __v.y && __v.x.eu === __v.x && __v.x.nome === 'a'",
        );
        check(
            "(() => { const m = new Map(); m.set('eu', m); return m; })()",
            "__v instanceof Map && __v.get('eu') === __v",
        );
    }

    #[test]
    fn containers_e_tipos() {
        check(
            "[1, , 3]",
            "__v.length === 3 && !(1 in __v) && __v[0] === 1 && __v[2] === 3",
        );
        check(
            "new Date(1700000000000)",
            "__v instanceof Date && __v.getTime() === 1700000000000",
        );
        check(
            "/ab+c/gi",
            "__v instanceof RegExp && __v.source === 'ab+c' && __v.flags === 'gi'",
        );
        check(
            "new Map([[1, 'a'], [{ k: 1 }, 'b']])",
            "__v instanceof Map && __v.size === 2 && __v.get(1) === 'a'",
        );
        check(
            "new Set([1, 2, 2, 3])",
            "__v instanceof Set && __v.size === 3",
        );
        check(
            "new TypeError('quebrou')",
            "__v instanceof TypeError && __v.message === 'quebrou'",
        );
        check(
            "Object(10n)",
            "typeof __v === 'object' && __v.valueOf() === 10n",
        );
    }

    #[test]
    fn buffers_views_compartilhadas() {
        check(
            "(() => { const b = new ArrayBuffer(4); const u = new Uint8Array(b); u.set([9,8,7,6]); const v = new DataView(b, 1, 2); return { u, v, b }; })()",
            "__v.u.buffer === __v.b && __v.v.buffer === __v.b && __v.u[0] === 9 && __v.v.getUint8(0) === 8",
        );
        check(
            "new Float64Array([1.5, -2.25])",
            "__v instanceof Float64Array && __v[0] === 1.5 && __v[1] === -2.25",
        );
        check(
            "new BigInt64Array([10n, -3n])",
            "__v instanceof BigInt64Array && __v[1] === -3n",
        );
    }

    #[test]
    fn recusa_nao_clonaveis() {
        let mut ctx = Context::default();
        for code in [
            "(() => {})",
            "Symbol('x')",
            "Promise.resolve(1)",
            "new WeakMap()",
            "({ f: () => 1 })",
        ] {
            let value = eval(&mut ctx, code);
            let err = StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default())
                .expect_err("deveria recusar");
            assert_eq!(err.name(), "DataCloneError", "{code}: {err}");
        }
    }

    #[test]
    fn tetos_e_binario_hostil() {
        let mut ctx = Context::default();
        let value = eval(&mut ctx, "'x'.repeat(100)");
        let limits = CloneLimits {
            max_string_bytes: 10,
            ..CloneLimits::default()
        };
        assert!(matches!(
            StructuredClone::from_js(&mut ctx, &value, &limits),
            Err(CloneError::TooLarge(_))
        ));
        // Profundidade.
        let deep = eval(
            &mut ctx,
            "(() => { let o = {}; let c = o; for (let i = 0; i < 50; i++) { c.n = {}; c = c.n; } return o; })()",
        );
        let limits = CloneLimits {
            max_depth: 10,
            ..CloneLimits::default()
        };
        assert!(StructuredClone::from_js(&mut ctx, &deep, &limits).is_err());
        // Binário truncado / magic errado / contagem mentirosa.
        assert!(StructuredClone::decode(b"XXXX\x01\x01\x00\x01", &CloneLimits::default()).is_err());
        assert!(
            StructuredClone::decode(b"TGSC\x01\xff\xff\xff\x7f", &CloneLimits::default()).is_err()
        );
        let good = StructuredClone::from_node(CloneNode::Str("oi".into()))
            .encode(&CloneLimits::default())
            .expect("encode");
        assert!(StructuredClone::decode(&good[..good.len() - 1], &CloneLimits::default()).is_err());
        let mut extra = good.clone();
        extra.push(0);
        assert!(StructuredClone::decode(&extra, &CloneLimits::default()).is_err());
    }

    #[test]
    fn global_structured_clone() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        let ok = eval(
            &mut ctx,
            "(() => { const o = { a: [1, 2] }; o.eu = o; const c = structuredClone(o); return c !== o && c.eu === c && c.a[1] === 2 && typeof __tg_sc_clone === 'undefined'; })()",
        );
        assert_eq!(ok, JsValue::from(true));
        let name = eval(
            &mut ctx,
            "(() => { try { structuredClone(() => {}); return 'sem erro'; } catch (e) { return e.name; } })()",
        );
        assert_eq!(value_string(&name).as_deref(), Some("DataCloneError"));
    }

    #[test]
    fn proto_como_chave_nao_troca_prototipo() {
        check(
            "JSON.parse('{\"__proto__\": {\"poluido\": true}}')",
            "Object.prototype.hasOwnProperty.call(__v, '__proto__') && ({}).poluido === undefined",
        );
    }
    fn eval_bool(ctx: &mut Context, code: &str) -> bool {
        eval(ctx, code) == JsValue::from(true)
    }

    #[test]
    fn blob_e_file_clonam_e_persistem() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        assert!(eval_bool(
            &mut ctx,
            "(() => { const b = new Blob(['olá ', 'mundo'], { type: 'Text/Plain' });
                      const c = structuredClone(b);
                      return c instanceof Blob && c !== b && c.type === 'text/plain'
                        && c.size === b.size && c._text === 'olá mundo'; })()"
        ));
        assert!(eval_bool(
            &mut ctx,
            "(() => { const f = new File(['abc'], 'nota.txt',
                        { type: 'text/plain', lastModified: 1700000000000 });
                      const c = structuredClone({ f, de_novo: f });
                      return c.f instanceof File && c.f === c.de_novo
                        && c.f.name === 'nota.txt' && c.f.size === 3
                        && c.f.lastModified === 1700000000000; })()"
        ));
        // Encode/decode (IndexedDB) preserva Blob/File.
        let value = eval(
            &mut ctx,
            "new File(['xyz'], 'a.bin', { type: 'application/octet-stream', lastModified: 42 })",
        );
        let clone = StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default())
            .expect("clone file");
        let bytes = clone.encode(&CloneLimits::default()).expect("encode");
        let decoded = StructuredClone::decode(&bytes, &CloneLimits::default()).expect("decode");
        assert_eq!(clone, decoded);
        let mut ctx2 = Context::default();
        install_structured_clone(&mut ctx2).expect("install 2");
        let back = decoded.to_js(&mut ctx2).expect("to_js");
        ctx2.register_global_property(
            js_string!("__v"),
            back,
            boa_engine::property::Attribute::all(),
        )
        .expect("registra");
        assert!(eval_bool(
            &mut ctx2,
            "__v instanceof File && __v.name === 'a.bin' && __v._text === 'xyz' && __v.lastModified === 42"
        ));
        // Blob.slice/text/arrayBuffer do shim.
        assert!(eval_bool(
            &mut ctx,
            "(() => { const b = new Blob(['abcdef']).slice(1, 4, 'text/plain');
                      return b._text === 'bcd' && b.size === 3 && b.type === 'text/plain'; })()"
        ));
    }

    #[test]
    fn transfer_arraybuffer_detacha_de_verdade() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        assert!(eval_bool(
            &mut ctx,
            "(() => { const buf = new Uint8Array([1, 2, 3]).buffer;
                      const out = structuredClone({ buf }, { transfer: [buf] });
                      return buf.byteLength === 0
                        && new Uint8Array(out.buf).join(',') === '1,2,3'; })()"
        ));
        // Sem transfer: cópia, original intacto.
        assert!(eval_bool(
            &mut ctx,
            "(() => { const buf = new Uint8Array([9]).buffer;
                      const out = structuredClone(buf);
                      return buf.byteLength === 1 && out.byteLength === 1 && out !== buf; })()"
        ));
        // Duplicado / não-transferível / já detached: DataCloneError.
        for code in [
            "(() => { const b = new ArrayBuffer(2);
                       try { structuredClone(b, { transfer: [b, b] }); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
            "(() => { try { structuredClone(1, { transfer: [{}] }); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
            "(() => { const b = new ArrayBuffer(2);
                       structuredClone(b, { transfer: [b] });
                       try { structuredClone(1, { transfer: [b] }); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
            "(() => { const b = new Blob(['x']);
                       try { structuredClone(b, { transfer: [b] }); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
        ] {
            let name = eval(&mut ctx, code);
            assert_eq!(
                value_string(&name).as_deref(),
                Some("DataCloneError"),
                "{code}"
            );
        }
        // Falha de clone não detacha (atômico).
        assert!(eval_bool(
            &mut ctx,
            "(() => { const buf = new ArrayBuffer(4);
                      try { structuredClone({ f: () => 1 }, { transfer: [buf] }); }
                      catch (e) { return buf.byteLength === 4; }
                      return false; })()"
        ));
        // Transfer de buffer referenciado por view: view do clone ok,
        // view original detached junto.
        assert!(eval_bool(
            &mut ctx,
            "(() => { const u = new Uint8Array([5, 6]);
                      const out = structuredClone(u, { transfer: [u.buffer] });
                      return u.length === 0 && out.join(',') === '5,6'; })()"
        ));
    }

    #[test]
    fn message_channel_entrega_com_poll() {
        let registry = PortRegistry::new().into_shared();
        let mut ctx = Context::default();
        install_structured_clone_with_registry(&mut ctx, &registry).expect("install");
        eval(
            &mut ctx,
            "globalThis.__got = [];
             const ch = new MessageChannel();
             globalThis.__ch = ch;
             ch.port1.onmessage = (e) => __got.push('p1:' + e.data);
             ch.port2.addEventListener('message', (e) => __got.push('p2:' + e.data));
             ch.port2.postMessage('oi');
             ch.port1.postMessage('ola');",
        );
        // port2 não deu start: só p1 recebe neste poll.
        let n = poll_message_ports(&mut ctx, &registry).expect("poll");
        assert_eq!(n, 1);
        assert!(eval_bool(&mut ctx, "__got.join('|') === 'p1:oi'"));
        eval(&mut ctx, "__ch.port2.start()");
        let n = poll_message_ports(&mut ctx, &registry).expect("poll 2");
        assert_eq!(n, 1);
        assert!(eval_bool(&mut ctx, "__got.join('|') === 'p1:oi|p2:ola'"));
        // close: mensagem seguinte é descartada em silêncio.
        eval(
            &mut ctx,
            "__ch.port1.close(); __ch.port2.postMessage('tarde');",
        );
        assert_eq!(poll_message_ports(&mut ctx, &registry).expect("poll 3"), 0);
    }

    #[test]
    fn port_transfer_neuter_e_entanglement() {
        let registry = PortRegistry::new().into_shared();
        let mut ctx = Context::default();
        install_structured_clone_with_registry(&mut ctx, &registry).expect("install");
        // Sem transfer: DataCloneError.
        let name = eval(
            &mut ctx,
            "(() => { const ch = new MessageChannel();
                       try { structuredClone({ p: ch.port2 }); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
        );
        assert_eq!(value_string(&name).as_deref(), Some("DataCloneError"));
        eval(
            &mut ctx,
            "globalThis.__got = [];
             const ch = new MessageChannel();
             globalThis.__ch = ch;
             const out = structuredClone({ p: ch.port2 }, { transfer: [ch.port2] });
             globalThis.__moved = out.p;
             out.p.onmessage = (e) => __got.push('moved:' + e.data + ':' + e.ports.length);
             ch.port2.postMessage('do-neutered');
             ch.port1.postMessage('do-par');",
        );
        let n = poll_message_ports(&mut ctx, &registry).expect("poll");
        assert_eq!(n, 1, "só a do par entangled entrega");
        assert!(eval_bool(&mut ctx, "__got.join('|') === 'moved:do-par:0'"));
        assert!(eval_bool(
            &mut ctx,
            "__moved instanceof MessagePort && __moved !== __ch.port2"
        ));
    }

    #[test]
    fn offscreen_canvas_transfer_e_recusa_sem_transfer() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        assert!(eval_bool(
            &mut ctx,
            "(() => { const c = new OffscreenCanvas(64, 32);
                      c.getContext('2d').fillRect(1, 2, 3, 4);
                      const out = structuredClone(c, { transfer: [c] });
                      return c.width === 0 && c.height === 0
                        && out instanceof OffscreenCanvas
                        && out.width === 64 && out.height === 32
                        && out._ops.length === 1
                        && out.getContext('2d') !== null
                        && out.getContext('webgl') === null; })()"
        ));
        let name = eval(
            &mut ctx,
            "(() => { try { structuredClone(new OffscreenCanvas(4, 4)); return 'sem erro'; }
                       catch (e) { return e.name; } })()",
        );
        assert_eq!(value_string(&name).as_deref(), Some("DataCloneError"));
    }

    #[test]
    fn sab_clona_compartilhando_e_view_segue_backing() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        crate::wasm::install_webassembly(&mut ctx).expect("wasm");
        // SAB + view + DataView no mesmo grafo: identidade do
        // buffer preservada e escrita no clone vista no original
        // (compartilha, não copia).
        assert!(eval_bool(
            &mut ctx,
            "(() => { const sab = new SharedArrayBuffer(16);
                      const view = new Int32Array(sab);
                      const dv = new DataView(sab, 4, 4);
                      Atomics.store(view, 0, 41);
                      const out = structuredClone({ sab, view, dv, again: sab });
                      if (out.sab === sab) return false;
                      if (out.again !== out.sab) return false;
                      if (out.view.buffer !== out.sab) return false;
                      if (out.dv.buffer !== out.sab) return false;
                      Atomics.add(out.view, 0, 1);
                      return Atomics.load(view, 0) === 42
                        && out.dv.getInt32(0, true) === 0; })()"
        ));
        // Encode binário (IndexedDB) recusa SAB com erro declarado.
        let value = eval(&mut ctx, "new SharedArrayBuffer(8)");
        let clone =
            StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default()).expect("clone sab");
        let err = clone.encode(&CloneLimits::default()).unwrap_err();
        assert_eq!(err.name(), "DataCloneError");
    }

    #[test]
    fn memoria_shared_clona_compartilhando_e_sem_hook_recusa() {
        let mut ctx = Context::default();
        install_structured_clone(&mut ctx).expect("install");
        crate::wasm::install_webassembly(&mut ctx).expect("wasm");
        // Clone no mesmo contexto: objeto novo, mesma memória.
        assert!(eval_bool(
            &mut ctx,
            "(() => { const mem = new WebAssembly.Memory(
                        { initial: 1, maximum: 2, shared: true });
                      const heap = new Int32Array(mem.buffer);
                      Atomics.store(heap, 0, 7);
                      const out = structuredClone(mem);
                      if (out === mem) return false;
                      if (!(out.buffer instanceof SharedArrayBuffer)) return false;
                      Atomics.add(new Int32Array(out.buffer), 0, 1);
                      const same = Atomics.load(heap, 0) === 8;
                      out.grow(1);
                      return same && mem.buffer.byteLength === 131072
                        && out.buffer.byteLength === 131072; })()"
        ));
        // Memory não-shared: DataCloneError.
        let name = eval(
            &mut ctx,
            "(() => { try {
                        structuredClone(new WebAssembly.Memory({ initial: 1 }));
                        return 'sem erro';
                      } catch (e) { return e.name; } })()",
        );
        assert_eq!(value_string(&name).as_deref(), Some("DataCloneError"));
        // Token forjado: DataCloneError, não objeto plano.
        let name = eval(
            &mut ctx,
            "(() => { const fake = {};
                      Object.defineProperty(fake, '__tg_wasm_memory_token',
                        { value: 'tgmem:00000000000000000000000000000000' });
                      try { structuredClone(fake); return 'sem erro'; }
                      catch (e) { return e.name; } })()",
        );
        assert_eq!(value_string(&name).as_deref(), Some("DataCloneError"));
        // Destino sem WebAssembly (sem hook): DataCloneError.
        let value = eval(
            &mut ctx,
            "new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true })",
        );
        let clone = StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default())
            .expect("clone memory");
        assert!(matches!(clone.root_node(), CloneNode::WasmMemory(_)));
        let err = clone.encode(&CloneLimits::default()).unwrap_err();
        assert_eq!(err.name(), "DataCloneError");
        let mut bare = Context::default();
        let err = clone.to_js(&mut bare).unwrap_err();
        assert_eq!(err.name(), "DataCloneError");
        // Destino com WebAssembly: reconstrói compartilhando.
        let mut ctx2 = Context::default();
        crate::wasm::install_webassembly(&mut ctx2).expect("wasm2");
        let value2 = clone.to_js(&mut ctx2).expect("to_js com hook");
        ctx2.register_global_property(
            js_string!("__v"),
            value2,
            boa_engine::property::Attribute::all(),
        )
        .expect("registra");
        assert!(eval_bool(
            &mut ctx2,
            "__v instanceof WebAssembly.Memory && __v.buffer.byteLength === 65536"
        ));
    }
}

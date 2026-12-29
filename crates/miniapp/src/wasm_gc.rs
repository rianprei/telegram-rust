//! Heap GC WasmGC (Fase 3: coletor mark-sweep; Fase 2a-c:
//! compactação sob fragmentação, heap compartilhável entre
//! threads da família pthread e JS-held fraco/finalizável).
//!
//! Tipos são **canônicos estruturais** entre módulos (spec WasmGC):
//! cada rec-group é canonicalizado como um todo — referências a
//! tipos do próprio grupo viram índices relativos na chave,
//! referências a tipos anteriores viram o id canônico já alocado.
//! Dois módulos que declaram a mesma estrutura (inclusive grupos
//! recursivos mútuos isomorfos) recebem os mesmos ids canônicos, e
//! `ref.cast`/`ref.test` comparam por essa identidade + cadeia de
//! supertipos, nunca por instância.
//!
//! Objetos vivem num heap por instância (clones pthread
//! compartilham o heap da família) com cap de bytes e coletor
//! mark-sweep (Fase 3) + compactação copiadora sob fragmentação
//! (Fase 2b; JS-held/exceção são pinados): alocação
//! bump/free-list em chunks, coleta stop-the-world cooperativo
//! quando o gatilho de pressão dispara, e trap OOM limpo só
//! quando o conjunto vivo (ou o pinado fragmentado) não cabe no
//! cap (nunca abort/OOM do host). O
//! header de cada objeto carrega o id canônico do tipo dinâmico —
//! é o que o cast lê — mais tamanho/bit de marca p/ o sweep.
//! Codificação de referência (i64, igual ao resto do JIT):
//! `0` = null, bit baixo `1` = i31 empacotado, senão ponteiro
//! alinhado p/ objeto da arena (struct/array/caixa extern).
//! `externref` de JS segue `(root<<4)|2` (pequeno, tagueado); objeto GC convertido
//! p/ externref mantém a codificação GC (ponteiro/i31) e a fronteira
//! JS o expõe como objeto opaco registrado — nunca ponteiro cru.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Magic do header de objeto GC ("TGGC" + versão).
pub(crate) const GC_MAGIC: u64 = 0x5447_4743_0000_0001;
/// Magic de bloco livre (objeto coletado): cast/leitura via
/// `object_type` falha limpo; nunca ressuscita como objeto.
pub(crate) const GC_FREE_MAGIC: u64 = 0x5447_4743_4652_4545;
/// Id canônico reservado p/ caixa de `externref` (`any.convert_extern`).
pub(crate) const EXTERN_BOX_TYPE: u64 = u64::MAX - 1;
/// Header de struct/caixa: magic + type_id + size_flags.
pub(crate) const GC_HEADER_BYTES: usize = 24;
/// Header de array: magic + type_id + size_flags + len.
pub(crate) const GC_ARRAY_HEADER_BYTES: usize = 32;
/// Offset do id canônico do tipo dinâmico no header.
pub(crate) const TYPE_ID_OFFSET: usize = 8;
/// Offset de size_flags (tamanho | marca | livre) no header.
pub(crate) const SIZE_FLAGS_OFFSET: usize = 16;
/// Offset do comprimento (i32) no header de array.
pub(crate) const ARRAY_LEN_OFFSET: usize = 24;
/// Bits de size_flags: tamanho nos bits baixos (cap << 2^62).
const SIZE_MASK: u64 = (1 << 62) - 1;
const FREE_BIT: u64 = 1 << 62;
const MARK_BIT: u64 = 1 << 63;
/// Menor bloco (objeto ou livre): header arredondado a 16.
const MIN_BLOCK_BYTES: usize = 32;

/// Código de alvo abstrato p/ libcall de cast (ids concretos são
/// hashes com bit 62; abstratos vivem no topo do u64).
pub(crate) fn abstract_target_code(abs: AbstractHeap) -> u64 {
    u64::MAX - 0x100 - abs as u64
}

/// Decodifica alvo de cast da libcall: concreto ou abstrato.
pub(crate) fn decode_cast_target(code: u64) -> Option<CanonHeap> {
    if code >= u64::MAX - 0x100 - 11 {
        let index = (u64::MAX - 0x100 - code) as usize;
        let all = [
            AbstractHeap::Extern,
            AbstractHeap::NoExtern,
            AbstractHeap::Func,
            AbstractHeap::NoFunc,
            AbstractHeap::Any,
            AbstractHeap::Eq,
            AbstractHeap::I31,
            AbstractHeap::Array,
            AbstractHeap::Struct,
            AbstractHeap::None,
            AbstractHeap::Exn,
            AbstractHeap::NoExn,
        ];
        all.get(index).map(|abs| CanonHeap::Abstract(*abs))
    } else {
        Some(CanonHeap::Concrete(code))
    }
}

/// Heap type abstrato (hierarquias any/extern/func/exn).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AbstractHeap {
    Extern,
    NoExtern,
    Func,
    NoFunc,
    Any,
    Eq,
    I31,
    Array,
    Struct,
    None,
    Exn,
    NoExn,
}

impl AbstractHeap {
    /// Nome JS/spec do heap type (metadados `Module.imports/exports`).
    pub(crate) fn name(self) -> &'static str {
        match self {
            AbstractHeap::Extern => "externref",
            AbstractHeap::NoExtern => "noexternref",
            AbstractHeap::Func => "funcref",
            AbstractHeap::NoFunc => "nofuncref",
            AbstractHeap::Any => "anyref",
            AbstractHeap::Eq => "eqref",
            AbstractHeap::I31 => "i31ref",
            AbstractHeap::Array => "arrayref",
            AbstractHeap::Struct => "structref",
            AbstractHeap::None => "noneref",
            AbstractHeap::Exn => "exnref",
            AbstractHeap::NoExn => "noexnref",
        }
    }
}

/// Heap type no contexto de um módulo (concreto = índice do módulo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModuleHeap {
    Abstract(AbstractHeap),
    Concrete(u32),
}

/// Heap type canônico (concreto = id canônico global).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CanonHeap {
    Abstract(AbstractHeap),
    Concrete(u64),
}

/// Tipo de valor detalhado (módulo), p/ assinaturas/campos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModuleVal {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref { nullable: bool, heap: ModuleHeap },
}

/// Tipo de armazenamento de campo (módulo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModuleStorage {
    I8,
    I16,
    Val(ModuleVal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleField {
    pub mutable: bool,
    pub storage: ModuleStorage,
}

/// Definição de tipo declarada num módulo (antes de canonicalizar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleTypeDef {
    pub is_final: bool,
    pub supertype: Option<u32>,
    pub kind: ModuleTypeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModuleTypeKind {
    Func {
        params: Vec<ModuleVal>,
        results: Vec<ModuleVal>,
    },
    Struct {
        fields: Vec<ModuleField>,
    },
    Array {
        field: ModuleField,
    },
}

// ---------------------------------------------------------------------------
// Forma canônica (chave do registro global)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CanonRef {
    /// Posição dentro do rec-group sendo canonicalizado.
    Rel(u32),
    /// Id canônico de grupo anterior (ou já resolvido).
    Id(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CanonVal {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref { nullable: bool, heap: CanonHeapKey },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CanonHeapKey {
    Abstract(AbstractHeap),
    Concrete(CanonRef),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CanonStorage {
    I8,
    I16,
    Val(CanonVal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CanonField {
    mutable: bool,
    storage: CanonStorage,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CanonKind {
    Func {
        params: Vec<CanonVal>,
        results: Vec<CanonVal>,
    },
    Struct {
        fields: Vec<CanonField>,
    },
    Array {
        field: CanonField,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CanonDef {
    is_final: bool,
    supertype: Option<CanonRef>,
    kind: CanonKind,
}

/// Definição canônica resolvida (só ids), guardada no registro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredDef {
    pub is_final: bool,
    pub supertype: Option<u64>,
    pub kind: StoredKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoredKind {
    Func {
        params: Vec<CanonValStored>,
        results: Vec<CanonValStored>,
    },
    Struct {
        fields: Vec<StoredField>,
    },
    Array {
        field: StoredField,
    },
}

/// `CanonVal` com concreto resolvido p/ id (forma pública interna).
pub(crate) type CanonValStored = StoredVal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StoredVal {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref { nullable: bool, heap: CanonHeap },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum StoredStorage {
    I8,
    I16,
    Val(StoredVal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct StoredField {
    pub mutable: bool,
    pub storage: StoredStorage,
}

impl StoredField {
    /// (tamanho, alinhamento) do campo no layout do objeto.
    pub(crate) fn size_align(self) -> (usize, usize) {
        match self.storage {
            StoredStorage::I8 => (1, 1),
            StoredStorage::I16 => (2, 2),
            StoredStorage::Val(StoredVal::I32) | StoredStorage::Val(StoredVal::F32) => (4, 4),
            StoredStorage::Val(StoredVal::V128) => (16, 16),
            StoredStorage::Val(_) => (8, 8),
        }
    }
}

struct Registry {
    /// Chave = rec-group inteiro na forma canônica relativa.
    groups: HashMap<Vec<CanonDef>, Vec<u64>>,
    /// Id canônico determinístico (hash estrutural) -> definição.
    defs: HashMap<u64, StoredDef>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            groups: HashMap::new(),
            defs: HashMap::new(),
        })
    })
}

fn canon_val(
    val: ModuleVal,
    group_start: u32,
    group_len: u32,
    prior_ids: &[u64],
) -> Option<CanonVal> {
    Some(match val {
        ModuleVal::I32 => CanonVal::I32,
        ModuleVal::I64 => CanonVal::I64,
        ModuleVal::F32 => CanonVal::F32,
        ModuleVal::F64 => CanonVal::F64,
        ModuleVal::V128 => CanonVal::V128,
        ModuleVal::Ref { nullable, heap } => CanonVal::Ref {
            nullable,
            heap: match heap {
                ModuleHeap::Abstract(abs) => CanonHeapKey::Abstract(abs),
                ModuleHeap::Concrete(index) => {
                    CanonHeapKey::Concrete(canon_ref(index, group_start, group_len, prior_ids)?)
                }
            },
        },
    })
}

fn canon_ref(index: u32, group_start: u32, group_len: u32, prior_ids: &[u64]) -> Option<CanonRef> {
    if index >= group_start && index < group_start + group_len {
        Some(CanonRef::Rel(index - group_start))
    } else {
        prior_ids.get(index as usize).copied().map(CanonRef::Id)
    }
}

fn canon_field(
    field: ModuleField,
    group_start: u32,
    group_len: u32,
    prior_ids: &[u64],
) -> Option<CanonField> {
    Some(CanonField {
        mutable: field.mutable,
        storage: match field.storage {
            ModuleStorage::I8 => CanonStorage::I8,
            ModuleStorage::I16 => CanonStorage::I16,
            ModuleStorage::Val(val) => {
                CanonStorage::Val(canon_val(val, group_start, group_len, prior_ids)?)
            }
        },
    })
}

/// Hash estrutural determinístico do rec-group + posição: id
/// canônico estável entre processos (cache JIT quente continua
/// válido; identidade estrutural entre módulos é o próprio id).
/// Colisão de hash com definição diferente é detectada no
/// registro e rejeita o módulo (nunca confunde tipos).
fn canonical_id(key: &[CanonDef], position: usize) -> u64 {
    fn write_u64(out: &mut Vec<u8>, value: u64) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn write_ref(out: &mut Vec<u8>, reference: CanonRef) {
        match reference {
            CanonRef::Rel(pos) => {
                out.push(0);
                write_u64(out, u64::from(pos));
            }
            CanonRef::Id(id) => {
                out.push(1);
                write_u64(out, id);
            }
        }
    }
    fn write_val(out: &mut Vec<u8>, val: CanonVal) {
        match val {
            CanonVal::I32 => out.push(0),
            CanonVal::I64 => out.push(1),
            CanonVal::F32 => out.push(2),
            CanonVal::F64 => out.push(3),
            CanonVal::V128 => out.push(4),
            CanonVal::Ref { nullable, heap } => {
                out.push(5);
                out.push(u8::from(nullable));
                match heap {
                    CanonHeapKey::Abstract(abs) => {
                        out.push(0);
                        write_u64(out, abs as u64);
                    }
                    CanonHeapKey::Concrete(reference) => {
                        out.push(1);
                        write_ref(out, reference);
                    }
                }
            }
        }
    }
    fn write_field(out: &mut Vec<u8>, field: CanonField) {
        out.push(u8::from(field.mutable));
        match field.storage {
            CanonStorage::I8 => out.push(0),
            CanonStorage::I16 => out.push(1),
            CanonStorage::Val(val) => {
                out.push(2);
                write_val(out, val);
            }
        }
    }
    let mut bytes = Vec::new();
    write_u64(&mut bytes, key.len() as u64);
    for def in key {
        bytes.push(u8::from(def.is_final));
        match def.supertype {
            Some(reference) => {
                bytes.push(1);
                write_ref(&mut bytes, reference);
            }
            None => bytes.push(0),
        }
        match &def.kind {
            CanonKind::Func { params, results } => {
                bytes.push(0);
                write_u64(&mut bytes, params.len() as u64);
                for val in params {
                    write_val(&mut bytes, *val);
                }
                write_u64(&mut bytes, results.len() as u64);
                for val in results {
                    write_val(&mut bytes, *val);
                }
            }
            CanonKind::Struct { fields } => {
                bytes.push(1);
                write_u64(&mut bytes, fields.len() as u64);
                for field in fields {
                    write_field(&mut bytes, *field);
                }
            }
            CanonKind::Array { field } => {
                bytes.push(2);
                write_field(&mut bytes, *field);
            }
        }
    }
    write_u64(&mut bytes, position as u64);
    // FNV-1a 64 + finalizador splitmix64.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= hash >> 30;
    hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash ^= hash >> 27;
    hash = hash.wrapping_mul(0x94d0_49bb_1331_11eb);
    hash ^= hash >> 31;
    // Faixa reservada: nunca 0, nunca códigos abstratos/caixa.
    (hash >> 1) | (1u64 << 62)
}

/// Canonicaliza um rec-group: devolve os ids canônicos na ordem do
/// grupo. `prior_ids` = ids dos tipos anteriores do módulo (índice
/// do módulo -> id). `None` = referência p/ tipo ainda não
/// canonicalizado (módulo inválido/hostil — validação rejeita).
pub(crate) fn canonicalize_group(
    group_start: u32,
    defs: &[ModuleTypeDef],
    prior_ids: &[u64],
) -> Option<Vec<u64>> {
    let group_len = defs.len() as u32;
    let mut key = Vec::with_capacity(defs.len());
    for def in defs {
        let supertype = match def.supertype {
            Some(index) => Some(canon_ref(index, group_start, group_len, prior_ids)?),
            None => None,
        };
        let kind = match &def.kind {
            ModuleTypeKind::Func { params, results } => CanonKind::Func {
                params: params
                    .iter()
                    .map(|val| canon_val(*val, group_start, group_len, prior_ids))
                    .collect::<Option<Vec<_>>>()?,
                results: results
                    .iter()
                    .map(|val| canon_val(*val, group_start, group_len, prior_ids))
                    .collect::<Option<Vec<_>>>()?,
            },
            ModuleTypeKind::Struct { fields } => CanonKind::Struct {
                fields: fields
                    .iter()
                    .map(|field| canon_field(*field, group_start, group_len, prior_ids))
                    .collect::<Option<Vec<_>>>()?,
            },
            ModuleTypeKind::Array { field } => CanonKind::Array {
                field: canon_field(*field, group_start, group_len, prior_ids)?,
            },
        };
        key.push(CanonDef {
            is_final: def.is_final,
            supertype,
            kind,
        });
    }
    let mut reg = registry().lock().ok()?;
    if let Some(ids) = reg.groups.get(&key) {
        return Some(ids.clone());
    }
    let ids: Vec<u64> = (0..defs.len()).map(|i| canonical_id(&key, i)).collect();
    // Resolve Rel -> id alocado e guarda as definições.
    let resolve = |reference: CanonRef| -> u64 {
        match reference {
            CanonRef::Rel(pos) => ids[pos as usize],
            CanonRef::Id(id) => id,
        }
    };
    let resolve_val = |val: CanonVal| -> StoredVal {
        match val {
            CanonVal::I32 => StoredVal::I32,
            CanonVal::I64 => StoredVal::I64,
            CanonVal::F32 => StoredVal::F32,
            CanonVal::F64 => StoredVal::F64,
            CanonVal::V128 => StoredVal::V128,
            CanonVal::Ref { nullable, heap } => StoredVal::Ref {
                nullable,
                heap: match heap {
                    CanonHeapKey::Abstract(abs) => CanonHeap::Abstract(abs),
                    CanonHeapKey::Concrete(reference) => CanonHeap::Concrete(resolve(reference)),
                },
            },
        }
    };
    let resolve_field = |field: CanonField| -> StoredField {
        StoredField {
            mutable: field.mutable,
            storage: match field.storage {
                CanonStorage::I8 => StoredStorage::I8,
                CanonStorage::I16 => StoredStorage::I16,
                CanonStorage::Val(val) => StoredStorage::Val(resolve_val(val)),
            },
        }
    };
    for (position, def) in key.iter().enumerate() {
        let stored = StoredDef {
            is_final: def.is_final,
            supertype: def.supertype.map(resolve),
            kind: match &def.kind {
                CanonKind::Func { params, results } => StoredKind::Func {
                    params: params.iter().map(|val| resolve_val(*val)).collect(),
                    results: results.iter().map(|val| resolve_val(*val)).collect(),
                },
                CanonKind::Struct { fields } => StoredKind::Struct {
                    fields: fields.iter().map(|field| resolve_field(*field)).collect(),
                },
                CanonKind::Array { field } => StoredKind::Array {
                    field: resolve_field(*field),
                },
            },
        };
        match reg.defs.get(&ids[position]) {
            Some(existing) if *existing != stored => {
                // Colisão de hash estrutural: rejeita o módulo em
                // vez de confundir tipos (segurança de cast).
                return None;
            }
            Some(_) => {}
            None => {
                reg.defs.insert(ids[position], stored);
            }
        }
    }
    reg.groups.insert(key, ids.clone());
    Some(ids)
}

/// Definição canônica por id (clone; registro é global e imutável
/// por id — ids nunca são reusados).
pub(crate) fn stored_def(id: u64) -> Option<StoredDef> {
    registry().lock().ok()?.defs.get(&id).cloned()
}

/// Layout de struct: offsets dos campos + tamanho total do objeto
/// (header incluso, alinhado a 8). Campos na ordem declarada, cada
/// um alinhado ao seu alinhamento natural (packed i8/i16 compactam).
pub(crate) fn struct_layout(fields: &[StoredField]) -> (Vec<usize>, usize) {
    let mut offsets = Vec::with_capacity(fields.len());
    let mut cursor = GC_HEADER_BYTES;
    for field in fields {
        let (size, align) = field.size_align();
        cursor = cursor.div_ceil(align) * align;
        offsets.push(cursor);
        cursor += size;
    }
    (offsets, cursor.div_ceil(8) * 8)
}

/// Offset do primeiro elemento de array + stride.
pub(crate) fn array_layout(field: StoredField) -> (usize, usize) {
    let (size, align) = field.size_align();
    let base = GC_ARRAY_HEADER_BYTES.div_ceil(align) * align;
    (base, size)
}

/// `sub` é subtipo de `sup` na hierarquia de tipos concretos
/// (cadeia de supertipos, teto de profundidade contra ciclo hostil
/// — a validação já proíbe ciclo, o teto é defesa)?
pub(crate) fn is_subtype_of(sub: u64, sup: u64) -> bool {
    let mut current = Some(sub);
    for _ in 0..=1024 {
        match current {
            Some(id) if id == sup => return true,
            Some(id) => current = stored_def(id).and_then(|def| def.supertype),
            None => return false,
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Codificação de valores e teste de cast
// ---------------------------------------------------------------------------

/// `ref.i31`: empacota os 31 bits baixos com tag no bit 0.
pub(crate) fn i31_encode(value: i32) -> i64 {
    (((value as u32) & 0x7fff_ffff) as i64) << 1 | 1
}

pub(crate) fn is_i31(value: i64) -> bool {
    value & 1 == 1
}

/// Header de objeto GC válido? Devolve o type_id dinâmico.
/// Valores internos só nascem de alocação/i31/null/fronteira
/// conferida; o magic é defesa em profundidade contra forjado.
pub(crate) fn object_type(value: i64) -> Option<u64> {
    registered_object(value).map(|(_, type_id, _)| type_id)
}

/// Valida codificação contra o registro global de chunks vivos:
/// (endereço, type_id, tamanho) só se cair em início exato de
/// bloco de chunk registrado (de qualquer heap, aposentado ou
/// retido), com magic/tamanho sãos. Codificação velha de heap já
/// liberado (payload de exceção vazado, JS-held de instância
/// morta) é rejeitada sem dereferenciar memória liberada.
fn registered_object(value: i64) -> Option<(usize, u64, usize)> {
    if value < 4096 || value & 0xf != 0 {
        return None;
    }
    let addr = value as usize;
    let registry = chunk_registry().read().unwrap_or_else(|e| e.into_inner());
    let (base, meta) = registry.iter().find(|(base, meta)| {
        addr >= **base && addr < **base + meta.used.load(std::sync::atomic::Ordering::SeqCst)
    })?;
    let offset = addr - base;
    if !meta.is_start(offset) {
        return None;
    }
    // SAFETY: início exato dentro de chunk registrado; o Drop
    // do chunk desregistra (write lock) antes de liberar os
    // dados, então segurar o read lock mantém os dados vivos
    // durante a leitura do header.
    let (magic, type_id, size_flags) = unsafe {
        let ptr = addr as *const u8;
        (
            *(ptr as *const u64),
            *(ptr.add(TYPE_ID_OFFSET) as *const u64),
            *(ptr.add(SIZE_FLAGS_OFFSET) as *const u64),
        )
    };
    if magic != GC_MAGIC || size_flags & FREE_BIT != 0 {
        return None;
    }
    let size = (size_flags & SIZE_MASK) as usize;
    let used = meta.used.load(std::sync::atomic::Ordering::SeqCst);
    if !(MIN_BLOCK_BYTES..=256 * 1024 * 1024).contains(&size)
        || !size.is_multiple_of(16)
        || offset + size > used
    {
        return None;
    }
    Some((addr, type_id, size))
}

/// Comprimento de array (header), se for array de verdade.
pub(crate) fn array_len(value: i64) -> Option<u32> {
    let type_id = object_type(value)?;
    match stored_def(type_id)?.kind {
        StoredKind::Array { .. } => {
            // SAFETY: idem object_type; len no ARRAY_LEN_OFFSET.
            let len = unsafe { *((value as *const u8).add(ARRAY_LEN_OFFSET) as *const u64) };
            u32::try_from(len).ok()
        }
        _ => None,
    }
}

/// Teste de cast `ref.test`/`ref.cast`/`br_on_cast`: o valor casa
/// com o heap type alvo? `nullable` = forma nullable do alvo
/// (null casa só nela). Hierarquias: any ⊇ eq ⊇ {i31, struct,
/// array, concreto struct/array}; extern só caixa extern (valor
/// any) — externref cru de JS não é anyref e nunca chega aqui como
/// operando de cast GC (a validação separa as hierarquias).
pub(crate) fn cast_test(value: i64, target: CanonHeap, nullable: bool) -> bool {
    if value == 0 {
        return nullable;
    }
    match target {
        CanonHeap::Abstract(AbstractHeap::Any) => is_i31(value) || object_type(value).is_some(),
        CanonHeap::Abstract(AbstractHeap::Eq) => {
            if is_i31(value) {
                return true;
            }
            match object_type(value) {
                // Caixa extern é eq (any.convert_extern produz eqref
                // na prática dos motores: extern box é subtipo de eq).
                Some(EXTERN_BOX_TYPE) => true,
                Some(type_id) => matches!(
                    stored_def(type_id).map(|def| def.kind),
                    Some(StoredKind::Struct { .. }) | Some(StoredKind::Array { .. })
                ),
                None => false,
            }
        }
        CanonHeap::Abstract(AbstractHeap::I31) => is_i31(value),
        CanonHeap::Abstract(AbstractHeap::Struct) => match object_type(value) {
            Some(type_id) => matches!(
                stored_def(type_id).map(|def| def.kind),
                Some(StoredKind::Struct { .. })
            ),
            None => false,
        },
        CanonHeap::Abstract(AbstractHeap::Array) => match object_type(value) {
            Some(type_id) => matches!(
                stored_def(type_id).map(|def| def.kind),
                Some(StoredKind::Array { .. })
            ),
            None => false,
        },
        CanonHeap::Abstract(AbstractHeap::None) => false,
        CanonHeap::Abstract(AbstractHeap::Extern) => object_type(value) == Some(EXTERN_BOX_TYPE),
        CanonHeap::Abstract(AbstractHeap::NoExtern)
        | CanonHeap::Abstract(AbstractHeap::Func)
        | CanonHeap::Abstract(AbstractHeap::NoFunc)
        | CanonHeap::Abstract(AbstractHeap::Exn)
        | CanonHeap::Abstract(AbstractHeap::NoExn) => false,
        CanonHeap::Concrete(sup) => match object_type(value) {
            Some(type_id) if type_id != EXTERN_BOX_TYPE => is_subtype_of(type_id, sup),
            _ => false,
        },
    }
}

/// Subtipo entre heap types canônicos (linkagem/import/export e
/// fronteira JS): `sub <: sup`?
pub(crate) fn heap_subtype(sub: CanonHeap, sup: CanonHeap) -> bool {
    use AbstractHeap as A;
    if sub == sup {
        return true;
    }
    match (sub, sup) {
        (CanonHeap::Concrete(id), CanonHeap::Concrete(sup_id)) => is_subtype_of(id, sup_id),
        (CanonHeap::Concrete(id), CanonHeap::Abstract(abs)) => match stored_def(id) {
            Some(def) => match def.kind {
                StoredKind::Struct { .. } => matches!(abs, A::Struct | A::Eq | A::Any),
                StoredKind::Array { .. } => matches!(abs, A::Array | A::Eq | A::Any),
                StoredKind::Func { .. } => matches!(abs, A::Func),
            },
            None => false,
        },
        (CanonHeap::Abstract(a), CanonHeap::Abstract(b)) => matches!(
            (a, b),
            (A::None, A::Struct | A::Array | A::I31 | A::Eq | A::Any)
                | (A::Struct | A::Array | A::I31, A::Eq | A::Any)
                | (A::Eq, A::Any)
                | (A::NoFunc, A::Func)
                | (A::NoExtern, A::Extern)
                | (A::NoExn, A::Exn)
        ),
        (CanonHeap::Abstract(A::None), CanonHeap::Concrete(id)) => matches!(
            stored_def(id).map(|def| def.kind),
            Some(StoredKind::Struct { .. }) | Some(StoredKind::Array { .. })
        ),
        (CanonHeap::Abstract(A::NoFunc), CanonHeap::Concrete(id)) => matches!(
            stored_def(id).map(|def| def.kind),
            Some(StoredKind::Func { .. })
        ),
        _ => false,
    }
}

/// Tipo de valor canônico é subtipo do outro (com nulidade)?
pub(crate) fn val_subtype(sub: StoredVal, sup: StoredVal) -> bool {
    match (sub, sup) {
        (
            StoredVal::Ref {
                nullable: sub_null,
                heap: sub_heap,
            },
            StoredVal::Ref {
                nullable: sup_null,
                heap: sup_heap,
            },
        ) => (sup_null || !sub_null) && heap_subtype(sub_heap, sup_heap),
        _ => sub == sup,
    }
}

// Heap por instância: mark-sweep não-móvel (Fase 3)
// ---------------------------------------------------------------------------
//
// Escolha de desenho (fragmentação/custo/auditabilidade): chunks
// estáveis nunca movidos (ponteiros/codificações estáveis, sem
// forwarding nem atualização de raízes), objetos com tamanho no
// header e varredura linear dos chunks no sweep, que coalesce
// blocos livres adjacentes e reconstrói uma free-list única
// ordenada por endereço. Alocação é first-fit com split nessa
// lista (lixo contíguo vira um bloco só, então o caso comum de
// loop alocando descartáveis reusa um bloco grande em O(1)
// amortizado pelo hint) e bump no chunk corrente quando não há
// bloco livre que sirva. Classes de tamanho fixas fragmentariam
// arrays de tamanhos variados e exigiriam listas por classe sem
// ganho aqui; bitmap lateral duplicaria estado que o header já
// carrega (tamanho+marca). O bitmap que existe é só de inícios de
// objeto por chunk, p/ validar raízes conservadoras (payload de
// exceção) sem seguir ponteiro interior/forjado.
//
// Sem coleta geracional e sem mutação concorrente do mesmo heap
// (heap local à instância/thread dona; objeto GC cruzando
// pthread/Worker p/ outro heap é limite declarado), não há
// barreira de escrita: a marcação é stop-the-world na thread que
// aloca, com o mutador parado no safepoint da libcall de alocação.

/// Estatísticas do coletor (teste/benchmark, sem timing frágil:
/// contadores determinísticos + pausas medidas).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GcStats {
    pub allocated_objects: u64,
    pub collected_objects: u64,
    pub collections: u64,
    pub live_objects: u64,
    pub live_bytes: usize,
    pub reserved_bytes: usize,
    pub total_pause_ns: u64,
    pub max_pause_ns: u64,
    /// Compactações copiadoras (fragmentação) e objetos movidos.
    pub compactions: u64,
    pub moved_objects: u64,
    pub moved_bytes: usize,
}

/// Meta compartilhada do chunk p/ o registro global: permite
/// validar codificação estrangeira/velha sem dereferenciar
/// memória liberada.
struct ChunkMeta {
    used: std::sync::atomic::AtomicUsize,
    /// Bitmap de inícios de bloco (1 bit por 16 bytes).
    starts: std::sync::Mutex<Vec<u64>>,
}

impl ChunkMeta {
    fn is_start(&self, offset: usize) -> bool {
        let index = offset / 16;
        self.starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(index / 64)
            .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }
}

/// Registro global base -> meta de todos os chunks vivos
/// (heaps, aposentados, retidos por JS-held). Chunk entra na
/// criação e sai no Drop.
fn chunk_registry(
) -> &'static std::sync::RwLock<std::collections::HashMap<usize, std::sync::Arc<ChunkMeta>>> {
    static REGISTRY: std::sync::OnceLock<
        std::sync::RwLock<std::collections::HashMap<usize, std::sync::Arc<ChunkMeta>>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

struct GcChunk {
    data: Box<[u8]>,
    /// Bytes varríveis a partir do início (objetos+livres).
    used: usize,
    /// Bytes deste chunk que contam p/ o cap (`reserved` é a
    /// soma): extensão bump-alocada, sem a cauda virgem; chunk
    /// retido por pinado conta até o fim do último pinado.
    accounted: usize,
    meta: std::sync::Arc<ChunkMeta>,
}

impl GcChunk {
    fn new(len: usize) -> Self {
        let chunk = Self {
            data: vec![0u8; len].into_boxed_slice(),
            used: 0,
            accounted: 0,
            meta: std::sync::Arc::new(ChunkMeta {
                used: std::sync::atomic::AtomicUsize::new(0),
                starts: std::sync::Mutex::new(Vec::new()),
            }),
        };
        chunk_registry()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chunk.base(), std::sync::Arc::clone(&chunk.meta));
        chunk
    }
    fn base(&self) -> usize {
        self.data.as_ptr() as usize
    }
    fn set_used(&mut self, used: usize) {
        self.used = used;
        self.meta
            .used
            .store(used, std::sync::atomic::Ordering::SeqCst);
    }
    fn set_start(&mut self, offset: usize) {
        let index = offset / 16;
        let mut starts = self.meta.starts.lock().unwrap_or_else(|e| e.into_inner());
        if index / 64 >= starts.len() {
            starts.resize(index / 64 + 1, 0);
        }
        starts[index / 64] |= 1u64 << (index % 64);
    }
    fn is_start(&self, offset: usize) -> bool {
        self.meta.is_start(offset)
    }
    fn clear_starts(&mut self) {
        self.meta
            .starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .for_each(|word| *word = 0);
    }
}

impl Drop for GcChunk {
    fn drop(&mut self) {
        chunk_registry()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.base());
    }
}

/// Info de traço por tipo canônico (cache global imutável por id):
/// onde estão as referências dentro do objeto.
enum TraceInfo {
    Struct {
        ref_offsets: Vec<usize>,
    },
    Array {
        first: usize,
        stride: usize,
    },
    /// Caixa extern / função / desconhecido: payload conservador
    /// no offset do header (só marca se apontar p/ início exato).
    Leaf,
}

fn trace_info(type_id: u64) -> std::sync::Arc<TraceInfo> {
    static CACHE: OnceLock<Mutex<HashMap<u64, std::sync::Arc<TraceInfo>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(info) = guard.get(&type_id) {
            return std::sync::Arc::clone(info);
        }
    }
    let info = match stored_def(type_id).map(|def| def.kind) {
        Some(StoredKind::Struct { fields }) => {
            let (offsets, _) = struct_layout(&fields);
            let ref_offsets = fields
                .iter()
                .zip(offsets.iter())
                .filter(|(field, _)| {
                    matches!(field.storage, StoredStorage::Val(StoredVal::Ref { .. }))
                })
                .map(|(_, offset)| *offset)
                .collect();
            TraceInfo::Struct { ref_offsets }
        }
        Some(StoredKind::Array { field })
            if matches!(field.storage, StoredStorage::Val(StoredVal::Ref { .. })) =>
        {
            let (first, stride) = array_layout(field);
            TraceInfo::Array { first, stride }
        }
        _ => TraceInfo::Leaf,
    };
    let info = std::sync::Arc::new(info);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(type_id, std::sync::Arc::clone(&info));
    }
    info
}

/// Raízes JS-held globais com refcount: codificações de objetos
/// GC expostos ao JS como opacos (`gc_object_value` na
/// integração). Fase 2c: o opaco é objeto nativo Boa com
/// finalizer — quando o JS solta a última referência e o GC do
/// Boa coleta o opaco, `unregister_js_held` derruba o refcount e
/// o objeto WASM volta a ser coletável (antes: entrada eterna,
/// objeto exposto nunca coletava). Refcount porque a mesma
/// codificação pode ter opaco vivo em mais de um contexto. A
/// marcação filtra por faixa do heap que coleta, então
/// codificação de outro heap é ignorada.
fn js_held() -> &'static Mutex<HashMap<i64, u32>> {
    static HELD: OnceLock<Mutex<HashMap<i64, u32>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn register_js_held(encoding: i64) {
    if encoding != 0 {
        if let Ok(mut held) = js_held().lock() {
            *held.entry(encoding).or_insert(0) += 1;
        }
    }
}

/// Finalizer do opaco JS: solta uma referência JS-held e tenta
/// reclamar chunks retidos de heap já dropado (ver `Drop` de
/// `GcHeap`) cujo último opaco morreu.
pub(crate) fn unregister_js_held(encoding: i64) {
    if encoding == 0 {
        return;
    }
    if let Ok(mut held) = js_held().lock() {
        if let Some(count) = held.get_mut(&encoding) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(&encoding);
            }
        }
    }
    reclaim_leaked_chunks();
}

pub(crate) fn js_held_roots() -> Vec<i64> {
    js_held()
        .lock()
        .map(|held| held.keys().copied().collect())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn js_held_count(encoding: i64) -> u32 {
    js_held()
        .lock()
        .map(|held| held.get(&encoding).copied().unwrap_or(0))
        .unwrap_or(0)
}

/// Chunks de heap dropado com opaco JS ainda vivo: retidos (não
/// vazados p/ sempre) até o último opaco da faixa ser
/// finalizado; aí o chunk é liberado de verdade.
fn leaked_chunks() -> &'static Mutex<Vec<GcChunk>> {
    static LEAKED: OnceLock<Mutex<Vec<GcChunk>>> = OnceLock::new();
    LEAKED.get_or_init(|| Mutex::new(Vec::new()))
}

fn reclaim_leaked_chunks() {
    let held = js_held_roots();
    if let Ok(mut leaked) = leaked_chunks().lock() {
        leaked.retain(|chunk| {
            let (lo, hi) = (chunk.base(), chunk.base() + chunk.data.len());
            held.iter()
                .any(|value| (*value as usize) >= lo && (*value as usize) < hi)
        });
    }
}

/// Coleta em andamento em algum heap (guarda RW da fronteira
/// JS): enquanto um coletor marca/varre/compacta, thread JS não
/// pode publicar codificação GC nova (opaco/tabela/global/
/// import) — a raiz nova escaparia da marcação; e coletor não
/// começa enquanto uma publicação JS está em curso (objeto em
/// trânsito na fronteira ainda sem raiz enumerável). Esperas
/// limitadas dos dois lados: estourar adia a coleta ou erra
/// limpo na fronteira, nunca corre em silêncio nem trava p/
/// sempre. Coletor nunca roda JS na própria thread.
struct CollectionState {
    collecting: u32,
    publishers: u32,
}

fn collection_guard() -> &'static (Mutex<CollectionState>, Condvar) {
    static GUARD: OnceLock<(Mutex<CollectionState>, Condvar)> = OnceLock::new();
    GUARD.get_or_init(|| {
        (
            Mutex::new(CollectionState {
                collecting: 0,
                publishers: 0,
            }),
            Condvar::new(),
        )
    })
}

pub(crate) struct CollectionGuard;

/// Começa coleta: bloqueia publicações novas e espera as em
/// curso drenarem (teto `timeout`; `None` = adia a coleta).
pub(crate) fn begin_collection(timeout: Duration) -> Option<CollectionGuard> {
    let (lock, wake) = collection_guard();
    let deadline = Instant::now() + timeout;
    let mut state = match lock.lock() {
        Ok(state) => state,
        Err(poisoned) => poisoned.into_inner(),
    };
    state.collecting += 1;
    while state.publishers > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            state.collecting -= 1;
            wake.notify_all();
            return None;
        }
        match wake.wait_timeout(state, remaining) {
            Ok((guard, _)) => state = guard,
            Err(poisoned) => state = poisoned.into_inner().0,
        }
    }
    Some(CollectionGuard)
}

impl Drop for CollectionGuard {
    fn drop(&mut self) {
        let (lock, wake) = collection_guard();
        if let Ok(mut state) = lock.lock() {
            state.collecting = state.collecting.saturating_sub(1);
        }
        wake.notify_all();
    }
}

pub(crate) struct PublishGuard;

/// Publicação JS de codificação GC: espera nenhuma coleta estar
/// em andamento e segura o coletor fora até o guard cair (raiz
/// registrada/armazenada). `None` = teto estourado.
pub(crate) fn publish_guard(timeout: Duration) -> Option<PublishGuard> {
    let (lock, wake) = collection_guard();
    let deadline = Instant::now() + timeout;
    let mut state = match lock.lock() {
        Ok(state) => state,
        Err(poisoned) => poisoned.into_inner(),
    };
    while state.collecting > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match wake.wait_timeout(state, remaining) {
            Ok((guard, _)) => state = guard,
            Err(poisoned) => state = poisoned.into_inner().0,
        }
    }
    state.publishers += 1;
    Some(PublishGuard)
}

impl Drop for PublishGuard {
    fn drop(&mut self) {
        let (lock, wake) = collection_guard();
        if let Ok(mut state) = lock.lock() {
            state.publishers = state.publishers.saturating_sub(1);
        }
        wake.notify_all();
    }
}

/// Instanciação/clone em andamento avaliando const-exprs:
/// valores GC vivem em `Vec` do host ainda sem raiz enumerável,
/// então coletor de outro heap/thread adia (limitado) em vez de
/// coletar objeto em trânsito de init.
fn init_guard() -> &'static (Mutex<u32>, Condvar) {
    static GUARD: OnceLock<(Mutex<u32>, Condvar)> = OnceLock::new();
    GUARD.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

pub(crate) struct InitGuard;

pub(crate) fn begin_init() -> InitGuard {
    let (lock, _) = init_guard();
    if let Ok(mut count) = lock.lock() {
        *count += 1;
    }
    InitGuard
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        let (lock, wake) = init_guard();
        if let Ok(mut count) = lock.lock() {
            *count = count.saturating_sub(1);
        }
        wake.notify_all();
    }
}

pub(crate) fn wait_no_init(timeout: Duration) -> bool {
    let (lock, wake) = init_guard();
    let deadline = Instant::now() + timeout;
    let mut count = match lock.lock() {
        Ok(count) => count,
        Err(poisoned) => poisoned.into_inner(),
    };
    while *count > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match wake.wait_timeout(count, remaining) {
            Ok((guard, _)) => count = guard,
            Err(poisoned) => count = poisoned.into_inner().0,
        }
    }
    true
}

/// Heap GC de uma instância/família pthread: cap duro de bytes
/// reservados (soma do `accounted` dos chunks; reuso de bloco
/// livre não aumenta), coletor mark-sweep + compactação sob
/// fragmentação disparados por pressão.
pub(crate) struct GcHeap {
    chunks: Vec<GcChunk>,
    /// Chunks aposentados na última coleta/compactação (headers
    /// invalidados): codificação velha inalcançável lê magic
    /// livre e falha limpo em vez de memória liberada. Liberados
    /// na coleta seguinte ou no drop (host ≤ cap + aposentados
    /// ≤ cap + arredondamento de chunk, declarado).
    retired: Vec<GcChunk>,
    /// Índices de chunks ordenados por base (busca binária).
    chunk_order: Vec<usize>,
    /// Offset livre (bump) no último chunk.
    bump: usize,
    /// Bytes já reservados por bump (conta p/ o cap).
    reserved: usize,
    cap: usize,
    /// Blocos livres coalescidos (endereço, tamanho), por endereço.
    free_list: Vec<(usize, usize)>,
    free_hint: usize,
    /// Bytes alocados desde a última coleta (gatilho de pressão).
    allocated_since_gc: usize,
    /// Margem de alocação entre coletas (adaptativa pelo vivo).
    gc_margin: usize,
    /// Coleta desligada durante instanciação (const-exprs seguram
    /// valores em Vec do host ainda sem raiz enumerável).
    collect_enabled: bool,
    /// Internação de caixas extern por codificação externref.
    /// Não é raiz: caixa inalcançável é coletada e a entrada
    /// podada no sweep (re-conversão cria caixa nova, identidade
    /// antiga era inobservável); caixa alcançável mantém entrada
    /// e identidade (`ref.eq` de conversões do mesmo externref).
    extern_intern: HashMap<i64, i64>,
    stats: GcStats,
}

impl Drop for GcHeap {
    fn drop(&mut self) {
        // JS pode ainda segurar opaco deste heap: reter os chunks
        // no registro global (limitado pelo cap) até o finalizer
        // do último opaco da faixa reclamar, em vez de deixar
        // codificação pendurada p/ cast futuro ler memória
        // liberada ou vazar p/ sempre. Sem JS-held, libera normal.
        let held = js_held_roots();
        if held.is_empty() {
            return;
        }
        let ranges: Vec<(usize, usize)> = self
            .chunks
            .iter()
            .map(|chunk| (chunk.base(), chunk.base() + chunk.data.len()))
            .collect();
        if held.iter().any(|value| {
            ranges
                .iter()
                .any(|(lo, hi)| (*value as usize) >= *lo && (*value as usize) < *hi)
        }) {
            if let Ok(mut leaked) = leaked_chunks().lock() {
                leaked.append(&mut self.chunks);
            } else {
                for chunk in std::mem::take(&mut self.chunks) {
                    std::mem::forget(chunk);
                }
            }
        }
    }
}

impl GcHeap {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            chunks: Vec::new(),
            retired: Vec::new(),
            chunk_order: Vec::new(),
            bump: 0,
            reserved: 0,
            cap,
            free_list: Vec::new(),
            free_hint: 0,
            allocated_since_gc: 0,
            gc_margin: (cap / 4).clamp(1024, 1024 * 1024),
            collect_enabled: false,
            extern_intern: HashMap::new(),
            stats: GcStats::default(),
        }
    }

    pub(crate) fn set_collect_enabled(&mut self, enabled: bool) {
        self.collect_enabled = enabled;
    }

    pub(crate) fn collect_enabled(&self) -> bool {
        self.collect_enabled
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.reserved
    }

    pub(crate) fn cap_bytes(&self) -> usize {
        self.cap
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> GcStats {
        GcStats {
            reserved_bytes: self.reserved,
            ..self.stats
        }
    }

    fn rounded(bytes: usize) -> usize {
        bytes.div_ceil(16) * 16
    }

    /// Pressão p/ coletar antes desta alocação? Gatilho por
    /// bytes alocados desde a última coleta (margem adaptativa)
    /// ou alocação que não cabe em bloco livre nem na reserva.
    pub(crate) fn needs_collect(&self, bytes: usize) -> bool {
        if !self.collect_enabled || self.reserved == 0 {
            return false;
        }
        if self.allocated_since_gc >= self.gc_margin {
            return true;
        }
        let bytes = Self::rounded(bytes.max(MIN_BLOCK_BYTES));
        self.reserved.saturating_add(bytes) > self.cap
            && !self.free_list.iter().any(|(_, size)| *size >= bytes)
    }

    fn write_header(ptr: *mut u8, type_id: u64, size: usize) {
        // SAFETY: ptr é bloco deste heap com `size` bytes.
        unsafe {
            std::ptr::write(ptr as *mut u64, GC_MAGIC);
            std::ptr::write(ptr.add(TYPE_ID_OFFSET) as *mut u64, type_id);
            std::ptr::write(ptr.add(SIZE_FLAGS_OFFSET) as *mut u64, size as u64);
        }
    }

    /// Aloca objeto zerado de `bytes` (alinhado a 16) com header.
    /// Não coleta: quem chama decide coletar antes (raízes) via
    /// `needs_collect`/`collect`. `None` = sem bloco livre e cap
    /// de reserva estourado (trap OOM limpo no chamador).
    pub(crate) fn alloc(&mut self, type_id: u64, bytes: usize) -> Option<i64> {
        let bytes = Self::rounded(bytes.max(MIN_BLOCK_BYTES));
        // First-fit na free-list (com split), a partir do hint.
        if !self.free_list.is_empty() {
            let start = self.free_hint.min(self.free_list.len() - 1);
            for step in 0..self.free_list.len() {
                let index = (start + step) % self.free_list.len();
                let (addr, size) = self.free_list[index];
                if size < bytes {
                    continue;
                }
                let remainder = size - bytes;
                let object_size = if remainder >= MIN_BLOCK_BYTES {
                    // Split: resto continua livre no mesmo índice.
                    self.free_list[index] = (addr + bytes, remainder);
                    self.free_hint = index;
                    if let Some(chunk) = self.chunk_containing(addr + bytes) {
                        chunk.set_start(addr + bytes - chunk.base());
                    }
                    // Header do resto livre.
                    // SAFETY: resto é bloco livre deste heap.
                    unsafe {
                        let rest = (addr + bytes) as *mut u8;
                        std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                        std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                        std::ptr::write(
                            rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                            remainder as u64 | FREE_BIT,
                        );
                    }
                    bytes
                } else {
                    self.free_list.remove(index);
                    self.free_hint = index.min(self.free_list.len().saturating_sub(1));
                    size
                };
                // SAFETY: bloco livre deste heap, tamanho conferido.
                unsafe {
                    std::ptr::write_bytes(addr as *mut u8, 0, object_size);
                }
                Self::write_header(addr as *mut u8, type_id, object_size);
                self.stats.allocated_objects += 1;
                self.allocated_since_gc += object_size;
                return Some(addr as i64);
            }
        }
        // Bump: reserva conta p/ o cap (teto duro).
        if self.reserved.checked_add(bytes)? > self.cap {
            return None;
        }
        // Objeto grande ganha chunk próprio exato: não fragmenta
        // o chunk de objetos pequenos nem desperdiça cauda.
        let need_new = bytes > 16 * 1024
            || match self.chunks.last() {
                Some(chunk) => self.bump + bytes > chunk.data.len(),
                None => true,
            };
        if need_new {
            // Cauda do chunk anterior vira bloco livre varrível.
            if let Some(chunk) = self.chunks.last_mut() {
                let tail = chunk.data.len() - self.bump;
                if tail >= MIN_BLOCK_BYTES {
                    let addr = chunk.base() + self.bump;
                    chunk.set_start(self.bump);
                    chunk.set_used(chunk.data.len());
                    // SAFETY: cauda virgem do chunk.
                    unsafe {
                        let rest = addr as *mut u8;
                        std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                        std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                        std::ptr::write(
                            rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                            tail as u64 | FREE_BIT,
                        );
                    }
                    self.free_list.push((addr, tail));
                }
            }
            let chunk_len = if bytes > 16 * 1024 {
                bytes
            } else {
                bytes.max(64 * 1024)
            };
            let chunk = GcChunk::new(chunk_len);
            let base = chunk.base();
            self.chunks.push(chunk);
            let index = self.chunks.len() - 1;
            let pos = self
                .chunk_order
                .partition_point(|other| self.chunks[*other].base() < base);
            self.chunk_order.insert(pos, index);
            self.bump = 0;
        }
        let chunk = self.chunks.last_mut()?;
        let offset = self.bump;
        let ptr = unsafe { chunk.data.as_mut_ptr().add(offset) };
        chunk.set_start(offset);
        self.bump += bytes;
        chunk.set_used(self.bump);
        chunk.accounted += bytes;
        self.reserved += bytes;
        Self::write_header(ptr, type_id, bytes);
        self.stats.allocated_objects += 1;
        self.allocated_since_gc += bytes;
        Some(ptr as i64)
    }

    fn chunk_containing(&mut self, addr: usize) -> Option<&mut GcChunk> {
        let pos = self
            .chunk_order
            .partition_point(|index| self.chunks[*index].base() <= addr);
        let index = *self.chunk_order.get(pos.checked_sub(1)?)?;
        let chunk = &mut self.chunks[index];
        if addr < chunk.base() + chunk.data.len() {
            Some(chunk)
        } else {
            None
        }
    }

    /// Caixa extern internada já existente (sem alocar).
    pub(crate) fn extern_box_cached(&self, extern_encoding: i64) -> Option<i64> {
        self.extern_intern.get(&extern_encoding).copied()
    }

    pub(crate) fn extern_box_insert(&mut self, extern_encoding: i64, boxed: i64) {
        self.extern_intern.insert(extern_encoding, boxed);
    }

    /// Valida candidato a objeto deste heap: alinhado, dentro de
    /// chunk, início exato de bloco, magic de objeto vivo.
    /// Devolve (endereço, type_id, tamanho).
    fn validate_object(&self, value: i64) -> Option<(usize, u64, usize)> {
        if value < 4096 || value & 0xf != 0 {
            return None;
        }
        let addr = value as usize;
        let pos = self
            .chunk_order
            .partition_point(|index| self.chunks[*index].base() <= addr);
        let chunk = &self.chunks[*self.chunk_order.get(pos.checked_sub(1)?)?];
        let offset = addr.checked_sub(chunk.base())?;
        if offset >= chunk.used || !chunk.is_start(offset) {
            return None;
        }
        // SAFETY: offset dentro da faixa varrível do chunk.
        let (magic, type_id, size_flags) = unsafe {
            let ptr = chunk.data.as_ptr().add(offset);
            (
                *(ptr as *const u64),
                *(ptr.add(TYPE_ID_OFFSET) as *const u64),
                *(ptr.add(SIZE_FLAGS_OFFSET) as *const u64),
            )
        };
        if magic != GC_MAGIC || size_flags & FREE_BIT != 0 {
            return None;
        }
        let size = (size_flags & SIZE_MASK) as usize;
        if size < MIN_BLOCK_BYTES || offset + size > chunk.used {
            return None;
        }
        Some((addr, type_id, size))
    }

    fn is_marked(&self, addr: usize) -> bool {
        // SAFETY: addr validado como objeto deste heap.
        unsafe { *((addr as *const u8).add(SIZE_FLAGS_OFFSET) as *const u64) & MARK_BIT != 0 }
    }

    /// Slots de referência dentro de um objeto (deste heap ou
    /// estrangeiro): endereços absolutos dos campos/elementos
    /// ref. `size` limita os offsets (header estrangeiro é
    /// conferido por magic/tamanho são antes).
    fn ref_slots(addr: usize, type_id: u64, size: usize) -> Vec<usize> {
        let mut slots = Vec::new();
        match &*trace_info(type_id) {
            TraceInfo::Struct { ref_offsets } => {
                for offset in ref_offsets {
                    if offset + 8 <= size {
                        slots.push(addr + offset);
                    }
                }
            }
            TraceInfo::Array { first, stride } => {
                // SAFETY: header de array (magic conferido pelo
                // chamador); len no header, offsets limitados por
                // `size`.
                let len =
                    unsafe { *((addr as *const u8).add(ARRAY_LEN_OFFSET) as *const u32) } as usize;
                for index in 0..len {
                    let offset = first + index * stride;
                    if offset + 8 > size {
                        break;
                    }
                    slots.push(addr + offset);
                }
            }
            TraceInfo::Leaf => {
                // Caixa extern: payload pode ser codificação GC
                // (conservador, validado como início exato).
                if type_id == EXTERN_BOX_TYPE && size >= GC_HEADER_BYTES + 8 {
                    slots.push(addr + GC_HEADER_BYTES);
                }
            }
        }
        slots
    }

    /// Objeto de outro heap alcançável de raiz/campo: (endereço,
    /// type_id, tamanho) se magic/tamanho forem sãos. Codificação
    /// só nasce de alocação/fronteira conferida (JS não forja
    /// ponteiro; wasm não fabrica ref), então seguir campo de
    /// objeto estrangeiro vivo é seguro no modelo declarado
    /// (instância estrangeira executando concorrentemente em
    /// outra thread segue limite — ver auditoria §10).
    fn foreign_object(&self, value: i64) -> Option<(usize, u64, usize)> {
        registered_object(value)
    }

    /// Marca a partir das raízes (iterativo; ciclo termina).
    /// Objeto deste heap ganha MARK_BIT; objeto estrangeiro é
    /// traçado (campo dele pode segurar objeto deste heap —
    /// escape cross-instance) e, se `foreign_slots` for pedido,
    /// os slots estrangeiros são devolvidos p/ a compactação
    /// reescrever após mover.
    fn mark(&self, roots: &[i64], collect_foreign_slots: bool) -> Vec<usize> {
        let mut foreign_slots = Vec::new();
        let mut foreign_seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut work: Vec<i64> = roots.to_vec();
        while let Some(value) = work.pop() {
            if let Some((addr, type_id, size)) = self.validate_object(value) {
                if self.is_marked(addr) {
                    continue;
                }
                // SAFETY: objeto validado deste heap.
                unsafe {
                    let flags = (addr as *mut u8).add(SIZE_FLAGS_OFFSET) as *mut u64;
                    *flags |= MARK_BIT;
                }
                for slot in Self::ref_slots(addr, type_id, size) {
                    // SAFETY: slot ref dentro do objeto validado.
                    work.push(unsafe { *(slot as *const i64) });
                }
            } else if let Some((addr, type_id, size)) = self.foreign_object(value) {
                if !foreign_seen.insert(addr) {
                    continue;
                }
                for slot in Self::ref_slots(addr, type_id, size) {
                    if collect_foreign_slots {
                        foreign_slots.push(slot);
                    }
                    // SAFETY: slot ref dentro do objeto
                    // estrangeiro de magic/tamanho conferidos.
                    work.push(unsafe { *(slot as *const i64) });
                }
            }
        }
        foreign_slots
    }

    /// Coleta mark-sweep a partir das raízes enumeradas pelo
    /// chamador (stack maps + globais/tabelas/segmentos de todas
    /// as instâncias elegíveis + JS-held + payloads de exceção).
    /// Raiz inválida/forjada é ignorada pela validação de início
    /// exato — nunca segue ponteiro cru.
    pub(crate) fn collect(&mut self, roots: &[i64]) {
        let started = std::time::Instant::now();
        self.retired.clear();
        self.mark(roots, false);
        // Poda internação extern: só caixas marcadas sobrevivem.
        let marked: std::collections::HashSet<i64> = self
            .extern_intern
            .values()
            .copied()
            .filter(|boxed| {
                self.validate_object(*boxed)
                    .is_some_and(|(addr, _, _)| self.is_marked(addr))
            })
            .collect();
        self.extern_intern.retain(|_, boxed| marked.contains(boxed));
        // --- Sweep: varre chunks, coalesce livres, desmarca ---
        self.free_list.clear();
        self.free_hint = 0;
        let mut live_objects = 0u64;
        let mut live_bytes = 0usize;
        let mut collected = 0u64;
        let mut chunk_live = vec![0u64; self.chunks.len()];
        for chunk_index in 0..self.chunks.len() {
            let chunk = &mut self.chunks[chunk_index];
            let base = chunk.base();
            let used = chunk.used;
            chunk.clear_starts();
            let mut offset = 0usize;
            let mut free_start: Option<usize> = None;
            let mut truncated = false;
            while offset + MIN_BLOCK_BYTES <= used {
                // SAFETY: offset dentro da faixa varrível; header
                // de bloco escrito por nós (invariante interno —
                // memória linear do programa não alcança o heap).
                let (magic, size_flags) = unsafe {
                    let ptr = chunk.data.as_ptr().add(offset);
                    (
                        *(ptr as *const u64),
                        *(ptr.add(SIZE_FLAGS_OFFSET) as *const u64),
                    )
                };
                let size = (size_flags & SIZE_MASK) as usize;
                if size < MIN_BLOCK_BYTES || !size.is_multiple_of(16) || offset + size > used {
                    // Invariante quebrado: para a varredura deste
                    // chunk sem reusar a cauda (defesa; nunca segue
                    // tamanho hostil nem sobrescreve o não varrido).
                    truncated = true;
                    break;
                }
                let alive = magic == GC_MAGIC && size_flags & MARK_BIT != 0;
                if alive {
                    if let Some(start) = free_start.take() {
                        chunk.set_start(start);
                        self.free_list.push((base + start, offset - start));
                        // Header do bloco livre coalescido.
                        // SAFETY: bloco livre deste chunk.
                        unsafe {
                            let rest = chunk.data.as_mut_ptr().add(start);
                            std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                            std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                            std::ptr::write(
                                rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                                (offset - start) as u64 | FREE_BIT,
                            );
                        }
                    }
                    chunk.set_start(offset);
                    // Desmarca p/ a próxima coleta.
                    // SAFETY: objeto vivo validado.
                    unsafe {
                        let flags =
                            chunk.data.as_mut_ptr().add(offset + SIZE_FLAGS_OFFSET) as *mut u64;
                        *flags &= !MARK_BIT;
                    }
                    live_objects += 1;
                    chunk_live[chunk_index] += 1;
                    live_bytes += size;
                } else {
                    if magic == GC_MAGIC {
                        collected += 1;
                        // Invalida o header de CADA objeto morto
                        // (não só o início do bloco coalescido):
                        // ref velha p/ interior de bloco livre tem
                        // que falhar no magic, nunca ressuscitar.
                        // SAFETY: bloco morto deste chunk.
                        unsafe {
                            std::ptr::write(
                                chunk.data.as_mut_ptr().add(offset) as *mut u64,
                                GC_FREE_MAGIC,
                            );
                        }
                    }
                    if free_start.is_none() {
                        free_start = Some(offset);
                    }
                }
                offset += size;
            }
            if let Some(start) = free_start.take() {
                chunk.set_start(start);
                self.free_list.push((base + start, offset - start));
                // SAFETY: idem bloco livre coalescido.
                unsafe {
                    let rest = chunk.data.as_mut_ptr().add(start);
                    std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                    std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                    std::ptr::write(
                        rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                        (offset - start) as u64 | FREE_BIT,
                    );
                }
            }
            if !truncated {
                chunk.set_used(offset);
                if chunk_index == self.chunks.len() - 1 {
                    self.bump = offset;
                }
            }
        }
        // Aposenta chunks totalmente mortos (exceto o do bump):
        // reserva volta já; memória do host libera na coleta
        // seguinte (codificação velha lê magic livre, não memória
        // liberada). Objeto JS-held/exceção é raiz, então chunk
        // com um deles tem vivo e nunca é aposentado aqui.
        if self.chunks.len() > 1 {
            let last = self.chunks.len() - 1;
            let mut dropped_ranges: Vec<(usize, usize)> = Vec::new();
            let mut kept: Vec<GcChunk> = Vec::with_capacity(self.chunks.len());
            for (index, chunk) in std::mem::take(&mut self.chunks).into_iter().enumerate() {
                if index != last && chunk_live[index] == 0 {
                    dropped_ranges.push((chunk.base(), chunk.base() + chunk.data.len()));
                    self.retired.push(chunk);
                } else {
                    kept.push(chunk);
                }
            }
            self.chunks = kept;
            if !dropped_ranges.is_empty() {
                self.free_list.retain(|(addr, _)| {
                    !dropped_ranges
                        .iter()
                        .any(|(lo, hi)| addr >= lo && addr < hi)
                });
                self.free_hint = 0;
                self.chunk_order = (0..self.chunks.len()).collect();
                self.chunk_order
                    .sort_by_key(|index| self.chunks[*index].base());
            }
        }
        self.free_list.sort_unstable();
        // Reserva = soma do accounted; chunk do bump conta a
        // extensão varrida (bump recomeça nela sem contar 2x).
        if let Some(last) = self.chunks.last_mut() {
            last.accounted = last.used;
        }
        self.reserved = self.chunks.iter().map(|chunk| chunk.accounted).sum();
        self.stats.collections += 1;
        self.stats.collected_objects += collected;
        self.stats.live_objects = live_objects;
        self.stats.live_bytes = live_bytes;
        // Próxima margem: metade do vivo (teto 1 MiB, piso
        // fração do cap). Vivo perto do cap => margem pequena,
        // mas a coleta sob falha de alocação é quem decide OOM.
        self.gc_margin =
            (live_bytes / 2).clamp((self.cap / 4).clamp(1024, 256 * 1024), 1024 * 1024);
        self.allocated_since_gc = 0;
        let pause_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.stats.total_pause_ns += pause_ns;
        self.stats.max_pause_ns = self.stats.max_pause_ns.max(pause_ns);
    }

    /// Compactação copiadora (Fase 2b): vivo fragmentado perto
    /// do cap não trapa OOM se o vivo cabe no cap. Objetos vivos
    /// móveis são copiados p/ chunks novos contíguos; pinados
    /// (JS-held + payload de exceção, cujas codificações vivem
    /// fora dos slots enumeráveis) ficam no lugar e o chunk
    /// deles é retido com os vãos livres coalescidos — pinado
    /// espalhado pode continuar fragmentando (limite declarado,
    /// OOM limpo). Todos os slots enumeráveis são reescritos:
    /// raízes do chamador (`root_slots`: stack/globais/tabelas/
    /// segmentos), campos dos vivos (copiados e pinados), slots
    /// de objetos estrangeiros traçados e internação extern.
    /// Sem barreira/geracional: compacta só sob falha de
    /// alocação pós-coleta, pausa rara e limitada pelo vivo.
    /// Devolve `false` se não há fragmentação p/ resolver.
    pub(crate) fn compact(&mut self, root_slots: &[usize], pinned_roots: &[i64]) -> bool {
        let started = Instant::now();
        self.retired.clear();
        let pinned: std::collections::HashSet<usize> = pinned_roots
            .iter()
            .filter_map(|value| self.validate_object(*value).map(|(addr, _, _)| addr))
            .collect();
        let mut roots: Vec<i64> = pinned_roots.to_vec();
        for slot in root_slots {
            // SAFETY: slot de raiz enumerado pelo chamador
            // (stack map/global/tabela/segmento vivos).
            roots.push(unsafe { *(*slot as *const i64) });
        }
        let foreign_slots = self.mark(&roots, true);
        // Inventário do vivo/morto por varredura dos chunks.
        struct Live {
            chunk: usize,
            addr: usize,
            type_id: u64,
            size: usize,
            pinned: bool,
        }
        let mut live: Vec<Live> = Vec::new();
        let mut live_bytes = 0usize;
        let mut dead_objects = 0u64;
        for (chunk_index, chunk) in self.chunks.iter().enumerate() {
            let base = chunk.base();
            let mut offset = 0usize;
            while offset + MIN_BLOCK_BYTES <= chunk.used {
                // SAFETY: bloco varrível escrito por nós.
                let (magic, type_id, size_flags) = unsafe {
                    let ptr = chunk.data.as_ptr().add(offset);
                    (
                        *(ptr as *const u64),
                        *(ptr.add(TYPE_ID_OFFSET) as *const u64),
                        *(ptr.add(SIZE_FLAGS_OFFSET) as *const u64),
                    )
                };
                let size = (size_flags & SIZE_MASK) as usize;
                if size < MIN_BLOCK_BYTES || !size.is_multiple_of(16) || offset + size > chunk.used
                {
                    break;
                }
                if magic == GC_MAGIC && size_flags & MARK_BIT != 0 {
                    live.push(Live {
                        chunk: chunk_index,
                        addr: base + offset,
                        type_id,
                        size,
                        pinned: pinned.contains(&(base + offset)),
                    });
                    live_bytes += size;
                } else if magic == GC_MAGIC {
                    dead_objects += 1;
                }
                offset += size;
            }
        }
        let movable_bytes: usize = live
            .iter()
            .filter(|object| !object.pinned)
            .map(|object| object.size)
            .sum();
        // Sem morto nem vão: nada p/ compactar (vivo acima do
        // cap é OOM de verdade, não fragmentação).
        if dead_objects == 0 && live_bytes >= self.reserved {
            for object in &live {
                // SAFETY: vivo marcado deste heap; desmarca.
                unsafe {
                    let flags = (object.addr as *mut u8).add(SIZE_FLAGS_OFFSET) as *mut u64;
                    *flags &= !MARK_BIT;
                }
            }
            return false;
        }
        // Copia móveis p/ chunk novo contíguo (bump futuro nele).
        let new_len = movable_bytes.max(64 * 1024);
        let mut new_chunk = GcChunk::new(new_len);
        let new_base = new_chunk.base();
        let mut forwarding: HashMap<i64, i64> = HashMap::new();
        let mut moved_objects = 0u64;
        for object in live.iter().filter(|object| !object.pinned) {
            let dst = new_base + new_chunk.used;
            // SAFETY: origem viva deste heap, destino virgem do
            // chunk novo com espaço exato p/ todos os móveis.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    object.addr as *const u8,
                    dst as *mut u8,
                    object.size,
                );
                let flags = (dst as *mut u8).add(SIZE_FLAGS_OFFSET) as *mut u64;
                *flags &= !MARK_BIT;
            }
            new_chunk.set_start(new_chunk.used);
            new_chunk.set_used(new_chunk.used + object.size);
            forwarding.insert(object.addr as i64, dst as i64);
            moved_objects += 1;
        }
        new_chunk.accounted = new_chunk.used;
        let rewrite = |slot: usize| {
            // SAFETY: slot enumerado (raiz/campo vivo/estrangeiro).
            unsafe {
                let value = *(slot as *const i64);
                if let Some(new_value) = forwarding.get(&value) {
                    *(slot as *mut i64) = *new_value;
                }
            }
        };
        for slot in root_slots {
            rewrite(*slot);
        }
        for slot in &foreign_slots {
            rewrite(*slot);
        }
        // Campos dos vivos: cópia nova dos móveis, no lugar dos
        // pinados (desmarca pinado aqui).
        for object in &live {
            let addr = if object.pinned {
                // SAFETY: pinado vivo marcado; desmarca.
                unsafe {
                    let flags = (object.addr as *mut u8).add(SIZE_FLAGS_OFFSET) as *mut u64;
                    *flags &= !MARK_BIT;
                }
                object.addr
            } else {
                forwarding[&(object.addr as i64)] as usize
            };
            for slot in Self::ref_slots(addr, object.type_id, object.size) {
                rewrite(slot);
            }
        }
        // Internação extern: reescreve caixa movida, poda morta.
        self.extern_intern.retain(|_, boxed| {
            if let Some(new_value) = forwarding.get(boxed) {
                *boxed = *new_value;
                true
            } else {
                pinned.contains(&(*boxed as usize))
            }
        });
        // Chunks antigos: retém os com pinado (vãos viram livres
        // coalescidos, headers mortos invalidados), aposenta os
        // demais (headers invalidados p/ codificação velha
        // falhar limpo).
        let pinned_chunks: std::collections::HashSet<usize> =
            live.iter().filter(|o| o.pinned).map(|o| o.chunk).collect();
        let mut kept: Vec<GcChunk> = Vec::new();
        self.free_list.clear();
        self.free_hint = 0;
        for (index, mut chunk) in std::mem::take(&mut self.chunks).into_iter().enumerate() {
            let base = chunk.base();
            // Invalida header de tudo que não é pinado vivo.
            let mut offset = 0usize;
            while offset + MIN_BLOCK_BYTES <= chunk.used {
                // SAFETY: bloco varrível escrito por nós.
                let (magic, size_flags) = unsafe {
                    let ptr = chunk.data.as_ptr().add(offset);
                    (
                        *(ptr as *const u64),
                        *(ptr.add(SIZE_FLAGS_OFFSET) as *const u64),
                    )
                };
                let size = (size_flags & SIZE_MASK) as usize;
                if size < MIN_BLOCK_BYTES || !size.is_multiple_of(16) || offset + size > chunk.used
                {
                    break;
                }
                if magic == GC_MAGIC && !pinned.contains(&(base + offset)) {
                    // SAFETY: objeto morto/movido deste chunk.
                    unsafe {
                        std::ptr::write(
                            chunk.data.as_mut_ptr().add(offset) as *mut u64,
                            GC_FREE_MAGIC,
                        );
                    }
                }
                offset += size;
            }
            if pinned_chunks.contains(&index) {
                // Vãos entre pinados + cauda viram blocos livres.
                chunk.clear_starts();
                let mut cursor = 0usize;
                let mut last_pinned_end = 0usize;
                for object in live.iter().filter(|o| o.pinned && o.chunk == index) {
                    let start = object.addr - base;
                    if start > cursor && start - cursor >= MIN_BLOCK_BYTES {
                        chunk.set_start(cursor);
                        self.free_list.push((base + cursor, start - cursor));
                        // SAFETY: vão livre deste chunk.
                        unsafe {
                            let rest = chunk.data.as_mut_ptr().add(cursor);
                            std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                            std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                            std::ptr::write(
                                rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                                (start - cursor) as u64 | FREE_BIT,
                            );
                        }
                    }
                    chunk.set_start(start);
                    cursor = start + object.size;
                    last_pinned_end = cursor;
                }
                if chunk.data.len() > cursor && chunk.data.len() - cursor >= MIN_BLOCK_BYTES {
                    chunk.set_start(cursor);
                    self.free_list
                        .push((base + cursor, chunk.data.len() - cursor));
                    // SAFETY: cauda livre deste chunk.
                    unsafe {
                        let rest = chunk.data.as_mut_ptr().add(cursor);
                        std::ptr::write(rest as *mut u64, GC_FREE_MAGIC);
                        std::ptr::write(rest.add(TYPE_ID_OFFSET) as *mut u64, 0);
                        std::ptr::write(
                            rest.add(SIZE_FLAGS_OFFSET) as *mut u64,
                            (chunk.data.len() - cursor) as u64 | FREE_BIT,
                        );
                    }
                }
                // Cauda < bloco mínimo não é varrível: used para
                // no fim do último pinado.
                let retained_used = if chunk.data.len() - cursor >= MIN_BLOCK_BYTES {
                    chunk.data.len()
                } else {
                    cursor
                };
                chunk.set_used(retained_used);
                chunk.accounted = last_pinned_end;
                kept.push(chunk);
            } else {
                self.retired.push(chunk);
            }
        }
        self.bump = new_chunk.used;
        kept.push(new_chunk);
        self.chunks = kept;
        self.chunk_order = (0..self.chunks.len()).collect();
        self.chunk_order
            .sort_by_key(|index| self.chunks[*index].base());
        self.free_list.sort_unstable();
        self.reserved = self.chunks.iter().map(|chunk| chunk.accounted).sum();
        self.stats.collections += 1;
        self.stats.compactions += 1;
        self.stats.moved_objects += moved_objects;
        self.stats.moved_bytes += movable_bytes;
        self.stats.collected_objects += dead_objects;
        self.stats.live_objects = live.len() as u64;
        self.stats.live_bytes = live_bytes;
        self.gc_margin =
            (live_bytes / 2).clamp((self.cap / 4).clamp(1024, 256 * 1024), 1024 * 1024);
        self.allocated_since_gc = 0;
        let pause_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.stats.total_pause_ns += pause_ns;
        self.stats.max_pause_ns = self.stats.max_pause_ns.max(pause_ns);
        true
    }
}

/// Payload de caixa extern (codificação externref original).
pub(crate) fn extern_box_payload(value: i64) -> Option<i64> {
    if object_type(value) != Some(EXTERN_BOX_TYPE) {
        return None;
    }
    // SAFETY: caixa válida (magic + type_id conferidos).
    Some(unsafe { *((value as *const u8).add(GC_HEADER_BYTES) as *const i64) })
}

/// Lê slot de 16 bytes de um campo/elemento no offset dado.
pub(crate) fn read_field(object: i64, offset: usize, field: StoredField, signed: bool) -> [u8; 16] {
    let mut slot = [0u8; 16];
    let (size, _) = field.size_align();
    // SAFETY: objeto válido e offset do layout do tipo dinâmico
    // (subtipo tem prefixo compatível com o tipo estático).
    unsafe {
        std::ptr::copy_nonoverlapping(
            (object as *const u8).add(offset),
            slot.as_mut_ptr(),
            size.min(16),
        );
    }
    // Packed i8/i16 lê como i32 com extensão de sinal/zero.
    match field.storage {
        StoredStorage::I8 => {
            let raw = slot[0] as i8;
            let value = if signed {
                i32::from(raw)
            } else {
                i32::from(raw as u8)
            };
            slot = [0; 16];
            slot[..4].copy_from_slice(&value.to_le_bytes());
        }
        StoredStorage::I16 => {
            let raw = i16::from_le_bytes([slot[0], slot[1]]);
            let value = if signed {
                i32::from(raw)
            } else {
                i32::from(raw as u16)
            };
            slot = [0; 16];
            slot[..4].copy_from_slice(&value.to_le_bytes());
        }
        StoredStorage::Val(_) => {}
    }
    slot
}

/// Escreve slot de 16 bytes num campo/elemento (trunca packed).
pub(crate) fn write_field(object: i64, offset: usize, field: StoredField, slot: &[u8; 16]) {
    let (size, _) = field.size_align();
    // SAFETY: idem read_field.
    unsafe {
        std::ptr::copy_nonoverlapping(slot.as_ptr(), (object as *mut u8).add(offset), size.min(16));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tipos: Node{mut i32, mut (ref null Node)} rec-group +
    /// Box{mut i32} + array mut (ref null Box).
    fn test_types() -> (u64, u64, u64) {
        let node = ModuleTypeDef {
            is_final: false,
            supertype: None,
            kind: ModuleTypeKind::Struct {
                fields: vec![
                    ModuleField {
                        mutable: true,
                        storage: ModuleStorage::Val(ModuleVal::I32),
                    },
                    ModuleField {
                        mutable: true,
                        storage: ModuleStorage::Val(ModuleVal::Ref {
                            nullable: true,
                            heap: ModuleHeap::Concrete(0),
                        }),
                    },
                ],
            },
        };
        let ids = canonicalize_group(0, &[node], &[]).expect("node");
        let box_def = ModuleTypeDef {
            is_final: false,
            supertype: None,
            kind: ModuleTypeKind::Struct {
                fields: vec![ModuleField {
                    mutable: true,
                    storage: ModuleStorage::Val(ModuleVal::I32),
                }],
            },
        };
        let array_def = ModuleTypeDef {
            is_final: false,
            supertype: None,
            kind: ModuleTypeKind::Array {
                field: ModuleField {
                    mutable: true,
                    storage: ModuleStorage::Val(ModuleVal::Ref {
                        nullable: true,
                        heap: ModuleHeap::Concrete(1),
                    }),
                },
            },
        };
        let rest = canonicalize_group(1, &[box_def, array_def], &ids).expect("box/array");
        (ids[0], rest[0], rest[1])
    }

    fn write_i64(object: i64, offset: usize, value: i64) {
        // SAFETY: objeto de teste vivo neste heap.
        unsafe {
            std::ptr::write((object as *mut u8).add(offset) as *mut i64, value);
        }
    }

    #[test]
    fn coletor_ciclo_morto_coleta_vivo_preserva_e_forjado_rejeita() {
        let (node_ty, box_ty, _) = test_types();
        let (_, node_size) = struct_layout(&[
            StoredField {
                mutable: true,
                storage: StoredStorage::Val(StoredVal::I32),
            },
            StoredField {
                mutable: true,
                storage: StoredStorage::Val(StoredVal::Ref {
                    nullable: true,
                    heap: CanonHeap::Concrete(node_ty),
                }),
            },
        ]);
        let mut heap = GcHeap::new(64 * 1024);
        heap.set_collect_enabled(true);
        // Ciclo vivo a<->b, ciclo morto c->c, lixo solto.
        let a = heap.alloc(node_ty, node_size).expect("a");
        let b = heap.alloc(node_ty, node_size).expect("b");
        let c = heap.alloc(node_ty, node_size).expect("c");
        let garbage = heap.alloc(box_ty, GC_HEADER_BYTES + 4).expect("lixo");
        write_i64(a, 32, b);
        write_i64(b, 32, a);
        write_i64(c, 32, c);
        // Raízes forjadas/interiores/pequenas são ignoradas.
        heap.collect(&[a, 0, 1, 12345, a + 16, garbage + 8, -4096]);
        let stats = heap.stats();
        assert_eq!(stats.live_objects, 2, "{stats:?}");
        assert_eq!(stats.collected_objects, 2, "{stats:?}");
        // Coletado não ressuscita: cast falha limpo.
        assert_eq!(object_type(c), None);
        assert!(!cast_test(c, CanonHeap::Concrete(node_ty), false));
        assert_eq!(object_type(garbage), None);
        // Vivo íntegro.
        assert_eq!(object_type(a), Some(node_ty));
        assert_eq!(object_type(b), Some(node_ty));
        // Reuso do slot coletado p/ outro tipo: ref velha não
        // casa com o tipo antigo se o slot virou Box (aliasing
        // só pode ser type-safe).
        let reused = heap.alloc(box_ty, GC_HEADER_BYTES + 4).expect("reuso");
        assert!(cast_test(reused, CanonHeap::Concrete(box_ty), false));
        if reused == c {
            assert!(!cast_test(c, CanonHeap::Concrete(node_ty), false));
        }
    }

    #[test]
    fn coletor_fragmentacao_split_coalesce_e_cap_vivo() {
        let (_, box_ty, array_ty) = test_types();
        let mut heap = GcHeap::new(32 * 1024);
        heap.set_collect_enabled(true);
        // Alterna vivo/lixo de tamanhos variados; coleta coalesce
        // e um array grande cabe no espaço liberado.
        let mut live = Vec::new();
        for index in 0..200 {
            let object = match heap.alloc(box_ty, GC_HEADER_BYTES + 4) {
                Some(object) => object,
                None => {
                    heap.collect(&live);
                    heap.alloc(box_ty, GC_HEADER_BYTES + 4)
                        .expect("box pós-coleta")
                }
            };
            if index % 2 == 0 {
                live.push(object);
            }
            if heap
                .alloc(array_ty, GC_ARRAY_HEADER_BYTES + 8 * 16)
                .is_none()
            {
                heap.collect(&live);
            }
        }
        heap.collect(&live);
        let stats = heap.stats();
        assert_eq!(stats.live_objects, 100, "{stats:?}");
        // Sem os vivos espalhados, o espaço coalesce inteiro e o
        // array grande cabe (fragmentação com vivos intercalados
        // é limite declarado do não-móvel).
        heap.collect(&[]);
        live.clear();
        let big = heap
            .alloc(array_ty, GC_ARRAY_HEADER_BYTES + 8 * 1024)
            .expect("array grande no espaço coalescido");
        assert_eq!(object_type(big), Some(array_ty));
        // Conjunto vivo acima do cap: alloc falha (OOM limpo).
        let mut roots = live.clone();
        roots.push(big);
        let mut filled = false;
        for _ in 0..10_000 {
            match heap.alloc(box_ty, GC_HEADER_BYTES + 4) {
                Some(object) => roots.push(object),
                None => {
                    heap.collect(&roots);
                    if heap.alloc(box_ty, GC_HEADER_BYTES + 4).is_none() {
                        filled = true;
                        break;
                    }
                }
            }
        }
        assert!(filled, "cap vivo devia estourar");
        assert!(heap.stats().reserved_bytes <= 32 * 1024);
    }

    #[test]
    fn coletor_intern_extern_poda_morto_mantem_vivo() {
        let mut heap = GcHeap::new(64 * 1024);
        heap.set_collect_enabled(true);
        let boxed = heap
            .alloc(EXTERN_BOX_TYPE, GC_HEADER_BYTES + 8)
            .expect("caixa");
        write_i64(boxed, GC_HEADER_BYTES, 4242);
        heap.extern_box_insert(4242, boxed);
        // Inalcançável: coletada e entrada podada.
        heap.collect(&[]);
        assert_eq!(heap.extern_box_cached(4242), None);
        assert_eq!(object_type(boxed), None);
        // Alcançável: sobrevive com identidade.
        let boxed2 = heap
            .alloc(EXTERN_BOX_TYPE, GC_HEADER_BYTES + 8)
            .expect("caixa2");
        write_i64(boxed2, GC_HEADER_BYTES, 4242);
        heap.extern_box_insert(4242, boxed2);
        heap.collect(&[boxed2]);
        assert_eq!(heap.extern_box_cached(4242), Some(boxed2));
        assert_eq!(extern_box_payload(boxed2), Some(4242));
    }

    #[test]
    fn compactacao_fragmentado_vivo_menor_cap_nao_oom() {
        // Fase 2b: vivo intercalado com lixo até o cap; coleta
        // mark-sweep deixa só vãos pequenos (array grande não
        // cabe apesar de vivo+pedido < cap); compactação move o
        // vivo, reescreve slots/campos e o array cabe.
        let (node_ty, box_ty, array_ty) = test_types();
        let mut heap = GcHeap::new(64 * 1024);
        heap.set_collect_enabled(true);
        // Raiz em slot (como global/stack) p/ nó que aponta p/
        // box viva: campo tem que ser reescrito após mover.
        let mut root_slot: i64 = 0;
        let mut live_slots: Vec<i64> = Vec::new();
        let mut index = 0i64;
        // Alterna vivo (box 32 B) e lixo grande (array ~2 KiB
        // descartável): fragmenta em vãos de ~2 KiB.
        while let Some(object) = heap.alloc(box_ty, GC_HEADER_BYTES + 4) {
            write_i64(object, GC_HEADER_BYTES, index);
            live_slots.push(object);
            if heap
                .alloc(array_ty, GC_ARRAY_HEADER_BYTES + 8 * 256)
                .is_none()
            {
                break;
            }
            index += 1;
            assert!(index <= 10_000, "não fragmentou");
        }
        // Nó raiz -> primeira box viva.
        // (Aloca após coleta p/ caber; vira raiz via slot.)
        let roots_now = live_slots.clone();
        heap.collect(&roots_now);
        let node_size = 48;
        if let Some(node) = heap.alloc(node_ty, node_size) {
            write_i64(node, 24, 777);
            write_i64(node, 32, live_slots[0]);
            root_slot = node;
        }
        let mut all_roots = live_slots.clone();
        if root_slot != 0 {
            all_roots.push(root_slot);
        }
        heap.collect(&all_roots);
        let stats = heap.stats();
        assert!(stats.live_bytes < 64 * 1024, "{stats:?}");
        // Pedido grande: vivo + pedido cabe no cap, mas nenhum
        // vão contíguo serve (fragmentação) -> alloc falha.
        let big_bytes = GC_ARRAY_HEADER_BYTES + 8 * 2048;
        assert!(
            stats.live_bytes + big_bytes <= 64 * 1024,
            "vivo+pedido devia caber: {stats:?}"
        );
        assert!(
            heap.alloc(array_ty, big_bytes).is_none(),
            "fragmentado devia falhar antes de compactar: {stats:?}"
        );
        // Compacta com slots das raízes (endereços estáveis).
        let mut slot_values: Vec<i64> = live_slots.clone();
        let slot_addrs: Vec<usize> = slot_values
            .iter_mut()
            .map(|value| value as *mut i64 as usize)
            .collect();
        let mut root_addrs = slot_addrs.clone();
        if root_slot != 0 {
            root_addrs.push(&mut root_slot as *mut i64 as usize);
        }
        assert!(heap.compact(&root_addrs, &[]), "compactação recusada");
        let stats = heap.stats();
        assert_eq!(stats.compactions, 1, "{stats:?}");
        assert!(stats.moved_objects > 0, "{stats:?}");
        assert!(stats.reserved_bytes <= 64 * 1024, "{stats:?}");
        // Slots reescritos: objetos vivos íntegros nos endereços
        // novos, valores preservados.
        for (position, object) in slot_values.iter().enumerate() {
            assert_eq!(object_type(*object), Some(box_ty), "slot {position}");
            // SAFETY: box viva pós-compactação.
            let value = unsafe { *((*object as *const u8).add(GC_HEADER_BYTES) as *const i64) };
            assert_eq!(value, position as i64);
        }
        if root_slot != 0 {
            assert_eq!(object_type(root_slot), Some(node_ty));
            // SAFETY: nó vivo pós-compactação; campo next reescrito.
            let next = unsafe { *((root_slot as *const u8).add(32) as *const i64) };
            assert_eq!(next, slot_values[0]);
        }
        // Agora o array grande cabe (vivo < cap sem OOM).
        let big = heap
            .alloc(array_ty, big_bytes)
            .expect("array grande pós-compactação");
        assert_eq!(object_type(big), Some(array_ty));
        // Churn pós-compactação segue coletando exato.
        let roots_now: Vec<i64> = slot_values.iter().copied().chain([big]).collect();
        heap.collect(&roots_now);
        assert_eq!(object_type(big), Some(array_ty));
    }

    #[test]
    fn compactacao_pinado_nao_move_e_js_held_refcount() {
        let (_, box_ty, _) = test_types();
        let mut heap = GcHeap::new(64 * 1024);
        heap.set_collect_enabled(true);
        let pinned = heap.alloc(box_ty, GC_HEADER_BYTES + 4).expect("pinado");
        write_i64(pinned, GC_HEADER_BYTES, 55);
        let movable = heap.alloc(box_ty, GC_HEADER_BYTES + 4).expect("móvel");
        write_i64(movable, GC_HEADER_BYTES, 66);
        let _garbage = heap.alloc(box_ty, GC_HEADER_BYTES + 4).expect("lixo");
        let mut movable_slot = movable;
        let slot_addr = &mut movable_slot as *mut i64 as usize;
        assert!(heap.compact(&[slot_addr], &[pinned]));
        // Pinado no mesmo endereço (codificação JS estável),
        // móvel reescrito no slot, ambos íntegros.
        assert_eq!(object_type(pinned), Some(box_ty));
        // SAFETY: objetos vivos pós-compactação.
        unsafe {
            assert_eq!(
                *((pinned as *const u8).add(GC_HEADER_BYTES) as *const i64),
                55
            );
            assert_eq!(
                *((movable_slot as *const u8).add(GC_HEADER_BYTES) as *const i64),
                66
            );
        }
        // Refcount JS-held: registra 2x, solta 2x, some.
        let encoding = pinned;
        register_js_held(encoding);
        register_js_held(encoding);
        assert_eq!(js_held_count(encoding), 2);
        assert!(js_held_roots().contains(&encoding));
        unregister_js_held(encoding);
        assert_eq!(js_held_count(encoding), 1);
        unregister_js_held(encoding);
        assert_eq!(js_held_count(encoding), 0);
        assert!(!js_held_roots().contains(&encoding));
        // Solto o JS-held, coleta recolhe o objeto.
        heap.collect(&[movable_slot]);
        assert_eq!(object_type(pinned), None);
    }
}

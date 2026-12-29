//! Interpretador WASM próprio (fallback Fase 2d): executa os
//! módulos que o wasmi 2.0.6 não compila — exception-handling
//! legado+final, WasmGC (struct/array/i31/casts), memória
//! `shared` + `memory.atomic.wait/notify` reais e
//! function-references/`call_ref` — quando o JIT Cranelift está
//! desligado (`TG_WASM_JIT=0`), inelegível ou acima dos caps.
//! Antes desta fase esses módulos eram `CompileError` declarado.
//!
//! Semântica honesta, sem fingir:
//! - memória shared é o mesmo [`SharedMemory`] do JIT (mmap
//!   aliado ao SAB, futex único do Boa): escrita de outra thread
//!   é vista, `wait` bloqueia de verdade no Worker e trapa na
//!   main thread, igual ao JIT. Nunca tradução single-thread.
//! - GC: objetos `Rc` com tipo canônico estrutural (mesmo
//!   registro do JIT, [`crate::wasm_gc`]), cast por subtipagem
//!   real, cap de bytes alocados por instância (trap OOM limpo).
//!   Ciclos `Rc` vazam até a instância morrer — limitado pelo
//!   cap, declarado (o coletor mark-sweep é do heap JIT).
//! - EH: propagação explícita (exceção é valor `Rc`), tag casa
//!   por identidade, trap/deadline incapturáveis, exceção JS
//!   estrangeira só casa `catch_all` e relança com identidade.
//!
//! Fora do subconjunto (continua `CompileError`/`LinkError`
//! declarado, com o motivo no erro): SIMD/relaxed-SIMD
//! (`v128` como tipo é aceito p/ armazenamento, operação SIMD
//! não), wide-arithmetic, stringref, custom-page-sizes,
//! component-model, shared-everything-threads (o validador já
//! rejeita os três últimos, igual ao JIT), import pthread
//! suprido pelo host (rota host é só-JIT; JS fornecido roda),
//! tabela/global GC/exnref importada/exportada (sem handle
//! compartilhado entre backends) e objeto GC/exceção criado
//! pelo JIT atravessando p/ cá (e vice-versa) via JS.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::shared_memory::SharedMemory;
use crate::wasm_gc::{
    self, AbstractHeap, CanonHeap, ModuleField, ModuleHeap, ModuleStorage, ModuleTypeDef,
    ModuleTypeKind, ModuleVal, StoredKind, StoredStorage, StoredVal,
};

pub(crate) const PAGE_BYTES: u64 = 65_536;
/// Caps de recurso do interpretador (DoS de módulo hostil):
/// acima deles é `CompileError` declarado, nunca execução parcial.
const MAX_ENTITIES: usize = 1_000_000;
const MAX_OPS_PER_FUNC: usize = 4_000_000;
const MAX_LOCALS: usize = 1_000_000;
const MAX_GC_TYPES: usize = 100_000;
const MAX_GC_FIELDS: usize = 10_000;
const MAX_GC_REC_GROUP: usize = 1_024;
const MAX_ARRAY_LEN: u32 = 1 << 30;

// ---------------------------------------------------------------------------
// Valores
// ---------------------------------------------------------------------------

/// Objeto GC do interpretador: struct/array/caixa extern.
pub(crate) struct GcObj {
    /// Id canônico do tipo (struct/array) ou `EXTERN_BOX_TYPE`.
    pub type_id: u64,
    pub kind: GcKind,
}

pub(crate) enum GcKind {
    Struct(RefCell<Vec<Val>>),
    Array(RefCell<Vec<Val>>),
    /// `any.convert_extern`: payload é o root JS do externref.
    ExternBox(u64),
}

/// Exceção WASM (caixa): tag por identidade + payload tipado,
/// ou estrangeira (token do registro de erros JS).
pub(crate) struct ExnObj {
    pub tag_identity: u64,
    pub payload: Vec<Val>,
    pub foreign_token: Option<u64>,
}

/// Referência do interpretador.
#[derive(Clone)]
pub(crate) enum RefVal {
    Null,
    /// Função definida/importada da própria instância (índice).
    Func(u32),
    /// Função host/JS (import ou funcref que atravessou o JS):
    /// root no registro + assinatura canônica p/ `call_ref`/
    /// `call_indirect` conferirem.
    Host(Rc<HostFunc>),
    /// externref: root JS.
    Extern(u64),
    Gc(Rc<GcObj>),
    I31(i32),
    Exn(Rc<ExnObj>),
}

pub(crate) struct HostFunc {
    pub root: u64,
    pub direct: bool,
    pub params: Vec<StoredVal>,
    pub results: Vec<StoredVal>,
    /// Id canônico da assinatura, quando conhecida (import
    /// declarado); `None` = só confere aridade/tipos na chamada JS.
    pub canon_sig: Option<u64>,
}

#[derive(Clone)]
pub(crate) enum Val {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(u128),
    Ref(RefVal),
}

impl Val {
    pub(crate) fn default_for(ty: StoredVal) -> Val {
        match ty {
            StoredVal::I32 => Val::I32(0),
            StoredVal::I64 => Val::I64(0),
            StoredVal::F32 => Val::F32(0.0),
            StoredVal::F64 => Val::F64(0.0),
            StoredVal::V128 => Val::V128(0),
            StoredVal::Ref { .. } => Val::Ref(RefVal::Null),
        }
    }
    fn as_i32(&self) -> i32 {
        match self {
            Val::I32(v) => *v,
            _ => 0,
        }
    }
    fn as_i64(&self) -> i64 {
        match self {
            Val::I64(v) => *v,
            Val::I32(v) => i64::from(*v),
            _ => 0,
        }
    }
    fn as_f32(&self) -> f32 {
        match self {
            Val::F32(v) => *v,
            _ => 0.0,
        }
    }
    fn as_f64(&self) -> f64 {
        match self {
            Val::F64(v) => *v,
            _ => 0.0,
        }
    }
    fn as_ref(&self) -> RefVal {
        match self {
            Val::Ref(r) => r.clone(),
            _ => RefVal::Null,
        }
    }
    fn is_null_ref(&self) -> bool {
        matches!(self, Val::Ref(RefVal::Null))
    }
}

/// Fluxo de saída de uma execução: trap (incapturável) ou
/// exceção WASM/estrangeira propagando.
pub(crate) enum Flow {
    Trap(String),
    Throw(Rc<ExnObj>),
}

pub(crate) type IResult<T> = Result<T, Flow>;

fn trap<T>(message: impl Into<String>) -> IResult<T> {
    Err(Flow::Trap(message.into()))
}

/// Host da integração (JS): chama import/funcref host. Erro JS
/// volta como `Flow::Throw` de exceção estrangeira (token já
/// registrado) ou trap p/ erro de conversão.
pub(crate) trait Host {
    fn call_host(&mut self, func: &HostFunc, args: &[Val]) -> IResult<Vec<Val>>;
    /// Antes/depois de chamar JS: sincroniza shadows
    /// (memória/tabela/global exportados) nas duas direções.
    fn before_js(&mut self, _instance: &mut Instance) {}
    fn after_js(&mut self, _instance: &mut Instance) {}
}

// ---------------------------------------------------------------------------
// Módulo compilado (parse + decode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
    Tag,
}

#[derive(Debug, Clone)]
pub(crate) enum ImportKind {
    Func { type_index: u32 },
    Table(TableInfo),
    Memory(MemoryInfo),
    Global(GlobalInfo),
    Tag { type_index: u32 },
}

#[derive(Debug, Clone)]
pub(crate) struct ImportInfo {
    pub module: String,
    pub name: String,
    pub kind: ImportKind,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MemoryInfo {
    pub minimum: u64,
    pub maximum: Option<u64>,
    pub shared: bool,
    pub memory64: bool,
    pub imported: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TableInfo {
    pub elem: StoredVal,
    pub minimum: u64,
    pub maximum: Option<u64>,
    pub table64: bool,
    pub imported: bool,
    pub has_init: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlobalInfo {
    pub ty: StoredVal,
    pub mutable: bool,
    pub imported: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TagInfo {
    pub type_index: u32,
    pub imported: bool,
}

#[allow(dead_code)]
pub(crate) struct FuncBody {
    pub locals: Vec<StoredVal>,
    pub ops: Vec<Op>,
    /// (params, results) do bloco por op de abertura, p/ labels.
    pub block_types: Vec<Option<(usize, usize)>>,
}

pub(crate) struct Module {
    /// Assinatura por índice de tipo (`None` = struct/array).
    pub func_sigs: Vec<Option<(Vec<StoredVal>, Vec<StoredVal>)>>,
    pub type_canonical: Vec<u64>,
    pub func_types: Vec<u32>,
    pub num_imported_funcs: usize,
    pub imports: Vec<ImportInfo>,
    pub tables: Vec<TableInfo>,
    pub memories: Vec<MemoryInfo>,
    pub globals: Vec<GlobalInfo>,
    pub tags: Vec<TagInfo>,
    pub exports: Vec<(String, ExportKind, u32)>,
    pub start: Option<u32>,
    pub custom_sections: Vec<(String, Vec<u8>)>,
    bodies: Vec<FuncBody>,
    global_inits: Vec<Option<Vec<Op>>>,
    table_inits: Vec<Option<Vec<Op>>>,
    elem_segments: Vec<Option<ElemSegment>>,
    data_segments: Vec<Option<Vec<u8>>>,
    elem_active: Vec<(u32, Vec<Op>, Vec<Vec<Op>>)>,
    data_active: Vec<(u32, Vec<Op>, Vec<u8>)>,
    pub has_gc: bool,
    pub has_eh: bool,
    pub has_shared: bool,
}

#[allow(dead_code)]
struct ElemSegment {
    elem_ty: StoredVal,
    items: Vec<Vec<Op>>,
}

impl Module {
    pub(crate) fn func_sig(&self, func_index: usize) -> Option<&(Vec<StoredVal>, Vec<StoredVal>)> {
        let ty = *self.func_types.get(func_index)?;
        self.func_sigs.get(ty as usize)?.as_ref()
    }
    pub(crate) fn canon_heap(&self, heap: ModuleHeap) -> Option<CanonHeap> {
        Some(match heap {
            ModuleHeap::Abstract(abs) => CanonHeap::Abstract(abs),
            ModuleHeap::Concrete(index) => {
                CanonHeap::Concrete(*self.type_canonical.get(index as usize)?)
            }
        })
    }
    fn stored_val(&self, val: ModuleVal) -> Option<StoredVal> {
        Some(match val {
            ModuleVal::I32 => StoredVal::I32,
            ModuleVal::I64 => StoredVal::I64,
            ModuleVal::F32 => StoredVal::F32,
            ModuleVal::F64 => StoredVal::F64,
            ModuleVal::V128 => StoredVal::V128,
            ModuleVal::Ref { nullable, heap } => StoredVal::Ref {
                nullable,
                heap: self.canon_heap(heap)?,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Operações decodificadas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RmwOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Xchg,
    Cmpxchg,
}

#[derive(Debug, Clone)]
pub(crate) enum CatchClause {
    One { tag: u32, label: u32 },
    OneRef { tag: u32, label: u32 },
    All { label: u32 },
    AllRef { label: u32 },
}

#[derive(Debug, Clone)]
// Campos de tipo guardados p/ fidelidade de validação/depuração.
#[allow(dead_code)]
pub(crate) enum Op {
    Unreachable,
    Nop,
    Block {
        params: usize,
        results: usize,
        end: usize,
    },
    Loop {
        params: usize,
        results: usize,
        end: usize,
    },
    If {
        params: usize,
        results: usize,
        else_pc: usize,
        end: usize,
    },
    Else {
        end: usize,
    },
    End,
    Try {
        params: usize,
        results: usize,
        end: usize,
        catches: Vec<(Option<u32>, usize)>,
        delegate: Option<u32>,
    },
    TryTable {
        params: usize,
        results: usize,
        end: usize,
        catches: Vec<CatchClause>,
    },
    Catch {
        tag: u32,
        end: usize,
    },
    CatchAll {
        end: usize,
    },
    Delegate {
        depth: u32,
    },
    Rethrow {
        depth: u32,
    },
    Throw {
        tag: u32,
    },
    ThrowRef,
    Br(u32),
    BrIf(u32),
    BrTable(Vec<u32>, u32),
    Return,
    Call(u32),
    CallIndirect {
        type_index: u32,
        table: u32,
    },
    ReturnCall(u32),
    ReturnCallIndirect {
        type_index: u32,
        table: u32,
    },
    CallRef(u32),
    ReturnCallRef(u32),
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    TableGet(u32),
    TableSet(u32),
    TableSize(u32),
    TableGrow(u32),
    TableFill(u32),
    TableCopy {
        dst: u32,
        src: u32,
    },
    TableInit {
        elem: u32,
        table: u32,
    },
    ElemDrop(u32),
    /// size bytes, signed, resultado i64 (senão i32), float (4/8).
    Load {
        mem: u32,
        offset: u64,
        size: u8,
        signed: bool,
        is64: bool,
        float: bool,
    },
    Store {
        mem: u32,
        offset: u64,
        size: u8,
        is64: bool,
        float: bool,
    },
    MemorySize(u32),
    MemoryGrow(u32),
    MemoryFill(u32),
    MemoryCopy {
        dst: u32,
        src: u32,
    },
    MemoryInit {
        data: u32,
        mem: u32,
    },
    DataDrop(u32),
    AtomicLoad {
        mem: u32,
        offset: u64,
        size: u8,
        is64: bool,
    },
    AtomicStore {
        mem: u32,
        offset: u64,
        size: u8,
        is64: bool,
    },
    AtomicRmw {
        mem: u32,
        offset: u64,
        size: u8,
        is64: bool,
        op: RmwOp,
    },
    Wait {
        mem: u32,
        offset: u64,
        is64: bool,
    },
    Notify {
        mem: u32,
        offset: u64,
    },
    Fence,
    I32Const(i32),
    I64Const(i64),
    F32Const(f32),
    F64Const(f64),
    Num(NumOp),
    RefNull(StoredVal),
    RefIsNull,
    RefFunc(u32),
    RefAsNonNull,
    BrOnNull(u32),
    BrOnNonNull(u32),
    StructNew(u32),
    StructNewDefault(u32),
    StructGet {
        ty: u32,
        field: u32,
        signed: Option<bool>,
    },
    StructSet {
        ty: u32,
        field: u32,
    },
    ArrayNew(u32),
    ArrayNewDefault(u32),
    ArrayNewFixed {
        ty: u32,
        len: u32,
    },
    ArrayNewData {
        ty: u32,
        data: u32,
    },
    ArrayNewElem {
        ty: u32,
        elem: u32,
    },
    ArrayGet {
        ty: u32,
        signed: Option<bool>,
    },
    ArraySet(u32),
    ArrayLen,
    ArrayCopy {
        dst: u32,
        src: u32,
    },
    ArrayFill(u32),
    ArrayInitData {
        ty: u32,
        data: u32,
    },
    ArrayInitElem {
        ty: u32,
        elem: u32,
    },
    RefCast(StoredVal),
    RefTest(StoredVal),
    BrOnCast {
        depth: u32,
        from: StoredVal,
        to: StoredVal,
    },
    BrOnCastFail {
        depth: u32,
        from: StoredVal,
        to: StoredVal,
    },
    AnyConvertExtern,
    ExternConvertAny,
    RefI31,
    I31Get {
        signed: bool,
    },
    RefEq,
}

macro_rules! num_ops {
    ($($name:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum NumOp { $($name),+ }
    };
}
num_ops!(
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
    I32Extend8S,
    I32Extend16S,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U
);

// ---------------------------------------------------------------------------
// Compilação: validação + parse + decode
// ---------------------------------------------------------------------------

fn module_heap(heap: wasmparser::HeapType) -> Result<ModuleHeap, String> {
    use wasmparser::{AbstractHeapType as A, HeapType, UnpackedIndex};
    Ok(match heap {
        HeapType::Abstract { shared: true, .. } => {
            return Err("shared-everything-threads fora do interpretador".into())
        }
        HeapType::Abstract { ty, .. } => ModuleHeap::Abstract(match ty {
            A::Func => AbstractHeap::Func,
            A::Extern => AbstractHeap::Extern,
            A::Any => AbstractHeap::Any,
            A::None => AbstractHeap::None,
            A::NoExtern => AbstractHeap::NoExtern,
            A::NoFunc => AbstractHeap::NoFunc,
            A::Eq => AbstractHeap::Eq,
            A::Struct => AbstractHeap::Struct,
            A::Array => AbstractHeap::Array,
            A::I31 => AbstractHeap::I31,
            A::Exn => AbstractHeap::Exn,
            A::NoExn => AbstractHeap::NoExn,
        }),
        HeapType::Concrete(UnpackedIndex::Module(index)) => ModuleHeap::Concrete(index),
        HeapType::Concrete(_) => return Err("heap type concreto sem índice de módulo".into()),
    })
}

fn module_val(ty: wasmparser::ValType) -> Result<ModuleVal, String> {
    use wasmparser::ValType as V;
    Ok(match ty {
        V::I32 => ModuleVal::I32,
        V::I64 => ModuleVal::I64,
        V::F32 => ModuleVal::F32,
        V::F64 => ModuleVal::F64,
        V::V128 => ModuleVal::V128,
        V::Ref(rt) => ModuleVal::Ref {
            nullable: rt.is_nullable(),
            heap: module_heap(rt.heap_type())?,
        },
    })
}

fn module_field(field: wasmparser::FieldType) -> Result<ModuleField, String> {
    use wasmparser::StorageType as S;
    Ok(ModuleField {
        mutable: field.mutable,
        storage: match field.element_type {
            S::I8 => ModuleStorage::I8,
            S::I16 => ModuleStorage::I16,
            S::Val(ty) => ModuleStorage::Val(module_val(ty)?),
        },
    })
}

/// Valida (mesmas features do JIT) e decodifica o módulo.
/// `Err(motivo)` = fora do subconjunto ou inválido: quem chama
/// transforma em `CompileError` declarado com o motivo.
pub(crate) fn compile(bytes: &[u8]) -> Result<Arc<Module>, String> {
    wasmparser::Validator::new_with_features(crate::wasm_jit::wasm_features())
        .validate_all(bytes)
        .map_err(|e| e.to_string())?;
    parse(bytes)
}

/// Só o subconjunto (sem revalidar): p/ `validate` consistente.
pub(crate) fn validate_subset(bytes: &[u8]) -> bool {
    compile(bytes).is_ok()
}

fn parse(bytes: &[u8]) -> Result<Arc<Module>, String> {
    use wasmparser::{CompositeInnerType, Payload, TypeRef};
    let mut module = Module {
        func_sigs: Vec::new(),
        type_canonical: Vec::new(),
        func_types: Vec::new(),
        num_imported_funcs: 0,
        imports: Vec::new(),
        tables: Vec::new(),
        memories: Vec::new(),
        globals: Vec::new(),
        tags: Vec::new(),
        exports: Vec::new(),
        start: None,
        custom_sections: Vec::new(),
        bodies: Vec::new(),
        global_inits: Vec::new(),
        table_inits: Vec::new(),
        elem_segments: Vec::new(),
        data_segments: Vec::new(),
        elem_active: Vec::new(),
        data_active: Vec::new(),
        has_gc: false,
        has_eh: false,
        has_shared: false,
    };
    // Const-exprs crus (bytes) decodificados no fim.
    let mut global_init_exprs: Vec<Option<Vec<Op>>> = Vec::new();
    let mut table_init_exprs: Vec<Option<Vec<Op>>> = Vec::new();
    let mut elem_raw: Vec<ElemRaw> = Vec::new();
    let mut data_raw: Vec<DataRaw> = Vec::new();
    let mut legacy_seen = false;
    let mut final_seen = false;

    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|e| e.to_string())?;
        match payload {
            Payload::TypeSection(reader) => {
                for group in reader {
                    let group = group.map_err(|e| e.to_string())?;
                    let defs: Vec<ModuleTypeDef> = group
                        .into_types()
                        .map(|sub| {
                            if sub.composite_type.shared {
                                return Err("tipo shared fora do interpretador".to_string());
                            }
                            let kind = match sub.composite_type.inner {
                                CompositeInnerType::Func(func) => ModuleTypeKind::Func {
                                    params: func
                                        .params()
                                        .iter()
                                        .map(|t| module_val(*t))
                                        .collect::<Result<_, _>>()?,
                                    results: func
                                        .results()
                                        .iter()
                                        .map(|t| module_val(*t))
                                        .collect::<Result<_, _>>()?,
                                },
                                CompositeInnerType::Struct(fields) => {
                                    module.has_gc = true;
                                    if fields.fields.len() > MAX_GC_FIELDS {
                                        return Err("struct com campos demais".into());
                                    }
                                    ModuleTypeKind::Struct {
                                        fields: fields
                                            .fields
                                            .iter()
                                            .map(|f| module_field(*f))
                                            .collect::<Result<_, _>>()?,
                                    }
                                }
                                CompositeInnerType::Array(field) => {
                                    module.has_gc = true;
                                    ModuleTypeKind::Array {
                                        field: module_field(field.0)?,
                                    }
                                }
                            };
                            Ok(ModuleTypeDef {
                                is_final: sub.is_final,
                                supertype: sub.supertype_idx.and_then(|idx| idx.as_module_index()),
                                kind,
                            })
                        })
                        .collect::<Result<_, String>>()?;
                    if defs.len() > MAX_GC_REC_GROUP {
                        return Err("rec-group acima do cap".into());
                    }
                    if module.type_canonical.len() + defs.len() > MAX_GC_TYPES {
                        return Err("tipos demais".into());
                    }
                    let group_start = module.type_canonical.len() as u32;
                    let ids =
                        wasm_gc::canonicalize_group(group_start, &defs, &module.type_canonical)
                            .ok_or("canonicalização de tipos falhou (colisão/hostil)")?;
                    for (def, id) in defs.iter().zip(ids.iter()) {
                        module.type_canonical.push(*id);
                        module.func_sigs.push(match &def.kind {
                            ModuleTypeKind::Func { .. } => {
                                match wasm_gc::stored_def(*id).map(|d| d.kind) {
                                    Some(StoredKind::Func { params, results }) => {
                                        Some((params, results))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        });
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader {
                    let import = import.map_err(|e| e.to_string())?;
                    let kind = match import.ty {
                        TypeRef::Func(type_index) => {
                            module.func_types.push(type_index);
                            module.num_imported_funcs += 1;
                            ImportKind::Func { type_index }
                        }
                        TypeRef::Table(ty) => {
                            let info = table_info(&module, ty, true)?;
                            module.tables.push(info);
                            table_init_exprs.push(None);
                            ImportKind::Table(info)
                        }
                        TypeRef::Memory(ty) => {
                            let info = memory_info(ty, true)?;
                            if info.shared {
                                module.has_shared = true;
                            }
                            module.memories.push(info);
                            ImportKind::Memory(info)
                        }
                        TypeRef::Global(ty) => {
                            let info = GlobalInfo {
                                ty: stored_of(&module, module_val(ty.content_type)?)?,
                                mutable: ty.mutable,
                                imported: true,
                            };
                            module.globals.push(info);
                            global_init_exprs.push(None);
                            ImportKind::Global(info)
                        }
                        TypeRef::Tag(ty) => {
                            module.has_eh = true;
                            module.tags.push(TagInfo {
                                type_index: ty.func_type_idx,
                                imported: true,
                            });
                            ImportKind::Tag {
                                type_index: ty.func_type_idx,
                            }
                        }
                    };
                    module.imports.push(ImportInfo {
                        module: import.module.to_string(),
                        name: import.name.to_string(),
                        kind,
                    });
                }
            }
            Payload::FunctionSection(reader) => {
                for type_index in reader {
                    module
                        .func_types
                        .push(type_index.map_err(|e| e.to_string())?);
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    let table = table.map_err(|e| e.to_string())?;
                    let mut info = table_info(&module, table.ty, false)?;
                    let init = match table.init {
                        wasmparser::TableInit::RefNull => None,
                        wasmparser::TableInit::Expr(expr) => {
                            info.has_init = true;
                            Some(decode_const_expr(&module, &expr)?)
                        }
                    };
                    module.tables.push(info);
                    table_init_exprs.push(init);
                }
            }
            Payload::MemorySection(reader) => {
                for memory in reader {
                    let memory = memory.map_err(|e| e.to_string())?;
                    let info = memory_info(memory, false)?;
                    if info.shared {
                        module.has_shared = true;
                    }
                    module.memories.push(info);
                }
            }
            Payload::TagSection(reader) => {
                module.has_eh = true;
                for tag in reader {
                    let tag = tag.map_err(|e| e.to_string())?;
                    module.tags.push(TagInfo {
                        type_index: tag.func_type_idx,
                        imported: false,
                    });
                }
            }
            Payload::GlobalSection(reader) => {
                for global in reader {
                    let global = global.map_err(|e| e.to_string())?;
                    module.globals.push(GlobalInfo {
                        ty: stored_of(&module, module_val(global.ty.content_type)?)?,
                        mutable: global.ty.mutable,
                        imported: false,
                    });
                    global_init_exprs.push(Some(decode_const_expr(&module, &global.init_expr)?));
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.map_err(|e| e.to_string())?;
                    let kind = match export.kind {
                        wasmparser::ExternalKind::Func => ExportKind::Func,
                        wasmparser::ExternalKind::Table => ExportKind::Table,
                        wasmparser::ExternalKind::Memory => ExportKind::Memory,
                        wasmparser::ExternalKind::Global => ExportKind::Global,
                        wasmparser::ExternalKind::Tag => ExportKind::Tag,
                    };
                    module
                        .exports
                        .push((export.name.to_string(), kind, export.index));
                }
            }
            Payload::StartSection { func, .. } => module.start = Some(func),
            Payload::ElementSection(reader) => {
                for element in reader {
                    let element = element.map_err(|e| e.to_string())?;
                    elem_raw.push(elem_raw_of(&module, element)?);
                }
            }
            Payload::DataSection(reader) => {
                for data in reader {
                    let data = data.map_err(|e| e.to_string())?;
                    data_raw.push(match data.kind {
                        wasmparser::DataKind::Passive => DataRaw::Passive(data.data.to_vec()),
                        wasmparser::DataKind::Active {
                            memory_index,
                            offset_expr,
                        } => DataRaw::Active(
                            memory_index,
                            decode_const_expr(&module, &offset_expr)?,
                            data.data.to_vec(),
                        ),
                    });
                }
            }
            Payload::CodeSectionEntry(body) => {
                let locals: Vec<(u32, wasmparser::ValType)> = body
                    .get_locals_reader()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .collect::<Result<_, _>>()
                    .map_err(|e| e.to_string())?;
                let mut ops = Vec::new();
                for op in body.get_operators_reader().map_err(|e| e.to_string())? {
                    let op = op.map_err(|e| e.to_string())?;
                    match op {
                        wasmparser::Operator::Try { .. }
                        | wasmparser::Operator::Catch { .. }
                        | wasmparser::Operator::CatchAll
                        | wasmparser::Operator::Delegate { .. }
                        | wasmparser::Operator::Rethrow { .. } => legacy_seen = true,
                        wasmparser::Operator::TryTable { .. } | wasmparser::Operator::ThrowRef => {
                            final_seen = true
                        }
                        _ => {}
                    }
                    ops.push(decode_op(&module, op)?);
                    if ops.len() > MAX_OPS_PER_FUNC {
                        return Err("função acima do cap de operações".into());
                    }
                }
                patch_jumps(&mut ops)?;
                let mut local_types = Vec::new();
                for (count, ty) in locals {
                    if local_types.len() + count as usize > MAX_LOCALS {
                        return Err("locals acima do cap".into());
                    }
                    let stored = stored_of(&module, module_val(ty)?)?;
                    local_types.extend(std::iter::repeat_n(stored, count as usize));
                }
                module.bodies.push(FuncBody {
                    locals: local_types,
                    ops,
                    block_types: Vec::new(),
                });
            }
            Payload::CustomSection(section) => {
                module
                    .custom_sections
                    .push((section.name().to_string(), section.data().to_vec()));
            }
            Payload::Version { .. }
            | Payload::DataCountSection { .. }
            | Payload::CodeSectionStart { .. }
            | Payload::UnknownSection { .. }
            | Payload::End(_) => {}
            _ => return Err("payload fora do interpretador (component-model?)".into()),
        }
        if module.func_types.len() > MAX_ENTITIES
            || module.tables.len() > MAX_ENTITIES
            || module.memories.len() > MAX_ENTITIES
            || module.globals.len() > MAX_ENTITIES
            || module.tags.len() > MAX_ENTITIES
        {
            return Err("entidades demais".into());
        }
    }
    if legacy_seen && final_seen {
        return Err("mistura de EH legado e final no mesmo módulo (inválido)".into());
    }
    if module.bodies.len() + module.num_imported_funcs != module.func_types.len() {
        return Err("código diverge da seção de funções".into());
    }
    // Const-exprs e segmentos, já com índices completos.
    module.global_inits = global_init_exprs;
    module.table_inits = table_init_exprs;
    for raw in elem_raw {
        match raw {
            ElemRaw::Passive { elem_ty, items } => {
                module
                    .elem_segments
                    .push(Some(ElemSegment { elem_ty, items }));
            }
            ElemRaw::Declared => module.elem_segments.push(None),
            ElemRaw::Active {
                table,
                offset,
                items,
            } => {
                module.elem_segments.push(None);
                module.elem_active.push((table, offset, items));
            }
        }
    }
    for raw in data_raw {
        match raw {
            DataRaw::Passive(data) => module.data_segments.push(Some(data)),
            DataRaw::Active(mem, offset, data) => {
                module.data_segments.push(None);
                module.data_active.push((mem, offset, data));
            }
        }
    }
    Ok(Arc::new(module))
}

enum ElemRaw {
    Passive {
        elem_ty: StoredVal,
        items: Vec<Vec<Op>>,
    },
    Declared,
    Active {
        table: u32,
        offset: Vec<Op>,
        items: Vec<Vec<Op>>,
    },
}

enum DataRaw {
    Passive(Vec<u8>),
    Active(u32, Vec<Op>, Vec<u8>),
}

fn stored_of(module: &Module, val: ModuleVal) -> Result<StoredVal, String> {
    module
        .stored_val(val)
        .ok_or_else(|| "tipo concreto desconhecido".to_string())
}

fn table_info(
    module: &Module,
    ty: wasmparser::TableType,
    imported: bool,
) -> Result<TableInfo, String> {
    if ty.shared {
        return Err("tabela shared fora do interpretador".into());
    }
    Ok(TableInfo {
        elem: stored_of(
            module,
            module_val(wasmparser::ValType::Ref(ty.element_type))?,
        )?,
        minimum: ty.initial,
        maximum: ty.maximum,
        table64: ty.table64,
        imported,
        has_init: false,
    })
}

fn memory_info(ty: wasmparser::MemoryType, imported: bool) -> Result<MemoryInfo, String> {
    if ty.page_size_log2.is_some() {
        return Err("custom-page-sizes fora do interpretador".into());
    }
    Ok(MemoryInfo {
        minimum: ty.initial,
        maximum: ty.maximum,
        shared: ty.shared,
        memory64: ty.memory64,
        imported,
    })
}

fn elem_raw_of(module: &Module, element: wasmparser::Element<'_>) -> Result<ElemRaw, String> {
    use wasmparser::{ElementItems, ElementKind};
    let (elem_ty, items): (StoredVal, Vec<Vec<Op>>) = match element.items {
        ElementItems::Functions(reader) => {
            let mut items = Vec::new();
            for func in reader {
                let func = func.map_err(|e| e.to_string())?;
                // ref.func <func> end, codificado como const-expr.
                items.push(vec![Op::RefFunc(func)]);
            }
            (
                StoredVal::Ref {
                    nullable: true,
                    heap: CanonHeap::Abstract(AbstractHeap::Func),
                },
                items,
            )
        }
        ElementItems::Expressions(ty, reader) => {
            let elem_ty = stored_of(module, module_val(wasmparser::ValType::Ref(ty))?)?;
            let mut items = Vec::new();
            for expr in reader {
                items.push(decode_const_expr(
                    module,
                    &expr.map_err(|e| e.to_string())?,
                )?);
            }
            (elem_ty, items)
        }
    };
    Ok(match element.kind {
        ElementKind::Passive => ElemRaw::Passive { elem_ty, items },
        ElementKind::Declared => ElemRaw::Declared,
        ElementKind::Active {
            table_index,
            offset_expr,
        } => ElemRaw::Active {
            table: table_index.unwrap_or(0),
            offset: decode_const_expr(module, &offset_expr)?,
            items,
        },
    })
}

fn decode_const_expr(module: &Module, expr: &wasmparser::ConstExpr<'_>) -> Result<Vec<Op>, String> {
    let mut ops = Vec::new();
    for op in expr.get_operators_reader() {
        let op = op.map_err(|e| e.to_string())?;
        if matches!(op, wasmparser::Operator::End) {
            break;
        }
        ops.push(decode_op(module, op)?);
        if ops.len() > 100_000 {
            return Err("expressão constante acima do cap".into());
        }
    }
    Ok(ops)
}

/// Preenche `end`/`else_pc` dos blocos (pilha de aberturas).
fn patch_jumps(ops: &mut [Op]) -> Result<(), String> {
    let mut stack: Vec<usize> = Vec::new();
    for pc in 0..ops.len() {
        match &ops[pc] {
            Op::Block { .. }
            | Op::Loop { .. }
            | Op::If { .. }
            | Op::Try { .. }
            | Op::TryTable { .. } => stack.push(pc),
            Op::Else { .. } => {
                let open = *stack.last().ok_or("else sem if")?;
                if let Op::If { else_pc, .. } = &mut ops[open] {
                    *else_pc = pc;
                }
            }
            Op::Catch { tag, .. } => {
                let tag = *tag;
                if let Some(&open) = stack.last() {
                    if let Op::Try { catches, .. } = &mut ops[open] {
                        catches.push((Some(tag), pc));
                    }
                }
            }
            Op::CatchAll { .. } => {
                if let Some(&open) = stack.last() {
                    if let Op::Try { catches, .. } = &mut ops[open] {
                        catches.push((None, pc));
                    }
                }
            }
            Op::Delegate { depth } => {
                let depth = *depth;
                let open = stack.pop().ok_or("delegate sem try")?;
                set_end(&mut ops[open], pc);
                if let Op::Try { delegate, .. } = &mut ops[open] {
                    *delegate = Some(depth);
                }
            }
            Op::End => {
                if let Some(open) = stack.pop() {
                    set_end(&mut ops[open], pc);
                    // else/catch internos apontam p/ o mesmo end.
                    for op in ops.iter_mut().take(pc).skip(open + 1) {
                        match op {
                            Op::Else { end } | Op::Catch { end, .. } | Op::CatchAll { end } => {
                                *end = pc
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn set_end(op: &mut Op, end: usize) {
    match op {
        Op::Block { end: e, .. }
        | Op::Loop { end: e, .. }
        | Op::If { end: e, .. }
        | Op::Try { end: e, .. }
        | Op::TryTable { end: e, .. } => *e = end,
        _ => {}
    }
}

fn block_arity(module: &Module, ty: wasmparser::BlockType) -> Result<(usize, usize), String> {
    Ok(match ty {
        wasmparser::BlockType::Empty => (0, 0),
        wasmparser::BlockType::Type(_) => (0, 1),
        wasmparser::BlockType::FuncType(index) => {
            let sig = module
                .func_sigs
                .get(index as usize)
                .and_then(|s| s.as_ref())
                .ok_or("bloco com tipo desconhecido")?;
            (sig.0.len(), sig.1.len())
        }
    })
}

fn load_op(memarg: wasmparser::MemArg, size: u8, signed: bool, is64: bool, float: bool) -> Op {
    Op::Load {
        mem: memarg.memory,
        offset: memarg.offset,
        size,
        signed,
        is64,
        float,
    }
}
fn store_op(memarg: wasmparser::MemArg, size: u8, is64: bool, float: bool) -> Op {
    Op::Store {
        mem: memarg.memory,
        offset: memarg.offset,
        size,
        is64,
        float,
    }
}
fn atomic_load(memarg: wasmparser::MemArg, size: u8, is64: bool) -> Op {
    Op::AtomicLoad {
        mem: memarg.memory,
        offset: memarg.offset,
        size,
        is64,
    }
}
fn atomic_store(memarg: wasmparser::MemArg, size: u8, is64: bool) -> Op {
    Op::AtomicStore {
        mem: memarg.memory,
        offset: memarg.offset,
        size,
        is64,
    }
}
fn atomic_rmw(memarg: wasmparser::MemArg, size: u8, is64: bool, op: RmwOp) -> Op {
    Op::AtomicRmw {
        mem: memarg.memory,
        offset: memarg.offset,
        size,
        is64,
        op,
    }
}

fn ref_stored(module: &Module, rt: wasmparser::RefType) -> Result<StoredVal, String> {
    stored_of(module, module_val(wasmparser::ValType::Ref(rt))?)
}

fn decode_op(module: &Module, op: wasmparser::Operator<'_>) -> Result<Op, String> {
    use wasmparser::Operator as O;
    macro_rules! num {
        ($name:ident) => {
            Op::Num(NumOp::$name)
        };
    }
    Ok(match op {
        O::Unreachable => Op::Unreachable,
        O::Nop => Op::Nop,
        O::Block { blockty } => {
            let (params, results) = block_arity(module, blockty)?;
            Op::Block {
                params,
                results,
                end: 0,
            }
        }
        O::Loop { blockty } => {
            let (params, results) = block_arity(module, blockty)?;
            Op::Loop {
                params,
                results,
                end: 0,
            }
        }
        O::If { blockty } => {
            let (params, results) = block_arity(module, blockty)?;
            Op::If {
                params,
                results,
                else_pc: 0,
                end: 0,
            }
        }
        O::Else => Op::Else { end: 0 },
        O::End => Op::End,
        O::Try { blockty } => {
            let (params, results) = block_arity(module, blockty)?;
            Op::Try {
                params,
                results,
                end: 0,
                catches: Vec::new(),
                delegate: None,
            }
        }
        O::TryTable { try_table } => {
            let (params, results) = block_arity(module, try_table.ty)?;
            let catches = try_table
                .catches
                .iter()
                .map(|catch| match *catch {
                    wasmparser::Catch::One { tag, label } => CatchClause::One { tag, label },
                    wasmparser::Catch::OneRef { tag, label } => CatchClause::OneRef { tag, label },
                    wasmparser::Catch::All { label } => CatchClause::All { label },
                    wasmparser::Catch::AllRef { label } => CatchClause::AllRef { label },
                })
                .collect();
            Op::TryTable {
                params,
                results,
                end: 0,
                catches,
            }
        }
        O::Catch { tag_index } => Op::Catch {
            tag: tag_index,
            end: 0,
        },
        O::CatchAll => Op::CatchAll { end: 0 },
        O::Delegate { relative_depth } => Op::Delegate {
            depth: relative_depth,
        },
        O::Rethrow { relative_depth } => Op::Rethrow {
            depth: relative_depth,
        },
        O::Throw { tag_index } => Op::Throw { tag: tag_index },
        O::ThrowRef => Op::ThrowRef,
        O::Br { relative_depth } => Op::Br(relative_depth),
        O::BrIf { relative_depth } => Op::BrIf(relative_depth),
        O::BrTable { targets } => {
            let mut list = Vec::new();
            for target in targets.targets() {
                list.push(target.map_err(|e| e.to_string())?);
                if list.len() > 1_000_000 {
                    return Err("br_table acima do cap".into());
                }
            }
            Op::BrTable(list, targets.default())
        }
        O::Return => Op::Return,
        O::Call { function_index } => Op::Call(function_index),
        O::CallIndirect {
            type_index,
            table_index,
        } => Op::CallIndirect {
            type_index,
            table: table_index,
        },
        O::ReturnCall { function_index } => Op::ReturnCall(function_index),
        O::ReturnCallIndirect {
            type_index,
            table_index,
        } => Op::ReturnCallIndirect {
            type_index,
            table: table_index,
        },
        O::CallRef { type_index } => Op::CallRef(type_index),
        O::ReturnCallRef { type_index } => Op::ReturnCallRef(type_index),
        O::Drop => Op::Drop,
        O::Select | O::TypedSelect { .. } => Op::Select,
        O::LocalGet { local_index } => Op::LocalGet(local_index),
        O::LocalSet { local_index } => Op::LocalSet(local_index),
        O::LocalTee { local_index } => Op::LocalTee(local_index),
        O::GlobalGet { global_index } => Op::GlobalGet(global_index),
        O::GlobalSet { global_index } => Op::GlobalSet(global_index),
        O::TableGet { table } => Op::TableGet(table),
        O::TableSet { table } => Op::TableSet(table),
        O::TableSize { table } => Op::TableSize(table),
        O::TableGrow { table } => Op::TableGrow(table),
        O::TableFill { table } => Op::TableFill(table),
        O::TableCopy {
            dst_table,
            src_table,
        } => Op::TableCopy {
            dst: dst_table,
            src: src_table,
        },
        O::TableInit { elem_index, table } => Op::TableInit {
            elem: elem_index,
            table,
        },
        O::ElemDrop { elem_index } => Op::ElemDrop(elem_index),
        O::I32Load { memarg } => load_op(memarg, 4, false, false, false),
        O::I64Load { memarg } => load_op(memarg, 8, false, true, false),
        O::F32Load { memarg } => load_op(memarg, 4, false, false, true),
        O::F64Load { memarg } => load_op(memarg, 8, false, true, true),
        O::I32Load8S { memarg } => load_op(memarg, 1, true, false, false),
        O::I32Load8U { memarg } => load_op(memarg, 1, false, false, false),
        O::I32Load16S { memarg } => load_op(memarg, 2, true, false, false),
        O::I32Load16U { memarg } => load_op(memarg, 2, false, false, false),
        O::I64Load8S { memarg } => load_op(memarg, 1, true, true, false),
        O::I64Load8U { memarg } => load_op(memarg, 1, false, true, false),
        O::I64Load16S { memarg } => load_op(memarg, 2, true, true, false),
        O::I64Load16U { memarg } => load_op(memarg, 2, false, true, false),
        O::I64Load32S { memarg } => load_op(memarg, 4, true, true, false),
        O::I64Load32U { memarg } => load_op(memarg, 4, false, true, false),
        O::I32Store { memarg } => store_op(memarg, 4, false, false),
        O::I64Store { memarg } => store_op(memarg, 8, true, false),
        O::F32Store { memarg } => store_op(memarg, 4, false, true),
        O::F64Store { memarg } => store_op(memarg, 8, true, true),
        O::I32Store8 { memarg } => store_op(memarg, 1, false, false),
        O::I32Store16 { memarg } => store_op(memarg, 2, false, false),
        O::I64Store8 { memarg } => store_op(memarg, 1, true, false),
        O::I64Store16 { memarg } => store_op(memarg, 2, true, false),
        O::I64Store32 { memarg } => store_op(memarg, 4, true, false),
        O::MemorySize { mem } => Op::MemorySize(mem),
        O::MemoryGrow { mem } => Op::MemoryGrow(mem),
        O::MemoryFill { mem } => Op::MemoryFill(mem),
        O::MemoryCopy { dst_mem, src_mem } => Op::MemoryCopy {
            dst: dst_mem,
            src: src_mem,
        },
        O::MemoryInit { data_index, mem } => Op::MemoryInit {
            data: data_index,
            mem,
        },
        O::DataDrop { data_index } => Op::DataDrop(data_index),
        O::I32AtomicLoad { memarg } => atomic_load(memarg, 4, false),
        O::I64AtomicLoad { memarg } => atomic_load(memarg, 8, true),
        O::I32AtomicLoad8U { memarg } => atomic_load(memarg, 1, false),
        O::I32AtomicLoad16U { memarg } => atomic_load(memarg, 2, false),
        O::I64AtomicLoad8U { memarg } => atomic_load(memarg, 1, true),
        O::I64AtomicLoad16U { memarg } => atomic_load(memarg, 2, true),
        O::I64AtomicLoad32U { memarg } => atomic_load(memarg, 4, true),
        O::I32AtomicStore { memarg } => atomic_store(memarg, 4, false),
        O::I64AtomicStore { memarg } => atomic_store(memarg, 8, true),
        O::I32AtomicStore8 { memarg } => atomic_store(memarg, 1, false),
        O::I32AtomicStore16 { memarg } => atomic_store(memarg, 2, false),
        O::I64AtomicStore8 { memarg } => atomic_store(memarg, 1, true),
        O::I64AtomicStore16 { memarg } => atomic_store(memarg, 2, true),
        O::I64AtomicStore32 { memarg } => atomic_store(memarg, 4, true),
        O::I32AtomicRmwAdd { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Add),
        O::I64AtomicRmwAdd { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Add),
        O::I32AtomicRmw8AddU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Add),
        O::I32AtomicRmw16AddU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Add),
        O::I64AtomicRmw8AddU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Add),
        O::I64AtomicRmw16AddU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Add),
        O::I64AtomicRmw32AddU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Add),
        O::I32AtomicRmwSub { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Sub),
        O::I64AtomicRmwSub { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Sub),
        O::I32AtomicRmw8SubU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Sub),
        O::I32AtomicRmw16SubU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Sub),
        O::I64AtomicRmw8SubU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Sub),
        O::I64AtomicRmw16SubU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Sub),
        O::I64AtomicRmw32SubU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Sub),
        O::I32AtomicRmwAnd { memarg } => atomic_rmw(memarg, 4, false, RmwOp::And),
        O::I64AtomicRmwAnd { memarg } => atomic_rmw(memarg, 8, true, RmwOp::And),
        O::I32AtomicRmw8AndU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::And),
        O::I32AtomicRmw16AndU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::And),
        O::I64AtomicRmw8AndU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::And),
        O::I64AtomicRmw16AndU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::And),
        O::I64AtomicRmw32AndU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::And),
        O::I32AtomicRmwOr { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Or),
        O::I64AtomicRmwOr { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Or),
        O::I32AtomicRmw8OrU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Or),
        O::I32AtomicRmw16OrU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Or),
        O::I64AtomicRmw8OrU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Or),
        O::I64AtomicRmw16OrU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Or),
        O::I64AtomicRmw32OrU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Or),
        O::I32AtomicRmwXor { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Xor),
        O::I64AtomicRmwXor { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Xor),
        O::I32AtomicRmw8XorU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Xor),
        O::I32AtomicRmw16XorU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Xor),
        O::I64AtomicRmw8XorU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Xor),
        O::I64AtomicRmw16XorU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Xor),
        O::I64AtomicRmw32XorU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Xor),
        O::I32AtomicRmwXchg { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Xchg),
        O::I64AtomicRmwXchg { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Xchg),
        O::I32AtomicRmw8XchgU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Xchg),
        O::I32AtomicRmw16XchgU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Xchg),
        O::I64AtomicRmw8XchgU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Xchg),
        O::I64AtomicRmw16XchgU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Xchg),
        O::I64AtomicRmw32XchgU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Xchg),
        O::I32AtomicRmwCmpxchg { memarg } => atomic_rmw(memarg, 4, false, RmwOp::Cmpxchg),
        O::I64AtomicRmwCmpxchg { memarg } => atomic_rmw(memarg, 8, true, RmwOp::Cmpxchg),
        O::I32AtomicRmw8CmpxchgU { memarg } => atomic_rmw(memarg, 1, false, RmwOp::Cmpxchg),
        O::I32AtomicRmw16CmpxchgU { memarg } => atomic_rmw(memarg, 2, false, RmwOp::Cmpxchg),
        O::I64AtomicRmw8CmpxchgU { memarg } => atomic_rmw(memarg, 1, true, RmwOp::Cmpxchg),
        O::I64AtomicRmw16CmpxchgU { memarg } => atomic_rmw(memarg, 2, true, RmwOp::Cmpxchg),
        O::I64AtomicRmw32CmpxchgU { memarg } => atomic_rmw(memarg, 4, true, RmwOp::Cmpxchg),
        O::MemoryAtomicWait32 { memarg } => Op::Wait {
            mem: memarg.memory,
            offset: memarg.offset,
            is64: false,
        },
        O::MemoryAtomicWait64 { memarg } => Op::Wait {
            mem: memarg.memory,
            offset: memarg.offset,
            is64: true,
        },
        O::MemoryAtomicNotify { memarg } => Op::Notify {
            mem: memarg.memory,
            offset: memarg.offset,
        },
        O::AtomicFence { .. } => Op::Fence,
        O::I32Const { value } => Op::I32Const(value),
        O::I64Const { value } => Op::I64Const(value),
        O::F32Const { value } => Op::F32Const(f32::from_bits(value.bits())),
        O::F64Const { value } => Op::F64Const(f64::from_bits(value.bits())),
        O::RefNull { hty } => Op::RefNull(StoredVal::Ref {
            nullable: true,
            heap: module
                .canon_heap(module_heap(hty)?)
                .ok_or("heap type desconhecido")?,
        }),
        O::RefIsNull => Op::RefIsNull,
        O::RefFunc { function_index } => Op::RefFunc(function_index),
        O::RefAsNonNull => Op::RefAsNonNull,
        O::BrOnNull { relative_depth } => Op::BrOnNull(relative_depth),
        O::BrOnNonNull { relative_depth } => Op::BrOnNonNull(relative_depth),
        O::StructNew { struct_type_index } => Op::StructNew(struct_type_index),
        O::StructNewDefault { struct_type_index } => Op::StructNewDefault(struct_type_index),
        O::StructGet {
            struct_type_index,
            field_index,
        } => Op::StructGet {
            ty: struct_type_index,
            field: field_index,
            signed: None,
        },
        O::StructGetS {
            struct_type_index,
            field_index,
        } => Op::StructGet {
            ty: struct_type_index,
            field: field_index,
            signed: Some(true),
        },
        O::StructGetU {
            struct_type_index,
            field_index,
        } => Op::StructGet {
            ty: struct_type_index,
            field: field_index,
            signed: Some(false),
        },
        O::StructSet {
            struct_type_index,
            field_index,
        } => Op::StructSet {
            ty: struct_type_index,
            field: field_index,
        },
        O::ArrayNew { array_type_index } => Op::ArrayNew(array_type_index),
        O::ArrayNewDefault { array_type_index } => Op::ArrayNewDefault(array_type_index),
        O::ArrayNewFixed {
            array_type_index,
            array_size,
        } => Op::ArrayNewFixed {
            ty: array_type_index,
            len: array_size,
        },
        O::ArrayNewData {
            array_type_index,
            array_data_index,
        } => Op::ArrayNewData {
            ty: array_type_index,
            data: array_data_index,
        },
        O::ArrayNewElem {
            array_type_index,
            array_elem_index,
        } => Op::ArrayNewElem {
            ty: array_type_index,
            elem: array_elem_index,
        },
        O::ArrayGet { array_type_index } => Op::ArrayGet {
            ty: array_type_index,
            signed: None,
        },
        O::ArrayGetS { array_type_index } => Op::ArrayGet {
            ty: array_type_index,
            signed: Some(true),
        },
        O::ArrayGetU { array_type_index } => Op::ArrayGet {
            ty: array_type_index,
            signed: Some(false),
        },
        O::ArraySet { array_type_index } => Op::ArraySet(array_type_index),
        O::ArrayLen => Op::ArrayLen,
        O::ArrayCopy {
            array_type_index_dst,
            array_type_index_src,
        } => Op::ArrayCopy {
            dst: array_type_index_dst,
            src: array_type_index_src,
        },
        O::ArrayFill { array_type_index } => Op::ArrayFill(array_type_index),
        O::ArrayInitData {
            array_type_index,
            array_data_index,
        } => Op::ArrayInitData {
            ty: array_type_index,
            data: array_data_index,
        },
        O::ArrayInitElem {
            array_type_index,
            array_elem_index,
        } => Op::ArrayInitElem {
            ty: array_type_index,
            elem: array_elem_index,
        },
        O::RefCastNullable { hty } => Op::RefCast(StoredVal::Ref {
            nullable: true,
            heap: module.canon_heap(module_heap(hty)?).ok_or("heap type")?,
        }),
        O::RefCastNonNull { hty } => Op::RefCast(StoredVal::Ref {
            nullable: false,
            heap: module.canon_heap(module_heap(hty)?).ok_or("heap type")?,
        }),
        O::RefTestNullable { hty } => Op::RefTest(StoredVal::Ref {
            nullable: true,
            heap: module.canon_heap(module_heap(hty)?).ok_or("heap type")?,
        }),
        O::RefTestNonNull { hty } => Op::RefTest(StoredVal::Ref {
            nullable: false,
            heap: module.canon_heap(module_heap(hty)?).ok_or("heap type")?,
        }),
        O::BrOnCast {
            relative_depth,
            from_ref_type,
            to_ref_type,
        } => Op::BrOnCast {
            depth: relative_depth,
            from: ref_stored(module, from_ref_type)?,
            to: ref_stored(module, to_ref_type)?,
        },
        O::BrOnCastFail {
            relative_depth,
            from_ref_type,
            to_ref_type,
        } => Op::BrOnCastFail {
            depth: relative_depth,
            from: ref_stored(module, from_ref_type)?,
            to: ref_stored(module, to_ref_type)?,
        },
        O::AnyConvertExtern => Op::AnyConvertExtern,
        O::ExternConvertAny => Op::ExternConvertAny,
        O::RefI31 => Op::RefI31,
        O::I31GetS => Op::I31Get { signed: true },
        O::I31GetU => Op::I31Get { signed: false },
        O::RefEq => Op::RefEq,
        // Numéricos (macro p/ não repetir o caminho).
        O::I32Eqz => num!(I32Eqz),
        O::I32Eq => num!(I32Eq),
        O::I32Ne => num!(I32Ne),
        O::I32LtS => num!(I32LtS),
        O::I32LtU => num!(I32LtU),
        O::I32GtS => num!(I32GtS),
        O::I32GtU => num!(I32GtU),
        O::I32LeS => num!(I32LeS),
        O::I32LeU => num!(I32LeU),
        O::I32GeS => num!(I32GeS),
        O::I32GeU => num!(I32GeU),
        O::I64Eqz => num!(I64Eqz),
        O::I64Eq => num!(I64Eq),
        O::I64Ne => num!(I64Ne),
        O::I64LtS => num!(I64LtS),
        O::I64LtU => num!(I64LtU),
        O::I64GtS => num!(I64GtS),
        O::I64GtU => num!(I64GtU),
        O::I64LeS => num!(I64LeS),
        O::I64LeU => num!(I64LeU),
        O::I64GeS => num!(I64GeS),
        O::I64GeU => num!(I64GeU),
        O::F32Eq => num!(F32Eq),
        O::F32Ne => num!(F32Ne),
        O::F32Lt => num!(F32Lt),
        O::F32Gt => num!(F32Gt),
        O::F32Le => num!(F32Le),
        O::F32Ge => num!(F32Ge),
        O::F64Eq => num!(F64Eq),
        O::F64Ne => num!(F64Ne),
        O::F64Lt => num!(F64Lt),
        O::F64Gt => num!(F64Gt),
        O::F64Le => num!(F64Le),
        O::F64Ge => num!(F64Ge),
        O::I32Clz => num!(I32Clz),
        O::I32Ctz => num!(I32Ctz),
        O::I32Popcnt => num!(I32Popcnt),
        O::I32Add => num!(I32Add),
        O::I32Sub => num!(I32Sub),
        O::I32Mul => num!(I32Mul),
        O::I32DivS => num!(I32DivS),
        O::I32DivU => num!(I32DivU),
        O::I32RemS => num!(I32RemS),
        O::I32RemU => num!(I32RemU),
        O::I32And => num!(I32And),
        O::I32Or => num!(I32Or),
        O::I32Xor => num!(I32Xor),
        O::I32Shl => num!(I32Shl),
        O::I32ShrS => num!(I32ShrS),
        O::I32ShrU => num!(I32ShrU),
        O::I32Rotl => num!(I32Rotl),
        O::I32Rotr => num!(I32Rotr),
        O::I64Clz => num!(I64Clz),
        O::I64Ctz => num!(I64Ctz),
        O::I64Popcnt => num!(I64Popcnt),
        O::I64Add => num!(I64Add),
        O::I64Sub => num!(I64Sub),
        O::I64Mul => num!(I64Mul),
        O::I64DivS => num!(I64DivS),
        O::I64DivU => num!(I64DivU),
        O::I64RemS => num!(I64RemS),
        O::I64RemU => num!(I64RemU),
        O::I64And => num!(I64And),
        O::I64Or => num!(I64Or),
        O::I64Xor => num!(I64Xor),
        O::I64Shl => num!(I64Shl),
        O::I64ShrS => num!(I64ShrS),
        O::I64ShrU => num!(I64ShrU),
        O::I64Rotl => num!(I64Rotl),
        O::I64Rotr => num!(I64Rotr),
        O::F32Abs => num!(F32Abs),
        O::F32Neg => num!(F32Neg),
        O::F32Ceil => num!(F32Ceil),
        O::F32Floor => num!(F32Floor),
        O::F32Trunc => num!(F32Trunc),
        O::F32Nearest => num!(F32Nearest),
        O::F32Sqrt => num!(F32Sqrt),
        O::F32Add => num!(F32Add),
        O::F32Sub => num!(F32Sub),
        O::F32Mul => num!(F32Mul),
        O::F32Div => num!(F32Div),
        O::F32Min => num!(F32Min),
        O::F32Max => num!(F32Max),
        O::F32Copysign => num!(F32Copysign),
        O::F64Abs => num!(F64Abs),
        O::F64Neg => num!(F64Neg),
        O::F64Ceil => num!(F64Ceil),
        O::F64Floor => num!(F64Floor),
        O::F64Trunc => num!(F64Trunc),
        O::F64Nearest => num!(F64Nearest),
        O::F64Sqrt => num!(F64Sqrt),
        O::F64Add => num!(F64Add),
        O::F64Sub => num!(F64Sub),
        O::F64Mul => num!(F64Mul),
        O::F64Div => num!(F64Div),
        O::F64Min => num!(F64Min),
        O::F64Max => num!(F64Max),
        O::F64Copysign => num!(F64Copysign),
        O::I32WrapI64 => num!(I32WrapI64),
        O::I32TruncF32S => num!(I32TruncF32S),
        O::I32TruncF32U => num!(I32TruncF32U),
        O::I32TruncF64S => num!(I32TruncF64S),
        O::I32TruncF64U => num!(I32TruncF64U),
        O::I64ExtendI32S => num!(I64ExtendI32S),
        O::I64ExtendI32U => num!(I64ExtendI32U),
        O::I64TruncF32S => num!(I64TruncF32S),
        O::I64TruncF32U => num!(I64TruncF32U),
        O::I64TruncF64S => num!(I64TruncF64S),
        O::I64TruncF64U => num!(I64TruncF64U),
        O::F32ConvertI32S => num!(F32ConvertI32S),
        O::F32ConvertI32U => num!(F32ConvertI32U),
        O::F32ConvertI64S => num!(F32ConvertI64S),
        O::F32ConvertI64U => num!(F32ConvertI64U),
        O::F32DemoteF64 => num!(F32DemoteF64),
        O::F64ConvertI32S => num!(F64ConvertI32S),
        O::F64ConvertI32U => num!(F64ConvertI32U),
        O::F64ConvertI64S => num!(F64ConvertI64S),
        O::F64ConvertI64U => num!(F64ConvertI64U),
        O::F64PromoteF32 => num!(F64PromoteF32),
        O::I32ReinterpretF32 => num!(I32ReinterpretF32),
        O::I64ReinterpretF64 => num!(I64ReinterpretF64),
        O::F32ReinterpretI32 => num!(F32ReinterpretI32),
        O::F64ReinterpretI64 => num!(F64ReinterpretI64),
        O::I32Extend8S => num!(I32Extend8S),
        O::I32Extend16S => num!(I32Extend16S),
        O::I64Extend8S => num!(I64Extend8S),
        O::I64Extend16S => num!(I64Extend16S),
        O::I64Extend32S => num!(I64Extend32S),
        O::I32TruncSatF32S => num!(I32TruncSatF32S),
        O::I32TruncSatF32U => num!(I32TruncSatF32U),
        O::I32TruncSatF64S => num!(I32TruncSatF64S),
        O::I32TruncSatF64U => num!(I32TruncSatF64U),
        O::I64TruncSatF32S => num!(I64TruncSatF32S),
        O::I64TruncSatF32U => num!(I64TruncSatF32U),
        O::I64TruncSatF64S => num!(I64TruncSatF64S),
        O::I64TruncSatF64U => num!(I64TruncSatF64U),
        other => {
            return Err(format!(
                "operação fora do subconjunto do interpretador: {other:?} \
                 (SIMD/wide-arithmetic/stringref/shared-everything continuam \
                 CompileError declarado neste fallback)"
            ))
        }
    })
}

// ---------------------------------------------------------------------------
// Instância
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Limits {
    pub max_memory_bytes: usize,
    pub max_table_elements: usize,
    pub gc_heap_bytes: usize,
    pub max_recursion_depth: usize,
    pub deadline: Option<Instant>,
    pub can_block: bool,
}

pub(crate) enum MemoryState {
    Shared(Arc<SharedMemory>),
    Local(Vec<u8>),
}

impl MemoryState {
    pub(crate) fn len_bytes(&self) -> usize {
        match self {
            MemoryState::Shared(handle) => handle.len_bytes(),
            MemoryState::Local(data) => data.len(),
        }
    }
    pub(crate) fn base_ptr(&mut self) -> *mut u8 {
        match self {
            MemoryState::Shared(handle) => handle.base_ptr(),
            MemoryState::Local(data) => data.as_mut_ptr(),
        }
    }
    fn read(&self, addr: usize, out: &mut [u8]) {
        match self {
            MemoryState::Shared(handle) => {
                // SAFETY: faixa conferida pelo chamador contra
                // len_bytes (que só cresce no shared).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        handle.base_ptr().add(addr),
                        out.as_mut_ptr(),
                        out.len(),
                    );
                }
            }
            MemoryState::Local(data) => out.copy_from_slice(&data[addr..addr + out.len()]),
        }
    }
    fn write(&mut self, addr: usize, bytes: &[u8]) {
        match self {
            MemoryState::Shared(handle) => {
                // SAFETY: idem read.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        handle.base_ptr().add(addr),
                        bytes.len(),
                    );
                }
            }
            MemoryState::Local(data) => data[addr..addr + bytes.len()].copy_from_slice(bytes),
        }
    }
}

pub(crate) struct TableState {
    pub elems: Vec<RefVal>,
    pub maximum: Option<u64>,
}

pub(crate) struct Instance {
    pub module: Arc<Module>,
    /// Host func por índice de função importada (None = definida).
    pub imported_funcs: Vec<Option<Rc<HostFunc>>>,
    pub memories: Vec<MemoryState>,
    pub tables: Vec<TableState>,
    pub globals: Vec<Val>,
    /// Identidade por índice de tag.
    pub tags: Vec<u64>,
    elem_segments: Vec<Option<Vec<RefVal>>>,
    data_segments: Vec<Option<Arc<[u8]>>>,
    gc_allocated: usize,
    extern_boxes: HashMap<u64, Rc<GcObj>>,
}

/// Imports já resolvidos pela integração, alinhados por kind.
pub(crate) struct Imports {
    pub funcs: Vec<Rc<HostFunc>>,
    pub memories: Vec<MemoryState>,
    pub tables: Vec<TableState>,
    pub globals: Vec<Val>,
    pub tags: Vec<u64>,
    /// Identidade fresca p/ cada tag definida.
    pub defined_tag_identities: Vec<u64>,
}

impl Instance {
    pub(crate) fn instantiate(
        module: Arc<Module>,
        imports: Imports,
        limits: &Limits,
        host: &mut dyn Host,
    ) -> IResult<Instance> {
        let mut imported_funcs: Vec<Option<Rc<HostFunc>>> = vec![None; module.func_types.len()];
        for (index, func) in imports.funcs.into_iter().enumerate() {
            if index < imported_funcs.len() {
                imported_funcs[index] = Some(func);
            }
        }
        let mut instance = Instance {
            memories: imports.memories,
            tables: imports.tables,
            globals: imports.globals,
            tags: imports.tags,
            imported_funcs,
            elem_segments: Vec::new(),
            data_segments: Vec::new(),
            gc_allocated: 0,
            extern_boxes: HashMap::new(),
            module: Arc::clone(&module),
        };
        // Memórias definidas.
        for info in module.memories.iter().filter(|m| !m.imported) {
            let bytes = info
                .minimum
                .checked_mul(PAGE_BYTES)
                .filter(|b| *b <= limits.max_memory_bytes as u64)
                .ok_or_else(|| Flow::Trap("memória inicial acima do limite".into()))?;
            if info.shared {
                let maximum = info
                    .maximum
                    .ok_or_else(|| Flow::Trap("memória shared sem maximum".into()))?;
                let handle = SharedMemory::new(
                    info.minimum,
                    maximum,
                    info.memory64,
                    limits.max_memory_bytes,
                )
                .map_err(Flow::Trap)?;
                instance.memories.push(MemoryState::Shared(handle));
            } else {
                instance
                    .memories
                    .push(MemoryState::Local(vec![0; bytes as usize]));
            }
        }
        // Tabelas definidas (init depois dos globais: expr pode
        // ler global importado).
        let defined_tables: Vec<TableInfo> = module
            .tables
            .iter()
            .filter(|t| !t.imported)
            .copied()
            .collect();
        for info in &defined_tables {
            if info.minimum > limits.max_table_elements as u64 {
                return trap("tabela inicial acima do limite");
            }
            instance.tables.push(TableState {
                elems: vec![RefVal::Null; info.minimum as usize],
                maximum: info.maximum,
            });
        }
        // Globais definidos, em ordem (init pode ler anteriores).
        let mut ctx = ExecCtx::new(limits);
        for (index, info) in module.globals.iter().enumerate() {
            if info.imported {
                continue;
            }
            let value = match module.global_inits.get(index).and_then(|e| e.as_ref()) {
                Some(ops) => match eval_const(&mut instance, host, &mut ctx, ops) {
                    Ok(v) => v,
                    Err(e) => {
                        if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                            eprintln!("interp global init {index} ops={ops:?}");
                        }
                        return Err(e);
                    }
                },
                None => Val::default_for(info.ty),
            };
            instance.globals.push(value);
        }
        // Init de tabela (valor único p/ todos os elementos).
        for (index, info) in module.tables.iter().enumerate() {
            if info.imported || !info.has_init {
                continue;
            }
            if let Some(ops) = module.table_inits.get(index).and_then(|e| e.as_ref()) {
                let value = eval_const(&mut instance, host, &mut ctx, ops)?;
                for elem in &mut instance.tables[index].elems {
                    *elem = value.as_ref();
                }
            }
        }
        // Tags definidas.
        instance.tags.extend(imports.defined_tag_identities);
        // Segmentos de elementos: avalia itens, aplica ativos.
        for segment in &module.elem_segments {
            match segment {
                Some(segment) => {
                    let mut items = Vec::with_capacity(segment.items.len());
                    for ops in &segment.items {
                        items.push(eval_const(&mut instance, host, &mut ctx, ops)?.as_ref());
                    }
                    instance.elem_segments.push(Some(items));
                }
                None => instance.elem_segments.push(None),
            }
        }
        for (table, offset_ops, items) in &module.elem_active {
            let offset = eval_const(&mut instance, host, &mut ctx, offset_ops)?.as_i64() as u64;
            let mut values = Vec::with_capacity(items.len());
            for ops in items {
                values.push(eval_const(&mut instance, host, &mut ctx, ops)?.as_ref());
            }
            let table_state = instance
                .tables
                .get_mut(*table as usize)
                .ok_or_else(|| Flow::Trap("tabela ativa desconhecida".into()))?;
            let end = offset
                .checked_add(values.len() as u64)
                .filter(|end| *end <= table_state.elems.len() as u64)
                .ok_or_else(|| Flow::Trap("segmento de elementos fora da tabela".into()))?;
            let _ = end;
            for (i, value) in values.into_iter().enumerate() {
                table_state.elems[offset as usize + i] = value;
            }
        }
        // Segmentos de dados.
        for segment in &module.data_segments {
            instance
                .data_segments
                .push(segment.as_ref().map(|d| Arc::from(d.as_slice())));
        }
        for (mem, offset_ops, data) in &module.data_active {
            let offset = eval_const(&mut instance, host, &mut ctx, offset_ops)?.as_i64() as u64;
            let memory = instance
                .memories
                .get_mut(*mem as usize)
                .ok_or_else(|| Flow::Trap("memória ativa desconhecida".into()))?;
            if offset
                .checked_add(data.len() as u64)
                .is_none_or(|end| end > memory.len_bytes() as u64)
            {
                return trap("segmento de dados fora da memória");
            }
            memory.write(offset as usize, data);
        }
        // Start.
        if let Some(start) = module.start {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!("interp start func {start}");
            }
            call(&mut instance, host, limits, start as usize, &[])?;
        }
        Ok(instance)
    }

    fn alloc_gc(&mut self, bytes: usize, limits: &Limits) -> IResult<()> {
        self.gc_allocated = self
            .gc_allocated
            .checked_add(bytes)
            .filter(|total| *total <= limits.gc_heap_bytes)
            .ok_or_else(|| Flow::Trap("heap GC acima do cap (OOM)".into()))?;
        Ok(())
    }
}

struct ExecCtx {
    deadline: Option<Instant>,
    can_block: bool,
    max_recursion_depth: usize,
    max_memory_bytes: usize,
    max_table_elements: usize,
    gc_heap_bytes: usize,
    depth: usize,
    fuel: u64,
}

impl ExecCtx {
    fn new(limits: &Limits) -> Self {
        Self {
            deadline: limits.deadline,
            can_block: limits.can_block,
            max_recursion_depth: limits.max_recursion_depth,
            max_memory_bytes: limits.max_memory_bytes,
            max_table_elements: limits.max_table_elements,
            gc_heap_bytes: limits.gc_heap_bytes,
            depth: 0,
            fuel: 0,
        }
    }
    fn limits(&self) -> Limits {
        Limits {
            max_memory_bytes: self.max_memory_bytes,
            max_table_elements: self.max_table_elements,
            gc_heap_bytes: self.gc_heap_bytes,
            max_recursion_depth: self.max_recursion_depth,
            deadline: self.deadline,
            can_block: self.can_block,
        }
    }
    fn tick(&mut self) -> IResult<()> {
        self.fuel += 1;
        if self.fuel >= 65_536 {
            self.fuel = 0;
            if self.deadline.is_some_and(|d| Instant::now() >= d) {
                return trap("deadline de execução WASM excedido");
            }
        }
        Ok(())
    }
}

/// Chama função da instância (importada ou definida).
pub(crate) fn call(
    instance: &mut Instance,
    host: &mut dyn Host,
    limits: &Limits,
    func_index: usize,
    args: &[Val],
) -> IResult<Vec<Val>> {
    let mut ctx = ExecCtx::new(limits);
    call_inner(instance, host, &mut ctx, func_index, args.to_vec())
}

fn eval_const(
    instance: &mut Instance,
    host: &mut dyn Host,
    ctx: &mut ExecCtx,
    ops: &[Op],
) -> IResult<Val> {
    // Const-expr: executa como corpo sem locals/labels de função;
    // extended-const aritmética e struct/array.new inclusos.
    let mut frame = Frame::new(Vec::new(), 0);
    exec_ops(instance, host, ctx, ops, &mut frame)?;
    Ok(frame.stack.pop().unwrap_or(Val::I32(0)))
}

// ---------------------------------------------------------------------------
// Execução
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Target {
    Jump(usize),
    Loop(usize),
    Return,
}

struct Label {
    branch_arity: usize,
    results: usize,
    base: usize,
    target: Target,
    caught: Option<Rc<ExnObj>>,
}

enum HandlerKind {
    TryTable(Vec<CatchClause>),
    Legacy(Vec<(Option<u32>, usize)>),
    Delegate(usize),
}

struct Handler {
    label: usize,
    kind: HandlerKind,
}

struct Frame {
    locals: Vec<Val>,
    stack: Vec<Val>,
    labels: Vec<Label>,
    handlers: Vec<Handler>,
}

impl Frame {
    fn new(locals: Vec<Val>, results: usize) -> Self {
        Self {
            locals,
            stack: Vec::new(),
            labels: vec![Label {
                branch_arity: results,
                results,
                base: 0,
                target: Target::Return,
                caught: None,
            }],
            handlers: Vec::new(),
        }
    }
    fn pop(&mut self) -> Val {
        self.stack.pop().unwrap_or(Val::I32(0))
    }
    fn pop_n(&mut self, count: usize) -> Vec<Val> {
        let start = self.stack.len().saturating_sub(count);
        self.stack.drain(start..).collect()
    }
    fn truncate_labels(&mut self, keep: usize) {
        self.labels.truncate(keep);
        self.handlers.retain(|h| h.label < keep);
    }
}

enum Outcome {
    Finished,
    FinishedPc(usize),
    Return(Vec<Val>),
    TailCall(TailTarget, Vec<Val>),
}

enum TailTarget {
    Func(usize),
    Ref(RefVal, u32),
}

fn call_inner(
    instance: &mut Instance,
    host: &mut dyn Host,
    ctx: &mut ExecCtx,
    func_index: usize,
    mut args: Vec<Val>,
) -> IResult<Vec<Val>> {
    let mut func_index = func_index;
    loop {
        if let Some(Some(host_func)) = instance.imported_funcs.get(func_index) {
            let host_func = Rc::clone(host_func);
            host.before_js(instance);
            let result = host.call_host(&host_func, &args);
            host.after_js(instance);
            return result;
        }
        if ctx.depth >= ctx.max_recursion_depth {
            return trap("profundidade de recursão WASM acima do limite");
        }
        let module = Arc::clone(&instance.module);
        let body_index = func_index
            .checked_sub(module.num_imported_funcs)
            .ok_or_else(|| Flow::Trap("função desconhecida".into()))?;
        let body = module
            .bodies
            .get(body_index)
            .ok_or_else(|| Flow::Trap("função desconhecida".into()))?;
        let (_, results) = module
            .func_sig(func_index)
            .ok_or_else(|| Flow::Trap("assinatura desconhecida".into()))?
            .clone();
        let mut locals = args;
        locals.extend(body.locals.iter().map(|ty| Val::default_for(*ty)));
        let mut frame = Frame::new(locals, results.len());
        ctx.depth += 1;
        let outcome = exec_ops(instance, host, ctx, &body.ops, &mut frame);
        ctx.depth -= 1;
        match outcome? {
            Outcome::Return(values) => return Ok(values),
            Outcome::Finished | Outcome::FinishedPc(_) => {
                return Ok(frame.pop_n(results.len()));
            }
            Outcome::TailCall(target, tail_args) => {
                args = tail_args;
                match target {
                    TailTarget::Func(index) => func_index = index,
                    TailTarget::Ref(reference, type_index) => {
                        func_index = resolve_ref_target(instance, &reference, type_index)?;
                        if let RefVal::Host(host_func) = &reference {
                            let host_func = Rc::clone(host_func);
                            host.before_js(instance);
                            let result = host.call_host(&host_func, &args);
                            host.after_js(instance);
                            return result;
                        }
                    }
                }
            }
        }
    }
}

/// Confere assinatura e resolve funcref p/ índice (0 = host).
fn resolve_ref_target(instance: &Instance, reference: &RefVal, type_index: u32) -> IResult<usize> {
    let module = &instance.module;
    let expected_canon = module.type_canonical.get(type_index as usize).copied();
    match reference {
        RefVal::Null => trap("call_ref/call_indirect em funcref null"),
        RefVal::Func(index) => {
            let actual = module
                .func_types
                .get(*index as usize)
                .and_then(|ty| module.type_canonical.get(*ty as usize).copied());
            if actual != expected_canon {
                return trap("assinatura incompatível em call_indirect/call_ref");
            }
            Ok(*index as usize)
        }
        RefVal::Host(host_func) => {
            match (host_func.canon_sig, expected_canon) {
                (Some(actual), Some(expected)) if actual != expected => {
                    return trap("assinatura incompatível em call_indirect/call_ref");
                }
                (None, _) => {
                    // JS puro: confere params/results declarados.
                    if let Some((params, results)) = module
                        .func_sigs
                        .get(type_index as usize)
                        .and_then(|s| s.as_ref())
                    {
                        if host_func.params != *params || host_func.results != *results {
                            return trap("assinatura incompatível em call_indirect/call_ref");
                        }
                    }
                }
                _ => {}
            }
            Ok(0)
        }
        _ => trap("call_ref/call_indirect em referência não-função"),
    }
}

fn call_ref(
    instance: &mut Instance,
    host: &mut dyn Host,
    ctx: &mut ExecCtx,
    reference: RefVal,
    type_index: u32,
    args: Vec<Val>,
) -> IResult<Vec<Val>> {
    if let RefVal::Host(host_func) = &reference {
        resolve_ref_target(instance, &reference, type_index)?;
        let host_func = Rc::clone(host_func);
        host.before_js(instance);
        let result = host.call_host(&host_func, &args);
        host.after_js(instance);
        return result;
    }
    let index = resolve_ref_target(instance, &reference, type_index)?;
    call_inner(instance, host, ctx, index, args)
}

/// Branch p/ label por profundidade: devolve pc ou retorno.
fn branch(frame: &mut Frame, depth: u32) -> Outcome {
    let index = frame.labels.len() - 1 - depth as usize;
    branch_to(frame, index, None)
}

fn branch_to(frame: &mut Frame, index: usize, values: Option<Vec<Val>>) -> Outcome {
    let (arity, base, target) = {
        let label = &frame.labels[index];
        (label.branch_arity, label.base, label.target)
    };
    let values = values.unwrap_or_else(|| frame.pop_n(arity));
    match target {
        Target::Return => Outcome::Return(values),
        Target::Loop(head) => {
            frame.stack.truncate(base);
            frame.stack.extend(values);
            frame.truncate_labels(index + 1);
            Outcome::FinishedPc(head)
        }
        Target::Jump(pc) => {
            frame.stack.truncate(base);
            frame.stack.extend(values);
            frame.truncate_labels(index);
            Outcome::FinishedPc(pc)
        }
    }
}

/// Despacha exceção p/ handler da frame; `Some(pc)` se capturou.
fn dispatch_throw(instance: &Instance, frame: &mut Frame, exn: Rc<ExnObj>) -> Option<usize> {
    while let Some(handler) = frame.handlers.pop() {
        match handler.kind {
            HandlerKind::Delegate(skip_to) => {
                frame.handlers.retain(|h| h.label <= skip_to);
                continue;
            }
            HandlerKind::TryTable(catches) => {
                for clause in &catches {
                    let (label, with_ref, tag) = match clause {
                        CatchClause::One { tag, label } => (*label, false, Some(*tag)),
                        CatchClause::OneRef { tag, label } => (*label, true, Some(*tag)),
                        CatchClause::All { label } => (*label, false, None),
                        CatchClause::AllRef { label } => (*label, true, None),
                    };
                    let matches = match tag {
                        Some(tag) => {
                            exn.foreign_token.is_none()
                                && instance.tags.get(tag as usize).copied()
                                    == Some(exn.tag_identity)
                        }
                        None => true,
                    };
                    if matches {
                        // Profundidade do catch conta a partir do
                        // bloco que envolve o try_table (0 = ele),
                        // mesma semântica do JIT.
                        let target = handler.label.checked_sub(1 + label as usize)?;
                        let mut values = exn.payload.clone();
                        if with_ref {
                            values.push(Val::Ref(RefVal::Exn(Rc::clone(&exn))));
                        }
                        return match branch_to(frame, target, Some(values)) {
                            Outcome::FinishedPc(pc) => Some(pc),
                            _ => None,
                        };
                    }
                }
            }
            HandlerKind::Legacy(catches) => {
                for (tag, catch_pc) in &catches {
                    let matches = match tag {
                        Some(tag) => {
                            exn.foreign_token.is_none()
                                && instance.tags.get(*tag as usize).copied()
                                    == Some(exn.tag_identity)
                        }
                        None => true,
                    };
                    if matches {
                        let base = frame.labels[handler.label].base;
                        frame.truncate_labels(handler.label + 1);
                        frame.stack.truncate(base);
                        if tag.is_some() {
                            frame.stack.extend(exn.payload.iter().cloned());
                        }
                        frame.labels[handler.label].caught = Some(exn);
                        return Some(catch_pc + 1);
                    }
                }
            }
        }
    }
    None
}

fn exec_ops(
    instance: &mut Instance,
    host: &mut dyn Host,
    ctx: &mut ExecCtx,
    ops: &[Op],
    frame: &mut Frame,
) -> IResult<Outcome> {
    let mut pc = 0usize;
    while pc < ops.len() {
        ctx.tick()?;
        let op = &ops[pc];
        pc += 1;
        // Exceção propagando de call/host: despacha ou relança.
        macro_rules! flow {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(Flow::Throw(exn)) => match dispatch_throw(instance, frame, exn.clone()) {
                        Some(next) => {
                            pc = next;
                            continue;
                        }
                        None => return Err(Flow::Throw(exn)),
                    },
                    Err(other) => return Err(other),
                }
            };
        }
        match op {
            Op::Unreachable => return trap("unreachable executado"),
            Op::Nop | Op::Fence => {}
            Op::Block {
                params,
                results,
                end,
            } => {
                let base = frame.stack.len() - params;
                frame.labels.push(Label {
                    branch_arity: *results,
                    results: *results,
                    base,
                    target: Target::Jump(end + 1),
                    caught: None,
                });
            }
            Op::Loop {
                params,
                results,
                end,
            } => {
                let base = frame.stack.len() - params;
                frame.labels.push(Label {
                    branch_arity: *params,
                    results: *results,
                    base,
                    target: Target::Loop(pc),
                    caught: None,
                });
                let _ = end;
            }
            Op::If {
                params,
                results,
                else_pc,
                end,
            } => {
                let cond = frame.pop().as_i32();
                let base = frame.stack.len() - params;
                frame.labels.push(Label {
                    branch_arity: *results,
                    results: *results,
                    base,
                    target: Target::Jump(end + 1),
                    caught: None,
                });
                if cond == 0 {
                    if else_pc != end {
                        pc = else_pc + 1;
                    } else {
                        frame.labels.pop();
                        pc = end + 1;
                    }
                }
            }
            Op::Else { end } | Op::Catch { end, .. } | Op::CatchAll { end } => {
                pc = *end;
            }
            Op::End => {
                if frame.labels.len() <= 1 {
                    let arity = frame.labels[0].results;
                    return Ok(Outcome::Return(frame.pop_n(arity)));
                }
                let label = frame.labels.pop().expect("label");
                frame.handlers.retain(|h| h.label < frame.labels.len());
                let values = frame.pop_n(label.results);
                frame.stack.truncate(label.base);
                frame.stack.extend(values);
            }
            Op::Try {
                params,
                results,
                end,
                catches,
                delegate,
            } => {
                let base = frame.stack.len() - params;
                frame.labels.push(Label {
                    branch_arity: *results,
                    results: *results,
                    base,
                    target: Target::Jump(end + 1),
                    caught: None,
                });
                let label_index = frame.labels.len() - 1;
                frame.handlers.push(Handler {
                    label: label_index,
                    kind: match delegate {
                        Some(depth) => {
                            HandlerKind::Delegate(label_index.saturating_sub(*depth as usize + 1))
                        }
                        None => HandlerKind::Legacy(catches.clone()),
                    },
                });
            }
            Op::TryTable {
                params,
                results,
                end,
                catches,
            } => {
                let base = frame.stack.len() - params;
                frame.labels.push(Label {
                    branch_arity: *results,
                    results: *results,
                    base,
                    target: Target::Jump(end + 1),
                    caught: None,
                });
                frame.handlers.push(Handler {
                    label: frame.labels.len() - 1,
                    kind: HandlerKind::TryTable(catches.clone()),
                });
            }
            Op::Delegate { depth } => {
                // Fim do try: handler vira delegação enquanto o
                // corpo roda; aqui só sai do bloco.
                let label_index = frame.labels.len() - 1;
                let _ = depth;
                let label = frame.labels.pop().expect("try label");
                frame.handlers.retain(|h| h.label < label_index);
                let values = frame.pop_n(label.results);
                frame.stack.truncate(label.base);
                frame.stack.extend(values);
            }
            Op::Rethrow { depth } => {
                let index = frame.labels.len() - 1 - *depth as usize;
                let exn = frame.labels[index]
                    .caught
                    .clone()
                    .ok_or_else(|| Flow::Trap("rethrow sem exceção capturada".into()))?;
                // Relança p/ fora do handler daquele try.
                frame.handlers.retain(|h| h.label < index);
                match dispatch_throw(instance, frame, exn.clone()) {
                    Some(next) => pc = next,
                    None => return Err(Flow::Throw(exn)),
                }
            }
            Op::Throw { tag } => {
                let identity = instance
                    .tags
                    .get(*tag as usize)
                    .copied()
                    .ok_or_else(|| Flow::Trap("tag desconhecida".into()))?;
                let payload_len = instance
                    .module
                    .tags
                    .get(*tag as usize)
                    .and_then(|info| {
                        instance
                            .module
                            .func_sigs
                            .get(info.type_index as usize)
                            .and_then(|s| s.as_ref())
                            .map(|s| s.0.len())
                    })
                    .unwrap_or(0);
                let payload = frame.pop_n(payload_len);
                let exn = Rc::new(ExnObj {
                    tag_identity: identity,
                    payload,
                    foreign_token: None,
                });
                match dispatch_throw(instance, frame, exn.clone()) {
                    Some(next) => pc = next,
                    None => return Err(Flow::Throw(exn)),
                }
            }
            Op::ThrowRef => {
                let exn = match frame.pop().as_ref() {
                    RefVal::Exn(exn) => exn,
                    RefVal::Null => return trap("throw_ref em exnref null"),
                    _ => return trap("throw_ref em referência não-exceção"),
                };
                match dispatch_throw(instance, frame, exn.clone()) {
                    Some(next) => pc = next,
                    None => return Err(Flow::Throw(exn)),
                }
            }
            Op::Br(depth) => match branch(frame, *depth) {
                Outcome::FinishedPc(next) => pc = next,
                outcome => return Ok(outcome),
            },
            Op::BrIf(depth) => {
                if frame.pop().as_i32() != 0 {
                    match branch(frame, *depth) {
                        Outcome::FinishedPc(next) => pc = next,
                        outcome => return Ok(outcome),
                    }
                }
            }
            Op::BrTable(targets, default) => {
                let index = frame.pop().as_i32() as u32 as usize;
                let depth = targets.get(index).copied().unwrap_or(*default);
                match branch(frame, depth) {
                    Outcome::FinishedPc(next) => pc = next,
                    outcome => return Ok(outcome),
                }
            }
            Op::Return => {
                let arity = frame.labels[0].results;
                return Ok(Outcome::Return(frame.pop_n(arity)));
            }
            Op::Call(index) => {
                let params = instance
                    .module
                    .func_sig(*index as usize)
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                let results = flow!(call_inner(instance, host, ctx, *index as usize, args));
                frame.stack.extend(results);
            }
            Op::CallIndirect { type_index, table } => {
                let index = frame.pop().as_i64() as u64;
                let reference = table_get(instance, *table, index)?;
                let params = instance
                    .module
                    .func_sigs
                    .get(*type_index as usize)
                    .and_then(|s| s.as_ref())
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                let results = flow!(call_ref(instance, host, ctx, reference, *type_index, args));
                frame.stack.extend(results);
            }
            Op::CallRef(type_index) => {
                let reference = frame.pop().as_ref();
                let params = instance
                    .module
                    .func_sigs
                    .get(*type_index as usize)
                    .and_then(|s| s.as_ref())
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                let results = flow!(call_ref(instance, host, ctx, reference, *type_index, args));
                frame.stack.extend(results);
            }
            Op::ReturnCall(index) => {
                let params = instance
                    .module
                    .func_sig(*index as usize)
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                // Handler ativo captura exceção do tail call
                // (igual JIT: vira call normal + checagem).
                if frame.handlers.is_empty() {
                    return Ok(Outcome::TailCall(TailTarget::Func(*index as usize), args));
                }
                let results = flow!(call_inner(instance, host, ctx, *index as usize, args));
                return Ok(Outcome::Return(results));
            }
            Op::ReturnCallIndirect { type_index, table } => {
                let index = frame.pop().as_i64() as u64;
                let reference = table_get(instance, *table, index)?;
                let params = instance
                    .module
                    .func_sigs
                    .get(*type_index as usize)
                    .and_then(|s| s.as_ref())
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                if frame.handlers.is_empty() {
                    return Ok(Outcome::TailCall(
                        TailTarget::Ref(reference, *type_index),
                        args,
                    ));
                }
                let results = flow!(call_ref(instance, host, ctx, reference, *type_index, args));
                return Ok(Outcome::Return(results));
            }
            Op::ReturnCallRef(type_index) => {
                let reference = frame.pop().as_ref();
                let params = instance
                    .module
                    .func_sigs
                    .get(*type_index as usize)
                    .and_then(|s| s.as_ref())
                    .map(|s| s.0.len())
                    .unwrap_or(0);
                let args = frame.pop_n(params);
                if frame.handlers.is_empty() {
                    return Ok(Outcome::TailCall(
                        TailTarget::Ref(reference, *type_index),
                        args,
                    ));
                }
                let results = flow!(call_ref(instance, host, ctx, reference, *type_index, args));
                return Ok(Outcome::Return(results));
            }
            Op::Drop => {
                frame.pop();
            }
            Op::Select => {
                let cond = frame.pop().as_i32();
                let val2 = frame.pop();
                let val1 = frame.pop();
                frame.stack.push(if cond != 0 { val1 } else { val2 });
            }
            Op::LocalGet(index) => {
                let value = frame
                    .locals
                    .get(*index as usize)
                    .cloned()
                    .unwrap_or(Val::I32(0));
                frame.stack.push(value);
            }
            Op::LocalSet(index) => {
                let value = frame.pop();
                if let Some(local) = frame.locals.get_mut(*index as usize) {
                    *local = value;
                }
            }
            Op::LocalTee(index) => {
                let value = frame.stack.last().cloned().unwrap_or(Val::I32(0));
                if let Some(local) = frame.locals.get_mut(*index as usize) {
                    *local = value;
                }
            }
            Op::GlobalGet(index) => {
                let value = instance
                    .globals
                    .get(*index as usize)
                    .cloned()
                    .unwrap_or(Val::I32(0));
                frame.stack.push(value);
            }
            Op::GlobalSet(index) => {
                let value = frame.pop();
                if let Some(global) = instance.globals.get_mut(*index as usize) {
                    *global = value;
                }
            }
            Op::TableGet(table) => {
                let index = frame.pop().as_i64() as u64;
                let reference = table_get(instance, *table, index)?;
                frame.stack.push(Val::Ref(reference));
            }
            Op::TableSet(table) => {
                let value = frame.pop().as_ref();
                let index = frame.pop().as_i64() as u64;
                let state = instance
                    .tables
                    .get_mut(*table as usize)
                    .ok_or_else(|| Flow::Trap("tabela desconhecida".into()))?;
                let slot = state
                    .elems
                    .get_mut(index as usize)
                    .ok_or_else(|| Flow::Trap("table.set fora dos limites".into()))?;
                *slot = value;
            }
            Op::TableSize(table) => {
                let info = instance.module.tables[*table as usize];
                let len = instance.tables[*table as usize].elems.len() as u64;
                frame.stack.push(index_val(info.table64, len));
            }
            Op::TableGrow(table) => {
                let info = instance.module.tables[*table as usize];
                let delta = frame.pop().as_i64() as u64;
                let init = frame.pop().as_ref();
                let state = &mut instance.tables[*table as usize];
                let old = state.elems.len() as u64;
                let new_len = old.checked_add(delta);
                let maximum = state.maximum.or(info.maximum);
                let ok = new_len.is_some_and(|len| {
                    len <= ctx.max_table_elements as u64
                        && maximum.is_none_or(|max| len <= max)
                        && (info.table64 || len <= u64::from(u32::MAX))
                });
                if ok {
                    state.elems.resize(new_len.expect("checked") as usize, init);
                    frame.stack.push(index_val(info.table64, old));
                } else {
                    frame.stack.push(index_val(info.table64, u64::MAX));
                }
            }
            Op::TableFill(table) => {
                let len = frame.pop().as_i64() as u64;
                let value = frame.pop().as_ref();
                let dest = frame.pop().as_i64() as u64;
                let state = &mut instance.tables[*table as usize];
                check_range(dest, len, state.elems.len() as u64, "table.fill")?;
                for i in 0..len {
                    state.elems[(dest + i) as usize] = value.clone();
                }
            }
            Op::TableCopy { dst, src } => {
                let len = frame.pop().as_i64() as u64;
                let src_index = frame.pop().as_i64() as u64;
                let dst_index = frame.pop().as_i64() as u64;
                check_range(
                    src_index,
                    len,
                    instance.tables[*src as usize].elems.len() as u64,
                    "table.copy src",
                )?;
                check_range(
                    dst_index,
                    len,
                    instance.tables[*dst as usize].elems.len() as u64,
                    "table.copy dst",
                )?;
                let values: Vec<RefVal> = instance.tables[*src as usize].elems
                    [src_index as usize..(src_index + len) as usize]
                    .to_vec();
                for (i, value) in values.into_iter().enumerate() {
                    instance.tables[*dst as usize].elems[dst_index as usize + i] = value;
                }
            }
            Op::TableInit { elem, table } => {
                let len = frame.pop().as_i64() as u64;
                let src_index = frame.pop().as_i64() as u64;
                let dst_index = frame.pop().as_i64() as u64;
                let segment = instance
                    .elem_segments
                    .get(*elem as usize)
                    .and_then(|s| s.as_ref())
                    .cloned()
                    .unwrap_or_default();
                check_range(src_index, len, segment.len() as u64, "table.init src")?;
                check_range(
                    dst_index,
                    len,
                    instance.tables[*table as usize].elems.len() as u64,
                    "table.init dst",
                )?;
                for i in 0..len {
                    instance.tables[*table as usize].elems[(dst_index + i) as usize] =
                        segment[(src_index + i) as usize].clone();
                }
            }
            Op::ElemDrop(elem) => {
                if let Some(segment) = instance.elem_segments.get_mut(*elem as usize) {
                    *segment = None;
                }
            }
            Op::Load {
                mem,
                offset,
                size,
                signed,
                is64,
                float,
            } => {
                let addr = effective_addr(frame, *offset)?;
                let memory = &instance.memories[*mem as usize];
                check_range(addr, u64::from(*size), memory.len_bytes() as u64, "load")?;
                let mut buf = [0u8; 8];
                memory.read(addr as usize, &mut buf[..*size as usize]);
                let raw = u64::from_le_bytes(buf);
                frame
                    .stack
                    .push(load_value(raw, *size, *signed, *is64, *float));
            }
            Op::Store {
                mem,
                offset,
                size,
                is64,
                float,
            } => {
                let value = frame.pop();
                let addr = effective_addr(frame, *offset)?;
                let raw = store_raw(&value, *is64, *float);
                let memory = &mut instance.memories[*mem as usize];
                check_range(addr, u64::from(*size), memory.len_bytes() as u64, "store")?;
                memory.write(addr as usize, &raw.to_le_bytes()[..*size as usize]);
            }
            Op::MemorySize(mem) => {
                let info = instance.module.memories[*mem as usize];
                let pages = instance.memories[*mem as usize].len_bytes() as u64 / PAGE_BYTES;
                frame.stack.push(index_val(info.memory64, pages));
            }
            Op::MemoryGrow(mem) => {
                let info = instance.module.memories[*mem as usize];
                let delta = frame.pop().as_i64() as u64;
                let old_pages = instance.memories[*mem as usize].len_bytes() as u64 / PAGE_BYTES;
                let grown = memory_grow(instance, ctx, *mem as usize, delta);
                frame.stack.push(index_val(
                    info.memory64,
                    if grown { old_pages } else { u64::MAX },
                ));
            }
            Op::MemoryFill(mem) => {
                let len = frame.pop().as_i64() as u64;
                let byte = frame.pop().as_i32() as u8;
                let dest = frame.pop().as_i64() as u64;
                let memory = &mut instance.memories[*mem as usize];
                check_range(dest, len, memory.len_bytes() as u64, "memory.fill")?;
                // SAFETY: faixa conferida; shared pode correr com
                // outra thread (semântica de memória shared).
                unsafe {
                    std::ptr::write_bytes(memory.base_ptr().add(dest as usize), byte, len as usize);
                }
            }
            Op::MemoryCopy { dst, src } => {
                let len = frame.pop().as_i64() as u64;
                let src_addr = frame.pop().as_i64() as u64;
                let dst_addr = frame.pop().as_i64() as u64;
                check_range(
                    src_addr,
                    len,
                    instance.memories[*src as usize].len_bytes() as u64,
                    "memory.copy src",
                )?;
                check_range(
                    dst_addr,
                    len,
                    instance.memories[*dst as usize].len_bytes() as u64,
                    "memory.copy dst",
                )?;
                let mut buf = vec![0u8; len as usize];
                instance.memories[*src as usize].read(src_addr as usize, &mut buf);
                instance.memories[*dst as usize].write(dst_addr as usize, &buf);
            }
            Op::MemoryInit { data, mem } => {
                let len = frame.pop().as_i64() as u64;
                let src_index = frame.pop().as_i64() as u64;
                let dst_addr = frame.pop().as_i64() as u64;
                let segment = instance
                    .data_segments
                    .get(*data as usize)
                    .and_then(|s| s.clone())
                    .unwrap_or_else(|| Arc::from(&[][..]));
                check_range(src_index, len, segment.len() as u64, "memory.init src")?;
                check_range(
                    dst_addr,
                    len,
                    instance.memories[*mem as usize].len_bytes() as u64,
                    "memory.init dst",
                )?;
                let bytes = segment[src_index as usize..(src_index + len) as usize].to_vec();
                instance.memories[*mem as usize].write(dst_addr as usize, &bytes);
            }
            Op::DataDrop(data) => {
                if let Some(segment) = instance.data_segments.get_mut(*data as usize) {
                    *segment = None;
                }
            }
            Op::AtomicLoad {
                mem,
                offset,
                size,
                is64,
            } => {
                let addr = effective_addr(frame, *offset)?;
                let raw = atomic_read(instance, *mem as usize, addr, *size)?;
                frame.stack.push(if *is64 {
                    Val::I64(raw as i64)
                } else {
                    Val::I32(raw as i32)
                });
            }
            Op::AtomicStore {
                mem,
                offset,
                size,
                is64,
            } => {
                let value = frame.pop();
                let addr = effective_addr(frame, *offset)?;
                let raw = if *is64 {
                    value.as_i64() as u64
                } else {
                    u64::from(value.as_i32() as u32)
                };
                atomic_write(instance, *mem as usize, addr, *size, raw)?;
            }
            Op::AtomicRmw {
                mem,
                offset,
                size,
                is64,
                op: rmw,
            } => {
                let (expected, operand) = if *rmw == RmwOp::Cmpxchg {
                    let replacement = frame.pop();
                    let expected = frame.pop();
                    (Some(expected), replacement)
                } else {
                    (None, frame.pop())
                };
                let addr = effective_addr(frame, *offset)?;
                let mask = size_mask(*size);
                let operand_raw = (if *is64 {
                    operand.as_i64() as u64
                } else {
                    u64::from(operand.as_i32() as u32)
                }) & mask;
                let expected_raw = expected.map(|e| {
                    (if *is64 {
                        e.as_i64() as u64
                    } else {
                        u64::from(e.as_i32() as u32)
                    }) & mask
                });
                let old = atomic_rmw_exec(
                    instance,
                    *mem as usize,
                    addr,
                    *size,
                    *rmw,
                    operand_raw,
                    expected_raw,
                )?;
                frame.stack.push(if *is64 {
                    Val::I64(old as i64)
                } else {
                    Val::I32(old as i32)
                });
            }
            Op::Wait { mem, offset, is64 } => {
                let timeout = frame.pop().as_i64();
                let expected = frame.pop();
                let addr = effective_addr(frame, *offset)?;
                let result = atomic_wait(
                    instance,
                    ctx,
                    *mem as usize,
                    addr,
                    *is64,
                    &expected,
                    timeout,
                )?;
                frame.stack.push(Val::I32(result));
            }
            Op::Notify { mem, offset } => {
                let count = frame.pop().as_i32() as u32;
                let addr = effective_addr(frame, *offset)?;
                let woken = atomic_notify(instance, *mem as usize, addr, count)?;
                frame.stack.push(Val::I32(woken as i32));
            }
            Op::I32Const(value) => frame.stack.push(Val::I32(*value)),
            Op::I64Const(value) => frame.stack.push(Val::I64(*value)),
            Op::F32Const(value) => frame.stack.push(Val::F32(*value)),
            Op::F64Const(value) => frame.stack.push(Val::F64(*value)),
            Op::Num(num) => exec_num(frame, *num)?,
            Op::RefNull(_) => frame.stack.push(Val::Ref(RefVal::Null)),
            Op::RefIsNull => {
                let value = frame.pop();
                frame.stack.push(Val::I32(i32::from(value.is_null_ref())));
            }
            Op::RefFunc(index) => {
                let reference = match instance.imported_funcs.get(*index as usize) {
                    Some(Some(host_func)) => RefVal::Host(Rc::clone(host_func)),
                    _ => RefVal::Func(*index),
                };
                frame.stack.push(Val::Ref(reference));
            }
            Op::RefAsNonNull => {
                let value = frame.pop();
                if value.is_null_ref() {
                    return trap("ref.as_non_null em null");
                }
                frame.stack.push(value);
            }
            Op::BrOnNull(depth) => {
                let value = frame.pop();
                if value.is_null_ref() {
                    match branch(frame, *depth) {
                        Outcome::FinishedPc(next) => pc = next,
                        outcome => return Ok(outcome),
                    }
                } else {
                    frame.stack.push(value);
                }
            }
            Op::BrOnNonNull(depth) => {
                let value = frame.pop();
                if !value.is_null_ref() {
                    frame.stack.push(value);
                    match branch(frame, *depth) {
                        Outcome::FinishedPc(next) => pc = next,
                        outcome => return Ok(outcome),
                    }
                }
            }
            Op::BrOnCast { depth, to, .. } => {
                let value = frame
                    .stack
                    .last()
                    .cloned()
                    .unwrap_or(Val::Ref(RefVal::Null));
                if cast_matches(Some(&instance.module), &value.as_ref(), *to) {
                    match branch(frame, *depth) {
                        Outcome::FinishedPc(next) => pc = next,
                        outcome => return Ok(outcome),
                    }
                }
            }
            Op::BrOnCastFail { depth, to, .. } => {
                let value = frame
                    .stack
                    .last()
                    .cloned()
                    .unwrap_or(Val::Ref(RefVal::Null));
                if !cast_matches(Some(&instance.module), &value.as_ref(), *to) {
                    match branch(frame, *depth) {
                        Outcome::FinishedPc(next) => pc = next,
                        outcome => return Ok(outcome),
                    }
                }
            }
            Op::RefCast(target) => {
                let value = frame.pop();
                if !cast_matches(Some(&instance.module), &value.as_ref(), *target) {
                    return trap("ref.cast falhou");
                }
                frame.stack.push(value);
            }
            Op::RefTest(target) => {
                let value = frame.pop();
                let ok = cast_matches(Some(&instance.module), &value.as_ref(), *target);
                frame.stack.push(Val::I32(i32::from(ok)));
            }
            Op::RefEq => {
                let b = frame.pop().as_ref();
                let a = frame.pop().as_ref();
                frame.stack.push(Val::I32(i32::from(ref_eq(&a, &b))));
            }
            Op::RefI31 => {
                let value = frame.pop().as_i32();
                frame.stack.push(Val::Ref(RefVal::I31((value << 1) >> 1)));
            }
            Op::I31Get { signed } => {
                let value = match frame.pop().as_ref() {
                    RefVal::I31(value) => value,
                    RefVal::Null => return trap("i31.get em null"),
                    _ => return trap("i31.get em não-i31"),
                };
                frame
                    .stack
                    .push(Val::I32(if *signed { value } else { value & 0x7fff_ffff }));
            }
            Op::AnyConvertExtern => {
                let value = frame.pop();
                let converted = match value.as_ref() {
                    RefVal::Extern(root) => {
                        let limits = ctx.limits();
                        let _ = limits;
                        let obj = instance
                            .extern_boxes
                            .entry(root)
                            .or_insert_with(|| {
                                Rc::new(GcObj {
                                    type_id: wasm_gc::EXTERN_BOX_TYPE,
                                    kind: GcKind::ExternBox(root),
                                })
                            })
                            .clone();
                        Val::Ref(RefVal::Gc(obj))
                    }
                    RefVal::Null => Val::Ref(RefVal::Null),
                    other => Val::Ref(other),
                };
                frame.stack.push(converted);
            }
            Op::ExternConvertAny => {
                let value = frame.pop();
                let converted = match value.as_ref() {
                    RefVal::Gc(obj) => match &obj.kind {
                        GcKind::ExternBox(root) => Val::Ref(RefVal::Extern(*root)),
                        _ => Val::Ref(RefVal::Gc(obj)),
                    },
                    other => Val::Ref(other),
                };
                frame.stack.push(converted);
            }
            // GC struct/array.
            Op::StructNew(ty) => {
                let (type_id, fields) = struct_def(instance, *ty)?;
                let values = frame.pop_n(fields.len());
                let stored: Vec<Val> = values
                    .into_iter()
                    .zip(fields.iter())
                    .map(|(value, field)| pack_field(value, field.storage))
                    .collect();
                instance.alloc_gc(32 + fields.len() * 16, &ctx.limits())?;
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Struct(RefCell::new(stored)),
                }))));
            }
            Op::StructNewDefault(ty) => {
                let (type_id, fields) = struct_def(instance, *ty)?;
                let stored: Vec<Val> = fields.iter().map(|f| storage_default(f.storage)).collect();
                instance.alloc_gc(32 + fields.len() * 16, &ctx.limits())?;
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Struct(RefCell::new(stored)),
                }))));
            }
            Op::StructGet { ty, field, signed } => {
                let obj = gc_obj(frame.pop())?;
                let (_, fields) = struct_def(instance, *ty)?;
                let storage = fields
                    .get(*field as usize)
                    .map(|f| f.storage)
                    .ok_or_else(|| Flow::Trap("campo desconhecido".into()))?;
                let value = match &obj.kind {
                    GcKind::Struct(values) => values
                        .borrow()
                        .get(*field as usize)
                        .cloned()
                        .ok_or_else(|| Flow::Trap("campo fora do objeto".into()))?,
                    _ => return trap("struct.get em não-struct"),
                };
                frame.stack.push(unpack_field(value, storage, *signed));
            }
            Op::StructSet { ty, field } => {
                let value = frame.pop();
                let obj = gc_obj(frame.pop())?;
                let (_, fields) = struct_def(instance, *ty)?;
                let storage = fields
                    .get(*field as usize)
                    .map(|f| f.storage)
                    .ok_or_else(|| Flow::Trap("campo desconhecido".into()))?;
                match &obj.kind {
                    GcKind::Struct(values) => {
                        let mut values = values.borrow_mut();
                        let slot = values
                            .get_mut(*field as usize)
                            .ok_or_else(|| Flow::Trap("campo fora do objeto".into()))?;
                        *slot = pack_field(value, storage);
                    }
                    _ => return trap("struct.set em não-struct"),
                }
            }
            Op::ArrayNew(ty) => {
                let len = frame.pop().as_i32() as u32;
                let init = frame.pop();
                let (type_id, field) = array_def(instance, *ty)?;
                check_array_len(len)?;
                instance.alloc_gc(array_bytes(len, field.storage), &ctx.limits())?;
                let values = vec![pack_field(init, field.storage); len as usize];
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Array(RefCell::new(values)),
                }))));
            }
            Op::ArrayNewDefault(ty) => {
                let len = frame.pop().as_i32() as u32;
                let (type_id, field) = array_def(instance, *ty)?;
                check_array_len(len)?;
                instance.alloc_gc(array_bytes(len, field.storage), &ctx.limits())?;
                let values = vec![storage_default(field.storage); len as usize];
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Array(RefCell::new(values)),
                }))));
            }
            Op::ArrayNewFixed { ty, len } => {
                let (type_id, field) = array_def(instance, *ty)?;
                let values = frame.pop_n(*len as usize);
                instance.alloc_gc(array_bytes(*len, field.storage), &ctx.limits())?;
                let stored: Vec<Val> = values
                    .into_iter()
                    .map(|v| pack_field(v, field.storage))
                    .collect();
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Array(RefCell::new(stored)),
                }))));
            }
            Op::ArrayNewData { ty, data } => {
                let len = frame.pop().as_i32() as u32;
                let offset = frame.pop().as_i32() as u32 as u64;
                let (type_id, field) = array_def(instance, *ty)?;
                check_array_len(len)?;
                let segment = instance
                    .data_segments
                    .get(*data as usize)
                    .and_then(|s| s.clone())
                    .unwrap_or_else(|| Arc::from(&[][..]));
                let elem_size = storage_size(field.storage) as u64;
                check_range(
                    offset,
                    u64::from(len) * elem_size,
                    segment.len() as u64,
                    "array.new_data",
                )?;
                instance.alloc_gc(array_bytes(len, field.storage), &ctx.limits())?;
                let mut values = Vec::with_capacity(len as usize);
                for i in 0..len as u64 {
                    let start = (offset + i * elem_size) as usize;
                    values.push(read_storage(
                        &segment[start..start + elem_size as usize],
                        field.storage,
                    ));
                }
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Array(RefCell::new(values)),
                }))));
            }
            Op::ArrayNewElem { ty, elem } => {
                let len = frame.pop().as_i32() as u32;
                let offset = frame.pop().as_i32() as u32 as u64;
                let (type_id, field) = array_def(instance, *ty)?;
                check_array_len(len)?;
                let segment = instance
                    .elem_segments
                    .get(*elem as usize)
                    .and_then(|s| s.clone())
                    .unwrap_or_default();
                check_range(
                    offset,
                    u64::from(len),
                    segment.len() as u64,
                    "array.new_elem",
                )?;
                instance.alloc_gc(array_bytes(len, field.storage), &ctx.limits())?;
                let values: Vec<Val> = segment[offset as usize..(offset + u64::from(len)) as usize]
                    .iter()
                    .map(|r| pack_field(Val::Ref(r.clone()), field.storage))
                    .collect();
                frame.stack.push(Val::Ref(RefVal::Gc(Rc::new(GcObj {
                    type_id,
                    kind: GcKind::Array(RefCell::new(values)),
                }))));
            }
            Op::ArrayGet { ty, signed } => {
                let index = frame.pop().as_i32() as u32 as usize;
                let obj = gc_obj(frame.pop())?;
                let (_, field) = array_def(instance, *ty)?;
                let value = match &obj.kind {
                    GcKind::Array(values) => values
                        .borrow()
                        .get(index)
                        .cloned()
                        .ok_or_else(|| Flow::Trap("array.get fora dos limites".into()))?,
                    _ => return trap("array.get em não-array"),
                };
                frame
                    .stack
                    .push(unpack_field(value, field.storage, *signed));
            }
            Op::ArraySet(ty) => {
                let value = frame.pop();
                let index = frame.pop().as_i32() as u32 as usize;
                let obj = gc_obj(frame.pop())?;
                let (_, field) = array_def(instance, *ty)?;
                match &obj.kind {
                    GcKind::Array(values) => {
                        let mut values = values.borrow_mut();
                        let slot = values
                            .get_mut(index)
                            .ok_or_else(|| Flow::Trap("array.set fora dos limites".into()))?;
                        *slot = pack_field(value, field.storage);
                    }
                    _ => return trap("array.set em não-array"),
                }
            }
            Op::ArrayLen => {
                let obj = gc_obj(frame.pop())?;
                let len = match &obj.kind {
                    GcKind::Array(values) => values.borrow().len(),
                    _ => return trap("array.len em não-array"),
                };
                frame.stack.push(Val::I32(len as i32));
            }
            Op::ArrayFill(ty) => {
                let len = frame.pop().as_i32() as u32 as u64;
                let value = frame.pop();
                let dest = frame.pop().as_i32() as u32 as u64;
                let obj = gc_obj(frame.pop())?;
                let (_, field) = array_def(instance, *ty)?;
                match &obj.kind {
                    GcKind::Array(values) => {
                        let mut values = values.borrow_mut();
                        check_range(dest, len, values.len() as u64, "array.fill")?;
                        for i in 0..len {
                            values[(dest + i) as usize] = pack_field(value.clone(), field.storage);
                        }
                    }
                    _ => return trap("array.fill em não-array"),
                }
            }
            Op::ArrayCopy { dst: _, src: _ } => {
                let len = frame.pop().as_i32() as u32 as u64;
                let src_index = frame.pop().as_i32() as u32 as u64;
                let src_obj = gc_obj(frame.pop())?;
                let dst_index = frame.pop().as_i32() as u32 as u64;
                let dst_obj = gc_obj(frame.pop())?;
                let values: Vec<Val> = match &src_obj.kind {
                    GcKind::Array(values) => {
                        let values = values.borrow();
                        check_range(src_index, len, values.len() as u64, "array.copy src")?;
                        values[src_index as usize..(src_index + len) as usize].to_vec()
                    }
                    _ => return trap("array.copy src em não-array"),
                };
                match &dst_obj.kind {
                    GcKind::Array(dst_values) => {
                        let mut dst_values = dst_values.borrow_mut();
                        check_range(dst_index, len, dst_values.len() as u64, "array.copy dst")?;
                        for (i, value) in values.into_iter().enumerate() {
                            dst_values[dst_index as usize + i] = value;
                        }
                    }
                    _ => return trap("array.copy dst em não-array"),
                }
            }
            Op::ArrayInitData { ty, data } => {
                let len = frame.pop().as_i32() as u32 as u64;
                let src_offset = frame.pop().as_i32() as u32 as u64;
                let dst_index = frame.pop().as_i32() as u32 as u64;
                let obj = gc_obj(frame.pop())?;
                let (_, field) = array_def(instance, *ty)?;
                let segment = instance
                    .data_segments
                    .get(*data as usize)
                    .and_then(|s| s.clone())
                    .unwrap_or_else(|| Arc::from(&[][..]));
                let elem_size = storage_size(field.storage) as u64;
                check_range(
                    src_offset,
                    len * elem_size,
                    segment.len() as u64,
                    "array.init_data src",
                )?;
                match &obj.kind {
                    GcKind::Array(values) => {
                        let mut values = values.borrow_mut();
                        check_range(dst_index, len, values.len() as u64, "array.init_data dst")?;
                        for i in 0..len {
                            let start = (src_offset + i * elem_size) as usize;
                            values[(dst_index + i) as usize] = read_storage(
                                &segment[start..start + elem_size as usize],
                                field.storage,
                            );
                        }
                    }
                    _ => return trap("array.init_data em não-array"),
                }
            }
            Op::ArrayInitElem { ty, elem } => {
                let len = frame.pop().as_i32() as u32 as u64;
                let src_offset = frame.pop().as_i32() as u32 as u64;
                let dst_index = frame.pop().as_i32() as u32 as u64;
                let obj = gc_obj(frame.pop())?;
                let (_, field) = array_def(instance, *ty)?;
                let segment = instance
                    .elem_segments
                    .get(*elem as usize)
                    .and_then(|s| s.clone())
                    .unwrap_or_default();
                check_range(src_offset, len, segment.len() as u64, "array.init_elem src")?;
                match &obj.kind {
                    GcKind::Array(values) => {
                        let mut values = values.borrow_mut();
                        check_range(dst_index, len, values.len() as u64, "array.init_elem dst")?;
                        for i in 0..len {
                            values[(dst_index + i) as usize] = pack_field(
                                Val::Ref(segment[(src_offset + i) as usize].clone()),
                                field.storage,
                            );
                        }
                    }
                    _ => return trap("array.init_elem em não-array"),
                }
            }
        }
    }
    Ok(Outcome::Finished)
}

// ---------------------------------------------------------------------------
// Helpers de execução
// ---------------------------------------------------------------------------

fn index_val(is64: bool, value: u64) -> Val {
    if is64 {
        Val::I64(value as i64)
    } else {
        Val::I32(value as i32)
    }
}

fn check_range(addr: u64, len: u64, total: u64, what: &str) -> IResult<()> {
    if addr.checked_add(len).is_none_or(|end| end > total) {
        return trap(format!("{what} fora dos limites"));
    }
    Ok(())
}

fn effective_addr(frame: &mut Frame, offset: u64) -> IResult<u64> {
    let base = match frame.pop() {
        Val::I32(v) => u64::from(v as u32),
        Val::I64(v) => v as u64,
        _ => 0,
    };
    base.checked_add(offset)
        .ok_or_else(|| Flow::Trap("endereço fora dos limites".into()))
}

fn load_value(raw: u64, size: u8, signed: bool, is64: bool, float: bool) -> Val {
    if float {
        return if size == 4 {
            Val::F32(f32::from_bits(raw as u32))
        } else {
            Val::F64(f64::from_bits(raw))
        };
    }
    let bits = u32::from(size) * 8;
    let value = if signed && bits < 64 {
        ((raw << (64 - bits)) as i64 >> (64 - bits)) as u64
    } else {
        raw
    };
    if is64 {
        Val::I64(value as i64)
    } else {
        Val::I32(value as i32)
    }
}

fn store_raw(value: &Val, is64: bool, float: bool) -> u64 {
    match (value, float, is64) {
        (Val::F32(v), true, _) => u64::from(v.to_bits()),
        (Val::F64(v), true, _) => v.to_bits(),
        (Val::I64(v), _, _) => *v as u64,
        (Val::I32(v), _, _) => u64::from(*v as u32),
        _ => 0,
    }
}

fn table_get(instance: &Instance, table: u32, index: u64) -> IResult<RefVal> {
    instance
        .tables
        .get(table as usize)
        .and_then(|state| state.elems.get(index as usize))
        .cloned()
        .ok_or_else(|| Flow::Trap("table.get fora dos limites".into()))
}

fn memory_grow(instance: &mut Instance, ctx: &ExecCtx, mem: usize, delta: u64) -> bool {
    let info = instance.module.memories[mem];
    let old_pages = instance.memories[mem].len_bytes() as u64 / PAGE_BYTES;
    let Some(new_pages) = old_pages.checked_add(delta) else {
        return false;
    };
    if info.maximum.is_some_and(|max| new_pages > max) {
        return false;
    }
    let Some(new_bytes) = new_pages.checked_mul(PAGE_BYTES) else {
        return false;
    };
    if new_bytes > ctx.max_memory_bytes as u64 {
        return false;
    }
    match &mut instance.memories[mem] {
        MemoryState::Shared(handle) => handle.grow(delta, ctx.max_memory_bytes).is_some(),
        MemoryState::Local(data) => {
            data.resize(new_bytes as usize, 0);
            true
        }
    }
}

fn size_mask(size: u8) -> u64 {
    match size {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

fn atomic_ptr(instance: &mut Instance, mem: usize, addr: u64, size: u8) -> IResult<*mut u8> {
    if !addr.is_multiple_of(u64::from(size)) {
        return trap("acesso atômico desalinhado");
    }
    let memory = instance
        .memories
        .get_mut(mem)
        .ok_or_else(|| Flow::Trap("memória desconhecida".into()))?;
    check_range(addr, u64::from(size), memory.len_bytes() as u64, "atômico")?;
    // SAFETY: faixa/alinhamento conferidos; base commitada até
    // len (shared) ou Vec vivo (local) durante a operação.
    Ok(unsafe { memory.base_ptr().add(addr as usize) })
}

fn atomic_read(instance: &mut Instance, mem: usize, addr: u64, size: u8) -> IResult<u64> {
    use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
    let ptr = atomic_ptr(instance, mem, addr, size)?;
    // SAFETY: atomic_ptr conferiu alinhamento e faixa.
    Ok(unsafe {
        match size {
            1 => u64::from(AtomicU8::from_ptr(ptr).load(Ordering::SeqCst)),
            2 => u64::from(AtomicU16::from_ptr(ptr.cast()).load(Ordering::SeqCst)),
            4 => u64::from(AtomicU32::from_ptr(ptr.cast()).load(Ordering::SeqCst)),
            _ => AtomicU64::from_ptr(ptr.cast()).load(Ordering::SeqCst),
        }
    })
}

fn atomic_write(
    instance: &mut Instance,
    mem: usize,
    addr: u64,
    size: u8,
    value: u64,
) -> IResult<()> {
    use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
    let ptr = atomic_ptr(instance, mem, addr, size)?;
    // SAFETY: idem atomic_read.
    unsafe {
        match size {
            1 => AtomicU8::from_ptr(ptr).store(value as u8, Ordering::SeqCst),
            2 => AtomicU16::from_ptr(ptr.cast()).store(value as u16, Ordering::SeqCst),
            4 => AtomicU32::from_ptr(ptr.cast()).store(value as u32, Ordering::SeqCst),
            _ => AtomicU64::from_ptr(ptr.cast()).store(value, Ordering::SeqCst),
        }
    }
    Ok(())
}

fn atomic_rmw_exec(
    instance: &mut Instance,
    mem: usize,
    addr: u64,
    size: u8,
    op: RmwOp,
    operand: u64,
    expected: Option<u64>,
) -> IResult<u64> {
    use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
    let ptr = atomic_ptr(instance, mem, addr, size)?;
    macro_rules! rmw {
        ($ty:ty, $cast:ty) => {{
            // SAFETY: atomic_ptr conferiu alinhamento e faixa.
            let atomic = unsafe { <$ty>::from_ptr(ptr.cast()) };
            let operand = operand as $cast;
            let old = match op {
                RmwOp::Add => atomic.fetch_add(operand, Ordering::SeqCst),
                RmwOp::Sub => atomic.fetch_sub(operand, Ordering::SeqCst),
                RmwOp::And => atomic.fetch_and(operand, Ordering::SeqCst),
                RmwOp::Or => atomic.fetch_or(operand, Ordering::SeqCst),
                RmwOp::Xor => atomic.fetch_xor(operand, Ordering::SeqCst),
                RmwOp::Xchg => atomic.swap(operand, Ordering::SeqCst),
                RmwOp::Cmpxchg => {
                    let expected = expected.unwrap_or(0) as $cast;
                    match atomic.compare_exchange(
                        expected,
                        operand,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(old) | Err(old) => old,
                    }
                }
            };
            u64::from(old)
        }};
    }
    Ok(match size {
        1 => rmw!(AtomicU8, u8),
        2 => rmw!(AtomicU16, u16),
        4 => rmw!(AtomicU32, u32),
        _ => {
            // SAFETY: idem.
            let atomic = unsafe { AtomicU64::from_ptr(ptr.cast()) };
            match op {
                RmwOp::Add => atomic.fetch_add(operand, Ordering::SeqCst),
                RmwOp::Sub => atomic.fetch_sub(operand, Ordering::SeqCst),
                RmwOp::And => atomic.fetch_and(operand, Ordering::SeqCst),
                RmwOp::Or => atomic.fetch_or(operand, Ordering::SeqCst),
                RmwOp::Xor => atomic.fetch_xor(operand, Ordering::SeqCst),
                RmwOp::Xchg => atomic.swap(operand, Ordering::SeqCst),
                RmwOp::Cmpxchg => match atomic.compare_exchange(
                    expected.unwrap_or(0),
                    operand,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(old) | Err(old) => old,
                },
            }
        }
    })
}

fn atomic_wait(
    instance: &mut Instance,
    ctx: &ExecCtx,
    mem: usize,
    addr: u64,
    is64: bool,
    expected: &Val,
    timeout_ns: i64,
) -> IResult<i32> {
    let size = if is64 { 8 } else { 4 };
    if !addr.is_multiple_of(size) {
        return trap("memory.atomic.wait desalinhado");
    }
    let memory = instance
        .memories
        .get(mem)
        .ok_or_else(|| Flow::Trap("memória desconhecida".into()))?;
    check_range(addr, size, memory.len_bytes() as u64, "memory.atomic.wait")?;
    let handle = match memory {
        MemoryState::Shared(handle) => Arc::clone(handle),
        MemoryState::Local(_) => {
            // Não-shared: nunca bloqueia (semântica histórica do
            // JIT), inclusive na main thread.
            let current = atomic_read(instance, mem, addr, size as u8)?;
            let expected_raw = if is64 {
                expected.as_i64() as u64
            } else {
                u64::from(expected.as_i32() as u32)
            };
            return Ok(if current != expected_raw { 1 } else { 2 });
        }
    };
    if !ctx.can_block {
        return trap("memory.atomic.wait cannot block on the main thread");
    }
    let requested = if timeout_ns < 0 {
        None
    } else {
        Some(Duration::from_nanos(timeout_ns as u64))
    };
    let (effective, deadline_capped) = match ctx.deadline {
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match requested {
                Some(want) if want <= remaining => (Some(want), false),
                _ => (Some(remaining), true),
            }
        }
        None => (requested, false),
    };
    use boa_engine::object::builtins::SharedWaitResult;
    let result = if is64 {
        handle.wait64(addr, expected.as_i64(), effective)
    } else {
        handle.wait32(addr, expected.as_i32(), effective)
    };
    match result {
        SharedWaitResult::Ok => Ok(0),
        SharedWaitResult::NotEqual => Ok(1),
        SharedWaitResult::TimedOut => {
            if deadline_capped {
                trap("deadline de execução WASM excedido durante wait")
            } else {
                Ok(2)
            }
        }
    }
}

fn atomic_notify(instance: &mut Instance, mem: usize, addr: u64, count: u32) -> IResult<u64> {
    if !addr.is_multiple_of(4) {
        return trap("memory.atomic.notify desalinhado");
    }
    let memory = instance
        .memories
        .get(mem)
        .ok_or_else(|| Flow::Trap("memória desconhecida".into()))?;
    check_range(addr, 4, memory.len_bytes() as u64, "memory.atomic.notify")?;
    Ok(match memory {
        MemoryState::Shared(handle) => handle.notify(addr, u64::from(count)),
        MemoryState::Local(_) => 0,
    })
}

fn ref_eq(a: &RefVal, b: &RefVal) -> bool {
    match (a, b) {
        (RefVal::Null, RefVal::Null) => true,
        (RefVal::I31(x), RefVal::I31(y)) => x == y,
        (RefVal::Gc(x), RefVal::Gc(y)) => Rc::ptr_eq(x, y),
        (RefVal::Extern(x), RefVal::Extern(y)) => x == y,
        _ => false,
    }
}

pub(crate) fn cast_matches(module: Option<&Module>, value: &RefVal, target: StoredVal) -> bool {
    let StoredVal::Ref { nullable, heap } = target else {
        return false;
    };
    match value {
        RefVal::Null => nullable,
        RefVal::I31(_) => matches!(
            heap,
            CanonHeap::Abstract(AbstractHeap::Any | AbstractHeap::Eq | AbstractHeap::I31)
        ),
        RefVal::Gc(obj) => match heap {
            CanonHeap::Abstract(AbstractHeap::Any) => true,
            CanonHeap::Abstract(AbstractHeap::Eq) => true,
            CanonHeap::Abstract(AbstractHeap::Struct) => matches!(obj.kind, GcKind::Struct(_)),
            CanonHeap::Abstract(AbstractHeap::Array) => matches!(obj.kind, GcKind::Array(_)),
            CanonHeap::Concrete(sup) => {
                obj.type_id != wasm_gc::EXTERN_BOX_TYPE && wasm_gc::is_subtype_of(obj.type_id, sup)
            }
            _ => false,
        },
        RefVal::Extern(_) => matches!(heap, CanonHeap::Abstract(AbstractHeap::Extern)),
        RefVal::Func(index) => match heap {
            CanonHeap::Abstract(AbstractHeap::Func) => true,
            CanonHeap::Concrete(sup) => module.is_some_and(|module| {
                module
                    .func_types
                    .get(*index as usize)
                    .and_then(|ty| module.type_canonical.get(*ty as usize).copied())
                    .is_some_and(|canon| wasm_gc::is_subtype_of(canon, sup))
            }),
            _ => false,
        },
        RefVal::Host(host_func) => match heap {
            CanonHeap::Abstract(AbstractHeap::Func) => true,
            CanonHeap::Concrete(sup) => host_func
                .canon_sig
                .is_some_and(|canon| wasm_gc::is_subtype_of(canon, sup)),
            _ => false,
        },
        RefVal::Exn(_) => matches!(heap, CanonHeap::Abstract(AbstractHeap::Exn)),
    }
}

fn gc_obj(value: Val) -> IResult<Rc<GcObj>> {
    match value.as_ref() {
        RefVal::Gc(obj) => Ok(obj),
        RefVal::Null => trap("acesso GC em null"),
        _ => trap("acesso GC em não-objeto"),
    }
}

fn struct_def(instance: &Instance, ty: u32) -> IResult<(u64, Vec<wasm_gc::StoredField>)> {
    let type_id = instance
        .module
        .type_canonical
        .get(ty as usize)
        .copied()
        .ok_or_else(|| Flow::Trap("tipo struct desconhecido".into()))?;
    match wasm_gc::stored_def(type_id).map(|d| d.kind) {
        Some(StoredKind::Struct { fields }) => Ok((type_id, fields)),
        _ => trap("tipo não é struct"),
    }
}

fn array_def(instance: &Instance, ty: u32) -> IResult<(u64, wasm_gc::StoredField)> {
    let type_id = instance
        .module
        .type_canonical
        .get(ty as usize)
        .copied()
        .ok_or_else(|| Flow::Trap("tipo array desconhecido".into()))?;
    match wasm_gc::stored_def(type_id).map(|d| d.kind) {
        Some(StoredKind::Array { field }) => Ok((type_id, field)),
        _ => trap("tipo não é array"),
    }
}

fn storage_size(storage: StoredStorage) -> usize {
    match storage {
        StoredStorage::I8 => 1,
        StoredStorage::I16 => 2,
        StoredStorage::Val(StoredVal::I32) | StoredStorage::Val(StoredVal::F32) => 4,
        StoredStorage::Val(StoredVal::V128) => 16,
        StoredStorage::Val(_) => 8,
    }
}

fn storage_default(storage: StoredStorage) -> Val {
    match storage {
        StoredStorage::I8 | StoredStorage::I16 => Val::I32(0),
        StoredStorage::Val(ty) => Val::default_for(ty),
    }
}

fn pack_field(value: Val, storage: StoredStorage) -> Val {
    match storage {
        StoredStorage::I8 => Val::I32(value.as_i32() & 0xff),
        StoredStorage::I16 => Val::I32(value.as_i32() & 0xffff),
        StoredStorage::Val(_) => value,
    }
}

fn unpack_field(value: Val, storage: StoredStorage, signed: Option<bool>) -> Val {
    match (storage, signed) {
        (StoredStorage::I8, Some(true)) => Val::I32(i32::from(value.as_i32() as i8)),
        (StoredStorage::I16, Some(true)) => Val::I32(i32::from(value.as_i32() as i16)),
        _ => value,
    }
}

fn read_storage(bytes: &[u8], storage: StoredStorage) -> Val {
    let mut buf = [0u8; 16];
    buf[..bytes.len()].copy_from_slice(bytes);
    match storage {
        StoredStorage::I8 => Val::I32(i32::from(buf[0])),
        StoredStorage::I16 => Val::I32(i32::from(u16::from_le_bytes([buf[0], buf[1]]))),
        StoredStorage::Val(StoredVal::I32) => {
            Val::I32(i32::from_le_bytes(buf[..4].try_into().expect("4")))
        }
        StoredStorage::Val(StoredVal::I64) => {
            Val::I64(i64::from_le_bytes(buf[..8].try_into().expect("8")))
        }
        StoredStorage::Val(StoredVal::F32) => {
            Val::F32(f32::from_le_bytes(buf[..4].try_into().expect("4")))
        }
        StoredStorage::Val(StoredVal::F64) => {
            Val::F64(f64::from_le_bytes(buf[..8].try_into().expect("8")))
        }
        StoredStorage::Val(StoredVal::V128) => Val::V128(u128::from_le_bytes(buf)),
        StoredStorage::Val(StoredVal::Ref { .. }) => Val::Ref(RefVal::Null),
    }
}

fn check_array_len(len: u32) -> IResult<()> {
    if len > MAX_ARRAY_LEN {
        return trap("array acima do cap de comprimento");
    }
    Ok(())
}

fn array_bytes(len: u32, storage: StoredStorage) -> usize {
    32usize.saturating_add((len as usize).saturating_mul(storage_size(storage).max(8)))
}

fn exec_num(frame: &mut Frame, op: NumOp) -> IResult<()> {
    use NumOp as N;
    macro_rules! bin_i32 {
        ($f:expr) => {{
            let b = frame.pop().as_i32();
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32($f(a, b)));
        }};
    }
    macro_rules! bin_i64 {
        ($f:expr) => {{
            let b = frame.pop().as_i64();
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64($f(a, b)));
        }};
    }
    macro_rules! cmp_i32 {
        ($f:expr) => {{
            let b = frame.pop().as_i32();
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(i32::from($f(a, b))));
        }};
    }
    macro_rules! cmp_i64 {
        ($f:expr) => {{
            let b = frame.pop().as_i64();
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I32(i32::from($f(a, b))));
        }};
    }
    macro_rules! bin_f32 {
        ($f:expr) => {{
            let b = frame.pop().as_f32();
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32($f(a, b)));
        }};
    }
    macro_rules! bin_f64 {
        ($f:expr) => {{
            let b = frame.pop().as_f64();
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64($f(a, b)));
        }};
    }
    macro_rules! cmp_f32 {
        ($f:expr) => {{
            let b = frame.pop().as_f32();
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(i32::from($f(a, b))));
        }};
    }
    macro_rules! cmp_f64 {
        ($f:expr) => {{
            let b = frame.pop().as_f64();
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I32(i32::from($f(a, b))));
        }};
    }
    match op {
        N::I32Eqz => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(i32::from(a == 0)));
        }
        N::I64Eqz => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I32(i32::from(a == 0)));
        }
        N::I32Eq => cmp_i32!(|a, b| a == b),
        N::I32Ne => cmp_i32!(|a, b| a != b),
        N::I32LtS => cmp_i32!(|a, b| a < b),
        N::I32LtU => cmp_i32!(|a: i32, b: i32| (a as u32) < (b as u32)),
        N::I32GtS => cmp_i32!(|a, b| a > b),
        N::I32GtU => cmp_i32!(|a: i32, b: i32| (a as u32) > (b as u32)),
        N::I32LeS => cmp_i32!(|a, b| a <= b),
        N::I32LeU => cmp_i32!(|a: i32, b: i32| (a as u32) <= (b as u32)),
        N::I32GeS => cmp_i32!(|a, b| a >= b),
        N::I32GeU => cmp_i32!(|a: i32, b: i32| (a as u32) >= (b as u32)),
        N::I64Eq => cmp_i64!(|a, b| a == b),
        N::I64Ne => cmp_i64!(|a, b| a != b),
        N::I64LtS => cmp_i64!(|a, b| a < b),
        N::I64LtU => cmp_i64!(|a: i64, b: i64| (a as u64) < (b as u64)),
        N::I64GtS => cmp_i64!(|a, b| a > b),
        N::I64GtU => cmp_i64!(|a: i64, b: i64| (a as u64) > (b as u64)),
        N::I64LeS => cmp_i64!(|a, b| a <= b),
        N::I64LeU => cmp_i64!(|a: i64, b: i64| (a as u64) <= (b as u64)),
        N::I64GeS => cmp_i64!(|a, b| a >= b),
        N::I64GeU => cmp_i64!(|a: i64, b: i64| (a as u64) >= (b as u64)),
        N::F32Eq => cmp_f32!(|a, b| a == b),
        N::F32Ne => cmp_f32!(|a, b| a != b),
        N::F32Lt => cmp_f32!(|a, b| a < b),
        N::F32Gt => cmp_f32!(|a, b| a > b),
        N::F32Le => cmp_f32!(|a, b| a <= b),
        N::F32Ge => cmp_f32!(|a, b| a >= b),
        N::F64Eq => cmp_f64!(|a, b| a == b),
        N::F64Ne => cmp_f64!(|a, b| a != b),
        N::F64Lt => cmp_f64!(|a, b| a < b),
        N::F64Gt => cmp_f64!(|a, b| a > b),
        N::F64Le => cmp_f64!(|a, b| a <= b),
        N::F64Ge => cmp_f64!(|a, b| a >= b),
        N::I32Clz => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(a.leading_zeros() as i32));
        }
        N::I32Ctz => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(a.trailing_zeros() as i32));
        }
        N::I32Popcnt => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(a.count_ones() as i32));
        }
        N::I64Clz => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a.leading_zeros())));
        }
        N::I64Ctz => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a.trailing_zeros())));
        }
        N::I64Popcnt => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a.count_ones())));
        }
        N::I32Add => bin_i32!(|a: i32, b: i32| a.wrapping_add(b)),
        N::I32Sub => bin_i32!(|a: i32, b: i32| a.wrapping_sub(b)),
        N::I32Mul => bin_i32!(|a: i32, b: i32| a.wrapping_mul(b)),
        N::I32DivS => {
            let b = frame.pop().as_i32();
            let a = frame.pop().as_i32();
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            if a == i32::MIN && b == -1 {
                return trap("overflow em divisão inteira");
            }
            frame.stack.push(Val::I32(a / b));
        }
        N::I32DivU => {
            let b = frame.pop().as_i32() as u32;
            let a = frame.pop().as_i32() as u32;
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame.stack.push(Val::I32((a / b) as i32));
        }
        N::I32RemS => {
            let b = frame.pop().as_i32();
            let a = frame.pop().as_i32();
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame
                .stack
                .push(Val::I32(if a == i32::MIN && b == -1 { 0 } else { a % b }));
        }
        N::I32RemU => {
            let b = frame.pop().as_i32() as u32;
            let a = frame.pop().as_i32() as u32;
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame.stack.push(Val::I32((a % b) as i32));
        }
        N::I32And => bin_i32!(|a, b| a & b),
        N::I32Or => bin_i32!(|a, b| a | b),
        N::I32Xor => bin_i32!(|a, b| a ^ b),
        N::I32Shl => bin_i32!(|a: i32, b: i32| a.wrapping_shl(b as u32)),
        N::I32ShrS => bin_i32!(|a: i32, b: i32| a.wrapping_shr(b as u32)),
        N::I32ShrU => bin_i32!(|a: i32, b: i32| ((a as u32).wrapping_shr(b as u32)) as i32),
        N::I32Rotl => bin_i32!(|a: i32, b: i32| a.rotate_left(b as u32)),
        N::I32Rotr => bin_i32!(|a: i32, b: i32| a.rotate_right(b as u32)),
        N::I64Add => bin_i64!(|a: i64, b: i64| a.wrapping_add(b)),
        N::I64Sub => bin_i64!(|a: i64, b: i64| a.wrapping_sub(b)),
        N::I64Mul => bin_i64!(|a: i64, b: i64| a.wrapping_mul(b)),
        N::I64DivS => {
            let b = frame.pop().as_i64();
            let a = frame.pop().as_i64();
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            if a == i64::MIN && b == -1 {
                return trap("overflow em divisão inteira");
            }
            frame.stack.push(Val::I64(a / b));
        }
        N::I64DivU => {
            let b = frame.pop().as_i64() as u64;
            let a = frame.pop().as_i64() as u64;
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame.stack.push(Val::I64((a / b) as i64));
        }
        N::I64RemS => {
            let b = frame.pop().as_i64();
            let a = frame.pop().as_i64();
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame
                .stack
                .push(Val::I64(if a == i64::MIN && b == -1 { 0 } else { a % b }));
        }
        N::I64RemU => {
            let b = frame.pop().as_i64() as u64;
            let a = frame.pop().as_i64() as u64;
            if b == 0 {
                return trap("divisão inteira por zero");
            }
            frame.stack.push(Val::I64((a % b) as i64));
        }
        N::I64And => bin_i64!(|a, b| a & b),
        N::I64Or => bin_i64!(|a, b| a | b),
        N::I64Xor => bin_i64!(|a, b| a ^ b),
        N::I64Shl => bin_i64!(|a: i64, b: i64| a.wrapping_shl(b as u32)),
        N::I64ShrS => bin_i64!(|a: i64, b: i64| a.wrapping_shr(b as u32)),
        N::I64ShrU => bin_i64!(|a: i64, b: i64| ((a as u64).wrapping_shr(b as u32)) as i64),
        N::I64Rotl => bin_i64!(|a: i64, b: i64| a.rotate_left(b as u32)),
        N::I64Rotr => bin_i64!(|a: i64, b: i64| a.rotate_right(b as u32)),
        N::F32Abs => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.abs()));
        }
        N::F32Neg => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(-a));
        }
        N::F32Ceil => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.ceil()));
        }
        N::F32Floor => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.floor()));
        }
        N::F32Trunc => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.trunc()));
        }
        N::F32Nearest => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.round_ties_even()));
        }
        N::F32Sqrt => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F32(a.sqrt()));
        }
        N::F32Add => bin_f32!(|a, b| a + b),
        N::F32Sub => bin_f32!(|a, b| a - b),
        N::F32Mul => bin_f32!(|a, b| a * b),
        N::F32Div => bin_f32!(|a, b| a / b),
        N::F32Min => bin_f32!(|a: f32, b: f32| fmin32(a, b)),
        N::F32Max => bin_f32!(|a: f32, b: f32| fmax32(a, b)),
        N::F32Copysign => bin_f32!(|a: f32, b: f32| a.copysign(b)),
        N::F64Abs => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.abs()));
        }
        N::F64Neg => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(-a));
        }
        N::F64Ceil => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.ceil()));
        }
        N::F64Floor => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.floor()));
        }
        N::F64Trunc => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.trunc()));
        }
        N::F64Nearest => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.round_ties_even()));
        }
        N::F64Sqrt => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F64(a.sqrt()));
        }
        N::F64Add => bin_f64!(|a, b| a + b),
        N::F64Sub => bin_f64!(|a, b| a - b),
        N::F64Mul => bin_f64!(|a, b| a * b),
        N::F64Div => bin_f64!(|a, b| a / b),
        N::F64Min => bin_f64!(|a: f64, b: f64| fmin64(a, b)),
        N::F64Max => bin_f64!(|a: f64, b: f64| fmax64(a, b)),
        N::F64Copysign => bin_f64!(|a: f64, b: f64| a.copysign(b)),
        N::I32WrapI64 => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I32(a as i32));
        }
        N::I64ExtendI32S => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I64(i64::from(a)));
        }
        N::I64ExtendI32U => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I64(i64::from(a as u32)));
        }
        N::I32TruncF32S => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(trunc_i32(a as f64, true)?));
        }
        N::I32TruncF32U => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(trunc_u32(a as f64)? as i32));
        }
        N::I32TruncF64S => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I32(trunc_i32(a, true)?));
        }
        N::I32TruncF64U => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I32(trunc_u32(a)? as i32));
        }
        N::I64TruncF32S => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I64(trunc_i64(a as f64)?));
        }
        N::I64TruncF32U => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I64(trunc_u64(a as f64)? as i64));
        }
        N::I64TruncF64S => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I64(trunc_i64(a)?));
        }
        N::I64TruncF64U => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I64(trunc_u64(a)? as i64));
        }
        N::F32ConvertI32S => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::F32(a as f32));
        }
        N::F32ConvertI32U => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::F32((a as u32) as f32));
        }
        N::F32ConvertI64S => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::F32(a as f32));
        }
        N::F32ConvertI64U => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::F32((a as u64) as f32));
        }
        N::F32DemoteF64 => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::F32(a as f32));
        }
        N::F64ConvertI32S => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::F64(f64::from(a)));
        }
        N::F64ConvertI32U => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::F64(f64::from(a as u32)));
        }
        N::F64ConvertI64S => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::F64(a as f64));
        }
        N::F64ConvertI64U => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::F64((a as u64) as f64));
        }
        N::F64PromoteF32 => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::F64(f64::from(a)));
        }
        N::I32ReinterpretF32 => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(a.to_bits() as i32));
        }
        N::I64ReinterpretF64 => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I64(a.to_bits() as i64));
        }
        N::F32ReinterpretI32 => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::F32(f32::from_bits(a as u32)));
        }
        N::F64ReinterpretI64 => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::F64(f64::from_bits(a as u64)));
        }
        N::I32Extend8S => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(i32::from(a as i8)));
        }
        N::I32Extend16S => {
            let a = frame.pop().as_i32();
            frame.stack.push(Val::I32(i32::from(a as i16)));
        }
        N::I64Extend8S => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a as i8)));
        }
        N::I64Extend16S => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a as i16)));
        }
        N::I64Extend32S => {
            let a = frame.pop().as_i64();
            frame.stack.push(Val::I64(i64::from(a as i32)));
        }
        N::I32TruncSatF32S => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(sat_i32(a as f64)));
        }
        N::I32TruncSatF32U => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I32(sat_u32(a as f64) as i32));
        }
        N::I32TruncSatF64S => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I32(sat_i32(a)));
        }
        N::I32TruncSatF64U => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I32(sat_u32(a) as i32));
        }
        N::I64TruncSatF32S => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I64(sat_i64(a as f64)));
        }
        N::I64TruncSatF32U => {
            let a = frame.pop().as_f32();
            frame.stack.push(Val::I64(sat_u64(a as f64) as i64));
        }
        N::I64TruncSatF64S => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I64(sat_i64(a)));
        }
        N::I64TruncSatF64U => {
            let a = frame.pop().as_f64();
            frame.stack.push(Val::I64(sat_u64(a) as i64));
        }
    }
    Ok(())
}

fn fmin32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        a.min(b)
    }
}
fn fmax32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == b {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else {
        a.max(b)
    }
}
fn fmin64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        a.min(b)
    }
}
fn fmax64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else {
        a.max(b)
    }
}

fn trunc_i32(a: f64, _signed: bool) -> IResult<i32> {
    if a.is_nan() || a >= 2_147_483_648.0 || a < -2_147_483_649.0 {
        return trap("conversão float->int inválida");
    }
    Ok(a as i32)
}
fn trunc_u32(a: f64) -> IResult<u32> {
    if a.is_nan() || a >= 4_294_967_296.0 || a <= -1.0 {
        return trap("conversão float->int inválida");
    }
    Ok(a as u32)
}
fn trunc_i64(a: f64) -> IResult<i64> {
    if a.is_nan() || a >= 9_223_372_036_854_775_808.0 || a < -9_223_372_036_854_775_808.0 {
        return trap("conversão float->int inválida");
    }
    Ok(a as i64)
}
fn trunc_u64(a: f64) -> IResult<u64> {
    if a.is_nan() || a >= 18_446_744_073_709_551_616.0 || a <= -1.0 {
        return trap("conversão float->int inválida");
    }
    Ok(a as u64)
}
fn sat_i32(a: f64) -> i32 {
    if a.is_nan() {
        0
    } else if a >= 2_147_483_647.0 {
        i32::MAX
    } else if a <= -2_147_483_648.0 {
        i32::MIN
    } else {
        a as i32
    }
}
fn sat_u32(a: f64) -> u32 {
    if a.is_nan() || a <= 0.0 {
        0
    } else if a >= 4_294_967_295.0 {
        u32::MAX
    } else {
        a as u32
    }
}
fn sat_i64(a: f64) -> i64 {
    if a.is_nan() {
        0
    } else if a >= 9_223_372_036_854_775_807.0 {
        i64::MAX
    } else if a <= -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        a as i64
    }
}
fn sat_u64(a: f64) -> u64 {
    if a.is_nan() || a <= 0.0 {
        0
    } else if a >= 18_446_744_073_709_551_615.0 {
        u64::MAX
    } else {
        a as u64
    }
}

//! Tipos mínimos do tradutor WASM->CLIF próprio.
//!
//! Substitui o subconjunto do `wasmtime-types` 25 que o tradutor
//! (portado do `cranelift-wasm` 0.112.3, Apache-2.0 WITH
//! LLVM-exception) usava — o crate antigo fixa
//! `cranelift-entity = 0.112.3`, incompatível com o codegen 0.13x.
//! Só o que o nosso runtime precisa: índices de entidade, tipos de
//! valor/função sem GC, memória/tabela/global/tag e expressões
//! constantes. GC (Fase 1) entra com heap types concretos como
//! índice do módulo; a canonicalização estrutural e o heap arena
//! vivem em `wasm_gc.rs`/`wasm_jit.rs`.

use std::fmt;

use cranelift_entity::entity_impl;

/// Erro de tradução WASM (sempre vira fallback wasmi na integração).
#[derive(Debug)]
pub enum WasmError {
    /// Código WASM inválido (não deveria ocorrer pós-validação).
    InvalidWebAssembly {
        /// Mensagem de validação.
        message: String,
        /// Offset no bytecode.
        offset: usize,
    },
    /// Recurso não suportado pelo JIT.
    Unsupported(String),
    /// Limite de implementação excedido.
    ImplLimitExceeded,
    /// Erro do ambiente.
    User(String),
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WasmError::InvalidWebAssembly { message, offset } => {
                write!(
                    f,
                    "Invalid input WebAssembly code at offset {offset}: {message}"
                )
            }
            WasmError::Unsupported(s) => write!(f, "Unsupported feature: {s}"),
            WasmError::ImplLimitExceeded => write!(f, "Implementation limit exceeded"),
            WasmError::User(s) => write!(f, "User error: {s}"),
        }
    }
}

impl std::error::Error for WasmError {}

impl From<wasmparser::BinaryReaderError> for WasmError {
    fn from(e: wasmparser::BinaryReaderError) -> Self {
        Self::InvalidWebAssembly {
            message: e.message().into(),
            offset: e.offset(),
        }
    }
}

/// Resultado de tradução.
pub type WasmResult<T> = Result<T, WasmError>;

/// `Err(WasmError::Unsupported(format!(...)))`.
#[macro_export]
macro_rules! wasm_unsupported {
    ($($arg:tt)*) => {
        $crate::wasm_translate::types::WasmError::Unsupported(format!($($arg)*))
    };
}

macro_rules! index_type {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
        pub struct $name(u32);
        entity_impl!($name);
    };
}

index_type!(FuncIndex, "Índice de função no módulo.");
index_type!(DefinedFuncIndex, "Índice de função definida no módulo.");
index_type!(TableIndex, "Índice de tabela no módulo.");
index_type!(GlobalIndex, "Índice de global no módulo.");
index_type!(MemoryIndex, "Índice de memória no módulo.");
index_type!(TypeIndex, "Índice de tipo no módulo.");
index_type!(DataIndex, "Índice de segmento de dados.");
index_type!(ElemIndex, "Índice de segmento de elementos.");
index_type!(TagIndex, "Índice de tag (exceção) no módulo.");
index_type!(
    ModuleInternedTypeIndex,
    "Índice internado de tipo (legado; GC fora)."
);
index_type!(
    VMSharedTypeIndex,
    "Índice compartilhado de tipo (legado; GC fora)."
);
index_type!(
    RecGroupRelativeTypeIndex,
    "Índice relativo a rec-group (legado; GC fora)."
);

/// Índice de tipo: módulo, engine ou rec-group (legado do
/// wasmtime-types; sem GC, só `Module` é produzido).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum EngineOrModuleTypeIndex {
    /// Tipo do engine.
    Engine(VMSharedTypeIndex),
    /// Tipo do módulo.
    Module(ModuleInternedTypeIndex),
    /// Tipo relativo a rec-group.
    RecGroup(RecGroupRelativeTypeIndex),
}

/// Tipo de heap abstrato (sem GC: só p/ reconhecer/rejeitar).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WasmHeapType {
    /// `externref`.
    Extern,
    /// `noextern`.
    NoExtern,
    /// `funcref`.
    Func,
    /// `nofunc`.
    NoFunc,
    /// `anyref`.
    Any,
    /// `eqref`.
    Eq,
    /// `i31ref`.
    I31,
    /// `arrayref`.
    Array,
    /// `structref`.
    Struct,
    /// `noneref`.
    None_,
    /// `exnref` (exception-handling).
    Exn,
    /// `noexn`.
    NoExn,
    /// Tipo concreto (índice do módulo) — GC/function-references.
    Concrete(u32),
}

/// Tipo de referência.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct WasmRefType {
    /// Aceita null?
    pub nullable: bool,
    /// Tipo de heap.
    pub heap_type: WasmHeapType,
}

impl WasmRefType {
    /// `externref` nullable.
    pub const EXTERNREF: WasmRefType = WasmRefType {
        nullable: true,
        heap_type: WasmHeapType::Extern,
    };
    /// `funcref` nullable.
    pub const FUNCREF: WasmRefType = WasmRefType {
        nullable: true,
        heap_type: WasmHeapType::Func,
    };
    /// `exnref` nullable.
    pub const EXNREF: WasmRefType = WasmRefType {
        nullable: true,
        heap_type: WasmHeapType::Exn,
    };
}

impl fmt::Display for WasmRefType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.heap_type)
    }
}

/// Tipo de valor WASM.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum WasmValType {
    /// i32.
    I32,
    /// i64.
    I64,
    /// f32.
    F32,
    /// f64.
    F64,
    /// v128.
    V128,
    /// Referência.
    Ref(WasmRefType),
}

impl fmt::Display for WasmValType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WasmValType::I32 => write!(f, "i32"),
            WasmValType::I64 => write!(f, "i64"),
            WasmValType::F32 => write!(f, "f32"),
            WasmValType::F64 => write!(f, "f64"),
            WasmValType::V128 => write!(f, "v128"),
            WasmValType::Ref(rt) => write!(f, "{rt}"),
        }
    }
}

/// Tipo de função WASM (params -> results).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WasmFuncType {
    params: Box<[WasmValType]>,
    returns: Box<[WasmValType]>,
}

impl WasmFuncType {
    /// Novo tipo de função.
    pub fn new(params: Box<[WasmValType]>, returns: Box<[WasmValType]>) -> Self {
        Self { params, returns }
    }
    /// Parâmetros.
    pub fn params(&self) -> &[WasmValType] {
        &self.params
    }
    /// Resultados.
    pub fn returns(&self) -> &[WasmValType] {
        &self.returns
    }
}

/// Memória linear declarada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Memory {
    /// Páginas iniciais.
    pub minimum: u64,
    /// Páginas máximas, se declaradas.
    pub maximum: Option<u64>,
    /// Memória compartilhada (threads).
    pub shared: bool,
    /// Endereçamento de 64 bits (memory64).
    pub memory64: bool,
    /// log2 do tamanho de página (16 = 64 KiB padrão).
    pub page_size_log2: u8,
}

impl From<wasmparser::MemoryType> for Memory {
    fn from(ty: wasmparser::MemoryType) -> Self {
        Memory {
            minimum: ty.initial,
            maximum: ty.maximum,
            shared: ty.shared,
            memory64: ty.memory64,
            page_size_log2: ty.page_size_log2.unwrap_or(16) as u8,
        }
    }
}

/// Tabela declarada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Table {
    /// Tipo dos elementos.
    pub wasm_ty: WasmRefType,
    /// Elementos iniciais.
    pub minimum: u32,
    /// Elementos máximos, se declarados.
    pub maximum: Option<u32>,
}

/// Global declarado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Global {
    /// Tipo do valor.
    pub wasm_ty: WasmValType,
    /// Mutável?
    pub mutability: bool,
}

/// Tag de exceção declarada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tag {
    /// Tipo da função (params da exceção; results vazios).
    pub ty: TypeIndex,
}

/// Operação de expressão constante.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ConstOp {
    /// i32.const.
    I32Const(i32),
    /// i64.const.
    I64Const(i64),
    /// f32.const (bits).
    F32Const(u32),
    /// f64.const (bits).
    F64Const(u64),
    /// v128.const.
    V128Const(u128),
    /// global.get.
    GlobalGet(GlobalIndex),
    /// ref.i31.
    RefI31,
    /// ref.null.
    RefNull,
    /// ref.func.
    RefFunc(FuncIndex),
    /// i32.add (extended-const).
    I32Add,
    /// i32.sub.
    I32Sub,
    /// i32.mul.
    I32Mul,
    /// i64.add.
    I64Add,
    /// i64.sub.
    I64Sub,
    /// i64.mul.
    I64Mul,
    /// struct.new (índice de tipo).
    StructNew(u32),
    /// struct.new_default.
    StructNewDefault(u32),
    /// array.new.
    ArrayNew(u32),
    /// array.new_default.
    ArrayNewDefault(u32),
    /// array.new_fixed (tipo, tamanho).
    ArrayNewFixed(u32, u32),
}

impl ConstOp {
    /// Converte um operador do wasmparser.
    pub fn from_wasmparser(op: wasmparser::Operator<'_>, offset: usize) -> WasmResult<Self> {
        use wasmparser::Operator as O;
        Ok(match op {
            O::I32Const { value } => Self::I32Const(value),
            O::I64Const { value } => Self::I64Const(value),
            O::F32Const { value } => Self::F32Const(value.bits()),
            O::F64Const { value } => Self::F64Const(value.bits()),
            O::V128Const { value } => Self::V128Const(u128::from_le_bytes(*value.bytes())),
            O::RefNull { hty: _ } => Self::RefNull,
            O::RefFunc { function_index } => Self::RefFunc(FuncIndex::from_u32(function_index)),
            O::GlobalGet { global_index } => Self::GlobalGet(GlobalIndex::from_u32(global_index)),
            O::RefI31 => Self::RefI31,
            O::I32Add => Self::I32Add,
            O::I32Sub => Self::I32Sub,
            O::I32Mul => Self::I32Mul,
            O::I64Add => Self::I64Add,
            O::I64Sub => Self::I64Sub,
            O::I64Mul => Self::I64Mul,
            O::StructNew { struct_type_index } => Self::StructNew(struct_type_index),
            O::StructNewDefault { struct_type_index } => Self::StructNewDefault(struct_type_index),
            O::ArrayNew { array_type_index } => Self::ArrayNew(array_type_index),
            O::ArrayNewDefault { array_type_index } => Self::ArrayNewDefault(array_type_index),
            O::ArrayNewFixed {
                array_type_index,
                array_size,
            } => Self::ArrayNewFixed(array_type_index, array_size),
            op => {
                return Err(crate::wasm_unsupported!(
                    "unsupported opcode in const expression at offset {offset:#x}: {op:?}"
                ));
            }
        })
    }
}

/// Expressão constante (init de global/offset).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConstExpr {
    ops: Vec<ConstOp>,
}

impl ConstExpr {
    /// Nova expressão a partir de operações.
    pub fn new(ops: impl IntoIterator<Item = ConstOp>) -> Self {
        let ops: Vec<ConstOp> = ops.into_iter().collect();
        assert!(!ops.is_empty());
        ConstExpr { ops }
    }

    /// Converte do wasmparser; devolve também os `ref.func` que
    /// escapam na expressão.
    pub fn from_wasmparser(expr: wasmparser::ConstExpr<'_>) -> WasmResult<(Self, Vec<FuncIndex>)> {
        let mut iter = expr
            .get_operators_reader()
            .into_iter_with_offsets()
            .peekable();
        let mut ops = Vec::new();
        let mut escaped = Vec::new();
        while let Some(res) = iter.next() {
            let (op, offset) = res?;
            if matches!(op, wasmparser::Operator::End) && iter.peek().is_none() {
                break;
            }
            if let wasmparser::Operator::RefFunc { function_index } = &op {
                escaped.push(FuncIndex::from_u32(*function_index));
            }
            ops.push(ConstOp::from_wasmparser(op, offset)?);
        }
        Ok((Self { ops }, escaped))
    }

    /// Operações da expressão.
    pub fn ops(&self) -> &[ConstOp] {
        &self.ops
    }
}

/// Conversão de tipos do wasmparser p/ os tipos do tradutor.
/// Implementações padrão cobrem tudo que o JIT aceita; o ambiente
/// só precisa resolver tipos concretos (GC, fora do JIT).
pub trait TypeConvert {
    /// Resolve um índice de tipo concreto p/ heap type. Default:
    /// índice do módulo (forma que o leitor de seção produz).
    fn lookup_heap_type(&self, index: wasmparser::UnpackedIndex) -> WasmHeapType {
        match index {
            wasmparser::UnpackedIndex::Module(index) => WasmHeapType::Concrete(index),
            // Rec-group relativo só aparece dentro da definição do
            // próprio grupo (tratado na canonicalização, não aqui);
            // Id é forma validada interna do wasmparser.
            _ => WasmHeapType::None_,
        }
    }

    /// Converte tipo de global.
    fn convert_global_type(&self, ty: &wasmparser::GlobalType) -> Global {
        Global {
            wasm_ty: self.convert_valtype(ty.content_type),
            mutability: ty.mutable,
        }
    }

    /// Converte tipo de tabela (table64 fora do JIT).
    fn convert_table_type(&self, ty: &wasmparser::TableType) -> WasmResult<Table> {
        if ty.table64 {
            return Err(crate::wasm_unsupported!("wasm memory64: 64-bit table type"));
        }
        Ok(Table {
            wasm_ty: self.convert_ref_type(ty.element_type),
            minimum: ty.initial.try_into().unwrap_or(u32::MAX),
            maximum: ty.maximum.map(|i| i.try_into().unwrap_or(u32::MAX)),
        })
    }

    /// Converte tipo de função.
    fn convert_func_type(&self, ty: &wasmparser::FuncType) -> WasmFuncType {
        let params = ty
            .params()
            .iter()
            .map(|t| self.convert_valtype(*t))
            .collect();
        let results = ty
            .results()
            .iter()
            .map(|t| self.convert_valtype(*t))
            .collect();
        WasmFuncType::new(params, results)
    }

    /// Converte tipo de valor.
    fn convert_valtype(&self, ty: wasmparser::ValType) -> WasmValType {
        match ty {
            wasmparser::ValType::I32 => WasmValType::I32,
            wasmparser::ValType::I64 => WasmValType::I64,
            wasmparser::ValType::F32 => WasmValType::F32,
            wasmparser::ValType::F64 => WasmValType::F64,
            wasmparser::ValType::V128 => WasmValType::V128,
            wasmparser::ValType::Ref(t) => WasmValType::Ref(self.convert_ref_type(t)),
        }
    }

    /// Converte tipo de referência.
    fn convert_ref_type(&self, ty: wasmparser::RefType) -> WasmRefType {
        WasmRefType {
            nullable: ty.is_nullable(),
            heap_type: self.convert_heap_type(ty.heap_type()),
        }
    }

    /// Converte heap type.
    fn convert_heap_type(&self, ty: wasmparser::HeapType) -> WasmHeapType {
        match ty {
            wasmparser::HeapType::Concrete(i) => self.lookup_heap_type(i),
            wasmparser::HeapType::Abstract { ty, shared: _ } => match ty {
                wasmparser::AbstractHeapType::Extern => WasmHeapType::Extern,
                wasmparser::AbstractHeapType::NoExtern => WasmHeapType::NoExtern,
                wasmparser::AbstractHeapType::Func => WasmHeapType::Func,
                wasmparser::AbstractHeapType::NoFunc => WasmHeapType::NoFunc,
                wasmparser::AbstractHeapType::Any => WasmHeapType::Any,
                wasmparser::AbstractHeapType::Eq => WasmHeapType::Eq,
                wasmparser::AbstractHeapType::I31 => WasmHeapType::I31,
                wasmparser::AbstractHeapType::Array => WasmHeapType::Array,
                wasmparser::AbstractHeapType::Struct => WasmHeapType::Struct,
                wasmparser::AbstractHeapType::None => WasmHeapType::None_,
                wasmparser::AbstractHeapType::Exn => WasmHeapType::Exn,
                wasmparser::AbstractHeapType::NoExn => WasmHeapType::NoExn,
            },
        }
    }
}

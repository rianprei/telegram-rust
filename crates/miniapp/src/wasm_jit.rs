//! Backend JIT WebAssembly via **Cranelift puro** (frente backend+ABI).
//!
//! Compila WASM -> código nativo com tradutor WASM->CLIF **próprio**
//! (`wasm_translate/`, portado/adaptado do `cranelift-wasm` 0.112.3,
//! Apache-2.0 WITH LLVM-exception, licença mantida no módulo) sobre
//! `cranelift-frontend`/`cranelift-codegen`/`cranelift-entity`
//! **0.139.1** — linha suportada; o `cranelift-wasm` público parou
//! em 0.112.3 (EOL) e o tradutor vivo do Wasmtime é interno e
//! pressupõe o runtime dele. Árvore auditada com `cargo tree`: sem
//! `cc`/`aws-lc`/`ring`/`openssl`/`capstone` novos (o `build.rs` do
//! codegen só gera código Rust via meta/ISLE; `wasmtime-internal-
//! core` entra transitiva do codegen, Rust puro, sem o runtime do
//! wasmtime que compila `helpers.c`). O único FFI é `libc`
//! (bindings do SO: `mmap`/`mprotect`/`sigaction`), mesmo papel de
//! driver de SO já aceito p/ cpal/glow.
//!
//! ## ABI própria (sem runtime do wasmtime)
//!
//! Toda função WASM compilada tem assinatura CLIF
//! `(params..., vmctx) -> results`, `vmctx` = ponteiro p/ o bloco
//! da instância (layout em [`Layout`]: header + slots de
//! memórias/tabelas/globais + tabela de libcalls). Imports JS são
//! stubs gerados por assinatura que empacotam os argumentos num
//! array de slots de 16 bytes e chamam o host via libcall; o host
//! (integração em `wasm.rs`) chama a função JS com o `Context` Boa
//! e devolve status — exceção JS vira trap `User(HOST)` e a
//! integração relê o erro pendente, propagando com identidade.
//!
//! Memória linear: reserva virtual `mmap(PROT_NONE)` até o máximo
//! (teto dos limites) + guard page, commit por `mprotect` no
//! `grow` (base nunca move). Bounds check **explícito** do
//! tradutor (heap dinâmico: base+bound lidos do vmctx a
//! cada acesso, sem `readonly` p/ não cachear base/bound através
//! de `grow`/import) — OOB é trap, nunca segfault; a guard page é
//! defesa em profundidade. Tabelas: elementos de 32 bytes
//! `{code_ptr, callee_vmctx, sig_id, func_index}`; `call_indirect`
//! checa null + assinatura antes de chamar. Globais: slot de 16
//! bytes no vmctx, load/store direto.
//!
//! Traps: o Cranelift emite `ud2` (x86_64) / `udf` (aarch64) com
//! metadados offset->TrapCode. Um handler de sinal
//! (SIGILL/SIGSEGV/SIGBUS/SIGFPE) confere se o PC está numa faixa
//! de código JIT registrada e se há landing pad nesta thread;
//! então `siglongjmp` p/ a entrada da chamada, que devolve
//! [`JitTrap`] — nunca crash. Fora de faixa JIT, encadeia p/ o
//! handler anterior. Stack guard: `enable_probestack` (inline) +
//! contador de profundidade no vmctx (limite configurável, mesmo
//! teto do wasmi) + altstack p/ o handler. Deadline: contador de
//! fuel no header do loop; ao zerar, libcall confere o relógio —
//! loop infinito morre com trap `Interrupt`, igual ao fuel do
//! wasmi. Panic em callback do host é contido com `catch_unwind`
//! na integração e vira trap, nunca mata o app.
//!
//! Cache em disco: código de máquina + relocações + metadados de
//! trap serializados por hash SHA-256 do módulo (+ versão da ABI,
//! arch e features do alvo na chave); arquivo com checksum próprio,
//! escrita atômica (temp+rename, 0600). Qualquer divergência =
//! cache miss e recompila — invalidação segura por construção.
//!
//! ## Caps de tamanho do JIT (defesa em profundidade)
//!
//! Nasceram como mitigação interina dos CVEs CVE-2026-115889/
//! 115893 da linha EOL 0.112.3; com o tradutor próprio sobre a
//! linha suportada 0.139.1 os CVEs saíram da árvore (RUSTSEC
//! removidos do `deny.toml`) e os caps ficaram como teto de
//! recurso/DoS de compilação: antes de qualquer tradução/codegen
//! (e antes de aceitar imagem do cache), uma pré-varredura com
//! `wasmparser` impõe `br_table` ≤ 65.536 casos, orçamento por
//! função de 100 mil unidades, profundidade de blocos, aridade de
//! tipo e contagens de entidades. Acima de qualquer cap o módulo
//! inteiro cai p/ o wasmi, com comportamento JS idêntico. Uma
//! segunda trava pós-tradução confere os tamanhos reais do CLIF
//! antes do codegen. Justificativa por cap nas constantes `MAX_*`
//! (ver docs/CRANELIFT-AUDIT.md §4).
//!
//! ## Elegibilidade (fora disto -> fallback wasmi, sem erro novo)
//!
//! GC WasmGC (Fase 1, 2026-12-26): tipos struct/array/rec-groups
//! canonicalizados estruturalmente entre módulos (`wasm_gc.rs`),
//! heap arena bump por instância com cap (sem coletor nesta fase:
//! vazamento limitado pelo cap, estourar = trap OOM limpo),
//! stack maps **reais** do Cranelift (`declare_*_needs_stack_map`
//! e `user_stack_maps` serializados no cache) como base do
//! coletor futuro. Módulo GC é só-JIT: acima dos caps ou
//! `TG_WASM_JIT=0` é `CompileError` declarado (wasmi sem GC),
//! nunca falso sucesso. stringref fora: não é Wasm 3.0 core.
//!
//! Imports de função, tag, memória, tabela e global; tabela
//! exportada e global de referência exportado (GC/exn) entram no
//! JIT; o que o tradutor rejeitar cai p/ o wasmi com
//! comportamento observável idêntico ao de hoje (módulo só-JIT:
//! `CompileError` declarado). Atomics compilam p/ instruções atômicas reais; memória
//! `shared` (definida ou importada) é [`SharedMemory`] de verdade
//! — mmap aliado ao `SharedArrayBuffer` do Boa, bound atômico
//! relido a cada acesso (grow de outra thread visível), e
//! `memory.atomic.wait`/`notify` no futex único do Boa (acordam/
//! são acordados por `Atomics.*` JS), com timeout limitado pelo
//! deadline da chamada e trap declarado em thread que não pode
//! bloquear ([`set_can_block`], default = main thread). Memória
//! importada exige handle shared (import não-shared = fallback
//! wasmi na instanciação). Wait/notify em memória **não**-shared
//! mantêm a semântica histórica: nunca bloqueiam, not-equal/
//! timed-out imediatos, notify=0 (ninguém pode notificar um
//! endereço não compartilhado). SIMD e relaxed-SIMD, multi-value,
//! bulk-memory, multi-memory, memory64, tail-calls e
//! extended-const (globais) são nativos.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::shared_memory::SharedMemory;
use crate::wasm_gc::{
    self, AbstractHeap, CanonHeap, GcHeap, ModuleHeap, ModuleTypeDef, ModuleTypeKind, ModuleVal,
    StoredField, StoredKind, StoredStorage, StoredVal,
};
use crate::wasm_translate as cranelift_wasm;
use cranelift_codegen::cursor::FuncCursor;
use cranelift_codegen::ir::immediates::Offset32;
use cranelift_codegen::ir::{self, InstBuilder};
use cranelift_codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_entity::PrimaryMap;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_wasm::{
    FuncEnvironment, FuncIndex, FuncTranslator, Global, GlobalIndex, Heap, HeapData, HeapStyle,
    Memory, MemoryIndex, ModuleEnvironment, Table, TableIndex, TargetEnvironment, TypeConvert,
    TypeIndex, WasmError, WasmFuncType, WasmHeapType, WasmResult, WasmValType,
};
use sha2::{Digest, Sha256};

/// Bytes por página de memória linear.
pub(crate) const PAGE_BYTES: u64 = 65_536;
/// Versão da ABI do código cacheado (layout vmctx/libcalls/stubs).
/// 2: caps CVE (2026-12-26). 3: tradutor próprio sobre cranelift
/// 0.139.1 (2026-12-26) — codegen e códigos de trap novos, imagem
/// antiga nunca é reutilizada. 4: Fase B EH legado+final +
/// call_ref (2026-12-26) — header/libcalls/layout novos, checagem
/// de exceção pendente após call; imagem antiga nunca reutilizada.
/// 5: threads-spec — heap compartilhado (bound via ponteiro p/
/// célula atômica), memória importada, traps de wait novos.
/// 6: Fase 1 GC — heap arena, libcalls GC, stack maps
/// serializados no cache; imagem antiga nunca reutilizada.
/// 7: Fase 3 GC — coletor mark-sweep: header de objeto com
/// size_flags (layout novo), stack maps com span (FP-SP) no
/// cache, slots CALLER_FP/CALLER_RET no vmctx p/ walk de frames
/// (LIBCALLS deslocado). 8: mesmo layout final da Fase 3 —
/// imagens intermediárias de desenvolvimento nunca reutilizadas.
const ABI_VERSION: u32 = 9;
/// Iterações de loop entre checagens de deadline.
const LOOP_FUEL_CHUNK: i64 = 1_000_000;
/// Teto do tamanho da imagem de código (relocações PC-relativas:
/// call aarch64 alcança ±128 MiB; margem segura).
const MAX_CODE_IMAGE_BYTES: usize = 96 * 1024 * 1024;
/// Teto de funções/tipos/entidades por módulo no JIT (acima disso
/// o wasmi cobre; protege tempo de compilação e layout).
const MAX_ENTITIES: usize = 1_000_000;
/// Casos de um `br_table` (sem o default). Nasceu como mitigação
/// do CVE-2026-115893 (aarch64, gatilho >~256 mil targets na linha
/// EOL 0.112.3); o codegen 0.139.1 é linha suportada com o fix,
/// mas o cap fica como defesa em profundidade: o lowering aarch64
/// não tem prova em hardware aqui, 65.536 é muito acima de
/// qualquer switch real e o custo de estourar é só cair p/ o wasmi.
const MAX_BR_TABLE_TARGETS: u32 = 65_536;
/// Orçamento de tamanho por função, em unidades. Nasceu como
/// mitigação do CVE-2026-115889 (overflow de índice SSA em 2^24 =
/// 16.777.216 na linha EOL); com o fix na linha suportada, fica
/// como teto de DoS de compilação (módulo hostil não trava a
/// thread da página compilando) —
/// 1 por operador, target de `br_table`, local/param e valor de
/// aridade copiado em call/bloco/branch. 100 mil unidades, mesmo
/// com expansão pessimista de ~16 valores SSA por unidade no
/// lowering (bounds check + trap + acesso), ficam ~1,6M valores:
/// 10x abaixo de 2^24. Também fica abaixo do limite de corpo de
/// função do validador (128 KiB), então função acima do cap ainda
/// executa correto no wasmi. Acima disso o módulo cai p/ o wasmi.
const MAX_FUNCTION_BUDGET: u64 = 100_000;
/// Profundidade máxima de blocos aninhados no JIT (pilha de
/// controle do tradutor/codegen); acima disso, wasmi.
const MAX_BLOCK_DEPTH: usize = 16_384;
/// Params+results máximos de um tipo de função no JIT (assinatura
/// vira valores SSA + slots de stub); acima disso, wasmi.
const MAX_TYPE_ARITY: usize = 1_024;
/// Operadores máximos numa expressão constante (init de global);
/// acima disso, wasmi.
const MAX_CONST_EXPR_OPS: u64 = 4_096;
/// Segunda trava, pós-tradução e pré-codegen: tamanhos reais do
/// CLIF por função (valores/instruções/blocos), teto de recurso do
/// codegen. Com o orçamento prévio isto não deve disparar em
/// módulo legítimo — se disparar, fallback wasmi.
const MAX_CLIF_VALUES: usize = 2_000_000;
const MAX_CLIF_INSTS: usize = 2_000_000;
const MAX_CLIF_BLOCKS: usize = 262_144;
/// Caps GC (Fase 1): acima deles o módulo GC é `CompileError`
/// declarado (só-JIT; wasmi não tem GC), nunca compilação parcial.
/// Tipos por módulo: Kotlin/Dart reais ficam em milhares; 100 mil
/// é teto de DoS de canonicalização/layout, não de programa real.
const MAX_GC_TYPES: usize = 100_000;
/// Campos por struct: navegadores limitam ~10 mil; layout e
/// `struct.new` (slots) crescem linearmente com campos.
const MAX_GC_FIELDS: usize = 10_000;
/// Tipos por rec-group: grupos reais são pequenos (hierarquias);
/// teto contra chave de canonicalização gigante.
const MAX_GC_REC_GROUP: usize = 1_024;
/// Elementos de `array.new_fixed` (imediato): acima disso o
/// programa usa `array.new`; teto contra slots de stack gigantes.
const MAX_GC_ARRAY_FIXED: u32 = 100_000;
/// Comprimento máximo de array alocado (elementos): o cap de
/// bytes do heap já limita, este teto mantém `array.len` i32 e
/// rejeita pedido absurdo antes de multiplicar tamanho.
const MAX_GC_ARRAY_LEN: u32 = 1 << 30;

/// Tipo de valor WASM suportado pelo JIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JitType {
    I32,
    I64,
    F32,
    F64,
    V128,
    /// Referência opaca i64 (0 = null): funcref = func_index+1 da
    /// própria instância, exnref = ponteiro da caixa RC de exceção,
    /// externref = root JS+1 (ou codificação GC convertida),
    /// GC = ponteiro de objeto da arena / i31 empacotado.
    Ref(RefKind),
}

/// Família de referência (assinatura/payload distinguem).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefKind {
    Func,
    Exn,
    Extern,
    /// Hierarquia any (any/eq/i31/array/struct/none/concreto):
    /// valor de heap GC, incluído nos stack maps.
    Gc {
        nullable: bool,
        heap: ModuleHeap,
    },
    /// Tipo concreto de função `(ref $f)`: codificação funcref,
    /// assinatura conferida no `call_ref`/linkagem.
    ConcreteFunc {
        nullable: bool,
        type_index: u32,
    },
}

impl JitType {
    fn clif(self) -> ir::Type {
        match self {
            JitType::I32 => ir::types::I32,
            JitType::I64 => ir::types::I64,
            JitType::F32 => ir::types::F32,
            JitType::F64 => ir::types::F64,
            JitType::V128 => ir::types::I8X16,
            JitType::Ref(_) => ir::types::I64,
        }
    }

    fn from_wasm(ty: WasmValType) -> Option<Self> {
        match ty {
            WasmValType::I32 => Some(JitType::I32),
            WasmValType::I64 => Some(JitType::I64),
            WasmValType::F32 => Some(JitType::F32),
            WasmValType::F64 => Some(JitType::F64),
            WasmValType::V128 => Some(JitType::V128),
            WasmValType::Ref(rt) => Some(JitType::from_ref(rt)),
        }
    }

    fn from_ref(rt: cranelift_wasm::WasmRefType) -> Self {
        match rt.heap_type {
            WasmHeapType::Func | WasmHeapType::NoFunc => JitType::Ref(RefKind::Func),
            WasmHeapType::Exn | WasmHeapType::NoExn => JitType::Ref(RefKind::Exn),
            WasmHeapType::Extern | WasmHeapType::NoExtern => JitType::Ref(RefKind::Extern),
            WasmHeapType::Any => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::Any),
            }),
            WasmHeapType::Eq => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::Eq),
            }),
            WasmHeapType::I31 => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::I31),
            }),
            WasmHeapType::Array => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::Array),
            }),
            WasmHeapType::Struct => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::Struct),
            }),
            WasmHeapType::None_ => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Abstract(AbstractHeap::None),
            }),
            // Concreto: pode ser struct/array (GC) ou func
            // (function-references); quem conhece o módulo resolve
            // via `resolve_concrete`. Sem contexto, assume GC — a
            // declaração de tipos corrige assinaturas/tabelas/
            // globais depois que os rec-groups são conhecidos
            // (tipos vêm antes de tudo no módulo).
            WasmHeapType::Concrete(index) => JitType::Ref(RefKind::Gc {
                nullable: rt.nullable,
                heap: ModuleHeap::Concrete(index),
            }),
        }
    }

    /// É referência de heap GC (entra em stack map)?
    pub(crate) fn is_gc_ref(self) -> bool {
        matches!(self, JitType::Ref(RefKind::Gc { .. }))
    }

    fn from_module_val(val: ModuleVal) -> Self {
        match val {
            ModuleVal::I32 => JitType::I32,
            ModuleVal::I64 => JitType::I64,
            ModuleVal::F32 => JitType::F32,
            ModuleVal::F64 => JitType::F64,
            ModuleVal::V128 => JitType::V128,
            ModuleVal::Ref { nullable, heap } => match heap {
                ModuleHeap::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc) => {
                    JitType::Ref(RefKind::Func)
                }
                ModuleHeap::Abstract(AbstractHeap::Exn | AbstractHeap::NoExn) => {
                    JitType::Ref(RefKind::Exn)
                }
                ModuleHeap::Abstract(AbstractHeap::Extern | AbstractHeap::NoExtern) => {
                    JitType::Ref(RefKind::Extern)
                }
                heap => JitType::Ref(RefKind::Gc { nullable, heap }),
            },
        }
    }

    /// Forma detalhada p/ canonicalização/linkagem.
    pub(crate) fn to_module_val(self) -> ModuleVal {
        match self {
            JitType::I32 => ModuleVal::I32,
            JitType::I64 => ModuleVal::I64,
            JitType::F32 => ModuleVal::F32,
            JitType::F64 => ModuleVal::F64,
            JitType::V128 => ModuleVal::V128,
            JitType::Ref(RefKind::Func) => ModuleVal::Ref {
                nullable: true,
                heap: ModuleHeap::Abstract(AbstractHeap::Func),
            },
            JitType::Ref(RefKind::Exn) => ModuleVal::Ref {
                nullable: true,
                heap: ModuleHeap::Abstract(AbstractHeap::Exn),
            },
            JitType::Ref(RefKind::Extern) => ModuleVal::Ref {
                nullable: true,
                heap: ModuleHeap::Abstract(AbstractHeap::Extern),
            },
            JitType::Ref(RefKind::Gc { nullable, heap }) => ModuleVal::Ref { nullable, heap },
            JitType::Ref(RefKind::ConcreteFunc {
                nullable,
                type_index,
            }) => ModuleVal::Ref {
                nullable,
                heap: ModuleHeap::Concrete(type_index),
            },
        }
    }
}

/// Valor WASM atravessando a fronteira do JIT (slots de 16 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum JitVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(u128),
    /// Referência opaca (ver [`JitType::Ref`]).
    Ref(i64),
}

impl JitVal {
    #[allow(dead_code)]
    pub(crate) fn default_for(ty: JitType) -> Self {
        match ty {
            JitType::I32 => JitVal::I32(0),
            JitType::I64 => JitVal::I64(0),
            JitType::F32 => JitVal::F32(0.0),
            JitType::F64 => JitVal::F64(0.0),
            JitType::V128 => JitVal::V128(0),
            JitType::Ref(_) => JitVal::Ref(0),
        }
    }

    /// Escreve no slot de 16 bytes (little-endian, resto zerado).
    pub(crate) fn write_slot(self, slot: &mut [u8; 16]) {
        *slot = [0; 16];
        match self {
            JitVal::I32(v) => slot[..4].copy_from_slice(&v.to_le_bytes()),
            JitVal::I64(v) => slot[..8].copy_from_slice(&v.to_le_bytes()),
            JitVal::F32(v) => slot[..4].copy_from_slice(&v.to_bits().to_le_bytes()),
            JitVal::F64(v) => slot[..8].copy_from_slice(&v.to_bits().to_le_bytes()),
            JitVal::V128(v) => slot.copy_from_slice(&v.to_le_bytes()),
            JitVal::Ref(v) => slot[..8].copy_from_slice(&v.to_le_bytes()),
        }
    }

    pub(crate) fn read_slot(ty: JitType, slot: &[u8; 16]) -> Self {
        match ty {
            JitType::I32 => JitVal::I32(i32::from_le_bytes(slot[..4].try_into().unwrap_or([0; 4]))),
            JitType::I64 => JitVal::I64(i64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8]))),
            JitType::F32 => JitVal::F32(f32::from_bits(u32::from_le_bytes(
                slot[..4].try_into().unwrap_or([0; 4]),
            ))),
            JitType::F64 => JitVal::F64(f64::from_bits(u64::from_le_bytes(
                slot[..8].try_into().unwrap_or([0; 8]),
            ))),
            JitType::V128 => JitVal::V128(u128::from_le_bytes(*slot)),
            JitType::Ref(_) => {
                JitVal::Ref(i64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8])))
            }
        }
    }
}

/// Limites do backend JIT (espelham `WasmLimits` da integração).
#[derive(Debug, Clone)]
pub(crate) struct JitLimits {
    pub max_memory_bytes: usize,
    pub max_table_elements: usize,
    pub max_recursion_depth: usize,
    pub call_deadline: Duration,
    /// Cap de bytes do heap GC por instância (arena sem coletor
    /// nesta fase; estourar = trap OOM limpo).
    pub gc_heap_bytes: usize,
    /// Teto de pthreads vivos por instância (Fase 2).
    pub max_pthreads: usize,
    /// Deadline de relógio por pthread (loop hostil morre sem
    /// matar host/UI/outras threads).
    pub pthread_deadline: Duration,
    /// Teto de stack (shadow stack na memória shared) por pthread.
    pub max_pthread_stack_bytes: usize,
}

/// Assinatura de função do módulo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FuncSig {
    pub params: Vec<JitType>,
    pub results: Vec<JitType>,
}

/// Motivo de fallback p/ o wasmi (nunca é erro p/ o JS).
#[derive(Debug, Clone)]
pub(crate) struct JitError(pub String);

impl std::fmt::Display for JitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "jit fallback: {}", self.0)
    }
}

fn unsupported<T>(reason: impl Into<String>) -> Result<T, JitError> {
    Err(JitError(reason.into()))
}

/// Trap de execução WASM nativo (vira `RuntimeError` na integração,
/// exceto `Host`, que relê o erro JS pendente).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JitTrap {
    Unreachable,
    HeapOutOfBounds,
    HeapMisaligned,
    TableOutOfBounds,
    IndirectCallToNull,
    BadSignature,
    IntegerOverflow,
    IntegerDivisionByZero,
    BadConversionToInteger,
    StackOverflow,
    Interrupt,
    Host,
    Deadline,
    /// `throw_ref`/`call_ref` em referência nula/forjada.
    NullReference,
    /// `memory.atomic.wait` em thread que não pode bloquear
    /// (main thread; ver [`set_can_block`]).
    AtomicWaitMainThread,
    /// Exceção WASM não capturada (ponteiro da caixa RC; a
    /// integração converte p/ `WebAssembly.Exception`/erro JS
    /// original e libera a referência).
    Exception(i64),
    /// `ref.cast` falhou.
    CastFailure,
    /// Acesso a array fora de faixa / null em op GC.
    ArrayOutOfBounds,
    /// Cap do heap GC estourado (OOM limpo, contexto vivo).
    GcOutOfMemory,
    Unknown,
}

impl JitTrap {
    fn from_code(code: ir::TrapCode) -> Self {
        match code {
            ir::TrapCode::STACK_OVERFLOW => JitTrap::StackOverflow,
            cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS => JitTrap::HeapOutOfBounds,
            cranelift_wasm::trap::HEAP_MISALIGNED => JitTrap::HeapMisaligned,
            cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS => JitTrap::TableOutOfBounds,
            cranelift_wasm::trap::INDIRECT_CALL_TO_NULL => JitTrap::IndirectCallToNull,
            cranelift_wasm::trap::BAD_SIGNATURE => JitTrap::BadSignature,
            ir::TrapCode::INTEGER_OVERFLOW => JitTrap::IntegerOverflow,
            ir::TrapCode::INTEGER_DIVISION_BY_ZERO => JitTrap::IntegerDivisionByZero,
            ir::TrapCode::BAD_CONVERSION_TO_INTEGER => JitTrap::BadConversionToInteger,
            cranelift_wasm::trap::UNREACHABLE => JitTrap::Unreachable,
            cranelift_wasm::trap::INTERRUPT => JitTrap::Interrupt,
            cranelift_wasm::trap::HOST => JitTrap::Host,
            cranelift_wasm::trap::DEADLINE => JitTrap::Deadline,
            cranelift_wasm::trap::NULL_REFERENCE => JitTrap::NullReference,
            cranelift_wasm::trap::ATOMIC_WAIT_MAIN_THREAD => JitTrap::AtomicWaitMainThread,
            cranelift_wasm::trap::CAST_FAILURE => JitTrap::CastFailure,
            cranelift_wasm::trap::ARRAY_OUT_OF_BOUNDS => JitTrap::ArrayOutOfBounds,
            cranelift_wasm::trap::GC_OUT_OF_MEMORY => JitTrap::GcOutOfMemory,
            _ => JitTrap::Unknown,
        }
    }

    fn code(self) -> i32 {
        match self {
            JitTrap::Unreachable => 1,
            JitTrap::HeapOutOfBounds => 2,
            JitTrap::HeapMisaligned => 3,
            JitTrap::TableOutOfBounds => 4,
            JitTrap::IndirectCallToNull => 5,
            JitTrap::BadSignature => 6,
            JitTrap::IntegerOverflow => 7,
            JitTrap::IntegerDivisionByZero => 8,
            JitTrap::BadConversionToInteger => 9,
            JitTrap::StackOverflow => 10,
            JitTrap::Interrupt => 11,
            JitTrap::Host => 12,
            JitTrap::Deadline => 13,
            JitTrap::Unknown => 14,
            JitTrap::NullReference => 15,
            JitTrap::Exception(_) => 16,
            JitTrap::AtomicWaitMainThread => 17,
            JitTrap::CastFailure => 18,
            JitTrap::ArrayOutOfBounds => 19,
            JitTrap::GcOutOfMemory => 20,
        }
    }

    fn from_i32(code: i32) -> Self {
        match code {
            1 => JitTrap::Unreachable,
            2 => JitTrap::HeapOutOfBounds,
            3 => JitTrap::HeapMisaligned,
            4 => JitTrap::TableOutOfBounds,
            5 => JitTrap::IndirectCallToNull,
            6 => JitTrap::BadSignature,
            7 => JitTrap::IntegerOverflow,
            8 => JitTrap::IntegerDivisionByZero,
            9 => JitTrap::BadConversionToInteger,
            10 => JitTrap::StackOverflow,
            11 => JitTrap::Interrupt,
            12 => JitTrap::Host,
            13 => JitTrap::Deadline,
            15 => JitTrap::NullReference,
            17 => JitTrap::AtomicWaitMainThread,
            18 => JitTrap::CastFailure,
            19 => JitTrap::ArrayOutOfBounds,
            20 => JitTrap::GcOutOfMemory,
            _ => JitTrap::Unknown,
        }
    }

    /// Mensagem no formato do wasmi (`trap: <Código> (...)`).
    pub(crate) fn message(self) -> String {
        let (code, text) = match self {
            JitTrap::Unreachable => ("UnreachableCodeReached", "unreachable executed"),
            JitTrap::HeapOutOfBounds => ("MemoryOutOfBounds", "out of bounds memory access"),
            JitTrap::HeapMisaligned => ("MemoryMisaligned", "unaligned atomic access"),
            JitTrap::TableOutOfBounds => (
                "TableOutOfBounds",
                "undefined element: out of bounds table access",
            ),
            JitTrap::IndirectCallToNull => ("IndirectCallToNull", "uninitialized element"),
            JitTrap::BadSignature => ("BadSignature", "indirect call type mismatch"),
            JitTrap::IntegerOverflow => ("IntegerOverflow", "integer overflow"),
            JitTrap::IntegerDivisionByZero => ("IntegerDivisionByZero", "integer divide by zero"),
            JitTrap::BadConversionToInteger => {
                ("BadConversionToInteger", "invalid conversion to integer")
            }
            JitTrap::StackOverflow => ("StackOverflow", "call stack exhausted"),
            JitTrap::Interrupt => ("Interrupt", "execution interrupted"),
            JitTrap::Host => ("Host", "host error"),
            JitTrap::Deadline => (
                "Interrupt",
                "deadline de execução WASM excedido (fuel/relógio)",
            ),
            JitTrap::NullReference => ("NullReference", "null reference"),
            JitTrap::AtomicWaitMainThread => (
                "AtomicWaitMainThread",
                "memory.atomic.wait cannot block on the main thread",
            ),
            JitTrap::Exception(_) => ("Exception", "uncaught exception"),
            JitTrap::CastFailure => ("CastFailure", "cast failure"),
            JitTrap::ArrayOutOfBounds => ("ArrayOutOfBounds", "out of bounds array access"),
            JitTrap::GcOutOfMemory => (
                "OutOfMemory",
                "limite do heap GC da instância excedido (arena sem coletor)",
            ),
            JitTrap::Unknown => ("Unknown", "unknown trap"),
        };
        format!("trap: {code} ({text})")
    }
}

thread_local! {
    /// A thread corrente pode bloquear em `memory.atomic.wait`?
    /// Default `false` = main thread (wait trapa
    /// [`JitTrap::AtomicWaitMainThread`], como `Atomics.wait` no
    /// browser). A integração seta `true` nas threads de Worker
    /// antes de executar WASM e restaura ao sair do contexto.
    static CAN_BLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Declara se a thread corrente pode bloquear em
/// `memory.atomic.wait` (Worker = `true`, main = `false`).
pub(crate) fn set_can_block(can_block: bool) {
    CAN_BLOCK.with(|cell| cell.set(can_block));
}

/// A thread corrente pode bloquear em `memory.atomic.wait`?
pub(crate) fn can_block() -> bool {
    CAN_BLOCK.with(|cell| cell.get())
}

// ---------------------------------------------------------------------------
// Layout do vmctx (bloco da instância)
// ---------------------------------------------------------------------------

/// Offsets fixos do header do vmctx (bytes).
mod hdr {
    pub const HOST_PTR: i32 = 0;
    pub const HOST_FN: i32 = 8;
    pub const INSTANCE_PTR: i32 = 16;
    pub const DEPTH: i32 = 24;
    pub const DEPTH_LIMIT: i32 = 32;
    pub const FUEL: i32 = 40;
    /// Ponteiro p/ o estado de exceção pendente da thread
    /// (`ExnState`, 1 palavra: caixa pendente ou 0). Atualizado a
    /// cada entrada `call()` p/ a thread corrente.
    pub const EXN_STATE: i32 = 48;
    /// Scratch do `call_ref`: vmctx do callee resolvido (lido logo
    /// após o resolve, sem call no meio).
    pub const CALL_REF_CTX: i32 = 56;
    /// Status da última libcall GC (0 ok; ver `gc_status`).
    pub const GC_STATUS: i32 = 64;
    /// Frame pointer do chamador JIT, gravado pelo stub naked de
    /// entrada das libcalls GC/host-import (walk de stack maps do
    /// coletor; lido imediatamente pela libcall).
    pub const CALLER_FP: i32 = 72;
    /// Return address do safepoint no chamador JIT (chave do
    /// stack map daquele frame), gravado pelo mesmo stub.
    pub const CALLER_RET: i32 = 80;
    pub const LIBCALLS: i32 = 88;
}

/// Libcalls (índice na tabela do vmctx).
mod lib {
    pub const HOST_IMPORT: usize = 0;
    pub const MEMORY_GROW: usize = 1;
    pub const MEMORY_SIZE: usize = 2;
    pub const MEMORY_COPY: usize = 3;
    pub const MEMORY_FILL: usize = 4;
    pub const MEMORY_INIT: usize = 5;
    pub const DATA_DROP: usize = 6;
    pub const TABLE_SIZE: usize = 7;
    pub const TABLE_GROW: usize = 8;
    pub const TABLE_GET: usize = 9;
    pub const TABLE_SET: usize = 10;
    pub const TABLE_COPY: usize = 11;
    pub const TABLE_FILL: usize = 12;
    pub const TABLE_INIT: usize = 13;
    pub const ELEM_DROP: usize = 14;
    pub const ATOMIC_WAIT: usize = 15;
    pub const ATOMIC_NOTIFY: usize = 16;
    pub const CHECK_DEADLINE: usize = 17;
    /// (vmctx, tag_index, payload_ptr) -> caixa (0 = cap/OOM).
    pub const EXN_THROW: usize = 18;
    /// (vmctx, caixa, incref) -> status (0 ok, 1 null/forjada).
    pub const EXN_SET_PENDING: usize = 19;
    /// (vmctx, caixa) -> 0.
    pub const EXN_RELEASE: usize = 20;
    /// (vmctx, funcref, sig canônica) -> code_ptr (0 null, 1 sig).
    pub const CALL_REF_RESOLVE: usize = 21;
    /// (vmctx, op, a, b, c, d, slots) -> valor; status em GC_STATUS.
    pub const GC_OP: usize = 22;
    /// (vmctx, global_index) -> valor do global importado.
    pub const GLOBAL_GET: usize = 23;
    /// (vmctx, global_index, valor) -> 0.
    pub const GLOBAL_SET: usize = 24;
    /// (vmctx) -> 0: ressincroniza slots de tabelas importadas.
    pub const SYNC_TABLES: usize = 25;
    pub const COUNT: usize = 26;
}

/// Ops da libcall GC genérica (`lib::GC_OP`).
mod gc_op {
    pub const ALLOC_STRUCT: u64 = 0;
    pub const ALLOC_ARRAY: u64 = 1;
    pub const ARRAY_NEW_DATA: u64 = 2;
    pub const ARRAY_NEW_ELEM: u64 = 3;
    pub const ARRAY_FILL: u64 = 4;
    pub const ARRAY_FILL_V128: u64 = 5;
    pub const ARRAY_COPY: u64 = 6;
    pub const ARRAY_INIT_DATA: u64 = 7;
    pub const ARRAY_INIT_ELEM: u64 = 8;
    pub const CAST_TEST: u64 = 9;
    pub const ANY_CONVERT_EXTERN: u64 = 10;
    pub const EXTERN_CONVERT_ANY: u64 = 11;
}

/// Layout calculado a partir das contagens do módulo (determinístico:
/// o código cacheado depende só dele e dos tipos).
#[derive(Debug, Clone, Copy)]
struct Layout {
    memories_off: usize,
    tables_off: usize,
    globals_off: usize,
    tags_off: usize,
    total: usize,
}

impl Layout {
    fn new(memories: usize, tables: usize, globals: usize, tags: usize) -> Self {
        let memories_off = hdr::LIBCALLS as usize + lib::COUNT * 8;
        let tables_off = memories_off + memories * 32;
        let globals_off = tables_off + tables * 32;
        let tags_off = globals_off + globals * 16;
        let total = tags_off + tags * 8;
        Self {
            memories_off,
            tables_off,
            globals_off,
            tags_off,
            total: total.max(64),
        }
    }

    fn memory_off(&self, index: usize) -> i32 {
        (self.memories_off + index * 32) as i32
    }
    fn table_off(&self, index: usize) -> i32 {
        (self.tables_off + index * 32) as i32
    }
    fn global_off(&self, index: usize) -> i32 {
        (self.globals_off + index * 16) as i32
    }
    fn tag_off(&self, index: usize) -> i32 {
        (self.tags_off + index * 8) as i32
    }
}

// ---------------------------------------------------------------------------
// Informação do módulo (coletada via ModuleEnvironment)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct MemoryInfo {
    pub minimum: u64,
    pub maximum: Option<u64>,
    pub shared: bool,
    pub memory64: bool,
    /// Importada (handle `Arc<SharedMemory>` vem da integração na
    /// instanciação; imports vêm antes das definidas no índice).
    pub imported: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct TableInfo {
    pub minimum: u32,
    pub maximum: Option<u32>,
    /// Tipo do elemento (funcref/GC/externref/exnref/concreto).
    pub elem: JitType,
    pub imported: bool,
    /// Init expr (tabela não-nullable), avaliada na instanciação.
    pub init: Option<cranelift_wasm::ConstExpr>,
}

/// Tag de exceção declarada (importada ou definida).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TagInfo {
    /// Tipo da tag (params = payload, results vazios).
    pub type_index: u32,
    pub imported: bool,
}

/// Import do módulo na ordem declarada (função, tag ou memória;
/// os demais kinds são rejeitados na elegibilidade do JIT).
#[derive(Debug, Clone)]
pub(crate) enum ImportInfo {
    Func {
        module: String,
        name: String,
        func_index: u32,
    },
    Tag {
        module: String,
        name: String,
        tag_index: u32,
    },
    Memory {
        module: String,
        name: String,
        memory_index: u32,
    },
    Table {
        module: String,
        name: String,
        table_index: u32,
    },
    Global {
        module: String,
        name: String,
        global_index: u32,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct GlobalInfo {
    pub ty: JitType,
    pub mutable: bool,
    /// Init (definido); importado = `None` (storage compartilhado).
    init: Option<cranelift_wasm::ConstExpr>,
    pub imported: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportKind {
    Func,
    Memory,
    Global,
    Tag,
    Table,
}

type ElemActive = (
    u32,
    cranelift_wasm::ConstExpr,
    Vec<cranelift_wasm::ConstExpr>,
);
type DataActive = (u32, cranelift_wasm::ConstExpr, Vec<u8>);
/// (início, fim, [(offset relativo, trap)]) por função.
type FuncTraps = Vec<(usize, usize, Vec<(u32, JitTrap)>)>;

#[derive(Debug, Default)]
pub(crate) struct ModuleInfo {
    /// Assinatura por índice de tipo (`None` = struct/array).
    pub types: Vec<Option<FuncSig>>,
    /// Id canônico estrutural por índice de tipo.
    pub type_canonical: Vec<u64>,
    /// Módulo usa GC (struct/array/any hierarchy/concreto GC)?
    pub has_gc: bool,
    /// Tipo de cada função (imports primeiro).
    pub func_types: Vec<u32>,
    pub num_imported_funcs: usize,
    pub imports: Vec<(String, String)>,
    /// Todos os imports (função+tag+memória) na ordem declarada.
    pub all_imports: Vec<ImportInfo>,
    pub tags: Vec<TagInfo>,
    pub num_imported_tags: usize,
    pub tables: Vec<TableInfo>,
    pub memories: Vec<MemoryInfo>,
    /// Memórias importadas (prefixo de `memories`).
    pub num_imported_memories: usize,
    pub globals: Vec<GlobalInfo>,
    pub exports: Vec<(String, ExportKind, u32)>,
    pub start: Option<u32>,
    /// Segmentos ativos de elementos: (tabela, offset expr, itens).
    elem_active: Vec<ElemActive>,
    /// Segmentos passivos: (tipo do elemento, itens const-expr);
    /// ativo/declarado = None.
    elem_segments: Vec<Option<(JitType, Vec<cranelift_wasm::ConstExpr>)>>,
    /// Segmentos ativos de dados: (memória, offset expr, bytes).
    data_active: Vec<DataActive>,
    /// Segmentos de dados por índice (passivos; ativo = None).
    data_segments: Vec<Option<Vec<u8>>>,
}

impl ModuleInfo {
    pub(crate) fn func_sig(&self, func_index: usize) -> Option<&FuncSig> {
        let ty = *self.func_types.get(func_index)?;
        self.types.get(ty as usize)?.as_ref()
    }

    /// Id canônico estrutural da assinatura (igual entre módulos
    /// com a mesma estrutura — `call_indirect`/`call_ref` entre
    /// instâncias conferem por ele).
    fn canonical_sig(&self, type_index: u32) -> u64 {
        self.type_canonical
            .get(type_index as usize)
            .copied()
            .unwrap_or_else(|| u64::from(type_index))
    }

    /// Heap type canônico de um tipo de referência do módulo.
    pub(crate) fn canon_heap(&self, heap: ModuleHeap) -> Option<CanonHeap> {
        Some(match heap {
            ModuleHeap::Abstract(abs) => CanonHeap::Abstract(abs),
            ModuleHeap::Concrete(index) => {
                CanonHeap::Concrete(*self.type_canonical.get(index as usize)?)
            }
        })
    }

    /// Valor canônico (linkagem/fronteira) de um `JitType`.
    pub(crate) fn canon_val(&self, ty: JitType) -> Option<StoredVal> {
        Some(match ty.to_module_val() {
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

    /// Resolve tipo concreto GC-vs-func usando as definições do
    /// módulo (concreto de função vira `ConcreteFunc`).
    fn resolve_concrete(&self, ty: JitType) -> JitType {
        if let JitType::Ref(RefKind::Gc {
            nullable,
            heap: ModuleHeap::Concrete(index),
        }) = ty
        {
            if matches!(self.types.get(index as usize), Some(Some(_))) {
                return JitType::Ref(RefKind::ConcreteFunc {
                    nullable,
                    type_index: index,
                });
            }
        }
        ty
    }

    fn layout(&self) -> Layout {
        Layout::new(
            self.memories.len(),
            self.tables.len(),
            self.globals.len(),
            self.tags.len(),
        )
    }
}

// ---------------------------------------------------------------------------
// Caixa de exceção (EH legado+final): RC manual sem GC heap
// ---------------------------------------------------------------------------

/// Teto de caixas de exceção vivas (throw em loop sem catch
/// liberando, exnref guardado e esquecido): acima dele `throw`
/// trapa StackOverflow (OOM) em vez de crescer sem bound. Catch
/// normal libera; vazamento só em caminhos declarados (br p/ fora
/// de catch legado, exnref descartado sem throw_ref).
const MAX_LIVE_EXN_BOXES: u64 = 262_144;
/// Identidade reservada p/ exceção estrangeira (JS): só casa
/// `catch_all`/`catch_all_ref`.
pub(crate) const FOREIGN_TAG_IDENTITY: u64 = 0;
const EXN_MAGIC: u64 = 0x5447_4558_4e42_4f58; // "TGEXNBOX"

/// Caixa de exceção: header + slots de payload de 16 bytes.
/// Layout lido direto pelo código JIT no dispatch (tag/payload),
/// por isso `repr(C)` e offsets fixos.
#[repr(C)]
pub(crate) struct ExnBox {
    /// Atômico: caixa pode atravessar pthreads (Fase 2).
    refcount: AtomicU64,
    pub tag_identity: u64,
    pub payload_len: u64,
    magic: u64,
    // payload: [u8; 16] * payload_len logo após o header.
}

const EXN_HEADER_BYTES: usize = 32;
const EXN_PAYLOAD_OFF: i32 = EXN_HEADER_BYTES as i32;

static LIVE_EXN_BOXES: AtomicU64 = AtomicU64::new(0);

/// Caixas de exceção vivas (Fase 3): payload pode segurar
/// referência GC (tag com param anyref/struct), e `exnref` não
/// tem stack map — o coletor enumera o payload de toda caixa
/// viva como raiz conservadora (validada como início exato de
/// objeto). Remoção acontece antes do `dealloc`, sob o mesmo
/// lock que a enumeração segura ao ler payloads: caixa nunca é
/// lida depois de liberada.
fn live_exn_registry() -> &'static Mutex<std::collections::HashSet<i64>> {
    static REGISTRY: OnceLock<Mutex<std::collections::HashSet<i64>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// Raízes GC conservadoras dos payloads de exceção vivos +
/// pendente da thread (slot baixo de cada slot de payload).
fn exn_payload_roots() -> Vec<i64> {
    let mut roots = Vec::new();
    let pending = exn_pending_box();
    if let Ok(registry) = live_exn_registry().lock() {
        for box_ptr in registry.iter().copied().chain([pending]) {
            if box_ptr == 0 {
                continue;
            }
            // SAFETY: caixa registrada viva (lock impede dealloc
            // concorrente); pendente é da thread corrente.
            let payload_len = unsafe { (*(box_ptr as *const ExnBox)).payload_len };
            if payload_len > 4096 {
                continue;
            }
            for index in 0..payload_len as usize {
                // SAFETY: slot dentro do payload da caixa.
                roots.push(unsafe {
                    *((box_ptr as *const u8).add(EXN_HEADER_BYTES + index * 16) as *const i64)
                });
            }
        }
    }
    roots
}
static NEXT_TAG_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// Identidade fresca de tag definida (por instanciação).
pub(crate) fn fresh_tag_identity() -> u64 {
    NEXT_TAG_IDENTITY.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    /// Caixa pendente da thread (0 = nenhuma). O endereço desta
    /// célula vai p/ o header do vmctx a cada `call()`; o código
    /// JIT lê/escreve direto.
    static EXN_PENDING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn exn_state_ptr() -> u64 {
    EXN_PENDING.with(|cell| cell.as_ptr() as u64)
}

/// Caixa pendente corrente da thread (0 = nenhuma), sem limpar.
pub(crate) fn exn_pending_box() -> i64 {
    EXN_PENDING.with(|cell| cell.get()) as i64
}

/// Toma a caixa pendente da thread (limpa o estado).
pub(crate) fn exn_take_pending() -> i64 {
    EXN_PENDING.with(|cell| cell.replace(0)) as i64
}

/// Marca a caixa como pendente na thread (host import JS).
pub(crate) fn exn_set_pending(box_ptr: i64) {
    EXN_PENDING.with(|cell| cell.set(box_ptr as u64));
}

/// Aloca caixa com payload copiado dos slots (16 bytes cada).
/// `None` = cap de caixas vivas (OOM declarado).
pub(crate) fn exn_box_new(tag_identity: u64, payload_slots: &[[u8; 16]]) -> Option<i64> {
    if LIVE_EXN_BOXES.fetch_add(1, Ordering::Relaxed) >= MAX_LIVE_EXN_BOXES {
        LIVE_EXN_BOXES.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    let total = EXN_HEADER_BYTES + payload_slots.len() * 16;
    let layout = std::alloc::Layout::from_size_align(total.max(8), 8).ok()?;
    // SAFETY: layout válido; memória zerada e inicializada abaixo.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        LIVE_EXN_BOXES.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    // SAFETY: ptr tem `total` bytes; header + payload cabem.
    unsafe {
        let header = ptr as *mut ExnBox;
        (*header).refcount = AtomicU64::new(1);
        (*header).tag_identity = tag_identity;
        (*header).payload_len = payload_slots.len() as u64;
        (*header).magic = EXN_MAGIC;
        for (index, slot) in payload_slots.iter().enumerate() {
            std::ptr::copy_nonoverlapping(
                slot.as_ptr(),
                ptr.add(EXN_HEADER_BYTES + index * 16),
                16,
            );
        }
    }
    if let Ok(mut registry) = live_exn_registry().lock() {
        registry.insert(ptr as i64);
    }
    Some(ptr as i64)
}

/// Caixa estrangeira (exceção JS): payload[0] = token do registro.
pub(crate) fn exn_box_foreign(token: u64) -> Option<i64> {
    let mut slot = [0u8; 16];
    slot[..8].copy_from_slice(&token.to_le_bytes());
    exn_box_new(FOREIGN_TAG_IDENTITY, &[slot])
}

/// Valida ponteiro de caixa vindo de `exnref` (null/forjado = None).
/// Valores internos só nascem de catch_ref/ref.null/fronteira JS
/// conferida, então o magic é defesa em profundidade.
pub(crate) fn exn_box_check(box_ptr: i64) -> Option<*mut ExnBox> {
    if box_ptr == 0 {
        return None;
    }
    let ptr = box_ptr as *mut ExnBox;
    // SAFETY: exnref interno aponta p/ caixa viva ou é null; o
    // magic distingue forjado grosseiro. Fronteira JS nunca aceita
    // ponteiro cru do JS (só objeto Exception conferido).
    if unsafe { (*ptr).magic } != EXN_MAGIC {
        return None;
    }
    Some(ptr)
}

pub(crate) fn exn_box_incref(box_ptr: i64) {
    if let Some(ptr) = exn_box_check(box_ptr) {
        // SAFETY: caixa viva (referência do chamador).
        unsafe { (*ptr).refcount.fetch_add(1, Ordering::SeqCst) };
    }
}

/// Libera uma referência; zerar destrói a caixa.
pub(crate) fn exn_box_release(box_ptr: i64) {
    let Some(ptr) = exn_box_check(box_ptr) else {
        return;
    };
    // SAFETY: caixa viva com pelo menos esta referência.
    unsafe {
        if (*ptr).refcount.fetch_sub(1, Ordering::SeqCst) == 1 {
            // Sai do registro antes de liberar (ver enumeração).
            if let Ok(mut registry) = live_exn_registry().lock() {
                registry.remove(&box_ptr);
            }
            let total = EXN_HEADER_BYTES + ((*ptr).payload_len as usize) * 16;
            if let Ok(layout) = std::alloc::Layout::from_size_align(total.max(8), 8) {
                std::alloc::dealloc(ptr as *mut u8, layout);
            }
            LIVE_EXN_BOXES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Slot de payload da caixa (cópia), p/ conversão na fronteira JS.
pub(crate) fn exn_box_payload_slot(box_ptr: i64, index: usize) -> Option<[u8; 16]> {
    let ptr = exn_box_check(box_ptr)?;
    // SAFETY: índice conferido contra payload_len.
    unsafe {
        if index as u64 >= (*ptr).payload_len {
            return None;
        }
        let mut slot = [0u8; 16];
        std::ptr::copy_nonoverlapping(
            (ptr as *const u8).add(EXN_HEADER_BYTES + index * 16),
            slot.as_mut_ptr(),
            16,
        );
        Some(slot)
    }
}

pub(crate) fn wasm_features() -> wasmparser::WasmFeatures {
    use wasmparser::WasmFeatures;
    let mut features = WasmFeatures::default();
    // Fase B: EH final (default ligado) + legado + function-
    // references no JIT. Legado exige EXCEPTIONS também p/ a seção
    // de tags no wasmparser.
    features |= WasmFeatures::MEMORY64 | WasmFeatures::LEGACY_EXCEPTIONS;
    // Fase 1 GC: WasmGC + function-references no JIT (heap arena,
    // sem coletor). Fora do JIT: component/shared-everything/
    // custom-pages caem p/ o wasmi (CompileError declarado).
    features |= WasmFeatures::GC | WasmFeatures::FUNCTION_REFERENCES;
    features.remove(
        WasmFeatures::COMPONENT_MODEL
            | WasmFeatures::SHARED_EVERYTHING_THREADS
            | WasmFeatures::CUSTOM_PAGE_SIZES,
    );
    features
}

struct ModuleEnviron {
    info: ModuleInfo,
    bodies: Vec<ir::Function>,
    translator: Option<FuncTranslator>,
    config: TargetFrontendConfig,
    limits: JitLimits,
    /// Cache hit: só coleta info/valida, sem traduzir corpos.
    collect_only: bool,
    /// Itens de elementos acumulados (cap CVE de entidades).
    elem_items_total: usize,
}

impl ModuleEnviron {
    fn check_count(&self, count: usize) -> WasmResult<()> {
        if count > MAX_ENTITIES {
            return Err(WasmError::Unsupported(
                "entidades demais p/ JIT".to_string(),
            ));
        }
        Ok(())
    }
}

impl TypeConvert for ModuleEnviron {}

impl TargetEnvironment for ModuleEnviron {
    fn target_config(&self) -> TargetFrontendConfig {
        self.config
    }
    fn heap_access_spectre_mitigation(&self) -> bool {
        false
    }
    fn reference_type(&self, ty: WasmHeapType) -> (ir::Type, bool) {
        // Heap GC (any/eq/i31/array/struct/none/concreto): stack
        // map real do Cranelift. funcref/exnref/externref não são
        // objetos do heap GC (índice/RC/root JS) — sem mapa.
        let needs_map = !matches!(
            ty,
            WasmHeapType::Func
                | WasmHeapType::NoFunc
                | WasmHeapType::Exn
                | WasmHeapType::NoExn
                | WasmHeapType::Extern
                | WasmHeapType::NoExtern
        );
        (self.pointer_type(), needs_map)
    }
}

impl<'data> ModuleEnvironment<'data> for ModuleEnviron {
    fn declare_type_func(&mut self, _ty: WasmFuncType) -> WasmResult<()> {
        // Tipos chegam por `declare_rec_group` (seção de tipos
        // inteira); este caminho não é usado pelo tradutor.
        Err(WasmError::Unsupported(
            "declare_type_func fora do caminho rec-group".to_string(),
        ))
    }

    fn declare_rec_group(&mut self, defs: Vec<ModuleTypeDef>) -> WasmResult<()> {
        if defs.len() > MAX_GC_REC_GROUP || self.info.types.len() + defs.len() > MAX_GC_TYPES {
            return Err(WasmError::Unsupported("tipos GC acima do cap".to_string()));
        }
        self.check_count(self.info.types.len() + defs.len())?;
        for def in &defs {
            match &def.kind {
                ModuleTypeKind::Struct { fields } => {
                    if fields.len() > MAX_GC_FIELDS {
                        return Err(WasmError::Unsupported(
                            "struct com campos demais".to_string(),
                        ));
                    }
                    self.info.has_gc = true;
                }
                ModuleTypeKind::Array { .. } => self.info.has_gc = true,
                ModuleTypeKind::Func { params, results } => {
                    if params.len() > MAX_TYPE_ARITY || results.len() > MAX_TYPE_ARITY {
                        return Err(WasmError::Unsupported(
                            "aridade de tipo acima do cap".to_string(),
                        ));
                    }
                    if params.iter().chain(results).any(|val| {
                        matches!(
                            val,
                            ModuleVal::Ref {
                                heap: ModuleHeap::Abstract(
                                    AbstractHeap::Any
                                        | AbstractHeap::Eq
                                        | AbstractHeap::I31
                                        | AbstractHeap::Array
                                        | AbstractHeap::Struct
                                        | AbstractHeap::None
                                ) | ModuleHeap::Concrete(_),
                                ..
                            }
                        )
                    }) {
                        self.info.has_gc = true;
                    }
                }
            }
        }
        let group_start = self.info.types.len() as u32;
        let prior_ids = self.info.type_canonical.clone();
        let ids = wasm_gc::canonicalize_group(group_start, &defs, &prior_ids)
            .ok_or_else(|| WasmError::Unsupported("canonicalização GC".to_string()))?;
        for (def, id) in defs.iter().zip(ids) {
            match &def.kind {
                ModuleTypeKind::Func { params, results } => {
                    let conv = |vals: &[ModuleVal]| {
                        vals.iter()
                            .map(|val| JitType::from_module_val(*val))
                            .collect::<Vec<_>>()
                    };
                    self.info.types.push(Some(FuncSig {
                        params: conv(params),
                        results: conv(results),
                    }));
                }
                _ => self.info.types.push(None),
            }
            self.info.type_canonical.push(id);
        }
        // Concreto de função em assinatura vira ConcreteFunc
        // (só agora o grupo inteiro é conhecido).
        for index in group_start as usize..self.info.types.len() {
            if let Some(Some(sig)) = self.info.types.get(index).cloned() {
                let resolve = |vals: &[JitType]| {
                    vals.iter()
                        .map(|ty| self.info.resolve_concrete(*ty))
                        .collect::<Vec<_>>()
                };
                self.info.types[index] = Some(FuncSig {
                    params: resolve(&sig.params),
                    results: resolve(&sig.results),
                });
            }
        }
        Ok(())
    }

    fn declare_func_import(
        &mut self,
        index: TypeIndex,
        module: &'data str,
        field: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.func_types.len())?;
        let func_index = self.info.func_types.len() as u32;
        self.info.func_types.push(index.as_u32());
        self.info
            .imports
            .push((module.to_string(), field.to_string()));
        self.info.num_imported_funcs = self.info.imports.len();
        self.info.all_imports.push(ImportInfo::Func {
            module: module.to_string(),
            name: field.to_string(),
            func_index,
        });
        Ok(())
    }

    fn declare_table_import(
        &mut self,
        table: Table,
        module: &'data str,
        field: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.tables.len())?;
        if table.minimum as usize > self.limits.max_table_elements {
            return Err(WasmError::Unsupported(
                "tabela importada acima do limite".to_string(),
            ));
        }
        let elem = self.info.resolve_concrete(JitType::from_ref(table.wasm_ty));
        if elem.is_gc_ref() {
            self.info.has_gc = true;
        }
        let table_index = self.info.tables.len() as u32;
        self.info.tables.push(TableInfo {
            minimum: table.minimum,
            maximum: table.maximum,
            elem,
            imported: true,
            init: None,
        });
        self.info.all_imports.push(ImportInfo::Table {
            module: module.to_string(),
            name: field.to_string(),
            table_index,
        });
        Ok(())
    }

    fn declare_memory_import(
        &mut self,
        memory: Memory,
        module: &'data str,
        field: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.memories.len())?;
        if memory.page_size_log2 != 16 {
            return Err(WasmError::Unsupported("custom-page-sizes".to_string()));
        }
        // Aceita shared ou não: a elegibilidade final é da
        // instanciação (import não-shared, ou handle incompatível,
        // = fallback wasmi lá — o tipo declarado sozinho não diz
        // se o JS vai fornecer uma memória shared). Caps que já dá
        // p/ decidir aqui: shared exige maximum (spec) e maximum
        // acima do cap do host nunca instancia no JIT.
        if memory.shared {
            let maximum = memory
                .maximum
                .ok_or_else(|| WasmError::Unsupported("memória shared sem maximum".to_string()))?;
            let maximum_bytes = maximum.checked_mul(PAGE_BYTES).ok_or_else(|| {
                WasmError::Unsupported("memória shared fora de faixa".to_string())
            })?;
            if maximum_bytes > self.limits.max_memory_bytes as u64 {
                return Err(WasmError::Unsupported(
                    "memória shared: maximum acima do limite".to_string(),
                ));
            }
        }
        let memory_index = self.info.memories.len() as u32;
        self.info.memories.push(MemoryInfo {
            minimum: memory.minimum,
            maximum: memory.maximum,
            shared: memory.shared,
            memory64: memory.memory64,
            imported: true,
        });
        self.info.num_imported_memories = self
            .info
            .memories
            .iter()
            .filter(|memory| memory.imported)
            .count();
        self.info.all_imports.push(ImportInfo::Memory {
            module: module.to_string(),
            name: field.to_string(),
            memory_index,
        });
        Ok(())
    }

    fn declare_global_import(
        &mut self,
        global: Global,
        module: &'data str,
        field: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.globals.len())?;
        let ty = self
            .info
            .resolve_concrete(JitType::from_wasm(global.wasm_ty).unwrap_or(JitType::I32));
        if ty.is_gc_ref() {
            self.info.has_gc = true;
        }
        let global_index = self.info.globals.len() as u32;
        self.info.globals.push(GlobalInfo {
            ty,
            mutable: global.mutability,
            init: None,
            imported: true,
        });
        self.info.all_imports.push(ImportInfo::Global {
            module: module.to_string(),
            name: field.to_string(),
            global_index,
        });
        Ok(())
    }

    fn declare_tag_import(
        &mut self,
        tag: cranelift_wasm::Tag,
        module: &'data str,
        field: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.tags.len())?;
        let tag_index = self.info.tags.len() as u32;
        self.info.tags.push(TagInfo {
            type_index: tag.ty.as_u32(),
            imported: true,
        });
        self.info.num_imported_tags = self.info.tags.iter().filter(|tag| tag.imported).count();
        self.info.all_imports.push(ImportInfo::Tag {
            module: module.to_string(),
            name: field.to_string(),
            tag_index,
        });
        Ok(())
    }

    fn declare_tag(&mut self, tag: cranelift_wasm::Tag) -> WasmResult<()> {
        self.check_count(self.info.tags.len())?;
        self.info.tags.push(TagInfo {
            type_index: tag.ty.as_u32(),
            imported: false,
        });
        Ok(())
    }

    fn declare_tag_export(
        &mut self,
        tag_index: cranelift_wasm::TagIndex,
        name: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.exports.len())?;
        self.info
            .exports
            .push((name.to_string(), ExportKind::Tag, tag_index.as_u32()));
        Ok(())
    }

    fn declare_func_type(&mut self, index: TypeIndex) -> WasmResult<()> {
        self.check_count(self.info.func_types.len())?;
        self.info.func_types.push(index.as_u32());
        Ok(())
    }

    fn declare_table(
        &mut self,
        table: Table,
        init: Option<cranelift_wasm::ConstExpr>,
    ) -> WasmResult<()> {
        self.check_count(self.info.tables.len())?;
        if table.minimum as usize > self.limits.max_table_elements {
            return Err(WasmError::Unsupported(
                "tabela inicial acima do limite".to_string(),
            ));
        }
        let elem = self.info.resolve_concrete(JitType::from_ref(table.wasm_ty));
        if elem.is_gc_ref() {
            self.info.has_gc = true;
        }
        self.info.tables.push(TableInfo {
            minimum: table.minimum,
            maximum: table.maximum,
            elem,
            imported: false,
            init,
        });
        Ok(())
    }

    fn declare_memory(&mut self, memory: Memory) -> WasmResult<()> {
        self.check_count(self.info.memories.len())?;
        if memory.page_size_log2 != 16 {
            return Err(WasmError::Unsupported("custom-page-sizes".to_string()));
        }
        let initial_bytes = memory
            .minimum
            .checked_mul(PAGE_BYTES)
            .ok_or_else(|| WasmError::Unsupported("memória inicial fora de faixa".to_string()))?;
        if initial_bytes > self.limits.max_memory_bytes as u64 {
            return Err(WasmError::Unsupported(
                "memória inicial acima do limite".to_string(),
            ));
        }
        if memory.shared {
            // Shared de verdade: maximum é obrigatório (a validação
            // já impõe; sem ele, Unsupported declarado) e a reserva
            // é o maximum inteiro — acima do cap não há tradução
            // single-thread silenciosa: Unsupported (a integração
            // transforma em CompileError p/ módulo shared).
            let maximum = memory
                .maximum
                .ok_or_else(|| WasmError::Unsupported("memória shared sem maximum".to_string()))?;
            let maximum_bytes = maximum.checked_mul(PAGE_BYTES).ok_or_else(|| {
                WasmError::Unsupported("memória shared fora de faixa".to_string())
            })?;
            if maximum_bytes > self.limits.max_memory_bytes as u64 {
                return Err(WasmError::Unsupported(
                    "memória shared: maximum acima do limite".to_string(),
                ));
            }
        }
        self.info.memories.push(MemoryInfo {
            minimum: memory.minimum,
            maximum: memory.maximum,
            shared: memory.shared,
            memory64: memory.memory64,
            imported: false,
        });
        Ok(())
    }

    fn declare_global(
        &mut self,
        global: Global,
        init: cranelift_wasm::ConstExpr,
    ) -> WasmResult<()> {
        self.check_count(self.info.globals.len())?;
        let ty = self
            .info
            .resolve_concrete(JitType::from_wasm(global.wasm_ty).unwrap_or(JitType::I32));
        if ty.is_gc_ref() {
            self.info.has_gc = true;
        }
        self.info.globals.push(GlobalInfo {
            ty,
            mutable: global.mutability,
            init: Some(init),
            imported: false,
        });
        Ok(())
    }

    fn declare_func_export(&mut self, func_index: FuncIndex, name: &'data str) -> WasmResult<()> {
        self.check_count(self.info.exports.len())?;
        self.info
            .exports
            .push((name.to_string(), ExportKind::Func, func_index.as_u32()));
        Ok(())
    }

    fn declare_table_export(
        &mut self,
        table_index: TableIndex,
        name: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.exports.len())?;
        self.info
            .exports
            .push((name.to_string(), ExportKind::Table, table_index.as_u32()));
        Ok(())
    }

    fn declare_memory_export(
        &mut self,
        memory_index: MemoryIndex,
        name: &'data str,
    ) -> WasmResult<()> {
        self.check_count(self.info.exports.len())?;
        self.info
            .exports
            .push((name.to_string(), ExportKind::Memory, memory_index.as_u32()));
        Ok(())
    }

    fn declare_global_export(
        &mut self,
        global_index: GlobalIndex,
        name: &'data str,
    ) -> WasmResult<()> {
        // Global GC/exn exportado: storage compartilhado real
        // (só-JIT). funcref/externref exportados mantêm o
        // comportamento anterior (fallback wasmi) p/ não perder
        // identidade pelo shadow.
        if let Some(global) = self.info.globals.get(global_index.as_u32() as usize) {
            if matches!(
                global.ty,
                JitType::Ref(RefKind::Func)
                    | JitType::Ref(RefKind::Extern)
                    | JitType::Ref(RefKind::ConcreteFunc { .. })
            ) {
                return Err(WasmError::Unsupported(
                    "global funcref/externref exportado".to_string(),
                ));
            }
        }
        self.check_count(self.info.exports.len())?;
        self.info
            .exports
            .push((name.to_string(), ExportKind::Global, global_index.as_u32()));
        Ok(())
    }

    fn declare_start_func(&mut self, index: FuncIndex) -> WasmResult<()> {
        self.info.start = Some(index.as_u32());
        Ok(())
    }

    fn declare_table_elements(
        &mut self,
        table_index: TableIndex,
        offset: cranelift_wasm::ConstExpr,
        elements: Vec<cranelift_wasm::ConstExpr>,
    ) -> WasmResult<()> {
        self.check_count(self.info.elem_segments.len())?;
        self.elem_items_total = self.elem_items_total.saturating_add(elements.len());
        self.check_count(self.elem_items_total)?;
        self.info.elem_segments.push(None);
        self.info
            .elem_active
            .push((table_index.as_u32(), offset, elements));
        Ok(())
    }

    fn declare_passive_element(
        &mut self,
        _index: cranelift_wasm::ElemIndex,
        ty: cranelift_wasm::WasmRefType,
        elements: Vec<cranelift_wasm::ConstExpr>,
    ) -> WasmResult<()> {
        self.check_count(self.info.elem_segments.len())?;
        self.elem_items_total = self.elem_items_total.saturating_add(elements.len());
        self.check_count(self.elem_items_total)?;
        let elem = self.info.resolve_concrete(JitType::from_ref(ty));
        if elem.is_gc_ref() {
            self.info.has_gc = true;
        }
        self.info.elem_segments.push(Some((elem, elements)));
        Ok(())
    }

    fn declare_elements(&mut self, elements: Vec<cranelift_wasm::ConstExpr>) -> WasmResult<()> {
        self.check_count(self.info.elem_segments.len())?;
        self.elem_items_total = self.elem_items_total.saturating_add(elements.len());
        self.check_count(self.elem_items_total)?;
        self.info.elem_segments.push(None);
        Ok(())
    }

    fn declare_passive_data(
        &mut self,
        _index: cranelift_wasm::DataIndex,
        data: &'data [u8],
    ) -> WasmResult<()> {
        self.check_count(self.info.data_segments.len())?;
        self.info.data_segments.push(Some(data.to_vec()));
        Ok(())
    }

    fn define_function_body(
        &mut self,
        mut validator: wasmparser::FuncValidator<wasmparser::ValidatorResources>,
        body: wasmparser::FunctionBody<'data>,
    ) -> WasmResult<()> {
        if self.collect_only {
            validator.validate(&body)?;
            return Ok(());
        }
        let func_index = self.info.num_imported_funcs + self.bodies.len();
        let sig = self
            .info
            .func_sig(func_index)
            .cloned()
            .ok_or_else(|| WasmError::Unsupported("função sem tipo".to_string()))?;
        let mut func = ir::Function::with_name_signature(
            ir::UserFuncName::user(0, func_index as u32),
            wasm_signature(&sig, self.config),
        );
        let mut translator = self.translator.take().unwrap_or_else(FuncTranslator::new);
        let result = {
            let mut environ = FuncEnviron {
                info: &self.info,
                config: self.config,
                heaps: PrimaryMap::new(),
                func_sig: sig.clone(),
            };
            translator.translate_body(&mut validator, body, &mut func, &mut environ)
        };
        self.translator = Some(translator);
        result?;
        // Segunda trava CVE: tamanho real do CLIF antes do codegen
        // (o orçamento prévio é a primeira; isto pega expansão
        // inesperada do lowering). Acima -> fallback wasmi.
        if func.dfg.num_values() > MAX_CLIF_VALUES
            || func.dfg.num_insts() > MAX_CLIF_INSTS
            || func.dfg.num_blocks() > MAX_CLIF_BLOCKS
        {
            return Err(WasmError::Unsupported("CLIF acima do cap CVE".to_string()));
        }
        self.bodies.push(func);
        Ok(())
    }

    fn declare_data_initialization(
        &mut self,
        memory_index: MemoryIndex,
        offset: cranelift_wasm::ConstExpr,
        data: &'data [u8],
    ) -> WasmResult<()> {
        self.check_count(self.info.data_segments.len())?;
        self.info.data_segments.push(None);
        self.info
            .data_active
            .push((memory_index.as_u32(), offset, data.to_vec()));
        Ok(())
    }

    fn wasm_features(&self) -> wasmparser::WasmFeatures {
        wasm_features()
    }
}

/// Assinatura CLIF de função WASM: params + vmctx (Tail conv p/
/// `return_call` funcionar; chamada normal p/ função Tail é o
/// caminho do wasmtime).
fn wasm_signature(sig: &FuncSig, _config: TargetFrontendConfig) -> ir::Signature {
    let mut signature = ir::Signature::new(CallConv::Tail);
    for param in &sig.params {
        signature.params.push(ir::AbiParam::new(param.clif()));
    }
    signature.params.push(ir::AbiParam::special(
        ir::types::I64,
        ir::ArgumentPurpose::VMContext,
    ));
    for result in &sig.results {
        signature.returns.push(ir::AbiParam::new(result.clif()));
    }
    signature
}

// ---------------------------------------------------------------------------
// Ambiente de tradução de função (ABI vmctx)
// ---------------------------------------------------------------------------

struct FuncEnviron<'a> {
    info: &'a ModuleInfo,
    config: TargetFrontendConfig,
    heaps: PrimaryMap<Heap, HeapData>,
    /// Assinatura da função corrente (resultados default EH).
    func_sig: FuncSig,
}

impl FuncEnviron<'_> {
    /// Tabela importada pode crescer/reallocar no exportador
    /// durante call (host ou outra instância): ressincroniza o
    /// slot {base,len} antes de qualquer table.get inline.
    /// Módulo sem tabela importada não paga nada (fib intacto).
    fn sync_tables_after_call(&self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        if self.info.tables.iter().any(|table| table.imported) {
            self.libcall(&mut builder.cursor(), lib::SYNC_TABLES, &[], true)?;
        }
        Ok(())
    }

    fn vmctx(&self, func: &ir::Function) -> WasmResult<ir::Value> {
        func.special_param(ir::ArgumentPurpose::VMContext)
            .ok_or_else(|| WasmError::Unsupported("sem vmctx".to_string()))
    }

    fn load_ctx(&self, builder: &mut FuncCursor, offset: i32) -> WasmResult<ir::Value> {
        let vmctx = self.vmctx(builder.func)?;
        Ok(builder
            .ins()
            .load(ir::types::I64, ir::MemFlagsData::trusted(), vmctx, offset))
    }

    fn store_ctx(&self, builder: &mut FuncCursor, offset: i32, value: ir::Value) -> WasmResult<()> {
        let vmctx = self.vmctx(builder.func)?;
        builder
            .ins()
            .store(ir::MemFlagsData::trusted(), value, vmctx, offset);
        Ok(())
    }

    /// Chama libcall da tabela do vmctx (assinatura só i64).
    fn libcall(
        &self,
        builder: &mut FuncCursor,
        index: usize,
        args: &[ir::Value],
        returns: bool,
    ) -> WasmResult<Option<ir::Value>> {
        let vmctx = self.vmctx(builder.func)?;
        let fn_ptr = builder.ins().load(
            ir::types::I64,
            ir::MemFlagsData::trusted(),
            vmctx,
            hdr::LIBCALLS + (index * 8) as i32,
        );
        let mut signature = ir::Signature::new(self.config.default_call_conv);
        signature.params.push(ir::AbiParam::new(ir::types::I64));
        for _ in args {
            signature.params.push(ir::AbiParam::new(ir::types::I64));
        }
        if returns {
            signature.returns.push(ir::AbiParam::new(ir::types::I64));
        }
        let sig_ref = builder.func.import_signature(signature);
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(vmctx);
        call_args.extend_from_slice(args);
        let call = builder.ins().call_indirect(sig_ref, fn_ptr, &call_args);
        let results = builder.func.dfg.inst_results(call);
        Ok(results.first().copied())
    }

    /// Libcall que devolve status (0 ok); trap fixo se != 0.
    fn libcall_status(
        &self,
        builder: &mut FuncCursor,
        index: usize,
        args: &[ir::Value],
        trap: ir::TrapCode,
    ) -> WasmResult<()> {
        let status = self
            .libcall(builder, index, args, true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        builder.ins().trapnz(status, trap);
        Ok(())
    }

    fn to_i64(&self, builder: &mut FuncCursor, value: ir::Value) -> ir::Value {
        if builder.func.dfg.value_type(value) == ir::types::I32 {
            builder.ins().uextend(ir::types::I64, value)
        } else {
            value
        }
    }

    fn convert_from_i64(
        &self,
        builder: &mut FuncCursor,
        value: ir::Value,
        index64: bool,
    ) -> ir::Value {
        if index64 {
            value
        } else {
            builder.ins().ireduce(ir::types::I32, value)
        }
    }

    fn const_i64(&self, builder: &mut FuncCursor, value: u64) -> ir::Value {
        builder.ins().iconst(ir::types::I64, value as i64)
    }

    /// Checagens de call_indirect + endereço do elemento.
    /// Devolve (code_ptr, callee_vmctx).
    fn table_element(
        &self,
        builder: &mut FuncCursor,
        table_index: TableIndex,
        sig_index: TypeIndex,
        callee: ir::Value,
    ) -> WasmResult<(ir::Value, ir::Value)> {
        let layout = self.info.layout();
        let table_off = layout.table_off(table_index.as_u32() as usize);
        let base = self.load_ctx(builder, table_off)?;
        let length = self.load_ctx(builder, table_off + 8)?;
        let index = self.to_i64(builder, callee);
        let oob = builder.ins().icmp(
            ir::condcodes::IntCC::UnsignedGreaterThanOrEqual,
            index,
            length,
        );
        builder
            .ins()
            .trapnz(oob, cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS);
        let offset = builder.ins().ishl_imm_s(index, 5);
        let elem = builder.ins().iadd(base, offset);
        let flags = ir::MemFlagsData::trusted();
        let code_ptr = builder.ins().load(ir::types::I64, flags, elem, 0);
        let is_null = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, code_ptr, 0);
        builder
            .ins()
            .trapnz(is_null, cranelift_wasm::trap::INDIRECT_CALL_TO_NULL);
        let sig_id = builder.ins().load(ir::types::I64, flags, elem, 16);
        let expected = self.info.canonical_sig(sig_index.as_u32()) as i64;
        let mismatch = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::NotEqual, sig_id, expected);
        builder
            .ins()
            .trapnz(mismatch, cranelift_wasm::trap::BAD_SIGNATURE);
        let callee_ctx = builder.ins().load(ir::types::I64, flags, elem, 8);
        Ok((code_ptr, callee_ctx))
    }

    /// Resolve `call_ref`: funcref interno (func_index+1, 0=null)
    /// p/ (code_ptr, callee_vmctx) com trap de null e de assinatura
    /// divergente (defesa: o tipo estático já garante, mas a
    /// codificação pode vir de tabela/global/fronteira).
    fn resolve_call_ref(
        &self,
        builder: &mut FuncCursor,
        sig_index: TypeIndex,
        callee: ir::Value,
    ) -> WasmResult<(ir::Value, ir::Value)> {
        let expected = self.const_i64(builder, self.info.canonical_sig(sig_index.as_u32()));
        let code_ptr = self
            .libcall(builder, lib::CALL_REF_RESOLVE, &[callee, expected], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        let is_null = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, code_ptr, 0);
        builder
            .ins()
            .trapnz(is_null, cranelift_wasm::trap::NULL_REFERENCE);
        let bad_sig = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, code_ptr, 1);
        builder
            .ins()
            .trapnz(bad_sig, cranelift_wasm::trap::BAD_SIGNATURE);
        let callee_ctx = self.load_ctx(builder, hdr::CALL_REF_CTX)?;
        Ok((code_ptr, callee_ctx))
    }

    fn depth_adjust(&self, builder: &mut FuncCursor, delta: i64) -> WasmResult<()> {
        let depth = self.load_ctx(builder, hdr::DEPTH)?;
        let next = builder.ins().iadd_imm_s(depth, delta);
        self.store_ctx(builder, hdr::DEPTH, next)?;
        if delta > 0 {
            let limit = self.load_ctx(builder, hdr::DEPTH_LIMIT)?;
            let over = builder
                .ins()
                .icmp(ir::condcodes::IntCC::SignedGreaterThan, next, limit);
            builder.ins().trapnz(over, ir::TrapCode::STACK_OVERFLOW);
        }
        Ok(())
    }
    /// Libcall GC genérica com trap por status (GC_STATUS).
    fn gc_libcall(
        &self,
        builder: &mut FunctionBuilder,
        op: u64,
        args: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        let mut call_args = Vec::with_capacity(6);
        call_args.push(self.const_i64(&mut builder.cursor(), op));
        call_args.extend_from_slice(args);
        while call_args.len() < 6 {
            call_args.push(self.const_i64(&mut builder.cursor(), 0));
        }
        let result = self
            .libcall(&mut builder.cursor(), lib::GC_OP, &call_args, true)?
            .ok_or_else(|| WasmError::Unsupported("libcall GC sem retorno".to_string()))?;
        let status = self.load_ctx(&mut builder.cursor(), hdr::GC_STATUS)?;
        for (code, trap) in [
            (1, cranelift_wasm::trap::NULL_REFERENCE),
            (2, cranelift_wasm::trap::ARRAY_OUT_OF_BOUNDS),
            (3, cranelift_wasm::trap::CAST_FAILURE),
            (4, cranelift_wasm::trap::GC_OUT_OF_MEMORY),
            (5, cranelift_wasm::trap::NULL_REFERENCE),
        ] {
            let hit = builder
                .ins()
                .icmp_imm_s(ir::condcodes::IntCC::Equal, status, code);
            builder.ins().trapnz(hit, trap);
        }
        Ok(result)
    }

    fn canon_id(&self, type_index: u32) -> WasmResult<u64> {
        self.info
            .type_canonical
            .get(type_index as usize)
            .copied()
            .ok_or_else(|| WasmError::Unsupported("tipo GC desconhecido".to_string()))
    }

    fn stored_def(&self, type_index: u32) -> WasmResult<wasm_gc::StoredDef> {
        let id = self.canon_id(type_index)?;
        wasm_gc::stored_def(id)
            .ok_or_else(|| WasmError::Unsupported("definição GC ausente".to_string()))
    }

    fn null_check(&self, builder: &mut FunctionBuilder, value: ir::Value) {
        let is_null = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, value, 0);
        builder
            .ins()
            .trapnz(is_null, cranelift_wasm::trap::NULL_REFERENCE);
    }

    /// Load de campo GC (packed com extensão) em `base + offset`.
    fn gc_load(
        &self,
        builder: &mut FunctionBuilder,
        base: ir::Value,
        offset: i32,
        field: &StoredField,
        signed: bool,
    ) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        match field.storage {
            StoredStorage::I8 => {
                let raw = builder.ins().load(ir::types::I8, flags, base, offset);
                if signed {
                    builder.ins().sextend(ir::types::I32, raw)
                } else {
                    builder.ins().uextend(ir::types::I32, raw)
                }
            }
            StoredStorage::I16 => {
                let raw = builder.ins().load(ir::types::I16, flags, base, offset);
                if signed {
                    builder.ins().sextend(ir::types::I32, raw)
                } else {
                    builder.ins().uextend(ir::types::I32, raw)
                }
            }
            StoredStorage::Val(val) => {
                let ty = match val {
                    StoredVal::I32 => ir::types::I32,
                    StoredVal::I64 | StoredVal::Ref { .. } => ir::types::I64,
                    StoredVal::F32 => ir::types::F32,
                    StoredVal::F64 => ir::types::F64,
                    StoredVal::V128 => ir::types::I8X16,
                };
                builder.ins().load(ty, flags, base, offset)
            }
        }
    }

    fn gc_store(
        &self,
        builder: &mut FunctionBuilder,
        base: ir::Value,
        offset: i32,
        field: &StoredField,
        value: ir::Value,
    ) {
        let flags = ir::MemFlagsData::trusted();
        let value = match field.storage {
            StoredStorage::I8 => builder.ins().ireduce(ir::types::I8, value),
            StoredStorage::I16 => builder.ins().ireduce(ir::types::I16, value),
            StoredStorage::Val(_) => value,
        };
        builder.ins().store(flags, value, base, offset);
    }

    /// `array.fill`/`array.new`: valor escalar em bits ou v128
    /// via slot de stack (ponteiro p/ 16 bytes).
    fn gc_array_fill(
        &self,
        builder: &mut FunctionBuilder,
        array: ir::Value,
        dst: ir::Value,
        value: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        if builder.func.dfg.value_type(value) == ir::types::I8X16 {
            let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
                ir::StackSlotKind::ExplicitSlot,
                16,
                4,
            ));
            let ptr = builder.ins().stack_addr(ir::types::I64, slot, 0);
            builder
                .ins()
                .store(ir::MemFlagsData::trusted(), value, ptr, 0);
            self.gc_libcall(builder, gc_op::ARRAY_FILL_V128, &[array, dst, ptr, len])?;
            return Ok(());
        }
        let bits = match builder.func.dfg.value_type(value) {
            ir::types::I32 => builder.ins().uextend(ir::types::I64, value),
            ir::types::F32 => {
                let raw = builder
                    .ins()
                    .bitcast(ir::types::I32, ir::MemFlagsData::new(), value);
                builder.ins().uextend(ir::types::I64, raw)
            }
            ir::types::F64 => builder
                .ins()
                .bitcast(ir::types::I64, ir::MemFlagsData::new(), value),
            _ => value,
        };
        self.gc_libcall(builder, gc_op::ARRAY_FILL, &[array, dst, bits, len])?;
        Ok(())
    }

    /// Endereço do elemento de array com null+bounds check.
    fn array_elem_addr(
        &self,
        builder: &mut FunctionBuilder,
        array: ir::Value,
        index: ir::Value,
        first: usize,
        stride: usize,
    ) -> ir::Value {
        self.null_check(builder, array);
        let len = builder.ins().load(
            ir::types::I32,
            ir::MemFlagsData::trusted(),
            array,
            wasm_gc::ARRAY_LEN_OFFSET as i32,
        );
        let oob = builder
            .ins()
            .icmp(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, index, len);
        builder
            .ins()
            .trapnz(oob, cranelift_wasm::trap::ARRAY_OUT_OF_BOUNDS);
        let index64 = builder.ins().uextend(ir::types::I64, index);
        let scaled = if stride == 1 {
            index64
        } else if stride.is_power_of_two() {
            builder
                .ins()
                .ishl_imm_s(index64, stride.trailing_zeros() as i64)
        } else {
            let stride_val = self.const_i64(&mut builder.cursor(), stride as u64);
            builder.ins().imul(index64, stride_val)
        };
        let base = builder.ins().iadd_imm_s(array, first as i64);
        builder.ins().iadd(base, scaled)
    }
}

impl TypeConvert for FuncEnviron<'_> {}

impl TargetEnvironment for FuncEnviron<'_> {
    fn target_config(&self) -> TargetFrontendConfig {
        self.config
    }
    fn heap_access_spectre_mitigation(&self) -> bool {
        false
    }
    fn reference_type(&self, ty: WasmHeapType) -> (ir::Type, bool) {
        let needs_map = match ty {
            WasmHeapType::Func
            | WasmHeapType::NoFunc
            | WasmHeapType::Exn
            | WasmHeapType::NoExn
            | WasmHeapType::Extern
            | WasmHeapType::NoExtern => false,
            WasmHeapType::Concrete(index) => {
                !matches!(self.info.types.get(index as usize), Some(Some(_)))
            }
            _ => true,
        };
        (self.pointer_type(), needs_map)
    }
}

impl FuncEnvironment for FuncEnviron<'_> {
    fn param_needs_stack_map(&self, _signature: &ir::Signature, index: usize) -> bool {
        self.func_sig
            .params
            .get(index)
            .is_some_and(|ty| ty.is_gc_ref())
    }

    fn val_needs_stack_map(&self, ty: wasmparser::ValType) -> bool {
        match ty {
            wasmparser::ValType::Ref(rt) => {
                let converted = JitType::from_wasm(cranelift_wasm::WasmValType::Ref(
                    cranelift_wasm::WasmRefType {
                        nullable: rt.is_nullable(),
                        heap_type: self.convert_heap_type(rt.heap_type()),
                    },
                ));
                converted
                    .map(|ty| self.info.resolve_concrete(ty).is_gc_ref())
                    .unwrap_or(false)
            }
            _ => false,
        }
    }
    fn sig_ref_result_needs_stack_map(&self, _sig_ref: ir::SigRef, _index: usize) -> bool {
        false
    }
    fn func_ref_result_needs_stack_map(
        &self,
        _func: &ir::Function,
        _func_ref: ir::FuncRef,
        _index: usize,
    ) -> bool {
        false
    }

    fn make_global(
        &mut self,
        func: &mut ir::Function,
        index: GlobalIndex,
    ) -> WasmResult<cranelift_wasm::GlobalVariable> {
        let global = self
            .info
            .globals
            .get(index.as_u32() as usize)
            .ok_or_else(|| WasmError::Unsupported("global desconhecido".to_string()))?;
        let exported = self
            .info
            .exports
            .iter()
            .any(|(_, kind, idx)| *kind == ExportKind::Global && *idx == index.as_u32());
        if global.imported || (exported && matches!(global.ty, JitType::Ref(_))) {
            return Ok(cranelift_wasm::GlobalVariable::Custom);
        }
        let vmctx = self.vmctx(func)?;
        Ok(cranelift_wasm::GlobalVariable::Memory {
            base: vmctx,
            offset: Offset32::new(self.info.layout().global_off(index.as_u32() as usize)),
            ty: global.ty.clif(),
        })
    }

    fn heaps(&self) -> &PrimaryMap<Heap, HeapData> {
        &self.heaps
    }

    fn make_heap(&mut self, _func: &mut ir::Function, index: MemoryIndex) -> WasmResult<Heap> {
        let memory = self
            .info
            .memories
            .get(index.as_u32() as usize)
            .ok_or_else(|| WasmError::Unsupported("memória desconhecida".to_string()))?;
        let layout = self.info.layout();
        let off = layout.memory_off(index.as_u32() as usize);
        // Base/bound relidos do vmctx a cada acesso (sem `readonly`):
        // mudam com grow e através de imports JS; cachear entre
        // chamadas seria incorreto. O codegen 0.13x não baixa mais
        // `symbol_value` de GlobalValue VMContext/Load.
        Ok(self.heaps.push(HeapData {
            base_offset: off,
            min_size: 0,
            max_size: None,
            // Guard 0: bounds check explícito sempre (trap preciso,
            // sem depender de segfault na guard page).
            offset_guard_size: 0,
            // Shared (definida ou importada declarada shared):
            // slot off+8 guarda ponteiro p/ a célula atômica de
            // comprimento, bound relido atomicamente a cada
            // acesso. Regular (definida ou importada, ex.:
            // intrinsics.memory do Kotlin): slot guarda o bound
            // em bytes. Importada NÃO implica shared.
            style: if memory.shared {
                HeapStyle::DynamicShared {
                    bound_ptr_offset: off + 8,
                }
            } else {
                HeapStyle::Dynamic {
                    bound_offset: off + 8,
                }
            },
            index_type: if memory.memory64 {
                ir::types::I64
            } else {
                ir::types::I32
            },
            page_size_log2: 16,
        }))
    }

    fn make_indirect_sig(
        &mut self,
        func: &mut ir::Function,
        index: TypeIndex,
    ) -> WasmResult<ir::SigRef> {
        let sig = self
            .info
            .types
            .get(index.as_u32() as usize)
            .and_then(|sig| sig.as_ref())
            .ok_or_else(|| WasmError::Unsupported("tipo desconhecido".to_string()))?;
        Ok(func.import_signature(wasm_signature(sig, self.config)))
    }

    fn make_direct_func(
        &mut self,
        func: &mut ir::Function,
        index: FuncIndex,
    ) -> WasmResult<ir::FuncRef> {
        let sig = self
            .info
            .func_sig(index.as_u32() as usize)
            .ok_or_else(|| WasmError::Unsupported("função desconhecida".to_string()))?
            .clone();
        let signature = func.import_signature(wasm_signature(&sig, self.config));
        let name =
            ir::ExternalName::User(func.declare_imported_user_function(ir::UserExternalName {
                namespace: 0,
                index: index.as_u32(),
            }));
        Ok(func.import_function(ir::ExtFuncData {
            name,
            signature,
            colocated: true,
            patchable: false,
        }))
    }

    fn translate_call(
        &mut self,
        builder: &mut FunctionBuilder,
        _callee_index: FuncIndex,
        callee: ir::FuncRef,
        call_args: &[ir::Value],
    ) -> WasmResult<ir::Inst> {
        let vmctx = self.vmctx(builder.func)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(vmctx);
        let inst = builder.ins().call(callee, &args);
        self.sync_tables_after_call(builder)?;
        Ok(inst)
    }

    fn translate_call_indirect(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        sig_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<Option<ir::Inst>> {
        let (code_ptr, callee_ctx) =
            self.table_element(&mut builder.cursor(), table_index, sig_index, callee)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(callee_ctx);
        let inst = builder.ins().call_indirect(sig_ref, code_ptr, &args);
        self.sync_tables_after_call(builder)?;
        Ok(Some(inst))
    }

    fn translate_return_call(
        &mut self,
        builder: &mut FunctionBuilder,
        _callee_index: FuncIndex,
        callee: ir::FuncRef,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        self.depth_adjust(&mut builder.cursor(), -1)?;
        let vmctx = self.vmctx(builder.func)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(vmctx);
        builder.ins().return_call(callee, &args);
        Ok(())
    }

    fn translate_return_call_indirect(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        sig_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        let (code_ptr, callee_ctx) =
            self.table_element(&mut builder.cursor(), table_index, sig_index, callee)?;
        self.depth_adjust(&mut builder.cursor(), -1)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(callee_ctx);
        builder.ins().return_call_indirect(sig_ref, code_ptr, &args);
        Ok(())
    }

    fn translate_return_call_ref(
        &mut self,
        builder: &mut FunctionBuilder,
        sig_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<()> {
        let (code_ptr, callee_ctx) =
            self.resolve_call_ref(&mut builder.cursor(), sig_index, callee)?;
        self.depth_adjust(&mut builder.cursor(), -1)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(callee_ctx);
        builder.ins().return_call_indirect(sig_ref, code_ptr, &args);
        Ok(())
    }

    fn translate_call_ref(
        &mut self,
        builder: &mut FunctionBuilder,
        sig_index: TypeIndex,
        sig_ref: ir::SigRef,
        callee: ir::Value,
        call_args: &[ir::Value],
    ) -> WasmResult<ir::Inst> {
        let (code_ptr, callee_ctx) =
            self.resolve_call_ref(&mut builder.cursor(), sig_index, callee)?;
        let mut args = Vec::with_capacity(call_args.len() + 1);
        args.extend_from_slice(call_args);
        args.push(callee_ctx);
        let inst = builder.ins().call_indirect(sig_ref, code_ptr, &args);
        self.sync_tables_after_call(builder)?;
        Ok(inst)
    }

    fn tag_payload_types(&self, tag_index: u32) -> WasmResult<Vec<ir::Type>> {
        let tag = self
            .info
            .tags
            .get(tag_index as usize)
            .ok_or_else(|| WasmError::Unsupported("tag desconhecida".to_string()))?;
        let sig = self
            .info
            .types
            .get(tag.type_index as usize)
            .and_then(|sig| sig.as_ref())
            .ok_or_else(|| WasmError::Unsupported("tipo de tag desconhecido".to_string()))?;
        Ok(sig.params.iter().map(|ty| ty.clif()).collect())
    }

    fn translate_throw(
        &mut self,
        builder: &mut FunctionBuilder,
        tag_index: u32,
        args: &[ir::Value],
    ) -> WasmResult<ir::Value> {
        // Payload empacotado em slots de 16 bytes na stack; a
        // libcall copia p/ a caixa e marca pendente.
        let slot_bytes = (args.len().max(1) * 16) as u32;
        let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
            ir::StackSlotKind::ExplicitSlot,
            slot_bytes,
            4,
        ));
        let payload_ptr = builder.ins().stack_addr(ir::types::I64, slot, 0);
        for (index, value) in args.iter().enumerate() {
            builder.ins().store(
                ir::MemFlagsData::trusted(),
                *value,
                payload_ptr,
                (index * 16) as i32,
            );
        }
        let tag = self.const_i64(&mut builder.cursor(), u64::from(tag_index));
        let exn = self
            .libcall(
                &mut builder.cursor(),
                lib::EXN_THROW,
                &[tag, payload_ptr],
                true,
            )?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        // 0 = cap de caixas vivas (OOM): trap incapturável.
        let oom = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, exn, 0);
        builder.ins().trapnz(oom, ir::TrapCode::STACK_OVERFLOW);
        Ok(exn)
    }

    fn translate_throw_ref(
        &mut self,
        builder: &mut FunctionBuilder,
        exnref: ir::Value,
        incref: bool,
    ) -> WasmResult<ir::Value> {
        let incref_value = self.const_i64(&mut builder.cursor(), u64::from(incref));
        let status = self
            .libcall(
                &mut builder.cursor(),
                lib::EXN_SET_PENDING,
                &[exnref, incref_value],
                true,
            )?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        builder
            .ins()
            .trapnz(status, cranelift_wasm::trap::NULL_REFERENCE);
        Ok(exnref)
    }

    fn exn_pending(&mut self, builder: &mut FunctionBuilder) -> WasmResult<ir::Value> {
        let state = self.load_ctx(&mut builder.cursor(), hdr::EXN_STATE)?;
        Ok(builder
            .ins()
            .load(ir::types::I64, ir::MemFlagsData::trusted(), state, 0))
    }

    fn exn_clear_pending(&mut self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        let state = self.load_ctx(&mut builder.cursor(), hdr::EXN_STATE)?;
        let zero = builder.ins().iconst(ir::types::I64, 0);
        builder
            .ins()
            .store(ir::MemFlagsData::trusted(), zero, state, 0);
        Ok(())
    }

    fn exn_tag_id(
        &mut self,
        builder: &mut FunctionBuilder,
        exn: ir::Value,
    ) -> WasmResult<ir::Value> {
        // Offset da identidade no header da caixa (repr(C)).
        Ok(builder
            .ins()
            .load(ir::types::I64, ir::MemFlagsData::trusted(), exn, 8))
    }

    fn exn_tag_identity(
        &mut self,
        builder: &mut FunctionBuilder,
        tag_index: u32,
    ) -> WasmResult<ir::Value> {
        let layout = self.info.layout();
        self.load_ctx(&mut builder.cursor(), layout.tag_off(tag_index as usize))
    }

    fn exn_payload(
        &mut self,
        builder: &mut FunctionBuilder,
        exn: ir::Value,
        index: usize,
        ty: ir::Type,
    ) -> WasmResult<ir::Value> {
        Ok(builder.ins().load(
            ty,
            ir::MemFlagsData::trusted(),
            exn,
            EXN_PAYLOAD_OFF + (index * 16) as i32,
        ))
    }

    fn exn_release(&mut self, builder: &mut FunctionBuilder, exn: ir::Value) -> WasmResult<()> {
        self.libcall(&mut builder.cursor(), lib::EXN_RELEASE, &[exn], false)?;
        Ok(())
    }

    fn function_default_results(
        &mut self,
        builder: &mut FunctionBuilder,
    ) -> WasmResult<Vec<ir::Value>> {
        let mut defaults = Vec::with_capacity(self.func_sig.results.len());
        for ty in &self.func_sig.results {
            defaults.push(match ty {
                JitType::I32 => builder.ins().iconst(ir::types::I32, 0),
                JitType::I64 | JitType::Ref(_) => builder.ins().iconst(ir::types::I64, 0),
                JitType::F32 => builder.ins().f32const(ir::immediates::Ieee32::with_bits(0)),
                JitType::F64 => builder.ins().f64const(ir::immediates::Ieee64::with_bits(0)),
                JitType::V128 => {
                    let handle = builder.func.dfg.constants.insert([0; 16].to_vec().into());
                    builder.ins().vconst(ir::types::I8X16, handle)
                }
            });
        }
        Ok(defaults)
    }

    fn translate_memory_grow(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
        val: ir::Value,
    ) -> WasmResult<ir::Value> {
        let memory64 = self
            .info
            .memories
            .get(index.as_u32() as usize)
            .map(|memory| memory.memory64)
            .unwrap_or(false);
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let delta = self.to_i64(builder, val);
        let old = self
            .libcall(builder, lib::MEMORY_GROW, &[mem, delta], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        Ok(self.convert_from_i64(builder, old, memory64))
    }

    fn translate_memory_size(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
    ) -> WasmResult<ir::Value> {
        let memory64 = self
            .info
            .memories
            .get(index.as_u32() as usize)
            .map(|memory| memory.memory64)
            .unwrap_or(false);
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let pages = self
            .libcall(builder, lib::MEMORY_SIZE, &[mem], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        Ok(self.convert_from_i64(builder, pages, memory64))
    }

    fn translate_memory_copy(
        &mut self,
        mut pos: FuncCursor,
        src_index: MemoryIndex,
        _src_heap: Heap,
        dst_index: MemoryIndex,
        _dst_heap: Heap,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let dst_mem = self.const_i64(builder, u64::from(dst_index.as_u32()));
        let src_mem = self.const_i64(builder, u64::from(src_index.as_u32()));
        let dst = self.to_i64(builder, dst);
        let src = self.to_i64(builder, src);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::MEMORY_COPY,
            &[dst_mem, src_mem, dst, src, len],
            cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS,
        )
    }

    fn translate_memory_fill(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let dst = self.to_i64(builder, dst);
        let val = self.to_i64(builder, val);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::MEMORY_FILL,
            &[mem, dst, val, len],
            cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS,
        )
    }

    fn translate_memory_init(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
        seg_index: u32,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let seg = self.const_i64(builder, u64::from(seg_index));
        let dst = self.to_i64(builder, dst);
        let src = self.to_i64(builder, src);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::MEMORY_INIT,
            &[mem, seg, dst, src, len],
            cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS,
        )
    }

    fn translate_data_drop(&mut self, mut pos: FuncCursor, seg_index: u32) -> WasmResult<()> {
        let builder = &mut pos;
        let seg = self.const_i64(builder, u64::from(seg_index));
        self.libcall(builder, lib::DATA_DROP, &[seg], false)?;
        Ok(())
    }

    fn translate_table_size(
        &mut self,
        mut pos: FuncCursor,
        index: TableIndex,
    ) -> WasmResult<ir::Value> {
        let builder = &mut pos;
        let table = self.const_i64(builder, u64::from(index.as_u32()));
        let size = self
            .libcall(builder, lib::TABLE_SIZE, &[table], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        Ok(builder.ins().ireduce(ir::types::I32, size))
    }

    fn translate_table_grow(
        &mut self,
        mut pos: FuncCursor,
        table_index: TableIndex,
        delta: ir::Value,
        init_value: ir::Value,
    ) -> WasmResult<ir::Value> {
        let builder = &mut pos;
        let table = self.const_i64(builder, u64::from(table_index.as_u32()));
        let delta = self.to_i64(builder, delta);
        let old = self
            .libcall(builder, lib::TABLE_GROW, &[table, delta, init_value], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        Ok(builder.ins().ireduce(ir::types::I32, old))
    }

    fn translate_table_get(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        index: ir::Value,
    ) -> WasmResult<ir::Value> {
        let table = self.const_i64(&mut builder.cursor(), u64::from(table_index.as_u32()));
        let index = self.to_i64(&mut builder.cursor(), index);
        let value = self
            .libcall(&mut builder.cursor(), lib::TABLE_GET, &[table, index], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        let oob = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, value, -1);
        builder
            .ins()
            .trapnz(oob, cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS);
        Ok(value)
    }

    fn translate_table_set(
        &mut self,
        builder: &mut FunctionBuilder,
        table_index: TableIndex,
        value: ir::Value,
        index: ir::Value,
    ) -> WasmResult<()> {
        let table = self.const_i64(&mut builder.cursor(), u64::from(table_index.as_u32()));
        let index = self.to_i64(&mut builder.cursor(), index);
        self.libcall_status(
            &mut builder.cursor(),
            lib::TABLE_SET,
            &[table, index, value],
            cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS,
        )
    }

    fn translate_table_copy(
        &mut self,
        mut pos: FuncCursor,
        dst_table_index: TableIndex,
        src_table_index: TableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let dst_table = self.const_i64(builder, u64::from(dst_table_index.as_u32()));
        let src_table = self.const_i64(builder, u64::from(src_table_index.as_u32()));
        let dst = self.to_i64(builder, dst);
        let src = self.to_i64(builder, src);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::TABLE_COPY,
            &[dst_table, src_table, dst, src, len],
            cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS,
        )
    }

    fn translate_table_fill(
        &mut self,
        mut pos: FuncCursor,
        table_index: TableIndex,
        dst: ir::Value,
        val: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let table = self.const_i64(builder, u64::from(table_index.as_u32()));
        let dst = self.to_i64(builder, dst);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::TABLE_FILL,
            &[table, dst, val, len],
            cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS,
        )
    }

    fn translate_table_init(
        &mut self,
        mut pos: FuncCursor,
        seg_index: u32,
        table_index: TableIndex,
        dst: ir::Value,
        src: ir::Value,
        len: ir::Value,
    ) -> WasmResult<()> {
        let builder = &mut pos;
        let table = self.const_i64(builder, u64::from(table_index.as_u32()));
        let seg = self.const_i64(builder, u64::from(seg_index));
        let dst = self.to_i64(builder, dst);
        let src = self.to_i64(builder, src);
        let len = self.to_i64(builder, len);
        self.libcall_status(
            builder,
            lib::TABLE_INIT,
            &[table, seg, dst, src, len],
            cranelift_wasm::trap::TABLE_OUT_OF_BOUNDS,
        )
    }

    fn translate_elem_drop(&mut self, mut pos: FuncCursor, seg_index: u32) -> WasmResult<()> {
        let builder = &mut pos;
        let seg = self.const_i64(builder, u64::from(seg_index));
        self.libcall(builder, lib::ELEM_DROP, &[seg], false)?;
        Ok(())
    }

    fn translate_ref_null(
        &mut self,
        mut pos: FuncCursor,
        ty: WasmHeapType,
    ) -> WasmResult<ir::Value> {
        let _ = ty;
        Ok(pos.ins().iconst(self.pointer_type(), 0))
    }

    fn translate_ref_is_null(
        &mut self,
        mut pos: FuncCursor,
        value: ir::Value,
    ) -> WasmResult<ir::Value> {
        let is_null = pos.ins().icmp_imm_s(ir::condcodes::IntCC::Equal, value, 0);
        Ok(pos.ins().uextend(ir::types::I32, is_null))
    }

    fn translate_ref_func(
        &mut self,
        mut pos: FuncCursor,
        func_index: FuncIndex,
    ) -> WasmResult<ir::Value> {
        // Codificação funcref interna: func_index + 1 (0 = null).
        Ok(pos
            .ins()
            .iconst(self.pointer_type(), i64::from(func_index.as_u32()) + 1))
    }

    fn translate_custom_global_get(
        &mut self,
        builder: &mut FunctionBuilder,
        global_index: GlobalIndex,
    ) -> WasmResult<ir::Value> {
        let global = self
            .info
            .globals
            .get(global_index.as_u32() as usize)
            .ok_or_else(|| WasmError::Unsupported("global desconhecido".to_string()))?;
        let index = self.const_i64(&mut builder.cursor(), u64::from(global_index.as_u32()));
        let raw = self
            .libcall(&mut builder.cursor(), lib::GLOBAL_GET, &[index], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        Ok(match global.ty {
            JitType::I32 => builder.ins().ireduce(ir::types::I32, raw),
            JitType::F32 => {
                let bits = builder.ins().ireduce(ir::types::I32, raw);
                builder
                    .ins()
                    .bitcast(ir::types::F32, ir::MemFlagsData::new(), bits)
            }
            JitType::F64 => builder
                .ins()
                .bitcast(ir::types::F64, ir::MemFlagsData::new(), raw),
            JitType::V128 => {
                builder
                    .ins()
                    .load(ir::types::I8X16, ir::MemFlagsData::trusted(), raw, 0)
            }
            _ => raw,
        })
    }

    fn translate_custom_global_set(
        &mut self,
        builder: &mut FunctionBuilder,
        global_index: GlobalIndex,
        val: ir::Value,
    ) -> WasmResult<()> {
        let global = self
            .info
            .globals
            .get(global_index.as_u32() as usize)
            .ok_or_else(|| WasmError::Unsupported("global desconhecido".to_string()))?;
        let index = self.const_i64(&mut builder.cursor(), u64::from(global_index.as_u32()));
        if matches!(global.ty, JitType::V128) {
            let ptr = self
                .libcall(&mut builder.cursor(), lib::GLOBAL_GET, &[index], true)?
                .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
            builder
                .ins()
                .store(ir::MemFlagsData::trusted(), val, ptr, 0);
            return Ok(());
        }
        let raw = match global.ty {
            JitType::I32 => builder.ins().uextend(ir::types::I64, val),
            JitType::F32 => {
                let bits = builder
                    .ins()
                    .bitcast(ir::types::I32, ir::MemFlagsData::new(), val);
                builder.ins().uextend(ir::types::I64, bits)
            }
            JitType::F64 => builder
                .ins()
                .bitcast(ir::types::I64, ir::MemFlagsData::new(), val),
            _ => val,
        };
        self.libcall(&mut builder.cursor(), lib::GLOBAL_SET, &[index, raw], false)?;
        Ok(())
    }

    fn translate_atomic_wait(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
        addr: ir::Value,
        expected: ir::Value,
        timeout: ir::Value,
    ) -> WasmResult<ir::Value> {
        let size = if pos.func.dfg.value_type(expected) == ir::types::I64 {
            8
        } else {
            4
        };
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let addr = self.to_i64(builder, addr);
        let expected = self.to_i64(builder, expected);
        let size = self.const_i64(builder, size);
        let result = self
            .libcall(
                builder,
                lib::ATOMIC_WAIT,
                &[mem, addr, expected, timeout, size],
                true,
            )?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        let misaligned = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -2);
        builder
            .ins()
            .trapnz(misaligned, cranelift_wasm::trap::HEAP_MISALIGNED);
        let oob = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -1);
        builder
            .ins()
            .trapnz(oob, cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS);
        // -3: deadline da chamada estourou durante o wait.
        let deadline = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -3);
        builder
            .ins()
            .trapnz(deadline, cranelift_wasm::trap::DEADLINE);
        // -4: thread não pode bloquear (main thread).
        let main_thread = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -4);
        builder
            .ins()
            .trapnz(main_thread, cranelift_wasm::trap::ATOMIC_WAIT_MAIN_THREAD);
        Ok(builder.ins().ireduce(ir::types::I32, result))
    }

    fn translate_atomic_notify(
        &mut self,
        mut pos: FuncCursor,
        index: MemoryIndex,
        _heap: Heap,
        addr: ir::Value,
        count: ir::Value,
    ) -> WasmResult<ir::Value> {
        let builder = &mut pos;
        let mem = self.const_i64(builder, u64::from(index.as_u32()));
        let addr = self.to_i64(builder, addr);
        let count = self.to_i64(builder, count);
        let result = self
            .libcall(builder, lib::ATOMIC_NOTIFY, &[mem, addr, count], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        let misaligned = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -2);
        builder
            .ins()
            .trapnz(misaligned, cranelift_wasm::trap::HEAP_MISALIGNED);
        let oob = builder
            .ins()
            .icmp_imm_s(ir::condcodes::IntCC::Equal, result, -1);
        builder
            .ins()
            .trapnz(oob, cranelift_wasm::trap::HEAP_OUT_OF_BOUNDS);
        Ok(builder.ins().ireduce(ir::types::I32, result))
    }

    fn translate_ref_i31(&mut self, mut pos: FuncCursor, val: ir::Value) -> WasmResult<ir::Value> {
        // ((x & 0x7fff_ffff) << 1) | 1 — bit baixo marca i31.
        let wide = pos.ins().uextend(ir::types::I64, val);
        let masked = pos.ins().band_imm_s(wide, 0x7fff_ffff);
        let shifted = pos.ins().ishl_imm_s(masked, 1);
        Ok(pos.ins().bor_imm_s(shifted, 1))
    }

    fn translate_i31_get_s(
        &mut self,
        mut pos: FuncCursor,
        i31ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        let is_null = pos.ins().icmp_imm_s(ir::condcodes::IntCC::Equal, i31ref, 0);
        pos.ins()
            .trapnz(is_null, cranelift_wasm::trap::NULL_REFERENCE);
        let shifted = pos.ins().ishl_imm_s(i31ref, 32);
        let signed = pos.ins().sshr_imm_s(shifted, 33);
        Ok(pos.ins().ireduce(ir::types::I32, signed))
    }

    fn translate_i31_get_u(
        &mut self,
        mut pos: FuncCursor,
        i31ref: ir::Value,
    ) -> WasmResult<ir::Value> {
        let is_null = pos.ins().icmp_imm_s(ir::condcodes::IntCC::Equal, i31ref, 0);
        pos.ins()
            .trapnz(is_null, cranelift_wasm::trap::NULL_REFERENCE);
        let shifted = pos.ins().ushr_imm_s(i31ref, 1);
        Ok(pos.ins().ireduce(ir::types::I32, shifted))
    }

    fn gc_cast_test(
        &mut self,
        builder: &mut FunctionBuilder,
        value: ir::Value,
        target: cranelift_wasm::WasmRefType,
    ) -> WasmResult<ir::Value> {
        // Alvo canônico: concreto = id; abstrato = código alto.
        let (target_code, concrete) = match target.heap_type {
            WasmHeapType::Concrete(index) => (self.canon_id(index)?, true),
            heap => {
                let abs = match heap {
                    WasmHeapType::Any => AbstractHeap::Any,
                    WasmHeapType::Eq => AbstractHeap::Eq,
                    WasmHeapType::I31 => AbstractHeap::I31,
                    WasmHeapType::Array => AbstractHeap::Array,
                    WasmHeapType::Struct => AbstractHeap::Struct,
                    WasmHeapType::None_ => AbstractHeap::None,
                    WasmHeapType::Extern => AbstractHeap::Extern,
                    WasmHeapType::NoExtern => AbstractHeap::NoExtern,
                    WasmHeapType::Func => AbstractHeap::Func,
                    WasmHeapType::NoFunc => AbstractHeap::NoFunc,
                    WasmHeapType::Exn => AbstractHeap::Exn,
                    WasmHeapType::NoExn => AbstractHeap::NoExn,
                    WasmHeapType::Concrete(_) => unreachable!(),
                };
                (wasm_gc::abstract_target_code(abs), false)
            }
        };
        if !concrete {
            // Abstratos simples inline; struct/array/extern via libcall.
            match target.heap_type {
                WasmHeapType::Any | WasmHeapType::Eq => {
                    let non_null =
                        builder
                            .ins()
                            .icmp_imm_s(ir::condcodes::IntCC::NotEqual, value, 0);
                    let result = builder.ins().uextend(ir::types::I32, non_null);
                    if target.nullable {
                        let one = builder.ins().iconst(ir::types::I32, 1);
                        return Ok(one);
                    }
                    return Ok(result);
                }
                WasmHeapType::I31 => {
                    let low = builder.ins().band_imm_s(value, 1);
                    let result = builder.ins().ireduce(ir::types::I32, low);
                    if target.nullable {
                        let is_null =
                            builder
                                .ins()
                                .icmp_imm_s(ir::condcodes::IntCC::Equal, value, 0);
                        let null_i32 = builder.ins().uextend(ir::types::I32, is_null);
                        return Ok(builder.ins().bor(result, null_i32));
                    }
                    return Ok(result);
                }
                WasmHeapType::None_
                | WasmHeapType::NoFunc
                | WasmHeapType::NoExn
                | WasmHeapType::NoExtern => {
                    let is_null = builder
                        .ins()
                        .icmp_imm_s(ir::condcodes::IntCC::Equal, value, 0);
                    return Ok(builder.ins().uextend(ir::types::I32, is_null));
                }
                _ => {}
            }
        } else {
            // Fast path concreto: id dinâmico igual ao alvo.
            // null/i31 desviam p/ o resultado/libcall sem deref.
            let is_null = builder
                .ins()
                .icmp_imm_s(ir::condcodes::IntCC::Equal, value, 0);
            let low = builder.ins().band_imm_s(value, 1);
            let is_i31 = builder
                .ins()
                .icmp_imm_s(ir::condcodes::IntCC::NotEqual, low, 0);
            let bad = builder.ins().bor(is_null, is_i31);
            let slow_block = builder.create_block();
            let fast_block = builder.create_block();
            let done_block = builder.create_block();
            builder.append_block_param(done_block, ir::types::I32);
            builder.ins().brif(bad, slow_block, &[], fast_block, &[]);
            builder.switch_to_block(fast_block);
            builder.seal_block(fast_block);
            let dyn_id = builder.ins().load(
                ir::types::I64,
                ir::MemFlagsData::trusted(),
                value,
                wasm_gc::TYPE_ID_OFFSET as i32,
            );
            let equal =
                builder
                    .ins()
                    .icmp_imm_s(ir::condcodes::IntCC::Equal, dyn_id, target_code as i64);
            let equal_i32 = builder.ins().uextend(ir::types::I32, equal);
            let check_block = builder.create_block();
            builder.ins().brif(
                equal,
                done_block,
                &[ir::BlockArg::Value(equal_i32)],
                check_block,
                &[],
            );
            builder.switch_to_block(check_block);
            builder.seal_block(check_block);
            builder.ins().jump(slow_block, &[]);
            builder.switch_to_block(slow_block);
            builder.seal_block(slow_block);
            let target_val = self.const_i64(&mut builder.cursor(), target_code);
            let nullable_val = self.const_i64(&mut builder.cursor(), u64::from(target.nullable));
            let slow = self.gc_libcall(
                builder,
                gc_op::CAST_TEST,
                &[value, target_val, nullable_val],
            )?;
            let slow_i32 = builder.ins().ireduce(ir::types::I32, slow);
            builder
                .ins()
                .jump(done_block, &[ir::BlockArg::Value(slow_i32)]);
            builder.switch_to_block(done_block);
            builder.seal_block(done_block);
            return Ok(builder.block_params(done_block)[0]);
        }
        let target_val = self.const_i64(&mut builder.cursor(), target_code);
        let nullable_val = self.const_i64(&mut builder.cursor(), u64::from(target.nullable));
        let result = self.gc_libcall(
            builder,
            gc_op::CAST_TEST,
            &[value, target_val, nullable_val],
        )?;
        Ok(builder.ins().ireduce(ir::types::I32, result))
    }

    fn translate_gc(
        &mut self,
        builder: &mut FunctionBuilder,
        state: &mut cranelift_wasm::FuncTranslationState,
        op: &wasmparser::Operator,
    ) -> WasmResult<()> {
        use wasmparser::Operator as Op;
        match *op {
            Op::RefEq => {
                let b = state.pop1();
                let a = state.pop1();
                let eq = builder.ins().icmp(ir::condcodes::IntCC::Equal, a, b);
                state.push1(builder.ins().uextend(ir::types::I32, eq));
            }
            Op::RefTestNullable { hty } | Op::RefTestNonNull { hty } => {
                let nullable = matches!(op, Op::RefTestNullable { .. });
                let value = state.pop1();
                let target = cranelift_wasm::WasmRefType {
                    nullable,
                    heap_type: self.convert_heap_type(hty),
                };
                let result = self.gc_cast_test(builder, value, target)?;
                state.push1(result);
            }
            Op::RefCastNullable { hty } | Op::RefCastNonNull { hty } => {
                let nullable = matches!(op, Op::RefCastNullable { .. });
                let value = state.pop1();
                let target = cranelift_wasm::WasmRefType {
                    nullable,
                    heap_type: self.convert_heap_type(hty),
                };
                let ok = self.gc_cast_test(builder, value, target)?;
                let failed = builder.ins().icmp_imm_s(ir::condcodes::IntCC::Equal, ok, 0);
                builder
                    .ins()
                    .trapnz(failed, cranelift_wasm::trap::CAST_FAILURE);
                state.push1(value);
            }
            Op::AnyConvertExtern => {
                let value = state.pop1();
                let result = self.gc_libcall(builder, gc_op::ANY_CONVERT_EXTERN, &[value])?;
                state.push1(result);
            }
            Op::ExternConvertAny => {
                let value = state.pop1();
                let result = self.gc_libcall(builder, gc_op::EXTERN_CONVERT_ANY, &[value])?;
                state.push1(result);
            }
            Op::StructNew { struct_type_index } => {
                let def = self.stored_def(struct_type_index)?;
                let StoredKind::Struct { fields } = &def.kind else {
                    return Err(WasmError::Unsupported("struct.new em não-struct".into()));
                };
                let count = fields.len();
                let mut args = Vec::with_capacity(count);
                for _ in 0..count {
                    args.push(state.pop1());
                }
                args.reverse();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(struct_type_index)?);
                // Aloca primeiro: args GC seguem vivos (stack map)
                // através da alocação e são gravados depois.
                let object = self.gc_libcall(builder, gc_op::ALLOC_STRUCT, &[id])?;
                let (offsets, _) = wasm_gc::struct_layout(fields);
                for (field, (offset, value)) in fields.iter().zip(offsets.iter().zip(args)) {
                    self.gc_store(builder, object, *offset as i32, field, value);
                }
                state.push1(object);
            }
            Op::StructNewDefault { struct_type_index } => {
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(struct_type_index)?);
                let object = self.gc_libcall(builder, gc_op::ALLOC_STRUCT, &[id])?;
                state.push1(object);
            }
            Op::StructGet {
                struct_type_index,
                field_index,
            }
            | Op::StructGetS {
                struct_type_index,
                field_index,
            }
            | Op::StructGetU {
                struct_type_index,
                field_index,
            } => {
                let signed = matches!(op, Op::StructGetS { .. });
                let def = self.stored_def(struct_type_index)?;
                let StoredKind::Struct { fields } = &def.kind else {
                    return Err(WasmError::Unsupported("struct.get em não-struct".into()));
                };
                let field = fields
                    .get(field_index as usize)
                    .ok_or_else(|| WasmError::Unsupported("campo GC desconhecido".into()))?;
                let (offsets, _) = wasm_gc::struct_layout(fields);
                let object = state.pop1();
                self.null_check(builder, object);
                let value = self.gc_load(
                    builder,
                    object,
                    offsets[field_index as usize] as i32,
                    field,
                    signed,
                );
                state.push1(value);
            }
            Op::StructSet {
                struct_type_index,
                field_index,
            } => {
                let def = self.stored_def(struct_type_index)?;
                let StoredKind::Struct { fields } = &def.kind else {
                    return Err(WasmError::Unsupported("struct.set em não-struct".into()));
                };
                let field = *fields
                    .get(field_index as usize)
                    .ok_or_else(|| WasmError::Unsupported("campo GC desconhecido".into()))?;
                let (offsets, _) = wasm_gc::struct_layout(fields);
                let value = state.pop1();
                let object = state.pop1();
                self.null_check(builder, object);
                self.gc_store(
                    builder,
                    object,
                    offsets[field_index as usize] as i32,
                    &field,
                    value,
                );
            }
            Op::ArrayNew { array_type_index } => {
                let len = state.pop1();
                let init = state.pop1();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(array_type_index)?);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                let array = self.gc_libcall(builder, gc_op::ALLOC_ARRAY, &[id, len64])?;
                // Preenche depois de alocar: init GC vivo no mapa.
                let zero = self.const_i64(&mut builder.cursor(), 0);
                self.gc_array_fill(builder, array, zero, init, len64)?;
                state.push1(array);
            }
            Op::ArrayNewDefault { array_type_index } => {
                let len = state.pop1();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(array_type_index)?);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                let array = self.gc_libcall(builder, gc_op::ALLOC_ARRAY, &[id, len64])?;
                state.push1(array);
            }
            Op::ArrayNewFixed {
                array_type_index,
                array_size,
            } => {
                if array_size > MAX_GC_ARRAY_FIXED {
                    return Err(WasmError::Unsupported(
                        "array.new_fixed acima do cap".into(),
                    ));
                }
                let def = self.stored_def(array_type_index)?;
                let StoredKind::Array { field } = &def.kind else {
                    return Err(WasmError::Unsupported(
                        "array.new_fixed em não-array".into(),
                    ));
                };
                let field = *field;
                let mut args = Vec::with_capacity(array_size as usize);
                for _ in 0..array_size {
                    args.push(state.pop1());
                }
                args.reverse();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(array_type_index)?);
                let len = self.const_i64(&mut builder.cursor(), u64::from(array_size));
                let array = self.gc_libcall(builder, gc_op::ALLOC_ARRAY, &[id, len])?;
                let (first, stride) = wasm_gc::array_layout(field);
                for (index, value) in args.into_iter().enumerate() {
                    let offset = (first + index * stride) as i32;
                    self.gc_store(builder, array, offset, &field, value);
                }
                state.push1(array);
            }
            Op::ArrayNewData {
                array_type_index,
                array_data_index,
            } => {
                let len = state.pop1();
                let offset = state.pop1();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(array_type_index)?);
                let seg = self.const_i64(&mut builder.cursor(), u64::from(array_data_index));
                let offset64 = builder.ins().uextend(ir::types::I64, offset);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                let array =
                    self.gc_libcall(builder, gc_op::ARRAY_NEW_DATA, &[id, seg, offset64, len64])?;
                state.push1(array);
            }
            Op::ArrayNewElem {
                array_type_index,
                array_elem_index,
            } => {
                let len = state.pop1();
                let offset = state.pop1();
                let id = self.const_i64(&mut builder.cursor(), self.canon_id(array_type_index)?);
                let seg = self.const_i64(&mut builder.cursor(), u64::from(array_elem_index));
                let offset64 = builder.ins().uextend(ir::types::I64, offset);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                let array =
                    self.gc_libcall(builder, gc_op::ARRAY_NEW_ELEM, &[id, seg, offset64, len64])?;
                state.push1(array);
            }
            Op::ArrayGet { array_type_index }
            | Op::ArrayGetS { array_type_index }
            | Op::ArrayGetU { array_type_index } => {
                let signed = matches!(op, Op::ArrayGetS { .. });
                let def = self.stored_def(array_type_index)?;
                let StoredKind::Array { field } = &def.kind else {
                    return Err(WasmError::Unsupported("array.get em não-array".into()));
                };
                let field = *field;
                let index = state.pop1();
                let array = state.pop1();
                let (first, stride) = wasm_gc::array_layout(field);
                let addr = self.array_elem_addr(builder, array, index, first, stride);
                let value = self.gc_load(builder, addr, 0, &field, signed);
                state.push1(value);
            }
            Op::ArraySet { array_type_index } => {
                let def = self.stored_def(array_type_index)?;
                let StoredKind::Array { field } = &def.kind else {
                    return Err(WasmError::Unsupported("array.set em não-array".into()));
                };
                let field = *field;
                let value = state.pop1();
                let index = state.pop1();
                let array = state.pop1();
                let (first, stride) = wasm_gc::array_layout(field);
                let addr = self.array_elem_addr(builder, array, index, first, stride);
                self.gc_store(builder, addr, 0, &field, value);
            }
            Op::ArrayLen => {
                let array = state.pop1();
                self.null_check(builder, array);
                let len = builder.ins().load(
                    ir::types::I32,
                    ir::MemFlagsData::trusted(),
                    array,
                    wasm_gc::ARRAY_LEN_OFFSET as i32,
                );
                state.push1(len);
            }
            Op::ArrayFill { array_type_index } => {
                let _ = array_type_index;
                let len = state.pop1();
                let value = state.pop1();
                let dst = state.pop1();
                let array = state.pop1();
                let dst64 = builder.ins().uextend(ir::types::I64, dst);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                self.gc_array_fill(builder, array, dst64, value, len64)?;
            }
            Op::ArrayCopy { .. } => {
                let len = state.pop1();
                let src_index = state.pop1();
                let src = state.pop1();
                let dst_index = state.pop1();
                let dst = state.pop1();
                let dst_index64 = builder.ins().uextend(ir::types::I64, dst_index);
                let src_index64 = builder.ins().uextend(ir::types::I64, src_index);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                self.gc_libcall(
                    builder,
                    gc_op::ARRAY_COPY,
                    &[dst, dst_index64, src, src_index64, len64],
                )?;
            }
            Op::ArrayInitData {
                array_type_index: _,
                array_data_index,
            } => {
                let len = state.pop1();
                let src_index = state.pop1();
                let dst_index = state.pop1();
                let array = state.pop1();
                let seg = self.const_i64(&mut builder.cursor(), u64::from(array_data_index));
                let dst64 = builder.ins().uextend(ir::types::I64, dst_index);
                let src64 = builder.ins().uextend(ir::types::I64, src_index);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                self.gc_libcall(
                    builder,
                    gc_op::ARRAY_INIT_DATA,
                    &[array, seg, dst64, src64, len64],
                )?;
            }
            Op::ArrayInitElem {
                array_type_index: _,
                array_elem_index,
            } => {
                let len = state.pop1();
                let src_index = state.pop1();
                let dst_index = state.pop1();
                let array = state.pop1();
                let seg = self.const_i64(&mut builder.cursor(), u64::from(array_elem_index));
                let dst64 = builder.ins().uextend(ir::types::I64, dst_index);
                let src64 = builder.ins().uextend(ir::types::I64, src_index);
                let len64 = builder.ins().uextend(ir::types::I64, len);
                self.gc_libcall(
                    builder,
                    gc_op::ARRAY_INIT_ELEM,
                    &[array, seg, dst64, src64, len64],
                )?;
            }
            _ => {
                return Err(WasmError::Unsupported(
                    "operador GC fora do lowering".into(),
                ))
            }
        }
        Ok(())
    }

    fn translate_loop_header(&mut self, builder: &mut FunctionBuilder) -> WasmResult<()> {
        // Fuel de loop: decrementa; ao zerar, libcall confere o
        // deadline (e recarrega o fuel ou devolve status de trap).
        let fuel = self.load_ctx(&mut builder.cursor(), hdr::FUEL)?;
        let next = builder.ins().iadd_imm_s(fuel, -1);
        self.store_ctx(&mut builder.cursor(), hdr::FUEL, next)?;
        let exhausted =
            builder
                .ins()
                .icmp_imm_s(ir::condcodes::IntCC::SignedLessThanOrEqual, next, 0);
        let check_block = builder.create_block();
        let cont_block = builder.create_block();
        builder
            .ins()
            .brif(exhausted, check_block, &[], cont_block, &[]);
        builder.switch_to_block(check_block);
        builder.seal_block(check_block);
        let status = self
            .libcall(&mut builder.cursor(), lib::CHECK_DEADLINE, &[], true)?
            .ok_or_else(|| WasmError::Unsupported("libcall sem retorno".to_string()))?;
        builder.ins().trapnz(status, cranelift_wasm::trap::DEADLINE);
        builder.ins().jump(cont_block, &[]);
        builder.switch_to_block(cont_block);
        builder.seal_block(cont_block);
        Ok(())
    }

    fn before_translate_function(
        &mut self,
        builder: &mut FunctionBuilder,
        _state: &cranelift_wasm::FuncTranslationState,
    ) -> WasmResult<()> {
        self.depth_adjust(&mut builder.cursor(), 1)
    }

    fn handle_before_return(&mut self, _retvals: &[ir::Value], builder: &mut FunctionBuilder) {
        let _ = self.depth_adjust(&mut builder.cursor(), -1);
    }
}

// ---------------------------------------------------------------------------
// Stubs gerados (import JS e entrada empacotada)
// ---------------------------------------------------------------------------

fn build_import_stub(
    sig: &FuncSig,
    import_index: u32,
    config: TargetFrontendConfig,
) -> ir::Function {
    let mut func = ir::Function::with_name_signature(
        ir::UserFuncName::user(0, import_index),
        wasm_signature(sig, config),
    );
    let mut ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut func, &mut ctx);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    builder.seal_block(block);
    let params: Vec<ir::Value> = builder.block_params(block).to_vec();
    let (args, vmctx) = params.split_at(sig.params.len());
    for (value, ty) in args.iter().zip(sig.params.iter()) {
        if ty.is_gc_ref() {
            builder.declare_value_needs_stack_map(*value);
        }
    }
    let vmctx = vmctx[0];
    let slot_bytes = ((sig.params.len() + sig.results.len()).max(1) * 16) as u32;
    let slot = builder.create_sized_stack_slot(ir::StackSlotData::new(
        ir::StackSlotKind::ExplicitSlot,
        slot_bytes,
        4,
    ));
    let args_ptr = builder.ins().stack_addr(ir::types::I64, slot, 0);
    for (index, value) in args.iter().enumerate() {
        builder.ins().store(
            ir::MemFlagsData::trusted(),
            *value,
            args_ptr,
            (index * 16) as i32,
        );
    }
    let results_ptr = builder
        .ins()
        .iadd_imm_s(args_ptr, (sig.params.len() * 16) as i64);
    let host_fn = builder.ins().load(
        ir::types::I64,
        ir::MemFlagsData::trusted(),
        vmctx,
        hdr::LIBCALLS + (lib::HOST_IMPORT * 8) as i32,
    );
    let mut signature = ir::Signature::new(config.default_call_conv);
    for _ in 0..4 {
        signature.params.push(ir::AbiParam::new(ir::types::I64));
    }
    signature.returns.push(ir::AbiParam::new(ir::types::I64));
    let sig_ref = builder.func.import_signature(signature);
    let import_index_value = builder
        .ins()
        .iconst(ir::types::I64, i64::from(import_index));
    let call = builder.ins().call_indirect(
        sig_ref,
        host_fn,
        &[vmctx, import_index_value, args_ptr, results_ptr],
    );
    let status = builder.inst_results(call)[0];
    // Status != 0: exceção JS/WASM pendente já setada pelo host.
    // Retorna resultados default; a checagem do chamador despacha
    // p/ o handler (catch_all) ou propaga — trap Host não existe
    // mais neste caminho (exceção JS é capturável por catch_all).
    let failed = builder
        .ins()
        .icmp_imm_s(ir::condcodes::IntCC::NotEqual, status, 0);
    let fail_block = builder.create_block();
    let ok_block = builder.create_block();
    builder.ins().brif(failed, fail_block, &[], ok_block, &[]);
    builder.switch_to_block(fail_block);
    builder.seal_block(fail_block);
    let mut defaults = Vec::with_capacity(sig.results.len());
    for ty in &sig.results {
        defaults.push(match ty {
            JitType::I32 => builder.ins().iconst(ir::types::I32, 0),
            JitType::I64 | JitType::Ref(_) => builder.ins().iconst(ir::types::I64, 0),
            JitType::F32 => builder.ins().f32const(ir::immediates::Ieee32::with_bits(0)),
            JitType::F64 => builder.ins().f64const(ir::immediates::Ieee64::with_bits(0)),
            JitType::V128 => {
                let handle = builder.func.dfg.constants.insert([0; 16].to_vec().into());
                builder.ins().vconst(ir::types::I8X16, handle)
            }
        });
    }
    builder.ins().return_(&defaults);
    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    let mut results = Vec::with_capacity(sig.results.len());
    for (index, ty) in sig.results.iter().enumerate() {
        let value = builder.ins().load(
            ty.clif(),
            ir::MemFlagsData::trusted(),
            results_ptr,
            (index * 16) as i32,
        );
        if ty.is_gc_ref() {
            builder.declare_value_needs_stack_map(value);
        }
        results.push(value);
    }
    builder.ins().return_(&results);
    builder.finalize(config);
    func
}

/// Entry stub genérico por assinatura (dedup no compile):
/// `(vmctx, args_ptr, results_ptr, code_ptr)` — o code_ptr da
/// função concreta vem do chamador, então funções com a mesma
/// assinatura compartilham um stub (cold compile: 2.000 funções
/// não compilam 2.000 stubs). ABI 9.
fn build_entry_stub(sig: &FuncSig, stub_index: u32, config: TargetFrontendConfig) -> ir::Function {
    let mut signature = ir::Signature::new(config.default_call_conv);
    for _ in 0..4 {
        signature.params.push(ir::AbiParam::new(ir::types::I64));
    }
    let mut func =
        ir::Function::with_name_signature(ir::UserFuncName::user(2, stub_index), signature);
    let mut ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut func, &mut ctx);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    builder.seal_block(block);
    let params: Vec<ir::Value> = builder.block_params(block).to_vec();
    let (vmctx, args_ptr, results_ptr, code_ptr) = (params[0], params[1], params[2], params[3]);
    let mut call_args = Vec::with_capacity(sig.params.len() + 1);
    for (index, ty) in sig.params.iter().enumerate() {
        let value = builder.ins().load(
            ty.clif(),
            ir::MemFlagsData::trusted(),
            args_ptr,
            (index * 16) as i32,
        );
        if ty.is_gc_ref() {
            builder.declare_value_needs_stack_map(value);
        }
        call_args.push(value);
    }
    call_args.push(vmctx);
    let callee_sig = builder.func.import_signature(wasm_signature(sig, config));
    let call = builder
        .ins()
        .call_indirect(callee_sig, code_ptr, &call_args);
    let results: Vec<ir::Value> = builder.inst_results(call).to_vec();
    for (value, ty) in results.iter().zip(sig.results.iter()) {
        if ty.is_gc_ref() {
            builder.declare_value_needs_stack_map(*value);
        }
    }
    for (index, value) in results.iter().enumerate() {
        builder.ins().store(
            ir::MemFlagsData::trusted(),
            *value,
            results_ptr,
            (index * 16) as i32,
        );
    }
    builder.ins().return_(&[]);
    builder.finalize(config);
    func
}

// ---------------------------------------------------------------------------
// Compilação Cranelift -> imagem de código
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelocTargetKind {
    Func(u32),
    Entry(u32),
    LibCall(u32),
}

#[derive(Debug, Clone, Copy)]
struct RelocRecord {
    offset: usize,
    kind: u8,
    target: RelocTargetKind,
    addend: i64,
}

const RELOC_X86_PCREL4: u8 = 1;
const RELOC_ARM64_CALL: u8 = 2;
const RELOC_ABS8: u8 = 3;

#[derive(Debug, Clone, Default)]
struct ImageData {
    code: Vec<u8>,
    func_offsets: Vec<usize>,
    entry_offsets: Vec<usize>,
    relocs: Vec<RelocRecord>,
    /// (início, fim, [(offset relativo, trap)]) por função.
    traps: FuncTraps,
    /// (offset do slot de endereço no código, libcall id).
    trampolines: Vec<(usize, u32)>,
    /// Stack maps reais: (offset do safepoint/return address na
    /// imagem, span FP-SP do frame, offsets SP-relativos das
    /// raízes GC vivas). O coletor (Fase 3) caminha frames pelo
    /// frame pointer e lê raízes em FP-span+offset; serializados
    /// no cache (ABI 8).
    stack_maps: Vec<(usize, u32, Vec<u32>)>,
}

fn libcall_id(call: ir::LibCall) -> Option<u32> {
    Some(match call {
        ir::LibCall::CeilF32 => 1,
        ir::LibCall::CeilF64 => 2,
        ir::LibCall::FloorF32 => 3,
        ir::LibCall::FloorF64 => 4,
        ir::LibCall::TruncF32 => 5,
        ir::LibCall::TruncF64 => 6,
        ir::LibCall::NearestF32 => 7,
        ir::LibCall::NearestF64 => 8,
        ir::LibCall::FmaF32 => 9,
        ir::LibCall::FmaF64 => 10,
        ir::LibCall::Memcpy => 11,
        ir::LibCall::Memset => 12,
        ir::LibCall::Memmove => 13,
        ir::LibCall::Memcmp => 14,
        _ => return None,
    })
}

extern "C" fn lib_ceil_f32(x: f32) -> f32 {
    x.ceil()
}
extern "C" fn lib_ceil_f64(x: f64) -> f64 {
    x.ceil()
}
extern "C" fn lib_floor_f32(x: f32) -> f32 {
    x.floor()
}
extern "C" fn lib_floor_f64(x: f64) -> f64 {
    x.floor()
}
extern "C" fn lib_trunc_f32(x: f32) -> f32 {
    x.trunc()
}
extern "C" fn lib_trunc_f64(x: f64) -> f64 {
    x.trunc()
}
extern "C" fn lib_nearest_f32(x: f32) -> f32 {
    x.round_ties_even()
}
extern "C" fn lib_nearest_f64(x: f64) -> f64 {
    x.round_ties_even()
}
extern "C" fn lib_fma_f32(a: f32, b: f32, c: f32) -> f32 {
    a.mul_add(b, c)
}
extern "C" fn lib_fma_f64(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}

fn libcall_address(id: u32) -> usize {
    match id {
        1 => lib_ceil_f32 as *const () as usize,
        2 => lib_ceil_f64 as *const () as usize,
        3 => lib_floor_f32 as *const () as usize,
        4 => lib_floor_f64 as *const () as usize,
        5 => lib_trunc_f32 as *const () as usize,
        6 => lib_trunc_f64 as *const () as usize,
        7 => lib_nearest_f32 as *const () as usize,
        8 => lib_nearest_f64 as *const () as usize,
        9 => lib_fma_f32 as *const () as usize,
        10 => lib_fma_f64 as *const () as usize,
        11 => libc::memcpy as *const () as usize,
        12 => libc::memset as *const () as usize,
        13 => libc::memmove as *const () as usize,
        14 => libc::memcmp as *const () as usize,
        _ => 0,
    }
}

/// Features de CPU que afetam o código gerado (entram na chave do
/// cache). Baseline + SSSE3/SSE4.1 detectados no x86_64.
fn cpu_feature_bits() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let mut bits = 0u64;
        if std::arch::is_x86_feature_detected!("ssse3") {
            bits |= 1;
        }
        if std::arch::is_x86_feature_detected!("sse4.1") {
            bits |= 2;
        }
        bits
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

fn make_isa() -> Result<Arc<dyn cranelift_codegen::isa::TargetIsa>, JitError> {
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return unsupported("arquitetura sem backend JIT");
    }
    let mut builder = settings::builder();
    let _ = builder.set("opt_level", "speed");
    let _ = builder.enable("enable_probestack");
    let _ = builder.set("probestack_strategy", "inline");
    let _ = builder.enable("enable_nan_canonicalization");
    let _ = builder.set("unwind_info", "false");
    // return_call_indirect/return_call_ref exigem frame pointer
    // no backend x64 (panic do codegen sem isto).
    let _ = builder.enable("preserve_frame_pointers");
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("ssse3") {
            let _ = builder.enable("has_ssse3");
        }
        if std::arch::is_x86_feature_detected!("sse4.1") {
            let _ = builder.enable("has_sse41");
        }
    }
    let flags = settings::Flags::new(builder);
    let isa_builder = cranelift_codegen::isa::lookup(target_lexicon::HOST)
        .map_err(|error| JitError(format!("isa lookup: {error}")))?;
    let isa = isa_builder
        .finish(flags)
        .map_err(|error| JitError(format!("isa finish: {error}")))?;
    if isa.frontend_config().pointer_bits() != 64 {
        return unsupported("alvo não-64-bit");
    }
    Ok(isa)
}

fn compile_ir_functions(
    info: &ModuleInfo,
    bodies: Vec<ir::Function>,
    isa: &dyn cranelift_codegen::isa::TargetIsa,
) -> Result<ImageData, JitError> {
    let config = isa.frontend_config();
    // Ordem na imagem: funções (imports=stubs, definidas=corpos),
    // depois entry stubs de todas.
    let mut functions: Vec<ir::Function> = Vec::with_capacity(info.func_types.len() * 2);
    for index in 0..info.num_imported_funcs {
        let sig = info
            .func_sig(index)
            .ok_or_else(|| JitError("import sem tipo".to_string()))?;
        functions.push(build_import_stub(sig, index as u32, config));
    }
    functions.extend(bodies);
    if functions.len() != info.func_types.len() {
        return unsupported("contagem de funções divergente");
    }
    // Entry stubs deduplicados por assinatura: entry_offsets[i]
    // aponta p/ o stub compartilhado da assinatura da função i
    // (preenchido na emissão abaixo via entry_stub_of).
    let mut entry_stub_sigs: Vec<FuncSig> = Vec::new();
    let mut entry_stub_of: Vec<usize> = Vec::with_capacity(info.func_types.len());
    for index in 0..info.func_types.len() {
        let sig = info
            .func_sig(index)
            .ok_or_else(|| JitError("função sem tipo".to_string()))?;
        let stub = match entry_stub_sigs.iter().position(|known| known == sig) {
            Some(position) => position,
            None => {
                entry_stub_sigs.push(sig.clone());
                entry_stub_sigs.len() - 1
            }
        };
        entry_stub_of.push(stub);
    }
    for (stub_index, sig) in entry_stub_sigs.iter().enumerate() {
        functions.push(build_entry_stub(sig, stub_index as u32, config));
    }

    // Codegen por função é independente: compila em paralelo
    // (chunks contíguos, teto 4 threads; módulo pequeno segue
    // sequencial) e monta a imagem em ordem determinística.
    struct CompiledFunc {
        code: Vec<u8>,
        traps: Vec<(u32, JitTrap)>,
        relocs: Vec<RelocRecord>,
        stack_maps: Vec<(usize, u32, Vec<u32>)>,
        libcalls: Vec<u32>,
    }
    fn compile_one(
        func: ir::Function,
        isa: &dyn cranelift_codegen::isa::TargetIsa,
    ) -> Result<CompiledFunc, JitError> {
        let mut ctrl_plane = cranelift_codegen::control::ControlPlane::default();
        let mut context = cranelift_codegen::Context::for_function(func);
        context
            .compile(isa, &mut ctrl_plane)
            .map_err(|error| JitError(format!("codegen: {}", error.inner)))?;
        let compiled = context
            .take_compiled_code()
            .ok_or_else(|| JitError("codegen sem resultado".to_string()))?;
        let mut relocs = Vec::new();
        let mut libcalls = Vec::new();
        for reloc in compiled.buffer.relocs() {
            let kind = match reloc.kind {
                cranelift_codegen::binemit::Reloc::X86PCRel4
                | cranelift_codegen::binemit::Reloc::X86CallPCRel4
                | cranelift_codegen::binemit::Reloc::X86CallPLTRel4 => RELOC_X86_PCREL4,
                cranelift_codegen::binemit::Reloc::Arm64Call => RELOC_ARM64_CALL,
                cranelift_codegen::binemit::Reloc::Abs8 => RELOC_ABS8,
                other => return unsupported(format!("relocação não suportada: {other:?}")),
            };
            let target = match &reloc.target {
                cranelift_codegen::RelocTarget::ExternalName(name) => match name {
                    ir::ExternalName::User(user) => {
                        let imported = context
                            .func
                            .params
                            .user_named_funcs()
                            .get(*user)
                            .ok_or_else(|| JitError("nome externo desconhecido".to_string()))?;
                        match imported.namespace {
                            0 => RelocTargetKind::Func(imported.index),
                            2 => RelocTargetKind::Entry(imported.index),
                            _ => return unsupported("namespace externo desconhecido"),
                        }
                    }
                    ir::ExternalName::LibCall(call) => {
                        let id = libcall_id(*call)
                            .ok_or_else(|| JitError(format!("libcall não suportada: {call}")))?;
                        if !libcalls.contains(&id) {
                            libcalls.push(id);
                        }
                        RelocTargetKind::LibCall(id)
                    }
                    _ => return unsupported("nome externo não suportado"),
                },
                cranelift_codegen::RelocTarget::Label(_) => {
                    return unsupported("relocação p/ label interno")
                }
            };
            relocs.push(RelocRecord {
                offset: reloc.offset as usize,
                kind,
                target,
                addend: reloc.addend,
            });
        }
        Ok(CompiledFunc {
            code: compiled.code_buffer().to_vec(),
            traps: compiled
                .buffer
                .traps()
                .iter()
                .map(|trap| (trap.offset, JitTrap::from_code(trap.code)))
                .collect(),
            relocs,
            stack_maps: compiled
                .buffer
                .user_stack_maps()
                .iter()
                .filter_map(|(offset, span, map)| {
                    let roots: Vec<u32> = map.entries().map(|(_, sp_off)| sp_off).collect();
                    (!roots.is_empty()).then_some((*offset as usize, *span, roots))
                })
                .collect(),
            libcalls,
        })
    }
    let threads = if functions.len() >= 128 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(4)
    } else {
        1
    };
    let compiled_funcs: Vec<CompiledFunc> = if threads <= 1 {
        functions
            .into_iter()
            .map(|func| compile_one(func, isa))
            .collect::<Result<_, _>>()?
    } else {
        let chunk = functions.len().div_ceil(threads);
        let mut chunks: Vec<Vec<ir::Function>> = Vec::new();
        let mut iter = functions.into_iter();
        loop {
            let part: Vec<ir::Function> = iter.by_ref().take(chunk).collect();
            if part.is_empty() {
                break;
            }
            chunks.push(part);
        }
        let results: Vec<Result<Vec<CompiledFunc>, JitError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|part| {
                    scope.spawn(move || {
                        part.into_iter()
                            .map(|func| compile_one(func, isa))
                            .collect::<Result<Vec<_>, _>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(JitError("codegen paralelo: thread morreu".into())))
                })
                .collect()
        });
        let mut all = Vec::new();
        for result in results {
            all.extend(result?);
        }
        all
    };
    let mut image = ImageData::default();
    let mut pending_relocs: Vec<(usize, RelocRecord)> = Vec::new();
    let mut libcalls_needed: Vec<u32> = Vec::new();
    for (position, compiled) in compiled_funcs.into_iter().enumerate() {
        while image.code.len() % 16 != 0 {
            image.code.push(0);
        }
        let start = image.code.len();
        if position < info.func_types.len() {
            image.func_offsets.push(start);
        } else {
            image.entry_offsets.push(start);
        }
        for id in &compiled.libcalls {
            if !libcalls_needed.contains(id) {
                libcalls_needed.push(*id);
            }
        }
        for reloc in compiled.relocs {
            pending_relocs.push((
                start,
                RelocRecord {
                    offset: start + reloc.offset,
                    ..reloc
                },
            ));
        }
        for (offset, span, roots) in compiled.stack_maps {
            image.stack_maps.push((start + offset, span, roots));
        }
        image.code.extend_from_slice(&compiled.code);
        image.traps.push((start, image.code.len(), compiled.traps));
        if image.code.len() > MAX_CODE_IMAGE_BYTES {
            return unsupported("imagem de código grande demais");
        }
    }
    // entry_offsets: de por-stub p/ por-função (formato do cache
    // e de entry_ptr inalterados; offsets repetem).
    let stub_offsets = std::mem::take(&mut image.entry_offsets);
    image.entry_offsets = entry_stub_of
        .iter()
        .map(|stub| stub_offsets.get(*stub).copied().unwrap_or(0))
        .collect();
    // Trampolins p/ libcalls (salto absoluto; endereço preenchido
    // na carga, pois muda por processo).
    let mut trampoline_offsets: HashMap<u32, usize> = HashMap::new();
    for id in libcalls_needed {
        while image.code.len() % 16 != 0 {
            image.code.push(0);
        }
        let start = image.code.len();
        trampoline_offsets.insert(id, start);
        #[cfg(target_arch = "x86_64")]
        {
            // jmp *0(%rip); .quad addr
            image.code.extend_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
            image.trampolines.push((image.code.len(), id));
            image.code.extend_from_slice(&[0; 8]);
        }
        #[cfg(target_arch = "aarch64")]
        {
            // ldr x16, #8; br x16; .quad addr
            image.code.extend_from_slice(&0x5800_0050u32.to_le_bytes());
            image.code.extend_from_slice(&0xd61f_0200u32.to_le_bytes());
            image.trampolines.push((image.code.len(), id));
            image.code.extend_from_slice(&[0; 8]);
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = start;
            return unsupported("arquitetura sem trampolim");
        }
    }
    for (_, reloc) in pending_relocs {
        if let RelocTargetKind::LibCall(id) = reloc.target {
            let offset = trampoline_offsets
                .get(&id)
                .copied()
                .ok_or_else(|| JitError("trampolim ausente".to_string()))?;
            // LibCall aqui guarda o offset do trampolim na imagem.
            image.relocs.push(RelocRecord {
                target: RelocTargetKind::LibCall(offset as u32),
                ..reloc
            });
        } else {
            image.relocs.push(reloc);
        }
    }
    Ok(image)
}

// ---------------------------------------------------------------------------
// Imagem de código executável + registro p/ o handler de trap
// ---------------------------------------------------------------------------

struct CodeImage {
    ptr: *mut u8,
    len: usize,
    traps: FuncTraps,
    /// Stack maps da imagem (offset, span, raízes), ordenados por
    /// offset p/ busca binária no walk do coletor.
    stack_maps: std::sync::Arc<Vec<(usize, u32, Vec<u32>)>>,
}

// SAFETY: código imutável após mprotect RX; execução concorrente de
// instâncias distintas sobre a mesma imagem é o desenho (estado
// fica no vmctx de cada instância).
unsafe impl Send for CodeImage {}
unsafe impl Sync for CodeImage {}

impl CodeImage {
    fn load(image: &ImageData) -> Result<Arc<Self>, JitError> {
        if image.code.is_empty() || image.code.len() > MAX_CODE_IMAGE_BYTES {
            return unsupported("imagem de código vazia/grande demais");
        }
        let page = page_size();
        let len = image.code.len().div_ceil(page) * page;
        // SAFETY: mmap anônimo RW; conferido contra MAP_FAILED.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return unsupported("mmap do código JIT falhou");
        }
        let ptr = ptr as *mut u8;
        // SAFETY: ptr válido p/ len bytes; code cabe em len.
        unsafe {
            std::ptr::copy_nonoverlapping(image.code.as_ptr(), ptr, image.code.len());
        }
        let resolve = |target: RelocTargetKind| -> Option<usize> {
            match target {
                RelocTargetKind::Func(index) => image.func_offsets.get(index as usize).copied(),
                RelocTargetKind::Entry(index) => image.entry_offsets.get(index as usize).copied(),
                // Offset do trampolim na imagem.
                RelocTargetKind::LibCall(offset) => Some(offset as usize),
            }
        };
        for reloc in &image.relocs {
            let Some(target_off) = resolve(reloc.target) else {
                // SAFETY: ptr/len do mmap acima.
                unsafe { libc::munmap(ptr as *mut libc::c_void, len) };
                return unsupported("relocação p/ alvo desconhecido");
            };
            if reloc.offset + 8 > image.code.len() {
                unsafe { libc::munmap(ptr as *mut libc::c_void, len) };
                return unsupported("relocação fora da imagem");
            }
            // SAFETY: offset conferido dentro da imagem RW.
            unsafe {
                let at = ptr.add(reloc.offset);
                let target = (ptr as usize + target_off) as i64 + reloc.addend;
                match reloc.kind {
                    RELOC_X86_PCREL4 => {
                        let pcrel = target - at as i64;
                        let Ok(pcrel) = i32::try_from(pcrel) else {
                            libc::munmap(ptr as *mut libc::c_void, len);
                            return unsupported("relocação x86 fora de alcance");
                        };
                        std::ptr::write_unaligned(at as *mut i32, pcrel);
                    }
                    RELOC_ARM64_CALL => {
                        let diff = (target - at as i64) >> 2;
                        if !(-(1 << 25)..(1 << 25)).contains(&diff) {
                            libc::munmap(ptr as *mut libc::c_void, len);
                            return unsupported("relocação arm64 fora de alcance");
                        }
                        let inst = std::ptr::read_unaligned(at as *const u32);
                        let imm26 = (diff as u32) & 0x03ff_ffff;
                        std::ptr::write_unaligned(at as *mut u32, inst | imm26);
                    }
                    RELOC_ABS8 => {
                        std::ptr::write_unaligned(at as *mut u64, target as u64);
                    }
                    _ => {
                        libc::munmap(ptr as *mut libc::c_void, len);
                        return unsupported("tipo de relocação desconhecido");
                    }
                }
            }
        }
        for (slot_off, id) in &image.trampolines {
            if slot_off + 8 > image.code.len() {
                unsafe { libc::munmap(ptr as *mut libc::c_void, len) };
                return unsupported("trampolim fora da imagem");
            }
            let address = libcall_address(*id);
            if address == 0 {
                unsafe { libc::munmap(ptr as *mut libc::c_void, len) };
                return unsupported("libcall desconhecida no trampolim");
            }
            // SAFETY: slot conferido dentro da imagem RW.
            unsafe {
                std::ptr::write_unaligned(ptr.add(*slot_off) as *mut u64, address as u64);
            }
        }
        // SAFETY: ptr/len do mmap; RX a partir daqui (W^X).
        let protected = unsafe {
            libc::mprotect(
                ptr as *mut libc::c_void,
                len,
                libc::PROT_READ | libc::PROT_EXEC,
            )
        };
        if protected != 0 {
            unsafe { libc::munmap(ptr as *mut libc::c_void, len) };
            return unsupported("mprotect RX do código JIT falhou");
        }
        flush_icache(ptr, image.code.len());
        let mut stack_maps = image.stack_maps.clone();
        stack_maps.sort_by_key(|(offset, _, _)| *offset);
        let image_arc = Arc::new(CodeImage {
            ptr,
            len,
            traps: image.traps.clone(),
            stack_maps: Arc::new(stack_maps),
        });
        register_code_range(&image_arc);
        Ok(image_arc)
    }

    fn func_ptr(&self, offset: usize) -> usize {
        self.ptr as usize + offset
    }
}

impl Drop for CodeImage {
    fn drop(&mut self) {
        unregister_code_range(self.ptr as usize, self.len);
        // SAFETY: ptr/len do mmap em `load`; nenhuma execução pode
        // estar em andamento (instâncias seguram Arc do módulo).
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}

fn page_size() -> usize {
    // SAFETY: sysconf sem ponteiros.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 {
        size as usize
    } else {
        4096
    }
}

fn flush_icache(ptr: *mut u8, len: usize) {
    #[cfg(target_arch = "aarch64")]
    {
        // dc cvau / ic ivau por linha de 64 bytes + barreiras.
        // SAFETY: ptr..ptr+len é a imagem recém-escrita.
        unsafe {
            let mut addr = ptr as usize & !63;
            let end = ptr as usize + len;
            while addr < end {
                std::arch::asm!("dc cvau, {addr}", addr = in(reg) addr, options(nostack));
                addr += 64;
            }
            std::arch::asm!("dsb ish", options(nostack));
            let mut addr = ptr as usize & !63;
            while addr < end {
                std::arch::asm!("ic ivau, {addr}", addr = in(reg) addr, options(nostack));
                addr += 64;
            }
            std::arch::asm!("dsb ish", "isb", options(nostack));
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (ptr, len);
    }
}

/// Faixas de código JIT vivas p/ o handler de sinal. Snapshot
/// imutável publicado via AtomicPtr (handler não pode travar lock);
/// snapshots antigos vazam de propósito (pequenos, raros).
struct CodeRange {
    start: usize,
    end: usize,
    traps: FuncTraps,
    stack_maps: Arc<Vec<(usize, u32, Vec<u32>)>>,
}

static CODE_RANGES: Mutex<Vec<Arc<CodeRange>>> = Mutex::new(Vec::new());
static CODE_SNAPSHOT: AtomicPtr<Vec<Arc<CodeRange>>> = AtomicPtr::new(std::ptr::null_mut());

fn publish_code_ranges(ranges: &[Arc<CodeRange>]) {
    let snapshot = Box::into_raw(Box::new(ranges.to_vec()));
    CODE_SNAPSHOT.store(snapshot, Ordering::SeqCst);
}

fn register_code_range(image: &CodeImage) {
    let range = Arc::new(CodeRange {
        start: image.ptr as usize,
        end: image.ptr as usize + image.len,
        traps: image.traps.clone(),
        stack_maps: Arc::clone(&image.stack_maps),
    });
    let mut ranges = match CODE_RANGES.lock() {
        Ok(ranges) => ranges,
        Err(poisoned) => poisoned.into_inner(),
    };
    ranges.push(range);
    publish_code_ranges(&ranges);
}

fn unregister_code_range(start: usize, len: usize) {
    let mut ranges = match CODE_RANGES.lock() {
        Ok(ranges) => ranges,
        Err(poisoned) => poisoned.into_inner(),
    };
    ranges.retain(|range| !(range.start == start && range.end == start + len));
    publish_code_ranges(&ranges);
}

/// Trap correspondente a um PC (handler de sinal; sem lock/alocação).
fn trap_for_pc(pc: usize) -> Option<JitTrap> {
    let snapshot = CODE_SNAPSHOT.load(Ordering::SeqCst);
    if snapshot.is_null() {
        return None;
    }
    // SAFETY: snapshot publicado é imutável e nunca liberado.
    let ranges = unsafe { &*snapshot };
    for range in ranges {
        if pc >= range.start && pc < range.end {
            let offset = pc - range.start;
            for (func_start, func_end, traps) in &range.traps {
                if offset >= *func_start && offset < *func_end {
                    let relative = (offset - func_start) as u32;
                    for (trap_off, trap) in traps {
                        if *trap_off == relative {
                            return Some(*trap);
                        }
                    }
                    // Dentro de função JIT sem metadado: segfault de
                    // probe/guard ou ud2 não mapeado.
                    return Some(JitTrap::Unknown);
                }
            }
            return Some(JitTrap::Unknown);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Cache em disco do código compilado
// ---------------------------------------------------------------------------

fn module_hash(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"tg-wasm-jit");
    hasher.update(ABI_VERSION.to_le_bytes());
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update(cpu_feature_bits().to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Diretório padrão do cache (env `TG_WASM_JIT_CACHE_DIR` ou
/// `~/.cache/telegram-rust/wasm-jit`).
pub(crate) fn default_cache_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("TG_WASM_JIT_CACHE_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("telegram-rust")
            .join("wasm-jit"),
    )
}

struct CacheWriter(Vec<u8>);
impl CacheWriter {
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn bytes(&mut self, value: &[u8]) {
        self.u64(value.len() as u64);
        self.0.extend_from_slice(value);
    }
}

struct CacheReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> CacheReader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let slice = self.bytes.get(self.pos..self.pos.checked_add(count)?)?;
        self.pos += count;
        Some(slice)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u64()?).ok()?;
        self.take(len)
    }
}

fn serialize_image(image: &ImageData) -> Vec<u8> {
    let mut writer = CacheWriter(Vec::new());
    writer.bytes(&image.code);
    writer.u64(image.func_offsets.len() as u64);
    for offset in &image.func_offsets {
        writer.u64(*offset as u64);
    }
    writer.u64(image.entry_offsets.len() as u64);
    for offset in &image.entry_offsets {
        writer.u64(*offset as u64);
    }
    writer.u64(image.relocs.len() as u64);
    for reloc in &image.relocs {
        writer.u64(reloc.offset as u64);
        writer.u32(u32::from(reloc.kind));
        let (tag, value) = match reloc.target {
            RelocTargetKind::Func(index) => (0, index),
            RelocTargetKind::Entry(index) => (1, index),
            RelocTargetKind::LibCall(offset) => (2, offset),
        };
        writer.u32(tag);
        writer.u32(value);
        writer.i64(reloc.addend);
    }
    writer.u64(image.traps.len() as u64);
    for (start, end, traps) in &image.traps {
        writer.u64(*start as u64);
        writer.u64(*end as u64);
        writer.u64(traps.len() as u64);
        for (offset, trap) in traps {
            writer.u32(*offset);
            writer.u32(trap.code() as u32);
        }
    }
    writer.u64(image.trampolines.len() as u64);
    for (offset, id) in &image.trampolines {
        writer.u64(*offset as u64);
        writer.u32(*id);
    }
    writer.u64(image.stack_maps.len() as u64);
    for (offset, span, roots) in &image.stack_maps {
        writer.u64(*offset as u64);
        writer.u32(*span);
        writer.u64(roots.len() as u64);
        for root in roots {
            writer.u32(*root);
        }
    }
    writer.0
}

fn deserialize_image(bytes: &[u8]) -> Option<ImageData> {
    let mut reader = CacheReader { bytes, pos: 0 };
    let code = reader.bytes()?.to_vec();
    if code.is_empty() || code.len() > MAX_CODE_IMAGE_BYTES {
        return None;
    }
    let read_offsets = |reader: &mut CacheReader| -> Option<Vec<usize>> {
        let count = usize::try_from(reader.u64()?).ok()?;
        if count > MAX_ENTITIES {
            return None;
        }
        let mut offsets = Vec::with_capacity(count);
        for _ in 0..count {
            let offset = usize::try_from(reader.u64()?).ok()?;
            if offset >= code.len() {
                return None;
            }
            offsets.push(offset);
        }
        Some(offsets)
    };
    let func_offsets = read_offsets(&mut reader)?;
    let entry_offsets = read_offsets(&mut reader)?;
    if func_offsets.len() != entry_offsets.len() {
        return None;
    }
    let reloc_count = usize::try_from(reader.u64()?).ok()?;
    if reloc_count > 10_000_000 {
        return None;
    }
    let mut relocs = Vec::with_capacity(reloc_count);
    for _ in 0..reloc_count {
        let offset = usize::try_from(reader.u64()?).ok()?;
        let kind = u8::try_from(reader.u32()?).ok()?;
        let tag = reader.u32()?;
        let value = reader.u32()?;
        let addend = reader.i64()?;
        if offset + 8 > code.len() {
            return None;
        }
        let target = match tag {
            0 => RelocTargetKind::Func(value),
            1 => RelocTargetKind::Entry(value),
            2 => RelocTargetKind::LibCall(value),
            _ => return None,
        };
        relocs.push(RelocRecord {
            offset,
            kind,
            target,
            addend,
        });
    }
    let trap_count = usize::try_from(reader.u64()?).ok()?;
    if trap_count > MAX_ENTITIES * 2 {
        return None;
    }
    let mut traps = Vec::with_capacity(trap_count);
    for _ in 0..trap_count {
        let start = usize::try_from(reader.u64()?).ok()?;
        let end = usize::try_from(reader.u64()?).ok()?;
        if start > end || end > code.len() {
            return None;
        }
        let count = usize::try_from(reader.u64()?).ok()?;
        if count > 1_000_000 {
            return None;
        }
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            let offset = reader.u32()?;
            let trap = JitTrap::from_i32(i32::try_from(reader.u32()?).ok()?);
            list.push((offset, trap));
        }
        traps.push((start, end, list));
    }
    let trampoline_count = usize::try_from(reader.u64()?).ok()?;
    if trampoline_count > 1024 {
        return None;
    }
    let mut trampolines = Vec::with_capacity(trampoline_count);
    for _ in 0..trampoline_count {
        let offset = usize::try_from(reader.u64()?).ok()?;
        let id = reader.u32()?;
        if offset + 8 > code.len() || libcall_address(id) == 0 {
            return None;
        }
        trampolines.push((offset, id));
    }
    let stack_map_count = usize::try_from(reader.u64()?).ok()?;
    if stack_map_count > 10_000_000 {
        return None;
    }
    let mut stack_maps = Vec::with_capacity(stack_map_count);
    for _ in 0..stack_map_count {
        let offset = usize::try_from(reader.u64()?).ok()?;
        if offset >= code.len() {
            return None;
        }
        let span = reader.u32()?;
        if span > 64 * 1024 * 1024 {
            return None;
        }
        let root_count = usize::try_from(reader.u64()?).ok()?;
        if root_count > 1_000_000 {
            return None;
        }
        let mut roots = Vec::with_capacity(root_count);
        for _ in 0..root_count {
            let root = reader.u32()?;
            // Raiz dentro do frame (incoming args podem passar do
            // span por margem pequena; teto defensivo).
            if root > span.saturating_add(64 * 1024) {
                return None;
            }
            roots.push(root);
        }
        stack_maps.push((offset, span, roots));
    }
    if reader.pos != bytes.len() {
        return None;
    }
    Some(ImageData {
        code,
        func_offsets,
        entry_offsets,
        relocs,
        traps,
        trampolines,
        stack_maps,
    })
}

fn cache_load(dir: &Path, hash: &[u8; 32]) -> Option<ImageData> {
    let path = dir.join(format!("{}.jit", hex(hash)));
    let raw = std::fs::read(path).ok()?;
    // Formato: magic(8) + hash(32) + sha256(payload)(32) + payload.
    if raw.len() < 72 || &raw[..8] != b"TGJIT001" {
        return None;
    }
    if &raw[8..40] != hash.as_slice() {
        return None;
    }
    let payload = &raw[72..];
    let digest: [u8; 32] = Sha256::digest(payload).into();
    if &raw[40..72] != digest.as_slice() {
        return None;
    }
    deserialize_image(payload)
}

fn cache_store(dir: &Path, hash: &[u8; 32], image: &ImageData) {
    let payload = serialize_image(image);
    let digest: [u8; 32] = Sha256::digest(&payload).into();
    let mut raw = Vec::with_capacity(72 + payload.len());
    raw.extend_from_slice(b"TGJIT001");
    raw.extend_from_slice(hash);
    raw.extend_from_slice(&digest);
    raw.extend_from_slice(&payload);
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let final_path = dir.join(format!("{}.jit", hex(hash)));
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = dir.join(format!(
        ".{}.{}.{}.tmp",
        hex(hash),
        std::process::id(),
        unique
    ));
    if std::fs::write(&temp_path, &raw).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o600));
    }
    if std::fs::rename(&temp_path, &final_path).is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
}

// ---------------------------------------------------------------------------
// Módulo JIT compilado
// ---------------------------------------------------------------------------

pub(crate) struct JitModule {
    pub info: ModuleInfo,
    image: Arc<CodeImage>,
    func_offsets: Vec<usize>,
    entry_offsets: Vec<usize>,
    /// Stack maps reais (offset, span FP-SP, raízes SP-relativas).
    #[allow(dead_code)]
    pub stack_maps: Vec<(usize, u32, Vec<u32>)>,
    #[allow(dead_code)]
    pub cache_hit: bool,
    #[allow(dead_code)]
    pub hash: [u8; 32],
}

impl JitModule {
    fn func_code_ptr(&self, func_index: usize) -> Option<usize> {
        self.func_offsets
            .get(func_index)
            .map(|offset| self.image.func_ptr(*offset))
    }
    fn entry_ptr(&self, func_index: usize) -> Option<usize> {
        self.entry_offsets
            .get(func_index)
            .map(|offset| self.image.func_ptr(*offset))
    }
}

/// Pré-varredura dos caps do JIT (ver constantes `MAX_*` acima):
/// defesa em profundidade/recurso depois da saída da linha EOL
/// (os CVEs 2026-115889/115893 eram do cranelift 0.112.3; o
/// 0.139.1 é suportado). Roda
/// sobre os bytes crus, **antes** de tradução, codegen ou cache —
/// o JIT compila antes da validação do wasmi, então nada aqui pode
/// assumir módulo válido; qualquer erro de parse é fallback. Acima
/// de qualquer cap devolve [`JitError`] e o módulo inteiro executa
/// no wasmi, sem erro novo p/ o JS.
fn check_jit_caps(bytes: &[u8]) -> Result<(), JitError> {
    use wasmparser::{BlockType, CompositeInnerType, Operator, Payload, TypeRef};

    fn cap_err(reason: &str) -> JitError {
        JitError(format!("cap do JIT: {reason}"))
    }
    fn check_entities(count: u32, what: &str) -> Result<(), JitError> {
        if count as usize > MAX_ENTITIES {
            return Err(cap_err(what));
        }
        Ok(())
    }

    // (params, results) por tipo; tipo não-função = (0, 0) e cai
    // depois na elegibilidade normal (EH/GC -> wasmi).
    let mut type_arities: Vec<(u64, u64)> = Vec::new();
    // Índice de tipo de cada função (imports primeiro, depois as
    // definidas na ordem da seção de funções = ordem do código).
    let mut func_type_indices: Vec<u32> = Vec::new();
    let mut defined_count = 0usize;
    let mut body_index = 0usize;
    // Mistura legado+final no mesmo módulo é inválida pela spec
    // (addendum legado), mas o wasmparser não impõe: detecta aqui
    // e cai p/ o wasmi (CompileError), igual a módulo inválido.
    let mut legacy_seen = false;
    let mut final_seen = false;
    let mut exn_type_seen = false;
    let check_exn_type = |ty: wasmparser::ValType, seen: &mut bool| {
        if let wasmparser::ValType::Ref(rt) = ty {
            if let wasmparser::HeapType::Abstract { ty, .. } = rt.heap_type() {
                if matches!(
                    ty,
                    wasmparser::AbstractHeapType::Exn | wasmparser::AbstractHeapType::NoExn
                ) {
                    *seen = true;
                }
            }
        }
    };

    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|error| JitError(error.to_string()))?;
        match payload {
            Payload::TypeSection(reader) => {
                check_entities(reader.count(), "tipos demais")?;
                for rec_group in reader {
                    let rec_group = rec_group.map_err(|e| JitError(e.to_string()))?;
                    for subtype in rec_group.into_types() {
                        if type_arities.len() >= MAX_ENTITIES {
                            return Err(cap_err("tipos demais"));
                        }
                        let arity = match subtype.composite_type.inner {
                            CompositeInnerType::Func(func) => {
                                for ty in func.params().iter().chain(func.results().iter()) {
                                    check_exn_type(*ty, &mut exn_type_seen);
                                }
                                let params = func.params().len();
                                let results = func.results().len();
                                if params + results > MAX_TYPE_ARITY {
                                    return Err(cap_err("aridade de tipo acima do cap"));
                                }
                                (params as u64, results as u64)
                            }
                            CompositeInnerType::Struct(fields) => {
                                if fields.fields.len() > MAX_GC_FIELDS {
                                    return Err(cap_err("struct com campos demais"));
                                }
                                (0, 0)
                            }
                            CompositeInnerType::Array(_) => (0, 0),
                        };
                        type_arities.push(arity);
                    }
                }
            }
            Payload::ImportSection(reader) => {
                check_entities(reader.count(), "imports demais")?;
                for import in reader {
                    let import = import.map_err(|e| JitError(e.to_string()))?;
                    if let TypeRef::Func(type_index) = import.ty {
                        if func_type_indices.len() >= MAX_ENTITIES {
                            return Err(cap_err("funções demais"));
                        }
                        func_type_indices.push(type_index);
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                check_entities(reader.count(), "funções demais")?;
                for type_index in reader {
                    let type_index = type_index.map_err(|e| JitError(e.to_string()))?;
                    if func_type_indices.len() >= MAX_ENTITIES {
                        return Err(cap_err("funções demais"));
                    }
                    func_type_indices.push(type_index);
                    defined_count += 1;
                }
            }
            Payload::TableSection(reader) => check_entities(reader.count(), "tabelas demais")?,
            Payload::MemorySection(reader) => check_entities(reader.count(), "memórias demais")?,
            Payload::TagSection(reader) => check_entities(reader.count(), "tags demais")?,
            Payload::ExportSection(reader) => check_entities(reader.count(), "exports demais")?,
            Payload::ElementSection(reader) => {
                check_entities(reader.count(), "segmentos de elementos demais")?
            }
            Payload::DataSection(reader) => {
                check_entities(reader.count(), "segmentos de dados demais")?
            }
            Payload::DataCountSection { count, .. } => {
                check_entities(count, "segmentos de dados demais")?
            }
            Payload::GlobalSection(reader) => {
                check_entities(reader.count(), "globais demais")?;
                for global in reader {
                    let global = global.map_err(|e| JitError(e.to_string()))?;
                    check_exn_type(global.ty.content_type, &mut exn_type_seen);
                    let mut ops = 0u64;
                    for op in global.init_expr.get_operators_reader() {
                        op.map_err(|e| JitError(e.to_string()))?;
                        ops += 1;
                        if ops > MAX_CONST_EXPR_OPS {
                            return Err(cap_err("expressão constante acima do cap"));
                        }
                    }
                }
            }
            Payload::CodeSectionStart { count, .. } => {
                check_entities(count, "funções demais")?;
                if count as usize != defined_count {
                    return Err(cap_err("código diverge da seção de funções"));
                }
            }
            Payload::CodeSectionEntry(body) => {
                let func_position = func_type_indices.len() - defined_count + body_index;
                body_index += 1;
                let type_index = func_type_indices
                    .get(func_position)
                    .copied()
                    .ok_or_else(|| cap_err("corpo sem função declarada"))?;
                let (params, results) = type_arities
                    .get(type_index as usize)
                    .copied()
                    .ok_or_else(|| cap_err("função com tipo desconhecido"))?;
                let mut budget = params;
                // Locais: runs (count, tipo); soma com teto.
                let locals = body
                    .get_locals_reader()
                    .map_err(|e| JitError(e.to_string()))?;
                for local in locals {
                    let (count, ty) = local.map_err(|e| JitError(e.to_string()))?;
                    check_exn_type(ty, &mut exn_type_seen);
                    budget = budget.saturating_add(u64::from(count));
                    if budget > MAX_FUNCTION_BUDGET {
                        return Err(cap_err("função acima do orçamento (locals)"));
                    }
                }
                // Pilha de blocos: aridade do label de cada bloco
                // (loop = params, block/if = results).
                let mut blocks: Vec<u64> = Vec::new();
                let label_arity = |blocks: &[u64], depth: u32| -> u64 {
                    let depth = depth as usize;
                    if depth < blocks.len() {
                        blocks[blocks.len() - 1 - depth]
                    } else {
                        results
                    }
                };
                let block_arity = |blockty: BlockType| -> Result<(u64, u64), JitError> {
                    match blockty {
                        BlockType::Empty => Ok((0, 0)),
                        BlockType::Type(_) => Ok((0, 1)),
                        BlockType::FuncType(index) => type_arities
                            .get(index as usize)
                            .copied()
                            .ok_or_else(|| cap_err("bloco com tipo desconhecido")),
                    }
                };
                let operators = body
                    .get_operators_reader()
                    .map_err(|e| JitError(e.to_string()))?;
                for op in operators {
                    let op = op.map_err(|e| JitError(e.to_string()))?;
                    budget = budget.saturating_add(1);
                    match op {
                        Operator::BrTable { targets } => {
                            if targets.len() > MAX_BR_TABLE_TARGETS {
                                return Err(cap_err("br_table acima do cap de targets"));
                            }
                            budget = budget.saturating_add(u64::from(targets.len()) + 1);
                            // Valores do label são compartilhados entre
                            // targets no lowering; conta a maior
                            // aridade alcançada, não a soma.
                            let mut max_label = label_arity(&blocks, targets.default());
                            for target in targets.targets() {
                                let target = target.map_err(|e| JitError(e.to_string()))?;
                                max_label = max_label.max(label_arity(&blocks, target));
                            }
                            budget = budget.saturating_add(max_label);
                        }
                        Operator::Block { blockty } | Operator::If { blockty } => {
                            let (block_params, block_results) = block_arity(blockty)?;
                            budget = budget.saturating_add(block_params + block_results);
                            blocks.push(block_results);
                        }
                        Operator::Loop { blockty } => {
                            let (block_params, block_results) = block_arity(blockty)?;
                            budget = budget.saturating_add(block_params + block_results);
                            blocks.push(block_params);
                        }
                        Operator::TryTable { try_table } => {
                            final_seen = true;
                            let (block_params, block_results) = block_arity(try_table.ty)?;
                            budget = budget.saturating_add(
                                block_params + block_results + try_table.catches.len() as u64,
                            );
                            blocks.push(block_results);
                        }
                        Operator::Try { blockty } => {
                            legacy_seen = true;
                            let (block_params, block_results) = block_arity(blockty)?;
                            budget = budget.saturating_add(block_params + block_results);
                            blocks.push(block_results);
                        }
                        Operator::Catch { .. } | Operator::CatchAll | Operator::Rethrow { .. } => {
                            legacy_seen = true;
                        }
                        Operator::Delegate { .. } => {
                            legacy_seen = true;
                            blocks.pop();
                        }
                        Operator::ThrowRef => {
                            final_seen = true;
                        }
                        Operator::End => {
                            blocks.pop();
                        }
                        Operator::Br { relative_depth } | Operator::BrIf { relative_depth } => {
                            budget = budget.saturating_add(label_arity(&blocks, relative_depth));
                        }
                        Operator::Call { function_index }
                        | Operator::ReturnCall { function_index } => {
                            let callee_type = func_type_indices
                                .get(function_index as usize)
                                .copied()
                                .ok_or_else(|| cap_err("call p/ função desconhecida"))?;
                            let (callee_params, callee_results) = type_arities
                                .get(callee_type as usize)
                                .copied()
                                .ok_or_else(|| cap_err("call com tipo desconhecido"))?;
                            budget = budget.saturating_add(callee_params + callee_results);
                        }
                        Operator::CallIndirect { type_index, .. }
                        | Operator::ReturnCallIndirect { type_index, .. }
                        | Operator::CallRef { type_index }
                        | Operator::ReturnCallRef { type_index } => {
                            let (callee_params, callee_results) = type_arities
                                .get(type_index as usize)
                                .copied()
                                .ok_or_else(|| cap_err("call_indirect com tipo desconhecido"))?;
                            budget = budget.saturating_add(callee_params + callee_results);
                        }
                        Operator::Return => {
                            budget = budget.saturating_add(results);
                        }
                        _ => {}
                    }
                    if blocks.len() > MAX_BLOCK_DEPTH {
                        return Err(cap_err("aninhamento de blocos acima do cap"));
                    }
                    if budget > MAX_FUNCTION_BUDGET {
                        return Err(cap_err("função acima do orçamento"));
                    }
                }
            }
            Payload::Version { .. }
            | Payload::StartSection { .. }
            | Payload::CustomSection(_)
            | Payload::UnknownSection { .. }
            | Payload::End(_) => {}
            // Component model e afins: fora do JIT, wasmi decide.
            _ => return Err(cap_err("payload fora do JIT")),
        }
    }
    if legacy_seen && (final_seen || exn_type_seen) {
        return Err(cap_err(
            "mistura de EH legado e final no mesmo módulo (inválido)",
        ));
    }
    Ok(())
}

/// Validação completa p/ `WebAssembly.validate`: features do JIT
/// (EH legado+final, function-references) + proibição de mistura
/// legado/final que o wasmparser não impõe. Caps de recurso não
/// invalidam (módulo válido acima do cap compila com erro
/// declarado, mas `validate` segue a spec).
pub(crate) fn validate_module(bytes: &[u8]) -> bool {
    // Mistura: reusa a pré-varredura só p/ esse sinal; outros caps
    // não invalidam, então só o erro de mistura conta.
    if let Err(error) = check_jit_caps(bytes) {
        if error.0.contains("mistura de EH") {
            return false;
        }
    }
    wasmparser::Validator::new_with_features(wasm_features())
        .validate_all(bytes)
        .is_ok()
}

/// Compila o módulo p/ nativo (ou carrega do cache). Qualquer falha
/// é [`JitError`] = fallback p/ o wasmi, nunca erro p/ o JS.
pub(crate) fn compile_module(
    bytes: &[u8],
    limits: &JitLimits,
    cache_dir: Option<&Path>,
) -> Result<Arc<JitModule>, JitError> {
    // Caps CVE antes de tudo, inclusive do cache: imagem antiga
    // (pré-mitigação) nunca é aceita p/ módulo acima dos caps.
    check_jit_caps(bytes)?;
    let isa = make_isa()?;
    let config = isa.frontend_config();
    let hash = module_hash(bytes);
    if let Some(dir) = cache_dir {
        if let Some(image_data) = cache_load(dir, &hash) {
            // Info + validação sem codegen; contagens têm que casar
            // com a imagem cacheada, senão recompila.
            let mut environ = ModuleEnviron {
                info: ModuleInfo::default(),
                bodies: Vec::new(),
                translator: None,
                config,
                limits: limits.clone(),
                collect_only: true,
                elem_items_total: 0,
            };
            if cranelift_wasm::translate_module(bytes, &mut environ).is_ok()
                && environ.info.func_types.len() == image_data.func_offsets.len()
            {
                if let Ok(image) = CodeImage::load(&image_data) {
                    return Ok(Arc::new(JitModule {
                        info: environ.info,
                        image,
                        func_offsets: image_data.func_offsets,
                        entry_offsets: image_data.entry_offsets,
                        stack_maps: image_data.stack_maps,
                        cache_hit: true,
                        hash,
                    }));
                }
            }
        }
    }
    let mut environ = ModuleEnviron {
        info: ModuleInfo::default(),
        bodies: Vec::new(),
        translator: Some(FuncTranslator::new()),
        config,
        limits: limits.clone(),
        collect_only: false,
        elem_items_total: 0,
    };
    cranelift_wasm::translate_module(bytes, &mut environ)
        .map_err(|error| JitError(error.to_string()))?;
    let ModuleEnviron { info, bodies, .. } = environ;
    let image_data = compile_ir_functions(&info, bodies, &*isa)?;
    if let Some(dir) = cache_dir {
        cache_store(dir, &hash, &image_data);
    }
    let image = CodeImage::load(&image_data)?;
    Ok(Arc::new(JitModule {
        info,
        image,
        func_offsets: image_data.func_offsets,
        entry_offsets: image_data.entry_offsets,
        stack_maps: image_data.stack_maps,
        cache_hit: false,
        hash,
    }))
}

// ---------------------------------------------------------------------------
// Recuperação de trap (signal handler + landing pad)
// ---------------------------------------------------------------------------

#[repr(C)]
struct Landing {
    /// `sigjmp_buf` opaco (glibc x86_64=200B, aarch64~312B,
    /// bionic/musl menores; 1024B cobre com margem).
    buf: [u64; 128],
    trap: i32,
    prev: *mut Landing,
}

thread_local! {
    static LANDING: std::cell::Cell<*mut Landing> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    static ALTSTACK_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[link(name = "c")]
extern "C" {
    #[link_name = "__sigsetjmp"]
    fn sigsetjmp(env: *mut std::ffi::c_void, savesigs: libc::c_int) -> libc::c_int;
    fn siglongjmp(env: *mut std::ffi::c_void, val: libc::c_int) -> !;
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
extern "C" {
    fn sigsetjmp(env: *mut std::ffi::c_void, savesigs: libc::c_int) -> libc::c_int;
    fn siglongjmp(env: *mut std::ffi::c_void, val: libc::c_int) -> !;
}

static PREV_HANDLERS: Mutex<Vec<(libc::c_int, libc::sigaction)>> = Mutex::new(Vec::new());
static HANDLER_ONCE: OnceLock<()> = OnceLock::new();

fn ensure_trap_handler() {
    HANDLER_ONCE.get_or_init(|| {
        for signal in [libc::SIGILL, libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE] {
            // SAFETY: sigaction zerada + handler nosso; anterior salvo.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = trap_signal_handler as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut action.sa_mask);
                let mut prev: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut prev) == 0 {
                    if let Ok(mut handlers) = PREV_HANDLERS.lock() {
                        handlers.push((signal, prev));
                    }
                }
            }
        }
    });
    ALTSTACK_READY.with(|ready| {
        if !ready.get() {
            ready.set(true);
            // SAFETY: mmap de altstack vazada de propósito (vive
            // enquanto a thread viver; handler de stack-overflow
            // precisa dela).
            unsafe {
                let size = 64 * 1024;
                let ptr = libc::mmap(
                    std::ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                if ptr != libc::MAP_FAILED {
                    let stack = libc::stack_t {
                        ss_sp: ptr,
                        ss_flags: 0,
                        ss_size: size,
                    };
                    libc::sigaltstack(&stack, std::ptr::null_mut());
                }
            }
        }
    });
}

fn fault_pc(context: *mut libc::c_void) -> usize {
    if context.is_null() {
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: context é ucontext_t do kernel p/ este sinal.
        unsafe {
            let ucontext = context as *const libc::ucontext_t;
            (*ucontext).uc_mcontext.gregs[libc::REG_RIP as usize] as usize
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: idem.
        unsafe {
            let ucontext = context as *const libc::ucontext_t;
            (*ucontext).uc_mcontext.pc as usize
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        0
    }
}

fn fault_sp(context: *mut libc::c_void) -> usize {
    if context.is_null() {
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: idem fault_pc.
        unsafe {
            let ucontext = context as *const libc::ucontext_t;
            (*ucontext).uc_mcontext.gregs[libc::REG_RSP as usize] as usize
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: idem.
        unsafe {
            let ucontext = context as *const libc::ucontext_t;
            (*ucontext).uc_mcontext.sp as usize
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        0
    }
}

extern "C" fn trap_signal_handler(
    signal: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    let pc = fault_pc(context);
    let landing = LANDING.with(|cell| cell.get());
    if !landing.is_null() {
        if let Some(mut trap) = trap_for_pc(pc) {
            if trap == JitTrap::Unknown && (signal == libc::SIGSEGV || signal == libc::SIGBUS) {
                // Sem metadado: probe de pilha (fault perto do SP)
                // ou guard page da memória linear.
                let fault_addr = if info.is_null() {
                    0
                } else {
                    // SAFETY: siginfo válido do kernel.
                    unsafe { (*info).si_addr() as usize }
                };
                let sp = fault_sp(context);
                trap = if sp != 0 && fault_addr <= sp && sp - fault_addr < 1024 * 1024 {
                    JitTrap::StackOverflow
                } else {
                    JitTrap::HeapOutOfBounds
                };
            }
            // SAFETY: landing vivo na thread que executava o JIT.
            unsafe {
                (*landing).trap = trap.code();
                siglongjmp((*landing).buf.as_mut_ptr() as *mut std::ffi::c_void, 1);
            }
        }
    }
    // Fora de código JIT (ou sem landing): encadeia p/ o anterior.
    let prev = PREV_HANDLERS.try_lock().ok().and_then(|handlers| {
        handlers
            .iter()
            .find(|(sig, _)| *sig == signal)
            .map(|(_, action)| *action)
    });
    match prev {
        Some(action) if action.sa_flags & libc::SA_SIGINFO != 0 => {
            // SAFETY: handler anterior registrado pelo processo.
            unsafe {
                let handler: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                    std::mem::transmute(action.sa_sigaction);
                handler(signal, info, context);
            }
        }
        Some(action)
            if action.sa_sigaction != libc::SIG_DFL && action.sa_sigaction != libc::SIG_IGN =>
        {
            // SAFETY: idem.
            unsafe {
                let handler: extern "C" fn(libc::c_int) = std::mem::transmute(action.sa_sigaction);
                handler(signal);
            }
        }
        _ => {
            // SAFETY: restaura default e retorna; a instrução
            // faltante reexecuta e o processo morre como morreria
            // sem o nosso handler.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
    }
}

/// Executa código JIT com landing pad de trap nesta thread.
#[inline(never)]
fn run_with_landing(entry: impl FnOnce()) -> Result<(), JitTrap> {
    ensure_trap_handler();
    let prev = LANDING.with(|cell| cell.get());
    let mut landing = Box::new(Landing {
        buf: [0; 128],
        trap: 0,
        prev,
    });
    let landing_ptr = &mut *landing as *mut Landing;
    LANDING.with(|cell| cell.set(landing_ptr));
    // SAFETY: buf é sigjmp_buf com margem. savesigs=0: com 1 o
    // sigsetjmp faz syscall de máscara a cada chamada exportada
    // (~1 us medido no dispatch); sem salvar, o caminho rápido é
    // só registradores e a máscara é restaurada manualmente no
    // caminho de trap (raro), desbloqueando os sinais do handler
    // que o kernel bloqueou durante a execução dele. Estado lido
    // depois fica no heap (landing) e é relido com volatile —
    // locais não são confiáveis após siglongjmp.
    let jumped = unsafe { sigsetjmp(landing.buf.as_mut_ptr() as *mut std::ffi::c_void, 0) };
    if jumped == 0 {
        entry();
        LANDING.with(|cell| cell.set(prev));
        Ok(())
    } else {
        let trap = unsafe { std::ptr::read_volatile(&landing.trap) };
        let prev = unsafe { std::ptr::read_volatile(&landing.prev) };
        LANDING.with(|cell| cell.set(prev));
        // SAFETY: desbloqueia os sinais de trap nesta thread
        // (equivalente ao restore do savesigs=1, só no trap).
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGILL, libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE] {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
        }
        Err(JitTrap::from_i32(trap))
    }
}

// ---------------------------------------------------------------------------
// Instância JIT
// ---------------------------------------------------------------------------

/// Callback do host p/ import (integração chama a função JS).
/// Devolve 0 ok, != 0 erro (exceção JS pendente na integração).
pub(crate) type HostImportFn = unsafe extern "C" fn(
    host_ptr: *mut std::ffi::c_void,
    import_index: u32,
    args: *const [u8; 16],
    results: *mut [u8; 16],
) -> i32;

/// Erro de instanciação JIT.
#[derive(Debug)]
pub(crate) enum InstantiateError {
    /// Falha antes de qualquer efeito observável: fallback wasmi.
    #[allow(dead_code)]
    Fallback(JitError),
    /// Erro de link (segmento ativo fora de faixa etc.).
    Link(String),
    /// Trap na função start (inclui Host = exceção JS).
    Trap(JitTrap),
}

/// Memória de uma instância: regular (mmap próprio, caminho
/// histórico idêntico) ou compartilhada (`Arc<SharedMemory>`,
/// definida shared ou importada — várias instâncias/threads e o
/// SAB do JS sobre o mesmo mmap).
enum MemoryState {
    Regular {
        base: *mut u8,
        reserve_len: usize,
        len_bytes: usize,
        maximum_pages: Option<u64>,
        memory64: bool,
    },
    Shared(Arc<SharedMemory>),
}

impl MemoryState {
    fn base_ptr(&self) -> *mut u8 {
        match self {
            MemoryState::Regular { base, .. } => *base,
            MemoryState::Shared(memory) => memory.base_ptr(),
        }
    }

    /// Comprimento atual em bytes (shared: load atômico da célula
    /// do SAB — grow de outra thread já aparece aqui).
    fn len_bytes(&self) -> usize {
        match self {
            MemoryState::Regular { len_bytes, .. } => *len_bytes,
            MemoryState::Shared(memory) => memory.len_bytes(),
        }
    }

    #[allow(dead_code)] // simetria da API interna de MemoryState
    fn maximum_pages(&self) -> Option<u64> {
        match self {
            MemoryState::Regular { maximum_pages, .. } => *maximum_pages,
            MemoryState::Shared(memory) => Some(memory.maximum_pages()),
        }
    }

    fn memory64(&self) -> bool {
        match self {
            MemoryState::Regular { memory64, .. } => *memory64,
            MemoryState::Shared(memory) => memory.memory64(),
        }
    }

    fn shared(&self) -> bool {
        matches!(self, MemoryState::Shared(_))
    }

    fn shared_handle(&self) -> Option<Arc<SharedMemory>> {
        match self {
            MemoryState::Shared(memory) => Some(Arc::clone(memory)),
            MemoryState::Regular { .. } => None,
        }
    }
}

// SAFETY: base regular é mmap próprio da instância; shared é
// Arc<SharedMemory> Send+Sync por desenho. Acesso regular só via
// métodos da instância/libcalls na thread que executa o módulo.
unsafe impl Send for MemoryState {}

impl Drop for MemoryState {
    fn drop(&mut self) {
        if let MemoryState::Regular {
            base, reserve_len, ..
        } = self
        {
            if !base.is_null() {
                // SAFETY: base/reserve_len do mmap em instantiate.
                unsafe {
                    libc::munmap(*base as *mut libc::c_void, *reserve_len);
                }
            }
        }
        // Shared: munmap é do core do SharedMemory, quando o
        // último dono (instâncias + clones do SAB) some.
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TableElem {
    code: usize,
    ctx: usize,
    sig: u64,
    func: u32,
    _pad: u32,
}

impl TableElem {
    const NULL: Self = Self {
        code: 0,
        ctx: 0,
        sig: 0,
        func: u32::MAX,
        _pad: 0,
    };
}

/// Tabela compartilhada entre instâncias (import/export): o
/// storage é um só; slots de vmctx são ressincronizados nos
/// pontos de entrada/retorno de host (ver `sync_imported_tables`).
pub(crate) struct SharedTable {
    elems: Vec<TableElem>,
    maximum: Option<u32>,
    /// Tipo canônico do elemento.
    // Base do coletor da Fase 3 / prova em teste.
    #[allow(dead_code)]
    pub elem: StoredVal,
}

impl SharedTable {
    pub(crate) fn new(elem: StoredVal, minimum: u32, maximum: Option<u32>) -> Self {
        Self {
            elems: vec![TableElem::NULL; minimum as usize],
            maximum,
            elem,
        }
    }
    pub(crate) fn len(&self) -> usize {
        self.elems.len()
    }
    pub(crate) fn maximum(&self) -> Option<u32> {
        self.maximum
    }
    /// Tabela criada via JS com valor inicial (codificação GC/
    /// extern/exn direta no campo `code`).
    pub(crate) fn with_initial(
        elem: StoredVal,
        minimum: u32,
        maximum: Option<u32>,
        code: i64,
    ) -> Self {
        Self {
            elems: vec![
                TableElem {
                    code: code as usize,
                    ..TableElem::NULL
                };
                minimum as usize
            ],
            maximum,
            elem,
        }
    }
    pub(crate) fn get_code(&self, at: usize) -> Option<i64> {
        self.elems.get(at).map(|elem| elem.code as i64)
    }
    pub(crate) fn set_code(&mut self, at: usize, code: i64) -> bool {
        match self.elems.get_mut(at) {
            Some(slot) => {
                slot.code = code as usize;
                true
            }
            None => false,
        }
    }
    /// Elemento funcref como codificação de fronteira (caixa
    /// estrangeira; tabela criada via JS, sem instância dona).
    pub(crate) fn get_funcref_encoding(&self, at: usize) -> Option<i64> {
        let element = *self.elems.get(at)?;
        Some(if element.code == 0 {
            0
        } else {
            foreign_funcref_box(element)
        })
    }
    /// Escreve elemento funcref a partir da codificação de
    /// fronteira (0 = null, caixa estrangeira). Codificação de
    /// índice próprio não entra aqui (sem instância dona).
    pub(crate) fn set_funcref_encoding(&mut self, at: usize, encoding: i64) -> bool {
        let element = if encoding == 0 {
            TableElem::NULL
        } else if let Some(boxed) = funcref_box_check(encoding) {
            // SAFETY: caixa vazada internada.
            let boxed = unsafe { &*boxed };
            TableElem {
                code: boxed.code,
                ctx: boxed.ctx,
                sig: boxed.sig,
                func: boxed.func,
                _pad: 0,
            }
        } else {
            return false;
        };
        match self.elems.get_mut(at) {
            Some(slot) => {
                *slot = element;
                true
            }
            None => false,
        }
    }
    /// Grow com elemento funcref de fronteira.
    pub(crate) fn grow_funcref_encoding(
        &mut self,
        delta: usize,
        encoding: i64,
        max_elements: usize,
    ) -> Option<usize> {
        let old = self.elems.len();
        // Valida a codificação num slot temporário.
        let mut probe = vec![TableElem::NULL];
        let element = {
            let mut tmp = SharedTable {
                elems: std::mem::take(&mut probe),
                maximum: None,
                elem: self.elem,
            };
            if !tmp.set_funcref_encoding(0, encoding) {
                return None;
            }
            tmp.elems[0]
        };
        let new_len = old.checked_add(delta)?;
        if new_len > max_elements {
            return None;
        }
        if let Some(maximum) = self.maximum {
            if new_len > maximum as usize {
                return None;
            }
        }
        self.elems.resize(new_len, element);
        Some(old)
    }
    pub(crate) fn grow_code(
        &mut self,
        delta: usize,
        code: i64,
        max_elements: usize,
    ) -> Option<usize> {
        let old = self.elems.len();
        let new_len = old.checked_add(delta)?;
        if new_len > max_elements {
            return None;
        }
        if let Some(maximum) = self.maximum {
            if new_len > maximum as usize {
                return None;
            }
        }
        self.elems.resize(
            new_len,
            TableElem {
                code: code as usize,
                ..TableElem::NULL
            },
        );
        Some(old)
    }
}

pub(crate) type SharedTableHandle = Arc<std::sync::Mutex<SharedTable>>;

/// Global compartilhado (importado ou ref exportado): slot de
/// 16 bytes; funcref guarda caixa estrangeira (identidade entre
/// instâncias), GC/exn/extern guardam a codificação global.
pub(crate) struct SharedGlobal {
    slot: [u8; 16],
    pub ty: StoredVal,
    #[allow(dead_code)] // linkagem lê via registro da ponte
    pub mutable: bool,
}

impl SharedGlobal {
    pub(crate) fn with_initial(ty: StoredVal, mutable: bool, initial: JitVal) -> Self {
        let mut global = Self::new(ty, mutable);
        match initial {
            JitVal::I32(value) => global.slot[..4].copy_from_slice(&value.to_le_bytes()),
            JitVal::I64(value) | JitVal::Ref(value) => {
                global.slot[..8].copy_from_slice(&value.to_le_bytes())
            }
            JitVal::F32(value) => global.slot[..4].copy_from_slice(&value.to_bits().to_le_bytes()),
            JitVal::F64(value) => global.slot[..8].copy_from_slice(&value.to_bits().to_le_bytes()),
            JitVal::V128(value) => global.slot.copy_from_slice(&value.to_le_bytes()),
        }
        global
    }

    pub(crate) fn value(&self) -> JitVal {
        // Tipo canônico -> JitType aproximado p/ leitura de slot
        // (referências e numéricos têm o mesmo layout).
        let ty = match self.ty {
            StoredVal::I32 => JitType::I32,
            StoredVal::I64 => JitType::I64,
            StoredVal::F32 => JitType::F32,
            StoredVal::F64 => JitType::F64,
            StoredVal::V128 => JitType::V128,
            StoredVal::Ref { .. } => JitType::Ref(RefKind::Extern),
        };
        JitVal::read_slot(ty, &self.slot)
    }

    pub(crate) fn set_value(&mut self, value: JitVal) {
        let mut slot = [0u8; 16];
        value.write_slot(&mut slot);
        self.slot = slot;
    }

    pub(crate) fn new(ty: StoredVal, mutable: bool) -> Self {
        Self {
            slot: [0; 16],
            ty,
            mutable,
        }
    }
}

pub(crate) type SharedGlobalHandle = Arc<std::sync::Mutex<SharedGlobal>>;

/// Caixa de funcref estrangeira: identidade de função de outra
/// instância atravessando tabela/global/fronteira. Segura a
/// instância dona viva (`Arc`), como a spec exige de funcref
/// exportada. Vazamento limitado: uma caixa por (instância,
/// função) exposta, internada.
#[repr(C)]
struct FuncRefBox {
    magic: u64,
    code: usize,
    ctx: usize,
    sig: u64,
    func: u32,
    _pad: u32,
    keepalive: Arc<InstanceState>,
}

const FUNCREF_BOX_MAGIC: u64 = 0x5447_4652_0000_0001;

fn funcref_box_check(value: i64) -> Option<*const FuncRefBox> {
    if value <= 0 || value & 1 != 0 || value < 4096 {
        return None;
    }
    let ptr = value as *const FuncRefBox;
    // SAFETY: valores internos são caixas vazadas internadas ou
    // codificações pequenas; a fronteira JS nunca aceita ponteiro
    // cru, então ponteiro alinhado aqui é caixa nossa.
    if unsafe { (*ptr).magic } == FUNCREF_BOX_MAGIC {
        Some(ptr)
    } else {
        None
    }
}

// SAFETY: estado acessado só na thread que executa a instância
// (desenho do backend); Arc/Weak existem p/ keepalive de funcref
// estrangeira e registro de instâncias vivas.
unsafe impl Send for InstanceState {}
unsafe impl Sync for InstanceState {}

/// Heap GC compartilhável (Fase 2a): instância e clones pthread
/// dividem o mesmo heap (objeto GC atravessa pthread via
/// global/tabela compartilhados, mutação visível dos dois
/// lados, cap único da família). Alocação serializada no mutex;
/// coleta é stop-the-world cooperativo: coletor pede parada,
/// pares executando o mesmo heap estacionam em safepoints
/// (alocação, fuel de loop, retorno de host import/wait)
/// publicando frames p/ enumeração de raízes, ou já estão
/// bloqueados publicados (host import/atomic wait). Par que não
/// estaciona no teto (trecho longo sem safepoint) adia a coleta
/// — nunca coleta com mutador concorrente solto.
pub(crate) struct SharedGcHeap {
    heap: Mutex<GcHeap>,
    coord: Mutex<GcCoord>,
    wake: Condvar,
}

struct GcCoord {
    /// Thread coletando agora (dona do stop-the-world).
    collecting: Option<u64>,
    /// Thread -> pilha de listas de frames publicados
    /// (estacionada em safepoint ou bloqueada em host/wait).
    parked: HashMap<u64, Vec<Vec<(usize, usize)>>>,
}

impl SharedGcHeap {
    fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            heap: Mutex::new(GcHeap::new(cap)),
            coord: Mutex::new(GcCoord {
                collecting: None,
                parked: HashMap::new(),
            }),
            wake: Condvar::new(),
        })
    }

    fn lock_heap(&self) -> std::sync::MutexGuard<'_, GcHeap> {
        self.heap.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn collecting_by_other(&self, me: u64) -> bool {
        let coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
        coord.collecting.is_some_and(|owner| owner != me)
    }

    /// Publica frames de thread bloqueada (host import/wait):
    /// coletor pode prosseguir enumerando estas raízes; a
    /// thread não muta o heap enquanto bloqueada (reentrada JS
    /// espera na entrada da chamada/guarda de publicação).
    fn publish_blocked(&self, me: u64, frames: Vec<(usize, usize)>) {
        {
            let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
            coord.parked.entry(me).or_default().push(frames);
        }
        self.wake.notify_all();
    }

    fn unpublish_blocked(&self, me: u64) {
        {
            let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(stack) = coord.parked.get_mut(&me) {
                stack.pop();
                if stack.is_empty() {
                    coord.parked.remove(&me);
                }
            }
        }
        self.wake.notify_all();
    }

    /// Safepoint: se outro coletor pediu parada, publica frames
    /// e espera a coleta terminar (teto `timeout`; `false` =
    /// estourou — chamador não retoma mutação, erra limpo).
    fn park_if_collecting(&self, me: u64, frames: Vec<(usize, usize)>, timeout: Duration) -> bool {
        if !self.collecting_by_other(me) {
            return true;
        }
        self.publish_blocked(me, frames);
        let deadline = Instant::now() + timeout;
        let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
        let mut done = true;
        while coord.collecting.is_some_and(|owner| owner != me) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                done = false;
                break;
            }
            match self.wake.wait_timeout(coord, remaining) {
                Ok((guard, _)) => coord = guard,
                Err(poisoned) => coord = poisoned.into_inner().0,
            }
        }
        drop(coord);
        self.unpublish_blocked(me);
        done
    }

    /// Espera coleta alheia terminar sem publicar frames
    /// (entrada de chamada: ainda sem locais JIT).
    fn wait_no_collect(&self, me: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
        while coord.collecting.is_some_and(|owner| owner != me) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.wake.wait_timeout(coord, remaining) {
                Ok((guard, _)) => coord = guard,
                Err(poisoned) => coord = poisoned.into_inner().0,
            }
        }
        true
    }

    /// Assume o stop-the-world: marca coletando e espera todo
    /// par executando este heap estacionar/bloquear/sair (teto
    /// `timeout`). Sucesso devolve snapshot dos frames
    /// publicados dos pares; falha limpa o pedido e acorda os
    /// estacionados (coleta adiada, sem corrupção).
    fn begin_stop_the_world(
        &self,
        me: u64,
        timeout: Duration,
        peers_executing: &dyn Fn() -> Vec<u64>,
    ) -> Option<Vec<(usize, usize)>> {
        {
            let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
            if coord.collecting.is_some() {
                return None;
            }
            coord.collecting = Some(me);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let peers = peers_executing();
            let snapshot = {
                let coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
                if peers.iter().all(|peer| coord.parked.contains_key(peer)) {
                    let mut frames = Vec::new();
                    for peer in &peers {
                        if let Some(stack) = coord.parked.get(peer) {
                            for list in stack {
                                frames.extend(list.iter().copied());
                            }
                        }
                    }
                    Some(frames)
                } else {
                    None
                }
            };
            if let Some(frames) = snapshot {
                return Some(frames);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.end_stop_the_world(me);
                return None;
            }
            let coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self
                .wake
                .wait_timeout(coord, remaining.min(Duration::from_millis(5)));
        }
    }

    fn end_stop_the_world(&self, me: u64) {
        {
            let mut coord = self.coord.lock().unwrap_or_else(|e| e.into_inner());
            if coord.collecting == Some(me) {
                coord.collecting = None;
            }
        }
        self.wake.notify_all();
    }

    /// Acorda coletor esperando pares (saída de chamada muda o
    /// conjunto executando).
    fn notify_coord(&self) {
        self.wake.notify_all();
    }
}

struct InstanceState {
    module: Arc<JitModule>,
    ctx_words: Vec<u64>,
    memories: Vec<MemoryState>,
    tables: Vec<SharedTableHandle>,
    /// Identidade runtime de cada tag (importada = do exportador/
    /// JS; definida = fresca nesta instanciação).
    tag_identities: Vec<u64>,
    data_segments: Vec<Option<Vec<u8>>>,
    /// Segmentos passivos avaliados: codificações de referência.
    elem_segments: Vec<Option<Vec<i64>>>,
    /// Storage compartilhado por global (importado/ref exportado);
    /// `None` = slot direto no vmctx.
    shared_globals: Vec<Option<SharedGlobalHandle>>,
    /// Heap GC compartilhável (cap em `limits.gc_heap_bytes`;
    /// clones pthread dividem o heap da família — Fase 2a).
    gc: Arc<SharedGcHeap>,
    /// Caixas funcref internadas por índice de função. Mutex:
    /// caixa estrangeira pode ser pedida de outra thread
    /// (pthread/Worker compartilhando tabela).
    funcref_boxes: std::sync::Mutex<std::collections::HashMap<u32, i64>>,
    /// Auto-referência fraca p/ caixas funcref (keepalive).
    self_weak: std::sync::Weak<InstanceState>,
    limits: JitLimits,
    /// Thread executando esta instância (0 = ociosa; id único por
    /// thread). Coletor do mesmo heap estaciona pares executando
    /// (stop-the-world cooperativo, Fase 2a); coletor de outro
    /// heap só enumera raízes de instância ociosa ou da própria
    /// thread — objeto escapado p/ local de instância de outro
    /// heap executando concorrentemente segue limite declarado.
    executing_thread: AtomicU64,
    /// Controle compartilhável da instância (deadline/cancel/exit):
    /// outra thread (terminate/cancel) alcança sem travar a
    /// execução.
    control: Arc<InstanceControl>,
}

/// Deadline/cancel/exit de uma instância, compartilhável entre
/// threads (Fase 2: terminate/cancel de fora, exit de dentro).
pub(crate) struct InstanceControl {
    deadline_mono_ns: AtomicU64,
    cancel_requested: AtomicBool,
    exit_requested: AtomicBool,
    exit_value: AtomicI64,
}

impl InstanceControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            deadline_mono_ns: AtomicU64::new(0),
            cancel_requested: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            exit_value: AtomicI64::new(0),
        })
    }
    pub(crate) fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
    }
    pub(crate) fn expire_deadline(&self) {
        self.deadline_mono_ns
            .store(instant_to_mono_ns(Instant::now()), Ordering::SeqCst);
    }
    pub(crate) fn request_exit(&self, value: i32) {
        self.exit_value.store(i64::from(value), Ordering::SeqCst);
        self.exit_requested.store(true, Ordering::SeqCst);
    }
    pub(crate) fn thread_flags(&self) -> (bool, Option<i32>) {
        let cancel = self.cancel_requested.load(Ordering::SeqCst);
        let exit = self
            .exit_requested
            .load(Ordering::SeqCst)
            .then(|| self.exit_value.load(Ordering::SeqCst) as i32);
        (cancel, exit)
    }
}

/// Origem monotônica p/ deadlines atômicos entre threads.
fn mono_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Id único não-zero da thread corrente (p/ `executing_thread`).
fn thread_uid() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static UID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    UID.with(|cell| {
        let uid = cell.get();
        if uid != 0 {
            uid
        } else {
            let uid = NEXT.fetch_add(1, Ordering::Relaxed);
            cell.set(uid);
            uid
        }
    })
}

fn instant_to_mono_ns(deadline: Instant) -> u64 {
    let nanos = deadline.saturating_duration_since(mono_origin()).as_nanos();
    u64::try_from(nanos).unwrap_or(u64::MAX).max(1)
}

fn mono_ns_to_instant(ns: u64) -> Instant {
    mono_origin() + Duration::from_nanos(ns)
}

impl InstanceState {
    fn ctx_ptr(&mut self) -> *mut u8 {
        self.ctx_words.as_mut_ptr() as *mut u8
    }

    fn write_ctx_u64(&mut self, offset: i32, value: u64) {
        // SAFETY: offset dentro do layout do vmctx alocado.
        unsafe {
            std::ptr::write_unaligned(self.ctx_ptr().add(offset as usize) as *mut u64, value);
        }
    }

    fn read_ctx_u64(&mut self, offset: i32) -> u64 {
        // SAFETY: idem.
        unsafe { std::ptr::read_unaligned(self.ctx_ptr().add(offset as usize) as *const u64) }
    }

    fn sync_memory_slot(&mut self, index: usize) {
        let layout = self.module.info.layout();
        // Regular: slot = {base, bound_bytes}. Shared: slot =
        // {base, ponteiro p/ célula atômica de comprimento} — o
        // heap compartilhado dereferencia atomicamente a cada
        // acesso, então grow alheio não exige re-sincronizar slot
        // nenhum (esta escrita é idempotente p/ shared).
        let (base, bound) = match self.memories.get(index) {
            Some(MemoryState::Regular {
                base, len_bytes, ..
            }) => (*base as u64, *len_bytes as u64),
            Some(MemoryState::Shared(memory)) => {
                (memory.base_ptr() as u64, memory.len_atomic_ptr() as u64)
            }
            None => return,
        };
        let off = layout.memory_off(index);
        self.write_ctx_u64(off, base);
        self.write_ctx_u64(off + 8, bound);
    }

    fn sync_table_slot(&mut self, index: usize) {
        let layout = self.module.info.layout();
        let (base, len) = match self.tables.get(index) {
            Some(table) => {
                let table = table.lock().unwrap_or_else(|e| e.into_inner());
                (table.elems.as_ptr() as u64, table.elems.len() as u64)
            }
            None => return,
        };
        let off = layout.table_off(index);
        self.write_ctx_u64(off, base);
        self.write_ctx_u64(off + 8, len);
    }

    /// Ressincroniza slots de tabelas importadas (o exportador
    /// pode ter crescido/reallocado desde a última sincronização).
    fn sync_imported_tables(&mut self) {
        // Sem alocação por chamada (dispatch): varre índices.
        for index in 0..self.module.info.tables.len() {
            if self.module.info.tables[index].imported {
                self.sync_table_slot(index);
            }
        }
    }

    fn func_element(&mut self, func_index: u32) -> TableElem {
        let code = self.module.func_code_ptr(func_index as usize).unwrap_or(0);
        let sig = self
            .module
            .info
            .func_types
            .get(func_index as usize)
            .map(|ty| self.module.info.canonical_sig(*ty))
            .unwrap_or(0);
        TableElem {
            code,
            ctx: self.ctx_ptr() as usize,
            sig,
            func: func_index,
            _pad: 0,
        }
    }

    /// Caixa funcref internada p/ função desta instância.
    fn funcref_box(&mut self, func_index: u32) -> i64 {
        if let Some(boxed) = self
            .funcref_boxes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&func_index)
            .copied()
        {
            return boxed;
        }
        let element = self.func_element(func_index);
        let Some(keepalive) = self.self_weak.upgrade() else {
            return 0;
        };
        let boxed = Box::leak(Box::new(FuncRefBox {
            magic: FUNCREF_BOX_MAGIC,
            code: element.code,
            ctx: element.ctx,
            sig: element.sig,
            func: func_index,
            _pad: 0,
            keepalive,
        })) as *mut FuncRefBox as i64;
        self.funcref_boxes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(func_index, boxed);
        boxed
    }

    /// Codificação de funcref desta instância p/ valor que cruza
    /// instância (tabela/global/JS): caixa internada.
    fn funcref_foreign(&mut self, encoding: i64) -> i64 {
        if encoding == 0 || funcref_box_check(encoding).is_some() {
            return encoding;
        }
        match u32::try_from(encoding - 1) {
            Ok(func) if (func as usize) < self.module.info.func_types.len() => {
                self.funcref_box(func)
            }
            _ => encoding,
        }
    }

    /// Elemento de tabela a partir de codificação no contexto
    /// desta instância, conforme o tipo do elemento.
    fn decode_element(&mut self, elem_ty: JitType, encoding: i64) -> Option<TableElem> {
        match elem_ty {
            JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. }) => {
                if encoding == 0 {
                    return Some(TableElem::NULL);
                }
                if let Some(boxed) = funcref_box_check(encoding) {
                    // SAFETY: caixa vazada internada.
                    let boxed = unsafe { &*boxed };
                    return Some(TableElem {
                        code: boxed.code,
                        ctx: boxed.ctx,
                        sig: boxed.sig,
                        func: boxed.func,
                        _pad: 0,
                    });
                }
                let func_index = u32::try_from(encoding - 1).ok()?;
                if func_index as usize >= self.module.info.func_types.len() {
                    return None;
                }
                Some(self.func_element(func_index))
            }
            // GC/extern/exn: codificação global no campo code.
            _ => Some(TableElem {
                code: encoding as usize,
                ctx: 0,
                sig: 0,
                func: u32::MAX,
                _pad: 0,
            }),
        }
    }

    /// Codificação (contexto desta instância) de elemento lido.
    fn encode_element(&mut self, elem_ty: JitType, element: TableElem) -> i64 {
        match elem_ty {
            JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. }) => {
                if element.code == 0 {
                    0
                } else if element.ctx == self.ctx_ptr() as usize {
                    i64::from(element.func) + 1
                } else {
                    // Função de outra instância: caixa dela. A caixa
                    // é criada pelo dono via registro global de
                    // instâncias vivas por ctx.
                    foreign_funcref_box(element)
                }
            }
            _ => element.code as i64,
        }
    }

    fn global_value(&mut self, index: usize) -> Option<JitVal> {
        let ty = self.module.info.globals.get(index)?.ty;
        if let Some(Some(shared)) = self.shared_globals.get(index) {
            let slot = shared.lock().unwrap_or_else(|e| e.into_inner()).slot;
            let value = JitVal::read_slot(ty, &slot);
            // Funcref em storage compartilhado é caixa; no contexto
            // desta instância, própria função volta a índice+1.
            if let JitVal::Ref(encoding) = value {
                if matches!(
                    ty,
                    JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. })
                ) {
                    if let Some(boxed) = funcref_box_check(encoding) {
                        // SAFETY: caixa vazada internada.
                        let boxed = unsafe { &*boxed };
                        if boxed.ctx == self.ctx_ptr() as usize {
                            return Some(JitVal::Ref(i64::from(boxed.func) + 1));
                        }
                    }
                }
            }
            return Some(value);
        }
        let layout = self.module.info.layout();
        let off = layout.global_off(index) as usize;
        let mut slot = [0u8; 16];
        // SAFETY: slot do global dentro do vmctx.
        unsafe {
            std::ptr::copy_nonoverlapping(self.ctx_ptr().add(off), slot.as_mut_ptr(), 16);
        }
        Some(JitVal::read_slot(ty, &slot))
    }

    fn set_global_value(&mut self, index: usize, value: JitVal) {
        let ty = self.module.info.globals.get(index).map(|g| g.ty);
        if let Some(Some(shared)) = self.shared_globals.get(index).cloned() {
            let value = match (ty, value) {
                (
                    Some(JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. })),
                    JitVal::Ref(encoding),
                ) => JitVal::Ref(self.funcref_foreign(encoding)),
                _ => value,
            };
            let mut slot = [0u8; 16];
            value.write_slot(&mut slot);
            shared.lock().unwrap_or_else(|e| e.into_inner()).slot = slot;
            return;
        }
        let layout = self.module.info.layout();
        let off = layout.global_off(index) as usize;
        let mut slot = [0u8; 16];
        value.write_slot(&mut slot);
        // SAFETY: idem.
        unsafe {
            std::ptr::copy_nonoverlapping(slot.as_ptr(), self.ctx_ptr().add(off), 16);
        }
    }

    /// Aloca objeto GC nesta instância (const-expr: sem coleta,
    /// instanciação segura valores ainda sem raiz enumerável —
    /// guarda de init adia coletor de outra thread).
    fn gc_alloc(&mut self, type_id: u64, bytes: usize) -> Option<i64> {
        self.gc.lock_heap().alloc(type_id, bytes)
    }

    /// Timeout de espera GC respeitando o deadline da chamada
    /// (teto `cap`): estacionar/coletar conta no deadline.
    fn gc_wait_timeout(&self, cap: Duration) -> Duration {
        let deadline_ns = self.control.deadline_mono_ns.load(Ordering::SeqCst);
        if deadline_ns == 0 {
            return cap;
        }
        mono_ns_to_instant(deadline_ns)
            .saturating_duration_since(Instant::now())
            .min(cap)
    }

    /// Coleta stop-the-world (Fase 2a): guarda de publicação JS,
    /// espera init alheio drenar, estaciona pares do mesmo heap,
    /// enumera raízes (próprias + frames publicados dos pares +
    /// globais/tabelas/segmentos + JS-held + exceções) e coleta.
    /// `false` = adiada (par não estacionou/init/publicação no
    /// teto) — chamador aloca sem coletar ou trapa OOM limpo,
    /// nunca coleta com mutador concorrente solto.
    fn gc_collect_now(&mut self, caller: (usize, usize)) -> bool {
        let me = thread_uid();
        let Some(_publish) = wasm_gc::begin_collection(Duration::from_secs(2)) else {
            return false;
        };
        if !wasm_gc::wait_no_init(Duration::from_secs(2)) {
            return false;
        }
        let heap = Arc::clone(&self.gc);
        let peers = move || gc_peers_executing(&heap, me);
        let Some(peer_frames) =
            self.gc
                .begin_stop_the_world(me, self.gc_wait_timeout(Duration::from_secs(2)), &peers)
        else {
            return false;
        };
        let (slots, _guards) = gather_gc_root_slots(caller, &peer_frames, &self.gc);
        let mut roots: Vec<i64> = slots
            .iter()
            // SAFETY: slot de raiz enumerado (locks de
            // tabela/global segurados em `_guards`).
            .map(|slot| unsafe { *(*slot as *const i64) })
            .collect();
        roots.extend(wasm_gc::js_held_roots());
        roots.extend(exn_payload_roots());
        self.gc.lock_heap().collect(&roots);
        self.gc.end_stop_the_world(me);
        true
    }

    /// Compactação stop-the-world (Fase 2b), idem coleta mas
    /// reescrevendo slots e pinando JS-held/exceção.
    fn gc_compact_now(&mut self, caller: (usize, usize)) -> bool {
        let me = thread_uid();
        let Some(_publish) = wasm_gc::begin_collection(Duration::from_secs(2)) else {
            return false;
        };
        if !wasm_gc::wait_no_init(Duration::from_secs(2)) {
            return false;
        }
        let heap = Arc::clone(&self.gc);
        let peers = move || gc_peers_executing(&heap, me);
        let Some(peer_frames) =
            self.gc
                .begin_stop_the_world(me, self.gc_wait_timeout(Duration::from_secs(2)), &peers)
        else {
            return false;
        };
        let (slots, _guards) = gather_gc_root_slots(caller, &peer_frames, &self.gc);
        let mut pinned = wasm_gc::js_held_roots();
        pinned.extend(exn_payload_roots());
        let compacted = self.gc.lock_heap().compact(&slots, &pinned);
        self.gc.end_stop_the_world(me);
        compacted
    }

    /// Aloca com coleta por pressão (libcall de alocação em
    /// execução JIT): estaciona se outro coletor pediu parada,
    /// coleta antes de crescer e compacta sob fragmentação; só
    /// devolve `None` (trap OOM limpo) se após coletar+compactar
    /// não houver espaço — vivo acima do cap, pinado fragmentado
    /// ou coleta adiada por par não cooperante no teto.
    /// `caller` ancora o walk de raízes.
    fn gc_alloc_collect(
        &mut self,
        type_id: u64,
        bytes: usize,
        caller: (usize, usize),
    ) -> Option<i64> {
        let me = thread_uid();
        if !self.gc.park_if_collecting(
            me,
            current_gc_frames(caller),
            self.gc_wait_timeout(Duration::from_secs(10)),
        ) {
            return None;
        }
        let mut collected = false;
        let mut compacted = false;
        loop {
            {
                let mut heap = self.gc.lock_heap();
                if !heap.needs_collect(bytes) || collected {
                    if let Some(object) = heap.alloc(type_id, bytes) {
                        return Some(object);
                    }
                    if !heap.collect_enabled() {
                        return None;
                    }
                }
            }
            if !collected {
                collected = true;
                if self.gc_collect_now(caller) {
                    continue;
                }
                // Coleta adiada: tenta alocar sem coletar; sem
                // espaço é OOM limpo declarado.
                return self.gc.lock_heap().alloc(type_id, bytes);
            }
            if !compacted {
                compacted = true;
                if self.gc_compact_now(caller) {
                    continue;
                }
                return self.gc.lock_heap().alloc(type_id, bytes);
            }
            return self.gc.lock_heap().alloc(type_id, bytes);
        }
    }

    fn eval_const(&mut self, expr: &cranelift_wasm::ConstExpr) -> Option<JitVal> {
        use cranelift_wasm::ConstOp;
        let mut stack: Vec<JitVal> = Vec::new();
        for op in expr.ops() {
            match *op {
                ConstOp::I32Const(value) => stack.push(JitVal::I32(value)),
                ConstOp::I64Const(value) => stack.push(JitVal::I64(value)),
                ConstOp::F32Const(bits) => stack.push(JitVal::F32(f32::from_bits(bits))),
                ConstOp::F64Const(bits) => stack.push(JitVal::F64(f64::from_bits(bits))),
                ConstOp::V128Const(value) => stack.push(JitVal::V128(value)),
                ConstOp::RefNull => stack.push(JitVal::Ref(0)),
                ConstOp::RefFunc(func) => stack.push(JitVal::Ref(i64::from(func.as_u32()) + 1)),
                ConstOp::RefI31 => {
                    let value = match stack.pop()? {
                        JitVal::I32(v) => v,
                        _ => return None,
                    };
                    stack.push(JitVal::Ref(wasm_gc::i31_encode(value)));
                }
                ConstOp::GlobalGet(index) => {
                    stack.push(self.global_value(index.as_u32() as usize)?);
                }
                ConstOp::StructNew(type_index) | ConstOp::StructNewDefault(type_index) => {
                    let id = *self.module.info.type_canonical.get(type_index as usize)?;
                    let def = wasm_gc::stored_def(id)?;
                    let StoredKind::Struct { fields } = &def.kind else {
                        return None;
                    };
                    let (offsets, total) = wasm_gc::struct_layout(fields);
                    let fields = fields.clone();
                    let mut values = Vec::new();
                    if matches!(op, ConstOp::StructNew(_)) {
                        for _ in 0..fields.len() {
                            values.push(stack.pop()?);
                        }
                        values.reverse();
                    }
                    let object = self.gc_alloc(id, total)?;
                    for (index, (field, offset)) in fields.iter().zip(offsets.iter()).enumerate() {
                        if let Some(value) = values.get(index) {
                            let mut slot = [0u8; 16];
                            value.write_slot(&mut slot);
                            wasm_gc::write_field(object, *offset, *field, &slot);
                        }
                    }
                    stack.push(JitVal::Ref(object));
                }
                ConstOp::ArrayNew(type_index)
                | ConstOp::ArrayNewDefault(type_index)
                | ConstOp::ArrayNewFixed(type_index, _) => {
                    let id = *self.module.info.type_canonical.get(type_index as usize)?;
                    let def = wasm_gc::stored_def(id)?;
                    let StoredKind::Array { field } = &def.kind else {
                        return None;
                    };
                    let field = *field;
                    let (first, stride) = wasm_gc::array_layout(field);
                    let (len, values) = match op {
                        ConstOp::ArrayNew(_) => {
                            let len = match stack.pop()? {
                                JitVal::I32(v) => v as u32,
                                _ => return None,
                            };
                            let init = stack.pop()?;
                            (len, vec![init; len as usize])
                        }
                        ConstOp::ArrayNewDefault(_) => {
                            let len = match stack.pop()? {
                                JitVal::I32(v) => v as u32,
                                _ => return None,
                            };
                            (len, Vec::new())
                        }
                        ConstOp::ArrayNewFixed(_, count) => {
                            let mut values = Vec::new();
                            for _ in 0..*count {
                                values.push(stack.pop()?);
                            }
                            values.reverse();
                            (*count, values)
                        }
                        _ => unreachable!(),
                    };
                    if len > MAX_GC_ARRAY_LEN {
                        return None;
                    }
                    let total = first.checked_add((len as usize).checked_mul(stride)?)?;
                    let array = self.gc_alloc(id, total)?;
                    // SAFETY: header de array recém-alocado.
                    unsafe {
                        std::ptr::write(
                            (array as *mut u8).add(wasm_gc::ARRAY_LEN_OFFSET) as *mut u32,
                            len,
                        );
                    }
                    for (index, value) in values.iter().enumerate() {
                        let mut slot = [0u8; 16];
                        value.write_slot(&mut slot);
                        wasm_gc::write_field(array, first + index * stride, field, &slot);
                    }
                    stack.push(JitVal::Ref(array));
                }
                ConstOp::I32Add | ConstOp::I32Sub | ConstOp::I32Mul => {
                    let b = match stack.pop()? {
                        JitVal::I32(v) => v,
                        _ => return None,
                    };
                    let a = match stack.pop()? {
                        JitVal::I32(v) => v,
                        _ => return None,
                    };
                    stack.push(JitVal::I32(match op {
                        ConstOp::I32Add => a.wrapping_add(b),
                        ConstOp::I32Sub => a.wrapping_sub(b),
                        _ => a.wrapping_mul(b),
                    }));
                }
                ConstOp::I64Add | ConstOp::I64Sub | ConstOp::I64Mul => {
                    let b = match stack.pop()? {
                        JitVal::I64(v) => v,
                        _ => return None,
                    };
                    let a = match stack.pop()? {
                        JitVal::I64(v) => v,
                        _ => return None,
                    };
                    stack.push(JitVal::I64(match op {
                        ConstOp::I64Add => a.wrapping_add(b),
                        ConstOp::I64Sub => a.wrapping_sub(b),
                        _ => a.wrapping_mul(b),
                    }));
                }
            }
        }
        if stack.len() == 1 {
            stack.pop()
        } else {
            None
        }
    }

    /// Raízes GC fora da stack desta instância (globais/tabelas/
    /// segmentos; prova em teste — a coleta usa
    /// `gather_gc_root_slots`).
    fn gc_roots(&mut self) -> Vec<i64> {
        let (slots, _guards) = gather_gc_root_slots((0, 0), &[], &self.gc);
        slots
            .iter()
            // SAFETY: slot enumerado com locks segurados.
            .map(|slot| unsafe { *(*slot as *const i64) })
            .filter(|value| *value != 0)
            .collect()
    }
}

/// Registro de instâncias vivas por ctx p/ caixa funcref
/// estrangeira (elemento de tabela de outra instância lido aqui).
/// Weak: não segura instância; quem segura é a caixa criada.
fn live_instances(
) -> &'static std::sync::Mutex<std::collections::HashMap<usize, std::sync::Weak<InstanceState>>> {
    static REGISTRY: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, std::sync::Weak<InstanceState>>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn foreign_funcref_box(element: TableElem) -> i64 {
    let weak = live_instances()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&element.ctx)
        .cloned();
    let Some(keepalive) = weak.and_then(|weak| weak.upgrade()) else {
        return 0;
    };
    // Internada no dono se ele ainda vive.
    let owner = keepalive.clone();
    let owner_ptr = Arc::as_ptr(&owner) as *mut InstanceState;
    // SAFETY: dono vivo (Arc acima); execução single-thread por
    // instância é o desenho do backend.
    unsafe { &mut *owner_ptr }.funcref_box(element.func)
}

// ---------------------------------------------------------------------------
// Coletor: enumeração de raízes e walk de frames JIT
// (Fase 3 + Fase 2a stop-the-world cooperativo + Fase 2b slots)
// ---------------------------------------------------------------------------
//
// Raízes completas no modelo declarado:
// 1. Stack: walk de frames JIT pelo frame pointer preservado
//    (`preserve_frame_pointers`), return address -> stack map
//    real do Cranelift (span FP-SP + offsets SP-relativos).
//    Segmentos separados por host import são religados pelo
//    registro thread-local; pares do mesmo heap estacionados/
//    bloqueados publicam frames e o coletor enumera os slots
//    deles também (stop-the-world cooperativo).
// 2. Globais/tabelas/segmentos de elementos de instâncias do
//    mesmo heap (paradas/ociosas) e de instâncias de outro heap
//    ociosas ou da thread corrente (objeto pode ter escapado
//    p/ global/tabela de outra instância; instância de outro
//    heap executando concorrentemente é pulada — limite
//    declarado). Locks de tabela/global compartilhados são
//    segurados durante coleta/compactação (ordem por endereço,
//    sem deadlock entre coletores de heaps distintos).
// 3. JS-held opacos (refcount + finalizer, Fase 2c) — pinados
//    na compactação.
// 4. Payloads de caixas de exceção vivas + pendente (exnref não
//    tem stack map; payload é raiz conservadora) — pinados.
// Caixas extern internadas NÃO são raízes (podadas no sweep).
// Argumentos em trânsito em libcall de alocação estão no frame
// JIT chamador; array.new_elem relê o segmento após alocar
// (compactação pode ter movido os itens).

thread_local! {
    /// FPs dos stubs de import JIT suspensos em host import nesta
    /// thread (do mais externo ao mais interno).
    static HOST_IMPORT_FRAMES: std::cell::RefCell<Vec<(usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Frames GC da thread corrente p/ publicar ao estacionar:
/// frame chamador + segmentos suspensos em host import.
fn current_gc_frames(caller: (usize, usize)) -> Vec<(usize, usize)> {
    let mut frames = Vec::new();
    if caller.0 != 0 {
        frames.push(caller);
    }
    HOST_IMPORT_FRAMES.with(|host| frames.extend(host.borrow().iter().copied()));
    frames
}

/// Threads executando instância do mesmo heap (pares do
/// stop-the-world), sem a thread corrente.
fn gc_peers_executing(heap: &Arc<SharedGcHeap>, me: u64) -> Vec<u64> {
    let mut peers: Vec<u64> = live_instances()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter_map(|weak| weak.upgrade())
        .filter(|instance| Arc::ptr_eq(&instance.gc, heap))
        .map(|instance| instance.executing_thread.load(Ordering::SeqCst))
        .filter(|thread| *thread != 0 && *thread != me)
        .collect();
    peers.sort_unstable();
    peers.dedup();
    peers
}

/// Walk de um segmento de frames JIT coletando endereços dos
/// slots de raiz. `frame` = (FP do frame que chamou a
/// libcall/host, return address do safepoint *naquele* frame):
/// o stack map é chaveado pelo return address na função dona do
/// frame — parear mapa com frame errado coletaria raiz viva.
/// `own_thread` ancora a sanidade de FP na stack corrente; frame
/// de par estacionado usa o próprio FP como âncora (cadeia
/// monotônica continua conferida).
fn stack_segment_root_slots(
    frame: (usize, usize),
    ranges: &[Arc<CodeRange>],
    own_thread: bool,
    slots: &mut Vec<usize>,
) {
    let (mut fp, mut return_addr) = frame;
    let anchor = if own_thread {
        &fp as *const usize as usize
    } else {
        fp
    };
    for _ in 0..1_000_000 {
        let Some(range) = ranges
            .iter()
            .find(|range| return_addr >= range.start && return_addr < range.end)
        else {
            return;
        };
        if fp == 0
            || fp % 8 != 0
            || fp < anchor.saturating_sub(1024 * 1024)
            || fp > anchor.saturating_add(512 * 1024 * 1024)
        {
            return;
        }
        let offset = return_addr - range.start;
        if let Ok(index) = range
            .stack_maps
            .binary_search_by_key(&offset, |(map_offset, _, _)| *map_offset)
        {
            let (_, span, map_roots) = &range.stack_maps[index];
            let sp = fp.wrapping_sub(*span as usize);
            for root_offset in map_roots {
                let addr = sp.wrapping_add(*root_offset as usize);
                // Slot dentro do frame (margem p/ incoming args).
                if addr >= sp && addr < fp + 64 * 1024 {
                    slots.push(addr);
                }
            }
        }
        // Sem mapa neste return address = nenhuma raiz GC viva
        // neste safepoint (mapas vazios não são serializados).
        // SAFETY: fp é frame pointer de frame JIT vivo (próprio
        // ou de par estacionado/bloqueado publicado): [fp]=FP
        // anterior, [fp+8]=return address, x86_64/aarch64 iguais.
        let (prev_fp, prev_return) =
            unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        if prev_fp <= fp || prev_fp - fp > 64 * 1024 * 1024 {
            return;
        }
        fp = prev_fp;
        return_addr = prev_return;
    }
}

/// Todos os slots de raiz p/ coletar/compactar `heap`, com os
/// locks de tabela/global compartilhados segurados (devolver
/// junto; soltar só depois da coleta). `caller` ancora a stack
/// da thread coletora; `peer_frames` são frames publicados dos
/// pares estacionados/bloqueados.
fn gather_gc_root_slots(
    caller: (usize, usize),
    peer_frames: &[(usize, usize)],
    heap: &Arc<SharedGcHeap>,
) -> (Vec<usize>, Vec<Box<dyn std::any::Any>>) {
    let mut slots = Vec::new();
    let snapshot = CODE_SNAPSHOT.load(Ordering::SeqCst);
    if !snapshot.is_null() {
        // SAFETY: snapshot publicado imutável, nunca liberado.
        let ranges = unsafe { &*snapshot };
        if caller.0 != 0 {
            stack_segment_root_slots(caller, ranges, true, &mut slots);
        }
        let host_frames = HOST_IMPORT_FRAMES.with(|frames| frames.borrow().clone());
        for frame in host_frames.iter().rev() {
            stack_segment_root_slots(*frame, ranges, true, &mut slots);
        }
        for frame in peer_frames {
            stack_segment_root_slots(*frame, ranges, false, &mut slots);
        }
    }
    let mine = thread_uid();
    let instances: Vec<Arc<InstanceState>> = live_instances()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter_map(|weak| weak.upgrade())
        .filter(|instance| {
            let executing = instance.executing_thread.load(Ordering::SeqCst);
            Arc::ptr_eq(&instance.gc, heap) || executing == 0 || executing == mine
        })
        .collect();
    // Handles compartilhados elegíveis, dedup + ordem por
    // endereço p/ travar sem deadlock entre coletores.
    let mut table_handles: Vec<SharedTableHandle> = Vec::new();
    let mut global_handles: Vec<SharedGlobalHandle> = Vec::new();
    for instance in &instances {
        for (index, table) in instance.module.info.tables.iter().enumerate() {
            if table.elem.is_gc_ref() {
                if let Some(handle) = instance.tables.get(index) {
                    table_handles.push(Arc::clone(handle));
                }
            }
        }
        for (index, global) in instance.module.info.globals.iter().enumerate() {
            if global.ty.is_gc_ref() {
                if let Some(Some(handle)) = instance.shared_globals.get(index) {
                    global_handles.push(Arc::clone(handle));
                }
            }
        }
    }
    table_handles.sort_by_key(|handle| Arc::as_ptr(handle) as usize);
    table_handles.dedup_by(|a, b| Arc::ptr_eq(a, b));
    global_handles.sort_by_key(|handle| Arc::as_ptr(handle) as usize);
    global_handles.dedup_by(|a, b| Arc::ptr_eq(a, b));
    // Guard segura o handle dono junto: lifetime do MutexGuard
    // é estendido p/ 'static com o Arc vivo no mesmo box (guard
    // cai antes do handle pela ordem dos campos).
    struct Locked<T: 'static> {
        _guard: std::sync::MutexGuard<'static, T>,
        _handle: Arc<Mutex<T>>,
    }
    let mut guards: Vec<Box<dyn std::any::Any>> = Vec::new();
    for handle in table_handles {
        let table = handle.lock().unwrap_or_else(|e| e.into_inner());
        for element in &table.elems {
            if element.code != 0 {
                slots.push(&element.code as *const usize as usize);
            }
        }
        // SAFETY: handle movido p/ o mesmo box e declarado
        // depois do guard (cai depois dele); Arc vivo enquanto
        // o guard existir.
        guards.push(Box::new(Locked {
            _guard: unsafe {
                std::mem::transmute::<
                    std::sync::MutexGuard<'_, SharedTable>,
                    std::sync::MutexGuard<'static, SharedTable>,
                >(table)
            },
            _handle: handle,
        }));
    }
    for handle in global_handles {
        let global = handle.lock().unwrap_or_else(|e| e.into_inner());
        slots.push(global.slot.as_ptr() as usize);
        guards.push(Box::new(Locked {
            _guard: unsafe {
                std::mem::transmute::<
                    std::sync::MutexGuard<'_, SharedGlobal>,
                    std::sync::MutexGuard<'static, SharedGlobal>,
                >(global)
            },
            _handle: handle,
        }));
    }
    // Globais definidos (slot no vmctx) e segmentos de elementos.
    for instance in &instances {
        let layout = instance.module.info.layout();
        for (index, global) in instance.module.info.globals.iter().enumerate() {
            if !global.ty.is_gc_ref() {
                continue;
            }
            if matches!(instance.shared_globals.get(index), Some(Some(_))) {
                continue;
            }
            let off = layout.global_off(index) as usize;
            // SAFETY: slot do global dentro do vmctx (instância
            // parada/ociosa/da thread corrente).
            let addr = unsafe { instance.ctx_words.as_ptr().cast::<u8>().add(off) } as usize;
            slots.push(addr);
        }
        for segment in instance.elem_segments.iter().flatten() {
            for value in segment.iter() {
                if *value != 0 {
                    slots.push(value as *const i64 as usize);
                }
            }
        }
    }
    (slots, guards)
}

pub(crate) struct JitInstance {
    state: Arc<InstanceState>,
}

/// Memória importada fornecida à instanciação JIT: shared é o
/// handle aliado; regular é snapshot do shadow JS (a integração
/// sincroniza shadow<->JIT nas fronteiras, como memória
/// exportada — ex. `intrinsics.memory` do Kotlin/Wasm).
pub(crate) enum ImportedMemory {
    Shared(Arc<SharedMemory>),
    Regular {
        pages: u64,
        maximum: Option<u64>,
        memory64: bool,
        data: Vec<u8>,
    },
}

impl JitInstance {
    fn state_mut(&mut self) -> &mut InstanceState {
        // SAFETY: execução single-thread por instância é o desenho
        // do backend; Arc existe p/ funcref estrangeira segurar a
        // instância dona viva.
        unsafe { &mut *(Arc::as_ptr(&self.state) as *mut InstanceState) }
    }
}

impl JitInstance {
    /// `imported_memories`: handles shared alinhados aos imports
    /// de memória do módulo (ordem de `ImportInfo::Memory` /
    /// prefixo de `info.memories`), fornecidos pela integração.
    /// Módulo sem import de memória passa `&[]`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn instantiate(
        module: Arc<JitModule>,
        limits: JitLimits,
        host_ptr: *mut std::ffi::c_void,
        host_fn: Option<HostImportFn>,
        imported_tag_identities: &[u64],
        imported_memories: &[ImportedMemory],
        imported_tables: &[SharedTableHandle],
        imported_globals: &[SharedGlobalHandle],
    ) -> Result<Self, InstantiateError> {
        let info = &module.info;
        let layout = info.layout();
        let cap_pages = (limits.max_memory_bytes as u64) / PAGE_BYTES;
        if imported_memories.len() != info.num_imported_memories {
            return Err(InstantiateError::Fallback(JitError(
                "handles de memórias importadas divergem".to_string(),
            )));
        }
        let mut imported = imported_memories.iter();
        let mut memories = Vec::with_capacity(info.memories.len());
        for memory in &info.memories {
            if memory.imported {
                let imported_memory = imported.next().ok_or_else(|| {
                    InstantiateError::Fallback(JitError(
                        "handle de memória importada ausente".to_string(),
                    ))
                })?;
                let handle = match imported_memory {
                    ImportedMemory::Shared(handle) => {
                        if !memory.shared {
                            return Err(InstantiateError::Link(
                                "memória shared não casa com declaração não-shared".to_string(),
                            ));
                        }
                        handle
                    }
                    ImportedMemory::Regular {
                        pages,
                        maximum,
                        memory64,
                        data,
                    } => {
                        if memory.shared {
                            return Err(InstantiateError::Link(
                                "memória declarada shared exige memória shared".to_string(),
                            ));
                        }
                        if *memory64 != memory.memory64
                            || *pages < memory.minimum
                            || memory
                                .maximum
                                .is_some_and(|max| maximum.is_none_or(|m| m > max))
                        {
                            return Err(InstantiateError::Link(
                                "memória importada incompatível (minimum/maximum/memory64)"
                                    .to_string(),
                            ));
                        }
                        // Reserva/commit como memória definida, com
                        // páginas atuais e maximum do objeto JS.
                        let reserve_pages = maximum.unwrap_or(cap_pages).min(cap_pages).max(*pages);
                        let reserve_bytes =
                            reserve_pages.checked_mul(PAGE_BYTES).ok_or_else(|| {
                                InstantiateError::Fallback(JitError("reserva".to_string()))
                            })?;
                        let reserve_len = (reserve_bytes as usize).saturating_add(page_size());
                        // SAFETY: reserva PROT_NONE + guard page.
                        let base = unsafe {
                            libc::mmap(
                                std::ptr::null_mut(),
                                reserve_len,
                                libc::PROT_NONE,
                                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                                -1,
                                0,
                            )
                        };
                        if base == libc::MAP_FAILED {
                            return Err(InstantiateError::Fallback(JitError(
                                "mmap da memória importada falhou".to_string(),
                            )));
                        }
                        let base = base as *mut u8;
                        let initial_bytes = (*pages * PAGE_BYTES) as usize;
                        if initial_bytes > 0 {
                            // SAFETY: commit dentro da reserva.
                            let committed = unsafe {
                                libc::mprotect(
                                    base as *mut libc::c_void,
                                    initial_bytes,
                                    libc::PROT_READ | libc::PROT_WRITE,
                                )
                            };
                            if committed != 0 {
                                unsafe { libc::munmap(base as *mut libc::c_void, reserve_len) };
                                return Err(InstantiateError::Fallback(JitError(
                                    "mprotect da memória importada falhou".to_string(),
                                )));
                            }
                            let copy_len = data.len().min(initial_bytes);
                            // SAFETY: faixa commitada acima.
                            unsafe {
                                std::ptr::copy_nonoverlapping(data.as_ptr(), base, copy_len);
                            }
                        }
                        memories.push(MemoryState::Regular {
                            base,
                            reserve_len,
                            len_bytes: initial_bytes,
                            maximum_pages: *maximum,
                            memory64: *memory64,
                        });
                        continue;
                    }
                };
                // Matching do import (spec): memory64 igual,
                // páginas atuais >= minimum declarado, maximum do
                // handle <= maximum declarado (handle sempre tem
                // maximum; declarado shared também, checado na
                // declaração). Divergência é LinkError, não
                // fallback: o JS forneceu memória incompatível.
                if handle.memory64() != memory.memory64 {
                    return Err(InstantiateError::Link(
                        "memória importada: memory64 incompatível".to_string(),
                    ));
                }
                if handle.pages() < memory.minimum {
                    return Err(InstantiateError::Link(
                        "memória importada: páginas atuais abaixo do minimum".to_string(),
                    ));
                }
                if let Some(maximum) = memory.maximum {
                    if handle.maximum_pages() > maximum {
                        return Err(InstantiateError::Link(
                            "memória importada: maximum acima do declarado".to_string(),
                        ));
                    }
                }
                memories.push(MemoryState::Shared(Arc::clone(handle)));
                continue;
            }
            if memory.shared {
                // Definida shared: SharedMemory nova (maximum
                // obrigatório e <= cap, já checados na declaração;
                // `new` revalida e qualquer falha é fallback).
                let maximum = memory.maximum.ok_or_else(|| {
                    InstantiateError::Fallback(JitError("memória shared sem maximum".to_string()))
                })?;
                let shared = SharedMemory::new(
                    memory.minimum,
                    maximum,
                    memory.memory64,
                    limits.max_memory_bytes,
                )
                .map_err(|error| InstantiateError::Fallback(JitError(error)))?;
                memories.push(MemoryState::Shared(shared));
                continue;
            }
            let reserve_pages = memory
                .maximum
                .unwrap_or(cap_pages)
                .min(cap_pages)
                .max(memory.minimum);
            let reserve_bytes = reserve_pages
                .checked_mul(PAGE_BYTES)
                .ok_or_else(|| InstantiateError::Fallback(JitError("reserva".to_string())))?;
            let reserve_len = (reserve_bytes as usize).saturating_add(page_size());
            // SAFETY: reserva PROT_NONE + guard page; commit abaixo.
            let base = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    reserve_len,
                    libc::PROT_NONE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if base == libc::MAP_FAILED {
                return Err(InstantiateError::Fallback(JitError(
                    "mmap da memória linear falhou".to_string(),
                )));
            }
            let base = base as *mut u8;
            let initial_bytes = (memory.minimum * PAGE_BYTES) as usize;
            if initial_bytes > 0 {
                // SAFETY: commit dentro da reserva.
                let committed = unsafe {
                    libc::mprotect(
                        base as *mut libc::c_void,
                        initial_bytes,
                        libc::PROT_READ | libc::PROT_WRITE,
                    )
                };
                if committed != 0 {
                    unsafe { libc::munmap(base as *mut libc::c_void, reserve_len) };
                    return Err(InstantiateError::Fallback(JitError(
                        "mprotect da memória linear falhou".to_string(),
                    )));
                }
            }
            memories.push(MemoryState::Regular {
                base,
                reserve_len,
                len_bytes: initial_bytes,
                maximum_pages: memory.maximum,
                memory64: memory.memory64,
            });
        }
        let imported_table_count = info.tables.iter().filter(|t| t.imported).count();
        if imported_tables.len() != imported_table_count {
            return Err(InstantiateError::Fallback(JitError(
                "handles de tabelas importadas divergem".to_string(),
            )));
        }
        let mut imported_table_iter = imported_tables.iter();
        let mut tables = Vec::with_capacity(info.tables.len());
        for table in &info.tables {
            if table.imported {
                let handle = imported_table_iter.next().ok_or_else(|| {
                    InstantiateError::Fallback(JitError(
                        "handle de tabela importada ausente".to_string(),
                    ))
                })?;
                {
                    let shared = handle.lock().unwrap_or_else(|e| e.into_inner());
                    if shared.elems.len() < table.minimum as usize {
                        return Err(InstantiateError::Link(
                            "tabela importada abaixo do minimum".to_string(),
                        ));
                    }
                    if let Some(maximum) = table.maximum {
                        if shared.maximum.is_none_or(|m| m > maximum) {
                            return Err(InstantiateError::Link(
                                "tabela importada: maximum incompatível".to_string(),
                            ));
                        }
                    }
                }
                tables.push(Arc::clone(handle));
            } else {
                let elem = info.canon_val(table.elem).unwrap_or(StoredVal::Ref {
                    nullable: true,
                    heap: CanonHeap::Abstract(AbstractHeap::Func),
                });
                tables.push(Arc::new(std::sync::Mutex::new(SharedTable::new(
                    elem,
                    table.minimum,
                    table.maximum,
                ))));
            }
        }
        let imported_global_count = info.globals.iter().filter(|g| g.imported).count();
        if imported_globals.len() != imported_global_count {
            return Err(InstantiateError::Fallback(JitError(
                "handles de globais importados divergem".to_string(),
            )));
        }
        let mut imported_global_iter = imported_globals.iter();
        let mut shared_globals: Vec<Option<SharedGlobalHandle>> =
            Vec::with_capacity(info.globals.len());
        for (index, global) in info.globals.iter().enumerate() {
            if global.imported {
                let handle = imported_global_iter.next().ok_or_else(|| {
                    InstantiateError::Fallback(JitError(
                        "handle de global importado ausente".to_string(),
                    ))
                })?;
                shared_globals.push(Some(Arc::clone(handle)));
            } else if matches!(global.ty, JitType::Ref(_))
                && info
                    .exports
                    .iter()
                    .any(|(_, kind, idx)| *kind == ExportKind::Global && *idx == index as u32)
            {
                let ty = info.canon_val(global.ty).unwrap_or(StoredVal::Ref {
                    nullable: true,
                    heap: CanonHeap::Abstract(AbstractHeap::Any),
                });
                shared_globals.push(Some(Arc::new(std::sync::Mutex::new(SharedGlobal::new(
                    ty,
                    global.mutable,
                )))));
            } else {
                shared_globals.push(None);
            }
        }
        if imported_tag_identities.len() != info.num_imported_tags {
            return Err(InstantiateError::Link(
                "identidades de tags importadas divergem".to_string(),
            ));
        }
        let mut imported_tags = imported_tag_identities.iter();
        let tag_identities: Vec<u64> = info
            .tags
            .iter()
            .map(|tag| {
                if tag.imported {
                    imported_tags.next().copied().unwrap_or(0)
                } else {
                    fresh_tag_identity()
                }
            })
            .collect();
        let gc_cap = limits.gc_heap_bytes;
        let state_arc = Arc::new_cyclic(|weak| InstanceState {
            data_segments: info.data_segments.clone(),
            elem_segments: vec![None; info.elem_segments.len()],
            module: Arc::clone(&module),
            ctx_words: vec![0; layout.total.div_ceil(8)],
            memories,
            tables,
            tag_identities,
            shared_globals,
            gc: SharedGcHeap::new(gc_cap),
            funcref_boxes: std::sync::Mutex::new(std::collections::HashMap::new()),
            self_weak: weak.clone(),
            limits: limits.clone(),
            executing_thread: AtomicU64::new(0),
            control: InstanceControl::new(),
        });
        // SAFETY: single-thread por instância (desenho do backend).
        let state = unsafe { &mut *(Arc::as_ptr(&state_arc) as *mut InstanceState) };
        // Header do vmctx.
        let state_ptr = Arc::as_ptr(&state_arc) as *mut InstanceState;
        state.write_ctx_u64(hdr::HOST_PTR, host_ptr as u64);
        state.write_ctx_u64(
            hdr::HOST_FN,
            host_fn.map(|func| func as usize as u64).unwrap_or(0),
        );
        state.write_ctx_u64(hdr::INSTANCE_PTR, state_ptr as u64);
        state.write_ctx_u64(hdr::DEPTH, 0);
        state.write_ctx_u64(hdr::DEPTH_LIMIT, limits.max_recursion_depth as u64);
        state.write_ctx_u64(hdr::FUEL, LOOP_FUEL_CHUNK as u64);
        for (index, address) in libcall_table().iter().enumerate() {
            state.write_ctx_u64(hdr::LIBCALLS + (index * 8) as i32, *address as u64);
        }
        for index in 0..state.memories.len() {
            state.sync_memory_slot(index);
        }
        for index in 0..state.tables.len() {
            state.sync_table_slot(index);
        }
        for (index, identity) in state.tag_identities.clone().iter().enumerate() {
            state.write_ctx_u64(layout.tag_off(index), *identity);
        }
        state.write_ctx_u64(hdr::EXN_STATE, exn_state_ptr());
        live_instances()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(state.ctx_ptr() as usize, Arc::downgrade(&state_arc));
        // Const-exprs seguram valores em Vec do host sem raiz
        // enumerável: guarda adia coletor de outra thread.
        let _init_guard = wasm_gc::begin_init();
        // Globais definidos em ordem (init pode ler anterior /
        // importado; GC const-expr aloca na arena da instância).
        let global_inits: Vec<(usize, cranelift_wasm::ConstExpr)> = module
            .info
            .globals
            .iter()
            .enumerate()
            .filter_map(|(index, global)| global.init.clone().map(|init| (index, init)))
            .collect();
        for (index, init) in global_inits {
            let value = state.eval_const(&init).ok_or_else(|| {
                InstantiateError::Fallback(JitError("init de global não avaliável".to_string()))
            })?;
            state.set_global_value(index, value);
        }
        // Init de tabela não-nullable.
        let table_inits: Vec<(usize, cranelift_wasm::ConstExpr)> = module
            .info
            .tables
            .iter()
            .enumerate()
            .filter_map(|(index, table)| table.init.clone().map(|init| (index, init)))
            .collect();
        for (index, init) in table_inits {
            let value = state.eval_const(&init).ok_or_else(|| {
                InstantiateError::Fallback(JitError("init de tabela não avaliável".to_string()))
            })?;
            let elem_ty = module.info.tables[index].elem;
            let encoding = match value {
                JitVal::Ref(encoding) => encoding,
                _ => {
                    return Err(InstantiateError::Fallback(JitError(
                        "init de tabela não é referência".to_string(),
                    )))
                }
            };
            let element = state.decode_element(elem_ty, encoding).ok_or_else(|| {
                InstantiateError::Fallback(JitError("init de tabela inválido".to_string()))
            })?;
            if let Some(handle) = state.tables.get(index) {
                let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
                for slot in table.elems.iter_mut() {
                    *slot = element;
                }
            }
            state.sync_table_slot(index);
        }
        // Segmentos passivos de elementos: avalia const-exprs.
        let passive_elems = module.info.elem_segments.clone();
        for (index, segment) in passive_elems.iter().enumerate() {
            if let Some((_, items)) = segment {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    let value = state.eval_const(item).ok_or_else(|| {
                        InstantiateError::Fallback(JitError(
                            "item de segmento de elementos não avaliável".to_string(),
                        ))
                    })?;
                    values.push(match value {
                        JitVal::Ref(encoding) => encoding,
                        _ => {
                            return Err(InstantiateError::Fallback(JitError(
                                "item de elemento não é referência".to_string(),
                            )))
                        }
                    });
                }
                state.elem_segments[index] = Some(values);
            }
        }
        // Segmentos ativos de elementos.
        let elem_active = module.info.elem_active.clone();
        for (table_index, offset_expr, items) in elem_active {
            let start = match state.eval_const(&offset_expr) {
                Some(JitVal::I32(value)) => u64::from(value as u32),
                Some(JitVal::I64(value)) => value as u64,
                _ => {
                    return Err(InstantiateError::Fallback(JitError(
                        "offset de segmento de elementos".to_string(),
                    )))
                }
            };
            let elem_ty = module
                .info
                .tables
                .get(table_index as usize)
                .map(|table| table.elem)
                .ok_or_else(|| InstantiateError::Link("tabela de segmento".to_string()))?;
            let mut elements = Vec::with_capacity(items.len());
            for item in &items {
                let value = state.eval_const(item).ok_or_else(|| {
                    InstantiateError::Fallback(JitError(
                        "item ativo de elementos não avaliável".to_string(),
                    ))
                })?;
                let encoding = match value {
                    JitVal::Ref(encoding) => encoding,
                    _ => {
                        return Err(InstantiateError::Fallback(JitError(
                            "item ativo não é referência".to_string(),
                        )))
                    }
                };
                elements.push(state.decode_element(elem_ty, encoding).ok_or_else(|| {
                    InstantiateError::Fallback(JitError("item ativo inválido".to_string()))
                })?);
            }
            let handle = state
                .tables
                .get(table_index as usize)
                .cloned()
                .ok_or_else(|| InstantiateError::Link("tabela de segmento".to_string()))?;
            {
                let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
                if start + elements.len() as u64 > table.elems.len() as u64 {
                    return Err(InstantiateError::Link(
                        "segmento de elementos fora da tabela".to_string(),
                    ));
                }
                table.elems[start as usize..start as usize + elements.len()]
                    .copy_from_slice(&elements);
            }
            state.sync_table_slot(table_index as usize);
        }
        // Segmentos ativos de dados.
        let data_active = module.info.data_active.clone();
        for (memory_index, offset_expr, data) in data_active {
            let start = match state.eval_const(&offset_expr) {
                Some(JitVal::I32(value)) => u64::from(value as u32),
                Some(JitVal::I64(value)) => value as u64,
                _ => {
                    return Err(InstantiateError::Fallback(JitError(
                        "offset de segmento de dados".to_string(),
                    )))
                }
            };
            let memory = state
                .memories
                .get(memory_index as usize)
                .ok_or_else(|| InstantiateError::Link("memória de segmento".to_string()))?;
            if start + data.len() as u64 > memory.len_bytes() as u64 {
                return Err(InstantiateError::Link(
                    "segmento de dados fora da memória".to_string(),
                ));
            }
            // SAFETY: faixa conferida dentro da memória commitada.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    memory.base_ptr().add(start as usize),
                    data.len(),
                );
            }
        }
        // Instanciação terminou: const-exprs já viraram raízes
        // enumeráveis (globais/tabelas/segmentos); coleta liga
        // antes do start.
        state.gc.lock_heap().set_collect_enabled(true);
        drop(_init_guard);
        let mut instance = JitInstance { state: state_arc };
        if let Some(start) = module.info.start {
            let deadline = Instant::now() + limits.call_deadline;
            instance
                .call(start as usize, &[], &mut [], deadline)
                .map_err(InstantiateError::Trap)?;
        }
        Ok(instance)
    }

    #[allow(dead_code)]
    pub(crate) fn module(&self) -> &Arc<JitModule> {
        &self.state.module
    }

    #[allow(dead_code)]
    pub(crate) fn set_host(
        &mut self,
        host_ptr: *mut std::ffi::c_void,
        host_fn: Option<HostImportFn>,
    ) {
        self.state_mut()
            .write_ctx_u64(hdr::HOST_PTR, host_ptr as u64);
        self.state_mut().write_ctx_u64(
            hdr::HOST_FN,
            host_fn.map(|func| func as usize as u64).unwrap_or(0),
        );
    }

    /// Chama função (import stub ou definida) com deadline absoluto.
    pub(crate) fn call(
        &mut self,
        func_index: usize,
        args: &[JitVal],
        results: &mut [JitVal],
        deadline: Instant,
    ) -> Result<(), JitTrap> {
        // Assinatura consultada uma vez; tipos de resultado em
        // array inline p/ o caminho comum (<=8).
        let (params_len, sig_results_len, result_types, result_types_heap) = {
            let sig = self
                .state
                .module
                .info
                .func_sig(func_index)
                .ok_or(JitTrap::Unknown)?;
            let mut inline = [JitType::I32; 8];
            let heap = if sig.results.len() <= 8 {
                inline[..sig.results.len()].copy_from_slice(&sig.results);
                Vec::new()
            } else {
                sig.results.clone()
            };
            (sig.params.len(), sig.results.len(), inline, heap)
        };
        if args.len() != params_len || results.len() != sig_results_len {
            return Err(JitTrap::Unknown);
        }
        let entry = self
            .state
            .module
            .entry_ptr(func_index)
            .ok_or(JitTrap::Unknown)?;
        let code_ptr = self
            .state
            .module
            .func_code_ptr(func_index)
            .ok_or(JitTrap::Unknown)?;
        // Slots inline na pilha p/ <=8 args/results (dispatch sem
        // alocação); heap só p/ aridade maior.
        let mut arg_inline = [[0u8; 16]; 8];
        let mut arg_heap: Vec<[u8; 16]>;
        let arg_slots: &mut [[u8; 16]] = if args.len() <= 8 {
            &mut arg_inline[..args.len().max(1)]
        } else {
            arg_heap = vec![[0u8; 16]; args.len()];
            &mut arg_heap
        };
        for (slot, value) in arg_slots.iter_mut().zip(args.iter()) {
            value.write_slot(slot);
        }
        let mut result_inline = [[0u8; 16]; 8];
        let mut result_heap: Vec<[u8; 16]>;
        let result_slots: &mut [[u8; 16]] = if results.len() <= 8 {
            &mut result_inline[..results.len().max(1)]
        } else {
            result_heap = vec![[0u8; 16]; results.len()];
            &mut result_heap
        };
        // Coleta de par do mesmo heap em andamento: não entra no
        // JIT mutando até terminar (Fase 2a; reentrada JS de
        // thread bloqueada publicada cai aqui).
        if !self.state.gc.wait_no_collect(
            thread_uid(),
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(10)),
        ) {
            return Err(JitTrap::Deadline);
        }
        self.state_mut().sync_imported_tables();
        let saved_depth = self.state_mut().read_ctx_u64(hdr::DEPTH);
        let saved_deadline = self
            .state
            .control
            .deadline_mono_ns
            .swap(instant_to_mono_ns(deadline), Ordering::SeqCst);
        self.state_mut()
            .write_ctx_u64(hdr::FUEL, LOOP_FUEL_CHUNK as u64);
        // Estado de exceção da thread corrente (instância pode ter
        // sido criada noutra thread; pendente é por thread).
        self.state_mut()
            .write_ctx_u64(hdr::EXN_STATE, exn_state_ptr());
        let saved_executing = self
            .state
            .executing_thread
            .swap(thread_uid(), Ordering::SeqCst);
        let vmctx = self.state_mut().ctx_ptr();
        let args_ptr = arg_slots.as_mut_ptr() as *mut u8;
        let results_ptr = result_slots.as_mut_ptr() as *mut u8;
        // SAFETY: entry é o stub gerado p/ esta assinatura;
        // vmctx/slots vivos durante a chamada; traps voltam via
        // landing pad, nunca unwind sobre frames JIT.
        let outcome = run_with_landing(|| unsafe {
            let entry_fn: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, usize) =
                std::mem::transmute(entry);
            entry_fn(vmctx, args_ptr, results_ptr, code_ptr);
        });
        self.state
            .executing_thread
            .store(saved_executing, Ordering::SeqCst);
        // Saída muda o conjunto executando: acorda coletor de par
        // esperando estacionamento.
        self.state.gc.notify_coord();
        self.state
            .control
            .deadline_mono_ns
            .store(saved_deadline, Ordering::SeqCst);
        self.state_mut().write_ctx_u64(hdr::DEPTH, saved_depth);
        match outcome {
            Ok(()) => {
                // Exceção não capturada: pendente setada na saída.
                let pending = exn_take_pending();
                if pending != 0 {
                    return Err(JitTrap::Exception(pending));
                }
            }
            Err(trap) => {
                // Trap/fuel são incapturáveis e não deixam pendente;
                // defesa: libera qualquer caixa residual p/ não
                // vazar nem contaminar a próxima chamada.
                let pending = exn_take_pending();
                if pending != 0 {
                    exn_box_release(pending);
                }
                return Err(trap);
            }
        }
        for index in 0..results.len() {
            let ty = if result_types_heap.is_empty() {
                result_types[index]
            } else {
                result_types_heap[index]
            };
            results[index] = JitVal::read_slot(ty, &result_slots[index]);
        }
        Ok(())
    }

    /// Comprimento atual em bytes (shared: atômico, inclui grow
    /// de outras threads/JS).
    pub(crate) fn memory_len(&self, index: usize) -> Option<usize> {
        self.state
            .memories
            .get(index)
            .map(|memory| memory.len_bytes())
    }

    #[allow(dead_code)]
    pub(crate) fn memory_pages(&self, index: usize) -> Option<u64> {
        self.memory_len(index).map(|len| len as u64 / PAGE_BYTES)
    }

    #[allow(dead_code)]
    pub(crate) fn memory_is64(&self, index: usize) -> bool {
        self.state
            .memories
            .get(index)
            .map(|memory| memory.memory64())
            .unwrap_or(false)
    }

    #[allow(dead_code)]
    pub(crate) fn memory_shared(&self, index: usize) -> bool {
        self.state
            .memories
            .get(index)
            .map(|memory| memory.shared())
            .unwrap_or(false)
    }

    /// Slice da memória linear (integração sincroniza com o JS).
    /// Shared: snapshot do comprimento atual; conteúdo pode mudar
    /// concorrentemente (outra thread/JS) — leitura racy declarada.
    pub(crate) fn memory_data(&self, index: usize) -> Option<&[u8]> {
        let memory = self.state.memories.get(index)?;
        // SAFETY: base/len commitados (shared: commit precede a
        // publicação do comprimento, que nunca regride).
        Some(unsafe { std::slice::from_raw_parts(memory.base_ptr(), memory.len_bytes()) })
    }

    /// Idem mutável. Em memória shared o `&mut` é só desta
    /// instância — outras instâncias/JS seguem acessando os
    /// mesmos bytes; a integração não deve usar isto p/ shared
    /// (o buffer JS é o SAB do handle), fica p/ compatibilidade.
    pub(crate) fn memory_data_mut(&mut self, index: usize) -> Option<&mut [u8]> {
        let memory = self.state_mut().memories.get_mut(index)?;
        // SAFETY: idem, &mut da instância.
        Some(unsafe { std::slice::from_raw_parts_mut(memory.base_ptr(), memory.len_bytes()) })
    }

    /// Handle shared da memória `index` (definida shared ou
    /// importada), p/ a integração exportar (`memory.buffer` =
    /// `handle.sab()`, structured clone p/ Worker, import em
    /// outra instância). `None` p/ memória regular.
    pub(crate) fn memory_shared_handle(&self, index: usize) -> Option<Arc<SharedMemory>> {
        self.state.memories.get(index)?.shared_handle()
    }

    /// Grow pela integração (JS `memory.grow`): páginas antigas.
    pub(crate) fn memory_grow(&mut self, index: usize, delta_pages: u64) -> Option<u64> {
        grow_memory(self.state_mut(), index, delta_pages)
    }

    pub(crate) fn global_value(&mut self, index: usize) -> Option<JitVal> {
        self.state_mut().global_value(index)
    }

    pub(crate) fn set_global_value(&mut self, index: usize, value: JitVal) {
        self.state_mut().set_global_value(index, value);
    }

    /// Identidade runtime da tag `index` nesta instância.
    pub(crate) fn tag_identity(&self, index: usize) -> Option<u64> {
        self.state.tag_identities.get(index).copied()
    }

    /// Endereço do vmctx (identidade da instância p/ caixa
    /// funcref estrangeira).
    pub(crate) fn ctx_addr(&mut self) -> usize {
        self.state_mut().ctx_ptr() as usize
    }

    /// Handle compartilhado da tabela `index` (export/import).
    pub(crate) fn table_handle(&self, index: usize) -> Option<SharedTableHandle> {
        self.state.tables.get(index).cloned()
    }

    /// Handle compartilhado do global `index`, se houver
    /// (importado ou referência exportada).
    pub(crate) fn global_handle(&self, index: usize) -> Option<SharedGlobalHandle> {
        self.state.shared_globals.get(index).cloned().flatten()
    }

    /// Raízes GC fora da stack (globais/tabelas/internadas).
    // Base do coletor da Fase 3 / prova em teste.
    #[allow(dead_code)]
    pub(crate) fn gc_roots(&mut self) -> Vec<i64> {
        self.state_mut().gc_roots()
    }

    /// Bytes alocados no heap GC da instância / cap.
    // Base do coletor da Fase 3 / prova em teste.
    #[allow(dead_code)]
    pub(crate) fn gc_heap_stats(&self) -> (usize, usize) {
        {
            let heap = self.state.gc.lock_heap();
            (heap.allocated_bytes(), heap.cap_bytes())
        }
    }

    /// Estatísticas do coletor (contadores determinísticos).
    #[cfg(test)]
    pub(crate) fn gc_stats(&self) -> wasm_gc::GcStats {
        self.state.gc.lock_heap().stats()
    }

    /// Força coleta agora (teste/benchmark; raízes fora da stack
    /// + JS-held + exceções, sem frame JIT ativo).
    #[allow(dead_code)]
    #[cfg(test)]
    pub(crate) fn gc_collect_now(&mut self) {
        self.state_mut().gc_collect_now((0, 0));
    }

    /// Codificação estrangeira (caixa) de funcref desta instância.
    pub(crate) fn funcref_foreign(&mut self, encoding: i64) -> i64 {
        self.state_mut().funcref_foreign(encoding)
    }

    /// Grow de tabela pela integração (JS `table.grow`):
    /// comprimento antigo ou `None` (maximum/cap).
    pub(crate) fn table_grow(&mut self, index: usize, delta: u32, init: JitVal) -> Option<u32> {
        let elem_ty = self.state.module.info.tables.get(index)?.elem;
        let encoding = match init {
            JitVal::Ref(encoding) => encoding,
            _ => return None,
        };
        let element = self.state_mut().decode_element(elem_ty, encoding)?;
        let max_elements = self.state.limits.max_table_elements;
        let handle = self.state.tables.get(index).cloned()?;
        let old = {
            let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
            let old = table.elems.len();
            let new_len = old.checked_add(delta as usize)?;
            if new_len > max_elements {
                return None;
            }
            if let Some(maximum) = table.maximum {
                if new_len > maximum as usize {
                    return None;
                }
            }
            table.elems.resize(new_len, element);
            old
        };
        self.state_mut().sync_table_slot(index);
        u32::try_from(old).ok()
    }

    /// Leitura de tabela pela integração (JS `table.get`):
    /// codificação no contexto desta instância.
    pub(crate) fn table_get(&mut self, index: usize, at: u32) -> Option<JitVal> {
        let elem_ty = self.state.module.info.tables.get(index)?.elem;
        let handle = self.state.tables.get(index).cloned()?;
        let element = {
            let table = handle.lock().unwrap_or_else(|e| e.into_inner());
            *table.elems.get(at as usize)?
        };
        Some(JitVal::Ref(
            self.state_mut().encode_element(elem_ty, element),
        ))
    }

    /// Escrita de tabela pela integração (JS `table.set`).
    pub(crate) fn table_set(&mut self, index: usize, at: u32, value: JitVal) -> bool {
        let Some(elem_ty) = self.state.module.info.tables.get(index).map(|t| t.elem) else {
            return false;
        };
        let encoding = match value {
            JitVal::Ref(encoding) => encoding,
            _ => return false,
        };
        let Some(element) = self.state_mut().decode_element(elem_ty, encoding) else {
            return false;
        };
        let Some(handle) = self.state.tables.get(index).cloned() else {
            return false;
        };
        let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
        match table.elems.get_mut(at as usize) {
            Some(slot) => {
                *slot = element;
                true
            }
            None => false,
        }
    }

    // Base do coletor da Fase 3 / prova em teste.
    #[allow(dead_code)]
    pub(crate) fn table_len(&self, index: usize) -> Option<u32> {
        let handle = self.state.tables.get(index)?;
        let table = handle.lock().unwrap_or_else(|e| e.into_inner());
        u32::try_from(table.elems.len()).ok()
    }

    /// Índice do export `name` do kind pedido, se existir.
    pub(crate) fn export_index(&self, name: &str, kind: ExportKind) -> Option<usize> {
        self.state
            .module
            .info
            .exports
            .iter()
            .find(|(export_name, export_kind, _)| export_name == name && *export_kind == kind)
            .map(|(_, _, index)| *index as usize)
    }

    /// O global `index` é importado (storage compartilhado)?
    pub(crate) fn global_imported(&self, index: usize) -> bool {
        self.state
            .module
            .info
            .globals
            .get(index)
            .is_some_and(|global| global.imported)
    }

    /// Assinatura da função `index` (clone).
    pub(crate) fn func_sig(&self, index: usize) -> Option<FuncSig> {
        self.state.module.info.func_sig(index).cloned()
    }

    /// Limites desta instância (clone).
    pub(crate) fn limits(&self) -> JitLimits {
        self.state.limits.clone()
    }

    /// Lê bytes da memória linear (snapshot; em shared o conteúdo
    /// pode mudar concorrentemente — semântica declarada).
    pub(crate) fn memory_read_bytes(&self, index: usize, addr: u64, out: &mut [u8]) -> bool {
        let Some(memory) = self.state.memories.get(index) else {
            return false;
        };
        let len = memory.len_bytes() as u64;
        let Some(end) = addr.checked_add(out.len() as u64) else {
            return false;
        };
        if end > len {
            return false;
        }
        // SAFETY: faixa conferida dentro do comprimento commitado.
        unsafe {
            std::ptr::copy_nonoverlapping(
                memory.base_ptr().add(addr as usize),
                out.as_mut_ptr(),
                out.len(),
            );
        }
        true
    }

    /// Escreve bytes na memória linear (idem leitura).
    pub(crate) fn memory_write_bytes(&self, index: usize, addr: u64, bytes: &[u8]) -> bool {
        let Some(memory) = self.state.memories.get(index) else {
            return false;
        };
        let len = memory.len_bytes() as u64;
        let Some(end) = addr.checked_add(bytes.len() as u64) else {
            return false;
        };
        if end > len {
            return false;
        }
        // SAFETY: idem leitura.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                memory.base_ptr().add(addr as usize),
                bytes.len(),
            );
        }
        true
    }

    /// Elemento de tabela: (índice da função, é desta instância).
    /// `None` = fora da tabela ou null.
    pub(crate) fn table_element_func(
        &mut self,
        table_index: usize,
        elem_index: u32,
    ) -> Option<(u32, bool)> {
        let handle = self.state.tables.get(table_index)?.clone();
        let own_ctx = self.ctx_addr();
        let table = handle.lock().unwrap_or_else(|e| e.into_inner());
        let elem = table.elems.get(elem_index as usize)?;
        if elem.code == 0 {
            return None;
        }
        Some((elem.func, elem.ctx == own_ctx))
    }

    /// Chama a função do elemento `elem_index` da tabela
    /// `table_index` (start routine de pthread: índice na tabela
    /// de funções indiretas). Elemento de outra instância é erro
    /// declarado — start routine é do próprio módulo.
    pub(crate) fn call_table_element(
        &mut self,
        table_index: usize,
        elem_index: u32,
        args: &[JitVal],
        results: &mut [JitVal],
        deadline: Instant,
    ) -> Result<(), JitTrap> {
        let (func, own) = self
            .table_element_func(table_index, elem_index)
            .ok_or(JitTrap::IndirectCallToNull)?;
        if !own {
            return Err(JitTrap::BadSignature);
        }
        self.call(func as usize, args, results, deadline)
    }

    /// Handle de controle compartilhável (cancel/terminate/exit
    /// de outra thread sem travar a execução).
    pub(crate) fn control(&self) -> Arc<InstanceControl> {
        Arc::clone(&self.state.control)
    }

    /// Índice da tabela de funções indiretas: import
    /// `__indirect_function_table` se houver, senão tabela 0.
    pub(crate) fn indirect_table_index(&self) -> usize {
        for import in &self.state.module.info.all_imports {
            if let ImportInfo::Table {
                name, table_index, ..
            } = import
            {
                if name == "__indirect_function_table" {
                    return *table_index as usize;
                }
            }
        }
        0
    }

    /// Marca pthread_exit pedido de dentro da thread, com valor.
    pub(crate) fn request_exit(&self, value: i32) {
        self.state.control.request_exit(value);
    }

    /// (cancel pedido, exit pedido + valor) desta instância.
    pub(crate) fn thread_flags(&self) -> (bool, Option<i32>) {
        self.state.control.thread_flags()
    }

    /// Clone de instância p/ pthread (Fase 2): mesmo módulo,
    /// memórias **shared** compartilhadas (handle), tabelas
    /// copiadas com ctx remapeado p/ o clone (modelo browser/
    /// Emscripten: cada worker tem a própria tabela, índices
    /// consistentes; mutação de tabela de uma thread não é vista
    /// pelas outras — declarado), globais definidos próprios
    /// (init const; `__stack_pointer`/`__tls_base` por thread),
    /// globais importados/ref exportados compartilhados, tags com
    /// a mesma identidade, heap GC compartilhado da família
    /// (Fase 2a: cap único, STW cooperativo; objeto cruza
    /// pthread via global/tabela), segmentos passivos
    /// copiados. **Não** roda start nem segmentos ativos de
    /// dados/elementos (a memória shared já está inicializada;
    /// rodar de novo resetaria o heap do programa). Memória
    /// não-shared (definida ou importada) é erro declarado:
    /// pthread exige memória shared.
    pub(crate) fn clone_for_pthread(
        &mut self,
        host_ptr: *mut std::ffi::c_void,
        host_fn: Option<HostImportFn>,
    ) -> Result<JitInstance, String> {
        let parent_ctx = self.ctx_addr();
        let module = Arc::clone(&self.state.module);
        let limits = self.state.limits.clone();
        let layout = module.info.layout();
        let mut memories = Vec::with_capacity(self.state.memories.len());
        for memory in &self.state.memories {
            match memory.shared_handle() {
                Some(handle) => memories.push(MemoryState::Shared(handle)),
                None => {
                    return Err(
                        "pthread exige memória shared (módulo com memória não-shared)".to_string(),
                    )
                }
            }
        }
        // Tabelas copiadas (ctx remapeado abaixo, já com o ctx do
        // clone conhecido).
        let mut tables = Vec::with_capacity(self.state.tables.len());
        for handle in &self.state.tables {
            let table = handle.lock().unwrap_or_else(|e| e.into_inner());
            tables.push(Arc::new(std::sync::Mutex::new(SharedTable {
                elems: table.elems.clone(),
                maximum: table.maximum,
                elem: table.elem,
            })));
        }
        let state_arc = Arc::new_cyclic(|weak| InstanceState {
            data_segments: self.state.data_segments.clone(),
            elem_segments: self.state.elem_segments.clone(),
            module: Arc::clone(&module),
            ctx_words: vec![0; layout.total.div_ceil(8)],
            memories,
            tables,
            tag_identities: self.state.tag_identities.clone(),
            shared_globals: self.state.shared_globals.clone(),
            gc: Arc::clone(&self.state.gc),
            funcref_boxes: std::sync::Mutex::new(std::collections::HashMap::new()),
            self_weak: weak.clone(),
            limits: limits.clone(),
            executing_thread: AtomicU64::new(0),
            control: InstanceControl::new(),
        });
        // SAFETY: clone ainda não executa; só esta thread o toca.
        let state = unsafe { &mut *(Arc::as_ptr(&state_arc) as *mut InstanceState) };
        let clone_ctx = state.ctx_ptr() as usize;
        for handle in &state.tables {
            let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
            for elem in table.elems.iter_mut() {
                if elem.ctx == parent_ctx {
                    elem.ctx = clone_ctx;
                }
            }
        }
        let state_ptr = Arc::as_ptr(&state_arc) as *mut InstanceState;
        state.write_ctx_u64(hdr::HOST_PTR, host_ptr as u64);
        state.write_ctx_u64(
            hdr::HOST_FN,
            host_fn.map(|func| func as usize as u64).unwrap_or(0),
        );
        state.write_ctx_u64(hdr::INSTANCE_PTR, state_ptr as u64);
        state.write_ctx_u64(hdr::DEPTH, 0);
        state.write_ctx_u64(hdr::DEPTH_LIMIT, limits.max_recursion_depth as u64);
        state.write_ctx_u64(hdr::FUEL, LOOP_FUEL_CHUNK as u64);
        for (index, address) in libcall_table().iter().enumerate() {
            state.write_ctx_u64(hdr::LIBCALLS + (index * 8) as i32, *address as u64);
        }
        for index in 0..state.memories.len() {
            state.sync_memory_slot(index);
        }
        for index in 0..state.tables.len() {
            state.sync_table_slot(index);
        }
        for (index, identity) in state.tag_identities.clone().iter().enumerate() {
            state.write_ctx_u64(layout.tag_off(index), *identity);
        }
        state.write_ctx_u64(hdr::EXN_STATE, exn_state_ptr());
        live_instances()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(clone_ctx, Arc::downgrade(&state_arc));
        // Init const no heap compartilhado: guarda adia coletor
        // de par enquanto valores vivem em Vec do host.
        let _init_guard = wasm_gc::begin_init();
        // Globais definidos próprios (init const, em ordem).
        let global_inits: Vec<(usize, cranelift_wasm::ConstExpr)> = module
            .info
            .globals
            .iter()
            .enumerate()
            .filter_map(|(index, global)| global.init.clone().map(|init| (index, init)))
            .collect();
        for (index, init) in global_inits {
            // Global compartilhado (importado/exportado ref) já
            // foi inicializado pelo pai e pertence à família:
            // reinicializar apagaria objeto publicado p/ o clone.
            if matches!(state.shared_globals.get(index), Some(Some(_))) {
                continue;
            }
            let value = state
                .eval_const(&init)
                .ok_or_else(|| "pthread: init de global não avaliável".to_string())?;
            state.set_global_value(index, value);
        }
        // Heap compartilhado da família já coleta (ligado na
        // instanciação do pai); clone aloca/coleta no mesmo heap.
        state.gc.lock_heap().set_collect_enabled(true);
        drop(_init_guard);
        Ok(JitInstance { state: state_arc })
    }
}

/// Info de caixa funcref estrangeira (fronteira JS/linkagem):
/// (ctx do dono, índice da função, assinatura canônica).
pub(crate) fn funcref_box_info(value: i64) -> Option<(usize, u32, u64)> {
    let boxed = funcref_box_check(value)?;
    // SAFETY: caixa vazada internada.
    let boxed = unsafe { &*boxed };
    Some((boxed.ctx, boxed.func, boxed.sig))
}

fn grow_memory(state: &mut InstanceState, index: usize, delta_pages: u64) -> Option<u64> {
    // Shared: CAS monotônico no SharedMemory (commit antes de
    // publicar na célula do SAB; cap desta instância aplicado).
    // Slot do vmctx não muda (base + ponteiro da célula).
    if let Some(handle) = state
        .memories
        .get(index)
        .and_then(|memory| memory.shared_handle())
    {
        return handle.grow(delta_pages, state.limits.max_memory_bytes);
    }
    let cap_pages = (state.limits.max_memory_bytes as u64) / PAGE_BYTES;
    let memory = state.memories.get_mut(index)?;
    let MemoryState::Regular {
        base,
        len_bytes,
        maximum_pages,
        memory64,
        ..
    } = memory
    else {
        return None;
    };
    let old_pages = *len_bytes as u64 / PAGE_BYTES;
    let new_pages = old_pages.checked_add(delta_pages)?;
    if new_pages > cap_pages {
        return None;
    }
    if let Some(maximum) = *maximum_pages {
        if new_pages > maximum {
            return None;
        }
    }
    // Memória 32-bit: teto de 65536 páginas (4 GiB).
    if !*memory64 && new_pages > 65_536 {
        return None;
    }
    let new_len = (new_pages * PAGE_BYTES) as usize;
    if new_len > *len_bytes {
        // SAFETY: faixa dentro da reserva (reserve >= cap/maximum).
        let committed = unsafe {
            libc::mprotect(
                base.add(*len_bytes) as *mut libc::c_void,
                new_len - *len_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
            )
        };
        if committed != 0 {
            return None;
        }
        *len_bytes = new_len;
    }
    state.sync_memory_slot(index);
    Some(old_pages)
}

// ---------------------------------------------------------------------------
// Libcalls (chamadas do código JIT; panic nunca atravessa p/ o JIT)
// ---------------------------------------------------------------------------

fn state_from_ctx(vmctx: *mut u8) -> Option<*mut InstanceState> {
    if vmctx.is_null() {
        return None;
    }
    // SAFETY: vmctx é o bloco da instância; INSTANCE_PTR no header.
    let ptr =
        unsafe { std::ptr::read_unaligned(vmctx.add(hdr::INSTANCE_PTR as usize) as *const u64) };
    if ptr == 0 {
        None
    } else {
        Some(ptr as *mut InstanceState)
    }
}

macro_rules! libcall_body {
    ($vmctx:expr, $body:expr) => {{
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let state = state_from_ctx($vmctx)?;
            // SAFETY: estado vivo enquanto a instância executa;
            // libcall não segura &mut através de chamada ao host.
            let state = unsafe { &mut *state };
            Some($body(state))
        }));
        match outcome {
            Ok(Some(value)) => value,
            _ => -1,
        }
    }};
}

/// Stub naked de entrada: grava o frame pointer do chamador JIT
/// em `hdr::CALLER_FP` e salta p/ a libcall (return address
/// preservado = safepoint). Sem isto o FP do frame JIT se perde
/// no prólogo Rust (rbp/x29 vira registrador geral).
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn lc_host_import_entry(
    _vmctx: *mut u8,
    _import_index: i64,
    _args_ptr: i64,
    _results_ptr: i64,
) -> i64 {
    std::arch::naked_asm!(
        "mov rax, [rsp]",
        "mov [rdi + 80], rax",
        "mov [rdi + 72], rbp",
        "jmp {target}",
        target = sym lc_host_import,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn lc_host_import_entry(
    _vmctx: *mut u8,
    _import_index: i64,
    _args_ptr: i64,
    _results_ptr: i64,
) -> i64 {
    std::arch::naked_asm!(
        "str x30, [x0, #80]",
        "str x29, [x0, #72]",
        "adrp x16, {target}",
        "add x16, x16, :lo12:{target}",
        "br x16",
        target = sym lc_host_import,
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
extern "C" fn lc_host_import_entry(
    vmctx: *mut u8,
    import_index: i64,
    args_ptr: i64,
    results_ptr: i64,
) -> i64 {
    lc_host_import(vmctx, import_index, args_ptr, results_ptr)
}

/// Idem p/ a libcall GC (alocação = safepoint de coleta).
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn lc_gc_op_entry(
    _vmctx: *mut u8,
    _op: i64,
    _a: i64,
    _b: i64,
    _c: i64,
    _d: i64,
    _e: i64,
) -> i64 {
    std::arch::naked_asm!(
        "mov rax, [rsp]",
        "mov [rdi + 80], rax",
        "mov [rdi + 72], rbp",
        "jmp {target}",
        target = sym lc_gc_op,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn lc_gc_op_entry(
    _vmctx: *mut u8,
    _op: i64,
    _a: i64,
    _b: i64,
    _c: i64,
    _d: i64,
    _e: i64,
) -> i64 {
    std::arch::naked_asm!(
        "str x30, [x0, #80]",
        "str x29, [x0, #72]",
        "adrp x16, {target}",
        "add x16, x16, :lo12:{target}",
        "br x16",
        target = sym lc_gc_op,
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
extern "C" fn lc_gc_op_entry(
    vmctx: *mut u8,
    op: i64,
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
) -> i64 {
    lc_gc_op(vmctx, op, a, b, c, d, e)
}

/// Idem p/ check_deadline (fuel de loop = safepoint onde par
/// estaciona p/ coleta do heap compartilhado, Fase 2a).
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn lc_check_deadline_entry(_vmctx: *mut u8) -> i64 {
    std::arch::naked_asm!(
        "mov rax, [rsp]",
        "mov [rdi + 80], rax",
        "mov [rdi + 72], rbp",
        "jmp {target}",
        target = sym lc_check_deadline,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn lc_check_deadline_entry(_vmctx: *mut u8) -> i64 {
    std::arch::naked_asm!(
        "str x30, [x0, #80]",
        "str x29, [x0, #72]",
        "adrp x16, {target}",
        "add x16, x16, :lo12:{target}",
        "br x16",
        target = sym lc_check_deadline,
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
extern "C" fn lc_check_deadline_entry(vmctx: *mut u8) -> i64 {
    lc_check_deadline(vmctx)
}

/// Idem p/ atomic_wait (bloqueado publica frames p/ o coletor).
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn lc_atomic_wait_entry(
    _vmctx: *mut u8,
    _memory: i64,
    _addr: i64,
    _expected: i64,
    _timeout: i64,
    _size: i64,
) -> i64 {
    std::arch::naked_asm!(
        "mov rax, [rsp]",
        "mov [rdi + 80], rax",
        "mov [rdi + 72], rbp",
        "jmp {target}",
        target = sym lc_atomic_wait,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
extern "C" fn lc_atomic_wait_entry(
    _vmctx: *mut u8,
    _memory: i64,
    _addr: i64,
    _expected: i64,
    _timeout: i64,
    _size: i64,
) -> i64 {
    std::arch::naked_asm!(
        "str x30, [x0, #80]",
        "str x29, [x0, #72]",
        "adrp x16, {target}",
        "add x16, x16, :lo12:{target}",
        "br x16",
        target = sym lc_atomic_wait,
    )
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
extern "C" fn lc_atomic_wait_entry(
    vmctx: *mut u8,
    memory: i64,
    addr: i64,
    expected: i64,
    timeout: i64,
    size: i64,
) -> i64 {
    lc_atomic_wait(vmctx, memory, addr, expected, timeout, size)
}

/// (FP, return address do safepoint) do chamador JIT gravados
/// pelo stub naked (0 = ausente).
fn caller_frame(vmctx: *mut u8) -> (usize, usize) {
    if vmctx.is_null() {
        return (0, 0);
    }
    // SAFETY: header do vmctx da instância.
    unsafe {
        (
            std::ptr::read_unaligned(vmctx.add(hdr::CALLER_FP as usize) as *const u64) as usize,
            std::ptr::read_unaligned(vmctx.add(hdr::CALLER_RET as usize) as *const u64) as usize,
        )
    }
}

/// Heap GC da instância do vmctx (clone do Arc; campo imutável
/// após instanciação, leitura segura na thread executando).
fn gc_heap_from_ctx(vmctx: *mut u8) -> Option<Arc<SharedGcHeap>> {
    let state = state_from_ctx(vmctx)?;
    // SAFETY: estado vivo enquanto a instância executa.
    Some(Arc::clone(&unsafe { &*state }.gc))
}

/// Estaciona no safepoint se coletor de outro par pediu parada
/// (Fase 2a). `false` = teto estourado sem a coleta terminar.
fn gc_park_at_safepoint(vmctx: *mut u8) -> bool {
    let Some(heap) = gc_heap_from_ctx(vmctx) else {
        return true;
    };
    if !heap.collecting_by_other(thread_uid()) {
        return true;
    }
    let timeout = match state_from_ctx(vmctx) {
        // SAFETY: estado vivo durante a execução.
        Some(state) => unsafe { &*state }.gc_wait_timeout(Duration::from_secs(10)),
        None => Duration::from_secs(10),
    };
    heap.park_if_collecting(
        thread_uid(),
        current_gc_frames(caller_frame(vmctx)),
        timeout,
    )
}

extern "C" fn lc_host_import(
    vmctx: *mut u8,
    import_index: i64,
    args_ptr: i64,
    results_ptr: i64,
) -> i64 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if vmctx.is_null() {
            return 1;
        }
        // SAFETY: header do vmctx da instância.
        let (host_ptr, host_fn) = unsafe {
            (
                std::ptr::read_unaligned(vmctx.add(hdr::HOST_PTR as usize) as *const u64),
                std::ptr::read_unaligned(vmctx.add(hdr::HOST_FN as usize) as *const u64),
            )
        };
        if host_fn == 0 {
            // Sem host: exceção estrangeira pendente (catch_all
            // captura; sem handler vira erro JS na integração).
            if exn_pending_box() == 0 {
                if let Some(exn) = exn_box_foreign(u64::MAX) {
                    exn_set_pending(exn);
                }
            }
            return 1;
        }
        // SAFETY: host_fn registrado pela integração/teste com a
        // assinatura HostImportFn; slots do stub gerado.
        let func: HostImportFn = unsafe { std::mem::transmute(host_fn as usize) };
        // Segmento JIT suspenso: se o host/JS reentrar e coletar,
        // o walk religa este frame (raízes do chamador/import).
        let frame = caller_frame(vmctx);
        HOST_IMPORT_FRAMES.with(|frames| frames.borrow_mut().push(frame));
        // Bloqueado no host: publica frames p/ coletor de par
        // prosseguir enumerando estas raízes (Fase 2a). Reentrada
        // JS espera na entrada da chamada/guarda de publicação.
        let gc_heap = gc_heap_from_ctx(vmctx);
        if let Some(heap) = &gc_heap {
            heap.publish_blocked(thread_uid(), current_gc_frames((0, 0)));
        }
        let status = unsafe {
            func(
                host_ptr as *mut std::ffi::c_void,
                import_index as u32,
                args_ptr as *const [u8; 16],
                results_ptr as *mut [u8; 16],
            )
        };
        if let Some(heap) = &gc_heap {
            heap.unpublish_blocked(thread_uid());
        }
        HOST_IMPORT_FRAMES.with(|frames| {
            frames.borrow_mut().pop();
        });
        // Antes de retomar mutação JIT: estaciona se coleta de
        // par está em andamento (raízes = frame chamador +
        // segmentos externos ainda suspensos).
        if !gc_park_at_safepoint(vmctx) {
            return 1;
        }
        if status != 0 && exn_pending_box() == 0 {
            // Host falhou sem marcar exceção: estrangeira genérica
            // (catch_all captura; sem handler, erro na fronteira).
            if let Some(exn) = exn_box_foreign(u64::MAX) {
                exn_set_pending(exn);
            }
        }
        i64::from(status)
    }));
    match outcome {
        Ok(status) => status,
        Err(_) => {
            if exn_pending_box() == 0 {
                if let Some(exn) = exn_box_foreign(u64::MAX) {
                    exn_set_pending(exn);
                }
            }
            1
        }
    }
}

extern "C" fn lc_memory_grow(vmctx: *mut u8, memory: i64, delta: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        match grow_memory(state, memory as usize, delta as u64) {
            Some(old) => old as i64,
            None => -1,
        }
    })
}

extern "C" fn lc_memory_size(vmctx: *mut u8, memory: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        state
            .memories
            .get(memory as usize)
            .map(|memory| (memory.len_bytes() as u64 / PAGE_BYTES) as i64)
            .unwrap_or(-1)
    })
}

fn bulk_range(start: u64, len: u64, bound: u64) -> Option<(usize, usize)> {
    let end = start.checked_add(len)?;
    if end > bound {
        return None;
    }
    Some((start as usize, end as usize))
}

extern "C" fn lc_memory_copy(
    vmctx: *mut u8,
    dst_memory: i64,
    src_memory: i64,
    dst: i64,
    src: i64,
    len: i64,
) -> i64 {
    // Bulk em memória shared: bound é snapshot do comprimento
    // atual no início da operação (grow concorrente durante a
    // cópia não amplia nem invalida a faixa já validada; conteúdo
    // racy é a semântica de memória compartilhada).
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let (dst_base, dst_len) = match state.memories.get(dst_memory as usize) {
            Some(memory) => (memory.base_ptr(), memory.len_bytes() as u64),
            None => return 1,
        };
        let (src_base, src_len) = match state.memories.get(src_memory as usize) {
            Some(memory) => (memory.base_ptr(), memory.len_bytes() as u64),
            None => return 1,
        };
        let Some((dst_start, _)) = bulk_range(dst as u64, len as u64, dst_len) else {
            return 1;
        };
        let Some((src_start, _)) = bulk_range(src as u64, len as u64, src_len) else {
            return 1;
        };
        // SAFETY: faixas conferidas; memmove p/ sobreposição.
        unsafe {
            std::ptr::copy(
                src_base.add(src_start),
                dst_base.add(dst_start),
                len as usize,
            );
        }
        0
    })
}

extern "C" fn lc_memory_fill(vmctx: *mut u8, memory: i64, dst: i64, value: i64, len: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(memory) = state.memories.get(memory as usize) else {
            return 1;
        };
        let Some((start, _)) = bulk_range(dst as u64, len as u64, memory.len_bytes() as u64) else {
            return 1;
        };
        // SAFETY: faixa conferida.
        unsafe {
            std::ptr::write_bytes(memory.base_ptr().add(start), value as u8, len as usize);
        }
        0
    })
}

extern "C" fn lc_memory_init(
    vmctx: *mut u8,
    memory: i64,
    segment: i64,
    dst: i64,
    src: i64,
    len: i64,
) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let data_len = state
            .data_segments
            .get(segment as usize)
            .and_then(|segment| segment.as_ref())
            .map(|data| data.len() as u64)
            .unwrap_or(0);
        let Some((src_start, src_end)) = bulk_range(src as u64, len as u64, data_len) else {
            return 1;
        };
        let Some(memory_state) = state.memories.get(memory as usize) else {
            return 1;
        };
        let Some((dst_start, _)) =
            bulk_range(dst as u64, len as u64, memory_state.len_bytes() as u64)
        else {
            return 1;
        };
        let base = memory_state.base_ptr();
        if let Some(Some(data)) = state.data_segments.get(segment as usize) {
            // SAFETY: faixas conferidas nos dois lados.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data[src_start..src_end].as_ptr(),
                    base.add(dst_start),
                    len as usize,
                );
            }
        }
        0
    })
}

extern "C" fn lc_data_drop(vmctx: *mut u8, segment: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        if let Some(slot) = state.data_segments.get_mut(segment as usize) {
            *slot = None;
        }
        0
    })
}

extern "C" fn lc_table_size(vmctx: *mut u8, table: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        state
            .tables
            .get(table as usize)
            .map(|handle| handle.lock().unwrap_or_else(|e| e.into_inner()).elems.len() as i64)
            .unwrap_or(-1)
    })
}

extern "C" fn lc_table_grow(vmctx: *mut u8, table: i64, delta: i64, init: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(elem_ty) = state.module.info.tables.get(table as usize).map(|t| t.elem) else {
            return -1;
        };
        let Some(element) = state.decode_element(elem_ty, init) else {
            return -1;
        };
        let max_elements = state.limits.max_table_elements;
        let Some(handle) = state.tables.get(table as usize).cloned() else {
            return -1;
        };
        let old = {
            let mut table_state = handle.lock().unwrap_or_else(|e| e.into_inner());
            let old = table_state.elems.len();
            let Some(new_len) = old.checked_add(delta as usize) else {
                return -1;
            };
            if new_len > max_elements {
                return -1;
            }
            if let Some(maximum) = table_state.maximum {
                if new_len > maximum as usize {
                    return -1;
                }
            }
            table_state.elems.resize(new_len, element);
            old
        };
        state.sync_table_slot(table as usize);
        old as i64
    })
}

extern "C" fn lc_table_get(vmctx: *mut u8, table: i64, index: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(elem_ty) = state.module.info.tables.get(table as usize).map(|t| t.elem) else {
            return -1;
        };
        let Some(handle) = state.tables.get(table as usize).cloned() else {
            return -1;
        };
        let element = {
            let table_state = handle.lock().unwrap_or_else(|e| e.into_inner());
            table_state.elems.get(index as usize).copied()
        };
        match element {
            Some(element) => state.encode_element(elem_ty, element),
            None => -1,
        }
    })
}

extern "C" fn lc_table_set(vmctx: *mut u8, table: i64, index: i64, value: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(elem_ty) = state.module.info.tables.get(table as usize).map(|t| t.elem) else {
            return 1;
        };
        let Some(element) = state.decode_element(elem_ty, value) else {
            return 1;
        };
        let Some(handle) = state.tables.get(table as usize).cloned() else {
            return 1;
        };
        let mut table_state = handle.lock().unwrap_or_else(|e| e.into_inner());
        match table_state.elems.get_mut(index as usize) {
            Some(slot) => {
                *slot = element;
                0
            }
            None => 1,
        }
    })
}

extern "C" fn lc_table_copy(
    vmctx: *mut u8,
    dst_table: i64,
    src_table: i64,
    dst: i64,
    src: i64,
    len: i64,
) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(dst_handle) = state.tables.get(dst_table as usize).cloned() else {
            return 1;
        };
        let Some(src_handle) = state.tables.get(src_table as usize).cloned() else {
            return 1;
        };
        let dst_len = dst_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elems
            .len() as u64;
        let src_len = src_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elems
            .len() as u64;
        let Some((dst_start, dst_end)) = bulk_range(dst as u64, len as u64, dst_len) else {
            return 1;
        };
        let Some((src_start, src_end)) = bulk_range(src as u64, len as u64, src_len) else {
            return 1;
        };
        if Arc::ptr_eq(&dst_handle, &src_handle) {
            let mut table_state = dst_handle.lock().unwrap_or_else(|e| e.into_inner());
            table_state.elems.copy_within(src_start..src_end, dst_start);
        } else {
            let elements: Vec<TableElem> =
                src_handle.lock().unwrap_or_else(|e| e.into_inner()).elems[src_start..src_end]
                    .to_vec();
            dst_handle.lock().unwrap_or_else(|e| e.into_inner()).elems[dst_start..dst_end]
                .copy_from_slice(&elements);
        }
        0
    })
}

extern "C" fn lc_table_fill(vmctx: *mut u8, table: i64, dst: i64, value: i64, len: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(elem_ty) = state.module.info.tables.get(table as usize).map(|t| t.elem) else {
            return 1;
        };
        let Some(element) = state.decode_element(elem_ty, value) else {
            return 1;
        };
        let Some(handle) = state.tables.get(table as usize).cloned() else {
            return 1;
        };
        let mut table_state = handle.lock().unwrap_or_else(|e| e.into_inner());
        let Some((start, end)) = bulk_range(dst as u64, len as u64, table_state.elems.len() as u64)
        else {
            return 1;
        };
        for slot in &mut table_state.elems[start..end] {
            *slot = element;
        }
        0
    })
}

extern "C" fn lc_table_init(
    vmctx: *mut u8,
    table: i64,
    segment: i64,
    dst: i64,
    src: i64,
    len: i64,
) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let segment_len = state
            .elem_segments
            .get(segment as usize)
            .and_then(|segment| segment.as_ref())
            .map(|items| items.len() as u64)
            .unwrap_or(0);
        let Some((src_start, src_end)) = bulk_range(src as u64, len as u64, segment_len) else {
            return 1;
        };
        let Some(elem_ty) = state.module.info.tables.get(table as usize).map(|t| t.elem) else {
            return 1;
        };
        let Some(handle) = state.tables.get(table as usize).cloned() else {
            return 1;
        };
        let table_len = handle.lock().unwrap_or_else(|e| e.into_inner()).elems.len() as u64;
        let Some((dst_start, dst_end)) = bulk_range(dst as u64, len as u64, table_len) else {
            return 1;
        };
        let items: Vec<i64> = state
            .elem_segments
            .get(segment as usize)
            .and_then(|segment| segment.as_ref())
            .map(|items| items[src_start..src_end].to_vec())
            .unwrap_or_default();
        let mut elements = Vec::with_capacity(items.len());
        for item in items {
            match state.decode_element(elem_ty, item) {
                Some(element) => elements.push(element),
                None => return 1,
            }
        }
        handle.lock().unwrap_or_else(|e| e.into_inner()).elems[dst_start..dst_end]
            .copy_from_slice(&elements);
        0
    })
}

extern "C" fn lc_elem_drop(vmctx: *mut u8, segment: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        if let Some(slot) = state.elem_segments.get_mut(segment as usize) {
            *slot = None;
        }
        0
    })
}

/// `memory.atomic.wait32/64`. Códigos: 0 ok (acordado), 1
/// not-equal, 2 timed-out, -1 OOB (trap), -2 desalinhado (trap),
/// -3 deadline da chamada (trap Interrupt), -4 thread não pode
/// bloquear (trap AtomicWaitMainThread). Ordem declarada:
/// alinhamento/OOB primeiro, depois can-block, depois o futex.
///
/// Shared: bloqueia de verdade no futex do Boa (mesmo registry do
/// `Atomics.wait` JS), timeout i64 em ns (<0 = infinito) limitado
/// pelo deadline da instância — se o teto do deadline é quem
/// encerra a espera, -3 em vez de timed-out; notify que ganha a
/// corrida do deadline devolve 0. Não-shared: semântica histórica
/// declarada — nunca bloqueia (ninguém notifica endereço não
/// compartilhado), not-equal/timed-out imediatos, inclusive na
/// main thread.
extern "C" fn lc_atomic_wait(
    vmctx: *mut u8,
    memory: i64,
    addr: i64,
    expected: i64,
    timeout: i64,
    size: i64,
) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let size = size as u64;
        if !(addr as u64).is_multiple_of(size) {
            return -2;
        }
        let Some(memory_state) = state.memories.get(memory as usize) else {
            return -1;
        };
        if bulk_range(addr as u64, size, memory_state.len_bytes() as u64).is_none() {
            return -1;
        }
        let Some(handle) = memory_state.shared_handle() else {
            // Não-shared: leitura atômica e retorno imediato.
            // SAFETY: faixa/alinhamento conferidos acima.
            let current = unsafe {
                if size == 8 {
                    std::sync::atomic::AtomicU64::from_ptr(
                        memory_state.base_ptr().add(addr as usize) as *mut u64,
                    )
                    .load(Ordering::SeqCst)
                } else {
                    u64::from(
                        std::sync::atomic::AtomicU32::from_ptr(
                            memory_state.base_ptr().add(addr as usize) as *mut u32,
                        )
                        .load(Ordering::SeqCst),
                    )
                }
            };
            let expected = if size == 8 {
                expected as u64
            } else {
                u64::from(expected as u32)
            };
            return if current != expected { 1 } else { 2 };
        };
        if !can_block() {
            return -4;
        }
        // Timeout efetivo: pedido (ns, <0 infinito) limitado pelo
        // tempo restante do deadline da chamada, se houver.
        let requested = if timeout < 0 {
            None
        } else {
            Some(Duration::from_nanos(timeout as u64))
        };
        if state.control.cancel_requested.load(Ordering::SeqCst)
            || state.control.exit_requested.load(Ordering::SeqCst)
        {
            return -3;
        }
        let deadline_ns = state.control.deadline_mono_ns.load(Ordering::SeqCst);
        let (effective, deadline_capped) =
            match (deadline_ns != 0).then(|| mono_ns_to_instant(deadline_ns)) {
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
        // Bloqueado no futex: publica frames p/ coletor de par
        // prosseguir (Fase 2a); estaciona na volta antes de
        // retomar mutação JIT.
        let gc_heap = Arc::clone(&state.gc);
        gc_heap.publish_blocked(thread_uid(), current_gc_frames(caller_frame(vmctx)));
        let result = if size == 8 {
            handle.wait64(addr as u64, expected, effective)
        } else {
            handle.wait32(addr as u64, expected as i32, effective)
        };
        gc_heap.unpublish_blocked(thread_uid());
        if !gc_park_at_safepoint(vmctx) {
            return -3;
        }
        match result {
            SharedWaitResult::Ok => 0,
            SharedWaitResult::NotEqual => 1,
            SharedWaitResult::TimedOut => {
                if deadline_capped {
                    -3
                } else {
                    2
                }
            }
        }
    })
}

/// `memory.atomic.notify`: alinhamento 4 (-2), OOB -1, senão
/// acorda até `count` waiters (count i32 interpretado como u32,
/// como na spec) no futex do Boa e devolve quantos acordaram.
/// Não-shared: 0 (ninguém espera num endereço não compartilhado).
extern "C" fn lc_atomic_notify(vmctx: *mut u8, memory: i64, addr: i64, count: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        if !(addr as u64).is_multiple_of(4) {
            return -2;
        }
        let Some(memory_state) = state.memories.get(memory as usize) else {
            return -1;
        };
        if bulk_range(addr as u64, 4, memory_state.len_bytes() as u64).is_none() {
            return -1;
        }
        match memory_state.shared_handle() {
            Some(handle) => handle.notify(addr as u64, u64::from(count as u32)) as i64,
            None => 0,
        }
    })
}

extern "C" fn lc_check_deadline(vmctx: *mut u8) -> i64 {
    // Safepoint de loop: estaciona p/ coleta de par do mesmo
    // heap antes de retomar (Fase 2a); teto estourado = trap de
    // deadline limpo.
    if !gc_park_at_safepoint(vmctx) {
        return 1;
    }
    libcall_body!(vmctx, |state: &mut InstanceState| {
        if state.control.cancel_requested.load(Ordering::SeqCst)
            || state.control.exit_requested.load(Ordering::SeqCst)
        {
            return 1;
        }
        let deadline_ns = state.control.deadline_mono_ns.load(Ordering::SeqCst);
        if deadline_ns != 0 && Instant::now() >= mono_ns_to_instant(deadline_ns) {
            return 1;
        }
        state.write_ctx_u64(hdr::FUEL, LOOP_FUEL_CHUNK as u64);
        0
    })
}

extern "C" fn lc_exn_throw(vmctx: *mut u8, tag_index: i64, payload_ptr: i64) -> i64 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = state_from_ctx(vmctx)?;
        // SAFETY: estado vivo durante a execução da instância.
        let state = unsafe { &*state };
        let tag = state.module.info.tags.get(tag_index as usize)?;
        let sig = state
            .module
            .info
            .types
            .get(tag.type_index as usize)?
            .as_ref()?;
        let identity = *state.tag_identities.get(tag_index as usize)?;
        let mut slots = Vec::with_capacity(sig.params.len());
        for index in 0..sig.params.len() {
            let mut slot = [0u8; 16];
            // SAFETY: slots do stub de throw gerado (payload_len).
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (payload_ptr as *const u8).add(index * 16),
                    slot.as_mut_ptr(),
                    16,
                );
            }
            slots.push(slot);
        }
        let exn = exn_box_new(identity, &slots)?;
        exn_set_pending(exn);
        Some(exn)
    }));
    match outcome {
        Ok(Some(exn)) => exn,
        _ => 0,
    }
}

extern "C" fn lc_exn_set_pending(_vmctx: *mut u8, exn: i64, incref: i64) -> i64 {
    if exn_box_check(exn).is_none() {
        return 1;
    }
    if incref != 0 {
        exn_box_incref(exn);
    }
    exn_set_pending(exn);
    0
}

extern "C" fn lc_exn_release(_vmctx: *mut u8, exn: i64) -> i64 {
    exn_box_release(exn);
    0
}

extern "C" fn lc_call_ref_resolve(vmctx: *mut u8, callee: i64, expected_sig: i64) -> i64 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if callee == 0 {
            return Some(0);
        }
        let state = state_from_ctx(vmctx)?;
        // SAFETY: estado vivo durante a execução; escrita do
        // scratch no header do próprio vmctx.
        let state = unsafe { &mut *state };
        if let Some(boxed) = funcref_box_check(callee) {
            // SAFETY: caixa vazada internada; keepalive segura o dono.
            let boxed = unsafe { &*boxed };
            if boxed.code == 0 {
                return Some(0);
            }
            if boxed.sig != expected_sig as u64 {
                return Some(1);
            }
            state.write_ctx_u64(hdr::CALL_REF_CTX, boxed.ctx as u64);
            return Some(boxed.code as i64);
        }
        let func_index = u32::try_from(callee - 1).ok()?;
        if func_index as usize >= state.module.info.func_types.len() {
            return Some(1);
        }
        let element = state.func_element(func_index);
        if element.code == 0 {
            return Some(0);
        }
        if element.sig != expected_sig as u64 {
            return Some(1);
        }
        state.write_ctx_u64(hdr::CALL_REF_CTX, element.ctx as u64);
        Some(element.code as i64)
    }));
    match outcome {
        Ok(Some(code)) => code,
        _ => 1,
    }
}

/// Status GC gravado em `hdr::GC_STATUS`: 0 ok, 1 null,
/// 2 array OOB, 3 cast, 4 OOM do heap, 5 referência inválida.
fn gc_set_status(state: &mut InstanceState, status: i64) {
    state.write_ctx_u64(hdr::GC_STATUS, status as u64);
}

/// Valida array GC: (campo do elemento dinâmico, comprimento).
fn gc_array_info(value: i64) -> Result<(StoredField, u32), i64> {
    if value == 0 {
        return Err(1);
    }
    let Some(type_id) = wasm_gc::object_type(value) else {
        return Err(5);
    };
    let Some(def) = wasm_gc::stored_def(type_id) else {
        return Err(5);
    };
    match def.kind {
        StoredKind::Array { field } => Ok((field, wasm_gc::array_len(value).ok_or(5)?)),
        _ => Err(5),
    }
}

fn gc_alloc_array(
    state: &mut InstanceState,
    type_id: u64,
    len: u64,
    caller: (usize, usize),
) -> Result<i64, i64> {
    if len > u64::from(MAX_GC_ARRAY_LEN) {
        return Err(4);
    }
    let def = wasm_gc::stored_def(type_id).ok_or(5)?;
    let StoredKind::Array { field } = def.kind else {
        return Err(5);
    };
    let (first, stride) = wasm_gc::array_layout(field);
    let total = first
        .checked_add((len as usize).checked_mul(stride).ok_or(4)?)
        .ok_or(4)?;
    let array = state.gc_alloc_collect(type_id, total, caller).ok_or(4)?;
    // SAFETY: header de array recém-alocado na arena.
    unsafe {
        std::ptr::write(
            (array as *mut u8).add(wasm_gc::ARRAY_LEN_OFFSET) as *mut u32,
            len as u32,
        );
    }
    Ok(array)
}

extern "C" fn lc_gc_op(vmctx: *mut u8, op: i64, a: i64, b: i64, c: i64, d: i64, e: i64) -> i64 {
    let frame = caller_frame(vmctx);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = state_from_ctx(vmctx)?;
        // SAFETY: estado vivo durante a execução.
        let state = unsafe { &mut *state };
        gc_set_status(state, 0);
        let result: Result<i64, i64> = (|| {
            match op as u64 {
                gc_op::ALLOC_STRUCT => {
                    let type_id = a as u64;
                    let def = wasm_gc::stored_def(type_id).ok_or(5)?;
                    let StoredKind::Struct { fields } = &def.kind else {
                        return Err(5);
                    };
                    let (_, total) = wasm_gc::struct_layout(fields);
                    state.gc_alloc_collect(type_id, total, frame).ok_or(4)
                }
                gc_op::ALLOC_ARRAY => gc_alloc_array(state, a as u64, b as u64, frame),
                gc_op::ARRAY_NEW_DATA => {
                    let (type_id, segment, offset, len) =
                        (a as u64, b as usize, c as u64, d as u64);
                    let def = wasm_gc::stored_def(type_id).ok_or(5)?;
                    let StoredKind::Array { field } = def.kind else {
                        return Err(5);
                    };
                    let (first, stride) = wasm_gc::array_layout(field);
                    let data = state
                        .data_segments
                        .get(segment)
                        .and_then(|data| data.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    let byte_len = len.checked_mul(stride as u64).ok_or(2)?;
                    let end = offset.checked_add(byte_len).ok_or(2)?;
                    if end > data.len() as u64 {
                        return Err(2);
                    }
                    let array = gc_alloc_array(state, type_id, len, frame)?;
                    // SAFETY: faixa conferida no segmento e no array.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr().add(offset as usize),
                            (array as *mut u8).add(first),
                            byte_len as usize,
                        );
                    }
                    Ok(array)
                }
                gc_op::ARRAY_NEW_ELEM => {
                    let (type_id, segment, offset, len) =
                        (a as u64, b as usize, c as u64, d as u64);
                    let def = wasm_gc::stored_def(type_id).ok_or(5)?;
                    let StoredKind::Array { field } = def.kind else {
                        return Err(5);
                    };
                    let (first, stride) = wasm_gc::array_layout(field);
                    let items = state
                        .elem_segments
                        .get(segment)
                        .and_then(|items| items.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    let end = offset.checked_add(len).ok_or(2)?;
                    if end > items.len() as u64 {
                        return Err(2);
                    }
                    let array = gc_alloc_array(state, type_id, len, frame)?;
                    // Relê o segmento após alocar: coleta/
                    // compactação na alocação pode ter movido os
                    // itens (slots do segmento foram reescritos;
                    // o clone pré-alocação estaria velho).
                    let items = state
                        .elem_segments
                        .get(segment)
                        .and_then(|items| items.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    for index in 0..len as usize {
                        let mut slot = [0u8; 16];
                        slot[..8].copy_from_slice(&items[offset as usize + index].to_le_bytes());
                        wasm_gc::write_field(array, first + index * stride, field, &slot);
                    }
                    Ok(array)
                }
                gc_op::ARRAY_FILL | gc_op::ARRAY_FILL_V128 => {
                    let (array, dst, len) = (a, b as u64, d as u64);
                    let (field, array_len) = gc_array_info(array)?;
                    let (first, stride) = wasm_gc::array_layout(field);
                    if dst.checked_add(len).ok_or(2)? > u64::from(array_len) {
                        return Err(2);
                    }
                    let mut slot = [0u8; 16];
                    if op as u64 == gc_op::ARRAY_FILL_V128 {
                        // SAFETY: ponteiro p/ slot de stack do chamador.
                        unsafe {
                            std::ptr::copy_nonoverlapping(c as *const u8, slot.as_mut_ptr(), 16);
                        }
                    } else {
                        slot[..8].copy_from_slice(&c.to_le_bytes());
                    }
                    for index in 0..len as usize {
                        wasm_gc::write_field(
                            array,
                            first + (dst as usize + index) * stride,
                            field,
                            &slot,
                        );
                    }
                    Ok(0)
                }
                gc_op::ARRAY_COPY => {
                    let (dst, dst_index, src, src_index, len) =
                        (a, b as u64, c, d as u64, e as u64);
                    let (dst_field, dst_len) = gc_array_info(dst)?;
                    let (src_field, src_len) = gc_array_info(src)?;
                    if dst_index.checked_add(len).ok_or(2)? > u64::from(dst_len)
                        || src_index.checked_add(len).ok_or(2)? > u64::from(src_len)
                    {
                        return Err(2);
                    }
                    let (dst_first, dst_stride) = wasm_gc::array_layout(dst_field);
                    let (src_first, src_stride) = wasm_gc::array_layout(src_field);
                    // Memmove: direção conforme sobreposição.
                    let forward = !(dst == src && dst_index > src_index);
                    for step in 0..len as usize {
                        let index = if forward {
                            step
                        } else {
                            len as usize - 1 - step
                        };
                        let slot = wasm_gc::read_field(
                            src,
                            src_first + (src_index as usize + index) * src_stride,
                            src_field,
                            false,
                        );
                        wasm_gc::write_field(
                            dst,
                            dst_first + (dst_index as usize + index) * dst_stride,
                            dst_field,
                            &slot,
                        );
                    }
                    Ok(0)
                }
                gc_op::ARRAY_INIT_DATA => {
                    let (array, segment, dst_index, src_index, len) =
                        (a, b as usize, c as u64, d as u64, e as u64);
                    let (field, array_len) = gc_array_info(array)?;
                    let (first, stride) = wasm_gc::array_layout(field);
                    if dst_index.checked_add(len).ok_or(2)? > u64::from(array_len) {
                        return Err(2);
                    }
                    let data = state
                        .data_segments
                        .get(segment)
                        .and_then(|data| data.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    let byte_len = len.checked_mul(stride as u64).ok_or(2)?;
                    if src_index.checked_add(byte_len).ok_or(2)? > data.len() as u64 {
                        return Err(2);
                    }
                    // SAFETY: faixas conferidas.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr().add(src_index as usize),
                            (array as *mut u8).add(first + dst_index as usize * stride),
                            byte_len as usize,
                        );
                    }
                    Ok(0)
                }
                gc_op::ARRAY_INIT_ELEM => {
                    let (array, segment, dst_index, src_index, len) =
                        (a, b as usize, c as u64, d as u64, e as u64);
                    let (field, array_len) = gc_array_info(array)?;
                    let (first, stride) = wasm_gc::array_layout(field);
                    if dst_index.checked_add(len).ok_or(2)? > u64::from(array_len) {
                        return Err(2);
                    }
                    let items = state
                        .elem_segments
                        .get(segment)
                        .and_then(|items| items.as_ref())
                        .cloned()
                        .unwrap_or_default();
                    if src_index.checked_add(len).ok_or(2)? > items.len() as u64 {
                        return Err(2);
                    }
                    for index in 0..len as usize {
                        let mut slot = [0u8; 16];
                        slot[..8].copy_from_slice(&items[src_index as usize + index].to_le_bytes());
                        wasm_gc::write_field(
                            array,
                            first + (dst_index as usize + index) * stride,
                            field,
                            &slot,
                        );
                    }
                    Ok(0)
                }
                gc_op::CAST_TEST => {
                    let target = wasm_gc::decode_cast_target(b as u64).ok_or(5)?;
                    Ok(i64::from(wasm_gc::cast_test(a, target, c != 0)))
                }
                gc_op::ANY_CONVERT_EXTERN => {
                    if a == 0 || wasm_gc::is_i31(a) || wasm_gc::object_type(a).is_some() {
                        Ok(a)
                    } else if let Some(boxed) = {
                        let heap = state.gc.lock_heap();
                        heap.extern_box_cached(a)
                    } {
                        Ok(boxed)
                    } else {
                        let boxed = state
                            .gc_alloc_collect(
                                wasm_gc::EXTERN_BOX_TYPE,
                                wasm_gc::GC_HEADER_BYTES + 8,
                                frame,
                            )
                            .ok_or(4)?;
                        // SAFETY: caixa recém-alocada; payload após header.
                        unsafe {
                            std::ptr::write(
                                (boxed as *mut u8).add(wasm_gc::GC_HEADER_BYTES) as *mut i64,
                                a,
                            );
                        }
                        state.gc.lock_heap().extern_box_insert(a, boxed);
                        Ok(boxed)
                    }
                }
                gc_op::EXTERN_CONVERT_ANY => {
                    if a == 0 {
                        Ok(0)
                    } else if let Some(payload) = wasm_gc::extern_box_payload(a) {
                        Ok(payload)
                    } else {
                        Ok(a)
                    }
                }
                _ => Err(5),
            }
        })();
        Some(match result {
            Ok(value) => value,
            Err(status) => {
                gc_set_status(state, status);
                0
            }
        })
    }));
    match outcome {
        Ok(Some(value)) => value,
        _ => 0,
    }
}

extern "C" fn lc_global_get(vmctx: *mut u8, index: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let Some(Some(handle)) = state.shared_globals.get(index as usize).cloned() else {
            return 0;
        };
        let ty = state
            .module
            .info
            .globals
            .get(index as usize)
            .map(|global| global.ty);
        if matches!(ty, Some(JitType::V128)) {
            // Ponteiro p/ slot compartilhado (alocação estável do
            // Arc); o chamador lê os 16 bytes de imediato.
            let guard = handle.lock().unwrap_or_else(|e| e.into_inner());
            return guard.slot.as_ptr() as i64;
        }
        let slot = handle.lock().unwrap_or_else(|e| e.into_inner()).slot;
        let raw = i64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8]));
        if matches!(
            ty,
            Some(JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. }))
        ) {
            if let Some(boxed) = funcref_box_check(raw) {
                // SAFETY: caixa vazada internada.
                let boxed = unsafe { &*boxed };
                if boxed.ctx == state.ctx_ptr() as usize {
                    return i64::from(boxed.func) + 1;
                }
            }
        }
        raw
    })
}

extern "C" fn lc_global_set(vmctx: *mut u8, index: i64, value: i64) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        let ty = state
            .module
            .info
            .globals
            .get(index as usize)
            .map(|global| global.ty);
        let value = if matches!(
            ty,
            Some(JitType::Ref(RefKind::Func) | JitType::Ref(RefKind::ConcreteFunc { .. }))
        ) {
            state.funcref_foreign(value)
        } else {
            value
        };
        if let Some(Some(handle)) = state.shared_globals.get(index as usize) {
            let mut guard = handle.lock().unwrap_or_else(|e| e.into_inner());
            guard.slot = [0; 16];
            guard.slot[..8].copy_from_slice(&value.to_le_bytes());
        }
        0
    })
}

extern "C" fn lc_sync_tables(vmctx: *mut u8) -> i64 {
    libcall_body!(vmctx, |state: &mut InstanceState| {
        state.sync_imported_tables();
        0
    })
}

fn libcall_table() -> [usize; lib::COUNT] {
    let mut table = [0usize; lib::COUNT];
    table[lib::HOST_IMPORT] = lc_host_import_entry as *const () as usize;
    table[lib::MEMORY_GROW] = lc_memory_grow as *const () as usize;
    table[lib::MEMORY_SIZE] = lc_memory_size as *const () as usize;
    table[lib::MEMORY_COPY] = lc_memory_copy as *const () as usize;
    table[lib::MEMORY_FILL] = lc_memory_fill as *const () as usize;
    table[lib::MEMORY_INIT] = lc_memory_init as *const () as usize;
    table[lib::DATA_DROP] = lc_data_drop as *const () as usize;
    table[lib::TABLE_SIZE] = lc_table_size as *const () as usize;
    table[lib::TABLE_GROW] = lc_table_grow as *const () as usize;
    table[lib::TABLE_GET] = lc_table_get as *const () as usize;
    table[lib::TABLE_SET] = lc_table_set as *const () as usize;
    table[lib::TABLE_COPY] = lc_table_copy as *const () as usize;
    table[lib::TABLE_FILL] = lc_table_fill as *const () as usize;
    table[lib::TABLE_INIT] = lc_table_init as *const () as usize;
    table[lib::ELEM_DROP] = lc_elem_drop as *const () as usize;
    table[lib::ATOMIC_WAIT] = lc_atomic_wait_entry as *const () as usize;
    table[lib::ATOMIC_NOTIFY] = lc_atomic_notify as *const () as usize;
    table[lib::CHECK_DEADLINE] = lc_check_deadline_entry as *const () as usize;
    table[lib::EXN_THROW] = lc_exn_throw as *const () as usize;
    table[lib::EXN_SET_PENDING] = lc_exn_set_pending as *const () as usize;
    table[lib::EXN_RELEASE] = lc_exn_release as *const () as usize;
    table[lib::CALL_REF_RESOLVE] = lc_call_ref_resolve as *const () as usize;
    table[lib::GC_OP] = lc_gc_op_entry as *const () as usize;
    table[lib::GLOBAL_GET] = lc_global_get as *const () as usize;
    table[lib::GLOBAL_SET] = lc_global_set as *const () as usize;
    table[lib::SYNC_TABLES] = lc_sync_tables as *const () as usize;
    table
}

// ---------------------------------------------------------------------------
// Testes do backend JIT (módulos hand-encoded)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn leb_u(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        out.extend(leb_u(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    fn vec_of(items: &[Vec<u8>]) -> Vec<u8> {
        let mut out = leb_u(items.len() as u64);
        for item in items {
            out.extend_from_slice(item);
        }
        out
    }

    fn name(text: &str) -> Vec<u8> {
        let mut out = leb_u(text.len() as u64);
        out.extend_from_slice(text.as_bytes());
        out
    }

    fn func_type(params: &[u8], results: &[u8]) -> Vec<u8> {
        let mut out = vec![0x60];
        out.extend(leb_u(params.len() as u64));
        out.extend_from_slice(params);
        out.extend(leb_u(results.len() as u64));
        out.extend_from_slice(results);
        out
    }

    fn func_body(locals: &[(u32, u8)], code: &[u8]) -> Vec<u8> {
        let mut body = leb_u(locals.len() as u64);
        for (count, ty) in locals {
            body.extend(leb_u(u64::from(*count)));
            body.push(*ty);
        }
        body.extend_from_slice(code);
        body.push(0x0b);
        let mut out = leb_u(body.len() as u64);
        out.extend_from_slice(&body);
        out
    }

    fn export_entry(export_name: &str, kind: u8, index: u32) -> Vec<u8> {
        let mut out = name(export_name);
        out.push(kind);
        out.extend(leb_u(u64::from(index)));
        out
    }

    fn import_entry(module: &str, field: &str, kind: u8, desc: &[u8]) -> Vec<u8> {
        let mut out = name(module);
        out.extend(name(field));
        out.push(kind);
        out.extend_from_slice(desc);
        out
    }

    const I32: u8 = 0x7f;

    /// Módulo rico: import host, aritmética, loop, tabela/call_indirect,
    /// memória+data, global mutável, trap de divisão.
    /// Funcs: 0=env.inc(i32)->i32, 1=add, 2=call_inc, 3=div, 4=sum,
    /// 5=indirect(idx,arg), 6=bump, 7=load8(addr), 8=spin() (loop infinito)
    fn rich_module() -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        // Tipos: 0:(i32,i32)->i32 1:(i32)->i32 2:()->i32 3:()->()
        module.extend(section(
            1,
            &vec_of(&[
                func_type(&[I32, I32], &[I32]),
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
                func_type(&[], &[]),
            ]),
        ));
        module.extend(section(2, &vec_of(&[import_entry("env", "inc", 0, &[1])])));
        // Funções definidas: add, call_inc, div, sum, indirect, bump, load8, spin
        module.extend(section(
            3,
            &vec_of(&[
                vec![0],
                vec![1],
                vec![0],
                vec![1],
                vec![0],
                vec![2],
                vec![1],
                vec![3],
            ]),
        ));
        // Tabela funcref 4
        module.extend(section(4, &vec_of(&[vec![0x70, 0x00, 4]])));
        // Memória 1 página
        module.extend(section(5, &vec_of(&[vec![0x00, 1]])));
        // Global mut i32 = 41
        module.extend(section(6, &vec_of(&[vec![I32, 0x01, 0x41, 41, 0x0b]])));
        module.extend(section(
            7,
            &vec_of(&[
                export_entry("add", 0, 1),
                export_entry("call_inc", 0, 2),
                export_entry("div", 0, 3),
                export_entry("sum", 0, 4),
                export_entry("indirect", 0, 5),
                export_entry("bump", 0, 6),
                export_entry("load8", 0, 7),
                export_entry("spin", 0, 8),
                export_entry("memory", 2, 0),
                export_entry("g", 3, 0),
            ]),
        ));
        // Elem ativo tabela 0 offset 0: [call_inc(2), sum(4)]
        let mut elem = vec![0x00, 0x41, 0x00, 0x0b];
        elem.extend(vec_of(&[vec![2], vec![4]]));
        module.extend(section(9, &vec_of(&[elem])));
        // Código
        let add = func_body(&[], &[0x20, 0, 0x20, 1, 0x6a]);
        let call_inc = func_body(&[], &[0x20, 0, 0x10, 0]);
        let div = func_body(&[], &[0x20, 0, 0x20, 1, 0x6d]);
        // sum(n): acc=0; loop { if n==0 break; acc+=n; n-=1 } acc
        let mut sum_code = vec![0x41, 0, 0x21, 1]; // acc=0 (local1)
        sum_code.extend([0x03, 0x40]); // loop void
        sum_code.extend([0x20, 0, 0x45, 0x0d, 1]); // if n==0 br 1 (sai do loop via bloco implícito? usa br_if p/ fora)
                                                   // Na verdade br 1 dentro de loop sem bloco externo sai da função;
                                                   // envolve: trocamos por block+loop abaixo na montagem final.
        let _ = sum_code;
        let mut sum_code = vec![0x41, 0, 0x21, 1]; // acc = 0
        sum_code.extend([0x02, 0x40]); // block
        sum_code.extend([0x03, 0x40]); // loop
        sum_code.extend([0x20, 0, 0x45, 0x0d, 1]); // n==0 -> br block
        sum_code.extend([0x20, 1, 0x20, 0, 0x6a, 0x21, 1]); // acc += n
        sum_code.extend([0x20, 0, 0x41, 1, 0x6b, 0x21, 0]); // n -= 1
        sum_code.extend([0x0c, 0]); // br loop
        sum_code.extend([0x0b, 0x0b]); // end loop, end block
        sum_code.extend([0x20, 1]);
        let sum = func_body(&[(1, I32)], &sum_code);
        // indirect(idx, arg): arg; idx; call_indirect type1 table0
        let indirect = func_body(&[], &[0x20, 1, 0x20, 0, 0x11, 1, 0]);
        // bump: g += 1; g
        let bump = func_body(&[], &[0x23, 0, 0x41, 1, 0x6a, 0x24, 0, 0x23, 0]);
        // load8(addr): i32.load8_u offset 0
        let load8 = func_body(&[], &[0x20, 0, 0x2c, 0, 0]);
        // spin: loop { br 0 }
        let spin = func_body(&[], &[0x03, 0x40, 0x0c, 0, 0x0b]);
        module.extend(section(
            10,
            &vec_of(&[add, call_inc, div, sum, indirect, bump, load8, spin]),
        ));
        // Data ativo offset 16: "hello"
        let mut data = vec![0x00, 0x41, 16, 0x0b];
        data.extend(leb_u(5));
        data.extend_from_slice(b"hello");
        module.extend(section(11, &vec_of(&[data])));
        module
    }

    fn limits() -> JitLimits {
        JitLimits {
            max_memory_bytes: 512 * 1024 * 1024,
            max_table_elements: 4_000_000,
            max_recursion_depth: 256,
            call_deadline: Duration::from_secs(10),
            gc_heap_bytes: 128 * 1024 * 1024,
            max_pthreads: 32,
            pthread_deadline: Duration::from_secs(60),
            max_pthread_stack_bytes: 8 * 1024 * 1024,
        }
    }

    struct HostState {
        calls: i32,
        fail: bool,
    }

    unsafe extern "C" fn host_inc(
        host_ptr: *mut std::ffi::c_void,
        import_index: u32,
        args: *const [u8; 16],
        results: *mut [u8; 16],
    ) -> i32 {
        if import_index != 0 || host_ptr.is_null() {
            return 1;
        }
        // SAFETY: teste registra HostState vivo.
        let state = unsafe { &mut *(host_ptr as *mut HostState) };
        state.calls += 1;
        if state.fail {
            return 1;
        }
        // SAFETY: slots do stub (1 arg, 1 resultado i32).
        unsafe {
            let value = i32::from_le_bytes((&(*args))[..4].try_into().unwrap_or([0; 4]));
            (*results) = [0; 16];
            (&mut (*results))[..4].copy_from_slice(&(value + 1).to_le_bytes());
        }
        0
    }

    fn rich_instance(host: &mut HostState) -> JitInstance {
        let module = compile_module(&rich_module(), &limits(), None)
            .unwrap_or_else(|error| panic!("compile JIT falhou: {error}"));
        assert!(!module.cache_hit);
        JitInstance::instantiate(
            module,
            limits(),
            host as *mut HostState as *mut std::ffi::c_void,
            Some(host_inc),
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate JIT falhou: {error:?}"))
    }

    fn call_i32(instance: &mut JitInstance, func: usize, args: &[i32]) -> Result<i32, JitTrap> {
        let args: Vec<JitVal> = args.iter().map(|value| JitVal::I32(*value)).collect();
        let mut results = [JitVal::I32(0)];
        instance.call(
            func,
            &args,
            &mut results,
            Instant::now() + Duration::from_secs(10),
        )?;
        match results[0] {
            JitVal::I32(value) => Ok(value),
            other => panic!("resultado inesperado: {other:?}"),
        }
    }

    #[test]
    fn aritmetico_nativo_loop_tabela_global_memoria() {
        let mut host = HostState {
            calls: 0,
            fail: false,
        };
        let mut instance = rich_instance(&mut host);
        assert_eq!(call_i32(&mut instance, 1, &[20, 22]), Ok(42));
        assert_eq!(call_i32(&mut instance, 4, &[100]), Ok(5050));
        // call_indirect: tabela[0]=call_inc, tabela[1]=sum
        assert_eq!(call_i32(&mut instance, 5, &[0, 41]), Ok(42));
        assert_eq!(call_i32(&mut instance, 5, &[1, 10]), Ok(55));
        // global mutável
        assert_eq!(call_i32(&mut instance, 6, &[]), Ok(42));
        assert_eq!(call_i32(&mut instance, 6, &[]), Ok(43));
        assert_eq!(instance.global_value(0), Some(JitVal::I32(43)));
        // data segment na memória
        assert_eq!(call_i32(&mut instance, 7, &[16]), Ok(i32::from(b'h')));
        assert_eq!(&instance.memory_data(0).unwrap_or(&[])[16..21], b"hello");
    }

    #[test]
    fn import_host_chamado_de_wasm_nativo_e_erro_vira_trap() {
        let mut host = HostState {
            calls: 0,
            fail: false,
        };
        let mut instance = rich_instance(&mut host);
        assert_eq!(call_i32(&mut instance, 2, &[41]), Ok(42));
        assert_eq!(host.calls, 1);
        host.fail = true;
        instance.set_host(
            &mut host as *mut HostState as *mut std::ffi::c_void,
            Some(host_inc),
        );
        // Erro do host vira exceção estrangeira pendente: sem
        // handler, sai como JitTrap::Exception na fronteira.
        match call_i32(&mut instance, 2, &[41]) {
            Err(JitTrap::Exception(exn)) => exn_box_release(exn),
            other => panic!("esperado Exception, veio {other:?}"),
        }
        // Instância segue utilizável depois do trap.
        assert_eq!(call_i32(&mut instance, 1, &[1, 2]), Ok(3));
    }

    #[test]
    fn trap_vira_erro_nao_crash() {
        let mut host = HostState {
            calls: 0,
            fail: false,
        };
        let mut instance = rich_instance(&mut host);
        assert_eq!(
            call_i32(&mut instance, 3, &[1, 0]),
            Err(JitTrap::IntegerDivisionByZero)
        );
        assert_eq!(
            call_i32(&mut instance, 7, &[1_000_000]),
            Err(JitTrap::HeapOutOfBounds)
        );
        // call_indirect fora da tabela e p/ null
        assert_eq!(
            call_i32(&mut instance, 5, &[99, 1]),
            Err(JitTrap::TableOutOfBounds)
        );
        assert_eq!(
            call_i32(&mut instance, 5, &[3, 1]),
            Err(JitTrap::IndirectCallToNull)
        );
        assert_eq!(call_i32(&mut instance, 1, &[2, 3]), Ok(5));
    }

    #[test]
    fn deadline_mata_loop_infinito() {
        let mut host = HostState {
            calls: 0,
            fail: false,
        };
        let mut instance = rich_instance(&mut host);
        let started = Instant::now();
        let outcome = instance.call(8, &[], &mut [], Instant::now() + Duration::from_millis(200));
        assert_eq!(outcome, Err(JitTrap::Deadline));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn fallback_modulo_nao_elegivel() {
        // Tabela exportada -> fora do JIT (fallback wasmi).
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(4, &vec_of(&[vec![0x70, 0x00, 4]])));
        module.extend(section(7, &vec_of(&[export_entry("t", 1, 0)])));
        let outcome = compile_module(&module, &limits(), None);
        assert!(outcome.is_err(), "tabela exportada devia cair p/ fallback");
        // Memória importada compila (threads-spec); a
        // elegibilidade é da instanciação: import não-shared =
        // fallback wasmi lá, sem handle nenhum.
        let module = threads_module(&[0x00, 1], true);
        let compiled = compile_module(&module, &limits(), None)
            .unwrap_or_else(|error| panic!("memória importada devia compilar: {error}"));
        assert_eq!(compiled.info.num_imported_memories, 1);
        match JitInstance::instantiate(
            compiled,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        ) {
            Err(InstantiateError::Fallback(_)) => {}
            other => panic!(
                "import sem handle devia ser Fallback, veio {:?}",
                other.map(|_| ())
            ),
        }
        // Bytes inválidos -> fallback (wasmi dá o CompileError).
        assert!(compile_module(b"nao-e-wasm", &limits(), None).is_err());
    }

    #[test]
    fn cache_em_disco_hit_e_corrupcao_recompila() {
        let dir = std::env::temp_dir().join(format!(
            "tg-wasm-jit-test-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let bytes = rich_module();
        let first = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile: {error}"));
        assert!(!first.cache_hit);
        let second = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile cache: {error}"));
        assert!(second.cache_hit, "segunda compilação devia ser cache hit");
        // Executa a partir do cache.
        let mut host = HostState {
            calls: 0,
            fail: false,
        };
        let mut instance = JitInstance::instantiate(
            second,
            limits(),
            &mut host as *mut HostState as *mut std::ffi::c_void,
            Some(host_inc),
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate cache: {error:?}"));
        assert_eq!(call_i32(&mut instance, 1, &[40, 2]), Ok(42));
        drop(instance);
        drop(first);
        // Corrompe o arquivo: próxima compilação recompila e funciona.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .map(|read| read.flatten().collect())
            .unwrap_or_default();
        assert_eq!(entries.len(), 1);
        std::fs::write(entries[0].path(), b"lixo").unwrap_or(());
        let third = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile pós-corrupção: {error}"));
        assert!(!third.cache_hit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_quente_eh_executa_igual() {
        // Módulo EH final: tag (i32), f captura throw 42.
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend(section(
            1,
            &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[])]),
        ));
        bytes.extend(section(3, &vec_of(&[vec![0]])));
        bytes.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        bytes.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        bytes.extend(section(
            10,
            &vec_of(&[func_body(
                &[],
                &[
                    0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x41, 42, 0x08, 0x00, 0x0b, 0x0b,
                ],
            )]),
        ));
        let dir = std::env::temp_dir().join(format!(
            "tg-wasm-jit-eh-cache-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let first = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile EH: {error}"));
        assert!(!first.cache_hit);
        let second = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile EH cache: {error}"));
        assert!(second.cache_hit, "EH devia vir do cache quente");
        let mut instance = JitInstance::instantiate(
            second,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate EH cache: {error:?}"));
        assert_eq!(call_i32(&mut instance, 0, &[]), Ok(42));
        drop(instance);
        drop(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Módulo GC p/ stack map/cache: f aloca struct, mantém vivo
    /// em local através de outra alocação e lê o campo.
    fn gc_stackmap_module() -> Vec<u8> {
        // Tipos: 0 struct{mut i32} 1 ()->i32
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend(section(
            1,
            &vec_of(&[vec![0x5f, 0x01, I32, 0x01], func_type(&[], &[I32])]),
        ));
        bytes.extend(section(3, &vec_of(&[vec![1]])));
        bytes.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        // local (ref null 0): a=new(7); drop new(8); get a
        let mut body = vec![0x01, 0x01, 0x63, 0x00];
        body.extend([
            0x41, 7, 0xfb, 0x00, 0x00, 0x21, 0x00, 0x41, 8, 0xfb, 0x00, 0x00, 0x1a, 0x20, 0x00,
            0xfb, 0x02, 0x00, 0x00, 0x0b,
        ]);
        let mut code = leb_u(body.len() as u64);
        code.extend(body);
        bytes.extend(section(10, &vec_of(&[code])));
        bytes
    }

    #[test]
    fn gc_stack_map_raiz_viva_em_alocacao_e_cache_quente() {
        let bytes = gc_stackmap_module();
        let dir = std::env::temp_dir().join(format!(
            "tg-wasm-jit-gc-cache-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let first = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile GC: {error}"));
        assert!(!first.cache_hit);
        assert!(first.info.has_gc);
        // Stack maps reais do Cranelift: pelo menos um mapa com
        // raiz viva (o struct local através da 2ª alocação).
        assert!(
            first
                .stack_maps
                .iter()
                .any(|(_, _, roots)| !roots.is_empty()),
            "stack map sem raízes: {:?}",
            first.stack_maps
        );
        // Exato p/ este módulo: 1 safepoint com mapa (2ª alocação),
        // 1 raiz (o struct local vivo através dela).
        assert_eq!(first.stack_maps.len(), 1, "{:?}", first.stack_maps);
        assert_eq!(first.stack_maps[0].2.len(), 1, "{:?}", first.stack_maps);
        assert!(
            first.stack_maps[0].1 > 0,
            "span FP-SP: {:?}",
            first.stack_maps
        );
        let second = compile_module(&bytes, &limits(), Some(&dir))
            .unwrap_or_else(|error| panic!("compile GC cache: {error}"));
        assert!(second.cache_hit, "GC devia vir do cache quente");
        // Mapas serializados no cache idênticos aos da compilação.
        assert_eq!(second.stack_maps, first.stack_maps);
        let mut instance = JitInstance::instantiate(
            second,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate GC cache: {error:?}"));
        assert_eq!(call_i32(&mut instance, 0, &[]), Ok(7));
        // Raízes fora da stack enumeráveis (globais/tabelas/
        // internadas) + heap stats p/ o coletor da Fase 3.
        let (allocated, cap) = instance.gc_heap_stats();
        assert!(allocated > 0 && allocated <= cap);
        drop(instance);
        drop(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Módulo do coletor Fase 3 (hand-encoded). Tipos:
    /// 0 struct Node{mut i32, mut (ref null 0)} (rec-group)
    /// 1 struct Box{mut i32}  2 array mut (ref null 1)
    /// 3 array mut i32  4 (i32)->i32  5 ()->i32
    /// 6 ((ref null 1))->() tag  7 ()->()
    /// Globais: 0 mut (ref null 0), 1 mut (ref null 2).
    /// Tabela 0: (ref null 1) x4. Tag 0: payload (ref null 1).
    /// Funcs: 0 churn, 1 cycle, 2 list, 3 alive, 4 bigArray,
    /// 5 globalTable, 6 clearRoots, 7 exnPayload, 8 rec,
    /// 9 operand, 10 externChurn.
    fn gc_collector_module() -> Vec<u8> {
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x4e, 0x01, 0x5f, 0x02, I32, 0x01, 0x63, 0x00, 0x01],
                vec![0x5f, 0x01, I32, 0x01],
                vec![0x5e, 0x63, 0x01, 0x01],
                vec![0x5e, I32, 0x01],
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
                vec![0x60, 0x01, 0x63, 0x01, 0x00],
                func_type(&[], &[]),
                // 8: () -> ((ref null 1), (ref null exn)) catch_ref
                vec![0x60, 0x00, 0x02, 0x63, 0x01, 0x63, 0x69],
                // 9: () -> (ref null 1) catch
                vec![0x60, 0x00, 0x01, 0x63, 0x01],
            ]),
        ));
        m.extend(section(
            3,
            &vec_of(&[
                vec![4],
                vec![4],
                vec![4],
                vec![5],
                vec![4],
                vec![4],
                vec![4],
                vec![4],
                vec![4],
                vec![4],
                vec![4],
            ]),
        ));
        // Tabela (ref null 1), limits min 4.
        m.extend(section(4, &vec_of(&[vec![0x63, 0x01, 0x00, 0x04]])));
        m.extend(section(13, &vec_of(&[vec![0x00, 0x06]])));
        // Globais mutáveis null.
        m.extend(section(
            6,
            &vec_of(&[
                vec![0x63, 0x00, 0x01, 0xd0, 0x00, 0x0b],
                vec![0x63, 0x02, 0x01, 0xd0, 0x02, 0x0b],
            ]),
        ));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("churn", 0, 0),
                export_entry("cycle", 0, 1),
                export_entry("list", 0, 2),
                export_entry("alive", 0, 3),
                export_entry("bigArray", 0, 4),
                export_entry("globalTable", 0, 5),
                export_entry("clearRoots", 0, 6),
                export_entry("exnPayload", 0, 7),
                export_entry("rec", 0, 8),
                export_entry("operand", 0, 9),
                export_entry("externChurn", 0, 10),
            ]),
        ));
        // churn(n): acc=0; i=0; loop { if i>=n break;
        //   tmp=new Box(i); acc+=tmp.val; i+=1 } acc
        // Locais: 1=i, 2=acc, 3=tmp (ref null 1).
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]); // i>=n br block
        churn.extend([0x20, 1, 0xfb, 0x00, 0x01, 0x21, 3]); // tmp=new Box(i)
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x01, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        let churn = func_body_typed_gc(&[(2, &[I32]), (1, &[0x63, 0x01])], &churn);
        // cycle(n): a=new Node(10,null); b=new Node(20,a); a.next=b;
        // c=new Node(99,null); c.next=c; c=null (ciclo morto);
        // churn(n) drop; a.val + a.next.val + a.next.next.val = 40.
        // Locais: 1=a, 2=b, 3=c (ref null 0).
        let mut cycle = Vec::new();
        cycle.extend([0x41, 10, 0xd0, 0x00, 0xfb, 0x00, 0x00, 0x21, 1]);
        cycle.extend([0x41, 20, 0x20, 1, 0xfb, 0x00, 0x00, 0x21, 2]);
        cycle.extend([0x20, 1, 0x20, 2, 0xfb, 0x05, 0x00, 0x01]);
        cycle.extend([0x41, 99, 0xd0, 0x00, 0xfb, 0x00, 0x00, 0x21, 3]);
        cycle.extend([0x20, 3, 0x20, 3, 0xfb, 0x05, 0x00, 0x01]);
        cycle.extend([0xd0, 0x00, 0x21, 3]);
        cycle.extend([0x20, 0, 0x10, 0x00, 0x1a]); // churn(n) drop
        cycle.extend([0x20, 1, 0xfb, 0x02, 0x00, 0x00]);
        cycle.extend([
            0x20, 1, 0xfb, 0x02, 0x00, 0x01, 0xfb, 0x02, 0x00, 0x00, 0x6a,
        ]);
        cycle.extend([
            0x20, 1, 0xfb, 0x02, 0x00, 0x01, 0xfb, 0x02, 0x00, 0x01, 0xfb, 0x02, 0x00, 0x00, 0x6a,
        ]);
        let cycle = func_body_typed_gc(&[(3, &[0x63, 0x00])], &cycle);
        // list(n): head=null; i=0; loop { if i>=n break;
        //   head=new Node(i,head); i+=1 } soma da lista.
        // Locais: 1=i, 2=acc, 3=head, 4=cur (ref null 0).
        let mut list = vec![0x02, 0x40, 0x03, 0x40];
        list.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        list.extend([0x20, 1, 0x20, 3, 0xfb, 0x00, 0x00, 0x21, 3]);
        list.extend([0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b]);
        list.extend([0x20, 3, 0x21, 4, 0x02, 0x40, 0x03, 0x40]);
        list.extend([0x20, 4, 0xd1, 0x0d, 1]); // cur is_null br block
        list.extend([0x20, 2, 0x20, 4, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        list.extend([
            0x20, 4, 0xfb, 0x02, 0x00, 0x01, 0x21, 4, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        let list = func_body_typed_gc(&[(2, &[I32]), (2, &[0x63, 0x00])], &list);
        let alive = func_body(&[], &[0x41, 42]);
        // bigArray(n): arr=array.new_default i32[4096]; arr[0]=7;
        // arr[4095]=9; refs=array.new Box(5) x100; churn(n) drop;
        // refs[0].val=6; arr[0]+arr[4095]+len+refs[99].val = 7+9+4096+6.
        // Locais: 1=arr (ref null 3), 2=refs (ref null 2).
        let mut big = Vec::new();
        big.extend([0x41, 0x80, 0x20, 0xfb, 0x07, 0x03, 0x21, 1]); // 4096
        big.extend([0x20, 1, 0x41, 0, 0x41, 7, 0xfb, 0x0e, 0x03]);
        big.extend([0x20, 1, 0x41, 0xff, 0x1f, 0x41, 9, 0xfb, 0x0e, 0x03]); // 4095
        big.extend([
            0x41, 5, 0xfb, 0x00, 0x01, 0x41, 0xe4, 0x00, 0xfb, 0x06, 0x02, 0x21, 2,
        ]);
        big.extend([0x20, 0, 0x10, 0x00, 0x1a]);
        big.extend([
            0x20, 2, 0x41, 0, 0xfb, 0x0b, 0x02, 0x41, 6, 0xfb, 0x05, 0x01, 0x00,
        ]);
        big.extend([0x20, 1, 0x41, 0, 0xfb, 0x0b, 0x03]);
        big.extend([0x20, 1, 0x41, 0xff, 0x1f, 0xfb, 0x0b, 0x03, 0x6a]);
        big.extend([0x20, 1, 0xfb, 0x0f, 0x6a]);
        big.extend([
            0x20, 2, 0x41, 0xe3, 0x00, 0xfb, 0x0b, 0x02, 0xfb, 0x02, 0x01, 0x00, 0x6a,
        ]);
        let big = func_body_typed_gc(&[(1, &[0x63, 0x03]), (1, &[0x63, 0x02])], &big);
        // globalTable(n): g0=new Node(11,null); t[0]=new Box(13);
        // churn(n) drop; g0.val + t[0].val = 24.
        let mut gt = Vec::new();
        gt.extend([0x41, 11, 0xd0, 0x00, 0xfb, 0x00, 0x00, 0x24, 0x00]);
        gt.extend([0x41, 0, 0x41, 13, 0xfb, 0x00, 0x01, 0x26, 0x00]);
        gt.extend([0x20, 0, 0x10, 0x00, 0x1a]);
        gt.extend([0x23, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        gt.extend([0x41, 0, 0x25, 0x00, 0xfb, 0x02, 0x01, 0x00, 0x6a]);
        let gt = func_body(&[], &gt);
        // clearRoots(n): g0=null; t[0]=null; churn(n).
        let mut clear = Vec::new();
        clear.extend([0xd0, 0x00, 0x24, 0x00]);
        clear.extend([0x41, 0, 0xd0, 0x01, 0x26, 0x00]);
        clear.extend([0x20, 0, 0x10, 0x00]);
        let clear = func_body(&[], &clear);
        // exnPayload(n): throw Box(77); catch_ref -> e (exnref);
        // churn(n) drop (Box só alcançável pelo payload da caixa);
        // throw_ref e capturado -> payload.val = 77.
        // Locais: 1=e (ref null exn = 0x63 0x69? exn heap type
        // abstrato: (ref null exn) = 0x63 0x69).
        let mut exn = Vec::new();
        // block (ref null exn) { try_table (ref null exn)
        //   catch_ref tag0 -> label0 { throw Box(77) } }
        // local.set e; churn(n) drop;
        // block i32 { try_table i32 catch tag0 -> label0
        //   { throw_ref e } } struct.get val
        exn.extend([0x02, 0x08]); // block tipo 8
        exn.extend([0x1f, 0x08, 0x01, 0x01, 0x00, 0x00]);
        exn.extend([0x41, 0xcd, 0x00, 0xfb, 0x00, 0x01, 0x08, 0x00]);
        exn.extend([0x0b, 0x0b, 0x21, 1, 0x1a]); // e=exnref; drop payload
        exn.extend([0x20, 0, 0x10, 0x00, 0x1a]);
        exn.extend([0x02, 0x09, 0x1f, 0x09, 0x01, 0x00, 0x00, 0x00]);
        exn.extend([0x20, 1, 0x0a, 0x0b, 0x0b]);
        exn.extend([0xfb, 0x02, 0x01, 0x00]);
        let exn = func_body_typed_gc(&[(1, &[0x63, 0x69])], &exn);
        // rec(n): node=new Node(n,null); drop new Box(n);
        // n==0 ? node.val : node.val + rec(n-1).
        // Locais: 1=node (ref null 0).
        let mut rec = Vec::new();
        rec.extend([0x20, 0, 0xd0, 0x00, 0xfb, 0x00, 0x00, 0x21, 1]);
        rec.extend([0x20, 0, 0xfb, 0x00, 0x01, 0x1a]);
        rec.extend([0x20, 1, 0xfb, 0x02, 0x00, 0x00]);
        rec.extend([0x20, 0, 0x45, 0x04, I32, 0x41, 0, 0x05]);
        rec.extend([0x20, 0, 0x41, 1, 0x6b, 0x10, 0x08, 0x0b, 0x6a]);
        let rec = func_body_typed_gc(&[(1, &[0x63, 0x00])], &rec);
        // operand(n): Box(30) fica na pilha de operandos através
        // de churn(n); resultado descartado; get val = 30.
        let mut operand = Vec::new();
        operand.extend([0x41, 30, 0xfb, 0x00, 0x01]);
        operand.extend([0x20, 0, 0x10, 0x00, 0x1a]);
        operand.extend([0xfb, 0x02, 0x01, 0x00]);
        let operand = func_body(&[], &operand);
        // externChurn(n): i31 -> any.convert_extern não aloca;
        // externref de ref.null extern convertido e guardado em
        // global? Usa: e = any.convert_extern(ref.null extern)
        // (null, sem caixa) + churn; devolve churn. Caixa extern
        // de verdade é provada no teste JS (externref real).
        let mut ext = Vec::new();
        ext.extend([0xd0, 0x6f, 0xfb, 0x1a, 0x1a]); // any.convert_extern drop
        ext.extend([0x20, 0, 0x10, 0x00]);
        let ext = func_body(&[], &ext);
        m.extend(section(
            10,
            &vec_of(&[
                churn, cycle, list, alive, big, gt, clear, exn, rec, operand, ext,
            ]),
        ));
        m
    }

    /// func_body com locais de tipo composto (ref null N etc).
    fn func_body_typed_gc(locals: &[(u32, &[u8])], code: &[u8]) -> Vec<u8> {
        let mut body = leb_u(locals.len() as u64);
        for (count, ty) in locals {
            body.extend(leb_u(u64::from(*count)));
            body.extend_from_slice(ty);
        }
        body.extend_from_slice(code);
        body.push(0x0b);
        let mut out = leb_u(body.len() as u64);
        out.extend_from_slice(&body);
        out
    }

    fn gc_collector_instance(cap: usize) -> JitInstance {
        let module = compile_module(&gc_collector_module(), &limits(), None)
            .unwrap_or_else(|error| panic!("compile coletor: {error}"));
        let small = JitLimits {
            gc_heap_bytes: cap,
            ..limits()
        };
        JitInstance::instantiate(
            module,
            small,
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate coletor: {error:?}"))
    }

    #[test]
    fn gc_coletor_lixo_alem_do_cap_sem_trapar() {
        // Cap 64 KiB; churn(200_000) aloca ~6,4 MiB de Box
        // descartáveis: na Fase 1 trapava OOM; agora coleta.
        let mut instance = gc_collector_instance(64 * 1024);
        let n = 200_000i32;
        let expected = (0..n).fold(0i32, |acc, i| acc.wrapping_add(i));
        assert_eq!(call_i32(&mut instance, 0, &[n]), Ok(expected));
        let stats = instance.gc_stats();
        assert!(stats.collections > 0, "sem coleta: {stats:?}");
        assert!(
            stats.collected_objects > 100_000,
            "coletou pouco: {stats:?}"
        );
        assert!(
            stats.reserved_bytes <= 64 * 1024,
            "reserva acima do cap: {stats:?}"
        );
        assert!(
            stats.live_bytes <= 64 * 1024,
            "vivo acima do cap: {stats:?}"
        );
    }

    #[test]
    fn gc_coletor_ciclo_vivo_e_morto_array_global_tabela_exn() {
        let mut instance = gc_collector_instance(64 * 1024);
        // Ciclo vivo íntegro através de coletas; ciclo morto some.
        assert_eq!(call_i32(&mut instance, 1, &[50_000]), Ok(40));
        instance.gc_collect_now();
        let after_cycle = instance.gc_stats();
        assert!(
            after_cycle.live_objects <= 2,
            "ciclo morto não coletado: {after_cycle:?}"
        );
        // Array grande vivo + array de refs (identidade) + lixo.
        let big = call_i32(&mut instance, 4, &[50_000]);
        assert_eq!(big, Ok(4118), "stats: {:?}", instance.gc_stats());
        // Global + tabela como raízes.
        assert_eq!(call_i32(&mut instance, 5, &[50_000]), Ok(24));
        instance.gc_collect_now();
        let rooted = instance.gc_stats();
        assert!(rooted.live_objects >= 2, "raízes sumiram: {rooted:?}");
        // Limpar raízes + churn: objetos coletados.
        call_i32(&mut instance, 6, &[50_000]).expect("clearRoots");
        instance.gc_collect_now();
        let cleared = instance.gc_stats();
        assert!(
            cleared.live_objects < rooted.live_objects,
            "limpar raiz não liberou: {rooted:?} -> {cleared:?}"
        );
        // Payload de exceção como única raiz durante churn.
        assert_eq!(call_i32(&mut instance, 7, &[50_000]), Ok(77));
        // Raízes em frames recursivos profundos (walk completo).
        let depth = 200i32;
        let expected = (0..=depth).sum::<i32>();
        assert_eq!(call_i32(&mut instance, 8, &[depth]), Ok(expected));
        // Raiz na pilha de operandos através de chamada que coleta.
        assert_eq!(call_i32(&mut instance, 9, &[50_000]), Ok(30));
    }

    #[test]
    fn gc_coletor_vivo_acima_do_cap_trapa_oom_limpo() {
        let mut instance = gc_collector_instance(64 * 1024);
        // Lista viva de 1.000 nós cabe e soma exato.
        assert_eq!(
            call_i32(&mut instance, 2, &[1_000]),
            Ok((0..1_000).sum::<i32>())
        );
        // Lista viva muito acima do cap: OOM limpo (não deadline).
        assert_eq!(
            call_i32(&mut instance, 2, &[100_000]),
            Err(JitTrap::GcOutOfMemory)
        );
        // Contexto vivo e heap íntegro depois do trap.
        assert_eq!(call_i32(&mut instance, 3, &[]), Ok(42));
        assert_eq!(call_i32(&mut instance, 0, &[1_000]), Ok((0..1_000).sum()));
        let stats = instance.gc_stats();
        assert!(stats.reserved_bytes <= 64 * 1024, "{stats:?}");
    }

    #[test]
    fn gc_coletor_pthread_heap_compartilhado() {
        // Fase 2a: clone pthread compartilha o heap GC da
        // família (cap único): churn além do cap no clone coleta
        // no heap comum e o pai vê as mesmas stats.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[vec![0x5f, 0x01, I32, 0x01], func_type(&[I32], &[I32])]),
        ));
        m.extend(section(3, &vec_of(&[vec![1]])));
        // Memória shared min 1 max 2 (pthread exige shared).
        m.extend(section(5, &vec_of(&[vec![0x03, 1, 2]])));
        m.extend(section(7, &vec_of(&[export_entry("churn", 0, 0)])));
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xfb, 0x00, 0x00, 0x21, 3]);
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        m.extend(section(
            10,
            &vec_of(&[func_body_typed_gc(
                &[(2, &[I32]), (1, &[0x63, 0x00])],
                &churn,
            )]),
        ));
        let module = compile_module(&m, &limits(), None)
            .unwrap_or_else(|error| panic!("compile pthread GC: {error}"));
        let small = JitLimits {
            gc_heap_bytes: 64 * 1024,
            ..limits()
        };
        let mut parent = JitInstance::instantiate(
            module,
            small,
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate pthread GC: {error:?}"));
        let mut clone = parent
            .clone_for_pthread(std::ptr::null_mut(), None)
            .unwrap_or_else(|error| panic!("clone pthread GC: {error}"));
        let join = std::thread::spawn(move || {
            let n = 100_000i32;
            let expected = (0..n).fold(0i32, |acc, i| acc.wrapping_add(i));
            let result = call_i32(&mut clone, 0, &[n]);
            (result, expected, clone.gc_stats())
        });
        let (result, expected, stats) = join.join().expect("thread clone GC");
        assert_eq!(result, Ok(expected));
        assert!(stats.collections > 0, "clone não coletou: {stats:?}");
        assert!(stats.reserved_bytes <= 64 * 1024, "{stats:?}");
        // Mesmo heap: pai vê as coletas do clone.
        assert_eq!(parent.gc_stats().collections, stats.collections);
        assert!(parent.gc_stats().collections > 0);
    }

    #[test]
    fn gc_objeto_cruza_pthread_e_churn_concorrente() {
        // Fase 2a: objeto criado no pai via global exportado
        // (compartilhado) é lido/mutado no clone pthread; objeto
        // criado no clone é lido no pai; churn concorrente dos
        // dois lados além do cap termina exato com STW
        // cooperativo (sem corrupção/UAF).
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![1], vec![1], vec![2], vec![2]])));
        m.extend(section(5, &vec_of(&[vec![0x03, 1, 2]])));
        // Global 0: (ref null 0) mut, exportado = compartilhado.
        m.extend(section(
            6,
            &vec_of(&[vec![0x63, 0x00, 0x01, 0xd0, 0x00, 0x0b]]),
        ));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("churn", 0, 0),
                export_entry("make", 0, 1),
                export_entry("bump", 0, 2),
                export_entry("read", 0, 3),
                export_entry("g", 3, 0),
            ]),
        ));
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xfb, 0x00, 0x00, 0x21, 3]);
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        // make(v): g = new Box(v); return v
        let make = vec![0x20, 0, 0xfb, 0x00, 0x00, 0x24, 0x00, 0x20, 0];
        // bump(): g.v += 1; return g.v (locais 0:ref, 1:i32)
        let bump = vec![
            0x23, 0x00, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x02, 0x00, 0x00, 0x41, 1, 0x6a, 0x21, 0x01,
            0x20, 0x00, 0x20, 0x01, 0xfb, 0x05, 0x00, 0x00, 0x20, 0x01,
        ];
        // read(): return g.v
        let read = vec![0x23, 0x00, 0xfb, 0x02, 0x00, 0x00];
        m.extend(section(
            10,
            &vec_of(&[
                func_body_typed_gc(&[(2, &[I32]), (1, &[0x63, 0x00])], &churn),
                func_body_typed_gc(&[], &make),
                func_body_typed_gc(&[(1, &[0x63, 0x00]), (1, &[I32])], &bump),
                func_body_typed_gc(&[], &read),
            ]),
        ));
        let module = compile_module(&m, &limits(), None)
            .unwrap_or_else(|error| panic!("compile cross-thread GC: {error}"));
        let small = JitLimits {
            gc_heap_bytes: 64 * 1024,
            ..limits()
        };
        let mut parent = JitInstance::instantiate(
            module,
            small,
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate cross-thread GC: {error:?}"));
        assert_eq!(call_i32(&mut parent, 1, &[41]), Ok(41));
        let mut clone = parent
            .clone_for_pthread(std::ptr::null_mut(), None)
            .unwrap_or_else(|error| panic!("clone cross-thread GC: {error}"));
        let join = std::thread::spawn(move || {
            // Lê/muta objeto do pai, churn além do cap, muta de
            // novo (objeto sobrevive a coletas dos dois lados).
            let first = call_i32(&mut clone, 2, &[]);
            let n = 100_000i32;
            let churned = call_i32(&mut clone, 0, &[n]);
            let second = call_i32(&mut clone, 2, &[]);
            (first, churned, second, clone.gc_stats())
        });
        // Churn concorrente no pai enquanto o clone trabalha.
        let n = 100_000i32;
        let expected = (0..n).fold(0i32, |acc, i| acc.wrapping_add(i));
        assert_eq!(call_i32(&mut parent, 0, &[n]), Ok(expected));
        let (first, churned, second, stats) = join.join().expect("thread clone GC");
        assert_eq!(first, Ok(42));
        assert_eq!(churned, Ok(expected));
        assert_eq!(second, Ok(43));
        assert_eq!(call_i32(&mut parent, 3, &[]), Ok(43));
        assert!(stats.collections > 0, "sem coleta: {stats:?}");
        assert!(stats.reserved_bytes <= 64 * 1024, "{stats:?}");
        // Objeto criado no clone, lido/mutado no pai.
        let mut clone2 = parent
            .clone_for_pthread(std::ptr::null_mut(), None)
            .unwrap_or_else(|error| panic!("clone2 cross-thread GC: {error}"));
        let join2 = std::thread::spawn(move || call_i32(&mut clone2, 1, &[99]));
        assert_eq!(join2.join().expect("thread clone2 GC"), Ok(99));
        assert_eq!(call_i32(&mut parent, 3, &[]), Ok(99));
        assert_eq!(call_i32(&mut parent, 2, &[]), Ok(100));
    }

    #[test]
    fn gc_compactacao_fragmentacao_programa_nao_oom() {
        // Fase 2b em programa: vivos pequenos intercalados com
        // grandes mortos; vivo total + array enorme < cap, mas
        // nenhum buraco/tail comporta o enorme sem compactar.
        // Tipos: 0 Box{mut i32}, 1 array mut i32,
        // 2 array mut (ref null 0), 3 array mut (ref null 1),
        // 4 func(i32)->i32.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                vec![0x5e, I32, 0x01],
                vec![0x5e, 0x63, 0x00, 0x01],
                vec![0x5e, 0x63, 0x01, 0x01],
                func_type(&[I32], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![4]])));
        // Globais 0:(ref null 2), 1:(ref null 3), 2:(ref null 1).
        m.extend(section(
            6,
            &vec_of(&[
                vec![0x63, 0x02, 0x01, 0xd0, 0x02, 0x0b],
                vec![0x63, 0x03, 0x01, 0xd0, 0x03, 0x0b],
                vec![0x63, 0x01, 0x01, 0xd0, 0x01, 0x0b],
            ]),
        ));
        m.extend(section(7, &vec_of(&[export_entry("frag", 0, 0)])));
        // Locais: 1:i, 2:sum, 3:refs, 4:bigs, 5:huge.
        let mut body = vec![
            0x20, 0, 0xfb, 0x07, 0x02, 0x22, 3, 0x24, 0, // refs=new_default(n); g0=refs
            0x20, 0, 0xfb, 0x07, 0x03, 0x22, 4, 0x24, 1, // bigs=new_default(n); g1=bigs
        ];
        // loop fill: refs[i]=Box(i); bigs[i]=array.new(0,384)
        body.extend([0x02, 0x40, 0x03, 0x40]);
        body.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        body.extend([
            0x20, 3, 0x20, 1, 0x20, 1, 0xfb, 0x00, 0x00, 0xfb, 0x0e, 0x02,
        ]);
        body.extend([
            0x20, 4, 0x20, 1, 0x41, 0, 0x41, 0x80, 0x03, 0xfb, 0x06, 0x01, 0xfb, 0x0e, 0x03,
        ]);
        body.extend([0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b]);
        // i=0; loop clear: bigs[i]=null
        body.extend([0x41, 0, 0x21, 1, 0x02, 0x40, 0x03, 0x40]);
        body.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        body.extend([0x20, 4, 0x20, 1, 0xd0, 0x01, 0xfb, 0x0e, 0x03]);
        body.extend([0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b]);
        // huge = array.new(0, 4096); g2 = huge
        body.extend([
            0x41, 0, 0x41, 0x80, 0x20, 0xfb, 0x06, 0x01, 0x22, 5, 0x24, 2,
        ]);
        // i=0; loop sum += refs[i].v
        body.extend([0x41, 0, 0x21, 1, 0x02, 0x40, 0x03, 0x40]);
        body.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        body.extend([
            0x20, 2, 0x20, 3, 0x20, 1, 0xfb, 0x0b, 0x02, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2,
        ]);
        body.extend([0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b]);
        // return sum + array.len(huge)
        body.extend([0x20, 2, 0x20, 5, 0xfb, 0x0f, 0x6a]);
        m.extend(section(
            10,
            &vec_of(&[func_body_typed_gc(
                &[
                    (2, &[I32]),
                    (1, &[0x63, 0x02]),
                    (1, &[0x63, 0x03]),
                    (1, &[0x63, 0x01]),
                ],
                &body,
            )]),
        ));
        let module = compile_module(&m, &limits(), None)
            .unwrap_or_else(|error| panic!("compile frag GC: {error}"));
        let small = JitLimits {
            gc_heap_bytes: 64 * 1024,
            ..limits()
        };
        let mut instance = JitInstance::instantiate(
            module,
            small,
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate frag GC: {error:?}"));
        // sum(0..32)=496 + 4096.
        assert_eq!(call_i32(&mut instance, 0, &[32]), Ok(496 + 4096));
        let stats = instance.gc_stats();
        assert!(stats.compactions > 0, "sem compactação: {stats:?}");
        assert!(stats.moved_objects > 0, "nada moveu: {stats:?}");
        assert!(stats.reserved_bytes <= 64 * 1024, "{stats:?}");
    }

    #[test]
    #[ignore = "benchmark manual"]
    fn bench_gc_coleta_pausa() {
        // Pausa de coleta medida via GcStats: churn 1M structs
        // descartáveis cap 1 MiB + grafo vivo de 10 mil nós.
        let mut instance = gc_collector_instance(1024 * 1024);
        let started = std::time::Instant::now();
        let result = call_i32(&mut instance, 0, &[1_000_000]);
        let elapsed = started.elapsed();
        let stats = instance.gc_stats();
        eprintln!(
            "churn_1m_cap1mib: {elapsed:?} result={result:?} collections={} collected={} total_pause={:?} max_pause={:?}",
            stats.collections,
            stats.collected_objects,
            std::time::Duration::from_nanos(stats.total_pause_ns),
            std::time::Duration::from_nanos(stats.max_pause_ns),
        );
        // Lista viva crescendo até 10 mil nós (~400 KiB):
        // coletas durante a construção marcam o grafo vivo.
        let mut instance = gc_collector_instance(1024 * 1024);
        let started = std::time::Instant::now();
        let result = call_i32(&mut instance, 2, &[10_000]);
        let elapsed = started.elapsed();
        let stats = instance.gc_stats();
        eprintln!(
            "list_10k_viva_cap1mib: {elapsed:?} result={result:?} collections={} live={} total_pause={:?} max_pause={:?}",
            stats.collections,
            stats.live_objects,
            std::time::Duration::from_nanos(stats.total_pause_ns),
            std::time::Duration::from_nanos(stats.max_pause_ns),
        );
        assert_eq!(result, Ok(49_995_000));
    }

    // --- Threads-spec: memória shared + wait/notify ---
    // Funcs do módulo: 0 inc_loop(i32), 1 load32(i32)->i32,
    // 2 store32(i32,i32), 3 wait32(i32,i32,i64)->i32,
    // 4 notify(i32,i32)->i32, 5 grow(i32)->i32, 6 size()->i32,
    // 7 load8(i32)->i32, 8 store8(i32,i32), 9 wait64(i32,i64,i64)->i32.
    const I64: u8 = 0x7e;

    /// Módulo threads com memória `desc` importada de env.memory
    /// (desc = limits) ou definida (desc = limits na seção 5).
    fn threads_module(desc: &[u8], imported: bool) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        // Tipos: 0:(i32,i32)->i32 1:(i32)->i32 2:(i32)->()
        // 3:()->i32 4:(i32,i32,i64)->i32 5:(i32,i64,i64)->i32
        // 6:(i32,i32)->()
        module.extend(section(
            1,
            &vec_of(&[
                func_type(&[I32, I32], &[I32]),
                func_type(&[I32], &[I32]),
                func_type(&[I32], &[]),
                func_type(&[], &[I32]),
                func_type(&[I32, I32, I64], &[I32]),
                func_type(&[I32, I64, I64], &[I32]),
                func_type(&[I32, I32], &[]),
            ]),
        ));
        if imported {
            module.extend(section(
                2,
                &vec_of(&[import_entry("env", "memory", 2, desc)]),
            ));
        }
        module.extend(section(
            3,
            &vec_of(&[
                vec![2],
                vec![1],
                vec![6],
                vec![4],
                vec![0],
                vec![1],
                vec![3],
                vec![1],
                vec![6],
                vec![5],
            ]),
        ));
        if !imported {
            module.extend(section(5, &vec_of(&[desc.to_vec()])));
        }
        module.extend(section(7, &vec_of(&[export_entry("memory", 2, 0)])));
        // inc_loop(n): block { loop { br_if n==0; [0]+=1 atômico;
        // n-=1; br loop } }
        let inc_loop = func_body(
            &[],
            &[
                0x02, 0x40, 0x03, 0x40, 0x20, 0, 0x45, 0x0d, 1, 0x41, 0, 0x41, 1, 0xfe, 0x1e, 0x02,
                0x00, 0x1a, 0x20, 0, 0x41, 1, 0x6b, 0x21, 0, 0x0c, 0, 0x0b, 0x0b,
            ],
        );
        let load32 = func_body(&[], &[0x20, 0, 0xfe, 0x10, 0x02, 0x00]);
        let store32 = func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x17, 0x02, 0x00]);
        let wait32 = func_body(&[], &[0x20, 0, 0x20, 1, 0x20, 2, 0xfe, 0x01, 0x02, 0x00]);
        let notify = func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x00, 0x02, 0x00]);
        let grow = func_body(&[], &[0x20, 0, 0x40, 0x00]);
        let size = func_body(&[], &[0x3f, 0x00]);
        let load8 = func_body(&[], &[0x20, 0, 0x2c, 0x00, 0x00]);
        let store8 = func_body(&[], &[0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00]);
        let wait64 = func_body(&[], &[0x20, 0, 0x20, 1, 0x20, 2, 0xfe, 0x02, 0x03, 0x00]);
        module.extend(section(
            10,
            &vec_of(&[
                inc_loop, load32, store32, wait32, notify, grow, size, load8, store8, wait64,
            ]),
        ));
        module
    }

    /// limits shared min 1 max 2 (flags 0x03 = has-max|shared).
    const SHARED_1_2: &[u8] = &[0x03, 1, 2];

    fn threads_instance(module: &Arc<JitModule>, handle: &Arc<SharedMemory>) -> JitInstance {
        JitInstance::instantiate(
            Arc::clone(module),
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            std::slice::from_ref(&ImportedMemory::Shared(Arc::clone(handle))),
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate threads: {error:?}"))
    }

    fn call_vals(
        instance: &mut JitInstance,
        func: usize,
        args: &[JitVal],
        deadline: Instant,
    ) -> Result<Vec<JitVal>, JitTrap> {
        let results_len = instance
            .state
            .module
            .info
            .func_sig(func)
            .map(|sig| sig.results.len())
            .unwrap_or(0);
        let mut results = vec![JitVal::I32(0); results_len];
        instance.call(func, args, &mut results, deadline)?;
        Ok(results)
    }

    fn call_deadline() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    #[test]
    fn threads_contador_atomico_duas_instancias() {
        // Instância pode migrar p/ a thread do Worker.
        fn assert_send<T: Send>() {}
        assert_send::<JitInstance>();
        assert_send::<Arc<SharedMemory>>();
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        assert_eq!(module.info.num_imported_memories, 1);
        assert!(module.info.memories[0].shared && module.info.memories[0].imported);
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut joins = Vec::new();
        for _ in 0..2 {
            let module = Arc::clone(&module);
            let handle = Arc::clone(&handle);
            let barrier = Arc::clone(&barrier);
            joins.push(std::thread::spawn(move || {
                let mut instance = threads_instance(&module, &handle);
                barrier.wait();
                call_vals(&mut instance, 0, &[JitVal::I32(100_000)], call_deadline())
                    .expect("inc_loop");
            }));
        }
        barrier.wait();
        for join in joins {
            join.join().expect("thread contadora");
        }
        let mut instance = threads_instance(&module, &handle);
        assert_eq!(
            call_vals(&mut instance, 1, &[JitVal::I32(0)], call_deadline()),
            Ok(vec![JitVal::I32(200_000)])
        );
        assert!(instance.memory_shared(0));
        assert_eq!(instance.memory_pages(0), Some(1));
    }

    #[test]
    fn threads_wait_notify_entre_instancias() {
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let waiter_module = Arc::clone(&module);
        let waiter_handle = Arc::clone(&handle);
        let waiter = std::thread::spawn(move || {
            set_can_block(true);
            let mut instance = threads_instance(&waiter_module, &waiter_handle);
            // Espera infinita em [0]==0; notify WASM acorda.
            call_vals(
                &mut instance,
                3,
                &[JitVal::I32(0), JitVal::I32(0), JitVal::I64(-1)],
                call_deadline(),
            )
        });
        let mut instance = threads_instance(&module, &handle);
        // Notify antes do enqueue acorda 0: repetir até acordar 1
        // é determinístico (o waiter acaba enfileirando).
        let mut woken = Ok(vec![JitVal::I32(0)]);
        while woken == Ok(vec![JitVal::I32(0)]) {
            woken = call_vals(
                &mut instance,
                4,
                &[JitVal::I32(0), JitVal::I32(1)],
                call_deadline(),
            );
            std::thread::yield_now();
        }
        assert_eq!(woken, Ok(vec![JitVal::I32(1)]));
        assert_eq!(
            waiter.join().expect("waiter"),
            Ok(vec![JitVal::I32(0)]),
            "wait devia devolver 0 (ok)"
        );
    }

    #[test]
    fn threads_notify_acorda_so_n() {
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let mut waiters = Vec::new();
        for _ in 0..2 {
            let module = Arc::clone(&module);
            let handle = Arc::clone(&handle);
            waiters.push(std::thread::spawn(move || {
                set_can_block(true);
                let mut instance = threads_instance(&module, &handle);
                // Timeout generoso só como teto: quem não for
                // acordado devolve 2 (timed-out) após 1,5 s.
                call_vals(
                    &mut instance,
                    3,
                    &[JitVal::I32(0), JitVal::I32(0), JitVal::I64(1_500_000_000)],
                    call_deadline(),
                )
            }));
        }
        let mut instance = threads_instance(&module, &handle);
        let mut woken = Ok(vec![JitVal::I32(0)]);
        while woken == Ok(vec![JitVal::I32(0)]) {
            woken = call_vals(
                &mut instance,
                4,
                &[JitVal::I32(0), JitVal::I32(1)],
                call_deadline(),
            );
            std::thread::yield_now();
        }
        // Um único notify(1) acordou exatamente 1.
        assert_eq!(woken, Ok(vec![JitVal::I32(1)]));
        let mut results: Vec<i32> = waiters
            .into_iter()
            .map(|waiter| match waiter.join().expect("waiter") {
                Ok(values) => match values[..] {
                    [JitVal::I32(value)] => value,
                    _ => panic!("wait inesperado: {values:?}"),
                },
                other => panic!("wait inesperado: {other:?}"),
            })
            .collect();
        results.sort_unstable();
        assert_eq!(results, vec![0, 2], "um ok, um timed-out");
    }

    #[test]
    fn threads_grow_visivel_na_outra_instancia() {
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let mut a = threads_instance(&module, &handle);
        let mut b = threads_instance(&module, &handle);
        assert_eq!(
            call_vals(&mut b, 6, &[], call_deadline()),
            Ok(vec![JitVal::I32(1)])
        );
        // Acesso à página 2 antes do grow: trap de bounds (bound
        // atômico atual = 1 página).
        assert_eq!(
            call_vals(&mut b, 1, &[JitVal::I32(65_536)], call_deadline()),
            Err(JitTrap::HeapOutOfBounds)
        );
        // Grow numa instância...
        assert_eq!(
            call_vals(&mut a, 5, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(1)]),
            "grow devolve páginas antigas"
        );
        // ...visível na outra sem reinstanciar: size e acesso.
        assert_eq!(
            call_vals(&mut b, 6, &[], call_deadline()),
            Ok(vec![JitVal::I32(2)])
        );
        call_vals(
            &mut b,
            8,
            &[JitVal::I32(65_536), JitVal::I32(0x5a)],
            call_deadline(),
        )
        .expect("store8 página nova");
        assert_eq!(
            call_vals(&mut a, 7, &[JitVal::I32(65_536)], call_deadline()),
            Ok(vec![JitVal::I32(0x5a)])
        );
        assert_eq!(
            call_vals(&mut b, 1, &[JitVal::I32(65_536)], call_deadline()),
            Ok(vec![JitVal::I32(0x5a)])
        );
        // Além do maximum: -1 nas duas, tamanho intacto.
        assert_eq!(
            call_vals(&mut a, 5, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(-1)])
        );
        assert_eq!(
            call_vals(&mut b, 5, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(-1)])
        );
        assert_eq!(handle.pages(), 2);
        assert_eq!(handle.sab().byte_length(), 131_072);
    }

    #[test]
    fn threads_wait_timeout_not_equal_main_thread_e_deadline() {
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let mut instance = threads_instance(&module, &handle);
        // Main thread (default): wait trapa, mesmo not-equal.
        set_can_block(false);
        assert_eq!(
            call_vals(
                &mut instance,
                3,
                &[JitVal::I32(0), JitVal::I32(0), JitVal::I64(-1)],
                call_deadline(),
            ),
            Err(JitTrap::AtomicWaitMainThread)
        );
        assert_eq!(
            JitTrap::AtomicWaitMainThread.message(),
            "trap: AtomicWaitMainThread (memory.atomic.wait cannot block on the main thread)"
        );
        // Thread que pode bloquear: not-equal e timeout.
        let thread_module = Arc::clone(&module);
        let thread_handle = Arc::clone(&handle);
        let outcome = std::thread::spawn(move || {
            set_can_block(true);
            let mut instance = threads_instance(&thread_module, &thread_handle);
            let not_equal = call_vals(
                &mut instance,
                3,
                &[JitVal::I32(0), JitVal::I32(7), JitVal::I64(-1)],
                call_deadline(),
            );
            let timed_out = call_vals(
                &mut instance,
                3,
                &[JitVal::I32(0), JitVal::I32(0), JitVal::I64(30_000_000)],
                call_deadline(),
            );
            let not_equal64 = call_vals(
                &mut instance,
                9,
                &[JitVal::I32(8), JitVal::I64(1), JitVal::I64(-1)],
                call_deadline(),
            );
            // Deadline da chamada limita wait infinito: trap
            // Deadline, não bloqueio eterno nem timed-out.
            let started = Instant::now();
            let deadline = call_vals(
                &mut instance,
                3,
                &[JitVal::I32(0), JitVal::I32(0), JitVal::I64(-1)],
                Instant::now() + Duration::from_millis(250),
            );
            (
                not_equal,
                timed_out,
                not_equal64,
                deadline,
                started.elapsed(),
            )
        })
        .join()
        .expect("thread wait");
        assert_eq!(outcome.0, Ok(vec![JitVal::I32(1)]), "not-equal");
        assert_eq!(outcome.1, Ok(vec![JitVal::I32(2)]), "timed-out");
        assert_eq!(outcome.2, Ok(vec![JitVal::I32(1)]), "wait64 not-equal");
        assert_eq!(outcome.3, Err(JitTrap::Deadline));
        assert!(
            outcome.4 < Duration::from_secs(5),
            "deadline demorou {:?}",
            outcome.4
        );
    }

    #[test]
    fn threads_wait_notify_oob_e_alinhamento() {
        let module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile threads: {error}"));
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let mut instance = threads_instance(&module, &handle);
        set_can_block(true);
        // Desalinhado: trap HeapMisaligned (wait e notify).
        assert_eq!(
            call_vals(
                &mut instance,
                3,
                &[JitVal::I32(2), JitVal::I32(0), JitVal::I64(0)],
                call_deadline(),
            ),
            Err(JitTrap::HeapMisaligned)
        );
        assert_eq!(
            call_vals(
                &mut instance,
                4,
                &[JitVal::I32(2), JitVal::I32(1)],
                call_deadline(),
            ),
            Err(JitTrap::HeapMisaligned)
        );
        // wait64 desalinhado p/ 8.
        assert_eq!(
            call_vals(
                &mut instance,
                9,
                &[JitVal::I32(4), JitVal::I64(0), JitVal::I64(0)],
                call_deadline(),
            ),
            Err(JitTrap::HeapMisaligned)
        );
        // Fora da memória atual (1 página): trap HeapOutOfBounds.
        assert_eq!(
            call_vals(
                &mut instance,
                3,
                &[JitVal::I32(65_536), JitVal::I32(0), JitVal::I64(0)],
                call_deadline(),
            ),
            Err(JitTrap::HeapOutOfBounds)
        );
        assert_eq!(
            call_vals(
                &mut instance,
                4,
                &[JitVal::I32(65_536), JitVal::I32(1)],
                call_deadline(),
            ),
            Err(JitTrap::HeapOutOfBounds)
        );
        set_can_block(false);
    }

    #[test]
    fn threads_memoria_definida_shared_e_handle_exportavel() {
        let module = compile_module(&threads_module(SHARED_1_2, false), &limits(), None)
            .unwrap_or_else(|error| panic!("compile definida shared: {error}"));
        let mut instance = JitInstance::instantiate(
            Arc::clone(&module),
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate definida: {error:?}"));
        assert!(instance.memory_shared(0));
        let handle = instance
            .memory_shared_handle(0)
            .expect("handle da definida shared");
        assert_eq!(handle.pages(), 1);
        assert_eq!(handle.maximum_pages(), 2);
        // Escreve pela definida, lê por instância que importa o
        // mesmo handle (o caminho do Worker).
        call_vals(
            &mut instance,
            2,
            &[JitVal::I32(16), JitVal::I32(0x1234)],
            call_deadline(),
        )
        .expect("store32 definida");
        let import_module = compile_module(&threads_module(SHARED_1_2, true), &limits(), None)
            .unwrap_or_else(|error| panic!("compile import: {error}"));
        let mut imported = threads_instance(&import_module, &handle);
        assert_eq!(
            call_vals(&mut imported, 1, &[JitVal::I32(16)], call_deadline()),
            Ok(vec![JitVal::I32(0x1234)])
        );
        // Grow pela importada aparece na definida e no SAB.
        assert_eq!(
            call_vals(&mut imported, 5, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(1)])
        );
        assert_eq!(
            call_vals(&mut instance, 6, &[], call_deadline()),
            Ok(vec![JitVal::I32(2)])
        );
        assert_eq!(handle.sab().byte_length(), 131_072);
        assert_eq!(instance.memory_len(0), Some(131_072));
    }

    #[test]
    fn memoria_regular_importada_snapshot_e_grow() {
        // Kotlin/Wasm: intrinsics.memory importada não-shared.
        // Módulo importa memória (0,2), exporta load/store/size/grow.
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(
            1,
            &vec_of(&[
                func_type(&[I32], &[I32]),
                func_type(&[I32, I32], &[]),
                func_type(&[], &[I32]),
            ]),
        ));
        module.extend(section(
            2,
            &vec_of(&[import_entry("intrinsics", "memory", 2, &[0x01, 0, 2])]),
        ));
        module.extend(section(3, &vec_of(&[vec![0], vec![1], vec![2], vec![0]])));
        module.extend(section(
            7,
            &vec_of(&[
                export_entry("load", 0, 0),
                export_entry("store", 0, 1),
                export_entry("size", 0, 2),
                export_entry("grow", 0, 3),
            ]),
        ));
        module.extend(section(
            10,
            &vec_of(&[
                func_body(&[], &[0x20, 0x00, 0x28, 0x02, 0x00]),
                func_body(&[], &[0x20, 0x00, 0x20, 0x01, 0x36, 0x02, 0x00]),
                func_body(&[], &[0x3f, 0x00]),
                func_body(&[], &[0x20, 0x00, 0x40, 0x00]),
            ]),
        ));
        let compiled = compile_module(&module, &limits(), None)
            .unwrap_or_else(|error| panic!("compile: {error}"));
        let mut data = vec![0u8; 65_536];
        data[16..20].copy_from_slice(&0x1234i32.to_le_bytes());
        let mut instance = JitInstance::instantiate(
            compiled,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[ImportedMemory::Regular {
                pages: 1,
                maximum: Some(2),
                memory64: false,
                data,
            }],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate: {error:?}"));
        assert_eq!(
            call_vals(&mut instance, 0, &[JitVal::I32(16)], call_deadline()),
            Ok(vec![JitVal::I32(0x1234)])
        );
        assert_eq!(
            call_vals(&mut instance, 2, &[], call_deadline()),
            Ok(vec![JitVal::I32(1)])
        );
        assert_eq!(
            call_vals(&mut instance, 3, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(1)])
        );
        // Maximum do objeto JS (2) limita o grow.
        assert_eq!(
            call_vals(&mut instance, 3, &[JitVal::I32(1)], call_deadline()),
            Ok(vec![JitVal::I32(-1)])
        );
    }

    #[test]
    fn threads_import_matching_e_fallback() {
        let handle = SharedMemory::new(1, 2, false, limits().max_memory_bytes).expect("handle");
        let instantiate_with = |desc: &[u8]| {
            let module = compile_module(&threads_module(desc, true), &limits(), None)
                .unwrap_or_else(|error| panic!("compile import {desc:?}: {error}"));
            JitInstance::instantiate(
                module,
                limits(),
                std::ptr::null_mut(),
                None,
                &[],
                std::slice::from_ref(&ImportedMemory::Shared(Arc::clone(&handle))),
                &[],
                &[],
            )
            .map(|_| ())
        };
        // minimum declarado (2) acima das páginas atuais (1): Link.
        match instantiate_with(&[0x03, 2, 2]) {
            Err(InstantiateError::Link(_)) => {}
            other => panic!("minimum devia ser Link, veio {other:?}"),
        }
        // maximum declarado (1) abaixo do maximum do handle (2): Link.
        match instantiate_with(&[0x03, 1, 1]) {
            Err(InstantiateError::Link(_)) => {}
            other => panic!("maximum devia ser Link, veio {other:?}"),
        }
        // memory64 declarado (flags 0x07) vs handle 32-bit: Link.
        // Módulo próprio (endereços i64): size()->i64.
        let mut module64 = b"\0asm\x01\0\0\0".to_vec();
        module64.extend(section(1, &vec_of(&[func_type(&[], &[I64])])));
        module64.extend(section(
            2,
            &vec_of(&[import_entry("env", "memory", 2, &[0x07, 1, 2])]),
        ));
        module64.extend(section(3, &vec_of(&[vec![0]])));
        module64.extend(section(10, &vec_of(&[func_body(&[], &[0x3f, 0x00])])));
        let compiled64 = compile_module(&module64, &limits(), None)
            .unwrap_or_else(|error| panic!("compile memory64: {error}"));
        match JitInstance::instantiate(
            compiled64,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            std::slice::from_ref(&ImportedMemory::Shared(Arc::clone(&handle))),
            &[],
            &[],
        )
        .map(|_| ())
        {
            Err(InstantiateError::Link(_)) => {}
            other => panic!("memory64 devia ser Link, veio {other:?}"),
        }
        // Import declarado não-shared com handle shared: Link
        // (matching spec; regular importada entra via snapshot).
        match instantiate_with(&[0x01, 1, 2]) {
            Err(InstantiateError::Link(_)) => {}
            other => panic!("não-shared devia ser Link, veio {other:?}"),
        }
        // Shared sem maximum nem compila p/ o JIT (validação/
        // declaração): flags 0x02 = shared sem maximum é inválido.
        assert!(compile_module(&threads_module(&[0x02, 1], true), &limits(), None).is_err());
        assert!(compile_module(&threads_module(&[0x02, 1], false), &limits(), None).is_err());
        // Maximum shared acima do cap: Unsupported na declaração.
        let small_limits = JitLimits {
            max_memory_bytes: 65_536,
            ..limits()
        };
        assert!(
            compile_module(&threads_module(SHARED_1_2, false), &small_limits, None).is_err(),
            "maximum shared acima do cap devia cair do JIT"
        );
        assert!(
            compile_module(&threads_module(SHARED_1_2, true), &small_limits, None).is_err(),
            "maximum shared importado acima do cap devia cair do JIT"
        );
    }

    // --- Caps CVE (CVE-2026-115889 / CVE-2026-115893) ---
    // compile_module Ok = entrou no JIT; Err = fallback wasmi.

    /// f(i32)->i32: block i32 { 42; arg; br_table 0...0 (cases) }.
    fn br_table_module(cases: u32) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(1, &vec_of(&[func_type(&[I32], &[I32])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        module.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        let mut code = vec![0x02, I32, 0x41, 42, 0x20, 0, 0x0e];
        code.extend(leb_u(u64::from(cases)));
        code.extend(std::iter::repeat_n(0u8, cases as usize));
        code.push(0); // default
        code.push(0x0b); // end block
        module.extend(section(10, &vec_of(&[func_body(&[], &code)])));
        module
    }

    /// f()->i32: `nops` nops + i32.const 7. Orçamento da função =
    /// nops + const + end = nops + 2.
    fn giant_module(nops: usize) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(1, &vec_of(&[func_type(&[], &[I32])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        module.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        let mut code = vec![0x01; nops];
        code.extend([0x41, 7]);
        module.extend(section(10, &vec_of(&[func_body(&[], &code)])));
        module
    }

    #[test]
    fn cap_jit_br_table_fronteira_exata() {
        // No limite (65.536 casos): entra no JIT e executa.
        let at_cap = br_table_module(MAX_BR_TABLE_TARGETS);
        let compiled = compile_module(&at_cap, &limits(), None)
            .unwrap_or_else(|error| panic!("br_table no cap devia entrar no JIT: {error}"));
        let mut instance = JitInstance::instantiate(
            compiled,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate br_table: {error:?}"));
        assert_eq!(call_i32(&mut instance, 0, &[123]), Ok(42));
        // Limite+1: fora do JIT (fallback wasmi, sem erro p/ o JS).
        let over_cap = br_table_module(MAX_BR_TABLE_TARGETS + 1);
        let error = compile_module(&over_cap, &limits(), None)
            .err()
            .unwrap_or_else(|| panic!("br_table acima do cap devia cair p/ o wasmi"));
        assert!(
            error.0.contains("br_table"),
            "motivo inesperado: {}",
            error.0
        );
    }

    #[test]
    fn cap_jit_funcao_gigante_fronteira_exata() {
        // Orçamento exatamente no cap: entra no JIT e executa.
        let at_cap = giant_module((MAX_FUNCTION_BUDGET - 2) as usize);
        let compiled = compile_module(&at_cap, &limits(), None)
            .unwrap_or_else(|error| panic!("função no cap devia entrar no JIT: {error}"));
        let mut instance = JitInstance::instantiate(
            compiled,
            limits(),
            std::ptr::null_mut(),
            None,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|error| panic!("instantiate gigante: {error:?}"));
        assert_eq!(call_i32(&mut instance, 0, &[]), Ok(7));
        // Cap+1: fora do JIT.
        let over_cap = giant_module((MAX_FUNCTION_BUDGET - 1) as usize);
        let error = compile_module(&over_cap, &limits(), None)
            .err()
            .unwrap_or_else(|| panic!("função acima do cap devia cair p/ o wasmi"));
        assert!(
            error.0.contains("orçamento"),
            "motivo inesperado: {}",
            error.0
        );
    }

    #[test]
    fn cap_jit_locals_aridade_e_profundidade() {
        // Locals acima do orçamento numa run só.
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(1, &vec_of(&[func_type(&[], &[I32])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        module.extend(section(
            10,
            &vec_of(&[func_body(
                &[(MAX_FUNCTION_BUDGET as u32 + 1, I32)],
                &[0x41, 7],
            )]),
        ));
        assert!(
            compile_module(&module, &limits(), None).is_err(),
            "locals acima do cap deviam cair p/ o wasmi"
        );
        // Aridade de tipo acima do cap.
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        let params = vec![I32; MAX_TYPE_ARITY + 1];
        module.extend(section(1, &vec_of(&[func_type(&params, &[I32])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        module.extend(section(10, &vec_of(&[func_body(&[], &[0x41, 7])])));
        assert!(
            compile_module(&module, &limits(), None).is_err(),
            "aridade acima do cap devia cair p/ o wasmi"
        );
        // Aninhamento de blocos acima do cap.
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(1, &vec_of(&[func_type(&[], &[])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        let mut code = Vec::new();
        for _ in 0..=MAX_BLOCK_DEPTH {
            code.extend([0x02, 0x40]);
        }
        code.extend(std::iter::repeat_n(0x0b, MAX_BLOCK_DEPTH + 1));
        module.extend(section(10, &vec_of(&[func_body(&[], &code)])));
        assert!(
            compile_module(&module, &limits(), None).is_err(),
            "profundidade acima do cap devia cair p/ o wasmi"
        );
    }

    #[test]
    fn cap_jit_modulo_tipico_continua_no_jit_e_cache_nao_fura() {
        // Módulo típico segue no caminho rápido.
        assert!(
            compile_module(&rich_module(), &limits(), None).is_ok(),
            "módulo típico devia continuar no JIT"
        );
        // Acima do cap com cache ligado: nunca compila nem grava
        // imagem (cache não é rota de fuga das mitigações).
        let dir = std::env::temp_dir().join(format!(
            "tg-wasm-jit-cap-test-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let over_cap = br_table_module(MAX_BR_TABLE_TARGETS + 1);
        assert!(compile_module(&over_cap, &limits(), Some(&dir)).is_err());
        assert!(compile_module(&over_cap, &limits(), Some(&dir)).is_err());
        let entries = std::fs::read_dir(&dir)
            .map(|read| read.count())
            .unwrap_or(0);
        assert_eq!(entries, 0, "módulo acima do cap gravou cache");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

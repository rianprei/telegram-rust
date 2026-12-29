//! WebAssembly (JS API) em Rust puro: JIT Cranelift nativo com
//! fallback wasmi (interpretador).
//!
//! Superfície instalada por [`install_webassembly`] no `Context` Boa:
//! o namespace global `WebAssembly` com `compile`, `compileStreaming`,
//! `instantiate`, `instantiateStreaming`, `validate`, `Module`
//! (+ `Module.exports/imports/customSections`), `Instance`, `Memory`,
//! `Table`, `Global` e os erros `CompileError`/`LinkError`/
//! `RuntimeError`. Imports/exports JS↔WASM completos p/ os tipos
//! numéricos (`i32`/`i64` via BigInt/`f32`/`f64`), `funcref` e
//! `externref`; `v128` não atravessa a fronteira JS (igual à spec:
//! SIMD roda dentro do módulo, mas não é valor JS).
//!
//! ## Motores: Cranelift JIT (principal) + wasmi 2.0 (fallback)
//!
//! Módulo elegível compila p/ código nativo via Cranelift puro
//! (`wasm_jit.rs` + tradutor próprio `wasm_translate/` sobre
//! `cranelift-frontend`/`codegen` 0.139.1,
//! ABI própria sem runtime do wasmtime — que compila `helpers.c`
//! via `cc` e quebraria a pureza; cache em disco por hash do
//! módulo, traps via signal handler, deadline por fuel de loop).
//! `TG_WASM_JIT=0` desliga o JIT. Fora da elegibilidade
//! (custom-page-sizes, imagem de código > 96 MiB, acima dos caps)
//! cai p/ o wasmi sem erro novo e com comportamento observável
//! idêntico — exceto módulo só-nativo (EH, GC, threads shared),
//! que fora do JIT executa no interpretador próprio
//! (`wasm_interp.rs`, Phase 2d) e só vira `CompileError`/
//! `LinkError` declarado fora do subconjunto dele (SIMD/
//! wide-arithmetic/stringref, pthread suprido pelo host,
//! tabela/global GC/exnref compartilhados).
//! **Exception-handling legado+final e `call_ref`/
//! function-references sem GC heap executam no JIT** (Fase B,
//! 2026-12-26): módulo EH é só-JIT (o wasmi não tem EH), com
//! metadados vindos do JIT; acima dos caps do JIT ou com
//! `TG_WASM_JIT=0`, módulo EH executa no interpretador
//! próprio (Phase 2d), com a mesma semântica. Propagação é explícita (caixa RC `exnref` +
//! estado pendente por thread + checagem após call), não
//! unwinding nativo: trap/deadline nunca são capturados,
//! exceção JS só casa `catch_all` e relança com identidade,
//! tag casa por identidade de instância. O wasmi segue caminho
//! de qualquer feature fora do JIT; memória/global exportados de
//! instância JIT são shadows wasmi sincronizados preguiçoso
//! (dirty check por direção — dispatch sem buffer exposto não
//! varre o heap). Bench comparativo: `docs/CRANELIFT-BENCH.md`.
//!
//! wasmi é interpretador em Rust, validado por `wasmparser`, com
//! fuel metering e chamadas *resumable* — é o que permite chamar
//! imports JS sem `unsafe`/reentrância no Boa no caminho fallback:
//! a host function registra o pedido e devolve um host-trap; o
//! laço nativo (que tem `&mut Context`) chama a função JS e retoma
//! a execução WASM com os resultados. Propostas suportadas pelo
//! wasmi 2.0:
//! mutable-global, saturating-float-to-int, sign-extension,
//! multi-value, bulk-memory, reference-types, tail-calls,
//! extended-const, multi-memory, memory64, custom-page-sizes,
//! wide-arithmetic, simd e relaxed-simd (features `simd`/`memory64`
//! ligadas no `Cargo.toml`).
//!
//! ## Threads/atomics: compartilhamento de verdade (JIT)
//!
//! Memória `shared` é [`crate::shared_memory::SharedMemory`] de
//! verdade: um `mmap` aliado como memória linear JIT e como
//! `SharedArrayBuffer` externo do Boa (patch em
//! `vendor/boa_engine`), mesmo futex p/ `memory.atomic.wait`/
//! `notify` WASM e `Atomics.wait`/`notify` JS, nas duas direções,
//! entre página e Workers. `new Memory({shared:true})` exige
//! `maximum` (spec), `.buffer` é o mesmo objeto SAB entre acessos
//! (sem detach/troca no grow; `byteLength` reflete grow JS e
//! `memory.grow` WASM), memória shared exportada/importada entre
//! módulos/contextos compartilha o mesmo `Arc`, e structured
//! clone de SAB/`Memory` shared via `postMessage` compartilha sem
//! copiar (ver `structured_clone.rs`). `crossOriginIsolated` é
//! `true` na página e no Worker.
//!
//! Módulo com memória shared (importada ou definida) ou com
//! `memory.atomic.wait`/`notify` é **só-nativo**, igual a EH
//! (detecção por varredura `wasmparser` dos bytes): JIT inelegível,
//! acima dos caps ou `TG_WASM_JIT=0` executa no interpretador
//! próprio sobre o mesmo `SharedMemory`/futex (Phase 2d) —
//! nunca tradução single-thread silenciosa. Módulo atômico sem
//! shared/wait/notify (rmw/load/store/fence em memória regular)
//! segue o caminho atual (JIT preferido, tradução
//! [`translate_threads_module`] como fallback wasmi). O fallback
//! JS de `Atomics.*` p/ `ArrayBuffer` comum fica só onde não
//! mascara compartilhamento: buffer comum de memória não-shared
//! (glue Emscripten single-thread); sobre SAB sempre delega ao
//! nativo, e `Atomics.wait` na main thread é o `TypeError` do Boa
//! (`can_block=false`), como no browser. Wait WASM na main thread
//! trapa declarado; no Worker bloqueia de verdade, capado pelo
//! deadline da chamada (estourou = trap `RuntimeError`, mesmo
//! dormindo em wait). `terminate()` do Worker acorda os waits da
//! thread dele (`wake_thread_waits`) p/ não travar o join.
//!
//! Pthread Emscripten roda no host (Fase 2, 2026-12-26): import
//! `env.*` de pthread ausente no importObject é suprido pela
//! implementação nativa de [`crate::wasm_pthread`] (thread OS
//! real + clone de instância JIT, stack/TLS próprios, proxy de
//! import JS p/ a main); JS fornecido vence e segue pelo pool
//! de Workers do glue. Limites declarados em
//! `docs/CRANELIFT-AUDIT.md` §8 (sem emcc nesta VM: fixture
//! clang+mini-libc; offsets TLS/mailbox não conferidos contra
//! build real; tabela copiada por thread).
//!
//! ## O que NÃO existe (declarado, não fingido)
//!
//! - **coletor GC de verdade**: WasmGC executa no JIT (Fase 1,
//!   2026-12-26 — struct/array/i31/cast/`br_on_cast`, hierarquia
//!   any/eq, canonicalização estrutural entre módulos, tabelas e
//!   globais de referência, objeto opaco p/ JS), mas o heap é
//!   arena bump sem coleta: vazamento limitado pelo cap de
//!   128 MiB/instância, estourar é trap OOM limpo. Stack maps
//!   reais do Cranelift já são declarados e serializados no
//!   cache (ABI 6) como base do coletor da Fase 3. `stringref`
//!   fora (não é Wasm 3.0 core). Ver `docs/CRANELIFT-AUDIT.md` §7.
//! - **JIT**: Cranelift nativo é o caminho principal p/ módulo
//!   elegível (ver acima); memória `shared`/`wait`/`notify` são
//!   só-JIT (ver Threads), imagem de código
//!   acima de 96 MiB cai p/ o wasmi, e o backend aarch64
//!   (Android) compila mas **não foi provado em hardware** —
//!   prova é build + estrutura do APK. Vazamento limitado de
//!   caixas de exceção em caminhos declarados (`br` p/ fora de
//!   catch legado, `exnref` descartado) é teto por cap de caixas
//!   vivas, não crescimento sem bound.
//! - **compilação em background/streaming real**: `compile*` e
//!   `instantiate*` são assíncronos na forma (Promise), mas a
//!   tradução roda síncrona na thread da página quando a Promise
//!   resolve. `instantiateStreaming` exige `Response` com
//!   `Content-Type: application/wasm` (igual à spec) e cai p/ o
//!   caminho buffered. Mitigações: cache de compilação por hash
//!   dos bytes (recompilar não repaga a tradução) e bytes do
//!   módulo emprestados do ArrayBuffer, sem cópia.
//! - **start function chamando import JS**: a instanciação do wasmi
//!   não é resumable; se a função `start` chamar um import JS, a
//!   instanciação falha com `RuntimeError` declarado. Módulos
//!   Emscripten (Unity/Godot) normalmente não têm seção `start` —
//!   chamam `__wasm_call_ctors`/`main` exportados a partir do JS,
//!   e esse caminho suporta imports normalmente.
//! - **identidade de `memory.buffer`** (memória não-shared): o Boa
//!   não expõe `ArrayBuffer` sobre memória externa, então o buffer
//!   JS é uma cópia sincronizada
//!   nas fronteiras (antes de invocar import JS, ao retornar de
//!   export, no getter `.buffer` e antes de executar WASM p/ captar
//!   escritas JS). Views (`HEAPU8` etc.) sobre o mesmo `ArrayBuffer`
//!   veem as atualizações; `grow` troca o objeto e detach o antigo,
//!   como na spec. Custo: varredura+diff da memória exposta a cada
//!   fronteira em que o outro lado pode ter escrito (paralela
//!   acima de 16 MiB) — irrelevante p/ módulos pequenos, ainda
//!   pesado p/ heap de centenas de MB com milhares de imports por
//!   frame (medido: ~2 ms/varredura a 32 MiB; getter repetido sem
//!   execução WASM entre acessos não varre mais — `buffer_current`
//!   — e não apaga escrita JS pendente). Compartilhar o backing
//!   store de verdade exigiria ArrayBuffer externo no Boa (só
//!   `Vec<u8>` próprio; detach devolve o Vec mas mata as views) ou
//!   instrumentar stores do módulo p/ dirty-bitmap — próximos
//!   passos avaliados, não fingidos. Memória **shared** não tem
//!   esse custo nem essa cópia: `.buffer` é o SAB externo aliado
//!   ao mmap (mesmo objeto, sem sync nas fronteiras).
//!
//! Dispatch JS↔WASM: export sem funcref chama o nativo direto
//! (`__tg_wasm_call`, sem JSON); import sem funcref é chamado
//! direto, sem wrapper JS. Assinatura com funcref usa o caminho
//! JSON/wrapper (marcadores de identidade).
//!
//! ## Limites (página é não-confiável)
//!
//! Ver [`WasmLimits`]: teto de bytes do módulo, memória linear por
//! memória, elementos de tabela, instâncias/módulos vivos, fuel por
//! trecho + deadline de relógio por chamada de topo (loop infinito
//! WASM morre com `RuntimeError`, não congela o cliente) e
//! profundidade de reentrância WASM→JS→WASM. Os tetos de
//! módulos/instâncias/memórias/tabelas são **cumulativos por
//! contexto** (a arena do wasmi não libera entidades): contexto
//! longo que compila/instancia sem parar eventualmente bate neles.
//!
//! ## Hook de integração (engine.rs / worker.rs)
//!
//! Página: `install_webassembly(ctx)` (main thread,
//! `can_block=false`) junto aos outros `install_*`, antes dos
//! scripts. Worker: `install_webassembly_worker(ctx)` com
//! `ContextBuilder::can_block(true)` na criação do contexto —
//! `Atomics.wait` e wait WASM bloqueiam de verdade só lá. As duas
//! variantes instalam `crossOriginIsolated=true` e o hook de
//! structured clone de `Memory` shared do contexto.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use boa_engine::object::builtins::{
    JsArray, JsArrayBuffer, JsDataView, JsSharedArrayBuffer, JsTypedArray,
};
use boa_engine::object::WeakJsObject;
use boa_engine::{
    js_string, Context, Finalize, JsBigInt, JsData, JsError, JsNativeError, JsObject, JsString,
    JsValue, NativeFunction, Source, Trace,
};
use wasmi::{
    Caller, CompilationMode, Config, Engine, Extern, ExternRef, ExternType, Func, Global, Instance,
    Linker, Memory, MemoryType, Module, Mutability, Nullable, Ref, RefType, ResumableCall, Store,
    StoreLimits, StoreLimitsBuilder, Table, TableType, Val, ValType,
};

use crate::shared_memory::SharedMemory;
use crate::wasm_gc::{self, AbstractHeap, CanonHeap, StoredKind, StoredVal};
use crate::wasm_interp::{
    self, ExnObj as InterpExn, Flow as InterpFlow, HostFunc as InterpHostFunc,
    Instance as InterpInstance, MemoryState as InterpMemory, Module as InterpModule,
    RefVal as InterpRef, TableState as InterpTable, Val as InterpVal,
};
use crate::wasm_jit::{
    self, ExportKind as JitExportKind, ImportInfo as JitImportInfo, ImportedMemory,
    InstantiateError as JitInstantiateError, JitInstance, JitLimits, JitModule, JitTrap, JitType,
    JitVal, RefKind, SharedGlobal, SharedGlobalHandle, SharedTableHandle,
};
use crate::wasm_pthread::{self, HostKind, PthreadGroup};

/// Bytes por página de memória linear WASM.
pub const WASM_PAGE_BYTES: u64 = 65_536;
/// Teto padrão de bytes de um módulo compilado.
pub const MAX_WASM_MODULE_BYTES: usize = 128 * 1024 * 1024;
/// Teto padrão de memória linear por memória (512 MiB).
pub const MAX_WASM_MEMORY_BYTES: usize = 512 * 1024 * 1024;
/// Teto padrão de elementos por tabela.
pub const MAX_WASM_TABLE_ELEMENTS: usize = 4_000_000;
/// Teto padrão de instâncias vivas por contexto.
pub const MAX_WASM_INSTANCES: usize = 256;
/// Teto padrão de módulos compilados vivos por contexto.
pub const MAX_WASM_MODULES: usize = 1024;
/// Teto padrão de profundidade WASM→JS→WASM.
pub const MAX_WASM_CALL_DEPTH: usize = 64;
/// Cap padrão do heap GC por instância (arena sem coletor nesta
/// fase): 128 MiB — igual ao teto de bytes de módulo, abaixo do
/// teto de memória linear (512 MiB); generoso p/ alocação
/// transiente Kotlin/Dart, mas limita o vazamento da arena.
/// Estourar é trap OOM limpo, nunca abort do host.
pub const MAX_WASM_GC_HEAP_BYTES: usize = 128 * 1024 * 1024;

/// Limites do runtime WASM de um contexto.
#[derive(Debug, Clone)]
pub struct WasmLimits {
    /// Bytes máximos do binário de um módulo.
    pub max_module_bytes: usize,
    /// Bytes máximos de cada memória linear.
    pub max_memory_bytes: usize,
    /// Elementos máximos de cada tabela.
    pub max_table_elements: usize,
    /// Instâncias vivas máximas.
    pub max_instances: usize,
    /// Módulos compilados vivos máximos.
    pub max_modules: usize,
    /// Deadline de relógio por chamada exportada de topo (inclui o
    /// tempo gasto dentro de imports JS chamados por ela).
    pub call_deadline: Duration,
    /// Fuel wasmi por trecho entre checagens de deadline.
    pub fuel_chunk: u64,
    /// Profundidade máxima de reentrância WASM→JS→WASM.
    pub max_call_depth: usize,
    /// Profundidade máxima de recursão WASM (trap acima disso; o
    /// executor do wasmi usa a pilha nativa por chamada WASM).
    pub max_recursion_depth: usize,
    /// Cap de bytes do heap GC por instância (arena Fase 1).
    pub gc_heap_bytes: usize,
    /// Teto de pthreads vivos por instância (Fase 2).
    pub max_pthreads: usize,
    /// Deadline de relógio por pthread (thread hostil morre sem
    /// matar host/UI/outras threads).
    pub pthread_deadline: Duration,
    /// Teto de stack (shadow stack na memória shared) por pthread.
    pub max_pthread_stack_bytes: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            max_module_bytes: MAX_WASM_MODULE_BYTES,
            max_memory_bytes: MAX_WASM_MEMORY_BYTES,
            max_table_elements: MAX_WASM_TABLE_ELEMENTS,
            max_instances: MAX_WASM_INSTANCES,
            max_modules: MAX_WASM_MODULES,
            call_deadline: Duration::from_secs(10),
            fuel_chunk: 100_000_000,
            max_call_depth: MAX_WASM_CALL_DEPTH,
            max_recursion_depth: 256,
            gc_heap_bytes: MAX_WASM_GC_HEAP_BYTES,
            max_pthreads: 32,
            pthread_deadline: Duration::from_secs(60),
            max_pthread_stack_bytes: 8 * 1024 * 1024,
        }
    }
}

/// Erro da ponte WASM, já classificado p/ a classe JS da spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmError {
    /// `WebAssembly.CompileError`.
    Compile(String),
    /// `WebAssembly.LinkError`.
    Link(String),
    /// `WebAssembly.RuntimeError` (trap, fuel/deadline, limites).
    Runtime(String),
    /// `TypeError` JS.
    Type(String),
    /// `RangeError` JS.
    Range(String),
    /// Erro JS propagado de um import (mensagem original).
    Js(String),
}

impl WasmError {
    /// Nome da classe JS correspondente.
    pub fn name(&self) -> &'static str {
        match self {
            WasmError::Compile(_) => "CompileError",
            WasmError::Link(_) => "LinkError",
            WasmError::Runtime(_) => "RuntimeError",
            WasmError::Type(_) => "TypeError",
            WasmError::Range(_) => "RangeError",
            WasmError::Js(_) => "Error",
        }
    }

    fn message(&self) -> &str {
        match self {
            WasmError::Compile(m)
            | WasmError::Link(m)
            | WasmError::Runtime(m)
            | WasmError::Type(m)
            | WasmError::Range(m)
            | WasmError::Js(m) => m,
        }
    }
}

impl std::fmt::Display for WasmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name(), self.message())
    }
}

impl std::error::Error for WasmError {}

type WasmResult<T> = Result<T, WasmError>;

fn type_err(message: impl Into<String>) -> WasmError {
    WasmError::Type(message.into())
}

fn runtime_err(message: impl Into<String>) -> WasmError {
    WasmError::Runtime(message.into())
}

/// Pedido de import JS registrado pela host function wasmi; o laço
/// nativo consome, chama o JS e retoma a execução.
struct PendingImport {
    /// Índice em `__tg_wasm_roots` da função JS importada (direta)
    /// ou do wrapper do shim (quando há funcref na assinatura).
    root: u64,
    /// `true`: chama a função do usuário direto, sem wrapper JS
    /// (sem funcref p/ embrulhar); `false`: wrapper array->array.
    direct: bool,
    /// Argumentos já convertidos p/ valores WASM.
    args: SmallVals,
    /// Tipos de resultado esperados da função JS.
    results: Arc<[ValType]>,
}

struct FuncEntry {
    func: Func,
    // Rc: clone por chamada é só incremento de contador, sem
    // alocar Vec de tipos a cada dispatch JS->WASM. MetaVal
    // inclui exnref (export EH sem representação wasmi; o Func
    // placeholder tem assinatura saneada nesse caso).
    params: Arc<[MetaVal]>,
    results: Arc<[MetaVal]>,
}

/// Buffer de valores WASM sem alocação p/ aridade comum (<= 4;
/// `Val` é grande por causa do v128, inline maior estoura stack):
/// o dispatch JS<->WASM roda milhares de vezes por frame e cada
/// Vec era uma alocação no hot path.
enum SmallVals {
    Inline([Val; 4], usize),
    Heap(Vec<Val>),
}

impl SmallVals {
    fn from_slice(values: &[Val]) -> Self {
        if values.len() <= 4 {
            let mut buf: [Val; 4] = std::array::from_fn(|_| Val::I32(0));
            buf[..values.len()].clone_from_slice(values);
            SmallVals::Inline(buf, values.len())
        } else {
            SmallVals::Heap(values.to_vec())
        }
    }

    fn defaults(types: &[ValType]) -> Self {
        if types.len() <= 4 {
            let mut buf: [Val; 4] = std::array::from_fn(|_| Val::I32(0));
            for (slot, ty) in buf.iter_mut().zip(types.iter()) {
                *slot = Val::default_for_ty(*ty);
            }
            SmallVals::Inline(buf, types.len())
        } else {
            SmallVals::Heap(types.iter().map(|ty| Val::default_for_ty(*ty)).collect())
        }
    }

    fn as_slice(&self) -> &[Val] {
        match self {
            SmallVals::Inline(buf, len) => &buf[..*len],
            SmallVals::Heap(values) => values,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [Val] {
        match self {
            SmallVals::Inline(buf, len) => &mut buf[..*len],
            SmallVals::Heap(values) => values,
        }
    }
}

/// Idem p/ valores JS (argumentos/resultados do dispatch).
enum SmallJs {
    Inline([JsValue; 8], usize),
    Heap(Vec<JsValue>),
}

impl SmallJs {
    fn with_capacity(capacity: usize) -> Self {
        if capacity <= 8 {
            SmallJs::Inline(std::array::from_fn(|_| JsValue::undefined()), 0)
        } else {
            SmallJs::Heap(Vec::with_capacity(capacity))
        }
    }

    fn push(&mut self, value: JsValue) {
        match self {
            SmallJs::Inline(buf, len) => {
                if *len < 8 {
                    buf[*len] = value;
                    *len += 1;
                } else {
                    let mut values: Vec<JsValue> = buf[..*len].to_vec();
                    values.push(value);
                    *self = SmallJs::Heap(values);
                }
            }
            SmallJs::Heap(values) => values.push(value),
        }
    }

    fn as_slice(&self) -> &[JsValue] {
        match self {
            SmallJs::Inline(buf, len) => &buf[..*len],
            SmallJs::Heap(values) => values,
        }
    }

    fn into_vec(self) -> Vec<JsValue> {
        match self {
            SmallJs::Inline(buf, len) => buf[..len].to_vec(),
            SmallJs::Heap(values) => values,
        }
    }
}

struct MemoryEntry {
    /// Memória wasmi (não-shared). `None` p/ shared: não há shadow
    /// wasmi — o backing é o `SharedMemory` aliado ao SAB.
    memory: Option<Memory>,
    /// Handle shared (memória `shared:true`, exportada de
    /// instância JIT ou adotada via structured clone).
    shared: Option<Arc<SharedMemory>>,
    /// Token opaco do objeto JS (structured clone); só shared.
    token: Option<String>,
    /// `memory.buffer` já foi exposto ao JS (exige sincronização).
    exposed: bool,
    /// Índice em `__tg_wasm_roots` do `ArrayBuffer` JS corrente.
    buffer_root: Option<u64>,
    /// Tamanho (bytes) do buffer JS corrente.
    buffer_len: usize,
    /// Buffer JS já reflete a memória WASM e o WASM não executou
    /// desde a última sincronização (em qualquer direção): o
    /// getter `.buffer` devolve sem varrer o heap e sem apagar
    /// escrita JS ainda não sincronizada. Limpo antes de cada
    /// trecho de execução WASM.
    buffer_current: bool,
}

/// (wasmi, JIT, interpretador, metadados, só-nativo, bytes p/
/// compilar o interpretador preguiçoso quando o JIT existe mas a
/// instanciação cai fora da elegibilidade dele).
type CompiledModule = (
    Option<Module>,
    Option<Arc<JitModule>>,
    Option<Arc<InterpModule>>,
    ModuleMeta,
    bool,
    Option<Arc<[u8]>>,
);

struct ModuleEntry {
    /// Módulo wasmi (None = só-nativo: EH/GC/function-references
    /// ou threads shared/wait/notify, que o wasmi não compila;
    /// metadados vêm do JIT ou do interpretador).
    module: Option<Module>,
    /// Backend Cranelift compilado.
    jit: Option<Arc<JitModule>>,
    /// Interpretador próprio compilado (fallback Fase 2d).
    interp: Option<Arc<InterpModule>>,
    /// Bytes p/ compilar o interpretador preguiçoso (só-nativo
    /// com JIT: instanciação fora da elegibilidade do JIT cai
    /// p/ o interpretador em vez de LinkError).
    interp_bytes: Option<Arc<[u8]>>,
    meta: ModuleMeta,
    /// Só-nativo (EH/GC ou threads shared/wait/notify): nunca
    /// fallback wasmi nem tradução single-thread silenciosa;
    /// JIT primeiro, interpretador depois, erro declarado por fim.
    jit_only: bool,
}

/// Tag JS registrada: identidade runtime + payload + objeto JS
/// enraizado (p/ `Exception.is/getArg` e construção de exceção).
struct TagEntry {
    identity: u64,
    params: Vec<MetaVal>,
    root: Option<u64>,
}

/// Referência a função de instância JIT (exports/imports).
#[derive(Clone, Copy)]
struct JitFuncRef {
    instance_id: u64,
    func_index: usize,
}

/// Tabela compartilhada registrada (dona JIT ou criada via JS).
struct JitTableEntry {
    handle: SharedTableHandle,
    element: MetaVal,
    /// Instância dona (0 = criada via JS, sem dona).
    instance_id: u64,
    index: usize,
}

/// Global compartilhado registrado (dono JIT ou criado via JS).
struct JitGlobalEntry {
    handle: SharedGlobalHandle,
    value: MetaVal,
    mutable: bool,
    instance_id: u64,
    index: usize,
}

/// Import JS de instância JIT.
#[derive(Clone)]
struct JitImportDesc {
    root: u64,
    direct: bool,
    params: Arc<[MetaVal]>,
    results: Arc<[MetaVal]>,
    /// Import de pthread implementado pelo host (Fase 2): o JS
    /// não forneceu e o host fornece. `None` = import JS normal
    /// (JS fornecido sempre vence, inclusive p/ nomes pthread).
    host: Option<HostKind>,
}

/// Estado do host de uma instância JIT (endereço estável em Box;
/// o stub de import recebe este ponteiro).
struct JitHostState {
    shared: SharedRegistry,
    /// Instância dona (conversão funcref na fronteira).
    instance_id: u64,
    /// Contexto Boa da chamada corrente (atualizado a cada call).
    ctx: *mut Context,
    /// Estado da instância (null durante a função start).
    state: *mut JitInstanceState,
    imports: Arc<[JitImportDesc]>,
    pending_error: Option<OpError>,
    /// Grupo de pthreads desta instância (Fase 2).
    group: Arc<PthreadGroup>,
    /// Algum import pthread suprido pelo host? Sem isso,
    /// process_queued é no-op (dispatch comum não paga busca de
    /// export de mailbox a cada chamada).
    has_host_pthread: bool,
}

/// Estado de imports de um clone pthread (thread OS própria; sem
/// Boa/Rc — import JS é proxied p/ a main thread).
struct CloneHostState {
    group: Arc<PthreadGroup>,
    imports: Arc<[JitImportDesc]>,
    pthread_ptr: Arc<std::sync::atomic::AtomicU32>,
    deadline: Instant,
    instance: Arc<std::sync::atomic::AtomicUsize>,
    pending_error: Mutex<Option<String>>,
}

/// Instância JIT viva no registro. Acessada por ponteiro cru nos
/// callbacks de import (reentrância WASM->JS->WASM na mesma thread
/// do contexto; nenhum &mut atravessa a entrada JIT nem a chamada
/// JS — campos tocados no callback são disjuntos do frame chamador).
struct JitInstanceState {
    instance: JitInstance,
    host: Box<JitHostState>,
    exported_memories: Vec<(u64, usize)>,
    exported_globals: Vec<(u64, usize)>,
    /// Memória/globais exportados divergem entre JIT e shadow
    /// wasmi, e qual lado escreveu por último. Sync só quando
    /// sujo e só na direção do lado sujo: sem isto cada chamada
    /// exportada varria/copiava o heap inteiro (1 MiB x4) mesmo
    /// p/ `add(i,1)` — dispatch JIT ~466 us/chamada medido,
    /// 100x pior que o wasmi. Invariante: os dois lados nunca
    /// ficam sujos ao mesmo tempo (quem vai escrever no outro
    /// lado sincroniza antes; memória exposta ao JS sincroniza
    /// o buffer a cada fronteira JIT, então escrita JS no
    /// buffer nunca diverge de escrita JIT não sincronizada).
    jit_mem_dirty: bool,
    shadow_mem_dirty: bool,
    jit_glob_dirty: bool,
    shadow_glob_dirty: bool,
}

impl Drop for JitInstanceState {
    fn drop(&mut self) {
        // Terminate da instância junta as pthreads com teto;
        // quem passar morre no próximo fuel/wait (deadline
        // expirado + cancel), declarado em wasm_pthread.
        if self.host.group.live_threads() > 0 {
            let mut process = || {};
            self.host
                .group
                .terminate_all(Duration::from_secs(2), &mut process);
        }
    }
}

/// Registro de um contexto: engine+store wasmi e os objetos vivos
/// endereçados por id (o shim JS guarda só ids, via Symbol privado).
struct Registry {
    engine: Engine,
    /// Store em célula separada: o laço de chamada solta o borrow
    /// enquanto o import JS roda, permitindo reentrância
    /// WASM→JS→WASM sobre o mesmo store.
    store: Rc<RefCell<Store<StoreLimits>>>,
    limits: WasmLimits,
    modules: HashMap<u64, ModuleEntry>,
    instances: HashMap<u64, Instance>,
    memories: HashMap<u64, MemoryEntry>,
    tables: HashMap<u64, Table>,
    globals: HashMap<u64, Global>,
    funcs: HashMap<u64, FuncEntry>,
    /// Dedup de handles wasmi por identidade (chave = Debug do
    /// handle, que carrega o índice na arena; o wasmi não expõe
    /// `PartialEq` nem o índice). Sem isto cada registro varria
    /// todos os handles formatando Debug de cada um: O(n²) com
    /// milhares de exports (Unity/Godot).
    func_ids: HashMap<String, u64>,
    memory_ids: HashMap<String, u64>,
    /// Dedup de memória shared por identidade do `Arc` (ponteiro):
    /// mesmo handle exportado/importado de novo = mesmo id = mesmo
    /// objeto JS neste contexto. O `Arc` vive na entrada, então o
    /// ponteiro não é reutilizado enquanto a chave existir.
    shared_memory_ids: HashMap<usize, u64>,
    table_ids: HashMap<String, u64>,
    global_ids: HashMap<String, u64>,
    /// Ids de memórias com `buffer` exposto (sync nas fronteiras),
    /// sem varrer o HashMap a cada chamada.
    exposed_ids: Vec<u64>,
    // Sem cache do array `__tg_wasm_roots`: guardar o JsObject aqui
    // criava ciclo Rc<->GC (Registry -> roots -> protótipo -> realm
    // -> nativo -> Registry) e vazava o realm inteiro por mini-app
    // fechada (~1,5 MB medido). Lookup no global por operação.
    /// Cache de módulos compilados por hash do binário: recompilar
    /// os mesmos bytes (validate+compile, reload do loader) não
    /// repaga a tradução wasmi. FIFO sob teto de entradas.
    compile_cache: HashMap<(u64, u64, usize), CompiledModule>,
    /// Instâncias JIT vivas por id (Box: endereço do estado estável).
    jit_instances: HashMap<u64, Box<JitInstanceState>>,
    /// func id -> função JIT (call despacha p/ o nativo).
    jit_func_refs: HashMap<u64, JitFuncRef>,
    /// Instâncias do interpretador vivas por id.
    interp_instances: HashMap<u64, Box<InterpInstanceState>>,
    /// func id -> (instância, índice) do interpretador.
    interp_func_refs: HashMap<u64, (u64, usize)>,
    /// memory/table/global id (shadow wasmi) -> (instância, índice).
    interp_memory_refs: HashMap<u64, (u64, usize)>,
    interp_table_refs: HashMap<u64, (u64, usize)>,
    interp_global_refs: HashMap<u64, (u64, usize)>,
    /// Objetos GC/i31 do interpretador expostos ao JS (identidade).
    interp_ref_objects: Vec<(u64, InterpRef)>,
    /// Exceções do interpretador expostas ao JS (identidade).
    interp_exn_objects: Vec<(u64, Rc<InterpExn>)>,
    /// func id -> root do callable JS (funcref entre instâncias).
    func_callable_roots: HashMap<u64, u64>,
    /// root JS -> placeholder wasmi (funcref host em tabela shadow).
    host_placeholder_funcs: HashMap<u64, Func>,
    /// memory id (shadow wasmi) -> (instância JIT, índice).
    jit_memory_refs: HashMap<u64, (u64, usize)>,
    /// global id (shadow wasmi) -> (instância JIT, índice).
    jit_global_refs: HashMap<u64, (u64, usize)>,
    compile_cache_order: std::collections::VecDeque<(u64, u64, usize)>,
    /// func id -> root JS da função original importada (identidade
    /// `instance.exports.f === importObject.env.f`).
    host_user_roots: HashMap<u64, u64>,
    /// Tags JS/exportadas por id do registro.
    tags: HashMap<u64, TagEntry>,
    /// Identidade de tag -> id do registro (dedup de export).
    tag_ids_by_identity: HashMap<u64, u64>,
    /// Exceção JS estrangeira: token -> root do valor original.
    foreign_errors: HashMap<u64, u64>,
    next_foreign_token: u64,
    /// Objeto `WebAssembly.Exception` enraizado -> caixa RC
    /// (identidade preservada JS->WASM->JS). A referência da caixa
    /// é do registro (incref ao registrar).
    exn_objects: Vec<(u64, i64)>,
    /// Roots de objetos Exception genuínos (construtor do shim),
    /// p/ exnref forjado via JS ser rejeitado.
    genuine_exceptions: Vec<u64>,
    /// Objetos GC opacos expostos ao JS: (referência fraca,
    /// codificação) — cache de identidade que NÃO segura o
    /// opaco (Fase 2c). JS soltou o opaco, o finalizer do dado
    /// nativo libera a raiz JS-held e o objeto WASM volta a ser
    /// coletável; entrada morta é podada no acesso.
    gc_objects: Vec<(WeakJsObject, i64)>,
    /// Tabelas JIT/compartilhadas por id (export/import/new GC).
    jit_tables: HashMap<u64, JitTableEntry>,
    /// Globais JIT/compartilhados por id (export/import/new GC).
    jit_globals: HashMap<u64, JitGlobalEntry>,
    next_id: u64,
    pending: Arc<Mutex<Option<PendingImport>>>,
    depth: usize,
    deadline: Option<Instant>,
    /// Esta thread/contexto pode bloquear em wait (Worker)?
    /// Setado no thread-local do JIT antes de cada entrada WASM
    /// (export/start/import reentrante) desta instância de
    /// registro — main=false, worker=true.
    can_block: bool,
}

fn engine_config(limits: &WasmLimits) -> Config {
    let mut config = Config::default();
    config.set_max_recursion_depth(limits.max_recursion_depth);
    config.consume_fuel(true);
    // Tradução eager: compile() paga o custo e reporta erro, em vez
    // de a primeira chamada exportada travar traduzindo.
    config.compilation_mode(CompilationMode::Eager);
    config.wasm_simd(true);
    config.wasm_relaxed_simd(true);
    config.wasm_memory64(true);
    config.wasm_multi_memory(true);
    config.wasm_tail_call(true);
    config.wasm_bulk_memory(true);
    config.wasm_reference_types(true);
    config.wasm_multi_value(true);
    config.wasm_extended_const(true);
    config.wasm_custom_page_sizes(true);
    config.wasm_wide_arithmetic(true);
    config
}

impl Registry {
    fn new(limits: WasmLimits) -> Self {
        let engine = Engine::new(&engine_config(&limits));
        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.max_memory_bytes)
            .table_elements(limits.max_table_elements)
            .instances(limits.max_instances)
            .memories(256)
            .tables(256)
            .build();
        let mut store = Store::new(&engine, store_limits);
        store.limiter(|limits| limits);
        Self {
            engine,
            store: Rc::new(RefCell::new(store)),
            limits,
            modules: HashMap::new(),
            instances: HashMap::new(),
            memories: HashMap::new(),
            tables: HashMap::new(),
            globals: HashMap::new(),
            funcs: HashMap::new(),
            func_ids: HashMap::new(),
            memory_ids: HashMap::new(),
            shared_memory_ids: HashMap::new(),
            table_ids: HashMap::new(),
            global_ids: HashMap::new(),
            exposed_ids: Vec::new(),
            compile_cache: HashMap::new(),
            jit_instances: HashMap::new(),
            jit_func_refs: HashMap::new(),
            interp_instances: HashMap::new(),
            interp_func_refs: HashMap::new(),
            interp_memory_refs: HashMap::new(),
            interp_table_refs: HashMap::new(),
            interp_global_refs: HashMap::new(),
            interp_ref_objects: Vec::new(),
            interp_exn_objects: Vec::new(),
            func_callable_roots: HashMap::new(),
            host_placeholder_funcs: HashMap::new(),
            jit_memory_refs: HashMap::new(),
            jit_global_refs: HashMap::new(),
            compile_cache_order: std::collections::VecDeque::new(),
            host_user_roots: HashMap::new(),
            tags: HashMap::new(),
            tag_ids_by_identity: HashMap::new(),
            foreign_errors: HashMap::new(),
            next_foreign_token: 1,
            exn_objects: Vec::new(),
            genuine_exceptions: Vec::new(),
            gc_objects: Vec::new(),
            jit_tables: HashMap::new(),
            jit_globals: HashMap::new(),
            next_id: 1,
            pending: Arc::new(Mutex::new(None)),
            depth: 0,
            deadline: None,
            can_block: false,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Registra uma `Func` (exportada, host ou via funcref),
    /// deduplicando por identidade do handle p/ `===` no JS.
    fn register_func(&mut self, func: Func) -> u64 {
        let key = format!("{func:?}");
        if let Some(id) = self.func_ids.get(&key) {
            return *id;
        }
        let ty = {
            let store = self.store.borrow();
            func.ty(&*store)
        };
        let id = self.alloc_id();
        self.func_ids.insert(key, id);
        self.funcs.insert(
            id,
            FuncEntry {
                func,
                params: ty
                    .params()
                    .iter()
                    .map(|t| MetaVal::from_val_type(*t))
                    .collect(),
                results: ty
                    .results()
                    .iter()
                    .map(|t| MetaVal::from_val_type(*t))
                    .collect(),
            },
        );
        id
    }

    fn register_memory(&mut self, memory: Memory) -> u64 {
        let key = format!("{memory:?}");
        if let Some(id) = self.memory_ids.get(&key) {
            return *id;
        }
        let id = self.alloc_id();
        self.memory_ids.insert(key, id);
        self.memories.insert(
            id,
            MemoryEntry {
                memory: Some(memory),
                shared: None,
                token: None,
                exposed: false,
                buffer_root: None,
                buffer_len: 0,
                buffer_current: false,
            },
        );
        id
    }

    /// Registra memória shared por identidade do `Arc` (dedup:
    /// mesmo handle = mesmo id/objeto JS neste contexto) e devolve
    /// `(id, token)` — o token vai no objeto JS p/ structured
    /// clone reconhecer a memória em qualquer contexto.
    fn register_shared_memory(&mut self, handle: Arc<SharedMemory>) -> (u64, String) {
        let key = Arc::as_ptr(&handle) as usize;
        if let Some(id) = self.shared_memory_ids.get(&key).copied() {
            if let Some(entry) = self.memories.get(&id) {
                if let Some(token) = &entry.token {
                    return (id, token.clone());
                }
            }
        }
        let token = shared_memory_token(&handle);
        let id = self.alloc_id();
        self.shared_memory_ids.insert(key, id);
        self.memories.insert(
            id,
            MemoryEntry {
                memory: None,
                shared: Some(handle),
                token: Some(token.clone()),
                exposed: false,
                buffer_root: None,
                buffer_len: 0,
                buffer_current: false,
            },
        );
        (id, token)
    }

    /// Como [`Registry::register_shared_memory`], mas sempre um
    /// id/objeto novo: structured clone de `Memory` cria objeto
    /// novo sobre a mesma memória (identidade do objeto não
    /// atravessa o clone; o backing sim). Não mexe no dedup.
    fn register_shared_memory_clone(&mut self, handle: Arc<SharedMemory>) -> (u64, String) {
        let token = shared_memory_token(&handle);
        let id = self.alloc_id();
        self.memories.insert(
            id,
            MemoryEntry {
                memory: None,
                shared: Some(handle),
                token: Some(token.clone()),
                exposed: false,
                buffer_root: None,
                buffer_len: 0,
                buffer_current: false,
            },
        );
        (id, token)
    }

    fn shared_handle(&self, id: u64) -> Option<Arc<SharedMemory>> {
        self.memories.get(&id).and_then(|e| e.shared.clone())
    }

    fn register_table(&mut self, table: Table) -> u64 {
        let key = format!("{table:?}");
        if let Some(id) = self.table_ids.get(&key) {
            return *id;
        }
        let id = self.alloc_id();
        self.table_ids.insert(key, id);
        self.tables.insert(id, table);
        id
    }

    fn register_global(&mut self, global: Global) -> u64 {
        let key = format!("{global:?}");
        if let Some(id) = self.global_ids.get(&key) {
            return *id;
        }
        let id = self.alloc_id();
        self.global_ids.insert(key, id);
        self.globals.insert(id, global);
        id
    }

    /// WASM vai executar (pode escrever em qualquer memória
    /// exposta): buffers JS deixam de ser autoritativos.
    fn invalidate_buffers(&mut self) {
        for index in 0..self.exposed_ids.len() {
            let id = self.exposed_ids[index];
            if let Some(entry) = self.memories.get_mut(&id) {
                entry.buffer_current = false;
            }
        }
    }

    /// Marca memória como exposta (sync nas fronteiras), uma vez.
    fn mark_exposed(&mut self, id: u64) {
        if let Some(entry) = self.memories.get_mut(&id) {
            if !entry.exposed {
                entry.exposed = true;
                self.exposed_ids.push(id);
            }
        }
    }
}

type SharedRegistry = Rc<RefCell<Registry>>;

// ---------------------------------------------------------------------------
// Token opaco de memória shared (structured clone)
// ---------------------------------------------------------------------------
//
// O objeto JS `WebAssembly.Memory` shared carrega, em propriedade
// não-enumerável `__tg_wasm_memory_token`, um token aleatório de
// 128 bits (`/dev/urandom`, hex) prefixado `tgmem:`. O registro
// global abaixo mapeia token -> `Weak<SharedMemory>` (e o reverso
// por ponteiro, p/ o mesmo handle reusar o mesmo token). É assim
// que `structured_clone::from_js` reconhece a memória sem
// depender do registro do contexto de origem, e que um token
// forjado/expirado vira `DataCloneError` em vez de objeto plano.
// Não é segredo de autenticação: quem tem o objeto JS pode ler o
// próprio token (getOwnPropertyNames), mas adivinhar o token de
// outra memória é 2^-128; e o token só resolve p/ uma memória que
// já é compartilhável por postMessage de qualquer forma. Entradas
// mortas (Weak expirado) são limpas preguiçosamente no acesso.

struct SharedTokenRegistry {
    by_token: HashMap<String, Weak<SharedMemory>>,
    by_ptr: HashMap<usize, String>,
}

static SHARED_TOKENS: Mutex<Option<SharedTokenRegistry>> = Mutex::new(None);

fn random_token_hex() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        // Fallback declarado (sem /dev/urandom): mistura relógio,
        // pid e contador atômico. Mais fraco que 128 bits de
        // entropia, mas o token continua não-sequencial.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ (u64::from(std::process::id()) << 32)
            ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        let mut state = seed;
        for chunk in bytes.chunks_mut(8) {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).rotate_left(23);
            state ^= state >> 29;
            chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Token estável do handle (cria e registra na primeira vez).
fn shared_memory_token(handle: &Arc<SharedMemory>) -> String {
    let ptr = Arc::as_ptr(handle) as usize;
    let mut guard = SHARED_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    let registry = guard.get_or_insert_with(|| SharedTokenRegistry {
        by_token: HashMap::new(),
        by_ptr: HashMap::new(),
    });
    if let Some(token) = registry.by_ptr.get(&ptr) {
        if registry.by_token.get(token).is_some_and(|weak| {
            weak.upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, handle))
        }) {
            return token.clone();
        }
    }
    let token = format!("tgmem:{}", random_token_hex());
    registry
        .by_token
        .insert(token.clone(), Arc::downgrade(handle));
    registry.by_ptr.insert(ptr, token.clone());
    token
}

/// Resolve o token de um objeto `Memory` shared p/ o handle vivo.
/// `None` = token desconhecido, expirado ou forjado.
pub(crate) fn shared_memory_for_token(token: &str) -> Option<Arc<SharedMemory>> {
    let mut guard = SHARED_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    let registry = guard.as_mut()?;
    let weak = registry.by_token.get(token)?.clone();
    match weak.upgrade() {
        Some(handle) => Some(handle),
        None => {
            registry.by_token.remove(token);
            registry.by_ptr.retain(|_, t| t != token);
            None
        }
    }
}

struct WasmCapture(SharedRegistry);

impl Clone for WasmCapture {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl Finalize for WasmCapture {}

// SAFETY: só guarda Rc<RefCell<Registry>> com dados Rust; os objetos
// JS vivos (imports, buffers, externrefs) ficam enraizados no array
// JS `__tg_wasm_roots`, nunca só aqui.
unsafe impl Trace for WasmCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

// ---------------------------------------------------------------------------
// Roots JS (imports, buffers, externrefs vivos p/ o GC do Boa)
// ---------------------------------------------------------------------------

fn roots_object(_shared: &SharedRegistry, ctx: &mut Context) -> WasmResult<JsObject> {
    let global = ctx.global_object();
    let value = global
        .get(js_string!("__tg_wasm_roots"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("__tg_wasm_roots ausente (shim não instalado)"))?;
    Ok(obj)
}

fn root_push(shared: &SharedRegistry, ctx: &mut Context, value: JsValue) -> WasmResult<u64> {
    let roots = JsArray::from_object(roots_object(shared, ctx)?)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let length = roots
        .push(value, ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let length = length.as_number().unwrap_or(0.0) as u64;
    if length > 1_000_000 {
        let _ = roots.pop(ctx);
        return Err(WasmError::Range(
            "limite de objetos JS enraizados pelo WASM".to_string(),
        ));
    }
    Ok(length.saturating_sub(1))
}

fn root_get(shared: &SharedRegistry, ctx: &mut Context, index: u64) -> WasmResult<JsValue> {
    let roots = roots_object(shared, ctx)?;
    roots
        .get(index as usize, ctx)
        .map_err(|e| WasmError::Js(e.to_string()))
}

fn root_set(
    shared: &SharedRegistry,
    ctx: &mut Context,
    index: u64,
    value: JsValue,
) -> WasmResult<()> {
    let roots = roots_object(shared, ctx)?;
    roots
        .create_data_property_or_throw(index as usize, value, ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Conversão de valores JS <-> WASM (ToWebAssemblyValue / ToJSValue)
// ---------------------------------------------------------------------------

fn val_type_name(ty: ValType) -> &'static str {
    match ty {
        ValType::I32 => "i32",
        ValType::I64 => "i64",
        ValType::F32 => "f32",
        ValType::F64 => "f64",
        ValType::V128 => "v128",
        ValType::FuncRef => "funcref",
        ValType::ExternRef => "externref",
    }
}

fn parse_val_type(name: &str) -> WasmResult<ValType> {
    match name {
        "i32" => Ok(ValType::I32),
        "i64" => Ok(ValType::I64),
        "f32" => Ok(ValType::F32),
        "f64" => Ok(ValType::F64),
        "v128" => Ok(ValType::V128),
        "funcref" | "anyfunc" => Ok(ValType::FuncRef),
        "externref" => Ok(ValType::ExternRef),
        other => Err(type_err(format!("tipo de valor desconhecido: {other}"))),
    }
}

/// Tipo de valor na fronteira JS, incluindo `exnref` (que o wasmi
/// não representa): metadados de módulo EH vêm do JIT, não do wasmi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaVal {
    I32,
    I64,
    F32,
    F64,
    V128,
    FuncRef,
    ExternRef,
    ExnRef,
    /// Hierarquia any (any/eq/i31/array/struct/none/concreto).
    Gc {
        nullable: bool,
        heap: CanonHeap,
    },
    /// Tipo concreto de função `(ref $f)` (id canônico).
    ConcreteFunc {
        nullable: bool,
        canon: u64,
    },
}

impl MetaVal {
    fn name(self) -> String {
        match self {
            MetaVal::I32 => "i32".to_string(),
            MetaVal::I64 => "i64".to_string(),
            MetaVal::F32 => "f32".to_string(),
            MetaVal::F64 => "f64".to_string(),
            MetaVal::V128 => "v128".to_string(),
            MetaVal::FuncRef | MetaVal::ConcreteFunc { .. } => "funcref".to_string(),
            MetaVal::ExternRef => "externref".to_string(),
            MetaVal::ExnRef => "exnref".to_string(),
            MetaVal::Gc { heap, .. } => match heap {
                CanonHeap::Abstract(abs) => abs.name().to_string(),
                CanonHeap::Concrete(id) => match wasm_gc::stored_def(id).map(|d| d.kind) {
                    Some(StoredKind::Struct { .. }) => "structref".to_string(),
                    Some(StoredKind::Array { .. }) => "arrayref".to_string(),
                    _ => "anyref".to_string(),
                },
            },
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "i32" => MetaVal::I32,
            "i64" => MetaVal::I64,
            "f32" => MetaVal::F32,
            "f64" => MetaVal::F64,
            "v128" => MetaVal::V128,
            "funcref" | "anyfunc" => MetaVal::FuncRef,
            "externref" => MetaVal::ExternRef,
            "exnref" => MetaVal::ExnRef,
            "anyref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Any),
            },
            "eqref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Eq),
            },
            "i31ref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::I31),
            },
            "arrayref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Array),
            },
            "structref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Struct),
            },
            "noneref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::None),
            },
            "noexternref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::NoExtern),
            },
            "nofuncref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::NoFunc),
            },
            "noexnref" => MetaVal::Gc {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::NoExn),
            },
            _ => return None,
        })
    }

    fn from_val_type(ty: ValType) -> Self {
        match ty {
            ValType::I32 => MetaVal::I32,
            ValType::I64 => MetaVal::I64,
            ValType::F32 => MetaVal::F32,
            ValType::F64 => MetaVal::F64,
            ValType::V128 => MetaVal::V128,
            ValType::FuncRef => MetaVal::FuncRef,
            ValType::ExternRef => MetaVal::ExternRef,
        }
    }

    fn to_val_type(self) -> Option<ValType> {
        Some(match self {
            MetaVal::I32 => ValType::I32,
            MetaVal::I64 => ValType::I64,
            MetaVal::F32 => ValType::F32,
            MetaVal::F64 => ValType::F64,
            MetaVal::V128 => ValType::V128,
            MetaVal::FuncRef => ValType::FuncRef,
            MetaVal::ExternRef => ValType::ExternRef,
            MetaVal::ExnRef | MetaVal::Gc { .. } | MetaVal::ConcreteFunc { .. } => return None,
        })
    }

    fn from_jit_type(info: &wasm_jit::ModuleInfo, ty: JitType) -> Self {
        match info.canon_val(ty) {
            Some(stored) => Self::from_stored_val(stored),
            None => MetaVal::I32,
        }
    }

    fn from_stored_val(val: StoredVal) -> Self {
        match val {
            StoredVal::I32 => MetaVal::I32,
            StoredVal::I64 => MetaVal::I64,
            StoredVal::F32 => MetaVal::F32,
            StoredVal::F64 => MetaVal::F64,
            StoredVal::V128 => MetaVal::V128,
            StoredVal::Ref { nullable, heap } => match heap {
                CanonHeap::Abstract(AbstractHeap::Func | AbstractHeap::NoFunc) => MetaVal::FuncRef,
                CanonHeap::Abstract(AbstractHeap::Exn | AbstractHeap::NoExn) => MetaVal::ExnRef,
                CanonHeap::Abstract(AbstractHeap::Extern | AbstractHeap::NoExtern) => {
                    MetaVal::ExternRef
                }
                CanonHeap::Concrete(id)
                    if matches!(
                        wasm_gc::stored_def(id).map(|d| d.kind),
                        Some(StoredKind::Func { .. })
                    ) =>
                {
                    MetaVal::ConcreteFunc {
                        nullable,
                        canon: id,
                    }
                }
                heap => MetaVal::Gc { nullable, heap },
            },
        }
    }

    fn stored_val(self) -> StoredVal {
        match self {
            MetaVal::I32 => StoredVal::I32,
            MetaVal::I64 => StoredVal::I64,
            MetaVal::F32 => StoredVal::F32,
            MetaVal::F64 => StoredVal::F64,
            MetaVal::V128 => StoredVal::V128,
            MetaVal::FuncRef => StoredVal::Ref {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Func),
            },
            MetaVal::ExternRef => StoredVal::Ref {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Extern),
            },
            MetaVal::ExnRef => StoredVal::Ref {
                nullable: true,
                heap: CanonHeap::Abstract(AbstractHeap::Exn),
            },
            MetaVal::Gc { nullable, heap } => StoredVal::Ref { nullable, heap },
            MetaVal::ConcreteFunc { nullable, canon } => StoredVal::Ref {
                nullable,
                heap: CanonHeap::Concrete(canon),
            },
        }
    }

    fn jit_type(self) -> JitType {
        match self {
            MetaVal::I32 => JitType::I32,
            MetaVal::I64 => JitType::I64,
            MetaVal::F32 => JitType::F32,
            MetaVal::F64 => JitType::F64,
            MetaVal::V128 => JitType::V128,
            MetaVal::FuncRef | MetaVal::ConcreteFunc { .. } => JitType::Ref(RefKind::Func),
            MetaVal::ExternRef => JitType::Ref(RefKind::Extern),
            MetaVal::ExnRef => JitType::Ref(RefKind::Exn),
            MetaVal::Gc { nullable, .. } => JitType::Ref(RefKind::Gc {
                nullable,
                heap: wasm_gc::ModuleHeap::Abstract(AbstractHeap::Any),
            }),
        }
    }

    fn is_gc(self) -> bool {
        matches!(self, MetaVal::Gc { .. })
    }
}

/// Tipo externo nos metadados do módulo (imports/exports),
/// incluindo tag (EH), que o wasmi não representa.
#[derive(Debug, Clone, PartialEq)]
enum MetaExtern {
    Func {
        params: Vec<MetaVal>,
        results: Vec<MetaVal>,
    },
    Memory {
        minimum: u64,
        maximum: Option<u64>,
        memory64: bool,
        shared: bool,
    },
    Table {
        element: MetaVal,
        minimum: u64,
        maximum: Option<u64>,
        table64: bool,
    },
    Global {
        value: MetaVal,
        mutable: bool,
    },
    Tag {
        params: Vec<MetaVal>,
    },
}

impl MetaExtern {
    fn from_extern_type(ty: &ExternType) -> Self {
        match ty {
            ExternType::Func(func) => MetaExtern::Func {
                params: func
                    .params()
                    .iter()
                    .map(|t| MetaVal::from_val_type(*t))
                    .collect(),
                results: func
                    .results()
                    .iter()
                    .map(|t| MetaVal::from_val_type(*t))
                    .collect(),
            },
            ExternType::Memory(memory) => MetaExtern::Memory {
                minimum: memory.minimum(),
                maximum: memory.maximum(),
                memory64: memory.is_64(),
                // wasmi não tem memória shared.
                shared: false,
            },
            ExternType::Table(table) => MetaExtern::Table {
                element: match table.element() {
                    RefType::Func => MetaVal::FuncRef,
                    RefType::Extern => MetaVal::ExternRef,
                },
                minimum: table.minimum(),
                maximum: table.maximum(),
                table64: table.is_64(),
            },
            ExternType::Global(global) => MetaExtern::Global {
                value: MetaVal::from_val_type(global.content()),
                mutable: matches!(global.mutability(), Mutability::Var),
            },
        }
    }

    fn json(&self) -> serde_json::Value {
        match self {
            MetaExtern::Func { params, results } => serde_json::json!({
                "kind": "function",
                "params": params.iter().map(|t| t.name()).collect::<Vec<_>>(),
                "results": results.iter().map(|t| t.name()).collect::<Vec<_>>(),
            }),
            MetaExtern::Memory {
                minimum,
                maximum,
                memory64,
                shared,
            } => serde_json::json!({
                "kind": "memory",
                "minimum": minimum,
                "maximum": maximum,
                "address": if *memory64 { "i64" } else { "i32" },
                "shared": shared,
            }),
            MetaExtern::Table {
                element,
                minimum,
                maximum,
                table64,
            } => serde_json::json!({
                "kind": "table",
                "element": element.name(),
                "minimum": minimum,
                "maximum": maximum,
                "address": if *table64 { "i64" } else { "i32" },
            }),
            MetaExtern::Global { value, mutable } => serde_json::json!({
                "kind": "global",
                "value": value.name(),
                "mutable": mutable,
            }),
            MetaExtern::Tag { params } => serde_json::json!({
                "kind": "tag",
                "parameters": params.iter().map(|t| t.name()).collect::<Vec<_>>(),
            }),
        }
    }
}

/// Metadados de módulo (imports/exports/custom sections) sem
/// depender do wasmi: módulo EH só existe no JIT.
#[derive(Debug, Clone, Default)]
struct ModuleMeta {
    imports: Vec<(String, String, MetaExtern)>,
    exports: Vec<(String, MetaExtern)>,
    custom_sections: Vec<(String, Vec<u8>)>,
}

impl ModuleMeta {
    fn from_wasmi(module: &Module) -> Self {
        Self {
            imports: module
                .imports()
                .map(|import| {
                    (
                        import.module().to_string(),
                        import.name().to_string(),
                        MetaExtern::from_extern_type(import.ty()),
                    )
                })
                .collect(),
            exports: module
                .exports()
                .map(|export| {
                    (
                        export.name().to_string(),
                        MetaExtern::from_extern_type(export.ty()),
                    )
                })
                .collect(),
            custom_sections: module
                .custom_sections()
                .map(|section| (section.name().to_string(), section.data().to_vec()))
                .collect(),
        }
    }

    fn from_jit(jit: &JitModule, bytes: &[u8]) -> Self {
        let info = &jit.info;
        let sig_meta = |type_index: u32| -> (Vec<MetaVal>, Vec<MetaVal>) {
            match info.types.get(type_index as usize) {
                Some(Some(sig)) => (
                    sig.params
                        .iter()
                        .map(|t| MetaVal::from_jit_type(info, *t))
                        .collect(),
                    sig.results
                        .iter()
                        .map(|t| MetaVal::from_jit_type(info, *t))
                        .collect(),
                ),
                _ => (Vec::new(), Vec::new()),
            }
        };
        let imports = info
            .all_imports
            .iter()
            .map(|import| match import {
                JitImportInfo::Func {
                    module,
                    name,
                    func_index,
                } => {
                    let type_index = info
                        .func_types
                        .get(*func_index as usize)
                        .copied()
                        .unwrap_or(0);
                    let (params, results) = sig_meta(type_index);
                    (
                        module.clone(),
                        name.clone(),
                        MetaExtern::Func { params, results },
                    )
                }
                JitImportInfo::Tag {
                    module,
                    name,
                    tag_index,
                } => {
                    let type_index = info
                        .tags
                        .get(*tag_index as usize)
                        .map(|tag| tag.type_index)
                        .unwrap_or(0);
                    let (params, _) = sig_meta(type_index);
                    (module.clone(), name.clone(), MetaExtern::Tag { params })
                }
                JitImportInfo::Memory {
                    module,
                    name,
                    memory_index,
                } => {
                    let memory = info.memories.get(*memory_index as usize);
                    (
                        module.clone(),
                        name.clone(),
                        MetaExtern::Memory {
                            minimum: memory.map(|m| m.minimum).unwrap_or(0),
                            maximum: memory.and_then(|m| m.maximum),
                            memory64: memory.map(|m| m.memory64).unwrap_or(false),
                            shared: memory.map(|m| m.shared).unwrap_or(false),
                        },
                    )
                }
                JitImportInfo::Table {
                    module,
                    name,
                    table_index,
                } => {
                    let table = info.tables.get(*table_index as usize);
                    (
                        module.clone(),
                        name.clone(),
                        MetaExtern::Table {
                            element: table
                                .map(|t| MetaVal::from_jit_type(info, t.elem))
                                .unwrap_or(MetaVal::FuncRef),
                            minimum: table.map(|t| u64::from(t.minimum)).unwrap_or(0),
                            maximum: table.and_then(|t| t.maximum.map(u64::from)),
                            table64: false,
                        },
                    )
                }
                JitImportInfo::Global {
                    module,
                    name,
                    global_index,
                } => {
                    let global = info.globals.get(*global_index as usize);
                    (
                        module.clone(),
                        name.clone(),
                        MetaExtern::Global {
                            value: global
                                .map(|g| MetaVal::from_jit_type(info, g.ty))
                                .unwrap_or(MetaVal::I32),
                            mutable: global.map(|g| g.mutable).unwrap_or(false),
                        },
                    )
                }
            })
            .collect();
        let exports = info
            .exports
            .iter()
            .map(|(name, kind, index)| {
                let meta = match kind {
                    JitExportKind::Func => {
                        let type_index = info.func_types.get(*index as usize).copied().unwrap_or(0);
                        let (params, results) = sig_meta(type_index);
                        MetaExtern::Func { params, results }
                    }
                    JitExportKind::Memory => {
                        let memory = info.memories.get(*index as usize);
                        MetaExtern::Memory {
                            minimum: memory.map(|m| m.minimum).unwrap_or(0),
                            maximum: memory.and_then(|m| m.maximum),
                            memory64: memory.map(|m| m.memory64).unwrap_or(false),
                            shared: memory.map(|m| m.shared).unwrap_or(false),
                        }
                    }
                    JitExportKind::Global => {
                        let global = info.globals.get(*index as usize);
                        MetaExtern::Global {
                            value: global
                                .map(|g| MetaVal::from_jit_type(info, g.ty))
                                .unwrap_or(MetaVal::I32),
                            mutable: global.map(|g| g.mutable).unwrap_or(false),
                        }
                    }
                    JitExportKind::Table => {
                        let table = info.tables.get(*index as usize);
                        MetaExtern::Table {
                            element: table
                                .map(|t| MetaVal::from_jit_type(info, t.elem))
                                .unwrap_or(MetaVal::FuncRef),
                            minimum: table.map(|t| u64::from(t.minimum)).unwrap_or(0),
                            maximum: table.and_then(|t| t.maximum.map(u64::from)),
                            table64: false,
                        }
                    }
                    JitExportKind::Tag => {
                        let type_index = info
                            .tags
                            .get(*index as usize)
                            .map(|tag| tag.type_index)
                            .unwrap_or(0);
                        let (params, _) = sig_meta(type_index);
                        MetaExtern::Tag { params }
                    }
                };
                (name.clone(), meta)
            })
            .collect();
        let mut custom_sections = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            match payload {
                Ok(wasmparser::Payload::CustomSection(section)) => {
                    custom_sections.push((section.name().to_string(), section.data().to_vec()));
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Self {
            imports,
            exports,
            custom_sections,
        }
    }

    fn from_interp(module: &InterpModule) -> Self {
        let sig_meta = |type_index: u32| -> (Vec<MetaVal>, Vec<MetaVal>) {
            match module
                .func_sigs
                .get(type_index as usize)
                .and_then(|s| s.as_ref())
            {
                Some((params, results)) => (
                    params
                        .iter()
                        .map(|t| MetaVal::from_stored_val(*t))
                        .collect(),
                    results
                        .iter()
                        .map(|t| MetaVal::from_stored_val(*t))
                        .collect(),
                ),
                None => (Vec::new(), Vec::new()),
            }
        };
        let imports = module
            .imports
            .iter()
            .map(|import| {
                let meta = match &import.kind {
                    wasm_interp::ImportKind::Func { type_index } => {
                        let (params, results) = sig_meta(*type_index);
                        MetaExtern::Func { params, results }
                    }
                    wasm_interp::ImportKind::Table(info) => MetaExtern::Table {
                        element: MetaVal::from_stored_val(info.elem),
                        minimum: info.minimum,
                        maximum: info.maximum,
                        table64: info.table64,
                    },
                    wasm_interp::ImportKind::Memory(info) => MetaExtern::Memory {
                        minimum: info.minimum,
                        maximum: info.maximum,
                        memory64: info.memory64,
                        shared: info.shared,
                    },
                    wasm_interp::ImportKind::Global(info) => MetaExtern::Global {
                        value: MetaVal::from_stored_val(info.ty),
                        mutable: info.mutable,
                    },
                    wasm_interp::ImportKind::Tag { type_index } => {
                        let (params, _) = sig_meta(*type_index);
                        MetaExtern::Tag { params }
                    }
                };
                (import.module.clone(), import.name.clone(), meta)
            })
            .collect();
        let exports = module
            .exports
            .iter()
            .map(|(name, kind, index)| {
                let index = *index as usize;
                let meta = match kind {
                    wasm_interp::ExportKind::Func => {
                        let type_index = module.func_types.get(index).copied().unwrap_or(0);
                        let (params, results) = sig_meta(type_index);
                        MetaExtern::Func { params, results }
                    }
                    wasm_interp::ExportKind::Memory => {
                        let info = module.memories.get(index);
                        MetaExtern::Memory {
                            minimum: info.map(|m| m.minimum).unwrap_or(0),
                            maximum: info.and_then(|m| m.maximum),
                            memory64: info.map(|m| m.memory64).unwrap_or(false),
                            shared: info.map(|m| m.shared).unwrap_or(false),
                        }
                    }
                    wasm_interp::ExportKind::Table => {
                        let info = module.tables.get(index);
                        MetaExtern::Table {
                            element: info
                                .map(|t| MetaVal::from_stored_val(t.elem))
                                .unwrap_or(MetaVal::FuncRef),
                            minimum: info.map(|t| t.minimum).unwrap_or(0),
                            maximum: info.and_then(|t| t.maximum),
                            table64: info.map(|t| t.table64).unwrap_or(false),
                        }
                    }
                    wasm_interp::ExportKind::Global => {
                        let info = module.globals.get(index);
                        MetaExtern::Global {
                            value: info
                                .map(|g| MetaVal::from_stored_val(g.ty))
                                .unwrap_or(MetaVal::I32),
                            mutable: info.map(|g| g.mutable).unwrap_or(false),
                        }
                    }
                    wasm_interp::ExportKind::Tag => {
                        let type_index = module
                            .tags
                            .get(index)
                            .map(|tag| tag.type_index)
                            .unwrap_or(0);
                        let (params, _) = sig_meta(type_index);
                        MetaExtern::Tag { params }
                    }
                };
                (name.clone(), meta)
            })
            .collect();
        Self {
            imports,
            exports,
            custom_sections: module.custom_sections.clone(),
        }
    }

    fn json(&self) -> serde_json::Value {
        let imports: Vec<serde_json::Value> = self
            .imports
            .iter()
            .map(|(module, name, ty)| {
                let mut entry = ty.json();
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("module".to_string(), serde_json::json!(module));
                    obj.insert("name".to_string(), serde_json::json!(name));
                }
                entry
            })
            .collect();
        let exports: Vec<serde_json::Value> = self
            .exports
            .iter()
            .map(|(name, ty)| {
                let mut entry = ty.json();
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("name".to_string(), serde_json::json!(name));
                }
                entry
            })
            .collect();
        serde_json::json!({ "imports": imports, "exports": exports })
    }
}

/// Descritor JSON de um tipo externo (imports/exports p/ o shim).
fn extern_type_json(ty: &ExternType) -> serde_json::Value {
    match ty {
        ExternType::Func(func) => serde_json::json!({
            "kind": "function",
            "params": func.params().iter().map(|t| val_type_name(*t)).collect::<Vec<_>>(),
            "results": func.results().iter().map(|t| val_type_name(*t)).collect::<Vec<_>>(),
        }),
        ExternType::Table(table) => serde_json::json!({
            "kind": "table",
            "element": match table.element() {
                RefType::Func => "funcref",
                RefType::Extern => "externref",
            },
            "minimum": table.minimum(),
            "maximum": table.maximum(),
            "address": if table.is_64() { "i64" } else { "i32" },
        }),
        ExternType::Memory(memory) => serde_json::json!({
            "kind": "memory",
            "minimum": memory.minimum(),
            "maximum": memory.maximum(),
            "address": if memory.is_64() { "i64" } else { "i32" },
            "shared": false,
        }),
        ExternType::Global(global) => serde_json::json!({
            "kind": "global",
            "value": val_type_name(global.content()),
            "mutable": matches!(global.mutability(), Mutability::Var),
        }),
    }
}

fn to_int32(value: &JsValue, ctx: &mut Context) -> WasmResult<i32> {
    // Caminho quente: argumento já é inteiro JS (o comum no glue).
    if let JsValue::Integer(int) = value {
        return Ok(*int);
    }
    let number = match value {
        JsValue::Rational(float) => *float,
        JsValue::Boolean(flag) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        _ => value
            .to_number(ctx)
            .map_err(|_| type_err("valor não conversível p/ i32"))?,
    };
    if !number.is_finite() {
        return Ok(0);
    }
    let truncated = number.trunc();
    let modulo = truncated.rem_euclid(4_294_967_296.0);
    Ok((modulo as u32) as i32)
}

fn to_f64(value: &JsValue, ctx: &mut Context) -> WasmResult<f64> {
    match value {
        JsValue::Integer(int) => Ok(f64::from(*int)),
        JsValue::Rational(float) => Ok(*float),
        JsValue::Boolean(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        _ => value
            .to_number(ctx)
            .map_err(|_| type_err("valor não conversível p/ número")),
    }
}

fn bigint_to_i64_wrapping(big: &JsBigInt) -> i64 {
    // ToBigInt64: módulo 2^64 sobre a representação decimal.
    let text = big.to_string_radix(10);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let mut acc: u64 = 0;
    for byte in digits.bytes() {
        if byte.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u64::from(byte - b'0'));
        }
    }
    if negative {
        acc = acc.wrapping_neg();
    }
    acc as i64
}

/// Marcador de funcref atravessando a fronteira nativo<->shim:
/// `{__tgWasmFunc: id, params: [...], results: [...]}`.
fn funcref_marker(ctx: &mut Context, shared: &SharedRegistry, func: Func) -> JsValue {
    let mut reg = shared.borrow_mut();
    let id = reg.register_func(func);
    let (params, results) = match reg.funcs.get(&id) {
        Some(entry) => (
            entry.params.iter().map(|t| t.name()).collect::<Vec<_>>(),
            entry.results.iter().map(|t| t.name()).collect::<Vec<_>>(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let user_root = reg.host_user_roots.get(&id).copied();
    drop(reg);
    let obj = JsObject::with_object_proto(ctx.intrinsics());
    let _ = obj.create_data_property_or_throw(
        js_string!("__tgWasmFunc"),
        JsValue::from(id as f64),
        ctx,
    );
    if let Some(user_root) = user_root {
        let _ = obj.create_data_property_or_throw(
            js_string!("__tgWasmUserRoot"),
            JsValue::from(user_root as f64),
            ctx,
        );
    }
    let params_js = JsArray::from_iter(
        params.into_iter().map(|p| JsValue::from(JsString::from(p))),
        ctx,
    );
    let results_js = JsArray::from_iter(
        results
            .into_iter()
            .map(|r| JsValue::from(JsString::from(r))),
        ctx,
    );
    let _ = obj.create_data_property_or_throw(js_string!("params"), JsValue::from(params_js), ctx);
    let _ =
        obj.create_data_property_or_throw(js_string!("results"), JsValue::from(results_js), ctx);
    JsValue::from(obj)
}

fn marker_func_id(value: &JsValue, ctx: &mut Context) -> Option<u64> {
    let obj = value.as_object()?;
    let id = obj.get(js_string!("__tgWasmFunc"), ctx).ok()?;
    id.as_number().map(|n| n as u64)
}

/// JS -> WASM. `value` já vem "embrulhado" pelo shim p/ funcref
/// (marcador) — os demais tipos são valores JS crus.
fn js_to_val(
    shared: &SharedRegistry,
    ctx: &mut Context,
    ty: ValType,
    value: &JsValue,
) -> WasmResult<Val> {
    match ty {
        ValType::I32 => Ok(Val::I32(to_int32(value, ctx)?)),
        ValType::I64 => match value {
            JsValue::BigInt(big) => Ok(Val::I64(bigint_to_i64_wrapping(big))),
            _ => Err(type_err("i64 exige BigInt na fronteira JS")),
        },
        ValType::F32 => Ok(Val::F32((to_f64(value, ctx)? as f32).into())),
        ValType::F64 => Ok(Val::F64(to_f64(value, ctx)?.into())),
        ValType::V128 => Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)")),
        ValType::FuncRef => {
            if value.is_null() || value.is_undefined() {
                return Ok(Val::FuncRef(Nullable::Null));
            }
            let id = marker_func_id(value, ctx)
                .ok_or_else(|| type_err("funcref exige função exportada do WASM ou null"))?;
            let func = shared
                .borrow()
                .funcs
                .get(&id)
                .map(|entry| entry.func)
                .ok_or_else(|| type_err("funcref desconhecida"))?;
            Ok(Val::FuncRef(Nullable::Val(func)))
        }
        ValType::ExternRef => {
            if value.is_null() {
                return Ok(Val::ExternRef(Nullable::Null));
            }
            let root = root_push(shared, ctx, value.clone())?;
            let store = shared.borrow().store.clone();
            let extern_ref = {
                let mut store = store.borrow_mut();
                ExternRef::new(&mut *store, root)
            };
            Ok(Val::ExternRef(Nullable::Val(extern_ref)))
        }
    }
}

/// WASM -> JS (funcref vira marcador p/ o shim desembrulhar).
fn val_to_js(shared: &SharedRegistry, ctx: &mut Context, value: &Val) -> WasmResult<JsValue> {
    match value {
        Val::I32(v) => Ok(JsValue::from(*v)),
        Val::I64(v) => Ok(JsValue::from(JsBigInt::from(*v))),
        Val::F32(v) => Ok(JsValue::from(f64::from(v.to_float()))),
        Val::F64(v) => Ok(JsValue::from(v.to_float())),
        Val::V128(_) => Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)")),
        Val::FuncRef(Nullable::Null) => Ok(JsValue::null()),
        Val::FuncRef(Nullable::Val(func)) => Ok(funcref_marker(ctx, shared, *func)),
        Val::ExternRef(Nullable::Null) => Ok(JsValue::null()),
        Val::ExternRef(Nullable::Val(extern_ref)) => {
            let store = shared.borrow().store.clone();
            let root = {
                let store = store.borrow();
                extern_ref.data(&*store).downcast_ref::<u64>().copied()
            };
            match root {
                Some(index) => root_get(shared, ctx, index),
                None => Ok(JsValue::null()),
            }
        }
    }
}

/// Executa `f` sobre os bytes de um BufferSource **sem copiar**
/// (módulo Unity tem dezenas de MB; copiar p/ compilar dobra o
/// pico de RAM). O objeto JS fica vivo durante a chamada.
fn with_buffer_source_bytes<R>(
    value: &JsValue,
    ctx: &mut Context,
    max: usize,
    f: impl FnOnce(&[u8]) -> WasmResult<R>,
) -> WasmResult<R> {
    let obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("esperado ArrayBuffer ou TypedArray"))?;
    let (buffer_obj, offset, length) = if let Ok(buffer) = JsArrayBuffer::from_object(obj.clone()) {
        let len = buffer.byte_length();
        (obj.clone(), 0usize, len)
    } else if let Ok(buffer) = JsSharedArrayBuffer::from_object(obj.clone()) {
        let len = buffer.byte_length();
        (obj.clone(), 0usize, len)
    } else if let Ok(view) = JsTypedArray::from_object(obj.clone()) {
        let buffer = view.buffer(ctx).map_err(|e| WasmError::Js(e.to_string()))?;
        let buffer_obj = buffer
            .as_object()
            .cloned()
            .ok_or_else(|| type_err("TypedArray sem buffer"))?;
        let offset = view
            .byte_offset(ctx)
            .map_err(|e| WasmError::Js(e.to_string()))?;
        let length = view
            .byte_length(ctx)
            .map_err(|e| WasmError::Js(e.to_string()))?;
        (buffer_obj, offset, length)
    } else if let Ok(view) = JsDataView::from_object(obj.clone()) {
        let buffer = view.buffer(ctx).map_err(|e| WasmError::Js(e.to_string()))?;
        let buffer_obj = buffer
            .as_object()
            .cloned()
            .ok_or_else(|| type_err("DataView sem buffer"))?;
        let offset = view
            .byte_offset(ctx)
            .map_err(|e| WasmError::Js(e.to_string()))? as usize;
        let length = view
            .byte_length(ctx)
            .map_err(|e| WasmError::Js(e.to_string()))? as usize;
        (buffer_obj, offset, length)
    } else {
        return Err(type_err("esperado ArrayBuffer ou TypedArray"));
    };
    if length > max {
        return Err(WasmError::Range(format!(
            "buffer de {length} bytes acima do limite de {max}"
        )));
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| type_err("view fora do buffer"))?;
    if let Ok(buffer) = JsSharedArrayBuffer::from_object(buffer_obj.clone()) {
        if end > buffer.byte_length() {
            return Err(type_err("view fora do buffer"));
        }
        // SAFETY: SAB vivo durante a chamada (objeto JS segurado
        // acima); faixa conferida contra byte_length corrente e o
        // comprimento de SAB só cresce. Leitura pode correr com
        // escrita de outra thread — semântica declarada de
        // BufferSource shared (compilar módulo que outro thread
        // está mutando é racy por desenho, como no browser).
        let slice =
            unsafe { std::slice::from_raw_parts(buffer.inner().as_ptr().add(offset), length) };
        return f(slice);
    }
    let buffer = JsArrayBuffer::from_object(buffer_obj)
        .map_err(|_| type_err("buffer destacado ou inválido"))?;
    let data = buffer
        .data()
        .ok_or_else(|| type_err("buffer destacado (detached)"))?;
    let slice = data
        .get(offset..end)
        .ok_or_else(|| type_err("view fora do buffer"))?;
    f(slice)
}

/// Hash rápido duplo (FxHash-like, 128 bits + tamanho) p/ o cache
/// de compilação. Não é criptográfico: colisão exigiria acertar
/// os dois hashes e o tamanho; o módulo cacheado ainda é validado
/// pelo wasmi na compilação original.
fn module_cache_key(bytes: &[u8]) -> (u64, u64, usize) {
    // Passada única calculando os dois hashes: módulo Unity tem
    // dezenas de MB e o hash roda a cada compile/validate.
    const K: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut hash_a: u64 = 0x243f_6a88_85a3_08d3;
    let mut hash_b: u64 = 0x1319_8a2e_0370_7344;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        hash_a = (hash_a.rotate_left(5) ^ word).wrapping_mul(K);
        hash_b = (hash_b.rotate_left(5) ^ word).wrapping_mul(K);
    }
    for byte in remainder {
        let byte = u64::from(*byte);
        hash_a = (hash_a.rotate_left(5) ^ byte).wrapping_mul(K);
        hash_b = (hash_b.rotate_left(5) ^ byte).wrapping_mul(K);
    }
    let len = bytes.len() as u64;
    (hash_a ^ len, hash_b ^ len, bytes.len())
}

fn jit_limits(limits: &WasmLimits) -> JitLimits {
    JitLimits {
        max_memory_bytes: limits.max_memory_bytes,
        max_table_elements: limits.max_table_elements,
        max_recursion_depth: limits.max_recursion_depth,
        call_deadline: limits.call_deadline,
        gc_heap_bytes: limits.gc_heap_bytes,
        max_pthreads: limits.max_pthreads,
        pthread_deadline: limits.pthread_deadline,
        max_pthread_stack_bytes: limits.max_pthread_stack_bytes,
    }
}

/// Tenta compilar p/ nativo via Cranelift (cache em disco por hash
/// do módulo). Qualquer falha — feature fora do JIT, codegen,
/// panic de terceiro — devolve None e o wasmi cobre, com o mesmo
/// comportamento observável de antes. `TG_WASM_JIT=0` desliga.
fn try_jit_compile(shared: &SharedRegistry, bytes: &[u8]) -> Option<Arc<JitModule>> {
    if std::env::var_os("TG_WASM_JIT").is_some_and(|value| value == "0") {
        return None;
    }
    let limits = jit_limits(&shared.borrow().limits);
    let cache_dir = wasm_jit::default_cache_dir();
    let bytes_owned = bytes.to_vec();
    let outcome = std::panic::catch_unwind(move || {
        wasm_jit::compile_module(&bytes_owned, &limits, cache_dir.as_deref())
    });
    match outcome {
        Ok(Ok(module)) => Some(module),
        Ok(Err(error)) => {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!("JIT compile falhou: {error}");
            }
            None
        }
        Err(_) => {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!("JIT compile panic");
            }
            None
        }
    }
}

/// O módulo exige threads de verdade (memória `shared` importada
/// ou definida, ou `memory.atomic.wait32/64`/`notify`)? Varredura
/// `wasmparser` dos bytes, sem validar: erro de parse devolve
/// `false` e quem compila reporta o erro de verdade. Módulo assim
/// é só-JIT (igual EH): nunca cai p/ tradução single-thread.
fn module_needs_jit_threads(bytes: &[u8]) -> bool {
    use wasmparser::{Operator, Payload, TypeRef};
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload {
            Ok(Payload::ImportSection(reader)) => {
                for import in reader {
                    match import {
                        Ok(import) => {
                            if let TypeRef::Memory(memory) = import.ty {
                                if memory.shared {
                                    return true;
                                }
                            }
                            // Import pthread conhecido (host fornece
                            // ou LinkError declarado): só-JIT, p/
                            // nunca cair no wasmi sem implementação.
                            if matches!(import.ty, TypeRef::Func(_))
                                && wasm_pthread::classify(import.module, import.name).is_some()
                            {
                                return true;
                            }
                        }
                        Err(_) => return false,
                    }
                }
            }
            Ok(Payload::MemorySection(reader)) => {
                for memory in reader {
                    match memory {
                        Ok(memory) if memory.shared => return true,
                        Ok(_) => {}
                        Err(_) => return false,
                    }
                }
            }
            Ok(Payload::CodeSectionEntry(body)) => {
                let Ok(operators) = body.get_operators_reader() else {
                    return false;
                };
                for operator in operators {
                    match operator {
                        Ok(
                            Operator::MemoryAtomicWait32 { .. }
                            | Operator::MemoryAtomicWait64 { .. }
                            | Operator::MemoryAtomicNotify { .. },
                        ) => return true,
                        Ok(_) => {}
                        Err(_) => return false,
                    }
                }
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Compila tentando o backend Cranelift primeiro, wasmi como
/// fallback/metadados e o interpretador próprio (Fase 2d) p/ os
/// módulos que o wasmi não compila (EH/GC/function-references,
/// threads shared/wait/notify) quando o JIT está desligado,
/// inelegível ou acima dos caps. Módulo só-nativo nunca cai p/
/// tradução single-thread silenciosa; fora do subconjunto do
/// interpretador (SIMD/wide-arithmetic/stringref/...) continua
/// `CompileError` declarado com o motivo. Tradução threads
/// single-thread só p/ módulo atômico sem shared/wait/notify.
fn compile_module(
    shared: &SharedRegistry,
    engine: &Engine,
    bytes: &[u8],
) -> WasmResult<CompiledModule> {
    let key = module_cache_key(bytes);
    if let Some(cached) = shared.borrow().compile_cache.get(&key) {
        return Ok(cached.clone());
    }
    let jit = try_jit_compile(shared, bytes);
    let (module, interp, meta, jit_only, interp_bytes) = if module_needs_jit_threads(bytes) {
        match &jit {
            Some(jit) => (
                None,
                None,
                ModuleMeta::from_jit(jit, bytes),
                true,
                Some(Arc::from(bytes)),
            ),
            None => match wasm_interp::compile(bytes) {
                Ok(interp) => {
                    let meta = ModuleMeta::from_interp(&interp);
                    (None, Some(interp), meta, true, None)
                }
                Err(reason) => {
                    return Err(WasmError::Compile(format!(
                        "módulo threads (memória shared ou memory.atomic.wait/notify) \
                         fora do JIT (inelegível, acima dos caps ou TG_WASM_JIT=0) e \
                         fora do subconjunto do interpretador: {reason}"
                    )));
                }
            },
        }
    } else {
        match Module::new(engine, bytes) {
            Ok(module) => {
                let meta = ModuleMeta::from_wasmi(&module);
                let meta = match &jit {
                    Some(jit) if !jit.info.tags.is_empty() => ModuleMeta::from_jit(jit, bytes),
                    _ => meta,
                };
                (Some(module), None, meta, false, None)
            }
            Err(original) => {
                if let Some(jit) = &jit {
                    (
                        None,
                        None,
                        ModuleMeta::from_jit(jit, bytes),
                        true,
                        Some(Arc::from(bytes)),
                    )
                } else if let Some(translated) = translate_threads_module(bytes) {
                    match Module::new(engine, &translated) {
                        Ok(module) => {
                            let meta = ModuleMeta::from_wasmi(&module);
                            (Some(module), None, meta, false, None)
                        }
                        Err(_) => match wasm_interp::compile(bytes) {
                            Ok(interp) => {
                                let meta = ModuleMeta::from_interp(&interp);
                                (None, Some(interp), meta, true, None)
                            }
                            Err(_) => {
                                return Err(WasmError::Compile(original.to_string()));
                            }
                        },
                    }
                } else {
                    match wasm_interp::compile(bytes) {
                        Ok(interp) => {
                            let meta = ModuleMeta::from_interp(&interp);
                            (None, Some(interp), meta, true, None)
                        }
                        Err(reason) => {
                            return Err(WasmError::Compile(format!(
                                "{original} (interpretador: {reason})"
                            )));
                        }
                    }
                }
            }
        }
    };
    let mut reg = shared.borrow_mut();
    const MAX_COMPILE_CACHE: usize = 64;
    while reg.compile_cache.len() >= MAX_COMPILE_CACHE {
        match reg.compile_cache_order.pop_front() {
            Some(oldest) => {
                reg.compile_cache.remove(&oldest);
            }
            None => break,
        }
    }
    reg.compile_cache_order.push_back(key);
    let compiled = (module, jit, interp, meta, jit_only, interp_bytes);
    reg.compile_cache.insert(key, compiled.clone());
    Ok(compiled)
}

// ---------------------------------------------------------------------------
// Sincronização memory.buffer (cópia nas fronteiras; ver docs do módulo)
// ---------------------------------------------------------------------------

/// Copia só os trechos diferentes: compara blocos de 64 KiB
/// (memcmp) e desce 4 KiB -> 64 B onde há diferença — heap limpo
/// custa uma varredura, heap sujo esparso copia só as linhas
/// sujas (antes copiava 4 KiB por byte sujo).
fn diff_copy(dst: &mut [u8], src: &[u8]) -> bool {
    let len = dst.len().min(src.len());
    let mut changed = false;
    let mut offset = 0usize;
    while offset < len {
        let end = (offset + 65_536).min(len);
        if dst[offset..end] != src[offset..end] {
            let mut sub = offset;
            while sub < end {
                let sub_end = (sub + 4096).min(end);
                if dst[sub..sub_end] != src[sub..sub_end] {
                    let mut line = sub;
                    while line < sub_end {
                        let line_end = (line + 64).min(sub_end);
                        if dst[line..line_end] != src[line..line_end] {
                            changed = true;
                            dst[line..line_end].copy_from_slice(&src[line..line_end]);
                        }
                        line = line_end;
                    }
                }
                sub = sub_end;
            }
        }
        offset = end;
    }
    changed
}

/// Heap grande (Unity/Godot: dezenas/centenas de MiB) sincroniza
/// em paralelo: a varredura é limitada por banda de memória e
/// escala com núcleos. Abaixo do limiar, thread não compensa.
fn diff_copy_bulk(dst: &mut [u8], src: &[u8]) -> bool {
    const PARALLEL_THRESHOLD: usize = 16 * 1024 * 1024;
    let len = dst.len().min(src.len());
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let threads = *THREADS.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8)
    });
    if len < PARALLEL_THRESHOLD || threads < 2 {
        return diff_copy(dst, src);
    }
    let chunk = (len / threads).div_ceil(65_536) * 65_536;
    let dst = &mut dst[..len];
    let src = &src[..len];
    std::thread::scope(|scope| {
        let handles: Vec<_> = dst
            .chunks_mut(chunk)
            .zip(src.chunks(chunk))
            .map(|(dst_chunk, src_chunk)| scope.spawn(move || diff_copy(dst_chunk, src_chunk)))
            .collect();
        handles
            .into_iter()
            .any(|handle| handle.join().unwrap_or(false))
    })
}

/// Garante o `ArrayBuffer` JS da memória e sincroniza WASM -> JS.
/// Retorna o buffer (objeto novo + detach do antigo se o tamanho
/// mudou, como na spec após `grow`).
fn sync_memory_to_js(shared: &SharedRegistry, ctx: &mut Context, id: u64) -> WasmResult<JsValue> {
    // Memória shared: `.buffer` é o SAB externo aliado ao mmap —
    // mesmo objeto entre acessos, sem cópia/sync/detach; grow (JS
    // ou WASM) só publica o novo comprimento na célula do SAB.
    let shared_handle = shared.borrow().shared_handle(id);
    if let Some(handle) = shared_handle {
        if let Some(root) = shared
            .borrow()
            .memories
            .get(&id)
            .and_then(|entry| entry.buffer_root)
        {
            return root_get(shared, ctx, root);
        }
        let buffer = JsSharedArrayBuffer::from_buffer(handle.sab(), ctx);
        let value = JsValue::from(buffer);
        let root = root_push(shared, ctx, value.clone())?;
        if let Some(entry) = shared.borrow_mut().memories.get_mut(&id) {
            entry.buffer_root = Some(root);
        }
        return Ok(value);
    }
    if let Some((instance_id, _)) = shared.borrow().jit_memory_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            sync_jit_mem_to_shadow(shared, state_ptr);
        }
    }
    sync_interp_memory_to_shadow(shared, ctx, id);
    let (memory, buffer_root, buffer_len, buffer_current, store) = {
        let mut reg = shared.borrow_mut();
        reg.mark_exposed(id);
        let store = reg.store.clone();
        let entry = reg
            .memories
            .get(&id)
            .ok_or_else(|| type_err("memória desconhecida"))?;
        (
            entry
                .memory
                .ok_or_else(|| type_err("memória desconhecida"))?,
            entry.buffer_root,
            entry.buffer_len,
            entry.buffer_current,
            store,
        )
    };
    let wasm_len = {
        let store = store.borrow();
        memory.data_size(&*store)
    };
    if let Some(root) = buffer_root {
        if buffer_len == wasm_len {
            let buffer_value = root_get(shared, ctx, root)?;
            if let Some(obj) = buffer_value.as_object().cloned() {
                if let Ok(buffer) = JsArrayBuffer::from_object(obj) {
                    if buffer.byte_length() == wasm_len {
                        // WASM não executou desde a última sync: o
                        // buffer já está certo (ou mais novo, com
                        // escrita JS) — varrer o heap aqui custava
                        // ~12 ms/getter a 32 MiB e apagava escrita
                        // JS ainda não sincronizada.
                        if buffer_current {
                            return Ok(buffer_value);
                        }
                        if let Some(mut data) = buffer.data_mut() {
                            let store = store.borrow();
                            let _ = diff_copy_bulk(&mut data, memory.data(&*store));
                        }
                        if let Some(entry) = shared.borrow_mut().memories.get_mut(&id) {
                            entry.buffer_current = true;
                        }
                        return Ok(buffer_value);
                    }
                }
            }
        }
        // Tamanho mudou (grow) ou buffer inválido: detach o antigo.
        if let Ok(old) = root_get(shared, ctx, root) {
            if let Some(obj) = old.as_object().cloned() {
                if let Ok(buffer) = JsArrayBuffer::from_object(obj) {
                    let _ = buffer.detach(&JsValue::undefined());
                }
            }
        }
    }
    let bytes = {
        let store = store.borrow();
        memory.data(&*store).to_vec()
    };
    let buffer =
        JsArrayBuffer::from_byte_block(bytes, ctx).map_err(|e| WasmError::Js(e.to_string()))?;
    let buffer_value = JsValue::from(buffer);
    let root = match buffer_root {
        Some(root) => {
            root_set(shared, ctx, root, buffer_value.clone())?;
            root
        }
        None => root_push(shared, ctx, buffer_value.clone())?,
    };
    if let Some(entry) = shared.borrow_mut().memories.get_mut(&id) {
        entry.buffer_root = Some(root);
        entry.buffer_len = wasm_len;
        entry.buffer_current = true;
    }
    Ok(buffer_value)
}

/// Sincroniza JS -> WASM (captura escritas da página no buffer).
/// Sem buffer exposto ou com tamanho divergente (grow no WASM),
/// não há o que captar: o próximo `sync_memory_to_js` renova.
fn sync_memory_from_js(shared: &SharedRegistry, ctx: &mut Context, id: u64) {
    let (memory, buffer_root, buffer_len, store) = {
        let reg = shared.borrow();
        let Some(entry) = reg.memories.get(&id) else {
            return;
        };
        // Shared: JS escreve direto no mmap via SAB; nada a captar.
        if entry.shared.is_some() || !entry.exposed {
            return;
        }
        let Some(memory) = entry.memory else {
            return;
        };
        (
            memory,
            entry.buffer_root,
            entry.buffer_len,
            reg.store.clone(),
        )
    };
    let Some(root) = buffer_root else {
        return;
    };
    let wasm_len = {
        let store = store.borrow();
        memory.data_size(&*store)
    };
    if buffer_len != wasm_len {
        return;
    }
    let Ok(buffer_value) = root_get(shared, ctx, root) else {
        return;
    };
    let Some(obj) = buffer_value.as_object().cloned() else {
        return;
    };
    let Ok(buffer) = JsArrayBuffer::from_object(obj) else {
        return;
    };
    if buffer.byte_length() != wasm_len {
        return;
    }
    let data = buffer.data();
    if let Some(data) = data {
        let changed = {
            let mut store = store.borrow_mut();
            diff_copy_bulk(memory.data_mut(&mut *store), &data)
        };
        if changed {
            // Escrita JS no buffer: shadow é o lado novo; o JIT
            // recebe na próxima fronteira (dirty check).
            if let Some((instance_id, _)) = shared.borrow().jit_memory_refs.get(&id).copied() {
                if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
                    // SAFETY: estado vivo no registro (thread do contexto).
                    unsafe { (*state_ptr).shadow_mem_dirty = true };
                }
            }
        }
        // Cópias iguais neste instante; escrita JS posterior fica
        // no buffer e o getter não pode apagá-la (ver
        // buffer_current). Execução WASM limpa a flag.
        if let Some(entry) = shared.borrow_mut().memories.get_mut(&id) {
            entry.buffer_current = true;
        }
    }
}

fn sync_all_memories_to_js(shared: &SharedRegistry, ctx: &mut Context) {
    // Só buffers expostos: sync_memory_to_js sincroniza o shadow
    // da instância dona (dirty check). Instância sem buffer
    // exposto não paga varredura por chamada — o shadow dela
    // sincroniza preguiçoso quando alguém observar (getter,
    // global, módulo wasmi importando o shadow).
    let mut index = 0;
    loop {
        let id = shared.borrow().exposed_ids.get(index).copied();
        let Some(id) = id else { break };
        let _ = sync_memory_to_js(shared, ctx, id);
        index += 1;
    }
}

fn sync_all_memories_from_js(shared: &SharedRegistry, ctx: &mut Context) {
    let mut index = 0;
    loop {
        let id = shared.borrow().exposed_ids.get(index).copied();
        let Some(id) = id else { break };
        sync_memory_from_js(shared, ctx, id);
        index += 1;
    }
    // Sem sync_all_shadow_to_jit: escrita JS marca shadow sujo e
    // quem for executar JIT sincroniza só a própria instância.
}

// ---------------------------------------------------------------------------
// Chamada de função (exportada ou host) com imports JS resumable
// ---------------------------------------------------------------------------

/// Erro de operação, opcionalmente carregando o valor JS original
/// (exceção de um import deve propagar com identidade).
struct OpError {
    error: WasmError,
    value: Option<JsValue>,
}

impl From<WasmError> for OpError {
    fn from(error: WasmError) -> Self {
        Self { error, value: None }
    }
}

type OpResult<T> = Result<T, OpError>;

fn map_wasmi_error(error: &wasmi::Error) -> WasmError {
    match error.as_trap_code() {
        Some(code) => runtime_err(format!("trap: {code:?} ({error})")),
        None => runtime_err(error.to_string()),
    }
}

enum CallStep {
    Start,
    ResumeHost(wasmi::ResumableCallHostTrap, SmallVals),
    ResumeFuel(wasmi::ResumableCallOutOfFuel),
}

/// Publica no thread-local do JIT se esta thread pode bloquear
/// em `memory.atomic.wait` (Worker=true, main=false). Chamado em
/// toda entrada WASM do registro (call/start); o valor persiste
/// na thread até a próxima entrada, que republica o seu.
fn apply_can_block(shared: &SharedRegistry) {
    wasm_jit::set_can_block(shared.borrow().can_block);
}

fn call_func(
    shared: &SharedRegistry,
    ctx: &mut Context,
    func_id: u64,
    args_js: &[JsValue],
) -> OpResult<SmallJs> {
    apply_can_block(shared);
    let (func, params, results, limits, store, pending) = {
        let reg = shared.borrow();
        let entry = reg
            .funcs
            .get(&func_id)
            .ok_or_else(|| type_err("função WASM desconhecida"))?;
        (
            entry.func,
            entry.params.clone(),
            entry.results.clone(),
            reg.limits.clone(),
            reg.store.clone(),
            reg.pending.clone(),
        )
    };
    // Profundidade + deadline (só a chamada de topo arma o relógio).
    let owns_deadline = {
        let mut reg = shared.borrow_mut();
        if reg.depth >= limits.max_call_depth {
            return Err(runtime_err(format!(
                "profundidade de reentrância WASM->JS->WASM acima de {}",
                limits.max_call_depth
            ))
            .into());
        }
        reg.depth += 1;
        if reg.deadline.is_none() {
            reg.deadline = Some(Instant::now() + limits.call_deadline);
            true
        } else {
            false
        }
    };
    let jit_ref = shared.borrow().jit_func_refs.get(&func_id).copied();
    let interp_ref = shared.borrow().interp_func_refs.get(&func_id).copied();
    let outcome = match (jit_ref, interp_ref) {
        (Some(jit_ref), _) => call_jit_func(shared, ctx, jit_ref, &params, &results, args_js),
        (None, Some((instance_id, func_index))) => call_interp_func(
            shared,
            ctx,
            instance_id,
            func_index,
            &params,
            &results,
            args_js,
        ),
        (None, None) => {
            let params: Vec<ValType> = params.iter().filter_map(|t| t.to_val_type()).collect();
            let results: Vec<ValType> = results.iter().filter_map(|t| t.to_val_type()).collect();
            call_func_inner(
                shared, ctx, func, &params, &results, &limits, &store, &pending, args_js,
            )
        }
    };
    {
        let mut reg = shared.borrow_mut();
        reg.depth = reg.depth.saturating_sub(1);
        if owns_deadline {
            reg.deadline = None;
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn call_func_inner(
    shared: &SharedRegistry,
    ctx: &mut Context,
    func: Func,
    params: &[ValType],
    results: &[ValType],
    limits: &WasmLimits,
    store: &Rc<RefCell<Store<StoreLimits>>>,
    pending: &Arc<Mutex<Option<PendingImport>>>,
    args_js: &[JsValue],
) -> OpResult<SmallJs> {
    let mut inputs = SmallVals::defaults(params);
    for (index, ty) in params.iter().enumerate() {
        let value = args_js
            .get(index)
            .cloned()
            .unwrap_or_else(JsValue::undefined);
        inputs.as_mut_slice()[index] = js_to_val(shared, ctx, *ty, &value)?;
    }
    sync_all_memories_from_js(shared, ctx);
    let mut outputs = SmallVals::defaults(results);
    let previous_fuel = {
        let mut store = store.borrow_mut();
        let previous = store.get_fuel().unwrap_or(0);
        let _ = store.set_fuel(limits.fuel_chunk);
        previous
    };
    let mut step = CallStep::Start;
    let outcome = loop {
        // Wasmi pode ler shadow que o JIT escreveu (inclusive em
        // chamada reentrante durante import JS): sincroniza sujos.
        sync_all_jit_to_shadow(shared);
        sync_all_interp_to_shadow(shared, ctx);
        // Trecho WASM pode escrever em qualquer memória exposta.
        shared.borrow_mut().invalidate_buffers();
        let result = {
            let mut store = store.borrow_mut();
            match step {
                CallStep::Start => {
                    func.call_resumable(&mut *store, inputs.as_slice(), outputs.as_mut_slice())
                }
                CallStep::ResumeHost(trap, ref resume_inputs) => trap.resume(
                    &mut *store,
                    resume_inputs.as_slice(),
                    outputs.as_mut_slice(),
                ),
                CallStep::ResumeFuel(out_of_fuel) => {
                    out_of_fuel.resume(&mut *store, outputs.as_mut_slice())
                }
            }
        };
        match result {
            Err(error) => break Err(OpError::from(map_wasmi_error(&error))),
            Ok(ResumableCall::Finished) => break Ok(()),
            Ok(ResumableCall::OutOfFuel(out_of_fuel)) => {
                if deadline_exceeded(shared) {
                    break Err(OpError::from(runtime_err(
                        "deadline de execução WASM excedido (fuel/relógio)",
                    )));
                }
                let refill = limits.fuel_chunk.max(out_of_fuel.required_fuel());
                let _ = store.borrow_mut().set_fuel(refill);
                step = CallStep::ResumeFuel(out_of_fuel);
            }
            Ok(ResumableCall::HostTrap(trap)) => {
                let request = {
                    let mut slot = match pending.lock() {
                        Ok(slot) => slot,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    slot.take()
                };
                let Some(request) = request else {
                    break Err(OpError::from(runtime_err(format!(
                        "host trap inesperado: {}",
                        trap.host_error()
                    ))));
                };
                // O import JS lê o heap atualizado e pode escrever;
                // sincroniza nos dois sentidos ao redor da chamada.
                // O trecho wasmi pode ter escrito shadows: marca
                // p/ uma eventual chamada JIT reentrante sincronizar.
                mark_all_shadow_dirty(shared);
                sync_all_memories_to_js(shared, ctx);
                match invoke_js_import(shared, ctx, &request) {
                    Ok(resume_inputs) => {
                        sync_all_memories_from_js(shared, ctx);
                        if deadline_exceeded(shared) {
                            break Err(OpError::from(runtime_err(
                                "deadline de execução WASM excedido (fuel/relógio)",
                            )));
                        }
                        step = CallStep::ResumeHost(trap, resume_inputs);
                    }
                    Err(error) => break Err(error),
                }
            }
        }
    };
    let _ = store.borrow_mut().set_fuel(previous_fuel);
    mark_all_shadow_dirty(shared);
    sync_all_memories_to_js(shared, ctx);
    outcome?;
    let mut values = SmallJs::with_capacity(outputs.as_slice().len());
    for output in outputs.as_slice() {
        values.push(val_to_js(shared, ctx, output)?);
    }
    Ok(values)
}

fn deadline_exceeded(shared: &SharedRegistry) -> bool {
    match shared.borrow().deadline {
        Some(deadline) => Instant::now() >= deadline,
        None => false,
    }
}

/// Chama a função JS importada (embrulhada pelo shim: recebe array
/// de argumentos desembrulhados, devolve array de resultados
/// embrulhados). Nenhum borrow do registro atravessa esta chamada.
fn invoke_js_import(
    shared: &SharedRegistry,
    ctx: &mut Context,
    request: &PendingImport,
) -> OpResult<SmallVals> {
    let mut args = SmallJs::with_capacity(request.args.as_slice().len());
    for arg in request.args.as_slice() {
        args.push(val_to_js(shared, ctx, arg)?);
    }
    let args = args.as_slice();
    let callable = root_get(shared, ctx, request.root)?;
    let callable_obj = callable
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("import JS não é função"))?;
    if request.direct {
        // Sem wrapper JS: chama a função do usuário com os
        // argumentos espalhados e lê o retorno direto (0/1/N).
        let returned = callable_obj
            .call(&JsValue::undefined(), args, ctx)
            .map_err(|error| OpError {
                error: WasmError::Js(error.to_string()),
                value: error.as_opaque().cloned(),
            })?;
        let mut values = SmallVals::defaults(&request.results);
        match request.results.len() {
            0 => {}
            1 => {
                values.as_mut_slice()[0] = js_to_val(shared, ctx, request.results[0], &returned)?;
            }
            _ => {
                let returned_obj = returned.as_object().cloned().ok_or_else(|| {
                    type_err("import com múltiplos resultados deve devolver array")
                })?;
                let returned_array = JsArray::from_object(returned_obj)
                    .map_err(|_| type_err("import com múltiplos resultados deve devolver array"))?;
                for (index, ty) in request.results.iter().enumerate() {
                    let value = returned_array
                        .get(index, ctx)
                        .map_err(|e| WasmError::Js(e.to_string()))?;
                    values.as_mut_slice()[index] = js_to_val(shared, ctx, *ty, &value)?;
                }
            }
        }
        return Ok(values);
    }
    let args_array = JsArray::from_iter(args.iter().cloned(), ctx);
    let returned = callable_obj
        .call(&JsValue::undefined(), &[JsValue::from(args_array)], ctx)
        .map_err(|error| OpError {
            error: WasmError::Js(error.to_string()),
            value: error.as_opaque().cloned(),
        })?;
    let returned_obj = returned
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("wrapper de import deve devolver array"))?;
    let returned_array = JsArray::from_object(returned_obj)
        .map_err(|_| type_err("wrapper de import deve devolver array"))?;
    let mut values = SmallVals::defaults(&request.results);
    for (index, ty) in request.results.iter().enumerate() {
        let value = returned_array
            .get(index, ctx)
            .map_err(|e| WasmError::Js(e.to_string()))?;
        values.as_mut_slice()[index] = js_to_val(shared, ctx, *ty, &value)?;
    }
    Ok(values)
}

// ---------------------------------------------------------------------------
// Integração do backend JIT (Cranelift) com o registro/JS
// ---------------------------------------------------------------------------
//
// Instância JIT exporta memória/global como objetos wasmi "shadow"
// sincronizados nas fronteiras (antes/depois de call e de import
// JS), então `memory.buffer`, `global.value`, importar a memória
// exportada noutro módulo wasmi etc. seguem o caminho atual.
// Função exportada é uma host function wasmi placeholder que, se
// chamada de dentro de um módulo wasmi (funcref em tabela), volta
// p/ o JS via PendingImport e cai no call JIT — identidade e
// comportamento preservados. Qualquer falha de elegibilidade/
// instanciação antes de efeito observável cai p/ o wasmi.

fn jit_state_ptr(shared: &SharedRegistry, instance_id: u64) -> Option<*mut JitInstanceState> {
    shared
        .borrow()
        .jit_instances
        .get(&instance_id)
        .map(|state| &**state as *const JitInstanceState as *mut JitInstanceState)
}

/// Marca memória+globais exportados como escritos pelo JIT
/// (execução nativa pode ter escrito qualquer um dos dois).
fn mark_jit_dirty(state_ptr: *mut JitInstanceState) {
    // SAFETY: estado vivo no registro (thread do contexto).
    let state = unsafe { &mut *state_ptr };
    if !state.exported_memories.is_empty() {
        state.jit_mem_dirty = true;
    }
    if !state.exported_globals.is_empty() {
        state.jit_glob_dirty = true;
    }
}

/// Execução wasmi pode ter escrito qualquer shadow exportado:
/// marca todos como lado novo. Sync de verdade só na próxima
/// fronteira JIT/observação, e só p/ instância suja.
fn mark_all_shadow_dirty(shared: &SharedRegistry) {
    for state in shared.borrow_mut().jit_instances.values_mut() {
        if !state.exported_memories.is_empty() {
            state.shadow_mem_dirty = true;
        }
        if !state.exported_globals.is_empty() {
            state.shadow_glob_dirty = true;
        }
    }
}

/// Sincroniza memória exportada JIT -> shadow, só se o JIT
/// escreveu desde a última sync. Shadow sujo sozinho nunca é
/// revertido por esta direção.
fn sync_jit_mem_to_shadow(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    // SAFETY: estado vivo no registro; chamada na thread do
    // contexto, sem &mut concorrente (ver JitInstanceState).
    let state = unsafe { &mut *state_ptr };
    if !state.jit_mem_dirty {
        return;
    }
    state.jit_mem_dirty = false;
    state.shadow_mem_dirty = false;
    let store = shared.borrow().store.clone();
    for (memory_id, index) in state.exported_memories.clone() {
        let Some(memory) = shared
            .borrow()
            .memories
            .get(&memory_id)
            .and_then(|entry| entry.memory)
        else {
            continue;
        };
        let jit_len = state.instance.memory_len(index).unwrap_or(0);
        let shadow_len = {
            let store = store.borrow();
            memory.data_size(&*store)
        };
        if jit_len > shadow_len {
            let delta = ((jit_len - shadow_len) as u64) / WASM_PAGE_BYTES;
            let mut store = store.borrow_mut();
            if memory.grow(&mut *store, delta).is_err() {
                continue;
            }
        }
        if let Some(data) = state.instance.memory_data(index) {
            let mut store = store.borrow_mut();
            let _ = diff_copy_bulk(memory.data_mut(&mut *store), data);
        }
    }
}

/// Sincroniza globais exportados JIT -> shadow (só se sujos).
fn sync_jit_glob_to_shadow(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    // SAFETY: idem sync_jit_mem_to_shadow.
    let state = unsafe { &mut *state_ptr };
    if !state.jit_glob_dirty {
        return;
    }
    state.jit_glob_dirty = false;
    state.shadow_glob_dirty = false;
    let store = shared.borrow().store.clone();
    for (global_id, index) in state.exported_globals.clone() {
        let Some(global) = shared.borrow().globals.get(&global_id).copied() else {
            continue;
        };
        if let Some(value) = state.instance.global_value(index) {
            let mut store = store.borrow_mut();
            let _ = global.set(&mut *store, jit_val_to_val(value));
        }
    }
}

/// Sincroniza memória exportada shadow -> JIT, só se o shadow
/// escreveu desde a última sync (JS no buffer, módulo wasmi).
fn sync_shadow_mem_to_jit(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    // SAFETY: idem sync_jit_mem_to_shadow.
    let state = unsafe { &mut *state_ptr };
    if !state.shadow_mem_dirty {
        return;
    }
    state.shadow_mem_dirty = false;
    state.jit_mem_dirty = false;
    let store = shared.borrow().store.clone();
    for (memory_id, index) in state.exported_memories.clone() {
        let Some(memory) = shared
            .borrow()
            .memories
            .get(&memory_id)
            .and_then(|entry| entry.memory)
        else {
            continue;
        };
        let shadow_len = {
            let store = store.borrow();
            memory.data_size(&*store)
        };
        // Módulo wasmi importando o shadow pode ter dado grow:
        // o nativo acompanha antes de copiar.
        let jit_len = state.instance.memory_len(index).unwrap_or(0);
        if shadow_len > jit_len {
            let delta = ((shadow_len - jit_len) as u64) / WASM_PAGE_BYTES;
            let _ = state.instance.memory_grow(index, delta);
        }
        let store = store.borrow();
        let shadow = memory.data(&*store);
        if let Some(data) = state.instance.memory_data_mut(index) {
            let _ = diff_copy_bulk(data, shadow);
        }
    }
}

/// Sincroniza globais exportados shadow -> JIT (só se sujos).
fn sync_shadow_glob_to_jit(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    // SAFETY: idem sync_jit_mem_to_shadow.
    let state = unsafe { &mut *state_ptr };
    if !state.shadow_glob_dirty {
        return;
    }
    state.shadow_glob_dirty = false;
    state.jit_glob_dirty = false;
    let store = shared.borrow().store.clone();
    for (global_id, index) in state.exported_globals.clone() {
        let Some(global) = shared.borrow().globals.get(&global_id).copied() else {
            continue;
        };
        let value = {
            let store = store.borrow();
            global.get(&*store)
        };
        if let Some(value) = val_to_jit_val(&value) {
            state.instance.set_global_value(index, value);
        }
    }
}

/// Memória+globais JIT -> shadow (só o que estiver sujo).
fn sync_jit_to_shadow(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    sync_jit_mem_to_shadow(shared, state_ptr);
    sync_jit_glob_to_shadow(shared, state_ptr);
}

/// Memória+globais shadow -> JIT (só o que estiver sujo).
fn sync_shadow_to_jit(shared: &SharedRegistry, state_ptr: *mut JitInstanceState) {
    sync_shadow_mem_to_jit(shared, state_ptr);
    sync_shadow_glob_to_jit(shared, state_ptr);
}

/// Antes de executar wasmi (pode ler/escrever qualquer shadow):
/// traz o lado JIT p/ os shadows sujos. Instância limpa = no-op.
fn sync_all_jit_to_shadow(shared: &SharedRegistry) {
    let ptrs: Vec<*mut JitInstanceState> = shared
        .borrow()
        .jit_instances
        .values()
        .map(|state| &**state as *const JitInstanceState as *mut JitInstanceState)
        .collect();
    for ptr in ptrs {
        sync_jit_to_shadow(shared, ptr);
    }
}

fn jit_val_to_val(value: JitVal) -> Val {
    match value {
        JitVal::I32(v) => Val::I32(v),
        JitVal::I64(v) => Val::I64(v),
        JitVal::F32(v) => Val::F32(v.into()),
        JitVal::F64(v) => Val::F64(v.into()),
        JitVal::V128(v) => Val::V128(v.into()),
        // Global exportado de referência é rejeitado na
        // elegibilidade; shadow nunca sincroniza Ref.
        JitVal::Ref(_) => Val::ExternRef(Nullable::Null),
    }
}

/// Registra tag por identidade (dedup): devolve id do registro.
fn register_tag(shared: &SharedRegistry, identity: u64, params: Vec<MetaVal>) -> u64 {
    let mut reg = shared.borrow_mut();
    if let Some(id) = reg.tag_ids_by_identity.get(&identity) {
        return *id;
    }
    let id = reg.alloc_id();
    reg.tag_ids_by_identity.insert(identity, id);
    reg.tags.insert(
        id,
        TagEntry {
            identity,
            params,
            root: None,
        },
    );
    id
}

/// Objeto JS da tag (cria via helper do shim e enraíza na 1ª vez;
/// identidade do objeto preservada entre export/import/Exception).
fn tag_object_value(
    shared: &SharedRegistry,
    ctx: &mut Context,
    tag_id: u64,
) -> WasmResult<JsValue> {
    let (root, params) = {
        let reg = shared.borrow();
        let entry = reg
            .tags
            .get(&tag_id)
            .ok_or_else(|| type_err("tag desconhecida"))?;
        (entry.root, entry.params.clone())
    };
    if let Some(root) = root {
        return root_get(shared, ctx, root);
    }
    let global = ctx.global_object();
    let make_tag = global
        .get(js_string!("__tg_wasm_make_tag"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let make_tag = make_tag
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("__tg_wasm_make_tag ausente (shim não instalado)"))?;
    let params_js = JsArray::from_iter(
        params
            .iter()
            .map(|t| JsValue::from(JsString::from(t.name()))),
        ctx,
    );
    let object = make_tag
        .call(
            &JsValue::undefined(),
            &[JsValue::from(tag_id as f64), JsValue::from(params_js)],
            ctx,
        )
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let root = root_push(shared, ctx, object.clone())?;
    if let Some(entry) = shared.borrow_mut().tags.get_mut(&tag_id) {
        entry.root = Some(root);
    }
    Ok(object)
}

/// Valor JS de um erro de operação (identidade p/ exceção
/// estrangeira capturável por catch_all e relançada).
fn op_error_js_value(ctx: &mut Context, error: &OpError) -> JsValue {
    if let Some(value) = &error.value {
        return value.clone();
    }
    let name = error.error.name();
    let message = error.error.message().to_string();
    let constructed = (|| -> Option<JsValue> {
        let global = ctx.global_object();
        let class = if name == "TypeError" || name == "RangeError" {
            global.get(JsString::from(name), ctx).ok()?
        } else {
            let namespace = global.get(js_string!("WebAssembly"), ctx).ok()?;
            let namespace = namespace.as_object()?.clone();
            namespace.get(JsString::from(name), ctx).ok()?
        };
        let class = class.as_object()?.clone();
        class
            .call(
                &JsValue::undefined(),
                &[JsValue::from(JsString::from(message.as_str()))],
                ctx,
            )
            .ok()
    })();
    constructed.unwrap_or_else(|| JsValue::from(JsString::from(message.as_str())))
}

/// Registra erro JS estrangeiro e devolve o token da caixa.
fn register_foreign_error(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: JsValue,
) -> WasmResult<u64> {
    let root = root_push(shared, ctx, value)?;
    let mut reg = shared.borrow_mut();
    let token = reg.next_foreign_token;
    reg.next_foreign_token = reg.next_foreign_token.saturating_add(1);
    reg.foreign_errors.insert(token, root);
    Ok(token)
}

/// Dado nativo do opaco GC exposto ao JS (Fase 2c): carrega a
/// codificação (inforjável — JS não cria este dado; objeto comum
/// falha no downcast e é rejeitado na fronteira) e, no
/// finalizer do GC do Boa, libera a raiz JS-held. JS soltou o
/// opaco => objeto WASM volta a ser coletável. O finalizer só
/// toca o registro global com mutex (nunca o `Registry`, que
/// pode estar emprestado quando o Boa coleta).
#[derive(JsData)]
struct GcOpaque {
    encoding: i64,
}

// SAFETY: só guarda i64 (codificação GC); nenhum ponteiro Boa.
unsafe impl Trace for GcOpaque {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {
        self.finalize();
    }
}

impl Finalize for GcOpaque {
    fn finalize(&self) {
        wasm_gc::unregister_js_held(self.encoding);
    }
}

/// Espera coleta GC em andamento terminar antes de publicar
/// codificação na fronteira JS (raiz nova escaparia da
/// marcação). Teto generoso: pausa de coleta é limitada pelo
/// heap; estourar é erro limpo, nunca corrida silenciosa.
fn wait_gc_quiet() -> WasmResult<wasm_gc::PublishGuard> {
    wasm_gc::publish_guard(Duration::from_secs(10))
        .ok_or_else(|| runtime_err("coleta GC em andamento não terminou"))
}

/// Objeto JS opaco p/ valor GC (identidade preservada enquanto
/// o JS segura o opaco; estrutura nunca vaza — objeto comum sem
/// propriedades do objeto WASM, dado nativo invisível ao JS).
fn gc_object_value(
    shared: &SharedRegistry,
    ctx: &mut Context,
    encoding: i64,
) -> WasmResult<JsValue> {
    let _publish = wait_gc_quiet()?;
    // Cache de identidade fraco: vivo devolve o mesmo opaco;
    // morto é podado (e um opaco novo nasce se o objeto WASM
    // ainda estiver vivo por outra raiz).
    {
        let mut reg = shared.borrow_mut();
        if reg.gc_objects.len() > 1024 {
            reg.gc_objects.retain(|(weak, _)| weak.upgrade().is_some());
        }
        if let Some(position) = reg
            .gc_objects
            .iter()
            .position(|(_, value)| *value == encoding)
        {
            match reg.gc_objects[position].0.upgrade() {
                Some(object) => return Ok(JsValue::from(object)),
                None => {
                    reg.gc_objects.remove(position);
                }
            }
        }
    }
    let object = JsObject::from_proto_and_data(
        ctx.intrinsics().constructors().object().prototype(),
        GcOpaque { encoding },
    );
    // Raiz JS-held com refcount: liberada pelo finalizer do
    // opaco quando o JS soltar a última referência (Fase 2c).
    wasm_gc::register_js_held(encoding);
    shared
        .borrow_mut()
        .gc_objects
        .push((WeakJsObject::new(&object), encoding));
    Ok(JsValue::from(object))
}

/// Codificação GC de objeto JS opaco nosso; `None` = forjado ou
/// valor comum (não carrega o dado nativo). Opaco vivo implica
/// raiz JS-held viva, então a codificação nunca aponta p/
/// objeto já coletado por esta via.
fn js_gc_encoding(_shared: &SharedRegistry, _ctx: &mut Context, value: &JsValue) -> Option<i64> {
    let object = value.as_object()?;
    object
        .downcast_ref::<GcOpaque>()
        .map(|opaque| opaque.encoding)
}

/// Valida codificação GC contra tipo esperado (cast forjado via
/// JS é rejeitado aqui, antes de entrar no JIT).
fn validate_gc_encoding(ty: MetaVal, encoding: i64) -> WasmResult<()> {
    match ty {
        MetaVal::Gc { nullable, heap } => {
            if wasm_gc::cast_test(encoding, heap, nullable) {
                Ok(())
            } else {
                Err(type_err(
                    "valor GC incompatível com o tipo esperado (cast rejeitado)",
                ))
            }
        }
        _ => Ok(()),
    }
}

/// JS -> valor JIT (fronteira de export/import/tag payload).
/// `instance_id` resolve funcref da própria instância.
fn js_to_jit_val(
    shared: &SharedRegistry,
    ctx: &mut Context,
    ty: MetaVal,
    value: &JsValue,
    instance_id: u64,
    depth: usize,
) -> WasmResult<JitVal> {
    // Publicar codificação GC/extern em tabela/global/import
    // durante coleta de outra thread escaparia da marcação.
    let _publish = if matches!(ty, MetaVal::Gc { .. } | MetaVal::ExternRef) {
        Some(wait_gc_quiet()?)
    } else {
        None
    };
    Ok(match ty {
        MetaVal::I32 => JitVal::I32(to_int32(value, ctx)?),
        MetaVal::I64 => match value {
            JsValue::BigInt(big) => JitVal::I64(bigint_to_i64_wrapping(big)),
            _ => return Err(type_err("i64 exige BigInt na fronteira JS")),
        },
        MetaVal::F32 => JitVal::F32(to_f64(value, ctx)? as f32),
        MetaVal::F64 => JitVal::F64(to_f64(value, ctx)?),
        MetaVal::V128 => return Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)")),
        MetaVal::FuncRef | MetaVal::ConcreteFunc { .. } => {
            if value.is_null() || value.is_undefined() {
                if matches!(
                    ty,
                    MetaVal::ConcreteFunc {
                        nullable: false,
                        ..
                    }
                ) {
                    return Err(type_err("funcref não-nullable exige função"));
                }
                JitVal::Ref(0)
            } else {
                let func_id = marker_func_id(value, ctx)
                    .ok_or_else(|| type_err("funcref exige função exportada do WASM ou null"))?;
                let jit_ref = shared
                    .borrow()
                    .jit_func_refs
                    .get(&func_id)
                    .copied()
                    .ok_or_else(|| {
                        type_err("funcref de outro módulo/instância não entra no JIT")
                    })?;
                // Subtipo concreto: assinatura da função tem que
                // ser subtipo do tipo esperado.
                if let MetaVal::ConcreteFunc { canon, .. } = ty {
                    let func_canon = {
                        let reg = shared.borrow();
                        reg.jit_instances
                            .get(&jit_ref.instance_id)
                            .and_then(|state| {
                                let info = &state.instance.module().info;
                                let type_index =
                                    info.func_types.get(jit_ref.func_index).copied()?;
                                info.type_canonical.get(type_index as usize).copied()
                            })
                    };
                    match func_canon {
                        Some(func_canon) if wasm_gc::is_subtype_of(func_canon, canon) => {}
                        _ => {
                            return Err(type_err(
                                "funcref incompatível com o tipo concreto esperado",
                            ))
                        }
                    }
                }
                if jit_ref.instance_id == instance_id {
                    JitVal::Ref(jit_ref.func_index as i64 + 1)
                } else {
                    // Outra instância: caixa funcref estrangeira
                    // (identidade + keepalive do dono).
                    let owner_ptr = jit_state_ptr(shared, jit_ref.instance_id)
                        .ok_or_else(|| type_err("instância dona da funcref desconhecida"))?;
                    // SAFETY: estado vivo no registro.
                    let encoding = unsafe {
                        (*owner_ptr)
                            .instance
                            .funcref_foreign(jit_ref.func_index as i64 + 1)
                    };
                    if encoding == 0 {
                        return Err(type_err("funcref estrangeira inválida"));
                    }
                    JitVal::Ref(encoding)
                }
            }
        }
        MetaVal::ExternRef => {
            if value.is_null() {
                JitVal::Ref(0)
            } else if let Some(encoding) = js_gc_encoding(shared, ctx, value) {
                // Objeto GC convertido p/ externref mantém a
                // codificação GC (extern.convert_any desfaz).
                JitVal::Ref(encoding)
            } else {
                // Codificação externref: (root << 4) | 2 — par,
                // nunca i31 (bit0) nem ponteiro GC (16-alinhado);
                // root+1 colidia com i31 quando ímpar.
                JitVal::Ref(((root_push(shared, ctx, value.clone())? as i64) << 4) | 2)
            }
        }
        MetaVal::Gc { nullable, .. } => {
            if value.is_null() || value.is_undefined() {
                if !nullable {
                    return Err(type_err("referência GC não-nullable exige objeto"));
                }
                JitVal::Ref(0)
            } else {
                let encoding = js_gc_encoding(shared, ctx, value).ok_or_else(|| {
                    type_err("valor GC exige objeto opaco vindo do WASM (cast forjado rejeitado)")
                })?;
                validate_gc_encoding(ty, encoding)?;
                JitVal::Ref(encoding)
            }
        }
        MetaVal::ExnRef => {
            if value.is_null() || value.is_undefined() {
                JitVal::Ref(0)
            } else {
                let exn = js_exception_to_box(shared, ctx, value, instance_id, depth)?
                    .ok_or_else(|| type_err("exnref exige WebAssembly.Exception ou null"))?;
                JitVal::Ref(exn)
            }
        }
    })
}

/// Valor JIT -> JS (fronteira de export/import/tag payload).
fn jit_val_to_js(
    shared: &SharedRegistry,
    ctx: &mut Context,
    ty: MetaVal,
    value: JitVal,
    instance_id: u64,
    depth: usize,
) -> WasmResult<JsValue> {
    Ok(match (ty, value) {
        (MetaVal::I32, JitVal::I32(v)) => JsValue::from(v),
        (MetaVal::I64, JitVal::I64(v)) => JsValue::from(JsBigInt::from(v)),
        (MetaVal::F32, JitVal::F32(v)) => JsValue::from(f64::from(v)),
        (MetaVal::F64, JitVal::F64(v)) => JsValue::from(v),
        (MetaVal::V128, _) => {
            return Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)"))
        }
        (MetaVal::FuncRef, JitVal::Ref(0)) => JsValue::null(),
        (MetaVal::ConcreteFunc { .. }, JitVal::Ref(0)) => JsValue::null(),
        (MetaVal::FuncRef, JitVal::Ref(encoding))
        | (MetaVal::ConcreteFunc { .. }, JitVal::Ref(encoding)) => {
            if let Some((owner_ctx, func_index, _sig)) = wasm_jit::funcref_box_info(encoding) {
                // Caixa estrangeira: dono pelo endereço do vmctx.
                let owner_id = {
                    let ids: Vec<u64> = shared.borrow().jit_instances.keys().copied().collect();
                    let mut found = None;
                    for id in ids {
                        if let Some(state_ptr) = jit_state_ptr(shared, id) {
                            // SAFETY: estado vivo no registro.
                            let addr = unsafe { (*state_ptr).instance.ctx_addr() };
                            if addr == owner_ctx {
                                found = Some(id);
                                break;
                            }
                        }
                    }
                    found
                }
                .ok_or_else(|| type_err("instância dona da funcref desconhecida"))?;
                let func_id = ensure_jit_func_id(shared, ctx, owner_id, func_index as usize)?;
                let func = shared
                    .borrow()
                    .funcs
                    .get(&func_id)
                    .map(|entry| entry.func)
                    .ok_or_else(|| type_err("funcref desconhecida"))?;
                funcref_marker(ctx, shared, func)
            } else {
                let func_index = usize::try_from(encoding - 1)
                    .map_err(|_| type_err("funcref inválida na fronteira"))?;
                let func_id = ensure_jit_func_id(shared, ctx, instance_id, func_index)?;
                let func = shared
                    .borrow()
                    .funcs
                    .get(&func_id)
                    .map(|entry| entry.func)
                    .ok_or_else(|| type_err("funcref desconhecida"))?;
                funcref_marker(ctx, shared, func)
            }
        }
        (MetaVal::ExternRef, JitVal::Ref(0)) => JsValue::null(),
        (MetaVal::ExternRef, JitVal::Ref(encoding)) => {
            if wasm_gc::is_i31(encoding) || wasm_gc::object_type(encoding).is_some() {
                // GC convertido p/ externref: objeto opaco.
                gc_object_value(shared, ctx, encoding)?
            } else {
                if encoding & 0xf != 2 {
                    return Err(type_err("externref inválida na fronteira"));
                }
                root_get(shared, ctx, (encoding >> 4) as u64)?
            }
        }
        (MetaVal::Gc { .. }, JitVal::Ref(0)) => JsValue::null(),
        (MetaVal::Gc { .. }, JitVal::Ref(encoding)) => {
            validate_gc_encoding(ty, encoding)?;
            gc_object_value(shared, ctx, encoding)?
        }
        (MetaVal::ExnRef, JitVal::Ref(0)) => JsValue::null(),
        (MetaVal::ExnRef, JitVal::Ref(exn)) => {
            exception_object_value(shared, ctx, exn, instance_id, depth)?
        }
        _ => return Err(type_err("tipo divergente na fronteira JIT")),
    })
}

/// Caixa de exceção -> objeto JS: estrangeira devolve o valor
/// original; tagueada vira `WebAssembly.Exception` (identidade
/// preservada via registro). Não libera a referência do chamador.
fn exception_object_value(
    shared: &SharedRegistry,
    ctx: &mut Context,
    exn: i64,
    instance_id: u64,
    depth: usize,
) -> WasmResult<JsValue> {
    if depth > 32 {
        return Err(type_err("exceção aninhada profunda demais"));
    }
    let header = wasm_jit::exn_box_check(exn).ok_or_else(|| type_err("exnref inválida"))?;
    // SAFETY: caixa viva (referência do chamador).
    let (identity, payload_len) = unsafe { ((*header).tag_identity, (*header).payload_len) };
    if identity == wasm_jit::FOREIGN_TAG_IDENTITY {
        let slot = wasm_jit::exn_box_payload_slot(exn, 0).unwrap_or([0; 16]);
        let token = u64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8]));
        let root = shared.borrow().foreign_errors.get(&token).copied();
        return match root {
            Some(root) => root_get(shared, ctx, root),
            None => Err(runtime_err("exceção estrangeira desconhecida")),
        };
    }
    // Identidade já registrada?
    let existing: Vec<u64> = shared
        .borrow()
        .exn_objects
        .iter()
        .filter(|(_, box_ptr)| *box_ptr == exn)
        .map(|(root, _)| *root)
        .collect();
    if let Some(root) = existing.first() {
        return root_get(shared, ctx, *root);
    }
    let (tag_id, params) = {
        let reg = shared.borrow();
        let tag_id = reg.tag_ids_by_identity.get(&identity).copied();
        let params = tag_id
            .and_then(|id| reg.tags.get(&id))
            .map(|entry| entry.params.clone());
        (tag_id, params)
    };
    let params = params.unwrap_or_else(|| vec![MetaVal::I32; payload_len as usize]);
    let tag_id = match tag_id {
        Some(id) => id,
        None => register_tag(shared, identity, params.clone()),
    };
    let tag_object = tag_object_value(shared, ctx, tag_id)?;
    let mut payload = Vec::with_capacity(params.len());
    for (index, ty) in params.iter().enumerate() {
        let slot = wasm_jit::exn_box_payload_slot(exn, index).unwrap_or([0; 16]);
        let value = JitVal::read_slot(ty.jit_type(), &slot);
        payload.push(jit_val_to_js(
            shared,
            ctx,
            *ty,
            value,
            instance_id,
            depth + 1,
        )?);
    }
    let global = ctx.global_object();
    let namespace = global
        .get(js_string!("WebAssembly"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let namespace = namespace
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("WebAssembly ausente"))?;
    let class = namespace
        .get(js_string!("Exception"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let class = class
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("WebAssembly.Exception ausente"))?;
    let payload_js = JsArray::from_iter(payload, ctx);
    let object = class
        .construct(&[tag_object, JsValue::from(payload_js)], None, ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    // Registro guarda uma referência própria da caixa.
    wasm_jit::exn_box_incref(exn);
    let object = JsValue::from(object);
    let root = root_push(shared, ctx, object.clone())?;
    shared.borrow_mut().exn_objects.push((root, exn));
    Ok(object)
}

/// Objeto `WebAssembly.Exception` JS -> caixa (identidade via
/// registro; senão extrai tag/payload via `is`/`getArg`).
/// `None` = não é exceção WASM (estrangeira).
fn js_exception_to_box(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &JsValue,
    instance_id: u64,
    depth: usize,
) -> WasmResult<Option<i64>> {
    if depth > 32 {
        return Err(type_err("exceção aninhada profunda demais"));
    }
    let Some(object) = value.as_object().cloned() else {
        return Ok(None);
    };
    // Identidade registrada?
    let candidates: Vec<(u64, i64)> = shared.borrow().exn_objects.clone();
    for (root, box_ptr) in candidates {
        if let Ok(registered) = root_get(shared, ctx, root) {
            if registered == *value {
                wasm_jit::exn_box_incref(box_ptr);
                return Ok(Some(box_ptr));
            }
        }
    }
    // Só Exception genuína (construtor do shim ou construída pelo
    // nativo): objeto forjado com is/getArg próprios é rejeitado.
    let genuine_roots: Vec<u64> = shared.borrow().genuine_exceptions.clone();
    let mut genuine = false;
    for root in genuine_roots {
        if let Ok(registered) = root_get(shared, ctx, root) {
            if registered == *value {
                genuine = true;
                break;
            }
        }
    }
    if !genuine {
        return Ok(None);
    }
    let is_fn = match object.get(js_string!("is"), ctx) {
        Ok(v) => v.as_object().cloned(),
        Err(_) => None,
    };
    let get_arg_fn = match object.get(js_string!("getArg"), ctx) {
        Ok(v) => v.as_object().cloned(),
        Err(_) => None,
    };
    let (Some(is_fn), Some(get_arg_fn)) = (is_fn, get_arg_fn) else {
        return Ok(None);
    };
    let tag_ids: Vec<u64> = shared.borrow().tags.keys().copied().collect();
    for tag_id in tag_ids {
        let tag_object = tag_object_value(shared, ctx, tag_id)?;
        let matches = is_fn
            .call(value, std::slice::from_ref(&tag_object), ctx)
            .map(|v| v.as_boolean().unwrap_or(false))
            .unwrap_or(false);
        if !matches {
            continue;
        }
        let (identity, params) = {
            let reg = shared.borrow();
            let entry = reg
                .tags
                .get(&tag_id)
                .ok_or_else(|| type_err("tag desconhecida"))?;
            (entry.identity, entry.params.clone())
        };
        let mut slots = Vec::with_capacity(params.len());
        for (index, ty) in params.iter().enumerate() {
            let arg = get_arg_fn
                .call(
                    value,
                    &[tag_object.clone(), JsValue::from(index as i32)],
                    ctx,
                )
                .map_err(|e| WasmError::Js(e.to_string()))?;
            let jit_val = js_to_jit_val(shared, ctx, *ty, &arg, instance_id, depth + 1)?;
            let mut slot = [0u8; 16];
            jit_val.write_slot(&mut slot);
            slots.push(slot);
        }
        let exn = wasm_jit::exn_box_new(identity, &slots)
            .ok_or_else(|| runtime_err("limite de exceções vivas excedido"))?;
        // Registro guarda referência própria p/ identidade futura.
        wasm_jit::exn_box_incref(exn);
        let root = root_push(shared, ctx, value.clone())?;
        shared.borrow_mut().exn_objects.push((root, exn));
        return Ok(Some(exn));
    }
    Ok(None)
}

/// Placeholder wasmi + callable JS p/ função JIT (export ou
/// funcref que atravessa a fronteira), registrado uma vez.
fn ensure_jit_func_id(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance_id: u64,
    func_index: usize,
) -> WasmResult<u64> {
    if let Some((id, _)) =
        shared.borrow().jit_func_refs.iter().find(|(_, jit_ref)| {
            jit_ref.instance_id == instance_id && jit_ref.func_index == func_index
        })
    {
        return Ok(*id);
    }
    let (params, results) = {
        let reg = shared.borrow();
        let state = reg
            .jit_instances
            .get(&instance_id)
            .ok_or_else(|| type_err("instância JIT desconhecida"))?;
        let sig = state
            .instance
            .module()
            .info
            .func_sig(func_index)
            .ok_or_else(|| type_err("função JIT desconhecida"))?;
        (
            sig.params
                .iter()
                .map(|t| MetaVal::from_jit_type(&state.instance.module().info, *t))
                .collect::<Vec<_>>(),
            sig.results
                .iter()
                .map(|t| MetaVal::from_jit_type(&state.instance.module().info, *t))
                .collect::<Vec<_>>(),
        )
    };
    create_jit_func_placeholder(shared, ctx, instance_id, func_index, &params, &results)
}

fn create_jit_func_placeholder(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance_id: u64,
    func_index: usize,
    params: &[MetaVal],
    results: &[MetaVal],
) -> WasmResult<u64> {
    let store = shared.borrow().store.clone();
    let pending = shared.borrow().pending.clone();
    // Assinatura wasmi saneada (exnref -> externref): o placeholder
    // só volta p/ o JS via PendingImport; quem chama de verdade é
    // o dispatch JIT com os tipos MetaVal registrados.
    let sanitize = |types: &[MetaVal]| -> Vec<ValType> {
        types
            .iter()
            .map(|t| t.to_val_type().unwrap_or(ValType::ExternRef))
            .collect()
    };
    let func_ty = wasmi::FuncType::new(sanitize(params), sanitize(results));
    let root_slot: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let placeholder = {
        let pending = Arc::clone(&pending);
        let root_slot = Arc::clone(&root_slot);
        let results_wasmi: Arc<[ValType]> = Arc::from(sanitize(results));
        let mut store = store.borrow_mut();
        Func::new(
            &mut *store,
            func_ty,
            move |_caller: Caller<'_, StoreLimits>, args: &[Val], _results: &mut [Val]| {
                let root = root_slot
                    .lock()
                    .ok()
                    .and_then(|slot| *slot)
                    .unwrap_or(u64::MAX);
                let request = PendingImport {
                    root,
                    direct: true,
                    args: SmallVals::from_slice(args),
                    results: Arc::clone(&results_wasmi),
                };
                let mut slot = match pending.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *slot = Some(request);
                Err(wasmi::Error::new("tg-wasm-import"))
            },
        )
    };
    let func_id = {
        let mut reg = shared.borrow_mut();
        let id = reg.register_func(placeholder);
        // Tipos reais (com exnref) por cima dos saneados.
        if let Some(entry) = reg.funcs.get_mut(&id) {
            entry.params = Arc::from(params);
            entry.results = Arc::from(results);
        }
        reg.jit_func_refs.insert(
            id,
            JitFuncRef {
                instance_id,
                func_index,
            },
        );
        id
    };
    let capture = JitFuncCapture {
        shared: Rc::clone(shared),
        func_id,
    };
    let native = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &JitFuncCapture, ctx| {
            let values = call_func(&capture.shared, ctx, capture.func_id, args)
                .map_err(|error| throw_op_error(ctx, error))?;
            Ok(match values.as_slice() {
                [] => JsValue::undefined(),
                [single] => single.clone(),
                many => JsValue::from(JsArray::from_iter(many.iter().cloned(), ctx)),
            })
        },
        capture,
    );
    let native_obj = native.to_js_function(ctx.realm());
    if let Ok(root) = root_push(shared, ctx, JsValue::from(native_obj)) {
        if let Ok(mut slot) = root_slot.lock() {
            *slot = Some(root);
        }
    }
    Ok(func_id)
}

fn val_to_jit_val(value: &Val) -> Option<JitVal> {
    match value {
        Val::I32(v) => Some(JitVal::I32(*v)),
        Val::I64(v) => Some(JitVal::I64(*v)),
        Val::F32(v) => Some(JitVal::F32(v.to_float())),
        Val::F64(v) => Some(JitVal::F64(v.to_float())),
        Val::V128(v) => Some(JitVal::V128(v.as_u128())),
        Val::FuncRef(_) | Val::ExternRef(_) => None,
    }
}

/// Ambiente de execução de um import pthread host (main ou clone).
struct HostEnv<'a> {
    group: Arc<PthreadGroup>,
    imports: Arc<[JitImportDesc]>,
    /// `None` = main thread; `Some(ptr)` = pthread.
    pthread_ptr: Option<u32>,
    deadline: Instant,
    /// Instância corrente (null durante a start section).
    instance: *mut JitInstance,
    /// Processa fila proxy/mailbox (só main; clone é no-op).
    process: &'a mut dyn FnMut(),
}

fn slot_i32(slot: &[u8; 16]) -> i32 {
    i32::from_le_bytes(slot[..4].try_into().unwrap_or([0; 4]))
}

fn set_slot_i32(results: &mut [[u8; 16]], value: i32) {
    if let Some(slot) = results.first_mut() {
        *slot = [0; 16];
        slot[..4].copy_from_slice(&value.to_le_bytes());
    }
}

/// Captura o pthread_ptr da main via export `pthread_self`/
/// `_pthread_self` se existir (init_main_thread_js do glue).
fn capture_main_ptr(env: &mut HostEnv<'_>) {
    if env.instance.is_null() || env.group.main_ptr().is_some() {
        return;
    }
    // SAFETY: instância corrente viva durante o import.
    let instance = unsafe { &mut *env.instance };
    for name in ["pthread_self", "_pthread_self"] {
        if let Some(index) = instance.export_index(name, JitExportKind::Func) {
            let mut results = [JitVal::I32(0)];
            if instance
                .call(index, &[], &mut results, env.deadline)
                .is_ok()
            {
                if let JitVal::I32(ptr) = results[0] {
                    if ptr != 0 {
                        env.group.register_main(ptr as u32);
                        env.group.mailbox_await(ptr as u32);
                    }
                }
            }
            break;
        }
    }
}

/// Executa um import pthread host. Erro = trap Host declarado
/// (pthread_exit/cancel/deadline/proxy), nunca stub silencioso.
fn execute_host_kind(
    env: &mut HostEnv<'_>,
    kind: HostKind,
    args: &[[u8; 16]],
    results: &mut [[u8; 16]],
) -> Result<(), String> {
    let arg = |index: usize| args.get(index).map(slot_i32).unwrap_or(0);
    let make_clone_host = |env: &HostEnv<'_>| {
        let ptr_slot = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let instance_slot = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // SAFETY: instância corrente viva durante o import.
        let pthread_deadline = if env.instance.is_null() {
            Duration::from_secs(60)
        } else {
            unsafe { &*env.instance }.limits().pthread_deadline
        };
        let deadline = Instant::now() + pthread_deadline;
        let host = Arc::new(CloneHostState {
            group: Arc::clone(&env.group),
            imports: Arc::clone(&env.imports),
            pthread_ptr: Arc::clone(&ptr_slot),
            deadline,
            instance: Arc::clone(&instance_slot),
            pending_error: Mutex::new(None),
        });
        (host, ptr_slot, instance_slot, deadline)
    };
    match kind {
        HostKind::CreateJs | HostKind::PthreadCreate => {
            if env.instance.is_null() {
                return Err(
                    "pthread_create durante a start section não é suportado (declarado)"
                        .to_string(),
                );
            }
            let (host, ptr_slot, instance_slot, deadline) = make_clone_host(env);
            let host_ptr = Arc::as_ptr(&host) as *mut std::ffi::c_void;
            // SAFETY: instância corrente viva durante o import.
            let parent = unsafe { &mut *env.instance };
            let outcome = if kind == HostKind::CreateJs {
                env.group.spawn(
                    parent,
                    arg(0) as u32,
                    arg(2) as u32,
                    arg(3) as u32,
                    host_ptr,
                    Some(clone_host_import),
                    host as Arc<dyn std::any::Any + Send + Sync>,
                    instance_slot,
                    ptr_slot,
                    deadline,
                )
            } else {
                env.group.spawn_synthetic(
                    parent,
                    arg(0) as u32,
                    arg(2) as u32,
                    arg(3) as u32,
                    host_ptr,
                    Some(clone_host_import),
                    host as Arc<dyn std::any::Any + Send + Sync>,
                    instance_slot,
                    ptr_slot,
                    deadline,
                )
            };
            set_slot_i32(results, outcome.err().unwrap_or(0));
            Ok(())
        }
        HostKind::PthreadJoin => {
            let ptr = arg(0) as u32;
            let retval_ptr = arg(1) as u32;
            match env
                .group
                .join(ptr, env.pthread_ptr, env.deadline, env.process)
            {
                Ok(result) => {
                    if retval_ptr != 0 && !env.instance.is_null() {
                        // SAFETY: instância corrente viva.
                        let instance = unsafe { &mut *env.instance };
                        instance.memory_write_bytes(
                            0,
                            u64::from(retval_ptr),
                            &result.to_le_bytes(),
                        );
                    }
                    set_slot_i32(results, 0);
                }
                Err(code) => set_slot_i32(results, code),
            }
            Ok(())
        }
        HostKind::PthreadDetach => {
            set_slot_i32(results, env.group.detach(arg(0) as u32).err().unwrap_or(0));
            Ok(())
        }
        HostKind::PthreadCancel => {
            set_slot_i32(results, env.group.cancel(arg(0) as u32).err().unwrap_or(0));
            Ok(())
        }
        HostKind::PthreadSelf | HostKind::CurrentThreadId => {
            let ptr = env
                .pthread_ptr
                .or_else(|| env.group.main_ptr())
                .unwrap_or(0);
            set_slot_i32(results, ptr as i32);
            Ok(())
        }
        HostKind::MainThreadId => {
            set_slot_i32(results, env.group.main_ptr().unwrap_or(0) as i32);
            Ok(())
        }
        HostKind::PthreadExit | HostKind::ThreadExit => {
            if env.instance.is_null() {
                return Err("pthread_exit sem instância".to_string());
            }
            // SAFETY: instância corrente viva.
            unsafe { &mut *env.instance }.request_exit(arg(0));
            Err("pthread_exit".to_string())
        }
        HostKind::InitMainThreadJs => {
            // Assinatura real emcc (i32): arg = tls_base da main.
            // Glue: __emscripten_thread_init(tb, 1, 1, can_block,
            // 65536, 0) + threadInitTLS() (_emscripten_tls_init()).
            // can_block=0: wait atômico na main trapa neste motor
            // (igual browser), então o join da musl faz busy-wait
            // processando mailbox. Sintético (): só captura ptr.
            if args.len() == 1 && !env.instance.is_null() {
                let tb = arg(0);
                // SAFETY: instância corrente viva durante o import.
                let instance = unsafe { &mut *env.instance };
                for name in ["_emscripten_thread_init", "__emscripten_thread_init"] {
                    if let Some(index) = instance.export_index(name, JitExportKind::Func) {
                        let arity = instance
                            .func_sig(index)
                            .map(|sig| sig.params.len())
                            .unwrap_or(0);
                        let all = [tb, 1, 1, 0, 65536, 0];
                        let call_args: Vec<JitVal> = (0..arity)
                            .map(|i| JitVal::I32(all.get(i).copied().unwrap_or(0)))
                            .collect();
                        wasm_pthread::call_export(instance, index, &call_args, env.deadline)
                            .map_err(|trap| trap.message())?;
                        break;
                    }
                }
                for name in ["_emscripten_tls_init", "__emscripten_tls_init"] {
                    if let Some(index) = instance.export_index(name, JitExportKind::Func) {
                        let arity = instance
                            .func_sig(index)
                            .map(|sig| sig.params.len())
                            .unwrap_or(0);
                        if arity == 0 {
                            wasm_pthread::call_export(instance, index, &[], env.deadline)
                                .map_err(|trap| trap.message())?;
                        }
                        break;
                    }
                }
            }
            capture_main_ptr(env);
            if let Some(ptr) = env.group.main_ptr() {
                env.group.mailbox_await(ptr);
            }
            Ok(())
        }
        HostKind::MailboxAwait => {
            env.group.mailbox_await(arg(0) as u32);
            Ok(())
        }
        HostKind::NotifyMailbox => {
            env.group.notify_mailbox(arg(0) as u32);
            Ok(())
        }
        HostKind::ReceiveOnMain => {
            // Real (7xi32)->f64: chamada JS proxied p/ main
            // (funcIndex da proxiedFunctionTable do glue). Sem o
            // glue JS não há tabela índice->função: limite
            // declarado — acorda/processa a fila e devolve 0.0
            // (chamada proxied não executa; ex. printf de pthread
            // via fd_write proxied perde a saída, programa segue).
            // Com glue, o JS fornece o import e vence o host.
            env.group.notify_mailbox(env.group.main_ptr().unwrap_or(0));
            if env.pthread_ptr.is_none() {
                (env.process)();
            }
            if args.len() == 7 {
                if let Some(slot) = results.first_mut() {
                    *slot = [0; 16];
                    slot[..8].copy_from_slice(&0.0f64.to_le_bytes());
                }
            } else {
                set_slot_i32(results, 0);
            }
            Ok(())
        }
        HostKind::SetStrongref => {
            env.group.set_strongref(arg(0) as u32);
            Ok(())
        }
        HostKind::ThreadCrashed => {
            env.group.mark_crashed(env.pthread_ptr);
            Ok(())
        }
        HostKind::KeepalivePush => {
            env.group.keepalive_push();
            Ok(())
        }
        HostKind::KeepalivePop => {
            env.group.keepalive_pop();
            Ok(())
        }
        HostKind::SupportsAtomics => {
            set_slot_i32(results, 1);
            Ok(())
        }
        HostKind::IsMainBrowserThread => {
            set_slot_i32(results, i32::from(env.pthread_ptr.is_none()));
            Ok(())
        }
        HostKind::CheckMailbox | HostKind::ProcessQueued => {
            (env.process)();
            Ok(())
        }
        HostKind::TerminateAll => {
            env.group.terminate_all(Duration::from_secs(2), env.process);
            Ok(())
        }
        HostKind::FreeData => {
            env.group.free_data(arg(0) as u32);
            Ok(())
        }
        HostKind::ThreadCleanup => {
            // Glue real: returnWorkerToPool + export
            // __emscripten_thread_free_data(ptr) (a musl decide
            // liberar conforme detach/join). Host: idem, sem
            // chamar o export de dentro do próprio free_data.
            let ptr = arg(0) as u32;
            env.group.free_data(ptr);
            if !env.instance.is_null() {
                // SAFETY: instância corrente viva durante o import.
                let instance = unsafe { &mut *env.instance };
                for name in [
                    "_emscripten_thread_free_data",
                    "__emscripten_thread_free_data",
                ] {
                    if let Some(index) = instance.export_index(name, JitExportKind::Func) {
                        let _ = wasm_pthread::call_export(
                            instance,
                            index,
                            &[JitVal::I32(ptr as i32)],
                            env.deadline,
                        );
                        break;
                    }
                }
            }
            Ok(())
        }
        HostKind::GetNow => {
            // emscripten_get_now: ms monotônico (performance.now).
            static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let ms = EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0;
            if let Some(slot) = results.first_mut() {
                *slot = [0; 16];
                slot[..8].copy_from_slice(&ms.to_le_bytes());
            }
            Ok(())
        }
        HostKind::CheckBlockingAllowed => Ok(()),
        HostKind::ExitWithLiveRuntime => {
            env.group.keepalive_push();
            Err("unwind: emscripten_exit_with_live_runtime".to_string())
        }
        HostKind::ResizeHeap => {
            // (requested_bytes) -> 1 se cresceu p/ caber, 0 se não
            // (memória shared com maximum == initial não cresce).
            let requested = arg(0) as u32 as u64;
            let mut ok = 0;
            if !env.instance.is_null() {
                // SAFETY: instância corrente viva durante o import.
                let instance = unsafe { &mut *env.instance };
                let current = instance.memory_len(0).unwrap_or(0) as u64;
                if requested <= current {
                    ok = 1;
                } else {
                    let pages = (requested - current).div_ceil(crate::wasm_jit::PAGE_BYTES);
                    if instance.memory_grow(0, pages).is_some() {
                        ok = 1;
                    }
                }
            }
            set_slot_i32(results, ok);
            Ok(())
        }
        HostKind::Exit => {
            if !env.instance.is_null() {
                // SAFETY: instância corrente viva durante o import.
                unsafe { &mut *env.instance }.request_exit(arg(0));
            }
            Err(format!("exit({})", arg(0)))
        }
        HostKind::GetName => {
            let name = env.group.get_name(arg(0) as u32).unwrap_or_default();
            let buf = arg(1) as u32;
            let len = arg(2).max(0) as usize;
            if buf != 0 && len > 0 && !env.instance.is_null() {
                let mut bytes = name.into_bytes();
                bytes.truncate(len - 1);
                bytes.push(0);
                // SAFETY: instância corrente viva.
                unsafe { &mut *env.instance }.memory_write_bytes(0, u64::from(buf), &bytes);
            }
            set_slot_i32(results, 0);
            Ok(())
        }
        HostKind::SetName => {
            let name_ptr = arg(1) as u32;
            let mut name = String::new();
            if name_ptr != 0 && !env.instance.is_null() {
                // SAFETY: instância corrente viva.
                let instance = unsafe { &mut *env.instance };
                let mut bytes = Vec::new();
                for offset in 0..256u64 {
                    let mut byte = [0u8; 1];
                    if !instance.memory_read_bytes(0, u64::from(name_ptr) + offset, &mut byte)
                        || byte[0] == 0
                    {
                        break;
                    }
                    bytes.push(byte[0]);
                }
                name = String::from_utf8_lossy(&bytes).into_owned();
            }
            env.group.set_name(arg(0) as u32, name);
            set_slot_i32(results, 0);
            Ok(())
        }
        HostKind::ThreadSleep(unit) => {
            let duration = args
                .first()
                .and_then(|slot| wasm_pthread::timeout_duration(unit, slot));
            let end = match duration {
                Some(duration) => Instant::now() + duration,
                None => env.deadline,
            };
            if env.pthread_ptr.is_none() {
                // Main: dorme em fatias processando a fila.
                while Instant::now() < end.min(env.deadline) {
                    (env.process)();
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                let remaining = end
                    .min(env.deadline)
                    .saturating_duration_since(Instant::now());
                std::thread::sleep(remaining);
            }
            if Instant::now() >= env.deadline && end > env.deadline {
                return Err("deadline da thread em emscripten_thread_sleep".to_string());
            }
            Ok(())
        }
        HostKind::AtomicWaitU32(unit) | HostKind::AtomicWaitU64(unit) => {
            let wide = matches!(kind, HostKind::AtomicWaitU64(_));
            if env.instance.is_null() {
                return Err("atomic wait sem instância".to_string());
            }
            // SAFETY: instância corrente viva.
            let instance = unsafe { &mut *env.instance };
            let Some(handle) = instance.memory_shared_handle(0) else {
                return Err("__emscripten_atomic_wait exige memória shared (declarado)".to_string());
            };
            let addr = arg(0) as u32 as u64;
            let width = if wide { 8 } else { 4 };
            if !addr.is_multiple_of(width) || addr + width > handle.len_bytes() as u64 {
                return Err("__emscripten_atomic_wait: endereço inválido".to_string());
            }
            let timeout = args
                .get(2)
                .and_then(|slot| wasm_pthread::timeout_duration(unit, slot));
            let wait_end = timeout.map(|d| Instant::now() + d);
            let status = if env.pthread_ptr.is_none() {
                // Main não bloqueia em futex: poll processando a
                // fila (busy-wait do Emscripten), capado.
                loop {
                    let mut bytes = [0u8; 8];
                    instance.memory_read_bytes(0, addr, &mut bytes[..width as usize]);
                    let equal = if wide {
                        let expected =
                            i64::from_le_bytes(args[1][..8].try_into().unwrap_or([0; 8]));
                        i64::from_le_bytes(bytes) == expected
                    } else {
                        i32::from_le_bytes(bytes[..4].try_into().unwrap_or([0; 4])) == arg(1)
                    };
                    if !equal {
                        break 1;
                    }
                    let now = Instant::now();
                    if wait_end.is_some_and(|end| now >= end) {
                        break 2;
                    }
                    if now >= env.deadline {
                        return Err("deadline da main em __emscripten_atomic_wait".to_string());
                    }
                    (env.process)();
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                use boa_engine::object::builtins::SharedWaitResult;
                let capped = match wait_end {
                    Some(end) => Some(
                        end.min(env.deadline)
                            .saturating_duration_since(Instant::now()),
                    ),
                    None => Some(env.deadline.saturating_duration_since(Instant::now())),
                };
                let outcome = if wide {
                    let expected = i64::from_le_bytes(args[1][..8].try_into().unwrap_or([0; 8]));
                    handle.wait64(addr, expected, capped)
                } else {
                    handle.wait32(addr, arg(1), capped)
                };
                match outcome {
                    SharedWaitResult::Ok => 0,
                    SharedWaitResult::NotEqual => 1,
                    SharedWaitResult::TimedOut => {
                        if Instant::now() >= env.deadline
                            && wait_end.is_none_or(|end| end > env.deadline)
                        {
                            return Err(
                                "deadline da thread em __emscripten_atomic_wait".to_string()
                            );
                        }
                        2
                    }
                }
            };
            set_slot_i32(results, status);
            Ok(())
        }
        HostKind::AtomicNotify => {
            if env.instance.is_null() {
                return Err("atomic notify sem instância".to_string());
            }
            // SAFETY: instância corrente viva.
            let instance = unsafe { &mut *env.instance };
            let Some(handle) = instance.memory_shared_handle(0) else {
                return Err(
                    "__emscripten_atomic_notify exige memória shared (declarado)".to_string(),
                );
            };
            let addr = arg(0) as u32 as u64;
            let count = arg(1);
            let woken = if !addr.is_multiple_of(4) || addr + 4 > handle.len_bytes() as u64 {
                0
            } else {
                handle.notify(addr, if count < 0 { u64::MAX } else { count as u64 })
            };
            set_slot_i32(results, woken.min(i32::MAX as u64) as i32);
            Ok(())
        }
    }
}

/// Callback de import de clone pthread: host direto ou proxy do
/// import JS p/ a main thread (Boa não é thread-safe).
unsafe extern "C" fn clone_host_import(
    host_ptr: *mut std::ffi::c_void,
    import_index: u32,
    args_ptr: *const [u8; 16],
    results_ptr: *mut [u8; 16],
) -> i32 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if host_ptr.is_null() {
            return 1;
        }
        // SAFETY: host_ptr é o Arc<CloneHostState> mantido vivo
        // pelo keepalive até a thread sair.
        let host = unsafe { &*(host_ptr as *const CloneHostState) };
        let Some(desc) = host.imports.get(import_index as usize).cloned() else {
            return 1;
        };
        let args: Vec<[u8; 16]> = (0..desc.params.len())
            .map(|index| unsafe { *args_ptr.add(index) })
            .collect();
        let mut result_slots = vec![[0u8; 16]; desc.results.len()];
        let outcome = if let Some(kind) = desc.host {
            let mut process = || {};
            let mut env = HostEnv {
                group: Arc::clone(&host.group),
                imports: Arc::clone(&host.imports),
                pthread_ptr: Some(host.pthread_ptr.load(std::sync::atomic::Ordering::SeqCst)),
                deadline: host.deadline,
                instance: host.instance.load(std::sync::atomic::Ordering::SeqCst)
                    as *mut JitInstance,
                process: &mut process,
            };
            execute_host_kind(&mut env, kind, &args, &mut result_slots)
        } else {
            let has_ref = desc.params.iter().chain(desc.results.iter()).any(|ty| {
                !matches!(
                    ty,
                    MetaVal::I32 | MetaVal::I64 | MetaVal::F32 | MetaVal::F64 | MetaVal::V128
                )
            });
            if has_ref {
                Err("import JS com referência chamado de pthread não é \
                     proxied (declarado)"
                    .to_string())
            } else {
                match host.group.proxy_call(import_index, args, host.deadline) {
                    Ok(slots) => {
                        for (index, slot) in slots.into_iter().enumerate() {
                            if let Some(target) = result_slots.get_mut(index) {
                                *target = slot;
                            }
                        }
                        Ok(())
                    }
                    Err(message) => Err(message),
                }
            }
        };
        if std::env::var_os("TG_HOST_DEBUG").is_some() {
            eprintln!(
                "clone import {import_index} host={:?} -> {:?}",
                desc.host,
                outcome.as_ref().map(|_| ()).map_err(|e| e.clone())
            );
        }
        match outcome {
            Ok(()) => {
                for (index, slot) in result_slots.iter().enumerate() {
                    // SAFETY: slots de resultados do stub gerado.
                    unsafe { *results_ptr.add(index) = *slot };
                }
                0
            }
            Err(message) => {
                if let Ok(mut pending) = host.pending_error.lock() {
                    *pending = Some(message);
                }
                1
            }
        }
    }));
    outcome.unwrap_or(1)
}

/// Chama o import JS com slots (caminho direto/wrapper).
fn call_js_import(
    shared: &SharedRegistry,
    ctx: &mut Context,
    desc: &JitImportDesc,
    arg_slots: &[[u8; 16]],
    instance_id: u64,
) -> OpResult<Vec<JitVal>> {
    let mut args_js = Vec::with_capacity(desc.params.len());
    for (index, ty) in desc.params.iter().enumerate() {
        let slot = arg_slots.get(index).copied().unwrap_or([0; 16]);
        let value = JitVal::read_slot(ty.jit_type(), &slot);
        args_js.push(jit_val_to_js(shared, ctx, *ty, value, instance_id, 0)?);
    }
    let callable = root_get(shared, ctx, desc.root)?;
    let callable_obj = callable
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("import JS não é função"))?;
    let returned_values: Vec<JsValue> = if desc.direct {
        let returned = callable_obj
            .call(&JsValue::undefined(), &args_js, ctx)
            .map_err(|error| OpError {
                error: WasmError::Js(error.to_string()),
                value: error.as_opaque().cloned(),
            })?;
        match desc.results.len() {
            0 => Vec::new(),
            1 => vec![returned],
            _ => {
                let returned_obj = returned.as_object().cloned().ok_or_else(|| {
                    type_err("import com múltiplos resultados deve devolver array")
                })?;
                let returned_array = JsArray::from_object(returned_obj)
                    .map_err(|_| type_err("import com múltiplos resultados deve devolver array"))?;
                let mut values = Vec::with_capacity(desc.results.len());
                for index in 0..desc.results.len() {
                    values.push(
                        returned_array
                            .get(index, ctx)
                            .map_err(|e| WasmError::Js(e.to_string()))?,
                    );
                }
                values
            }
        }
    } else {
        let args_array = JsArray::from_iter(args_js, ctx);
        let returned = callable_obj
            .call(&JsValue::undefined(), &[JsValue::from(args_array)], ctx)
            .map_err(|error| OpError {
                error: WasmError::Js(error.to_string()),
                value: error.as_opaque().cloned(),
            })?;
        let returned_obj = returned
            .as_object()
            .cloned()
            .ok_or_else(|| type_err("wrapper de import deve devolver array"))?;
        let returned_array = JsArray::from_object(returned_obj)
            .map_err(|_| type_err("wrapper de import deve devolver array"))?;
        let mut values = Vec::with_capacity(desc.results.len());
        for index in 0..desc.results.len() {
            values.push(
                returned_array
                    .get(index, ctx)
                    .map_err(|e| WasmError::Js(e.to_string()))?,
            );
        }
        values
    };
    let mut values = Vec::with_capacity(desc.results.len());
    for (ty, value) in desc.results.iter().zip(returned_values.iter()) {
        values.push(js_to_jit_val(shared, ctx, *ty, value, instance_id, 0)?);
    }
    Ok(values)
}

/// Main thread processa a fila: imports JS proxied de pthreads +
/// mailbox C via export de check/process se existir. Guarda de
/// reentrância: processamento aninhado é adiado (declarado).
fn process_queued(shared: &SharedRegistry, ctx: &mut Context, state_ptr: *mut JitInstanceState) {
    thread_local! {
        static PROCESSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if state_ptr.is_null() || PROCESSING.with(|cell| cell.get()) {
        return;
    }
    // SAFETY: estado vivo no registro durante a chamada.
    if !unsafe { (*state_ptr).host.has_host_pthread } {
        return;
    }
    PROCESSING.with(|cell| cell.set(true));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..64 {
            // SAFETY: estado vivo no registro durante a chamada.
            let (group, imports, instance_id) = unsafe {
                (
                    Arc::clone(&(*state_ptr).host.group),
                    Arc::clone(&(*state_ptr).host.imports),
                    (*state_ptr).host.instance_id,
                )
            };
            let requests = group.take_proxy_requests();
            let had_requests = !requests.is_empty();
            for request in requests {
                let result = match imports.get(request.import_index as usize) {
                    Some(desc) => {
                        mark_jit_dirty(state_ptr);
                        sync_all_memories_to_js(shared, ctx);
                        let values = call_js_import(shared, ctx, desc, &request.args, instance_id);
                        sync_all_memories_from_js(shared, ctx);
                        sync_shadow_to_jit(shared, state_ptr);
                        values.map(|values| {
                            values
                                .iter()
                                .map(|value| {
                                    let mut slot = [0u8; 16];
                                    value.write_slot(&mut slot);
                                    slot
                                })
                                .collect::<Vec<_>>()
                        })
                    }
                    None => Err(OpError::from(runtime_err("proxy: import desconhecido"))),
                };
                request.reply(result.map_err(|error| format!("{:?}", error.error)));
            }
            // Mailbox C: export de check/process do módulo.
            let mailbox_index = {
                // SAFETY: estado vivo no registro.
                let instance = unsafe { &mut (*state_ptr).instance };
                [
                    "__emscripten_check_mailbox",
                    "_emscripten_check_mailbox",
                    "emscripten_main_thread_process_queued_calls",
                    "__emscripten_main_thread_process_queued_calls",
                    "emscripten_current_thread_process_queued_calls",
                    "__emscripten_current_thread_process_queued_calls",
                ]
                .iter()
                .find_map(|name| instance.export_index(name, JitExportKind::Func))
            };
            let mut called_mailbox = false;
            if let Some(index) = mailbox_index {
                let deadline = shared
                    .borrow()
                    .deadline
                    .unwrap_or_else(|| Instant::now() + shared.borrow().limits.call_deadline);
                // SAFETY: estado vivo; host.ctx válido na chamada;
                // chamada reentrante na mesma instância usa a
                // shadow stack abaixo do frame corrente.
                unsafe {
                    let state = &mut *state_ptr;
                    let previous_ctx = state.host.ctx;
                    state.host.ctx = ctx as *mut Context;
                    let _ = state.instance.call(index, &[], &mut [], deadline);
                    state.host.ctx = previous_ctx;
                    // Trap/erro do mailbox não vaza p/ a chamada
                    // externa (declarado: mailbox é best-effort
                    // neste ponto de entrada).
                    state.host.pending_error = None;
                }
                called_mailbox = true;
            }
            if !had_requests && !group.has_proxy_requests() {
                break;
            }
            if !called_mailbox && !group.has_proxy_requests() {
                break;
            }
        }
    }));
    PROCESSING.with(|cell| cell.set(false));
    let _ = outcome;
}

/// Callback de import chamado pelo stub JIT: chama a função JS com
/// o Context corrente, sincronizando memórias nas fronteiras.
/// Exceção JS fica em `pending_error` e o stub trap-a (Host).
unsafe extern "C" fn jit_host_import(
    host_ptr: *mut std::ffi::c_void,
    import_index: u32,
    args_ptr: *const [u8; 16],
    results_ptr: *mut [u8; 16],
) -> i32 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if host_ptr.is_null() {
            return 1;
        }
        // SAFETY: host_ptr é o Box<JitHostState> da instância,
        // vivo durante toda a execução JIT; ctx é o Context da
        // chamada corrente, registrado antes da entrada.
        let host = unsafe { &mut *(host_ptr as *mut JitHostState) };
        if host.ctx.is_null() {
            return 1;
        }
        let shared = Rc::clone(&host.shared);
        let ctx = unsafe { &mut *host.ctx };
        let Some(desc) = host.imports.get(import_index as usize).cloned() else {
            return 1;
        };
        let instance_id = host.instance_id;
        // Import pthread host (Fase 2): implementação nativa,
        // sem JS. Processa a fila proxy/mailbox nos pontos de
        // espera da main (join/sleep/check).
        if let Some(kind) = desc.host {
            if !host.state.is_null() {
                mark_jit_dirty(host.state);
            }
            sync_all_memories_to_js(&shared, ctx);
            let arg_slots: Vec<[u8; 16]> = (0..desc.params.len())
                .map(|index| unsafe { *args_ptr.add(index) })
                .collect();
            let mut result_slots = vec![[0u8; 16]; desc.results.len()];
            let state_ptr = host.state;
            let shared_for_process = Rc::clone(&shared);
            let ctx_ptr = ctx as *mut Context;
            let mut process = move || {
                // SAFETY: ctx da chamada corrente, vivo no import.
                process_queued(&shared_for_process, unsafe { &mut *ctx_ptr }, state_ptr);
            };
            let deadline = shared
                .borrow()
                .deadline
                .unwrap_or_else(|| Instant::now() + shared.borrow().limits.call_deadline);
            let mut env = HostEnv {
                group: Arc::clone(&host.group),
                imports: Arc::clone(&host.imports),
                pthread_ptr: None,
                deadline,
                instance: if host.state.is_null() {
                    std::ptr::null_mut()
                } else {
                    // SAFETY: estado vivo durante a execução JIT.
                    unsafe { &mut (*host.state).instance as *mut JitInstance }
                },
                process: &mut process,
            };
            let outcome = execute_host_kind(&mut env, kind, &arg_slots, &mut result_slots);
            if std::env::var_os("TG_HOST_DEBUG").is_some() {
                eprintln!(
                    "host import {kind:?} args={:?} -> {:?}",
                    arg_slots.iter().map(slot_i32).collect::<Vec<_>>(),
                    outcome.as_ref().map(|_| ()).map_err(|e| e.clone())
                );
            }
            sync_all_memories_from_js(&shared, ctx);
            if !host.state.is_null() {
                sync_shadow_to_jit(&shared, host.state);
            }
            return match outcome {
                Ok(()) => {
                    for (index, slot) in result_slots.iter().enumerate() {
                        // SAFETY: slots de resultados do stub.
                        unsafe { *results_ptr.add(index) = *slot };
                    }
                    0
                }
                Err(message) => {
                    host.pending_error = Some(OpError::from(runtime_err(message)));
                    1
                }
            };
        }
        // Import JS lê o heap atualizado e pode escrever: marca
        // o lado JIT sujo e sincroniza só buffers expostos.
        if !host.state.is_null() {
            mark_jit_dirty(host.state);
        }
        sync_all_memories_to_js(&shared, ctx);
        let arg_slots: Vec<[u8; 16]> = (0..desc.params.len())
            .map(|index| unsafe { *args_ptr.add(index) })
            .collect();
        let result = call_js_import(&shared, ctx, &desc, &arg_slots, instance_id);
        if std::env::var_os("TG_HOST_DEBUG").is_some() {
            eprintln!(
                "js import {import_index} -> {}",
                match &result {
                    Ok(_) => "ok".to_string(),
                    Err(e) => format!("err {}", e.error),
                }
            );
        }
        // Escrita JS (inclusive antes de lançar) fica visível.
        sync_all_memories_from_js(&shared, ctx);
        if !host.state.is_null() {
            sync_shadow_to_jit(&shared, host.state);
        }
        match result {
            Ok(values) => {
                for (index, value) in values.iter().enumerate() {
                    // SAFETY: slots de resultados do stub gerado.
                    let slot = unsafe { &mut *results_ptr.add(index) };
                    *slot = [0; 16];
                    value.write_slot(slot);
                }
                0
            }
            Err(error) => {
                // Exceção JS vira caixa pendente: WASM Exception
                // casa por identidade da tag; qualquer outro valor
                // é estrangeiro (só catch_all) e relança idêntico.
                let mut pending_set = false;
                if let Some(value) = &error.value {
                    if let Ok(Some(exn)) = js_exception_to_box(&shared, ctx, value, instance_id, 0)
                    {
                        wasm_jit::exn_set_pending(exn);
                        pending_set = true;
                    }
                }
                if !pending_set {
                    let value = op_error_js_value(ctx, &error);
                    if let Ok(token) = register_foreign_error(&shared, ctx, value) {
                        if let Some(exn) = wasm_jit::exn_box_foreign(token) {
                            wasm_jit::exn_set_pending(exn);
                            pending_set = true;
                        }
                    }
                }
                if !pending_set {
                    host.pending_error = Some(error);
                }
                1
            }
        }
    }));
    outcome.unwrap_or(1)
}

/// Chamada de função JIT (export ou re-export de import).
#[allow(clippy::too_many_arguments)]
fn call_jit_func(
    shared: &SharedRegistry,
    ctx: &mut Context,
    jit_ref: JitFuncRef,
    params: &[MetaVal],
    results: &[MetaVal],
    args_js: &[JsValue],
) -> OpResult<SmallJs> {
    let mut inputs = Vec::with_capacity(params.len());
    for (index, ty) in params.iter().enumerate() {
        let value = args_js
            .get(index)
            .cloned()
            .unwrap_or_else(JsValue::undefined);
        inputs.push(js_to_jit_val(
            shared,
            ctx,
            *ty,
            &value,
            jit_ref.instance_id,
            0,
        )?);
    }
    let state_ptr = jit_state_ptr(shared, jit_ref.instance_id)
        .ok_or_else(|| runtime_err("instância JIT desconhecida"))?;
    // Entrada de export da main processa proxy/mailbox pendente.
    process_queued(shared, ctx, state_ptr);
    let deadline = shared
        .borrow()
        .deadline
        .unwrap_or_else(|| Instant::now() + shared.borrow().limits.call_deadline);
    sync_all_memories_from_js(shared, ctx);
    sync_shadow_to_jit(shared, state_ptr);
    shared.borrow_mut().invalidate_buffers();
    let mut outputs: Vec<JitVal> = results
        .iter()
        .map(|ty| JitVal::default_for(ty.jit_type()))
        .collect();
    // SAFETY: estado vivo no registro; host.ctx válido durante a
    // chamada; nenhum &mut do estado atravessa a entrada JIT além
    // do próprio call (callbacks usam campos disjuntos).
    let outcome = unsafe {
        let state = &mut *state_ptr;
        state.host.ctx = ctx as *mut Context;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state
                .instance
                .call(jit_ref.func_index, &inputs, &mut outputs, deadline)
        }));
        state.host.ctx = std::ptr::null_mut();
        outcome
    };
    mark_jit_dirty(state_ptr);
    sync_all_memories_to_js(shared, ctx);
    // Pthreads podem ter enfileirado proxy durante a chamada.
    process_queued(shared, ctx, state_ptr);
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(_) => return Err(OpError::from(runtime_err("panic no backend JIT contido"))),
    };
    if let Err(trap) = outcome {
        if let JitTrap::Exception(exn) = trap {
            // Exceção não capturada: objeto JS idêntico (estrangeira)
            // ou WebAssembly.Exception com tag/payload.
            let value = exception_object_value(shared, ctx, exn, jit_ref.instance_id, 0);
            wasm_jit::exn_box_release(exn);
            return Err(OpError {
                error: runtime_err("exceção WASM não capturada"),
                value: Some(value?),
            });
        }
        if trap == JitTrap::Host {
            // SAFETY: idem; pending_error do host desta instância.
            let pending = unsafe { (*state_ptr).host.pending_error.take() };
            if let Some(error) = pending {
                return Err(error);
            }
            return Err(OpError::from(runtime_err(trap.message())));
        }
        if trap == JitTrap::Deadline {
            return Err(OpError::from(runtime_err(
                "deadline de execução WASM excedido (fuel/relógio)",
            )));
        }
        return Err(OpError::from(runtime_err(trap.message())));
    }
    // Erro de import sem caixa pendente (teto de caixas): propaga.
    // SAFETY: estado vivo no registro.
    let pending = unsafe { (*state_ptr).host.pending_error.take() };
    if let Some(error) = pending {
        return Err(error);
    }
    let mut values = SmallJs::with_capacity(outputs.len());
    for (ty, output) in results.iter().zip(outputs.iter()) {
        values.push(jit_val_to_js(
            shared,
            ctx,
            *ty,
            *output,
            jit_ref.instance_id,
            0,
        )?);
    }
    Ok(values)
}

/// Captura p/ função nativa que despacha p/ um export JIT (usada
/// quando o funcref exportado é chamado de módulo wasmi).
struct JitFuncCapture {
    shared: SharedRegistry,
    func_id: u64,
}

impl Clone for JitFuncCapture {
    fn clone(&self) -> Self {
        Self {
            shared: Rc::clone(&self.shared),
            func_id: self.func_id,
        }
    }
}

impl Finalize for JitFuncCapture {}

// SAFETY: idem WasmCapture (só Rc + id; objetos JS enraizados).
unsafe impl Trace for JitFuncCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

/// Tenta instanciar via JIT. `None` = fallback wasmi (sem efeito
/// observável ainda); `Some` = resultado final (ok ou erro real).
/// Módulo só-JIT (EH ou threads shared/wait/notify) não tem
/// fallback: quem chama transforma `None` em LinkError declarado.
#[allow(clippy::too_many_arguments)]
fn try_instantiate_jit(
    shared: &SharedRegistry,
    ctx: &mut Context,
    module_id: u64,
    expected: &[(String, String, MetaExtern)],
    provided: &[serde_json::Value],
    limits: &WasmLimits,
    module_has_wasmi: bool,
    jit_only: bool,
    raw_values: &JsValue,
) -> Option<OpResult<OpResponse>> {
    let jit_module = match shared
        .borrow()
        .modules
        .get(&module_id)
        .and_then(|m| m.jit.clone())
    {
        Some(m) => m,
        None => {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!("JIT instantiate skip: sem módulo JIT (has_wasmi={module_has_wasmi} jit_only={jit_only})");
            }
            return None;
        }
    };
    // Tabela/global import/export em módulo com wasmi segue o
    // caminho wasmi (comportamento anterior idêntico); GC/EH é
    // só-JIT e usa handles compartilhados aqui.
    if module_has_wasmi && !jit_only {
        let info = &jit_module.info;
        let has_table_global = info.all_imports.iter().any(|import| {
            matches!(
                import,
                JitImportInfo::Table { .. } | JitImportInfo::Global { .. }
            )
        }) || info
            .exports
            .iter()
            .any(|(_, kind, _)| *kind == JitExportKind::Table)
            || info.exports.iter().any(|(_, kind, index)| {
                *kind == JitExportKind::Global
                    && info
                        .globals
                        .get(*index as usize)
                        .is_some_and(|g| matches!(g.ty, JitType::Ref(_)))
            });
        if has_table_global {
            return None;
        }
    }
    // Start chamando import é erro declarado no wasmi; p/ manter o
    // comportamento idêntico em módulo com wasmi, cai p/ o wasmi.
    // Módulo só-JIT instancia no JIT com host já ligado (start
    // chamando import funciona lá).
    if !jit_only
        && module_has_wasmi
        && jit_module.info.start.is_some()
        && jit_module.info.num_imported_funcs > 0
    {
        return None;
    }
    if expected.len() != jit_module.info.all_imports.len() {
        if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
            eprintln!(
                "JIT instantiate skip: expected {} != all_imports {}",
                expected.len(),
                jit_module.info.all_imports.len()
            );
        }
        return None;
    }
    let mut descs = Vec::new();
    let mut tag_identities = Vec::new();
    // Handles shared alinhados aos imports de memória (ordem
    // declarada = ordem dos índices de memória importada).
    let mut imported_memories: Vec<ImportedMemory> = Vec::new();
    // Memórias regulares importadas: (memory_id JS, índice da
    // memória na instância) p/ sync shadow<->JIT nas fronteiras.
    let mut imported_regular_memories: Vec<(u64, usize)> = Vec::new();
    let mut memory_import_index = 0usize;
    let mut imported_tables: Vec<SharedTableHandle> = Vec::new();
    let mut imported_globals: Vec<SharedGlobalHandle> = Vec::new();
    // Descritor de import de função por índice de função (p/
    // re-export de import preservar identidade JS).
    let mut func_provided: Vec<Option<usize>> = Vec::new();
    for (index, (module_name, field_name, expected_ty)) in expected.iter().enumerate() {
        let Some(descriptor) = provided.get(index) else {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!(
                    "JIT instantiate skip: provided {} < expected {} (índice {index})",
                    provided.len(),
                    expected.len()
                );
            }
            return None;
        };
        match expected_ty {
            MetaExtern::Func { params, results } => {
                // Import pthread ausente no JS: host fornece (ou
                // LinkError declarado p/ conhecido sem suporte /
                // assinatura incompatível). JS fornecido vence.
                if descriptor.get("host").and_then(|v| v.as_bool()) == Some(true) {
                    let jit_params: Vec<JitType> = params.iter().map(|ty| ty.jit_type()).collect();
                    let jit_results: Vec<JitType> =
                        results.iter().map(|ty| ty.jit_type()).collect();
                    match wasm_pthread::resolve_kind(
                        module_name,
                        field_name,
                        &jit_params,
                        &jit_results,
                    ) {
                        Some(Ok(kind)) => {
                            func_provided.push(None);
                            descs.push(JitImportDesc {
                                root: 0,
                                direct: true,
                                params: Arc::from(params.as_slice()),
                                results: Arc::from(results.as_slice()),
                                host: Some(kind),
                            });
                        }
                        Some(Err(message)) => {
                            return Some(Err(WasmError::Link(message).into()));
                        }
                        None => {
                            return Some(Err(WasmError::Link(format!(
                                "import {module_name}.{field_name}: ausente no                                  importObject e sem implementação host"
                            ))
                            .into()));
                        }
                    }
                    continue;
                }
                let Some(root) = descriptor.get("root").and_then(|v| v.as_u64()) else {
                    if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                        eprintln!("JIT instantiate skip: import {module_name}.{field_name} sem root desc={descriptor}");
                    }
                    return None;
                };
                let direct = descriptor
                    .get("direct")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                func_provided.push(Some(index));
                descs.push(JitImportDesc {
                    root,
                    direct,
                    params: Arc::from(params.as_slice()),
                    results: Arc::from(results.as_slice()),
                    host: None,
                });
            }
            MetaExtern::Tag { params } => {
                let Some(tag_id) = descriptor.get("tag").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tag importada ausente"
                    ))
                    .into()));
                };
                let entry = {
                    let reg = shared.borrow();
                    reg.tags
                        .get(&tag_id)
                        .map(|entry| (entry.identity, entry.params.clone()))
                };
                let Some((identity, tag_params)) = entry else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tag desconhecida"
                    ))
                    .into()));
                };
                if &tag_params != params {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: payload da tag \
                         importada incompatível com o tipo declarado"
                    ))
                    .into()));
                }
                tag_identities.push(identity);
            }
            MetaExtern::Memory {
                minimum,
                maximum,
                memory64,
                shared: declared_shared,
            } => {
                let Some(memory_id) = descriptor.get("ref").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: memória importada ausente"
                    ))
                    .into()));
                };
                let handle = shared.borrow().shared_handle(memory_id);
                if *declared_shared {
                    // Matching (spec): shared igual, minimum <=
                    // páginas atuais, maximum do handle <= maximum
                    // declarado, memory64 igual. Mismatch é
                    // LinkError, nunca fallback silencioso.
                    let Some(handle) = handle else {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória declarada \
                             shared exige WebAssembly.Memory shared"
                        ))
                        .into()));
                    };
                    if handle.memory64() != *memory64
                        || handle.pages() < *minimum
                        || maximum.is_some_and(|max| handle.maximum_pages() > max)
                    {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória shared \
                             incompatível (minimum/maximum/memory64)"
                        ))
                        .into()));
                    }
                    imported_memories.push(ImportedMemory::Shared(handle));
                    memory_import_index += 1;
                } else if handle.is_some() {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: memória shared não \
                         casa com declaração não-shared"
                    ))
                    .into()));
                } else {
                    // Memória regular importada (ex. intrinsics.memory
                    // do Kotlin/Wasm): snapshot do shadow JS entra no
                    // JIT e a integração sincroniza nas fronteiras,
                    // como memória exportada. Matching spec aqui.
                    if let Some((owner, _)) =
                        shared.borrow().jit_memory_refs.get(&memory_id).copied()
                    {
                        if let Some(state_ptr) = jit_state_ptr(shared, owner) {
                            sync_jit_mem_to_shadow(shared, state_ptr);
                        }
                    }
                    sync_memory_from_js(shared, ctx, memory_id);
                    let (memory, store) = {
                        let reg = shared.borrow();
                        let Some(memory) =
                            reg.memories.get(&memory_id).and_then(|entry| entry.memory)
                        else {
                            return Some(Err(WasmError::Link(format!(
                                "import {module_name}.{field_name}: memória desconhecida"
                            ))
                            .into()));
                        };
                        (memory, reg.store.clone())
                    };
                    let (pages, provided_maximum, provided64, data) = {
                        let store = store.borrow();
                        let ty = memory.ty(&*store);
                        (
                            memory.size(&*store),
                            ty.maximum(),
                            ty.is_64(),
                            memory.data(&*store).to_vec(),
                        )
                    };
                    if provided64 != *memory64
                        || pages < *minimum
                        || maximum.is_some_and(|max| provided_maximum.is_none_or(|m| m > max))
                    {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória incompatível \
                             (minimum/maximum/memory64)"
                        ))
                        .into()));
                    }
                    imported_memories.push(ImportedMemory::Regular {
                        pages,
                        maximum: provided_maximum,
                        memory64: provided64,
                        data,
                    });
                    imported_regular_memories.push((memory_id, memory_import_index));
                    memory_import_index += 1;
                }
            }
            MetaExtern::Table {
                element,
                minimum,
                maximum,
                ..
            } => {
                let Some(table_id) = descriptor.get("ref").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tabela importada ausente"
                    ))
                    .into()));
                };
                let entry = {
                    let reg = shared.borrow();
                    reg.jit_tables.get(&table_id).map(|entry| {
                        (
                            Arc::clone(&entry.handle),
                            entry.element,
                            entry
                                .handle
                                .lock()
                                .map(|t| (t.len(), t.maximum()))
                                .unwrap_or((0, None)),
                        )
                    })
                };
                let Some((handle, provided_element, (len, provided_max))) = entry else {
                    if jit_only {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: tabela não é \
                             compartilhada (exige export JIT ou WebAssembly.Table GC)"
                        ))
                        .into()));
                    }
                    return None;
                };
                let invariant =
                    wasm_gc::val_subtype(provided_element.stored_val(), element.stored_val())
                        && wasm_gc::val_subtype(
                            element.stored_val(),
                            provided_element.stored_val(),
                        );
                if !invariant
                    || (len as u64) < *minimum
                    || maximum.is_some_and(|max| provided_max.is_none_or(|pm| u64::from(pm) > max))
                {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tabela incompatível \
                         (elemento invariante/minimum/maximum)"
                    ))
                    .into()));
                }
                imported_tables.push(handle);
            }
            MetaExtern::Global { value, mutable } => {
                if let Some(global_id) = descriptor.get("ref").and_then(|v| v.as_u64()) {
                    let entry = {
                        let reg = shared.borrow();
                        reg.jit_globals
                            .get(&global_id)
                            .map(|entry| (Arc::clone(&entry.handle), entry.value, entry.mutable))
                    };
                    let Some((handle, provided_value, provided_mutable)) = entry else {
                        if jit_only {
                            return Some(Err(WasmError::Link(format!(
                                "import {module_name}.{field_name}: global não é \
                                 compartilhado (exige export JIT ou WebAssembly.Global GC)"
                            ))
                            .into()));
                        }
                        return None;
                    };
                    let compatible = if *mutable || provided_mutable {
                        *mutable == provided_mutable
                            && wasm_gc::val_subtype(provided_value.stored_val(), value.stored_val())
                            && wasm_gc::val_subtype(value.stored_val(), provided_value.stored_val())
                    } else {
                        wasm_gc::val_subtype(provided_value.stored_val(), value.stored_val())
                    };
                    if !compatible {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: global incompatível \
                             (mutável invariante / imutável covariante)"
                        ))
                        .into()));
                    }
                    imported_globals.push(handle);
                } else {
                    if *mutable {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: valor cru não casa \
                             com global mutável"
                        ))
                        .into()));
                    }
                    let raw_array = raw_values
                        .as_object()
                        .cloned()
                        .and_then(|obj| JsArray::from_object(obj).ok());
                    let raw = match &raw_array {
                        Some(array) => match array.at(index as i64, ctx) {
                            Ok(value) => value,
                            Err(_) => JsValue::undefined(),
                        },
                        None => JsValue::undefined(),
                    };
                    let initial = match js_to_jit_val(shared, ctx, *value, &raw, 0, 0) {
                        Ok(initial) => initial,
                        Err(error) => return Some(Err(error.into())),
                    };
                    imported_globals.push(Arc::new(std::sync::Mutex::new(
                        SharedGlobal::with_initial(value.stored_val(), false, initial),
                    )));
                }
            }
        }
    }
    let instance_id = shared.borrow_mut().alloc_id();
    let mut host = Box::new(JitHostState {
        shared: Rc::clone(shared),
        instance_id,
        ctx: ctx as *mut Context,
        state: std::ptr::null_mut(),
        has_host_pthread: descs.iter().any(|desc| desc.host.is_some()),
        imports: Arc::from(descs),
        pending_error: None,
        group: PthreadGroup::new(),
    });
    let host_ptr = &mut *host as *mut JitHostState as *mut std::ffi::c_void;
    sync_all_memories_from_js(shared, ctx);
    shared.borrow_mut().invalidate_buffers();
    apply_can_block(shared);
    if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
        eprintln!("JIT instantiate: chamando JitInstance::instantiate descs={} globals={} tables={} memories={} tags={}",
            host.imports.len(), imported_globals.len(), imported_tables.len(), imported_memories.len(), tag_identities.len());
    }
    let instantiate_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        JitInstance::instantiate(
            Arc::clone(&jit_module),
            jit_limits(limits),
            host_ptr,
            Some(jit_host_import),
            &tag_identities,
            &imported_memories,
            &imported_tables,
            &imported_globals,
        )
    }));
    let instance = match instantiate_outcome {
        Ok(Ok(instance)) => instance,
        Ok(Err(JitInstantiateError::Fallback(error))) => {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                eprintln!("JIT instantiate fallback: {error:?}");
            }
            return None;
        }
        Ok(Err(JitInstantiateError::Link(message))) => {
            return Some(Err(OpError::from(WasmError::Link(message))))
        }
        Ok(Err(JitInstantiateError::Trap(trap))) => {
            if let JitTrap::Exception(exn) = trap {
                let value = exception_object_value(shared, ctx, exn, instance_id, 0);
                wasm_jit::exn_box_release(exn);
                return Some(match value {
                    Ok(value) => Err(OpError {
                        error: runtime_err("exceção WASM não capturada na start"),
                        value: Some(value),
                    }),
                    Err(error) => Err(error.into()),
                });
            }
            if trap == JitTrap::Host {
                if let Some(error) = host.pending_error.take() {
                    return Some(Err(error));
                }
            }
            return Some(Err(OpError::from(runtime_err(trap.message()))));
        }
        Err(payload) => {
            if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic sem mensagem".to_string());
                eprintln!("JIT instantiate panic: {msg}");
            }
            return None;
        }
    };
    host.ctx = std::ptr::null_mut();
    // Registra todas as tags da instância (identidade -> payload)
    // p/ construir Exception de throw não capturado, mesmo sem
    // export da tag.
    for (tag_index, tag) in jit_module.info.tags.iter().enumerate() {
        if let Some(identity) = instance.tag_identity(tag_index) {
            let params = jit_module
                .info
                .types
                .get(tag.type_index as usize)
                .and_then(|sig| sig.as_ref())
                .map(|sig| {
                    sig.params
                        .iter()
                        .map(|t| MetaVal::from_jit_type(&jit_module.info, *t))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            register_tag(shared, identity, params);
        }
    }
    // Exports na ordem dos metadados (observável via Object.keys),
    // resolvidos p/ índices JIT por nome+kind.
    let export_list: Vec<(String, MetaExtern)> = {
        let reg = shared.borrow();
        reg.modules.get(&module_id)?.meta.exports.clone()
    };
    let mut state = Box::new(JitInstanceState {
        instance,
        host,
        exported_memories: Vec::new(),
        exported_globals: Vec::new(),
        jit_mem_dirty: false,
        shadow_mem_dirty: false,
        jit_glob_dirty: false,
        shadow_glob_dirty: false,
    });
    let state_ptr = &mut *state as *mut JitInstanceState;
    state.host.state = state_ptr;
    if state.host.imports.iter().any(|desc| desc.host.is_some())
        && state.host.group.main_ptr().is_none()
    {
        let mut process = || {};
        let mut env = HostEnv {
            group: Arc::clone(&state.host.group),
            imports: Arc::clone(&state.host.imports),
            pthread_ptr: None,
            deadline: Instant::now() + limits.call_deadline,
            instance: &mut state.instance as *mut JitInstance,
            process: &mut process,
        };
        capture_main_ptr(&mut env);
    }
    for (memory_id, index) in &imported_regular_memories {
        state.exported_memories.push((*memory_id, *index));
        shared
            .borrow_mut()
            .jit_memory_refs
            .insert(*memory_id, (instance_id, *index));
    }
    let store = shared.borrow().store.clone();
    let mut exports_json = Vec::with_capacity(export_list.len());
    for (name, ty) in export_list {
        let mut entry = ty.json();
        let jit_export = jit_module
            .info
            .exports
            .iter()
            .find(|(export_name, _, _)| export_name == &name)
            .map(|(_, kind, index)| (*kind, *index as usize));
        let Some((kind, index)) = jit_export else {
            continue;
        };
        let mut export_token: Option<String> = None;
        let id = match (kind, &ty) {
            (JitExportKind::Func, MetaExtern::Func { params, results }) => {
                // Placeholder wasmi + callable JS (identidade).
                // A instância ainda não está no registro: registra
                // o estado antes p/ ensure_jit_func_id enxergar.
                // (Feito abaixo via placeholder direto.)
                let func_id = match create_jit_func_placeholder(
                    shared,
                    ctx,
                    instance_id,
                    index,
                    params,
                    results,
                ) {
                    Ok(id) => id,
                    Err(_) => continue,
                };
                // Re-export de import: identidade com a função JS.
                if let Some(Some(provided_index)) = func_provided.get(index) {
                    if let Some(user_root) = provided[*provided_index]
                        .get("userRoot")
                        .and_then(|v| v.as_u64())
                    {
                        shared
                            .borrow_mut()
                            .host_user_roots
                            .insert(func_id, user_root);
                    }
                }
                func_id
            }
            (
                JitExportKind::Memory,
                MetaExtern::Memory {
                    minimum,
                    maximum,
                    memory64,
                    shared: declared_shared,
                },
            ) => {
                // Shared (definida ou re-export de importada): o
                // objeto Memory é sobre o mesmo Arc, sem shadow
                // wasmi e sem sync — `.buffer` é o SAB aliado.
                if *declared_shared {
                    let Some(handle) = state.instance.memory_shared_handle(index) else {
                        continue;
                    };
                    let (memory_id, token) = shared.borrow_mut().register_shared_memory(handle);
                    export_token = Some(token);
                    memory_id
                } else if let Some((memory_id, _)) =
                    imported_regular_memories.iter().find(|(_, i)| *i == index)
                {
                    // Re-export de importada regular: mesmo objeto JS.
                    *memory_id
                } else {
                    let memory_ty = if *memory64 {
                        MemoryType::new64(*minimum, *maximum)
                    } else {
                        MemoryType::new(
                            u32::try_from(*minimum).unwrap_or(u32::MAX),
                            maximum.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
                        )
                    };
                    let memory = {
                        let mut store = store.borrow_mut();
                        match Memory::new(&mut *store, memory_ty) {
                            Ok(memory) => memory,
                            Err(_) => continue,
                        }
                    };
                    let memory_id = shared.borrow_mut().register_memory(memory);
                    shared
                        .borrow_mut()
                        .jit_memory_refs
                        .insert(memory_id, (instance_id, index));
                    state.exported_memories.push((memory_id, index));
                    memory_id
                }
            }
            (JitExportKind::Global, MetaExtern::Global { value, mutable }) => {
                if matches!(
                    value,
                    MetaVal::Gc { .. } | MetaVal::ExnRef | MetaVal::ConcreteFunc { .. }
                ) || (jit_only && matches!(value, MetaVal::FuncRef | MetaVal::ExternRef))
                {
                    let Some(handle) = state.instance.global_handle(index) else {
                        continue;
                    };
                    let existing = {
                        let reg = shared.borrow();
                        reg.jit_globals
                            .iter()
                            .find(|(_, entry)| Arc::ptr_eq(&entry.handle, &handle))
                            .map(|(id, _)| *id)
                    };
                    if let Some(id) = existing {
                        id
                    } else {
                        let id = shared.borrow_mut().alloc_id();
                        shared.borrow_mut().jit_globals.insert(
                            id,
                            JitGlobalEntry {
                                handle,
                                value: *value,
                                mutable: *mutable,
                                instance_id,
                                index,
                            },
                        );
                        id
                    }
                } else {
                    let Some(val_ty) = value.to_val_type() else {
                        continue;
                    };
                    let initial = state
                        .instance
                        .global_value(index)
                        .map(jit_val_to_val)
                        .unwrap_or_else(|| Val::default_for_ty(val_ty));
                    let global = {
                        let mut store = store.borrow_mut();
                        Global::new(
                            &mut *store,
                            initial,
                            if *mutable {
                                Mutability::Var
                            } else {
                                Mutability::Const
                            },
                        )
                    };
                    let global_id = shared.borrow_mut().register_global(global);
                    shared
                        .borrow_mut()
                        .jit_global_refs
                        .insert(global_id, (instance_id, index));
                    state.exported_globals.push((global_id, index));
                    global_id
                }
            }
            (JitExportKind::Table, MetaExtern::Table { element, .. }) => {
                let Some(handle) = state.instance.table_handle(index) else {
                    continue;
                };
                let existing = {
                    let reg = shared.borrow();
                    reg.jit_tables
                        .iter()
                        .find(|(_, entry)| Arc::ptr_eq(&entry.handle, &handle))
                        .map(|(id, _)| *id)
                };
                if let Some(id) = existing {
                    id
                } else {
                    let id = shared.borrow_mut().alloc_id();
                    shared.borrow_mut().jit_tables.insert(
                        id,
                        JitTableEntry {
                            handle,
                            element: *element,
                            instance_id,
                            index,
                        },
                    );
                    id
                }
            }
            (JitExportKind::Tag, MetaExtern::Tag { params }) => {
                let Some(identity) = state.instance.tag_identity(index) else {
                    continue;
                };
                register_tag(shared, identity, params.clone())
            }
            _ => continue,
        };
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("name".to_string(), serde_json::json!(name));
            obj.insert("id".to_string(), serde_json::json!(id));
            if let Some(user_root) = shared.borrow().host_user_roots.get(&id).copied() {
                obj.insert("userRoot".to_string(), serde_json::json!(user_root));
            }
            if let Some(token) = &export_token {
                obj.insert("token".to_string(), serde_json::json!(token));
            }
        }
        exports_json.push(entry);
    }
    if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
        eprintln!(
            "JIT instantiate: sucesso instance={instance_id} exports={}",
            exports_json.len()
        );
    }
    shared.borrow_mut().jit_instances.insert(instance_id, state);
    // Data segments/start já escreveram no nativo; shadows nascem
    // zerados/com valor inicial. Preguiçoso: só marca sujo.
    mark_jit_dirty(state_ptr);
    sync_all_memories_to_js(shared, ctx);
    Some(Ok((
        serde_json::json!({ "instance": instance_id, "exports": exports_json }),
        None,
        None,
    )))
}

// ---------------------------------------------------------------------------
// Tradução atômicos -> single-thread (fallback wasmi, sem shared/wait)
// ---------------------------------------------------------------------------
//
// Só p/ módulo atômico SEM memória shared e SEM wait/notify cuja
// compilação original falha nos dois backends (wasmi não tem
// threads; JIT inelegível/acima dos caps ou desligado). Módulo
// shared/wait/notify é só-JIT e nunca passa por aqui (ver
// `module_needs_jit_threads`): traduzir aquilo mascararia o
// compartilhamento. Aqui os atômicos viram load/op/store com trap
// de alinhamento preservado — correto p/ uma thread só, que é o
// único caso que chega neste caminho. Qualquer opcode desconhecido
// aborta a tradução e o erro original é devolvido intacto.

/// Leitor LEB de um módulo em tradução.
struct WasmReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> WasmReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn byte(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(byte)
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn uleb(&mut self) -> Option<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = self.byte()?;
            if shift >= 64 {
                return None;
            }
            result |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(result);
            }
            shift += 7;
        }
    }

    /// sLEB genérico (blocktype/valtype/heaptype/const).
    fn sleb(&mut self) -> Option<i64> {
        let mut result: i64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = self.byte()?;
            if shift < 64 {
                result |= i64::from(byte & 0x7f) << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                if shift < 64 && byte & 0x40 != 0 {
                    result |= -1i64 << shift;
                }
                return Some(result);
            }
            if shift > 70 {
                return None;
            }
        }
    }

    fn name(&mut self) -> Option<&'a [u8]> {
        let len = self.uleb()? as usize;
        self.take(len)
    }
}

fn write_uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Limites de memória/tabela: flags, initial, [maximum],
/// [page-size-log2]. Devolve (flags, é64, bytes crus do resto).
fn read_limits(reader: &mut WasmReader<'_>) -> Option<(u64, bool)> {
    let flags = reader.uleb()?;
    let _initial = reader.uleb()?;
    if flags & 0x01 != 0 {
        let _maximum = reader.uleb()?;
    }
    if flags & 0x08 != 0 {
        // custom-page-sizes: log2 do tamanho da página.
        let _page_size = reader.uleb()?;
    }
    Some((flags, flags & 0x04 != 0))
}

/// Reescreve limites limpando o bit `shared` (0x02).
fn rewrite_limits(raw: &[u8]) -> Option<Vec<u8>> {
    let mut reader = WasmReader::new(raw);
    let flags = reader.uleb()?;
    if flags & 0x02 == 0 {
        return Some(raw.to_vec());
    }
    let mut out = Vec::with_capacity(raw.len());
    write_uleb(&mut out, flags & !0x02);
    out.extend_from_slice(&raw[reader.pos..]);
    Some(out)
}

/// Contexto da tradução: tipos de função (nº de params) e
/// endereçamento (i32/i64) de cada memória, na ordem dos índices.
struct TranslateCtx {
    func_param_counts: Vec<usize>,
    memory64: Vec<bool>,
    changed: bool,
}

/// Traduz um módulo com threads p/ single-thread. `None` se não há
/// nada de threads ou se qualquer parte não é decodificável com
/// segurança (o chamador usa os bytes originais).
fn translate_threads_module(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
        return None;
    }
    // Primeira passagem: coleta tipos/imports/funções/memórias.
    let mut ctx = TranslateCtx {
        func_param_counts: Vec::new(),
        memory64: Vec::new(),
        changed: false,
    };
    let mut type_params: Vec<usize> = Vec::new();
    let mut reader = WasmReader::new(&bytes[8..]);
    let mut sections: Vec<(u8, usize, usize)> = Vec::new(); // id, início payload, fim
    while reader.remaining() > 0 {
        let id = reader.byte()?;
        let size = reader.uleb()? as usize;
        let start = reader.pos;
        let payload = reader.take(size)?;
        sections.push((id, start + 8, start + 8 + size));
        let mut section = WasmReader::new(payload);
        match id {
            1 => {
                // Type: só formas 0x60 (rec/subtype = GC: aborta).
                let count = section.uleb()?;
                for _ in 0..count {
                    if section.byte()? != 0x60 {
                        return None;
                    }
                    let params = section.uleb()?;
                    for _ in 0..params {
                        section.sleb()?;
                    }
                    let results = section.uleb()?;
                    for _ in 0..results {
                        section.sleb()?;
                    }
                    type_params.push(params as usize);
                }
            }
            2 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    section.name()?;
                    section.name()?;
                    match section.byte()? {
                        0 => {
                            let type_index = section.uleb()? as usize;
                            ctx.func_param_counts.push(*type_params.get(type_index)?);
                        }
                        1 => {
                            section.sleb()?; // elemtype
                            read_limits(&mut section)?;
                        }
                        2 => {
                            let start = section.pos;
                            let (flags, is64) = read_limits(&mut section)?;
                            let _ = start;
                            if flags & 0x02 != 0 {
                                ctx.changed = true;
                            }
                            ctx.memory64.push(is64);
                        }
                        3 => {
                            section.sleb()?; // valtype
                            section.byte()?; // mutabilidade
                        }
                        // Tag (exception-handling): tradução não ajuda.
                        _ => return None,
                    }
                }
            }
            3 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let type_index = section.uleb()? as usize;
                    ctx.func_param_counts.push(*type_params.get(type_index)?);
                }
            }
            5 => {
                let count = section.uleb()?;
                for _ in 0..count {
                    let (flags, is64) = read_limits(&mut section)?;
                    if flags & 0x02 != 0 {
                        ctx.changed = true;
                    }
                    ctx.memory64.push(is64);
                }
            }
            _ => {}
        }
    }
    // Segunda passagem: reescreve import/memory/code; resto verbatim.
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..8]);
    // Índice da primeira função definida = total - definidas; o
    // code section segue a ordem das definidas, e func_param_counts
    // já traz imports+definidas em ordem. O deslocamento é
    // calculado quando o code section aparece.
    let mut code_seen = 0usize;
    for (id, start, end) in &sections {
        let payload = &bytes[*start..*end];
        let rewritten: Option<Vec<u8>> = match id {
            2 => rewrite_import_section(payload, &mut ctx),
            5 => rewrite_memory_section(payload, &mut ctx),
            10 => {
                let total_funcs = ctx.func_param_counts.len();
                let bodies = {
                    let mut section = WasmReader::new(payload);
                    section.uleb()? as usize
                };
                let first_defined = total_funcs.checked_sub(bodies)?;
                let result = rewrite_code_section(payload, &mut ctx, first_defined + code_seen);
                code_seen += bodies;
                result
            }
            _ => None,
        };
        match rewritten {
            Some(new_payload) => {
                out.push(*id);
                write_uleb(&mut out, new_payload.len() as u64);
                out.extend_from_slice(&new_payload);
            }
            None => {
                if matches!(id, 2 | 5 | 10) {
                    // Seção que precisava reescrever mas não deu:
                    // só é problema se havia threads nela; o
                    // changed final decide. Copia verbatim e segue;
                    // se changed e a cópia mantém atomics, a
                    // compilação traduzida falha e o chamador usa
                    // o erro original.
                }
                out.push(*id);
                write_uleb(&mut out, payload.len() as u64);
                out.extend_from_slice(payload);
            }
        }
    }
    if ctx.changed {
        Some(out)
    } else {
        None
    }
}

fn rewrite_import_section(payload: &[u8], _ctx: &mut TranslateCtx) -> Option<Vec<u8>> {
    let mut reader = WasmReader::new(payload);
    let count = reader.uleb()?;
    let mut out = Vec::with_capacity(payload.len());
    write_uleb(&mut out, count);
    for _ in 0..count {
        let entry_start = reader.pos;
        reader.name()?;
        reader.name()?;
        let kind = reader.byte()?;
        let desc_start = reader.pos;
        match kind {
            0 => {
                reader.uleb()?;
            }
            1 => {
                reader.sleb()?;
                read_limits(&mut reader)?;
            }
            2 => {
                read_limits(&mut reader)?;
                let raw_desc = &payload[desc_start..reader.pos];
                out.extend_from_slice(&payload[entry_start..desc_start]);
                out.extend_from_slice(&rewrite_limits(raw_desc)?);
                continue;
            }
            3 => {
                reader.sleb()?;
                reader.byte()?;
            }
            _ => return None,
        }
        out.extend_from_slice(&payload[entry_start..reader.pos]);
    }
    Some(out)
}

fn rewrite_memory_section(payload: &[u8], ctx: &mut TranslateCtx) -> Option<Vec<u8>> {
    let _ = ctx;
    let mut reader = WasmReader::new(payload);
    let count = reader.uleb()?;
    let mut out = Vec::with_capacity(payload.len());
    write_uleb(&mut out, count);
    for _ in 0..count {
        let start = reader.pos;
        read_limits(&mut reader)?;
        out.extend_from_slice(&rewrite_limits(&payload[start..reader.pos])?);
    }
    Some(out)
}

fn rewrite_code_section(
    payload: &[u8],
    ctx: &mut TranslateCtx,
    first_func_index: usize,
) -> Option<Vec<u8>> {
    let mut reader = WasmReader::new(payload);
    let count = reader.uleb()?;
    let mut out = Vec::with_capacity(payload.len());
    write_uleb(&mut out, count);
    for index in 0..count as usize {
        let body_size = reader.uleb()? as usize;
        let body = reader.take(body_size)?;
        let params = *ctx
            .func_param_counts
            .get(first_func_index + index)
            .unwrap_or(&0);
        let new_body = rewrite_function_body(body, params, ctx)?;
        write_uleb(&mut out, new_body.len() as u64);
        out.extend_from_slice(&new_body);
    }
    Some(out)
}

/// Instrução decodificada: verbatim ou atômica p/ reescrever.
enum Instr<'a> {
    Raw(&'a [u8]),
    Atomic {
        subop: u64,
        memarg: Option<(u64, u64, u64)>, // align, memidx, offset
    },
}

fn read_memarg(reader: &mut WasmReader<'_>) -> Option<(u64, u64, u64)> {
    let align = reader.uleb()?;
    let memidx = if align & 0x40 != 0 { reader.uleb()? } else { 0 };
    let offset = reader.uleb()?;
    Some((align & !0x40, memidx, offset))
}

/// Decodifica uma instrução; `None` = opcode desconhecido (aborta
/// a tradução inteira: nunca reescrever no escuro).
fn decode_instr<'a>(reader: &mut WasmReader<'a>) -> Option<Instr<'a>> {
    let start = reader.pos;
    let opcode = reader.byte()?;
    match opcode {
        // Sem operandos.
        0x00 | 0x01 | 0x05 | 0x0a | 0x0b | 0x0f | 0x19 | 0x1a | 0x1b | 0xd1 | 0xd3 | 0xd4 => {}
        // block/loop/if/try: blocktype.
        0x02 | 0x03 | 0x04 | 0x06 => {
            reader.sleb()?;
        }
        // try_table: blocktype + vec de catch clauses.
        0x1f => {
            reader.sleb()?;
            let clauses = reader.uleb()?;
            for _ in 0..clauses {
                match reader.byte()? {
                    0x00 | 0x01 => {
                        reader.uleb()?; // tagidx
                        reader.uleb()?; // labelidx
                    }
                    0x02 | 0x03 => {
                        reader.uleb()?; // labelidx
                    }
                    _ => return None,
                }
            }
        }
        // Um índice (label/func/type/local/global/table/tag).
        0x07
        | 0x08
        | 0x09
        | 0x0c
        | 0x0d
        | 0x10
        | 0x12
        | 0x14
        | 0x15
        | 0x18
        | 0x20..=0x26
        | 0xd2
        | 0xd5
        | 0xd6 => {
            reader.uleb()?;
        }
        // br_table.
        0x0e => {
            let targets = reader.uleb()?;
            for _ in 0..=targets {
                reader.uleb()?;
            }
        }
        // call_indirect / return_call_indirect: typeidx + tableidx.
        0x11 | 0x13 => {
            reader.uleb()?;
            reader.uleb()?;
        }
        // select tipado: vec de valtypes.
        0x1c => {
            let count = reader.uleb()?;
            for _ in 0..count {
                reader.sleb()?;
            }
        }
        // Loads/stores comuns: memarg.
        0x28..=0x3e => {
            read_memarg(reader)?;
        }
        // memory.size/grow: memidx.
        0x3f | 0x40 => {
            reader.uleb()?;
        }
        // Constantes.
        0x41 | 0x42 => {
            reader.sleb()?;
        }
        0x43 => {
            reader.take(4)?;
        }
        0x44 => {
            reader.take(8)?;
        }
        // Numéricas sem operandos (comparação/aritmética/conversão
        // + sign-extension 0xc0..=0xc4).
        0x45..=0xc4 => {}
        // ref.null: heaptype.
        0xd0 => {
            reader.sleb()?;
        }
        // Prefixo misc (0xfc).
        0xfc => {
            let subop = reader.uleb()?;
            match subop {
                // trunc_sat + wide-arithmetic (add128/sub128/mul128
                // e variantes): sem operandos.
                0..=7 | 19..=26 => {}
                8 => {
                    reader.uleb()?; // dataidx
                    reader.uleb()?; // memidx
                }
                9 | 13 => {
                    reader.uleb()?;
                }
                10 | 14 => {
                    reader.uleb()?;
                    reader.uleb()?;
                }
                11 | 12 | 15 | 16 | 17 | 18 => {
                    if subop == 12 {
                        reader.uleb()?; // elemidx
                    }
                    reader.uleb()?; // tableidx/memidx
                }
                _ => return None,
            }
        }
        // Prefixo SIMD (0xfd).
        0xfd => {
            let subop = reader.uleb()?;
            match subop {
                // v128 load/store + load*_zero: memarg.
                0..=11 | 92 | 93 => {
                    read_memarg(reader)?;
                }
                // v128.const / i8x16.shuffle: 16 bytes.
                12 | 13 => {
                    reader.take(16)?;
                }
                // extract/replace lane: 1 byte.
                21..=34 => {
                    reader.byte()?;
                }
                // load_lane/store_lane: memarg + lane.
                84..=91 => {
                    read_memarg(reader)?;
                    reader.byte()?;
                }
                // Demais ops SIMD/relaxed-simd conhecidas: sem
                // operandos. Fora da faixa conhecida, aborta.
                14..=20 | 35..=83 | 94..=282 => {}
                _ => return None,
            }
        }
        // Prefixo atômico (0xfe): o alvo da tradução.
        0xfe => {
            let subop = reader.uleb()?;
            let memarg = match subop {
                0x03 => {
                    reader.byte()?; // flags da fence
                    None
                }
                0x00..=0x02 | 0x10..=0x4e => Some(read_memarg(reader)?),
                _ => return None,
            };
            return Some(Instr::Atomic { subop, memarg });
        }
        // GC (0xfb) e qualquer outro: aborta.
        _ => return None,
    }
    Some(Instr::Raw(&reader.bytes[start..reader.pos]))
}

/// Locais scratch acrescentados (i32 x4 + i64 x4) e seus índices.
struct Scratch {
    addr32: u64,
    old32: u64,
    operand32: u64,
    repl32: u64,
    addr64: u64,
    old64: u64,
    operand64: u64,
    repl64: u64,
}

fn emit_local(out: &mut Vec<u8>, opcode: u8, index: u64) {
    out.push(opcode);
    write_uleb(out, index);
}

fn emit_memarg(out: &mut Vec<u8>, align: u64, memidx: u64, offset: u64) {
    if memidx != 0 {
        write_uleb(out, align | 0x40);
        write_uleb(out, memidx);
    } else {
        write_uleb(out, align);
    }
    write_uleb(out, offset);
}

/// Checagem de alinhamento natural: topo da pilha é o endereço
/// (preservado); desalinhado -> unreachable (trap), como o atômico.
/// Pilha: [addr] -> [addr].
fn emit_alignment_check(out: &mut Vec<u8>, addr64: bool, mask: u64) {
    if mask == 0 {
        return;
    }
    // local.tee já guardou o endereço; aqui: dup via local.get é
    // responsabilidade do chamador. Sequência espera [addr, addr].
    out.push(if addr64 { 0x42 } else { 0x41 }); // i64/i32.const
    write_uleb(out, mask);
    out.push(if addr64 { 0x83 } else { 0x71 }); // and
    out.push(0x04); // if
    out.push(0x40); // blocktype vazio
    out.push(0x00); // unreachable
    out.push(0x0b); // end
}

/// Reescreve uma instrução atômica em sequência single-thread.
/// `addr64`: endereçamento da memória alvo.
fn emit_atomic(
    out: &mut Vec<u8>,
    subop: u64,
    memarg: Option<(u64, u64, u64)>,
    addr64: bool,
    scratch: &Scratch,
) -> Option<()> {
    // Tabelas por variante (0..6): i32, i64, i32_8, i32_16,
    // i64_8, i64_16, i64_32.
    const LOAD: [u8; 7] = [0x28, 0x29, 0x2d, 0x2f, 0x31, 0x33, 0x35];
    const STORE: [u8; 7] = [0x36, 0x37, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e];
    const VAL64: [bool; 7] = [false, true, false, false, true, true, true];
    const MASK: [u64; 7] = [3, 7, 0, 1, 0, 1, 3];
    let (align, memidx, offset) = memarg.unwrap_or((0, 0, 0));
    let addr_local = if addr64 {
        scratch.addr64
    } else {
        scratch.addr32
    };
    // Guarda endereço em local + checa alinhamento.
    // Pilha de entrada varia; o chamador posiciona.
    let check = |out: &mut Vec<u8>, mask: u64| {
        emit_local(out, 0x22, addr_local); // local.tee addr
        if mask != 0 {
            emit_local(out, 0x20, addr_local); // local.get addr
            emit_alignment_check(out, addr64, mask);
        }
        // Pilha: [addr] (o get foi consumido pela checagem? não:
        // [addr(tee), addr(get)] -> const/and consome o get e o
        // const -> [addr, cond] -> if consome cond -> [addr]).
    };
    match subop {
        // atomic.fence -> nop
        0x03 => out.push(0x01),
        // memory.atomic.notify: [addr, count] -> 0
        0x00 => {
            out.push(0x1a); // drop count
            check(out, 3);
            out.push(0x1a); // drop addr
            out.extend_from_slice(&[0x41, 0x00]); // i32.const 0
        }
        // memory.atomic.wait32/64: [addr, expected, timeout] -> i32
        0x01 | 0x02 => {
            let val64 = subop == 0x02;
            let (exp_local, load_op, eq_op) = if val64 {
                (scratch.operand64, 0x29u8, 0x51u8)
            } else {
                (scratch.operand32, 0x28u8, 0x46u8)
            };
            out.push(0x1a); // drop timeout
            emit_local(out, 0x21, exp_local); // local.set expected
            check(out, if val64 { 7 } else { 3 });
            out.push(load_op);
            emit_memarg(out, align, memidx, offset);
            emit_local(out, 0x20, exp_local);
            out.push(eq_op);
            out.push(0x04); // if (result i32)
            out.push(0x7f);
            out.extend_from_slice(&[0x41, 0x02]); // timed-out
            out.push(0x05); // else
            out.extend_from_slice(&[0x41, 0x01]); // not-equal
            out.push(0x0b); // end
        }
        // Loads atômicos 0x10..=0x16.
        0x10..=0x16 => {
            let variant = (subop - 0x10) as usize;
            check(out, MASK[variant]);
            out.push(LOAD[variant]);
            emit_memarg(out, align, memidx, offset);
        }
        // Stores atômicos 0x17..=0x1d: [addr, valor]
        0x17..=0x1d => {
            let variant = (subop - 0x17) as usize;
            let val_local = if VAL64[variant] {
                scratch.operand64
            } else {
                scratch.operand32
            };
            emit_local(out, 0x21, val_local); // local.set valor
            check(out, MASK[variant]);
            emit_local(out, 0x20, val_local);
            out.push(STORE[variant]);
            emit_memarg(out, align, memidx, offset);
        }
        // RMW 0x1e..=0x47 (add/sub/and/or/xor/xchg) e
        // cmpxchg 0x48..=0x4e, grupos de 7 variantes.
        0x1e..=0x4e => {
            let group = (subop - 0x1e) / 7; // 0 add 1 sub 2 and 3 or 4 xor 5 xchg 6 cmpxchg
            let variant = ((subop - 0x1e) % 7) as usize;
            let val64 = VAL64[variant];
            let (old_local, operand_local, repl_local) = if val64 {
                (scratch.old64, scratch.operand64, scratch.repl64)
            } else {
                (scratch.old32, scratch.operand32, scratch.repl32)
            };
            if group == 6 {
                // cmpxchg: [addr, expected, replacement] -> old
                emit_local(out, 0x21, repl_local);
                emit_local(out, 0x21, operand_local);
                check(out, MASK[variant]);
                out.push(LOAD[variant]);
                emit_memarg(out, align, memidx, offset);
                emit_local(out, 0x21, old_local);
                emit_local(out, 0x20, old_local);
                emit_local(out, 0x20, operand_local);
                out.push(if val64 { 0x51 } else { 0x46 }); // eq
                out.push(0x04); // if
                out.push(0x40);
                emit_local(out, 0x20, addr_local);
                emit_local(out, 0x20, repl_local);
                out.push(STORE[variant]);
                emit_memarg(out, align, memidx, offset);
                out.push(0x0b); // end
                emit_local(out, 0x20, old_local);
            } else {
                // RMW: [addr, operand] -> old
                emit_local(out, 0x21, operand_local);
                check(out, MASK[variant]);
                out.push(LOAD[variant]);
                emit_memarg(out, align, memidx, offset);
                emit_local(out, 0x21, old_local);
                emit_local(out, 0x20, addr_local);
                if group == 5 {
                    // xchg: novo = operand
                    emit_local(out, 0x20, operand_local);
                } else {
                    emit_local(out, 0x20, old_local);
                    emit_local(out, 0x20, operand_local);
                    let op = match (group, val64) {
                        (0, false) => 0x6a, // i32.add
                        (0, true) => 0x7c,  // i64.add
                        (1, false) => 0x6b, // i32.sub
                        (1, true) => 0x7d,  // i64.sub
                        (2, false) => 0x71, // i32.and
                        (2, true) => 0x83,  // i64.and
                        (3, false) => 0x72, // i32.or
                        (3, true) => 0x84,  // i64.or
                        (4, false) => 0x73, // i32.xor
                        (4, true) => 0x85,  // i64.xor
                        _ => return None,
                    };
                    out.push(op);
                }
                out.push(STORE[variant]);
                emit_memarg(out, align, memidx, offset);
                emit_local(out, 0x20, old_local);
            }
        }
        _ => return None,
    }
    Some(())
}

fn rewrite_function_body(body: &[u8], params: usize, ctx: &mut TranslateCtx) -> Option<Vec<u8>> {
    let mut reader = WasmReader::new(body);
    let local_groups = reader.uleb()?;
    let mut locals: Vec<(u64, u8)> = Vec::new();
    let mut local_count: u64 = 0;
    for _ in 0..local_groups {
        let count = reader.uleb()?;
        let ty = reader.byte()?;
        local_count = local_count.checked_add(count)?;
        locals.push((count, ty));
    }
    // Decodifica tudo antes de emitir (aborta sem meio-termo).
    let mut instrs: Vec<Instr<'_>> = Vec::new();
    let mut has_atomic = false;
    while reader.remaining() > 0 {
        let instr = decode_instr(&mut reader)?;
        if matches!(instr, Instr::Atomic { .. }) {
            has_atomic = true;
        }
        instrs.push(instr);
    }
    if !has_atomic {
        return Some(body.to_vec());
    }
    ctx.changed = true;
    let base = params as u64 + local_count;
    let scratch = Scratch {
        addr32: base,
        old32: base + 1,
        operand32: base + 2,
        repl32: base + 3,
        addr64: base + 4,
        old64: base + 5,
        operand64: base + 6,
        repl64: base + 7,
    };
    let mut out = Vec::with_capacity(body.len() + 64);
    write_uleb(&mut out, local_groups + 2);
    for (count, ty) in &locals {
        write_uleb(&mut out, *count);
        out.push(*ty);
    }
    write_uleb(&mut out, 4);
    out.push(0x7f); // i32 x4
    write_uleb(&mut out, 4);
    out.push(0x7e); // i64 x4
    for instr in &instrs {
        match instr {
            Instr::Raw(raw) => out.extend_from_slice(raw),
            Instr::Atomic { subop, memarg } => {
                let memidx = memarg.map(|(_, memidx, _)| memidx).unwrap_or(0);
                let addr64 = ctx.memory64.get(memidx as usize).copied().unwrap_or(false);
                emit_atomic(&mut out, *subop, *memarg, addr64, &scratch)?;
            }
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Operações do dispatch nativo (__tg_wasm)
// ---------------------------------------------------------------------------

type OpResponse = (serde_json::Value, Option<JsValue>, Option<Vec<JsValue>>);

fn req_u64(req: &serde_json::Value, field: &str) -> WasmResult<u64> {
    req.get(field)
        .and_then(|v| v.as_u64())
        .ok_or_else(|| type_err(format!("campo ausente: {field}")))
}

fn req_str<'a>(req: &'a serde_json::Value, field: &str) -> WasmResult<&'a str> {
    req.get(field)
        .and_then(|v| v.as_str())
        .ok_or_else(|| type_err(format!("campo ausente: {field}")))
}

fn req_u64_str(req: &serde_json::Value, field: &str) -> WasmResult<u64> {
    let text = req_str(req, field)?;
    text.parse::<u64>()
        .map_err(|_| WasmError::Range(format!("valor fora de faixa: {field}={text}")))
}

fn op_compile(shared: &SharedRegistry, ctx: &mut Context, value: &JsValue) -> OpResult<OpResponse> {
    let (engine, limits) = {
        let reg = shared.borrow();
        (reg.engine.clone(), reg.limits.clone())
    };
    let (module, jit, interp, meta, jit_only, interp_bytes) =
        with_buffer_source_bytes(value, ctx, limits.max_module_bytes, |bytes| {
            compile_module(shared, &engine, bytes)
        })?;
    let meta_json = meta.json();
    let id = {
        let mut reg = shared.borrow_mut();
        if reg.modules.len() >= reg.limits.max_modules {
            return Err(runtime_err(format!(
                "limite de {} módulos compilados vivos",
                reg.limits.max_modules
            ))
            .into());
        }
        let id = reg.alloc_id();
        reg.modules.insert(
            id,
            ModuleEntry {
                module,
                jit,
                interp,
                interp_bytes,
                meta,
                jit_only,
            },
        );
        id
    };
    let mut json = meta_json;
    if let Some(obj) = json.as_object_mut() {
        obj.insert("module".to_string(), serde_json::json!(id));
    }
    Ok((json, None, None))
}

fn op_validate(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let (engine, limits) = {
        let reg = shared.borrow();
        (reg.engine.clone(), reg.limits.clone())
    };
    let valid = match with_buffer_source_bytes(value, ctx, limits.max_module_bytes, |bytes| {
        // Consistente com compile: válido se algum backend
        // compila — wasmi, tradução atômica single-thread, JIT
        // ligado, ou interpretador próprio (EH/GC/shared sem JIT).
        let jit_enabled = !std::env::var_os("TG_WASM_JIT").is_some_and(|v| v == "0");
        let valid = Module::validate(&engine, bytes).is_ok()
            || translate_threads_module(bytes)
                .is_some_and(|translated| Module::validate(&engine, &translated).is_ok())
            || (jit_enabled && wasm_jit::validate_module(bytes))
            || wasm_interp::validate_subset(bytes);
        Ok(valid)
    }) {
        Ok(valid) => valid,
        Err(WasmError::Range(_)) => false,
        Err(error) => return Err(error.into()),
    };
    Ok((serde_json::json!({ "valid": valid }), None, None))
}

fn op_custom_sections(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let module_id = req_u64(req, "module")?;
    let name = req_str(req, "name")?.to_string();
    let sections: Vec<Vec<u8>> = {
        let reg = shared.borrow();
        let entry = reg
            .modules
            .get(&module_id)
            .ok_or_else(|| type_err("módulo desconhecido"))?;
        entry
            .meta
            .custom_sections
            .iter()
            .filter(|(section_name, _)| section_name == &name)
            .map(|(_, data)| data.clone())
            .collect()
    };
    let mut values = Vec::with_capacity(sections.len());
    for section in sections {
        let buffer = JsArrayBuffer::from_byte_block(section, ctx)
            .map_err(|e| WasmError::Js(e.to_string()))?;
        values.push(JsValue::from(buffer));
    }
    Ok((serde_json::json!({}), None, Some(values)))
}

// ---------------------------------------------------------------------------
// Integração do interpretador próprio (Fase 2d) com o registro/JS
// ---------------------------------------------------------------------------
//
// Espelha a integração JIT: função exportada é placeholder wasmi
// + callable JS (identidade), memória não-shared/tabela
// funcref-externref/global numérico são shadows wasmi
// sincronizados nas fronteiras, memória shared é o mesmo
// `SharedMemory` aliado ao SAB (sem shadow, sem cópia), tag é
// identidade real. Tabela/global GC/exnref importada/exportada
// não tem handle compartilhado entre backends: `LinkError`
// declarado (nunca cópia silenciosa).

struct InterpInstanceState {
    instance: InterpInstance,
    /// (id do shadow, índice) por kind.
    memory_shadows: Vec<(u64, usize)>,
    table_shadows: Vec<(u64, usize)>,
    global_shadows: Vec<(u64, usize)>,
}

fn interp_state_ptr(shared: &SharedRegistry, instance_id: u64) -> Option<*mut InterpInstanceState> {
    shared
        .borrow()
        .interp_instances
        .get(&instance_id)
        .map(|state| &**state as *const InterpInstanceState as *mut InterpInstanceState)
}

fn interp_limits(limits: &WasmLimits, shared: &SharedRegistry) -> wasm_interp::Limits {
    let (deadline, can_block) = {
        let reg = shared.borrow();
        (reg.deadline, reg.can_block)
    };
    wasm_interp::Limits {
        max_memory_bytes: limits.max_memory_bytes,
        max_table_elements: limits.max_table_elements,
        gc_heap_bytes: limits.gc_heap_bytes,
        max_recursion_depth: limits.max_recursion_depth,
        deadline,
        can_block,
    }
}

/// Callable JS p/ um func id (cria uma vez, enraíza): funcref
/// entre instâncias/backends chama via `call_func`.
fn ensure_callable_root(
    shared: &SharedRegistry,
    ctx: &mut Context,
    func_id: u64,
) -> WasmResult<u64> {
    if let Some(root) = shared.borrow().func_callable_roots.get(&func_id).copied() {
        return Ok(root);
    }
    let capture = JitFuncCapture {
        shared: Rc::clone(shared),
        func_id,
    };
    let native = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &JitFuncCapture, ctx| {
            let values = call_func(&capture.shared, ctx, capture.func_id, args)
                .map_err(|error| throw_op_error(ctx, error))?;
            Ok(match values.as_slice() {
                [] => JsValue::undefined(),
                [single] => single.clone(),
                many => JsValue::from(JsArray::from_iter(many.iter().cloned(), ctx)),
            })
        },
        capture,
    );
    let native_obj = native.to_js_function(ctx.realm());
    let root = root_push(shared, ctx, JsValue::from(native_obj))?;
    shared
        .borrow_mut()
        .func_callable_roots
        .insert(func_id, root);
    Ok(root)
}

fn interp_ref_object_value(
    shared: &SharedRegistry,
    ctx: &mut Context,
    reference: &InterpRef,
) -> WasmResult<JsValue> {
    let existing: Vec<u64> = shared
        .borrow()
        .interp_ref_objects
        .iter()
        .filter(|(_, value)| interp_ref_same(value, reference))
        .map(|(root, _)| *root)
        .collect();
    if let Some(root) = existing.first() {
        return root_get(shared, ctx, *root);
    }
    let object = JsObject::with_object_proto(ctx.intrinsics());
    let value = JsValue::from(object);
    let root = root_push(shared, ctx, value.clone())?;
    shared
        .borrow_mut()
        .interp_ref_objects
        .push((root, reference.clone()));
    Ok(value)
}

fn interp_ref_same(a: &InterpRef, b: &InterpRef) -> bool {
    match (a, b) {
        (InterpRef::Gc(x), InterpRef::Gc(y)) => Rc::ptr_eq(x, y),
        (InterpRef::I31(x), InterpRef::I31(y)) => x == y,
        (InterpRef::Exn(x), InterpRef::Exn(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn js_interp_ref(shared: &SharedRegistry, ctx: &mut Context, value: &JsValue) -> Option<InterpRef> {
    value.as_object()?;
    let entries = shared.borrow().interp_ref_objects.clone();
    for (root, reference) in entries {
        if let Ok(candidate) = root_get(shared, ctx, root) {
            if &candidate == value {
                return Some(reference);
            }
        }
    }
    None
}

/// JS -> valor do interpretador (fronteira de export/import/tag).
fn js_to_interp_val(
    shared: &SharedRegistry,
    ctx: &mut Context,
    ty: MetaVal,
    value: &JsValue,
    instance_id: u64,
    depth: usize,
) -> WasmResult<InterpVal> {
    Ok(match ty {
        MetaVal::I32 => InterpVal::I32(to_int32(value, ctx)?),
        MetaVal::I64 => match value {
            JsValue::BigInt(big) => InterpVal::I64(bigint_to_i64_wrapping(big)),
            _ => return Err(type_err("i64 exige BigInt na fronteira JS")),
        },
        MetaVal::F32 => InterpVal::F32(to_f64(value, ctx)? as f32),
        MetaVal::F64 => InterpVal::F64(to_f64(value, ctx)?),
        MetaVal::V128 => return Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)")),
        MetaVal::FuncRef | MetaVal::ConcreteFunc { .. } => {
            if value.is_null() || value.is_undefined() {
                if matches!(
                    ty,
                    MetaVal::ConcreteFunc {
                        nullable: false,
                        ..
                    }
                ) {
                    return Err(type_err("funcref não-nullable exige função"));
                }
                InterpVal::Ref(InterpRef::Null)
            } else {
                let func_id = marker_func_id(value, ctx)
                    .ok_or_else(|| type_err("funcref exige função exportada do WASM ou null"))?;
                let (params, results) = {
                    let reg = shared.borrow();
                    let entry = reg
                        .funcs
                        .get(&func_id)
                        .ok_or_else(|| type_err("funcref desconhecida"))?;
                    (entry.params.clone(), entry.results.clone())
                };
                if let Some((owner, index)) =
                    shared.borrow().interp_func_refs.get(&func_id).copied()
                {
                    if owner == instance_id {
                        // Subtipo concreto conferido no call_ref/cast.
                        return Ok(InterpVal::Ref(InterpRef::Func(index as u32)));
                    }
                }
                let root = ensure_callable_root(shared, ctx, func_id)?;
                let canon_sig = func_canon_sig(shared, func_id);
                InterpVal::Ref(InterpRef::Host(Rc::new(InterpHostFunc {
                    root,
                    direct: true,
                    params: params.iter().map(|t| t.stored_val()).collect(),
                    results: results.iter().map(|t| t.stored_val()).collect(),
                    canon_sig,
                })))
            }
        }
        MetaVal::ExternRef => {
            if value.is_null() {
                InterpVal::Ref(InterpRef::Null)
            } else if let Some(reference) = js_interp_ref(shared, ctx, value) {
                // Objeto GC do interpretador convertido p/
                // externref mantém a referência (convert_any
                // desfaz a caixa extern; struct/array volta igual).
                InterpVal::Ref(reference)
            } else if js_gc_encoding(shared, ctx, value).is_some() {
                return Err(type_err(
                    "objeto GC criado pelo JIT não entra no interpretador \
                     (sem handle compartilhado entre backends)",
                ));
            } else {
                InterpVal::Ref(InterpRef::Extern(root_push(shared, ctx, value.clone())?))
            }
        }
        MetaVal::Gc { nullable, .. } => {
            if value.is_null() || value.is_undefined() {
                if !nullable {
                    return Err(type_err("referência GC não-nullable exige objeto"));
                }
                InterpVal::Ref(InterpRef::Null)
            } else {
                let reference = js_interp_ref(shared, ctx, value).ok_or_else(|| {
                    if js_gc_encoding(shared, ctx, value).is_some() {
                        type_err(
                            "objeto GC criado pelo JIT não entra no interpretador \
                             (sem handle compartilhado entre backends)",
                        )
                    } else {
                        type_err(
                            "valor GC exige objeto opaco vindo do WASM \
                             (cast forjado rejeitado)",
                        )
                    }
                })?;
                if !wasm_interp::cast_matches(None, &reference, ty.stored_val()) {
                    return Err(type_err(
                        "valor GC incompatível com o tipo esperado (cast rejeitado)",
                    ));
                }
                InterpVal::Ref(reference)
            }
        }
        MetaVal::ExnRef => {
            if value.is_null() || value.is_undefined() {
                InterpVal::Ref(InterpRef::Null)
            } else {
                let exn = js_exception_to_interp(shared, ctx, value, instance_id, depth)?
                    .ok_or_else(|| type_err("exnref exige WebAssembly.Exception ou null"))?;
                InterpVal::Ref(InterpRef::Exn(exn))
            }
        }
    })
}

/// Id canônico da assinatura de uma função registrada (JIT ou
/// interpretador), p/ `call_ref`/`call_indirect` entre instâncias.
fn func_canon_sig(shared: &SharedRegistry, func_id: u64) -> Option<u64> {
    let reg = shared.borrow();
    if let Some((instance_id, index)) = reg.interp_func_refs.get(&func_id).copied() {
        let state = reg.interp_instances.get(&instance_id)?;
        let module = &state.instance.module;
        let type_index = module.func_types.get(index).copied()?;
        return module.type_canonical.get(type_index as usize).copied();
    }
    if let Some(jit_ref) = reg.jit_func_refs.get(&func_id).copied() {
        let state = reg.jit_instances.get(&jit_ref.instance_id)?;
        let info = &state.instance.module().info;
        let type_index = info.func_types.get(jit_ref.func_index).copied()?;
        return info.type_canonical.get(type_index as usize).copied();
    }
    None
}

/// Valor do interpretador -> JS.
fn interp_val_to_js(
    shared: &SharedRegistry,
    ctx: &mut Context,
    ty: MetaVal,
    value: &InterpVal,
    instance_id: u64,
    depth: usize,
) -> WasmResult<JsValue> {
    Ok(match (ty, value) {
        (MetaVal::I32, InterpVal::I32(v)) => JsValue::from(*v),
        (MetaVal::I64, InterpVal::I64(v)) => JsValue::from(JsBigInt::from(*v)),
        (MetaVal::F32, InterpVal::F32(v)) => JsValue::from(f64::from(*v)),
        (MetaVal::F64, InterpVal::F64(v)) => JsValue::from(*v),
        (MetaVal::V128, _) => {
            return Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)"))
        }
        (MetaVal::FuncRef, InterpVal::Ref(InterpRef::Null))
        | (MetaVal::ConcreteFunc { .. }, InterpVal::Ref(InterpRef::Null)) => JsValue::null(),
        (MetaVal::FuncRef, InterpVal::Ref(InterpRef::Func(index)))
        | (MetaVal::ConcreteFunc { .. }, InterpVal::Ref(InterpRef::Func(index))) => {
            let func_id = ensure_interp_func_id(shared, ctx, instance_id, *index as usize)?;
            let func = shared
                .borrow()
                .funcs
                .get(&func_id)
                .map(|entry| entry.func)
                .ok_or_else(|| type_err("funcref desconhecida"))?;
            funcref_marker(ctx, shared, func)
        }
        (MetaVal::FuncRef, InterpVal::Ref(InterpRef::Host(host)))
        | (MetaVal::ConcreteFunc { .. }, InterpVal::Ref(InterpRef::Host(host))) => {
            // Identidade: se o root é callable de função registrada,
            // devolve o marcador dela; senão o callable JS original.
            let func_id = shared
                .borrow()
                .func_callable_roots
                .iter()
                .find(|(_, root)| **root == host.root)
                .map(|(id, _)| *id);
            match func_id {
                Some(func_id) => {
                    let func = shared
                        .borrow()
                        .funcs
                        .get(&func_id)
                        .map(|entry| entry.func)
                        .ok_or_else(|| type_err("funcref desconhecida"))?;
                    funcref_marker(ctx, shared, func)
                }
                None => root_get(shared, ctx, host.root)?,
            }
        }
        (MetaVal::ExternRef, InterpVal::Ref(InterpRef::Null)) => JsValue::null(),
        (MetaVal::ExternRef, InterpVal::Ref(InterpRef::Extern(root))) => {
            root_get(shared, ctx, *root)?
        }
        (MetaVal::ExternRef, InterpVal::Ref(reference)) => {
            interp_ref_object_value(shared, ctx, reference)?
        }
        (MetaVal::Gc { .. }, InterpVal::Ref(InterpRef::Null)) => JsValue::null(),
        (MetaVal::Gc { .. }, InterpVal::Ref(reference)) => {
            if !wasm_interp::cast_matches(None, reference, ty.stored_val()) {
                return Err(type_err("valor GC incompatível na fronteira"));
            }
            interp_ref_object_value(shared, ctx, reference)?
        }
        (MetaVal::ExnRef, InterpVal::Ref(InterpRef::Null)) => JsValue::null(),
        (MetaVal::ExnRef, InterpVal::Ref(InterpRef::Exn(exn))) => {
            interp_exception_object_value(shared, ctx, exn, instance_id, depth)?
        }
        _ => return Err(type_err("tipo divergente na fronteira do interpretador")),
    })
}

/// Exceção do interpretador -> objeto JS (identidade preservada;
/// estrangeira devolve o valor original).
fn interp_exception_object_value(
    shared: &SharedRegistry,
    ctx: &mut Context,
    exn: &Rc<InterpExn>,
    instance_id: u64,
    depth: usize,
) -> WasmResult<JsValue> {
    if depth > 32 {
        return Err(type_err("exceção aninhada profunda demais"));
    }
    if let Some(token) = exn.foreign_token {
        let root = shared.borrow().foreign_errors.get(&token).copied();
        return match root {
            Some(root) => root_get(shared, ctx, root),
            None => Err(runtime_err("exceção estrangeira desconhecida")),
        };
    }
    let existing: Vec<u64> = shared
        .borrow()
        .interp_exn_objects
        .iter()
        .filter(|(_, registered)| Rc::ptr_eq(registered, exn))
        .map(|(root, _)| *root)
        .collect();
    if let Some(root) = existing.first() {
        return root_get(shared, ctx, *root);
    }
    let (tag_id, params) = {
        let reg = shared.borrow();
        let tag_id = reg.tag_ids_by_identity.get(&exn.tag_identity).copied();
        let params = tag_id
            .and_then(|id| reg.tags.get(&id))
            .map(|entry| entry.params.clone());
        (tag_id, params)
    };
    let params = params.unwrap_or_else(|| vec![MetaVal::I32; exn.payload.len()]);
    let tag_id = match tag_id {
        Some(id) => id,
        None => register_tag(shared, exn.tag_identity, params.clone()),
    };
    let tag_object = tag_object_value(shared, ctx, tag_id)?;
    let mut payload = Vec::with_capacity(params.len());
    for (index, ty) in params.iter().enumerate() {
        let value = exn.payload.get(index).cloned().unwrap_or(InterpVal::I32(0));
        payload.push(interp_val_to_js(
            shared,
            ctx,
            *ty,
            &value,
            instance_id,
            depth + 1,
        )?);
    }
    let global = ctx.global_object();
    let namespace = global
        .get(js_string!("WebAssembly"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let namespace = namespace
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("WebAssembly ausente"))?;
    let class = namespace
        .get(js_string!("Exception"), ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let class = class
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("WebAssembly.Exception ausente"))?;
    let payload_js = JsArray::from_iter(payload, ctx);
    let object = class
        .construct(&[tag_object, JsValue::from(payload_js)], None, ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let object = JsValue::from(object);
    let root = root_push(shared, ctx, object.clone())?;
    shared
        .borrow_mut()
        .interp_exn_objects
        .push((root, Rc::clone(exn)));
    Ok(object)
}

/// Objeto `WebAssembly.Exception` JS -> exceção do interpretador.
/// `None` = não é exceção WASM genuína (estrangeira/forjada).
fn js_exception_to_interp(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &JsValue,
    instance_id: u64,
    depth: usize,
) -> WasmResult<Option<Rc<InterpExn>>> {
    if depth > 32 {
        return Err(type_err("exceção aninhada profunda demais"));
    }
    let Some(object) = value.as_object().cloned() else {
        return Ok(None);
    };
    let candidates: Vec<(u64, Rc<InterpExn>)> = shared.borrow().interp_exn_objects.clone();
    for (root, exn) in candidates {
        if let Ok(registered) = root_get(shared, ctx, root) {
            if registered == *value {
                return Ok(Some(exn));
            }
        }
    }
    // Exceção criada pelo JIT: sem handle compartilhado.
    let jit_candidates: Vec<u64> = shared
        .borrow()
        .exn_objects
        .iter()
        .map(|(root, _)| *root)
        .collect();
    for root in jit_candidates {
        if let Ok(registered) = root_get(shared, ctx, root) {
            if registered == *value {
                return Err(type_err(
                    "exceção criada pelo JIT não entra no interpretador \
                     (sem handle compartilhado entre backends)",
                ));
            }
        }
    }
    let genuine_roots: Vec<u64> = shared.borrow().genuine_exceptions.clone();
    let mut genuine = false;
    for root in genuine_roots {
        if let Ok(registered) = root_get(shared, ctx, root) {
            if registered == *value {
                genuine = true;
                break;
            }
        }
    }
    if !genuine {
        return Ok(None);
    }
    let is_fn = object
        .get(js_string!("is"), ctx)
        .ok()
        .and_then(|v| v.as_object().cloned());
    let get_arg_fn = object
        .get(js_string!("getArg"), ctx)
        .ok()
        .and_then(|v| v.as_object().cloned());
    let (Some(is_fn), Some(get_arg_fn)) = (is_fn, get_arg_fn) else {
        return Ok(None);
    };
    let tag_ids: Vec<u64> = shared.borrow().tags.keys().copied().collect();
    for tag_id in tag_ids {
        let tag_object = tag_object_value(shared, ctx, tag_id)?;
        let matches = is_fn
            .call(value, std::slice::from_ref(&tag_object), ctx)
            .map(|v| v.as_boolean().unwrap_or(false))
            .unwrap_or(false);
        if !matches {
            continue;
        }
        let (identity, params) = {
            let reg = shared.borrow();
            let entry = reg
                .tags
                .get(&tag_id)
                .ok_or_else(|| type_err("tag desconhecida"))?;
            (entry.identity, entry.params.clone())
        };
        let mut payload = Vec::with_capacity(params.len());
        for (index, ty) in params.iter().enumerate() {
            let arg = get_arg_fn
                .call(
                    value,
                    &[tag_object.clone(), JsValue::from(index as i32)],
                    ctx,
                )
                .map_err(|e| WasmError::Js(e.to_string()))?;
            payload.push(js_to_interp_val(
                shared,
                ctx,
                *ty,
                &arg,
                instance_id,
                depth + 1,
            )?);
        }
        let exn = Rc::new(InterpExn {
            tag_identity: identity,
            payload,
            foreign_token: None,
        });
        let root = root_push(shared, ctx, value.clone())?;
        shared
            .borrow_mut()
            .interp_exn_objects
            .push((root, Rc::clone(&exn)));
        return Ok(Some(exn));
    }
    Ok(None)
}

fn ensure_interp_func_id(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance_id: u64,
    func_index: usize,
) -> WasmResult<u64> {
    if let Some((id, _)) = shared
        .borrow()
        .interp_func_refs
        .iter()
        .find(|(_, (owner, index))| *owner == instance_id && *index == func_index)
    {
        return Ok(*id);
    }
    let (params, results) = {
        let reg = shared.borrow();
        let state = reg
            .interp_instances
            .get(&instance_id)
            .ok_or_else(|| type_err("instância do interpretador desconhecida"))?;
        let module = &state.instance.module;
        let sig = module
            .func_sig(func_index)
            .ok_or_else(|| type_err("função do interpretador desconhecida"))?;
        (
            sig.0
                .iter()
                .map(|t| MetaVal::from_stored_val(*t))
                .collect::<Vec<_>>(),
            sig.1
                .iter()
                .map(|t| MetaVal::from_stored_val(*t))
                .collect::<Vec<_>>(),
        )
    };
    create_interp_func_placeholder(shared, ctx, instance_id, func_index, &params, &results)
}

fn create_interp_func_placeholder(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance_id: u64,
    func_index: usize,
    params: &[MetaVal],
    results: &[MetaVal],
) -> WasmResult<u64> {
    let store = shared.borrow().store.clone();
    let pending = shared.borrow().pending.clone();
    let sanitize = |types: &[MetaVal]| -> Vec<ValType> {
        types
            .iter()
            .map(|t| t.to_val_type().unwrap_or(ValType::ExternRef))
            .collect()
    };
    let func_ty = wasmi::FuncType::new(sanitize(params), sanitize(results));
    let root_slot: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let placeholder = {
        let pending = Arc::clone(&pending);
        let root_slot = Arc::clone(&root_slot);
        let results_wasmi: Arc<[ValType]> = Arc::from(sanitize(results));
        let mut store = store.borrow_mut();
        Func::new(
            &mut *store,
            func_ty,
            move |_caller: Caller<'_, StoreLimits>, args: &[Val], _results: &mut [Val]| {
                let root = root_slot
                    .lock()
                    .ok()
                    .and_then(|slot| *slot)
                    .unwrap_or(u64::MAX);
                let request = PendingImport {
                    root,
                    direct: true,
                    args: SmallVals::from_slice(args),
                    results: Arc::clone(&results_wasmi),
                };
                let mut slot = match pending.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *slot = Some(request);
                Err(wasmi::Error::new("tg-wasm-import"))
            },
        )
    };
    let func_id = {
        let mut reg = shared.borrow_mut();
        let id = reg.register_func(placeholder);
        if let Some(entry) = reg.funcs.get_mut(&id) {
            entry.params = Arc::from(params);
            entry.results = Arc::from(results);
        }
        reg.interp_func_refs.insert(id, (instance_id, func_index));
        id
    };
    let root = ensure_callable_root(shared, ctx, func_id)?;
    if let Ok(mut slot) = root_slot.lock() {
        *slot = Some(root);
    }
    Ok(func_id)
}

/// Converte valor wasmi (shadow) p/ referência do interpretador.
fn val_to_interp_ref(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &Val,
    instance_id: u64,
) -> WasmResult<InterpRef> {
    Ok(match value {
        Val::FuncRef(Nullable::Null) | Val::ExternRef(Nullable::Null) => InterpRef::Null,
        Val::FuncRef(Nullable::Val(func)) => {
            let key = format!("{func:?}");
            let func_id = shared
                .borrow()
                .func_ids
                .get(&key)
                .copied()
                .ok_or_else(|| type_err("funcref de shadow desconhecida"))?;
            if let Some((owner, index)) = shared.borrow().interp_func_refs.get(&func_id).copied() {
                if owner == instance_id {
                    return Ok(InterpRef::Func(index as u32));
                }
            }
            let (params, results) = {
                let reg = shared.borrow();
                let entry = reg
                    .funcs
                    .get(&func_id)
                    .ok_or_else(|| type_err("funcref desconhecida"))?;
                (entry.params.clone(), entry.results.clone())
            };
            let root = ensure_callable_root(shared, ctx, func_id)?;
            InterpRef::Host(Rc::new(InterpHostFunc {
                root,
                direct: true,
                params: params.iter().map(|t| t.stored_val()).collect(),
                results: results.iter().map(|t| t.stored_val()).collect(),
                canon_sig: func_canon_sig(shared, func_id),
            }))
        }
        Val::ExternRef(Nullable::Val(extern_ref)) => {
            let store = shared.borrow().store.clone();
            let root = {
                let store = store.borrow();
                extern_ref.data(&*store).downcast_ref::<u64>().copied()
            };
            match root {
                Some(root) => InterpRef::Extern(root),
                None => InterpRef::Null,
            }
        }
        _ => InterpRef::Null,
    })
}

fn interp_val_to_wasmi(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &InterpVal,
    instance_id: u64,
) -> WasmResult<Val> {
    Ok(match value {
        InterpVal::I32(v) => Val::I32(*v),
        InterpVal::I64(v) => Val::I64(*v),
        InterpVal::F32(v) => Val::F32((*v).into()),
        InterpVal::F64(v) => Val::F64((*v).into()),
        InterpVal::V128(v) => Val::V128((*v).into()),
        InterpVal::Ref(InterpRef::Null) => Val::ExternRef(Nullable::Null),
        InterpVal::Ref(InterpRef::Func(index)) => {
            let func_id = ensure_interp_func_id(shared, ctx, instance_id, *index as usize)?;
            let func = shared
                .borrow()
                .funcs
                .get(&func_id)
                .map(|entry| entry.func)
                .ok_or_else(|| type_err("funcref desconhecida"))?;
            Val::FuncRef(Nullable::Val(func))
        }
        InterpVal::Ref(InterpRef::Host(host)) => {
            Val::FuncRef(Nullable::Val(host_placeholder_func(shared, host)?))
        }
        InterpVal::Ref(InterpRef::Extern(root)) => {
            let store = shared.borrow().store.clone();
            let extern_ref = {
                let mut store = store.borrow_mut();
                ExternRef::new(&mut *store, *root)
            };
            Val::ExternRef(Nullable::Val(extern_ref))
        }
        InterpVal::Ref(_) => Val::ExternRef(Nullable::Null),
    })
}

/// Placeholder wasmi p/ funcref host em tabela/global shadow:
/// chamado de módulo wasmi, volta p/ o JS via PendingImport.
fn host_placeholder_func(shared: &SharedRegistry, host: &InterpHostFunc) -> WasmResult<Func> {
    if let Some(func) = shared
        .borrow()
        .host_placeholder_funcs
        .get(&host.root)
        .copied()
    {
        return Ok(func);
    }
    let sanitize = |types: &[StoredVal]| -> Vec<ValType> {
        types
            .iter()
            .map(|t| {
                MetaVal::from_stored_val(*t)
                    .to_val_type()
                    .unwrap_or(ValType::ExternRef)
            })
            .collect()
    };
    let func_ty = wasmi::FuncType::new(sanitize(&host.params), sanitize(&host.results));
    let store = shared.borrow().store.clone();
    let pending = shared.borrow().pending.clone();
    let root = host.root;
    let direct = host.direct;
    let results_wasmi: Arc<[ValType]> = Arc::from(sanitize(&host.results));
    let func = {
        let mut store = store.borrow_mut();
        Func::new(
            &mut *store,
            func_ty,
            move |_caller: Caller<'_, StoreLimits>, args: &[Val], _results: &mut [Val]| {
                let request = PendingImport {
                    root,
                    direct,
                    args: SmallVals::from_slice(args),
                    results: Arc::clone(&results_wasmi),
                };
                let mut slot = match pending.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *slot = Some(request);
                Err(wasmi::Error::new("tg-wasm-import"))
            },
        )
    };
    shared
        .borrow_mut()
        .host_placeholder_funcs
        .insert(host.root, func);
    Ok(func)
}

type ShadowLists = (Vec<(u64, usize)>, Vec<(u64, usize)>, Vec<(u64, usize)>);

/// Interpretador -> shadows wasmi (memória/tabela/global).
fn sync_interp_to_shadow(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance: &mut InterpInstance,
    instance_id: u64,
    shadows: &ShadowLists,
) {
    let store = shared.borrow().store.clone();
    for (memory_id, index) in &shadows.0 {
        let Some(memory) = shared
            .borrow()
            .memories
            .get(memory_id)
            .and_then(|entry| entry.memory)
        else {
            continue;
        };
        let Some(state) = instance.memories.get_mut(*index) else {
            continue;
        };
        let interp_len = state.len_bytes();
        let shadow_len = {
            let store = store.borrow();
            memory.data_size(&*store)
        };
        if interp_len > shadow_len {
            let delta = ((interp_len - shadow_len) as u64) / WASM_PAGE_BYTES;
            let mut store = store.borrow_mut();
            if memory.grow(&mut *store, delta).is_err() {
                continue;
            }
        }
        if let InterpMemory::Local(data) = state {
            let mut store = store.borrow_mut();
            let _ = diff_copy_bulk(memory.data_mut(&mut *store), data);
        }
        // Shadow também é do JIT: marca p/ ele sincronizar.
        if let Some((owner, _)) = shared.borrow().jit_memory_refs.get(memory_id).copied() {
            if let Some(state_ptr) = jit_state_ptr(shared, owner) {
                // SAFETY: estado vivo no registro.
                unsafe { (*state_ptr).shadow_mem_dirty = true };
            }
        }
    }
    for (table_id, index) in &shadows.1 {
        let Some(table) = shared.borrow().tables.get(table_id).copied() else {
            continue;
        };
        let Some(state) = instance.tables.get(*index) else {
            continue;
        };
        let elems = state.elems.clone();
        let shadow_len = {
            let store = store.borrow();
            table.size(&*store)
        };
        if (elems.len() as u64) > shadow_len {
            let mut store = store.borrow_mut();
            let _ = table.grow(
                &mut *store,
                elems.len() as u64 - shadow_len,
                Ref::Extern(Nullable::Null),
            );
        }
        for (at, reference) in elems.iter().enumerate() {
            let value =
                interp_val_to_wasmi(shared, ctx, &InterpVal::Ref(reference.clone()), instance_id);
            if let Ok(value) = value {
                if let Ok(reference) = val_to_ref(value) {
                    let mut store = store.borrow_mut();
                    let _ = table.set(&mut *store, at as u64, reference);
                }
            }
        }
    }
    for (global_id, index) in &shadows.2 {
        let Some(global) = shared.borrow().globals.get(global_id).copied() else {
            continue;
        };
        let Some(value) = instance.globals.get(*index).cloned() else {
            continue;
        };
        if let Ok(wasmi_value) = interp_val_to_wasmi(shared, ctx, &value, instance_id) {
            let mut store = store.borrow_mut();
            let _ = global.set(&mut *store, wasmi_value);
        }
        if let Some((owner, _)) = shared.borrow().jit_global_refs.get(global_id).copied() {
            if let Some(state_ptr) = jit_state_ptr(shared, owner) {
                // SAFETY: estado vivo no registro.
                unsafe { (*state_ptr).shadow_glob_dirty = true };
            }
        }
    }
}

/// Shadows wasmi -> interpretador.
fn sync_shadow_to_interp(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance: &mut InterpInstance,
    instance_id: u64,
    shadows: &ShadowLists,
) {
    // Shadow pode ter escrita do JIT ainda não sincronizada.
    sync_all_jit_to_shadow(shared);
    let store = shared.borrow().store.clone();
    for (memory_id, index) in &shadows.0 {
        let Some(memory) = shared
            .borrow()
            .memories
            .get(memory_id)
            .and_then(|entry| entry.memory)
        else {
            continue;
        };
        let Some(state) = instance.memories.get_mut(*index) else {
            continue;
        };
        if let InterpMemory::Local(data) = state {
            let shadow_len = {
                let store = store.borrow();
                memory.data_size(&*store)
            };
            if shadow_len > data.len() {
                data.resize(shadow_len, 0);
            }
            let store = store.borrow();
            let shadow = memory.data(&*store);
            let len = shadow.len().min(data.len());
            let _ = diff_copy_bulk(&mut data[..len], &shadow[..len]);
        }
    }
    for (table_id, index) in &shadows.1 {
        let Some(table) = shared.borrow().tables.get(table_id).copied() else {
            continue;
        };
        let shadow_len = {
            let store = store.borrow();
            table.size(&*store)
        };
        let Some(state) = instance.tables.get_mut(*index) else {
            continue;
        };
        if (shadow_len as usize) > state.elems.len() {
            state.elems.resize(shadow_len as usize, InterpRef::Null);
        }
        let mut values = Vec::with_capacity(shadow_len as usize);
        for at in 0..shadow_len {
            let reference = {
                let store = store.borrow();
                table.get(&*store, at)
            };
            values.push(match reference {
                Some(reference) => {
                    val_to_interp_ref(shared, ctx, &ref_to_val(reference), instance_id)
                        .unwrap_or(InterpRef::Null)
                }
                None => InterpRef::Null,
            });
        }
        if let Some(state) = instance.tables.get_mut(*index) {
            for (at, value) in values.into_iter().enumerate() {
                if let Some(slot) = state.elems.get_mut(at) {
                    *slot = value;
                }
            }
        }
    }
    for (global_id, index) in &shadows.2 {
        let Some(global) = shared.borrow().globals.get(global_id).copied() else {
            continue;
        };
        let value = {
            let store = store.borrow();
            global.get(&*store)
        };
        let converted = match value {
            Val::I32(v) => InterpVal::I32(v),
            Val::I64(v) => InterpVal::I64(v),
            Val::F32(v) => InterpVal::F32(v.to_float()),
            Val::F64(v) => InterpVal::F64(v.to_float()),
            Val::V128(v) => InterpVal::V128(v.as_u128()),
            ref_value => match val_to_interp_ref(shared, ctx, &ref_value, instance_id) {
                Ok(reference) => InterpVal::Ref(reference),
                Err(_) => continue,
            },
        };
        if let Some(slot) = instance.globals.get_mut(*index) {
            *slot = converted;
        }
    }
}

/// Host JS do interpretador: imports e funcrefs host chamam o
/// callable JS; erro JS vira exceção estrangeira (catch_all
/// captura, relança com identidade).
struct InterpHost {
    shared: SharedRegistry,
    ctx: *mut Context,
    instance_id: u64,
    shadows: ShadowLists,
}

impl wasm_interp::Host for InterpHost {
    fn call_host(
        &mut self,
        func: &InterpHostFunc,
        args: &[InterpVal],
    ) -> wasm_interp::IResult<Vec<InterpVal>> {
        // SAFETY: ctx vivo durante a chamada de topo (thread do
        // contexto); nenhum borrow do registro atravessa o JS.
        let ctx = unsafe { &mut *self.ctx };
        let shared = &self.shared;
        let result = (|| -> OpResult<Vec<InterpVal>> {
            let mut js_args = Vec::with_capacity(args.len());
            for (index, arg) in args.iter().enumerate() {
                let ty = func
                    .params
                    .get(index)
                    .map(|t| MetaVal::from_stored_val(*t))
                    .unwrap_or(MetaVal::I32);
                js_args.push(interp_val_to_js(shared, ctx, ty, arg, self.instance_id, 0)?);
            }
            let callable = root_get(shared, ctx, func.root)?;
            let callable_obj = callable
                .as_object()
                .cloned()
                .ok_or_else(|| type_err("import JS não é função"))?;
            let returned = if func.direct {
                callable_obj
                    .call(&JsValue::undefined(), &js_args, ctx)
                    .map_err(|error| OpError {
                        error: WasmError::Js(error.to_string()),
                        value: error.as_opaque().cloned(),
                    })?
            } else {
                let args_array = JsArray::from_iter(js_args, ctx);
                callable_obj
                    .call(&JsValue::undefined(), &[JsValue::from(args_array)], ctx)
                    .map_err(|error| OpError {
                        error: WasmError::Js(error.to_string()),
                        value: error.as_opaque().cloned(),
                    })?
            };
            let mut values = Vec::with_capacity(func.results.len());
            match func.results.len() {
                0 => {}
                1 if func.direct => {
                    values.push(js_to_interp_val(
                        shared,
                        ctx,
                        MetaVal::from_stored_val(func.results[0]),
                        &returned,
                        self.instance_id,
                        0,
                    )?);
                }
                _ => {
                    let returned_obj = returned.as_object().cloned().ok_or_else(|| {
                        type_err("import com múltiplos resultados deve devolver array")
                    })?;
                    let returned_array = JsArray::from_object(returned_obj)
                        .map_err(|_| type_err("import deve devolver array"))?;
                    for (index, ty) in func.results.iter().enumerate() {
                        let value = returned_array
                            .get(index, ctx)
                            .map_err(|e| WasmError::Js(e.to_string()))?;
                        values.push(js_to_interp_val(
                            shared,
                            ctx,
                            MetaVal::from_stored_val(*ty),
                            &value,
                            self.instance_id,
                            0,
                        )?);
                    }
                }
            }
            Ok(values)
        })();
        match result {
            Ok(values) => Ok(values),
            Err(error) => {
                let value = op_error_js_value(ctx, &error);
                // Exception genuína lançada pelo JS: preserva
                // tag/payload (catch por tag funciona).
                if let Ok(Some(exn)) =
                    js_exception_to_interp(shared, ctx, &value, self.instance_id, 0)
                {
                    return Err(InterpFlow::Throw(exn));
                }
                match register_foreign_error(shared, ctx, value) {
                    Ok(token) => Err(InterpFlow::Throw(Rc::new(InterpExn {
                        tag_identity: 0,
                        payload: Vec::new(),
                        foreign_token: Some(token),
                    }))),
                    Err(_) => Err(InterpFlow::Trap(error.error.message().to_string())),
                }
            }
        }
    }

    fn before_js(&mut self, instance: &mut InterpInstance) {
        // SAFETY: idem call_host.
        let ctx = unsafe { &mut *self.ctx };
        sync_interp_to_shadow(&self.shared, ctx, instance, self.instance_id, &self.shadows);
        sync_all_memories_to_js(&self.shared, ctx);
    }

    fn after_js(&mut self, instance: &mut InterpInstance) {
        // SAFETY: idem call_host.
        let ctx = unsafe { &mut *self.ctx };
        sync_all_memories_from_js(&self.shared, ctx);
        sync_shadow_to_interp(&self.shared, ctx, instance, self.instance_id, &self.shadows);
    }
}

/// Fluxo do interpretador -> erro de operação JS.
fn interp_flow_to_op_error(
    shared: &SharedRegistry,
    ctx: &mut Context,
    flow: InterpFlow,
    instance_id: u64,
) -> OpError {
    match flow {
        InterpFlow::Trap(message) => OpError::from(runtime_err(message)),
        InterpFlow::Throw(exn) => {
            match interp_exception_object_value(shared, ctx, &exn, instance_id, 0) {
                Ok(value) => OpError {
                    error: runtime_err("exceção WASM não capturada"),
                    value: Some(value),
                },
                Err(error) => error.into(),
            }
        }
    }
}

fn call_interp_func(
    shared: &SharedRegistry,
    ctx: &mut Context,
    instance_id: u64,
    func_index: usize,
    params: &[MetaVal],
    results: &[MetaVal],
    args_js: &[JsValue],
) -> OpResult<SmallJs> {
    let limits = shared.borrow().limits.clone();
    let mut args = Vec::with_capacity(params.len());
    for (index, ty) in params.iter().enumerate() {
        let value = args_js
            .get(index)
            .cloned()
            .unwrap_or_else(JsValue::undefined);
        args.push(js_to_interp_val(shared, ctx, *ty, &value, instance_id, 0)?);
    }
    let state_ptr = interp_state_ptr(shared, instance_id)
        .ok_or_else(|| type_err("instância do interpretador desconhecida"))?;
    sync_all_memories_from_js(shared, ctx);
    // SAFETY: estado vivo no registro (thread do contexto);
    // reentrância WASM->JS->WASM reusa o mesmo estado como o JIT.
    let shadows = unsafe {
        (
            (*state_ptr).memory_shadows.clone(),
            (*state_ptr).table_shadows.clone(),
            (*state_ptr).global_shadows.clone(),
        )
    };
    sync_shadow_to_interp(
        shared,
        ctx,
        unsafe { &mut (*state_ptr).instance },
        instance_id,
        &shadows,
    );
    shared.borrow_mut().invalidate_buffers();
    let mut host = InterpHost {
        shared: Rc::clone(shared),
        ctx: ctx as *mut Context,
        instance_id,
        shadows: shadows.clone(),
    };
    let interp_limits = interp_limits(&limits, shared);
    let outcome = wasm_interp::call(
        unsafe { &mut (*state_ptr).instance },
        &mut host,
        &interp_limits,
        func_index,
        &args,
    );
    sync_interp_to_shadow(
        shared,
        ctx,
        unsafe { &mut (*state_ptr).instance },
        instance_id,
        &shadows,
    );
    sync_all_memories_to_js(shared, ctx);
    let values = outcome.map_err(|flow| interp_flow_to_op_error(shared, ctx, flow, instance_id))?;
    let mut js_values = SmallJs::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let ty = results.get(index).copied().unwrap_or(MetaVal::I32);
        js_values.push(interp_val_to_js(shared, ctx, ty, value, instance_id, 0)?);
    }
    Ok(js_values)
}

/// Instancia via interpretador. `None` = módulo sem interpretador
/// compilável (quem chama devolve o LinkError declarado).
#[allow(clippy::too_many_arguments)]
fn try_instantiate_interp(
    shared: &SharedRegistry,
    ctx: &mut Context,
    module_id: u64,
    expected: &[(String, String, MetaExtern)],
    provided: &[serde_json::Value],
    limits: &WasmLimits,
    raw_values: &JsValue,
) -> Option<OpResult<OpResponse>> {
    let (interp, interp_bytes) = {
        let reg = shared.borrow();
        let entry = reg.modules.get(&module_id)?;
        (entry.interp.clone(), entry.interp_bytes.clone())
    };
    let interp = match interp {
        Some(interp) => interp,
        None => {
            let bytes = interp_bytes?;
            match wasm_interp::compile(&bytes) {
                Ok(interp) => {
                    if let Some(entry) = shared.borrow_mut().modules.get_mut(&module_id) {
                        entry.interp = Some(Arc::clone(&interp));
                    }
                    interp
                }
                Err(_) => return None,
            }
        }
    };
    // Export GC/exnref de tabela/global: sem handle entre
    // backends — LinkError declarado antes de instanciar.
    for (name, kind, index) in &interp.exports {
        let unsupported = match kind {
            wasm_interp::ExportKind::Table => {
                interp.tables.get(*index as usize).is_some_and(|info| {
                    !matches!(
                        MetaVal::from_stored_val(info.elem),
                        MetaVal::FuncRef | MetaVal::ExternRef
                    )
                })
            }
            wasm_interp::ExportKind::Global => {
                interp.globals.get(*index as usize).is_some_and(|info| {
                    matches!(
                        MetaVal::from_stored_val(info.ty),
                        MetaVal::Gc { .. } | MetaVal::ExnRef | MetaVal::ConcreteFunc { .. }
                    )
                })
            }
            _ => false,
        };
        if unsupported {
            return Some(Err(WasmError::Link(format!(
                "export {name}: tabela/global GC/exnref não tem handle \
                 compartilhado no interpretador (só-JIT declarado)"
            ))
            .into()));
        }
    }
    let instance_id = shared.borrow_mut().alloc_id();
    let mut funcs: Vec<Rc<InterpHostFunc>> = Vec::new();
    let mut memories: Vec<InterpMemory> = Vec::new();
    let mut tables: Vec<InterpTable> = Vec::new();
    let mut globals: Vec<InterpVal> = Vec::new();
    let mut tags: Vec<u64> = Vec::new();
    let mut memory_shadows: Vec<(u64, usize)> = Vec::new();
    let mut table_shadows: Vec<(u64, usize)> = Vec::new();
    let mut global_shadows: Vec<(u64, usize)> = Vec::new();
    let mut func_provided: Vec<Option<usize>> = Vec::new();
    let (mut func_index, mut memory_index, mut table_index, mut global_index) =
        (0usize, 0usize, 0usize, 0usize);
    for (index, (module_name, field_name, expected_ty)) in expected.iter().enumerate() {
        let descriptor = provided.get(index)?;
        match expected_ty {
            MetaExtern::Func { params, results } => {
                if descriptor.get("host").and_then(|v| v.as_bool()) == Some(true) {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: pthread suprido pelo \
                         host é só-JIT declarado (JS fornecido roda no interpretador)"
                    ))
                    .into()));
                }
                let root = descriptor.get("root").and_then(|v| v.as_u64())?;
                let direct = descriptor
                    .get("direct")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                func_provided.push(Some(index));
                let canon_sig = interp
                    .func_types
                    .get(func_index)
                    .and_then(|ty| interp.type_canonical.get(*ty as usize).copied());
                funcs.push(Rc::new(InterpHostFunc {
                    root,
                    direct,
                    params: params.iter().map(|t| t.stored_val()).collect(),
                    results: results.iter().map(|t| t.stored_val()).collect(),
                    canon_sig,
                }));
                func_index += 1;
            }
            MetaExtern::Tag { params } => {
                let Some(tag_id) = descriptor.get("tag").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tag importada ausente"
                    ))
                    .into()));
                };
                let entry = {
                    let reg = shared.borrow();
                    reg.tags
                        .get(&tag_id)
                        .map(|entry| (entry.identity, entry.params.clone()))
                };
                let Some((identity, tag_params)) = entry else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tag desconhecida"
                    ))
                    .into()));
                };
                if &tag_params != params {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: payload da tag \
                         importada incompatível com o tipo declarado"
                    ))
                    .into()));
                }
                tags.push(identity);
            }
            MetaExtern::Memory {
                minimum,
                maximum,
                memory64,
                shared: declared_shared,
            } => {
                let Some(memory_id) = descriptor.get("ref").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: memória importada ausente"
                    ))
                    .into()));
                };
                let handle = shared.borrow().shared_handle(memory_id);
                if *declared_shared {
                    let Some(handle) = handle else {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória declarada \
                             shared exige WebAssembly.Memory shared"
                        ))
                        .into()));
                    };
                    if handle.memory64() != *memory64
                        || handle.pages() < *minimum
                        || maximum.is_some_and(|max| handle.maximum_pages() > max)
                    {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória shared \
                             incompatível (minimum/maximum/memory64)"
                        ))
                        .into()));
                    }
                    memories.push(InterpMemory::Shared(handle));
                } else if handle.is_some() {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: memória shared não \
                         casa com declaração não-shared"
                    ))
                    .into()));
                } else {
                    // Shadow wasmi: cópia inicial + sync nas fronteiras.
                    if let Some((owner, _)) =
                        shared.borrow().jit_memory_refs.get(&memory_id).copied()
                    {
                        if let Some(state_ptr) = jit_state_ptr(shared, owner) {
                            sync_jit_mem_to_shadow(shared, state_ptr);
                        }
                    }
                    sync_memory_from_js(shared, ctx, memory_id);
                    let (memory, store) = {
                        let reg = shared.borrow();
                        let memory = reg
                            .memories
                            .get(&memory_id)
                            .and_then(|entry| entry.memory)?;
                        (memory, reg.store.clone())
                    };
                    let (pages, is64, data) = {
                        let store = store.borrow();
                        (
                            memory.size(&*store),
                            memory.ty(&*store).is_64(),
                            memory.data(&*store).to_vec(),
                        )
                    };
                    if is64 != *memory64
                        || pages < *minimum
                        || maximum.is_some_and(|max| {
                            let store = store.borrow();
                            memory.ty(&*store).maximum().is_none_or(|m| m > max)
                        })
                    {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: memória \
                             incompatível (minimum/maximum/memory64)"
                        ))
                        .into()));
                    }
                    memories.push(InterpMemory::Local(data));
                    memory_shadows.push((memory_id, memory_index));
                    shared
                        .borrow_mut()
                        .interp_memory_refs
                        .insert(memory_id, (instance_id, memory_index));
                }
                memory_index += 1;
            }
            MetaExtern::Table {
                element,
                minimum,
                maximum,
                ..
            } => {
                if !matches!(element, MetaVal::FuncRef | MetaVal::ExternRef) {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tabela GC/exnref não \
                         tem handle compartilhado no interpretador (só-JIT declarado)"
                    ))
                    .into()));
                }
                let Some(table_id) = descriptor.get("ref").and_then(|v| v.as_u64()) else {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tabela importada ausente"
                    ))
                    .into()));
                };
                let (table, store) = {
                    let reg = shared.borrow();
                    let table = reg.tables.get(&table_id).copied()?;
                    (table, reg.store.clone())
                };
                let (len, provided_max, provided_element) = {
                    let store = store.borrow();
                    let ty = table.ty(&*store);
                    (table.size(&*store), ty.maximum(), ty.element())
                };
                let element_ok = matches!(
                    (element, provided_element),
                    (MetaVal::FuncRef, RefType::Func) | (MetaVal::ExternRef, RefType::Extern)
                );
                if !element_ok
                    || len < *minimum
                    || maximum.is_some_and(|max| provided_max.is_none_or(|pm| pm > max))
                {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: tabela incompatível \
                         (elemento/minimum/maximum)"
                    ))
                    .into()));
                }
                let mut elems = Vec::with_capacity(len as usize);
                for at in 0..len {
                    let reference = {
                        let store = store.borrow();
                        table.get(&*store, at)
                    };
                    elems.push(match reference {
                        Some(reference) => {
                            val_to_interp_ref(shared, ctx, &ref_to_val(reference), instance_id)
                                .unwrap_or(InterpRef::Null)
                        }
                        None => InterpRef::Null,
                    });
                }
                tables.push(InterpTable {
                    elems,
                    maximum: provided_max,
                });
                table_shadows.push((table_id, table_index));
                shared
                    .borrow_mut()
                    .interp_table_refs
                    .insert(table_id, (instance_id, table_index));
                table_index += 1;
            }
            MetaExtern::Global { value, mutable } => {
                if matches!(
                    value,
                    MetaVal::Gc { .. } | MetaVal::ExnRef | MetaVal::ConcreteFunc { .. }
                ) {
                    return Some(Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: global GC/exnref não \
                         tem handle compartilhado no interpretador (só-JIT declarado)"
                    ))
                    .into()));
                }
                if let Some(global_id) = descriptor.get("ref").and_then(|v| v.as_u64()) {
                    let (global, store) = {
                        let reg = shared.borrow();
                        let global = reg.globals.get(&global_id).copied()?;
                        (global, reg.store.clone())
                    };
                    let (provided_ty, provided_mutable, provided_value) = {
                        let store = store.borrow();
                        let ty = global.ty(&*store);
                        (
                            MetaVal::from_val_type(ty.content()),
                            matches!(ty.mutability(), Mutability::Var),
                            global.get(&*store),
                        )
                    };
                    if provided_ty != *value || (*mutable && !provided_mutable) {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: global incompatível"
                        ))
                        .into()));
                    }
                    let converted = match provided_value {
                        Val::I32(v) => InterpVal::I32(v),
                        Val::I64(v) => InterpVal::I64(v),
                        Val::F32(v) => InterpVal::F32(v.to_float()),
                        Val::F64(v) => InterpVal::F64(v.to_float()),
                        Val::V128(v) => InterpVal::V128(v.as_u128()),
                        ref_value => InterpVal::Ref(
                            val_to_interp_ref(shared, ctx, &ref_value, instance_id)
                                .unwrap_or(InterpRef::Null),
                        ),
                    };
                    globals.push(converted);
                    global_shadows.push((global_id, global_index));
                    shared
                        .borrow_mut()
                        .interp_global_refs
                        .insert(global_id, (instance_id, global_index));
                } else {
                    if *mutable {
                        return Some(Err(WasmError::Link(format!(
                            "import {module_name}.{field_name}: valor cru não casa \
                             com global mutável"
                        ))
                        .into()));
                    }
                    let raw_array = raw_values
                        .as_object()
                        .cloned()
                        .and_then(|obj| JsArray::from_object(obj).ok());
                    let raw = match &raw_array {
                        Some(array) => array.at(index as i64, ctx).unwrap_or(JsValue::undefined()),
                        None => JsValue::undefined(),
                    };
                    let initial = match js_to_interp_val(shared, ctx, *value, &raw, instance_id, 0)
                    {
                        Ok(initial) => initial,
                        Err(error) => return Some(Err(error.into())),
                    };
                    globals.push(initial);
                }
                global_index += 1;
            }
        }
    }
    let defined_tags = interp.tags.iter().filter(|t| !t.imported).count();
    let imports = wasm_interp::Imports {
        funcs,
        memories,
        tables,
        globals,
        tags,
        defined_tag_identities: (0..defined_tags)
            .map(|_| wasm_jit::fresh_tag_identity())
            .collect(),
    };
    let shadows: ShadowLists = (
        memory_shadows.clone(),
        table_shadows.clone(),
        global_shadows.clone(),
    );
    let mut host = InterpHost {
        shared: Rc::clone(shared),
        ctx: ctx as *mut Context,
        instance_id,
        shadows: shadows.clone(),
    };
    sync_all_memories_from_js(shared, ctx);
    shared.borrow_mut().invalidate_buffers();
    let interp_limits = interp_limits(limits, shared);
    let instance = match InterpInstance::instantiate(
        Arc::clone(&interp),
        imports,
        &interp_limits,
        &mut host,
    ) {
        Ok(instance) => instance,
        Err(flow) => {
            return Some(Err(interp_flow_to_op_error(shared, ctx, flow, instance_id)));
        }
    };
    // Registra tags (identidade -> payload) p/ Exception.
    for (tag_index, tag) in interp.tags.iter().enumerate() {
        if let Some(identity) = instance.tags.get(tag_index).copied() {
            let params = interp
                .func_sigs
                .get(tag.type_index as usize)
                .and_then(|sig| sig.as_ref())
                .map(|sig| {
                    sig.0
                        .iter()
                        .map(|t| MetaVal::from_stored_val(*t))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            register_tag(shared, identity, params);
        }
    }
    let export_list: Vec<(String, MetaExtern)> = {
        let reg = shared.borrow();
        reg.modules.get(&module_id)?.meta.exports.clone()
    };
    let mut state = Box::new(InterpInstanceState {
        instance,
        memory_shadows,
        table_shadows,
        global_shadows,
    });
    let store = shared.borrow().store.clone();
    let mut exports_json = Vec::with_capacity(export_list.len());
    for (name, ty) in export_list {
        let mut entry = ty.json();
        let export = interp
            .exports
            .iter()
            .find(|(export_name, _, _)| export_name == &name)
            .map(|(_, kind, index)| (*kind, *index as usize));
        let Some((kind, index)) = export else {
            continue;
        };
        let mut export_token: Option<String> = None;
        let id = match (kind, &ty) {
            (wasm_interp::ExportKind::Func, MetaExtern::Func { params, results }) => {
                let func_id = match create_interp_func_placeholder(
                    shared,
                    ctx,
                    instance_id,
                    index,
                    params,
                    results,
                ) {
                    Ok(id) => id,
                    Err(_) => continue,
                };
                if let Some(Some(provided_index)) = func_provided.get(index) {
                    if let Some(user_root) = provided[*provided_index]
                        .get("userRoot")
                        .and_then(|v| v.as_u64())
                    {
                        shared
                            .borrow_mut()
                            .host_user_roots
                            .insert(func_id, user_root);
                    }
                }
                func_id
            }
            (
                wasm_interp::ExportKind::Memory,
                MetaExtern::Memory {
                    minimum,
                    maximum,
                    memory64,
                    shared: declared_shared,
                },
            ) => {
                if *declared_shared {
                    let Some(InterpMemory::Shared(handle)) = state.instance.memories.get(index)
                    else {
                        continue;
                    };
                    let (memory_id, token) = shared
                        .borrow_mut()
                        .register_shared_memory(Arc::clone(handle));
                    export_token = Some(token);
                    memory_id
                } else if let Some((memory_id, _)) =
                    state.memory_shadows.iter().find(|(_, i)| *i == index)
                {
                    // Re-export de importada: mesmo objeto.
                    *memory_id
                } else {
                    let memory_ty = if *memory64 {
                        MemoryType::new64(*minimum, *maximum)
                    } else {
                        MemoryType::new(
                            u32::try_from(*minimum).unwrap_or(u32::MAX),
                            maximum.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
                        )
                    };
                    let memory = {
                        let mut store = store.borrow_mut();
                        match Memory::new(&mut *store, memory_ty) {
                            Ok(memory) => memory,
                            Err(_) => continue,
                        }
                    };
                    let memory_id = shared.borrow_mut().register_memory(memory);
                    shared
                        .borrow_mut()
                        .interp_memory_refs
                        .insert(memory_id, (instance_id, index));
                    state.memory_shadows.push((memory_id, index));
                    memory_id
                }
            }
            (
                wasm_interp::ExportKind::Table,
                MetaExtern::Table {
                    element,
                    minimum,
                    maximum,
                    table64,
                },
            ) => {
                if let Some((table_id, _)) = state.table_shadows.iter().find(|(_, i)| *i == index) {
                    *table_id
                } else {
                    let element_ty = match element {
                        MetaVal::FuncRef => RefType::Func,
                        _ => RefType::Extern,
                    };
                    let table_ty = if *table64 {
                        TableType::new64(element_ty, *minimum, *maximum)
                    } else {
                        TableType::new(
                            element_ty,
                            u32::try_from(*minimum).unwrap_or(u32::MAX),
                            maximum.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
                        )
                    };
                    let init = match element_ty {
                        RefType::Func => Ref::Func(Nullable::Null),
                        RefType::Extern => Ref::Extern(Nullable::Null),
                    };
                    let table = {
                        let mut store = store.borrow_mut();
                        match Table::new(&mut *store, table_ty, init) {
                            Ok(table) => table,
                            Err(_) => continue,
                        }
                    };
                    let table_id = shared.borrow_mut().register_table(table);
                    shared
                        .borrow_mut()
                        .interp_table_refs
                        .insert(table_id, (instance_id, index));
                    state.table_shadows.push((table_id, index));
                    table_id
                }
            }
            (wasm_interp::ExportKind::Global, MetaExtern::Global { value, mutable }) => {
                if let Some((global_id, _)) = state.global_shadows.iter().find(|(_, i)| *i == index)
                {
                    *global_id
                } else {
                    let Some(val_ty) = value.to_val_type() else {
                        continue;
                    };
                    let initial = state
                        .instance
                        .globals
                        .get(index)
                        .and_then(|v| interp_val_to_wasmi(shared, ctx, v, instance_id).ok())
                        .unwrap_or_else(|| Val::default_for_ty(val_ty));
                    let global = {
                        let mut store = store.borrow_mut();
                        Global::new(
                            &mut *store,
                            initial,
                            if *mutable {
                                Mutability::Var
                            } else {
                                Mutability::Const
                            },
                        )
                    };
                    let global_id = shared.borrow_mut().register_global(global);
                    shared
                        .borrow_mut()
                        .interp_global_refs
                        .insert(global_id, (instance_id, index));
                    state.global_shadows.push((global_id, index));
                    global_id
                }
            }
            (wasm_interp::ExportKind::Tag, MetaExtern::Tag { params }) => {
                let Some(identity) = state.instance.tags.get(index).copied() else {
                    continue;
                };
                register_tag(shared, identity, params.clone())
            }
            _ => continue,
        };
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("name".to_string(), serde_json::json!(name));
            obj.insert("id".to_string(), serde_json::json!(id));
            if let Some(user_root) = shared.borrow().host_user_roots.get(&id).copied() {
                obj.insert("userRoot".to_string(), serde_json::json!(user_root));
            }
            if let Some(token) = &export_token {
                obj.insert("token".to_string(), serde_json::json!(token));
            }
        }
        exports_json.push(entry);
    }
    let shadows: ShadowLists = (
        state.memory_shadows.clone(),
        state.table_shadows.clone(),
        state.global_shadows.clone(),
    );
    sync_interp_to_shadow(shared, ctx, &mut state.instance, instance_id, &shadows);
    shared
        .borrow_mut()
        .interp_instances
        .insert(instance_id, state);
    sync_all_memories_to_js(shared, ctx);
    Some(Ok((
        serde_json::json!({ "instance": instance_id, "exports": exports_json }),
        None,
        None,
    )))
}

/// Memória do interpretador -> shadow (leitura JS de buffer).
fn sync_interp_memory_to_shadow(shared: &SharedRegistry, ctx: &mut Context, memory_id: u64) {
    let Some((instance_id, _)) = shared.borrow().interp_memory_refs.get(&memory_id).copied() else {
        return;
    };
    let Some(state_ptr) = interp_state_ptr(shared, instance_id) else {
        return;
    };
    // SAFETY: estado vivo no registro.
    let shadows = unsafe { ((*state_ptr).memory_shadows.clone(), Vec::new(), Vec::new()) };
    sync_interp_to_shadow(
        shared,
        ctx,
        unsafe { &mut (*state_ptr).instance },
        instance_id,
        &shadows,
    );
}

/// Todas as instâncias do interpretador -> shadows (antes de
/// executar wasmi que pode ler memória/tabela/global exportados).
fn sync_all_interp_to_shadow(shared: &SharedRegistry, ctx: &mut Context) {
    let ids: Vec<u64> = shared.borrow().interp_instances.keys().copied().collect();
    for instance_id in ids {
        let Some(state_ptr) = interp_state_ptr(shared, instance_id) else {
            continue;
        };
        // SAFETY: estado vivo no registro.
        let shadows = unsafe {
            (
                (*state_ptr).memory_shadows.clone(),
                (*state_ptr).table_shadows.clone(),
                (*state_ptr).global_shadows.clone(),
            )
        };
        sync_interp_to_shadow(
            shared,
            ctx,
            unsafe { &mut (*state_ptr).instance },
            instance_id,
            &shadows,
        );
    }
}

fn op_instantiate(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    raw_values: &JsValue,
) -> OpResult<OpResponse> {
    let module_id = req_u64(req, "module")?;
    {
        let reg = shared.borrow();
        if reg.instances.len() + reg.jit_instances.len() + reg.interp_instances.len()
            >= reg.limits.max_instances
        {
            return Err(runtime_err(format!(
                "limite de {} instâncias por contexto",
                reg.limits.max_instances
            ))
            .into());
        }
    }
    let (engine, store, pending, limits) = {
        let reg = shared.borrow();
        (
            reg.engine.clone(),
            reg.store.clone(),
            reg.pending.clone(),
            reg.limits.clone(),
        )
    };
    // Tipos esperados dos imports, direto dos metadados do
    // módulo (não do shim); inclui tag (EH).
    let (expected, module_has_wasmi, jit_only): (Vec<(String, String, MetaExtern)>, bool, bool) = {
        let reg = shared.borrow();
        let entry = reg
            .modules
            .get(&module_id)
            .ok_or_else(|| type_err("módulo desconhecido"))?;
        (
            entry.meta.imports.clone(),
            entry.module.is_some(),
            entry.jit_only,
        )
    };
    let provided = req
        .get("imports")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    // Import de função que é export de outro módulo WASM
    // (funcref): a assinatura tem de casar com o tipo declarado,
    // senão LinkError (spec). Callable JS puro não tem assinatura
    // declarada e segue o caminho de conversão. O shim marca o
    // funcref com `wasmFunc` (id no registro); a comparação é
    // contra params/results registrados, não contra o JS.
    for (index, (module_name, field_name, expected_ty)) in expected.iter().enumerate() {
        let MetaExtern::Func { params, results } = expected_ty else {
            continue;
        };
        let Some(func_id) = provided
            .get(index)
            .and_then(|descriptor| descriptor.get("wasmFunc"))
            .and_then(|v| v.as_u64())
        else {
            continue;
        };
        let matches = {
            let reg = shared.borrow();
            reg.funcs.get(&func_id).is_some_and(|entry| {
                entry.params.len() == params.len()
                    && entry.results.len() == results.len()
                    && entry
                        .params
                        .iter()
                        .zip(params.iter())
                        .all(|(provided, expected)| {
                            wasm_gc::val_subtype(expected.stored_val(), provided.stored_val())
                        })
                    && entry
                        .results
                        .iter()
                        .zip(results.iter())
                        .all(|(provided, expected)| {
                            wasm_gc::val_subtype(provided.stored_val(), expected.stored_val())
                        })
            })
        };
        if !matches {
            return Err(WasmError::Link(format!(
                "import {module_name}.{field_name}: assinatura da função \
                 importada incompatível com o tipo declarado"
            ))
            .into());
        }
    }
    if std::env::var_os("TG_WASM_JIT_DEBUG").is_some() {
        eprintln!("op_instantiate module={module_id} has_wasmi={module_has_wasmi} jit_only={jit_only} expected={} provided={}",
            expected.len(), provided.len());
    }
    // Backend Cranelift primeiro; None = fallback wasmi abaixo.
    if let Some(outcome) = try_instantiate_jit(
        shared,
        ctx,
        module_id,
        &expected,
        &provided,
        &limits,
        module_has_wasmi,
        jit_only,
        raw_values,
    ) {
        return outcome;
    }
    // Interpretador próprio (Phase 2d): EH/GC/shared fora do JIT
    // executam aqui; None = fora do subconjunto (SIMD etc.).
    if jit_only || !module_has_wasmi {
        if let Some(outcome) = try_instantiate_interp(
            shared, ctx, module_id, &expected, &provided, &limits, raw_values,
        ) {
            return outcome;
        }
        return Err(WasmError::Link(
            "módulo só-nativo não instanciou no JIT nem no interpretador \
             (import incompatível — ex.: pthread-host/tabela-global GC — ou \
             fora do subconjunto: SIMD/wide-arithmetic/stringref)"
                .to_string(),
        )
        .into());
    }
    let raw_array = raw_values
        .as_object()
        .cloned()
        .and_then(|obj| JsArray::from_object(obj).ok());
    let mut linker = Linker::<StoreLimits>::new(&engine);
    for (index, (module_name, field_name, expected_ty)) in expected.iter().enumerate() {
        let descriptor = provided.get(index).ok_or_else(|| {
            WasmError::Link(format!("import ausente: {module_name}.{field_name}"))
        })?;
        match expected_ty {
            MetaExtern::Func { params, results } => {
                let func_ty = wasmi::FuncType::new(
                    params
                        .iter()
                        .map(|t| t.to_val_type().unwrap_or(ValType::ExternRef))
                        .collect::<Vec<_>>(),
                    results
                        .iter()
                        .map(|t| t.to_val_type().unwrap_or(ValType::ExternRef))
                        .collect::<Vec<_>>(),
                );
                let root = descriptor
                    .get("root")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| type_err("import de função sem root"))?;
                let user_root = descriptor.get("userRoot").and_then(|v| v.as_u64());
                let direct = descriptor
                    .get("direct")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let results: Arc<[ValType]> = Arc::from(
                    results
                        .iter()
                        .map(|t| t.to_val_type().unwrap_or(ValType::ExternRef))
                        .collect::<Vec<_>>(),
                );
                let pending = Arc::clone(&pending);
                let host = {
                    let mut store = store.borrow_mut();
                    Func::new(
                        &mut *store,
                        func_ty.clone(),
                        move |_caller: Caller<'_, StoreLimits>,
                              args: &[Val],
                              _results: &mut [Val]| {
                            let request = PendingImport {
                                root,
                                direct,
                                args: SmallVals::from_slice(args),
                                results: Arc::clone(&results),
                            };
                            let mut slot = match pending.lock() {
                                Ok(slot) => slot,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            *slot = Some(request);
                            Err(wasmi::Error::new("tg-wasm-import"))
                        },
                    )
                };
                let func_id = shared.borrow_mut().register_func(host);
                if let Some(user_root) = user_root {
                    shared
                        .borrow_mut()
                        .host_user_roots
                        .insert(func_id, user_root);
                }
                linker
                    .define(module_name, field_name, Extern::Func(host))
                    .map_err(|e| WasmError::Link(e.to_string()))?;
            }
            MetaExtern::Memory { .. } => {
                let id = descriptor
                    .get("ref")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| type_err("import de memória sem ref"))?;
                // Módulo wasmi declara memória não-shared; fornecer
                // Memory shared é mismatch (spec), não aliasing.
                if shared.borrow().shared_handle(id).is_some() {
                    return Err(WasmError::Link(format!(
                        "import {module_name}.{field_name}: memória shared não \
                         casa com declaração não-shared"
                    ))
                    .into());
                }
                let memory = shared
                    .borrow()
                    .memories
                    .get(&id)
                    .and_then(|entry| entry.memory)
                    .ok_or_else(|| type_err("memória importada desconhecida"))?;
                linker
                    .define(module_name, field_name, Extern::Memory(memory))
                    .map_err(|e| WasmError::Link(e.to_string()))?;
            }
            MetaExtern::Table { .. } => {
                let id = descriptor
                    .get("ref")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| type_err("import de tabela sem ref"))?;
                let table = shared
                    .borrow()
                    .tables
                    .get(&id)
                    .copied()
                    .ok_or_else(|| type_err("tabela importada desconhecida"))?;
                linker
                    .define(module_name, field_name, Extern::Table(table))
                    .map_err(|e| WasmError::Link(e.to_string()))?;
            }
            MetaExtern::Global { value, .. } => {
                if let Some(id) = descriptor.get("ref").and_then(|v| v.as_u64()) {
                    let global = shared
                        .borrow()
                        .globals
                        .get(&id)
                        .copied()
                        .ok_or_else(|| type_err("global importado desconhecido"))?;
                    linker
                        .define(module_name, field_name, Extern::Global(global))
                        .map_err(|e| WasmError::Link(e.to_string()))?;
                } else {
                    // Valor cru: a spec embrulha num Global imutável.
                    let raw = match &raw_array {
                        Some(array) => array
                            .at(index as i64, ctx)
                            .map_err(|e| WasmError::Js(e.to_string()))?,
                        None => JsValue::undefined(),
                    };
                    let value = js_to_val(
                        shared,
                        ctx,
                        value.to_val_type().unwrap_or(ValType::I32),
                        &raw,
                    )?;
                    let global = {
                        let mut store = store.borrow_mut();
                        Global::new(&mut *store, value, Mutability::Const)
                    };
                    linker
                        .define(module_name, field_name, Extern::Global(global))
                        .map_err(|e| WasmError::Link(e.to_string()))?;
                }
            }
            MetaExtern::Tag { .. } => {
                return Err(
                    WasmError::Link("tag importada exige o backend JIT".to_string()).into(),
                );
            }
        }
    }
    sync_all_memories_from_js(shared, ctx);
    // Start/elementos podem ler shadow importado que o JIT
    // escreveu: sincroniza sujos antes de instanciar no wasmi.
    sync_all_jit_to_shadow(shared);
    // Fuel p/ a função start (instanciação não é resumable: teto
    // único proporcional ao deadline de chamada).
    let instantiate_fuel = limits
        .fuel_chunk
        .saturating_mul(limits.call_deadline.as_secs().max(1));
    let previous_fuel = {
        let mut store = store.borrow_mut();
        let previous = store.get_fuel().unwrap_or(0);
        let _ = store.set_fuel(instantiate_fuel);
        previous
    };
    shared.borrow_mut().invalidate_buffers();
    let instance_result = {
        let module = {
            let reg = shared.borrow();
            reg.modules
                .get(&module_id)
                .and_then(|entry| entry.module.clone())
                .ok_or_else(|| type_err("módulo desconhecido"))?
        };
        let mut store = store.borrow_mut();
        linker.instantiate_and_start(&mut *store, &module)
    };
    let _ = store.borrow_mut().set_fuel(previous_fuel);
    let instance = match instance_result {
        Ok(instance) => instance,
        Err(error) => {
            let pending_start = {
                let mut slot = match pending.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                slot.take().is_some()
            };
            mark_all_shadow_dirty(shared);
            sync_all_memories_to_js(shared, ctx);
            if pending_start {
                return Err(runtime_err(
                    "função start chamando import JS não é suportada neste motor \
                     (instanciação não-resumable); chame um export após instanciar",
                )
                .into());
            }
            // Trap na start = RuntimeError; resto = LinkError.
            if error.as_trap_code().is_some() {
                return Err(map_wasmi_error(&error).into());
            }
            return Err(WasmError::Link(error.to_string()).into());
        }
    };
    // Start pode ter escrito shadows importados.
    mark_all_shadow_dirty(shared);
    sync_all_memories_to_js(shared, ctx);
    // Registra exports e monta o descritor p/ o shim.
    let export_list: Vec<(String, Extern)> = {
        let mut store = store.borrow_mut();
        instance
            .exports(&mut *store)
            .map(|export| (export.name().to_string(), export.into_extern()))
            .collect()
    };
    let mut exports_json = Vec::with_capacity(export_list.len());
    for (name, extern_) in export_list {
        let ty = {
            let store = store.borrow();
            extern_.ty(&*store)
        };
        let mut entry = extern_type_json(&ty);
        let id = {
            let mut reg = shared.borrow_mut();
            match extern_ {
                Extern::Func(func) => reg.register_func(func),
                Extern::Memory(memory) => reg.register_memory(memory),
                Extern::Table(table) => reg.register_table(table),
                Extern::Global(global) => reg.register_global(global),
            }
        };
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("name".to_string(), serde_json::json!(name));
            obj.insert("id".to_string(), serde_json::json!(id));
            if let Some(user_root) = shared.borrow().host_user_roots.get(&id).copied() {
                obj.insert("userRoot".to_string(), serde_json::json!(user_root));
            }
        }
        exports_json.push(entry);
    }
    let instance_id = {
        let mut reg = shared.borrow_mut();
        let id = reg.alloc_id();
        reg.instances.insert(id, instance);
        id
    };
    Ok((
        serde_json::json!({ "instance": instance_id, "exports": exports_json }),
        None,
        None,
    ))
}

fn op_call(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let func_id = req_u64(req, "func")?;
    let args_obj = value
        .as_object()
        .cloned()
        .ok_or_else(|| type_err("call espera array de argumentos"))?;
    let args_array =
        JsArray::from_object(args_obj).map_err(|_| type_err("call espera array de argumentos"))?;
    let length = args_array
        .length(ctx)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let mut args = Vec::with_capacity(length.min(100_000) as usize);
    for index in 0..length.min(100_000) {
        args.push(
            args_array
                .at(index as i64, ctx)
                .map_err(|e| WasmError::Js(e.to_string()))?,
        );
    }
    let values = call_func(shared, ctx, func_id, &args)?;
    Ok((serde_json::json!({}), None, Some(values.into_vec())))
}

fn op_memory_new(
    shared: &SharedRegistry,
    _ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    // shared:true cria SharedMemory de verdade (mmap aliado ao
    // SAB); a spec exige maximum. Não-shared segue wasmi.
    let shared_memory = req.get("shared").and_then(|v| v.as_bool()) == Some(true);
    if shared_memory && req.get("maximum").and_then(|v| v.as_u64()).is_none() {
        return Err(
            type_err("WebAssembly.Memory: 'maximum' é obrigatório com shared: true").into(),
        );
    }
    let initial = req_u64(req, "initial")?;
    let maximum = req.get("maximum").and_then(|v| v.as_u64());
    let address64 = req_str(req, "address").unwrap_or("i32") == "i64";
    let limits = shared.borrow().limits.clone();
    let initial_bytes = initial
        .checked_mul(WASM_PAGE_BYTES)
        .ok_or_else(|| WasmError::Range("initial fora de faixa".to_string()))?;
    if initial_bytes > limits.max_memory_bytes as u64 {
        return Err(WasmError::Range(format!(
            "memória inicial de {initial} páginas acima do limite de {} bytes",
            limits.max_memory_bytes
        ))
        .into());
    }
    if let Some(maximum) = maximum {
        if maximum < initial {
            return Err(WasmError::Range("maximum menor que initial".to_string()).into());
        }
    }
    if !address64 && initial > u64::from(u32::MAX) {
        return Err(WasmError::Range("initial fora de faixa".to_string()).into());
    }
    if shared_memory {
        let maximum = maximum.expect("maximum exigido acima p/ shared");
        let handle = SharedMemory::new(initial, maximum, address64, limits.max_memory_bytes)
            .map_err(WasmError::Range)?;
        let (id, token) = shared.borrow_mut().register_shared_memory(handle);
        return Ok((serde_json::json!({ "id": id, "token": token }), None, None));
    }
    let ty = if address64 {
        MemoryType::new64(initial, maximum)
    } else {
        MemoryType::new(
            initial as u32,
            maximum.map(|m| m.min(u64::from(u32::MAX)) as u32),
        )
    };
    let store = shared.borrow().store.clone();
    let memory = {
        let mut store = store.borrow_mut();
        Memory::new(&mut *store, ty).map_err(|e| WasmError::Range(e.to_string()))?
    };
    let id = shared.borrow_mut().register_memory(memory);
    Ok((serde_json::json!({ "id": id }), None, None))
}

/// Adota um handle shared vindo de structured clone neste
/// contexto (hook de `structured_clone`): objeto Memory novo
/// sobre a mesma memória; devolve id+token p/ o shim montar.
fn adopt_shared_memory(shared: &SharedRegistry, handle: Arc<SharedMemory>) -> (u64, String, bool) {
    let memory64 = handle.memory64();
    let (id, token) = shared.borrow_mut().register_shared_memory_clone(handle);
    (id, token, memory64)
}

fn op_memory_buffer(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let buffer = sync_memory_to_js(shared, ctx, id)?;
    Ok((serde_json::json!({}), Some(buffer), None))
}

fn op_memory_grow(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let delta = req_u64_str(req, "delta")?;
    // Shared: grow no SharedMemory (CAS monotônico, publica na
    // célula do SAB; buffer não detach nem troca de objeto).
    // Além do maximum/cap = RangeError, como na spec JS.
    let shared_handle = shared.borrow().shared_handle(id);
    if let Some(handle) = shared_handle {
        let max_bytes = shared.borrow().limits.max_memory_bytes;
        return match handle.grow(delta, max_bytes) {
            Some(old_pages) => Ok((
                serde_json::json!({ "old": old_pages.to_string() }),
                None,
                None,
            )),
            None => {
                Err(WasmError::Range("memory.grow falhou: limite de memória".to_string()).into())
            }
        };
    }
    sync_memory_from_js(shared, ctx, id);
    let (memory, store) = {
        let reg = shared.borrow();
        let memory = reg
            .memories
            .get(&id)
            .and_then(|entry| entry.memory)
            .ok_or_else(|| type_err("memória desconhecida"))?;
        (memory, reg.store.clone())
    };
    // Memória JIT: cresce o nativo primeiro (teto idêntico); o
    // shadow acompanha p/ o buffer JS detach/renovar como na spec.
    // Shadow preguiçoso pode estar menor (start/grow no JIT sem
    // sync): traz p/ o tamanho corrente antes, senão old_pages e
    // o tamanho final do shadow saem errados.
    if let Some((instance_id, index)) = shared.borrow().jit_memory_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            sync_jit_mem_to_shadow(shared, state_ptr);
            // SAFETY: estado vivo no registro (thread do contexto).
            let grown = unsafe { (*state_ptr).instance.memory_grow(index, delta) };
            if grown.is_none() {
                return Err(
                    WasmError::Range("memory.grow falhou: limite de memória".to_string()).into(),
                );
            }
        }
    }
    let old_pages = {
        let mut store = store.borrow_mut();
        memory
            .grow(&mut *store, delta)
            .map_err(|e| WasmError::Range(format!("memory.grow falhou: {e}")))?
    };
    // Renova o buffer JS (detach do antigo) se já exposto.
    let exposed = shared
        .borrow()
        .memories
        .get(&id)
        .map(|entry| entry.exposed)
        .unwrap_or(false);
    if exposed {
        let _ = sync_memory_to_js(shared, ctx, id);
    }
    Ok((
        serde_json::json!({ "old": old_pages.to_string() }),
        None,
        None,
    ))
}

fn op_memory_info(
    shared: &SharedRegistry,
    _ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let shared_handle = shared.borrow().shared_handle(id);
    if let Some(handle) = shared_handle {
        return Ok((
            serde_json::json!({
                "pages": handle.pages().to_string(),
                "byteLength": handle.len_bytes(),
                "address": if handle.memory64() { "i64" } else { "i32" },
                "shared": true,
            }),
            None,
            None,
        ));
    }
    if let Some((instance_id, _)) = shared.borrow().jit_memory_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            sync_jit_mem_to_shadow(shared, state_ptr);
        }
    }
    let (memory, store) = {
        let reg = shared.borrow();
        let memory = reg
            .memories
            .get(&id)
            .and_then(|entry| entry.memory)
            .ok_or_else(|| type_err("memória desconhecida"))?;
        (memory, reg.store.clone())
    };
    let (pages, byte_length, address64) = {
        let store = store.borrow();
        (
            memory.size(&*store),
            memory.data_size(&*store),
            memory.ty(&*store).is_64(),
        )
    };
    Ok((
        serde_json::json!({
            "pages": pages.to_string(),
            "byteLength": byte_length,
            "address": if address64 { "i64" } else { "i32" },
        }),
        None,
        None,
    ))
}

fn table_and_store(
    shared: &SharedRegistry,
    id: u64,
) -> WasmResult<(Table, Rc<RefCell<Store<StoreLimits>>>)> {
    let reg = shared.borrow();
    let table = reg
        .tables
        .get(&id)
        .copied()
        .ok_or_else(|| type_err("tabela desconhecida"))?;
    Ok((table, reg.store.clone()))
}

fn ref_to_val(reference: Ref) -> Val {
    match reference {
        Ref::Func(nullable) => Val::FuncRef(nullable),
        Ref::Extern(nullable) => Val::ExternRef(nullable),
    }
}

fn val_to_ref(value: Val) -> WasmResult<Ref> {
    match value {
        Val::FuncRef(nullable) => Ok(Ref::Func(nullable)),
        Val::ExternRef(nullable) => Ok(Ref::Extern(nullable)),
        _ => Err(type_err("valor não é referência")),
    }
}

fn jit_table_entry(
    shared: &SharedRegistry,
    id: u64,
) -> Option<(SharedTableHandle, MetaVal, u64, usize)> {
    shared.borrow().jit_tables.get(&id).map(|entry| {
        (
            Arc::clone(&entry.handle),
            entry.element,
            entry.instance_id,
            entry.index,
        )
    })
}

fn jit_global_entry(
    shared: &SharedRegistry,
    id: u64,
) -> Option<(SharedGlobalHandle, MetaVal, bool, u64, usize)> {
    shared.borrow().jit_globals.get(&id).map(|entry| {
        (
            Arc::clone(&entry.handle),
            entry.value,
            entry.mutable,
            entry.instance_id,
            entry.index,
        )
    })
}

fn op_table_new(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let element_name = req_str(req, "element")?;
    if let Some(meta) = MetaVal::from_name(element_name) {
        if meta.is_gc() {
            let initial = req_u64(req, "initial")?;
            let maximum = req.get("maximum").and_then(|v| v.as_u64());
            let limits = shared.borrow().limits.clone();
            if initial > limits.max_table_elements as u64 {
                return Err(WasmError::Range(format!(
                    "tabela inicial de {initial} elementos acima do limite de {}",
                    limits.max_table_elements
                ))
                .into());
            }
            if maximum.is_some_and(|maximum| maximum < initial) {
                return Err(WasmError::Range("maximum menor que initial".to_string()).into());
            }
            let init = js_to_jit_val(shared, ctx, meta, value, 0, 0)?;
            let code = match init {
                JitVal::Ref(code) => code,
                _ => 0,
            };
            let handle: SharedTableHandle =
                Arc::new(std::sync::Mutex::new(wasm_jit::SharedTable::with_initial(
                    meta.stored_val(),
                    u32::try_from(initial).unwrap_or(u32::MAX),
                    maximum.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
                    code,
                )));
            let id = shared.borrow_mut().alloc_id();
            shared.borrow_mut().jit_tables.insert(
                id,
                JitTableEntry {
                    handle,
                    element: meta,
                    instance_id: 0,
                    index: 0,
                },
            );
            return Ok((serde_json::json!({ "id": id }), None, None));
        }
    }
    let element = match element_name {
        "funcref" | "anyfunc" => RefType::Func,
        "externref" => RefType::Extern,
        other => return Err(type_err(format!("element desconhecido: {other}")).into()),
    };
    let initial = req_u64(req, "initial")?;
    let maximum = req.get("maximum").and_then(|v| v.as_u64());
    let address64 = req_str(req, "address").unwrap_or("i32") == "i64";
    let limits = shared.borrow().limits.clone();
    if initial > limits.max_table_elements as u64 {
        return Err(WasmError::Range(format!(
            "tabela inicial de {initial} elementos acima do limite de {}",
            limits.max_table_elements
        ))
        .into());
    }
    if let Some(maximum) = maximum {
        if maximum < initial {
            return Err(WasmError::Range("maximum menor que initial".to_string()).into());
        }
    }
    let ty = if address64 {
        TableType::new64(element, initial, maximum)
    } else {
        if initial > u64::from(u32::MAX) {
            return Err(WasmError::Range("initial fora de faixa".to_string()).into());
        }
        TableType::new(
            element,
            initial as u32,
            maximum.map(|m| m.min(u64::from(u32::MAX)) as u32),
        )
    };
    let init_val = js_to_val(
        shared,
        ctx,
        match element {
            RefType::Func => ValType::FuncRef,
            RefType::Extern => ValType::ExternRef,
        },
        value,
    )?;
    let init_ref = val_to_ref(init_val)?;
    let store = shared.borrow().store.clone();
    let table = {
        let mut store = store.borrow_mut();
        Table::new(&mut *store, ty, init_ref).map_err(|e| WasmError::Range(e.to_string()))?
    };
    let id = shared.borrow_mut().register_table(table);
    if !address64 {
        let meta = match element {
            RefType::Func => MetaVal::FuncRef,
            RefType::Extern => MetaVal::ExternRef,
        };
        let init_code = match js_to_jit_val(shared, ctx, meta, value, 0, 0) {
            Ok(JitVal::Ref(code)) => code,
            _ => 0,
        };
        let handle: SharedTableHandle =
            Arc::new(std::sync::Mutex::new(wasm_jit::SharedTable::with_initial(
                meta.stored_val(),
                u32::try_from(initial).unwrap_or(u32::MAX),
                maximum.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
                0,
            )));
        if init_code != 0 {
            let mut table = handle.lock().unwrap_or_else(|e| e.into_inner());
            for at in 0..initial as usize {
                if meta == MetaVal::FuncRef {
                    table.set_funcref_encoding(at, init_code);
                } else {
                    table.set_code(at, init_code);
                }
            }
        }
        shared.borrow_mut().jit_tables.insert(
            id,
            JitTableEntry {
                handle,
                element: meta,
                instance_id: 0,
                index: 0,
            },
        );
    }
    Ok((serde_json::json!({ "id": id }), None, None))
}

fn op_table_get(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let index = req_u64_str(req, "index")?;
    if let Some(entry) = jit_table_entry(shared, id) {
        let at = u32::try_from(index)
            .map_err(|_| WasmError::Range("índice de tabela fora de faixa".to_string()))?;
        let value = if entry.2 != 0 {
            let state_ptr = jit_state_ptr(shared, entry.2)
                .ok_or_else(|| type_err("instância dona da tabela desconhecida"))?;
            // SAFETY: estado vivo no registro.
            unsafe { (*state_ptr).instance.table_get(entry.3, at) }
        } else if entry.1 == MetaVal::FuncRef {
            entry
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_funcref_encoding(at as usize)
                .map(JitVal::Ref)
        } else {
            entry
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_code(at as usize)
                .map(JitVal::Ref)
        }
        .ok_or_else(|| WasmError::Range("índice de tabela fora de faixa".to_string()))?;
        let js = jit_val_to_js(shared, ctx, entry.1, value, entry.2, 0)?;
        return Ok((serde_json::json!({}), Some(js), None));
    }
    let (table, store) = table_and_store(shared, id)?;
    let reference = {
        let store = store.borrow();
        table.get(&*store, index)
    }
    .ok_or_else(|| WasmError::Range("índice de tabela fora de faixa".to_string()))?;
    let value = val_to_js(shared, ctx, &ref_to_val(reference))?;
    Ok((serde_json::json!({}), Some(value), None))
}

fn op_table_set(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let index = req_u64_str(req, "index")?;
    if let Some(entry) = jit_table_entry(shared, id) {
        let at = u32::try_from(index)
            .map_err(|_| WasmError::Range("índice de tabela fora de faixa".to_string()))?;
        let converted = js_to_jit_val(shared, ctx, entry.1, value, entry.2, 0)?;
        let ok = if entry.2 != 0 {
            let state_ptr = jit_state_ptr(shared, entry.2)
                .ok_or_else(|| type_err("instância dona da tabela desconhecida"))?;
            // SAFETY: estado vivo no registro.
            unsafe { (*state_ptr).instance.table_set(entry.3, at, converted) }
        } else {
            match converted {
                JitVal::Ref(code) if entry.1 == MetaVal::FuncRef => entry
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_funcref_encoding(at as usize, code),
                JitVal::Ref(code) => entry
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_code(at as usize, code),
                _ => false,
            }
        };
        if !ok {
            return Err(WasmError::Range("índice de tabela fora de faixa".to_string()).into());
        }
        return Ok((serde_json::json!({}), None, None));
    }
    let (table, store) = table_and_store(shared, id)?;
    let element = {
        let store = store.borrow();
        table.ty(&*store).element()
    };
    let val = js_to_val(
        shared,
        ctx,
        match element {
            RefType::Func => ValType::FuncRef,
            RefType::Extern => ValType::ExternRef,
        },
        value,
    )?;
    let reference = val_to_ref(val)?;
    let mut store = store.borrow_mut();
    table
        .set(&mut *store, index, reference)
        .map_err(|e| WasmError::Range(e.to_string()))?;
    Ok((serde_json::json!({}), None, None))
}

fn op_table_grow(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    let delta = req_u64_str(req, "delta")?;
    if let Some(entry) = jit_table_entry(shared, id) {
        let converted = js_to_jit_val(shared, ctx, entry.1, value, entry.2, 0)?;
        let old = if entry.2 != 0 {
            let delta32 = u32::try_from(delta)
                .map_err(|_| WasmError::Range("table.grow falhou: delta".to_string()))?;
            let state_ptr = jit_state_ptr(shared, entry.2)
                .ok_or_else(|| type_err("instância dona da tabela desconhecida"))?;
            // SAFETY: estado vivo no registro.
            unsafe {
                (*state_ptr)
                    .instance
                    .table_grow(entry.3, delta32, converted)
            }
            .map(u64::from)
        } else {
            let max_elements = shared.borrow().limits.max_table_elements;
            match converted {
                JitVal::Ref(code) if entry.1 == MetaVal::FuncRef => entry
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .grow_funcref_encoding(delta as usize, code, max_elements)
                    .map(|old| old as u64),
                JitVal::Ref(code) => entry
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .grow_code(delta as usize, code, max_elements)
                    .map(|old| old as u64),
                _ => None,
            }
        }
        .ok_or_else(|| WasmError::Range("table.grow falhou".to_string()))?;
        return Ok((serde_json::json!({ "old": old.to_string() }), None, None));
    }
    let (table, store) = table_and_store(shared, id)?;
    let element = {
        let store = store.borrow();
        table.ty(&*store).element()
    };
    let val = js_to_val(
        shared,
        ctx,
        match element {
            RefType::Func => ValType::FuncRef,
            RefType::Extern => ValType::ExternRef,
        },
        value,
    )?;
    let reference = val_to_ref(val)?;
    let old = {
        let mut store = store.borrow_mut();
        table
            .grow(&mut *store, delta, reference)
            .map_err(|e| WasmError::Range(format!("table.grow falhou: {e}")))?
    };
    Ok((serde_json::json!({ "old": old.to_string() }), None, None))
}

fn op_table_length(
    shared: &SharedRegistry,
    _ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    if let Some(entry) = jit_table_entry(shared, id) {
        let length = entry.0.lock().unwrap_or_else(|e| e.into_inner()).len();
        return Ok((
            serde_json::json!({ "length": length.to_string() }),
            None,
            None,
        ));
    }
    let (table, store) = table_and_store(shared, id)?;
    let length = {
        let store = store.borrow();
        table.size(&*store)
    };
    Ok((
        serde_json::json!({ "length": length.to_string() }),
        None,
        None,
    ))
}

fn global_and_store(
    shared: &SharedRegistry,
    id: u64,
) -> WasmResult<(Global, Rc<RefCell<Store<StoreLimits>>>)> {
    let reg = shared.borrow();
    let global = reg
        .globals
        .get(&id)
        .copied()
        .ok_or_else(|| type_err("global desconhecido"))?;
    Ok((global, reg.store.clone()))
}

fn op_global_new(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let mutable = req
        .get("mutable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if let Some(meta) = MetaVal::from_name(req_str(req, "value")?) {
        if meta.is_gc() {
            let init = if value.is_undefined() {
                JitVal::Ref(0)
            } else {
                js_to_jit_val(shared, ctx, meta, value, 0, 0)?
            };
            let handle: SharedGlobalHandle = Arc::new(std::sync::Mutex::new(
                SharedGlobal::with_initial(meta.stored_val(), mutable, init),
            ));
            let id = shared.borrow_mut().alloc_id();
            shared.borrow_mut().jit_globals.insert(
                id,
                JitGlobalEntry {
                    handle,
                    value: meta,
                    mutable,
                    instance_id: 0,
                    index: 0,
                },
            );
            return Ok((serde_json::json!({ "id": id }), None, None));
        }
    }
    let ty = parse_val_type(req_str(req, "value")?)?;
    let init = if value.is_undefined() {
        match ty {
            ValType::V128 => {
                return Err(type_err("v128 não é valor JS (SIMD só dentro do módulo)").into())
            }
            _ => Val::default_for_ty(ty),
        }
    } else {
        js_to_val(shared, ctx, ty, value)?
    };
    if shared.borrow().globals.len() >= 4096 {
        return Err(runtime_err("limite de globais por contexto").into());
    }
    let store = shared.borrow().store.clone();
    let global = {
        let mut store = store.borrow_mut();
        Global::new(
            &mut *store,
            init,
            if mutable {
                Mutability::Var
            } else {
                Mutability::Const
            },
        )
    };
    let id = shared.borrow_mut().register_global(global);
    Ok((serde_json::json!({ "id": id }), None, None))
}

fn op_global_get(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    if let Some(entry) = jit_global_entry(shared, id) {
        let value = if entry.3 != 0 {
            let state_ptr = jit_state_ptr(shared, entry.3)
                .ok_or_else(|| type_err("instância dona do global desconhecida"))?;
            // SAFETY: estado vivo no registro.
            unsafe { (*state_ptr).instance.global_value(entry.4) }
        } else {
            Some(entry.0.lock().unwrap_or_else(|e| e.into_inner()).value())
        }
        .ok_or_else(|| type_err("global desconhecido"))?;
        let js = jit_val_to_js(shared, ctx, entry.1, value, entry.3, 0)?;
        return Ok((serde_json::json!({}), Some(js), None));
    }
    if let Some((instance_id, _)) = shared.borrow().jit_global_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            sync_jit_glob_to_shadow(shared, state_ptr);
        }
    }
    let (global, store) = global_and_store(shared, id)?;
    let value = {
        let store = store.borrow();
        global.get(&*store)
    };
    let js = val_to_js(shared, ctx, &value)?;
    Ok((serde_json::json!({}), Some(js), None))
}

fn op_global_set(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "id")?;
    if let Some(entry) = jit_global_entry(shared, id) {
        if !entry.2 {
            return Err(type_err("global imutável").into());
        }
        let converted = js_to_jit_val(shared, ctx, entry.1, value, entry.3, 0)?;
        if entry.3 != 0 {
            let state_ptr = jit_state_ptr(shared, entry.3)
                .ok_or_else(|| type_err("instância dona do global desconhecida"))?;
            // SAFETY: estado vivo no registro.
            unsafe { (*state_ptr).instance.set_global_value(entry.4, converted) };
        } else {
            entry
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_value(converted);
        }
        return Ok((serde_json::json!({}), None, None));
    }
    let (global, store) = global_and_store(shared, id)?;
    let ty = {
        let store = store.borrow();
        global.ty(&*store).content()
    };
    let val = js_to_val(shared, ctx, ty, value)?;
    // Valor JIT mais novo entra no shadow antes da escrita JS;
    // depois o shadow é o lado novo (sync preguiçoso, sem varrer
    // memória por um global.set).
    if let Some((instance_id, _)) = shared.borrow().jit_global_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            sync_jit_glob_to_shadow(shared, state_ptr);
        }
    }
    {
        let mut store = store.borrow_mut();
        global
            .set(&mut *store, val)
            .map_err(|e| type_err(e.to_string()))?;
    }
    if let Some((instance_id, _)) = shared.borrow().jit_global_refs.get(&id).copied() {
        if let Some(state_ptr) = jit_state_ptr(shared, instance_id) {
            // SAFETY: estado vivo no registro (thread do contexto).
            unsafe { (*state_ptr).shadow_glob_dirty = true };
        }
    }
    Ok((serde_json::json!({}), None, None))
}

fn op_tag_new(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let params_json = req
        .get("parameters")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut params = Vec::with_capacity(params_json.len());
    for item in &params_json {
        let name = item.as_str().unwrap_or("");
        params.push(
            MetaVal::from_name(name)
                .ok_or_else(|| type_err(format!("Tag parameter desconhecido: {name}")))?,
        );
    }
    let identity = wasm_jit::fresh_tag_identity();
    let id = register_tag(shared, identity, params);
    let root = root_push(shared, ctx, value.clone())?;
    if let Some(entry) = shared.borrow_mut().tags.get_mut(&id) {
        entry.root = Some(root);
    }
    Ok((serde_json::json!({ "id": id }), None, None))
}

fn op_tag_bind(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let id = req_u64(req, "tag")?;
    if !shared.borrow().tags.contains_key(&id) {
        return Err(type_err("tag desconhecida").into());
    }
    let root = root_push(shared, ctx, value.clone())?;
    if let Some(entry) = shared.borrow_mut().tags.get_mut(&id) {
        if entry.root.is_none() {
            entry.root = Some(root);
        }
    }
    Ok((serde_json::json!({}), None, None))
}

fn op_exception_register(
    shared: &SharedRegistry,
    ctx: &mut Context,
    value: &JsValue,
) -> OpResult<OpResponse> {
    let root = root_push(shared, ctx, value.clone())?;
    shared.borrow_mut().genuine_exceptions.push(root);
    Ok((serde_json::json!({}), None, None))
}

fn handle_op(
    shared: &SharedRegistry,
    ctx: &mut Context,
    req: &serde_json::Value,
    value: &JsValue,
) -> OpResult<OpResponse> {
    match req.get("op").and_then(|v| v.as_str()) {
        Some("compile") => op_compile(shared, ctx, value),
        Some("validate") => op_validate(shared, ctx, value),
        Some("customSections") => op_custom_sections(shared, ctx, req),
        Some("instantiate") => op_instantiate(shared, ctx, req, value),
        Some("call") => op_call(shared, ctx, req, value),
        Some("memoryNew") => op_memory_new(shared, ctx, req),
        Some("memoryBuffer") => op_memory_buffer(shared, ctx, req),
        Some("memoryGrow") => op_memory_grow(shared, ctx, req),
        Some("memoryInfo") => op_memory_info(shared, ctx, req),
        Some("tableNew") => op_table_new(shared, ctx, req, value),
        Some("tableGet") => op_table_get(shared, ctx, req),
        Some("tableSet") => op_table_set(shared, ctx, req, value),
        Some("tableGrow") => op_table_grow(shared, ctx, req, value),
        Some("tableLength") => op_table_length(shared, ctx, req),
        Some("globalNew") => op_global_new(shared, ctx, req, value),
        Some("globalGet") => op_global_get(shared, ctx, req),
        Some("globalSet") => op_global_set(shared, ctx, req, value),
        Some("tagNew") => op_tag_new(shared, ctx, req, value),
        Some("tagBind") => op_tag_bind(shared, ctx, req, value),
        Some("exceptionRegister") => op_exception_register(shared, ctx, value),
        _ => Err(type_err("operação WASM desconhecida").into()),
    }
}

fn response_object(ctx: &mut Context, result: OpResult<OpResponse>) -> JsValue {
    let (ok, json, value, values, error_name, error_message, error_value) = match result {
        Ok((json, value, values)) => {
            let values_js = values.map(|items| JsValue::from(JsArray::from_iter(items, ctx)));
            (
                true,
                Some(json.to_string()),
                value,
                values_js,
                None,
                None,
                None,
            )
        }
        Err(error) => (
            false,
            None,
            None,
            None,
            Some(error.error.name().to_string()),
            Some(error.error.message().to_string()),
            error.value,
        ),
    };
    let obj = JsObject::with_object_proto(ctx.intrinsics());
    let mut set = |key: &str, value: JsValue| {
        let _ = obj.create_data_property_or_throw(JsString::from(key), value, ctx);
    };
    set("ok", JsValue::from(ok));
    set(
        "json",
        json.map(|text| JsValue::from(JsString::from(text.as_str())))
            .unwrap_or_else(JsValue::undefined),
    );
    set("value", value.unwrap_or_else(JsValue::undefined));
    set("values", values.unwrap_or_else(JsValue::undefined));
    set(
        "errorName",
        error_name
            .map(|text| JsValue::from(JsString::from(text.as_str())))
            .unwrap_or_else(JsValue::undefined),
    );
    set(
        "errorMessage",
        error_message
            .map(|text| JsValue::from(JsString::from(text.as_str())))
            .unwrap_or_else(JsValue::undefined),
    );
    set("errorValue", error_value.unwrap_or_else(JsValue::undefined));
    JsValue::from(obj)
}

/// Converte erro de operação em exceção JS com a classe da spec
/// (construtores do shim) ou o valor original do import.
fn throw_op_error(ctx: &mut Context, error: OpError) -> JsError {
    if let Some(value) = error.value {
        return JsError::from_opaque(value);
    }
    let name = error.error.name();
    let message = error.error.message().to_string();
    let constructed = (|| -> Option<JsValue> {
        let global = ctx.global_object();
        let class = if name == "TypeError" || name == "RangeError" {
            global.get(JsString::from(name), ctx).ok()?
        } else {
            let namespace = global.get(js_string!("WebAssembly"), ctx).ok()?;
            let namespace = namespace.as_object()?.clone();
            namespace.get(JsString::from(name), ctx).ok()?
        };
        let class = class.as_object()?.clone();
        class
            .call(
                &JsValue::undefined(),
                &[JsValue::from(JsString::from(message.as_str()))],
                ctx,
            )
            .ok()
    })();
    match constructed {
        Some(value) => JsError::from_opaque(value),
        None => JsNativeError::error().with_message(message).into(),
    }
}

/// Caminho rápido JS->WASM (`__tg_wasm_call(id, arguments)`): sem
/// JSON.stringify/parse nem arrays intermediários do shim. Só p/
/// assinaturas sem funcref (o shim decide); resultados 0/1/N viram
/// undefined/valor/array, como na spec.
fn fast_call(
    shared: &SharedRegistry,
    ctx: &mut Context,
    func_id: u64,
    arguments: &JsValue,
) -> Result<JsValue, JsError> {
    let params_len = shared
        .borrow()
        .funcs
        .get(&func_id)
        .map(|entry| entry.params.len())
        .ok_or_else(|| throw_op_error(ctx, OpError::from(type_err("função WASM desconhecida"))))?;
    let mut args = SmallJs::with_capacity(params_len);
    match arguments.as_object() {
        Some(obj) => {
            for index in 0..params_len {
                let value = obj.get(index, ctx).unwrap_or_else(|_| JsValue::undefined());
                args.push(value);
            }
        }
        None => {
            for _ in 0..params_len {
                args.push(JsValue::undefined());
            }
        }
    }
    let values = call_func(shared, ctx, func_id, args.as_slice())
        .map_err(|error| throw_op_error(ctx, error))?;
    Ok(match values.as_slice() {
        [] => JsValue::undefined(),
        [single] => single.clone(),
        many => JsValue::from(JsArray::from_iter(many.iter().cloned(), ctx)),
    })
}

/// Instala o namespace `WebAssembly` na main thread (página):
/// `can_block=false` — `Atomics.wait` é `TypeError` do Boa e
/// wait WASM trapa, como no browser.
pub fn install_webassembly(ctx: &mut Context) -> Result<(), WasmError> {
    install_webassembly_with_limits_can_block(ctx, WasmLimits::default(), false)
}

/// Instala o namespace `WebAssembly` num Worker: o contexto deve
/// ter sido criado com `ContextBuilder::can_block(true)`; wait
/// WASM/JS bloqueia de verdade, capado pelo deadline da chamada
/// (estourou dormindo = trap `RuntimeError`).
pub fn install_webassembly_worker(ctx: &mut Context) -> Result<(), WasmError> {
    install_webassembly_with_limits_can_block(ctx, WasmLimits::default(), true)
}

/// Instala o namespace `WebAssembly` no contexto com limites dados
/// (main thread).
pub fn install_webassembly_with_limits(
    ctx: &mut Context,
    limits: WasmLimits,
) -> Result<(), WasmError> {
    install_webassembly_with_limits_can_block(ctx, limits, false)
}

/// Variante completa: limites + se a thread pode bloquear em wait.
/// Instala também `crossOriginIsolated=true` e o hook thread-local
/// de structured clone de `Memory` shared deste contexto.
pub fn install_webassembly_with_limits_can_block(
    ctx: &mut Context,
    limits: WasmLimits,
    can_block: bool,
) -> Result<(), WasmError> {
    let mut registry = Registry::new(limits);
    registry.can_block = can_block;
    let shared: SharedRegistry = Rc::new(RefCell::new(registry));
    wasm_jit::set_can_block(can_block);
    let dispatch = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WasmCapture, ctx| {
            let raw = args
                .first()
                .and_then(|v| match v {
                    JsValue::String(s) => Some(s.to_std_string_lossy()),
                    _ => None,
                })
                .ok_or_else(|| JsNativeError::typ().with_message("__tg_wasm espera JSON"))?;
            let req: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|_| JsNativeError::typ().with_message("JSON inválido"))?;
            let value = args.get(1).cloned().unwrap_or_else(JsValue::undefined);
            let shared = Rc::clone(&capture.0);
            let result = handle_op(&shared, ctx, &req, &value);
            Ok(response_object(ctx, result))
        },
        WasmCapture(Rc::clone(&shared)),
    );
    ctx.register_global_builtin_callable(js_string!("__tg_wasm"), 2, dispatch)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let fast = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WasmCapture, ctx| {
            let func_id = args
                .first()
                .and_then(|v| v.as_number())
                .map(|n| n as u64)
                .ok_or_else(|| JsNativeError::typ().with_message("__tg_wasm_call espera id"))?;
            let arguments = args.get(1).cloned().unwrap_or_else(JsValue::undefined);
            let shared = Rc::clone(&capture.0);
            fast_call(&shared, ctx, func_id, &arguments)
        },
        WasmCapture(Rc::clone(&shared)),
    );
    ctx.register_global_builtin_callable(js_string!("__tg_wasm_call"), 2, fast)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let buffer = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WasmCapture, ctx| {
            let memory_id = args
                .first()
                .and_then(|v| v.as_number())
                .map(|n| n as u64)
                .ok_or_else(|| JsNativeError::typ().with_message("__tg_wasm_buffer espera id"))?;
            let shared = Rc::clone(&capture.0);
            sync_memory_to_js(&shared, ctx, memory_id)
                .map_err(|error| throw_op_error(ctx, OpError::from(error)))
        },
        WasmCapture(Rc::clone(&shared)),
    );
    ctx.register_global_builtin_callable(js_string!("__tg_wasm_buffer"), 1, buffer)
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let host_names = serde_json::to_string(
        &wasm_pthread::HOST_SUPPLIABLE_NAMES
            .iter()
            .chain(wasm_pthread::HOST_UNSUPPORTED_NAMES.iter())
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());
    let shim = WEBASSEMBLY_JS_SHIM.replace("__TG_HOST_PTHREAD_NAMES__", &host_names);
    ctx.eval(Source::from_bytes(shim.as_bytes()))
        .map_err(|e| WasmError::Js(e.to_string()))?;
    // crossOriginIsolated=true (página e Worker): SAB/Atomics
    // estão disponíveis de verdade neste motor.
    let global = ctx.global_object();
    global
        .set(
            js_string!("crossOriginIsolated"),
            JsValue::from(true),
            true,
            ctx,
        )
        .map_err(|e| WasmError::Js(e.to_string()))?;
    // Hook de structured clone de Memory shared, chaveado por um
    // token de contexto gravado no global (ver structured_clone).
    let context_token = random_token_hex();
    global
        .set(
            js_string!("__tg_wasm_ctx_token"),
            JsValue::from(JsString::from(context_token.as_str())),
            true,
            ctx,
        )
        .map_err(|e| WasmError::Js(e.to_string()))?;
    let hook_registry = Rc::clone(&shared);
    crate::structured_clone::register_wasm_memory_hook(
        &context_token,
        Rc::new(move |ctx, handle| {
            let (id, token, memory64) = adopt_shared_memory(&hook_registry, handle);
            let global = ctx.global_object();
            let maker = global
                .get(js_string!("__tg_wasm_make_memory"), ctx)
                .map_err(|e| crate::structured_clone::CloneError::Js(e.to_string()))?;
            let Some(maker) = maker.as_object().cloned() else {
                return Err(crate::structured_clone::CloneError::DataClone(
                    "WebAssembly.Memory shared: shim sem maker no destino".into(),
                ));
            };
            maker
                .call(
                    &JsValue::undefined(),
                    &[
                        JsValue::from(id),
                        JsValue::from(JsString::from(if memory64 { "i64" } else { "i32" })),
                        JsValue::from(JsString::from(token.as_str())),
                    ],
                    ctx,
                )
                .map_err(|e| crate::structured_clone::CloneError::Js(e.to_string()))
        }),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Shim JS do namespace WebAssembly
// ---------------------------------------------------------------------------

/// Shim JS instalado por [`install_webassembly`]. Guarda ids nativos
/// em Symbol privado (WeakMap quebra o GC do Boa 0.20: OOM provado) e os
/// objetos vivos p/ o GC em `__tg_wasm_roots`.
pub const WEBASSEMBLY_JS_SHIM: &str = r##"
var __tg_wasm_roots = [];
(function () {
  "use strict";
  var globalObj = typeof globalThis !== "undefined" ? globalThis : this;

  function CompileError(message) {
    var e = new Error(message);
    e.name = "CompileError";
    Object.setPrototypeOf(e, CompileError.prototype);
    return e;
  }
  CompileError.prototype = Object.create(Error.prototype);
  CompileError.prototype.constructor = CompileError;
  CompileError.prototype.name = "CompileError";
  function LinkError(message) {
    var e = new Error(message);
    e.name = "LinkError";
    Object.setPrototypeOf(e, LinkError.prototype);
    return e;
  }
  LinkError.prototype = Object.create(Error.prototype);
  LinkError.prototype.constructor = LinkError;
  LinkError.prototype.name = "LinkError";
  function RuntimeError(message) {
    var e = new Error(message);
    e.name = "RuntimeError";
    Object.setPrototypeOf(e, RuntimeError.prototype);
    return e;
  }
  RuntimeError.prototype = Object.create(Error.prototype);
  RuntimeError.prototype.constructor = RuntimeError;
  RuntimeError.prototype.name = "RuntimeError";

  var errorClasses = {
    CompileError: CompileError,
    LinkError: LinkError,
    RuntimeError: RuntimeError,
    TypeError: TypeError,
    RangeError: RangeError
  };

  function callNative(req, value) {
    var r = __tg_wasm(JSON.stringify(req), value);
    if (!r.ok) {
      if (r.errorValue !== undefined) throw r.errorValue;
      var C = errorClasses[r.errorName] || Error;
      throw new C(r.errorMessage);
    }
    return r;
  }

  // NADA de WeakMap: o GC do Boa 0.20 explode (OOM) ao coletar com
  // WeakMap de chave viva — provado em diag_rss_chamadas. Id vai em
  // propriedade Symbol privada do closure (não enumerável).
  var ID = Symbol("__tgWasmId");
  function setId(obj, meta) {
    Object.defineProperty(obj, ID, { value: meta, configurable: true });
  }
  function getId(obj) {
    return (obj && (typeof obj === "object" ||
      typeof obj === "function")) ? obj[ID] : undefined;
  }
  var funcCache = {};
  var memoryCache = {};
  var tableCache = {};
  var globalCache = {};
  var tagCache = {};

  function isFuncType(ty) { return ty === "funcref" || ty === "anyfunc"; }

  function wrapValue(ty, v) {
    if (isFuncType(ty)) {
      if (v === null || v === undefined) return null;
      var meta = (typeof v === "function" || typeof v === "object") ? getId(v) : undefined;
      if (meta && meta.kind === "function") return { __tgWasmFunc: meta.id };
      throw new TypeError("funcref exige função exportada do WASM ou null");
    }
    return v;
  }

  function unwrapValue(ty, v) {
    if (isFuncType(ty) && v !== null && typeof v === "object" && "__tgWasmFunc" in v) {
      return funcClosure(v.__tgWasmFunc, v.params || [], v.results || [], v.__tgWasmUserRoot);
    }
    return v;
  }

  function funcClosure(id, params, results, userRoot) {
    if (userRoot !== undefined && __tg_wasm_roots[userRoot] !== undefined) {
      return __tg_wasm_roots[userRoot];
    }
    if (funcCache[id]) return funcCache[id];
    var needsWrap = params.some(isFuncType) || results.some(isFuncType);
    var fn;
    if (!needsWrap) {
      // Caminho rápido: sem JSON, sem arrays intermediários.
      fn = function () { return __tg_wasm_call(id, arguments); };
    } else {
      fn = function () {
        var args = [];
        for (var i = 0; i < params.length; i++) {
          args.push(wrapValue(params[i], arguments[i]));
        }
        var r = callNative({ op: "call", func: id }, args);
        var vals = r.values || [];
        var out = vals.map(function (v, i) { return unwrapValue(results[i], v); });
        if (out.length === 0) return undefined;
        if (out.length === 1) return out[0];
        return out;
      };
    }
    Object.defineProperty(fn, "length", { value: params.length, configurable: true });
    Object.defineProperty(fn, "name", { value: "", configurable: true });
    setId(fn, { kind: "function", id: id, params: params, results: results });
    funcCache[id] = fn;
    return fn;
  }

  function descriptorIndex(v, name) {
    if (typeof v === "bigint") {
      if (v < 0n || v > 9007199254740991n) throw new RangeError(name + " fora de faixa");
      return Number(v);
    }
    var n = Number(v);
    if (!isFinite(n)) throw new TypeError(name + " deve ser número finito");
    n = Math.trunc(n);
    if (n < 0) throw new RangeError(name + " não pode ser negativo");
    return n;
  }

  function addressIndex(v, address, name) {
    if (address === "i64") {
      if (typeof v !== "bigint") {
        throw new TypeError(name + " exige BigInt p/ endereço i64");
      }
      if (v < 0n) throw new RangeError(name + " não pode ser negativo");
      return v.toString();
    }
    return String(descriptorIndex(v, name));
  }

  function addressValue(text, address) {
    return address === "i64" ? BigInt(text) : Number(text);
  }

  function checkAddress(desc) {
    var address = desc.address === undefined ? "i32" : desc.address;
    if (address !== "i32" && address !== "i64") {
      throw new TypeError("address deve ser 'i32' ou 'i64'");
    }
    return address;
  }

  // ---- Module ------------------------------------------------------
  function Module(bytes) {
    if (!(this instanceof Module)) {
      throw new TypeError("WebAssembly.Module requer 'new'");
    }
    var r = callNative({ op: "compile" }, bytes);
    var meta = JSON.parse(r.json);
    setId(this, {
      kind: "module", id: meta.module,
      imports: meta.imports, exports: meta.exports
    });
  }
  function moduleMeta(m) {
    var meta = (m && (typeof m === "object" || typeof m === "function"))
      ? getId(m) : undefined;
    if (!meta || meta.kind !== "module") {
      throw new TypeError("esperado WebAssembly.Module");
    }
    return meta;
  }
  Module.exports = function (m) {
    return moduleMeta(m).exports.map(function (e) {
      return { name: e.name, kind: e.kind };
    });
  };
  Module.imports = function (m) {
    return moduleMeta(m).imports.map(function (e) {
      return { module: e.module, name: e.name, kind: e.kind };
    });
  };
  Module.customSections = function (m, name) {
    var meta = moduleMeta(m);
    var r = callNative(
      { op: "customSections", module: meta.id, name: String(name) });
    return r.values || [];
  };
  Object.defineProperty(Module.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Module" });

  // ---- Memory ------------------------------------------------------
  function Memory(descriptor) {
    if (!(this instanceof Memory)) {
      throw new TypeError("WebAssembly.Memory requer 'new'");
    }
    if (!descriptor || typeof descriptor !== "object") {
      throw new TypeError("Memory espera descriptor");
    }
    if (descriptor.initial === undefined) {
      throw new TypeError("Memory descriptor exige 'initial'");
    }
    var address = checkAddress(descriptor);
    var req = {
      op: "memoryNew",
      initial: descriptorIndex(descriptor.initial, "initial"),
      shared: !!descriptor.shared,
      address: address
    };
    if (descriptor.maximum !== undefined) {
      req.maximum = descriptorIndex(descriptor.maximum, "maximum");
    }
    var r = callNative(req);
    var meta = JSON.parse(r.json);
    setId(this, { kind: "memory", id: meta.id, address: address });
    if (meta.token) setMemoryToken(this, meta.token);
    memoryCache[meta.id] = this;
  }
  // Token opaco (não-enumerável) p/ structured clone reconhecer
  // Memory shared em qualquer contexto; ver wasm.rs.
  function setMemoryToken(obj, token) {
    Object.defineProperty(obj, "__tg_wasm_memory_token", {
      value: token, configurable: true
    });
  }
  function memoryMeta(m) {
    var meta = m ? getId(m) : undefined;
    if (!meta || meta.kind !== "memory") {
      throw new TypeError("esperado WebAssembly.Memory");
    }
    return meta;
  }
  function memoryObject(id, address, token) {
    if (memoryCache[id]) return memoryCache[id];
    var o = Object.create(Memory.prototype);
    setId(o, { kind: "memory", id: id, address: address || "i32" });
    if (token) setMemoryToken(o, token);
    memoryCache[id] = o;
    return o;
  }
  // Structured clone (hook nativo) reconstrói Memory shared aqui.
  globalObj.__tg_wasm_make_memory = function (id, address, token) {
    return memoryObject(id, address, token);
  };
  Object.defineProperty(Memory.prototype, "buffer", {
    get: function () {
      var meta = memoryMeta(this);
      // Nativo direto: o getter roda em todo updateMemoryViews
      // do glue; JSON+response object por acesso era custo puro.
      if (typeof __tg_wasm_buffer === "function") {
        return __tg_wasm_buffer(meta.id);
      }
      return callNative({ op: "memoryBuffer", id: meta.id }).value;
    },
    enumerable: true, configurable: true
  });
  Memory.prototype.grow = function (delta) {
    var meta = memoryMeta(this);
    var r = callNative({
      op: "memoryGrow", id: meta.id,
      delta: addressIndex(delta, meta.address, "delta")
    });
    return addressValue(JSON.parse(r.json).old, meta.address);
  };
  Object.defineProperty(Memory.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Memory" });

  // ---- Table -------------------------------------------------------
  function Table(descriptor, value) {
    if (!(this instanceof Table)) {
      throw new TypeError("WebAssembly.Table requer 'new'");
    }
    if (!descriptor || typeof descriptor !== "object") {
      throw new TypeError("Table espera descriptor");
    }
    var element = descriptor.element;
    var gcElements = ["anyref", "eqref", "i31ref", "arrayref",
      "structref", "noneref", "noexternref", "nofuncref", "noexnref"];
    if (element !== "funcref" && element !== "anyfunc" &&
        element !== "externref" && gcElements.indexOf(element) < 0) {
      throw new TypeError("Table element desconhecido: " + element);
    }
    if (descriptor.initial === undefined) {
      throw new TypeError("Table descriptor exige 'initial'");
    }
    var address = checkAddress(descriptor);
    var req = {
      op: "tableNew", element: element,
      initial: descriptorIndex(descriptor.initial, "initial"),
      address: address
    };
    if (descriptor.maximum !== undefined) {
      req.maximum = descriptorIndex(descriptor.maximum, "maximum");
    }
    var r = callNative(req, wrapValue(element, value === undefined ? null : value));
    var id = JSON.parse(r.json).id;
    setId(this, { kind: "table", id: id, element: element, address: address });
    tableCache[id] = this;
  }
  function tableMeta(t) {
    var meta = t ? getId(t) : undefined;
    if (!meta || meta.kind !== "table") {
      throw new TypeError("esperado WebAssembly.Table");
    }
    return meta;
  }
  function tableObject(id, element, address) {
    if (tableCache[id]) return tableCache[id];
    var o = Object.create(Table.prototype);
    setId(o, {
      kind: "table", id: id, element: element || "funcref",
      address: address || "i32"
    });
    tableCache[id] = o;
    return o;
  }
  Object.defineProperty(Table.prototype, "length", {
    get: function () {
      var meta = tableMeta(this);
      var r = callNative({ op: "tableLength", id: meta.id });
      return addressValue(JSON.parse(r.json).length, meta.address);
    },
    enumerable: true, configurable: true
  });
  Table.prototype.get = function (index) {
    var meta = tableMeta(this);
    var r = callNative({
      op: "tableGet", id: meta.id,
      index: addressIndex(index, meta.address, "index")
    });
    return unwrapValue(meta.element, r.value);
  };
  Table.prototype.set = function (index, value) {
    var meta = tableMeta(this);
    callNative({
      op: "tableSet", id: meta.id,
      index: addressIndex(index, meta.address, "index")
    }, wrapValue(meta.element, value === undefined ? null : value));
  };
  Table.prototype.grow = function (delta, value) {
    var meta = tableMeta(this);
    var r = callNative({
      op: "tableGrow", id: meta.id,
      delta: addressIndex(delta, meta.address, "delta")
    }, wrapValue(meta.element, value === undefined ? null : value));
    return addressValue(JSON.parse(r.json).old, meta.address);
  };
  Object.defineProperty(Table.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Table" });

  // ---- Global ------------------------------------------------------
  var valueTypes = ["i32", "i64", "f32", "f64", "v128", "funcref",
    "anyfunc", "externref", "exnref", "anyref", "eqref", "i31ref",
    "arrayref", "structref", "noneref", "noexternref", "nofuncref",
    "noexnref"];
  function Global(descriptor, value) {
    if (!(this instanceof Global)) {
      throw new TypeError("WebAssembly.Global requer 'new'");
    }
    if (!descriptor || typeof descriptor !== "object") {
      throw new TypeError("Global espera descriptor");
    }
    if (valueTypes.indexOf(descriptor.value) < 0 ||
        descriptor.value === "exnref") {
      throw new TypeError("Global value desconhecido: " + descriptor.value);
    }
    var r = callNative({
      op: "globalNew", value: descriptor.value,
      mutable: !!descriptor.mutable
    }, wrapValue(descriptor.value, value));
    var id = JSON.parse(r.json).id;
    setId(this, {
      kind: "global", id: id, value: descriptor.value,
      mutable: !!descriptor.mutable
    });
    globalCache[id] = this;
  }
  function globalMeta(g) {
    var meta = g ? getId(g) : undefined;
    if (!meta || meta.kind !== "global") {
      throw new TypeError("esperado WebAssembly.Global");
    }
    return meta;
  }
  function globalObject(id, value, mutable) {
    if (globalCache[id]) return globalCache[id];
    var o = Object.create(Global.prototype);
    setId(o, {
      kind: "global", id: id, value: value, mutable: !!mutable
    });
    globalCache[id] = o;
    return o;
  }
  Object.defineProperty(Global.prototype, "value", {
    get: function () {
      var meta = globalMeta(this);
      var r = callNative({ op: "globalGet", id: meta.id });
      return unwrapValue(meta.value, r.value);
    },
    set: function (v) {
      var meta = globalMeta(this);
      callNative({ op: "globalSet", id: meta.id }, wrapValue(meta.value, v));
    },
    enumerable: true, configurable: true
  });
  Global.prototype.valueOf = function () { return this.value; };
  Object.defineProperty(Global.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Global" });

  // ---- Instance ----------------------------------------------------
  var HOST_PTHREAD_NAMES = {};
  __TG_HOST_PTHREAD_NAMES__.forEach(function (n) {
    HOST_PTHREAD_NAMES[n] = true;
  });

  function instantiateModule(module, importObject) {
    var meta = moduleMeta(module);
    var descriptors = [];
    var rawValues = [];
    meta.imports.forEach(function (imp, i) {
      var modObj = (importObject !== undefined && importObject !== null)
        ? importObject[imp.module] : undefined;
      if (modObj === undefined || modObj === null ||
          (typeof modObj !== "object" && typeof modObj !== "function")) {
        throw new TypeError("WebAssembly.instantiate(): Import #" + i +
          " module=\"" + imp.module +
          "\" error: module is not an object or function");
      }
      var v = modObj[imp.name];
      rawValues.push(undefined);
      if (imp.kind === "function") {
        if (typeof v !== "function") {
          // Import pthread Emscripten ausente: o host fornece a
          // implementação nativa (ou LinkError declarado p/
          // conhecido sem suporte). Desvio declarado da spec,
          // só p/ env.* pthread conhecido; JS fornecido vence.
          if (imp.module === "env" && HOST_PTHREAD_NAMES[imp.name]) {
            descriptors.push({ host: true });
            return;
          }
          throw new TypeError("WebAssembly.instantiate(): Import #" + i +
            " \"" + imp.module + "\" \"" + imp.name +
            "\": function import requires a callable");
        }
        var params = imp.params || [];
        var results = imp.results || [];
        // Export de outro módulo WASM tem assinatura declarada:
        // marca o funcref p/ o nativo conferir params/results
        // contra o tipo do import (LinkError se incompatível).
        var fnMeta = getId(v);
        var wasmFunc = (fnMeta && fnMeta.kind === "function")
          ? fnMeta.id : undefined;
        if (!params.some(isFuncType) && !results.some(isFuncType)) {
          // Direto: nativo chama a função do usuário sem wrapper.
          var directRoot = __tg_wasm_roots.length;
          __tg_wasm_roots.push(v);
          descriptors.push({
            root: directRoot, userRoot: directRoot, direct: true,
            wasmFunc: wasmFunc
          });
          return;
        }
        var wrapper = function (args) {
          var unwrapped = args.map(function (a, j) {
            return unwrapValue(params[j], a);
          });
          var ret = v.apply(undefined, unwrapped);
          var arr;
          if (results.length === 0) arr = [];
          else if (results.length === 1) arr = [ret];
          else {
            if (!Array.isArray(ret)) {
              throw new TypeError(
                "import com múltiplos resultados deve devolver array");
            }
            arr = ret;
          }
          return arr.map(function (a, j) { return wrapValue(results[j], a); });
        };
        var root = __tg_wasm_roots.length;
        __tg_wasm_roots.push(wrapper);
        var userRoot = __tg_wasm_roots.length;
        __tg_wasm_roots.push(v);
        descriptors.push({
          root: root, userRoot: userRoot, wasmFunc: wasmFunc
        });
      } else if (imp.kind === "tag") {
        var tagMeta = (v && (typeof v === "object" ||
          typeof v === "function")) ? getId(v) : undefined;
        if (!tagMeta || tagMeta.kind !== "tag" ||
            tagMeta.tagId === undefined) {
          throw new LinkError("WebAssembly.instantiate(): Import #" + i +
            " \"" + imp.module + "\" \"" + imp.name +
            "\": import type mismatch, esperado tag");
        }
        descriptors.push({ tag: tagMeta.tagId });
      } else if (imp.kind === "memory" || imp.kind === "table" ||
                 imp.kind === "global") {
        var provided = (v && (typeof v === "object" ||
          typeof v === "function")) ? getId(v) : undefined;
        if (provided && provided.kind === imp.kind) {
          descriptors.push({ ref: provided.id });
        } else if (imp.kind === "global" && v !== undefined) {
          rawValues[i] = wrapValue(imp.value, v);
          descriptors.push({});
        } else {
          throw new LinkError("WebAssembly.instantiate(): Import #" + i +
            " \"" + imp.module + "\" \"" + imp.name +
            "\": import type mismatch, esperado " + imp.kind);
        }
      } else {
        throw new LinkError("import kind desconhecido: " + imp.kind);
      }
    });
    var r = callNative(
      { op: "instantiate", module: meta.id, imports: descriptors },
      rawValues);
    var json = JSON.parse(r.json);
    var exportsObj = Object.create(null);
    json.exports.forEach(function (e) {
      var value;
      if (e.kind === "function") {
        value = funcClosure(e.id, e.params || [], e.results || [], e.userRoot);
      } else if (e.kind === "memory") {
        value = memoryObject(e.id, e.address, e.token);
      } else if (e.kind === "table") {
        value = tableObject(e.id, e.element, e.address);
      } else if (e.kind === "global") {
        value = globalObject(e.id, e.value, e.mutable);
      } else if (e.kind === "tag") {
        value = tagObject(e.id, e.parameters || []);
      }
      Object.defineProperty(exportsObj, e.name, {
        value: value, enumerable: true, writable: true, configurable: true
      });
    });
    var instance = Object.create(Instance.prototype);
    setId(instance, { kind: "instance", id: json.instance });
    Object.defineProperty(instance, "exports", {
      value: exportsObj, enumerable: true
    });
    return instance;
  }

  function Instance(module, importObject) {
    if (!(this instanceof Instance)) {
      throw new TypeError("WebAssembly.Instance requer 'new'");
    }
    var instance = instantiateModule(module, importObject);
    setId(this, getId(instance));
    Object.defineProperty(this, "exports", {
      value: instance.exports, enumerable: true
    });
  }
  Object.defineProperty(Instance.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Instance" });

  // ---- API assíncrona ----------------------------------------------
  function compile(bytes) {
    return Promise.resolve().then(function () { return new Module(bytes); });
  }
  function instantiate(source, importObject) {
    return Promise.resolve().then(function () {
      var meta = (source && typeof source === "object")
        ? getId(source) : undefined;
      if (meta && meta.kind === "module") {
        return instantiateModule(source, importObject);
      }
      var module = new Module(source);
      var instance = instantiateModule(module, importObject);
      return { module: module, instance: instance };
    });
  }
  function checkResponse(resp) {
    if (!resp || typeof resp.arrayBuffer !== "function" ||
        !resp.headers || typeof resp.headers.get !== "function") {
      throw new TypeError("instantiateStreaming espera um Response");
    }
    var ct = resp.headers.get("content-type");
    if (!ct || ct.split(";")[0].trim().toLowerCase() !== "application/wasm") {
      throw new TypeError(
        "instantiateStreaming: Content-Type deve ser application/wasm");
    }
    return resp;
  }
  function compileStreaming(source) {
    return Promise.resolve(source)
      .then(checkResponse)
      .then(function (resp) { return resp.arrayBuffer(); })
      .then(function (bytes) { return new Module(bytes); });
  }
  function instantiateStreaming(source, importObject) {
    return Promise.resolve(source)
      .then(checkResponse)
      .then(function (resp) { return resp.arrayBuffer(); })
      .then(function (bytes) {
        var module = new Module(bytes);
        var instance = instantiateModule(module, importObject);
        return { module: module, instance: instance };
      });
  }
  function validate(bytes) {
    var r = callNative({ op: "validate" }, bytes);
    return JSON.parse(r.json).valid;
  }

  // ---- Tag/Exception (EH legado+final no backend JIT) -------------
  // Tag tem identidade registrada no nativo: import casa por
  // identidade, export devolve o mesmo objeto, Exception.is/getArg
  // comparam o objeto. Módulo EH acima dos caps ou TG_WASM_JIT=0
  // segue CompileError declarado.
  function Tag(descriptor) {
    if (!(this instanceof Tag)) {
      throw new TypeError("WebAssembly.Tag requer 'new'");
    }
    var params = (descriptor && descriptor.parameters) || [];
    if (!Array.isArray(params)) {
      throw new TypeError("Tag descriptor exige parameters: []");
    }
    params.forEach(function (ty) {
      if (valueTypes.indexOf(ty) < 0) {
        throw new TypeError("Tag parameter desconhecido: " + ty);
      }
    });
    var r = callNative({ op: "tagNew", parameters: params.slice() }, this);
    var tagId = JSON.parse(r.json).id;
    setId(this, { kind: "tag", parameters: params.slice(), tagId: tagId });
    tagCache[tagId] = this;
  }
  function tagObject(id, parameters) {
    if (tagCache[id]) return tagCache[id];
    var o = Object.create(Tag.prototype);
    setId(o, { kind: "tag", parameters: (parameters || []).slice(), tagId: id });
    tagCache[id] = o;
    callNative({ op: "tagBind", tag: id }, o);
    return o;
  }
  globalObj.__tg_wasm_make_tag = tagObject;
  Object.defineProperty(Tag.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Tag" });
  function WasmException(tag, payload) {
    if (!(this instanceof WasmException)) {
      throw new TypeError("WebAssembly.Exception requer 'new'");
    }
    var meta = tag ? getId(tag) : undefined;
    if (!meta || meta.kind !== "tag") {
      throw new TypeError("Exception espera um WebAssembly.Tag");
    }
    var values = payload === undefined ? [] : payload;
    if (!Array.isArray(values) ||
        values.length !== meta.parameters.length) {
      throw new TypeError(
        "Exception payload deve ter " + meta.parameters.length + " valores");
    }
    setId(this, { kind: "exception", tag: tag, values: values.slice() });
    callNative({ op: "exceptionRegister" }, this);
  }
  WasmException.prototype.is = function (tag) {
    var meta = getId(this);
    return !!meta && meta.kind === "exception" && meta.tag === tag;
  };
  WasmException.prototype.getArg = function (tag, index) {
    var meta = getId(this);
    if (!meta || meta.kind !== "exception" || meta.tag !== tag) {
      throw new TypeError("getArg com tag diferente da exceção");
    }
    return meta.values[index];
  };
  Object.defineProperty(WasmException.prototype, Symbol.toStringTag,
    { value: "WebAssembly.Exception" });

  // ---- Atomics em ArrayBuffer comum (fallback single-thread) -----
  // Memória shared de verdade tem buffer SAB e delega sempre ao
  // Atomics nativo (wait/notify reais entre threads). O fallback
  // plain só cobre ArrayBuffer comum — memória não-shared, onde
  // nenhuma outra thread pode notificar o endereço, então não
  // mascara compartilhamento nenhum: é o glue Emscripten
  // single-thread (Atomics.notify/wait sobre HEAP32 comum).
  // wait plain não bloqueia: "not-equal"/"timed-out".
  (function installAtomicsFallback() {
    var native = globalObj.Atomics;
    if (!native) return;
    function isShared(view) {
      return typeof SharedArrayBuffer !== "undefined" &&
        view && view.buffer instanceof SharedArrayBuffer;
    }
    function wrap(name, plain) {
      var original = native[name];
      if (typeof original !== "function") return;
      try {
        native[name] = function () {
          if (isShared(arguments[0])) {
            return original.apply(native, arguments);
          }
          return plain.apply(null, arguments);
        };
      } catch (e) { /* Atomics congelado: mantém o nativo */ }
    }
    wrap("load", function (view, index) { return view[index]; });
    wrap("store", function (view, index, value) {
      view[index] = value;
      return value;
    });
    wrap("add", function (view, index, value) {
      var old = view[index]; view[index] = old + value; return old;
    });
    wrap("sub", function (view, index, value) {
      var old = view[index]; view[index] = old - value; return old;
    });
    wrap("and", function (view, index, value) {
      var old = view[index]; view[index] = old & value; return old;
    });
    wrap("or", function (view, index, value) {
      var old = view[index]; view[index] = old | value; return old;
    });
    wrap("xor", function (view, index, value) {
      var old = view[index]; view[index] = old ^ value; return old;
    });
    wrap("exchange", function (view, index, value) {
      var old = view[index]; view[index] = value; return old;
    });
    wrap("compareExchange", function (view, index, expected, replacement) {
      var old = view[index];
      if (old === expected) view[index] = replacement;
      return old;
    });
    wrap("notify", function () { return 0; });
    wrap("wait", function (view, index, value) {
      return view[index] !== value ? "not-equal" : "timed-out";
    });
    wrap("waitAsync", function (view, index, value) {
      var result = view[index] !== value ? "not-equal" : "timed-out";
      return { async: false, value: result };
    });
  })();

  var WebAssembly = {
    compile: compile,
    compileStreaming: compileStreaming,
    instantiate: instantiate,
    instantiateStreaming: instantiateStreaming,
    validate: validate,
    Module: Module,
    Instance: Instance,
    Memory: Memory,
    Table: Table,
    Global: Global,
    CompileError: CompileError,
    LinkError: LinkError,
    RuntimeError: RuntimeError,
    Tag: Tag,
    Exception: WasmException
  };
  Object.defineProperty(WebAssembly, Symbol.toStringTag,
    { value: "WebAssembly" });
  Object.defineProperty(globalObj, "WebAssembly", {
    value: WebAssembly, writable: true, configurable: true,
    enumerable: false
  });
})();
"##;

// ---------------------------------------------------------------------------
// Testes (módulos WASM hand-encoded; sem fixture binária externa)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Encoder mínimo de binário WASM --------------------------------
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
                break;
            }
        }
        out
    }

    fn leb_s(mut value: i64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            let sign = byte & 0x40 != 0;
            if (value == 0 && !sign) || (value == -1 && sign) {
                out.push(byte);
                break;
            }
            byte |= 0x80;
            out.push(byte);
        }
        out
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

    const I32: u8 = 0x7f;
    const I64: u8 = 0x7e;
    const F64: u8 = 0x7c;
    const FUNCREF: u8 = 0x70;
    const EXTERNREF: u8 = 0x6f;
    const EXNREF: u8 = 0x69;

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
        body.push(0x0b); // end
        let mut out = leb_u(body.len() as u64);
        out.extend(body);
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

    /// Módulo rico: imports JS, memória/tabela/global exportados,
    /// SIMD, bulk-memory, multi-value, funcref/externref, traps.
    /// Índices de função: 0=hostAdd(import), 1=add, 2=fib, 3=div,
    /// 4=boom, 5=spin, 6=swap, 7=add64, 8=mulF, 9=callHost,
    /// 10=load8, 11=store8, 12=memGrow, 13=inc, 14=callIndirect,
    /// 15=idExtern, 16=getAddRef, 17=apply, 18=simdLane, 19=fillMem,
    /// 20=sumTo (loop), 21=hostVoidCall(import env.hostVoid é 22? não:
    /// ver imports abaixo).
    fn rich_module() -> Vec<u8> {
        // Tipos: 0:(i32,i32)->i32 1:(i32)->i32 2:()->() 3:(i32,i32)->(i32,i32)
        // 4:(i64,i64)->i64 5:(f64,f64)->f64 6:(externref)->externref
        // 7:()->funcref 8:(funcref,i32,i32)->i32 9:()->i32
        // 10:(i32,i32,i32)->i32
        let types = section(
            1,
            &vec_of(&[
                func_type(&[I32, I32], &[I32]),
                func_type(&[I32], &[I32]),
                func_type(&[], &[]),
                func_type(&[I32, I32], &[I32, I32]),
                func_type(&[I64, I64], &[I64]),
                func_type(&[F64, F64], &[F64]),
                func_type(&[EXTERNREF], &[EXTERNREF]),
                func_type(&[], &[FUNCREF]),
                func_type(&[FUNCREF, I32, I32], &[I32]),
                func_type(&[], &[I32]),
                func_type(&[I32, I32, I32], &[I32]),
            ]),
        );
        // Imports: env.hostAdd tipo0, env.hostVoid tipo2.
        let imports = section(
            2,
            &vec_of(&[
                import_entry("env", "hostAdd", 0, &[0]),
                import_entry("env", "hostVoid", 0, &[2]),
            ]),
        );
        // Funções definidas (índices 2..): tipos por função.
        // 2 add(0) 3 fib(1) 4 div(0) 5 boom(2) 6 spin(2) 7 swap(3)
        // 8 add64(4) 9 mulF(5) 10 callHost(0) 11 load8(1) 12 store8(0)
        // 13 memGrow(1) 14 inc(9) 15 callIndirect(10) 16 idExtern(6)
        // 17 getAddRef(7) 18 apply(8) 19 simdLane(9) 20 fillMem(10)
        // 21 sumTo(1) 22 callHostVoid(2)
        let funcs = section(
            3,
            &vec_of(&[
                vec![0],
                vec![1],
                vec![0],
                vec![2],
                vec![2],
                vec![3],
                vec![4],
                vec![5],
                vec![0],
                vec![1],
                vec![0],
                vec![1],
                vec![9],
                vec![10],
                vec![6],
                vec![7],
                vec![9],
                vec![10],
                vec![1],
                vec![2],
                vec![1],
            ]),
        );
        // Tabela funcref min 2 max 4; memória min 1 max 512.
        let tables = section(4, &vec_of(&[vec![FUNCREF, 0x01, 2, 4]]));
        let memories = section(5, &vec_of(&[vec![0x01, 1, 0x80, 0x04]]));
        // Global mut i32 = 10.
        let mut global_init = vec![I32, 0x01, 0x41];
        global_init.extend(leb_s(10));
        global_init.push(0x0b);
        let globals = section(6, &vec_of(&[global_init]));
        let exports = section(
            7,
            &vec_of(&[
                export_entry("add", 0, 2),
                export_entry("fib", 0, 3),
                export_entry("div", 0, 4),
                export_entry("boom", 0, 5),
                export_entry("spin", 0, 6),
                export_entry("swap", 0, 7),
                export_entry("add64", 0, 8),
                export_entry("mulF", 0, 9),
                export_entry("callHost", 0, 10),
                export_entry("load8", 0, 11),
                export_entry("store8", 0, 12),
                export_entry("memGrow", 0, 13),
                export_entry("inc", 0, 14),
                export_entry("callIndirect", 0, 15),
                export_entry("idExtern", 0, 16),
                export_entry("getAddRef", 0, 17),
                export_entry("simdLane", 0, 18),
                export_entry("fillMem", 0, 19),
                export_entry("sumTo", 0, 20),
                export_entry("callHostVoid", 0, 21),
                export_entry("recurse", 0, 22),
                export_entry("hostAdd", 0, 0),
                export_entry("memory", 2, 0),
                export_entry("table", 1, 0),
                export_entry("g", 3, 0),
            ]),
        );
        // Elem ativo: table[0] = add (func 2). Declarativo p/ ref.func.
        let mut elem_active = vec![0x00, 0x41, 0x00, 0x0b];
        elem_active.extend(vec_of(&[vec![2]]));
        let elem_decl = vec![0x03, 0x00, 0x01, 2];
        let elems = section(9, &vec_of(&[elem_active, elem_decl]));
        // Data ativo em 100: "hello".
        let mut data = vec![0x00, 0x41];
        data.extend(leb_s(100));
        data.push(0x0b);
        data.extend(leb_u(5));
        data.extend_from_slice(b"hello");
        let datas = section(11, &vec_of(&[data]));

        let bodies: Vec<Vec<u8>> = vec![
            // add
            func_body(&[], &[0x20, 0, 0x20, 1, 0x6a]),
            // fib: if n<2 { n } else { fib(n-1)+fib(n-2) }
            func_body(
                &[],
                &[
                    0x20, 0, 0x41, 2, 0x48, // n<2
                    0x04, I32, // if (result i32)
                    0x20, 0,    // n
                    0x05, // else
                    0x20, 0, 0x41, 1, 0x6b, 0x10, 3, // fib(n-1)
                    0x20, 0, 0x41, 2, 0x6b, 0x10, 3, // fib(n-2)
                    0x6a, 0x0b,
                ],
            ),
            // div
            func_body(&[], &[0x20, 0, 0x20, 1, 0x6d]),
            // boom
            func_body(&[], &[0x00]),
            // spin: loop { br 0 }
            func_body(&[], &[0x03, 0x40, 0x0c, 0x00, 0x0b]),
            // swap
            func_body(&[], &[0x20, 1, 0x20, 0]),
            // add64
            func_body(&[], &[0x20, 0, 0x20, 1, 0x7c]),
            // mulF
            func_body(&[], &[0x20, 0, 0x20, 1, 0xa2]),
            // callHost
            func_body(&[], &[0x20, 0, 0x20, 1, 0x10, 0]),
            // load8: i32.load8_u align0 offset0
            func_body(&[], &[0x20, 0, 0x2c, 0x00, 0x00]),
            // store8: i32.store8; retorna valor
            func_body(&[], &[0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00, 0x20, 1]),
            // memGrow
            func_body(&[], &[0x20, 0, 0x40, 0x00]),
            // inc: g += 1; return g
            func_body(&[], &[0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00, 0x23, 0x00]),
            // callIndirect(a,b,idx): call_indirect tipo0 tabela0
            func_body(&[], &[0x20, 0, 0x20, 1, 0x20, 2, 0x11, 0x00, 0x00]),
            // idExtern
            func_body(&[], &[0x20, 0]),
            // getAddRef: ref.func 2
            func_body(&[], &[0xd2, 2]),
            // simdLane: v128.const lanes i32 [10,20,30,40]; extract_lane 2
            {
                let mut code = vec![0xfd, 0x0c];
                for lane in [10i32, 20, 30, 40] {
                    code.extend_from_slice(&lane.to_le_bytes());
                }
                code.extend_from_slice(&[0xfd, 0x1b, 0x02]); // i32x4.extract_lane 2
                func_body(&[], &code)
            },
            // fillMem(dst,val,len): memory.fill; return len
            func_body(&[], &[0x20, 0, 0x20, 1, 0x20, 2, 0xfc, 0x0b, 0x00, 0x20, 2]),
            // sumTo(n): acc=0;i=1; loop { if i>n break; acc+=i; i+=1 } acc
            func_body(
                &[(2, I32)],
                &[
                    0x41, 0x00, 0x21, 0x01, // acc=0 (local1)
                    0x41, 0x01, 0x21, 0x02, // i=1 (local2)
                    0x02, 0x40, // block
                    0x03, 0x40, // loop
                    0x20, 0x02, 0x20, 0x00, 0x4a, // i>n
                    0x0d, 0x01, // br_if 1 (sai do bloco)
                    0x20, 0x01, 0x20, 0x02, 0x6a, 0x21, 0x01, 0x20, 0x02, 0x41, 0x01, 0x6a, 0x21,
                    0x02, 0x0c, 0x00, // br loop
                    0x0b, 0x0b, 0x20, 0x01,
                ],
            ),
            // callHostVoid
            func_body(&[], &[0x10, 1]),
            // recurse(n) = recurse(n + 1)
            func_body(&[], &[0x20, 0, 0x41, 0x01, 0x6a, 0x10, 22]),
        ];
        let code = section(10, &vec_of(&bodies));
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(tables);
        module.extend(memories);
        module.extend(globals);
        module.extend(exports);
        module.extend(elems);
        module.extend(code);
        module.extend(datas);
        module
    }

    fn bytes_js(bytes: &[u8]) -> String {
        let list: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
        format!("new Uint8Array([{}])", list.join(","))
    }

    fn context_with_wasm() -> Context {
        let mut ctx = Context::default();
        install_webassembly(&mut ctx).expect("instalar WebAssembly");
        ctx
    }

    fn eval_string(ctx: &mut Context, script: &str) -> String {
        let value = ctx
            .eval(Source::from_bytes(script.as_bytes()))
            .unwrap_or_else(|e| panic!("eval falhou: {e}\nscript: {script}"));
        ctx.run_jobs();
        match &value {
            JsValue::String(text) => text.to_std_string_lossy(),
            other => other.display().to_string(),
        }
    }

    /// Script que guarda o resultado (sync ou Promise) em
    /// `globalThis.__result` como string.
    fn run_result(ctx: &mut Context, script: &str) -> String {
        let wrapped = format!("globalThis.__result = 'pendente';\n{script}");
        ctx.eval(Source::from_bytes(wrapped.as_bytes()))
            .unwrap_or_else(|e| panic!("eval falhou: {e}\nscript: {script}"));
        ctx.run_jobs();
        eval_string(ctx, "String(globalThis.__result)")
    }

    fn rich_instance_script(extra: &str) -> String {
        format!(
            "var bytes = {};\n\
             var module = new WebAssembly.Module(bytes);\n\
             var instance = new WebAssembly.Instance(module, {{\n\
               env: {{\n\
                 hostAdd: function (a, b) {{ return a * 100 + b; }},\n\
                 hostVoid: function () {{ globalThis.__hostVoid = \
                   (globalThis.__hostVoid || 0) + 1; }}\n\
               }}\n\
             }});\n\
             var ex = instance.exports;\n{extra}",
            bytes_js(&rich_module())
        )
    }

    #[test]
    fn compile_instantiate_e_chamadas_basicas() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "[
                   ex.add(20, 22),
                   ex.fib(15),
                   ex.swap(1, 2).join(','),
                   String(ex.add64(9007199254740993n, 7n)),
                   ex.mulF(2.5, 4),
                   ex.callHost(3, 4),
                   ex.inc(), ex.inc(), ex.g.value,
                   ex.simdLane(),
                   ex.sumTo(100),
                   ex.add.length
                 ].join('|')",
            ),
        );
        assert_eq!(out, "42|610|2,1|9007199254741000|10|304|11|12|12|30|5050|2");
    }

    #[test]
    fn memoria_buffer_sync_grow_e_bulk() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "var heap = new Uint8Array(ex.memory.buffer);
                 var hello = String.fromCharCode(heap[100], heap[101],
                   heap[102], heap[103], heap[104]);
                 ex.store8(200, 65);
                 var afterStore = heap[200];
                 heap[201] = 66;
                 var jsWriteSeenByWasm = ex.load8(201);
                 ex.fillMem(300, 67, 4);
                 var filled = heap[300] + heap[303];
                 var oldBuffer = ex.memory.buffer;
                 var oldPages = ex.memGrow(1);
                 var detached = oldBuffer.byteLength;
                 var newLen = ex.memory.buffer.byteLength;
                 var heap2 = new Uint8Array(ex.memory.buffer);
                 var kept = heap2[100];
                 [hello, afterStore, jsWriteSeenByWasm, filled,
                  oldPages, detached, newLen, kept].join('|')",
            ),
        );
        assert_eq!(out, "hello|65|66|134|1|0|131072|104");
    }

    #[test]
    fn tabela_global_funcref_externref() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "var viaTable = ex.callIndirect(10, 5, 0);
                 var sameFunc = ex.table.get(0) === ex.add;
                 var refSame = ex.getAddRef() === ex.add;
                 var applied = ex.table.get(0)(30, 12);
                 var obj = { tag: 'extern' };
                 var externSame = ex.idExtern(obj) === obj;
                 var externNull = String(ex.idExtern(null));
                 ex.table.set(1, ex.add);
                 var viaSet = ex.callIndirect(1, 2, 1);
                 var tableLen = ex.table.length;
                 ex.table.grow(1);
                 var tableLen2 = ex.table.length;
                 ex.g.value = 99;
                 var gAfterSet = ex.inc();
                 [viaTable, sameFunc, refSame, applied, externSame,
                  externNull, viaSet, tableLen, tableLen2,
                  gAfterSet].join('|')",
            ),
        );
        assert_eq!(out, "15|true|true|42|true|null|3|2|3|100");
    }

    #[test]
    fn construtores_memory_table_global() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            "var mem = new WebAssembly.Memory({ initial: 1, maximum: 2 });
             var view = new Uint8Array(mem.buffer);
             view[0] = 7;
             var old = mem.grow(1);
             var len = mem.buffer.byteLength;
             var kept = new Uint8Array(mem.buffer)[0];
             var tab = new WebAssembly.Table(
               { element: 'externref', initial: 2 });
             var obj = {};
             tab.set(1, obj);
             var same = tab.get(1) === obj;
             var glob = new WebAssembly.Global(
               { value: 'i64', mutable: true }, 41n);
             glob.value = glob.value + 1n;
             var immutable = new WebAssembly.Global({ value: 'i32' }, 5);
             var immutableError = '';
             try { immutable.value = 6; } catch (e) {
               immutableError = e.name;
             }
             var sharedError = '';
             try {
               var sharedMem = new WebAssembly.Memory(
                 { initial: 1, maximum: 1, shared: true });
               sharedError = 'ok:' + sharedMem.buffer.byteLength;
             } catch (e) { sharedError = e.name; }
             [old, len, kept, same, String(glob.value), immutable.value,
              immutableError, sharedError].join('|')",
        );
        assert_eq!(out, "1|131072|7|true|42|5|TypeError|ok:65536");
    }

    #[test]
    fn traps_e_erros_da_spec() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "function errName(fn) {
                   try { fn(); return 'sem-erro'; }
                   catch (e) { return e.name + ':' +
                     (e instanceof WebAssembly.RuntimeError); }
                 }
                 [errName(function () { ex.div(1, 0); }),
                  errName(function () { ex.boom(); }),
                  errName(function () { ex.load8(999999); }),
                  errName(function () { ex.callIndirect(1, 2, 1); })
                 ].join('|')",
            ),
        );
        assert_eq!(
            out,
            "RuntimeError:true|RuntimeError:true|RuntimeError:true|\
             RuntimeError:true"
        );
    }

    #[test]
    fn validate_compile_error_e_meta() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var bytes = {};
             var valid = WebAssembly.validate(bytes);
             var invalid = WebAssembly.validate(
               new Uint8Array([0, 97, 115, 109, 2, 0, 0, 0]));
             var compileErr = '';
             try {{ new WebAssembly.Module(new Uint8Array([1, 2, 3])); }}
             catch (e) {{
               compileErr = e.name + ':' +
                 (e instanceof WebAssembly.CompileError);
             }}
             var module = new WebAssembly.Module(bytes);
             var imports = WebAssembly.Module.imports(module)
               .map(function (i) {{
                 return i.module + '.' + i.name + ':' + i.kind;
               }}).join(',');
             var exports = WebAssembly.Module.exports(module)
               .map(function (e) {{ return e.name + ':' + e.kind; }})
               .join(',');
             [valid, invalid, compileErr, imports,
              exports.indexOf('add:function') >= 0,
              exports.indexOf('memory:memory') >= 0].join('|')",
            bytes_js(&rich_module())
        );
        let out = eval_string(&mut ctx, &script);
        assert_eq!(
            out,
            "true|false|CompileError:true|\
             env.hostAdd:function,env.hostVoid:function|true|true"
        );
    }

    #[test]
    fn custom_sections() {
        // Módulo mínimo + seção custom "greeting" = "ola".
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let mut custom = name("greeting");
        custom.extend_from_slice(b"ola");
        module.extend(section(0, &custom));
        module.extend(section(1, &vec_of(&[func_type(&[], &[I32])])));
        module.extend(section(3, &vec_of(&[vec![0]])));
        module.extend(section(7, &vec_of(&[export_entry("answer", 0, 0)])));
        module.extend(section(10, &vec_of(&[func_body(&[], &[0x41, 42])])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var module = new WebAssembly.Module({});
             var sections = WebAssembly.Module.customSections(
               module, 'greeting');
             var text = String.fromCharCode.apply(null,
               Array.from(new Uint8Array(sections[0])));
             var instance = new WebAssembly.Instance(module);
             [sections.length, text, instance.exports.answer()].join('|')",
            bytes_js(&module)
        );
        assert_eq!(eval_string(&mut ctx, &script), "1|ola|42");
    }

    #[test]
    fn api_assincrona_e_streaming() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var bytes = {};
             var imports = {{ env: {{
               hostAdd: function (a, b) {{ return a + b; }},
               hostVoid: function () {{}}
             }} }};
             WebAssembly.instantiate(bytes, imports)
               .then(function (result) {{
                 var a = result.instance.exports.add(1, 2);
                 var resp = {{
                   headers: {{ get: function () {{
                     return 'application/wasm'; }} }},
                   arrayBuffer: function () {{
                     return Promise.resolve(bytes.buffer); }}
                 }};
                 return WebAssembly.instantiateStreaming(resp, imports)
                   .then(function (r2) {{
                     return a + '|' + r2.instance.exports.fib(10);
                   }});
               }})
               .then(function (v) {{ globalThis.__result = v; }})
               .catch(function (e) {{
                 globalThis.__result = 'erro:' + e.name + ':' + e.message;
               }});",
            bytes_js(&rich_module())
        );
        assert_eq!(run_result(&mut ctx, &script), "3|55");

        // Content-Type errado rejeita com TypeError.
        let script2 = format!(
            "var bytes = {};
             var resp = {{
               headers: {{ get: function () {{ return 'text/html'; }} }},
               arrayBuffer: function () {{
                 return Promise.resolve(bytes.buffer); }}
             }};
             WebAssembly.instantiateStreaming(resp, {{}})
               .then(function () {{ globalThis.__result = 'sem-erro'; }})
               .catch(function (e) {{ globalThis.__result = e.name; }});",
            bytes_js(&rich_module())
        );
        assert_eq!(run_result(&mut ctx, &script2), "TypeError");
    }

    #[test]
    fn imports_ausentes_tipo_errado_e_excecao() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var module = new WebAssembly.Module({});
             function errName(fn) {{
               try {{ fn(); return 'sem-erro'; }}
               catch (e) {{ return e.name; }}
             }}
             var missing = errName(function () {{
               new WebAssembly.Instance(module, {{}});
             }});
             var notCallable = errName(function () {{
               new WebAssembly.Instance(module,
                 {{ env: {{ hostAdd: 42, hostVoid: function () {{}} }} }});
             }});
             var sentinel = new Error('sentinela');
             var instance = new WebAssembly.Instance(module, {{ env: {{
               hostAdd: function () {{ throw sentinel; }},
               hostVoid: function () {{}}
             }} }});
             var identity = '';
             try {{ instance.exports.callHost(1, 2); }}
             catch (e) {{ identity = String(e === sentinel); }}
             [missing, notCallable, identity].join('|')",
            bytes_js(&rich_module())
        );
        assert_eq!(eval_string(&mut ctx, &script), "TypeError|TypeError|true");
    }

    #[test]
    fn reentrancia_import_chama_export() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var module = new WebAssembly.Module({});
             var instance;
             instance = new WebAssembly.Instance(module, {{ env: {{
               hostAdd: function (a, b) {{
                 return instance.exports.add(a, b) * 10;
               }},
               hostVoid: function () {{}}
             }} }});
             String(instance.exports.callHost(2, 3))",
            bytes_js(&rich_module())
        );
        assert_eq!(eval_string(&mut ctx, &script), "50");
    }

    #[test]
    fn loop_infinito_morre_no_deadline() {
        let mut ctx = Context::default();
        let limits = WasmLimits {
            call_deadline: Duration::from_millis(300),
            fuel_chunk: 1_000_000,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar com limites");
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "try { ex.spin(); 'sem-erro'; }
                 catch (e) { e.name; }",
            ),
        );
        assert_eq!(out, "RuntimeError");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "deadline não conteve o loop: {:?}",
            started.elapsed()
        );
    }

    /// Módulo com start pura (incrementa global) e start que chama
    /// import, p/ provar o limite declarado.
    fn start_module(call_import: bool) -> Vec<u8> {
        let types = section(1, &vec_of(&[func_type(&[], &[]), func_type(&[], &[I32])]));
        let imports = section(2, &vec_of(&[import_entry("env", "onStart", 0, &[0])]));
        let funcs = section(3, &vec_of(&[vec![0], vec![1]]));
        let mut global_init = vec![I32, 0x01, 0x41, 0x00, 0x0b];
        let globals = section(6, &vec_of(&[std::mem::take(&mut global_init)]));
        let exports = section(
            7,
            &vec_of(&[export_entry("get", 0, 2), export_entry("g", 3, 0)]),
        );
        let start = section(8, &[1]);
        let start_body = if call_import {
            func_body(&[], &[0x10, 0x00])
        } else {
            func_body(&[], &[0x23, 0x00, 0x41, 0x01, 0x6a, 0x24, 0x00])
        };
        let code = section(10, &vec_of(&[start_body, func_body(&[], &[0x23, 0x00])]));
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(globals);
        module.extend(exports);
        module.extend(start);
        module.extend(code);
        module
    }

    #[test]
    fn start_pura_roda_e_start_com_import_e_declarada() {
        let mut ctx = context_with_wasm();
        let pure = format!(
            "var instance = new WebAssembly.Instance(
               new WebAssembly.Module({}),
               {{ env: {{ onStart: function () {{}} }} }});
             String(instance.exports.get())",
            bytes_js(&start_module(false))
        );
        assert_eq!(eval_string(&mut ctx, &pure), "1");

        let with_import = format!(
            "try {{
               new WebAssembly.Instance(
                 new WebAssembly.Module({}),
                 {{ env: {{ onStart: function () {{}} }} }});
               'sem-erro';
             }} catch (e) {{ e.name; }}",
            bytes_js(&start_module(true))
        );
        assert_eq!(eval_string(&mut ctx, &with_import), "RuntimeError");
    }

    /// Módulo threads: memória shared + atômicos variados.
    fn atomic_module() -> Vec<u8> {
        // Tipos: 0:(i32)->i32 1:(i32,i32)->i32 2:()->i32
        // 3:(i32,i32,i32)->i32 4:(i32,i64)->i64
        let types = section(
            1,
            &vec_of(&[
                func_type(&[I32], &[I32]),
                func_type(&[I32, I32], &[I32]),
                func_type(&[], &[I32]),
                func_type(&[I32, I32, I32], &[I32]),
                func_type(&[I32, I64], &[I64]),
            ]),
        );
        // inc, load, store, cmpxchg, xchg, add8, wait32, notify,
        // fence42, xor, add64
        let funcs = section(
            3,
            &vec_of(&[
                vec![0],
                vec![0],
                vec![1],
                vec![3],
                vec![1],
                vec![1],
                vec![1],
                vec![0],
                vec![2],
                vec![1],
                vec![4],
            ]),
        );
        // Memória shared min 1 max 1 (flags 0x03).
        let memories = section(5, &vec_of(&[vec![0x03, 1, 1]]));
        let exports = section(
            7,
            &vec_of(&[
                export_entry("inc", 0, 0),
                export_entry("load", 0, 1),
                export_entry("store", 0, 2),
                export_entry("cmpxchg", 0, 3),
                export_entry("xchg", 0, 4),
                export_entry("add8", 0, 5),
                export_entry("wait32", 0, 6),
                export_entry("notify", 0, 7),
                export_entry("fence42", 0, 8),
                export_entry("xor", 0, 9),
                export_entry("add64", 0, 10),
                export_entry("memory", 2, 0),
            ]),
        );
        let bodies = vec![
            // inc: rmw.add 1
            func_body(&[], &[0x20, 0, 0x41, 1, 0xfe, 0x1e, 0x02, 0x00]),
            // load
            func_body(&[], &[0x20, 0, 0xfe, 0x10, 0x02, 0x00]),
            // store; retorna valor
            func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x17, 0x02, 0x00, 0x20, 1]),
            // cmpxchg
            func_body(&[], &[0x20, 0, 0x20, 1, 0x20, 2, 0xfe, 0x48, 0x02, 0x00]),
            // xchg
            func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x41, 0x02, 0x00]),
            // add8_u
            func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x20, 0x00, 0x00]),
            // wait32(addr, expected, timeout=-1)
            func_body(&[], &[0x20, 0, 0x20, 1, 0x42, 0x7f, 0xfe, 0x01, 0x02, 0x00]),
            // notify(addr, 1)
            func_body(&[], &[0x20, 0, 0x41, 1, 0xfe, 0x00, 0x02, 0x00]),
            // fence; 42
            func_body(&[], &[0xfe, 0x03, 0x00, 0x41, 42]),
            // xor
            func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x3a, 0x02, 0x00]),
            // i64 rmw.add
            func_body(&[], &[0x20, 0, 0x20, 1, 0xfe, 0x1f, 0x03, 0x00]),
        ];
        let code = section(10, &vec_of(&bodies));
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(funcs);
        module.extend(memories);
        module.extend(exports);
        module.extend(code);
        module
    }

    #[test]
    fn threads_shared_jit_wait_main_trapa() {
        let translated =
            translate_threads_module(&atomic_module()).expect("tradução deveria aplicar");
        assert!(
            !translated.windows(2).any(|w| w == [0xfe, 0x1e]),
            "atômico restou no traduzido"
        );
        let mut ctx = context_with_wasm();
        let script = format!(
            "var bytes = {};
             var valid = WebAssembly.validate(bytes);
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module(bytes), {{}});
             var ex = inst.exports;
             var out = [valid,
               ex.store(0, 10), ex.inc(0), ex.load(0),
               ex.cmpxchg(0, 11, 99), ex.load(0),
               ex.cmpxchg(0, 11, 5), ex.load(0),
               ex.xchg(0, 7), ex.load(0),
               ex.add8(1, 1), ex.load(0),
               ex.xor(0, 0xff), ex.load(0),
               ex.notify(0), ex.fence42(),
               String(ex.add64(8, 100n)), String(ex.add64(8, 1n)),
               ex.memory.buffer.byteLength,
               ex.memory.buffer instanceof SharedArrayBuffer,
               ex.memory.buffer === ex.memory.buffer,
               crossOriginIsolated];
             // wait na main trapa sempre (igual ou não), como
             // Atomics.wait lança TypeError na main.
             try {{ ex.wait32(0, 12345); out.push('sem-trap'); }}
             catch (e) {{ out.push(e.name); }}
             try {{ ex.wait32(0, ex.load(0)); out.push('sem-trap'); }}
             catch (e) {{ out.push(e.name); }}
             var heap = new Int32Array(ex.memory.buffer);
             Atomics.store(heap, 4, 1234);
             out.push(ex.load(16));
             ex.store(20, 4321);
             out.push(Atomics.load(heap, 5));
             try {{ ex.load(2); out.push('sem-trap'); }}
             catch (e) {{ out.push(e.name); }}
             out.join('|')",
            bytes_js(&atomic_module())
        );
        // store=10, inc devolve 10 e vira 11, cmpxchg acerta 11->99,
        // erra com expected 11 (devolve 99), xchg 99->7,
        // add8 em addr1: 0->1 (load=7+256=263), xor 0xff: 263^255=504,
        // wait difere=1, wait igual=2, notify=0, fence=42,
        // add64 devolve 0 depois 100, desalinhado trap.
        assert_eq!(
            eval_string(&mut ctx, &script),
            "true|10|10|11|11|99|99|99|99|7|0|263|263|504|0|42|0|100|\
             65536|true|true|true|RuntimeError|RuntimeError|1234|4321|RuntimeError"
        );
    }

    #[test]
    fn memoria_shared_importada_e_atomics_js() {
        // Importa memória shared e faz rmw.add nela.
        let types = section(1, &vec_of(&[func_type(&[I32], &[I32])]));
        let imports = section(2, &vec_of(&[import_entry("env", "mem", 2, &[0x03, 1, 1])]));
        let funcs = section(3, &vec_of(&[vec![0]]));
        let exports = section(7, &vec_of(&[export_entry("inc", 0, 0)]));
        let code = section(
            10,
            &vec_of(&[func_body(&[], &[0x20, 0, 0x41, 1, 0xfe, 0x1e, 0x02, 0x00])]),
        );
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(exports);
        module.extend(code);
        let mut ctx = context_with_wasm();
        let script = format!(
            "var mem = new WebAssembly.Memory(
               {{ initial: 1, maximum: 1, shared: true }});
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{ mem: mem }} }});
             var heap = new Int32Array(mem.buffer);
             var a = inst.exports.inc(0);
             var b = Atomics.add(heap, 0, 5);
             var c = Atomics.load(heap, 0);
             var d;
             try {{ d = Atomics.wait(heap, 0, 999); }}
             catch (err) {{ d = err.name; }}
             var e = Atomics.notify(heap, 0, 1);
             var mismatch;
             try {{
               new WebAssembly.Instance(new WebAssembly.Module({bytes2}),
                 {{ env: {{ mem: new WebAssembly.Memory({{ initial: 1, maximum: 1 }}) }} }});
               mismatch = 'sem-erro';
             }} catch (err) {{ mismatch = err.name; }}
             [a, b, c, d, e, mem.buffer instanceof SharedArrayBuffer,
              mem.buffer === mem.buffer, mismatch].join('|')",
            bytes_js(&module),
            bytes2 = bytes_js(&module)
        );
        // Atomics.wait na main = TypeError do Boa (can_block=false);
        // import shared com Memory não-shared = LinkError.
        assert_eq!(
            eval_string(&mut ctx, &script),
            "0|1|6|TypeError|0|true|true|LinkError"
        );
        // shared sem maximum: TypeError (spec).
        let out = eval_string(
            &mut ctx,
            "try { new WebAssembly.Memory({ initial: 1, shared: true }); 'sem-erro'; }              catch (e) { e.name; }",
        );
        assert_eq!(out, "TypeError");
    }

    /// Grow compartilhado: JS `Memory.grow`, `memory.grow` WASM e
    /// `SharedArrayBuffer.grow` publicam o mesmo comprimento, sem
    /// detach nem troca do objeto buffer; além do maximum é
    /// RangeError nos dois lados.
    #[test]
    fn memoria_shared_grow_compartilhado() {
        // Importa env.mem shared (min 1, max 3): size/grow/inc.
        let types = section(
            1,
            &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[I32])]),
        );
        let imports = section(2, &vec_of(&[import_entry("env", "mem", 2, &[0x03, 1, 3])]));
        let funcs = section(3, &vec_of(&[vec![0], vec![1], vec![1]]));
        let exports = section(
            7,
            &vec_of(&[
                export_entry("size", 0, 0),
                export_entry("grow", 0, 1),
                export_entry("inc", 0, 2),
                export_entry("mem", 2, 0),
            ]),
        );
        let code = section(
            10,
            &vec_of(&[
                func_body(&[], &[0x3f, 0x00]),
                func_body(&[], &[0x20, 0, 0x40, 0x00]),
                func_body(&[], &[0x20, 0, 0x41, 1, 0xfe, 0x1e, 0x02, 0x00]),
            ]),
        );
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(exports);
        module.extend(code);
        let mut ctx = context_with_wasm();
        let script = format!(
            "var mem = new WebAssembly.Memory(
               {{ initial: 1, maximum: 3, shared: true }});
             var buf = mem.buffer;
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{ mem: mem }} }});
             var ex = inst.exports;
             var out = [ex.mem === mem, ex.size(), mem.grow(1),
               mem.buffer === buf, buf.byteLength, ex.size(), ex.grow(1),
               mem.buffer === buf, buf.byteLength, ex.size()];
             try {{ mem.grow(1); out.push('sem-erro'); }}
             catch (e) {{ out.push(e.name); }}
             try {{ buf.grow(4 * 65536); out.push('sem-erro'); }}
             catch (e) {{ out.push(e.name); }}
             out.push(ex.inc(0), Atomics.load(new Int32Array(buf), 0));
             out.join('|')",
            bytes_js(&module)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "true|1|1|true|131072|2|2|true|196608|3|RangeError|RangeError|0|1"
        );
    }

    /// Módulo shared com `TG_WASM_JIT=0`: executa no
    /// interpretador (Phase 2d) — memória shared real (SAB),
    /// atômicos, wait/notify honestos; nunca tradução
    /// single-thread silenciosa. Subprocesso (env não vaza).
    #[test]
    fn modulo_shared_sem_jit_interpretador() {
        if std::env::var_os("TG_TEST_JIT0_CHILD").is_some() {
            assert_eq!(std::env::var("TG_WASM_JIT").as_deref(), Ok("0"));
            let mut ctx = context_with_wasm();
            let script = format!(
                "var bytes = {bytes};
                 var out = [WebAssembly.validate(bytes)];
                 var ex = new WebAssembly.Instance(
                   new WebAssembly.Module(bytes), {{}}).exports;
                 out.push(ex.memory.buffer instanceof SharedArrayBuffer);
                 out.push(ex.store(0, 41), ex.inc(0), ex.load(0));
                 Atomics.store(new Int32Array(ex.memory.buffer), 1, 7);
                 out.push(ex.load(4), ex.cmpxchg(0, 42, 100), ex.load(0));
                 out.push(ex.notify(0), ex.fence42());
                 // wait shared na main trapa sempre (igual ou
                 // não), mesma semântica do JIT.
                 try {{ ex.wait32(0, 999); out.push('sem-trap'); }}
                 catch (e) {{ out.push(e.name); }}
                 try {{ ex.wait32(0, 100); out.push('sem-trap'); }}
                 catch (e) {{ out.push(e.name); }}
                 out.join('|')",
                bytes = bytes_js(&atomic_module())
            );
            assert_eq!(
                eval_string(&mut ctx, &script),
                "true|true|41|41|42|7|42|100|0|42|RuntimeError|RuntimeError"
            );
            return;
        }
        let exe = std::env::current_exe().expect("exe do teste");
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "wasm::tests::modulo_shared_sem_jit_interpretador",
                "--nocapture",
            ])
            .env("TG_WASM_JIT", "0")
            .env("TG_TEST_JIT0_CHILD", "1")
            .status()
            .expect("subprocesso");
        assert!(status.success(), "filho TG_WASM_JIT=0 falhou: {status}");
    }

    /// Módulo EH final: tag definida (i32) exportada, throw/catch
    /// com payload, catch_ref/throw_ref, não capturada.
    /// Tipos: 0:()->i32 1:(i32)->() 2:()->exnref 3:(exnref)->i32
    fn eh_final_module() -> Vec<u8> {
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                func_type(&[], &[I32]),
                func_type(&[I32], &[]),
                func_type(&[], &[EXNREF]),
                func_type(&[EXNREF], &[I32]),
                func_type(&[], &[I32, EXNREF]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![0], vec![0], vec![2], vec![3]])));
        // Tag section (13): 1 tag, atributo 0, tipo 1.
        m.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("f", 0, 0),
                export_entry("uncaught", 0, 1),
                export_entry("capture", 0, 2),
                export_entry("rethrowIt", 0, 3),
                export_entry("tag", 4, 0),
            ]),
        ));
        let f = func_body(
            &[],
            &[
                0x02, I32, // block (result i32)
                0x1f, I32, 0x01, 0x00, 0x00, 0x00, // try_table catch tag0 label0
                0x41, 42, 0x08, 0x00, // throw
                0x0b, 0x0b,
            ],
        );
        let uncaught = func_body(&[], &[0x41, 0x07, 0x08, 0x00]);
        // catch_ref salta p/ o bloco com payload+exnref (tipo 4).
        let capture = func_body(
            &[(1, EXNREF)],
            &[
                0x02, 0x04, 0x1f, 0x04, 0x01, 0x01, 0x00, 0x00, // catch_ref
                0x41, 0x09, 0x08, 0x00, 0x0b, 0x0b, 0x21, 0x00, 0x1a, 0x20, 0x00,
            ],
        );
        let rethrow_it = func_body(
            &[],
            &[
                0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x20, 0x00, 0x0a, // throw_ref
                0x0b, 0x0b,
            ],
        );
        m.extend(section(10, &vec_of(&[f, uncaught, capture, rethrow_it])));
        m
    }

    #[test]
    fn eh_final_throw_catch_catch_ref_e_nao_capturada() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var bytes = {};
             var valid = WebAssembly.validate(bytes);
             var kinds = WebAssembly.Module.exports(
               new WebAssembly.Module(bytes)).map(function (e) {{
                 return e.name + ':' + e.kind; }}).join(',');
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module(bytes), {{}});
             var ex = inst.exports;
             var uncaught;
             try {{ ex.uncaught(); uncaught = 'sem-erro'; }}
             catch (e) {{
               uncaught = [e instanceof WebAssembly.Exception,
                 e.is(ex.tag), e.getArg(ex.tag, 0)].join(',');
             }}
             var captured = ex.capture();
             var forged, fake;
             try {{ ex.rethrowIt({{}}); forged = 'sem-erro'; }}
             catch (e) {{ forged = e.name; }}
             try {{
               ex.rethrowIt({{ is: function () {{ return true; }},
                 getArg: function () {{ return 1; }} }});
               fake = 'sem-erro';
             }} catch (e) {{ fake = e.name; }}
             var nullTrap;
             try {{ ex.rethrowIt(null); nullTrap = 'sem-erro'; }}
             catch (e) {{ nullTrap = e.name; }}
             [valid, kinds, ex.f(), uncaught,
              captured.is(ex.tag), captured.getArg(ex.tag, 0),
              ex.rethrowIt(captured), forged, fake, nullTrap].join('|')",
            bytes_js(&eh_final_module())
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "true|f:function,uncaught:function,capture:function,\
             rethrowIt:function,tag:tag|42|true,true,7|true|9|9|\
             TypeError|TypeError|RuntimeError"
        );
    }

    #[test]
    fn eh_legado_try_catch_rethrow_delegate_emscripten() {
        // Tipos: 0:()->i32 1:(i32)->() 2:()->()
        // Imports: env.invoke tipo2 (índice func 0),
        // env.__cpp_exception tag tipo1 (índice tag 0).
        // Tag definida tipo1 (índice tag 1) exportada.
        // Funcs definidas: 1 f, 2 rethrowFn, 3 delegateFn,
        // 4 delegateSkip, 5 emscripten.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                func_type(&[], &[I32]),
                func_type(&[I32], &[]),
                func_type(&[], &[]),
            ]),
        ));
        m.extend(section(
            2,
            &vec_of(&[
                import_entry("env", "invoke", 0, &[2]),
                import_entry("env", "__cpp_exception", 4, &[0x00, 0x01]),
            ]),
        ));
        m.extend(section(
            3,
            &vec_of(&[vec![0], vec![0], vec![0], vec![0], vec![0]]),
        ));
        m.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("f", 0, 1),
                export_entry("rethrowFn", 0, 2),
                export_entry("delegateFn", 0, 3),
                export_entry("delegateSkip", 0, 4),
                export_entry("emscripten", 0, 5),
                export_entry("tag", 4, 1),
            ]),
        ));
        // f: try { throw tag1 42 } catch tag1 { payload }
        let f = func_body(&[], &[0x06, I32, 0x41, 42, 0x08, 0x01, 0x07, 0x01, 0x0b]);
        // rethrowFn: try { try { throw 9 } catch { rethrow 0 } } catch {}
        let rethrow_fn = func_body(
            &[],
            &[
                0x06, I32, 0x06, I32, 0x41, 0x09, 0x08, 0x01, 0x07, 0x01, 0x09, 0x00, 0x0b, 0x07,
                0x01, 0x0b,
            ],
        );
        // delegateFn: try { block { try { throw 3 } delegate 1 } }
        //             catch { payload }
        let delegate_fn = func_body(
            &[],
            &[
                0x06, I32, 0x02, 0x40, 0x06, 0x40, 0x41, 0x03, 0x08, 0x01, 0x18, 0x01, 0x0b, 0x41,
                0x00, 0x07, 0x01, 0x0b,
            ],
        );
        // delegateSkip: try outer { try inner { block {
        //   try { throw 3 } delegate 2 } } catch { drop; 111 } }
        //   catch { payload }  -> 3 (pula o catch interno)
        let delegate_skip = func_body(
            &[],
            &[
                0x06, I32, 0x06, I32, 0x02, 0x40, 0x06, 0x40, 0x41, 0x03, 0x08, 0x01, 0x18, 0x02,
                0x0b, 0x41, 0x00, 0x07, 0x01, 0x1a, 0x41, 0xef, 0x00, 0x0b, 0x07, 0x01, 0x0b,
            ],
        );
        // emscripten: try { invoke(); 0 } catch __cpp_exception {}
        let emscripten = func_body(&[], &[0x06, I32, 0x10, 0x00, 0x41, 0x00, 0x07, 0x00, 0x0b]);
        m.extend(section(
            10,
            &vec_of(&[f, rethrow_fn, delegate_fn, delegate_skip, emscripten]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var tag = new WebAssembly.Tag({{ parameters: ['i32'] }});
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{
                 invoke: function () {{
                   throw new WebAssembly.Exception(tag, [123]);
                 }},
                 __cpp_exception: tag
               }} }});
             var ex = inst.exports;
             [ex.f(), ex.rethrowFn(), ex.delegateFn(),
              ex.delegateSkip(), ex.emscripten(),
              ex.tag instanceof WebAssembly.Tag].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "42|9|3|3|123|true");
    }

    #[test]
    fn eh_catch_all_import_js_frames_e_identidade() {
        // Tipos: 0:()->i32 1:(i32)->() 2:()->()
        // Import env.boom tipo2 (func 0). Tag definida tipo1.
        // Funcs: 1 catchAll, 2 catchTagOnly, 3 rethrowJs,
        // 4 inner, 5 middle, 6 outer.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                func_type(&[], &[I32]),
                func_type(&[I32], &[]),
                func_type(&[], &[]),
            ]),
        ));
        m.extend(section(2, &vec_of(&[import_entry("env", "boom", 0, &[2])])));
        m.extend(section(
            3,
            &vec_of(&[vec![0], vec![0], vec![0], vec![2], vec![2], vec![0]]),
        ));
        m.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("catchAll", 0, 1),
                export_entry("catchTagOnly", 0, 2),
                export_entry("rethrowJs", 0, 3),
                export_entry("outer", 0, 6),
                export_entry("tag", 4, 0),
            ]),
        ));
        // catchAll: block { try_table catch_all 0 { boom } return 1 } 99
        let catch_all = func_body(
            &[],
            &[
                0x02, 0x40, 0x1f, 0x40, 0x01, 0x02, 0x00, 0x10, 0x00, 0x0b, 0x41, 0x01, 0x0f, 0x0b,
                0x41, 0xe3, 0x00,
            ],
        );
        // catchTagOnly: block i32 { try_table catch tag0 0 { boom; 1 } }
        let catch_tag = func_body(
            &[],
            &[
                0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x10, 0x00, 0x41, 0x01, 0x0b, 0x0b,
            ],
        );
        // rethrowJs: block exnref { try_table catch_all_ref 0
        //   { boom; ref.null exn } } throw_ref; 0
        let rethrow_js = func_body(
            &[],
            &[
                0x02, EXNREF, 0x1f, EXNREF, 0x01, 0x03, 0x00, 0x10, 0x00, 0xd0, EXNREF, 0x0b, 0x0b,
                0x0a, 0x41, 0x00,
            ],
        );
        let inner = func_body(&[], &[0x41, 0x05, 0x08, 0x00]);
        let middle = func_body(&[], &[0x10, 0x04]);
        let outer = func_body(
            &[],
            &[
                0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x10, 0x05, 0x41, 0x01, 0x0b, 0x0b,
            ],
        );
        m.extend(section(
            10,
            &vec_of(&[catch_all, catch_tag, rethrow_js, inner, middle, outer]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var sentinel = {{ boom: true }};
             var inst = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{
                 boom: function () {{ throw sentinel; }}
               }} }});
             var ex = inst.exports;
             var only, rethrown;
             try {{ ex.catchTagOnly(); only = 'sem-erro'; }}
             catch (e) {{ only = e === sentinel; }}
             try {{ ex.rethrowJs(); rethrown = 'sem-erro'; }}
             catch (e) {{ rethrown = e === sentinel; }}
             [ex.catchAll(), only, rethrown, ex.outer()].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "99|true|true|5");
    }

    #[test]
    fn eh_return_call_dentro_de_try_e_aninhado() {
        // Tipos: 0:()->i32 1:(i32)->()
        // Funcs: 0 inner (throw 5), 1 f (return_call dentro de
        // try_table capturado), 2 nested (catch_ref interno +
        // throw_ref p/ catch externo).
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[])]),
        ));
        m.extend(section(3, &vec_of(&[vec![0], vec![0], vec![0]])));
        m.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        m.extend(section(
            7,
            &vec_of(&[export_entry("f", 0, 1), export_entry("nested", 0, 2)]),
        ));
        let inner = func_body(&[], &[0x41, 0x05, 0x08, 0x00]);
        let f = func_body(
            &[],
            &[
                0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x12, 0x00, // return_call inner
                0x0b, 0x0b,
            ],
        );
        // nested: block i32 { try_table catch tag 0 {
        //   block exnref { try_table catch_ref tag 0 {
        //     throw 8 } } throw_ref } }
        let nested = func_body(
            &[],
            &[
                0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x02, EXNREF, 0x1f, EXNREF, 0x01,
                0x03, 0x00, 0x41, 0x08, 0x08, 0x00, 0x0b, 0x0b, 0x0a, // throw_ref
                0x0b, 0x0b,
            ],
        );
        m.extend(section(10, &vec_of(&[inner, f, nested])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             [ex.f(), ex.nested()].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "5|8");
    }

    #[test]
    fn eh_trap_e_deadline_dentro_de_try_nao_capturados() {
        // trapFn: block { try_table catch_all 0 { unreachable } } 99
        // spinFn: idem com loop infinito.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(1, &vec_of(&[func_type(&[], &[I32])])));
        m.extend(section(3, &vec_of(&[vec![0], vec![0]])));
        m.extend(section(
            7,
            &vec_of(&[export_entry("trapFn", 0, 0), export_entry("spinFn", 0, 1)]),
        ));
        let trap_fn = func_body(
            &[],
            &[
                0x02, 0x40, 0x1f, 0x40, 0x01, 0x02, 0x00, 0x00, 0x0b, 0x41, 0x01, 0x0f, 0x0b, 0x41,
                0xe3, 0x00,
            ],
        );
        let spin_fn = func_body(
            &[],
            &[
                0x02, 0x40, 0x1f, 0x40, 0x01, 0x02, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b, 0x41,
                0x01, 0x0f, 0x0b, 0x41, 0xe3, 0x00,
            ],
        );
        m.extend(section(10, &vec_of(&[trap_fn, spin_fn])));
        let mut ctx = Context::default();
        let limits = WasmLimits {
            call_deadline: Duration::from_millis(300),
            fuel_chunk: 1_000_000,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar com limites");
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var trap, spin;
             try {{ trap = ex.trapFn(); }} catch (e) {{ trap = e.name; }}
             try {{ spin = ex.spinFn(); }} catch (e) {{ spin = e.name; }}
             [trap, spin].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "RuntimeError|RuntimeError");
    }

    #[test]
    fn eh_tag_importada_identidade_entre_instancias() {
        // Módulo A define+exporta tag e throwIt; módulo B importa
        // a tag e captura. Identidade, não estrutura: tag JS nova
        // com mesmo payload NÃO casa.
        let mut a = b"\0asm\x01\0\0\0".to_vec();
        a.extend(section(
            1,
            &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[])]),
        ));
        a.extend(section(3, &vec_of(&[vec![0]])));
        a.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        a.extend(section(
            7,
            &vec_of(&[export_entry("throwIt", 0, 0), export_entry("tag", 4, 0)]),
        ));
        a.extend(section(
            10,
            &vec_of(&[func_body(&[], &[0x41, 0x2a, 0x08, 0x00])]),
        ));
        // B: importa env.tag + env.throwIt; f captura.
        let mut b = b"\0asm\x01\0\0\0".to_vec();
        b.extend(section(
            1,
            &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[])]),
        ));
        b.extend(section(
            2,
            &vec_of(&[
                import_entry("env", "tag", 4, &[0x00, 0x01]),
                import_entry("env", "throwIt", 0, &[0]),
            ]),
        ));
        b.extend(section(3, &vec_of(&[vec![0]])));
        b.extend(section(7, &vec_of(&[export_entry("f", 0, 1)])));
        b.extend(section(
            10,
            &vec_of(&[func_body(
                &[],
                &[
                    0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x10, 0x00, 0x0b, 0x0b,
                ],
            )]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var a = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var b = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{
                 tag: a.tag, throwIt: a.throwIt }} }}).exports;
             var wrong = new WebAssembly.Tag({{ parameters: ['i32'] }});
             var b2 = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{
                 tag: wrong, throwIt: a.throwIt }} }}).exports;
             var uncaught;
             try {{ b2.f(); uncaught = 'sem-erro'; }}
             catch (e) {{ uncaught = e.is(a.tag) + ',' + e.getArg(a.tag, 0); }}
             [b.f(), uncaught].join('|')",
            bytes_js(&a),
            bytes_js(&b),
            bytes_js(&b)
        );
        assert_eq!(eval_string(&mut ctx, &script), "42|true,42");
    }

    #[test]
    fn call_ref_direto_tabela_null_e_assinatura_errada() {
        // Tipos: 0:(i32)->i32 1:()->i32 2:((ref null 0))->i32
        // Tabela de (ref null 0) min 2: [inc, null].
        // Funcs: 0 inc, 1 wrongSig tipo1, 2 direct, 3 viaTable,
        // 4 nullCall, 5 tailRef, 6 apply tipo2.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
                vec![0x60, 0x01, 0x63, 0x00, 0x01, I32],
            ]),
        ));
        m.extend(section(
            3,
            &vec_of(&[
                vec![0],
                vec![1],
                vec![1],
                vec![0],
                vec![1],
                vec![1],
                vec![2],
            ]),
        ));
        // Tabela: elemtype (ref null 0) = 0x63 0x00, limites min 2.
        m.extend(section(4, &vec_of(&[vec![0x63, 0x00, 0x00, 0x02]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("direct", 0, 2),
                export_entry("viaTable", 0, 3),
                export_entry("nullCall", 0, 4),
                export_entry("tailRef", 0, 5),
                export_entry("apply", 0, 6),
                export_entry("wrong", 0, 1),
                export_entry("inc", 0, 0),
            ]),
        ));
        // Ativo kind 4: tabela 0, offset 0, exprs [ref.func 0].
        let mut elem_active = vec![0x06, 0x00, 0x41, 0x00, 0x0b, 0x63, 0x00];
        elem_active.extend(vec_of(&[vec![0xd2, 0x00, 0x0b]]));
        let mut elem_decl = vec![0x07, 0x63, 0x00];
        elem_decl.extend(vec_of(&[vec![0xd2, 0x00, 0x0b]]));
        m.extend(section(9, &vec_of(&[elem_active, elem_decl])));
        let inc = func_body(&[], &[0x20, 0x00, 0x41, 0x01, 0x6a]);
        let wrong = func_body(&[], &[0x41, 0x07]);
        let direct = func_body(&[], &[0x41, 41, 0xd2, 0x00, 0x14, 0x00]);
        let via_table = func_body(&[], &[0x41, 41, 0x20, 0x00, 0x25, 0x00, 0x14, 0x00]);
        let null_call = func_body(&[], &[0x41, 0x01, 0xd0, 0x00, 0x14, 0x00]);
        let tail_ref = func_body(&[], &[0x41, 41, 0xd2, 0x00, 0x15, 0x00]);
        let apply = func_body(&[], &[0x41, 41, 0x20, 0x00, 0x14, 0x00]);
        m.extend(section(
            10,
            &vec_of(&[inc, wrong, direct, via_table, null_call, tail_ref, apply]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var nullTrap, wrongTrap, tableNull;
             try {{ ex.nullCall(); nullTrap = 'sem-erro'; }}
             catch (e) {{ nullTrap = e.name; }}
             try {{ ex.apply(ex.wrong); wrongTrap = 'sem-erro'; }}
             catch (e) {{ wrongTrap = e.name; }}
             try {{ ex.viaTable(1); tableNull = 'sem-erro'; }}
             catch (e) {{ tableNull = e.name; }}
             [ex.direct(), ex.viaTable(0), ex.tailRef(),
              nullTrap, wrongTrap, tableNull].join('|')",
            bytes_js(&m)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "42|42|42|RuntimeError|TypeError|RuntimeError"
        );
    }

    // ---- WasmGC Fase 1 (arena + stack maps) --------------------
    // Heap types: any 0x6e, eq 0x6d, i31 0x6c, struct 0x6b,
    // array 0x6a, none 0x71, extern 0x6f, func 0x70.
    const ANYREF: u8 = 0x6e;
    const EQREF: u8 = 0x6d;
    const EXTERNREF_T: u8 = 0x6f;

    fn func_body_typed(locals: &[(u32, &[u8])], code: &[u8]) -> Vec<u8> {
        let mut body = leb_u(locals.len() as u64);
        for (count, ty) in locals {
            body.extend(leb_u(u64::from(*count)));
            body.extend_from_slice(ty);
        }
        body.extend_from_slice(code);
        body.push(0x0b);
        let mut out = leb_u(body.len() as u64);
        out.extend(body);
        out
    }

    fn func_type_typed(params: &[&[u8]], results: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0x60];
        out.extend(leb_u(params.len() as u64));
        for param in params {
            out.extend_from_slice(param);
        }
        out.extend(leb_u(results.len() as u64));
        for result in results {
            out.extend_from_slice(result);
        }
        out
    }

    fn gc_crud_module() -> Vec<u8> {
        // Tipos: 0 struct{mut i32, i8, mut i16} 1 array mut i32
        // 2 array mut i8 3 ()->i32 4 (anyref)->i32
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x03, I32, 0x01, 0x78, 0x00, 0x77, 0x01],
                vec![0x5e, I32, 0x01],
                vec![0x5e, 0x78, 0x01],
                func_type(&[], &[I32]),
                func_type(&[ANYREF], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![3], vec![3], vec![3], vec![3]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("structCrud", 0, 0),
                export_entry("arrayCrud", 0, 1),
                export_entry("packedArray", 0, 2),
                export_entry("defaults", 0, 3),
            ]),
        ));
        // structCrud: s=new(10,-5,1000); s.0=32; s.2=-2;
        // get0 + get_s1 + get_u1 + get_s2 + get_u2
        // = 32 + (-5) + 251 + (-2) + 65534 = 65810
        let struct_crud = func_body_typed(
            &[(1, &[0x63, 0x00])],
            &[
                0x41, 10, 0x41, 0x7b, 0x41, 0xe8, 0x07, 0xfb, 0x00, 0x00, 0x21,
                0x00, // local0
                0x20, 0x00, 0x41, 32, 0xfb, 0x05, 0x00, 0x00, // set 0
                0x20, 0x00, 0x41, 0x7e, 0xfb, 0x05, 0x00, 0x02, // set 2 = -2
                0x20, 0x00, 0xfb, 0x02, 0x00, 0x00, // get 0
                0x20, 0x00, 0xfb, 0x03, 0x00, 0x01, 0x6a, // get_s 1
                0x20, 0x00, 0xfb, 0x04, 0x00, 0x01, 0x6a, // get_u 1
                0x20, 0x00, 0xfb, 0x03, 0x00, 0x02, 0x6a, // get_s 2
                0x20, 0x00, 0xfb, 0x04, 0x00, 0x02, 0x6a, // get_u 2
            ],
        );
        // arrayCrud: a=new_fixed(5,6,7); a[1]=60; fill(a,0,9,1);
        // copy(a,1,a,0,2)?? destino/src mesmo: a=[9,9,60]... ordem:
        // a=[5,6,7]; set1=60 -> [5,60,7]; fill 0..1 =9 -> [9,60,7];
        // copy dst=a 1 src=a 0 n=2 -> [9,9,60]; len+get0+get1+get2=81
        let array_crud = func_body_typed(
            &[(1, &[0x63, 0x01])],
            &[
                0x41, 5, 0x41, 6, 0x41, 7, 0xfb, 0x08, 0x01, 0x03, 0x21, 0x00, 0x20, 0x00, 0x41, 1,
                0x41, 60, 0xfb, 0x0e, 0x01, // set
                0x20, 0x00, 0x41, 0, 0x41, 9, 0x41, 1, 0xfb, 0x10, 0x01, // fill
                0x20, 0x00, 0x41, 1, 0x20, 0x00, 0x41, 0, 0x41, 2, 0xfb, 0x11, 0x01, 0x01, 0x20,
                0x00, 0xfb, 0x0f, // len
                0x20, 0x00, 0x41, 0, 0xfb, 0x0b, 0x01, 0x6a, 0x20, 0x00, 0x41, 1, 0xfb, 0x0b, 0x01,
                0x6a, 0x20, 0x00, 0x41, 2, 0xfb, 0x0b, 0x01, 0x6a,
            ],
        );
        // packedArray: a=array.new(-1, 3); get_s0+get_u0+len = -1+255+3=257
        let packed = func_body_typed(
            &[(1, &[0x63, 0x02])],
            &[
                0x41, 0x7f, 0x41, 3, 0xfb, 0x06, 0x02, 0x21, 0x00, 0x20, 0x00, 0x41, 0, 0xfb, 0x0c,
                0x02, 0x20, 0x00, 0x41, 0, 0xfb, 0x0d, 0x02, 0x6a, 0x20, 0x00, 0xfb, 0x0f, 0x6a,
            ],
        );
        // defaults: struct.new_default get0=0; array.new_default(4) len=4 get3=0
        let defaults = func_body(
            &[],
            &[
                0xfb, 0x01, 0x00, 0xfb, 0x02, 0x00, 0x00, 0x41, 4, 0xfb, 0x07, 0x01, 0xfb, 0x0f,
                0x6a,
            ],
        );
        m.extend(section(
            10,
            &vec_of(&[struct_crud, array_crud, packed, defaults]),
        ));
        m
    }

    #[test]
    fn gc_struct_array_crud_packed_e_defaults() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             [ex.structCrud(), ex.arrayCrud(), ex.packedArray(),
              ex.defaults()].join('|')",
            bytes_js(&gc_crud_module())
        );
        assert_eq!(eval_string(&mut ctx, &script), "65810|81|257|4");
    }

    #[test]
    fn gc_cast_br_i31_eq_e_convert() {
        // Tipos: 0 struct{mut i32} 1 struct{mut i32, mut i32} sub 0
        // 2 ()->i32 3 (anyref)->i32 4 (externref)->i32
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x50, 0x00, 0x5f, 0x01, I32, 0x01],
                vec![0x50, 0x01, 0x00, 0x5f, 0x02, I32, 0x01, I32, 0x01],
                func_type(&[], &[I32]),
                func_type(&[ANYREF], &[I32]),
                func_type(&[EXTERNREF_T], &[I32]),
            ]),
        ));
        m.extend(section(
            3,
            &vec_of(&[vec![2], vec![3], vec![2], vec![2], vec![4]]),
        ));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("casts", 0, 0),
                export_entry("brCast", 0, 1),
                export_entry("i31", 0, 2),
                export_entry("eqConvert", 0, 3),
                export_entry("externRound", 0, 4),
            ]),
        ));
        // casts: sub=new1(7,8); test any/struct/eq/0/1 =1s;
        // cast null 0 -> get0=7; cast i31 falha (trap capturado no JS
        // via outra export? aqui só sucesso) soma=5+7=12
        let casts = func_body(
            &[(1, ANYREF)],
            &[
                0x41, 7, 0x41, 8, 0xfb, 0x00, 0x01, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x14,
                0x6e, // test any
                0x20, 0x00, 0xfb, 0x14, 0x6b, 0x6a, // struct
                0x20, 0x00, 0xfb, 0x14, 0x6d, 0x6a, // eq
                0x20, 0x00, 0xfb, 0x15, 0x00, 0x6a, // test null $0
                0x20, 0x00, 0xfb, 0x14, 0x01, 0x6a, // test $1
                0x20, 0x00, 0xfb, 0x17, 0x00, 0xfb, 0x02, 0x00, 0x00,
                0x6a, // cast null $0 get
            ],
        );
        // brCast(anyref): block i32 { local.get0; br_on_cast 0 anyref->(ref 0);
        // drop; i32.const -1; br 1?? estrutura:
        // block (result i32) { block (result (ref null 0)) {
        //   local.get 0; br_on_cast 0 (anyref) (ref 0); drop; ref.null 0 }
        //   ref.is_null; if (result i32) -1 else 1 }
        // simplificado: br_on_cast_fail p/ bloco de falha.
        // block i32 { local.get0; br_on_cast_fail 0 anyref (ref 0);
        //   struct.get 0 0; br 1?? } — uso direto:
        // (block $ok (result i32)
        //   (block $fail
        //     local.get 0
        //     br_on_cast_fail $fail anyref (ref 0)  ;; sucesso: (ref 0) na pilha
        //     struct.get 0 0
        //     br $ok)
        //   i32.const -1)
        let br_cast = func_body(
            &[],
            &[
                0x02, I32, // block i32
                0x02, ANYREF, // block anyref (alvo da falha)
                0x20, 0x00, 0xfb, 0x19, 0x01, 0x00, ANYREF,
                0x00, // br_on_cast_fail flags,label,any,$0
                0xfb, 0x02, 0x00, 0x00, // struct.get
                0x0c, 0x01, // br 1
                0x0b, // end fail (pilha: anyref)
                0x1a, // drop
                0x41, 0x7f, // -1
                0x0b, // end ok
            ],
        );
        // i31: ref.i31(-3) get_s=-3 get_u=0x7ffffffd; eq consigo=1;
        // eq com outro=0. Retorna get_s + eq + eq2 = -2 (get_u via
        // comparação: get_u == 2147483645 ? 10 : 0) total 8
        let i31 = func_body(
            &[(1, EQREF)],
            &[
                0x41, 0x7d, 0xfb, 0x1c, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x17, 0x6c, 0xfb,
                0x1d, // cast null i31, get_s
                0x20, 0x00, 0x20, 0x00, 0xd3, 0x6a, // ref.eq (0xd3)
                0x20, 0x00, 0x41, 4, 0xfb, 0x1c, 0xd3, 0x6a, 0x20, 0x00, 0xfb, 0x17, 0x6c, 0xfb,
                0x1e, // get_u
                0x1a, 0x41, 10, 0x6a,
            ],
        );
        // eqConvert: s=new0(1); any->extern->any eq s =1;
        // extern de JS: ver externRound.
        let eq_convert = func_body(
            &[(1, EQREF)],
            &[
                0x41, 1, 0xfb, 0x00, 0x00, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x1b, 0xfb, 0x1a, 0xfb,
                0x17, 0x6d, 0x20, 0x00, 0xd3,
            ],
        );
        // externRound(externref): any.convert_extern x2 eq =1
        // (internação da caixa), cast struct falha -> test=0.
        let extern_round = func_body(
            &[],
            &[
                0x20, 0x00, 0xfb, 0x1a, 0xfb, 0x17, 0x6d, 0x20, 0x00, 0xfb, 0x1a, 0xfb, 0x17, 0x6d,
                0xd3, 0x20, 0x00, 0xfb, 0x1a, 0xfb, 0x14, 0x6b, 0x6a,
            ],
        );
        m.extend(section(
            10,
            &vec_of(&[casts, br_cast, i31, eq_convert, extern_round]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var obj = {{}};
             [ex.casts(), ex.brCast(null), ex.i31(), ex.eqConvert(),
              ex.externRound(obj), ex.externRound(null)].join('|')",
            bytes_js(&m)
        );
        // brCast(null): cast não-null falha -> -1. externRound(null):
        // eq null==null=1, test struct null=0 -> 1.
        assert_eq!(eval_string(&mut ctx, &script), "12|-1|8|1|1|1");
    }

    #[test]
    fn gc_rec_group_mutuo_e_subtipo() {
        // rec { 0 struct{mut i32, mut (ref null 1)}
        //       1 struct{mut (ref null 0)} } 2 ()->i32
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![
                    0x4e, 0x02, 0x5f, 0x02, I32, 0x01, 0x63, 0x01, 0x01, 0x5f, 0x01, 0x63, 0x00,
                    0x01,
                ],
                func_type(&[], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![2]])));
        m.extend(section(7, &vec_of(&[export_entry("chain", 0, 0)])));
        // a=new0(10,null); b=new1(a); a.next=b; return a.next.prev.v + 1
        let chain = func_body_typed(
            &[(1, &[0x63, 0x00]), (1, &[0x63, 0x01])],
            &[
                0x41, 10, 0xd0, 0x01, 0xfb, 0x00, 0x00, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x00, 0x01,
                0x21, 0x01, 0x20, 0x00, 0x20, 0x01, 0xfb, 0x05, 0x00, 0x01, 0x20, 0x00, 0xfb, 0x02,
                0x00, 0x01, 0xfb, 0x02, 0x01, 0x00, 0xfb, 0x02, 0x00, 0x00, 0x41, 1, 0x6a,
            ],
        );
        m.extend(section(10, &vec_of(&[chain])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "new WebAssembly.Instance(new WebAssembly.Module({}), {{}})
               .exports.chain()",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "11");
    }

    #[test]
    fn gc_new_data_elem_init_data_elem() {
        // Tipos: 0 array mut i8 1 array mut anyref 2 ()->i32
        // data0 passivo [10,20,30,40]; elem0 passivo anyref
        // [ref.i31 1, ref.i31 2] (kind 5: passive, reftype, exprs)
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5e, 0x78, 0x01],
                vec![0x5e, ANYREF, 0x01],
                func_type(&[], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![2], vec![2]])));
        m.extend(section(
            7,
            &vec_of(&[export_entry("dataOps", 0, 0), export_entry("elemOps", 0, 1)]),
        ));
        // elem section (9) antes de code; data count (12) antes de code
        let elem_seg = {
            let mut seg = vec![0x05, ANYREF];
            seg.extend(vec_of(&[
                vec![0x41, 1, 0xfb, 0x1c, 0x0b],
                vec![0x41, 2, 0xfb, 0x1c, 0x0b],
            ]));
            seg
        };
        m.extend(section(9, &vec_of(&[elem_seg])));
        m.extend(section(12, &leb_u(1)));
        // dataOps: a=array.new_data 0 0 (offset1 len2)=[20,30];
        // b=array.new_default 4; array.init_data b 1 data0 0 2
        // b=[0,10,20,0]; soma get a0+a1+b1+b2+len a =20+30+10+20+2=82
        let data_ops = func_body_typed(
            &[(1, &[0x63, 0x00]), (1, &[0x63, 0x00])],
            &[
                0x41, 1, 0x41, 2, 0xfb, 0x09, 0x00, 0x00, 0x21, 0x00, 0x41, 4, 0xfb, 0x07, 0x00,
                0x21, 0x01, 0x20, 0x01, 0x41, 1, 0x41, 0, 0x41, 2, 0xfb, 0x12, 0x00, 0x00, 0x20,
                0x00, 0x41, 0, 0xfb, 0x0d, 0x00, 0x20, 0x00, 0x41, 1, 0xfb, 0x0d, 0x00, 0x6a, 0x20,
                0x01, 0x41, 1, 0xfb, 0x0d, 0x00, 0x6a, 0x20, 0x01, 0x41, 2, 0xfb, 0x0d, 0x00, 0x6a,
                0x20, 0x00, 0xfb, 0x0f, 0x6a,
            ],
        );
        // elemOps: a=array.new_elem 1 0 (0,2); b=new_default 3;
        // init_elem b 1 elem0 0 2; soma i31 gets: a0=1 a1=2 b1=1 b2=2 len=2 -> 8
        let elem_ops = func_body_typed(
            &[(1, &[0x63, 0x01]), (1, &[0x63, 0x01])],
            &[
                0x41, 0, 0x41, 2, 0xfb, 0x0a, 0x01, 0x00, 0x21, 0x00, 0x41, 3, 0xfb, 0x07, 0x01,
                0x21, 0x01, 0x20, 0x01, 0x41, 1, 0x41, 0, 0x41, 2, 0xfb, 0x13, 0x01, 0x00, 0x20,
                0x00, 0x41, 0, 0xfb, 0x0b, 0x01, 0xfb, 0x17, 0x6c, 0xfb, 0x1d, 0x20, 0x00, 0x41, 1,
                0xfb, 0x0b, 0x01, 0xfb, 0x17, 0x6c, 0xfb, 0x1d, 0x6a, 0x20, 0x01, 0x41, 1, 0xfb,
                0x0b, 0x01, 0xfb, 0x17, 0x6c, 0xfb, 0x1d, 0x6a, 0x20, 0x01, 0x41, 2, 0xfb, 0x0b,
                0x01, 0xfb, 0x17, 0x6c, 0xfb, 0x1d, 0x6a, 0x20, 0x00, 0xfb, 0x0f, 0x6a,
            ],
        );
        m.extend(section(10, &vec_of(&[data_ops, elem_ops])));
        // data passivo kind 1
        let mut data_seg = vec![0x01];
        data_seg.extend(leb_u(4));
        data_seg.extend_from_slice(&[10, 20, 30, 40]);
        m.extend(section(11, &vec_of(&[data_seg])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             [ex.dataOps(), ex.elemOps()].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "82|8");
    }

    #[test]
    fn gc_entre_modulos_subtipo_global_tabela() {
        // A: struct{mut i32}; make()->(ref null 0); global anyref
        // mut = struct.new(5) const-expr; table anyref 2 exportada.
        let mut a = b"\0asm\x01\0\0\0".to_vec();
        a.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type_typed(&[], &[&[0x63, 0x00]]),
            ]),
        ));
        a.extend(section(3, &vec_of(&[vec![1]])));
        a.extend(section(4, &vec_of(&[vec![ANYREF, 0x00, 0x02]])));
        a.extend(section(
            6,
            &vec_of(&[vec![ANYREF, 0x01, 0x41, 5, 0xfb, 0x00, 0x00, 0x0b]]),
        ));
        a.extend(section(
            7,
            &vec_of(&[
                export_entry("make", 0, 0),
                export_entry("g", 3, 0),
                export_entry("t", 1, 0),
            ]),
        ));
        a.extend(section(
            10,
            &vec_of(&[func_body(&[], &[0x41, 42, 0xfb, 0x00, 0x00])]),
        ));
        // B: mesmo struct estrutural; importa make ()->anyref,
        // g anyref mut, t anyref; read(): cast make -> get = 42;
        // readG(): cast g = 5; tableOps: t[0]=make(); cast t[0]=42
        let mut b = b"\0asm\x01\0\0\0".to_vec();
        b.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type(&[], &[ANYREF]),
                func_type(&[], &[I32]),
            ]),
        ));
        let imports = vec![
            import_entry("a", "make", 0, &[1]),
            import_entry("a", "g", 3, &[ANYREF, 0x01]),
            import_entry("a", "t", 1, &[ANYREF, 0x00, 0x02]),
        ];
        b.extend(section(2, &vec_of(&imports)));
        b.extend(section(3, &vec_of(&[vec![2], vec![2], vec![2]])));
        b.extend(section(
            7,
            &vec_of(&[
                export_entry("read", 0, 1),
                export_entry("readG", 0, 2),
                export_entry("tableOps", 0, 3),
            ]),
        ));
        let read = func_body(&[], &[0x10, 0x00, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        let read_g = func_body(&[], &[0x23, 0x00, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        let table_ops = func_body(
            &[],
            &[
                0x41, 0, 0x10, 0x00, 0x26, 0x00, // table.set 0
                0x41, 0, 0x25, 0x00, // table.get 0
                0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00,
            ],
        );
        b.extend(section(10, &vec_of(&[read, read_g, table_ops])));
        // C: struct diferente {mut i64}; cast do make de A falha.
        let mut c = b"\0asm\x01\0\0\0".to_vec();
        c.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, 0x7e, 0x01],
                func_type(&[], &[ANYREF]),
                func_type(&[], &[I32]),
            ]),
        ));
        c.extend(section(2, &vec_of(&[import_entry("a", "make", 0, &[1])])));
        c.extend(section(3, &vec_of(&[vec![2]])));
        c.extend(section(7, &vec_of(&[export_entry("read", 0, 1)])));
        c.extend(section(
            10,
            &vec_of(&[func_body(
                &[],
                &[0x10, 0x00, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00, 0xa7],
            )]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var A = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var B = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ a: A }}).exports;
             var C = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ a: A }}).exports;
             var castTrap;
             try {{ C.read(); castTrap = 'sem-erro'; }}
             catch (e) {{ castTrap = e.name; }}
             var opaque = A.make();
             var tableLen = A.t.length;
             A.t.set(1, opaque);
             var same = A.t.get(1) === opaque;
             var gSame = A.g.value !== null && typeof A.g.value === 'object';
             [B.read(), B.readG(), B.tableOps(), castTrap, tableLen,
              same, gSame].join('|')",
            bytes_js(&a),
            bytes_js(&b),
            bytes_js(&c)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "42|5|42|RuntimeError|2|true|true"
        );
    }

    #[test]
    fn gc_forjado_gigante_null_e_hostil() {
        // take(anyref)->i32 test struct; getNull()->i32 struct.get null;
        // giant()->i32 array.new_default 2^30
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                vec![0x5e, I32, 0x01],
                func_type(&[ANYREF], &[I32]),
                func_type(&[], &[I32]),
                func_type_typed(&[&[0x63, 0x00]], &[&[I32]]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![2], vec![3], vec![3], vec![4]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("take", 0, 0),
                export_entry("getNull", 0, 1),
                export_entry("giant", 0, 2),
                export_entry("takeStruct", 0, 3),
            ]),
        ));
        let take = func_body(&[], &[0x20, 0x00, 0xfb, 0x14, 0x6b]);
        let get_null = func_body(&[], &[0xd0, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        // array.new_default com len 2^30: i32.const LEB
        let mut giant_body = vec![0x41];
        giant_body.extend(leb_s(1 << 30));
        giant_body.extend([0xfb, 0x07, 0x01, 0xfb, 0x0f]);
        let giant = func_body(&[], &giant_body);
        let take_struct = func_body(&[], &[0x20, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        m.extend(section(10, &vec_of(&[take, get_null, giant, take_struct])));
        // Hostil: struct com 10001 campos (acima do cap GC).
        let mut hostile = b"\0asm\x01\0\0\0".to_vec();
        let mut struct_ty = vec![0x5f];
        struct_ty.extend(leb_u(10_001));
        for _ in 0..10_001 {
            struct_ty.extend([I32, 0x01]);
        }
        hostile.extend(section(1, &vec_of(&[struct_ty, func_type(&[], &[])])));
        hostile.extend(section(3, &vec_of(&[vec![1]])));
        hostile.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        hostile.extend(section(10, &vec_of(&[func_body(&[], &[])])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             function verdict(f) {{
               try {{ return String(f()); }} catch (e) {{ return e.name; }}
             }}
             [verdict(function () {{ return ex.take({{}}); }}),
              verdict(function () {{ return ex.takeStruct({{}}); }}),
              verdict(function () {{ return ex.takeStruct(null); }}),
              verdict(function () {{ return ex.getNull(); }}),
              verdict(function () {{ return ex.giant(); }}),
              verdict(function () {{
                new WebAssembly.Module({}); return 'compilou';
              }})].join('|')",
            bytes_js(&m),
            bytes_js(&hostile)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "TypeError|TypeError|RuntimeError|RuntimeError|RuntimeError|CompileError"
        );
    }

    #[test]
    fn gc_cap_oom_trap_limpo_contexto_vivo() {
        // Fase 3: lixo descartável além do cap coleta e termina
        // exato; conjunto vivo acima do cap trapa OOM limpo e o
        // contexto segue vivo. Cap 64 KiB.
        // Tipo 0: struct{mut i64, mut anyref}; 1: (i32)->i32;
        // 2: ()->i32.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x02, 0x7e, 0x01, ANYREF, 0x01],
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![1], vec![1], vec![2]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("churn", 0, 0),
                export_entry("list", 0, 1),
                export_entry("alive", 0, 2),
            ]),
        ));
        // churn(n): i=0; loop { if i>=n break; drop new(i,null);
        // i+=1 } i. Locais: 1=i.
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xad, 0xd0, 0x6e, 0xfb, 0x00, 0x00, 0x1a]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 1,
        ]);
        // list(n): head=null; i=0; loop { if i>=n break;
        // head=new(i,head); i+=1 } i. Locais: 1=i, 2=head anyref.
        let mut list = vec![0x02, 0x40, 0x03, 0x40];
        list.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        list.extend([0x20, 1, 0xad, 0x20, 2, 0xfb, 0x00, 0x00, 0x21, 2]);
        list.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 1,
        ]);
        m.extend(section(
            10,
            &vec_of(&[
                func_body(&[(1, I32)], &churn),
                func_body_typed(&[(1, &[I32]), (1, &[ANYREF])], &list),
                func_body(&[], &[0x41, 42]),
            ]),
        ));
        let mut ctx = Context::default();
        let limits = WasmLimits {
            gc_heap_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar");
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var churned = ex.churn(200000);
             var trap;
             try {{ ex.list(100000); trap = 'sem-erro'; }}
             catch (e) {{ trap = e.name; }}
             [churned, trap, ex.alive(), ex.churn(1000)].join('|')",
            bytes_js(&m)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "200000|RuntimeError|42|1000"
        );
    }

    #[test]
    fn gc_coletor_js_held_reentrada_host_e_extern() {
        // Cap 64 KiB. JS-held: opaco guardado no JS sobrevive a
        // churn que coleta; reentrada host: frame externo segura
        // struct em local enquanto import JS chama churn de volta
        // (segmento religado); extern: identidade da caixa
        // internada através de coleta e round-trip após poda.
        // Tipos: 0 struct{mut i32} 1 (i32)->i32 2 ()->(ref null 0)
        // 3 ((ref null 0))->i32 4 (externref,i32)->i32
        // 5 (externref,i32)->externref
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type(&[I32], &[I32]),
                func_type_typed(&[], &[&[0x63, 0x00]]),
                func_type_typed(&[&[0x63, 0x00]], &[&[I32]]),
                func_type_typed(&[&[EXTERNREF_T], &[I32]], &[&[I32]]),
                func_type_typed(&[&[EXTERNREF_T], &[I32]], &[&[EXTERNREF_T]]),
            ]),
        ));
        // Import env.reenter (i32)->i32 = func 0.
        m.extend(section(
            2,
            &vec_of(&[import_entry("env", "reenter", 0, &[1])]),
        ));
        m.extend(section(
            3,
            &vec_of(&[vec![1], vec![2], vec![3], vec![1], vec![4], vec![5]]),
        ));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("churn", 0, 1),
                export_entry("make", 0, 2),
                export_entry("take", 0, 3),
                export_entry("holdAndCall", 0, 4),
                export_entry("extId", 0, 5),
                export_entry("extRound", 0, 6),
            ]),
        ));
        // churn(n): acc/i/tmp como no teste JIT.
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xfb, 0x00, 0x00, 0x21, 3]);
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        let churn = func_body_typed(&[(2, &[I32]), (1, &[0x63, 0x00])], &churn);
        let make = func_body(&[], &[0x41, 41, 0xfb, 0x00, 0x00]);
        let take = func_body(&[], &[0x20, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        // holdAndCall(n): a=new(41); r=reenter(n); a.val + r.
        let mut hold = Vec::new();
        hold.extend([0x41, 41, 0xfb, 0x00, 0x00, 0x21, 1]);
        hold.extend([0x20, 0, 0x10, 0x00, 0x21, 2]);
        hold.extend([0x20, 1, 0xfb, 0x02, 0x00, 0x00, 0x20, 2, 0x6a]);
        let hold = func_body_typed(&[(1, &[0x63, 0x00]), (1, &[I32])], &hold);
        // extId(x, n): a=any.convert_extern(x); churn(n) drop;
        // b=any.convert_extern(x); ref.eq(a,b).
        // Locais: 2=a, 3=b anyref.
        let mut ext_id = Vec::new();
        ext_id.extend([0x20, 0, 0xfb, 0x1a, 0xfb, 0x16, EQREF, 0x21, 2]);
        ext_id.extend([0x20, 1, 0x10, 0x01, 0x1a]);
        ext_id.extend([0x20, 0, 0xfb, 0x1a, 0xfb, 0x16, EQREF, 0x21, 3]);
        ext_id.extend([0x20, 2, 0x20, 3, 0xd3]);
        let ext_id = func_body_typed(&[(2, &[EQREF])], &ext_id);
        // extRound(x, n): drop any.convert_extern(x); churn(n)
        // drop (caixa inalcançável é podada); devolve
        // extern.convert_any(any.convert_extern(x)).
        let mut ext_round = Vec::new();
        ext_round.extend([0x20, 0, 0xfb, 0x1a, 0x1a]);
        ext_round.extend([0x20, 1, 0x10, 0x01, 0x1a]);
        ext_round.extend([0x20, 0, 0xfb, 0x1a, 0xfb, 0x1b]);
        let ext_round = func_body(&[], &ext_round);
        m.extend(section(
            10,
            &vec_of(&[churn, make, take, hold, ext_id, ext_round]),
        ));
        let mut ctx = Context::default();
        let limits = WasmLimits {
            gc_heap_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar");
        let script = format!(
            "var ex;
             var imports = {{ env: {{ reenter: function (n) {{
               ex.churn(n); return 1;
             }} }} }};
             ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), imports).exports;
             var opaque = ex.make();
             ex.churn(100000);
             var held = ex.take(opaque);
             var reentered = ex.holdAndCall(100000);
             var obj = {{ marker: 7 }};
             var extEq = ex.extId(obj, 100000);
             var roundSame = ex.extRound(obj, 100000) === obj;
             var forged;
             try {{ ex.take({{}}); forged = 'sem-erro'; }}
             catch (e) {{ forged = e.name; }}
             [held, reentered, extEq, roundSame, forged].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "41|42|1|true|TypeError");
    }

    #[test]
    fn gc_js_held_coletavel_apos_drop_sem_uaf() {
        // Fase 2c: opaco JS é coletável — soltar a referência JS
        // roda o finalizer, libera a raiz JS-held e o objeto WASM
        // volta p/ o coletor (antes: raiz eterna, heap vazava até
        // OOM). Identidade enquanto vivo, WeakRef morre, forjado/
        // tipo errado falham limpo, churn pós-drop exato.
        // Tipos: 0 Box{mut i32} 1 Other{mut i32,mut i32} 2 (i32)->i32
        // 3 ()->(ref null 0) 4 ((ref null 0))->i32
        // 5 ((ref null 0))->(ref null 0) 6 ()->(ref null 1)
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                vec![0x5f, 0x02, I32, 0x01, I32, 0x01],
                func_type(&[I32], &[I32]),
                func_type_typed(&[], &[&[0x63, 0x00]]),
                func_type_typed(&[&[0x63, 0x00]], &[&[I32]]),
                func_type_typed(&[&[0x63, 0x00]], &[&[0x63, 0x00]]),
                func_type_typed(&[], &[&[0x63, 0x01]]),
            ]),
        ));
        m.extend(section(
            3,
            &vec_of(&[vec![2], vec![3], vec![4], vec![5], vec![6]]),
        ));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("churn", 0, 0),
                export_entry("make", 0, 1),
                export_entry("take", 0, 2),
                export_entry("echo", 0, 3),
                export_entry("makeOther", 0, 4),
            ]),
        ));
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xfb, 0x00, 0x00, 0x21, 3]);
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        m.extend(section(
            10,
            &vec_of(&[
                func_body_typed(&[(2, &[I32]), (1, &[0x63, 0x00])], &churn),
                func_body(&[], &[0x41, 41, 0xfb, 0x00, 0x00]),
                func_body(&[], &[0x20, 0x00, 0xfb, 0x02, 0x00, 0x00]),
                func_body(&[], &[0x20, 0x00]),
                func_body(&[], &[0x41, 7, 0x41, 8, 0xfb, 0x00, 0x01]),
            ]),
        ));
        let mut ctx = Context::default();
        let limits = WasmLimits {
            gc_heap_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar");
        let script = format!(
            "globalThis.ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var opaque = ex.make();
             var identity = ex.echo(opaque) === opaque;
             var held = ex.take(opaque);
             opaque = null;
             globalThis.wr = new WeakRef(ex.make());
             var forged;
             try {{ ex.take({{}}); forged = 'sem-erro'; }}
             catch (e) {{ forged = e.name; }}
             var wrong;
             try {{ ex.take(ex.makeOther()); wrong = 'sem-erro'; }}
             catch (e) {{ wrong = e.name; }}
             [identity, held, forged, wrong].join('|')",
            bytes_js(&m)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "true|41|TypeError|TypeError"
        );
        // Soltou tudo: coleta Boa roda finalizers e libera as
        // raízes JS-held; WeakRef morre.
        boa_engine::gc::force_collect();
        assert_eq!(
            eval_string(&mut ctx, "String(globalThis.wr.deref())"),
            "undefined"
        );
        // 20 mil opacos criados e soltos em lotes (640 KiB de Box
        // num cap de 64 KiB): só fecha se JS-held for liberado e
        // o coletor WASM reusar o espaço. Churn final exato.
        for _ in 0..10 {
            assert_eq!(
                eval_string(
                    &mut ctx,
                    "for (var i = 0; i < 2000; i++) { globalThis.ex.make(); } 'ok'"
                ),
                "ok"
            );
            boa_engine::gc::force_collect();
        }
        let n = 100_000i64;
        let expected = (0..n).fold(0i32, |acc, i| acc.wrapping_add(i as i32));
        assert_eq!(
            eval_string(&mut ctx, "globalThis.ex.churn(100000)"),
            expected.to_string()
        );
        // Opaco novo após reuso de slots: valor exato, sem UAF.
        assert_eq!(
            eval_string(&mut ctx, "globalThis.ex.take(globalThis.ex.make())"),
            "41"
        );
    }

    #[test]
    fn gc_coletor_raiz_em_outra_instancia() {
        // Objeto de A guardado só no global de B (nunca exposto
        // ao JS): churn em A coleta o heap de A e o objeto
        // sobrevive pela enumeração de raízes de instâncias
        // ociosas/da mesma thread.
        let mut a = b"\0asm\x01\0\0\0".to_vec();
        a.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type(&[I32], &[I32]),
                func_type(&[], &[ANYREF]),
            ]),
        ));
        a.extend(section(3, &vec_of(&[vec![1], vec![2]])));
        a.extend(section(
            7,
            &vec_of(&[export_entry("churn", 0, 0), export_entry("make", 0, 1)]),
        ));
        let mut churn = vec![0x02, 0x40, 0x03, 0x40];
        churn.extend([0x20, 1, 0x20, 0, 0x4e, 0x0d, 1]);
        churn.extend([0x20, 1, 0xfb, 0x00, 0x00, 0x21, 3]);
        churn.extend([0x20, 2, 0x20, 3, 0xfb, 0x02, 0x00, 0x00, 0x6a, 0x21, 2]);
        churn.extend([
            0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b, 0x0b, 0x20, 2,
        ]);
        a.extend(section(
            10,
            &vec_of(&[
                func_body_typed(&[(2, &[I32]), (1, &[0x63, 0x00])], &churn),
                func_body(&[], &[0x41, 0x2a, 0xfb, 0x00, 0x00]),
            ]),
        ));
        let mut b = b"\0asm\x01\0\0\0".to_vec();
        b.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type(&[], &[ANYREF]),
                func_type(&[], &[]),
                func_type(&[], &[I32]),
            ]),
        ));
        b.extend(section(2, &vec_of(&[import_entry("a", "make", 0, &[1])])));
        b.extend(section(3, &vec_of(&[vec![2], vec![3]])));
        b.extend(section(
            6,
            &vec_of(&[vec![ANYREF, 0x01, 0xd0, ANYREF, 0x0b]]),
        ));
        b.extend(section(
            7,
            &vec_of(&[export_entry("store", 0, 1), export_entry("load", 0, 2)]),
        ));
        b.extend(section(
            10,
            &vec_of(&[
                func_body(&[], &[0x10, 0x00, 0x24, 0x00]),
                func_body(&[], &[0x23, 0x00, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00]),
            ]),
        ));
        let mut ctx = Context::default();
        let limits = WasmLimits {
            gc_heap_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut ctx, limits).expect("instalar");
        let script = format!(
            "var A = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             var B = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ a: A }}).exports;
             B.store();
             A.churn(100000);
             B.load()",
            bytes_js(&a),
            bytes_js(&b)
        );
        assert_eq!(eval_string(&mut ctx, &script), "42");
    }

    #[test]
    fn gc_tabela_global_js_e_import() {
        // Módulo importa tabela anyref + global anyref mut;
        // store(v): t[0]=v; g=v; load(): cast t[0] struct get.
        // struct definido no módulo; make() exportado p/ JS guardar.
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x01, I32, 0x01],
                func_type_typed(&[], &[&[0x63, 0x00]]),
                func_type(&[ANYREF], &[]),
                func_type(&[], &[I32]),
            ]),
        ));
        let imports = vec![
            import_entry("env", "t", 1, &[ANYREF, 0x00, 0x01]),
            import_entry("env", "g", 3, &[ANYREF, 0x01]),
        ];
        m.extend(section(2, &vec_of(&imports)));
        m.extend(section(3, &vec_of(&[vec![1], vec![2], vec![3]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("make", 0, 0),
                export_entry("store", 0, 1),
                export_entry("load", 0, 2),
            ]),
        ));
        let make = func_body(&[], &[0x41, 9, 0xfb, 0x00, 0x00]);
        let store = func_body(
            &[],
            &[0x41, 0, 0x20, 0x00, 0x26, 0x00, 0x20, 0x00, 0x24, 0x00],
        );
        let load = func_body(
            &[],
            &[
                0x41, 0, 0x25, 0x00, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00,
            ],
        );
        m.extend(section(10, &vec_of(&[make, store, load])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var t = new WebAssembly.Table({{ element: 'anyref', initial: 1 }});
             var g = new WebAssembly.Global(
               {{ value: 'anyref', mutable: true }}, null);
             var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{ t: t, g: g }} }}).exports;
             var obj = ex.make();
             ex.store(obj);
             var forged;
             try {{ t.set(0, {{}}); forged = 'sem-erro'; }}
             catch (e) {{ forged = e.name; }}
             [ex.load(), t.get(0) === obj, g.value === obj, forged,
              t.length].join('|')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "9|true|true|TypeError|1");
    }

    /// Fixture estilo Kotlin/Dart hand-encoded (declarada: não é
    /// saída de compilador real): classe com campo vtable-like
    /// (funcref concreto), campos de instância e array de objetos;
    /// dispatch virtual via struct.get + call_ref.
    #[test]
    fn gc_fixture_estilo_kotlin_dart_hand_encoded() {
        // Tipos: 0 (ref null 1, i32)->i32 método; 1 struct Classe
        // {mut (ref null 0) metodo, mut i32 valor};
        // 2 array mut (ref null 1); 3 ()->i32
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![
                    0x4e, 0x03, 0x60, 0x02, 0x63, 0x01, I32, 0x01, I32, 0x5f, 0x02, 0x63, 0x00,
                    0x01, I32, 0x01, 0x5e, 0x63, 0x01, 0x01,
                ],
                func_type(&[], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![0], vec![3]])));
        m.extend(section(7, &vec_of(&[export_entry("run", 0, 1)])));
        // elem declarado: ref.func 0 (p/ ref.func válido)
        let mut elem_decl = vec![0x03, 0x00];
        elem_decl.extend(vec_of(&[vec![0x00]]));
        m.extend(section(9, &vec_of(&[elem_decl])));
        // metodo(this, x): this.valor + x
        let metodo = func_body(&[], &[0x20, 0x00, 0xfb, 0x02, 0x01, 0x01, 0x20, 0x01, 0x6a]);
        // run: obj=new Classe(ref.func metodo, 40);
        // arr=new_fixed(obj); o=arr[0]; o.metodo(o, 2)
        let run = func_body_typed(
            &[(1, &[0x63, 0x01]), (1, &[0x63, 0x02])],
            &[
                0xd2, 0x00, 0x41, 40, 0xfb, 0x00, 0x01, 0x21, 0x00, 0x20, 0x00, 0xfb, 0x08, 0x02,
                0x01, 0x21, 0x01, 0x20, 0x01, 0x41, 0, 0xfb, 0x0b, 0x02, 0x21, 0x00, 0x20, 0x00,
                0x41, 2, 0x20, 0x00, 0xfb, 0x02, 0x01, 0x00, 0x14, 0x00, // call_ref 0
            ],
        );
        m.extend(section(10, &vec_of(&[metodo, run])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "new WebAssembly.Instance(new WebAssembly.Module({}), {{}})
               .exports.run()",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "42");
    }

    /// Módulo GC com TG_WASM_JIT=0: executa no interpretador
    /// (Phase 2d), mesmo resultado do JIT (diferencial).
    #[test]
    fn gc_sem_jit_interpretador() {
        if std::env::var_os("TG_TEST_GC_JIT0_CHILD").is_some() {
            assert_eq!(std::env::var("TG_WASM_JIT").as_deref(), Ok("0"));
            let mut ctx = context_with_wasm();
            let script = format!(
                "var bytes = {bytes};
                 var ex = new WebAssembly.Instance(
                   new WebAssembly.Module(bytes), {{}}).exports;
                 [WebAssembly.validate(bytes), ex.structCrud(),
                  ex.arrayCrud(), ex.packedArray(),
                  ex.defaults()].join('|')",
                bytes = bytes_js(&gc_crud_module())
            );
            assert_eq!(eval_string(&mut ctx, &script), "true|65810|81|257|4");
            return;
        }
        let exe = std::env::current_exe().expect("exe do teste");
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "wasm::tests::gc_sem_jit_interpretador",
                "--nocapture",
            ])
            .env("TG_WASM_JIT", "0")
            .env("TG_TEST_GC_JIT0_CHILD", "1")
            .status()
            .expect("subprocesso");
        assert!(status.success(), "filho GC TG_WASM_JIT=0 falhou: {status}");
    }

    /// EH final + legado com TG_WASM_JIT=0: interpretador
    /// (Phase 2d), mesmos resultados dos testes JIT
    /// (diferencial): throw/catch/catch_ref, não capturada,
    /// forjado rejeitado, delegate/rethrow/emscripten.
    #[test]
    fn eh_sem_jit_interpretador() {
        if std::env::var_os("TG_TEST_EH_JIT0_CHILD").is_some() {
            assert_eq!(std::env::var("TG_WASM_JIT").as_deref(), Ok("0"));
            let mut ctx = context_with_wasm();
            let script = format!(
                "var bytes = {bytes};
                 var inst = new WebAssembly.Instance(
                   new WebAssembly.Module(bytes), {{}});
                 var ex = inst.exports;
                 var uncaught;
                 try {{ ex.uncaught(); uncaught = 'sem-erro'; }}
                 catch (e) {{
                   uncaught = [e instanceof WebAssembly.Exception,
                     e.is(ex.tag), e.getArg(ex.tag, 0)].join(',');
                 }}
                 var captured = ex.capture();
                 var forged;
                 try {{ ex.rethrowIt({{}}); forged = 'sem-erro'; }}
                 catch (e) {{ forged = e.name; }}
                 var nullTrap;
                 try {{ ex.rethrowIt(null); nullTrap = 'sem-erro'; }}
                 catch (e) {{ nullTrap = e.name; }}
                 [WebAssembly.validate(bytes), ex.f(), uncaught,
                  captured.is(ex.tag), captured.getArg(ex.tag, 0),
                  ex.rethrowIt(captured), forged, nullTrap].join('|')",
                bytes = bytes_js(&eh_final_module())
            );
            assert_eq!(
                eval_string(&mut ctx, &script),
                "true|42|true,true,7|true|9|9|TypeError|RuntimeError"
            );
            // Legado: try/catch, rethrow, delegate (mesmos
            // corpos do teste JIT) + catch_all de erro JS
            // estrangeiro com identidade preservada.
            let mut legacy = b"\0asm\x01\0\0\0".to_vec();
            legacy.extend(section(
                1,
                &vec_of(&[func_type(&[], &[I32]), func_type(&[I32], &[])]),
            ));
            legacy.extend(section(3, &vec_of(&[vec![0], vec![0], vec![0]])));
            legacy.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
            legacy.extend(section(
                7,
                &vec_of(&[
                    export_entry("f", 0, 0),
                    export_entry("rethrowFn", 0, 1),
                    export_entry("delegateFn", 0, 2),
                ]),
            ));
            legacy.extend(section(
                10,
                &vec_of(&[
                    func_body(&[], &[0x06, I32, 0x41, 42, 0x08, 0x00, 0x07, 0x00, 0x0b]),
                    func_body(
                        &[],
                        &[
                            0x06, I32, 0x06, I32, 0x41, 0x09, 0x08, 0x00, 0x07, 0x00, 0x09, 0x00,
                            0x0b, 0x07, 0x00, 0x0b,
                        ],
                    ),
                    func_body(
                        &[],
                        &[
                            0x06, I32, 0x02, 0x40, 0x06, 0x40, 0x41, 0x03, 0x08, 0x00, 0x18, 0x01,
                            0x0b, 0x41, 0x00, 0x07, 0x00, 0x0b,
                        ],
                    ),
                ]),
            ));
            let mut foreign = b"\0asm\x01\0\0\0".to_vec();
            foreign.extend(section(
                1,
                &vec_of(&[func_type(&[], &[I32]), func_type(&[], &[])]),
            ));
            foreign.extend(section(2, &vec_of(&[import_entry("env", "boom", 0, &[1])])));
            foreign.extend(section(3, &vec_of(&[vec![0], vec![0]])));
            foreign.extend(section(
                7,
                &vec_of(&[
                    export_entry("catchAll", 0, 1),
                    export_entry("rethrowJs", 0, 2),
                ]),
            ));
            foreign.extend(section(
                10,
                &vec_of(&[
                    // block { try_table catch_all 0 { boom } 1 } 99
                    func_body(
                        &[],
                        &[
                            0x02, 0x40, 0x1f, 0x40, 0x01, 0x02, 0x00, 0x10, 0x00, 0x0b, 0x41, 0x01,
                            0x0f, 0x0b, 0x41, 0xe3, 0x00,
                        ],
                    ),
                    // block exnref { try_table catch_all_ref 0
                    //   { boom; ref.null exn } } throw_ref; 0
                    func_body(
                        &[],
                        &[
                            0x02, EXNREF, 0x1f, EXNREF, 0x01, 0x03, 0x00, 0x10, 0x00, 0xd0, EXNREF,
                            0x0b, 0x0b, 0x0a, 0x41, 0x00,
                        ],
                    ),
                ]),
            ));
            let script = format!(
                "var legacy = new WebAssembly.Instance(
                   new WebAssembly.Module({legacy}), {{}}).exports;
                 var sentinel = {{ boom: true }};
                 var foreign = new WebAssembly.Instance(
                   new WebAssembly.Module({foreign}),
                   {{ env: {{ boom: function () {{ throw sentinel; }} }} }}
                 ).exports;
                 var identity;
                 try {{ foreign.rethrowJs(); identity = 'sem-erro'; }}
                 catch (e) {{ identity = e === sentinel; }}
                 [legacy.f(), legacy.rethrowFn(), legacy.delegateFn(),
                  foreign.catchAll(), identity].join('|')",
                legacy = bytes_js(&legacy),
                foreign = bytes_js(&foreign)
            );
            assert_eq!(eval_string(&mut ctx, &script), "42|9|3|99|true");
            return;
        }
        let exe = std::env::current_exe().expect("exe do teste");
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "wasm::tests::eh_sem_jit_interpretador",
                "--nocapture",
            ])
            .env("TG_WASM_JIT", "0")
            .env("TG_TEST_EH_JIT0_CHILD", "1")
            .status()
            .expect("subprocesso");
        assert!(status.success(), "filho EH TG_WASM_JIT=0 falhou: {status}");
    }

    /// Subconjunto restante com TG_WASM_JIT=0 (Phase 2d):
    /// SIMD+EH = CompileError declarado; pthread suprido pelo
    /// host = LinkError declarado; tabela GC exportada =
    /// LinkError declarado. Nada finge semântica.
    #[test]
    fn interp_restante_declarado_sem_jit() {
        if std::env::var_os("TG_TEST_REST_JIT0_CHILD").is_some() {
            assert_eq!(std::env::var("TG_WASM_JIT").as_deref(), Ok("0"));
            // SIMD (v128.add) + tag EH: fora do subconjunto.
            let mut simd = b"\0asm\x01\0\0\0".to_vec();
            simd.extend(section(
                1,
                &vec_of(&[func_type(&[0x7b, 0x7b], &[0x7b]), func_type(&[I32], &[])]),
            ));
            simd.extend(section(3, &vec_of(&[vec![0]])));
            simd.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
            simd.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
            simd.extend(section(
                10,
                &vec_of(&[func_body(&[], &[0x20, 0x00, 0x20, 0x01, 0xfd, 0x6e, 0x01])]),
            ));
            // Import pthread host sem JS: LinkError declarado.
            let mut pthread = b"\0asm\x01\0\0\0".to_vec();
            pthread.extend(section(
                1,
                &vec_of(&[
                    func_type(&[I32, I32, I32, I32], &[I32]),
                    func_type(&[], &[I32]),
                ]),
            ));
            pthread.extend(section(
                2,
                &vec_of(&[import_entry("env", "__pthread_create_js", 0, &[0])]),
            ));
            pthread.extend(section(3, &vec_of(&[vec![1]])));
            pthread.extend(section(5, &vec_of(&[vec![0x03, 1, 1]])));
            pthread.extend(section(
                7,
                &vec_of(&[export_entry("f", 0, 1), export_entry("memory", 2, 0)]),
            ));
            pthread.extend(section(10, &vec_of(&[func_body(&[], &[0x41, 0x00])])));
            let mut ctx = context_with_wasm();
            let script = format!(
                "var out = [WebAssembly.validate({simd})];
                 try {{ new WebAssembly.Module({simd}); out.push('sem-erro'); }}
                 catch (e) {{ out.push(e.name); }}
                 try {{
                   new WebAssembly.Instance(
                     new WebAssembly.Module({pthread}), {{ env: {{}} }});
                   out.push('sem-erro');
                 }} catch (e) {{ out.push(e.name); }}
                 out.join('|')",
                simd = bytes_js(&simd),
                pthread = bytes_js(&pthread)
            );
            assert_eq!(
                eval_string(&mut ctx, &script),
                "false|CompileError|LinkError"
            );
            return;
        }
        let exe = std::env::current_exe().expect("exe do teste");
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "wasm::tests::interp_restante_declarado_sem_jit",
                "--nocapture",
            ])
            .env("TG_WASM_JIT", "0")
            .env("TG_TEST_REST_JIT0_CHILD", "1")
            .status()
            .expect("subprocesso");
        assert!(
            status.success(),
            "filho restante TG_WASM_JIT=0 falhou: {status}"
        );
    }

    #[test]
    fn eh_adversarial_mistura_tag_invalida_e_gc() {
        // Mistura legado+final: try legado + try_table.
        let mut mixed = b"\0asm\x01\0\0\0".to_vec();
        mixed.extend(section(1, &vec_of(&[func_type(&[], &[])])));
        mixed.extend(section(3, &vec_of(&[vec![0]])));
        mixed.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        mixed.extend(section(
            10,
            &vec_of(&[func_body(&[], &[0x06, 0x40, 0x1f, 0x40, 0x00, 0x0b, 0x0b])]),
        ));
        // Catch de tag inexistente (legado, sem tags).
        let mut bad_catch = b"\0asm\x01\0\0\0".to_vec();
        bad_catch.extend(section(1, &vec_of(&[func_type(&[], &[])])));
        bad_catch.extend(section(3, &vec_of(&[vec![0]])));
        bad_catch.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        bad_catch.extend(section(
            10,
            &vec_of(&[func_body(&[], &[0x06, 0x40, 0x07, 0x00, 0x0b])]),
        ));
        // GC struct compila (Fase 1: arena + stack maps).
        let mut gc_module = b"\0asm\x01\0\0\0".to_vec();
        gc_module.extend(section(
            1,
            &vec_of(&[vec![0x5f, 0x01, I32, 0x01], func_type(&[], &[])]),
        ));
        gc_module.extend(section(3, &vec_of(&[vec![1]])));
        gc_module.extend(section(7, &vec_of(&[export_entry("f", 0, 0)])));
        gc_module.extend(section(10, &vec_of(&[func_body(&[], &[])])));
        let mut ctx = context_with_wasm();
        let script = format!(
            "function verdict(bytes) {{
               try {{ new WebAssembly.Module(bytes); return 'compilou'; }}
               catch (e) {{ return e.name + ':' + WebAssembly.validate(bytes); }}
             }}
             [verdict({}), verdict({}), verdict({})].join('|')",
            bytes_js(&mixed),
            bytes_js(&bad_catch),
            bytes_js(&gc_module)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "CompileError:false|CompileError:false|compilou"
        );
    }

    #[test]
    fn compile_cache_e_dispatch_rapido() {
        let mut ctx = context_with_wasm();
        // Mesmo binário duas vezes: cache devolve módulo utilizável
        // e instâncias são independentes.
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "var m2 = new WebAssembly.Module(bytes);
                 var i2 = new WebAssembly.Instance(m2, {
                   env: { hostAdd: function (a, b) { return a + b; },
                          hostVoid: function () {} } });
                 var trap;
                 try { ex.div(1, 0); trap = 'sem-trap'; }
                 catch (e) { trap = e.name; }
                 [ex.inc(), i2.exports.inc(), ex.add(1, 2),
                  i2.exports.callHost(1, 2), trap,
                  ex.add(), ex.add(1, 2, 3, 4)].join('|')",
            ),
        );
        // inc independente (11 e 11), callHost direto soma,
        // div por zero = RuntimeError via caminho rápido,
        // args faltando viram undefined->0, extras ignorados.
        assert_eq!(out, "11|11|3|3|RuntimeError|0|3");
    }

    #[test]
    fn imports_de_memoria_tabela_global() {
        // Módulo que importa memória/tabela/global do JS.
        let types = section(1, &vec_of(&[func_type(&[], &[I32])]));
        let imports = section(
            2,
            &vec_of(&[
                import_entry("env", "mem", 2, &[0x00, 1]),
                import_entry("env", "g", 3, &[I32, 0x00]),
                import_entry("env", "raw", 3, &[I32, 0x00]),
            ]),
        );
        let funcs = section(3, &vec_of(&[vec![0], vec![0]]));
        let exports = section(
            7,
            &vec_of(&[
                export_entry("load0", 0, 0),
                export_entry("sumGlobals", 0, 1),
                export_entry("mem", 2, 0),
            ]),
        );
        let code = section(
            10,
            &vec_of(&[
                func_body(&[], &[0x41, 0x00, 0x2c, 0x00, 0x00]),
                func_body(&[], &[0x23, 0x00, 0x23, 0x01, 0x6a]),
            ]),
        );
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(exports);
        module.extend(code);

        let mut ctx = context_with_wasm();
        let script = format!(
            "var mem = new WebAssembly.Memory({{ initial: 1 }});
             new Uint8Array(mem.buffer)[0] = 33;
             var glob = new WebAssembly.Global({{ value: 'i32' }}, 10);
             var instance = new WebAssembly.Instance(
               new WebAssembly.Module({}),
               {{ env: {{ mem: mem, g: glob, raw: 32 }} }});
             [instance.exports.load0(),
              instance.exports.sumGlobals(),
              instance.exports.mem === mem].join('|')",
            bytes_js(&module)
        );
        assert_eq!(eval_string(&mut ctx, &script), "33|42|true");
    }

    /// Regressão: WeakMap de chave viva fazia o GC do Boa 0.20
    /// explodir (OOM) na primeira coleta com instância viva; o shim
    /// usa Symbol privado. Este teste força coletas com instância
    /// viva + chamadas repetidas.
    #[test]
    fn gc_nao_explode_com_instancia_viva() {
        let mut ctx = context_with_wasm();
        eval_string(
            &mut ctx,
            &rich_instance_script("globalThis.__ex = ex; 'ok'"),
        );
        let out = eval_string(
            &mut ctx,
            "var acc = 0; \
             for (var i = 0; i < 5000; i++) { \
               var o = { a: i, b: [i, i + 1] }; acc += o.b[0]; } \
             for (var j = 0; j < 1000; j++) acc += globalThis.__ex.add(j, 1); \
             String(acc)",
        );
        assert_eq!(out, "12998000");
    }

    /// Medição p/ o relatório Unity/Godot: interpretador vs loop JS.
    /// Rodar com `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_interpretador() {
        let mut ctx = context_with_wasm();
        let setup = rich_instance_script("globalThis.__ex = ex; 'ok'");
        eval_string(&mut ctx, &setup);

        let started = Instant::now();
        let fib = eval_string(&mut ctx, "String(globalThis.__ex.fib(28))");
        let fib_time = started.elapsed();
        eprintln!("fib_time: {fib_time:?}");

        let started = Instant::now();
        let sum = eval_string(&mut ctx, "String(globalThis.__ex.sumTo(20000000))");
        let sum_time = started.elapsed();
        eprintln!("sum_time: {sum_time:?}");

        let started = Instant::now();
        let js_sum = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 1; i <= 2000000; i++) acc += i; \
             String(acc)",
        );
        let js_time = started.elapsed();
        eprintln!("js_time: {js_time:?}");

        let bytes = rich_module();
        let started = Instant::now();
        for _ in 0..100 {
            let engine = Engine::new(&engine_config(&WasmLimits::default()));
            let _ = Module::new(&engine, &bytes).expect("compilar");
        }
        let compile_time = started.elapsed();
        eprintln!("compile_time: {compile_time:?}");

        // Custo de fronteira JS->WASM e WASM->JS (import).
        let started = Instant::now();
        let calls = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 10000; i++)              acc += globalThis.__ex.add(i, 1); String(acc)",
        );
        let calls_time = started.elapsed();
        eprintln!("calls_time: {calls_time:?}");
        let started = Instant::now();
        let host_calls = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 1000; i++) acc += globalThis.__ex.callHost(i, 1); String(acc)",
        );
        let host_calls_time = started.elapsed();
        eprintln!("host_calls_time: {host_calls_time:?}");

        // Sync de memória exposta: 1 página vs 256 páginas (16 MiB),
        // 1000 chamadas exportadas com buffer exposto.
        let started = Instant::now();
        eval_string(
            &mut ctx,
            "globalThis.__heap = new Uint8Array(             globalThis.__ex.memory.buffer);              for (var i = 0; i < 1000; i++) globalThis.__ex.add(i, 1); 'ok'",
        );
        let sync_small_time = started.elapsed();
        eprintln!("sync_small_time: {sync_small_time:?}");
        eval_string(
            &mut ctx,
            "globalThis.__ex.memGrow(255);              globalThis.__heap = new Uint8Array(             globalThis.__ex.memory.buffer); 'ok'",
        );
        let started = Instant::now();
        eval_string(
            &mut ctx,
            "for (var i = 0; i < 100; i++) globalThis.__ex.add(i, 1); 'ok'",
        );
        let sync_big_time = started.elapsed();
        eprintln!("sync_big_time: {sync_big_time:?}");

        // Recursão profunda: trap ou completa?
        let started = Instant::now();
        let recurse = eval_string(
            &mut ctx,
            "try { String(globalThis.__ex.recurse(0)); }              catch (e) { e.name; }",
        );
        let recurse_time = started.elapsed();

        println!(
            "fib(28)={fib} em {fib_time:?}; sumTo(20M)={sum} em \
             {sum_time:?}; loop JS 2M={js_sum} em {js_time:?}; \
             100x compile do módulo rico ({} bytes) em {compile_time:?}; \
             10k chamadas JS->WASM add={calls} em {calls_time:?}; \
             1k chamadas WASM->JS import={host_calls} em \
             {host_calls_time:?}; 1000 chamadas c/ sync 1 página em \
             {sync_small_time:?}; 100 idem 256 páginas em {sync_big_time:?}; \
             recurse(0)={recurse} em {recurse_time:?}",
            bytes.len()
        );
    }

    /// Módulo grande sintético: `n` funções exportadas distintas.
    fn big_module(n: usize) -> Vec<u8> {
        let types = section(1, &vec_of(&[func_type(&[I32], &[I32])]));
        let funcs = section(3, &vec_of(&vec![vec![0u8]; n]));
        let memories = section(5, &vec_of(&[vec![0x01, 1, 0x80, 0x08]]));
        let mut exports: Vec<Vec<u8>> = (0..n)
            .map(|i| export_entry(&format!("f{i}"), 0, i as u32))
            .collect();
        exports.push(export_entry("memory", 2, 0));
        let exports = section(7, &vec_of(&exports));
        let bodies: Vec<Vec<u8>> = (0..n)
            .map(|i| {
                let mut code = vec![0x20, 0x00, 0x41];
                code.extend(leb_s(i as i64));
                code.push(0x6a);
                func_body(&[], &code)
            })
            .collect();
        let code = section(10, &vec_of(&bodies));
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(funcs);
        module.extend(memories);
        module.extend(exports);
        module.extend(code);
        module
    }

    /// Bench EH: throw/catch em loop vs retorno normal em loop,
    /// dentro do WASM (sem fronteira JS por iteração).
    /// `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_eh_throw_catch() {
        // Tipos: 0:(i32)->i32 1:(i32)->()
        // Funcs: 0 inner(i)=i, 1 benchNormal(n), 2 benchThrow(n)
        // loop: acc=0,i=0; block { loop { br_if i>=n;
        //   acc += inner(i) | try_table catch { throw i };
        //   i+=1; br loop } } acc
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[func_type(&[I32], &[I32]), func_type(&[I32], &[])]),
        ));
        m.extend(section(3, &vec_of(&[vec![0], vec![0], vec![0]])));
        m.extend(section(13, &vec_of(&[vec![0x00, 0x01]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("benchNormal", 0, 1),
                export_entry("benchThrow", 0, 2),
            ]),
        ));
        let inner = func_body(&[], &[0x20, 0x00]);
        let head: &[u8] = &[
            0x41, 0x00, 0x21, 0x01, // acc=0
            0x41, 0x00, 0x21, 0x02, // i=0
            0x02, 0x40, 0x03, 0x40, // block loop
            0x20, 0x02, 0x20, 0x00, 0x4e, 0x0d, 0x01, // i>=n br_if
        ];
        let tail: &[u8] = &[
            0x20, 0x01, 0x6a, 0x21, 0x01, // acc += valor
            0x20, 0x02, 0x41, 0x01, 0x6a, 0x21, 0x02, // i+=1
            0x0c, 0x00, 0x0b, 0x0b, 0x20, 0x01,
        ];
        let mut normal = head.to_vec();
        normal.extend_from_slice(&[0x20, 0x02, 0x10, 0x00]);
        normal.extend_from_slice(tail);
        let mut throwing = head.to_vec();
        throwing.extend_from_slice(&[
            0x02, I32, 0x1f, I32, 0x01, 0x00, 0x00, 0x00, 0x20, 0x02, 0x08, 0x00, 0x0b, 0x0b,
        ]);
        throwing.extend_from_slice(tail);
        m.extend(section(
            10,
            &vec_of(&[
                inner,
                func_body(&[(2, I32)], &normal),
                func_body(&[(2, I32)], &throwing),
            ]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             globalThis.__eh = ex; ex.benchNormal(10) + ',' + ex.benchThrow(10)",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "45,45");
        for name in ["benchNormal", "benchThrow"] {
            let started = Instant::now();
            let out = eval_string(
                &mut ctx,
                &format!("String(globalThis.__eh.{name}(1000000))"),
            );
            eprintln!("{name}_1m: {:?} ({out})", started.elapsed());
        }
    }

    /// Bench GC Fase 1: alocação struct/array + cast em loop 1M
    /// dentro do WASM. `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_gc_alloc_cast() {
        // Tipos: 0 struct{mut i32, mut i32} 1 array mut i32
        // 2 (i32)->i32
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        m.extend(section(
            1,
            &vec_of(&[
                vec![0x5f, 0x02, I32, 0x01, I32, 0x01],
                vec![0x5e, I32, 0x01],
                func_type(&[I32], &[I32]),
            ]),
        ));
        m.extend(section(3, &vec_of(&[vec![2], vec![2], vec![2]])));
        m.extend(section(
            7,
            &vec_of(&[
                export_entry("benchStruct", 0, 0),
                export_entry("benchArray", 0, 1),
                export_entry("benchCast", 0, 2),
            ]),
        ));
        let head: &[u8] = &[
            0x41, 0x00, 0x21, 0x01, 0x41, 0x00, 0x21, 0x02, 0x02, 0x40, 0x03, 0x40, 0x20, 0x02,
            0x20, 0x00, 0x4e, 0x0d, 0x01,
        ];
        let tail: &[u8] = &[
            0x20, 0x01, 0x6a, 0x21, 0x01, 0x20, 0x02, 0x41, 0x01, 0x6a, 0x21, 0x02, 0x0c, 0x00,
            0x0b, 0x0b, 0x20, 0x01,
        ];
        let mut struct_loop = head.to_vec();
        struct_loop.extend_from_slice(&[
            0x20, 0x02, 0x41, 0x01, 0xfb, 0x00, 0x00, 0xfb, 0x02, 0x00, 0x00,
        ]);
        struct_loop.extend_from_slice(tail);
        let mut array_loop = head.to_vec();
        array_loop.extend_from_slice(&[
            0x20, 0x02, 0x41, 0x01, 0x41, 0x02, 0x41, 0x03, 0xfb, 0x08, 0x01, 0x04, 0x41, 0x00,
            0xfb, 0x0b, 0x01,
        ]);
        array_loop.extend_from_slice(tail);
        // cast: s criado fora do loop (local 3 anyref); loop cast+get
        let mut cast_loop = vec![0x41, 0x07, 0x41, 0x01, 0xfb, 0x00, 0x00, 0x21, 0x03];
        cast_loop.extend_from_slice(head);
        cast_loop.extend_from_slice(&[0x20, 0x03, 0xfb, 0x16, 0x00, 0xfb, 0x02, 0x00, 0x00]);
        cast_loop.extend_from_slice(tail);
        m.extend(section(
            10,
            &vec_of(&[
                func_body(&[(2, I32)], &struct_loop),
                func_body(&[(2, I32)], &array_loop),
                func_body_typed(&[(2, &[I32]), (1, &[ANYREF])], &cast_loop),
            ]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             globalThis.__gc = ex;
             [ex.benchStruct(10), ex.benchArray(10), ex.benchCast(10)].join(',')",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut ctx, &script), "45,45,70");
        for name in ["benchStruct", "benchArray", "benchCast"] {
            let started = Instant::now();
            let out = eval_string(
                &mut ctx,
                &format!("String(globalThis.__gc.{name}(1000000))"),
            );
            eprintln!("{name}_1m: {:?} ({out})", started.elapsed());
        }
        // Fase 3: mesmo churn com cap de 1 MiB (coleta de verdade
        // no caminho; 1M structs descartáveis = 32 MiB alocados).
        let mut small = Context::default();
        let limits = WasmLimits {
            gc_heap_bytes: 1024 * 1024,
            ..WasmLimits::default()
        };
        install_webassembly_with_limits(&mut small, limits).expect("instalar");
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{}}).exports;
             globalThis.__gc = ex;
             String(ex.benchStruct(10))",
            bytes_js(&m)
        );
        assert_eq!(eval_string(&mut small, &script), "45");
        let started = Instant::now();
        let out = eval_string(&mut small, "String(globalThis.__gc.benchStruct(1000000))");
        eprintln!(
            "benchStruct_1m_cap1mib_coletando: {:?} ({out})",
            started.elapsed()
        );
    }

    /// Bench da frente desempenho: dispatch JS<->WASM, sync de heap
    /// grande, compile repetido e registro de muitos exports.
    /// `-- --ignored --nocapture` (debug serve p/ razão antes/depois).
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_desempenho() {
        let mut ctx = context_with_wasm();
        eval_string(
            &mut ctx,
            &rich_instance_script("globalThis.__ex = ex; 'ok'"),
        );

        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 50000; i++) \
             acc += globalThis.__ex.add(i, 1); String(acc)",
        );
        eprintln!("dispatch_js_wasm_50k: {:?} ({out})", started.elapsed());

        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 5000; i++) \
             acc += globalThis.__ex.callHost(i, 1); String(acc)",
        );
        eprintln!("dispatch_wasm_js_5k: {:?} ({out})", started.elapsed());

        // Heap de 32 MiB exposto (máx. do módulo rico): cada chamada sincroniza 2x.
        eval_string(
            &mut ctx,
            "globalThis.__ex.memGrow(511); \
             globalThis.__heap = new Uint8Array(globalThis.__ex.memory.buffer); \
             globalThis.__heap[12345] = 7; 'ok'",
        );
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 20; i++) \
             acc += globalThis.__ex.add(i, 1); String(acc)",
        );
        eprintln!("sync_heap_32mib_20_calls: {:?} ({out})", started.elapsed());
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 20; i++) { \
               globalThis.__heap[i * 100000] = i; \
               acc += globalThis.__ex.add(i, 1); } String(acc)",
        );
        eprintln!(
            "sync_heap_32mib_20_calls_dirty_js: {:?} ({out})",
            started.elapsed()
        );

        // Compile repetido do mesmo módulo grande (cache) e
        // instanciação com 2000 exports (registro/dedup).
        let big = big_module(2000);
        let script = format!("globalThis.__big = {}; 'ok'", bytes_js(&big));
        eval_string(&mut ctx, &script);
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var m; for (var i = 0; i < 3; i++) \
             m = new WebAssembly.Module(globalThis.__big); \
             globalThis.__bigModule = m; 'ok'",
        );
        eprintln!(
            "compile_big_2000funcs_x3 ({} bytes): {:?} ({out})",
            big.len(),
            started.elapsed()
        );
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var inst = new WebAssembly.Instance(globalThis.__bigModule, {}); \
             String(inst.exports.f1999(1) + inst.exports.f0(1))",
        );
        eprintln!("instantiate_2000_exports: {:?} ({out})", started.elapsed());
    }

    /// A/B interno das otimizações (mesmo binário): dispatch JSON
    /// vs rápido, import wrapper vs direto, diff serial vs
    /// paralelo, compile frio vs cache.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_ab_otimizacoes() {
        let mut ctx = context_with_wasm();
        let shared: SharedRegistry = Rc::new(RefCell::new(Registry::new(WasmLimits::default())));
        // Host func add registrada direto no registro.
        let func_id = {
            let store = shared.borrow().store.clone();
            let mut store = store.borrow_mut();
            let ty = wasmi::FuncType::new([ValType::I32, ValType::I32], [ValType::I32]);
            let func = Func::new(
                &mut *store,
                ty,
                |_caller: Caller<'_, StoreLimits>, args: &[Val], results: &mut [Val]| {
                    let a = match args[0] {
                        Val::I32(v) => v,
                        _ => 0,
                    };
                    let b = match args[1] {
                        Val::I32(v) => v,
                        _ => 0,
                    };
                    results[0] = Val::I32(a + b);
                    Ok(())
                },
            );
            drop(store);
            shared.borrow_mut().register_func(func)
        };
        let arguments = JsValue::from(JsArray::from_iter(
            [JsValue::from(40), JsValue::from(2)],
            &mut ctx,
        ));
        let started = Instant::now();
        for _ in 0..20_000 {
            let _ = fast_call(&shared, &mut ctx, func_id, &arguments).expect("fast");
        }
        eprintln!("ab_dispatch_fast_20k: {:?}", started.elapsed());
        let req = serde_json::json!({ "op": "call", "func": func_id });
        let started = Instant::now();
        for _ in 0..20_000 {
            let parsed: serde_json::Value = serde_json::from_str(&req.to_string()).expect("json");
            let result = handle_op(&shared, &mut ctx, &parsed, &arguments);
            let _ = response_object(&mut ctx, result);
        }
        eprintln!("ab_dispatch_json_20k: {:?}", started.elapsed());

        // Import: direto vs wrapper array->array.
        let user = ctx
            .eval(Source::from_bytes(
                b"(function (a, b) { return a * 100 + b; })",
            ))
            .expect("user fn");
        let wrapper = ctx
            .eval(Source::from_bytes(
                b"(function (args) { return [args[0] * 100 + args[1]]; })",
            ))
            .expect("wrapper fn");
        let user_root = root_push(&shared, &mut ctx, user).expect("root user");
        let wrapper_root = root_push(&shared, &mut ctx, wrapper).expect("root wrapper");
        for (label, root, direct) in [
            ("direto", user_root, true),
            ("wrapper", wrapper_root, false),
        ] {
            let request = PendingImport {
                root,
                direct,
                args: SmallVals::from_slice(&[Val::I32(3), Val::I32(4)]),
                results: Arc::from([ValType::I32].as_slice()),
            };
            let started = Instant::now();
            for _ in 0..20_000 {
                let _ = invoke_js_import(&shared, &mut ctx, &request)
                    .unwrap_or_else(|_| panic!("import"));
            }
            eprintln!("ab_import_{label}_20k: {:?}", started.elapsed());
        }

        // Diff de heap 64 MiB: serial vs paralelo (esparso e denso).
        let src = vec![7u8; 64 * 1024 * 1024];
        for (label, dirty_every) in [("esparso", 65_536usize), ("denso", 64usize)] {
            let mut dst = src.clone();
            for i in (0..dst.len()).step_by(dirty_every) {
                dst[i] = 9;
            }
            let mut work = dst.clone();
            let started = Instant::now();
            for _ in 0..10 {
                diff_copy(&mut work, &src);
                work.copy_from_slice(&dst);
            }
            eprintln!("ab_diff_serial_{label}_64mib_x10: {:?}", started.elapsed());
            let started = Instant::now();
            for _ in 0..10 {
                diff_copy_bulk(&mut work, &src);
                work.copy_from_slice(&dst);
            }
            eprintln!(
                "ab_diff_paralelo_{label}_64mib_x10: {:?}",
                started.elapsed()
            );
        }

        // Compile: frio vs cache (módulo de 2000 funções).
        let big = big_module(2000);
        let engine = shared.borrow().engine.clone();
        let started = Instant::now();
        let _ =
            compile_module(&shared, &engine, &big).unwrap_or_else(|e| panic!("compile frio: {e}"));
        eprintln!("ab_compile_frio_2000funcs: {:?}", started.elapsed());
        let started = Instant::now();
        for _ in 0..10 {
            let _ = compile_module(&shared, &engine, &big)
                .unwrap_or_else(|e| panic!("compile cache: {e}"));
        }
        eprintln!("ab_compile_cache_2000funcs_x10: {:?}", started.elapsed());
    }

    /// O getter `.buffer` não pode apagar escrita JS ainda não
    /// sincronizada p/ o WASM (a cópia JS é a mais nova entre
    /// fronteiras; sincronizar WASM->JS por cima perde a escrita).
    #[test]
    fn buffer_getter_nao_apaga_escrita_js() {
        let mut ctx = context_with_wasm();
        let out = eval_string(
            &mut ctx,
            &rich_instance_script(
                "var heap = new Uint8Array(ex.memory.buffer);
                 heap[500] = 77;
                 var again = new Uint8Array(ex.memory.buffer);
                 var keptInView = again[500];
                 var seenByWasm = ex.load8(500);
                 [keptInView, seenByWasm].join('|')",
            ),
        );
        assert_eq!(out, "77|77");
    }

    /// Memória shared importada em duas instâncias do mesmo
    /// contexto é compartilhada de verdade (escrita numa, leitura
    /// na outra), inclusive via SAB no JS.
    #[test]
    fn memoria_compartilhada_entre_instancias() {
        // Módulo que importa env.memory: duas instâncias com a
        // mesma WebAssembly.Memory compartilham os bytes de
        // verdade no mesmo contexto (base do caminho threads
        // single-thread; entre workers/contextos não compartilha).
        let types = section(
            1,
            &vec_of(&[func_type(&[I32, I32], &[I32]), func_type(&[I32], &[I32])]),
        );
        let imports = section(
            2,
            &vec_of(&[import_entry("env", "memory", 2, &[0x03, 1, 4])]),
        );
        let funcs = section(3, &vec_of(&[vec![0], vec![1]]));
        let exports = section(
            7,
            &vec_of(&[export_entry("store8", 0, 0), export_entry("load8", 0, 1)]),
        );
        let bodies = vec![
            func_body(&[], &[0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00, 0x20, 1]),
            func_body(&[], &[0x20, 0, 0x2c, 0x00, 0x00]),
        ];
        let code = section(10, &vec_of(&bodies));
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(exports);
        module.extend(code);
        let mut ctx = context_with_wasm();
        let script = format!(
            "var mem = new WebAssembly.Memory({{ initial: 1, maximum: 4, shared: true }});
             var module = new WebAssembly.Module({});
             var a = new WebAssembly.Instance(module, {{ env: {{ memory: mem }} }}).exports;
             var b = new WebAssembly.Instance(module, {{ env: {{ memory: mem }} }}).exports;
             a.store8(600, 55);
             var seenByB = b.load8(600);
             var heap = new Uint8Array(mem.buffer);
             var seenByJs = heap[600];
             heap[601] = 66;
             var jsWriteSeenByA = a.load8(601);
             [seenByB, seenByJs, jsWriteSeenByA].join('|')",
            bytes_js(&module)
        );
        let out = eval_string(&mut ctx, &script);
        assert_eq!(out, "55|55|66");
    }

    /// Bench da frente WASM rápido: fronteira JS<->WASM com heap
    /// grande (getter repetido, import por chamada), dispatch e
    /// hash do cache de compilação. `-- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark manual"]
    fn bench_fronteira_heap() {
        let mut ctx = context_with_wasm();
        eval_string(
            &mut ctx,
            &rich_instance_script("globalThis.__ex = ex; 'ok'"),
        );
        // Heap 32 MiB exposto.
        eval_string(
            &mut ctx,
            "globalThis.__ex.memGrow(511); \
             globalThis.__heap = new Uint8Array(globalThis.__ex.memory.buffer); \
             globalThis.__heap[12345] = 7; 'ok'",
        );
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var n = 0; for (var i = 0; i < 200; i++) \
             n += globalThis.__ex.memory.buffer.byteLength; String(n)",
        );
        eprintln!("getter_buffer_32mib_x200: {:?} ({out})", started.elapsed());
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 200; i++) \
             acc += globalThis.__ex.callHost(i, 1); String(acc)",
        );
        eprintln!(
            "import_200_calls_heap_32mib: {:?} ({out})",
            started.elapsed()
        );
        let started = Instant::now();
        let out = eval_string(
            &mut ctx,
            "var acc = 0; for (var i = 0; i < 5000; i++) \
             acc += globalThis.__ex.add(i, 1); String(acc)",
        );
        eprintln!(
            "dispatch_js_wasm_5k_heap_exposto: {:?} ({out})",
            started.elapsed()
        );
        let big = vec![0xabu8; 32 * 1024 * 1024];
        let started = Instant::now();
        let mut acc = 0u64;
        for _ in 0..20 {
            acc ^= module_cache_key(&big).0;
        }
        eprintln!("hash_cache_32mib_x20: {:?} ({acc})", started.elapsed());
    }

    /// Módulo elegível ao JIT: imports só função, sem tabela
    /// exportada nem funcref/externref em assinatura.
    fn jit_module() -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend(section(
            1,
            &vec_of(&[
                func_type(&[I32, I32], &[I32]),
                func_type(&[I32], &[I32]),
                func_type(&[], &[I32]),
            ]),
        ));
        module.extend(section(2, &vec_of(&[import_entry("env", "inc", 0, &[1])])));
        module.extend(section(
            3,
            &vec_of(&[vec![0], vec![1], vec![0], vec![2], vec![1]]),
        ));
        module.extend(section(5, &vec_of(&[vec![0x00, 1]])));
        module.extend(section(6, &vec_of(&[vec![I32, 0x01, 0x41, 41, 0x0b]])));
        module.extend(section(
            7,
            &vec_of(&[
                export_entry("add", 0, 1),
                export_entry("callInc", 0, 2),
                export_entry("div", 0, 3),
                export_entry("bump", 0, 4),
                export_entry("load8", 0, 5),
                export_entry("memory", 2, 0),
                export_entry("g", 3, 0),
            ]),
        ));
        let add = func_body(&[], &[0x20, 0, 0x20, 1, 0x6a]);
        let call_inc = func_body(&[], &[0x20, 0, 0x10, 0]);
        let div = func_body(&[], &[0x20, 0, 0x20, 1, 0x6d]);
        let bump = func_body(&[], &[0x23, 0, 0x41, 1, 0x6a, 0x24, 0, 0x23, 0]);
        let load8 = func_body(&[], &[0x20, 0, 0x2c, 0, 0]);
        module.extend(section(10, &vec_of(&[add, call_inc, div, bump, load8])));
        let mut data = vec![0x00, 0x41, 16, 0x0b];
        data.extend(leb_u(5));
        data.extend_from_slice(b"hello");
        module.extend(section(11, &vec_of(&[data])));
        module
    }

    #[test]
    fn jit_elegivel_compila_nativo_e_rico_cai_p_fallback() {
        let shared: SharedRegistry = Rc::new(RefCell::new(Registry::new(WasmLimits::default())));
        let engine = shared.borrow().engine.clone();
        let (_, jit, _, _, _, _) = compile_module(&shared, &engine, &jit_module())
            .unwrap_or_else(|error| panic!("compile: {error}"));
        assert!(jit.is_some(), "módulo elegível devia compilar no JIT");
        // rich_module exporta tabela + funcref/externref: compila
        // no JIT (GC/tabelas Fase 1), mas a instanciação segue o
        // fallback wasmi (guarda em try_instantiate_jit) p/
        // preservar o comportamento anterior.
        let (_, jit, _, _, _, _) = compile_module(&shared, &engine, &rich_module())
            .unwrap_or_else(|error| panic!("compile rich: {error}"));
        assert!(jit.is_some(), "módulo rico devia compilar no JIT");
    }

    #[test]
    fn jit_via_js_import_memoria_global_trap_e_excecao() {
        let mut ctx = context_with_wasm();
        let script = format!(
            "var module = new WebAssembly.Module({});
             var sentinel = new Error('sentinela-jit');
             var fail = false;
             var instance = new WebAssembly.Instance(module, {{ env: {{
               inc: function (v) {{
                 if (fail) throw sentinel;
                 return v + 1;
               }}
             }} }});
             var ex = instance.exports;
             var heap = new Uint8Array(ex.memory.buffer);
             var hello = String.fromCharCode(heap[16], heap[17]);
             heap[20] = 66;
             var jsWrite = ex.load8(20);
             var trapName = '';
             try {{ ex.div(1, 0); }} catch (e) {{ trapName = e.name; }}
             fail = true;
             var identity = '';
             try {{ ex.callInc(1); }} catch (e) {{
               identity = String(e === sentinel);
             }}
             fail = false;
             [ex.add(20, 22), ex.callInc(41), ex.bump(), ex.g.value,
              hello, jsWrite, trapName, identity,
              ex.add(1, 2)].join('|')",
            bytes_js(&jit_module())
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "42|42|42|42|he|66|RuntimeError|true|3"
        );
    }

    /// Sync preguiçoso do shadow JIT (dirty check): intercala
    /// chamada sem buffer exposto, getter de buffer/global,
    /// escrita JS, global.set, grow e import funcref com
    /// assinatura certa/errada — nada pode ler valor velho nem
    /// reverter escrita do outro lado.
    #[test]
    fn jit_shadow_sync_preguicoso_e_import_funcref() {
        // Módulo que importa env.f: (i32,i32)->i32 e reexporta.
        let mut importer = b"\0asm\x01\0\0\0".to_vec();
        importer.extend(section(1, &vec_of(&[func_type(&[I32, I32], &[I32])])));
        importer.extend(section(2, &vec_of(&[import_entry("env", "f", 0, &[0])])));
        importer.extend(section(3, &vec_of(&[vec![0]])));
        importer.extend(section(7, &vec_of(&[export_entry("callF", 0, 1)])));
        importer.extend(section(
            10,
            &vec_of(&[func_body(&[], &[0x20, 0, 0x20, 1, 0x10, 0])]),
        ));
        let mut ctx = context_with_wasm();
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}),
               {{ env: {{ inc: function (v) {{ return v + 1; }} }} }}).exports;
             var out = [];
             out.push(ex.bump());            // 42, sem buffer exposto
             out.push(ex.g.value);           // 42 (getter sincroniza)
             ex.g.value = 100;
             out.push(ex.bump());            // 101 (set chegou ao JIT)
             var heap = new Uint8Array(ex.memory.buffer);
             out.push(heap[16]);             // 'h' do data segment
             heap[20] = 66;
             out.push(ex.load8(20));         // escrita JS vista
             out.push(ex.memory.grow(1));    // old pages = 1
             var heap2 = new Uint8Array(ex.memory.buffer);
             out.push(heap2.length);         // 131072
             heap2[70000] = 77;
             out.push(ex.load8(70000));      // página nova
             out.push(heap2[16]);            // conteúdo preservado
             var importer = new WebAssembly.Module({});
             var ok = new WebAssembly.Instance(importer, {{ env: {{ f: ex.add }} }});
             out.push(ok.exports.callF(20, 22));  // funcref certo: 42
             try {{
               new WebAssembly.Instance(importer, {{ env: {{ f: ex.bump }} }});
               out.push('sem-erro');
             }} catch (e) {{ out.push(e.name); }}  // ()->i32 != (i32,i32)->i32
             out.join('|')",
            bytes_js(&jit_module()),
            bytes_js(&importer)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "42|42|101|104|66|1|131072|77|104|42|LinkError"
        );
    }

    // -- Pthread Emscripten no host (Fase 2) ---------------------
    // Fixture clang/wasm-ld real + mini-libc declarada (ver
    // tests/fixtures/pthread_fixture.c p/ cobertura e limites).
    const PTHREAD_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/pthread_fixture.wasm");

    fn pthread_fixture_script(extra: &str) -> String {
        format!(
            "var bytes = {};
             var memory = new WebAssembly.Memory(
               {{ initial: 256, maximum: 1024, shared: true }});
             var table = new WebAssembly.Table(
               {{ element: 'anyfunc', initial: 64, maximum: 1024 }});
             var instance = new WebAssembly.Instance(
               new WebAssembly.Module(bytes),
               {{ env: {{ memory: memory,
                          __indirect_function_table: table,
                          host_add: function (a, b) {{ return a + b; }} }} }});
             var ex = instance.exports;
             ex.__wasm_call_ctors();
             ex.init_main();
             {extra}",
            bytes_js(PTHREAD_FIXTURE)
        )
    }

    /// Eval com timeout duro: deadlock de pthread = falha do
    /// teste, nunca suíte travada.
    fn eval_pthread(script: String, limits: WasmLimits) -> String {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut ctx = Context::default();
            install_webassembly_with_limits(&mut ctx, limits).expect("instalar");
            let out = eval_string(&mut ctx, &script);
            let _ = sender.send(out);
        });
        receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("timeout duro de 30s (deadlock pthread?)")
    }

    #[test]
    fn pthread_counter_mutex_tls_e_paralelo() {
        let out = eval_pthread(
            pthread_fixture_script("[ex.test_counter(4, 25000), ex.test_parallel(4)].join('|')"),
            WasmLimits::default(),
        );
        assert_eq!(out, "100000|2407006");
    }

    #[test]
    fn pthread_condvar_proxy_detach_mailbox_atomic() {
        let out = eval_pthread(
            pthread_fixture_script(
                "[ex.test_condvar(), ex.test_proxy(42),
                  ex.test_detach_self(), ex.test_mailbox(),
                  ex.test_atomic_wait_import(), ex.test_exit()].join('|')",
            ),
            WasmLimits::default(),
        );
        assert_eq!(out, "777|43|1|1|120|55");
    }

    #[test]
    fn pthread_hostil_e_futex_morrem_por_deadline() {
        let limits = WasmLimits {
            pthread_deadline: Duration::from_millis(300),
            ..WasmLimits::default()
        };
        let out = eval_pthread(
            pthread_fixture_script(
                "[ex.test_hostile_spawn(), ex.test_hostile_join(),
                  ex.test_futex_spawn(), ex.test_hostile_join(),
                  ex.test_counter(2, 1000)].join('|')",
            ),
            limits,
        );
        // Loop hostil e futex infinito: join devolve
        // PTHREAD_CANCELED (-1); main e outras threads intactas.
        assert_eq!(out, "1|-1|1|-1|2000");
    }

    #[test]
    fn pthread_cancel_cooperativo() {
        let out = eval_pthread(
            pthread_fixture_script("[ex.test_hostile_spawn(), ex.test_cancel()].join('|')"),
            WasmLimits::default(),
        );
        assert_eq!(out, "1|-1");
    }

    #[test]
    fn pthread_caps_threads_e_stack() {
        let limits = WasmLimits {
            max_pthreads: 2,
            pthread_deadline: Duration::from_secs(5),
            ..WasmLimits::default()
        };
        let out = eval_pthread(
            pthread_fixture_script(
                "[ex.test_futex_spawn(), ex.test_futex_spawn(),
                  ex.test_futex_spawn()].join('|')",
            ),
            limits,
        );
        assert_eq!(out, "1|1|-6"); // terceiro = EAGAIN
        let limits = WasmLimits {
            max_pthread_stack_bytes: 1024,
            ..WasmLimits::default()
        };
        let out = eval_pthread(
            pthread_fixture_script("String(ex.test_futex_spawn())"),
            limits,
        );
        assert_eq!(out, "-6"); // stack acima do teto = EAGAIN
    }

    #[test]
    fn pthread_import_nao_suportado_e_assinatura_errada_linkerror() {
        for fixture in [
            include_bytes!("../tests/fixtures/unsupported.wasm").as_slice(),
            include_bytes!("../tests/fixtures/wrongsig.wasm").as_slice(),
        ] {
            let script = format!(
                "var memory = new WebAssembly.Memory(
                   {{ initial: 16, maximum: 1024, shared: true }});
                 try {{
                   new WebAssembly.Instance(
                     new WebAssembly.Module({}),
                     {{ env: {{ memory: memory }} }});
                   'sem-erro';
                 }} catch (e) {{ e.name + ':' + e.message; }}",
                bytes_js(fixture)
            );
            let out = eval_pthread(script, WasmLimits::default());
            assert!(out.starts_with("LinkError:"), "esperado LinkError: {out}");
        }
    }

    #[test]
    fn pthread_memoria_nao_shared_erro_declarado() {
        let script = format!(
            "var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}), {{ env: {{}} }}).exports;
             ex.__wasm_call_ctors();
             String(ex.spawn())",
            bytes_js(include_bytes!("../tests/fixtures/nonshared.wasm"))
        );
        let out = eval_pthread(script, WasmLimits::default());
        assert_eq!(out, "6"); // EAGAIN declarado, sem falso share
    }

    #[test]
    fn pthread_js_fornecido_vence_host() {
        let script = format!(
            "var memory = new WebAssembly.Memory(
               {{ initial: 256, maximum: 1024, shared: true }});
             var table = new WebAssembly.Table(
               {{ element: 'anyfunc', initial: 64, maximum: 1024 }});
             var calls = 0;
             var instance = new WebAssembly.Instance(
               new WebAssembly.Module({}),
               {{ env: {{ memory: memory,
                          __indirect_function_table: table,
                          host_add: function (a, b) {{ return a + b; }},
                          __pthread_create_js: function () {{
                            calls++; return 6;
                          }} }} }});
             var ex = instance.exports;
             ex.__wasm_call_ctors();
             ex.init_main();
             [ex.test_counter(1, 10), calls].join('|')",
            bytes_js(PTHREAD_FIXTURE)
        );
        let out = eval_pthread(script, WasmLimits::default());
        assert_eq!(out, "-6|1");
    }

    #[test]
    fn pthread_tabela_js_funcref_get_set_grow() {
        let out = eval_pthread(
            pthread_fixture_script(
                "var kinds = [];
                 for (var i = 0; i < table.length; i++) {
                   if (table.get(i) !== null) kinds.push(i);
                 }
                 table.set(0, table.get(kinds[0]));
                 [kinds.length > 0, typeof table.get(0),
                  table.grow(1), table.length].join('|')",
            ),
            WasmLimits::default(),
        );
        assert_eq!(out, "true|function|64|65");
    }

    #[test]
    fn pthread_create_sintetico_importado_direto() {
        let script = format!(
            "var memory = new WebAssembly.Memory(
               {{ initial: 16, maximum: 1024, shared: true }});
             var table = new WebAssembly.Table(
               {{ element: 'anyfunc', initial: 64, maximum: 1024 }});
             var ex = new WebAssembly.Instance(
               new WebAssembly.Module({}),
               {{ env: {{ memory: memory,
                          __indirect_function_table: table }} }}).exports;
             ex.__wasm_call_ctors();
             String(ex.run())",
            bytes_js(include_bytes!("../tests/fixtures/synthetic.wasm"))
        );
        let out = eval_pthread(script, WasmLimits::default());
        assert_eq!(out, "42");
    }

    /// Benchmark pontual Fase 2 (rodar com --ignored --nocapture):
    /// create/join repetido + mutex contendido + fib sem regressão.
    #[test]
    #[ignore]
    fn bench_pthread_create_join_mutex_fib() {
        let script = pthread_fixture_script(
            "var t0 = Date.now();
             var rounds = 30; // teto de blocos da fixture: 40
             for (var i = 0; i < rounds; i++) {
               if (ex.test_counter(1, 1) !== 1) throw new Error('counter');
             }
             var createJoinMs = Date.now() - t0;
             t0 = Date.now();
             var counter = ex.test_counter(4, 25000);
             var mutexMs = Date.now() - t0;
             [createJoinMs, rounds, counter, mutexMs].join('|')",
        );
        let out = eval_pthread(script, WasmLimits::default());
        eprintln!("bench pthread (create/join ms|rounds|counter|mutex ms): {out}");
        // fib sem regressão na mesma sessão: módulo mínimo só
        // fib (JIT; o módulo rico cai p/ wasmi por tabela/global).
        let mut fib_module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        fib_module.extend(section(1, &vec_of(&[func_type(&[I32], &[I32])])));
        fib_module.extend(section(3, &vec_of(&[vec![0]])));
        fib_module.extend(section(7, &vec_of(&[export_entry("fib", 0, 0)])));
        fib_module.extend(section(
            10,
            &vec_of(&[func_body(
                &[],
                &[
                    0x20, 0x00, 0x41, 0x02, 0x48, 0x04, 0x7f, 0x20, 0x00, 0x05, 0x20, 0x00, 0x41,
                    0x01, 0x6b, 0x10, 0x00, 0x20, 0x00, 0x41, 0x02, 0x6b, 0x10, 0x00, 0x6a, 0x0b,
                ],
            )]),
        ));
        let mut ctx = context_with_wasm();
        eval_string(
            &mut ctx,
            &format!(
                "globalThis.__ex = new WebAssembly.Instance(
                   new WebAssembly.Module({}), {{}}).exports; 'ok'",
                bytes_js(&fib_module)
            ),
        );
        let started = Instant::now();
        let mut acc = String::new();
        for _ in 0..3 {
            acc = eval_string(&mut ctx, "String(globalThis.__ex.fib(28))");
        }
        eprintln!("bench fib(28) x3: {:?} ({acc})", started.elapsed());
    }
}

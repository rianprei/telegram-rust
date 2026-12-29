//! Dedicated Worker clássico **e module** em Rust puro.
//!
//! Cada Worker é uma **thread própria com um `Context` Boa próprio** —
//! sem DOM, sem `Telegram.WebApp`, sem filesystem/processo. Superfície:
//! `self`, `postMessage`/`onmessage` (structured clone de verdade,
//! ciclos inclusive, **com transfer** de ArrayBuffer detached,
//! MessagePort e OffscreenCanvas nos dois sentidos),
//! `addEventListener("message")`, timers próprios
//! (`setTimeout`/`setInterval`, precisão ~10 ms), `close()`,
//! `importScripts` same-host (só clássico; em module lança
//! `TypeError`, como na spec), `structuredClone` com transfer,
//! `MessageChannel`, `OffscreenCanvas`, `Blob`/`File` e `indexedDB`
//! (mesmo banco da origem, se o host compartilhar). Fonte: código de
//! Blob (`URL.createObjectURL`) ou script do mesmo host resolvido pelo
//! fetch existente do host ([`WorkerFetch`], o mesmo contrato do
//! `resource`/`fetch_resource`: devolve `None` para recusar).
//!
//! Module workers (`new Worker(url, {type: "module", name})`):
//! `import`/`export` de verdade via `ModuleLoader` próprio —
//! specifiers relativos (`./`, `../`, `/`) e URL absoluta same-origin
//! resolvidos pelo mesmo [`WorkerFetch`], cache por href (circular
//! ok), `import.meta.url`, top-level await, e `import()` dinâmico
//! também no clássico. Bare specifier sem import map é `TypeError`
//! (declarado); import de Blob resolve relativo contra a raiz da
//! origem se o host configurou origem, senão erro.
//!
//! Limites: no máximo [`MAX_WORKERS`] por mini app, fila de mensagens
//! limitada nos dois sentidos, script/módulos com teto
//! ([`MAX_MODULES`]), e os mesmos `RuntimeLimits` da página (loop
//! infinito morre, não congela). `terminate()` é cooperativo: marca a
//! flag, acorda waits da thread (`wake_thread_waits`, p/ destravar
//! `Atomics.wait`/wait WASM dormindo) e a thread sai no próximo
//! ponto de controle (entre mensagens/timers; um handler em
//! execução termina pelo limite de loop do Boa; wait WASM também é
//! capado pelo deadline da chamada, que vira trap). Threads-spec:
//! o contexto do Worker é `can_block(true)` e
//! `crossOriginIsolated=true` — `SharedArrayBuffer`/`Atomics` e
//! `WebAssembly.Memory` shared clonados por `postMessage`
//! compartilham bytes/futex com a página de verdade (wait/notify
//! nos dois sentidos). MessagePort na página entrega no tick do
//! host ([`crate::structured_clone::poll_message_ports`]; ver doc de
//! [`deliver_event`] para o hook exato no engine).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use boa_engine::builtins::promise::PromiseState;
use boa_engine::context::ContextBuilder;
use boa_engine::job::{FutureJob, JobQueue, NativeJob};
use boa_engine::module::{Module, ModuleLoader, Referrer};
use boa_engine::object::builtins::JsArray;
use boa_engine::vm::RuntimeLimits;
use boa_engine::{
    js_string, Context, Finalize, JsNativeError, JsString, JsValue, NativeFunction, Source, Trace,
};

use crate::bridge::{
    MAX_JS_STACK_SIZE, MAX_LOOP_ITERATIONS, MAX_MICROTASKS_PER_DRAIN, MAX_PENDING_MICROTASKS,
    MAX_RECURSION_DEPTH,
};
use crate::indexeddb::{install_indexed_db, SharedIndexedDb};
use crate::structured_clone::{
    current_port_registry, install_structured_clone_with_registry, poll_message_ports,
    transfer_list_from_js, CloneLimits, PortRegistry, SharedPortRegistry, StructuredClone,
    TransferMessage,
};

/// Workers simultâneos por mini app (teto duro).
pub const MAX_WORKERS: usize = 4;
/// Teto do script do Worker (mesmo espírito do `MAX_SCRIPT_BYTES`).
pub const MAX_WORKER_SCRIPT_BYTES: usize = 1024 * 1024;
/// Mensagens pendentes por sentido (anti-flood).
pub const MAX_PENDING_MESSAGES: usize = 64;
/// Timers simultâneos dentro de um Worker.
pub const MAX_WORKER_TIMERS: usize = 1024;
/// `importScripts` acumulados por Worker.
pub const MAX_IMPORT_SCRIPTS: usize = 16;
/// Módulos carregados por Worker (entry + imports, com cache).
pub const MAX_MODULES: usize = 64;
/// Bytes somados dos módulos de um Worker.
pub const MAX_MODULE_BYTES_TOTAL: usize = 4 * 1024 * 1024;

pub type WorkerId = u64;

/// Busca same-host do host (mesmo contrato do `resource` do motor:
/// `None` = recusado). Usada para a fonte do Worker e `importScripts`.
pub type WorkerFetch = Box<dyn FnMut(&str) -> Option<Vec<u8>> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerError {
    /// Teto de workers atingido.
    TooManyWorkers,
    /// Fonte recusada (outro host, fetch negou, blob desconhecido).
    SourceRefused(String),
    /// Script acima do teto.
    ScriptTooLarge(usize),
    /// Worker inexistente/encerrado.
    NotFound(WorkerId),
    /// Fila de mensagens cheia.
    QueueFull,
    /// Valor não clonável.
    DataClone(String),
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkerError::TooManyWorkers => {
                write!(f, "worker: limite de {MAX_WORKERS} workers atingido")
            }
            WorkerError::SourceRefused(m) => write!(f, "worker: fonte recusada: {m}"),
            WorkerError::ScriptTooLarge(n) => {
                write!(f, "worker: script de {n} bytes acima do limite")
            }
            WorkerError::NotFound(id) => write!(f, "worker: inexistente ou encerrado: {id}"),
            WorkerError::QueueFull => write!(f, "worker: fila de mensagens cheia"),
            WorkerError::DataClone(m) => write!(f, "worker: {m}"),
        }
    }
}

impl std::error::Error for WorkerError {}

type WorkerResult<T> = Result<T, WorkerError>;

/// Tipo do Worker (`options.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkerKind {
    #[default]
    Classic,
    Module,
}

/// Fonte de um Worker (clássico ou module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerSource {
    /// Código de um Blob (`URL.createObjectURL(new Blob([...]))`).
    Blob(String),
    /// Href same-host (relativo ou absoluto da mesma origem),
    /// resolvido pelo [`WorkerFetch`] do host.
    SameHost(String),
}

/// Evento Worker → página. A mensagem viaja numa célula `take`:
/// [`deliver_event`] recebe `&WorkerEvent` (contrato do bridge) mas
/// materializar consome os endpoints transferidos — entregar duas
/// vezes é no-op na segunda.
pub enum WorkerEvent {
    Message(Arc<Mutex<Option<TransferMessage>>>),
    /// Erro não capturado no Worker (`onerror` na página).
    Error(String),
    /// Worker chamou `close()` (ou a thread encerrou).
    Closed,
}

impl WorkerEvent {
    pub fn message(message: TransferMessage) -> Self {
        WorkerEvent::Message(Arc::new(Mutex::new(Some(message))))
    }
}

impl std::fmt::Debug for WorkerEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkerEvent::Message(cell) => f
                .debug_tuple("Message")
                .field(
                    &cell
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|m| m.clone.clone())),
                )
                .finish(),
            WorkerEvent::Error(m) => f.debug_tuple("Error").field(m).finish(),
            WorkerEvent::Closed => f.write_str("Closed"),
        }
    }
}

enum ToWorker {
    Message(TransferMessage),
}

struct WorkerHandle {
    tx: SyncSender<ToWorker>,
    rx: Receiver<WorkerEvent>,
    terminate_flag: Arc<AtomicBool>,
    /// Thread do Worker (p/ `wake_thread_waits` no terminate).
    thread_id: std::thread::ThreadId,
    join: Option<std::thread::JoinHandle<()>>,
    dead: bool,
}

/// Gerencia os Workers de um mini app. Vive na thread da página;
/// compartilhe com o shim via [`SharedWorkerManager`].
pub struct WorkerManager {
    max_workers: usize,
    origin: Option<String>,
    fetch: Option<Arc<Mutex<WorkerFetch>>>,
    indexed_db: Option<SharedIndexedDb>,
    loop_iteration_limit: u64,
    workers: HashMap<WorkerId, WorkerHandle>,
    zombies: Vec<std::thread::JoinHandle<()>>,
    next_id: WorkerId,
}

/// Handle para a instalação na página (thread principal).
pub type SharedWorkerManager = Rc<RefCell<WorkerManager>>;

impl Default for WorkerManager {
    fn default() -> Self {
        Self::new(MAX_WORKERS)
    }
}

impl WorkerManager {
    /// `max_workers` é limitado a `1..=MAX_WORKERS`.
    pub fn new(max_workers: usize) -> Self {
        WorkerManager {
            max_workers: max_workers.clamp(1, MAX_WORKERS),
            origin: None,
            fetch: None,
            indexed_db: None,
            loop_iteration_limit: MAX_LOOP_ITERATIONS,
            workers: HashMap::new(),
            zombies: Vec::new(),
            next_id: 1,
        }
    }

    /// Origem da página: href absoluto de outra origem é recusado
    /// aqui, antes mesmo do fetch do host.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// Fetch same-host do host (fonte + `importScripts`).
    pub fn with_fetch(mut self, fetch: WorkerFetch) -> Self {
        self.fetch = Some(Arc::new(Mutex::new(fetch)));
        self
    }

    /// Como [`WorkerManager::with_fetch`], com o handle já
    /// compartilhado (o motor usa o mesmo fetch no loader de
    /// módulos da página).
    pub fn with_shared_fetch(mut self, fetch: Arc<Mutex<WorkerFetch>>) -> Self {
        self.fetch = Some(fetch);
        self
    }

    /// Handle do fetch same-host (p/ o loader de módulos da página
    /// reutilizar a mesma política/tetos do host).
    pub fn fetch_handle(&self) -> Option<Arc<Mutex<WorkerFetch>>> {
        self.fetch.clone()
    }

    /// Banco da origem compartilhado com página/Workers.
    pub fn with_indexed_db(mut self, indexed_db: SharedIndexedDb) -> Self {
        self.indexed_db = Some(indexed_db);
        self
    }

    /// Limite de iterações de loop por execução no Worker (default:
    /// o mesmo da página, [`MAX_LOOP_ITERATIONS`]).
    pub fn with_loop_iteration_limit(mut self, limit: u64) -> Self {
        self.loop_iteration_limit = limit.max(1);
        self
    }

    pub fn into_shared(self) -> SharedWorkerManager {
        Rc::new(RefCell::new(self))
    }

    pub fn active_count(&self) -> usize {
        self.workers.values().filter(|w| !w.dead).count()
    }

    fn resolve_source(&self, source: &WorkerSource) -> WorkerResult<(String, String)> {
        match source {
            WorkerSource::Blob(code) => {
                if code.len() > MAX_WORKER_SCRIPT_BYTES {
                    return Err(WorkerError::ScriptTooLarge(code.len()));
                }
                Ok((code.clone(), "blob:".to_string()))
            }
            WorkerSource::SameHost(href) => {
                let href = href.trim();
                if href.is_empty() || href.len() > 2048 {
                    return Err(WorkerError::SourceRefused("href vazio/longo".into()));
                }
                if href.contains("://") {
                    let same_origin = self.origin.as_ref().is_some_and(|origin| {
                        href == origin
                            || href
                                .strip_prefix(origin.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    });
                    if !same_origin {
                        return Err(WorkerError::SourceRefused("script de outra origem".into()));
                    }
                }
                if href.starts_with("//") {
                    return Err(WorkerError::SourceRefused(
                        "href protocol-relative recusado".into(),
                    ));
                }
                let Some(fetch) = &self.fetch else {
                    return Err(WorkerError::SourceRefused(
                        "host não configurou fetch same-host".into(),
                    ));
                };
                let bytes = {
                    let mut guard = fetch
                        .lock()
                        .map_err(|_| WorkerError::SourceRefused("fetch indisponível".into()))?;
                    guard(href)
                }
                .ok_or_else(|| WorkerError::SourceRefused(format!("fetch recusou {href}")))?;
                if bytes.len() > MAX_WORKER_SCRIPT_BYTES {
                    return Err(WorkerError::ScriptTooLarge(bytes.len()));
                }
                Ok((
                    String::from_utf8_lossy(&bytes).into_owned(),
                    href.to_string(),
                ))
            }
        }
    }

    /// Sobe um Worker clássico (thread + Boa próprios).
    pub fn spawn(&mut self, source: WorkerSource) -> WorkerResult<WorkerId> {
        self.spawn_with_kind(source, WorkerKind::Classic, "")
    }

    /// Sobe um module worker (`{type: "module"}`).
    pub fn spawn_module(&mut self, source: WorkerSource) -> WorkerResult<WorkerId> {
        self.spawn_with_kind(source, WorkerKind::Module, "")
    }

    /// Sobe um Worker do tipo/nome dados (`options.name` = `self.name`).
    pub fn spawn_with_kind(
        &mut self,
        source: WorkerSource,
        kind: WorkerKind,
        name: &str,
    ) -> WorkerResult<WorkerId> {
        self.reap_zombies();
        if self.active_count() >= self.max_workers {
            return Err(WorkerError::TooManyWorkers);
        }
        let (code, href) = self.resolve_source(&source)?;
        let (to_tx, to_rx) = std::sync::mpsc::sync_channel::<ToWorker>(MAX_PENDING_MESSAGES);
        let (event_tx, event_rx) =
            std::sync::mpsc::sync_channel::<WorkerEvent>(MAX_PENDING_MESSAGES);
        let terminate_flag = Arc::new(AtomicBool::new(false));
        let thread_flag = Arc::clone(&terminate_flag);
        let indexed_db = self.indexed_db.clone();
        let fetch = self.fetch.clone();
        let loop_limit = self.loop_iteration_limit;
        let origin = self.origin.clone();
        let worker_name = name.chars().take(256).collect::<String>();
        let join = std::thread::Builder::new()
            .name("miniapp-worker".to_string())
            .spawn(move || {
                run_worker(RunWorker {
                    code,
                    href,
                    kind,
                    worker_name,
                    origin,
                    rx: to_rx,
                    events: event_tx,
                    terminate_flag: thread_flag,
                    indexed_db,
                    fetch,
                    loop_iteration_limit: loop_limit,
                })
            })
            .map_err(|e| WorkerError::SourceRefused(format!("thread: {e}")))?;
        let thread_id = join.thread().id();
        let id = self.next_id;
        self.next_id += 1;
        self.workers.insert(
            id,
            WorkerHandle {
                tx: to_tx,
                rx: event_rx,
                terminate_flag,
                thread_id,
                join: Some(join),
                dead: false,
            },
        );
        Ok(id)
    }

    /// `worker.postMessage(value)` da página (valor já clonado).
    pub fn post_message(&mut self, id: WorkerId, value: StructuredClone) -> WorkerResult<()> {
        self.post_transfer(id, TransferMessage::from_clone(value))
    }

    /// `worker.postMessage(value, {transfer})`: mensagem com
    /// endpoints/canvas já extraídos do contexto da página.
    pub fn post_transfer(&mut self, id: WorkerId, message: TransferMessage) -> WorkerResult<()> {
        let handle = self
            .workers
            .get(&id)
            .filter(|w| !w.dead)
            .ok_or(WorkerError::NotFound(id))?;
        handle
            .tx
            .try_send(ToWorker::Message(message))
            .map_err(|e| match e {
                std::sync::mpsc::TrySendError::Full(_) => WorkerError::QueueFull,
                std::sync::mpsc::TrySendError::Disconnected(_) => WorkerError::NotFound(id),
            })
    }

    /// Drena eventos pendentes de todos os Workers (não bloqueia).
    /// O host chama no tick e entrega com [`deliver_event`].
    pub fn poll_events(&mut self) -> Vec<(WorkerId, WorkerEvent)> {
        let mut events = Vec::new();
        let mut finished = Vec::new();
        for (id, handle) in self.workers.iter_mut() {
            loop {
                match handle.rx.try_recv() {
                    Ok(event) => {
                        let closed = matches!(event, WorkerEvent::Closed);
                        events.push((*id, event));
                        if closed {
                            handle.dead = true;
                            finished.push(*id);
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if !handle.dead {
                            handle.dead = true;
                            finished.push(*id);
                        }
                        break;
                    }
                }
            }
        }
        for id in finished {
            if let Some(mut handle) = self.workers.remove(&id) {
                if let Some(join) = handle.join.take() {
                    self.zombies.push(join);
                }
            }
        }
        self.reap_zombies();
        events
    }

    /// `worker.terminate()`: cooperativo, sem evento para a página.
    /// Além da flag, acorda qualquer wait da thread do Worker
    /// (`Atomics.wait` JS ou `memory.atomic.wait` WASM, em qualquer
    /// buffer) p/ o join não travar num futex dormindo; o handler
    /// acordado vê a flag no próximo ponto de controle (ou o
    /// deadline da chamada WASM trapa a espera).
    pub fn terminate(&mut self, id: WorkerId) {
        if let Some(mut handle) = self.workers.remove(&id) {
            handle.terminate_flag.store(true, Ordering::SeqCst);
            boa_engine::object::builtins::wake_thread_waits(handle.thread_id);
            drop(handle.tx);
            if let Some(join) = handle.join.take() {
                if join.is_finished() {
                    self.zombies.push(join);
                } else {
                    // Wake único pode chegar antes de o waiter se
                    // registrar no futex (corrida terminate x entrada
                    // no wait) e se perder: um reaper acorda a
                    // thread até ela sair e faz o join. Handler que
                    // volta a esperar em loop é acordado de novo a
                    // cada volta (e morre pelo limite de loop/
                    // deadline, como qualquer handler).
                    let thread_id = handle.thread_id;
                    let reaper = std::thread::Builder::new()
                        .name("miniapp-worker-reaper".to_string())
                        .spawn(move || {
                            while !join.is_finished() {
                                boa_engine::object::builtins::wake_thread_waits(thread_id);
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            let _ = join.join();
                        });
                    match reaper {
                        Ok(reaper) => self.zombies.push(reaper),
                        Err(_) => self.reap_zombies(),
                    }
                }
            }
        }
        self.reap_zombies();
    }

    pub fn terminate_all(&mut self) {
        let ids: Vec<WorkerId> = self.workers.keys().copied().collect();
        for id in ids {
            self.terminate(id);
        }
    }

    fn reap_zombies(&mut self) {
        let mut pending = Vec::new();
        for join in self.zombies.drain(..) {
            if join.is_finished() {
                let _ = join.join();
            } else {
                pending.push(join);
            }
        }
        self.zombies = pending;
    }
}

impl Drop for WorkerManager {
    fn drop(&mut self) {
        self.terminate_all();
        // Join bloqueante é seguro: handler em execução morre pelo
        // limite de loop; entre handlers a flag encerra a thread.
        for join in self.zombies.drain(..) {
            let _ = join.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Thread do Worker
// ---------------------------------------------------------------------------

/// Fila de microtasks com teto (mesmo desenho do `BoundedJobQueue` da
/// ponte, que é privado): promise em loop não trava a thread e o
/// panic conhecido do Boa 0.20 ao converter erro de limite é capturado.
struct BoundedJobQueue {
    jobs: RefCell<std::collections::VecDeque<NativeJob>>,
    limit_error: RefCell<Option<String>>,
}

impl BoundedJobQueue {
    fn new() -> Self {
        BoundedJobQueue {
            jobs: RefCell::default(),
            limit_error: RefCell::default(),
        }
    }
    fn note_limit(&self, message: String) {
        let mut slot = self.limit_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(message);
        }
    }
    fn take_limit_error(&self) -> Option<String> {
        self.limit_error.borrow_mut().take()
    }
}

impl JobQueue for BoundedJobQueue {
    fn enqueue_promise_job(&self, job: NativeJob, _context: &mut Context) {
        let mut jobs = self.jobs.borrow_mut();
        if jobs.len() >= MAX_PENDING_MICROTASKS {
            drop(jobs);
            self.note_limit("limite de microtasks pendentes excedido".to_string());
            return;
        }
        jobs.push_back(job);
    }

    fn run_jobs(&self, context: &mut Context) {
        for _ in 0..MAX_MICROTASKS_PER_DRAIN {
            let Some(job) = self.jobs.borrow_mut().pop_front() else {
                return;
            };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.call(context)));
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    self.jobs.borrow_mut().clear();
                    if e.as_native().is_some_and(|n| n.is_runtime_limit()) {
                        self.note_limit(e.to_string());
                    }
                    return;
                }
                Err(_) => {
                    self.jobs.borrow_mut().clear();
                    self.note_limit("limite de execução excedido em microtask".to_string());
                    return;
                }
            }
        }
        if !self.jobs.borrow().is_empty() {
            self.jobs.borrow_mut().clear();
            self.note_limit("limite de microtasks por drenagem excedido".to_string());
        }
    }

    fn enqueue_future_job(&self, future: FutureJob, context: &mut Context) {
        // Só o host enfileira future jobs; bloqueia até resolver,
        // igual à SimpleJobQueue/ponte.
        use std::future::Future;
        use std::task::{Context as TaskContext, Poll, Wake, Waker};
        struct ThreadWaker(std::thread::Thread);
        impl Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }
        let mut future = Box::pin(future);
        let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = TaskContext::from_waker(&waker);
        let job = loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(value) => break value,
                Poll::Pending => std::thread::park(),
            }
        };
        self.enqueue_promise_job(job, context);
    }
}

/// Captura das funções nativas do Worker (só dados Rust, sem GC).
struct WorkerCapture {
    events: SyncSender<WorkerEvent>,
    closed: Rc<Cell<bool>>,
    fetch: Option<Arc<Mutex<WorkerFetch>>>,
    imports: Rc<Cell<usize>>,
    registry: SharedPortRegistry,
}

impl Finalize for WorkerCapture {}

// SAFETY: nenhum objeto GC do Boa dentro da captura.
unsafe impl Trace for WorkerCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

fn send_event(tx: &SyncSender<WorkerEvent>, event: WorkerEvent) {
    // Fila cheia: descarta o evento em vez de travar o Worker
    // (postMessage do Worker lança quando cheia; erro/closed são
    // best-effort para não bloquear a thread).
    let _ = tx.try_send(event);
}

struct RunWorker {
    code: String,
    href: String,
    kind: WorkerKind,
    worker_name: String,
    origin: Option<String>,
    rx: Receiver<ToWorker>,
    events: SyncSender<WorkerEvent>,
    terminate_flag: Arc<AtomicBool>,
    indexed_db: Option<SharedIndexedDb>,
    fetch: Option<Arc<Mutex<WorkerFetch>>>,
    loop_iteration_limit: u64,
}

fn run_worker(args: RunWorker) {
    let RunWorker {
        code,
        href: name,
        kind,
        worker_name,
        origin,
        rx,
        events,
        terminate_flag,
        indexed_db,
        fetch,
        loop_iteration_limit,
    } = args;
    let closed = Rc::new(Cell::new(false));
    let registry = PortRegistry::new().into_shared();
    let job_queue = Rc::new(BoundedJobQueue::new());
    let loader = Rc::new(WorkerModuleLoader::new(fetch.clone(), origin.clone()));
    // can_block(true): Worker pode bloquear em Atomics.wait e em
    // memory.atomic.wait (main thread não pode). Exige ser o único
    // contexto da thread — é (uma thread por Worker).
    let mut ctx = match ContextBuilder::new()
        .can_block(true)
        .job_queue(Rc::clone(&job_queue))
        .module_loader(Rc::clone(&loader))
        .build()
    {
        Ok(ctx) => ctx,
        Err(e) => {
            send_event(&events, WorkerEvent::Error(format!("contexto: {e}")));
            send_event(&events, WorkerEvent::Closed);
            return;
        }
    };
    let mut limits = RuntimeLimits::default();
    limits.set_loop_iteration_limit(loop_iteration_limit);
    limits.set_recursion_limit(MAX_RECURSION_DEPTH);
    limits.set_stack_size_limit(MAX_JS_STACK_SIZE);
    ctx.set_runtime_limits(limits);

    let capture = Rc::new(WorkerCapture {
        events: events.clone(),
        closed: Rc::clone(&closed),
        fetch,
        imports: Rc::new(Cell::new(0)),
        registry: Rc::clone(&registry),
    });
    // NativeFunction exige captura Trace; Rc<WorkerCapture> não é, então
    // cada função recebe um clone raso dos campos (todos baratos).
    let make_capture = || WorkerCapture {
        events: capture.events.clone(),
        closed: Rc::clone(&capture.closed),
        fetch: capture.fetch.clone(),
        imports: Rc::clone(&capture.imports),
        registry: Rc::clone(&capture.registry),
    };
    let post = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WorkerCapture, ctx| {
            let value = args.first().cloned().unwrap_or_else(JsValue::undefined);
            let transfer = transfer_list_from_js(args.get(1), ctx)
                .map_err(|e| JsNativeError::typ().with_message(format!("{}: {e}", e.name())))?;
            let message = StructuredClone::from_js_with_transfer(
                ctx,
                &value,
                &transfer,
                &CloneLimits::default(),
                &capture.registry,
            )
            .map_err(|e| JsNativeError::typ().with_message(format!("{}: {e}", e.name())))?;
            capture
                .events
                .try_send(WorkerEvent::message(message))
                .map_err(|_| JsNativeError::typ().with_message("postMessage: fila cheia"))?;
            Ok(JsValue::undefined())
        },
        make_capture(),
    );
    let close = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, capture: &WorkerCapture, _ctx| {
            capture.closed.set(true);
            Ok(JsValue::undefined())
        },
        make_capture(),
    );
    let report_error = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WorkerCapture, _ctx| {
            let message = args
                .first()
                .and_then(|v| match v {
                    JsValue::String(s) => Some(s.to_std_string_lossy()),
                    _ => None,
                })
                .unwrap_or_else(|| "erro no worker".to_string());
            send_event(&capture.events, WorkerEvent::Error(message));
            Ok(JsValue::undefined())
        },
        make_capture(),
    );
    let import_script = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &WorkerCapture, ctx| {
            let href = args
                .first()
                .and_then(|v| match v {
                    JsValue::String(s) => Some(s.to_std_string_lossy()),
                    _ => None,
                })
                .ok_or_else(|| JsNativeError::typ().with_message("importScripts espera URL"))?;
            if capture.imports.get() >= MAX_IMPORT_SCRIPTS {
                return Err(JsNativeError::typ()
                    .with_message("importScripts: limite atingido")
                    .into());
            }
            if href.contains("://") || href.starts_with("//") {
                return Err(JsNativeError::typ()
                    .with_message("importScripts: só same-host relativo")
                    .into());
            }
            let Some(fetch) = &capture.fetch else {
                return Err(JsNativeError::typ()
                    .with_message("importScripts: host sem fetch same-host")
                    .into());
            };
            let bytes = {
                let mut guard = fetch.lock().map_err(|_| {
                    JsNativeError::typ().with_message("importScripts: fetch indisponível")
                })?;
                guard(&href)
            }
            .ok_or_else(|| JsNativeError::typ().with_message("importScripts: fetch recusou"))?;
            if bytes.len() > MAX_WORKER_SCRIPT_BYTES {
                return Err(JsNativeError::typ()
                    .with_message("importScripts: script acima do limite")
                    .into());
            }
            capture.imports.set(capture.imports.get() + 1);
            let code = String::from_utf8_lossy(&bytes).into_owned();
            ctx.eval(Source::from_bytes(code.as_bytes()))?;
            Ok(JsValue::undefined())
        },
        make_capture(),
    );
    for (global, func) in [
        ("__tg_worker_post", post),
        ("__tg_worker_close", close),
        ("__tg_worker_error", report_error),
        ("__tg_worker_import", import_script),
    ] {
        if ctx
            .register_global_builtin_callable(JsString::from(global), 2, func)
            .is_err()
        {
            send_event(
                &events,
                WorkerEvent::Error("falha ao registrar globais do worker".into()),
            );
            send_event(&events, WorkerEvent::Closed);
            return;
        }
    }
    if let Err(e) = install_structured_clone_with_registry(&mut ctx, &registry) {
        send_event(&events, WorkerEvent::Error(e.to_string()));
    }
    // WebAssembly no Worker (registro próprio do contexto;
    // memória shared atravessa via structured clone/postMessage).
    // Variante worker: can_block=true no JIT + crossOriginIsolated.
    if let Err(e) = crate::wasm::install_webassembly_worker(&mut ctx) {
        send_event(&events, WorkerEvent::Error(format!("WebAssembly: {e}")));
    }
    if let Some(shared) = indexed_db {
        if let Err(e) = install_indexed_db(&mut ctx, shared) {
            send_event(&events, WorkerEvent::Error(e.to_string()));
        }
    }
    let shim = WORKER_SHIM_JS
        .replace(
            "__TG_WORKER_NAME__",
            &serde_json::Value::String(name.clone()).to_string(),
        )
        .replace(
            "__TG_WORKER_SELF_NAME__",
            &serde_json::Value::String(worker_name).to_string(),
        )
        .replace(
            "__TG_WORKER_IS_MODULE__",
            if kind == WorkerKind::Module {
                "true"
            } else {
                "false"
            },
        );
    if let Err(e) = ctx.eval(Source::from_bytes(shim.as_bytes())) {
        send_event(&events, WorkerEvent::Error(format!("shim: {e}")));
        send_event(&events, WorkerEvent::Closed);
        return;
    }
    // Script/módulo inicial: erro vira onerror na página; o Worker
    // segue vivo para mensagens/timers, como no navegador.
    let mut module_promise = None;
    match kind {
        WorkerKind::Classic => {
            if let Err(e) = ctx.eval(Source::from_bytes(code.as_bytes())) {
                send_event(&events, WorkerEvent::Error(e.to_string()));
            }
        }
        WorkerKind::Module => {
            let source = Source::from_bytes(code.as_bytes()).with_path(std::path::Path::new(&name));
            match Module::parse(source, None, &mut ctx) {
                Ok(module) => {
                    loader.register_entry(&name, module.clone());
                    module_promise = Some(module.load_link_evaluate(&mut ctx));
                }
                Err(e) => send_event(&events, WorkerEvent::Error(e.to_string())),
            }
        }
    }
    drain_jobs(&mut ctx, &job_queue, &events);
    check_module_promise(&mut module_promise, &events);

    let start = Instant::now();
    loop {
        if terminate_flag.load(Ordering::SeqCst) || closed.get() {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(ToWorker::Message(message)) => {
                if terminate_flag.load(Ordering::SeqCst) {
                    break;
                }
                dispatch_message(&mut ctx, message, &registry, &events);
                drain_jobs(&mut ctx, &job_queue, &events);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        // MessagePorts do Worker (entangled com a página ou locais).
        if let Err(e) = poll_message_ports(&mut ctx, &registry) {
            send_event(&events, WorkerEvent::Error(e));
        }
        // Timers próprios: tick com relógio monotônico da thread.
        let now_ms = start.elapsed().as_millis() as u64;
        let tick = format!("__worker_tick({now_ms})");
        if let Err(e) = ctx.eval(Source::from_bytes(tick.as_bytes())) {
            send_event(&events, WorkerEvent::Error(e.to_string()));
        }
        drain_jobs(&mut ctx, &job_queue, &events);
        check_module_promise(&mut module_promise, &events);
    }
    send_event(&events, WorkerEvent::Closed);
}

/// Top-level await: rejeição tardia do módulo entry vira onerror.
fn check_module_promise(
    promise: &mut Option<boa_engine::object::builtins::JsPromise>,
    events: &SyncSender<WorkerEvent>,
) {
    let Some(p) = promise.as_ref() else {
        return;
    };
    match p.state() {
        PromiseState::Pending => {}
        PromiseState::Fulfilled(_) => *promise = None,
        PromiseState::Rejected(reason) => {
            send_event(events, WorkerEvent::Error(format!("módulo: {reason:?}")));
            *promise = None;
        }
    }
}

fn drain_jobs(ctx: &mut Context, queue: &BoundedJobQueue, events: &SyncSender<WorkerEvent>) {
    ctx.run_jobs();
    if let Some(message) = queue.take_limit_error() {
        send_event(events, WorkerEvent::Error(message));
    }
}

fn dispatch_message(
    ctx: &mut Context,
    message: TransferMessage,
    registry: &SharedPortRegistry,
    events: &SyncSender<WorkerEvent>,
) {
    let (data, ports) = match message.materialize(ctx, registry) {
        Ok(pair) => pair,
        Err(e) => {
            send_event(events, WorkerEvent::Error(e.to_string()));
            return;
        }
    };
    let ports_array = JsArray::new(ctx);
    for port in ports {
        if ports_array.push(port, ctx).is_err() {
            send_event(events, WorkerEvent::Error("event.ports".into()));
            return;
        }
    }
    let global = ctx.global_object();
    let dispatch = match global.get(js_string!("__worker_dispatch"), ctx) {
        Ok(v) => v,
        Err(e) => {
            send_event(events, WorkerEvent::Error(e.to_string()));
            return;
        }
    };
    if let Some(func) = dispatch.as_object() {
        if let Err(e) = func.call(
            &JsValue::undefined(),
            &[data, JsValue::from(ports_array)],
            ctx,
        ) {
            send_event(events, WorkerEvent::Error(e.to_string()));
        }
    }
}

// ---------------------------------------------------------------------------
// ModuleLoader do Worker: same-host via WorkerFetch, cache por href
// ---------------------------------------------------------------------------

/// Loader de módulos same-host (Worker; reutilizável pelo engine
/// para o contexto da página — sem ele o Boa usa o
/// `SimpleModuleLoader` de filesystem com raiz no cwd, que página
/// não-confiável não pode enxergar).
pub struct WorkerModuleLoader {
    fetch: Option<Arc<Mutex<WorkerFetch>>>,
    origin: Option<String>,
    cache: RefCell<HashMap<String, Module>>,
    loaded: Cell<usize>,
    bytes: Cell<usize>,
}

impl WorkerModuleLoader {
    pub fn new(fetch: Option<Arc<Mutex<WorkerFetch>>>, origin: Option<String>) -> Self {
        WorkerModuleLoader {
            fetch,
            origin,
            cache: RefCell::new(HashMap::new()),
            loaded: Cell::new(0),
            bytes: Cell::new(0),
        }
    }

    /// Registra o módulo entry no cache: import circular de volta
    /// para ele resolve para a mesma instância (spec).
    pub(crate) fn register_entry(&self, href: &str, module: Module) {
        self.cache.borrow_mut().insert(href.to_string(), module);
    }

    fn load(&self, href: &str, ctx: &mut Context) -> Result<Module, String> {
        if let Some(module) = self.cache.borrow().get(href) {
            return Ok(module.clone());
        }
        if self.loaded.get() >= MAX_MODULES {
            return Err(format!("limite de {MAX_MODULES} módulos atingido"));
        }
        let Some(fetch) = &self.fetch else {
            return Err("host não configurou fetch same-host para módulos".into());
        };
        let bytes = {
            let mut guard = fetch
                .lock()
                .map_err(|_| "fetch de módulo indisponível".to_string())?;
            guard(href)
        }
        .ok_or_else(|| format!("fetch recusou módulo {href}"))?;
        if bytes.len() > MAX_WORKER_SCRIPT_BYTES {
            return Err(format!("módulo {href} acima do limite"));
        }
        if self.bytes.get() + bytes.len() > MAX_MODULE_BYTES_TOTAL {
            return Err("limite total de bytes de módulos atingido".into());
        }
        self.loaded.set(self.loaded.get() + 1);
        self.bytes.set(self.bytes.get() + bytes.len());
        let code = String::from_utf8_lossy(&bytes).into_owned();
        let source = Source::from_bytes(code.as_bytes()).with_path(std::path::Path::new(href));
        let module = Module::parse(source, None, ctx).map_err(|e| format!("módulo {href}: {e}"))?;
        self.cache
            .borrow_mut()
            .insert(href.to_string(), module.clone());
        Ok(module)
    }
}

impl ModuleLoader for WorkerModuleLoader {
    fn load_imported_module(
        &self,
        referrer: Referrer,
        specifier: JsString,
        finish_load: Box<dyn FnOnce(boa_engine::JsResult<Module>, &mut Context)>,
        context: &mut Context,
    ) {
        let spec = specifier.to_std_string_lossy();
        let referrer_path = referrer.path().map(|p| p.to_string_lossy().into_owned());
        let result = resolve_module_href(&spec, referrer_path.as_deref(), self.origin.as_deref())
            .and_then(|href| self.load(&href, context))
            .map_err(|message| {
                boa_engine::JsError::from(
                    JsNativeError::typ().with_message(format!("import '{spec}': {message}")),
                )
            });
        finish_load(result, context);
    }

    fn init_import_meta(
        &self,
        import_meta: &boa_engine::JsObject,
        module: &Module,
        context: &mut Context,
    ) {
        let url = module
            .path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _ = import_meta.set(
            js_string!("url"),
            JsValue::from(JsString::from(url.as_str())),
            true,
            context,
        );
    }
}

/// Resolve um specifier de import para o href que o [`WorkerFetch`]
/// entende. Relativo/absoluto same-host apenas; bare specifier e
/// cross-origin são erro (sem import maps neste motor).
fn resolve_module_href(
    spec: &str,
    referrer: Option<&str>,
    origin: Option<&str>,
) -> Result<String, String> {
    let spec = spec.trim();
    if spec.is_empty() || spec.len() > 2048 {
        return Err("specifier vazio/longo".into());
    }
    if spec.starts_with("blob:") || spec.starts_with("data:") {
        return Err("import de blob:/data: não suportado".into());
    }
    if spec.starts_with("//") {
        return Err("specifier protocol-relative recusado".into());
    }
    if spec.contains("://") {
        let same_origin = origin.is_some_and(|origin| {
            spec == origin
                || spec
                    .strip_prefix(origin)
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if !same_origin {
            return Err("import de outra origem recusado".into());
        }
        return Ok(spec.to_string());
    }
    if let Some(path) = spec.strip_prefix('/') {
        return Ok(normalize_href_path(&format!("/{path}")));
    }
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return Err("bare specifier sem import map não suportado".into());
    }
    // Relativo ao diretório do referrer.
    let base_dir = match referrer {
        Some(r) if r.starts_with("blob:") => {
            if origin.is_none() {
                return Err("import relativo de Worker de Blob sem origem configurada".into());
            }
            "/".to_string()
        }
        Some(r) => match r.rfind('/') {
            Some(idx) => r[..=idx].to_string(),
            None => "/".to_string(),
        },
        None => "/".to_string(),
    };
    // Referrer URL absoluta same-origin: normaliza só o caminho e
    // devolve URL completa (o fetch do host já aceita esse formato
    // para a fonte do Worker).
    if let Some(origin) = origin {
        if let Some(rest) = base_dir.strip_prefix(origin) {
            let joined = format!("{rest}{spec}");
            return Ok(format!("{origin}{}", normalize_href_path(&joined)));
        }
    }
    Ok(normalize_href_path(&format!("{base_dir}{spec}")))
}

/// Normaliza `.`/`..` de um caminho href (clampa na raiz).
fn normalize_href_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Shim do escopo global do Worker (`self`).
pub const WORKER_SHIM_JS: &str = r#"
(function () {
  var post = globalThis.__tg_worker_post;
  var closeNative = globalThis.__tg_worker_close;
  var reportError = globalThis.__tg_worker_error;
  var importNative = globalThis.__tg_worker_import;
  delete globalThis.__tg_worker_post;
  delete globalThis.__tg_worker_close;
  delete globalThis.__tg_worker_error;
  delete globalThis.__tg_worker_import;
  var listeners = { message: [], error: [] };
  globalThis.self = globalThis;
  globalThis.crossOriginIsolated = true;
  if (typeof globalThis.atob !== "function") {
    globalThis.atob = function (input) {
      var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      var str = String(input).replace(/=+$/, "");
      var output = "";
      var buffer = 0, bits = 0;
      for (var i = 0; i < str.length; i++) {
        var value = chars.indexOf(str.charAt(i));
        if (value < 0) {
          var err = new Error("atob: caractere inválido");
          err.name = "InvalidCharacterError";
          throw err;
        }
        buffer = (buffer << 6) | value;
        bits += 6;
        if (bits >= 8) {
          bits -= 8;
          output += String.fromCharCode((buffer >> bits) & 0xff);
        }
      }
      return output;
    };
  }
  if (typeof globalThis.btoa !== "function") {
    globalThis.btoa = function (input) {
      var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      var str = String(input);
      var output = "";
      for (var i = 0; i < str.length; i += 3) {
        var a = str.charCodeAt(i);
        var b = i + 1 < str.length ? str.charCodeAt(i + 1) : 0;
        var c = i + 2 < str.length ? str.charCodeAt(i + 2) : 0;
        if (a > 255 || b > 255 || c > 255) {
          var err = new Error("btoa: fora de Latin1");
          err.name = "InvalidCharacterError";
          throw err;
        }
        output += chars.charAt(a >> 2);
        output += chars.charAt(((a & 3) << 4) | (b >> 4));
        output += i + 1 < str.length ? chars.charAt(((b & 15) << 2) | (c >> 6)) : "=";
        output += i + 2 < str.length ? chars.charAt(c & 63) : "=";
      }
      return output;
    };
  }
  globalThis.onmessage = null;
  globalThis.onerror = null;
  globalThis.postMessage = function (value, options) {
    var transfer = !options ? []
      : Array.isArray(options) ? options : (options.transfer || []);
    // Blob/File binários viajam como marker byte-exato do
    // IndexedDB (o codec _text degradaria os bytes).
    var hooks = globalThis.__tg_idb_blob_hooks;
    if (hooks && hooks.prepare) value = hooks.prepare(value);
    try { post(value, transfer); }
    catch (e) {
      var msg = String((e && e.message) || e);
      var match = /^([A-Za-z]+Error): (.*)$/.exec(msg);
      var out = new Error(match ? match[2] : msg);
      out.name = match ? match[1] : "DataCloneError";
      throw out;
    }
  };
  globalThis.close = function () { closeNative(); };
  globalThis.importScripts = function () {
    if (__TG_WORKER_IS_MODULE__) {
      throw new TypeError("importScripts não existe em module worker (use import)");
    }
    for (var i = 0; i < arguments.length; i++) importNative(String(arguments[i]));
  };
  globalThis.addEventListener = function (type, fn) {
    (listeners[type] = listeners[type] || []).push(fn);
  };
  globalThis.removeEventListener = function (type, fn) {
    listeners[type] = (listeners[type] || []).filter(function (f) { return f !== fn; });
  };
  globalThis.__worker_dispatch = function (data, ports) {
    var hooks = globalThis.__tg_idb_blob_hooks;
    if (hooks && hooks.restore) data = hooks.restore(data);
    var event = { type: "message", data: data, origin: "",
      ports: ports || [], target: globalThis, currentTarget: globalThis };
    try {
      if (typeof globalThis.onmessage === "function") globalThis.onmessage(event);
      (listeners.message || []).slice().forEach(function (fn) { fn(event); });
    } catch (e) {
      reportError(String((e && e.message) || e));
    }
  };
  var timers = [];
  var timerSeq = 1;
  var nowMs = 0;
  globalThis.setTimeout = function (fn, ms) {
    var args = Array.prototype.slice.call(arguments, 2);
    if (timers.length >= 1024) return 0;
    var id = timerSeq++;
    timers.push({ id: id, due: nowMs + Math.max(0, ms || 0),
      fn: function () { fn.apply(null, args); }, interval: 0 });
    return id;
  };
  globalThis.setInterval = function (fn, ms) {
    var args = Array.prototype.slice.call(arguments, 2);
    if (timers.length >= 1024) return 0;
    var id = timerSeq++;
    var every = Math.max(1, ms || 0);
    timers.push({ id: id, due: nowMs + every,
      fn: function () { fn.apply(null, args); }, interval: every });
    return id;
  };
  globalThis.clearTimeout = function (id) {
    timers = timers.filter(function (t) { return t.id !== id; });
  };
  globalThis.clearInterval = globalThis.clearTimeout;
  globalThis.__worker_tick = function (now) {
    nowMs = now;
    var due = timers.filter(function (t) { return t.due <= now; });
    timers = timers.filter(function (t) { return t.due > now; });
    due.forEach(function (t) {
      try { t.fn(); } catch (e) { reportError(String((e && e.message) || e)); }
      if (t.interval > 0) { t.due = now + t.interval; timers.push(t); }
    });
  };
  if (typeof globalThis.queueMicrotask !== "function") {
    globalThis.queueMicrotask = function (fn) { Promise.resolve().then(fn); };
  }
  globalThis.console = { log: function () {}, warn: function () {},
    error: function () {}, info: function () {}, debug: function () {} };
  globalThis.navigator = { userAgent: "telegram-rust-miniapp-worker", language: "pt-BR" };
  globalThis.location = { href: __TG_WORKER_NAME__ };
  globalThis.name = __TG_WORKER_SELF_NAME__;
})();
"#;

// ---------------------------------------------------------------------------
// Lado da página: classe Worker + entrega de eventos
// ---------------------------------------------------------------------------

struct ManagerCapture {
    manager: SharedWorkerManager,
    registry: SharedPortRegistry,
}

impl Finalize for ManagerCapture {}

// SAFETY: só Rc<RefCell<..>> com dados Rust; nenhum objeto GC.
unsafe impl Trace for ManagerCapture {
    unsafe fn trace(&self, _tracer: &mut boa_engine::gc::Tracer) {}
    unsafe fn trace_non_roots(&self) {}
    fn run_finalizer(&self) {}
}

fn worker_js_error(error: &WorkerError) -> boa_engine::JsError {
    let name = match error {
        WorkerError::DataClone(_) => "DataCloneError",
        WorkerError::TooManyWorkers | WorkerError::QueueFull => "QuotaExceededError",
        _ => "Error",
    };
    JsNativeError::typ()
        .with_message(format!("{name}: {error}"))
        .into()
}

/// Registra a classe `Worker` (+ registro de Blob URL) no contexto da
/// página, reutilizando o registry de ports corrente da thread (o
/// que [`crate::structured_clone::install_structured_clone`] criou).
/// O host entrega eventos com [`deliver_event`] no tick.
pub fn install_worker_globals(ctx: &mut Context, manager: SharedWorkerManager) -> WorkerResult<()> {
    let registry = current_port_registry();
    install_worker_globals_with_registry(ctx, manager, &registry)
}

/// Como [`install_worker_globals`], com registry explícito (o mesmo
/// de `install_structured_clone_with_registry` + tick do host).
pub fn install_worker_globals_with_registry(
    ctx: &mut Context,
    manager: SharedWorkerManager,
    registry: &SharedPortRegistry,
) -> WorkerResult<()> {
    let spawn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &ManagerCapture, _ctx| {
            let raw = args
                .first()
                .and_then(|v| match v {
                    JsValue::String(s) => Some(s.to_std_string_lossy()),
                    _ => None,
                })
                .ok_or_else(|| {
                    JsNativeError::typ().with_message("__tg_worker_spawn espera JSON")
                })?;
            let req: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|_| JsNativeError::typ().with_message("JSON inválido"))?;
            let source = match req.get("kind").and_then(|v| v.as_str()) {
                Some("blob") => WorkerSource::Blob(
                    req.get("code")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                ),
                Some("url") => WorkerSource::SameHost(
                    req.get("href")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                ),
                _ => {
                    return Err(JsNativeError::typ()
                        .with_message("fonte de worker desconhecida")
                        .into())
                }
            };
            let kind = match req.get("type").and_then(|v| v.as_str()) {
                Some("module") => WorkerKind::Module,
                _ => WorkerKind::Classic,
            };
            let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let id = capture
                .manager
                .borrow_mut()
                .spawn_with_kind(source, kind, name)
                .map_err(|e| worker_js_error(&e))?;
            Ok(JsValue::from(id))
        },
        ManagerCapture {
            manager: Rc::clone(&manager),
            registry: Rc::clone(registry),
        },
    );
    let post = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &ManagerCapture, ctx| {
            let id = args
                .first()
                .and_then(|v| v.as_number())
                .ok_or_else(|| JsNativeError::typ().with_message("worker id ausente"))?
                as WorkerId;
            let value = args.get(1).cloned().unwrap_or_else(JsValue::undefined);
            let transfer = transfer_list_from_js(args.get(2), ctx)
                .map_err(|e| JsNativeError::typ().with_message(format!("{}: {e}", e.name())))?;
            let message = StructuredClone::from_js_with_transfer(
                ctx,
                &value,
                &transfer,
                &CloneLimits::default(),
                &capture.registry,
            )
            .map_err(|e| JsNativeError::typ().with_message(format!("{}: {e}", e.name())))?;
            capture
                .manager
                .borrow_mut()
                .post_transfer(id, message)
                .map_err(|e| worker_js_error(&e))?;
            Ok(JsValue::undefined())
        },
        ManagerCapture {
            manager: Rc::clone(&manager),
            registry: Rc::clone(registry),
        },
    );
    let terminate = NativeFunction::from_copy_closure_with_captures(
        |_this, args, capture: &ManagerCapture, _ctx| {
            if let Some(id) = args.first().and_then(|v| v.as_number()) {
                capture.manager.borrow_mut().terminate(id as WorkerId);
            }
            Ok(JsValue::undefined())
        },
        ManagerCapture {
            manager,
            registry: Rc::clone(registry),
        },
    );
    for (global, func, len) in [
        ("__tg_worker_spawn", spawn, 1usize),
        ("__tg_worker_post", post, 3),
        ("__tg_worker_terminate", terminate, 1),
    ] {
        ctx.register_global_builtin_callable(JsString::from(global), len, func)
            .map_err(|e| WorkerError::SourceRefused(e.to_string()))?;
    }
    ctx.eval(Source::from_bytes(WORKER_MAIN_SHIM_JS.as_bytes()))
        .map_err(|e| WorkerError::SourceRefused(e.to_string()))?;
    Ok(())
}

/// Entrega um evento do Worker à página (chamar no tick/sync do host,
/// depois de [`WorkerManager::poll_events`]). Também drena os
/// MessagePorts da página (registry corrente) — mas o hook completo
/// no engine é, no mesmo tick:
///
/// ```ignore
/// // engine.rs, logo depois do loop de worker_events:
/// let _ = crate::structured_clone::poll_message_ports(
///     self.runtime.context_mut(), &self.port_registry);
/// ```
///
/// com `port_registry` criado uma vez e passado a
/// `install_structured_clone_with_registry` +
/// `install_worker_globals_with_registry`. Sem ele, port da página
/// só entrega quando um evento de Worker chega (piggyback daqui).
pub fn deliver_event(ctx: &mut Context, id: WorkerId, event: &WorkerEvent) -> Result<(), String> {
    let global = ctx.global_object();
    let mut result: Result<(), String> = Ok(());
    match event {
        WorkerEvent::Message(cell) => {
            if let Some(message) = cell.lock().ok().and_then(|mut g| g.take()) {
                let registry = current_port_registry();
                match message.materialize(ctx, &registry) {
                    Ok((data, ports)) => {
                        let ports_array = JsArray::new(ctx);
                        for port in ports {
                            if let Err(e) = ports_array.push(port, ctx) {
                                result = Err(e.to_string());
                            }
                        }
                        if result.is_ok() {
                            result = call_page_dispatch(
                                ctx,
                                &global,
                                "__tg_worker_dispatch",
                                &[JsValue::from(id), data, JsValue::from(ports_array)],
                            );
                        }
                    }
                    Err(e) => result = Err(e.to_string()),
                }
            }
        }
        WorkerEvent::Error(message) => {
            result = call_page_dispatch(
                ctx,
                &global,
                "__tg_worker_error_event",
                &[
                    JsValue::from(id),
                    JsValue::from(JsString::from(message.as_str())),
                ],
            );
        }
        WorkerEvent::Closed => {
            result = call_page_dispatch(
                ctx,
                &global,
                "__tg_worker_closed",
                &[JsValue::from(id), JsValue::undefined()],
            );
        }
    }
    // Piggyback: ports da página entregam junto (teto interno do poll).
    let registry = current_port_registry();
    if let Err(e) = poll_message_ports(ctx, &registry) {
        if result.is_ok() {
            result = Err(e);
        }
    }
    result
}

fn call_page_dispatch(
    ctx: &mut Context,
    global: &boa_engine::JsObject,
    name: &str,
    args: &[JsValue],
) -> Result<(), String> {
    let func = global
        .get(JsString::from(name), ctx)
        .map_err(|e| e.to_string())?;
    if let Some(func) = func.as_object() {
        func.call(&JsValue::undefined(), args, ctx)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Shim da classe `Worker` na página. Blob URL: captura o texto do
/// Blob do shim DOM (`_text`) num registro próprio `blob:tgmini/N`.
pub const WORKER_MAIN_SHIM_JS: &str = r#"
(function () {
  var spawnNative = globalThis.__tg_worker_spawn;
  var postNative = globalThis.__tg_worker_post;
  var terminateNative = globalThis.__tg_worker_terminate;
  delete globalThis.__tg_worker_spawn;
  delete globalThis.__tg_worker_post;
  delete globalThis.__tg_worker_terminate;
  var workers = {};
  // Registro de Blob URLs compartilhado com o dom_extra (o motor
  // resolve blob: p/ AudioWorklet/Worker pelo mesmo mapa; o Blob
  // guardado é o objeto, com _bytes byte-exatos).
  var blobUrls = globalThis.__tg_blob_urls ||
    (globalThis.__tg_blob_urls = {});
  var blobSeq = globalThis.__tg_blob_seq || 1;
  function blobCode(blob) {
    if (!blob) return null;
    if (blob._bytes instanceof Uint8Array) {
      return new TextDecoder().decode(blob._bytes);
    }
    if (typeof blob._text === "string") return blob._text;
    return null;
  }
  if (typeof globalThis.URL === "function" || typeof globalThis.URL === "object") {
    var originalCreate = globalThis.URL.createObjectURL;
    if (!originalCreate || !originalCreate.__tgBlobUrls) {
      globalThis.URL.createObjectURL = function (blob) {
        if (blob && (blob._bytes instanceof Uint8Array ||
            typeof blob._text === "string")) {
          var url = "blob:tgmini/" + (blobSeq++);
          globalThis.__tg_blob_seq = blobSeq;
          blobUrls[url] = blob;
          return url;
        }
        throw new Error("createObjectURL: Blob sem bytes");
      };
      globalThis.URL.createObjectURL.__tgBlobUrls = true;
    }
    var originalRevoke = globalThis.URL.revokeObjectURL;
    if (!originalRevoke || !originalRevoke.__tgBlobUrls) {
      globalThis.URL.revokeObjectURL = function (url) {
        delete blobUrls[url];
      };
      globalThis.URL.revokeObjectURL.__tgBlobUrls = true;
    }
  }
  function rethrow(e) {
    var msg = String((e && e.message) || e);
    var match = /^([A-Za-z]+Error): (.*)$/.exec(msg);
    var out = new Error(match ? match[2] : msg);
    out.name = match ? match[1] : "Error";
    throw out;
  }
  function Worker(url, options) {
    var type = (options && options.type) || "classic";
    if (type !== "classic" && type !== "module") {
      throw new TypeError("Worker: type inválido: " + type);
    }
    url = String(url);
    var req;
    if (url.indexOf("blob:tgmini/") === 0) {
      if (!(url in blobUrls)) throw new Error("Blob URL desconhecida ou revogada");
      var code = blobCode(blobUrls[url]);
      if (code === null) throw new Error("Blob URL sem código");
      req = { kind: "blob", code: code };
    } else if (url.indexOf("blob:") === 0 || url.indexOf("data:") === 0) {
      throw new Error("fonte de Worker não suportada: " + url.slice(0, 32));
    } else {
      req = { kind: "url", href: url };
    }
    req.type = type;
    req.name = String((options && options.name) || "");
    try {
      this._id = spawnNative(JSON.stringify(req));
    } catch (e) { rethrow(e); }
    this._terminated = false;
    this.onmessage = null;
    this.onerror = null;
    this._listeners = { message: [], error: [] };
    workers[this._id] = this;
  }
  Worker.prototype.postMessage = function (value, options) {
    if (this._terminated) return;
    var transfer = !options ? []
      : Array.isArray(options) ? options : (options.transfer || []);
    var hooks = globalThis.__tg_idb_blob_hooks;
    if (hooks && hooks.prepare) value = hooks.prepare(value);
    try { postNative(this._id, value, transfer); } catch (e) { rethrow(e); }
  };
  Worker.prototype.terminate = function () {
    this._terminated = true;
    terminateNative(this._id);
    delete workers[this._id];
  };
  Worker.prototype.addEventListener = function (type, fn) {
    (this._listeners[type] = this._listeners[type] || []).push(fn);
  };
  Worker.prototype.removeEventListener = function (type, fn) {
    this._listeners[type] = (this._listeners[type] || [])
      .filter(function (f) { return f !== fn; });
  };
  globalThis.Worker = Worker;
  globalThis.__tg_worker_dispatch = function (id, data, ports) {
    var worker = workers[id];
    if (!worker) return;
    var hooks = globalThis.__tg_idb_blob_hooks;
    if (hooks && hooks.restore) data = hooks.restore(data);
    var event = { type: "message", data: data, origin: "",
      ports: ports || [], target: worker, currentTarget: worker };
    if (typeof worker.onmessage === "function") worker.onmessage(event);
    (worker._listeners.message || []).slice().forEach(function (fn) { fn(event); });
  };
  globalThis.__tg_worker_error_event = function (id, message) {
    var worker = workers[id];
    if (!worker) return;
    var event = { type: "error", message: String(message) };
    if (typeof worker.onerror === "function") worker.onerror(event);
    (worker._listeners.error || []).slice().forEach(function (fn) { fn(event); });
  };
  globalThis.__tg_worker_closed = function (id) { delete workers[id]; };
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structured_clone::CloneNode;

    fn wait_events(
        manager: &mut WorkerManager,
        want: usize,
        timeout: Duration,
    ) -> Vec<(WorkerId, WorkerEvent)> {
        let start = Instant::now();
        let mut events = Vec::new();
        while events.len() < want && start.elapsed() < timeout {
            events.extend(manager.poll_events());
            if events.len() < want {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        events
    }

    fn take_clone(event: &WorkerEvent) -> StructuredClone {
        match event {
            WorkerEvent::Message(cell) => {
                cell.lock()
                    .expect("lock")
                    .take()
                    .expect("mensagem presente")
                    .clone
            }
            other => panic!("esperava mensagem: {other:?}"),
        }
    }

    fn text_clone(s: &str) -> StructuredClone {
        StructuredClone::from_node(CloneNode::Str(s.to_string()))
    }

    #[test]
    fn echo_com_ciclo_e_timers() {
        let mut manager = WorkerManager::default();
        let id = manager
            .spawn(WorkerSource::Blob(
                "onmessage = (e) => { e.data.eu = e.data; postMessage(e.data); };
                 setTimeout(() => postMessage('timer'), 30);"
                    .into(),
            ))
            .expect("spawn");
        manager.post_message(id, text_clone("oi")).expect("post");
        // postMessage de string: o handler tenta e.data.eu em string
        // (no-op em sloppy) e devolve a string.
        let events = wait_events(&mut manager, 2, Duration::from_secs(5));
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(take_clone(&events[0].1).root_node() == &CloneNode::Str("oi".into()));
        assert!(take_clone(&events[1].1).root_node() == &CloneNode::Str("timer".into()));
        manager.terminate(id);
        assert_eq!(manager.active_count(), 0);
    }

    #[test]
    fn objeto_com_ciclo_atravessa() {
        let mut manager = WorkerManager::default();
        let id = manager
            .spawn(WorkerSource::Blob(
                "onmessage = (e) => postMessage({ ok: e.data.eu === e.data, n: e.data.n });".into(),
            ))
            .expect("spawn");
        // Grafo com ciclo montado à mão: {n: 7, eu: <raiz>}.
        let mut clone = StructuredClone::undefined();
        let n = clone.push_node(CloneNode::Number(7.0));
        let root = clone.push_node(CloneNode::Object(vec![("n".into(), n), ("eu".into(), 2)]));
        clone.set_root_for_key(root);
        manager.post_message(id, clone).expect("post");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        let value = take_clone(&events[0].1);
        assert_eq!(value.get_path(&["ok"]), Some(&CloneNode::Bool(true)));
        assert_eq!(value.get_path(&["n"]), Some(&CloneNode::Number(7.0)));
    }

    #[test]
    fn cap_terminate_e_erro() {
        let mut manager = WorkerManager::new(2);
        let a = manager
            .spawn(WorkerSource::Blob("postMessage('a')".into()))
            .expect("a");
        manager
            .spawn(WorkerSource::Blob("throw new Error('quebrou')".into()))
            .expect("b");
        assert!(matches!(
            manager.spawn(WorkerSource::Blob("".into())),
            Err(WorkerError::TooManyWorkers)
        ));
        let events = wait_events(&mut manager, 2, Duration::from_secs(5));
        assert!(events
            .iter()
            .any(|(_, e)| matches!(e, WorkerEvent::Error(m) if m.contains("quebrou"))));
        manager.terminate(a);
        // Depois do terminate cabe outro.
        manager
            .spawn(WorkerSource::Blob("close()".into()))
            .expect("c depois do terminate");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert!(events.iter().any(|(_, e)| matches!(e, WorkerEvent::Closed)));
    }

    #[test]
    fn fonte_same_host_via_fetch_e_recusa_cross_origin() {
        let mut manager = WorkerManager::default()
            .with_origin("https://loja.example.com")
            .with_fetch(Box::new(|href: &str| {
                if href == "/worker.js" {
                    Some(b"postMessage('do-host')".to_vec())
                } else {
                    None
                }
            }));
        let id = manager
            .spawn(WorkerSource::SameHost("/worker.js".into()))
            .expect("spawn same-host");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert!(take_clone(&events[0].1).root_node() == &CloneNode::Str("do-host".into()));
        assert!(matches!(
            manager.spawn(WorkerSource::SameHost(
                "https://evil.example.com/x.js".into()
            )),
            Err(WorkerError::SourceRefused(_))
        ));
        assert!(matches!(
            manager.spawn(WorkerSource::SameHost("/sumiu.js".into())),
            Err(WorkerError::SourceRefused(_))
        ));
        manager.terminate(id);
    }

    #[test]
    fn loop_infinito_morre_e_worker_sobrevive() {
        let mut manager = WorkerManager::default().with_loop_iteration_limit(100_000);
        let id = manager
            .spawn(WorkerSource::Blob(
                "onmessage = (e) => { if (e.data === 'trava') { while (true) {} } postMessage('vivo'); };"
                    .into(),
            ))
            .expect("spawn");
        manager.post_message(id, text_clone("trava")).expect("post");
        let events = wait_events(&mut manager, 1, Duration::from_secs(10));
        assert!(matches!(&events[0].1, WorkerEvent::Error(_)), "{events:?}");
        manager.post_message(id, text_clone("oi")).expect("post 2");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert!(take_clone(&events[0].1).root_node() == &CloneNode::Str("vivo".into()));
    }

    #[test]
    fn shim_na_pagina_com_blob_url() {
        let manager = WorkerManager::default().into_shared();
        let mut ctx = Context::default();
        // URL/Blob mínimos no formato do shim DOM (_text).
        ctx.eval(Source::from_bytes(
            b"globalThis.URL = function () {}; globalThis.Blob = function (parts) { this._text = parts.join(''); };",
        ))
        .expect("url/blob");
        crate::structured_clone::install_structured_clone(&mut ctx).expect("sc");
        install_worker_globals(&mut ctx, Rc::clone(&manager)).expect("install");
        ctx.eval(Source::from_bytes(
            br#"
            globalThis.__out = "pendente";
            const url = URL.createObjectURL(new Blob([
              "onmessage = (e) => postMessage(e.data * 2);"
            ]));
            const worker = new Worker(url);
            worker.onmessage = (e) => { globalThis.__out = "resp:" + e.data; };
            worker.onerror = (e) => { globalThis.__out = "erro:" + e.message; };
            worker.postMessage(21);
            const mw = new Worker(url, { type: "module", name: "mod1" });
            mw.onmessage = (e) => { globalThis.__module = "mod:" + e.data; };
            mw.postMessage(3);
            try { new Worker(url, { type: "shared" }); globalThis.__bad = "aceitou"; }
            catch (e) { globalThis.__bad = e.name; }
            "#,
        ))
        .expect("eval página");
        let start = Instant::now();
        loop {
            let events = manager.borrow_mut().poll_events();
            for (id, event) in &events {
                deliver_event(&mut ctx, *id, event).expect("deliver");
            }
            ctx.run_jobs();
            let out = ctx
                .eval(Source::from_bytes(
                    b"globalThis.__out + '/' + globalThis.__module + '/' + globalThis.__bad",
                ))
                .expect("ler");
            if let JsValue::String(s) = out {
                let text = s.to_std_string_lossy();
                if text.starts_with("resp:") && !text.contains("undefined") {
                    assert_eq!(text, "resp:42/mod:6/TypeError");
                    break;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5), "timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn worker_usa_indexeddb_compartilhado() {
        use crate::indexeddb::{IndexedDb, Origin};
        let shared =
            IndexedDb::in_memory(Origin::parse("https://loja.example.com").expect("origem"))
                .into_shared();
        let mut manager = WorkerManager::default().with_indexed_db(shared);
        manager
            .spawn(WorkerSource::Blob(
                r#"
                const open = indexedDB.open("app", 1);
                open.onupgradeneeded = (e) => {
                  e.target.result.createObjectStore("kv");
                };
                open.onsuccess = () => {
                  const tx = open.result.transaction("kv", "readwrite");
                  tx.objectStore("kv").put("do-worker", "chave");
                  tx.oncomplete = () => postMessage("gravou");
                };
                open.onerror = () => postMessage("erro:" + open.error.name);
                "#
                .into(),
            ))
            .expect("spawn");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("gravou".into())
        );
    }
    fn fetch_map(files: &[(&str, &str)]) -> WorkerFetch {
        let map: HashMap<String, Vec<u8>> = files
            .iter()
            .map(|(k, v)| (k.to_string(), v.as_bytes().to_vec()))
            .collect();
        Box::new(move |href: &str| map.get(href).cloned())
    }

    #[test]
    fn module_worker_imports_same_host() {
        let mut manager = WorkerManager::default()
            .with_origin("https://loja.example.com")
            .with_fetch(fetch_map(&[
                (
                    "/app/main.js",
                    "import { dobro, nome } from './lib.js';
                     import { base } from '../shared.js';
                     import { a } from './a.js';
                     const lazy = await import('./lazy.js');
                     postMessage([dobro(21), nome, base, a, lazy.valor,
                       import.meta.url].join('|'));",
                ),
                (
                    "/app/lib.js",
                    "export const nome = 'lib';
                     export function dobro(n) { return n * 2; }",
                ),
                ("/shared.js", "export const base = 'raiz';"),
                (
                    "/app/a.js",
                    "import { b } from './b.js'; export const a = 'a' + b;",
                ),
                (
                    "/app/b.js",
                    "import { a } from './a.js'; export const b = 'b';",
                ),
                ("/app/lazy.js", "export const valor = 'preguica';"),
            ]));
        manager
            .spawn_module(WorkerSource::SameHost("/app/main.js".into()))
            .expect("spawn module");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("42|lib|raiz|ab|preguica|/app/main.js".into()),
            "{events:?}"
        );
    }

    #[test]
    fn module_worker_recusas_e_classico_dynamic_import() {
        // Bare specifier e cross-origin: erro vira onerror.
        for code in [
            "import x from 'react'; postMessage('nao');",
            "import x from 'https://evil.example.com/x.js'; postMessage('nao');",
            "import x from './sumiu.js'; postMessage('nao');",
        ] {
            let mut manager = WorkerManager::default()
                .with_origin("https://loja.example.com")
                .with_fetch(fetch_map(&[]));
            manager
                .spawn_module(WorkerSource::Blob(code.into()))
                .expect("spawn");
            let events = wait_events(&mut manager, 1, Duration::from_secs(5));
            assert!(
                matches!(&events[0].1, WorkerEvent::Error(_)),
                "{code}: {events:?}"
            );
        }
        // Clássico com import() dinâmico same-host.
        let mut manager =
            WorkerManager::default().with_fetch(fetch_map(&[("/dep.js", "export const v = 7;")]));
        manager
            .spawn(WorkerSource::Blob(
                "import('/dep.js').then((m) => postMessage('dyn:' + m.v),
                   (e) => postMessage('erro:' + e.message));"
                    .into(),
            ))
            .expect("spawn classico");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("dyn:7".into())
        );
    }

    #[test]
    fn module_worker_blob_tla_nome_e_importscripts() {
        let mut manager = WorkerManager::default();
        manager
            .spawn_with_kind(
                WorkerSource::Blob(
                    "let scripts = 'ok';
                     try { importScripts('/x.js'); } catch (e) { scripts = e.name; }
                     await new Promise((r) => setTimeout(r, 20));
                     export const ignorado = 1;
                     postMessage(self.name + ':' + scripts + ':tla');"
                        .into(),
                ),
                WorkerKind::Module,
                "mod-nome",
            )
            .expect("spawn");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("mod-nome:TypeError:tla".into()),
            "{events:?}"
        );
    }

    #[test]
    fn resolve_module_href_casos() {
        let origin = Some("https://loja.example.com");
        assert_eq!(
            resolve_module_href("./b.js", Some("/app/a.js"), origin).expect("rel"),
            "/app/b.js"
        );
        assert_eq!(
            resolve_module_href("../c.js", Some("/app/sub/a.js"), origin).expect("up"),
            "/app/c.js"
        );
        assert_eq!(
            resolve_module_href("/x.js", Some("/app/a.js"), origin).expect("abs"),
            "/x.js"
        );
        assert_eq!(
            resolve_module_href("./b.js", Some("https://loja.example.com/app/a.js"), origin)
                .expect("url rel"),
            "https://loja.example.com/app/b.js"
        );
        assert_eq!(
            resolve_module_href("./b.js", Some("blob:"), origin).expect("blob"),
            "/b.js"
        );
        assert!(resolve_module_href("./b.js", Some("blob:"), None).is_err());
        assert!(resolve_module_href("react", Some("/a.js"), origin).is_err());
        assert!(resolve_module_href("https://evil.com/x.js", Some("/a.js"), origin).is_err());
        assert!(resolve_module_href("//evil.com/x.js", Some("/a.js"), origin).is_err());
    }

    /// Página de teste: structuredClone + Worker instalados como no
    /// engine, com registry explícito para o poll de ports.
    fn page_setup(manager: SharedWorkerManager) -> (Context, SharedPortRegistry) {
        let registry = PortRegistry::new().into_shared();
        let mut ctx = Context::default();
        ctx.eval(Source::from_bytes(
            b"globalThis.URL = function () {}; globalThis.Blob = function (parts, options) { this._text = (parts || []).map(String).join(''); this.type = (options && options.type) || ''; this.size = this._text.length; };",
        ))
        .expect("url/blob dom");
        crate::structured_clone::install_structured_clone_with_registry(&mut ctx, &registry)
            .expect("sc");
        crate::wasm::install_webassembly(&mut ctx).expect("wasm");
        install_worker_globals_with_registry(&mut ctx, manager, &registry).expect("worker");
        (ctx, registry)
    }

    fn pump_until(
        ctx: &mut Context,
        manager: &SharedWorkerManager,
        registry: &SharedPortRegistry,
        expr: &str,
        timeout: Duration,
    ) -> String {
        let start = Instant::now();
        loop {
            let events = manager.borrow_mut().poll_events();
            for (id, event) in &events {
                deliver_event(ctx, *id, event).expect("deliver");
            }
            let _ = poll_message_ports(ctx, registry);
            ctx.run_jobs();
            let out = ctx
                .eval(Source::from_bytes(expr.as_bytes()))
                .expect("ler expr");
            if let JsValue::String(s) = out {
                let text = s.to_std_string_lossy();
                if !text.is_empty() && text != "pendente" {
                    return text;
                }
            }
            assert!(start.elapsed() < timeout, "timeout esperando {expr}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn transfer_arraybuffer_pagina_worker_pagina() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        ctx.eval(Source::from_bytes(
            br#"
            globalThis.__out = "pendente";
            const url = URL.createObjectURL(new Blob([
              "onmessage = (e) => { const u = new Uint8Array(e.data.buf);" +
              " const soma = u[0] + u[1];" +
              " postMessage({ soma, buf: e.data.buf }, { transfer: [e.data.buf] });" +
              " postMessage('worker-detached:' + e.data.buf.byteLength); };"
            ]));
            const worker = new Worker(url);
            const msgs = [];
            worker.onmessage = (e) => {
              if (typeof e.data === "string") msgs.push(e.data);
              else msgs.push("soma:" + e.data.soma + ":" +
                new Uint8Array(e.data.buf).join(","));
              if (msgs.length === 2) globalThis.__out = msgs.join("|");
            };
            worker.onerror = (e) => { globalThis.__out = "erro:" + e.message; };
            const buf = new Uint8Array([30, 12]).buffer;
            worker.postMessage({ buf }, { transfer: [buf] });
            globalThis.__detached = buf.byteLength;
            "#,
        ))
        .expect("eval");
        let out = pump_until(
            &mut ctx,
            &manager,
            &registry,
            "globalThis.__out",
            Duration::from_secs(5),
        );
        assert_eq!(out, "soma:42:30,12|worker-detached:0");
        let detached = ctx
            .eval(Source::from_bytes(b"globalThis.__detached"))
            .expect("detached");
        assert_eq!(detached.as_number(), Some(0.0));
    }

    #[test]
    fn message_port_pagina_worker() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        ctx.eval(Source::from_bytes(
            br#"
            globalThis.__out = "pendente";
            const url = URL.createObjectURL(new Blob([
              "onmessage = (e) => { const port = e.ports[0];" +
              " port.onmessage = (ev) => port.postMessage('eco:' + ev.data);" +
              " port.postMessage('pronto'); };"
            ]));
            const worker = new Worker(url);
            worker.onerror = (e) => { globalThis.__out = "erro:" + e.message; };
            const ch = new MessageChannel();
            const got = [];
            ch.port1.onmessage = (e) => {
              got.push(e.data);
              if (e.data === "pronto") ch.port1.postMessage("ping");
              if (got.length === 2) globalThis.__out = got.join("|");
            };
            worker.postMessage({ port: ch.port2 }, { transfer: [ch.port2] });
            ch.port2.postMessage("do-neutered");
            "#,
        ))
        .expect("eval");
        let out = pump_until(
            &mut ctx,
            &manager,
            &registry,
            "globalThis.__out",
            Duration::from_secs(5),
        );
        assert_eq!(out, "pronto|eco:ping");
    }

    #[test]
    fn offscreen_canvas_e_blob_file_worker() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        ctx.eval(Source::from_bytes(
            br#"
            globalThis.__out = "pendente";
            const url = URL.createObjectURL(new Blob([
              "onmessage = (e) => {" +
              " const c = e.data.canvas;" +
              " c.getContext('2d').fillRect(5, 5, 1, 1);" +
              " postMessage({ canvas: c, blob: e.data.blob, file: e.data.file," +
              "   visto: c.width + 'x' + c.height + ':' + c._ops.length }," +
              "  { transfer: [c] }); };"
            ]));
            const worker = new Worker(url);
            worker.onerror = (e) => { globalThis.__out = "erro:" + e.message; };
            worker.onmessage = (e) => {
              globalThis.__out = e.data.visto + "|" +
                e.data.canvas.width + ":" + e.data.canvas._ops.length + "|" +
                e.data.blob._text + ":" + e.data.blob.type + "|" +
                e.data.file.name + ":" + e.data.file._text;
            };
            const canvas = new OffscreenCanvas(80, 40);
            canvas.getContext("2d").fillRect(0, 0, 10, 10);
            worker.postMessage({
              canvas,
              blob: new Blob(["oi"], { type: "text/plain" }),
              file: new File(["dados"], "f.txt", { type: "text/plain" })
            }, { transfer: [canvas] });
            globalThis.__canvas_width = canvas.width;
            "#,
        ))
        .expect("eval");
        let out = pump_until(
            &mut ctx,
            &manager,
            &registry,
            "globalThis.__out",
            Duration::from_secs(5),
        );
        assert_eq!(out, "80x40:2|80:2|oi:text/plain|f.txt:dados");
        let width = ctx
            .eval(Source::from_bytes(b"globalThis.__canvas_width"))
            .expect("width");
        assert_eq!(width.as_number(), Some(0.0));
    }

    /// Módulo que importa `env.mem` shared (min 1, max 2):
    /// inc/load/store/wait32/notify sobre ela.
    fn shared_import_module_js() -> String {
        fn leb(mut v: u64) -> Vec<u8> {
            let mut out = Vec::new();
            loop {
                let mut b = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    b |= 0x80;
                }
                out.push(b);
                if v == 0 {
                    break;
                }
            }
            out
        }
        fn section(id: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = vec![id];
            out.extend(leb(payload.len() as u64));
            out.extend_from_slice(payload);
            out
        }
        fn vec_of(items: &[Vec<u8>]) -> Vec<u8> {
            let mut out = leb(items.len() as u64);
            for item in items {
                out.extend_from_slice(item);
            }
            out
        }
        fn name(text: &str) -> Vec<u8> {
            let mut out = leb(text.len() as u64);
            out.extend_from_slice(text.as_bytes());
            out
        }
        fn body(code: &[u8]) -> Vec<u8> {
            let mut inner = vec![0x00];
            inner.extend_from_slice(code);
            inner.push(0x0b);
            let mut out = leb(inner.len() as u64);
            out.extend(inner);
            out
        }
        let i32t = 0x7f;
        let types = section(
            1,
            &vec_of(&[
                vec![0x60, 1, i32t, 1, i32t],
                vec![0x60, 2, i32t, i32t, 1, i32t],
            ]),
        );
        let mut import = name("env");
        import.extend(name("mem"));
        import.extend([0x02, 0x03, 1, 2]);
        let imports = section(2, &vec_of(&[import]));
        let funcs = section(3, &vec_of(&[vec![0], vec![0], vec![1], vec![1], vec![0]]));
        let exports = section(
            7,
            &vec_of(&[
                {
                    let mut e = name("inc");
                    e.extend([0x00, 0]);
                    e
                },
                {
                    let mut e = name("load");
                    e.extend([0x00, 1]);
                    e
                },
                {
                    let mut e = name("store");
                    e.extend([0x00, 2]);
                    e
                },
                {
                    let mut e = name("wait32");
                    e.extend([0x00, 3]);
                    e
                },
                {
                    let mut e = name("notify");
                    e.extend([0x00, 4]);
                    e
                },
            ]),
        );
        let code = section(
            10,
            &vec_of(&[
                body(&[0x20, 0, 0x41, 1, 0xfe, 0x1e, 0x02, 0x00]),
                body(&[0x20, 0, 0xfe, 0x10, 0x02, 0x00]),
                body(&[0x20, 0, 0x20, 1, 0xfe, 0x17, 0x02, 0x00, 0x20, 1]),
                body(&[0x20, 0, 0x20, 1, 0x42, 0x7f, 0xfe, 0x01, 0x02, 0x00]),
                body(&[0x20, 0, 0x41, 1, 0xfe, 0x00, 0x02, 0x00]),
            ]),
        );
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        module.extend(types);
        module.extend(imports);
        module.extend(funcs);
        module.extend(exports);
        module.extend(code);
        let bytes: Vec<String> = module.iter().map(u8::to_string).collect();
        format!("new Uint8Array([{}])", bytes.join(","))
    }

    fn eval_string(ctx: &mut Context, code: &str) -> String {
        match ctx.eval(Source::from_bytes(code.as_bytes())) {
            Ok(JsValue::String(s)) => s.to_std_string_lossy(),
            Ok(other) => other.display().to_string(),
            Err(e) => panic!("eval: {e}\ncode: {code}"),
        }
    }

    /// Bombeia eventos e, a cada volta, roda `tick` na página
    /// (ex.: notify repetido até acordar 1) até `__out` sair de
    /// "pendente". Determinístico: sem sleep de sincronização, só
    /// polling com teto.
    fn pump_with_tick(
        ctx: &mut Context,
        manager: &SharedWorkerManager,
        registry: &SharedPortRegistry,
        tick: &str,
        timeout: Duration,
    ) -> String {
        let start = Instant::now();
        loop {
            let events = manager.borrow_mut().poll_events();
            for (id, event) in &events {
                deliver_event(ctx, *id, event).expect("deliver");
            }
            let _ = poll_message_ports(ctx, registry);
            ctx.run_jobs();
            if !tick.is_empty() {
                let _ = ctx.eval(Source::from_bytes(tick.as_bytes()));
            }
            let out = eval_string(ctx, "String(globalThis.__out)");
            if out != "pendente" && out != "undefined" {
                return out;
            }
            assert!(start.elapsed() < timeout, "timeout; __out={out}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn sab_postmessage_compartilha_e_notify_js_acorda_wait_wasm() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        let module = shared_import_module_js();
        let script = format!(
            r#"
            globalThis.__out = "pendente";
            globalThis.__woken = 0;
            const mem = new WebAssembly.Memory(
              {{ initial: 1, maximum: 2, shared: true }});
            const view = new Int32Array(mem.buffer);
            globalThis.__view = view;
            const workerCode =
              "onmessage = (e) => {{" +
              "  const mem = e.data.mem;" +
              "  const view = new Int32Array(mem.buffer);" +
              "  const inst = new WebAssembly.Instance(" +
              "    new WebAssembly.Module(e.data.bytes), {{ env: {{ mem }} }});" +
              "  Atomics.store(view, 1, 1);" +
              "  postMessage('pronto:' + crossOriginIsolated);" +
              "  const r = inst.exports.wait32(0, 0);" +
              "  Atomics.store(view, 2, 1);" +
              "  postMessage('acordou:' + r);" +
              "  const r2 = inst.exports.wait32(8, 1);" +
              "  postMessage('final:' + r2 + ':' + inst.exports.load(0));" +
              "}};";
            const url = URL.createObjectURL(new Blob([workerCode]));
            const worker = new Worker(url);
            worker.onerror = (e) => {{ globalThis.__out = "erro:" + e.message; }};
            worker.onmessage = (e) => {{
              if (String(e.data).startsWith("pronto")) {{
                globalThis.__ready = e.data;
              }} else if (String(e.data).startsWith("acordou")) {{
                globalThis.__acordou = e.data;
                Atomics.store(view, 0, 42);
                globalThis.__phase2 = true;
              }} else {{
                globalThis.__out = globalThis.__ready + "|" +
                  globalThis.__acordou + "|" + e.data +
                  "|woken:" + globalThis.__woken +
                  "|woken2:" + globalThis.__woken2 +
                  "|main:" + Atomics.load(view, 0) +
                  "|coi:" + crossOriginIsolated;
              }}
            }};
            worker.postMessage({{ mem, bytes: {module} }});
            "#
        );
        ctx.eval(Source::from_bytes(script.as_bytes()))
            .expect("eval");
        // Notify repetido até acordar exatamente o waiter WASM
        // (count 1 prova que foi o notify JS que acordou).
        let out = pump_with_tick(
            &mut ctx,
            &manager,
            &registry,
            "if (globalThis.__ready && !globalThis.__woken) globalThis.__woken = Atomics.notify(globalThis.__view, 0, 1); if (globalThis.__phase2 && !globalThis.__woken2) globalThis.__woken2 = Atomics.notify(globalThis.__view, 2, 1);",
            Duration::from_secs(10),
        );
        assert_eq!(
            out,
            "pronto:true|acordou:0|final:0:42|woken:1|woken2:1|main:42|coi:true"
        );
    }

    #[test]
    fn notify_wasm_acorda_atomics_wait_js_no_worker() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        let module = shared_import_module_js();
        let script = format!(
            r#"
            globalThis.__out = "pendente";
            globalThis.__woken = 0;
            const mem = new WebAssembly.Memory(
              {{ initial: 1, maximum: 2, shared: true }});
            const view = new Int32Array(mem.buffer);
            const inst = new WebAssembly.Instance(
              new WebAssembly.Module({module}), {{ env: {{ mem }} }});
            globalThis.__ex = inst.exports;
            const workerCode =
              "onmessage = (e) => {{" +
              "  const view = new Int32Array(e.data.sab);" +
              "  Atomics.store(view, 1, 1);" +
              "  postMessage('pronto');" +
              "  const r = Atomics.wait(view, 0, 0);" +
              "  Atomics.store(view, 2, 1);" +
              "  postMessage('acordou:' + r);" +
              "  const r2 = Atomics.wait(view, 2, 1);" +
              "  postMessage('final:' + r2 + ':' + Atomics.load(view, 0));" +
              "}};";
            const url = URL.createObjectURL(new Blob([workerCode]));
            const worker = new Worker(url);
            worker.onerror = (e) => {{ globalThis.__out = "erro:" + e.message; }};
            worker.onmessage = (e) => {{
              if (e.data === "pronto") {{
                globalThis.__ready = true;
              }} else if (String(e.data).startsWith("acordou")) {{
                globalThis.__acordou = e.data;
                globalThis.__ex.store(0, 77);
                globalThis.__phase2 = true;
              }} else {{
                globalThis.__out = globalThis.__acordou + "|" + e.data +
                  "|woken:" + globalThis.__woken +
                  "|woken2:" + globalThis.__woken2 +
                  "|main:" + globalThis.__ex.load(0);
              }}
            }};
            worker.postMessage({{ sab: mem.buffer }});
            "#
        );
        ctx.eval(Source::from_bytes(script.as_bytes()))
            .expect("eval");
        let out = pump_with_tick(
            &mut ctx,
            &manager,
            &registry,
            "if (globalThis.__ready && !globalThis.__woken) globalThis.__woken = globalThis.__ex.notify(0); if (globalThis.__phase2 && !globalThis.__woken2) globalThis.__woken2 = globalThis.__ex.notify(8);",
            Duration::from_secs(10),
        );
        assert_eq!(out, "acordou:ok|final:ok:77|woken:1|woken2:1|main:77");
    }

    #[test]
    fn memoria_clone_worker_incrementa_em_paralelo_resultado_exato() {
        let manager = WorkerManager::default().into_shared();
        let (mut ctx, registry) = page_setup(Rc::clone(&manager));
        let module = shared_import_module_js();
        let script = format!(
            r#"
            globalThis.__out = "pendente";
            const mem = new WebAssembly.Memory(
              {{ initial: 1, maximum: 2, shared: true }});
            const inst = new WebAssembly.Instance(
              new WebAssembly.Module({module}), {{ env: {{ mem }} }});
            const workerCode =
              "onmessage = (e) => {{" +
              "  const mem = e.data.mem;" +
              "  const inst = new WebAssembly.Instance(" +
              "    new WebAssembly.Module(e.data.bytes), {{ env: {{ mem }} }});" +
              "  for (let i = 0; i < 10000; i++) inst.exports.inc(0);" +
              "  mem.grow(1);" +
              "  postMessage('feito:' + inst.exports.load(0));" +
              "}};";
            const url = URL.createObjectURL(new Blob([workerCode]));
            const worker = new Worker(url);
            worker.onerror = (e) => {{ globalThis.__out = "erro:" + e.message; }};
            worker.onmessage = (e) => {{
              globalThis.__out = e.data + "|main:" +
                Atomics.load(new Int32Array(mem.buffer), 0) +
                "|len:" + mem.buffer.byteLength;
            }};
            worker.postMessage({{ mem, bytes: {module} }});
            for (let i = 0; i < 10000; i++) inst.exports.inc(0);
            "#
        );
        ctx.eval(Source::from_bytes(script.as_bytes()))
            .expect("eval");
        let out = pump_with_tick(&mut ctx, &manager, &registry, "", Duration::from_secs(15));
        // 10000 (worker) + 10000 (main) atômicos = 20000 exato;
        // grow do worker visível na página (mesmo buffer).
        assert!(
            out.ends_with("|main:20000|len:131072"),
            "resultado inesperado: {out}"
        );
    }

    #[test]
    fn terminate_durante_atomics_wait_e_wait_wasm_nao_trava() {
        // Atomics.wait JS dormindo.
        let mut manager = WorkerManager::default();
        let id = manager
            .spawn(WorkerSource::Blob(
                "onmessage = (e) => { const view = new Int32Array(e.data);                  postMessage('pronto'); Atomics.wait(view, 0, 0);                  postMessage('acordou'); };"
                    .into(),
            ))
            .expect("spawn js wait");
        let mut ctx = Context::default();
        crate::structured_clone::install_structured_clone(&mut ctx).expect("sc");
        let sab = eval_string(&mut ctx, "String(typeof SharedArrayBuffer)");
        assert_eq!(sab, "function");
        let value = ctx
            .eval(Source::from_bytes(b"new SharedArrayBuffer(16)"))
            .expect("sab");
        let clone =
            StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default()).expect("clone sab");
        manager.post_message(id, clone).expect("post sab");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("pronto".into())
        );
        manager.terminate(id);
        // Drop (join) com teto: wake destrava o wait.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(manager);
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("terminate durante Atomics.wait travou o join");

        // memory.atomic.wait WASM dormindo (manager direto, p/
        // poder mover o drop p/ thread com teto).
        let module = shared_import_module_js();
        let mut manager = WorkerManager::default();
        let code = format!(
            "onmessage = (e) => {{ const inst = new WebAssembly.Instance(\
               new WebAssembly.Module({module}), {{ env: {{ mem: e.data }} }}); \
             postMessage('pronto'); inst.exports.wait32(0, 0); \
             postMessage('acordou'); }};"
        );
        let id = manager
            .spawn(WorkerSource::Blob(code))
            .expect("spawn wasm wait");
        let mut ctx = Context::default();
        crate::structured_clone::install_structured_clone(&mut ctx).expect("sc");
        crate::wasm::install_webassembly(&mut ctx).expect("wasm");
        let value = ctx
            .eval(Source::from_bytes(
                b"new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true })",
            ))
            .expect("memory");
        let clone = StructuredClone::from_js(&mut ctx, &value, &CloneLimits::default())
            .expect("clone memory");
        manager.post_message(id, clone).expect("post memory");
        let events = wait_events(&mut manager, 1, Duration::from_secs(5));
        assert_eq!(
            take_clone(&events[0].1).root_node(),
            &CloneNode::Str("pronto".into())
        );
        manager.terminate(id);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(manager);
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("terminate durante wait WASM travou o join");
    }
}

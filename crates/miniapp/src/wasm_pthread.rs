//! Pthread Emscripten no host (Fase 2, 2026-12-26): threads reais
//! criadas de dentro do WASM executando função WASM em paralelo
//! sobre a memória shared, sem reproduzir o JS do Emscripten.
//!
//! ## Rota escolhida: host direto (não Worker Boa)
//!
//! O glue Emscripten pré-cria um pool de Workers JS
//! (`PTHREAD_POOL_SIZE`) e cada pthread é um Worker que instancia
//! o módulo de novo. Aqui, quando o importObject **não** fornece
//! os imports `env.*` de pthread, o host fornece a implementação
//! nativa deste módulo: `__pthread_create_js` cria uma thread OS
//! real com um clone de instância JIT (globais próprios —
//! `__stack_pointer`/`__tls_base` por thread —, memória shared
//! compartilhada, tabela copiada com ctx remapeado, como cada
//! Worker do browser tem a própria tabela com índices
//! consistentes). Correção > fidelidade ao glue: o requisito é o
//! módulo rodar. Se o glue JS fornecer os imports (build
//! Emscripten completo com o JS dele), o JS vence e o caminho é o
//! pool de Workers Boa já existente — o host não intercepta.
//! `PTHREAD_POOL_SIZE` não tem efeito no modo host (sem pool:
//! thread OS por pthread, custo medido no bench).
//!
//! ## Inventário de imports (conferido contra o Emscripten atual)
//!
//! Um build `-pthread` padrão importa de `env`, p/ threads:
//! `__pthread_create_js`, `_emscripten_init_main_thread_js`,
//! `_emscripten_thread_mailbox_await`,
//! `_emscripten_notify_mailbox_postmessage`,
//! `_emscripten_receive_on_main_thread_js`,
//! `_emscripten_thread_set_strongref` (confirmado num módulo
//! multithread real publicado) e, conforme o programa usa,
//! `__emscripten_atomic_wait_u32/u64`, `__emscripten_atomic_notify`,
//! `__emscripten_thread_crashed`, `emscripten_thread_sleep`,
//! `__emscripten_runtime_keepalive_push/pop`,
//! `__emscripten_thread_supports_atomics`,
//! `__emscripten_thread_is_main_browser_thread`,
//! `__emscripten_check_mailbox`,
//! `__emscripten_thread_terminate_all_threads`,
//! `__emscripten_thread_free_data`, getname/setname e ids de
//! thread. `pthread_join`/`pthread_exit`/`pthread_self`/
//! mutex/condvar são código C dentro do módulo (musl sobre
//! futex `memory.atomic.wait/notify`), **não** imports — quem os
//! importar de `env` (libc alternativa/fixture) recebe a
//! implementação host equivalente daqui. Os nomes
//! `__emscripten_thread_mailbox_send/receive/try_receive/...` e
//! `__emscripten_thread_sync_run_in_main_thread` são API C
//! interna do mailbox (código no módulo), não imports do build
//! padrão; se importados, são **LinkError declarado** na
//! linkagem (nunca stub silencioso), igual
//! `_emscripten_run_js_on_main_thread` (EM_ASM na main: exige o
//! glue JS).
//!
//! ## Layout do bloco pthread_t esperado
//!
//! `__pthread_create` (C, no módulo) aloca o bloco
//! `[struct pthread][TLS][TSD][guard][stack]` e chama
//! `__pthread_create_js(ptr, attr, start_routine, arg)`. O host
//! lê do struct (offsets wasm32 do musl/Emscripten, declarados):
//! `self` em +0 (invariante `self == ptr`, conferido), `tid` +28,
//! `detach_state` +36, `stack` +56 (topo da shadow stack),
//! `stack_size` +60, `tls` +116 (campo Emscripten). Sem emcc
//! nesta VM p/ conferir contra um build real, os offsets são o
//! ABI declarado e a fixture clang os exercita; divergência de
//! versão do Emscripten nesses campos é limite declarado (a
//! checagem `self == ptr` + faixas de stack/TLS fazem falhar
//! limpo com errno, nunca spawn com stack/TLS errados em
//! silêncio). Na thread nova, nesta ordem (desvio declarado da
//! ordem do glue, correção primeiro): `__stack_pointer` = topo,
//! `__wasm_init_tls(tls)` se houver TLS, export
//! `__emscripten_thread_init(ptr, 0, 0, 1, 0, 0)` se existir,
//! registro de mailbox, start routine via tabela indireta e, na
//! saída, export de cleanup se existir.
//!
//! ## Mailbox/proxy e event loop da main
//!
//! O mailbox C (fila em memória shared) continua no módulo; o
//! host implementa os ganchos JS: `mailbox_await` registra,
//! `notify_mailbox_postmessage`/`receive_on_main_thread_js`
//! acordam. A main thread processa chamadas enfileiradas
//! (mailbox C via export `__emscripten_check_mailbox`/
//! `*_process_queued_calls` se existir + imports JS proxied de
//! pthreads) nos pontos em que está dentro do host: entrada de
//! export WASM, `pthread_join`, `emscripten_thread_sleep` na
//! main, `__emscripten_check_mailbox` e
//! `__emscripten_*_process_queued_calls`. Main em event loop JS
//! puro não processa até a próxima entrada WASM — declarado
//! (no browser é o `Atomics.waitAsync` do glue; aqui não há
//! waitAsync no Boa). Wait atômico na main continua proibido
//! como instrução; o import `__emscripten_atomic_wait_u32` na
//! main faz poll processando a fila (equivalente ao busy-wait
//! do Emscripten), capado pelo deadline.
//!
//! ## Caps/segurança
//!
//! Teto de pthreads vivos por instância, teto de stack por
//! thread, deadline de relógio por thread (fuel de loop + wait
//! capado + join/sleep/proxy capados: thread hostil em loop,
//! dormindo em futex ou esperando join morre com trap sem matar
//! host/UI/outras threads; join dela devolve resultado
//! `PTHREAD_CANCELED` (-1) com o trap registrado). Cancelamento
//! é cooperativo (flag checada no fuel/wait + wake do futex;
//! código que nunca volta a um loop/wait não é interrompido —
//! declarado). Terminate da instância cancela+expira+wake todas
//! e junta com teto de tempo; quem passar do teto morre no
//! próximo fuel/wait pelo deadline expirado (zumbi limitado,
//! declarado). Errnos são os do Emscripten/wasi
//! (EAGAIN=6, EINVAL=28, ESRCH=3, EDEADLK=16, ENOMEM=48,
//! ETIMEDOUT=73).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::wasm_jit::{
    ExportKind, HostImportFn, InstanceControl, JitInstance, JitTrap, JitType, JitVal,
};

/// Errnos Emscripten/wasi devolvidos pelos imports host.
pub(crate) mod errno {
    pub const EAGAIN: i32 = 6;
    pub const EDEADLK: i32 = 16;
    pub const EINVAL: i32 = 28;
    pub const ENOMEM: i32 = 48;
    pub const ESRCH: i32 = 3;
    pub const ETIMEDOUT: i32 = 73;
}

/// Offsets (bytes) no `struct pthread` wasm32. Build emcc real
/// (7.0.5, fixture fixtures-real conferida): stack_top em +48,
/// stack_size em +52 (glue `establishStackSpace` lê exatamente
/// esses). A fixture clang sintética usa +56/+60; o spawn aceita
/// os dois layouts, preferindo o real quando plausível.
mod pthread_layout {
    pub const SELF: u64 = 0;
    pub const DETACH_STATE: u64 = 36;
    pub const STACK_TOP: u64 = 48;
    pub const STACK_SIZE: u64 = 52;
    pub const STACK_TOP_SYNTHETIC: u64 = 56;
    pub const STACK_SIZE_SYNTHETIC: u64 = 60;
    pub const TLS: u64 = 116;
    /// Tamanho mínimo plausível do bloco p/ ler os campos.
    pub const MIN_BLOCK: u64 = 128;
}

/// Unidade do timeout de `__emscripten_atomic_wait_*` conforme o
/// tipo do parâmetro declarado (i64 = ns do C, f64/i32 = ms do JS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeoutUnit {
    Ns,
    MsFloat,
    MsInt,
}

/// Import `env.*` de pthread implementado pelo host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostKind {
    CreateJs,
    PthreadCreate,
    PthreadJoin,
    PthreadDetach,
    PthreadSelf,
    PthreadExit,
    PthreadCancel,
    InitMainThreadJs,
    MailboxAwait,
    NotifyMailbox,
    ReceiveOnMain,
    SetStrongref,
    ThreadCrashed,
    AtomicWaitU32(TimeoutUnit),
    AtomicWaitU64(TimeoutUnit),
    AtomicNotify,
    SupportsAtomics,
    IsMainBrowserThread,
    KeepalivePush,
    KeepalivePop,
    CheckMailbox,
    TerminateAll,
    FreeData,
    ThreadSleep(TimeoutUnit),
    GetName,
    SetName,
    MainThreadId,
    CurrentThreadId,
    ProcessQueued,
    ThreadExit,
    ThreadCleanup,
    // Imports env.* não-pthread de um build emcc padrão que o
    // host também supre quando o glue JS não fornece (inventário
    // conferido na fixture emcc 7.0.5 real).
    GetNow,
    CheckBlockingAllowed,
    ExitWithLiveRuntime,
    ResizeHeap,
    Exit,
}

/// Classifica um import: `None` = não é pthread host (segue o
/// caminho normal JS/missing); `Some(Ok(kind))` = host implementa
/// se o JS não fornecer; `Some(Err(msg))` = conhecido mas fora do
/// suporte host — LinkError declarado se o JS não fornecer.
pub(crate) fn classify(module: &str, name: &str) -> Option<Result<HostKind, String>> {
    if module != "env" {
        return None;
    }
    let kind = match name {
        "__pthread_create_js" => HostKind::CreateJs,
        "pthread_create" => HostKind::PthreadCreate,
        "pthread_join" | "__pthread_join" => HostKind::PthreadJoin,
        "pthread_detach" | "__pthread_detach" => HostKind::PthreadDetach,
        "pthread_self" | "__pthread_self" => HostKind::PthreadSelf,
        "pthread_exit" | "__pthread_exit" => HostKind::PthreadExit,
        "pthread_cancel" | "__pthread_cancel" => HostKind::PthreadCancel,
        "_emscripten_init_main_thread_js" | "__emscripten_init_main_thread_js" => {
            HostKind::InitMainThreadJs
        }
        "_emscripten_thread_mailbox_await" | "__emscripten_thread_mailbox_await" => {
            HostKind::MailboxAwait
        }
        "_emscripten_notify_mailbox_postmessage" | "__emscripten_notify_mailbox_postmessage" => {
            HostKind::NotifyMailbox
        }
        "_emscripten_receive_on_main_thread_js" | "__emscripten_receive_on_main_thread_js" => {
            HostKind::ReceiveOnMain
        }
        "_emscripten_thread_set_strongref" | "__emscripten_thread_set_strongref" => {
            HostKind::SetStrongref
        }
        "__emscripten_thread_crashed" | "_emscripten_thread_crashed" => HostKind::ThreadCrashed,
        "__emscripten_atomic_notify" | "_emscripten_atomic_notify" => HostKind::AtomicNotify,
        "__emscripten_thread_supports_atomics" | "_emscripten_thread_supports_atomics" => {
            HostKind::SupportsAtomics
        }
        "__emscripten_thread_is_main_browser_thread"
        | "_emscripten_thread_is_main_browser_thread" => HostKind::IsMainBrowserThread,
        "__emscripten_runtime_keepalive_push" | "_emscripten_runtime_keepalive_push" => {
            HostKind::KeepalivePush
        }
        "__emscripten_runtime_keepalive_pop" | "_emscripten_runtime_keepalive_pop" => {
            HostKind::KeepalivePop
        }
        "__emscripten_check_mailbox" | "_emscripten_check_mailbox" => HostKind::CheckMailbox,
        "__emscripten_thread_terminate_all_threads"
        | "_emscripten_thread_terminate_all_threads"
        | "emscripten_terminate_all_threads" => HostKind::TerminateAll,
        "__emscripten_thread_free_data" | "_emscripten_thread_free_data" => HostKind::FreeData,
        "__emscripten_thread_getname" | "_emscripten_thread_getname" => HostKind::GetName,
        "__emscripten_thread_setname" | "_emscripten_thread_setname" => HostKind::SetName,
        "__emscripten_thread_main_thread_id" | "_emscripten_thread_main_thread_id" => {
            HostKind::MainThreadId
        }
        "__emscripten_thread_current_thread_id" | "_emscripten_thread_current_thread_id" => {
            HostKind::CurrentThreadId
        }
        "__emscripten_main_thread_process_queued_calls"
        | "_emscripten_main_thread_process_queued_calls"
        | "__emscripten_current_thread_process_queued_calls"
        | "_emscripten_current_thread_process_queued_calls"
        | "emscripten_main_thread_process_queued_calls"
        | "emscripten_current_thread_process_queued_calls" => HostKind::ProcessQueued,
        "__emscripten_thread_exit" | "_emscripten_thread_exit" => HostKind::ThreadExit,
        "_emscripten_thread_cleanup" | "__emscripten_thread_cleanup" => HostKind::ThreadCleanup,
        "emscripten_get_now" | "_emscripten_get_now" => HostKind::GetNow,
        "emscripten_check_blocking_allowed" | "_emscripten_check_blocking_allowed" => {
            HostKind::CheckBlockingAllowed
        }
        "emscripten_exit_with_live_runtime" | "_emscripten_exit_with_live_runtime" => {
            HostKind::ExitWithLiveRuntime
        }
        "emscripten_resize_heap" | "_emscripten_resize_heap" => HostKind::ResizeHeap,
        "exit" | "_exit" => HostKind::Exit,
        // Conhecidos, fora do suporte host: LinkError declarado.
        "_emscripten_run_js_on_main_thread" | "__emscripten_run_js_on_main_thread" => {
            return Some(Err(format!(
                "import env.{name}: EM_ASM na main thread exige o glue JS do \
                 Emscripten (host pthread não executa JS arbitrário)"
            )));
        }
        _ if is_known_unsupported(name) => {
            return Some(Err(format!(
                "import env.{name}: API C interna de mailbox/proxy do Emscripten \
                 não é import de um build -pthread padrão e não tem \
                 implementação host (declarado; forneça via JS ou use o \
                 mailbox C do módulo)"
            )));
        }
        _ => return None,
    };
    Some(Ok(kind))
}

fn is_known_unsupported(name: &str) -> bool {
    const UNSUPPORTED: &[&str] = &[
        "__emscripten_thread_mailbox_postmessage",
        "_emscripten_thread_mailbox_postmessage",
        "__emscripten_thread_mailbox_send",
        "__emscripten_thread_mailbox_receive",
        "__emscripten_thread_mailbox_try_receive",
        "__emscripten_thread_mailbox_await_or_timeout",
        "__emscripten_thread_mailbox_size",
        "__emscripten_thread_mailbox_num_queued_messages",
        "__emscripten_thread_mailbox_get_pthread_ptr",
        "__emscripten_thread_sync_run_in_main_thread",
        "_emscripten_thread_sync_run_in_main_thread",
        "emscripten_sync_run_in_main_runtime_thread",
        "__emscripten_thread_init",
        "_emscripten_thread_init",
    ];
    UNSUPPORTED.contains(&name)
        || name.starts_with("__emscripten_thread_mailbox_get_")
        || name.starts_with("_emscripten_thread_mailbox_get_")
}

/// Nomes que o shim JS trata como fornecíveis pelo host quando
/// ausentes no importObject (espelho de `classify`; o shim só
/// precisa saber não lançar TypeError — a classificação de
/// verdade é aqui).
pub(crate) const HOST_SUPPLIABLE_NAMES: &[&str] = &[
    "__pthread_create_js",
    "pthread_create",
    "pthread_join",
    "__pthread_join",
    "pthread_detach",
    "__pthread_detach",
    "pthread_self",
    "__pthread_self",
    "pthread_exit",
    "__pthread_exit",
    "pthread_cancel",
    "__pthread_cancel",
    "_emscripten_init_main_thread_js",
    "__emscripten_init_main_thread_js",
    "_emscripten_thread_mailbox_await",
    "__emscripten_thread_mailbox_await",
    "_emscripten_notify_mailbox_postmessage",
    "__emscripten_notify_mailbox_postmessage",
    "_emscripten_receive_on_main_thread_js",
    "__emscripten_receive_on_main_thread_js",
    "_emscripten_thread_set_strongref",
    "__emscripten_thread_set_strongref",
    "__emscripten_thread_crashed",
    "_emscripten_thread_crashed",
    "__emscripten_atomic_wait_u32",
    "_emscripten_atomic_wait_u32",
    "__emscripten_atomic_wait_u64",
    "_emscripten_atomic_wait_u64",
    "__emscripten_atomic_notify",
    "_emscripten_atomic_notify",
    "__emscripten_thread_supports_atomics",
    "_emscripten_thread_supports_atomics",
    "__emscripten_thread_is_main_browser_thread",
    "_emscripten_thread_is_main_browser_thread",
    "__emscripten_runtime_keepalive_push",
    "_emscripten_runtime_keepalive_push",
    "__emscripten_runtime_keepalive_pop",
    "_emscripten_runtime_keepalive_pop",
    "__emscripten_check_mailbox",
    "_emscripten_check_mailbox",
    "__emscripten_thread_terminate_all_threads",
    "_emscripten_thread_terminate_all_threads",
    "emscripten_terminate_all_threads",
    "__emscripten_thread_free_data",
    "_emscripten_thread_free_data",
    "emscripten_thread_sleep",
    "_emscripten_thread_sleep",
    "__emscripten_thread_sleep",
    "__emscripten_thread_getname",
    "_emscripten_thread_getname",
    "__emscripten_thread_setname",
    "_emscripten_thread_setname",
    "__emscripten_thread_main_thread_id",
    "_emscripten_thread_main_thread_id",
    "__emscripten_thread_current_thread_id",
    "_emscripten_thread_current_thread_id",
    "__emscripten_main_thread_process_queued_calls",
    "_emscripten_main_thread_process_queued_calls",
    "__emscripten_current_thread_process_queued_calls",
    "_emscripten_current_thread_process_queued_calls",
    "emscripten_main_thread_process_queued_calls",
    "emscripten_current_thread_process_queued_calls",
    "__emscripten_thread_exit",
    "_emscripten_thread_exit",
    "_emscripten_thread_cleanup",
    "__emscripten_thread_cleanup",
    "emscripten_get_now",
    "_emscripten_get_now",
    "emscripten_check_blocking_allowed",
    "_emscripten_check_blocking_allowed",
    "emscripten_exit_with_live_runtime",
    "_emscripten_exit_with_live_runtime",
    "emscripten_resize_heap",
    "_emscripten_resize_heap",
    "exit",
    "_exit",
];

/// Resolve o kind final conforme a assinatura declarada (wait/
/// sleep dependem do tipo do timeout). Assinatura incompatível é
/// LinkError declarado, nunca stub que finge.
pub(crate) fn resolve_kind(
    module: &str,
    name: &str,
    params: &[JitType],
    results: &[JitType],
) -> Option<Result<HostKind, String>> {
    if module != "env" {
        return None;
    }
    let timeout_unit = |ty: Option<&JitType>| match ty {
        Some(JitType::I64) => Some(TimeoutUnit::Ns),
        Some(JitType::F64) => Some(TimeoutUnit::MsFloat),
        Some(JitType::I32) => Some(TimeoutUnit::MsInt),
        _ => None,
    };
    let kind = match name {
        "__emscripten_atomic_wait_u32" | "_emscripten_atomic_wait_u32" => {
            match timeout_unit(params.get(2)) {
                Some(unit) => HostKind::AtomicWaitU32(unit),
                None => {
                    return Some(Err(format!(
                        "import env.{name}: assinatura de timeout não suportada"
                    )))
                }
            }
        }
        "__emscripten_atomic_wait_u64" | "_emscripten_atomic_wait_u64" => {
            match timeout_unit(params.get(2)) {
                Some(unit) => HostKind::AtomicWaitU64(unit),
                None => {
                    return Some(Err(format!(
                        "import env.{name}: assinatura de timeout não suportada"
                    )))
                }
            }
        }
        "emscripten_thread_sleep" | "_emscripten_thread_sleep" | "__emscripten_thread_sleep" => {
            match timeout_unit(params.first()) {
                Some(unit) => HostKind::ThreadSleep(unit),
                None => {
                    return Some(Err(format!(
                        "import env.{name}: assinatura de timeout não suportada"
                    )))
                }
            }
        }
        _ => match classify(module, name)? {
            Ok(kind) => kind,
            Err(message) => return Some(Err(message)),
        },
    };
    match validate_signature(kind, name, params, results) {
        Ok(()) => Some(Ok(kind)),
        Err(message) => Some(Err(message)),
    }
}

fn validate_signature(
    kind: HostKind,
    name: &str,
    params: &[JitType],
    results: &[JitType],
) -> Result<(), String> {
    use JitType::{F64, I32, I64};
    let (want_params, want_results): (&[JitType], &[JitType]) = match kind {
        HostKind::CreateJs | HostKind::PthreadCreate => (&[I32, I32, I32, I32], &[I32]),
        HostKind::PthreadJoin => (&[I32, I32], &[I32]),
        HostKind::PthreadDetach | HostKind::PthreadCancel => (&[I32], &[I32]),
        HostKind::PthreadSelf
        | HostKind::SupportsAtomics
        | HostKind::IsMainBrowserThread
        | HostKind::MainThreadId
        | HostKind::CurrentThreadId => (&[], &[I32]),
        HostKind::PthreadExit | HostKind::ThreadExit => (&[I32], &[]),
        HostKind::ThreadCrashed
        | HostKind::KeepalivePush
        | HostKind::KeepalivePop
        | HostKind::TerminateAll
        | HostKind::ProcessQueued => (&[], &[]),
        HostKind::MailboxAwait
        | HostKind::SetStrongref
        | HostKind::FreeData
        | HostKind::ThreadCleanup => (&[I32], &[]),
        // Variantes reais (emcc 7.0.5) e sintéticas têm
        // assinaturas distintas; aceitas as duas, execução
        // distingue pela aridade (ver execute_host_kind).
        HostKind::InitMainThreadJs | HostKind::NotifyMailbox | HostKind::ReceiveOnMain => {
            let ok = match kind {
                HostKind::InitMainThreadJs => {
                    (params.is_empty() || params == [I32]) && results.is_empty()
                }
                HostKind::NotifyMailbox => {
                    (params == [I32] || params == [I32, I32]) && results.is_empty()
                }
                _ => {
                    (params == [I32, I32, I32] && results == [I32])
                        || (params == [I32; 7] && results == [F64])
                }
            };
            if !ok {
                return Err(format!(
                    "import env.{name}: assinatura incompatível com a implementação \
                     host de pthread (declarado)"
                ));
            }
            return Ok(());
        }
        HostKind::GetNow => (&[], &[F64]),
        HostKind::CheckBlockingAllowed | HostKind::ExitWithLiveRuntime => (&[], &[]),
        HostKind::ResizeHeap => (&[I32], &[I32]),
        HostKind::Exit => (&[I32], &[]),
        HostKind::AtomicWaitU32(TimeoutUnit::Ns) => (&[I32, I32, I64], &[I32]),
        HostKind::AtomicWaitU32(TimeoutUnit::MsFloat) => (&[I32, I32, F64], &[I32]),
        HostKind::AtomicWaitU32(TimeoutUnit::MsInt) => (&[I32, I32, I32], &[I32]),
        HostKind::AtomicWaitU64(TimeoutUnit::Ns) => (&[I32, I64, I64], &[I32]),
        HostKind::AtomicWaitU64(TimeoutUnit::MsFloat) => (&[I32, I64, F64], &[I32]),
        HostKind::AtomicWaitU64(TimeoutUnit::MsInt) => (&[I32, I64, I32], &[I32]),
        HostKind::AtomicNotify => (&[I32, I32], &[I32]),
        HostKind::CheckMailbox => (&[], &[]),
        HostKind::ThreadSleep(TimeoutUnit::Ns) => (&[I64], &[]),
        HostKind::ThreadSleep(TimeoutUnit::MsFloat) => (&[F64], &[]),
        HostKind::ThreadSleep(TimeoutUnit::MsInt) => (&[I32], &[]),
        HostKind::GetName => (&[I32, I32, I32], &[I32]),
        HostKind::SetName => (&[I32, I32], &[I32]),
    };
    // Resultados i32 onde o C declara void (e vice-versa em
    // receive/check) são tolerados: o stub descarta/preenche.
    let results_ok = params == want_params
        && (results == want_results
            || (want_results.is_empty() && results == [I32])
            || (want_results == [I32] && results.is_empty()));
    if params != want_params || !results_ok {
        return Err(format!(
            "import env.{name}: assinatura incompatível com a implementação \
             host de pthread (declarado)"
        ));
    }
    Ok(())
}

/// Nomes conhecidos mas sem implementação host (LinkError
/// declarado se o JS não fornecer) — o shim também os deixa
/// passar p/ o nativo declarar, em vez de TypeError genérico.
pub(crate) const HOST_UNSUPPORTED_NAMES: &[&str] = &[
    "_emscripten_run_js_on_main_thread",
    "__emscripten_run_js_on_main_thread",
    "__emscripten_thread_mailbox_postmessage",
    "_emscripten_thread_mailbox_postmessage",
    "__emscripten_thread_mailbox_send",
    "__emscripten_thread_mailbox_receive",
    "__emscripten_thread_mailbox_try_receive",
    "__emscripten_thread_mailbox_await_or_timeout",
    "__emscripten_thread_mailbox_size",
    "__emscripten_thread_mailbox_num_queued_messages",
    "__emscripten_thread_mailbox_get_pthread_ptr",
    "__emscripten_thread_sync_run_in_main_thread",
    "_emscripten_thread_sync_run_in_main_thread",
    "emscripten_sync_run_in_main_runtime_thread",
];

/// Pedido de import JS proxied de um pthread p/ a main thread.
pub(crate) struct ProxyRequest {
    pub import_index: u32,
    pub args: Vec<[u8; 16]>,
    reply: SyncSender<Result<Vec<[u8; 16]>, String>>,
}

impl ProxyRequest {
    pub(crate) fn reply(self, result: Result<Vec<[u8; 16]>, String>) {
        let _ = self.reply.send(result);
    }
}

#[derive(Clone)]
enum ThreadState {
    Running,
    Exited {
        result: i32,
        // Diagnóstico do trap/cancel (thread_trap); join devolve
        // PTHREAD_CANCELED e o C não lê a mensagem.
        #[allow(dead_code)]
        trap: Option<String>,
    },
}

struct ThreadRecord {
    state: ThreadState,
    detached: bool,
    joined: bool,
    control: Arc<InstanceControl>,
    os_thread: Option<std::thread::ThreadId>,
}

struct GroupInner {
    main_ptr: Option<u32>,
    threads: HashMap<u32, ThreadRecord>,
    proxy_queue: VecDeque<ProxyRequest>,
    mailbox_generation: HashMap<u32, u64>,
    keepalive: i64,
    strongrefs: HashSet<u32>,
    names: HashMap<u32, String>,
    terminated: bool,
    last_spawn_error: Option<String>,
}

/// Grupo de pthreads de uma instância (main + clones).
pub(crate) struct PthreadGroup {
    inner: Mutex<GroupInner>,
    changed: Condvar,
    /// Serializa alocação sintética (`pthread_create` importado
    /// direto) p/ dois creates não disputarem as páginas novas.
    synthetic_alloc: Mutex<()>,
}

impl PthreadGroup {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(GroupInner {
                main_ptr: None,
                threads: HashMap::new(),
                proxy_queue: VecDeque::new(),
                mailbox_generation: HashMap::new(),
                keepalive: 0,
                strongrefs: HashSet::new(),
                names: HashMap::new(),
                terminated: false,
                last_spawn_error: None,
            }),
            changed: Condvar::new(),
            synthetic_alloc: Mutex::new(()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GroupInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn register_main(&self, pthread_ptr: u32) {
        if pthread_ptr != 0 {
            let mut inner = self.lock();
            if inner.main_ptr.is_none() {
                inner.main_ptr = Some(pthread_ptr);
            }
        }
    }

    pub(crate) fn main_ptr(&self) -> Option<u32> {
        self.lock().main_ptr
    }

    pub(crate) fn is_terminated(&self) -> bool {
        self.lock().terminated
    }

    pub(crate) fn live_threads(&self) -> usize {
        self.lock()
            .threads
            .values()
            .filter(|record| matches!(record.state, ThreadState::Running))
            .count()
    }

    #[allow(dead_code)] // diagnóstico/teste
    pub(crate) fn last_spawn_error(&self) -> Option<String> {
        self.lock().last_spawn_error.clone()
    }

    #[allow(dead_code)] // diagnóstico/teste
    pub(crate) fn thread_trap(&self, pthread_ptr: u32) -> Option<String> {
        match self.lock().threads.get(&pthread_ptr).map(|r| &r.state) {
            Some(ThreadState::Exited { trap, .. }) => trap.clone(),
            _ => None,
        }
    }

    pub(crate) fn mailbox_await(&self, pthread_ptr: u32) {
        let mut inner = self.lock();
        inner.mailbox_generation.entry(pthread_ptr).or_insert(0);
    }

    /// Acorda quem espera mailbox de `target` (main processando
    /// fila / pthread dormindo em futex do mailbox C).
    pub(crate) fn notify_mailbox(&self, target: u32) {
        let os_thread = {
            let mut inner = self.lock();
            *inner.mailbox_generation.entry(target).or_insert(0) += 1;
            inner
                .threads
                .get(&target)
                .and_then(|record| record.os_thread)
        };
        self.changed.notify_all();
        if let Some(os_thread) = os_thread {
            boa_engine::object::builtins::wake_thread_waits(os_thread);
        }
    }

    pub(crate) fn keepalive_push(&self) {
        self.lock().keepalive += 1;
    }

    pub(crate) fn keepalive_pop(&self) {
        let mut inner = self.lock();
        inner.keepalive = (inner.keepalive - 1).max(0);
    }

    #[allow(dead_code)] // diagnóstico/teste
    pub(crate) fn keepalive_count(&self) -> i64 {
        self.lock().keepalive
    }

    pub(crate) fn set_strongref(&self, pthread_ptr: u32) {
        self.lock().strongrefs.insert(pthread_ptr);
    }

    pub(crate) fn set_name(&self, pthread_ptr: u32, name: String) {
        self.lock().names.insert(pthread_ptr, name);
    }

    pub(crate) fn get_name(&self, pthread_ptr: u32) -> Option<String> {
        self.lock().names.get(&pthread_ptr).cloned()
    }

    /// `__emscripten_thread_crashed`: registra o crash da thread
    /// corrente (join devolve PTHREAD_CANCELED com o trap).
    pub(crate) fn mark_crashed(&self, pthread_ptr: Option<u32>) {
        if let Some(ptr) = pthread_ptr {
            let mut inner = self.lock();
            if let Some(record) = inner.threads.get_mut(&ptr) {
                if matches!(record.state, ThreadState::Running) {
                    record.state = ThreadState::Exited {
                        result: -1,
                        trap: Some("__emscripten_thread_crashed".to_string()),
                    };
                }
            }
        }
        self.changed.notify_all();
    }

    /// Libera o registro de uma thread encerrada (free_data/
    /// cleanup). Thread rodando não é liberada.
    pub(crate) fn free_data(&self, pthread_ptr: u32) {
        let mut inner = self.lock();
        let exited = matches!(
            inner.threads.get(&pthread_ptr).map(|r| &r.state),
            Some(ThreadState::Exited { .. })
        );
        if exited {
            inner.threads.remove(&pthread_ptr);
            inner.strongrefs.remove(&pthread_ptr);
        }
    }

    fn spawn_error(&self, message: String, code: i32) -> i32 {
        self.lock().last_spawn_error = Some(message);
        code
    }

    /// `__pthread_create_js`: cria a thread OS real executando a
    /// start routine (índice na tabela indireta) sobre o clone.
    /// `host_ptr`/`host_fn` são o estado de imports do clone;
    /// `host_keepalive` mantém esse estado vivo até a thread
    /// sair; `instance_slot` recebe o ponteiro da instância do
    /// clone durante a execução (spawn aninhado/exit).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(
        self: &Arc<Self>,
        parent: &mut JitInstance,
        pthread_ptr: u32,
        start_routine: u32,
        arg: u32,
        host_ptr: *mut std::ffi::c_void,
        host_fn: Option<HostImportFn>,
        host_keepalive: Arc<dyn std::any::Any + Send + Sync>,
        instance_slot: Arc<AtomicUsize>,
        ptr_slot: Arc<AtomicU32>,
        deadline: Instant,
    ) -> Result<(), i32> {
        let limits = parent.limits();
        let read_u32 = |instance: &JitInstance, addr: u64| -> Option<u32> {
            let mut bytes = [0u8; 4];
            instance
                .memory_read_bytes(0, addr, &mut bytes)
                .then(|| u32::from_le_bytes(bytes))
        };
        if pthread_ptr == 0 {
            return Err(self.spawn_error("pthread_ptr null".into(), errno::EINVAL));
        }
        let base = u64::from(pthread_ptr);
        let mem_len = parent.memory_len(0).unwrap_or(0) as u64;
        if base + pthread_layout::MIN_BLOCK > mem_len {
            return Err(self.spawn_error("bloco pthread fora da memória".into(), errno::EINVAL));
        }
        let self_ptr = read_u32(parent, base + pthread_layout::SELF);
        if self_ptr != Some(pthread_ptr) {
            return Err(self.spawn_error(
                "struct pthread: self != ptr (layout divergente)".into(),
                errno::EINVAL,
            ));
        }
        let detach_state = read_u32(parent, base + pthread_layout::DETACH_STATE).unwrap_or(0);
        // Layout real emcc (+48/+52) preferido; sintético clang
        // (+56/+60) como fallback quando o real não é plausível.
        let stack_plausible = |top: u32, size: u32| {
            size > 0
                && size as usize <= limits.max_pthread_stack_bytes
                && u64::from(top) <= mem_len
                && u64::from(top) >= u64::from(size)
                && top.is_multiple_of(16)
        };
        let real_top = read_u32(parent, base + pthread_layout::STACK_TOP).unwrap_or(0);
        let real_size = read_u32(parent, base + pthread_layout::STACK_SIZE).unwrap_or(0);
        let (stack_top, stack_size) = if stack_plausible(real_top, real_size) {
            (real_top, real_size)
        } else {
            (
                read_u32(parent, base + pthread_layout::STACK_TOP_SYNTHETIC).unwrap_or(0),
                read_u32(parent, base + pthread_layout::STACK_SIZE_SYNTHETIC).unwrap_or(0),
            )
        };
        let tls_ptr = read_u32(parent, base + pthread_layout::TLS).unwrap_or(0);
        if !stack_plausible(stack_top, stack_size) {
            return Err(self.spawn_error(
                format!(
                    "stack de pthread inválida (topo {stack_top:#x}, tamanho \
                     {stack_size}, teto {})",
                    limits.max_pthread_stack_bytes
                ),
                errno::EAGAIN,
            ));
        }
        // TLS: tamanho/alinhamento dos exports do linker, se houver.
        let tls_size = parent
            .export_index("__tls_size", ExportKind::Global)
            .and_then(|index| parent.global_value(index))
            .map(|value| match value {
                JitVal::I32(v) => v as u32,
                _ => 0,
            })
            .unwrap_or(0);
        if tls_size > 0 {
            if tls_ptr == 0 || u64::from(tls_ptr) + u64::from(tls_size) > mem_len {
                return Err(
                    self.spawn_error("TLS de pthread fora da memória".into(), errno::EINVAL)
                );
            }
            if parent
                .export_index("__wasm_init_tls", ExportKind::Func)
                .is_none()
            {
                return Err(self.spawn_error(
                    "módulo com TLS sem export __wasm_init_tls".into(),
                    errno::EAGAIN,
                ));
            }
        }
        // Start routine válida na tabela indireta do pai.
        let table_index = parent.indirect_table_index();
        let Some((func_index, own)) = parent.table_element_func(table_index, start_routine) else {
            return Err(self.spawn_error(
                "start_routine fora da tabela indireta ou null".into(),
                errno::EINVAL,
            ));
        };
        if !own {
            return Err(self.spawn_error("start_routine de outra instância".into(), errno::EINVAL));
        }
        let sig = parent.func_sig(func_index as usize);
        let sig_ok = sig.as_ref().is_some_and(|sig| {
            (sig.params.is_empty() || sig.params == [JitType::I32])
                && (sig.results.is_empty() || sig.results == [JitType::I32])
        });
        if !sig_ok {
            return Err(self.spawn_error(
                "start_routine com assinatura != (i32)->i32".into(),
                errno::EINVAL,
            ));
        }
        // __stack_pointer importado = compartilhado entre threads:
        // não dá p/ ter stack por thread. Declarado.
        if let Some(index) = parent.export_index("__stack_pointer", ExportKind::Global) {
            if parent.global_imported(index) {
                return Err(self.spawn_error(
                    "__stack_pointer importado/compartilhado: sem stack por thread".into(),
                    errno::EAGAIN,
                ));
            }
        }
        {
            // Sem chamar spawn_error com o lock segurado (ele
            // trava o mesmo mutex): coleta o erro e solta antes.
            let rejection = {
                let inner = self.lock();
                let live = inner
                    .threads
                    .values()
                    .filter(|r| matches!(r.state, ThreadState::Running))
                    .count();
                if inner.terminated {
                    Some(("grupo terminado".to_string(), errno::EAGAIN))
                } else if live >= limits.max_pthreads {
                    Some((
                        format!("teto de {} pthreads vivos", limits.max_pthreads),
                        errno::EAGAIN,
                    ))
                } else if matches!(
                    inner.threads.get(&pthread_ptr).map(|r| &r.state),
                    Some(ThreadState::Running)
                ) {
                    Some(("pthread_ptr já rodando".to_string(), errno::EINVAL))
                } else {
                    None
                }
            };
            if let Some((message, code)) = rejection {
                return Err(self.spawn_error(message, code));
            }
        }
        let mut clone = match parent.clone_for_pthread(host_ptr, host_fn) {
            Ok(clone) => clone,
            Err(message) => return Err(self.spawn_error(message, errno::EAGAIN)),
        };
        if let Some(index) = clone.export_index("__stack_pointer", ExportKind::Global) {
            clone.set_global_value(index, JitVal::I32(stack_top as i32));
        }
        let control = clone.control();
        {
            let mut inner = self.lock();
            inner.threads.insert(
                pthread_ptr,
                ThreadRecord {
                    state: ThreadState::Running,
                    detached: detach_state == 1,
                    joined: false,
                    control: Arc::clone(&control),
                    os_thread: None,
                },
            );
        }
        ptr_slot.store(pthread_ptr, Ordering::SeqCst);
        let group = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("tg-pthread-{pthread_ptr:#x}"))
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                crate::wasm_jit::set_can_block(true);
                {
                    let mut inner = group.lock();
                    if let Some(record) = inner.threads.get_mut(&pthread_ptr) {
                        record.os_thread = Some(std::thread::current().id());
                    }
                }
                instance_slot.store(&mut clone as *mut JitInstance as usize, Ordering::SeqCst);
                let outcome = run_pthread(
                    &mut clone,
                    pthread_ptr,
                    start_routine,
                    arg,
                    tls_ptr,
                    tls_size,
                    stack_top,
                    stack_size,
                    deadline,
                );
                instance_slot.store(0, Ordering::SeqCst);
                if std::env::var_os("TG_HOST_DEBUG").is_some() {
                    eprintln!("pthread {pthread_ptr:#x} outcome: {outcome:?}");
                }
                let (cancel, exit) = clone.thread_flags();
                let (result, trap) = match (exit, outcome) {
                    (Some(value), _) => (value, None),
                    (None, Ok(value)) => (value, None),
                    (None, Err(trap)) => (
                        -1,
                        Some(if cancel {
                            "pthread_cancel cooperativo".to_string()
                        } else {
                            trap.message()
                        }),
                    ),
                };
                // Cleanup export (libera dados da thread no C),
                // com graça curta além do deadline.
                for name in ["_emscripten_thread_cleanup", "__emscripten_thread_cleanup"] {
                    if let Some(index) = clone.export_index(name, ExportKind::Func) {
                        let cleanup_deadline =
                            deadline.max(Instant::now() + Duration::from_secs(2));
                        let _ = call_export(
                            &mut clone,
                            index,
                            &[JitVal::I32(pthread_ptr as i32)],
                            cleanup_deadline,
                        );
                        break;
                    }
                }
                {
                    let mut inner = group.lock();
                    let remove = match inner.threads.get_mut(&pthread_ptr) {
                        Some(record) => {
                            // mark_crashed pode ter registrado antes.
                            if matches!(record.state, ThreadState::Running) {
                                record.state = ThreadState::Exited { result, trap };
                            }
                            record.detached && !inner.strongrefs.contains(&pthread_ptr)
                        }
                        None => false,
                    };
                    if remove {
                        inner.threads.remove(&pthread_ptr);
                    }
                }
                group.changed.notify_all();
                drop(clone);
                drop(host_keepalive);
            });
        match spawned {
            Ok(_handle) => Ok(()),
            Err(error) => {
                self.lock().threads.remove(&pthread_ptr);
                Err(self.spawn_error(format!("spawn de thread OS falhou: {error}"), errno::EAGAIN))
            }
        }
    }

    /// `pthread_create` importado direto (não é o caminho
    /// Emscripten, onde o C aloca o bloco): o host cresce a
    /// memória shared, monta struct+TLS+stack (64 KiB, attr
    /// ignorado — declarado) e spawna. Limite declarado: só p/
    /// módulo que não gerencia o crescimento do heap por conta
    /// própria; páginas crescidas podem colidir com malloc/sbrk
    /// do programa. Falha de spawn deixa as páginas crescidas.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_synthetic(
        self: &Arc<Self>,
        parent: &mut JitInstance,
        thread_out: u32,
        start_routine: u32,
        arg: u32,
        host_ptr: *mut std::ffi::c_void,
        host_fn: Option<HostImportFn>,
        host_keepalive: Arc<dyn std::any::Any + Send + Sync>,
        instance_slot: Arc<AtomicUsize>,
        ptr_slot: Arc<AtomicU32>,
        deadline: Instant,
    ) -> Result<(), i32> {
        let _guard = self
            .synthetic_alloc
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let limits = parent.limits();
        let tls_size = parent
            .export_index("__tls_size", ExportKind::Global)
            .and_then(|index| parent.global_value(index))
            .map(|value| match value {
                JitVal::I32(v) => v as u32,
                _ => 0,
            })
            .unwrap_or(0);
        let stack_size = (64 * 1024usize).min(limits.max_pthread_stack_bytes) as u32;
        let old_len = parent.memory_len(0).unwrap_or(0) as u64;
        let base = (old_len + 15) & !15;
        let tls_ptr = base + 256;
        let stack_base = (tls_ptr + u64::from(tls_size) + 15) & !15;
        let stack_top = stack_base + u64::from(stack_size);
        let need_pages = stack_top.div_ceil(crate::wasm_jit::PAGE_BYTES);
        let old_pages = old_len.div_ceil(crate::wasm_jit::PAGE_BYTES);
        if need_pages > old_pages && parent.memory_grow(0, need_pages - old_pages).is_none() {
            return Err(self.spawn_error(
                "pthread_create sintético: memory.grow falhou".into(),
                errno::ENOMEM,
            ));
        }
        let pthread_ptr = base as u32;
        let write_u32 = |instance: &mut JitInstance, addr: u64, value: u32| {
            instance.memory_write_bytes(0, addr, &value.to_le_bytes())
        };
        let zero = [0u8; 256];
        let ok = parent.memory_write_bytes(0, base, &zero)
            && write_u32(parent, base + pthread_layout::SELF, pthread_ptr)
            && write_u32(parent, base + pthread_layout::STACK_TOP, stack_top as u32)
            && write_u32(parent, base + pthread_layout::STACK_SIZE, stack_size)
            && write_u32(
                parent,
                base + pthread_layout::STACK_TOP_SYNTHETIC,
                stack_top as u32,
            )
            && write_u32(
                parent,
                base + pthread_layout::STACK_SIZE_SYNTHETIC,
                stack_size,
            )
            && write_u32(parent, base + pthread_layout::TLS, tls_ptr as u32)
            && (thread_out == 0 || write_u32(parent, u64::from(thread_out), pthread_ptr));
        if !ok {
            return Err(self.spawn_error(
                "pthread_create sintético: escrita do bloco falhou".into(),
                errno::ENOMEM,
            ));
        }
        self.spawn(
            parent,
            pthread_ptr,
            start_routine,
            arg,
            host_ptr,
            host_fn,
            host_keepalive,
            instance_slot,
            ptr_slot,
            deadline,
        )
    }

    /// Espera a thread terminar processando a fila da main a cada
    /// fatia (`process` roda sem o lock do grupo). Devolve o
    /// resultado ou errno.
    pub(crate) fn join(
        &self,
        pthread_ptr: u32,
        caller_ptr: Option<u32>,
        deadline: Instant,
        process: &mut dyn FnMut(),
    ) -> Result<i32, i32> {
        if caller_ptr == Some(pthread_ptr) {
            return Err(errno::EDEADLK);
        }
        loop {
            process();
            let inner = self.lock();
            match inner.threads.get(&pthread_ptr) {
                None => return Err(errno::ESRCH),
                Some(record) if record.detached => return Err(errno::EINVAL),
                Some(record) if record.joined => return Err(errno::EINVAL),
                Some(record) => match &record.state {
                    ThreadState::Exited { result, .. } => {
                        let result = *result;
                        drop(inner);
                        let mut inner = self.lock();
                        if let Some(record) = inner.threads.get_mut(&pthread_ptr) {
                            record.joined = true;
                        }
                        if !inner.strongrefs.contains(&pthread_ptr) {
                            inner.threads.remove(&pthread_ptr);
                        }
                        return Ok(result);
                    }
                    ThreadState::Running => {}
                },
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(errno::ETIMEDOUT);
            }
            let slice = (deadline - now).min(Duration::from_millis(5));
            let _ = self
                .changed
                .wait_timeout(inner, slice)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn detach(&self, pthread_ptr: u32) -> Result<(), i32> {
        let mut inner = self.lock();
        match inner.threads.get_mut(&pthread_ptr) {
            None => Err(errno::ESRCH),
            Some(record) if record.detached => Err(errno::EINVAL),
            Some(record) => {
                record.detached = true;
                let remove = matches!(record.state, ThreadState::Exited { .. })
                    && !inner.strongrefs.contains(&pthread_ptr);
                if remove {
                    inner.threads.remove(&pthread_ptr);
                }
                Ok(())
            }
        }
    }

    /// Cancelamento cooperativo: flag + wake do futex. A thread
    /// morre no próximo fuel de loop/wait com resultado
    /// PTHREAD_CANCELED.
    pub(crate) fn cancel(&self, pthread_ptr: u32) -> Result<(), i32> {
        let (control, os_thread) = {
            let inner = self.lock();
            match inner.threads.get(&pthread_ptr) {
                None => return Err(errno::ESRCH),
                Some(record) => (Arc::clone(&record.control), record.os_thread),
            }
        };
        control.request_cancel();
        if let Some(os_thread) = os_thread {
            boa_engine::object::builtins::wake_thread_waits(os_thread);
        }
        self.changed.notify_all();
        Ok(())
    }

    /// Termina todas as threads: cancela+expira+wake e junta com
    /// teto de tempo processando a fila. Devolve quantas seguem
    /// rodando após o teto (morrem no próximo fuel/wait).
    pub(crate) fn terminate_all(&self, cap: Duration, process: &mut dyn FnMut()) -> usize {
        let targets: Vec<(Arc<InstanceControl>, Option<std::thread::ThreadId>)> = {
            let mut inner = self.lock();
            inner.terminated = true;
            // Proxy pendente recebe erro (reply dropado = canal
            // fechado p/ quem espera).
            inner.proxy_queue.clear();
            inner
                .threads
                .values()
                .filter(|r| matches!(r.state, ThreadState::Running))
                .map(|r| (Arc::clone(&r.control), r.os_thread))
                .collect()
        };
        for (control, os_thread) in &targets {
            control.request_cancel();
            control.expire_deadline();
            if let Some(os_thread) = os_thread {
                boa_engine::object::builtins::wake_thread_waits(*os_thread);
            }
        }
        self.changed.notify_all();
        let deadline = Instant::now() + cap;
        loop {
            process();
            let live = self.live_threads();
            if live == 0 || Instant::now() >= deadline {
                return live;
            }
            let inner = self.lock();
            let slice = (deadline - Instant::now()).min(Duration::from_millis(5));
            let _ = self
                .changed
                .wait_timeout(inner, slice)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Enfileira import JS de um pthread p/ a main executar e
    /// espera a resposta até o deadline da thread.
    pub(crate) fn proxy_call(
        &self,
        import_index: u32,
        args: Vec<[u8; 16]>,
        deadline: Instant,
    ) -> Result<Vec<[u8; 16]>, String> {
        let (sender, receiver) = sync_channel(1);
        {
            let mut inner = self.lock();
            if inner.terminated {
                return Err("grupo pthread terminado".to_string());
            }
            if inner.proxy_queue.len() >= 1024 {
                return Err("fila de proxy pthread cheia (teto 1024)".to_string());
            }
            inner.proxy_queue.push_back(ProxyRequest {
                import_index,
                args,
                reply: sender,
            });
        }
        self.changed.notify_all();
        loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {
                    if self.is_terminated() {
                        return Err("grupo pthread terminado".to_string());
                    }
                    if Instant::now() >= deadline {
                        return Err("deadline da thread esperando proxy p/ main".to_string());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("proxy p/ main descartado".to_string());
                }
            }
        }
    }

    /// Drena pedidos de proxy (main thread executa e responde).
    pub(crate) fn take_proxy_requests(&self) -> Vec<ProxyRequest> {
        self.lock().proxy_queue.drain(..).collect()
    }

    pub(crate) fn has_proxy_requests(&self) -> bool {
        !self.lock().proxy_queue.is_empty()
    }
}

/// Chama export alocando resultados conforme a assinatura
/// (ex. `_emscripten_tls_init` real é `()->i32`, não `()->()`).
pub(crate) fn call_export(
    instance: &mut JitInstance,
    index: usize,
    args: &[JitVal],
    deadline: Instant,
) -> Result<Vec<JitVal>, JitTrap> {
    let mut results: Vec<JitVal> = instance
        .func_sig(index)
        .map(|sig| {
            sig.results
                .iter()
                .map(|ty| JitVal::default_for(*ty))
                .collect()
        })
        .unwrap_or_default();
    instance.call(index, args, &mut results, deadline)?;
    Ok(results)
}

/// Sequência de entrada da thread (ver doc do módulo).
#[allow(clippy::too_many_arguments)]
fn run_pthread(
    clone: &mut JitInstance,
    pthread_ptr: u32,
    start_routine: u32,
    arg: u32,
    tls_ptr: u32,
    tls_size: u32,
    stack_top: u32,
    stack_size: u32,
    deadline: Instant,
) -> Result<i32, JitTrap> {
    // Build emcc real: `establishStackSpace` do glue —
    // emscripten_stack_set_limits(stackHigh, stackLow) +
    // _emscripten_stack_restore(stackHigh), pois
    // __stack_pointer não é exportado. Sem esses exports, o
    // global __stack_pointer já foi posto no spawn (sintético).
    if let Some(index) = clone.export_index("emscripten_stack_set_limits", ExportKind::Func) {
        let arity = clone
            .func_sig(index)
            .map(|sig| sig.params.len())
            .unwrap_or(0);
        if arity == 2 {
            call_export(
                clone,
                index,
                &[
                    JitVal::I32(stack_top as i32),
                    JitVal::I32(stack_top.wrapping_sub(stack_size) as i32),
                ],
                deadline,
            )?;
        }
    }
    for name in ["_emscripten_stack_restore", "emscripten_stack_restore"] {
        if let Some(index) = clone.export_index(name, ExportKind::Func) {
            call_export(clone, index, &[JitVal::I32(stack_top as i32)], deadline)?;
            break;
        }
    }
    if tls_size > 0 {
        if let Some(index) = clone.export_index("__wasm_init_tls", ExportKind::Func) {
            call_export(clone, index, &[JitVal::I32(tls_ptr as i32)], deadline)?;
        }
    }
    for name in ["__emscripten_thread_init", "_emscripten_thread_init"] {
        if let Some(index) = clone.export_index(name, ExportKind::Func) {
            let arity = clone
                .func_sig(index)
                .map(|sig| sig.params.len())
                .unwrap_or(0);
            let all = [
                JitVal::I32(pthread_ptr as i32),
                JitVal::I32(0),
                JitVal::I32(0),
                JitVal::I32(1),
                JitVal::I32(0),
                JitVal::I32(0),
            ];
            let args: Vec<JitVal> = (0..arity)
                .map(|i| all.get(i).copied().unwrap_or(JitVal::I32(0)))
                .collect();
            call_export(clone, index, &args, deadline)?;
            break;
        }
    }
    // Build emcc real: PThread.threadInitTLS() chama
    // _emscripten_tls_init() sem argumentos (lê __tls_base posto
    // pelo thread_init). Sintético usa __wasm_init_tls(tls).
    for name in ["_emscripten_tls_init", "__emscripten_tls_init"] {
        if let Some(index) = clone.export_index(name, ExportKind::Func) {
            let arity = clone
                .func_sig(index)
                .map(|sig| sig.params.len())
                .unwrap_or(0);
            if arity == 0 {
                call_export(clone, index, &[], deadline)?;
            }
            break;
        }
    }
    let table_index = clone.indirect_table_index();
    let func_index = clone
        .table_element_func(table_index, start_routine)
        .map(|(func, _)| func as usize)
        .ok_or(JitTrap::IndirectCallToNull)?;
    let sig = clone.func_sig(func_index).ok_or(JitTrap::Unknown)?;
    let args: Vec<JitVal> = sig.params.iter().map(|_| JitVal::I32(arg as i32)).collect();
    let mut results: Vec<JitVal> = sig
        .results
        .iter()
        .map(|ty| JitVal::default_for(*ty))
        .collect();
    clone.call_table_element(table_index, start_routine, &args, &mut results, deadline)?;
    let result = match results.first() {
        Some(JitVal::I32(value)) => *value,
        _ => 0,
    };
    // Build emcc real: invokeEntryPoint do glue chama
    // __emscripten_thread_exit(result) ao sair — publica estado
    // p/ pthread_join (musl), notifica mailbox e chama o import
    // _emscripten_thread_cleanup (host). Trap aqui (unwind) não
    // apaga o resultado já obtido.
    for name in ["_emscripten_thread_exit", "__emscripten_thread_exit"] {
        if let Some(index) = clone.export_index(name, ExportKind::Func) {
            let arity = clone
                .func_sig(index)
                .map(|sig| sig.params.len())
                .unwrap_or(0);
            if arity == 1 {
                let grace = deadline.max(Instant::now() + Duration::from_secs(2));
                let _ = call_export(clone, index, &[JitVal::I32(result)], grace);
            }
            break;
        }
    }
    Ok(result)
}

/// Timeout de wait/sleep a partir do slot do argumento.
pub(crate) fn timeout_duration(unit: TimeoutUnit, slot: &[u8; 16]) -> Option<Duration> {
    match unit {
        TimeoutUnit::Ns => {
            let ns = i64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8]));
            if ns < 0 {
                None
            } else {
                Some(Duration::from_nanos(ns as u64))
            }
        }
        TimeoutUnit::MsFloat => {
            let ms = f64::from_le_bytes(slot[..8].try_into().unwrap_or([0; 8]));
            if !ms.is_finite() || ms < 0.0 {
                None
            } else {
                Some(Duration::from_secs_f64(ms / 1000.0))
            }
        }
        TimeoutUnit::MsInt => {
            let ms = i32::from_le_bytes(slot[..4].try_into().unwrap_or([0; 4]));
            if ms < 0 {
                None
            } else {
                Some(Duration::from_millis(ms as u64))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_suportados_e_fora() {
        for name in HOST_SUPPLIABLE_NAMES {
            assert!(
                matches!(classify("env", name), Some(Ok(_)))
                    || matches!(
                        resolve_kind(
                            "env",
                            name,
                            &[JitType::I32, JitType::I32, JitType::F64],
                            &[JitType::I32]
                        ),
                        Some(Ok(_))
                    )
                    || matches!(resolve_kind("env", name, &[JitType::F64], &[]), Some(Ok(_)))
                    || matches!(
                        resolve_kind(
                            "env",
                            name,
                            &[JitType::I32, JitType::I64, JitType::F64],
                            &[JitType::I32]
                        ),
                        Some(Ok(_))
                    ),
                "{name} deveria ser suportado"
            );
        }
        for name in HOST_UNSUPPORTED_NAMES {
            assert!(
                matches!(classify("env", name), Some(Err(_))),
                "{name} deveria ser LinkError declarado"
            );
        }
        assert!(classify("env", "host_add").is_none());
        assert!(classify("outro", "__pthread_create_js").is_none());
        // Mailbox C como import: declarado fora, nunca stub.
        assert!(matches!(
            classify("env", "__emscripten_thread_mailbox_get_proxied_function"),
            Some(Err(_))
        ));
    }

    #[test]
    fn resolve_assinaturas_reais_emcc_7() {
        // Fixture emcc 7.0.5 real (fixtures-real/REPORT.md).
        use JitType::{F64, I32};
        for (name, params, results, kind) in [
            (
                "_emscripten_receive_on_main_thread_js",
                vec![I32; 7],
                vec![F64],
                HostKind::ReceiveOnMain,
            ),
            (
                "_emscripten_notify_mailbox_postmessage",
                vec![I32, I32],
                vec![],
                HostKind::NotifyMailbox,
            ),
            (
                "_emscripten_init_main_thread_js",
                vec![I32],
                vec![],
                HostKind::InitMainThreadJs,
            ),
            ("emscripten_get_now", vec![], vec![F64], HostKind::GetNow),
            (
                "emscripten_check_blocking_allowed",
                vec![],
                vec![],
                HostKind::CheckBlockingAllowed,
            ),
            (
                "emscripten_exit_with_live_runtime",
                vec![],
                vec![],
                HostKind::ExitWithLiveRuntime,
            ),
            (
                "emscripten_resize_heap",
                vec![I32],
                vec![I32],
                HostKind::ResizeHeap,
            ),
            ("exit", vec![I32], vec![], HostKind::Exit),
            // Variantes sintéticas clang seguem aceitas.
            (
                "_emscripten_receive_on_main_thread_js",
                vec![I32; 3],
                vec![I32],
                HostKind::ReceiveOnMain,
            ),
            (
                "_emscripten_notify_mailbox_postmessage",
                vec![I32],
                vec![],
                HostKind::NotifyMailbox,
            ),
            (
                "_emscripten_init_main_thread_js",
                vec![],
                vec![],
                HostKind::InitMainThreadJs,
            ),
        ] {
            assert!(
                matches!(resolve_kind("env", name, &params, &results), Some(Ok(k)) if k == kind),
                "{name} {params:?}->{results:?}"
            );
        }
    }

    #[test]
    fn resolve_assinatura_errada_e_linkerror() {
        assert!(matches!(
            resolve_kind(
                "env",
                "__pthread_create_js",
                &[JitType::I32],
                &[JitType::I32]
            ),
            Some(Err(_))
        ));
        assert!(matches!(
            resolve_kind(
                "env",
                "__pthread_create_js",
                &[JitType::I32, JitType::I32, JitType::I32, JitType::I32],
                &[JitType::I32]
            ),
            Some(Ok(HostKind::CreateJs))
        ));
        assert!(matches!(
            resolve_kind(
                "env",
                "__emscripten_atomic_wait_u32",
                &[JitType::I32, JitType::I32, JitType::I64],
                &[JitType::I32]
            ),
            Some(Ok(HostKind::AtomicWaitU32(TimeoutUnit::Ns)))
        ));
    }
}

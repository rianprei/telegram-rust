# Patch telegram-rust sobre o boa_engine 0.20.0

Vendorização: `boa_engine` 0.20.0 do crates.io (licença `Unlicense OR MIT`,
campo `license` no `Cargo.toml`; o pacote do registry não traz arquivos de
licença separados — só `README.md`/`ABOUT.md`, copiados). Copiados `src/`,
`Cargo.toml` normalizado do registry, `README.md`, `ABOUT.md`. **Não**
copiados `tests/` e `benches/`; as seções `[[test]]`/`[[bench]]` foram
removidas do `Cargo.toml` vendorizado (dev-dependencies mantidas: os testes
unitários em `src/` usam `indoc` etc.). O workspace aponta pra cá via
`[patch.crates-io] boa_engine = { path = "vendor/boa_engine" }` no
`Cargo.toml` raiz.

## Por quê

Threads-spec / memória compartilhada WASM: o `SharedArrayBuffer` precisa
aliasar um backing externo do host (mmap da memória linear WASM), e o host
precisa de `wait`/`notify` no **mesmo** registry futex do `Atomics.wait`/
`Atomics.notify` JS (que é global, chaveado por endereço absoluto), além de
acordar os waiters de uma thread no terminate de Worker.

## O que muda (mínimo, comportamento JS idêntico)

Sem dependência nova, sem C. Arquivos tocados dentro da crate:

1. `src/builtins/array_buffer/shared.rs` — o grosso:
   - `Inner.buffer: Box<[AtomicU8]>` vira `SharedBytes` (tipo próprio,
     `Deref<Target = [AtomicU8]>`): `Owned(Box<[AtomicU8]>)` (caminho
     original) ou `External { ptr, len, _owner: Arc<dyn Any+Send+Sync> }`.
   - `Inner.current_len: Option<AtomicUsize>` (portable-atomic) vira
     `Option<Arc<std::sync::atomic::AtomicUsize>>` — a mesma célula de
     comprimento pode ser compartilhada/observada pelo host.
   - Novo `Inner.on_grow: Option<Arc<dyn Fn(usize)+Send+Sync>>`.
   - `Inner::grow_to(new_len) -> bool`: grow monotônico único usado pelo JS
     `SharedArrayBuffer.prototype.grow` e pelo host `grow_to`; chama
     `on_grow(new_len)` **antes** do CAS que publica o novo comprimento
     (commit de páginas do host; equivale ao `HostGrowSharedArrayBuffer`
     que o upstream deixa como TODO). `false` p/ fixo/shrink/`> max`.
   - `SharedArrayBuffer::as_ptr()` agora é `pub` e retorna `*const u8`
     (antes `pub(crate) -> *const AtomicU8`; chamadores internos ajustados).
   - API pública nova em `SharedArrayBuffer`: `from_external` (unsafe),
     `max_byte_length`, `byte_length`, `grow_to`, `wait_i32`, `wait_i64`,
     `notify`, `wake_thread_waits`, e o enum `SharedWaitResult`.
2. `src/builtins/atomics/futex.rs`:
   - `FutexWaiter` ganha `thread_id: Option<ThreadId>`, preenchido em
     `add_waiter` com a thread que espera.
   - `FutexWaiters::wake_thread(thread_id)` + `pub(crate) fn
     wake_thread_waits(thread_id)`: acordam e removem todos os waiters da
     thread em qualquer endereço; o waiter acordado retorna `Ok`.
   - `AtomicsWaitResult`, `wait` e `notify`: `pub(super)` → `pub(crate)`
     (p/ `shared.rs` delegar ao mesmo registry).
3. `src/builtins/atomics/mod.rs`: `mod futex;` → `pub(crate) mod futex;`.
4. `src/builtins/array_buffer/mod.rs`: re-exporta `SharedWaitResult`.
5. `src/object/builtins/jssharedarraybuffer.rs`: delegações no
   `JsSharedArrayBuffer` (`from_external`, `as_ptr`, `max_byte_length`,
   `grow_to`, `wait_i32`, `wait_i64`, `notify`, `wake_thread_waits`),
   re-export de `SharedWaitResult` e função livre `wake_thread_waits`
   (ambos acessíveis como `boa_engine::object::builtins::...`).
6. `src/object/jsobject.rs` (Fase 2c GC, 2026-12-27): novo tipo
   público `WeakJsObject` (`new(&JsObject)`, `upgrade() ->
   Option<JsObject>`, `Clone`) sobre `WeakGc` interno — referência
   fraca de host p/ cache de identidade sem o `AddToKeptObjects`
   do construtor JS `WeakRef` (que manteria o alvo vivo até o fim
   do job). Acessível como `boa_engine::object::WeakJsObject`.
   Usado pelo opaco GC WasmGC: identidade preservada enquanto o
   JS segura o opaco; soltou, o finalizer do dado nativo libera
   a raiz JS-held e o objeto WASM volta a ser coletável.

## API pública resultante

```rust
use boa_engine::object::builtins::{JsSharedArrayBuffer, SharedWaitResult, wake_thread_waits};
// SharedWaitResult também em boa_engine::builtins::array_buffer::SharedWaitResult

// SharedArrayBuffer (boa_engine::builtins::array_buffer::SharedArrayBuffer)
unsafe fn from_external(ptr: *mut u8, max_len: usize,
    current_len: Arc<AtomicUsize>,                 // std
    owner: Arc<dyn Any + Send + Sync>,
    on_grow: Option<Arc<dyn Fn(usize) + Send + Sync>>) -> Self
fn as_ptr(&self) -> *const u8
fn max_byte_length(&self) -> usize
fn byte_length(&self) -> usize                     // SeqCst
fn grow_to(&self, new_len: usize) -> bool
fn wait_i32(&self, offset: usize, expected: i32,
    timeout: Option<Duration>) -> Result<SharedWaitResult, String>
fn wait_i64(&self, offset: usize, expected: i64,
    timeout: Option<Duration>) -> Result<SharedWaitResult, String>
fn notify(&self, offset: usize, count: u64) -> u64
fn wake_thread_waits(thread_id: ThreadId) -> u64   // associada, sem self

// JsSharedArrayBuffer: idem, com from_external(..., context: &mut Context)
```

Semântica/contratos:

- `from_external` sempre cria buffer **growable** (`current_len` presente);
  p/ "fixo", inicialize `current_len = max_len`. Segurança documentada no
  doc-comment: `ptr` u64-alinhado, válido por `max_len` enquanto `owner`
  vivo (o buffer segura o `owner`), acesso atômico concorrente abaixo de
  `current_len`, `on_grow` comita `[atual, new_len)` antes de retornar e
  deve ser idempotente/monotônico (pode ser chamado p/ comprimento que
  perde corrida de grow, e mais de uma vez).
- `wait_i32` exige offset múltiplo de 4, `wait_i64` múltiplo de 8, ambos
  dentro do `byte_length` atual, senão `Err(String)`. Bloqueia no mesmo
  registry do JS: `Atomics.notify` JS acorda host e `notify` host acorda
  `Atomics.wait` JS. Não passa pelo `can_block` do Context (é host).
- `notify` com offset fora do `byte_length` retorna `0`.
- `wake_thread_waits` acorda waiters JS e host da thread; retorno `Ok` /
  `"ok"`. Retorna quantos acordou (`0` também se o lock global estiver
  envenenado — idem `notify`).

## Como re-aplicar num upgrade do Boa

1. Baixar a nova versão do registry, substituir `src/`, `Cargo.toml`
   (remover `[[test]]`/`[[bench]]` de novo), `README.md`/`ABOUT.md`.
2. Reaplicar os 6 itens acima — todos marcados com comentário
   `telegram-rust patch` no código (`grep -rn "telegram-rust patch" src/`).
   Pontos sensíveis a mudança upstream: representação do `Inner` em
   `shared.rs`, o loop CAS do `grow`, `FutexWaiter`/`add_waiter`/
   `remove_waiter` em `futex.rs`, e a visibilidade de `mod futex`.
3. Rodar a prova (binário externo, fora do repo): SAB externo sobre backing
   do host, escrita `Atomics` JS vista no ptr e vice-versa, `grow_to`
   refletindo `byteLength`, `on_grow` antes de publicar o len,
   `wait_i32` acordado por `Atomics.notify` JS, `Atomics.wait` JS acordado
   por `notify` host, `wake_thread_waits` destravando wait infinito (host
   e JS), regressão de SAB comum/growable/fixo.

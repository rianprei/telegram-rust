# Fixtures reais + aarch64 + bench (2026-12-27, fase 2e-g)

Diretório isolado `fixtures-real/` (toolchains, src, out, runner, target-*).
Nenhum código do engine editado; dist/APK não rebuildados.

## Fixtures

| fixture | toolchain (proveniência) | comando | .wasm | SHA256 | resultado no engine |
|---|---|---|---|---|---|
| Emscripten pthread | emsdk git 8a318c8b, emcc 7.0.5 (storage.googleapis.com/webassembly/emscripten-releases-builds) | `emcc -O2 -pthread src/emscripten_pthread.c -o out/emscripten_pthread.js -sEXPORTED_FUNCTIONS=_run_pthread_fixture,_fib,_main -sEXPORTED_RUNTIME_METHODS=ccall -sPTHREAD_POOL_SIZE=4` | 25.365 B | dd0fc1fcc47532797768f78f34f2746cc0540eb4c6844239b3a169f8b0c0fa51 | Module OK, validate true; Instance host-pthread FAIL LinkError (assinaturas, abaixo); com os 3 imports divergentes supridos via JS: Instance/ctors/fib(20)=6765 OK, run_pthread_fixture=-1000 (pthread_create da 1ª thread recusado pelo host) |
| Dart WasmGC | Dart SDK 3.14.5 stable (storage.googleapis.com/dart-archive/channels/stable/release/3.14.5/sdk/dartsdk-linux-x64-release.zip) | `dart compile wasm src/dart_fixture.dart -o out/dart_fixture.wasm` | 15.080 B | b5890451cab822f3dea1394ad590714c06bf50e09b5dd0681938d4477784968c | Module OK (com/sem builtins opt), Instance OK com glue adaptado, `$invokeMain` FAIL não-chamável |
| Kotlin/Wasm GC | Kotlin 2.5.0 (github.com/JetBrains/kotlin/releases/download/v2.5.0/kotlin-compiler-2.5.0.zip, sha256 do zip confere com o .sha256 oficial eed3e0c9…) | `kotlinc-wasm src/kotlin_fixture.kt -Xwasm-target=wasm-js -libraries …/kotlin-stdlib-wasm-js.klib -ir-output-dir out/kotlin -ir-output-name kotlin_fixture -main call` + 2ª etapa `-Xinclude=out/kotlin/kotlin_fixture.klib` (mesmas flags) | 737.648 B, 3.501 funções, 783 imports | 71d7e48f3a5c7f81c3a61d7561e950d6b23673dfc8c134ce81063d88be145a7c | Module OK; Instance FAIL RuntimeError "acesso GC em null" |

Runner: `runner/` (crate isolada, path-dep p/ crates/miniapp + patch boa
vendor, `CARGO_TARGET_DIR=target-runner`), Boa Context +
`install_webassembly`, bytes em base64. Glue Dart replicado do `.mjs`
gerado (dart2wasm B..N, Proxy "" p/ string constants, wasm:js-string
manual, JSTag/Tag); glue Kotlin = `kotlin_fixture.import-object.mjs` +
`js-builtins.mjs` com só a sintaxe de módulo removida
(`out/kotlin-glue-adapted.js`). Esperado dos programas:
fib(20)=6765, sum=Σ(i²+(i+1)², i=1..100)=686900, joined len 12;
pthread counter=100000 (4×25000 mutex), tls_sum=38.

## Incompatibilidades exatas (repro p/ fase final)

### Emscripten 7.0.5 -pthread vs host pthread (`crates/miniapp/src/wasm_pthread.rs:443-454`)
Imports reais do módulo (wasm-dis): memória shared importada 256/256,
`__pthread_create_js (i32,i32,i32,i32)->i32` (casa),
`_emscripten_thread_mailbox_await (i32)`, `_emscripten_thread_set_strongref (i32)`,
`_emscripten_thread_cleanup (i32)` (casam), e 3 que NÃO casam:
- `_emscripten_receive_on_main_thread_js`: real `(7×i32)->f64`, host espera `(3×i32)->i32` → LinkError observado.
- `_emscripten_notify_mailbox_postmessage`: real `(i32,i32)`, host espera `(i32)`.
- `_emscripten_init_main_thread_js`: real `(i32)`, host espera `()`.
Imports novos fora do inventário host (JS precisa suprir; runner supriu):
`emscripten_get_now()->f64`, `emscripten_check_blocking_allowed()`,
`emscripten_exit_with_live_runtime()`, `exit(i32)`,
`emscripten_resize_heap(i32)->i32`, `wasi_snapshot_preview1.fd_write`.
Exports reais: `_emscripten_tls_init` (não `__wasm_init_tls`),
`_emscripten_thread_init`, `__set_thread_state`, `__wasm_call_ctors`,
sem `__stack_pointer`/`__tls_base` exportados (globais internos).

### Dart 3.14.5
Módulo importa 300 globais externref de string-constant (módulo `""`),
`dart2wasm.B..N`, `wasm:js-string.{concat,test,length}`,
`WebAssembly.JSTag` (tag externref). Compile options
`{builtins:['js-string'], importedStringConstants:''}` são aceitas
(ignoradas?) e o Instance sobe com glue manual — mas o export
`$invokeMain (param (ref extern))` não é chamável de JS:
`TypeError: not a callable function`. Export com parâmetro GC-ref
não-null não vira função JS chamável.

### Kotlin 2.5.0
783 imports (`js_code.*`, `wasm:js-string.*`, `intrinsics.memory` como
memória E global externref, `intrinsics.tag`, string constants módulo
`'`). Module compila; Instance com o importObject oficial adaptado
falha `RuntimeError: acesso GC em null` durante a instanciação
(antes de `_start`). Hipóteses p/ fase final: global externref
importado (string constant via Proxy / intrinsics.memory) virando
null, ou inicializador global GC lendo ref importada.

## aarch64
QEMU: qemu-user-static 8.2.2 (apt .deb extraído em toolchains/qemu, sem
instalar no sistema). Runner cross-compilado p/ aarch64-unknown-linux-musl
estático (rust-std 1.100.1 oficial static.rust-lang.org em toolchain isolada
hardlinkada; linker clang --target=aarch64-unknown-linux-musl -fuse-ld=lld;
ELF ARM aarch64 statically linked, 24.433.792 B) e rodado sob
qemu-aarch64-static: Emscripten Module/Instance/ctors/fib(20)=6765 OK
(JIT Cranelift aarch64 executa), pthread_create falha igual ao x86;
Dart PASS completo (print fib20=6765 sum=686900 joined=WASM-GC-DART len=12
— build aarch64 é de fonte mais nova que o runner x86, agente paralelo
mexeu no engine entre os builds; no x86 anterior $invokeMain não era
chamável); Kotlin FAIL igual ao x86 (acesso GC em null).
Gap exato restante: hardware Android real/APK on-device NÃO provado
(sem aparelho; device pareado suspeito não tocado), bionic/linker64 não
exercitado (musl estático sob QEMU user, não Android).

## Bench dispatch/cold (binário release existente, 2026-12-27 ~16:27 UTC-3, VM sob contenção de downloads/agentes)
- dispatch_export: wasmi 3811 ns/chamada vs JIT 4053 (+6,4%, paridade prática, dominado pelo loop Boa)
- dispatch_import: wasmi 1969 vs JIT 1543 ns/chamada (-22%)
- big_compile frio (cache virgem, 3 rodadas): wasmi mediana 136 ms; JIT mediana 843 ms (~6,2× nesta rodada contended; doc registrava 3,1×)
- big_compile cache quente JIT: mediana 245 ms (min 161/max 300, ruidoso)
Checksums idênticos nos dois backends.

Otimizações concretas (não implementadas):
Dispatch export (`JitInstance::call`, wasm_jit.rs:6939):
1. `vec![[0u8;16];…]` ×2 por chamada (6963-64) → slots inline na pilha p/ ≤8 args/results.
2. `sync_imported_tables` (5880) aloca `Vec<usize>` por chamada mesmo sem tabela importada → pré-computar índices no ModuleInfo / early-return por flag.
3. `run_with_landing` (5298) `Box::new(Landing)` 1 KiB por chamada → stack/thread_local reutilizável (cuidado siglongjmp: manter volatile).
4. `func_sig` consultado 2× (6949, 7028) → guardar params/results.
Cold compile:
5. Codegen sequencial por função (`compile_ir_functions`, wasm_jit.rs:3959) → paralelizar com thread::scope em chunks (relocs por função são independentes; imagem montada por offsets pré-alocados).
6. Entry stub compilado p/ TODA função (3948-53: 2000 funcs → 4000 compiles) → dedup de entry stubs por assinatura.
7. wasmi `Module::new` sempre roda após JIT ok (wasm.rs:2142, metadados/fallback) → paralelizar com try_jit_compile ou pular quando meta vem do JIT e fallback não é necessário.
8. `opt_level=speed` (wasm_jit.rs:3900) → tier frio `none`/`speed_and_size` + recompila quente, ou por tamanho do módulo.

## Fase final (2026-12-27, correções no engine)

Os três fixtures PASSAM no runner x86 (release, engine atual):

- Emscripten: `Instance(host-pthread): OK`, ctors OK, `fib(20)=6765`,
  `run_pthread_fixture=100000`, stdout `counter=100000 tls_sum=38`.
  Runner supre só memória shared + `fd_write` via JS; todos os imports
  env/pthread são supridos pelo host. Correções: assinaturas reais
  emcc 7.0.5 aceitas ao lado das sintéticas (receive `(7×i32)->f64`,
  notify `(i32,i32)`, init-main `(i32)` executando
  `_emscripten_thread_init(tb,1,1,0,65536,0)` + `_emscripten_tls_init()`);
  imports novos no host (`emscripten_get_now`, check-blocking,
  exit-with-live-runtime, exit, resize-heap); layout real do
  `pthread` (stack top/size em +48/+52, fallback sintético +56/+60);
  entrada do worker = stack_set_limits/restore → `_emscripten_thread_init`
  → `_emscripten_tls_init` → start → `_emscripten_thread_exit`;
  cleanup chama `_emscripten_thread_free_data`. Limite declarado:
  `receive_on_main_thread_js` real sem o glue JS não tem tabela de
  funções proxied — chamadas JS proxied (ex.: printf de pthread via
  fd_write) não executam; se o glue supre o import, JS vence o host.
- Dart: PASS (print `fib20=6765 sum=686900 joined=WASM-GC-DART len=12`,
  `$invokeMain: OK`) — regressão mantida pelo runner + fixture.
- Kotlin: PASS (`console: fib20=6765 sum=686900 joined=WASM-GC-KOTLIN
  len=14`, `_start: OK`). Causa raiz: `intrinsics.memory` é memória
  regular importada (não externref); o JIT recusava memória regular
  importada e caía no interpretador, que trapa GC null no start.
  JIT agora aceita memória regular importada (snapshot + grow limitado
  pelo máximo do objeto JS, sync shadow↔JIT nas fronteiras, re-export
  reusa o mesmo objeto). Trap GC-null do interpretador p/ este módulo
  (`TG_WASM_JIT=0`) segue como limite declarado do fallback.

Bench antes/depois (mesma sessão, reps=7, mediana; checksums iguais):
dispatch_export 255,364→249,376 ms; dispatch_import 70,239→68,623 ms;
big_compile (cache quente) 156,922→153,717 ms; big_compile frio após
otimizações: mediana 393,705 ms em 5 caches virgens (316–428 ms).
Otimizações: slots inline ≤8 em `JitInstance::call`, `func_sig` 1×,
`sync_imported_tables` sem alocação, entry stub genérico deduplicado
por assinatura (ABI 9, `code_ptr` como 4º argumento) e codegen
paralelo em chunks (teto 4 threads, ≥128 funções). `Box<Landing>`
mantido: stack landing arrisca cache de local pós-setjmp por ~50 ns.

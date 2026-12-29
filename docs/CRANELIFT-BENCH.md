# Bench WASM: baseline wasmi vs Cranelift

Harness: `crates/miniapp/examples/bench_wasm.rs` (frente benchmark).
Baseline wasmi medido em **2026-12-26 ~04:32 UTC** e comparação
final wasmi↔Cranelift em **2026-12-26 ~04:47 UTC**, mesma sessão,
mesmo binário `--release`, nesta VM. Números são desta VM sob
contenção — servem p/ razão wasmi↔Cranelift no mesmo ambiente,
não como número absoluto de aparelho.

## Como rodar / comparar

```text
# baseline wasmi (default do harness)
cargo run --release -p telegram-miniapp --example bench_wasm

# Cranelift (mesmas cargas, contagens e checksums)
TG_WASM_BACKEND=cranelift cargo run --release -p telegram-miniapp --example bench_wasm

# opções: BENCH_REPS=7 BENCH_WARMUP=1 BENCH_SCALE=1.0 BENCH_ONLY=scan
```

Seleção de backend: o harness traduz `TG_WASM_BACKEND=wasmi|cranelift`
p/ o env `TG_WASM_JIT` que a integração lê ao compilar cada módulo
(`0` = wasmi puro; `1`/ausente = Cranelift com fallback wasmi), na
função `install()` do example — único ponto de troca. Backend
desconhecido aborta; o harness nunca finge ter medido o outro motor.

## Metodologia

- **API pública de produção**, igual aos testes `#[ignore]` de
  `src/wasm.rs`: contexto Boa + `install_webassembly`, cargas
  chamadas de JS (`globalThis.__ex.<export>(...)`). Setup (decode
  base64 dos bytes, `Module`/`Instance`, fill do heap, reset de
  estado) fica **fora** do tempo; só a chamada da carga é
  cronometrada com `Instant` no Rust (inclui parse do script JS
  curto da chamada, desprezível nas cargas de compute e parte do
  custo real nas de dispatch).
- **Módulos gerados no próprio harness**, bytes montados à mão
  (sem `wat`/`wasm-encoder`, nenhuma dependência nova):
  módulo A de 483 B (compute/memória/dispatch, memória de 1 MiB) e
  módulo grande sintético de 174.355 B (2.000 funções exportadas
  distintas com corpo de mistura + load, tabela de 2.048 entradas,
  heap de 16 MiB — formato Unity single-thread em miniatura).
- **1 warmup + 7 repetições** por carga, reporta mediana/min/max.
  O checksum de cada repetição é conferido: todas têm de devolver
  o mesmo valor (e `fib(28)`/soma do dispatch têm valor conhecido
  assertado), senão o bench aborta.
- **Contextos separados p/ não contaminar**: dispatch roda sem
  `memory.buffer` exposto (senão cada chamada pagaria a sync do
  heap); heap/scan expõem o buffer de 1 MiB (1 chamada por
  repetição, sync incluída); o módulo grande nunca expõe o buffer.
  `big_compile_instantiate` usa contexto novo por repetição
  (cache de compilação é por contexto; decode base64 fora do tempo).
- **Ambiente/contenção declarados**: VM com ~1,5 core efetivo
  (AMD EPYC 9D25, `nproc`=4 mas cota compartilhada), outras frentes
  compilando em paralelo durante a medição — os `max` têm spikes
  de contenção (ex.: `loop_aritmetico` max 88 ms vs mediana 40 ms);
  a **mediana** é o número de comparação. Build `--release`
  (opt-level 3, thin LTO, codegen-units 1, perfil do workspace).
  wasmi 2.0.6 com fuel ligado (custo de produção, não desligado
  p/ o bench).

## Cargas

| carga | o que exercita |
|---|---|
| `fib_recursivo` | `fib(28)` recursivo, ~1,03M chamadas WASM→WASM |
| `loop_aritmetico` | 5M iterações `acc=(acc*33)^(i+(acc>>7))` |
| `dispatch_export_js_wasm` | 50 mil chamadas JS(Boa)→WASM `add(i,1)` em loop JS |
| `dispatch_import_wasm_js` | 20 mil iterações chamando import JS `hostAdd` (resumable) |
| `scan_jsonish` | FNV-1a + contagem de estruturais `"{:` sobre 1 MiB JSON-ish × 8 passadas |
| `heap_load_store` | 1M load/store i32 pseudo-aleatório (read-modify-write) em 1 MiB |
| `big_run_call_indirect` | 100 mil `call_indirect` rotativos entre 2.000 funções |
| `big_compile_instantiate` | `Module`+`Instance` frios do módulo grande (2.000 exports) |

## Baseline wasmi (2026-12-26, mediana de 7, warmup 1, scale 1)

| carga | detalhe | mediana (ms) | min (ms) | max (ms) | ns/unidade | checksum |
|---|---|---:|---:|---:|---:|---|
| fib_recursivo | fib(28), ~1,03M chamadas recursivas | 24.569 | 24.534 | 24.691 | 23.9 ns/chamada | 317811 |
| loop_aritmetico | arith(5000000): acc=(acc*33)^(i+(acc>>7)) | 40.202 | 40.021 | 88.180 | 8.0 ns/iter | -430497905 |
| dispatch_export_js_wasm | 50000 chamadas JS->WASM add(i,1) em loop JS (Boa) | 181.919 | 181.595 | 231.370 | 3638.4 ns/chamada | 1250025000 |
| dispatch_import_wasm_js | callHostLoop(20000): 1 import JS hostAdd por iteração | 38.935 | 37.532 | 39.684 | 1946.7 ns/chamada | -1475796484 |
| scan_jsonish | scan(0, 1MiB, 8): FNV + estruturais sobre buffer JSON-ish | 138.282 | 134.709 | 198.009 | 16.5 ns/byte | 1556449637 |
| heap_load_store | heap(1000000): load/store i32 pseudo-aleatório em 1 MiB (reset fora do tempo) | 14.360 | 14.299 | 15.056 | 14.4 ns/iter | 220173418 |
| big_run_call_indirect | run(100000): call_indirect rotativo entre 2000 funções, heap 16 MiB não exposto | 4.831 | 4.807 | 4.915 | 48.3 ns/chamada | 1966126172 |
| big_compile_instantiate | Module+Instance frios do módulo grande (174355 B, 2000 exports) | 139.862 | 127.083 | 220.329 | 139.9 ms/modulo | -1743025585 |

Leitura rápida do baseline: o interpretador roda compute a
~8–24 ns/operação de loop/chamada nesta VM; a fronteira JS↔WASM
custa ~3,6 µs por export (inclui loop Boa) e ~1,9 µs por import.
É contra essas medianas — mesmos checksums — que o Cranelift deve
ser comparado.

## Comparação final (2026-12-26 ~04:47 UTC, mesma sessão)

Os dois backends rodaram em sequência com o mesmo binário
`--release`, 1 warmup + 7 repetições, cache JIT em disco virgem
no início da rodada Cranelift (`TG_WASM_JIT_CACHE_DIR` novo).
**Contenção declarada:** VM de ~1,5 core efetivo com load
1,2–2,2 durante a medição (outras frentes/daemon); os `max` têm
spikes claros (ex.: fib Cranelift max 53,6 ms vs mediana 5,5 ms;
loop wasmi max 90,0 ms vs mediana 40,4 ms). A **mediana** é o
número de comparação. Checksums idênticos nos dois backends em
todas as cargas.

| carga | wasmi mediana (ms) | Cranelift mediana (ms) | razão (wasmi÷JIT) | checksum (ambos) |
|---|---:|---:|---:|---:|
| fib_recursivo | 23.905 | 5.496 | 4,3× | 317811 |
| loop_aritmetico | 40.370 | 12.754 | 3,2× | -430497905 |
| dispatch_export_js_wasm | 188.185 (3763,7 ns/chamada) | 199.587 (3991,7 ns/chamada) | 0,94× | 1250025000 |
| dispatch_import_wasm_js | 41.704 (2085,2 ns/chamada) | 29.476 (1473,8 ns/chamada) | 1,4× | -1475796484 |
| scan_jsonish | 123.981 | 26.560 | 4,7× | 1556449637 |
| heap_load_store | 14.652 | 4.428 | 3,3× | 220173418 |
| big_run_call_indirect | 4.864 | 3.502 | 1,4× | 1966126172 |
| big_compile_instantiate | 130.736 | 149.390 (cache em disco quente) | 0,88× | -1743025585 |

Min/max da rodada final — wasmi: fib 23.810/24.890, arith
40.120/90.038, dispatch export 186.008/242.110, dispatch import
36.628/99.266, scan 117.173/177.235, heap 14.555/15.018,
big_run 4.742/5.250, big_compile 126.447/143.520. Cranelift: fib
4.155/53.626, arith 10.809/22.050, dispatch export
198.704/251.485, dispatch import 28.855/95.608, scan
26.492/78.593, heap 4.404/4.445, big_run 3.477/3.573,
big_compile 137.489/227.331.

Leitura: compute/memória 3,2–4,7× mais rápido no JIT;
`call_indirect` e dispatch de import ~1,4×; dispatch de export
JS→WASM fica ~6% atrás do wasmi (3,99 µs vs 3,76 µs/chamada,
dominado pelo loop Boa — mesma ordem de grandeza, não ordens).
`big_compile` na tabela é **cache em disco quente** (o warmup
popula o cache; contexto novo por repetição, mas o código nativo
vem do disco) e inclui a compilação wasmi, que sempre roda p/
metadados/fallback. Compile **frio de verdade** (cache virgem a
cada repetição, `BENCH_WARMUP=0 BENCH_REPS=1`, 5 rodadas JIT /
3 wasmi, mesma sessão): Cranelift mediana **510,1 ms**
(506,9–565,6) vs wasmi **172,1 ms** (125,6–173,2) — compilar p/
nativo custa ~3× o interpretador na primeira vez e se paga no
cache em disco nas seguintes (149,4 ms, perto do wasmi).

### Dispatch lento: causa raiz e correção

A observação preliminar pré-estabilização (rodada única sem
warmup) tinha compute ~4–5× mais rápido mas dispatch ~466
µs/chamada export e ~264 µs import — ~100× pior que o wasmi.
Causa raiz, confirmada no código: cada chamada exportada JIT
sincronizava os shadows wasmi de memória/global **incondicional
e em dobro** (antes: `sync_all_memories_from_js` → todos os
shadows + `sync_shadow_to_jit` da instância; depois:
`sync_jit_to_shadow` + `sync_all_memories_to_js` → todos de
novo), cada sync copiando o heap de 1 MiB (`to_vec`) e varrendo
com diff — ~4 cópias + 4 varreduras de 1 MiB por `add(i,1)`,
mesmo sem `memory.buffer` exposto. O wasmi só sincroniza
memória exposta, por isso o dispatch dele não pagava isso.

Correção (integração final): dirty check por direção e por
tipo (memória/global separados) em `JitInstanceState` — sync só
quando o lado dono escreveu desde a última sync, só na
instância chamada, sem cópia intermediária; buffer exposto
continua sincronizando a cada fronteira (views JS vivas), o
resto é preguiçoso (getter de buffer/global, módulo wasmi
importando o shadow, `memory.grow`). Bônus no mesmo caminho:
`sigsetjmp(savesigs=0)` com restore manual da máscara só no
trap (o `savesigs=1` fazia syscall por chamada exportada) e
fim do clone da assinatura por chamada no `JitInstance::call`.
Resultado medido acima: dispatch export 466 µs → 3,99 µs/
chamada e import 264 µs → 1,47 µs/chamada, com teste de
regressão de intercalação (`jit_shadow_sync_preguicoso_e_
import_funcref`) cobrindo getter/escrita JS/global.set/grow
sem ler valor velho nem reverter escrita do outro lado.

## Tradutor próprio sobre cranelift 0.139.1 (2026-12-26, item 3 fase A)

Mesma sessão, mesmo binário `--release`, 1 warmup + 7 repetições,
cache JIT em disco virgem no início da rodada Cranelift.
**Contenção declarada:** VM sob carga alta nesta rodada (o wasmi
rodou bem acima dos números de 04:47 UTC — ex.: scan 193,9 ms vs
123,98 ms; loop 64,1 ms vs 40,4 ms), então a comparação válida é
a razão na mesma sessão, não o absoluto contra a rodada anterior.
Checksums idênticos nos dois backends em todas as cargas.

| carga | wasmi mediana (ms) | JIT 0.139.1 mediana (ms) | razão (wasmi÷JIT) | checksum (ambos) |
|---|---:|---:|---:|---:|
| fib_recursivo | 24,004 | 3,268 | 7,3× | 317811 |
| loop_aritmetico | 64,086 | 11,078 | 5,8× | -430497905 |
| dispatch_export_js_wasm | 277,025 (5540,5 ns/chamada) | 280,232 (5604,6 ns/chamada) | 0,99× | 1250025000 |
| dispatch_import_wasm_js | 39,146 (1957,3 ns/chamada) | 28,755 (1437,7 ns/chamada) | 1,4× | -1475796484 |
| scan_jsonish | 193,898 | 26,847 | 7,2× | 1556449637 |
| heap_load_store | 15,081 | 4,271 | 3,5× | 220173418 |
| big_run_call_indirect | 4,778 | 3,346 | 1,4× | 1966126172 |
| big_compile_instantiate | 209,391 | 249,387 (cache em disco quente) | 0,84× | -1743025585 |

Compile **frio de verdade** (cache virgem a cada repetição,
`BENCH_WARMUP=0 BENCH_REPS=1 BENCH_ONLY=big_compile`, 3 rodadas
por backend, mesma sessão): JIT mediana **630,6 ms**
(627,1–745,4) vs wasmi **202,0 ms** (193,8–210,2) — ~3,1× o
interpretador na primeira vez, mesma ordem da rodada 0.112.3
(510,1 vs 172,1 ms sob menos contenção); o cache em disco
amortiza nas seguintes. Leitura: compute/memória segue
multiplicando o wasmi, dispatch de export em paridade (dominado
pelo loop Boa), sem regressão de ordem de grandeza em nenhuma
carga contra o backend 0.112.3.

## Fase B: custo de throw/catch (2026-12-26)

Harness: teste ignorado `bench_eh_throw_catch` em
`crates/miniapp/src/wasm.rs`
(`cargo test --release -p telegram-miniapp --lib --
bench_eh_throw_catch --ignored --nocapture`). Loop de 1M
iterações dentro do WASM, sem fronteira JS por iteração:
retorno normal (`acc += inner(i)`) vs `try_table`/`throw`/
`catch` com payload i32 por iteração. Mesma sessão, `--release`,
VM sob contenção declarada; checksum idêntico (1783293664).

| carga | tempo 1M | ns/iteração |
|---|---:|---:|
| retorno normal em loop | 3,83 ms | ~3,8 ns |
| throw/catch em loop | 156,88 ms | ~157 ns |

Leitura honesta: throw/catch custa ~41× um retorno normal
trivial em loop apertado — é libcall + alocação/liberação da
caixa RC + dispatch por throw, sem unwinding nativo
(propagação explícita, ver `docs/CRANELIFT-AUDIT.md` §5).
Em termos absolutos são ~157 ns por exceção capturada, ordens
abaixo de exceção atravessando a fronteira JS; código
Emscripten/Unity que lança em caminho frio não paga nada
relevante, e o caminho sem exceção paga só a checagem de
pendente após call (load+cmp+brif). Bench padrão sem EH na mesma rodada: `fib_recursivo` JIT
mediana 2,950 ms (min 2,929/max 2,981, 3 reps, checksum
317811) vs 3,268 ms da Fase A — sem regressão da checagem de
pendente após call nesta carga de ~1,03M chamadas.

## Threads: contador atômico e wait/notify (2026-12-26)

Harness: teste ignorado `bench_threads` em
`crates/miniapp/src/shared_memory.rs`
(`cargo test --release -p telegram-miniapp --lib --
bench_threads --ignored --nocapture`). Contador `AtomicU32`
SeqCst sobre a memória shared, 1M de `fetch_add` no total;
ping-pong wait/notify 10 mil rounds entre 2 threads pelo futex
do Boa (condvar por endereço). Mesma sessão, `--release`, VM
sob contenção declarada; resultados exatos assertados
(1.000.000 nos dois contadores).

| carga | tempo | por operação |
|---|---:|---:|
| contador solo (1 thread) | 10,69 ms | ~10,7 ns/add |
| contador contendido (2 threads, mesmo endereço) | 18,15 ms | ~18,2 ns/add |
| ping-pong wait/notify (10 mil rounds) | 187,42 ms | ~18,7 µs/round |

Leitura honesta: contenção no mesmo endereço custa ~1,7× o
add solo nesta VM de ~1,5 core (as duas threads disputam CPU,
não só a cache line); wait/notify por condvar custa ~19 µs por
round completo (2 wakes + 2 trocas de thread) — ordens acima
de futex do SO, declarado: é o registry userspace do Boa,
escolhido por portabilidade e por ser o mesmo da
`Atomics.wait`/`notify` JS. Sincronização de caminho frio
(lock de pthread, sinalização) não paga nada relevante;
spin-lock apertado entre threads sofreria com a contenção de
CPU da VM, não do mecanismo.
Bench padrão sem threads na mesma rodada: `fib_recursivo` JIT
mediana 3,054 ms (min 2,959/max 3,089, 3 reps, checksum
317811) vs 2,950 ms da Fase B — mesma ordem sob contenção da
VM, sem regressão atribuível ao bound atômico (fib não acessa
memória linear shared; heap regular idêntico).

## WasmGC Fase 1: alocação struct/array e cast (2026-12-26)

Harness: teste ignorado `bench_gc_alloc_cast` em
`crates/miniapp/src/wasm.rs`
(`cargo test --release -p telegram-miniapp --lib --
bench_gc_alloc_cast --ignored --nocapture`). Loop de 1M
iterações dentro do WASM, sem fronteira JS por iteração:
`struct.new` de 2 campos i32 + `struct.get`, `array.new_fixed`
de 4 i32 + `array.get`, e `ref.cast` concreto + `struct.get`
sobre objeto criado fora do loop. Mesma sessão, `--release`,
VM sob contenção declarada; checksums assertados
(1783293664/1783293664/7000000).

| carga | tempo 1M | ns/iteração |
|---|---:|---:|
| struct.new + get | 122,26 ms | ~122 ns |
| array.new_fixed(4) + get | 91,55 ms | ~92 ns |
| ref.cast + get | 2,81 ms | ~2,8 ns |

Leitura honesta: alocação é libcall p/ a arena (bump + header +
zeroing) — mesma ordem do throw/catch da Fase B (~157 ns), sem
coletor nem barreira de escrita nesta fase; cast concreto é
comparação de id canônico inline no caminho rápido, custo de
loop trivial. O preço declarado da arena é memória: 1M structs
retêm ~32 MiB até a instância morrer (cap 128 MiB/instância,
trap OOM limpo ao estourar — ver `docs/CRANELIFT-AUDIT.md` §7).
Bench padrão sem GC na mesma rodada: `fib_recursivo` JIT
mediana 3,023 ms (min 2,958/max 3,114, 3 reps, checksum
317811) vs 3,054 ms da rodada threads — sem regressão
atribuível ao GC (fib não aloca; declaração de stack maps só
atinge valores GC e o resync de tabela importada só é emitido
em módulo com tabela importada).

## Pthread Emscripten Fase 2: create/join e mutex contendido (2026-12-26)

Harness: teste ignorado `bench_pthread_create_join_mutex_fib` em
`crates/miniapp/src/wasm.rs`
(`cargo test --release -p telegram-miniapp --lib --
bench_pthread --ignored --nocapture`), fixture clang+mini-libc
declarada (`tests/fixtures/pthread_fixture.c`). Mesma sessão,
`--release`, VM sob contenção declarada; resultados exatos
assertados (counter 100.000, fib checksum 317811).

| carga | tempo | por operação |
|---|---:|---:|
| create+join sequencial (30 rounds, 1 thread/round) | 33 ms | ~1,1 ms/create+join |
| mutex contendido (4 threads × 25 mil incrementos) | 26–32 ms | ~0,3 µs/incremento |
| fib(28) JIT (3 reps, módulo mínimo) | 10,22 ms | ~3,4 ms/chamada |

Leitura honesta: create+join paga spawn de thread OS + clone de
instância JIT (cópia de tabelas/segmentos passivos) + a
granularidade de poll de 1 ms do `pthread_join` C da fixture na
main (busy-wait processando mailbox, como o Emscripten) — sem
pool pré-criado (`PTHREAD_POOL_SIZE` não tem efeito no modo
host; pool reutilizável é otimização futura declarada, não
requisito de correção). Mutex contendido sobre futex fica na
mesma ordem do contador atômico contendido da rodada threads.
fib JIT ~3,4 ms vs mediana 3,02–3,05 ms das rodadas GC/threads
— mesma ordem sob contenção da VM, sem regressão atribuível ao
pthread (fib não cria thread; `process_queued` é no-op sem
import pthread suprido pelo host).

## Coletor GC Fase 3: alocação coletando e pausa (2026-12-26)

Harness: testes ignorados `bench_gc_alloc_cast` (JS) e
`bench_gc_coleta_pausa` (JIT, pausa via `GcStats`) em
`crates/miniapp/src/wasm.rs`/`wasm_jit.rs`, `--release`, mesma
sessão, VM sob contenção declarada; checksums exatos assertados
(1783293664/1783293664/7000000, lista 49995000).

| carga | tempo | leitura |
|---|---:|---|
| struct.new+get 1M, cap padrão | 122,7 ms | ~123 ns/it, igual à Fase 1 (122,3 ms) |
| struct.new+get 1M, cap 1 MiB coletando | 126,6 ms | +3% vs cap padrão |
| array.new_fixed(4)+get 1M | 86,5 ms | Fase 1: 91,6 ms |
| ref.cast+get 1M | 2,82 ms | Fase 1: 2,81 ms |
| churn 1M descartáveis, cap 1 MiB (JIT direto) | 103,3 ms | 122 coletas, 999.424 coletados |
| pausa total / máxima (churn acima) | 3,93 ms / 79,7 µs | ~3,8% do tempo em coleta |
| lista viva 10 mil nós, cap 1 MiB | 1,86 ms | 1 coleta marcando 5.462 vivos, pausa 414 µs |

Leitura honesta: coletar custa ~3–4% no churn descartável e a
pausa máxima medida fica sub-ms nos dois regimes (lixo puro e
grafo vivo de milhares de nós); alocação sem pressão não
regride vs Fase 1. Margem adaptativa coleta a cada ~256 KiB
alocados com vivo pequeno (122 coletas/32 MiB alocados) —
pausa curta e frequente em vez de rara e longa, escolha
declarada. fib_recursivo JIT mediana 2,908 ms (min 2,874/max 2,999,
checksum 317811) vs 3,02–3,05 ms das rodadas anteriores —
sem regressão.

## Fase final: antes/depois das otimizações (2026-12-27)

Mesma sessão, mesmo binário release, reps=7, mediana, checksums
idênticos. Antes → depois:

| carga | antes | depois |
|---|---:|---:|
| dispatch_export_js_wasm | 255,364 ms | 249,376 ms |
| dispatch_import_wasm_js | 70,239 ms | 68,623 ms |
| big_compile_instantiate (cache quente) | 156,922 ms | 153,717 ms |
| big_compile_instantiate (frio, 5 caches virgens) | — | mediana 393,705 ms (316–428 ms) |

Otimizações: slots de arg/result inline na pilha p/ ≤8 (sem dois
`vec!` por chamada), `func_sig` consultado uma vez,
`sync_imported_tables` sem `Vec` por chamada, entry stub genérico
deduplicado por assinatura (2.000 funções não compilam 2.000
stubs; ABI 9) e codegen paralelo em chunks contíguos (teto 4
threads, só ≥128 funções). `Box<Landing>` não foi trocado por
stack: risco de cache de local pós-setjmp não vale ~50 ns.
Ganhos de dispatch são pequenos porque o loop Boa domina; o frio
melhora por dedup+paralelo (comparação fria da mesma sessão não
foi medida antes da troca de binário — número frio acima é só o
depois, sem razão inventada).

# Auditoria Cranelift — pureza Rust e suporte a propostas WASM

Frente 3 (fuzz/robustez + auditoria), 2026-12-26. Contexto: motor
atual é wasmi 2.0.6 (interpretador); outra frente implementa backend
Cranelift (`wasm_jit.rs`) em paralelo. Esta auditoria responde: (1) as
crates `cranelift-*` são Rust puro de verdade (sem `cc`/C)? (2) o que
`cranelift-frontend`/`cranelift-wasm` suportam das propostas que
importam aqui (threads/atomics, exception-handling, GC, SIMD,
memory64, multi-value, bulk memory)?

**Método e marcação.** `[fato]` = verificado diretamente no código
baixado no cargo registry local (`~/.cargo/registry/src/...`, versões
abaixo) ou em fonte citada com URL. `[inferência]` = conclusão minha
a partir dos fatos, não verificada por execução. Não compilei nem
linkei as crates nesta auditoria; "sem C" significa ausência de
arquivos `.c/.cc/.cpp/.S`, de dependência `cc` e de invocação de
compilador C nos `build.rs` inspecionados — não é prova sobre
features opcionais não inspecionadas nem sobre código gerado em
runtime (JIT gera código de máquina, que é o ponto).

Versões inspecionadas `[fato]`: `cranelift-{codegen,frontend,module,
jit,native,entity,control,bforest,bitset,codegen-shared,codegen-meta,
isle,assembler-x64,assembler-x64-meta,srcgen}-0.139.1`,
`cranelift-wasm-0.112.3`, `wasmtime-internal-{cranelift,environ,
core,unwinder,jit-icache-coherence}-52.0.1`, `wasmtime-52.0.1`
(comparação), `wasmparser-0.264.0`, `memmap2-0.9.12`, `region-3.0.2`,
`regalloc2-0.15.4`, `target-lexicon-0.13.6`, `object-0.40.0`,
`gimli-0.34.1`, `pulley-interpreter-52.0.1`.

## 1. Pureza: árvore de dependências e build scripts

### 1.1 Crates principais

| Crate | Licença `[fato]` | `build.rs` | O que o build faz `[fato]` | Deps diretas relevantes `[fato]` |
|---|---|---|---|---|
| cranelift-codegen 0.139.1 | Apache-2.0 WITH LLVM-exception | sim | Gera Rust a partir das definições ISLE/meta (`cranelift-codegen-meta` + `cranelift-isle`, ambos Rust); chama `git rev-parse` p/ string de versão. Nenhum compilador C. | anyhow, bumpalo, cranelift-{assembler-x64,bforest,bitset,codegen-shared,control,entity}, gimli (feature `unwind`, default), hashbrown, libm, log, postcard, regalloc2, rustc-hash, serde, sha2, smallvec, target-lexicon, wasmtime-internal-core (renomeada `wasmtime-core`); build-deps: cranelift-{codegen-meta,isle} |
| cranelift-frontend 0.139.1 | Apache-2.0 WITH LLVM-exception | não | — | cranelift-codegen, hashbrown, log, smallvec |
| cranelift-module 0.139.1 | Apache-2.0 WITH LLVM-exception | não | — | anyhow, cranelift-{codegen,control}, hashbrown, serde |
| cranelift-jit 0.139.1 | Apache-2.0 WITH LLVM-exception | não | — | anyhow, cranelift-{codegen,control,entity,module,native}, **libc**, log, **memmap2**, **region**, target-lexicon, wasmtime-internal-jit-icache-coherence; opcionais: wasmtime-internal-unwinder (feature `wasmtime-unwinder`), windows-sys (só `cfg(windows)`) |
| cranelift-native 0.139.1 | Apache-2.0 WITH LLVM-exception | não | — | cranelift-codegen, target-lexicon; mach2 (só aarch64+macos), libc (só riscv64) |
| cranelift-wasm 0.112.3 | Apache-2.0 WITH LLVM-exception | não | — | cranelift-{codegen,entity,frontend} **0.112.3**, hashbrown, itertools, log, serde, smallvec, wasmparser 0.217 (feature `validate`), wasmtime-types 25 |

`[fato]` Nenhuma crate `cranelift-*-0.139.1`, nem
`cranelift-wasm-0.112.3`, nem `wasmtime-internal-{cranelift,environ,
core,unwinder,jit-icache-coherence}-52.0.1` contém arquivo
`.c/.cc/.cpp/.S/.s` (fora de testes) ou depende de `cc`. Os
`build.rs` existentes nesse conjunto são geradores Rust
(codegen/ISLE/assembler-x64-meta), emissores de `cargo:rustc-cfg`
(unwinder, internal-cranelift, internal-core — este com 4 linhas) ou
detecção de host via `rustc --version` (target-lexicon). `object`,
`gimli`, `memmap2`, `region`, `regalloc2`, `wasmparser`,
`pulley-interpreter` idem: sem `cc`, sem C `[fato]`.

`[fato]` O C do Wasmtime mora na crate `wasmtime` em si:
`wasmtime-52.0.1/src/runtime/vm/helpers.c` + `[build-dependencies.cc]`
(feature `runtime`). Ou seja, confirma o registrado em `wasm.rs`:
usar `wasmtime` como runtime quebra a pureza; usar só
codegen/frontend/module/jit (ou internal-cranelift+environ) não.

### 1.2 Armadilhas de feature (onde o C/FFI entraria)

- `[fato]` `cranelift-codegen` feature **`disas`** liga `capstone`
  0.14 (bindings da biblioteca C Capstone). É opcional e fora do
  default (`default = [std, unwind, host-arch, timing]`), mas um
  `default-features` descuidado de outra crate ou um `--all-features`
  em CI traria C. **Não ligar `disas`.**
- `[fato]` Features `pulley`/`pulley-fallback`/`all-arch` trazem
  `pulley-interpreter` (Rust puro, sem C), mas incham o binário com
  um interpretador que não usamos. Preferir só a ISA do host
  (`host-arch`, default) ou a ISA explícita (`x86`/`arm64`).
- `[fato]` `cranelift-jit` é a única do conjunto com FFI de SO de
  verdade: `libc` + `memmap2` + `region` (mmap/mprotect
  PROT_EXEC, flush de icache via wasmtime-internal-jit-icache-
  coherence). São bindings Rust sobre syscalls — mesma classe do
  `cpal`/`glow` já aceitos no projeto —, não código C compilado.
  `[inferência]` Se o backend próprio fizer seu próprio mmap de
  código, dá p/ dispensar `cranelift-jit`/`region` e ficar só com
  `memmap2` (MIT OR Apache-2.0) ou syscall direta via `libc`.
- `[fato]` `cranelift-codegen` default liga `unwind` → `gimli`
  (MIT OR Apache-2.0, Rust puro). Inofensivo p/ pureza; desligável
  se não formos emitir unwind info.
- `[fato]` Licenças do conjunto: tudo `Apache-2.0 WITH
  LLVM-exception`, exceto periféricos MIT/Apache-2.0 (`memmap2`,
  `gimli`, `object`, `wasmparser` que é tripla
  Apache+LLVM-exception/Apache/MIT) e `region` (MIT). Compatível com
  o workspace; a exceção LLVM é a mesma do ecossistema Wasmtime/
  rustc. `[inferência]` Sem conflito p/ distribuição do cliente.

### 1.3 O problema estrutural: `cranelift-wasm` parou

`[fato]` `cranelift-wasm` 0.112.3 (2024-11-05) é a última versão no
crates.io; exige `cranelift-codegen/frontend = 0.112.3` e
`wasmparser 0.217` — incompatível com codegen 0.139.1. A tradução
WASM→CLIF foi absorvida pelo Wasmtime: hoje vive em
`wasmtime-internal-cranelift-52.0.1/src/translate/` +
`func_environ.rs`, acoplada ao `wasmtime-environ` (VMContext,
libcalls, traps, GC heap). Mantenedor confirma a remoção/EOL do
`cranelift-wasm` público:
https://bytecodealliance.github.io/zulip-archive/stream/217117-cranelift/topic/Cranelift.20for.20zkVMs.html
e o teto de versão: https://crates.io/api/v1/crates/cranelift-wasm/versions

`[inferência]` Consequência p/ a frente do backend: não existe
"ligar cranelift-wasm novo". As opções reais são (a) escrever o
tradutor WASM→CLIF próprio sobre `cranelift-frontend` 0.139
(validando com `wasmparser` 0.264, que já é dep transitiva do wasmi
— conferir versão no lock), (b) vendorizar/forkar o
`cranelift-wasm` 0.112.3 e portar p/ codegen 0.139 (API de CLIF
mudou muito em 27 versões menores), ou (c) usar
`wasmtime-internal-cranelift`+`environ` 52 e reimplementar o runtime
que eles esperam (o caminho que `wasm.rs` já mapeou). (a) é o único
sem dívida de fork nem ABI alheia, mas é o maior trabalho inicial;
o tradutor antigo (0.112.3) serve de referência de leitura, não de
dependência.

## 2. Suporte a propostas WASM

Duas camadas distintas: o **tradutor** (WASM→CLIF:
`cranelift-wasm` 0.112.3 público vs `wasmtime-internal-cranelift`
52 interno) e o **codegen/frontend** (CLIF→nativo, que não conhece
propostas WASM — conhece tipos/instruções CLIF: i32/i64/f32/f64,
vetores `I8x16..F64x2`, atomics CLIF, `return_call`, etc.).
`[fato]` `cranelift-frontend` é só o builder SSA de CLIF
(`FunctionBuilder`); suporte a proposta WASM é sempre propriedade do
tradutor + runtime, nunca do frontend isolado.

| Proposta | cranelift-wasm 0.112.3 `[fato, código]` | wasmtime-internal-cranelift 52 | Observação |
|---|---|---|---|
| threads/atomics | **Sim, tradução**: ~149 ocorrências de operadores atômicos em `code_translator.rs`; `FuncEnvironment::translate_atomic_wait/notify` no trait | Sim (feature `threads` no environ/runtime) | Traduzir ≠ runtime: memória shared, wait/notify reais e sincronização entre instâncias são do runtime nosso. Sem isso, vale a tradução single-thread atual do wasmi. |
| exception-handling | **Não**: `Try/Catch/Throw/Rethrow/Delegate/CatchAll` → `wasm_unsupported!("proposed exception handling operator")`; `TryTable/ThrowRef` → `"exception operators are not yet implemented"` (`code_translator.rs:594,2508`) | Sim: `Operator::TryTable` traduzido em `translate/code_translator.rs:667` `[fato]` | Mesmo no interno, EH exige runtime de unwind/exceções do Wasmtime. P/ nós: continua CompileError, igual ao wasmi. |
| GC / function-references | **Não**: `Struct*/Array*/RefCast*/BrOnCast*` → `wasm_unsupported!("GC operators are not yet implemented")` (`code_translator.rs:2508-2545`); só `i31ref` parcial (`translate_i31_*`) | Sim (módulo `func_environ/gc.rs`, heaps GC no environ) `[fato]` | GC exige coletor + barreiras + stack maps do runtime. Fora de alcance sem reimplementar esse runtime. `call_ref` isolado aparece no tradutor antigo (2 ocorrências), mas sem GC/function-references completos `[fato]`. |
| SIMD (fixed-width + relaxed) | **Sim**: ~148 ocorrências `V128/I32x4/...`, incl. relaxed (`F64x2RelaxedMadd` etc.) | Sim | Codegen tem tipos vetoriais CLIF e lowering x86_64/aarch64 `[fato: tipos em codegen]`; `[inferência]` qualidade do lowering varia por ISA, mas compila. |
| memory64 | **Parcial/não declarado**: zero ocorrências de `memory64` em `code_translator.rs`; endereçamento segue `pointer_type()` do `TargetEnvironment` | Sim (`memory64()` em `wasmtime-environ/src/fact.rs`) `[fato]` | `[inferência]` No tradutor antigo, memória i64 provavelmente não valida/traduz; no tradutor próprio é decisão nossa (índice i64 + bounds check 64-bit). wasmi atual já suporta — regressão a evitar. |
| multi-value | **Sim** (retornos múltiplos no tradutor; `return_call` com vários valores) `[fato]` | Sim | CLIF suporta múltiplos retornos nativamente. |
| bulk memory | **Sim**: `translate_memory_{copy,fill,init}` + `table_{copy,fill,init,grow,size,get,set}` no trait `FuncEnvironment` `[fato]` | Sim | A operação em si (memcpy/memset com trap de bounds) é libcall/runtime nosso. |
| tail calls | **Sim**: `translate_return_call{,_indirect,_ref}` `[fato]` | Sim | CLIF tem `return_call`; stack overflow por recursão via tail-call não cresce pilha — quem contém loop infinito de tail-call é fuel/deadline, não trap de pilha (teste adversarial cobre). |
| reference-types | **Sim** (funcref/externref, tabelas tipadas) `[fato]` | Sim | Identidade de funcref/externref atravessando JS continua sendo da nossa ponte. |
| multi-memory, extended-const, custom-page-sizes, wide-arithmetic | Não verificado no tradutor antigo | Provável (environ moderno) `[inferência]` | wasmi 2.0 suporta todas; se o backend Cranelift virar o caminho principal, cada uma vira item de paridade ou fallback wasmi declarado. |

`[fato]` Validação: quem valida proposta ligada/desligada é o
`wasmparser` (`WasmFeatures`), não o Cranelift. No tradutor antigo o
`FuncEnvironment::wasm_features()` default é `WasmFeatures::default()`
do wasmparser 0.217; no nosso tradutor, ligamos as features que
realmente traduzimos e o resto falha em CompileError limpo — mesmo
contrato de hoje.

## 3. Conclusões p/ o backend

1. `[fato]` Pureza não é o bloqueio: codegen/frontend/module/native
   0.139.1 são Rust puro (build.rs gerador Rust, sem `cc`/C), desde
   que **não** se ligue `disas` (capstone/C) e se evite
   `pulley/all-arch` por tamanho. `cranelift-jit` adiciona só
   bindings de SO (`libc`/`memmap2`/`region`), classe já aceita no
   projeto.
2. `[fato]` O bloqueio é o tradutor: `cranelift-wasm` público morreu
   em 0.112.3 incompatível; o tradutor vivo é interno do Wasmtime e
   pressupõe o runtime dele (VMContext/libcalls/traps/GC/EH). Backend
   próprio = tradutor WASM→CLIF próprio sobre frontend 0.139 +
   runtime próprio (memória/tabelas/globais, trampolins de import JS,
   traps, fuel/deadline, stack guard), com wasmi de fallback.
3. `[inferência]` Paridade realista na primeira entrega: MVP +
   sign-extension, saturating-float-to-int, multi-value, bulk
   memory, reference-types, SIMD/relaxed-SIMD, tail calls,
   memory64 (decisão do tradutor), threads só na tradução
   single-thread atual. EH e GC continuam fora (CompileError
   declarado), igual ao wasmi — Cranelift não destrava Unity
   "WebAssembly 2023" com exceções nativas sem o runtime do
   Wasmtime.
4. `[inferência]` Riscos a vigiar na integração: (a) trap de
   stack-overflow precisa de guard page/check explícito no código
   gerado — recursão profunda não pode virar segfault (teste
   adversarial `recursao_profunda_*` é a rede); (b) loop infinito
   nativo não tem fuel do wasmi — precisa de check de deadline
   injetado (ex.: contador em back-edge) ou o deadline atual some;
   (c) imports JS reentrantes sem resumable exigem trampolim que
   preserve estado — o ponto mais delicado da ponte; (d) memória
   executável e W^X no Android (`execmem` já registrado em
   `wasm.rs`); (e) tempo de compilação Cranelift por módulo grande
   (Unity) na thread da página vs cache por hash já existente.

## 4. Mitigações CVE aplicadas (2026-12-26)

A investigação EH/GC/threads (2026-12-26) achou dois CVEs críticos
de sandbox escape na linha congelada 0.112.3, sem patch por ser
EOL: **CVE-2026-115889** (overflow de índice SSA, qualquer arch) e
**CVE-2026-115893** (aarch64 — arch do Android —, `br_table` com
>~256 mil targets). Por ordem do Rian, as mitigações interinas
foram implementadas em `crates/miniapp/src/wasm_jit.rs`. **Mitigação
não é correção**: a correção é o tradutor WASM→CLIF próprio sobre
cranelift 0.13x (linha suportada); até lá, RUSTSEC-2026-0379/0380
ficam registrados como aceitos temporariamente em `deny.toml` na
raiz, com justificativa e condição de remoção explícitas.

### O que foi aplicado

Pré-varredura (`check_cve_caps`) sobre os bytes crus com
`wasmparser`, **antes** de tradução, codegen ou cache (o JIT
compila antes da validação do wasmi, então a varredura não assume
módulo válido; erro de parse = fallback). Acima de qualquer cap, o
módulo inteiro cai p/ o wasmi com comportamento JS idêntico — nunca
compilação parcial, nunca erro novo p/ o mini app:

| Cap | Número | Vetor |
|---|---|---|
| Casos por `br_table` (sem default) | ≤ 65.536 | CVE-2026-115893 (gatilho >~256 mil; margem ~4x) |
| Orçamento por função | ≤ 100.000 unidades | CVE-2026-115889 (2^24 = 16.777.216; ver abaixo) |
| Profundidade de blocos | ≤ 16.384 | pilha de controle do tradutor/codegen |
| Params+results por tipo | ≤ 1.024 | assinatura vira valores SSA + slots de stub |
| Operadores por expressão constante | ≤ 4.096 | init de global (extended-const) |
| Entidades por categoria | ≤ 1.000.000 | tipos/funções/imports/tabelas/memórias/globais/exports/tags/segmentos elem+data (exports/segmentos/itens de elementos passaram a ser contados também nos `declare_*`) |

Orçamento por função, em unidades: 1 por operador, target de
`br_table`, local/param e valor de aridade copiado em
call/call_indirect/bloco/branch/return (aridade do label em
`br_table` conta o máximo entre targets, pois o valor é
compartilhado no lowering). 100 mil unidades, mesmo com expansão
pessimista de ~16 valores SSA por unidade (bounds check + trap +
acesso), ficam ~1,6M valores — 10x abaixo de 2^24. O número também
fica abaixo do limite de corpo de função do validador (128 KiB),
então função acima do cap ainda **executa correto no wasmi** em vez
de virar CompileError.

Segunda trava pós-tradução, pré-codegen: CLIF por função com
>2.000.000 valores, >2.000.000 instruções ou >262.144 blocos cai
p/ o wasmi (pega expansão inesperada do lowering; com o orçamento
prévio, não deve disparar em módulo legítimo).

Cache: `ABI_VERSION` 1→2 invalida imagens compiladas antes das
mitigações; a pré-varredura roda antes de aceitar cache, e módulo
acima do cap nunca grava imagem.

### Prova

- Unitários em `wasm_jit.rs` (`cap_cve_*`, 4 testes): fronteira
  exata do `br_table` (65.536 entra no JIT e executa; 65.537 cai),
  fronteira exata do orçamento (100.000 entra e executa; 100.001
  cai), locals/aridade/profundidade acima do cap caem, módulo
  típico continua no JIT e cache não fura o cap.
- Adversariais em `tests/wasm_adversarial.rs` (`cap_cve_*`, 2
  testes): `br_table` com 65.537 casos e função com orçamento
  100.001 executam com resultado correto via fallback wasmi, sem
  erro novo p/ o JS, contexto vivo depois.

### O que continua descoberto

- Os CVEs seguem presentes no código do Cranelift 0.112.3; os caps
  só mantêm os gatilhos conhecidos fora de alcance. Um vetor novo
  da mesma classe dentro dos caps não está excluído — só a saída
  da linha EOL fecha isso.
- Módulo legítimo com uma função acima do orçamento (ex.: função
  gigante gerada) perde o JIT do módulo inteiro e roda no wasmi:
  correto, mais lento. É o preço declarado da mitigação.
- aarch64/Android: caps valem igual (a pré-varredura é
  arch-independente), mas o backend segue sem prova em hardware.

### Resolução (2026-12-26, item 3 fase A)

A correção de verdade foi feita: tradutor WASM→CLIF **próprio**
em `crates/miniapp/src/wasm_translate/` (portado/adaptado do
`cranelift-wasm` 0.112.3, Apache-2.0 WITH LLVM-exception com
licença mantida no módulo; tipos próprios substituindo o
`wasmtime-types` 25, que fixava `cranelift-entity = 0.112.3`)
sobre `cranelift-frontend`/`codegen`/`entity` **0.139.1** (mais
nova no crates.io na data; linha suportada). `cargo tree
--workspace` não tem mais nenhum cranelift 0.112.3, então
RUSTSEC-2026-0379/0380 foram **removidos** do `deny.toml` (fica a
nota de resolução). Pureza conferida na árvore: sem
`cc`/`ring`/`aws-lc`/`openssl`/`capstone` novos no miniapp (o
`cc` do workspace segue sendo só o build-dep pré-existente do
`wayland-backend`); `wasmtime-internal-core` 52.0.1 entra
transitiva do codegen, Rust puro, sem o runtime do wasmtime.

Mudanças de API que o porte exigiu (0.112.3 → 0.139.1):
`TrapCode` virou struct com 5 códigos reservados — os demais
traps WASM são códigos user próprios (`wasm_translate::trap`);
`MemFlags` virou entidade internada (`MemFlagsData` no builder);
regiões de alias viraram entidades do DFG (heap/tabela/vmctx
disjuntos, mesma semântica); `symbol_value` de GlobalValue
VMContext/Load **não baixa mais** no ISLE — base/bound de heap e
tabela e globais são relidos do parâmetro vmctx a cada acesso
(`load_vmctx`), preservando o comportamento através de
grow/import; PCC removido do codegen (nunca esteve ligado aqui);
`declare_var(ty) -> Variable`, `finalize(target_config)`,
`ExtFuncData.patchable`, args de bloco como `BlockArg`,
`*_imm_s` no lugar dos `*_imm` deprecados. Cache: `ABI_VERSION`
2→3 invalida imagens do backend antigo.

Os caps da tabela acima **ficaram**, agora como defesa em
profundidade/teto de recurso (justificativa por cap nas
constantes `MAX_*` de `wasm_jit.rs`): `br_table` ≤ 65.536
(lowering aarch64 sem prova em hardware aqui; switch real não
chega perto; estourar só custa o fallback), orçamento de função
de 100 mil unidades e demais tetos como limite de DoS de
compilação de módulo hostil na thread da página. Paridade
provada por suíte completa + bateria adversarial + teste
diferencial JIT-novo vs wasmi (`tests/wasm_differential.rs`,
dois processos, mesmo workload: fib/loop/memória+grow/float/
traps/multi-value/bulk/call_indirect/global/SIMD idênticos).
Bench da rodada no `docs/CRANELIFT-BENCH.md`.

## 5. Fase B: EH legado+final e call_ref (2026-12-26)

Ordem do Rian (18:31): EH legado+final e `call_ref`/
function-references no motor WASM. Antes, módulo EH era
`CompileError` nos dois backends (wasmi 2.0.6 também não tem EH);
agora executa no JIT. Módulo sem EH: comportamento idêntico
(diferencial JIT↔wasmi verde).

### Mecanismo: propagação explícita (desvio declarado)

A ordem pedia lowering via `try_call` + tabelas de exceção do
codegen e unwinder próprio por frame pointer. **Não foi esse o
mecanismo implementado.** O implementado é propagação explícita:

- `exnref` é caixa RC manual sem GC heap (header + payload
  tipado em slots de 16 B, identidade da tag, cap de 262.144
  caixas vivas; acima, `throw` trapa StackOverflow/OOM).
- Estado pendente por thread (endereço no header do vmctx);
  `throw`/`throw_ref`/rethrow alocam/marcam a caixa e saltam p/
  o dispatch do handler mais interno ou retornam resultados
  default com a pendente setada; após todo `call`/
  `call_indirect`/`call_ref` há checagem de pendente
  (load+cmp+brif) que desvia p/ o dispatch ou propaga.
- `try_table` (catch/catch_ref/catch_all/catch_all_ref) e legado
  (`try`/`catch`/`catch_all`/`delegate`/`rethrow`) usam o mesmo
  dispatch; mistura legado+final no mesmo módulo é rejeitada na
  pré-varredura (a spec proíbe; o wasmparser não impõe) e vira
  `CompileError`. `return_call*` dentro de handler ativo vira
  call normal + checagem (tail call pularia o handler).
- Tag: seção/import/export com identidade por instância
  (definida = identidade fresca por instanciação; importada =
  identidade do exportador/JS; casa por identidade, não por
  estrutura). `WebAssembly.Tag`/`Exception` JS ligadas ao
  registro nativo; exceção não capturada vira `Exception` com
  `is`/`getArg`; exceção JS só casa `catch_all`/`catch_all_ref`
  e relança com identidade; `exnref` forjado via JS é rejeitado
  (só `Exception` genuína entra).
- Trap e deadline/fuel nunca setam pendente: incapturáveis por
  construção (teste dentro de `try_table catch_all`).
- `call_ref`/`return_call_ref`: funcref tipado codificado como
  `func_index+1` da própria instância, resolução por libcall
  com checagem de assinatura (null → trap, assinatura errada →
  trap), tabela de tipo concreto achatada p/ funcref.

Por que não `try_call`/unwinder: o contador de profundidade no
vmctx é incrementado no prólogo e decrementado antes do retorno
— unwinding nativo pulando epílogos corrompe a contabilidade,
inclusive entre instâncias; imports JS rodam por frames Rust do
host, onde unwinding nativo é inseguro/não confiável; e o
unwinder aarch64 não tem prova em hardware nesta VM. A
propagação explícita retorna pelos epílogos normais, preserva
profundidade/fuel/trap, é portável x86_64/aarch64 e mantém
trap incapturável por construção. Custo: checagem de pendente
após cada call + alocação de caixa por throw (medido no bench
EH em `docs/CRANELIFT-BENCH.md`). Cache em disco: sem tabelas
de exceção nativas p/ serializar, o equivalente é
`ABI_VERSION` 3→4 (imagem antiga nunca reutilizada) + teste de
cache quente EH executando igual ao compilado na hora.

### Limites declarados da Fase B

- Módulo EH acima dos caps do JIT cai p/ o wasmi e volta a ser
  `CompileError`, como antes; `TG_WASM_JIT=0` idem. Nunca
  compilação parcial.
- GC de verdade (struct/array/i31/`ref.cast`/`br_on_cast`,
  hierarquia any/eq) segue `CompileError`; tabela
  `exnref`/`externref`, global de referência exportado e
  funcref de outra instância entrando no JIT seguem fora.
- Vazamento limitado de caixas em caminhos declarados (`br`
  p/ fora de catch legado, throw p/ fora de catch, `exnref`
  descartado sem `throw_ref`), teto pelo cap de caixas vivas.
- Fixture Emscripten/Unity real não foi baixada: os testes usam
  módulos hand-encoded equivalentes (inclusive estilo
  Emscripten com tag `__cpp_exception` importada + `invoke`
  lançando `WebAssembly.Exception`), declarados nos testes.
- aarch64/Android compila e assina; EH sem prova em hardware.

## 6. Threads-spec: shared memory, wait/notify e SAB no Boa (2026-12-26)

Ordem do Rian (19:46): shared memory, wait/notify e SAB no Boa.
Antes: memória `shared` era traduzida p/ regular single-thread
nos dois backends, `wait` devolvia not-equal/timed-out sem
bloquear, `notify` devolvia 0, `Memory({shared:true})` tinha
buffer `ArrayBuffer` comum e nada compartilhava entre Workers.
Agora threads roda em paralelo de verdade no JIT.

### Mecanismo

- **SharedMemory** (`crates/miniapp/src/shared_memory.rs`): mmap
  com reserva `maximum + guard` PROT_NONE e commit por
  `mprotect`; comprimento numa célula `Arc<AtomicUsize>`
  compartilhada com o SAB; grow é CAS monotônico com commit
  **antes** de publicar o novo comprimento (bound novo implica
  páginas commitadas e zeradas). `maximum` obrigatório e
  limitado pelo cap de memória; grow além do maximum/cap falha
  limpo (`-1` no WASM, `RangeError` no JS).
- **Heap JIT shared** (`HeapStyle::DynamicShared`): o slot do
  vmctx guarda ponteiro p/ célula atômica de comprimento; o
  bounds check carrega o ponteiro e faz `atomic_load` SeqCst a
  cada acesso — grow de outra thread fica visível sem
  sincronização de fronteira, e acesso além do comprimento
  atual trapa mesmo dentro da reserva. Memória regular
  idêntica ao caminho anterior. `ABI_VERSION` 4→5.
- **Wait/notify unificados**: registry único é o futex do Boa
  (condvar por endereço absoluto, portável x86_64/aarch64/
  Android sem syscall de futex do SO). `memory.atomic.wait32/
  wait64`/`notify` do JIT e `Atomics.wait`/`notify` JS esperam
  e acordam no mesmo registry — provado nos dois sentidos.
  Valor divergente retorna not-equal sem dormir; timeout ns
  (`<0` infinito) é capado pelo deadline da chamada (estourar
  dormindo é trap de deadline, módulo hostil não deadlocka o
  host); notify acorda no máximo N e devolve os acordados;
  endereço desalinhado/fora dos limites trapa. Wait em memória
  **não-shared** mantém a semântica histórica (nunca bloqueia:
  not-equal/timed-out imediatos, notify 0) — ninguém pode
  notificar um endereço não compartilhado.
- **Main thread não bloqueia**: página com `can_block=false` —
  `Atomics.wait` JS é `TypeError` (Boa) e wait WASM trapa
  `AtomicWaitMainThread`, inclusive com valor divergente (o
  agente não pode suspender; declarado). Worker com
  `can_block=true` bloqueia de verdade. `crossOriginIsolated`
  é `true` na página e no Worker.
- **SAB aliasando**: `memory.buffer` de memória shared é
  `SharedArrayBuffer` sobre o mesmo mmap, sem cópia — escrita
  JS via `Atomics` é vista pelo WASM e vice-versa. Isso exigiu
  patch vendorizado mínimo do Boa 0.20.0
  (`vendor/boa_engine/`, `[patch.crates-io]`, 5 arquivos
  diferem do registry, `PATCH-TELEGRAM.md` documenta diff e
  re-aplicação; licença Unlicense OR MIT preservada): backing
  externo com owner, célula de comprimento compartilhada com o
  host, hook `on_grow` (commit antes do CAS, p/ `sab.grow()` JS
  commitar páginas), API host de wait/notify no mesmo futex e
  `wake_thread_waits` p/ terminate. Sem dep nova, sem C.
- **Workers/clone**: structured clone de SAB e de
  `WebAssembly.Memory` shared compartilha (não copia) via
  `postMessage`; Worker instancia módulo com memória shared
  importada e incrementa contador atômico em paralelo com a
  main (resultado exato provado). Clone binário (IndexedDB)
  recusa SAB/Memory com `DataCloneError` — compartilhar não é
  persistível. Terminate acorda waits JS e WASM da thread
  (reaper repete o wake até o join, cobrindo a corrida de
  registro no futex); caps de workers/memória mantidos;
  deadline é por chamada/thread — wait de um Worker não mata
  nem trava as outras threads.
- **Só-JIT declarado**: módulo com memória shared ou
  wait/notify é JIT-only igual EH — wasmi 2.0.6 não tem
  threads; acima dos caps ou `TG_WASM_JIT=0` é `CompileError`
  declarado, nunca tradução single-thread silenciosa nem falso
  compartilhamento. Módulo atômico sem shared/wait/notify segue
  o caminho anterior.

### Limites declarados de threads

- Pthread Emscripten era produto separado sobre esta base;
  implementado na Fase 2 (§8) com host direto, sem pool de
  Workers do glue.
- GC executava `CompileError` até a Fase 1 (§7). Módulo só-JIT por
  wait/notify importando memória não-shared/tabela/global vira
  `LinkError` declarado (não cai p/ wasmi mascarando wait).
- Num grafo clonado `{mem, buf: mem.buffer}`, os bytes aliasam
  mas `buf` e `mem.buffer` reconstruídos podem ser objetos SAB
  distintos (identidade de objeto nesse caso não preservada).
- aarch64/Android compila e assina; threads sem prova em
  hardware. Fixture Unity/Emscripten multithread real não foi
  baixada: testes hand-encoded/JS equivalentes declarados.

## 7. WasmGC Fase 1: heap arena + stack maps reais (2026-12-26)

GC sai de `CompileError`: struct/array/rec-groups, subtipagem,
`struct.new/new_default/get/get_s/get_u/set`,
`array.new/new_default/new_fixed/new_data/new_elem/get/get_s/
get_u/set/len/copy/fill/init_data/init_elem`, `ref.cast/ref.test`
nullable e não-null, `br_on_cast/br_on_cast_fail`,
`any.convert_extern/extern.convert_any`, `ref.i31/i31.get_s/
i31.get_u`, `ref.eq`, `ref.null/ref.is_null` nos heap types GC
executam no JIT. `stringref` fora, declarado: não é Wasm 3.0 core.
Validação completa via `wasmparser` 0.217.1 com GC +
function-references ativos.

### Canonicalização estrutural entre módulos

Identidade de tipo é estrutural, não por instância: cada
rec-group é canonicalizado como unidade (referências internas
viram posição relativa; referências a tipos anteriores viram o
id canônico já resolvido) e o id canônico é um **hash estrutural
determinístico** do descritor do grupo + posição
(`wasm_gc::canonical_id`, FNV-1a + finalizador splitmix64, faixa
com bit 62). Consequências: módulos distintos com o mesmo tipo
estrutural compartilham o id (cast entre instâncias funciona;
tipo estruturalmente diferente falha o cast com trap), e o id é
estável entre processos — código JIT cacheado em disco continua
válido sem remapear tipos. Colisão de hash com definição
diferente é detectada no registro global e rejeita o módulo
(CompileError), nunca confunde tipos. Assinaturas de função usam
o mesmo id canônico, o que também corrige a identidade de
`call_indirect`/`call_ref` entre instâncias. Layout: header de
16 B (magic + id canônico; array 24 B com len), campos na ordem
declarada com alinhamento natural, packed `i8`/`i16` compactam;
subtipo mantém o prefixo do supertipo.

### Heap arena (sem coletor nesta fase)

Bump allocation por instância em chunks estáveis (nunca movem),
objetos zerados com header de tipo canônico p/ cast. **Cap de
128 MiB por instância** (`MAX_WASM_GC_HEAP_BYTES`): igual ao teto
de bytes de módulo, abaixo do teto de memória linear (512 MiB),
generoso p/ alocação transiente estilo Kotlin/Dart e, ao mesmo
tempo, o bound do vazamento — sem coletor nesta fase, objeto
alocado vive até a instância morrer, declarado. Estourar o cap
(ou array gigante) é trap OOM limpo (`GcOutOfMemory`), nunca
OOM/abort do host; o contexto continua vivo depois do trap
(teste dedicado). Codificação unificada em `i64`: 0 = null, bit
0 = i31 empacotado, senão ponteiro alinhado p/ a arena;
`externref` de JS é root+1 e `any.convert_extern` interna uma
caixa extern por instância (identidade p/ `ref.eq` preservada),
`extern.convert_any` desfaz. JS só segura objeto **opaco**
(identidade preservada, estrutura nunca vaza); objeto forjado
passado onde se espera GC é rejeitado na fronteira com
`TypeError`, e cast incompatível trapa. Tabelas
`anyref`/`externref`/tipo concreto e globais de referência são
handles compartilhados entre instâncias, com checagem de
subtipo na linkagem (tabela invariante, global mutável
invariante, imutável covariante, função contravariante nos
params/covariante nos resultados). Funcref de outra instância
atravessa em caixa internada que mantém a dona viva.

### Stack maps reais (não shadow stack)

O Cranelift 0.139.1 expõe stack maps utilizáveis, então não há
shadow stack: `cranelift-frontend` tem safepoints
(`frontend/safepoints.rs`) e
`FunctionBuilder::declare_var_needs_stack_map` /
`declare_value_needs_stack_map`; toda call não-tail é safepoint
(alocação GC é libcall, logo safepoint), e o buffer compilado
expõe `user_stack_maps()` com offsets relativos ao SP. O
tradutor declara necessidade de mapa em params/locais/block
params GC e em todo temporário GC da pilha de operandos (via
tipos do validador após cada operador); stubs de import/entry
declaram params/resultados GC que cruzam a fronteira. Alocação
é separada da escrita dos argumentos GC (`struct.new` aloca
primeiro e grava campos depois), p/ os argumentos seguirem
vivos — e portanto no mapa — através do safepoint. Os mapas são
serializados na imagem do cache em disco, com **ABI 5→6**.
Prova: teste JIT inspeciona o mapa de um módulo onde um struct
local vive através de uma segunda alocação — exatamente 1 mapa
com 1 raiz — e confere que o cache quente devolve os mesmos
mapas e executa igual. Raízes enumeráveis p/ o coletor da
Fase 3: stack maps (stack) + globais/tabelas/caixas internadas
(`JitInstance::gc_roots`) + objetos opacos JS-held (registro da
ponte) + `exnref`.

### Só-JIT e caps GC

Módulo GC é só-JIT igual EH/threads: wasmi não tem GC, então
acima dos caps ou com `TG_WASM_JIT=0` é `CompileError`
declarado, nunca falso sucesso (teste em subprocesso). Caps GC
novos, além dos existentes: tipos ≤ 100 mil, campos por struct
≤ 10 mil, rec-group ≤ 1.024, `array.new_fixed` ≤ 100 mil
elementos, comprimento de array ≤ 2^30 (e sempre limitado pelo
cap de heap), cadeia de supertipos defensiva ≤ 1.024 no cast.

### Limites declarados da Fase 1 (Fases 2–3)

- **Sem coletor nesta fase** — coletor mark-sweep real
  implementado na Fase 3 (§9), sobre estes stack maps.
- **Pthread** (Fase 2) implementado em §8.
- Fixture estilo Kotlin/Dart é **hand-encoded declarada** (classe
  com campo método `call_ref`, array de objetos), não saída de
  compilador real; nenhum módulo Kotlin/Wasm ou Dart real foi
  baixado nesta fase.
- aarch64/Android compila e assina; GC sem prova em hardware.
- Ciclo limitado possível: global funcref exportado apontando
  p/ função da própria instância mantém a instância viva pelo
  handle compartilhado (bound por instância, declarado).

## 8. Pthread Emscripten no host (Fase 2, 2026-12-26)

Módulo `-pthread`/`USE_PTHREADS` roda com threads reais criadas
de dentro do WASM sobre a memória shared, sem reproduzir o JS
do Emscripten. Rota: **host direto** (não Worker Boa por
pthread) — correção > fidelidade ao glue. Quando o importObject
não fornece os imports `env.*` de pthread, o host fornece a
implementação nativa (`crates/miniapp/src/wasm_pthread.rs`);
JS fornecido sempre vence (build com glue completo segue pelo
pool de Workers do glue). Desvio declarado da spec: import
ausente conhecido de pthread não é `TypeError`, é suprido pelo
host ou `LinkError` declarado. `PTHREAD_POOL_SIZE` não tem
efeito no modo host (thread OS por pthread, sem pré-pool).

### Inventário de imports

Conferido contra o Emscripten atual (docs/source e módulo
multithread real publicado): um build `-pthread` padrão importa
`__pthread_create_js`, `_emscripten_init_main_thread_js`,
`_emscripten_thread_mailbox_await`,
`_emscripten_notify_mailbox_postmessage`,
`_emscripten_receive_on_main_thread_js`,
`_emscripten_thread_set_strongref` e, conforme o programa usa,
`__emscripten_atomic_wait_u32/u64`, `__emscripten_atomic_notify`,
`__emscripten_thread_crashed`, `emscripten_thread_sleep`,
`__emscripten_runtime_keepalive_push/pop`,
`__emscripten_thread_supports_atomics`,
`__emscripten_thread_is_main_browser_thread`,
`__emscripten_check_mailbox`,
`__emscripten_thread_terminate_all_threads`,
`__emscripten_thread_free_data`, getname/setname e ids de
thread — todos implementados no host (variantes `_`/`__`
aceitas, assinatura validada na linkagem; incompatível =
`LinkError`). `pthread_join`/`exit`/`self`/mutex/condvar são
código C no módulo (musl sobre futex), não imports; quem os
importar de `env` recebe implementação host equivalente
(inclusive `pthread_create` importado direto, com bloco
sintético via `memory.grow` — declarado só p/ módulo que não
gerencia o crescimento do heap). Fora, com `LinkError`
declarado se importado e não fornecido via JS:
`_emscripten_run_js_on_main_thread` (EM_ASM na main exige o
glue) e a API C interna de mailbox/proxy
(`__emscripten_thread_mailbox_send/receive/try_receive/...`,
`__emscripten_thread_sync_run_in_main_thread`) — não são
imports de um build padrão; nunca stub silencioso.

### Mecanismo thread/TLS/stack

Cada pthread é thread OS real executando um **clone de
instância JIT** do mesmo módulo: memórias shared compartilhadas
por handle (memória não-shared = `EAGAIN` declarado, nunca
falso compartilhamento), tabelas copiadas com ctx remapeado
(modelo browser: cada worker tem a própria tabela, índices
consistentes; mutação/grow de tabela numa thread não é vista
pelas outras — declarado), globais definidos próprios
(`__stack_pointer`/`__tls_base` por thread; `__stack_pointer`
importado/compartilhado = erro declarado), globais importados
e de referência exportados compartilhados, tags com a mesma
identidade, heap GC próprio, segmentos passivos copiados, sem
rodar start nem segmentos ativos (a memória shared já está
inicializada). O bloco `pthread_t` é lido no layout declarado
wasm32 (musl/Emscripten): `self`+0 conferido (`self == ptr`),
`detach_state`+36, `stack`+56 (topo), `stack_size`+60,
`tls`+116, com faixas/alinhamento/caps validados — divergência
de layout falha limpo com errno. Entrada da thread, nesta
ordem (desvio declarado do glue): `__stack_pointer` = topo,
`__wasm_init_tls(tls)` se houver TLS (TLS sem esse export =
erro declarado), export `__emscripten_thread_init(ptr,0,0,1,0,0)`
se existir, start routine pela tabela indireta
(`__indirect_function_table` importada ou tabela 0; elemento
estrangeiro/null/assinatura errada = erro declarado), cleanup
export na saída se existir. Tabela funcref/externref criada via
JS (`WebAssembly.Table`) agora é respaldada por handle
compartilhado, então o glue que cria `__indirect_function_table`
e importa no módulo só-JIT linka e o segmento de elementos
preenche a tabela de verdade.

### Sincronização, mailbox/proxy, event loop

Mutex/condvar do libc rodam sobre o futex já unificado
(§6) — provados contendidos e producer/consumer entre threads
WASM na fixture. Wait atômico na main continua proibido como
instrução; o import `__emscripten_atomic_wait_u32` na main faz
poll processando a fila (busy-wait do Emscripten), capado pelo
deadline. Import JS chamado de pthread é **proxied p/ a main
thread** (Boa não é thread-safe; referência em params/results =
erro declarado). A main processa proxy + mailbox C (export
`__emscripten_check_mailbox`/`*_process_queued_calls` se
existir) na entrada/saída de export WASM, em `pthread_join`,
`emscripten_thread_sleep` na main, `__emscripten_check_mailbox`
e `__emscripten_*_process_queued_calls`; main em event loop JS
puro só processa na próxima entrada WASM — declarado (sem
`Atomics.waitAsync` no Boa).

### Caps/segurança

`WasmLimits`: teto de pthreads vivos por instância (32), teto
de stack por thread (8 MiB), deadline de relógio por thread
(60 s; fuel de loop + wait/join/sleep/proxy capados). Thread
hostil em loop, dormindo em futex ou esperando join morre com
trap sem matar host/UI/outras threads; join dela devolve
`PTHREAD_CANCELED` (-1) com o trap registrado. Cancelamento é
cooperativo (flag no fuel/wait + wake do futex; código que
nunca volta a loop/wait não é interrompido — declarado).
`pthread_exit` marca exit+valor e trap-a; `catch_all` que
interceptar o trap inicial continua barrado pela flag no
próximo fuel/wait. Terminate da instância (drop/terminate_all)
cancela+expira+wake todas e junta com teto de 2 s; quem passar
morre no próximo fuel/wait (zumbi limitado, declarado).
Errnos Emscripten/wasi (EAGAIN=6, EINVAL=28, ESRCH=3,
EDEADLK=16, ENOMEM=48, ETIMEDOUT=73). Deadlock de teste =
timeout duro de 30 s nos testes pthread.

### Fixture e prova

Sem `emcc` nesta VM: fixture clang/wasm-ld real + mini-libc
declarada em `crates/miniapp/tests/fixtures/pthread_fixture.c`
(+ variantes unsupported/wrongsig/nonshared/synthetic),
importando os mesmos `env.*`, com memória/tabela importadas,
TLS/stack reais do linker, mutex/condvar/TLS/proxy/detach/
self/cancel/exit/deadline/caps provados com resultado exato.
Um build `emcc` real adicionaria musl completa, mailbox C real
e proxying DOM/JS do glue, offsets TLS/mailbox conferidos
contra o emcc, FS/embind/dlopen/`PROXY_TO_PTHREAD`/Asyncify,
exceções C++ em thread e o pool de Workers — **não provado**
sem emcc. Heap GC é por clone: objeto GC cruzando pthread via
tabela/global compartilhado não é provado (coletor local por
heap na Fase 3, §9; heap compartilhado segue limite).
aarch64/Android compila e assina, sem prova em hardware.
Suíte: workspace 583 testes (571 + 12 pthread), miniapp 289,
clippy `-D warnings` limpo, fmt, sem dependência C nova.
Benchmark em `docs/CRANELIFT-BENCH.md` (create/join, mutex
contendido, fib sem regressão).

## 9. Coletor GC mark-sweep não-móvel (Fase 3, 2026-12-26)

Programa GC sem bound não trapa mais no cap: o coletor real
coleta lixo e continua. Provado: loop de 200 mil structs
descartáveis (~6,4 MiB alocados) com cap de 64 KiB termina com
soma exata e >100 mil objetos coletados (contadores
determinísticos, sem depender de timing); ciclo vivo sobrevive
íntegro através de coletas, ciclo morto é coletado; array
grande vivo + lixo; payload de exceção como única raiz durante
churn; JS-held opaco sobrevive; global/tabela como raízes e
liberação ao limpar; raiz em outra instância; reentrada host
(import JS chamando churn de volta com local vivo no frame
externo); identidade de caixa extern internada através de
coleta e round-trip após poda; conjunto vivo acima do cap
ainda trapa OOM limpo com contexto vivo; clone pthread coleta
no heap local na própria thread.

### Mecanismo

Mark-sweep **não-móvel** por heap/instância, stop-the-world na
thread dona. Chunks estáveis nunca movidos: ponteiros e
codificações estáveis, sem forwarding nem atualização de
referências. Header de objeto (layout novo, cache ABI=8):
struct/caixa 24 B (`magic + type_id + size_flags`), array 32 B
(`+ len`); `size_flags` carrega tamanho nos bits baixos,
`FREE_BIT`/`MARK_BIT` nos altos. Sweep linear dos chunks
coalescendo livres adjacentes numa free-list única ordenada
por endereço; alocação first-fit com split + hint, bump no
chunk corrente; objeto >16 KiB ganha chunk próprio exato;
chunk totalmente morto (exceto o do bump) é liberado e a
reserva volta. Classes de tamanho fixas foram rejeitadas
(fragmentação de arrays variados, mais estado auditável);
bitmap lateral de marca foi rejeitado (o header já carrega
tamanho+marca). Existe bitmap de **inícios de bloco** por chunk
só p/ validar raízes conservadoras (payload de exceção) sem
seguir ponteiro interior/forjado. Bloco livre tem magic
distinto e **cada** objeto morto tem o header invalidado no
sweep: cast via ref velha falha limpo, objeto coletado nunca
ressuscita. Reuso do slot por objeto do mesmo tipo pode
aliasar codificação velha de forma type-safe (declarado);
geração em bits baixos foi rejeitada por invasividade nos
derefs JIT.

Cap continua teto duro de bytes reservados por bump; reuso de
bloco livre não aumenta a reserva; memória do host ≤ cap +
arredondamento de chunk (chunk mínimo 64 KiB, cauda livre
reaproveitada). Gatilho adaptativo: bytes alocados desde a
última coleta ≥ margem (inicial `clamp(cap/4, 1 KiB, 1 MiB)`;
após coleta `clamp(live/2, clamp(cap/4,1KiB,256KiB), 1 MiB)`),
ou alocação que não cabe em bloco livre nem na reserva; coleta
também na última chance antes do OOM. Só trapa OOM limpo se,
após coletar, não houver espaço — conjunto vivo acima do cap,
ou fragmentação sem bloco contíguo (limite abaixo). Coleta
conta no deadline de parede da chamada (sem fuel separado);
pausa limitada pelo tamanho do heap varrido/vivo. Coleta fica
desligada durante instanciação (const-exprs seguram valores em
`Vec` do host sem raiz enumerável) e liga antes do `start` e
no clone pthread após init de globais.

### Raízes completas (walk de stack maps provado)

1. **Stack**: walk de frames JIT pelo frame pointer preservado,
   return address → stack map real do Cranelift. Os mapas agora
   serializam o **span FP−SP** (`active_size()`, antes
   descartado); raízes lidas em `FP − span + offset`; cache
   valida span/offsets. O mapa é chaveado pelo return address
   **na função dona do frame** e descreve as raízes desse
   frame; o return address em `[fp+8]` pertence ao chamador —
   parear errado coleta objeto vivo (bug achado e corrigido
   nos testes desta fase). Guardas: FP alinhado, perto da
   stack atual, monotônico, salto ≤64 MiB, teto de 1M frames;
   para sem dereferenciar FP do host.
2. **Stubs naked** de entrada das libcalls GC e do host-import
   capturam `(FP, return address do safepoint)` do chamador JIT
   em slots do vmctx (`CALLER_FP`/`CALLER_RET`). x86_64 provado
   pelos testes; aarch64 compila, **sem prova em hardware**.
3. **Segmentos reentrantes**: cada host-import empilha
   `(FP,ret)` em thread-local antes de entrar no host/JS;
   coleta em reentrada religa segmentos externos do mais
   interno ao mais externo (provado com import JS chamando
   churn de volta).
4. **Globais/tabelas/segmentos de elementos de todas as
   instâncias vivas ociosas ou da thread corrente** (objeto
   pode ter escapado p/ outra instância na mesma thread;
   `executing_thread` por instância). Instância executando
   noutra thread é pulada — limite abaixo.
5. **JS-held opacos**: registro global alimentado na exposição
   GC→JS; entradas nunca removidas, espelhando o registro da
   integração. Objeto exposto ao JS **não é coletado** (limite
   declarado); `Drop` do heap vaza os chunks (limitado pelo
   cap) se houver JS-held apontando p/ eles.
6. **Exceções**: payload de toda caixa viva + pendente da
   thread é raiz conservadora validada como início exato de
   bloco (exnref não tem stack map); remoção do registro antes
   do `dealloc`, sob o mesmo lock da enumeração. Coleta sob
   exceção pendente preserva exnref e payload (provado).
7. Argumentos em trânsito em libcall de alocação ficam no
   frame JIT chamador (declarados no stack map — conferido no
   translator); `array.new_elem` lê do segmento, que é raiz
   durante a alocação. Caixas extern internadas **não** são
   raízes: inalcançável é coletada e a entrada podada no sweep
   (re-conversão cria caixa nova; identidade antiga
   inobservável); alcançável mantém entrada e `ref.eq`.

### Barreiras: análise

Sem barreira de escrita, e nenhuma é necessária p/ correção:
não há coleta geracional, a marcação é stop-the-world na
thread dona e não existe mutação concorrente do mesmo heap no
modelo declarado (heap local por instância/clone; instância
acessada por uma thread de cada vez, desenho pré-existente do
backend). Se heap compartilhado entre threads um dia existir,
barreira/STW global passa a ser requisito — hoje é limite.

### Limites declarados da Fase 3

- **Heap compartilhado entre threads: não.** Coletor é local
  por heap/instância, coleta só na thread dona. Objeto GC
  cruzando pthread/Worker p/ outro heap, ou compartilhado
  entre instâncias executando concorrentemente em threads
  distintas, continua fora do modelo (clone copia
  tabelas/segmentos com encodings do heap pai; coleta do pai
  pula instância executando noutra thread). Correção >
  ambição: sem STW global não há como enumerar locais de outra
  thread.
- **Sem coleta geracional, sem compactação/movimento.**
  Fragmentação mitigada por coalescência+split+first-fit+
  chunk próprio p/ objeto grande+liberação de chunk morto,
  mas vivo fragmentado perto do cap ainda pode trapar OOM com
  vivo < cap se nenhum bloco livre contíguo servir e a reserva
  estiver no teto.
- **JS-held nunca coletado** enquanto o registro viver;
  internação extern de valores distintos é podada só quando a
  caixa fica inalcançável.
- Vivo perto do cap pode coletar com frequência (margem
  pequena) — thrash limitado pelo deadline de parede,
  declarado. Coleta longa conta no deadline.
- aarch64/Android compila e assina; stub naked e walk sem
  prova em hardware.
- Fixture estilo Kotlin/Dart continua hand-encoded declarada;
  nenhum módulo Kotlin/Wasm ou Dart real baixado; sem `emcc`
  nesta VM.

Prova da fase: miniapp 299 testes (10 ignorados de benchmark),
diferencial 19/19 idêntico, workspace 590 passados com 1
flaky pré-existente de loopback de mídia sob carga paralela
(`transport::tests::loopback_grupo_*`, código não tocado nesta
fase; passa isolado, crate sozinho 61/61), clippy
`-D warnings` limpo, fmt, nenhuma dependência C nova
(`Cargo.lock` intacto). Benchmark em `docs/CRANELIFT-BENCH.md`
(churn coletando +3–4%, pausa máxima medida 414 µs marcando
grafo vivo, fib sem regressão).

## 10. Fase 2a-c — limites do coletor fechados (2026-12-27)

Fecha os três limites declarados da Fase 3 (§9), cada um com
teste dedicado. Sem dependência C nova; ABI do cache intacta
(safepoints novos chamam pelas mesmas entradas da tabela de
libcalls, slots `CALLER_FP/CALLER_RET` já existiam).

### 2a. Heap compartilhado entre pthreads + STW cooperativo

`clone_for_pthread` compartilha o `Arc<SharedGcHeap>` da família
(cap único por família, não por instância). Objeto criado no pai
via global exportado (handle compartilhado) é lido/mutado no
clone e vice-versa; tabelas copiadas do clone apontam p/ o mesmo
heap. Coleta/compactação são stop-the-world cooperativas:
coletor marca `collecting`, pares executando o mesmo heap
estacionam nos safepoints (alocação GC, fuel de loop via
`check_deadline`, volta de host import, volta de `atomic.wait`)
publicando frames (stack maps reais); par bloqueado em host
import/`atomic.wait` publica frames e o coletor enumera sem
esperar; reentrada JS espera na entrada da chamada e na guarda
de publicação (publicar codificação em tabela/global/import
durante coleta alheia escaparia da marcação). Raízes: frames
próprios + publicados dos pares + globais/tabelas/segmentos de
instâncias do mesmo heap, ociosas ou da mesma thread (locks de
tabela/global segurados, deduplicados, ordem por endereço) +
JS-held + payloads de exceção. Objeto estrangeiro (outro heap)
alcançado de raiz/campo é marcado e seus slots reescritos na
compactação. Global compartilhado não é reinicializado no clone
(apagaria objeto publicado). Prova:
`gc_objeto_cruza_pthread_e_churn_concorrente` (pai+clone churn
concorrente além do cap exato, objeto cruzando nos dois
sentidos) e `gc_coletor_pthread_heap_compartilhado`.

Limites exatos que restam:

- **Worker não compartilha heap GC**: `postMessage`/structured
  clone não tem canal p/ referência GC; cada Worker tem
  registro/instância/heap próprios. Objeto GC não cruza Worker.
- Objeto escapado p/ local/campo de instância de **outro heap
  executando concorrentemente** noutra thread: o coletor pula
  essa instância (sem como enumerar locais dela) e pode
  coletar/mover o objeto. Mesmo heap (família pthread) e
  instância ociosa/mesma thread estão cobertos.
- Par que não estaciona no teto (trecho longo sem safepoint,
  libcall longa, lock de tabela segurado): coleta é **adiada** e
  a alocação pode trapar OOM limpo — nunca coleta com mutador
  solto. Estacionamento além do deadline vira trap de deadline.
- Soltar a instância dona com referências escapadas p/ outra
  instância: chunks com JS-held são retidos até o finalizer do
  opaco; referência só escapada p/ instância não tem keepalive
  do heap dono (declarado).

### 2b. Compactação copiadora sob fragmentação

Sem geracional (store inline no JIT não tem write barrier;
barreira em todo store + remembered set custaria mais que o
ganho aqui). Quando mark-sweep não libera bloco contíguo p/ a
alocação, compacta: vivos móveis copiados p/ chunk contíguo
novo, forwarding reescreve slots de raiz enumerados, campos de
vivos, slots estrangeiros e internação extern. JS-held e
payload de exceção **pinam** o objeto no lugar (codificação vive
fora de slot enumerável); chunks com pinado são retidos com vãos
coalescidos. Contabilidade por chunk (`accounted`) faz
`reserved` = soma contabilizada ≤ cap. Chunks mortos/aposentados
ficam uma geração com headers invalidados: codificação velha lê
magic livre e falha limpo em vez de memória liberada (memória do
host ≤ cap + aposentado ≤ cap + arredondamento de chunk,
declarado). Stats novos: `compactions`, `moved_objects`,
`moved_bytes`. Prova: unitário
`compactacao_fragmentado_vivo_menor_cap_nao_oom` +
`compactacao_pinado_nao_move_e_js_held_refcount` e programa
`gc_compactacao_fragmentacao_programa_nao_oom` (vivos pequenos
intercalados com grandes mortos, array enorme cabe só após
compactar, soma exata).

Limite exato: fragmentação de objetos **pinados** espalhados
(JS-held/exceção) ainda pode trapar OOM limpo com vivo < cap —
pinado não move por construção.

### 2c. JS-held coletável (finalizer + cache fraco)

Opaco JS carrega dado nativo `GcOpaque` (não forjável; objeto
comum não tem o dado). Cache de identidade é fraco
(`WeakJsObject`, patch vendor Boa nº 6 sobre `WeakGc` interno —
sem o `AddToKeptObjects` do `WeakRef` JS, que seguraria o alvo
até o fim do job). JS-held vira mapa com refcount: criar opaco
incrementa, finalizer do opaco decrementa; último opaco morto
libera a raiz e reclama chunks retidos de heap já solto. Opaco
não entra mais em `__tg_wasm_roots` (array não cresce por
opaco). Correção colateral: codificação externref era `root+1` e
colidia com i31 quando ímpar (round-trip `extern.convert_any`
quebrava conforme a paridade da raiz); agora é `(root<<4)|2`
tagueada. Prova: `gc_js_held_coletavel_apos_drop_sem_uaf`
(identidade vivo, WeakRef morre após drop+coleta Boa, 20 mil
opacos soltos em lotes num cap de 64 KiB sem OOM, forjado e
tipo errado `TypeError`, churn e reuso de slot exatos sem UAF).

### 2d. Interpretador fallback (EH/GC/shared fora do JIT)

Mecanismo: interpretador próprio (`crates/miniapp/src/wasm_interp.rs`,
sem dependência C nova) atrás da mesma costura do JIT em `wasm.rs`.
wasmi 2.0.6 não tem feature de EH, GC nem threads/shared — baixar
p/ wasmi fingiria compartilhamento; o interpretador usa o
`SharedMemory`/futex reais, tipos canônicos `wasm_gc` e caixa de
exceção explícita, espelhando a semântica do JIT. Roteamento:
JIT primeiro; módulo só-nativo (EH/GC/shared) inelegível, acima
dos caps ou com `TG_WASM_JIT=0` compila no interpretador
(bytes guardados p/ compilação preguiçosa quando o JIT compila
mas a instanciação cai fora da elegibilidade).

Executa via fallback: EH final (`try_table`, catch/catch_ref/
catch_all/catch_all_ref, `throw`/`throw_ref`, tag definida/
importada/exportada, `exnref` na fronteira, exceção JS só casa
catch_all com identidade, trap/deadline não capturáveis); EH
legado (`try`/`catch`/`catch_all`/`delegate`/`rethrow`, mistura
legado+final rejeitada); GC struct/array/i31 (packed i8/i16,
casts de subtipo, `ref.cast`/`ref.test`/`br_on_cast(_fail)`,
`ref.eq`, any↔extern, array new/default/fixed/data/elem,
copy/fill/init); function-references (`call_ref`,
`return_call_ref`, `ref.func`); threads (memória shared
definida/importada real, atômicos load/store/RMW/cmpxchg/fence,
wait32/wait64/notify no mesmo futex — wait shared na main trapa,
não-shared nunca bloqueia, notify não-shared = 0, deadline capa
wait); base (numéricos, multi-value, bulk-memory, tabelas,
globals, multi-memory, memory64, tail calls, extended-const).
Import pthread fornecido pelo JS roda como import normal sobre a
memória shared real. Memória/tabela/global não-shared exportados
são shadows wasmi sincronizados nas fronteiras, como no JIT.

Restante declarado (com teste): operações SIMD/relaxed-SIMD,
wide-arithmetic e stringref = `CompileError` de subconjunto
(tipo `v128` existe, operação não); component-model,
shared-everything-threads e custom-page-sizes já rejeitados pelo
validador, igual ao JIT; pthread suprido pelo host =
`LinkError` (rota host é só-JIT); tabela/global GC/exnref/
concrete-func importados/exportados = `LinkError` (sem handle
compartilhado entre backends); objeto GC/exceção criado no JIT
cruzando p/ o interpretador via JS (e vice-versa) = `TypeError`
declarado. Heap GC do interpretador é `Rc` com teto de bytes
alocados por instância (128 MiB padrão): ciclo pode reter até a
morte da instância, limitado pelo teto — coletor mark-sweep/
compactação segue sendo do heap JIT.

Prova (subprocesso `TG_WASM_JIT=0`, diferencial contra os
resultados dos testes JIT): `modulo_shared_sem_jit_interpretador`
(SAB real, Atomics JS↔WASM, cmpxchg, notify, wait main trapa),
`gc_sem_jit_interpretador` (65810|81|257|4),
`eh_sem_jit_interpretador` (final + legado delegate/rethrow +
catch_all estrangeiro com identidade + forjado `TypeError` +
null `RuntimeError`), `interp_restante_declarado_sem_jit`
(SIMD+EH `CompileError`/validate=false, pthread-host
`LinkError`).

Nota de segurança da fase: codificação estrangeira/velha só é
seguida após validação contra o registro global de chunks vivos
(início exato de bloco + magic/tamanho); payload de exceção
vazado apontando p/ heap já liberado é ignorado sem
dereferenciar memória liberada (regressão coberta pela suíte
completa: `eh_return_call_*` seguido de churn GC).

### 2e. Fixtures reais + otimizações (fase final, 2026-12-27)

Fixtures reais (`fixtures-real/`, relatório completo em
`fixtures-real/REPORT.md`) — os três PASSAM no engine:

- Emscripten 7.0.5 `-pthread`: host aceita as assinaturas reais do
  emcc ao lado das sintéticas (receive `(7×i32)->f64`, notify
  `(i32,i32)`, init-main `(i32)` executando `_emscripten_thread_init`
  + `_emscripten_tls_init`), supre `emscripten_get_now`,
  check-blocking, exit-with-live-runtime, exit e resize-heap, lê o
  layout real do `pthread` (stack em +48/+52) e entra no worker na
  sequência do glue oficial. Resultado exato: 4 threads × 25.000
  incrementos sob mutex = 100000, `tls_sum=38`, `fib(20)=6765`.
  Limite declarado: sem o glue JS, chamadas JS proxied via
  `receive_on_main_thread_js` não têm tabela de funções e não
  executam (glue presente vence o host).
- Dart 3.14.5 WasmGC: PASS (`fib20=6765 sum=686900
  joined=WASM-GC-DART len=12`).
- Kotlin/Wasm 2.5.0: PASS (`fib20=6765 sum=686900
  joined=WASM-GC-KOTLIN len=14`). Causa raiz do GC-null anterior:
  `intrinsics.memory` é memória regular importada; o JIT a recusava
  e caía no interpretador. JIT agora instancia memória regular
  importada (snapshot, grow limitado pelo máximo do objeto JS,
  sync nas fronteiras, re-export reusa o objeto) e o heap importado
  não-shared usa bound dinâmico comum — importada não implica
  shared. O trap GC-null do interpretador p/ este módulo com
  `TG_WASM_JIT=0` segue limite declarado do fallback.

Otimizações medidas (detalhe em `docs/CRANELIFT-BENCH.md`): slots
inline ≤8 e `func_sig` único em `JitInstance::call`,
`sync_imported_tables` sem alocação, entry stub genérico
deduplicado por assinatura (`code_ptr` como 4º argumento,
ABI_VERSION 9) e codegen paralelo em chunks (teto 4 threads,
≥128 funções, imagem montada em ordem determinística).
`Box<Landing>` mantido de propósito: landing na pilha arrisca
cache de local pós-`setjmp` por ~50 ns/chamada.

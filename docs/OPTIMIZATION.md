# Rodada de otimização medida (2026-12-25)

Método: medir antes, mudar uma coisa por vez quando possível,
medir depois. VM de build ~1,5 core efetivo — números absolutos
de tempo variam com contenção; razões e tamanhos são estáveis.

## Placar

| Item | Antes | Depois |
|---|---|---|
| Binário desktop x86_64 | 44.548.664 B | 40.701.944 B (−3.846.720, −8,6%) |
| APK Android arm64 | 34.632.378 B | 34.312.890 B (−319.488, −0,9%) |
| `.rela.dyn` + `.relr.dyn` | 1.634.496 B (67.841 relocações) | ~26.712 B (RELR) |
| `.rodata` | 5.131.688 B | 4.439.720 B |
| `.text` | 32.576.848 B | 31.080.800 B |
| Startup `--help` (mediana) | 2,77 ms | 2,80 ms (sem mudança) |
| Mini-app tick+sync demo | 1,223 ms/op | 0,562 ms/op |
| Memória por load de mini-app | +~11 MB/load (vazamento) | plano (~24,4 MB RSS estável) |
| Testes | 489 | 489 (2 flakes sob carga, rerun verde) |

## O que entrou

1. **RELR** (`-Wl,-z,pack-relative-relocs`, só x86_64-linux-gnu
   em `.cargo/config.toml`): empacota as 67.841 relocações
   relativas; −~1,6 MB e loader mais rápido. glibc ≥ 2.36
   (Arch ok). Android não afetado.
2. **opt-level "s" por pacote frio** (grammers, tokio, serde,
   serde_json, ureq, rustls, tungstenite, image, jiff, eframe,
   winit, accesskit): −~1,5 MB de `.text`. Codecs, Boa, wasmi,
   cripto e egui seguem opt-level 3.
3. **Fontes**: `default_fonts` do eframe desligado; embutimos só
   NotoEmoji + emoji-icon (licenças em `assets/fonts/`). Ubuntu
   Light e Hack (−671.080 B) saíram; Open Sans segue primária,
   monospace cai p/ Open Sans + emoji.
4. **tiny-skia sem `png-format`** (`default-features=false`,
   `std`+`simd`): PNG embutido de TGS decodifica via crate
   `image` (já dependência), premultiplicando. Elimina o
   `png 0.17` duplicado (image usa 0.18).
5. **symphonia sem `wav`**: WAV já tinha parser próprio sempre
   ativo; feature era redundante.
6. **Vazamento de memória do mini-app (o maior achado)**:
   `Registry.roots` cacheava um `JsObject` do realm Boa; o ciclo
   Registry → roots → realm → global → função nativa → Registry
   impedia o GC de liberar o realm inteiro: +~11 MB por load de
   mini-app, para sempre. Fix: lookup de `__tg_wasm_roots` no
   global a cada operação, sem cachear objeto JS em Rust.
   RSS plano após o fix (6 loads: 24,0→24,4 MB).
   `GcGuard` no drop do runtime força coleta do realm.
7. **Sync do mini-app**: rects de layout só são serializados e
   enviados ao JS quando o hash do layout muda (antes: JSON de
   todos os rects + eval a cada sync, 3x/frame); JSON escrito
   direto em `String` sem `Value` intermediário; sync duplicado
   removido do host (tick já sincroniza). tick+sync demo
   1,223 → 0,562 ms/op.
8. **Refresh de estilos animados idle**: sem transição/animação,
   retorna sem clonar todos os `ComputedStyle`, comparar e
   relayoutar a cada tick.
9. **Seletores CSS**: `has_class` sem coletar `Vec` (chamado
   nós × regras) e matching de ancestrais sem `Vec` por nível.
10. **Bench reproduzível**: `cargo run --release -p
    telegram-miniapp --example bench` (load demo, tick+sync,
    DOM 300 nós, JS 200k sqrt).

## O que não valeu a pena / foi recusado

- **panic="abort"**: maior ganho teórico (unwind ~3,9 MB +
  landing pads), mas quebra 3 `catch_unwind` de produção — o
  principal converte panic do Boa (limite de loop em
  Promise.then) em erro; sem ele, script de terceiro mata o
  app inteiro. Só com mini-app em subprocesso isolado.
- **LTO fat**: codegen-units=1 + thin já cruza crates; ganho
  estimado 0–5% com link muito mais pesado nesta VM. Não
  medido em build completo.
- **target-cpu x86-64-v3**: 5–20% em loops quentes, mas SIGILL
  em CPU pré-Haswell (~2013). Se adotar, como artefato
  adicional, nunca substituindo o genérico.
- **Sair do eframe**: FEITO em 2026-12-26 (ver seção abaixo).
- **accesskit / X11 fora**: corta ~18 crates de a11y / stack
  X11, mas é decisão de produto (leitor de tela, X11-only).
- **image → codecs diretos, ureq → HTTP próprio**: ganho de
  poucos MB de fonte; risco de compatibilidade (ICC, redirects,
  cookies). O HTTP próprio ainda ganharia consistência
  anti-SSRF no fetch.
- **Servo/Blitz/Nova**: já avaliados nas rodadas anteriores
  (pureza, panic sem recuperação, sem ganho medido).

## Auditado e não implementado (hot paths)

Top-20 de alocações/clones mapeado com arquivo:linha; entraram
os itens 7–9 acima. Restam, em ordem de valor: canvas 2D
re-rasterizando cena estática por frame, clone da conversa/
lista de chats por frame sem virtualização, `compute_styles`
O(nós×regras) com clones de declaração, sessão MTProto
reescrevendo JSON a cada mutação, paint do mini-app sem
culling, layout clonando `ComputedStyle`, WebGL parseando JSON
3x/lote, WebAudio alocando por quantum, vídeo de chamada
escalando/clonando o mesmo frame 2–3x, TGS interpretando
`serde_json::Value` por frame renderizado.

## Sair do eframe (2026-12-26)

Runner próprio `crates/app/src/runner.rs` (egui + egui-winit +
egui_glow + glow + glutin/glutin-winit + winit, viewport único),
sem a feature `links` que o eframe ligava incondicionalmente.
`ctx.open_url` é interceptado e aberto via `xdg-open` (desktop;
Android sem intent VIEW fiado, como já era na prática).
Preservados: janela oculta até o 1º frame, contexto GL corrente
durante o `update` (readPixels síncrono do mini app), clear
antes do update, clipboard/IME/cursor/accesskit via egui-winit,
comandos de viewport (Close/Screenshot/Fullscreen) + ações
Screenshot/Cut/Copy/Paste, repaint agendado com descarte de
pedido obsoleto, suspend/resume Android recriando
janela/surface com o estado do app vivo. Não usados pelo app e
não replicados: viewports múltiplos/imediatos, persistência do
eframe (settings/drafts já eram arquivos próprios), ícone
padrão do egui na barra de título.

| Item | Antes (eframe) | Depois (runner próprio) |
|---|---|---|
| Binário desktop x86_64 | 44.022.224 B | 43.481.480 B (−540.744, −1,2%) |
| APK Android arm64 | 37.241.530 B | 35.287.738 B (−1.953.792, −5,2%; inclui sair do `default_fonts` no Android) |
| `.text` | 42.540.369 B | 42.022.017 B |
| Startup `--help` (mediana, mesma sessão) | 4,56 ms | 4,26 ms |
| Testes | 522 | 522 (8 ignored) |

Árvore auditada: `eframe`, `webbrowser`, `url`, `idna` e
ICU 2.4 (`icu_properties 2.4`/`idna_adapter`) fora do
`cargo tree`. Resta ICU 1.5 via Boa (`boa_parser`/`boa_engine`,
normalização JS) — não era do eframe. `cc` segue só como
build-dependency pré-existente do `wayland-backend` (winit),
sem crate C nova; `libc`/glutin são borda de SO/GL.
Screenshot demo (mini app + WebGL) regenerado e conferido
sob Xvfb/llvmpipe com o binário novo.

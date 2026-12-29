<p align="center">
  <img src="assets/logo.png" alt="Telegram Rust" width="160">
</p>

<h1 align="center">Telegram Rust 🦀</h1>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-100%25_puro-orange?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/sem_TDLib-sem_C%2B%2B-blue" alt="Sem TDLib">
  <img src="https://img.shields.io/badge/Arch_Linux-1793D1?logo=archlinux&logoColor=white" alt="Arch Linux">
  <img src="https://img.shields.io/badge/Android_16-3DDC84?logo=android&logoColor=white" alt="Android 16">
  <img src="https://img.shields.io/badge/testes-776_passando-brightgreen" alt="776 testes">
  <img src="https://img.shields.io/github/license/rianprei/telegram-rust" alt="Licença MIT">
  <img src="https://img.shields.io/github/stars/rianprei/telegram-rust?style=flat" alt="Stars">
  <img src="https://img.shields.io/github/forks/rianprei/telegram-rust?style=flat" alt="Forks">
  <img src="https://img.shields.io/github/issues/rianprei/telegram-rust" alt="Issues">
  <img src="https://img.shields.io/github/last-commit/rianprei/telegram-rust" alt="Último commit">
</p>

Cliente Telegram **100% Rust puro**, interface igual à do Telegram
Desktop, para **Arch Linux** e **Android 16**.

- Protocolo **MTProto via [grammers](https://codeberg.org/Lonami/grammers)**
  (Rust puro — sem TDLib/C++, sem webview, sem Electron, sem JS).
- UI nativa **egui**: lista de chats à esquerda (avatar, nome, prévia,
  hora, badge de não lidas, fixados), conversa à direita (bolhas,
  composer embaixo), tema dark `#0e1621`/`#17212b`, acento Night `#5288c1` (claro `#40a7e3`).
  Rodada de fidelidade 2026-12-28: gaveta, settings, info, contatos,
  chamadas, arquivados, busca na conversa, seleção múltipla, mídia/
  voz inline e widgets próprios — auditoria e restante exato em
  `docs/audit-20261228-INDEX.md`, screenshots em `dist/fidelity/`.
  Android: pane único + voltar.
- Sessão persistida em JSON pelo nosso `FileSession` (sem SQLite/C),
  arquivo 0600 em `~/.local/share/telegram-rust/session.json`.
  **Esse arquivo é a sua sessão: trate como senha.**

## O que funciona com conta real

- Login: **QR de verdade** (`auth.exportLoginToken`/`importLoginToken`,
  polling de aceite, refresh ao expirar, migração de DC e 2FA depois do
  QR) ou telefone → código → senha 2FA (tudo no app).
- Lista de chats (usuários, grupos, canais, comunidades), busca local
  e **global** (Enter no campo de busca), não lidas, fixados, prévia,
  hora, **pastas** (abas, Ctrl+1..9), **foto de perfil real** (cache
  em disco; iniciais coloridas sem foto), **online** e **"digitando…"**.
- Histórico (80 mensagens), envio de texto, **responder/citar**,
  **editar** e **excluir** (menu de contexto, botão direito),
  **encaminhar**, **fixar/desfixar** (barra de fixada), **reações**
  (chips + menu rápido), envio de foto/documento pelo caminho do
  arquivo, **stickers recentes** e **GIFs** (painel no composer: busca
  real no @gif oficial com debounce/paginação, thumbs em cache, envio
  como animação), download de
  mídia da conversa.
- **Stickers animados tocando de verdade**, 100% Rust puro:
  **TGS** (Lottie gzipado — parser próprio + raster `tiny-skia`:
  shapes/paths/gradientes/máscaras/trim/repeater/precomp/parenting,
  keyframes com easing) e **WebM** (VP9 + canal alpha — demux EBML
  próprio com BlockAdditional + decoder `rusty_vp9`, sem C/FFI),
  além do estático WebP/PNG. Animam em loop na conversa e no painel
  de recentes, pausam fora da tela, cache de frames em textura com
  teto LRU, arquivos em `~/.local/share/telegram-rust/stickers/`.
- **Recibos de leitura** ✔/✔✔, "editada", visualizações, rascunhos
  por chat (persistidos), notificações do sistema no Linux
  (`notify-send`, com toggle), tema **claro/escuro**, escala de fonte
  85–130%, atalhos estilo Telegram Desktop (Ctrl+K busca, Esc volta,
  ↑ edita a última própria, Shift+Enter quebra linha).
- Updates em tempo real: mensagens, edições, exclusões, reações,
  presença, digitando e recibos chegam sozinhos.
- Abrir `@usuario`, marcar como lido ao abrir, sair da conta.
- **Secret chats (E2E) em Rust puro** — botão 🔒 no cabeçalho de um
  usuário: handshake Diffie-Hellman 2048 bits com primo seguro
  conferido (Miller-Rabin + condição do gerador), MTProto 2.0
  (AES-256-IGE, msg_key SHA-256), camada secreta com seq_no
  validado (gap → resend, replay descartado), **PFS com re-keying**
  (100 mensagens ou 1 semana), timer de autodestruição (TTL),
  recibos de leitura e "digitando…" secretos, excluir p/ os dois,
  limpar histórico, arquivo/foto cifrados com chave de uso único
  (upload em partes, download decifrando local), fingerprint de
  4 emojis + hash p/ conferir fora de banda. Pedido recebido exige
  **consentimento** (nunca auto-aceita). Lista verde com cadeado,
  igual ao oficial. Estado e histórico local ficam num **cofre
  cifrado em disco** (`secret-vault.bin`, AES-256-CTR + HMAC-SHA256,
  chave derivada do seu `api_hash` via PBKDF2, 0600) — chave nunca
  em claro. Implementação própria da documentação pública do
  protocolo, abordagem conferida contra o ferogram-e2e (MIT).
- **Mini apps (Telegram WebApp) em Rust puro** — motor próprio (`crates/miniapp/`): parser HTML + CSS (flex/grid,
  `var(--tg-theme-*)`) + layout + DOM mínimo, JavaScript via
  **Boa** (motor JS em Rust, sem V8/C++/webview) e ponte
  `Telegram.WebApp` por **contrato explícito** (método
  bridge-anything: assinatura, direção, validação e recusas por
  método em `crates/miniapp/docs/WEBAPP-BRIDGE-CONTRACT.md`, com
  teste de evidência por método). Abre pelo botão do menu do bot
  e por botões `web_app` nas mensagens
  (`requestWebView`/`requestSimpleWebView` via MTProto),
  `initData`/`initDataUnsafe`, tema, MainButton/BackButton,
  haptics, `sendData` de volta ao bot, alertas/popups, timers,
  inputs e cliques reais. Sandbox: JS sem rede/filesystem;
  recursos só do mesmo host via HTTPS com tetos. Motor de página:
  canvas 2D, **WebGL1/WebGL2 e WebAssembly** (record/validação próprios,
  replay via glow em FBO, composite no egui), **WebAudio** próprio
  (`AudioContext`, oscilador/buffer/gain/biquad/delay/panner/
  analyser, `decodeAudioData` WAV + symphonia MP3/OGG/FLAC/AAC…,
  `<audio src>`, saída cpal no desktop com ducking durante chamada),
  **WebSocket `wss://`** e **EventSource/SSE `https://`** (TLS
  rustls pinado anti-SSRF, tetos, reconexão SSE), **Web Worker**
  clássico (thread Boa própria, `postMessage` com structured
  clone, timers, `importScripts` same-host), **IndexedDB**
  tier 1+2 cifrado por origem, `structuredClone` com ciclos,
  clipboard real de escrita (`ctx.copy_text`) e
  `navigator.vibrate` honesto (`false` no desktop). Roda mini apps
  simples/médios e jogos canvas/WebGL/WebAudio de escopo
  equivalente (lojas, formulários, catálogos, listas, jogos 2D/3D
  leves).
- **Superfície restante (menu ☰ → Mais recursos)**, TL cru via
  grammers: **enquetes** (ver na bolha com %/votos, votar clicando,
  criar — múltipla/quiz), **bots inline** (`@bot consulta` no
  composer ou painel, resultados clicáveis p/ enviar), **tópicos de
  fórum** (listar, abrir histórico do tópico), **histórias** (listar
  as de contatos/canais), **comentários de canal** (botão direito →
  Comentários, ler e comentar), **privacidade** (foto/online/
  telefone/encaminhamento/chamadas/grupos: todos/contatos/ninguém),
  **sessões ativas** (listar e encerrar dispositivos), **bloquear/
  desbloquear**, **tradução** (botão direito → Traduzir),
  **criar canal/supergrupo/grupo**, **admin** (membros, promover,
  remover, convidar), **agendar mensagem + silenciosa** (ver/apagar
  agendadas) e **múltiplas contas** (sessão separada por conta em
  `session-<id>.json` 0600, trocar/adicionar/remover; a sessão única
  antiga migra como conta "Principal").

## Matriz final (sem parcial declarado)

Fechado e provado por teste/simulação (conta real é o teste do dono):

- **Reply thumb real, transcrição, denúncia e gestão 2FA**
  (2026-12-28): thumb da mídia citada baixa assíncrono com cache
  em disco e placeholder na bolha e no composer (foto/vídeo/
  documento/sticker; thumb stripped expandida p/ JPEG);
  transcrição de voz via `messages.transcribeAudio` com estados
  carregando/parcial/pronta e erro honesto sem Premium (polling
  se pendente); denunciar mensagem no fluxo oficial de etapas
  do servidor (`messages.report`) e chat inteiro com os 10
  motivos oficiais (`account.reportPeer`), sucesso só após
  confirmação; gestão 2FA em Configurações > Privacidade e
  segurança (status, definir/trocar/remover senha e dica, e-mail
  de recuperação) via `account.getPassword`/
  `updatePasswordSettings` com SRP próprio conferido contra o
  vetor do grammers e simulação cliente/servidor. Prova em
  conta real (Premium, troca de senha) é o teste do dono.
- **Emoji inline colorido, proxy e desktop** (2026-12-28):
  emoji custom/premium inline renderiza colorido na bolha
  (atlas próprio, fallback honesto sem Premium); proxy
  **MTProxy/SOCKS5/HTTP** com relay local por DC, teste de
  conexão e persistência; **tray StatusNotifierItem/DBusMenu**
  real (badge de não lidas, mostrar/ocultar/sair, re-registro
  se o painel reiniciar) e **notificação clicável**
  (`org.freedesktop.Notifications`, clique abre a conversa;
  sem servidor, fallback `notify-send` sem clique, declarado).
  Login QR e GIF `@gif` acima já são o caminho real, não demo.
- **Provas reais executadas** (2026-12-28, sem conta de
  terceiro): loopback de chamada com datagramas reais do
  kernel, secret chat cross-check contra implementação Python
  independente, auth key DH contra DC de produção sem conta
  (parede medida: RPC exige `api_id` válido/sessão autorizada),
  APK validado estruturalmente (apksigner/zipalign/símbolos
  API 26) e lógica chamada/secret executando em ARM64 via
  QEMU — detalhe e limites exatos em
  `docs/PROVAS-REAIS-20261228.md`. Interop com cliente oficial
  e APK em aparelho continuam sem prova (exigem 2ª conta/
  aparelho); nada aqui alega o contrário.

- **Tópicos**: composer dedicado dentro do tópico (`top_msg_id` no TL).
- **Histórias**: player completo foto/WebM/MP4 (H.264 puro
  `rusty_h264` + AAC puro `symphonia`, demux MP4 próprio), progresso,
  navegação, pausa, auto-avançar, marcar visto.
- **Agendar**: calendário completo estilo Telegram + silenciosa.
- **Admin**: permissões finas (19 direitos), restrições granulares
  (23 campos), permissões padrão e links de convite
  criar/editar/revogar/apagar/listar.
- **Chamada de vídeo**: VP8/VP9 puros (encode+decode medidos
  realtime), câmera V4L2, grade de tiles, simulcast no grupo, PLI.
- **NAT**: TURN RFC 5766 completo + reflector do Telegram como
  candidates relay no ICE 1:1 (simulação só-via-reflector provada).
- **Mini apps**: canvas 2D, **WebGL1 + WebGL2** (transform
  feedback, MRT, queries, sync objects, samplers, VAO/instancing,
  texturas 3D/array/comprimidas, uniform blocks; `readPixels`/
  `getBufferSubData`/query/`clientWaitSync` **síncronos no mesmo
  turno JS também no egui** — o contexto glow já está current
  durante o `update` e o host compartilha o mesmo FBO do composite
  (guarda EGL/GLX; lote com `texImage` de nó cai p/ assíncrono
  declarado); textura de img/canvas/bitmap e **frame corrente de
  `<video>`** MP4/H.264+AAC puro — `texImage2D`/`drawImage`/pintura
  do elemento com play/pause/seek/rate/loop/eventos, poster só
  antes do load), **WebAssembly** com **JIT Cranelift nativo**
  (Rust puro, tradutor WASM→CLIF próprio em
  `crates/miniapp/src/wasm_translate/` sobre
  `cranelift-frontend`/`codegen` 0.139.1 — o `cranelift-wasm`
  público morreu em 0.112.3 EOL com CVE-2026-115889/115893 sem
  patch; ABI própria sem runtime do wasmtime — wasmtime pronto
  viola a pureza com `cc`/`helpers.c`; cache de código em disco
  por hash do módulo, traps via signal handler, `TG_WASM_JIT=0`
  desliga; caps de tamanho do JIT como defesa em profundidade —
  `br_table` ≤ 65.536 casos, orçamento por função de 100 mil
  unidades, acima disso fallback wasmi: ver
  `docs/CRANELIFT-AUDIT.md` §4)
  e **fallback wasmi** p/ o fora da elegibilidade (imports não-
  função, tabela exportada/importada, memória/global importados,
  funcref/externref em assinatura, custom-page-sizes, imagem de
  código > 96 MiB) sem erro novo; compile/instantiate/streaming,
  SIMD, memory64, imports/exports, **threads-spec** (2026-12-26:
  memória `shared` de verdade sobre mmap com `maximum`
  obrigatório, grow atômico visível em todas as threads, bound
  relido da célula atômica a cada acesso no JIT,
  `memory.atomic.wait32/wait64`/`notify` reais no mesmo registry
  futex da `Atomics` JS — notify JS acorda wait WASM e vice-versa,
  provado nos dois sentidos; `memory.buffer` de memória shared é
  `SharedArrayBuffer` aliasando os mesmos bytes sem cópia, via
  patch vendorizado mínimo do Boa em `vendor/boa_engine/`
  — ver `PATCH-TELEGRAM.md`; clone de SAB e de
  `WebAssembly.Memory` shared via `postMessage` compartilha,
  Worker instancia com memória shared importada e roda em
  paralelo; `crossOriginIsolated=true`, `Atomics.wait` na main
  é `TypeError` e wait WASM na main trapa, no Worker bloqueia
  capado pelo deadline; terminate acorda waits; módulo
  shared/wait/notify é só-nativo — acima dos caps ou
  `TG_WASM_JIT=0` executa no interpretador próprio sobre o
  mesmo `SharedMemory`/futex (Phase 2d), nunca tradução
  single-thread silenciosa; **pthread Emscripten roda no host**
  (Fase 2 2026-12-26: thread OS real por pthread com clone de
  instância JIT, stack/TLS próprios na memória shared,
  mutex/condvar sobre futex, proxy de import JS p/ a main,
  caps/deadline por thread; JS do glue fornecido vence o host;
  fixture real emcc 7.0.5 `-pthread` provada 2026-12-27:
  4×25.000 mutex = 100000 exato + TLS — ver
  `fixtures-real/REPORT.md`);
  medido na mesma sessão
  (`docs/CRANELIFT-BENCH.md`, rodada do tradutor próprio sob
  contenção declarada): compute/memória multiplicando o wasmi
  (fib 3,27 ms vs 24,0 ms; scan 26,8 ms vs 193,9 ms), dispatch
  JS→WASM em paridade (dominado pelo loop Boa), compile frio do
  módulo grande ~631 ms vs ~202 ms do wasmi, ~249 ms com cache
  em disco quente; **exception-handling legado+final e
  `call_ref`/function-references executam no JIT**
  (Fase B 2026-12-26, propagação explícita com caixa RC
  `exnref`, tag por identidade, exceção JS só em `catch_all`
  com identidade preservada, trap/deadline incapturáveis;
  módulo EH acima dos caps ou `TG_WASM_JIT=0` executa no
  interpretador próprio (Phase 2d) — ver
  `docs/CRANELIFT-AUDIT.md` §2d),
  **WasmGC executa no JIT** (struct/array/i31/cast/`br_on_cast`,
  canonicalização estrutural entre módulos, heap arena com cap
  de 128 MiB e trap OOM limpo, stack maps reais do Cranelift
  serializados no cache, coletor mark-sweep com compactação
  copiadora sob fragmentação, heap compartilhado entre pthreads
  da mesma família com stop-the-world cooperativo, opaco JS
  coletável ao soltar a referência — limites exatos em
  `docs/CRANELIFT-AUDIT.md` §7–10; fixtures reais Dart 3.14.5 e
  Kotlin/Wasm 2.5.0 WasmGC rodam completas no engine,
  `fixtures-real/REPORT.md`), backend aarch64 executa sob QEMU
  user (Dart PASS), hardware Android real não provado,
  **WebAudio + `<audio>`** (AudioWorklet, convolver particionado,
  panner/HRTF paramétrico, waveshaper, compressor, IIR,
  splitter/merger, connect-param, media-stream; saída desktop cpal
  e Android AAudio), **WebSocket/SSE/fetch/XHR com cookie jar por
  origem e credentials**, **Worker clássico + module workers**,
  transferable ArrayBuffer/MessagePort/OffscreenCanvas,
  **IndexedDB tier 1+2 + Blob/File** cifrado por origem,
  structuredClone, clipboard leitura/escrita real, fetch grande
  (128 MiB/recurso, spool/cache/paralelo), `@media`, animações CSS,
  **CloudStorage sincronizado** via `invokeCustomMethod`/TL com
  fila offline, Device/SecureStorage com quotas/restore,
  BiometricManager/sensores/vibrate via host Android (desktop
  declara indisponível), SecondaryButton e fullscreen.
  Unity/Godot: módulos single-thread e com memória
  compartilhada/wait/notify, inclusive com exception-handling
  nativo (legado Emscripten/Unity e final), compilam p/ nativo
  (pthread Emscripten no host, Fase 2; pool de workers do glue
  só quando o JS dele é fornecido); jogo realtime pesado ainda depende de
  WebGL2 completo e do sync de heap exposto — limites
  medidos/declarados, não fingidos.
  CloudStorage/cache/fila não persistem restart.
- **UI**: Open Sans embutida, wallpaper desenhado, ripple/frosted
  aproximados ao máximo do egui (blur real exigiria shader),
  ícone por item de menu, gradiente de avatar pela fórmula oficial.
- **Android 16**: APK arm64 assinado (debug) em
  `dist/telegram-rust-android.apk`, provado com aapt2/apksigner;
  receita em `android/README.md`. Não testado em aparelho/emulador.
- Secret chats: sticker e reply oficiais; reação é extensão
  negociada (schema E2E não tem reação) com fallback emoji-reply
  p/ par oficial; só no aparelho que aceitou.
- Chamadas: V2 nativo + **V3 Telegram Web** (gzip+SCTP próprio),
  screencast 1:1 dual câmera+tela (X11; Wayland/portal atrás de
  features, pump PipeWire incompleto), reflector/TURN. Interop
  real Web/SFU/câmera/aparelho ainda exige peer/dispositivo reais.
- Não testado contra conta real na VM de build (login é do dono, no
  app); prova é compilação + testes + simulações + demo.

## Login (api_id / api_hash)

Clientes de terceiros precisam do **seu** app de desenvolvedor:

1. Entre em https://my.telegram.org → *API development tools*.
2. Crie um app qualquer (nome livre) e copie `api_id` e `api_hash`.
3. Abra o Telegram Rust e cole na tela inicial — fica só no seu
   `~/.config/telegram-rust/config.toml` (0600). Ou exporte
   `TG_API_ID` / `TG_API_HASH`.
4. Informe seu telefone, o código que chegar e a senha 2FA se tiver.

Nunca compartilhe código de login, senha 2FA ou o `session.json`.

## Instalar no Arch

Binário pronto (x86_64): baixe de `dist/` e rode.

Ou compile:

```bash
cd packaging/arch && makepkg -si
# ou direto:
cargo build --release -p telegram-rust
./target/release/telegram-rust
```

Dependências de runtime: `libxkbcommon libxkbcommon-x11 wayland libglvnd`.

## Android 16

APK pronto em `dist/telegram-rust-android.apk` (arm64-v8a, API 36,
assinatura debug): `adb install -r dist/telegram-rust-android.apk`.
Receita de build em [`android/README.md`](android/README.md).

## CLI

```
telegram-rust               abre a UI
telegram-rust --demo        UI com dados fictícios (sem login)
TG_DEMO_VIEW=rich|chat|light|modal|menu|forward|secret|call|surface|media|drawer|settings|info|contacts|calls|login|qr|shortcuts|archived|emoji|gif|inline-emoji|search|select telegram-rust --demo
telegram-rust --screenshot <png>  captura a demo (mini app aberto) e fecha
telegram-rust config-check  api_id/api_hash configurados?
telegram-rust --version
```

## Arquitetura

```
crates/core   telegram-core: config, modelo, FileSession, serviço MTProto
              (thread + tokio, canais Command/Event p/ a UI) +
              secret.rs (E2E: DH, AES-IGE, TL interno, cofre cifrado) +
              surface_*.rs (enquetes/inline/tópicos/histórias/
              comentários, privacidade/sessões/bloqueio/tradução/
              criar/admin, agendar/silencioso) + accounts.rs
              (múltiplas contas) + surface_service.rs (comandos TL)
crates/miniapp telegram-miniapp: motor WebApp subset (dom/css/layout/
              bridge Boa/fetch/canvas) + websocket/sse/clipboard +
              structured_clone/indexeddb/worker + webaudio/webgl
              (features webaudio-cpal/webaudio-decode/webgl-glow;
              Android sem cpal) + docs/WEBAPP-BRIDGE-CONTRACT.md
crates/app    telegram-rust: UI egui estilo Telegram Desktop + CLI
              + runner.rs (integração própria egui/glow/winit,
              sem eframe/links/url/idna/ICU 2.4)
              + android_main + player de stickers (sticker_tgs.rs
              Lottie, sticker_webm.rs VP9/alpha, sticker_player.rs
              cache de texturas) + surface_ui.rs (painel Mais
              recursos) + assets/ fixtures demo .tgs/.webm
android/      manifest API 36 + instruções de build do APK
packaging/    PKGBUILD do Arch + .desktop
```

Qualidade: sem `unwrap` em caminho de produção, `cargo clippy
--workspace --all-targets` limpo no nosso código (10 warnings
pré-existentes do Boa vendorizado), `cargo fmt --check` limpo,
776 testes passando no workspace (callmedia 67, calls 41, core 120,
miniapp 332 incl. differential JIT-vs-wasmi, app 105, android 111
reexecutando os do app; ~667 únicos).
Otimização medida (tamanho, memória, hot paths, o que não valeu):
[`docs/OPTIMIZATION.md`](docs/OPTIMIZATION.md).

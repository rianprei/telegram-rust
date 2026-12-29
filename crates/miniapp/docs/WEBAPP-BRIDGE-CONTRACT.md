# Contrato da ponte Telegram.WebApp (miniapp)

Implementação: `crates/miniapp/src/bridge.rs`. Método bridge-anything:
contrato explícito → validação na borda → evidência por teste → salvaguardas.

## Arquitetura

```
página JS ── Telegram.WebApp.* ──► __tg_bridge(json)   [única host function]
                                        │ parse_bridge_message() valida
                                        ▼
                              fila Rc<RefCell<Vec<BridgeAction>>>
                                        │ MiniAppRuntime::take_actions()
                                        ▼
                                     app (core/UI)

app ── MiniAppRuntime::dispatch(BridgeEvent) ──► __tg_dispatch(json)
                                        ▼
                              handlers onEvent + callbacks pendentes
```

- Runtime: **Boa 0.20.0**. Deps do crate: `boa_engine`, `serde_json`,
  `ureq`+`rustls-rustcrypto` (fetch HTTPS Rust puro),
  `chacha20poly1305`+`sha2` (storage local cifrado).
- Sandbox da ponte: só intrinsics ECMAScript + `__tg_bridge`. Sem
  `require`, `process` ou filesystem (evidência:
  `boa_sem_acesso_a_filesystem_ou_rede` — no runtime da ponte isolado
  nem `fetch` existe; fetch/XHR são do motor, ver abaixo).
- Motor (`engine.rs` + `dom_extra.js`): DOM, Canvas 2D, fetch/XHR,
  matchMedia, rAF, observers. Rede só pelo handler que o host injeta
  em `MiniApp::load_with_options` (normalmente
  `MiniAppFetcher::page_request`); sem handler, fetch rejeita e XHR
  dispara `error` — nunca rede escondida. Execução em thread
  trabalhadora (resultado no próximo tick/sync) ou inline com
  `network_blocking` (testes/host síncrono).
- Um `MiniAppRuntime` por mini-app aberta; single-thread (Boa não é `Send`).
- `init_data` é credencial: nunca logada; `Debug` de `WebAppInit` redigido
  (evidência: `debug_redige_init_data`). Não logue `bootstrap_js()`.

## Envelope JS→Rust

`__tg_bridge(JSON.stringify({method, params}))`. Mensagem > 128 KiB,
JSON inválido, `method` ausente/não-string, `params` não-objeto ou método
fora da tabela ⇒ exceção JS (`TypeError` com a razão) e **nada é
enfileirado**. Fila cheia (10 000 ações pendentes) também recusa.

## Métodos JS→Rust (`BridgeAction`)

| JS | Ação | Validação / recusa |
|---|---|---|
| `ready()` | `Ready` | — |
| `expand()` | `Expand` | — |
| `close()` | `Close` | — |
| `sendData(data)` | `SendData(String)` | string ≤ **4096 bytes** (bytes, não chars) |
| `openLink(url, {try_instant_view})` | `OpenLink{url, try_instant_view}` | só `http://`/`https://`, host com ponto (ou localhost), ≤2048 B, sem espaço/controle. `javascript:`/`data:`/`file:` recusados |
| `openTelegramLink(url)` | `OpenTelegramLink{url}` | só `https://t.me/…` ou `tg://…` (`t.me.evil.com` recusado) |
| `showAlert(msg, cb?)` | `ShowAlert{message, callback_id}` | msg ≤256 chars |
| `showConfirm(msg, cb?)` | `ShowConfirm{message, callback_id}` | msg ≤256 chars |
| `showPopup({title?, message, buttons}, cb?)` | `ShowPopup{title, message, buttons, callback_id}` | title ≤64, msg ≤256, 1–3 botões, `type ∈ default/ok/close/cancel/destructive`, default/destructive exige `text` ≤64, `id` ≤64 |
| `HapticFeedback.impactOccurred(style)` | `HapticImpact` | `style ∈ light/medium/heavy/rigid/soft` |
| `HapticFeedback.notificationOccurred(type)` | `HapticNotification` | `type ∈ error/success/warning` |
| `HapticFeedback.selectionChanged()` | `HapticSelectionChanged` | — |
| `MainButton.setText/show/hide/enable/disable/showProgress/hideProgress/setParams` | `SetMainButton(MainButtonState)` (estado completo a cada chamada) | text ≤64 chars, `color`/`text_color` `#rrggbb`, flags booleanas |
| `BackButton.show/hide` | `SetBackButton(BackButtonState)` | flag booleana |
| `setHeaderColor(c)` / `setBackgroundColor(c)` / `setBottomBarColor(c)` | `SetHeaderColor/SetBackgroundColor/SetBottomBarColor` | `#rrggbb` ou `bg_color`/`secondary_bg_color` |
| `enable/disableClosingConfirmation()` | `Enable/DisableClosingConfirmation` | — |
| `enable/disableVerticalSwipes()` | `Enable/DisableVerticalSwipes` | — |
| `requestWriteAccess(cb?)` | `RequestWriteAccess{callback_id}` | — |
| `requestContact(cb?)` | `RequestContact{callback_id}` | — |
| `switchInlineQuery(query, chat_types?)` | `SwitchInlineQuery{query, chat_types}` | query ≤256; chat_types ⊂ `users/bots/groups/channels` |
| `openInvoice(url, cb?)` | `OpenInvoice{url, callback_id}` | https válido (regra openLink + https) |
| `readTextFromClipboard(cb?)` | `ReadTextFromClipboard{callback_id}` | — |
| `SecondaryButton.*` (igual MainButton + `position`) | `SetSecondaryButton(SecondaryButtonState)` | text ≤64, cores `#rrggbb`, `position ∈ left/right/top/bottom` |
| `SettingsButton.show/hide` | `SetSettingsButton` | flag booleana |
| `requestFullscreen()` / `exitFullscreen()` | `RequestFullscreen` / `ExitFullscreen` | motor guarda pedido p/ UI (`take_fullscreen_request`); já/não fullscreen ⇒ evento `fullscreenFailed` |
| `lockOrientation()` / `unlockOrientation()` | `Lock/UnlockOrientation` | estado no motor; desktop não trava de verdade (declarado) |
| `CloudStorage/DeviceStorage/SecureStorage` get/set/remove/keys (+items, clear device/secure) | `Storage{namespace, operation, callback_id}` | chave 1–128 `[A-Za-z0-9_-]`, valor ≤4096 chars, ≤100 chaves/chamada, ≤1024 itens/namespace |
| `BiometricManager/Accelerometer/Gyroscope/DeviceOrientation/LocationManager` | — (stub JS honesto) | `isBiometricAvailable=false`, `authenticate→cb(false)`, sensor `start→cb(false)`, `getLocation→cb(null)`; nunca finge hardware |
| `addToHomeScreen/checkHomeScreenStatus/shareMessage/shareToStory/downloadFile` | — (stub honesto) | callback `false`/`"unsupported"`; `openStory` lança |

Callbacks: o bootstrap atribui `callback_id` (u64 crescente) quando há
função; o app responde despachando o evento correspondente com o mesmo id.
Sem callback ⇒ `callback_id: None`.

## Propriedades JS (leitura, do `WebAppInit`)

`initData`, `initDataUnsafe`, `version`, `platform`, `colorScheme`,
`themeParams` (só campos presentes), `isExpanded`, `viewportHeight`,
`viewportStableHeight`, `headerColor`, `backgroundColor`, `bottomBarColor`,
`isClosingConfirmationEnabled`, `isVerticalSwipesEnabled`,
`MainButton.{...}`, `SecondaryButton.{...,position}`,
`BackButton.isVisible`, `SettingsButton.isVisible`, `isFullscreen`,
`isOrientationLocked`, `safeAreaInset`, `contentSafeAreaInset`
(zeros no desktop), `isVersionAtLeast(v)` — com piso **8.0** (o motor
implementa fullscreen/secondary/storage; página que gateia por versão
vê a verdade do subset). `onEvent/offEvent` e `*.onClick/offClick`
registram handlers locais (não cruzam a ponte).

## Eventos Rust→JS (`BridgeEvent` → `__tg_dispatch`)

| Evento | Efeito JS |
|---|---|
| `MainButtonClicked` / `BackButtonClicked` / `SettingsButtonClicked` | dispara handlers `mainButtonClicked` etc. |
| `ViewportChanged{height, stable_height, is_expanded, is_state_stable}` | atualiza `viewportHeight/viewportStableHeight/isExpanded`; handler recebe `{isStateStable}` |
| `ThemeChanged{color_scheme, theme_params}` | atualiza `colorScheme/themeParams`; dispara `themeChanged` |
| `PopupClosed{callback_id, button_id}` | callback(`button_id`) + handler `popupClosed {button_id}` |
| `ConfirmClosed{callback_id, confirmed}` | callback(`confirmed`) |
| `AlertClosed{callback_id}` | callback() |
| `InvoiceClosed{url, status, callback_id}` | callback(`status`) + handler `invoiceClosed {url, status}` |
| `WriteAccessRequested{callback_id, status}` | callback(`status=="allowed"`) + handler |
| `ContactRequested{callback_id, status}` | callback(`status=="sent"`) + handler |
| `ClipboardTextReceived{callback_id, data}` | callback(`data`) + handler |
| `Activated` / `Deactivated` | handlers homônimos |
| `SecondaryButtonClicked` | handler `secondaryButtonClicked` |
| `FullscreenChanged{is_fullscreen}` / `FullscreenFailed{error}` | atualiza `isFullscreen`; handlers homônimos (`fullscreenFailed` recebe `{error}`) |
| `StorageResult{callback_id,error,values,keys}` | callback `(error, valor)` do storage |
| `SafeAreaChanged/ContentSafeAreaChanged{top,bottom,left,right}` | atualiza insets; handlers homônimos |

## Salvaguardas

- Script da página ≤ 1 MiB por `eval` (`ScriptTooLarge`).
- Toda entrada JS validada em `parse_bridge_message` antes de virar ação;
  tipos errados (ex.: `sendData(42)` via JSON) recusados.
- Sem `unwrap`/`panic` em produção; erros são `BridgeError` ou exceção JS.
- `ThemeParams::validate()` e `color_scheme ∈ light/dark` checados em
  `MiniAppRuntime::new`.
- Limite de execução ligado em `MiniAppRuntime::new`:
  `RuntimeLimits` do Boa com loop ≤ 10M iterações/frame (erro
  `RuntimeLimit` não capturável por `try/catch`), recursão ≤ 512,
  pilha da VM ≤ 10240; microtasks ≤ 100k por drenagem e ≤ 100k
  pendentes (fila própria `BoundedJobQueue` — o Boa não limita
  jobs). `while(true){}`, recursão infinita e `Promise.then`
  recursivo morrem com `BridgeError::Js`, sem congelar o cliente.
  Sem teto de memória total nem de tempo de parede: alocação
  gigante num loop curto ainda pode pesar (ver matriz).

## Motor: Canvas, fetch/XHR, @media, animações

- **Canvas 2D** (`canvas.rs` + JS): `getContext('2d')` completo no
  subset — paths (arc/ellipse/bezier/quadratic/roundRect/Path2D),
  fill nonzero/even-odd, stroke cap/join/dash, rects, texto
  (fill/stroke/measure/align/baseline), `drawImage` (img e canvas),
  transformações (save/restore/translate/scale/rotate/matrix/clip),
  gradientes linear/radial/cônico, pattern de canvas, shadow,
  `globalAlpha`, composite (source-over, destination-out, copy,
  lighter, multiply, screen, darken, lighten, xor), `clearRect`,
  `putImageData`. Rasterizador software próprio (AA 2x) vira textura
  egui; texto/imagem são camadas overlay na ordem. Tetos: 2048px/lado,
  4M pixels, 5000 ops, 20k pontos/op, cena JSON < 2 MiB/frame.
  `getContext('webgl')` devolve `null`; `getImageData`/`toDataURL`
  lançam (leitura síncrona do raster no meio do script não existe
  neste desenho); pattern de `<img>` devolve `null`; texto
  rotacionado sai na posição certa com glifos retos.
- **fetch/XHR** (`fetch.rs` + JS): `fetch` com Promise/Response/
  Headers/AbortController/FormData/Blob/URLSearchParams; XHR async
  (síncrono lança). Só HTTPS; mesmo host livre; outro host só com
  CORS real (preflight quando não-simples, ACAO/ACAM/ACAH conferidos,
  redirect revalidado salto a salto — inclusive página/recurso, que
  não seguem redirect p/ outro host). Sem cookies nunca
  (`withCredentials` é aceito e ignorado, declarado), headers
  proibidos removidos, `set-cookie` nunca chega à página. Tetos:
  corpo 1 MiB, resposta 4 MiB, 200 requisições/sessão, timeout 20s.
  **Wiring do host** (obrigatório p/ funcionar desde o 1º script):
  `MiniApp::load_with_options(html, init, w, resource, LoadOptions {
  network: Some(Box::new(move |req| fetcher.page_request(req)
  .map_err(|e| e.to_string()))), storage: Some(...), ..Default })`.
  Sem isso (caminho atual do `main.rs`, fora desta frente) fetch
  rejeita honestamente e o storage é memória/anexado pela UI.
- **@media** (`css.rs`): largura/altura (min/max/exata), orientação,
  `prefers-color-scheme`, `prefers-reduced-motion`, hover/pointer,
  aspect-ratio, tipos screen/all/print, `not`/`only`, vírgula=OU,
  aninhado. `@supports` p/ propriedades do subset. JS: `matchMedia`
  com listeners `change`, `innerWidth/Height`, evento `resize`.
  Feature desconhecida é falsa.
- **Animações/transições CSS**: `@keyframes` (from/to/%), `animation`
  shorthand+longhands (duração/delay/iterações/direção/fill/timing
  linear/ease*/cubic-bezier/steps/paused), `transition`
  shorthand+longhands sobre opacity/transform/color/background/
  width/height/font-size/border-radius, `transform`
  (translate/scale/rotate/skew/matrix + origin), gradiente linear de
  fundo. Relógio = `MiniApp::tick(now_ms)` (a UI repinta todo frame
  com o mini app aberto); `prefers-reduced-motion` desliga keyframes.
  rAF/`performance.now` no mesmo relógio.
- **Storage**: Cloud/Device/Secure + `localStorage` persistente no
  mesmo arquivo cifrado ChaCha20-Poly1305 quando o host configura
  (`WebAppStorage::open_encrypted`) ou a UI anexa (chave aleatória
  local 0600 ao lado do arquivo). **Diferença declarada**: não
  sincroniza com os servidores do Telegram (sem rota TL exposta no
  core), não aparece em outro dispositivo, SecureStorage não é
  keychain do SO. Sem host/UI: memória da sessão.

## Evidência (testes)

Suíte do crate: **54 testes** (antes: 40). Novos por recurso:
canvas (`fill_rect_gradiente_e_clear`, `stroke_dash_clip_e_evenodd`,
`texto_e_imagem_sao_camadas_na_ordem`, `cena_hostil_e_limitada`),
fetch (`page_request_validacao_e_headers_proibidos`),
@media/animações (`media_queries_largura_altura_orientacao_tema`,
`keyframes_transicao_e_transform`), storage
(`memoria_crud_e_namespaces_isolados`,
`arquivo_cifrado_persiste_e_chave_errada_recusa`), ponte
(`secondary_settings_fullscreen_e_storage_validacao`,
`boa_secondary_storage_e_stubs_honestos`), motor com a página
`assets/teste-recursos.html` exercitando tudo
(`pagina_de_recursos_canvas_storage_secondary_e_fetch`,
`fetch_sem_handler_rejeita_e_xhr_erro`,
`transicao_e_animacao_no_relogio_do_motor`).

## Matriz antes/depois

| Recurso | Antes | Agora |
|---|---|---|
| Canvas 2D | nada | subset amplo acima (raster próprio) |
| fetch/XHR da página | nada | same-host + CORS real, com tetos (host injeta handler) |
| @media | ignorado | largura/altura/orientação/tema/motion + matchMedia JS |
| Animações/transições CSS | nada | keyframes/transition/transform/opacity no relógio do motor |
| CloudStorage | nada | local cifrado (não sincroniza — declarado) |
| Device/SecureStorage | nada | idem, namespaces separados (secure ≠ keychain) |
| SecondaryButton | nada | completo (posição left/right/top/bottom na UI) |
| SettingsButton | só evento | show/hide + clique na UI |
| Fullscreen | nada | request/exit + eventos, via viewport egui |
| BiometricManager/sensores/Location | nada | stub honesto (false/null, sem fingir hardware) |
| WebGL | nada | WebGL1 + subset WebGL2 (VAO/instancing/texStorage/uniforms uint, `#version 300 es`): record no Boa, validação (enums/tetos/ranges) e replay glow em FBO próprio composto no egui; `readPixels` assíncrono (snapshot), sem transform feedback/MRT/queries |
| WebSocket/EventSource | nada | `wss://`/`https://` com TLS pinado anti-SSRF (IP público validado, SNI/cert do host), tetos e reconexão SSE com `Last-Event-ID`; sem cookies (`withCredentials` recusado) |
| Worker | nada | clássico (thread + Boa próprios, structured clone com ciclos, timers, `importScripts` same-host, IndexedDB compartilhado); sem module workers nem transfer |
| IndexedDB | nada | tier 1+2 (keyPath/autoIncrement/índices/IDBKeyRange/cursor snapshot), cifrado por origem com o material do storage; sem Blob/File |
| WebAudio/`<audio>` | nada | grafo próprio (oscillator/buffer/gain/biquad/analyser/panner/delay/automação), saída cpal no desktop com ducking de chamada, decode WAV próprio + symphonia (MP3/Ogg/FLAC/AAC/…); sem AudioWorklet/convolver/HRTF; Android sem cpal (offline) |
| Clipboard/vibrate | fingia | `writeText` real via host (`ctx.copy_text`, Promise só resolve depois); `readText` rejeita `NotSupportedError`; `vibrate` devolve `false` no desktop (sem mapear p/ haptic) |
| Vídeo, `getImageData`/`toDataURL`, Unity/WASM | nada | não suportado, erro/`null` honesto |
| shareMessage/shareToStory/downloadFile/openStory/addToHomeScreen | nada | callback de falha honesto |
| Teto de memória/tempo de parede por script | não existe | continua: loop/recursão/microtask têm teto; alocação gigante ainda pode pesar |
| Validação criptográfica do `initData` | responsabilidade do bot/servidor | idem |

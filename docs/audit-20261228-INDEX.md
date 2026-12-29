# Audit 2026-12-28 — índice e fechamento da rodada de fidelidade

Quatro frentes read-only auditaram a UI contra o Telegram Desktop
oficial e contra clientes concorrentes. Depois vieram as waves de
implementação (Wave 1 core v2 + tema/widgets/ícones, Wave 2A1 UI
principal, Wave 2B media_ui/voz, Wave 2A2 drawer/settings/info/
atalhos/mídia) e esta fase final (deadlock do `search_pill`,
suíte completa, screenshots, dist).

## Contagem encontrada (bruta, por frente)

| Frente | Arquivo | Escopo | Linhas de gap |
|---|---|---|---:|
| A | `audit-20261228-frontA.md` | tela a tela vs oficial | 96 (21 high · 47 med · 28 low) |
| B | `audit-20261228-frontB.md` | interação/animação/comportamento | 72 |
| C | `audit-20261228-frontC.md` | features vs outros clientes | 74 |
| D | `audit-20261228-frontD.md` | inventário de código vs spec | 26 divergências numeradas (+ tabela de vazamentos stock) |
| **Total bruto** | | | **268** |

Método: A declara 96 no resumo; B/C contadas pelas linhas das
tabelas de gap (sem cabeçalhos); D pelas divergências D1–D26.

## Deduplicação entre frentes

As frentes se sobrepõem forte nos mesmos temas — somar 268 como
"268 problemas distintos" seria desonesto. Clusters repetidos em
2–4 frentes: gaveta/menu principal, info/perfil 3ª coluna,
settings, busca na conversa, painel emoji/sticker/GIF, mídia
inline/álbum/documento/link preview, voz (gravar/tocar), entidades
de texto, agrupamento/data/não-lidas/ir-ao-fim na conversa, menu de
contexto da linha, seleção múltipla, arquivados/contatos/chamadas,
atalhos, widgets stock do egui (botão/checkbox/slider/TextEdit),
scrollbar/tooltip/menu sem animação, login/QR, chamada (tokens e
glyphs), secreto (header/botões). Descontada a sobreposição, são
**~110 temas distintos** (estimativa por cluster, não recontagem
linha a linha).

## Fechado nesta rodada (verificado em código + screenshot demo)

Evidência: vistas demo `TG_DEMO_VIEW=rich|chat|light|modal|menu|
forward|secret|call|surface|media|drawer|settings|info|contacts|
calls|login|qr|shortcuts|archived|emoji|search|select` capturadas
em `dist/fidelity/after-*.png` (e `docs/wave2a2-shots/`).

- Tema v2: tokens que faltavam (badge muted/menção, service/date
  pills, reply bars, light button, box/menu, scroll, placeholder,
  active line), widgets próprios (`widgets.rs`: toggle, checkbox
  redondo, radio, slider, campo underline, **search pill h35/raio
  18 com lupa+X**, botões primário/leve/destrutivo, menu/modal/
  toast/tooltip, badges, checks, pílulas, reações, avatar,
  progresso, waveform, documento, link preview, spoiler, scrollbar).
- Deadlock do `search_pill` corrigido na fase final: `has_focus()`
  era chamado dentro do closure de `data_mut` (lock de escrita do
  Context + releitura = trava; RwLock do epaint não é reentrante).
  Agora o foco é lido antes; teste de regressão headless com timeout
  (`search_pill_does_not_deadlock`). Uso religado na busca da lista,
  no `@usuario` da gaveta e na busca de contatos.
- Superfícies que não existiam: gaveta 274 com capa, settings em
  seções, info do chat, contatos, chamadas, arquivados, ajuda de
  atalhos, busca na conversa (Ctrl+F), seleção múltipla, painel
  emoji/stickers/GIF, mídia inline/álbum/voz com waveform e player.
- Conversa: agrupamento, pílulas de data/serviço, barra de
  não-lidas, botão ir-ao-fim com badge, entidades (link/spoiler/
  código/menção), documento e link preview em cartão, reações.
- Android: re-exports da raiz da crate corrigidos (`voice`,
  `widgets`, `media_ui`, `runner` faltavam — `cargo test
  --workspace` e o build do APK quebravam com `crate::widgets`
  não resolvido).

## Restante exato (declarado, sem fingir fechado)

Hooks sem core (a própria tela declara): denunciar mensagem,
compra Premium, upload de foto de perfil, variações de cor do
wallpaper (escolha salva, padrão procedural segue), proxy no
transporte, gerenciar 2FA, adicionar contato, login por QR
(`auth.exportLoginToken`), busca de GIFs, transcrição de voz,
enviar quando online, clique na notificação abrir o chat, sync de
archive settings, excluir conta, registro de chamadas do servidor,
screencast em chamada de grupo, permissão `RECORD_AUDIO` runtime
no Android, sync servidor de CloudStorage/`invokeCustomMethod`
(enfileirado), dispatch `clipboardTextReceived` à página mini app,
biometria no desktop.

Plataforma/visual: tray/StatusNotifier (fechar encerra; Ctrl+W
fecha conversa/minimiza), blur de fundo real (egui sem passe de
pós-processamento — frosted aproximado por camadas), vazamentos
stock restantes concentrados em: header do secreto ("Menu"/timer
via `menu_button`, botões aceitar/recusar/fingerprint), chrome do
mini app (botões ←/Fechar/⚙), downloads de mídia (`small_button`),
abas de pasta no estreito e do painel emoji (`selectable_label`),
"✕ limpar" da busca global.

Provas que só o dono/aparelho fecham: chamada real, secret chat
com par oficial, APK em aparelho Android real, aarch64 em hardware
(QEMU apenas). Limites de engine que seguem: SIMD no interpretador
WASM, heap GC só na família pthread, sem geracional, caps do JIT
como defesa em profundidade.

## Suíte (fase final, rodada real)

`cargo test --workspace`: **690 passed, 0 failed** (10 ignored +
2 doc-tests ignored) — callmedia 66, calls 41 (28+3 sim_p2p+10
sim_v3), core 93, miniapp 328 (308 + 19 adversarial + 1
differential JIT-vs-wasmi), app 78, android 84 (reexecuta os 78 do
app + 6 de plataforma; únicos sem duplicar o android: 612).
`cargo clippy --workspace --all-targets`: limpo no nosso código;
10 warnings pré-existentes do `boa_engine` vendorizado.
`cargo fmt --all -- --check`: limpo.

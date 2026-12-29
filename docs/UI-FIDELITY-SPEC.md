# UI-FIDELITY-SPEC — Telegram Desktop oficial (referência medida)

> Rodada de fidelidade do cliente em `~/workspace/telegram-rust/`. Este documento é só
> especificação de referência visual; nenhum código do projeto foi alterado para produzi-lo.
> Valores extraídos do código-fonte público oficial `telegramdesktop/tdesktop`
> (arquivos `.palette` / `.style`), lidos via mirrors públicos do mesmo fonte quando o
> arquivo oficial é binário (tema Night é um zip `.tdesktop-theme`) ou truncado na busca.
> Nenhum asset proprietário (ícone, sprite, wallpaper, fonte) foi baixado ou copiado —
> só inventário, nomes de token e métricas.

## Como ler

- **Unidade:** px lógicos a 100% de escala de interface (`fsize: 13px` é a base).
  O cliente oficial tem escala de interface (75–300%) e tamanho de fonte do usuário;
  multiplique tudo pelo fator de escala, não redesenhe por breakpoint.
- **Proveniência por valor:**
  - `[SRC]` = valor literal em arquivo de estilo/paleta do tdesktop (mirror público do fonte).
  - `[SRC-ALIAS]` = token definido como alias de outro; hex já resolvido na tabela.
  - `[DERIV]` = aritmética direta sobre valores `[SRC]` (ex.: glifo = botão − 2×posição).
  - `[EST]` = estimativa de screenshot/observação ou fonte secundária; **não** é valor de código.
  - `[ANOM]` = valor presente no arquivo extraído mas visualmente impossível/inconsistente;
    não aplicar sem conferir no cliente vivo (ver §7).
- **Hex com 8 dígitos** = `#RRGGBBAA` (alpha no fim), como no formato `.tdesktop-theme`.
- **Temas cobertos:** **Night** (dark padrão embutido) e **Default/Classic** (claro padrão,
  bolha de saída verde-clara). Day-Blue e Night-Green são variantes de acento dos mesmos
  arquivos e ficam fora do escopo, exceto onde anotado.
- **Acento do usuário:** o tdesktop permite trocar a cor de acento; isso recolore em runtime
  os tokens derivados de `windowBgActive`/`windowActiveTextFg` (colorizer em
  `window/themes/window_themes_embedded.cpp`). A tabela traz o acento de fábrica.

## Fontes (plain-text)

- Paleta clara (Default): `Telegram/lib_ui/ui/colors.palette` —
  https://git.launchpad.net/ubuntu/+source/telegram-desktop/tree/Telegram/lib_ui/ui/colors.palette?h=importer/debian/dsc&id=ac50c9314a3d1d7dc9111917fade8c3de46b9a9c
- Paleta dark (Night, extraída do tema embutido `Telegram/Resources/night.tdesktop-theme`,
  que é zip com `colors.tdesktop-theme` + `background.png`; cópia em texto da mesma paleta):
  https://git.vadyanik.me/vadyanik/nixos/src/commit/24dc35e3df28f4fe748476ecbad0449ef8b4847e/packages/ayugram-theme/night-base.palette
  e o blob oficial do tema: https://git.launchpad.net/ubuntu/+source/telegram-desktop/tree/Telegram/Resources/night.tdesktop-theme?h=importer/debian/dsc&id=ac50c9314a3d1d7dc9111917fade8c3de46b9a9c
- Temas embutidos (Default, Day-Blue, Night, Night-Green) e colorizer:
  `Telegram/SourceFiles/window/themes/window_themes_embedded.cpp`
- Lista de chats: `Telegram/SourceFiles/dialogs/dialogs.style` —
  https://saixydfoqd.fuckingspeedtest.com/zastogram/ZaStoGram_desktop/raw/branch/dev/Telegram/SourceFiles/dialogs/dialogs.style
- Histórico/composer: `Telegram/SourceFiles/history/history.style` —
  https://git.madfire.net/procxx/kepka/raw/commit/6c2a29b83f7fff06e8b0fab653b65e8d46fde2d0/Telegram/SourceFiles/history/history.style
- Bolha: `Telegram/SourceFiles/ui/chat/chat.style` (msgPadding atual) e commit oficial
  https://github.com/telegramdesktop/tdesktop/commit/745ad45d47c2fb5c602ebc98ac1afbe789d2e4d9
- Janela/colunas/top bar/pastas: `Telegram/SourceFiles/window/window.style` —
  https://git.launchpad.net/ubuntu/+source/telegram-desktop/tree/Telegram/SourceFiles/window/window.style?h=importer/debian/dsc&id=ac50c9314a3d1d7dc9111917fade8c3de46b9a9c
- Widgets (menu, scroll, ripple, popup): `Telegram/lib_ui/ui/widgets/widgets.style` /
  `Telegram/SourceFiles/ui/widgets/widgets.style`
- Base (fonte, raios, durações): `Telegram/lib_ui/ui/basic.style`
- Boxes/modais: `Telegram/SourceFiles/boxes/boxes.style`
- Ícones de menu: `Telegram/SourceFiles/ui/menu_icons.style` —
  https://iianajhlkh.zapret.moe/zastogram/ZaStoGram_desktop/raw/branch/dev/Telegram/SourceFiles/ui/menu_icons.style
- Referência de tokens de tema (wiki do projeto):
  https://github-wiki-see.page/m/telegramdesktop/tdesktop/wiki/Theme-Reference

---

## 1. Paleta — dark (Night) × clara (Default)

Todos `[SRC]`/`[SRC-ALIAS]` salvo anotação. "Uso" resume o comentário do próprio arquivo.

### 1.1 Base / janela

| Token | Dark (Night) | Claro (Default) | Uso |
|---|---|---|---|
| `windowBg` | `#17212b` | `#ffffff` | fundo geral / lista / painéis |
| `windowFg` | `#f5f5f5` | `#000000` | texto principal |
| `windowBgOver` | `#232e3c` | `#f1f1f1` | hover genérico, fundo da busca inativa |
| `windowBgRipple` | `#24303d` | `#e5e5e5` | ripple |
| `windowFgOver` | `#e9ecf0` | `#000000` | texto em hover |
| `windowSubTextFg` | `#708499` | `#999999` | texto secundário |
| `windowSubTextFgOver` | `#7c90a4` | `#919191` | secundário em hover |
| `windowBoldFg` | `#e9e8e8` | `#222222` | títulos / nome na lista (claro) |
| `windowBoldFgOver` | `#e9e9e9` | `#222222` | idem, hover |
| `windowBgActive` | `#5288c1` | `#40a7e3` | áreas ativas preenchidas (acento) |
| `windowFgActive` | `#ffffff` | `#ffffff` | texto sobre ativo |
| `windowActiveTextFg` | `#6ab3f3` | `#168acd` | link, online, typing, ação |
| `windowShadowFg` | `#000000` | `#000000` | sombra de janela |
| `windowShadowFgFallback` | `#17212b` | `#f1f1f1` | sombra sem alpha |
| `shadowFg` | `#04080e56` | `#00000018` | sombras internas / divisórias |
| `slideFadeOutBg` | `#0000003c` | `#0000003c` | fade da transição de seção |
| `imageBg` | `#000000` | `#000000` | fundo de imagem |
| `layerBg` | `#0000007f` | `#0000007f` | véu atrás de modal/menu principal |
| fundo da conversa (wallpaper) | `#0e1621` `[EST]` tom base | `#e7ebf0` `[EST]` tom base | é imagem com padrão, não token; ver §7 |

### 1.2 Lista de chats (dialogs)

| Token | Dark | Claro | Uso |
|---|---|---|---|
| `dialogsBg` | `#17212b` | `#ffffff` | fundo da lista |
| `dialogsNameFg` | `#f5f5f5` | `#222222` | nome |
| `dialogsChatIconFg` | `#f5f5f5` | `#222222` | ícone grupo/canal/bot antes do nome |
| `dialogsDateFg` | `#8696a8` | `#999999` | data/hora da linha |
| `dialogsTextFg` | `#7f91a4` | `#999999` | prévia da mensagem |
| `dialogsTextFgService` | `#73b9f5` | `#168acd` | remetente em grupo / tipo de mídia / menção na prévia |
| `dialogsDraftFg` | `#ff525d` | `#dd4b39` | rótulo "Rascunho:" |
| `dialogsVerifiedIconBg` | `#6ab3f3` | `#40a7e3` | selo verificado (estrela) |
| `dialogsVerifiedIconFg` | `#17212b` | `#ffffff` | check do selo |
| `dialogsSendingIconFg` | `#647d96` | `#c1c1c1` | relógio (enviando) |
| `dialogsSentIconFg` | `#72bcfd` | `#5dc452` | check / checks na lista |
| `dialogsUnreadBg` | `#4082bc` | `#40a7e3` | badge não-lidas |
| `dialogsUnreadBgMuted` | `#3e546a` | `#bbbbbb` | badge silenciado |
| `dialogsUnreadFg` | `#ffffff` | `#ffffff` | número do badge |
| `dialogsOnlineBadgeFg` | `#63b6ff` | `#4dc920` | ponto "online" no avatar |
| `dialogsBgOver` | `#202b36` | `#f1f1f1` | hover da linha |
| `dialogsNameFgOver` | `#e9e9e9` | `#222222` | nome em hover |
| `dialogsDateFgOver` | `#8495a9` | `#919191` | data em hover |
| `dialogsTextFgOver` | `#91a3b5` | `#919191` | prévia em hover |
| `dialogsTextFgServiceOver` | `#73b9f5` | `#168acd` | serviço em hover |
| `dialogsUnreadBgOver` | `#4082bc` | `#40a7e3` | badge em hover |
| `dialogsUnreadBgMutedOver` | `#4d5762` | `#bbbbbb` | badge silenciado em hover |
| `dialogsBgActive` | `#2b5278` | `#419fd9` | linha do chat aberto |
| `dialogsNameFgActive` | `#ffffff` | `#ffffff` | nome no chat aberto |
| `dialogsDateFgActive` | `#ffffff` | `#ffffff` | data no chat aberto |
| `dialogsTextFgActive` | `#ffffff` | `#ffffff` | prévia no chat aberto |
| `dialogsTextFgServiceActive` | `#ffffff` | `#ffffff` | serviço no chat aberto |
| `dialogsDraftFgActive` | `#a9caf0` | `#c6e1f7` | rascunho no chat aberto |
| `dialogsVerifiedIconBgActive` | `#ffffff` | `#ffffff` | selo no chat aberto |
| `dialogsVerifiedIconFgActive` | `#2b5278` | `#419fd9` | check do selo no chat aberto |
| `dialogsSendingIconFgActive` | `#ffffff99` | `#ffffff99` | relógio no chat aberto |
| `dialogsSentIconFgActive` | `#ffffff` | `#ffffff` | checks no chat aberto |
| `dialogsUnreadBgActive` | `#ffffff` | `#ffffff` | badge no chat aberto |
| `dialogsUnreadBgMutedActive` | `#7aa3ca` | `#c6e1f7` | badge silenciado no chat aberto |
| `dialogsUnreadFgActive` | `#2a5378` | `#419fd9` | número do badge no chat aberto |
| `dialogsOnlineBadgeFgActive` | `#ffffff` | `#ffffff` | online no chat aberto |
| `dialogsRippleBg` | `#25313d` | `#e5e5e5` | ripple da linha |
| `dialogsRippleBgActive` | `#315a80` | `#2095d0` | ripple no chat aberto |
| `dialogsMenuIconFg` | `#6c7883` | `#a8a8a8` | hambúrguer / cadeado |
| `dialogsMenuIconFgOver` | `#dcdcdc` | `#999999` | idem, hover |
| `dialogsArchiveFg` | — (sem override; cai no claro `#525252`) `[ANOM]` | `#525252` | nome "Arquivados" |
| `searchedBarBg` / `searchedBarFg` | `#202b38` / `#8c98a4` | `#f1f1f1` / `#919191` | barra de resultados de busca |

Notas: menção não-lida usa o mesmo badge de não-lidas (`dialogsUnreadBg/Fg`) com ícone
`@` no lugar do número `[EST]` — não há token `mention*` na paleta. Typing/online no
cabeçalho: `historyStatusFgTyping = historyStatusFgActive = windowActiveTextFg`
(dark `#6ab3f3`, claro `#168acd`) `[SRC-ALIAS]`; status comum
`historyStatusFg = windowSubTextFg`.

### 1.3 Conversa / bolhas (history, msg)

| Token | Dark | Claro | Uso |
|---|---|---|---|
| `topBarBg` | `#17212b` | `#ffffff` | cabeçalho da conversa |
| `msgInBg` | `#182533` | `#ffffff` | bolha recebida |
| `msgInBgSelected` | `#2e70a5` | `#c2dcf2` | bolha recebida selecionada / seleção de texto |
| `msgOutBg` | `#2b5278` | `#effdde` | bolha enviada |
| `msgOutBgSelected` | `#2e70a5` | `#b7dbdb` | bolha enviada selecionada |
| `msgSelectOverlay` | `#3585d44c` | `#358cd44c` | overlay de seleção sobre mídia |
| `msgStickerOverlay` | `#3585d47f` | `#358cd47f` | overlay de sticker selecionado |
| `historyTextInFg` | `#f5f5f5` | `#000000` | texto recebido |
| `historyTextOutFg` | `#e4ecf2` | `#000000` | texto enviado |
| `historyTextInFgSelected` | `#ffffff` | `#000000` | texto recebido selecionado |
| `historyTextOutFgSelected` | `#ffffff` | `#000000` | texto enviado selecionado |
| `historyLinkInFg` | `#70baf5` | `#168acd` | link recebido |
| `historyLinkOutFg` | `#83caff` | `#168acd` | link enviado |
| `historyLinkInFgSelected` / `OutSelected` | `#aadcff` / `#aadcff` | `#168acd` / `#168acd` | link selecionado |
| `msgInServiceFg` | `#71bafa` | `#168acd` | "encaminhado de", nome em reply (recebido) |
| `msgOutServiceFg` | `#90caff` | `#3a8e26` | idem, enviado |
| `msgInDateFg` | `#6d7f8f` | `#a0acb6` | hora na bolha recebida |
| `msgOutDateFg` | `#7da8d3` | `#6cc264` | hora na bolha enviada |
| `historyOutIconFg` | `#6bbfff` | `#5dc452` | check/checks na bolha |
| `historyOutIconFgSelected` | `#ffffff` | `#4da79f` | checks selecionado |
| `historyIconFgInverted` | `#ffffffe5` | `#ffffff` | checks sobre foto |
| `historySendingOutIconFg` | `#70a4d2` | `#98d292` | relógio na bolha enviada |
| `historySendingInIconFg` | `#76838b` | `#a0adb5` | relógio (canal/salvos) |
| `msgInShadow` | `#748ea200` | `#748ea229` | sombra sob bolha recebida |
| `msgOutShadow` | `#00000000` | `#3ac34740` | sombra sob bolha enviada |
| `msgServiceBg` | `#213040d5` | `#517c417f` | pílula de data/serviço (ajustado ao wallpaper) |
| `msgServiceFg` | `#ffffff` | `#ffffff` | texto da pílula |
| `msgServiceBgSelected` | `#2e7ab4` | `#96b38ba2` | pílula selecionada |
| `msgInReplyBarColor` | `#429bdb` | `#37a1de` | barra vertical do reply recebido |
| `msgOutReplyBarColor` | `#65b9f4` | `#5dc452` | barra do reply enviado |
| `msgInMonoFg` | `#5a8cb7` | `#4e7391` | código inline recebido |
| `msgOutMonoFg` | `#aed1f3` | `#469165` | código inline enviado |
| `msgDateImgBg` | `#00000054` | `#00000054` | pílula de hora sobre foto |
| `msgDateImgFg` | `#fffffff2` | `#ffffff` | hora sobre foto |
| `historyUnreadBarBg` | `#182433` | `#fcfbfa` | barra "mensagens não lidas" |
| `historyUnreadBarFg` | `#ffffff` | `#538bb4` | texto da barra |
| `historyForwardChooseBg` | `#0000004c` | `#0000004c` | véu "escolher destinatário" |
| `msgFileInBg` | `#3f96d0` | `#40a7e3` | círculo download (arquivo recebido) |
| `msgFileInBgOver` | `#489ed7` | `#4eade3` | idem, hover |
| `msgFileOutBg` | `#4c9ce2` | `#78c67f` | círculo download (enviado) |
| `msgFileOutBgOver` | `#54a4e9` | `#6bc272` | idem, hover |
| `historyFileInIconFg` | `#ffffff` | `#ffffff` (via `msgInBg`) | seta no círculo recebido |
| `historyFileOutIconFg` | `#ffffff` | `#effdde` (via `msgOutBg`) | seta no círculo enviado |
| `msgFileThumbLinkInFg` | `#6ab2f2` | `#168acd` | "baixar/abrir" com thumbnail (recebido) |
| `msgFileThumbLinkOutFg` | `#6c9ecf` | `#5eba5b` | idem, enviado |
| `msgWaveformInActive` | `#549cd7` | `#40a7e3` | waveform voz recebida (tocado) |
| `msgWaveformInInactive` | `#3a4d61` | `#d4dee6` | waveform recebida (restante) |
| `msgWaveformOutActive` | `#62b2fd` | `#78c67f` | waveform enviada (tocado) |
| `msgWaveformOutInactive` | `#4b7fb3` | `#b3e2b4` | waveform enviada (restante) |
| `msgBotKbOverBgAdd` | `#80b1db0f` | `#ffffff20` | hover de botão inline de bot |
| `msgBotKbRippleBg` | `#92c0e50b` | `#00000020` | ripple de botão inline |
| `historyCallArrowInFg` | `#5093d6` | `#2ab32a` | seta chamada recebida |
| `historyCallArrowMissedInFg` | `#ed5050` | `#dd5b4a` | chamada perdida |
| `historyCallArrowOutFg` | `#ffffff` | `#2ab32a` | chamada feita |
| `historyToDownBg` | `#1d2b3a` | `#ffffff` | botão "ir ao fim" |
| `historyToDownBgOver` | `#243446` | `#f1f1f1` | idem, hover |
| `historyToDownBgRipple` | `#2b3c4f` | `#e5e5e5` | idem, ripple |
| `historyToDownFg` | `#adb4ba` | `#a8a8a8` | seta do botão |
| `historyToDownShadow` | `#00000040` | `#00000040` | sombra do botão |

Cores de arquivo por tipo (`msgFile1..4Bg`, quadrado sem thumbnail):
dark `#3e7eba` / `#3ea34a` / `#d6454c` / `#d99546`;
claro `#72b1df` / `#61b96e` / `#e47272` / `#efc274` (azul/verde/vermelho/amarelo) `[SRC]`.

### 1.4 Composer, inputs, busca

Não existe token `inputBg`; os fundos são estes:

| Token | Dark | Claro | Uso |
|---|---|---|---|
| `historyComposeAreaBg` | `#17212b` | `#ffffff` | fundo do composer (barra inteira) |
| `historyComposeAreaFg` | `#f5f5f5` | `#000000` | texto digitado |
| `historyComposeAreaFgService` | `#6d7f8f` | `#a0acb6` | texto de serviço no reply |
| `historyComposeIconFg` | `#6c7883` | `#a8a8a8` | emoji/anexo/bot no composer |
| `historyComposeIconFgOver` | `#dcdcdc` | `#999999` | idem, hover |
| `historySendIconFg` | `#5288c1` | `#40a7e3` | avião de enviar (= `windowBgActive`) |
| `historySendIconFgOver` | `#5288c1` | `#40a7e3` | enviar em hover (não muda) |
| `historyPinnedBg` | `#1b2734` | `#ffffff` | barra de mensagem fixada |
| `historyReplyBg` | `#17212b` | `#ffffff` | barra reply/forward/edição |
| `historyReplyIconFg` | `#5288c1` | `#40a7e3` | ícone reply/forward/edit da barra |
| `historyReplyCancelFg` | `#737e87` | `#a8a8a8` | X de cancelar reply |
| `historyComposeButtonBg` | `#17212b` | `#ffffff` | botão "entrar/silenciar/desbloquear" |
| `historyComposeButtonBgOver` | `#1c2835` | `#f1f1f1` | idem, hover |
| `placeholderFg` | `#6d7883` | `#999999` | placeholder sem foco |
| `placeholderFgActive` | `#4f5b67` | `#aaaaaa` | placeholder com foco |
| `filterInputInactiveBg` | `#242f3d` | `#f1f1f1` | busca da lista, inativa |
| `filterInputActiveBg` | `#242f3d` | `#ffffff` | busca da lista, ativa |
| `filterInputBorderFg` | `#242f3d` | `#54c3f3` | borda da busca focada |
| `inputBorderFg` | `#313c49` | `#e0e0e0` | borda inferior de input genérico |
| `activeLineFg` | `#6396cb` | `#37a1de` | linha ativa de input focado |
| `activeLineFgError` | `#ef5959` | `#e48383` | linha de erro |
| `checkboxFg` | `#4f6276` | `#b3b3b3` | checkbox desmarcado / ícone de categoria emoji |
| `sliderBgInactive` / `sliderBgActive` | `#364554` / `#4a81bc` | `#e1eaef` / `#40a7e3` | slider |
| `emojiPanBg` | `#17212b` | `#ffffff` | painel emoji/stickers |
| `emojiPanCategories` | `#17212b` | `#f7f7f7` | faixa de categorias |
| `emojiPanHeaderFg` | `#7c8d9e` | `#999999` | título de seção do painel |
| `emojiPanHeaderBg` | `#fffffff2` `[ANOM]` | `#fffffff2` | fundo do título de seção |
| `emojiIconFg` / `emojiIconFgActive` | `#6c7883` / `#51a0e5` | `#b3b3b3` / `#40a7e3` | categoria emoji |
| `stickerPreviewBg` | `#000000b0` | `#ffffffb0` | preview de sticker ao segurar |

### 1.5 Menu, modal (box), botões, tooltip, toast

| Token | Dark | Claro | Uso |
|---|---|---|---|
| `menuBg` | `#17212b` | `#ffffff` | menu popup/contexto |
| `menuBgOver` | `#ffffff` `[ANOM]` → usar `#232e3c` | `#f1f1f1` | item em hover |
| `menuBgRipple` | `#1f2934` | `#e5e5e5` | ripple do item |
| `menuIconFg` | `#6c7883` | `#a8a8a8` | ícone do item |
| `menuIconFgOver` | `#dcdcdc` | `#999999` | ícone em hover |
| `menuSubmenuArrowFg` | `#637c95` | `#373737` | seta de submenu |
| `menuFgDisabled` | `#3d4e5c` | `#cccccc` | item desabilitado |
| `menuSeparatorFg` | `#232f39` | `#f1f1f1` | separador |
| `boxBg` | `#17212b` | `#ffffff` | modal |
| `boxTextFg` | `#f5f5f5` | `#000000` | texto do modal |
| `boxTitleFg` | `#ebebeb` | `#404040` | título do modal |
| `boxTitleAdditionalFg` | `#6d7f8f` | `#808080` | texto adicional do título |
| `boxSearchBg` | `#17212b` | `#ffffff` | busca dentro de modal |
| `boxTextFgGood` | `#5598db` | `#4ab44a` | validação ok |
| `boxTextFgError` | `#dc3d3d` | `#d84d4d` | validação erro |
| `contactsBg` / `contactsBgOver` | `#17212b` / `#1f2c39` | `#ffffff` / `#f1f1f1` | linha em modal de contatos |
| `contactsStatusFg` | `#677a8b` | `#999999` | "visto por último" em lista |
| `contactsStatusFgOnline` | `#559be0` | `#168acd` | online em lista |
| `activeButtonBg` | `#2f6ea5` | `#40a7e3` | botão primário |
| `activeButtonBgOver` | `#3476ab` | `#39a5db` | primário hover |
| `activeButtonBgRipple` | `#3b7cb1` | `#2095d0` | primário ripple |
| `activeButtonFg` | `#ffffff` | `#ffffff` | texto primário |
| `activeButtonSecondaryFg` | `#9abfe7` | `#cceeff` | texto secundário do primário |
| `lightButtonBg` | `#17212b` | `#ffffff` | botão leve (em modal) |
| `lightButtonBgOver` | `#1d2a39` | `#e3f1fa` | leve hover |
| `lightButtonBgRipple` | `#223143` | `#c9e4f6` | leve ripple |
| `lightButtonFg` | `#6ab2f2` | `#168acd` | texto do botão leve |
| `attentionButtonFg` | `#ec3942` | `#d14e4e` | ação destrutiva |
| `attentionButtonBgOver` | `#592a2a64` | `#fcdfde` | destrutiva hover |
| `outlineButtonBgOver` | `#202b37` | — | botão outline hover (dark) |
| `outlineButtonOutlineFg` | `#3983c3` | — | borda esquerda do outline (dark) |
| `tooltipBg` / `tooltipFg` / `tooltipBorderFg` | `#16222d` / `#d4e0ea` / `#16222d` | `#eef2f5` / `#5d6c80` / `#c9d1db` | tooltip |
| `toastBg` / `toastFg` | `#000000b2` / `#ffffff` | `#000000b2` / `#ffffff` | toast |
| `reportSpamBg` / `reportSpamFg` | `#363c42` / `#f5f5f5` | `#fffffff2` / `#000000` | painel reportar spam |
| `mainMenuBg` | `#17212b` | `#ffffff` | menu principal (gaveta) |
| `mainMenuCoverBg` | `#276899` | `#419fd9` | capa do menu principal |
| `mainMenuCoverFg` | `#ffffff` | `#ffffff` | texto da capa |
| `mainMenuCloudBg` | `#185680` | `#2785bf` | botão nuvem (salvos) na capa |
| `cancelIconFg` / `Over` | `#737e87` / `#dcdcdc` | `#a8a8a8` / `#999999` | X de fechar |
| `smallCloseIconFg` / `Over` | `#55616c` / `#a3a3a3` | `#c7c7c7` / `#a3a3a3` | X pequeno |
| `radialBg` / `radialFg` | `#00000056` / `#ffffff` | `#00000056` / `#ffffff` | loader radial |
| `botKbBg` / `botKbDownBg` | `#242f3d` / `#2d3a49` | `#f1f1f1` / `#e5e5e5` | teclado de bot |

### 1.6 Sidebar de pastas, título da janela, scroll

| Token | Dark | Claro | Uso |
|---|---|---|---|
| `sideBarBg` | `#0e1621` | `#293a4c` | trilho de pastas (note: claro também é escuro) |
| `sideBarBgActive` | `#25303e` | `#17212b` | pasta selecionada |
| `sideBarBgRipple` | `#1e2733` | `#1e2b38` | ripple da pasta |
| `sideBarTextFg` | `#768c9e` | `#8897a6` | rótulo da pasta |
| `sideBarTextFgActive` | `#64b9fa` | `#64b9fa` | rótulo ativo |
| `sideBarIconFg` | `#768c9e` | `#8393a3` | ícone da pasta |
| `sideBarIconFgActive` | `#5eb5f7` | `#5eb5f7` | ícone ativo |
| `sideBarBadgeBg` | `#5eb5f7` | `#5eb5f7` | badge da pasta |
| `sideBarBadgeBgMuted` | `#768c9e` | `#8393a3` | badge silenciado da pasta |
| `sideBarBadgeFg` | `#ffffff` (alias claro) | `#ffffff` | número do badge da pasta |
| `titleBg` | `#1f2936` | `#f1f1f1` | barra de título custom (inativa) |
| `titleBgActive` | `#242f3d` | `#f1f1f1` | barra de título ativa |
| `titleFg` / `titleFgActive` | `#6a7680` / `#91a3b3` | `#acacac` / `#3e3c3e` | texto do título (macOS) |
| `titleButtonFg` / `Over` | `#576673` / `#e0e0e0` | `#ababab` / `#9a9a9a` | min/max |
| `titleButtonCloseBgOver` | `#e92539` | `#e81123` | fechar em hover |
| `scrollBarBg` | `#ffffff53` | `#00000053` | thumb (lista) |
| `scrollBarBgOver` | `#ffffff7a` | `#0000007a` | thumb hover |
| `scrollBg` | `#ffffff1a` | `#0000001a` | trilho |
| `scrollBgOver` | `#ffffff2c` | `#0000002c` | trilho hover |
| `historyScrollBarBg` | `#7f84897a` | `#517c417a` | thumb na conversa (ajustado ao wallpaper) |
| `historyScrollBarBgOver` | `#64686cbc` | `#517c41bc` | idem, hover |
| `historyScrollBg` | `#565a5e4c` | `#517c414c` | trilho na conversa |
| `historyScrollBgOver` | `#5a5d616b` | `#517c416b` | idem, hover |
| `trayCounterBg` / `Mute` / `Fg` | `#f23c34` / `#888888` / `#ffffff` | idem | badge na bandeja |

### 1.7 Cores de participante (nome em grupo + avatar de iniciais)

`historyPeer1..8NameFg` / `historyPeer1..8UserpicBg` (+ `UserpicBg2`, segundo tom do
gradiente do avatar). Iniciais: `historyPeerUserpicFg = #ffffff` nos dois temas.
Salvos usa o tom 4; arquivados usa `dialogsUnreadBgMuted`.

| # | Nome dark | Avatar dark (bg / bg2) | Nome claro | Avatar claro |
|---|---|---|---|---|
| 1 vermelho | `#fb6169` | `#ff845e` / `#d45246` | `#c03d33` | `#e17076` |
| 2 verde | `#85de85` | `#9ad164` / `#46ba43` | `#4fad2d` | `#7bc862` |
| 3 amarelo | `#f3bc5c` | `#e5ca77` / `#e5ca77` | `#d09306` | `#e5ca77` |
| 4 azul | `#65bdf3` | `#5caffa` / `#408acf` | `#168acd` | `#65aadd` |
| 5 roxo | `#b48bf2` | `#b694f9` / `#6c61df` | `#8544d6` | `#a695e7` |
| 6 rosa | `#ff5694` | `#ff8aac` / `#d95574` | `#cd4073` | `#ee7aae` |
| 7 mar | `#62d4e3` | `#5bcbe3` / `#359ad4` | `#2996ad` | `#6ec9cb` |
| 8 laranja | `#faa357` | `#febb5b` / `#f68136` | `#ce671b` | `#faa774` |

### 1.8 Chamadas / mídia (secundário)

`callBg` dark `#14191ff5`, claro `#26282cf2`; `callNameFg #ffffff`;
`callStatusFg #aaabac`; `callAnswerBg` dark `#488fc9`, claro `#64c15b`;
`callHangupBg` dark `#cc4646`, claro `#d75a5a`; `callBarBg` dark `#366693`,
claro `#419fd9`; `callBarBgMuted` dark `#35495d`, claro `#8f8f8f`;
`mediaviewBg #222222eb`; `mediaviewMenuBg #383838`, `Over #505050`, `Ripple #676767`;
`youtubePlayIconBg #e83131c8`; `videoPlayIconBg #0000007f`;
`mediaPlayerActiveFg` = `windowBgActive`; `notificationBg` = `windowBg`. `[SRC]`

---

## 2. Métricas

Tudo `[SRC]` salvo anotação. Margens no formato `(esq, topo, dir, base)`.

### 2.1 Janela e colunas

| Item | Valor | Token |
|---|---|---|
| Janela padrão / mínima | 800×600 / 380×480 | `windowDefaultWidth/Height`, `windowMinWidth/Height` |
| Lista de chats: mínima / máxima | **260 / 540** | `columnMinimalWidthLeft`, `columnMaximalWidthLeft` |
| Lista: largura padrão | razão **5/14 ≈ 35,7%** da largura do corpo, clamp 260–540 (ex.: corpo 1024 → ≈366; corpo 800 → ≈286) | `kDefaultDialogsWidthRatio` `[DERIV]` |
| Conversa: mínima / desejada | 380 / 512 | `columnMinimalWidthMain`, `columnDesiredWidthMain` |
| 3ª coluna (perfil): mínima / máxima | 292 / 392 | `columnMinimalWidthThird`, `columnMaximalWidthThird` |
| Trilho de pastas | **72** de largura | `windowFiltersWidth` |
| Botão de pasta | altura mín. **62**, rótulo topo 40, ícone topo 6, fonte 11 semibold, badge altura 17 fonte 12 semibold, badge stroke 2 | `windowFiltersButton` |
| Menu principal (gaveta) | largura **274**, capa 134, avatar 48 em (24,20), nome topo 84, status topo 102, item padding (76,13,28,13), ícone em (26,8) | `mainMenu*` |
| Largura "wide" adaptativa | 880 | `adaptiveChatWideWidth` |
| Barra de título custom (Win) | altura 21, botões 24×21 (fechar 25×21) | `titleHeight`, `titleButton*` |
| Notificação custom | 320 de largura, altura mín. 80, foto 62 em (9,9) | `notify*` |

Coluna estreita (só avatares): largura = padding + foto + padding da linha
(10+46+10 = **66**) `[DERIV]` de `dialogsSmallColumnWidth()`.

### 2.2 Lista de chats

| Item | Valor | Token |
|---|---|---|
| Altura da linha | **62** (com tag 72; fórum 80; fórum+tag 96) | `dialogsRowHeight`, `tagged/forumDialogRow` |
| Padding da linha | (10, 8, 10, 8) | `defaultDialogRow.padding` |
| Avatar | **⌀46**, em (10,8) | `photoSize` |
| Nome | esquerda 68, topo 10, fonte semibold 13 | `nameLeft/nameTop`, `semiboldFont` |
| Prévia | esquerda 68, topo 34, fonte 13 | `textLeft/textTop`, `dialogsTextFont = normalFont` |
| Data | fonte 13, respiro 5 antes dela | `dialogsDateFont`, `dialogsDateSkip` |
| Badge não-lidas | altura **19**, padding horizontal 5, fonte **12 bold**, raio = 19/2 (pílula) `[DERIV]` | `dialogsUnreadHeight/Padding/Font` |
| Ponto online | ⌀10, stroke 2 (anel da cor do fundo) | `dialogsOnlineBadgeSize/Stroke` |
| Barra de busca | altura mín. **35**, raio **18**, texto margens (12,8,30,5), borda 3 / ativa 2 | `dialogsFilter` |
| Botão hambúrguer | 40×40, ripple ⌀40 | `dialogsMenuToggle` |
| Barra "importante" (update etc.) | altura 37 | `dialogsImportantBarHeight` |
| Largura mínima do texto da linha | 150 | `dialogsTextWidthMin` |
| Selo scam/fake | fonte 9 semibold, raio 2, padding (2,0,2,0) | `dialogsScam*` |

### 2.3 Cabeçalho da conversa (top bar)

| Item | Valor | Token |
|---|---|---|
| Altura | **54** | `topBarHeight` |
| Avatar | ⌀42 dentro de botão 54×54 | `topBarInfoButton` |
| Nome / status | semibold 13 / normal 13 `[EST]` (tokens de fonte base) | `semiboldFont` / `normalFont` |
| Busca / telefone | botão 40×54, ícone em (11,19) → glifo ≈18 `[DERIV]` | `topBarSearch`, `topBarCall` |
| Menu ⋮ | botão 44×54, ícone em (16,17) | `topBarMenuToggle` |
| Respiros | ação 10, telefone 4, padding seta (39,8,17,8) | `topBarActionSkip/CallSkip/ArrowPadding` |
| Barra de fixada | fundo `historyPinnedBg`; altura não localizada em `.style` — usar 49 como a barra de reply `[EST]` | `historyPinnedBg`, `historyReplyHeight` |

### 2.4 Bolhas e histórico

| Item | Valor | Token |
|---|---|---|
| Largura máx. da bolha | **430** | `msgMaxWidth` |
| Largura mín. (conteúdo) | **160** (antes 190) | `msgMinWidth` |
| Padding interno | **(11, 8, 11, 8)** desde v4.11.1 (antes 13,7,13,8) | `msgPadding` |
| Margem externa | (16, 6, 56, 2) — 56 é o lado oposto (respiro p/ avatar/tempo) | `msgMargin` |
| Mensagem agrupada | topo 0 (antes 1) | `msgMarginTopAttached` |
| Raio dos cantos | **6**, canto do rabo reto + rabo (tail) na última do grupo | `historyMessageRadius = roundRadiusLarge` |
| Sombra sob a bolha | 2 de altura, cor `msgIn/OutShadow` | `msgShadow` |
| Avatar no grupo | ⌀33, respiro 40, esquerda 14 | `msgPhotoSize/Skip`, `historyPhotoLeft` |
| Pílula de data/serviço | padding (12,3,12,4), fonte semibold 13, raio pílula `[DERIV]` | `msgServicePadding`, `msgServiceFont` |
| Hora na bolha | fonte 13 (token; visualmente menor por escala) | `msgDateFont` |
| Espaço p/ check+hora | 24 | `historySendStateSpace` |
| Barra "não lidas" | altura 32, margem 8, fonte semibold | `historyUnreadBar*` |
| Mídia | máx. 430, foto mín. 100, sticker máx. 228–256 (varia por versão), GIF 320, vídeo-redondo 240 | `maxMediaSize` etc. |
| Arquivo | círculo ⌀44, padding (14,12,11,12), largura mín. 268; com thumbnail 72, padding (10,10,14,10) | `msgFileSize/Padding/MinWidth/Thumb*` |
| Waveform de voz | barra 2, respiro 1, altura 2–20 | `msgWaveform*` |
| Botão inline de bot | altura 36, margem 5, padding 10, raio 6 (`dateRadius`) | `msgBotKbButton` |
| Link preview | barra 2 à esquerda em 10, foto 100 | `webPage*` |
| Padding inferior do histórico | 8 | `historyPaddingBottom` |
| Botão "ir ao fim" | 52×62, ripple ⌀42 em (5,15), badge ⌀22, aparece após 480 de scroll | `historyToDown*` |

### 2.5 Composer

| Item | Valor | Token |
|---|---|---|
| Altura da barra (1 linha) | **46** | `historySendSize` |
| Campo de texto | altura mín. 36, máx. da área 224, fonte 13 (`msgFont`), placeholder margens (7,5,7,5) | `historyComposeField*` |
| Botões emoji/anexo/mic/enviar | **46×46**, ripple ⌀40 em (3,3), ícone em (11,11) → glifo **24** `[DERIV]` | `historyAttach`, `historySendIconPosition` |
| Respiro do enviar | padding 9, direita 2 | `historySendPadding/Right` |
| Barra reply/forward/edição | altura **49**, ícone em (13,13), cancelar 49×49 ripple ⌀40 | `historyReplyHeight/IconPosition/Cancel` |
| Botão largo (entrar/silenciar) | altura 46, fonte semibold, texto topo 14 | `historyComposeButton` |
| Ordem visual | emoji · campo · anexo · mic/enviar (mic vira enviar com texto) `[EST]` observação | — |

### 2.6 Menu, modal, scroll, raios

| Item | Valor | Token |
|---|---|---|
| Menu popup | largura mín. 180, máx. 300; item padding (17,8,17,7) sem ícone; separador 1 com padding (0,5,0,5); padding de scroll (0,8,0,8) | `defaultMenu`, `defaultPopupMenu` |
| Item de menu com ícone | ícone canvas 24, texto deslocado ≈48 `[EST]` (menu principal usa padding esq. 76) | `menu_icons.style`, `mainMenu` |
| Raio do menu | sem token explícito localizado; usar **6** `[EST]` | `roundRadiusLarge` |
| Sombra do menu | `defaultRoundShadow`, extend (3,2,3,4), fallback `windowShadowFgFallback` | `widgets.style` |
| Modal (box) | raio **3**, título altura 56 em (23,20), fonte do título 17 semibold, largura 320 (larga 364), sombra extend (10,10,10,10) | `boxRadius/Title*/Width`, `boxRoundShadow` |
| Botão de modal | altura 36, fonte 14 semibold | `defaultBoxButton`, `boxFontSize` |
| Véu do modal | `layerBg #0000007f` | paleta |
| Scroll padrão | largura 10, raio 2, deltax 3, thumb mín. 20 | `defaultScrollArea` |
| Scroll da conversa | largura **12**, raio 3, deltax 3 | `historyScroll` |
| Scroll sólido (modal) | largura 14, deltax 5 | `defaultSolidScroll` |
| Raios base | grande **6**, pequeno 3, data 6, botão 3 | `roundRadiusLarge/Small`, `dateRadius`, `buttonRadius` |
| Emoji inline | 18, padding 1 | `emojiSize/Padding` |

### 2.7 Tipografia

| Item | Valor |
|---|---|
| Família | **Open Sans** (Regular/Italic) + **Open Sans Semibold** embutidas (`:/gui/fonts/OpenSans-*.ttf`); fallback Segoe UI no Windows se a embutida falhar `[SRC]` |
| Base | `fsize 13` → `normalFont` 13, `semiboldFont` 13 semibold `[SRC]` |
| Nome na lista / cabeçalho / nome em grupo / serviço | semibold 13 |
| Prévia, data da lista, mensagem, composer, status | normal 13 (data da lista e hora da bolha têm token próprio, também 13) |
| Badge não-lidas | 12 bold |
| Pasta (trilho) | 11 semibold; badge da pasta 12 semibold |
| Modal | texto 14, botão 14 semibold, título 17 semibold |
| Menu | normal 13 (menu principal: semibold 13) |
| Toast / forward-choose | 16 |

---

## 3. Inventário de ícones da UI principal

Só inventário e métrica — **não** baixar/copiar os sprites. "Glifo" é o canvas do desenho;
botão é a área clicável. Ícones de menu têm canvas **24×24** (evidência: variantes
`-24x24` em `menu_icons.style`) `[DERIV]`; os demais glifos derivados de
`iconPosition` são `[DERIV]` e os marcados `[EST]` são observação de screenshot.

| Ícone | Onde | Token/asset (nome) | Botão | Glifo |
|---|---|---|---|---|
| Hambúrguer | topo da lista | `dialogs/dialogs_menu` | 40×40 | ≈20 `[EST]` |
| Cadeado (passcode) | topo da lista | `dialogs/dialogs_lock` / `dialogs_unlock` | 40×40 | ≈20 `[EST]` |
| Busca (lupa) | cabeçalho | `title_search` | 40×54 | ≈18 `[DERIV]` |
| Busca (menu) | menus | `menu/search` | item de menu | 24 |
| Telefone | cabeçalho | `add_contact_phone` | 40×54 | ≈18 `[DERIV]` |
| Telefone (menu) | menus/chamadas | `menu/phone`, `menu_calls` | item / bolha | 24 |
| Menu ⋮ | cabeçalho | `title_menu_dots` | 44×54 | ≈12×20 `[EST]` |
| Voltar | cabeçalho 1 coluna | `title_back` | — | ≈18 `[EST]` |
| Emoji | composer | `send_control_emoji` | 46×46 | 24 `[EST]` |
| Anexo (clipe) | composer | `send_control_attach` | 46×46 | 24 `[DERIV]` |
| Mic (gravar) | composer | `send_control_record` | 46×46 | 24 `[DERIV]` |
| Enviar (avião) | composer | `send_control_send` | 46×46 | 24 `[DERIV]` |
| Salvar edição | composer | `send_control_save` | 46×46 | 24 `[EST]` |
| Agendar / silencioso / teclado bot | composer | `send_control_schedule`, `send_control_silent_on/off`, `send_control_bot_keyboard` | 46×46 | 24 `[EST]` |
| Pin (linha da lista) | lista | `dialogs_pinned` | — | ≈16 `[EST]` |
| Pin/unpin (menu) | menus | `menu/pin`, `menu/unpin` | item | 24 |
| Mute/unmute | menus | `menu/mute`, `menu/unmute`, `menu/mute_for`, `menu/silent` | item | 24 |
| Verificado | lista/cabeçalho | `dialogs_verified_star` + `dialogs_verified_check` em (4,2)/(7,7) | — | ≈16 composto `[EST]` |
| Check / checks | lista e bolha | `dialogs_sent`, `dialogs_received`, `history_sent`, `history_received` | — | ≈14×10 `[EST]`; espaço reservado 24 `[SRC]` |
| Relógio (enviando) | lista e bolha | `dialogs_sending`, `history_sending` | — | ≈14 `[EST]` |
| Reply | menu / barra | `menu/reply`, `history_action_reply` | item / barra 49 | 24 |
| Forward | menu / barra | `menu/forward`, `history_action_forward` | item / barra 49 | 24 |
| Edit | menu / barra | `menu/edit`, `history_action_edit` | item / barra 49 | 24 |
| Delete | menu | `menu/delete` | item | 24 |
| Copy / Select / Download / Share / Link | menu | `menu/copy`, `menu/select`, `menu/download`, `menu/share`, `menu/link` | item | 24 |
| Archive/unarchive | menu | `menu/archive`, `menu/unarchive`, `menu/archive_open` | item | 24 |
| Saved Messages | menu principal | `menu/saved_messages` (+ avatar ⌀46 na lista) | item | 24 |
| Settings | menu principal | `menu/settings` | item | 24 |
| Night mode | menu principal | `menu/night_mode` | item | 24 |
| Novo grupo/canal, contatos, chamadas | menu principal | `menu_new_group`, `menu_new_channel`, `menu_contacts`, `menu_calls` | item padding (76,13,28,13) | 24 `[EST]` |
| Lock (menu) | menus | `menu/lock` | item | 24 |
| Grupo/canal/bot (antes do nome) | lista | `dialogs_chat`, `dialogs_channel`, `dialogs_bot` em (1..3,3..4) | — | ≈16 `[EST]` |
| Arquivados (avatar) | lista | `archive_userpic` | ⌀46 | 46 |
| Calendário / buscar de | busca | `dialogs_calendar` 32×35, `dialogs_search_from` 29×35 | idem | ≈20 `[EST]` |
| Cancelar busca (X) | busca | cross animado | 35×35, stroke 1.5, skip 12 | — `[SRC]` |
| Olhos (views) | bolha canal | `history_views` | — | ≈16 `[EST]` |
| Download/play/pause/cancel arquivo | bolha | `history_file_download/play/pause/cancel` | círculo ⌀44 | ≈20 `[EST]` |
| Ir ao fim (seta) | conversa | `history_down_arrow` + círculo | 52×62, ripple ⌀42 | ≈18 `[EST]` |
| Menção não-lida | conversa | `history_unread_mention` em (16,16) | 52×62 | ≈20 `[DERIV]` |
| Pastas (trilho) | sidebar | ícones de pasta/`folders/*` | 72×62 mín. | ≈24–28 `[EST]` |
| Fechar modal | modal | `boxTitleCloseIcon` | 56×56, ripple ⌀44 | ≈20 `[EST]` |
| Reações / stickers / GIF | menu/painel | `menu/read_reactions`, `menu/stickers`, `menu/gif`, `menu/emoji` | item | 24 |

Cor dos ícones: menu `menuIconFg`→`menuIconFgOver`; composer
`historyComposeIconFg`→`Over`, enviar `historySendIconFg`; lista
`dialogsMenuIconFg`→`Over`; checks `dialogsSentIconFg`/`historyOutIconFg` (ver §1).

---

## 4. Animações (durações em ms)

| Transição | Duração | Token |
|---|---|---|
| Slide de seção/conversa (1 coluna) | **240**, deslocamento 100 | `slideDuration`, `slideShift` |
| Fade de seção | 200 (slide-wrap 150) | `fadeWrapDuration`, `slideWrapDuration` |
| Widget slide/fade genérico | 200 / 200 | `widgetSlideDuration`, `widgetFadeDuration` |
| Universal (micro-transições, largura da lista) | **120** | `universalDuration`, `dialogsWidthDuration` |
| Top bar (troca de cabeçalho) | 200 | `topBarDuration`, `topBarSlideDuration` |
| Modal (box) abrir/fechar | **200** | `boxDuration` |
| Menu popup | abrir 200, fechar 150; painel começa opacidade 0.2, largura 0.5→1 em 60% do tempo, altura 0.3→1 em 90% | `defaultPopupMenu`, `defaultPanelAnimation` |
| Dropdown interno | abrir 200, fechar 150 | `defaultInnerDropdown` |
| Ripple | expandir **650**, sumir 200 | `defaultRippleAnimation` |
| Hover (troca de cor) | instantâneo, sem token de duração `[EST]`; o feedback animado é o ripple | — |
| Ponto online aparece/some | 150 | `dialogsOnlineBadgeDuration` |
| Troca de pasta (slide) | 200 (swipe 140) | `dialogsFilterSlideDuration/Swipe` |
| Data flutuante do histórico (fade) | 200 | `historyDateFadeDuration` |
| Botão "ir ao fim" | 150 | `historyToDownDuration` |
| Placeholder do composer | 100 | `historyComposeField.duration` |
| Mic (estado gravando) | 120 | `historyRecordVoiceDuration` |
| Botões inline de bot / teclado | 200 | `msgBotKbDuration`, `botKbDuration` |
| Enquete (preenchimento) | 300 | `historyPollDuration` |
| X de cancelar busca | 150 | `dialogsCancelSearch.duration` |
| Scrollbar aparece/some | 150, some após 1000 parado | `defaultScrollArea.duration/hiding` |
| Shake (erro) | 300, deslocamento 4 | `shakeDuration/Shift` |
| Loader radial | 350 | `radialDuration` |
| Destaque de mensagem (fade in/out) | 500 / 3000 | `activeFadeIn/OutDuration` |

Em 2 colunas, trocar de conversa não desliza a conversa inteira: a lista muda o
`dialogsBgActive` e o conteúdo troca; o slide de 240 é do layout de 1 coluna/seções
`[EST]` interpretação dos tokens acima.

---

## 5. Mapeamento rápido p/ o `theme.rs` atual (leitura, sem edição)

Conferido contra `crates/app/src/theme.rs` em 2026-12-25:

- Já fiéis: dark `bg #0e1621` (wallpaper/sidebar), `panel #17212b`, `selected/bubble_out
  #2b5278`, `bubble #182533`, `muted #7f91a4`; claro `panel/bubble #ffffff`,
  `bubble_out #effdde`, `panel_hover/chip #f1f1f1`, `muted #999999`.
- Divergências a decidir na rodada: `accent #2aabee` é o azul da marca, não o acento
  Night (`windowBgActive #5288c1`, link `#6ab3f3`) nem o claro (`#40a7e3`/`#168acd`);
  `text` dark `#ffffff` vs `windowFg #f5f5f5` (nome) / `historyTextOutFg #e4ecf2`;
  `panel_hover` dark `#202c3a` vs `dialogsBgOver #202b36` / `windowBgOver #232e3c`;
  `selected` claro `#4198d6` vs `dialogsBgActive #419fd9`;
  `danger` dark `#e17076` é cor de avatar 1, não `dialogsDraftFg #ff525d` /
  `attentionButtonFg #ec3942`; claro `bg #e6ebee` ≈ tom do wallpaper `[EST]`.
- Tokens que faltam no `Palette` atual para fidelidade: `dialogsTextFg/DateFg`,
  badge (bg/muted/fg), `msgIn/OutDateFg`, `historyOutIconFg`, `placeholderFg`,
  `filterInputInactiveBg`, `menuBg/Over`, `boxBg`, `sideBarBg` (claro `#293a4c`!),
  `scrollBarBg`, `historyComposeIconFg`, `msgServiceBg`, cores de participante.

## 6. Checklist de aplicação (ordem sugerida)

1. Paleta: trocar acento e textos pelos tokens §1; adicionar tokens faltantes (§5).
2. Métricas estruturais: lista 260–540 razão 5/14, linha 62/avatar 46/nome em 68,
   top bar 54/avatar 42, composer 46/botões 46, trilho de pastas 72/botão 62.
3. Bolha: máx. 430, padding (11,8,11,8), margem (16,6,56,2), raio 6 + rabo, sombra 2.
4. Tipografia: Open Sans 13 / semibold 13; badge 12 bold; pasta 11 semibold.
5. Ícones: canvas 24 (menu/composer), ≈18 (cabeçalho), cores §3; desenhar próprios.
6. Animações: 120 micro, 200 modal/menu/topbar, 240 slide, ripple 650/200.

## 7. Ressalvas e itens não verificados

- **[ANOM] `menuBgOver` dark `#ffffff`** e **`emojiPanHeaderBg` dark `#fffffff2`** constam
  assim na cópia em texto da paleta Night, mas produziriam hover branco com texto claro —
  o cliente vivo mostra hover escuro. Provável chave não sobrescrita no tema exportado.
  Recomendação: `menuBgOver = #232e3c` (= `windowBgOver`), `emojiPanHeaderBg = #17212bf2`
  `[EST]`, e confirmar no cliente antes de fechar.
- **`dialogsArchiveFg` dark** sem override na cópia; o fallback claro `#525252` é escuro
  demais p/ o fundo Night — conferir no cliente `[EST]`.
- **Wallpaper:** fundo da conversa é imagem com padrão (tema traz `background.png`);
  `#0e1621`/`#e7ebf0` são tons-base estimados, não tokens. Cores marcadas "(adjusted)"
  na paleta (`historyScroll*`, `msgServiceBg`) são recalculadas a partir do wallpaper
  escolhido pelo usuário.
- **Versões:** métricas conferidas em mirrors de versões distintas do fonte; onde houve
  mudança conhecida (msgPadding/msgMinWidth na v4.11.1, sticker 228 vs 256, capa do menu
  134 vs 140) a tabela anota. O restante é estável há muitas versões, mas não é garantia
  bit-a-bit da build atual.
- **Glifos `[EST]`:** tamanho exato do desenho dentro do sprite não está nos `.style`;
  só botão e posição. Canvas 24 dos ícones de menu/composer é derivado, não literal.
- **Altura da barra de fixada** e **raio do menu** não foram localizados como token;
  valores dados são estimativa ancorada em tokens vizinhos.
- Acento personalizado e wallpaper personalizado do usuário mudam vários tokens em
  runtime (colorizer); esta spec é o padrão de fábrica.

## 8. Rodada item 8 — restantes de UI (2026-12-25, implementado)

Fecha os itens que faltavam da rodada de fidelidade. Arquivos:
`crates/app/src/theme.rs`, `crates/app/src/icons.rs`,
`crates/app/src/main.rs` (trechos de UI), `crates/app/assets/fonts/`.

- **Fonte embutida:** Open Sans Regular/SemiBold/Bold/Italic baixada do
  repositório oficial do projeto (github.com/googlefonts/opensans,
  `fonts/ttf/`), licença SIL OFL 1.1 em `assets/fonts/OFL.txt` (+ hashes
  em `assets/fonts/README.md`). `theme::install_fonts` registra via
  `include_bytes!`: Regular como família principal, SemiBold em
  `tg-bold` (nome/título 13), Bold em `tg-bold-true` (badge 12 bold),
  Italic em `tg-italic`; fallbacks do egui (emoji) ficam depois.
  Antes era só fonte do sistema, se houvesse.
- **Wallpaper desenhado:** `theme::paint_wallpaper` gera padrão
  procedural próprio (grade desencontrada de círculo/losango/pétalas/
  onda/faísca/pontos, hash determinístico por célula) em tinta
  translúcida sobre o tom-base `#0e1621`/`#e7ebf0`, com vinheta suave.
  Equivalente sutil ao padrão oficial, sem copiar o `background.png`.
- **Avatar de iniciais exato:** índice pela fórmula oficial do
  `PeerColorIndex` — `abs(bare_id) % 7` com mapa `[0,7,4,1,6,3,5]`
  (amarelo 2 é "actually unused"); id marcado `-100…` reduz ao bare.
  Gradiente vertical em malha com cor por vértice, topo `Bg` → base
  `Bg2` (stops 0.0/1.0 do `QLinearGradient` oficial), sem brilho falso.
  Correção à §1.7: no tema claro o `Bg2` não é sobrescrito e vale o da
  paleta base (igual ao Night); só o topo muda. Antes: hash do nome
  `%7`, cor chapada do tema dark sempre + brilho branco.
- **Ripple:** `theme::paint_ripple` — círculo da posição do clique,
  expandir 650ms ease-out + sumir 200ms (`defaultRippleAnimation`),
  recortado ao item, tinta dos tokens `dialogsRippleBg`/
  `dialogsRippleBgActive`/`menuBgRipple`/`sideBarBgRipple` (novos no
  `Palette`). Ligado em linha de chat/secreto, trilho de pastas, itens
  de menu, lista de encaminhar e botões de ícone.
- **Blur/frosted (aproximação máxima do egui):** o egui/glow não tem
  blur de fundo (sem passe de pós-processamento). Aproximação:
  `theme::paint_modal_veil` empilha o véu oficial `layerBg #0000007f`
  + camada translúcida da tinta do painel (achata o contraste do fundo
  como o blur), fade 200ms; modal com `theme::modal_frame` (`boxBg`
  alfa 246, raio 3, sombra larga, centrado); menus/contexto com
  `window_fill` translúcido (alfa 244), raio 6, sombra
  `defaultRoundShadow`, `menu_margin` (0,8). Limite restante: o fundo
  continua nítido sob o véu — só um shader/passe extra fecharia, fora
  do egui.
- **Ícone por item de menu:** `theme::menu_item`/`menu_item_checked`/
  `menu_separator` — ícone canvas 24 em x=24, texto em x=48, hover
  `menuBgOver`, ícone `menuIconFg`→`menuIconFgOver`, destrutivo em
  `attentionButtonFg`, altura 34, largura mín. 180. Aplicado no menu
  principal, menu do chat secreto (+ timer com check), contexto da
  bolha e da bolha secreta. Ícones novos próprios em `icons.rs`:
  Copy, Link, Share, Comment, Unpin, Select (63 no total).
- **Demo p/ prova:** `TG_DEMO_VIEW=modal` abre Configurações sobre a
  conversa; `TG_DEMO_VIEW=forward` abre "Encaminhar para…".

## 9. Rodada 2026-12-28 — auditoria 4 frentes + waves (fechamento)

Auditorias read-only: `docs/audit-20261228-frontA.md` (96 gaps tela
a tela), `frontB.md` (72 interação/animação), `frontC.md` (74
features vs outros clientes), `frontD.md` (26 divergências
numeradas + vazamentos stock). Total bruto 268 linhas, ~110 temas
distintos após dedup entre frentes. Índice e restante exato:
`docs/audit-20261228-INDEX.md`.

Implementado nas waves: core v2 (modelo rico), tema com os tokens
que faltavam, `widgets.rs` próprio (toggle/checkbox redondo/radio/
slider/campo underline/search pill/botões/menu/modal/toast/
tooltip/badges/checks/pílulas/reações/avatar/progresso/waveform/
documento/link preview/spoiler/scrollbar), UI principal (lista,
conversa agrupada com pílulas de data/serviço, barra de não-lidas,
ir-ao-fim, entidades), mídia/voz inline com álbum e player,
gaveta 274 com capa, settings em seções, info do chat, contatos,
chamadas, arquivados, atalhos com ajuda, busca na conversa,
seleção múltipla, painel emoji/stickers/GIF, login e QR (tela;
token QR ainda sem core).

Fase final: deadlock do `widgets::search_pill` corrigido
(`has_focus()` dentro do closure de `data_mut` relia o Context sob
lock de escrita — RwLock do epaint não é reentrante; foco agora é
lido antes, com teste de regressão headless com timeout) e uso
religado na busca da lista, no `@usuario` da gaveta e nos
contatos. Re-exports da crate Android corrigidos (`voice`,
`widgets`, `media_ui`, `runner`). Suíte real: 690 passed / 0
failed (612 únicos sem a reexecução do app dentro do android),
clippy limpo no nosso código (10 warnings pré-existentes do Boa
vendorizado), fmt limpo. Screenshots de todas as vistas demo em
`dist/fidelity/after-*.png`.

Restante declarado (detalhe no INDEX): hooks sem core (report,
Premium, foto de perfil, proxy no transporte, 2FA gerenciar, QR
token, GIF search, transcrição, tray, blur real fora do egui,
vazamentos stock no secreto/miniapp/downloads/abas) e provas que
exigem aparelho/par real (chamada, secret com oficial, APK em
Android real).

## 10. Fechamento 2026-12-28 (tarde) — 3 frentes de fidelidade visual

Frentes aplicadas sobre a rodada da §9: (1) lista/topbar/composer,
(2) bolhas/mídia/emoji colorido (`crates/app/src/color_emoji.rs`:
PNG CBDT do sistema p/ emoji único em reações/painel; inline no
texto segue na fonte mono do egui), (3) drawer/settings/login/
menus/info/painel de emoji. Screenshots por frente em
`dist/fidelity/list-topbar-composer-*.png`, `bubbles-*.png`,
`drawer-settings-login-*.png`; finais do binário de release em
`dist/fidelity/final-chat.png`, `final-light.png`, `final-rich.png`
(lidos visualmente no fechamento; offsets das entidades da demo
corrigidos — negrito/código/spoiler/url/menção/hashtag caíam nas
palavras erradas — e screenshots refeitos).

Verificação do fechamento:

- `cargo test --workspace`: 698 passed / 0 failed / 12 ignored
  (616 únicos; 82 do app reexecutam dentro da crate Android).
  Correção necessária: re-export `color_emoji` na raiz da crate
  Android, sem o qual ela não compilava.
- `cargo clippy --workspace --all-targets`: 0 warnings no nosso
  código (9 corrigidos: too_many_arguments, type_complexity ×3,
  useless_format, manual_clamp preservando NaN, doc, let_and_return,
  if_same_then_else); restam só os 10 pré-existentes do Boa
  vendorizado.
- `cargo fmt --all -- --check`: limpo (fmt aplicado + trailing
  whitespace removido de `miniapp_ui.rs`).

Limitações honestas restantes (não é "igual ao oficial"):

- Emoji inline no texto da bolha: monocromático (fonte do egui);
  colorido só onde há pintura própria (reações, painel). Sequências
  ZWJ e tons de pele caem no fallback mono — sem ligadura GSUB.
- Login por QR: tela pronta, token QR ainda sem core (placeholder).
- Painel GIF: sem busca/core de GIFs por trás.
- Reply: thumbnail real só quando a mídia citada já está baixada/
  em cache; sem download dedicado da thumb do reply.
- Da §9 seguem: hooks sem core (report, Premium, foto de perfil,
  proxy no transporte, 2FA gerenciar, transcrição, tray), blur real
  fora do egui, vazamentos stock no secreto/miniapp/downloads/abas
  e provas que exigem aparelho/par real (chamada, secret com o
  oficial, APK em Android real).

## 11. Frente tema/tipografia/ícones/wallpaper (2026-12-28, noite)

Auditoria da fundação transversal contra §1–§3 (valores públicos
oficiais; nenhum código/asset GPL copiado). Arquivos:
`crates/app/src/theme.rs`, `crates/app/src/icons.rs`,
`crates/app/examples/fidelity_sheet.rs` (folha de prova headless:
`cargo run -p telegram-rust --example fidelity_sheet` →
`dist/fidelity/theme-icons-grid.png` + `theme-sheet.png`,
inspecionados visualmente).

- **Paleta:** 170 campos conferidos campo a campo nos dois temas
  (Night/Default) contra §1; correções: `icon_fg` claro
  `#999999→#a8a8a8` e `icon_fg_over` `#808080→#999999` (token
  oficial `menuIconFg(Over)`; o desvio compensava glifo fino).
  Tokens que faltavam adicionados (21): `window_ripple`
  (`#24303d` Night, ≠ `dialogsRippleBg #25313d` do campo
  `ripple`), `small_close_fg/over`, `sticker_overlay`,
  `sending_in_fg`, `file_thumb_link_in/out`, `call_arrow_in/out`,
  `mediaview_*`, `tray_bg/mute`, `bot_kb_hover_add/ripple`,
  `report_spam_bg/fg`, `radial_bg/fg`. Cores hardcoded fora da
  paleta: só branco/preto-alpha (oficiais) + paleta Material de
  documento em `media_ui.rs` (fora desta frente, resíduo).
- **Ícones (91 inventariados):** traço `1.8→2.0` (canvas 24) e
  silhuetas sólidas próprias (ear clipping em `Canvas::filled`)
  nos glifos que o oficial desenha preenchidos: send (duas asas
  com vão da dobra), phone/calls, bell/notifications, pin,
  heart, fire, premium, reply/forward, edit, channel, download,
  microphone (cabeça), menu (barras 16×2,2), search (anel/cabo
  1,3×), checks sobrepostos (não lado a lado), check/chevrons/
  close/plus mais grossos, users/group/profile (cabeças sólidas),
  hangup (arco de monofone), proxy distinto do globo, location
  (ponto sólido), voice_wave, emoji/sticker. Duplicatas
  intencionais mantidas: saved=bookmark, group=users,
  delete=trash, notifications=bell, language=translate,
  moon≈night_mode.
- **Wallpaper:** célula `44→34` com jitter/escala por hash e 12
  motivos orgânicos próprios (folha, flor, coração, patinha,
  crescente, espiral, raio…), tinta Night alpha `16/10→22/14`,
  Default `22/13→27/17`, gradiente claro aprofundado
  (`#e3ecdd→#d3e2cc` vira `#dce8cf→#c7dab8`). Denso e sutil,
  sem copiar o doodle oficial.
- **Tipografia:** Open Sans embutida conferida (Regular/
  SemiBold/Bold/Italic OFL); escala 17/14/13/12/11/9 e pesos
  conforme §2.7; helper `theme::line_height` = 1,36× corpo
  (13→17,7) p/ quem monta `LayoutJob`. Hora 11 mantida
  (visual oficial) apesar do token `msgDateFont` 13 da §2.4.
- **Raios/sombras/divisores/badges/checks:** métricas novas
  (`ONLINE_BADGE_SIZE/STROKE`, `SEND_STATE_SPACE`,
  `VERIFIED_SIZE`, `SERVICE_PILL_PAD_*`, `BADGE_RADIUS=9`,
  `SCAM_FONT/RADIUS`); sombra de menu `blur 14→10`
  (`defaultRoundShadow`), modal `24→32` (`boxRoundShadow`);
  divisor `separator` 1px e badge h19/pílula conferidos na
  folha. Raio 8/12/20 soltos em layout são resíduo das frentes
  de tela.
- **Testes:** `cargo test -p telegram-rust --example
  fidelity_sheet` 10/10 (tema+ícones, incl. ear-clip e tokens
  novos); clippy limpo nos arquivos da frente; fmt limpo. O
  binário completo não compilava no momento (frente paralela
  no meio de edição em `call_ui.rs`/`main.rs`) — retestar no
  fechamento conjunto.
- **Resíduo nomeado:** `dialogsArchiveFg` Night sem override
  público confiável (mantido `#525252`, §7); doodle/wallpaper
  exato é asset oficial, não copiado; mono sem fonte embutida;
  emoji inline monocromático; `media_ui.rs` com cores Material
  fora da paleta; tokens novos ainda sem consumidor em algumas
  telas (`file1..4_bg`, `contacts_*`, `title_*` etc.).

## 11. Frente interação + performance percebida (2026-12-28)

Módulo novo `crates/app/src/interaction.rs` (curvas/timings oficiais,
física de scroll, limites de painéis, cache de alturas, sonda de
frame) + fiação em `main.rs`/`widgets.rs`/`theme.rs`/`icons.rs`/
`media_ui.rs`, sem redesenhar layout das outras frentes.

- **Animações:** reveal da bolha nova 150ms (`kItemRevealDuration`,
  assenta de +12px esmaecendo, altura total constante); slide de
  pasta 200ms na direção da troca; 3ª coluna desliza 200ms
  (largura lembrada 292–392); painel emoji abre/fecha com a curva
  `defaultPanelAnimation` (opacidade 0.2→1, largura 0.5→1 em 60%,
  altura 0.3→1 em 90%); mic↔enviar fade 120ms; placeholder do
  composer 100ms p/ `placeholderFgActive`; destaque de jump
  fade-in 500ms/fade-out 3000ms (`activeFadeIn/OutDuration`);
  crossfade de tema 200ms; botão ir-ao-fim fade 150ms. Toggle
  "Animações" agora honrado também em ripple, véu de modal e
  micro-transições dos widgets (antes só drawer/settings).
- **Scroll:** animado easeOutCirc 150–420ms pela distância
  (ir-ao-fim, PageUp/Down, Alt+Enter, jump via
  `style.scroll_animation`); Shift+roda acelera ×4 o vertical
  (oficial) na lista e no histórico em vez de virar horizontal;
  autoscroll com botão do meio proporcional ao deslocamento;
  scrollbar oficial nas duas áreas principais (lista w10/raio 2,
  conversa w12/raio 3, cores `scrollBar*`/`historyScroll*`),
  auto-hide após 1000ms parado com fade 150ms e thumb arrastável
  (clique no trilho salta). Roda cancela scroll animado em curso.
- **Hover/foco/pressionado:** anel de foco de teclado consistente
  (acento 1.5px) em botão de modal, item de menu, linha de chat e
  botão de ícone; hover instantâneo + ripple 650/200 já fiéis;
  tooltip com delay 500ms + fade micro 120ms.
- **Janela/painéis:** breakpoint 1-coluna derivado dos mínimos
  (72+260+380=712 com trilho, 640 sem); lista 260–540 e 3ª coluna
  292–392 com largura lembrada; tamanho da janela lembrado
  (padrão 800×600, mínimo 380×480), gravação com throttle de 1s.
- **Atalhos conferidos contra o oficial (wiki/fonte 7.5.x):**
  corrigidos Ctrl+Shift+X=riscado (era spoiler), spoiler=
  Ctrl+Shift+P, citação=Ctrl+Shift+., limpar formatação=
  Ctrl+Shift+N no composer; novos Ctrl+Alt+Home/End (primeiro/
  último chat), Alt+Enter (fim da conversa/topo da lista),
  Ctrl+S (guardar/restaurar rascunho), Ctrl+Shift+V (colar texto
  puro, sem virar anexo), Ctrl+\ (menu/info do chat), Ctrl+1..8
  abre fixado quando não há pastas; viewer: K play-pause, J/L
  seek ∓10s, 0–9 = 0–90%, ,/. frame pausado, H/V espelhar,
  Ctrl+0 zoom reset, Ctrl+F tela cheia, Ctrl+S salvar.
- **Performance:** histórico virtualizado por altura (cache de
  altura medida + estimativa p/ não medida; fora da viewport
  +700px de overscan vira espaço, sem layout/pintura; pílulas de
  data/serviço idem); lista de chats virtualizada com `show_rows`
  (linhas fixas 62, só visíveis); fim do clone do histórico e da
  lista inteiros a cada frame (take/devolve + índices); fim do
  `stat` de cache de mídia por mídia/frame (1× por chave); hint
  de bot sem varrer o histórico. Sonda opt-in `TG_PERF=1`
  (+`TG_PERF_MODE=type|scroll`, demo grande via
  `TG_DEMO_HISTORY=N`/`TG_DEMO_CHATS=N`) imprime CPU de frame
  (mean/p50/p95/max), abertura e troca de chat em stderr.
- **Resíduo nomeado:** modal/menu popup do egui ainda fecham sem
  animação de saída (o closure de conteúdo não é replayável p/
  animar o fechamento; abertura tem fade+escala); Ctrl+R segue
  marcar-como-lido (gravar voz é segurar o mic; o oficial lista
  os dois no mesmo acorde por contexto); Ctrl+] preview rápido
  sem equivalente; wallpaper procedural ainda é desenhado por
  frame (~470 células) — cache em textura fica p/ rodada própria
  se a sonda apontar custo.
- **Medição (binário debug 01:55 UTC, VM com load ~11–14 das 6
  frentes compilando — absoluto não vale, relativo sim):** demo
  pequena (8 chats/22 msgs) frame CPU p50 26.8ms; demo grande
  (508 chats/2000 msgs, `TG_PERF_MODE=scroll`) p50 178.7ms,
  p95 611ms, 1º frame CPU 1600ms. Sem baseline pré-otimização
  comparável (harness nasceu junto das otimizações). Depois
  dessa medição ainda entraram: estimativa de altura p/ bolha
  não medida, cache de agrupamento/álbuns (fim do clone de
  sender/msg/frame) e fim do `media_key` por msg sem mídia —
  remedir em release sem contenção no fechamento conjunto:
  `TG_PERF=1 TG_PERF_MODE=scroll|type TG_DEMO_HISTORY=2000
  TG_DEMO_CHATS=500 telegram-rust --demo`.
- **Testes:** módulo `interaction` 12 testes unitários; rodados
  isolados com stubs de `theme` (fila de build das frentes
  travada num link debug de ~1h): 11/12, a falha era expectativa
  errada do próprio teste (`over_budget` 83→84), corrigida.
  `cargo check/test -p telegram-rust` do binário completo ficou
  na fila do lock atrás do link de outra frente — rodar no
  fechamento. Screenshots inspecionados em `dist/fidelity/
  interaction-{big-demo,big-chat,emoji,shortcuts}.png` (lista
  virtualizada, histórico de 2000 no fim, painel emoji assentado,
  modal de atalhos; scrollbar some parada como o oficial).

## 12. Integração final das 6 frentes (2026-12-29)

Fechamento conjunto das frentes lista/drawer, conversa/bolhas,
topbar/composer/info, settings/login/modais/chamada,
interação/perf e tema/ícones (§11×2 + screenshots por frente em
`dist/fidelity/{f1,conversa,front3,f4-after}/`).

Correções da integração:

- **Vistas demo front3 quebradas:** reply/edit/attach/voice/
  stickers/info-light/emoji-light caíam no chat secreto — a
  whitelist pós-match que zera `selected_secret` não listava as
  vistas novas e o reset de `show_stickers` matava
  stickers/emoji-light. Corrigido; vistas recapturadas em
  `dist/fidelity/front3/after-{reply,edit,attach,voice,
  emoji-light,stickers}.png` e inspecionadas.
- **Toggle liso:** knob sem ✓/✕ (oficial), conferido no drawer
  e na superfície.
- **Stock egui visível zerado nos caminhos principais:**
  `ui.button`/`small_button`/`menu_button`/`Spinner`/`Slider`/
  `DragValue`/`egui::Button` → widgets próprios
  (`button_primary/secondary/danger`, `radial_loader`,
  `slider_sized` no viewer, calendário de agendamento com
  células circulares e steppers de hora, menu ⋮ do chat secreto
  via `Popup` próprio, campos da superfície em underline
  próprio, composer secreto e date-jump/passcode sem caixa,
  input do miniapp sem frame). Grep final: 0 ocorrências.
- **Chat secreto:** topbar com margem (avatar não corta mais),
  seleção da lista limpa ao abrir (demo igual ao real).
- **Clippy:** 0 warnings nossos (19 corrigidos: dead-code de
  helpers testados da frente interação anotados, `is_multiple_of`,
  type alias `GroupCache`, `f32` explícito); restam os 10 do Boa
  vendorizado. `cargo fmt --check` limpo.
- **Testes:** `cargo test --workspace` 776 passed / 0 failed /
  12 ignored (callmedia 67, calls 41, core 120, miniapp 332,
  app 105, android 111 reexecutando o app; ~667 únicos).
  `slider_and_waveform_clamps` verde.
- **Perf release (Xvfb, sem contenção de build):** abertura
  1º frame 257–476ms de parede (CPU 15–69ms) com 508 chats/
  2000 msgs; scroll 2000 msgs frame CPU p50 ~1,1ms, p95 ~5,1ms,
  mean ~1,9ms; digitação idem (p50 1,1ms); troca de chat por
  clique real (XTest) frame CPU 0,9–1,7ms (um outlier 44ms).
  Contra o debug contido da §11 (p50 178,7ms), a virtualização
  se prova em release.
- **Screenshots finais** do binário de release, inspecionados um
  a um: `dist/fidelity/final/{chat-night,chat-default,
  conversa-dificil,lista,drawer,settings,login,chamada,
  painel-emoji,secret,surface}.png`.

Resíduo honesto (não é "100% igual ao oficial" por superfície):

- RTL/árabe: shaping/bidi incompletos (letras desconectadas na
  vista conversa); emoji inline colorido só onde há pintura
  própria, sequências ZWJ/pele/bandeira degradam no inline.
- Wallpaper procedural próprio (não o doodle oficial), blur
  real fora do egui, menu/modal sem animação de saída.
- Hooks sem core seguem: report/Premium/foto de perfil/proxy no
  transporte/2FA gerenciar/GIF search/transcrição/tray; QR de
  login tem core (`qr_login`/`qr_service`) mas sem prova com
  conta real nesta rodada.
- Provas que exigem par/aparelho reais: chamada, secret com o
  oficial, APK em Android real.

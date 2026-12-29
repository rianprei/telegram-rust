# AUDIT FRONT A — Fidelidade de UI tela a tela vs Telegram Desktop oficial (2026-12-28)

> Auditoria **read-only** (nenhum código alterado). Baseline: `docs/UI-FIDELITY-SPEC.md`
> (tokens Night/Default, métricas, ícones próprios, animações, fonte/wallpaper/ripple/
> menu icons/gradiente de avatar) — **conferida no código e não re-reportada como faltante**:
> `crates/app/src/theme.rs:17-330` (Palette DARK/LIGHT com os hex da spec, `metrics`
> LIST 260–540/5:14, ROW 62, TOP_BAR 54, BUBBLE_MAX 430, FOLDER_RAIL 72; `anim` 120/200/240/
> ripple 650+200), `theme.rs:331-412` (Open Sans embutida), `theme.rs:444-653`
> (gradiente avatar fórmula oficial, wallpaper procedural, ripple), `theme.rs:654-793`
> (véu/modal/menu com ícone 24→texto 48), `icons.rs:34-100` (63 ícones próprios).
> Só entram abaixo **gaps reais verificados no código** (`crates/app/src/`, salvo onde
> citado `crates/core/src/model.rs` como causa-raiz de modelo).
>
> **Proveniência do "original":** `[SRC]` = valor literal de `.style`/`.palette` público do
> tdesktop (spec + `chat_helpers.style`/`media_view.style` lidos nesta rodada via mirror
> público do fonte); `[EST]` = observação de screenshot/comportamento conhecido do cliente,
> sem token localizado. Nenhum asset proprietário usado.
> **Severidade:** high = tela/fluxo inteiro ausente ou divergência visível em todo uso;
> med = divergência clara numa tela; low = detalhe. **Esforço:** S ≤ ~meio dia, M = dias,
> L = semana+ / exige modelo novo no core.

## Causa-raiz transversal (modelo)

Vários gaps abaixo não são de desenho, são de **modelo**: `ChatSummary`
(`crates/core/src/model.rs:25-52`) não tem `muted`, `verified`, `scam/fake`, `archived`,
`mention_unread`, `member_count`, `last_seen`, `bio`; `MessageItem` (`model.rs:75-106`)
não tem `entities` (formatação/links), `forwarded_from`, `service` (join/pin/call),
`sender_id` (só nome → cor do nome por hash do nome, `main.rs:5327`), dimensões/thumbnail
de mídia, nome/tamanho de arquivo, duração/waveform de voz, `grouped_id` (álbum),
`reply_sender`. Sem esses campos, a UI não tem como desenhar o oficial — cada linha da
matriz que depende disso diz "modelo+" no fix.

---

## A. Janela, layout, menu principal

| # | Item | Original (oficial) | Nosso agora (evidência) | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| A1 | Tamanho da janela | Padrão 800×600, mínima 380×480 `[SRC]` | 1180×760, mínima 360×560 (`main.rs:91-93`) | low | S | `with_inner_size([800,600])`, `with_min_inner_size([380,480])`; persistir tamanho/posição entre sessões |
| A2 | Breakpoint 1 coluna / 3ª coluna | Colunas: lista 260–540, conversa mín. 380, 3ª coluna (info) 292–392; "wide" 880 `[SRC]`; 1 coluna desliza 240ms/100px `[SRC]` | `narrow = width < 720` (`main.rs:3279`), sem 3ª coluna, troca de tela sem slide (só fade 200 da conversa, `main.rs:4431-4436`) | med | M | Breakpoint por soma das mínimas (72+260+380); slide 240ms desloc. 100 no narrow; reservar slot da 3ª coluna (ver F1) |
| A3 | Menu principal (gaveta) | Gaveta 274, capa 134 `mainMenuCoverBg`, avatar 48 em (24,20), nome topo 84, status 102, itens padding (76,13,28,13) ícone em (26,8): Salvas, Contatos, Chamadas, Novo grupo/canal, Configurações, Modo noturno `[SRC]` | Popup do egui com botão em branco + ícone sobreposto (`main.rs:3420-3496`); só tema/config/mais recursos/@usuario/recarregar/sair; sem capa, sem avatar/nome/status | high | M | Drawer 274 sobre véu `layerBg`, capa 134, avatar 48, itens 76/13 com ícones 24; entradas Salvas/Contatos/Chamadas/Novo grupo/Novo canal/Night |
| A4 | Escala de interface / fonte / acento / temas | Escala 75–300% + tamanho de fonte do usuário separados; 4 temas embutidos (Default, Day-Blue, Night, Night-Green) + acento recolorível + wallpaper do usuário `[SRC]` | Zoom único 85–130% (`theme.rs:865`, slider `main.rs:4190-4201`); só Night/Default; sem acento/wallpaper custom | med | M | Separar `interface_scale` (0.75–3.0) de `font_size`; variantes Day-Blue/Night-Green como deltas de token; colorizer de acento sobre `accent/accent_text`; wallpaper por imagem do usuário |
| A5 | Hover de botão de ícone | Ripple circular (área ⌀40 em botão 46/40), sem fundo arredondado permanente no hover `[SRC]` | Fundo retangular raio 28% do botão no hover (`icons.rs:380-386`) + ripple por cima | low | S | Hover = só tinta circular ⌀(size-6) `menu_hover`; manter ripple |
| A6 | Glifo dos botões de ícone | Composer: botão 46, glifo 24; topbar: botão 40×54, glifo ≈18 `[SRC/DERIV]` | Glifo = 62% do botão (`icons.rs:402`): composer 46→28.5, topbar 40→24.8 — ícones grandes demais | med | S | `icon_button` com glifo fixo por contexto: 24 composer, 18 topbar, 20 lista; ou shrink 11 (46→24) |

## B. Lista de chats, pastas, stories row, busca global

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| B1 | Data da linha | Hoje `HH:MM`; semana passada dia da semana; antiga `DD.MM.YY` `[EST]`, fonte 13 `dialogsDateFg` `[SRC]` | Sempre `hh_mm` (`main.rs:5196-5205`, `model.rs:280-286`), fonte 12, e **azul** (`accent_text`) quando há não-lidas | med | S | Formatador por idade (hoje/semana/data); 13px; cor `date_fg` sempre (não-lida não recolore a data) |
| B2 | Nome/prévia: truncamento | Elipse por **largura** até a data/badge; nome semibold 13 em x=68, prévia 13 em y=34 `[SRC]` | Trunca por **caracteres**: nome 26, prévia 38 (`main.rs:5178,5224`) — sobra/falta conforme a largura da coluna | med | S | Medir com galley e elipsar na largura disponível menos data/badge; posições absolutas 68/10/34 |
| B3 | Prévia rica | Remetente em grupo e tipo de mídia em `dialogsTextFgService` (#73b9f5/#168acd); ícone de mídia; checks ✓/✓✓ quando a última é minha; "Você:" só em alguns contextos `[SRC/EST]` | Texto chapado `muted`; prefixo literal "Você: " (`main.rs:5219-5228`); token `service_fg` existe e **nunca é usado** | med | M | Modelo+: `preview_sender`, `preview_media_kind`; desenhar remetente/serviço em `service_fg`, checks 14×10 em `dialogsSentIconFg` antes da data |
| B4 | Ícones da linha | Grupo/canal/bot antes do nome ≈16, verificado (estrela+check), scam/fake (fonte 9 semibold, raio 2), mute, pin à direita da prévia `[SRC]` | Só pin **ao lado do nome** (`main.rs:5184-5187`); ícones Verified/Group/Channel/Bot/Mute existem (`icons.rs:44-87`) e não são usados na linha; modelo sem verified/muted | med | M | Modelo+: `verified`, `muted`, `scam`; ícones 16 antes do nome, mute após o nome, pin no canto direito da 2ª linha |
| B5 | Badge não-lidas silenciado / menção | Muted: `dialogsUnreadBgMuted` #3e546a/#bbbbbb; menção: badge com `@` `[SRC/EST]`; badge h19, padding h5, 12 bold `[SRC]` | Sempre `p.badge` (`main.rs:5233-5244`); `badge_muted` definido e **0 usos**; sem badge de menção; raio 10 (ok ≈9.5) | med | S | Modelo+: `muted`, `mention_unread`; badge muted/`@`; altura fixa 19 |
| B6 | Rascunho na linha | Só o rótulo "Rascunho:" em `dialogsDraftFg`, texto da prévia em cor normal `[EST]` | Linha inteira em vermelho (`main.rs:5211-5217`) | low | S | Dois spans: rótulo `p.draft`, resto `muted` |
| B7 | Arquivados / Salvas | Linha "Arquivados" no topo (avatar próprio ⌀46, prévia dos arquivados, badge) quando há arquivados; Salvas com avatar bookmark azul `[SRC/EST]` | Inexistente (grep Arquiv/Salvas = 0 em `main.rs`); sem arquivar chat | med | M | Modelo+: `archived`; linha de arquivados + tela da pasta de arquivados; avatar Salvas (círculo peer-4 + bookmark branco) |
| B8 | Menu de contexto da linha | Botão direito: fixar, silenciar, marcar lido/não lido, arquivar, limpar, excluir, abrir em nova janela `[EST]` | Linha só tem clique esquerdo (`chat_row` retorna `resp.clicked()`, `main.rs:5247`); nenhum `context_menu` na lista | high | M | `context_menu` com `menu_item` (ícone 24) + comandos core correspondentes |
| B9 | Stories row + anel | Fileira de stories acima da lista (avatar + nome, expandir puxando); anel colorido (gradiente) em avatar com story não vista, cinza vista — na lista, perfil e membros `[EST]` | Stories só dentro de "Mais recursos → Histórias" (`surface_ui.rs:832`); avatar sem anel (`main.rs:4870-4907`) | high | M | Fileira horizontal acima da lista (avatar 46+anel 2.5 gradiente, nome 11); anel no `avatar()` via flag `story_unseen/seen` |
| B10 | Trilho de pastas | 72, botão mín. 62, ícone topo 6, rótulo 11 semibold topo 40, badge h17 fonte **12 semibold** com stroke 2 da cor do trilho; ícone próprio por pasta; menu de contexto (editar/reordenar) `[SRC]` | Ícone centrado -11, rótulo +15 truncado 10 chars, badge fixo 20×17 fonte 11 semibold sem stroke (`main.rs:3386-3412`); **todas** as pastas com ícone Archive e "Todas" com ícone Menu (`main.rs:3350-3356`); trilho some se não há pastas | med | S | Badge largura dinâmica h17/12 semibold/stroke 2 `sidebar_bg`; ícones por tipo de pasta; contexto editar; opção de mostrar trilho sempre |
| B11 | Busca da lista | Campo raio 18 h35 com X animado p/ limpar (stroke 1.5, 150ms); ao focar: recentes/frequentes; resultados em abas (Chats/Mensagens/Mídia) com linhas padrão + barra `searchedBarBg`; destaque do termo `[SRC/EST]` | Campo ok de tamanho, mas sem X; filtro local só por nome (`main.rs:3639`); global só com Enter; resultados em **cards** raio 8 `panel_hover` (`main.rs:3586-3627`), sem abas/destaque/avatar | med | M | X animado 150ms; resultados como `chat_row` + snippet com termo em `accent_text`; abas; busca ao digitar (debounce) além do Enter |
| B12 | Lista: virtualização/ordenação | Linhas virtualizadas; ordem por data com fixados no topo; arrastar p/ reordenar fixados `[EST]` | `ScrollArea` desenha **todas** as linhas todo frame (`main.rs:3651-3695`); ordem = ordem recebida, sem re-sort ao chegar mensagem (`upsert_message` não move o chat, `main.rs:1825-1850`) | med | M | `show_rows` virtualizado; reordenar por `last_date` (fixados primeiro) em cada update |
| B13 | Estado vazio da lista | Ilustração/texto de boas-vindas + botão novo chat `[EST]` | Só "Nenhum chat" centrado (`main.rs:3689-3694`) | low | S | Estado vazio com ícone 64 `icon_fg`, texto 13 `muted`, botão "Novo chat" |

## C. Conversa e bolhas

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| C1 | Agrupamento + rabo (tail) | Mensagens do mesmo remetente agrupadas: margem topo 0 (vs 6), nome/avatar só na 1ª, raio 6 com canto do rabo reto + **rabo desenhado** na última do grupo; avatar ⌀33 respiro 40 em grupo `[SRC]` | Toda mensagem igual: `add_space(4)` entre todas (`main.rs:4838`), nome em toda recebida (`main.rs:5323-5331`), canto quadrado sem rabo (`main.rs:5293-5307`), sem avatar no grupo | high | M | Pré-processar grupos (remetente+direção+janela); espaçamentos 6/0; nome só na 1ª; avatar 33 na última; path do rabo (≈9×6) na cor da bolha |
| C2 | Separador de data + data flutuante | Pílula centrada `msgServiceBg` padding (12,3,12,4) semibold 13 ao trocar o dia; pílula flutuante no scroll com fade 200ms `[SRC]` | Inexistente — mensagens de dias diferentes coladas sem marca (loop `main.rs:4828-4840`) | high | S | Inserir item de serviço por dia ("Hoje"/"Ontem"/data); overlay flutuante com fade `historyDateFadeDuration` 200 |
| C3 | Divisor de não-lidas | Barra h32 margem 8 `historyUnreadBarBg/Fg` "Mensagens não lidas" na 1ª não-lida `[SRC]` | Inexistente; abrir chat marca lido sem mostrar onde parou | med | S | Modelo/UI: guardar `unread_from_id` ao abrir; barra 32px antes dela |
| C4 | Hora/checks dentro da bolha | Meta flutua no canto inferior direito **na mesma linha** se couber (reserva 24 p/ checks), `msgIn/OutDateFg`, relógio enviando, ✓/✓✓ `[SRC]` | Meta em **linha própria** abaixo do texto (`main.rs:5407-5439`) — toda bolha 1 linha mais alta; sem estado "enviando" (relógio); "editada ·"/"fixada ·" em texto (oficial: "edited" pequeno / ícone pin) | med | M | Layout com meta ancorada bottom-right e largura reservada; estado sending com ícone Clock; views com ícone Eye (hoje só número, `main.rs:5416-5418`) |
| C5 | Largura da bolha | Máx. 430, mín. conteúdo 160, margem (16,6,56,2), padding (11,8,11,8), shrink-wrap pelo texto medido `[SRC]` | `max_width=(avail-72).clamp(160,430)` mas conteúdo estimado por `chars*7.6 clamp(110,…)` (`main.rs:5265,5319-5321`) — emoji/CJK/palavra longa quebram a estimativa; mín. 110≠160 | med | M | Medir galley real (egui `layout_job`) p/ shrink-wrap; mín. 160; margens 16/56 |
| C6 | Formatação/entities | Negrito/itálico/mono (`msgIn/OutMonoFg`), link clicável (`historyLinkIn/OutFg`), menção, hashtag, spoiler (blur→revela), citação/bloco, código com header+copiar `[SRC/EST]` | `ui.label` texto puro (`main.rs:5369-5375`); links não clicáveis; modelo sem entities | high | L | Modelo+: `entities: Vec<(range,kind)>`; render por spans (LayoutJob), link `link_in/out` + clique, spoiler com retângulo animado, quote com barra esquerda |
| C7 | Reply dentro da bolha | Barra vertical 2px `msgIn/OutReplyBarColor`, nome do autor colorido semibold, trecho 1 linha; clique salta p/ original com highlight `[SRC/EST]` | Chip cinza `chip*0.65` raio 4 só com trecho truncado 70 (`main.rs:5333-5346`); tokens `reply_bar_in/out` **0 usos**; sem autor, sem clique | med | S | Barra 2px `reply_bar_*`, autor semibold cor peer, trecho `muted`; clique → scroll+highlight |
| C8 | Encaminhado / serviço | "Encaminhado de X" em `msgIn/OutServiceFg` clicável; mensagens de serviço centradas em pílula (entrou, fixou, chamada com seta colorida `historyCallArrow*`) `[SRC]` | Inexistente (modelo sem `forwarded_from`/`service`); chamada não vira item no histórico | med | M | Modelo+: ambos; header de forward; pílula de serviço; item de chamada com ícone Phone + seta |
| C9 | Mídia na bolha | Foto/vídeo inline (máx. 430, raio 6, hora sobre foto `msgDateImgBg`), álbum em grade, GIF autoplay mudo com badge, vídeo-redondo ⌀240, spoiler de mídia `[SRC/EST]` | Botão de texto `[foto] baixar` (`main.rs:5359-5367`); nenhuma imagem da conversa é exibida | high | L | Modelo+: dimensões+thumb; imagem inline raio 6 (cantos conforme posição no álbum), grade de álbum, badge GIF/duração, clique → viewer (G1) |
| C10 | Arquivo / voz / música | Arquivo: círculo ⌀44 `msgFileIn/OutBg` + nome/tamanho, mín. 268; voz: play ⌀44 + waveform barras 2/1 altura 2–20 `msgWaveform*` + duração; progresso radial no download `[SRC]` | Mesmo botão `[documento] baixar`; sem nome/tamanho/waveform/duração/progresso | high | L | Modelo+: file name/size/mime, voice duration+waveform; card 44+textos; player de voz com seek/speed 1x/1.5x/2x |
| C11 | Link preview | Barra 2px à esquerda, título semibold, descrição, foto 100, site em `serviceFg` `[SRC]` | Inexistente | med | M | Modelo+: webpage (title/desc/photo/site); bloco com barra `reply_bar_*` |
| C12 | Botões inline de bot | Grade sob a bolha, altura 36, margem 5, raio 6, fundo translúcido sobre a bolha, hover/ripple `msgBotKb*`; teclado de reply substitui composer `[SRC]` | Só botões `web_app` em bloco accent raio 10 (`main.rs:5478-5500`); callback/url/switch_inline ausentes; sem reply keyboard | med | M | Modelo+: markup completo; grade h36 raio 6 `chip` translúcido; reply keyboard acima do composer |
| C13 | Reações: chips | Chips dentro/abaixo da bolha conforme layout, emoji+contador, escolhido destacado, avatares recentes; clique abre quem reagiu (abas por reação) `[EST]` | Chips abaixo raio 10 padding (7,2) fonte 12.5 (`main.rs:5445-5475`); sem avatares, sem lista de quem reagiu | low | M | Chip h≈24 raio 12, escolhido `chip_chosen`+texto accent; clique longo/menu → lista com abas |
| C14 | Reações: picker | Strip ao passar o mouse: altura 40, item 32, imagem 26, skip 7, botão expandir → painel completo com busca/categorias; animação de entrada `[SRC]` (`reactStrip*`) | Só no menu de contexto: 6 emojis fixos 18px `selectable_label` (`main.rs:5505-5525`); sem hover strip, sem painel, sem custom emoji | high | M | Strip flutuante 40/32/26/7 sobre a bolha no hover (delay ~300ms), expandir → EmojiPan de reações com busca |
| C15 | Enquete na bolha | Pergunta semibold, "Enquete anônima/Quiz", opções com radio/checkbox, após votar: % semibold + barra animada 300ms `historyPollDuration`, check na escolhida, rodapé "N votos" + avatares, quiz com explicação/acerto-erro `[SRC/EST]` | Botões de texto `✔ opção · % (votos)` (`main.rs:5376-5405`); sem barra, sem radio, sem tipo/anonimato, voto múltiplo impossível (clique envia 1 opção), sem fechar/retrair | med | M | Linhas de opção h≈36 com radio/checkbox 20, barra % animada 300ms cor accent, rodapé com votos; seleção múltipla + botão Votar |
| C16 | Scroll da conversa | Botão "ir ao fim" 52×62 ripple ⌀42 + badge de não-lidas após 480px de scroll (150ms); botão de menção; carregar antigas ao subir; nova mensagem não arrasta quem lê histórico `[SRC]` | `stick_to_bottom(true)` sempre (`main.rs:4818-4820`) — prende no fim; sem botão, sem paginação (80 msgs fixas), sem virtualização | high | M | Controlar offset: stick só se já no fim; botão to-down+ badge; `LoadHistory` paginado no topo preservando offset; `show_rows` |
| C17 | Seleção de mensagens/texto | Seleção de texto na bolha; modo seleção múltipla (checkbox, barra com encaminhar/excluir/copiar) `[EST]` | Sem seleção (label não-selecionável), sem multi-select; copiar só texto inteiro pelo menu | med | L | Label selecionável; modo seleção com barra superior de ações |
| C18 | Highlight de busca/pin | Fundo da mensagem pisca: fade-in 500ms, fade-out 3000ms `activeFadeIn/Out` `[SRC]` | Borda accent 1.5 permanente (`main.rs:5283-5287`) | low | S | Overlay `msgSelectOverlay` com fade 500/3000 e remoção automática |
| C19 | Sticker na conversa | Máx. 228–256, hora em pílula ao lado, clique abre pack, hover preview segurado `stickerPreviewBg` `[SRC/EST]` | 150×font_scale clamp 96–210 (`main.rs:5334`); meta em linha abaixo; sem pack/preview | low | S | Tamanho 256 máx.; meta em pílula `msgDateImgBg`; clique → pack |


## D. Composer, anexo, painel emoji/sticker/GIF

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| D1 | Ordem e altura da barra | Emoji · campo · anexo · mic/enviar; barra h46, botões 46×46 ripple ⌀40, campo mín. 36 máx. 224 `[SRC]` | **Anexo · emoji · campo · enviar** (`main.rs:4737-4789`); painel com margem 8 → barra ≈62; campo sem teto de altura | med | S | Reordenar; `inner_margin` 0 vertical; campo max 224 com scroll interno |
| D2 | Placeholder | "Write a message…" `placeholderFg`→`placeholderFgActive` no foco `[SRC]` | "Mensagem" (`main.rs:4760`); cor de placeholder é a do egui (token só usado no ícone de busca) | low | S | Hint "Escrever mensagem…"; cores placeholder/ativa por foco |
| D3 | Anexo | Menu do clipe: Foto/vídeo, Arquivo, Áudio, Localização, Contato, Enquete; seletor de arquivos do sistema; arrastar-e-soltar com overlay; colar imagem; preview com legenda/álbum/compressão `[EST]` | Toggle abre campo de **caminho digitado** `/home/voce/foto.jpg` (`main.rs:4713-4723`); sem picker, sem drag-drop, sem paste, sem preview/legenda visual | high | M | Menu de anexo com `menu_item`; file picker nativo (portal/rfd próprio); `dropped_files`+overlay; paste de imagem; modal de preview com legenda |
| D4 | Mic / gravar voz e vídeo | Mic vira enviar com texto; segurar/clicar grava voz (barra de gravação, lock, waveform, cancelar) e vídeo-redondo `[EST]` | Ícone Mic aparece sem texto mas clicar chama `send_composer` que retorna vazio (`main.rs:4775-4789` + `2015-2017`) — botão morto | high | L | Gravação de voz (cpal já existe p/ chamadas) com barra: timer, waveform, lock, enviar/cancelar; toggle vídeo |
| D5 | Painel emoji/sticker/GIF | Painel flutuante ancorado no emoji: abas Emoji/Stickers/GIFs, busca, categorias (recente/pessoas/natureza/comida/atividade/viagem/objetos/símbolos), grade emoji célula 37, header 33, footer 36 categorias, sticker 64, packs/trending/favoritos `[SRC]` (`defaultEmojiPan`) | Emoji abre **faixa inline** no composer só com stickers recentes 56px wrap (`main.rs:4675-4711`); sem emoji p/ inserir, sem GIF, sem busca/categorias/packs; hover diz "stickers recentes" | high | L | Painel flutuante ≈360×420 raio 6 sombra, abas, busca, categorias footer 36, grade 37/emoji 28, stickers 64 por pack, GIFs com busca |
| D6 | Autocomplete | `@` menções (linha h40, foto 33), `:emoji:`, comandos `/` do bot, sticker sugerido por emoji digitado `[SRC/EST]` | Nenhum (composer é TextEdit puro) | med | M | Dropdown acima do composer: menção h40/foto 33, emoji, comandos |
| D7 | Formatação ao escrever | Menu de contexto do campo: negrito/itálico/mono/spoiler/link/citação; atalhos Ctrl+B/I/U/K `[EST]` | Nenhum; entities nem no envio | med | M | Menu de formatação + atalhos, produzindo entities (C6) |
| D8 | Enviar: opções | Botão direito/longo no enviar: agendar, enviar sem som, quando online; ícone de agendadas no composer `[EST]` | Agendar/silenciosa só em "Mais recursos → Agendar" (`surface_ui.rs:1885`); enviar sem menu | med | S | Context menu no botão enviar (Schedule/Silent/WhenOnline) reusando surface |
| D9 | Estados do composer | Canal sem permissão: botão "Silenciar/Ativar notificações"; grupo restrito: aviso; bot: botão de menu/comandos; slow mode countdown `[SRC/EST]` | Composer sempre igual; sem botão largo `historyComposeButton` h46 | med | M | Modelo+: `can_send`, `is_channel_subscribed`; botão largo h46 semibold quando aplicável |
| D10 | Reply/edit/forward bars | Barra h49 sobre o composer: ícone em (13,13), barra vertical accent, autor semibold + trecho, X 49×49 ripple ⌀40; edição mostra o texto original `[SRC]` | Dentro do painel do composer com separador, título 11 "Responder", trecho 12, `small_button ✕` (`main.rs:4616-4673`); edição sem trecho; altura livre | med | S | Barra fixa 49, ícone 24 em (13,13), barra 2px accent, autor 13 semibold `accent_text`, X icon_button 40 |

## E. Topbar, fixada, busca na conversa, presença

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| E1 | Topbar completa | h54, avatar ⌀42 clicável (abre info), nome semibold 13 + verificado, status 13; direita: busca 40×54, telefone 40×54, menu ⋮ 44×54 `[SRC]` | Sem altura fixa (frame livre, `main.rs:4440`), avatar 42 não-clicável, sem busca, sem ⋮; extras fora do oficial: botão texto "🛍️ Mini app" e cadeado de secreto (`main.rs:4471-4497`) | high | M | Altura 54; clique no bloco nome/avatar → info (F1); busca (E3), telefone, ⋮ com menu do chat; mini app vira item do ⋮/botão do bot |
| E2 | Status/presença | "online" / "visto por último há X" / "N membros, M online" / "N inscritos" / "digitando…" / gravando/enviando foto `[SRC/EST]` | Só typing/online; senão `@user · tipo` (`main.rs:4453-4463`); typing é texto com pontos (oficial: "typing" + animação de pontos, ok) mas sem ações (recording/uploading) | med | M | Modelo+: `last_seen`, `member_count`, `online_count`, ação de presença tipada; formatar last-seen relativo |
| E3 | Busca na conversa | Barra substitui topbar: campo + calendário + "de: usuário" + contador "3 de 12" + ↑↓ navegar + X `[SRC/EST]` | Inexistente (só busca global na lista) | high | M | Barra de busca in-chat com navegação e highlight (C18), filtro por remetente/data |
| E4 | Barra de fixada | `historyPinnedBg`, barra vertical accent, "Mensagem fixada" semibold accent 13 + trecho, clique salta, X p/ desfixar/ocultar, contador quando várias `[SRC/EST]` | Fundo `panel` (token `pinned_bg` **0 usos**), título 11 strong, trecho 12, sem barra vertical, sem clique/X/contador (`main.rs:4585-4610`); só a última fixada do histórico carregado | med | S | `pinned_bg`, barra 2px, 13/13, clique→jump, X, ciclo entre fixadas |
| E5 | Banner de chamada de grupo | Barra accent com avatares sobrepostos dos participantes + "Entrar" `[EST]` | Barra accent com texto 📞 + botão "Entrar" (`main.rs:4531-4577`) — perto, sem avatares | low | S | Avatares sobrepostos ⌀24 shift 8 stroke 2; tirar emoji do texto |

## F. Configurações, perfil/info, "Mais recursos"

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| F1 | Painel de info (3ª coluna) | 292–392: foto grande, nome, @user/telefone/bio copiáveis, ações (mensagem, chamada, vídeo, silenciar, mais), abas Membros/Mídia/Links/Arquivos/Voz, admin/permissões `[SRC/EST]` | Inexistente — nenhum clique abre perfil; membros/admin só em aba de janela flutuante | high | L | SidePanel direita 292–392 (ou layer no narrow) com header, ações e abas; dados do core |
| F2 | Configurações | Seção própria em coluna: perfil editável, notificações, privacidade, dados, chat settings (tema/fonte/wallpaper), pastas, avançado, idioma, dispositivos `[EST]` | Modal com tema, slider de fonte, checkbox de notificação e lista de atalhos (`main.rs:4166-4233`) | high | L | Tela de settings em coluna com seções; reusar surface (privacidade/sessões) dentro dela |
| F3 | "Mais recursos" como janela crua | (Não existe no oficial — cada recurso mora no seu lugar: enquete no anexo, tópicos na lista, histórias na fileira, contas no menu) | Janela egui flutuante 520 "Mais recursos" com 8 abas `selectable_label`, sem `modal_frame`/véu, botões/checkboxes crus do egui (`surface_ui.rs:405-510`) | high | L | Dissolver abas nos lugares oficiais (D3 anexo→enquete, B9 histórias, A3 contas, F2 privacidade/sessões); o que sobrar vira box com `modal_frame` |
| F4 | Tópicos de fórum | Lista de tópicos como linhas de chat (ícone colorido do tópico, não-lidas, fixado) substituindo a lista ao abrir o grupo; conversa do tópico = conversa normal `[EST]` | Aba com `selectable_label` "📌 título (N não lidas)" e mensagens como texto `nome: texto` + composer próprio (`surface_ui.rs:698-770`) | med | M | Tópicos como `chat_row` adaptada; abrir tópico usa `ui_conversation` com `top_msg_id` |
| F5 | Comentários de canal | Thread abre como conversa (bolhas, composer) em coluna/layer `[EST]` | Lista de texto `nome: texto` + campo na aba Tópicos (`surface_ui.rs:755-790`) | med | M | Reusar bolhas/composer numa layer de thread |
| F6 | Contas múltiplas | Troca de conta no menu principal (avatares empilhados/expansível), badge por conta `[EST]` | Aba "Contas" na janela flutuante | low | M | Seletor de contas na gaveta (A3) |

## G. Media viewer, arquivos, player

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| G1 | Media viewer | Overlay `mediaviewBg #222222eb`: foto/vídeo centrado, header (autor/data), caption `mediaviewCaptionBg`, setas ‹ ›, zoom/pan, menu (salvar/compartilhar/encaminhar/excluir), contador; vídeo: controller 480×72 raio 9, play 40, seek 3px, volume 75, PiP, fullscreen, fade 150ms `[SRC]` | Inexistente — mídia só baixa (C9); nenhum overlay/zoom/controles | high | L | Overlay fullscreen com header/caption/setas/zoom; controller de vídeo nas métricas citadas; Esc/clique fora fecha |
| G2 | Download/upload | Progresso radial sobre a mídia/arquivo, cancelar, velocidade; toast "salvo em Downloads" `[SRC/EST]` | Sem progresso nem confirmação visual (status em texto na lista) | med | M | Radial 44 sobre o item + toast (L3) ao concluir |
| G3 | Player de música | Barra de player sobre a conversa (play, título, seek, velocidade, fechar) p/ áudio/voz `[EST]` | Inexistente | low | M | Barra h≈49 `mediaPlayerBg` com controles |

## H. Chamadas

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| H1 | Controles da chamada | Ícones próprios em círculos: mic, câmera, tela, encerrar (vermelho `callHangupBg`), aceitar (`callAnswerBg`); fundo `callBg #14191ff5`, nome `callNameFg`, status `callStatusFg #aaabac` `[SRC]` | Botões com **texto** `"mic"/"mudo"/"cam"/"cam off"/"tela"/"X"` 24px (`call_ui.rs:319-330,600-700`); cores hardcoded fora da paleta (`#0ac04e`, `#e13a3a`, `#2aabee`); tokens `call_bg/answer/hangup` **0 usos** | high | S | Ícones do `icons.rs` (Phone/Microphone/Camera/Close + novos MicOff/CamOff/Screen), fills da paleta, fundo `call_bg` |
| H2 | Avatar da chamada | Foto ou iniciais sobre gradiente oficial; anel de fala | Cor chapada por hash do nome, paleta própria de 7 cores claras (`call_ui.rs:268-280`) — diverge do gradiente/fórmula oficial | low | S | Reusar `paint_avatar_gradient` + `peer_color_index_for` |
| H3 | Vídeo 1:1 | Vídeo do par fullscreen, self-view PiP no canto (arrastável, espelhado), clique alterna, fullscreen, qualidade `[EST]` | Grade de tiles 16:9 raio 12 iguais p/ todos, inclusive 1:1 (`call_ui.rs:480-545`); `video_tile(..., speaking=false)` sempre — anel de fala nunca acende no tile | med | M | 1:1: fundo fullscreen + PiP 160×90 canto; grupo: grade com speaking real |
| H4 | Fingerprint da chamada 1:1 | 4 emojis de verificação visíveis na tela da chamada `[EST]` | Só texto "🔒 chamada 1:1 com DH E2E" (`call_ui.rs:455-461`) | med | S | Mostrar 4 emojis do DH (core já tem p/ secreto) sob o status |
| H5 | Barra minimizada | Barra `callBarBg #366693` (muted `#35495d`) no topo da janela, clique expande `[SRC]` | Pílula verde `#0ac04e` flutuante centrada com 📞 e texto "mic/mudo" (`call_ui.rs:720-778`) | low | S | Barra full-width h≈36 `call_bar`/`call_bar_muted` (adicionar tokens), ícones |
| H6 | Grupo: participantes | Grade/lista com vídeo, mic state, mão levantada, convidar, pin de participante `[EST]` | Lista de cards raio 12 com texto "mudo/mic/som" à direita (`call_ui.rs:548-640`); sem convidar/mão/pin | med | M | Ícones de estado, ações por participante, convidar |

## I. Chat secreto

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| I1 | Header secreto | Igual à topbar (54, avatar 42), nome verde com cadeado, status, ⋮ `[EST]` | Avatar 40, nome "🔒 nome" com emoji, botão texto "Menu" (`main.rs:3732-3762`) | low | S | Avatar 42, Icon::Lock 14 antes do nome, ⋮ `MoreVertical` |
| I2 | Composer secreto | Igual ao normal: emoji/sticker, anexo, campo, enviar; timer no menu `[EST]` | Anexo · campo · enviar, sem emoji/sticker (`main.rs:3880-3912`) — apesar de o README anunciar sticker secreto | med | S | Mesmo composer do normal (D1/D5) com envio secreto |
| I3 | Bolha secreta | Mesma geometria da bolha normal (máx. 430, meta `msgDate*`, checks ícone, TTL como relógio pequeno) `[EST]` | Máx. 72%/560, meta `muted` 10.5, checks em texto "✓✓" verde, TTL emoji ⏱, mídia "📎 label" + botão texto (`main.rs:5033-5121`) | low | S | Reusar `bubble()` com flags secret/ttl; máx. 430 |
| I4 | Verde secreto | Verde do nome/badge consistente com o tema `[EST]` | `#0ac04e` hardcoded em 4 lugares (`main.rs:3711,4933,5038` + call) sem token | low | S | Token `secret_green` na Palette (dark/light) |
| I5 | Fingerprint | Emojis + hash, com opção de comparar/QR `[EST]` | Modal com emojis 36 + hex mono + copiar (`main.rs:4057-4100`) — ok, sem QR | low | S | QR do hash (desenho próprio) opcional |

## J. Mini apps (chrome)

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| J1 | Header do mini app | Avatar do bot + nome, ⋮ (recarregar, compartilhar, configurações, fechar), expandir/fullscreen, fechar X; cor do header do bot `[EST]` | h52 com título 16 + "mini app · bot" 11, botões texto "Fechar"/"⚙"/"←" (`miniapp_ui.rs:888-920`); sem avatar, sem menu, sem expandir | med | M | Header 52: avatar 36, nome semibold 14 + @bot 12, ícones Settings/MoreVertical/Close; menu com reload/share |
| J2 | Janela/expansão | Abre como painel que expande (drag p/ fullscreen) ou janela separada; largura acompanha a conversa `[EST]` | Substitui a conversa, conteúdo capado 560 centrado (`miniapp_ui.rs:955-960`), sem drag-expand nem janela separada | med | M | Largura = coluna da conversa; botão expandir → fullscreen; opção janela própria |
| J3 | Loading | Barra de progresso/spinner com logo do bot enquanto carrega `[EST]` | Sem indicador (tela em branco até pintar) | low | S | Overlay de loading com avatar do bot + spinner até 1º paint |
| J4 | Popups do WebApp | Box do sistema: título, mensagem, botões light/destructive lado a lado, véu `[EST]` | Janela egui crua "Mini App" sem `modal_frame`/véu, botões crus (`main.rs:2637-2670`) | low | S | `modal_frame` + véu + botões light (destructive em `danger`) |
| J5 | MainButton | Botão inferior inset, h≈48, raio ≈10, progresso = spinner no botão, cor do bot `[EST]` | h46 raio 10 (perto), progresso = prefixo "⏳ " no texto (`miniapp_ui.rs:696-720`) | low | S | Spinner desenhado + texto; h48 |

## K. Login

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| K1 | Tela inicial / QR | "Start Messaging" → QR p/ escanear (Settings → Devices no celular) + link "logar com telefone" `[EST]` | Sem QR; fluxo começa pedindo api_id/api_hash (necessário p/ cliente de terceiros, mas sem explicação visual de QR) | med | L | QR login via MTProto (`auth.exportLoginToken`) como tela padrão pós-setup |
| K2 | Telefone | Seletor de país (bandeira+nome+DDI), campo formatado, validação, shake 300ms/4px em erro `[SRC/EST]` | Campo livre "+55…" (`main.rs:3155-3198`), sem país/formato/shake | med | M | Dropdown de países + máscara; shake `shakeDuration/Shift` |
| K3 | Código | Campo de código com foco automático, reenvio com countdown, "código enviado p/ o app/SMS", voltar `[EST]` | Campo simples + botão Entrar, sem reenvio/voltar/countdown (`main.rs:3199-3236`) | med | S | Autofocus, reenviar com timer, voltar p/ telefone |
| K4 | Senha 2FA | Campo com mostrar/ocultar, dica, "esqueci a senha" `[EST]` | Campo password + dica, sem olho/recuperação (`main.rs:3237-3276`) | low | S | Toggle olho; link de recuperação |
| K5 | Visual do login | Logo, título 28, subtítulo, campo sublinhado `activeLineFg`, botão primário raio 3 h≈40 `[SRC/EST]` | Logo = círculo accent com avião Send (ok como próprio), título "Telegram Rust" 28 strong, campos egui crus com borda de caixa (`main.rs:3065-3114`) | low | S | Campos underline (linha `inputBorderFg`→`activeLineFg` no foco), labels flutuantes |

## L. Menus, modais, notificações, vazios, toasts

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| L1 | Menu de contexto da mensagem | Reações strip no topo + itens com ícone: responder, copiar, encaminhar, fixar, editar, selecionar, excluir; submenus; animação abrir 200/fechar 150 (opacidade 0.2→1, escala) `[SRC]` | Itens com ícone ok (`main.rs:5503-5578`), mas sem "Selecionar", sem animação de abertura (egui instantâneo), reações são a fileira de 6 (C14) | low | M | Animação de popup 200/150; item Selecionar (C17) |
| L2 | Modais (box) | Raio 3, título 17 semibold h56 em (23,20), largura 320/364, botões light à direita h36 14 semibold, véu `layerBg`, abrir/fechar 200ms `[SRC]` | `modal_frame` ok, mas título é o da janela egui (não 17 semibold em 56), botões crus do egui alinhados à esquerda (`main.rs:3989-4365` passim), sem animação de escala/fade do box (só véu) | med | M | Header próprio 56/17 semibold + X 56×56; botões light h36 à direita; fade+scale 200ms |
| L3 | Toasts | `toastBg #000000b2` raio 9, padding (19,12), min 160 máx. 380, some sozinho; usado p/ copiar/salvar/erro `[SRC]` | Inexistente — feedback vai p/ `self.status`, texto 11px na lista (`main.rs:3563-3567`), invisível se a lista está oculta | med | S | Sistema de toast inferior centrado nas métricas citadas; migrar status transitórios |
| L4 | Notificações desktop | Custom 320×≥80, foto 62 em (9,9), nome+texto, botões responder/marcar lido, som, agrupamento; respeita mute do chat e "não mostrar preview" `[SRC/EST]` | `notify-send -a "Telegram Rust" título corpo` (`main.rs:196-202`), sem foto/ações; notifica mesmo chat silenciado (modelo sem mute) e com preview sempre; suprime só o chat aberto, não janela focada | med | M | Modelo+: mute; `notify-send -i avatar -A` ações ou notificação própria; opção ocultar preview; não notificar com janela focada no chat |
| L5 | Badge na bandeja/taskbar | Contador `trayCounterBg #f23c34` (muted `#888888`) `[SRC]` | Nenhum badge/ícone de bandeja | low | M | Ícone de bandeja com contador de não-lidas (não-muted) |
| L6 | Vazios | Sem chat selecionado: pílula de serviço centrada; conversa vazia: ilustração + "Nenhuma mensagem ainda"; busca sem resultado: texto + sugestões `[EST]` | Pílula ok (`main.rs:4405-4420`); conversa vazia = "Sem mensagens"/"carregando…" texto muted; busca = "Nada encontrado" | low | S | Vazios com ícone+texto+ação; spinner radial no loading |
| L7 | Tooltips | `tooltipBg/Fg/Border` por tema, delay curto, nos botões de ícone `[SRC]` | `on_hover_text` do egui com visual padrão (não usa tokens de tooltip — nem existem na Palette) | low | S | Tokens tooltip dark `#16222d/#d4e0ea`, claro `#eef2f5/#5d6c80`; aplicar via Visuals |
| L8 | Scrollbars | Lista: w10 raio 2 thumb mín. 20, some após 1000ms parado (fade 150); conversa: w12 raio 3 cores `historyScroll*` ajustadas ao wallpaper `[SRC]` | `bar_width 10, handle_min 20` global (`theme.rs:848-854`); sem auto-hide, sem variante da conversa, cores do egui | low | S | Scrollbar fina translúcida com fade-out; variante conversa w12 |
| L9 | Passcode lock | Trava local com senha + auto-lock, tela de bloqueio, ícone cadeado na lista `[EST]` | Inexistente (cadeado da topbar é p/ chat secreto) | med | M | Passcode local (hash) + auto-lock + tela de bloqueio |
| L10 | Atalhos | Ctrl+F busca in-chat, Ctrl+↑/↓ navegar chats, Ctrl+Tab, Delete, etc. `[EST]` | Ctrl+K, Ctrl+1..9, Esc, ↑ editar (`main.rs:2993-3064`) | low | S | Adicionar Ctrl+F (E3), Ctrl+↑/↓ troca de chat |

## M. Histórias (player) e enquete-criação

| # | Item | Original | Nosso agora | Sev | Esf | Fix exato |
|---|---|---|---|---|---|---|
| M1 | Player de story | Overlay fullscreen 9:16 centrado sobre fundo escurecido, segmentos de progresso no topo, header avatar+nome+hora, caption, reply + coração/reação embaixo, clique lados navega, segurar pausa, menu ⋮ `[EST]` | Inline dentro da janela "Mais recursos": segmentos 4px ok, mas mídia máx. h460, sem overlay/caption/reply/reação, botões texto (`surface_ui.rs:871-1010`) | high | M | Overlay fullscreen 9:16, header/caption/reply+reação, zonas de clique laterais |
| M2 | Criar enquete | Box: pergunta, opções dinâmicas com +/remover e contador, toggles anônima/múltipla/quiz, explicação do quiz, criar `[EST]` | Aba com textarea "uma opção por linha", quiz por número digitado, sem anônima/explicação (`surface_ui.rs:519-565`) | med | M | Box de criação com opções dinâmicas e toggles (a partir do anexo D3) |
| M3 | Inline bots | Resultados em grade/painel sobre o composer ao digitar `@bot`, com thumbs `[EST]` | Digitar `@bot q` + Enter **abre a janela flutuante** na aba Inline (`main.rs:2020-2036`); resultados são botões de texto (`surface_ui.rs:583-615`) | med | M | Painel de resultados ancorado no composer com thumbnail/título/descrição |

---

## Resumo executivo

**96 gaps** — severidade: **21 high · 47 med · 28 low**; esforço: **40 S · 45 M · 11 L**.
Por tela: janela/menu 6, lista/pastas/busca 13, conversa/bolhas 19, composer/painel 10,
topbar/fixada/busca-in-chat 5, settings/perfil 6, media viewer 3, chamadas 6, secreto 5,
mini apps 5, login 5, menus/modais/notificações 10, histórias/enquete/inline 3.

- **O que já está fiel** (não re-reportar): paleta Night/Default, métricas estruturais
  (lista 260–540/5:14, linha 62/avatar 46, topbar 54/avatar 42, composer 46, trilho 72,
  bolha máx. 430 padding 11/8 raio 6), Open Sans embutida, wallpaper procedural, ripple
  650/200, menus com ícone 24, gradiente de avatar pela fórmula oficial, véu/modal/menu
  translúcidos, chips de reação, barra de fixada/resposta existentes (com os desvios
  E4/D10), stories com player funcional (fora do lugar, M1), mini app com Main/
  SecondaryButton e header colorido pelo bot.
- **Padrão dos gaps:** a *casca* (tokens/métricas) está fiel; o que falta é
  **superfície**: telas inteiras ausentes (info/perfil F1, settings F2, media viewer G1,
  busca in-chat E3, painel emoji/GIF D5, gaveta A3, stories row B9) e **conteúdo rico
  da bolha** (mídia inline C9/C10, entities C6, agrupamento/rabo C1, datas C2/C3).
  A janela "Mais recursos" (F3) concentra recursos que no oficial moram em outros
  lugares — dissolvê-la fecha vários itens de uma vez.
- **Tokens definidos e nunca usados** (sintoma): `badge_muted`, `reply_bar_in/out`,
  `pinned_bg`, `service_fg`, `icon_fg_over`, `box_title`, `light_button_fg`,
  `button_hover`, `call_bg/answer/hangup`, `link_out` — 0 usos fora de `theme.rs`.

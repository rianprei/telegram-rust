# AUDIT FRONT B — Interação / animação / comportamento vs Telegram Desktop oficial

Data: 2026-12-28 · Escopo: read-only, `crates/app/src/` (principalmente `main.rs` 5.658 linhas,
`theme.rs`, `icons.rs`, `runner.rs`) contra `docs/UI-FIDELITY-SPEC.md` §4 (animações) e
comportamento público do tdesktop (wiki oficial de atalhos, fonte pública, changelog).
Só gaps verificados no código. Severidade: P0 quebra uso diário · P1 diferença visível
constante · P2 polimento perceptível · P3 detalhe. Esforço: S <½ dia · M ½–2 dias ·
L 3–5 dias · XL >1 semana (inclui core quando anotado).

## Resumo executivo

A base visual já tem ripple fiel (650/200ms), véu de modal com fade 200ms, hover
instantâneo e fade de conversa 200ms. O que falta é quase tudo que é **movimento e
gesto**: nenhuma animação de envio, menu/modal sem animação de abertura/fechamento do
painel em si, sem slide de seção/pasta, sem scroll animado/inércia própria, sem
drag&drop, sem gravação de voz (mic é decorativo), atalhos ~6 de ~60, mouse só
clique esquerdo + menu de contexto da bolha. Entidades de texto (link, spoiler,
código, negrito) nem chegam ao modelo — spoiler é exibido em texto puro.

## Matriz de gaps

### A. Animações de transição

| Item | Original (exato) | Nosso agora (evidência) | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Envio de mensagem | `MessageSendingAnimationController`: bolha nasce do composer e voa/assenta no histórico; item novo revela em 150ms (`kItemRevealDuration`); relógio "enviando" até ack | Sem inserção otimista fora da demo: `send_composer` só manda `Command::SendText` e espera evento (`main.rs:2055-2080`); bolha aparece de uma vez, sem reveal | P1 | L | Inserir bolha local `pending` com relógio no envio; animar offset Y+opacidade 150ms ease-out na entrada; reconciliar id no ack sem reanimar |
| Troca de conversa (2 colunas) | Conteúdo troca com fade/slide curto; top bar anima 200ms (`topBarDuration`) | Fade 200ms da conversa inteira a partir de opacidade 0.25 (`main.rs:4424-4430`) — próximo, mas top bar/composer também esmaecem e não há slide | P3 | S | Aplicar fade só ao histórico; top bar com slide vertical 200ms |
| Slide 1 coluna / voltar | Slide 240ms, deslocamento 100px, `easeOutCirc`, com fade do fundo (`slideDuration/slideShift`, spec §4) | Troca instantânea lista↔conversa no estreito (`main.rs:3279-3281,4434-4437`); `anim::SLIDE=0.240` existe e nunca é usado (`theme.rs:315`) | P1 | M | Estado de transição com snapshot/offset: conversa entra de +100px→0 em 240ms easeOutCirc; voltar inverte |
| Menu principal (gaveta) | Drawer 274px desliza da esquerda sobre véu `layerBg`, capa 134px (spec §2.1) | É um `menu_button` dropdown do egui (`main.rs:3421`), sem drawer, sem capa, sem slide | P1 | M | Painel lateral 274px com slide 240ms + véu clicável; itens atuais migram p/ ele |
| Painel de perfil / 3ª coluna | Coluna 292–392px desliza (`prepareThirdSectionAnimation`); clicar no cabeçalho abre | Não existe; cabeçalho não é clicável (`main.rs:4438-4463`), nenhum painel direito | P1 | XL | 3ª coluna redimensionável 292–392 com slide 200ms; clique avatar/nome abre, Esc fecha |
| Troca de pasta | Slide da lista 200ms, swipe 140ms (`dialogsFilterSlideDuration/Swipe`) | Troca instantânea do filtro (`main.rs:3412-3414` e abas `3535-3558`); sem swipe | P2 | M | Animar offset X da lista na direção da pasta (200ms); gesto horizontal no trilho/lista |
| Modal (box) abrir/fechar | 200ms fade+leve escala do box e do véu (`boxDuration`) | Só o véu esmaece (`theme.rs:654-680`); `egui::Window` surge some instantâneo, fechar não anima (`main.rs:4006ff`); clicar no véu não fecha (véu é só pintura, sem `interact`) | P2 | M | Escala 0.96→1 + opacidade 200ms no frame; estado `closing` p/ animar saída; clique no véu fecha (exceto confirmações destrutivas) |
| Menu de contexto/popup | Abre 200ms / fecha 150ms; painel começa opacidade 0.2, largura 0.5→1 em 60% do tempo, altura 0.3→1 em 90% (`defaultPanelAnimation`, spec §4) | Popup do egui instantâneo nos dois sentidos (`main.rs:5505`, `theme.rs:697` só frame estático); `MENU_OPEN/CLOSE` definidos e não usados (`theme.rs:316-317`) | P2 | M | Menu customizado (Area) com a curva do painel ancorada no clique; fechar 150ms |
| Reação (burst) | Emoji anima ao reagir (compacta no chat, grande ao segurar); chip entra com escala; quem reagiu no hover | Chip estático, clique alterna sem animação (`main.rs:5465-5492`); reações rápidas 18px estáticas (`5510-5525`) | P2 | M | Escala 0.6→1.15→1 do chip 200ms; hover na reação rápida amplia 1.3×; tooltip com quem reagiu |
| Hover / press | Hover instantâneo (sem fade); feedback animado é ripple 650/200 | Igual: hover instantâneo (`chat_row` `main.rs:5140-5146`, `menu_item` `theme.rs:740`) + ripple fiel (`theme.rs:589-646`). **OK, sem gap** — exceto botões genéricos do egui (`ui.button`) sem ripple: busca, modais, enquete | P3 | S | Trocar `ui.button` restantes por botão próprio com ripple |
| Ponto online | Aparece/some com fade 150ms (`dialogsOnlineBadgeDuration`) | Surge/some instantâneo (`main.rs:4897-4902`) | P3 | S | `animate_bool_with_time` 150ms na escala/opacidade do ponto |
| Placeholder composer | Fade 100ms ao focar/digitar | Hint do egui some instantâneo (`main.rs:4759-4763`) | P3 | S | Placeholder próprio com fade 100ms |
| Botão mic↔enviar | Transição 120ms (`historyRecordVoiceDuration`) | Troca de ícone instantânea (`main.rs:4781-4789`) | P3 | S | Crossfade/rotação 120ms entre mic e avião |
| Shake de erro | 300ms, deslocamento 4px (código/senha errados) | Erro só vira texto vermelho (`main.rs:3566-3570`) | P3 | S | Shake no campo em erro de login/código |
| Data flutuante no scroll | Pílula da data aparece ao rolar, fade 200ms (`historyDateFadeDuration`) | Não há separadores de data nem pílula: loop de mensagens direto (`main.rs:4832-4848`) | P1 | M | Separador por dia + pílula flutuante durante scroll, fade out 200ms após parar |

### B. Scroll

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Scrollbar | Lista: 10px raio 2; conversa: 12px raio 3, cores próprias sobre wallpaper; aparece 150ms, some após 1000ms parado (spec §2.6/§4) | Uma config global `bar_width=10`, `handle_min_length=20`, sem cores/raio (`theme.rs:847-851`); conversa igual à lista | P2 | S | Estilo por área: histórico 12px + tokens `historyScroll*`; lista 10px + `scrollBar*` |
| Inércia/suavidade | Scroll animado com easing próprio; Shift+roda acelera; Ctrl/Shift+roda acelera lista; PageUp/Down, ↑/↓ navegam | ScrollArea padrão do egui, nenhuma config de velocidade/teclas (`main.rs:3584,3649,3941,4814`); Shift+roda não tratado | P2 | M | Interceptar delta: Shift ×4; teclas de navegação quando histórico focado |
| Middle-drag autoscroll | Arrastar com botão do meio rola o chat (wiki Mouse) | Sem tratamento de botão do meio em todo `app/src` (grep `middle_clicked` = 0) | P3 | S | Autoscroll proporcional ao deslocamento enquanto botão do meio pressionado |
| Posição ao abrir / não-lidas | Abre na primeira não-lida com barra "mensagens não lidas" (32px) quando há muitas; senão no fim | Sempre colado no fim (`stick_to_bottom(true)`, `main.rs:3942,4815`), sem barra de não-lidas, `open_chat` zera unread na hora (`1877`) | P1 | L | Guardar `first_unread_id`; abrir rolado até ele com barra; marcar lido ao passar dela |
| Botão ir-ao-fim + contador | 52×62, aparece após 480px de scroll, fade 150ms, badge ⌀22 com nº de não-lidas abaixo (spec §2.4) | Não existe | P1 | M | Overlay canto inferior direito quando offset>480; clique rola animado ao fim; badge com unread abaixo da viewport |
| Botões menção/reação | Botão `@` salta p/ menções não-lidas; botão de reação salta p/ reações não vistas (com animação) | Não existem; modelo nem tem menção não-lida (`ChatSummary`, `core/model.rs:25-52`) | P2 | L | Core: `unread_mentions/reactions`; botões empilhados acima do ir-ao-fim |
| Jump animado (pinned/reply/busca/data) | Clique rola suavemente até a mensagem e destaca: fade-in 500ms, fade-out 3000ms (`activeFadeIn/OutDuration`) | Ver seção G: nenhum jump rola; highlight é borda permanente | P1 | M | Infra única `jump_to(msg_id)`: scroll animado + highlight com fade 500/3000 |

### C. Teclado (wiki oficial × nosso)

Nosso total: Ctrl+K, Ctrl+1..9, Esc, Enter/Ctrl+Enter, Shift+Enter, ↑ editar
(`main.rs:2993-3063,3916,4727,4781`). Faltam, verificados ausentes:

| Grupo | Original | Gap nosso | Sev | Esf |
|---|---|---|---|---|
| Chats | Ctrl+PageDown/Up ou Alt+↓/↑ próximo/anterior; Ctrl+Tab/Shift+Tab switcher de recentes (Q fecha); Ctrl+Alt+Home/End primeiro/último; Ctrl+\ menu do chat; Ctrl+R marcar lido; Ctrl+O anexar | Nenhum | P1 | M |
| Pastas | Ctrl+Shift+↓/↑ pasta abaixo/acima; Ctrl+1..8 pasta (1=Todas, 8=última) | Ctrl+2..9 = pastas em ordem — **Ctrl+9 nosso abre 8ª pasta, oficial abre Arquivados**; sem Ctrl+Shift+setas | P2 | S |
| Jump | Ctrl+0 Salvos; Ctrl+9 Arquivados; Alt+Enter fim do chat/topo da lista; Ctrl+1..8 chat fixado (sem pastas) | Nenhum (Ctrl+0/9 têm outro significado/nenhum) | P2 | M |
| Mensagens | Ctrl+↑/↓ responder anterior/próxima (↓ além da última cancela); Delete exclui selecionada; Ctrl+S stash do rascunho; Ctrl+Shift+V colar sem formatação; Ctrl+R gravar voz | Só ↑ editar última | P1 | M |
| Busca | Ctrl+F buscar no chat aberto; Ctrl+J contatos; Tab foca busca | Ctrl+K nosso foca busca global — oficial Ctrl+K no composer é **criar link**; sem busca no chat | P1 | L |
| Formatação | Ctrl+B/I/U, Ctrl+Shift+X/M/N/P/., Ctrl+K link (sobre seleção) | Composer é texto puro, sem entidades | P1 | XL |
| Janela | Ctrl+W fechar p/ tray, Ctrl+Q sair, Ctrl+M minimizar, Ctrl+L travar, Shift+? lista de atalhos | Nenhum; fechar janela encerra (`runner.rs:431-432`) | P2 | M |
| Mídia/InstantView | Espaço/K play, ←/→, J/L seek, 0-9 %, ,/. frame, H/V flip, Ctrl+roda zoom, meio-clique fit, duplo-clique fullscreen | Sem viewer de mídia próprio p/ aplicar | P2 | XL |

Fix: tabela de atalhos central em `handle_shortcuts` respeitando foco (composer ×
lista × modal), corrigir Ctrl+9→Arquivados e Ctrl+0→Salvos, Ctrl+F busca no chat.

### D. Mouse e gestos

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Menu de contexto da linha do chat | Botão direito: arquivar, fixar, silenciar, marcar lido, apagar, sair… | `chat_row` só `Sense::click`, sem `context_menu` (`main.rs:5122-5246`) — arquivar/silenciar inacessíveis pela lista | P0 | M | Context menu na linha com ações + ripple/hover já existentes |
| Duplo-clique na mensagem | Responder (wiki Mouse) | Sem `double_clicked` em todo app | P2 | S | Duplo-clique na bolha = Reply |
| Ctrl+clique chat / Alt+clique | Nova janela / preview rápido do chat | Sem tratamento de modificadores no clique | P3 | L | Alt+clique preview overlay; Ctrl+clique janela separada (runner multi-viewport) |
| Botão direito no Enviar | Enviar sem som / agendar | `icon_button` só clique esquerdo (`icons.rs:368-400`) | P2 | M | Context menu no enviar: silencioso, agendar (core já tem schedule em surface) |
| Hover no timestamp | Tooltip com data/hora completa + info (editada, views) | Meta é texto estático, sem hover (`main.rs:5423-5452`) | P3 | S | `on_hover_text` com data completa |
| Tooltips | Nos ícones do cabeçalho/composer, após delay curto | Existem em alguns (`3891,4472,4489,4506,4742,4790`); mic mostra "Enviar" mesmo sendo mic (`4790-4794`); lista/bolha sem nenhum | P3 | S | Corrigir tooltip do mic; adicionar nos demais ícones |
| Seleção de mensagens | Arrastar fora das bolhas seleciona várias (checkbox, barra de ações) | Sem modo seleção (grep vazio); exclusão é 1 a 1 | P1 | L | Drag-select + barra superior (encaminhar/excluir/copiar) |
| Drag mensagem → chat | Arrastar mensagem p/ lista encaminha | Não existe | P3 | M | Drag source na bolha, drop target nas linhas |
| Drag reorder fixados | Arrastar p/ reordenar chats fixados | Não existe | P3 | M | Drag vertical entre fixados |
| Swipe (trackpad/toque) | Swipe troca pasta; no Android swipe responde/arquiva | Nenhum gesto horizontal tratado | P2 | M | Swipe na lista = pasta; na bolha (Android) = responder |
| Hover quick-reaction | Passar o mouse na bolha mostra reação rápida/responder [EST observação cliente atual] | Só via botão direito | P3 | M | Strip flutuante no canto da bolha em hover |

### E. Composer, voz, drag&drop, entidades

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Gravar voz | Segurar mic grava (timer, waveform, deslizar p/ cancelar, travar p/ hands-free, prévia/trim); Ctrl+R | Mic é decorativo: clique chama `send_composer` com texto vazio e retorna (`main.rs:4785,4796-4800`); nenhuma gravação | P0 | XL | Captura de áudio + UI de gravação (dot pulsante, timer, slide-cancel, lock) + envio voice |
| Drag&drop arquivos | Arrastar p/ janela: overlay, diálogo foto×arquivo, legenda, álbum até 10 | Zero `dropped_files/hovered_files` no app; anexar = digitar caminho num campo de texto (`main.rs:4712-4722,4740-4746`) | P0 | L | Drop overlay + caixa de envio (compressão on/off, legenda, múltiplos); botão anexo abre file picker |
| Colar imagem | Ctrl+V cola screenshot → caixa de envio | TextEdit cola só texto | P1 | M | Interceptar paste de imagem do clipboard |
| Ordem do composer | Emoji · campo · anexo · mic/enviar | Anexo · emoji · campo · enviar (`main.rs:4740-4801`) | P2 | S | Reordenar; emoji abre painel (hoje abre stickers recentes, `4748`) |
| Painel emoji/stickers/GIF | Popup ancorado ou coluna direita em janela larga, com slide; categorias, busca | Faixa inline de stickers recentes acima do composer, surge instantânea (`4669-4710`) | P2 | L | Popup 200ms com abas Emoji/Stickers/GIF |
| Entidades/formatação | Negrito, itálico, link clicável (hover sublinha, tooltip URL), menção, hashtag, código, quote, spoiler | `MessageItem` não tem entidades (`core/model.rs:75-106`); texto é `ui.label` puro (`main.rs:5376-5382`): **link não clica, spoiler aparece revelado, código sem destaque** | P0 | XL | Core: entidades no modelo; render por spans clicáveis; spoiler com shimmer + clique revela; código com botão copiar no hover |
| Link preview | Card com barra lateral, título, descrição, foto 100px; hover/clique abre | Ausente (sem webpage no modelo) | P2 | L | WebPage no modelo + card na bolha |
| Seleção/cópia de texto | Selecionar trecho (Alt+arrastar sobre link), Ctrl+C copia formatado; menu "Copiar" | Só "Copiar texto" inteiro no menu (`5562-5567`); seleção entre bolhas impossível | P2 | L | Seleção por spans + copiar trecho |
| Rascunho sincronizado | Draft sincroniza entre aparelhos em tempo real (`saveDraft`), aparece na lista com "Rascunho:" vermelho | Local: `drafts.json` gravado só ao trocar de chat (`main.rs:176-192,1851-1862`); draft do servidor mesclado 1× ao carregar diálogos (`946-953`), sem sync ao digitar nem update ao vivo; crash perde o digitado | P1 | M | Debounce `saveDraft` ao digitar; aplicar `updateDraftMessage`; persistir local a cada mudança |
| Typing / ações | "digitando…" pontos animados; variantes: gravando voz, enviando foto/arquivo, escolhendo sticker; nome de quem digita em grupo | Só "digitando" + 1-3 pontos trocando a cada 400ms no cabeçalho/lista (`4855-4865`); linha secreta estática "digitando…" (`4996`); sem variantes nem autor | P2 | M | Ações tipadas do core + dots com fade escalonado |
| Reply/edit bars | Barra 49px desliza ao abrir; clique na barra salta p/ original (Ctrl+clique wiki); quote na bolha clicável salta+destaca | Barras surgem instantâneas (`4616-4668`); quote é frame estático não clicável (`5317-5331`) | P2 | M | Slide 200ms das barras; quote/barra clicáveis → `jump_to(reply_to)` |

### F. Bolha: metadados e estados

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Relógio enviando | Ícone relógio até ack, depois ✓, lido ✓✓ (transição animada) | Sem estado pendente: só ✓/✓✓ por `id <= read_outbox_max_id` (`5437-5446`); troca instantânea | P2 | M | Estado `pending` (ver envio) + crossfade relógio→✓→✓✓ |
| Checks na lista | ✓/✓✓/relógio na prévia da linha | Linha não mostra checks (`5190-5242`) | P2 | S | Ícone antes da prévia quando `outgoing_last` |
| Encaminhado de | Cabeçalho "Encaminhado de X" clicável (abre origem) | Modelo sem `forwarded_from`; nada renderizado | P1 | M | Campo no core + cabeçalho na bolha |
| Editada/views/fixada | Ícones: lápis discreto/"editada", olho+views, pin | Palavras de texto na meta: "editada ·", "fixada ·", views sem olho (`5424-5436`) | P3 | S | Ícone olho p/ views; manter "editada" texto (oficial também é texto) |
| Agrupamento | Bolhas do mesmo autor coladas (margem topo 0), rabo só na última, avatar/nome só na 1ª | Espaço fixo 4px entre todas (`4847`), rabo em todas (canto reto sempre, `5283-5297`), nome em todas | P2 | M | Agrupar por autor/janela de tempo; rabo+avatar só nas pontas do grupo |
| Serviço/data | Pílulas centradas (entrou, fixou, data) | Mensagens de serviço não têm render próprio | P2 | M | Tipo serviço no modelo + pílula `msgServiceBg` |

### G. Jumps e busca

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Barra de fixada | Clique salta p/ fixada; várias: clique cicla, botão lista todas | Barra estática não clicável, só a última fixada **do histórico carregado** (`4560-4587`) | P1 | M | Clique → `jump_to`; contador/ciclo; buscar pin do servidor |
| Busca no chat | Ctrl+F: barra com contador, ↑/↓ entre resultados, calendário p/ jump-to-date, busca por autor | Só busca global substituindo a lista (`3573-3631`); sem busca no chat, sem calendário | P1 | L | Barra de busca in-chat + navegação + jump-to-date |
| Resultado de busca → jump | Abre chat rolado no resultado, highlight fade 500/3000 | Seta `highlight_msg` e abre (`3627-3628`), mas nada rola até ela (sem `scroll_to` no app; `stick_to_bottom` manda p/ fim) e highlight é borda permanente até abrir outro chat (`5276-5282`) | P1 | M | `jump_to` com scroll animado + fade do highlight; carregar contexto ao redor se fora dos 80 |
| Jump-to-date | Clique na data/calendário salta p/ o dia | Ausente (sem separadores de data) | P2 | M | Calendário na busca do chat |

### H. Janela, layout, sistema

| Item | Original | Nosso agora | Sev | Esf | Fix spec |
|---|---|---|---|---|---|
| Tamanho/persistência | Padrão 800×600, mín 380×480; lembra tamanho/posição/largura da lista e da 3ª coluna | 1180×760 fixo, mín 360×560, nada persistido (`main.rs:92-93`); largura da lista não salva | P2 | M | Persistir geometria + largura da lista; mín 380×480 |
| Resize da lista | Arrastar borda 260–540, animação 120ms ao colapsar p/ coluna de avatares 66px | `SidePanel` redimensionável 260–540 (`3292-3305`) mas sem coluna-avatares 66px nem animação | P2 | M | Abaixo de ~150px colapsa p/ 66px só avatares com animação 120ms |
| Layout estreito | 1 coluna abaixo da soma dos mínimos; pastas viram abas; slide entre lista/chat | Corte fixo 720px, 1 coluna + abas de pasta (`3279-3281,3528-3560`) — próximo; sem slide (ver A) e trilho some sem animação | P3 | S | Derivar corte dos mínimos (72+260+380); animar |
| Escala de interface | 75–300% tudo escala | Zoom de fonte 85–130% (`theme.rs:865`) | P3 | M | Zoom global 75–300% |
| Tray | Ícone na bandeja com contador vermelho (silenciados cinza), menu abrir/silenciar/sair; fechar minimiza p/ tray (configurável); Ctrl+W idem | Sem tray algum (grep vazio); fechar encerra o processo (`runner.rs:583,431-432`) | P1 | L | StatusNotifierItem/tray + contador + fechar→tray opcional |
| Badge/contadores | Badge silenciado cinza, menção `@`, contador no tray/taskbar | `ChatSummary` sem `muted`/menção: badge sempre azul (`5221-5240`), pasta soma tudo incl. silenciados (`3350-3356`), cap "99+" | P2 | M | `muted`+`unread_mentions` no core; badge cinza/@; sem cap 99+ |
| Notificações | Popup próprio 320px clicável (abre chat), som, flash taskbar, respeita silenciado/horário, esconde preview opcional | `notify-send` fire-and-forget (`194-203,1795-1823`): clique não abre chat, ignora silenciado (sem campo), sem som | P1 | L | Notificação com ação de clique (D-Bus) + respeitar mute; toast in-app p/ ações |
| Toast in-app | Toast inferior (copiado, fixado, erro) some sozinho | `status` é linha permanente sob a busca (`3568-3570`), nunca some, mistura erro/info/demo | P2 | M | Sistema de toast 3-4s com fade |
| Conexão | Indicador "connecting…/updating…" no rodapé da lista (hover detalha) e no cabeçalho substituindo status; proxy sempre visível | Só texto "conectando…" inicial no status (`803-804`); sem estado de reconexão/updating na UI, cabeçalho nunca mostra | P1 | M | Estado de conexão do core → indicador canto inferior + cabeçalho |
| Startup/loading | Lista e histórico carregam com spinner radial; skeleton discreto | Spinner só no login (`3109`); lista vazia diz "Nenhum chat" mesmo carregando (`3688-3694`); histórico "carregando…" texto se `busy` global (`4823-4830`) | P2 | M | Estados de loading por painel; `busy` global não serve (qualquer ação liga) |

## O que já está fiel (verificado, sem gap)

- Ripple 650ms ease-out + fade 200ms recortado, tokens corretos (`theme.rs:589-646,948-956`).
- Hover instantâneo sem fade; cores de hover/ativo da linha, pasta e menu (spec §1).
- Véu de modal `layerBg` com fade 200ms; frame raio 3 (`theme.rs:654-695`).
- Fade de entrada da conversa 200ms; typing com pontos animados (parcial, ver E).
- Menu de contexto da bolha com reações rápidas + ícones 24px, item 34px, largura ≥180.
- Badge de não-lidas pílula 12 bold; ponto online 10px com anel 2px; draft "Rascunho:" vermelho na lista.
- Esc fecha modal/painel/reply e volta da conversa; ↑ edita última própria; Enter envia.
- Layout 1 coluna no estreito com voltar; lista 260–540 razão 5/14; trilho de pastas 72px.

## Ordem sugerida de ataque

1. **P0**: menu de contexto da linha · entidades (link/spoiler/código) · drag&drop+picker · gravar voz.
2. **P1 rápido**: jump_to único (pinned/reply/busca) + ir-ao-fim · atalhos de navegação · toast · indicador de conexão · draft sync.
3. **P1 estrutural**: envio otimista+reveal · slide 1 coluna/drawer · busca no chat · tray+notificação clicável · seleção múltipla.
4. **P2/P3**: animações de menu/modal/pasta, scrollbar por área, agrupamento de bolhas, checks na lista, tooltips.

## Fontes

- Spec local: docs/UI-FIDELITY-SPEC.md §2/§4 (tokens e durações do fonte oficial)
- Wiki oficial de atalhos: https://github-wiki-see.page/m/telegramdesktop/tdesktop/wiki/Keyboard-Shortcuts
- Atalhos atuais (fonte 7.5.x): https://shortcut-tools.com/en/shortcuts/telegram/
- Slide easeOutCirc (fonte): https://git.launchpad.net/ubuntu/+source/telegram-desktop/tree/Telegram/SourceFiles/window/window_slide_animation.h?id=44ba0293626c9b68c20df3a2d325f77750b585d2
- boxDuration 200 (fonte): https://repo.or.cz/tdesktop.git/blob/58d21ff916b4662fbdd4e9a30d60927fe26817ac:/Telegram/SourceFiles/boxes/boxes.style
- kItemRevealDuration 150ms / MessageSendingAnimationController (fonte): https://git.gurk.party/t/matrixgram/src/commit/8a6b3027f555223a3571c9b85f1f561157909bfd/Telegram/SourceFiles/history/view/history_view_list_widget.cpp
- Reações/spoiler: https://t.me/s/tginfoen/1340 e https://t.me/s/tgstable?before=708
- Voz segurar/deslizar/travar: https://sendmyvoice.com/blog/how-to-send-a-voice-message-on-telegram
- Drag&drop foto×arquivo: https://tgchannel.space/en/faq/dobavit-foto-v-post-telegram-channel
- Connecting no Desktop: https://freegate.app/blog/en/telegram-soedinenie
- Changelog (menção @, contador no ir-ao-fim, drafts, clique na data): https://bgmucturtf.zapret.moe/zastogram/ZaStoGram_desktop/raw/tag/v1.2.1/changelog.txt

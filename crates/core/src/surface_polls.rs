//! Superfícies extras do Telegram: enquetes, bots inline, tópicos de
//! fórum, histórias e comentários de canal (replies).
//!
//! Módulo autocontido: modelos `serde` de apresentação, funções puras
//! testáveis e construtores/parsers TL crus (`grammers_client::tl`).
//! Não faz rede — quem chama (service) obtém `InputPeer`/`InputUser`
//! do `PeerRef` guardado, invoca a função TL construída aqui com
//! `client.invoke(&req)` e passa a resposta crua ao parser daqui.
//!
//! Nomes/campos TL conferidos na fonte gerada do grammers-tl-types
//! 0.12 (`generated_types.rs`/`generated_enums.rs`/
//! `generated_functions.rs` no `OUT_DIR` do cargo registry):
//! - `types::Poll`/`types::PollResults` dentro de
//!   `enums::MessageMedia::Poll(Box<types::MessageMediaPoll>)`;
//!   votos casam com respostas pelo `option: Vec<u8>`.
//! - `functions::messages::{SendVote, GetInlineBotResults,
//!   SendInlineBotResult, GetForumTopics, GetReplies}` e
//!   `functions::stories::GetAllStories`.
//! - Respostas: `enums::messages::{BotResults, ForumTopics,
//!   Messages}` e `enums::stories::AllStories`.
//! - `types::InputMediaPoll.correct_answers: Option<Vec<i32>>` são
//!   ÍNDICES das opções corretas nesta layer (não bytes).

use std::collections::HashMap;

use grammers_client::tl;
use serde::{Deserialize, Serialize};

use crate::model::{MessageItem, ReactionItem};

// ---------------------------------------------------------------------
// Enquetes
// ---------------------------------------------------------------------

/// Uma opção de enquete já resolvida para a UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PollOption {
    pub text: String,
    pub votes: i32,
    /// 0.0..=100.0 (uma casa decimal basta para a UI).
    pub percent: f32,
    /// Nós votamos nesta opção.
    pub chosen: bool,
    /// Bytes opacos da opção no TL — é isto que `messages.sendVote`
    /// recebe. Vazio quando a enquete veio como rascunho
    /// (`InputPollAnswer`, ainda sem bytes do servidor).
    #[serde(default)]
    pub option: Vec<u8>,
    /// Quiz: esta é a resposta correta (só vem após votar/fechar).
    #[serde(default)]
    pub correct: bool,
}

/// Enquete pronta para desenhar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PollInfo {
    pub question: String,
    pub options: Vec<PollOption>,
    pub total_votes: i32,
    pub closed: bool,
    pub quiz: bool,
    pub multiple: bool,
    /// Id TL da enquete (0 em rascunho local).
    #[serde(default)]
    pub id: i64,
    /// Votos públicos (quem votou é visível).
    #[serde(default)]
    pub public_voters: bool,
}

impl PollInfo {
    /// Já votamos em alguma opção?
    pub fn voted(&self) -> bool {
        self.options.iter().any(|o| o.chosen)
    }

    /// Índices das opções que escolhemos.
    pub fn chosen_indices(&self) -> Vec<usize> {
        self.options
            .iter()
            .enumerate()
            .filter(|(_, o)| o.chosen)
            .map(|(i, _)| i)
            .collect()
    }
}

/// Percentual puro: `votes/total` em 0.0..=100.0, 0 sem votos.
/// Negativos (dado torto do servidor) são clampados.
pub fn poll_percent(votes: i32, total: i32) -> f32 {
    if total <= 0 || votes <= 0 {
        return 0.0;
    }
    (votes.min(total) as f32 * 100.0 / total as f32).clamp(0.0, 100.0)
}

fn text_of(text: &tl::enums::TextWithEntities) -> String {
    let tl::enums::TextWithEntities::Entities(t) = text;
    t.text.clone()
}

fn text_with_entities(text: &str) -> tl::enums::TextWithEntities {
    tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
        text: text.to_string(),
        entities: Vec::new(),
    })
}

/// Monta [`PollInfo`] dos tipos crus. Os resultados casam com as
/// respostas pelo `option` (bytes); opção sem resultado = 0 votos.
/// `total_votes` usa `total_voters` do servidor quando presente
/// (resultados podem vir ocultos antes de votar), senão soma.
pub fn poll_info(poll: &tl::types::Poll, results: &tl::types::PollResults) -> PollInfo {
    let mut by_option: HashMap<&[u8], &tl::types::PollAnswerVoters> = HashMap::new();
    if let Some(list) = &results.results {
        for entry in list {
            let tl::enums::PollAnswerVoters::Voters(v) = entry;
            by_option.insert(v.option.as_slice(), v);
        }
    }

    let mut options: Vec<PollOption> = Vec::with_capacity(poll.answers.len());
    let mut summed: i32 = 0;
    for answer in &poll.answers {
        let (text, option) = match answer {
            tl::enums::PollAnswer::Answer(a) => (text_of(&a.text), a.option.clone()),
            // Rascunho/echo de criação: ainda sem bytes do servidor.
            tl::enums::PollAnswer::InputPollAnswer(a) => (text_of(&a.text), Vec::new()),
        };
        let voters = by_option.get(option.as_slice()).copied();
        let votes = voters.and_then(|v| v.voters).unwrap_or(0).max(0);
        summed = summed.saturating_add(votes);
        options.push(PollOption {
            text,
            votes,
            percent: 0.0, // preenchido abaixo, com o total final
            chosen: voters.map(|v| v.chosen).unwrap_or(false),
            option,
            correct: voters.map(|v| v.correct).unwrap_or(false),
        });
    }

    let total_votes = results.total_voters.unwrap_or(summed).max(0);
    for option in &mut options {
        option.percent = poll_percent(option.votes, total_votes);
    }

    PollInfo {
        question: text_of(&poll.question),
        options,
        total_votes,
        closed: poll.closed,
        quiz: poll.quiz,
        multiple: poll.multiple_choice,
        id: poll.id,
        public_voters: poll.public_voters,
    }
}

/// Idem, a partir dos enums boxed (`enums::Poll`/`enums::PollResults`).
pub fn poll_info_from_enums(poll: &tl::enums::Poll, results: &tl::enums::PollResults) -> PollInfo {
    let tl::enums::Poll::Poll(poll) = poll;
    let tl::enums::PollResults::Results(results) = results;
    poll_info(poll, results)
}

/// Extrai a enquete de uma mídia de mensagem, se for enquete.
pub fn poll_info_from_media(media: &tl::enums::MessageMedia) -> Option<PollInfo> {
    match media {
        tl::enums::MessageMedia::Poll(p) => Some(poll_info_from_enums(&p.poll, &p.results)),
        _ => None,
    }
}

/// Extrai a enquete da mídia opcional de uma `types::Message` crua.
pub fn poll_info_from_message(message: &tl::types::Message) -> Option<PollInfo> {
    message.media.as_ref().and_then(poll_info_from_media)
}

/// Bytes das opções nos índices dados (ignora índice fora do alcance
/// e opção sem bytes). Vazio = retirar o voto, no `sendVote`.
pub fn vote_options_for_indices(poll: &PollInfo, indices: &[usize]) -> Vec<Vec<u8>> {
    indices
        .iter()
        .filter_map(|&i| poll.options.get(i))
        .filter(|o| !o.option.is_empty())
        .map(|o| o.option.clone())
        .collect()
}

/// `messages.sendVote` cru. `options` vazio retira o voto.
pub fn build_send_vote(
    peer: tl::enums::InputPeer,
    msg_id: i32,
    options: Vec<Vec<u8>>,
) -> tl::functions::messages::SendVote {
    tl::functions::messages::SendVote {
        peer,
        msg_id,
        options,
    }
}

/// `messages.sendVote` votando nos índices da [`PollInfo`] exibida.
pub fn build_send_vote_indices(
    peer: tl::enums::InputPeer,
    msg_id: i32,
    poll: &PollInfo,
    indices: &[usize],
) -> tl::functions::messages::SendVote {
    build_send_vote(peer, msg_id, vote_options_for_indices(poll, indices))
}

/// Rascunho de enquete a criar (o que a UI coleta).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PollDraft {
    pub question: String,
    pub options: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub quiz: bool,
    /// Quiz: índice da opção correta (obrigatório se `quiz`).
    #[serde(default)]
    pub correct_index: Option<usize>,
    #[serde(default)]
    pub public_voters: bool,
    /// Fecha sozinha após N segundos (`close_period` do TL).
    #[serde(default)]
    pub close_period: Option<i32>,
}

/// Limites do Telegram para criar enquete.
pub const POLL_QUESTION_MAX: usize = 300;
pub const POLL_OPTION_MAX: usize = 100;
pub const POLL_OPTIONS_MIN: usize = 2;
pub const POLL_OPTIONS_MAX: usize = 10;

impl PollDraft {
    /// Valida o rascunho (puro). Erro em português, pronto p/ UI.
    pub fn validate(&self) -> Result<(), String> {
        let question = self.question.trim();
        if question.is_empty() {
            return Err("a pergunta da enquete está vazia".into());
        }
        if question.chars().count() > POLL_QUESTION_MAX {
            return Err(format!(
                "pergunta com mais de {POLL_QUESTION_MAX} caracteres"
            ));
        }
        if self.options.len() < POLL_OPTIONS_MIN {
            return Err(format!(
                "enquete precisa de pelo menos {POLL_OPTIONS_MIN} opções"
            ));
        }
        if self.options.len() > POLL_OPTIONS_MAX {
            return Err(format!(
                "enquete aceita no máximo {POLL_OPTIONS_MAX} opções"
            ));
        }
        for (i, option) in self.options.iter().enumerate() {
            let option = option.trim();
            if option.is_empty() {
                return Err(format!("opção {} está vazia", i + 1));
            }
            if option.chars().count() > POLL_OPTION_MAX {
                return Err(format!(
                    "opção {} com mais de {POLL_OPTION_MAX} caracteres",
                    i + 1
                ));
            }
        }
        if self.quiz {
            if self.multiple {
                return Err("quiz não aceita múltipla escolha".into());
            }
            match self.correct_index {
                None => return Err("quiz precisa da opção correta marcada".into()),
                Some(i) if i >= self.options.len() => {
                    return Err("opção correta fora do alcance".into())
                }
                Some(_) => {}
            }
        } else if self.correct_index.is_some() {
            return Err("opção correta só existe em quiz".into());
        }
        if let Some(period) = self.close_period {
            if period <= 0 {
                return Err("prazo de fechamento deve ser positivo".into());
            }
        }
        Ok(())
    }

    /// `InputMediaPoll` cru (validado) p/ mandar via
    /// `messages.sendMedia`/`sendMessage` com mídia.
    pub fn to_input_media(&self) -> Result<tl::enums::InputMedia, String> {
        self.validate()?;
        let poll = tl::types::Poll {
            id: 0,
            closed: false,
            public_voters: self.public_voters,
            multiple_choice: self.multiple,
            quiz: self.quiz,
            open_answers: false,
            revoting_disabled: false,
            shuffle_answers: false,
            hide_results_until_close: false,
            creator: false,
            subscribers_only: false,
            question: text_with_entities(self.question.trim()),
            answers: self
                .options
                .iter()
                .map(|option| {
                    tl::enums::PollAnswer::InputPollAnswer(tl::types::InputPollAnswer {
                        text: text_with_entities(option.trim()),
                        media: None,
                    })
                })
                .collect(),
            close_period: self.close_period,
            close_date: None,
            countries_iso2: None,
            hash: 0,
        };
        Ok(tl::enums::InputMedia::Poll(Box::new(
            tl::types::InputMediaPoll {
                poll: tl::enums::Poll::Poll(poll),
                // Nesta layer são índices (Vector<int>), não bytes.
                correct_answers: self.correct_index.map(|i| vec![i as i32]),
                attached_media: None,
                solution: None,
                solution_entities: None,
                solution_media: None,
            },
        )))
    }
}

/// Atalho funcional de [`PollDraft::to_input_media`].
pub fn build_input_media_poll(draft: &PollDraft) -> Result<tl::enums::InputMedia, String> {
    draft.to_input_media()
}

// ---------------------------------------------------------------------
// Bots inline (@gif, @vid, ...)
// ---------------------------------------------------------------------

/// Um resultado de bot inline, pronto para a grade da UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InlineResultItem {
    /// Id opaco do resultado — vai no `sendInlineBotResult`.
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub thumb_url: Option<String>,
    /// Tipo TL (`photo`, `gif`, `article`, `video`, ...).
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub url: Option<String>,
    /// URL do conteúdo (`content` do resultado web — no @gif é o
    /// MP4/GIF em si; o envio continua sendo `sendInlineBotResult`,
    /// isto serve p/ prévia/cache e diagnóstico).
    #[serde(default)]
    pub content_url: Option<String>,
    #[serde(default)]
    pub content_mime: Option<String>,
    #[serde(default)]
    pub thumb_mime: Option<String>,
    /// Dimensões do conteúdo/documento (0 = desconhecidas).
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    /// Documento já no Telegram (`botInlineMediaResult`): o core
    /// guarda o Document cru p/ baixar a thumb; a UI só vê o id.
    #[serde(default)]
    pub document_id: Option<i64>,
    /// Tem atributo Animated ou é GIF/MP4 sem som.
    #[serde(default)]
    pub animated: bool,
}

impl InlineResultItem {
    /// Resultado de GIF de verdade (@gif devolve `gif`; alguns bots
    /// devolvem `mpeg4_gif`).
    pub fn is_gif(&self) -> bool {
        matches!(self.kind.as_str(), "gif" | "mpeg4_gif")
            || self.content_mime.as_deref() == Some("image/gif")
            || (self.animated && self.document_id.is_some())
    }
}

/// Página de resultados inline. `query_id` + `item.id` são o que o
/// envio precisa; `next_offset` pagina (vazio/`None` = acabou).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InlineResultsPage {
    pub query_id: i64,
    pub next_offset: Option<String>,
    pub gallery: bool,
    pub items: Vec<InlineResultItem>,
}

fn web_document_url(doc: &tl::enums::WebDocument) -> String {
    match doc {
        tl::enums::WebDocument::Document(d) => d.url.clone(),
        tl::enums::WebDocument::NoProxy(d) => d.url.clone(),
    }
}

fn web_document_mime(doc: &tl::enums::WebDocument) -> String {
    match doc {
        tl::enums::WebDocument::Document(d) => d.mime_type.clone(),
        tl::enums::WebDocument::NoProxy(d) => d.mime_type.clone(),
    }
}

fn web_document_attributes(doc: &tl::enums::WebDocument) -> &[tl::enums::DocumentAttribute] {
    match doc {
        tl::enums::WebDocument::Document(d) => &d.attributes,
        tl::enums::WebDocument::NoProxy(d) => &d.attributes,
    }
}

/// (largura, altura, animado) dos atributos de documento.
fn attribute_dims(attrs: &[tl::enums::DocumentAttribute]) -> (i32, i32, bool) {
    let (mut w, mut h, mut animated) = (0, 0, false);
    for attr in attrs {
        match attr {
            tl::enums::DocumentAttribute::ImageSize(s) => {
                w = s.w;
                h = s.h;
            }
            tl::enums::DocumentAttribute::Video(v) => {
                w = v.w;
                h = v.h;
                animated = animated || v.nosound;
            }
            tl::enums::DocumentAttribute::Animated => animated = true,
            _ => {}
        }
    }
    (w, h, animated)
}

/// Um `BotInlineResult` cru → item de UI. Título cai para a
/// descrição e depois para o tipo, nunca fica vazio se houver algo.
pub fn inline_result_item(result: &tl::enums::BotInlineResult) -> InlineResultItem {
    match result {
        tl::enums::BotInlineResult::Result(r) => {
            let (w, h, animated) = r
                .content
                .as_ref()
                .map(|c| attribute_dims(web_document_attributes(c)))
                .unwrap_or_default();
            InlineResultItem {
                id: r.id.clone(),
                title: r
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| r.description.clone())
                    .unwrap_or_else(|| r.r#type.clone()),
                description: r.description.clone(),
                thumb_url: r.thumb.as_ref().map(web_document_url),
                kind: r.r#type.clone(),
                url: r.url.clone(),
                content_url: r.content.as_ref().map(web_document_url),
                content_mime: r.content.as_ref().map(web_document_mime),
                thumb_mime: r.thumb.as_ref().map(web_document_mime),
                width: w,
                height: h,
                document_id: None,
                animated: animated || r.r#type == "gif",
            }
        }
        // Resultado com foto/documento já no Telegram: sem URL de
        // thumb pública — o core guarda o Document cru (ver
        // `inline_media_documents`) e baixa a thumb pelo MTProto.
        tl::enums::BotInlineResult::BotInlineMediaResult(r) => {
            let (w, h, animated, document_id, mime) = match &r.document {
                Some(tl::enums::Document::Document(doc)) => {
                    let (w, h, animated) = attribute_dims(&doc.attributes);
                    (w, h, animated, Some(doc.id), Some(doc.mime_type.clone()))
                }
                _ => (0, 0, false, None, None),
            };
            InlineResultItem {
                id: r.id.clone(),
                title: r
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| r.description.clone())
                    .unwrap_or_else(|| r.r#type.clone()),
                description: r.description.clone(),
                thumb_url: None,
                kind: r.r#type.clone(),
                url: None,
                content_url: None,
                content_mime: mime,
                thumb_mime: None,
                width: w,
                height: h,
                document_id,
                animated: animated || r.r#type == "gif",
            }
        }
    }
}

/// `messages.botResults` cru → página de UI.
pub fn inline_results_page(results: &tl::enums::messages::BotResults) -> InlineResultsPage {
    let tl::enums::messages::BotResults::Results(r) = results;
    InlineResultsPage {
        query_id: r.query_id,
        next_offset: r.next_offset.clone().filter(|o| !o.is_empty()),
        gallery: r.gallery,
        items: r.results.iter().map(inline_result_item).collect(),
    }
}

/// Só os itens de um `messages.botResults` (sem paginação).
pub fn parse_inline_results(results: &tl::enums::messages::BotResults) -> Vec<InlineResultItem> {
    inline_results_page(results).items
}

/// Documentos crus dos resultados `botInlineMediaResult`, por id do
/// resultado — o service guarda p/ baixar thumb/enviar sem expor
/// `file_reference`/`access_hash` à UI.
pub fn inline_media_documents(
    results: &tl::enums::messages::BotResults,
) -> Vec<(String, tl::types::Document)> {
    let tl::enums::messages::BotResults::Results(r) = results;
    r.results
        .iter()
        .filter_map(|result| match result {
            tl::enums::BotInlineResult::BotInlineMediaResult(m) => match &m.document {
                Some(tl::enums::Document::Document(doc)) => Some((m.id.clone(), doc.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Página só com GIFs (painel de GIFs sobre o @gif): mantém
/// query_id/next_offset p/ paginar e enviar.
pub fn gif_results_page(page: &InlineResultsPage) -> InlineResultsPage {
    InlineResultsPage {
        query_id: page.query_id,
        next_offset: page.next_offset.clone(),
        gallery: page.gallery,
        items: page.items.iter().filter(|i| i.is_gif()).cloned().collect(),
    }
}

/// Detecta consulta inline no compositor: `@gif gatos` →
/// `Some(("gif", "gatos"))`. Puro. Exige `@usuario` válido no
/// início (letras/dígitos/`_`, 1..=32) seguido de espaço ou fim.
pub fn parse_inline_query(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('@')?;
    let (username, query) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim_start()),
        None => (rest, ""),
    };
    if username.is_empty()
        || username.chars().count() > 32
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some((username.to_string(), query.to_string()))
}

/// `messages.getInlineBotResults` cru. `offset` vazio = 1ª página;
/// depois, o `next_offset` da página anterior.
pub fn build_get_inline_bot_results(
    bot: tl::enums::InputUser,
    peer: tl::enums::InputPeer,
    query: impl Into<String>,
    offset: impl Into<String>,
) -> tl::functions::messages::GetInlineBotResults {
    tl::functions::messages::GetInlineBotResults {
        bot,
        peer,
        geo_point: None,
        query: query.into(),
        offset: offset.into(),
    }
}

/// `messages.sendInlineBotResult` cru. `random_id` vem de quem
/// chama (ex.: `crate::secret::random_i64()`), p/ a função ser pura.
pub fn build_send_inline_bot_result(
    peer: tl::enums::InputPeer,
    query_id: i64,
    result_id: impl Into<String>,
    random_id: i64,
) -> tl::functions::messages::SendInlineBotResult {
    tl::functions::messages::SendInlineBotResult {
        silent: false,
        background: false,
        clear_draft: false,
        hide_via: false,
        peer,
        reply_to: None,
        random_id,
        query_id,
        id: result_id.into(),
        schedule_date: None,
        send_as: None,
        quick_reply_shortcut: None,
        allow_paid_stars: None,
    }
}

// ---------------------------------------------------------------------
// Tópicos de fórum
// ---------------------------------------------------------------------

/// Um tópico de grupo-fórum, pronto para a lista da UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForumTopicItem {
    /// Id do tópico (= id da mensagem-raiz do tópico).
    pub id: i32,
    pub title: String,
    pub unread: i32,
    pub pinned: bool,
    pub closed: bool,
    /// Cor do ícone do tópico (RGB do TL), p/ desenhar o selo.
    #[serde(default)]
    pub icon_color: i32,
    #[serde(default)]
    pub unread_mentions: i32,
}

/// Página de tópicos. `count` é o total no servidor (paginação).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForumTopicsPage {
    pub count: i32,
    pub topics: Vec<ForumTopicItem>,
}

/// Um `ForumTopic` cru → item; tópico deletado vira `None`.
pub fn forum_topic_item(topic: &tl::enums::ForumTopic) -> Option<ForumTopicItem> {
    match topic {
        tl::enums::ForumTopic::Topic(t) => Some(ForumTopicItem {
            id: t.id,
            title: t.title.clone(),
            unread: t.unread_count.max(0),
            pinned: t.pinned,
            closed: t.closed,
            icon_color: t.icon_color,
            unread_mentions: t.unread_mentions_count.max(0),
        }),
        tl::enums::ForumTopic::Deleted(_) => None,
    }
}

/// `messages.forumTopics` cru → página (deletados fora).
pub fn forum_topics_page(topics: &tl::enums::messages::ForumTopics) -> ForumTopicsPage {
    let tl::enums::messages::ForumTopics::Topics(t) = topics;
    ForumTopicsPage {
        count: t.count,
        topics: t.topics.iter().filter_map(forum_topic_item).collect(),
    }
}

/// Só os itens de um `messages.forumTopics`.
pub fn parse_forum_topics(topics: &tl::enums::messages::ForumTopics) -> Vec<ForumTopicItem> {
    forum_topics_page(topics).topics
}

/// Ordena p/ UI: fixados primeiro, depois mais não-lidos, depois
/// título (case-insensitive). Puro/estável o bastante p/ lista.
pub fn sort_forum_topics(topics: &mut [ForumTopicItem]) {
    topics.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.unread.cmp(&a.unread))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Clampa um `limit` de paginação para 1..=100 (puro).
pub fn clamp_limit(limit: i32) -> i32 {
    limit.clamp(1, 100)
}

/// `messages.getForumTopics` cru. 1ª página: offsets zerados;
/// seguintes: `offset_date`/`offset_id`/`offset_topic` da última
/// mensagem/tópico da página anterior (quem chama guarda).
pub fn build_get_forum_topics(
    peer: tl::enums::InputPeer,
    query: Option<String>,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
) -> tl::functions::messages::GetForumTopics {
    tl::functions::messages::GetForumTopics {
        peer,
        q: query.filter(|q| !q.trim().is_empty()),
        offset_date,
        offset_id,
        offset_topic,
        limit: clamp_limit(limit),
    }
}

/// Atalho: primeira página de tópicos, sem busca.
pub fn build_get_forum_topics_first(
    peer: tl::enums::InputPeer,
    limit: i32,
) -> tl::functions::messages::GetForumTopics {
    build_get_forum_topics(peer, None, 0, 0, 0, limit)
}

/// Erro de validação local do envio dentro de um tópico.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TopicSendError {
    EmptyText,
    TextTooLong { chars: usize, max: usize },
    InvalidTopicId(i32),
    InvalidReplyId(i32),
    ZeroRandomId,
}

impl std::fmt::Display for TopicSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyText => write!(f, "mensagem vazia"),
            Self::TextTooLong { chars, max } => {
                write!(f, "mensagem com {chars} caracteres (máximo {max})")
            }
            Self::InvalidTopicId(id) => write!(f, "id de tópico inválido: {id}"),
            Self::InvalidReplyId(id) => write!(f, "id de resposta inválido: {id}"),
            Self::ZeroRandomId => write!(f, "random_id não pode ser zero"),
        }
    }
}

impl std::error::Error for TopicSendError {}

/// `inputReplyToMessage` que coloca a mensagem DENTRO do tópico:
/// `top_msg_id` é o id da mensagem-raiz do tópico (é isso que o
/// servidor usa para rotear p/ o tópico; só `reply_to_msg_id`
/// viraria uma resposta comum fora dele). Sem resposta a uma
/// mensagem específica, `reply_to_msg_id` é a própria raiz.
pub fn topic_reply_to(topic_id: i32, reply_to_msg_id: Option<i32>) -> tl::enums::InputReplyTo {
    tl::enums::InputReplyTo::Message(tl::types::InputReplyToMessage {
        reply_to_msg_id: reply_to_msg_id.unwrap_or(topic_id),
        top_msg_id: Some(topic_id),
        reply_to_peer_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        monoforum_peer_id: None,
        todo_item_id: None,
        poll_option: None,
        quote_rich: None,
    })
}

/// Monta `messages.sendMessage` p/ dentro de um tópico de fórum.
/// `reply_to_msg_id` responde a uma mensagem específica do tópico
/// (o `top_msg_id` continua sendo o tópico). `silent`/`schedule_date`
/// combinam (agendada dentro do tópico); a data é validada por quem
/// chama (`surface_schedule::validate_schedule_date`).
#[allow(clippy::too_many_arguments)]
pub fn build_send_to_topic(
    peer: tl::enums::InputPeer,
    topic_id: i32,
    text: &str,
    random_id: i64,
    reply_to_msg_id: Option<i32>,
    silent: bool,
    schedule_date: Option<i32>,
) -> Result<tl::functions::messages::SendMessage, TopicSendError> {
    if topic_id <= 0 {
        return Err(TopicSendError::InvalidTopicId(topic_id));
    }
    if let Some(id) = reply_to_msg_id {
        if id <= 0 {
            return Err(TopicSendError::InvalidReplyId(id));
        }
    }
    if text.trim().is_empty() {
        return Err(TopicSendError::EmptyText);
    }
    let chars = text.chars().count();
    if chars > 4096 {
        return Err(TopicSendError::TextTooLong { chars, max: 4096 });
    }
    if random_id == 0 {
        return Err(TopicSendError::ZeroRandomId);
    }
    Ok(tl::functions::messages::SendMessage {
        no_webpage: false,
        silent,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer,
        reply_to: Some(topic_reply_to(topic_id, reply_to_msg_id)),
        message: text.to_string(),
        random_id,
        reply_markup: None,
        entities: None,
        schedule_date,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    })
}

// ---------------------------------------------------------------------
// Histórias (stories)
// ---------------------------------------------------------------------

/// Tipo de mídia de uma história, p/ o player escolher o caminho.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoryMediaKind {
    Photo,
    Video,
    #[default]
    Other,
}

/// Uma história pronta para a UI (player incluso: tipo/duração/
/// dimensões/mime vêm da mídia crua; o arquivo em si é baixado pelo
/// serviço a partir da mídia crua guardada — `file_reference`/
/// `access_hash` nunca chegam à UI).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoryItem {
    pub id: i32,
    pub peer_name: String,
    /// Unix seconds.
    pub date: i64,
    pub caption: String,
    /// Rótulo da mídia ("foto", "vídeo", "documento"...).
    pub media_label: String,
    pub views: i32,
    /// Dono no formato de `ChatSummary.id` (Bot API dialog id).
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub kind: StoryMediaKind,
    /// Mime do documento (vídeo); vazio p/ foto.
    #[serde(default)]
    pub mime_type: String,
    /// Duração do vídeo em segundos (0 p/ foto/sem atributo).
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    /// Tamanho do arquivo em bytes (0 se desconhecido).
    #[serde(default)]
    pub size_bytes: i64,
    /// Unix seconds em que a história expira (0 se desconhecido).
    #[serde(default)]
    pub expire_date: i64,
    /// Encaminhamentos (quando o servidor informa).
    #[serde(default)]
    pub forwards: i32,
    /// Reações (quando o servidor informa).
    #[serde(default)]
    pub reactions: i32,
    /// Vídeo sem som (`nosound` do atributo de vídeo).
    #[serde(default)]
    pub no_sound: bool,
    /// Codec declarado pelo servidor (ex.: "h264"), se houver.
    #[serde(default)]
    pub video_codec: Option<String>,
    /// Já vimos até aqui / é nossa.
    #[serde(default)]
    pub out: bool,
}

impl StoryItem {
    /// Duração de exibição no player: vídeo usa a duração real
    /// (clamp 1..=120s); foto usa o padrão do Telegram (5s).
    pub fn display_secs(&self) -> f64 {
        match self.kind {
            StoryMediaKind::Video if self.duration_secs > 0.0 => {
                self.duration_secs.clamp(1.0, 120.0)
            }
            _ => 5.0,
        }
    }

    /// Extensão de arquivo coerente com a mídia (cache local).
    pub fn file_extension(&self) -> &'static str {
        match self.kind {
            StoryMediaKind::Photo => "jpg",
            StoryMediaKind::Video => match self.mime_type.as_str() {
                "video/webm" => "webm",
                "video/quicktime" => "mov",
                _ => "mp4",
            },
            StoryMediaKind::Other => "bin",
        }
    }

    /// Vídeo WebM/VP9 (decoder `rusty_vp9`); MP4/H.264+AAC vai pelo
    /// demux próprio + `rusty_h264`/`symphonia` no app. Discriminador
    /// de caminho do player — os dois reproduzem em Rust puro.
    pub fn is_webm_video(&self) -> bool {
        self.kind == StoryMediaKind::Video && self.mime_type == "video/webm"
    }
}

/// Página de histórias. `state` volta no próximo `getAllStories`
/// (paginação/cache); `has_more` diz se há próxima página.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoriesPage {
    pub has_more: bool,
    pub state: String,
    pub items: Vec<StoryItem>,
}

/// Chave estável de um `Peer` cru: (tipo, id). 0=user, 1=chat,
/// 2=channel.
fn peer_key(peer: &tl::enums::Peer) -> (u8, i64) {
    match peer {
        tl::enums::Peer::User(u) => (0, u.user_id),
        tl::enums::Peer::Chat(c) => (1, c.chat_id),
        tl::enums::Peer::Channel(c) => (2, c.channel_id),
    }
}

/// Id no formato Bot API dialog id (mesmo de `ChatSummary.id`):
/// user = id, chat = -id, channel = -100{id}. Puro.
pub fn peer_dialog_id(peer: &tl::enums::Peer) -> String {
    match peer {
        tl::enums::Peer::User(u) => u.user_id.to_string(),
        tl::enums::Peer::Chat(c) => format!("-{}", c.chat_id),
        tl::enums::Peer::Channel(c) => format!("-100{}", c.channel_id),
    }
}

/// Nome de exibição de um usuário cru (puro sobre os campos):
/// "Nome Sobrenome", senão `@username`, senão `None`.
pub fn user_display_name(
    first_name: Option<&str>,
    last_name: Option<&str>,
    username: Option<&str>,
) -> Option<String> {
    let full = [first_name, last_name]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !full.is_empty() {
        return Some(full);
    }
    username
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| format!("@{u}"))
}

/// Mapa peer → nome a partir das listas `users`/`chats` que
/// acompanham as respostas TL (stories, replies, ...).
fn peer_names(users: &[tl::enums::User], chats: &[tl::enums::Chat]) -> HashMap<(u8, i64), String> {
    let mut names = HashMap::new();
    for user in users {
        if let tl::enums::User::User(u) = user {
            if let Some(name) = user_display_name(
                u.first_name.as_deref(),
                u.last_name.as_deref(),
                u.username.as_deref(),
            ) {
                names.insert((0, u.id), name);
            }
        }
    }
    for chat in chats {
        match chat {
            tl::enums::Chat::Chat(c) => {
                names.insert((1, c.id), c.title.clone());
            }
            tl::enums::Chat::Channel(c) => {
                names.insert((2, c.id), c.title.clone());
            }
            tl::enums::Chat::Forbidden(c) => {
                names.insert((1, c.id), c.title.clone());
            }
            tl::enums::Chat::ChannelForbidden(c) => {
                names.insert((2, c.id), c.title.clone());
            }
            tl::enums::Chat::Community(c) => {
                names.insert((2, c.id), c.title.clone());
            }
            tl::enums::Chat::CommunityForbidden(c) => {
                names.insert((2, c.id), c.title.clone());
            }
            tl::enums::Chat::Empty(_) => {}
        }
    }
    names
}

fn resolve_peer_name(names: &HashMap<(u8, i64), String>, peer: &tl::enums::Peer) -> String {
    names
        .get(&peer_key(peer))
        .cloned()
        .unwrap_or_else(|| peer_dialog_id(peer))
}

/// Rótulo curto de uma mídia crua (mesmo vocabulário do service).
pub fn media_label_of(media: &tl::enums::MessageMedia) -> &'static str {
    match media {
        tl::enums::MessageMedia::Photo(_) => "foto",
        tl::enums::MessageMedia::Document(d) => {
            if d.video || d.round {
                "vídeo"
            } else if d.voice {
                "áudio"
            } else {
                match &d.document {
                    Some(tl::enums::Document::Document(doc))
                        if doc.mime_type.starts_with("video/") =>
                    {
                        "vídeo"
                    }
                    Some(tl::enums::Document::Document(doc))
                        if doc.mime_type.starts_with("audio/") =>
                    {
                        "áudio"
                    }
                    Some(tl::enums::Document::Document(doc))
                        if doc.mime_type.starts_with("image/") =>
                    {
                        "foto"
                    }
                    _ => "documento",
                }
            }
        }
        tl::enums::MessageMedia::Poll(_) => "enquete",
        tl::enums::MessageMedia::Geo(_) | tl::enums::MessageMedia::GeoLive(_) => "localização",
        tl::enums::MessageMedia::Contact(_) => "contato",
        tl::enums::MessageMedia::Dice(_) => "dado",
        tl::enums::MessageMedia::Venue(_) => "local",
        tl::enums::MessageMedia::WebPage(_) => "link",
        tl::enums::MessageMedia::Story(_) => "story",
        tl::enums::MessageMedia::Game(_) => "jogo",
        tl::enums::MessageMedia::Invoice(_) => "fatura",
        tl::enums::MessageMedia::Empty | tl::enums::MessageMedia::Unsupported => "mídia",
        _ => "mídia",
    }
}

/// Uma `types::StoryItem` crua → item de UI. `peer_name`/`peer_id`
/// vêm do `PeerStories` dono (a história em si pode não trazer).
/// Maior `PhotoSize` concreto (largura×altura) de uma foto crua.
fn largest_photo_size(photo: &tl::types::Photo) -> Option<&tl::types::PhotoSize> {
    photo
        .sizes
        .iter()
        .filter_map(|size| match size {
            tl::enums::PhotoSize::Size(s) => Some(s),
            _ => None,
        })
        .max_by_key(|s| i64::from(s.w) * i64::from(s.h))
}

pub fn story_item(raw: &tl::types::StoryItem, peer_name: &str, peer_id: &str) -> StoryItem {
    let (views, forwards, reactions) = raw
        .views
        .as_ref()
        .map(|v| match v {
            tl::enums::StoryViews::Views(v) => (
                v.views_count.max(0),
                v.forwards_count.unwrap_or(0).max(0),
                v.reactions_count.unwrap_or(0).max(0),
            ),
        })
        .unwrap_or((0, 0, 0));
    let mut item = StoryItem {
        id: raw.id,
        peer_name: peer_name.to_string(),
        date: i64::from(raw.date),
        caption: raw.caption.clone().unwrap_or_default(),
        media_label: media_label_of(&raw.media).to_string(),
        views,
        peer_id: peer_id.to_string(),
        pinned: raw.pinned,
        kind: StoryMediaKind::Other,
        mime_type: String::new(),
        duration_secs: 0.0,
        width: 0,
        height: 0,
        size_bytes: 0,
        expire_date: i64::from(raw.expire_date),
        forwards,
        reactions,
        no_sound: false,
        video_codec: None,
        out: raw.out,
    };
    match &raw.media {
        tl::enums::MessageMedia::Photo(p) => {
            item.kind = StoryMediaKind::Photo;
            if let Some(tl::enums::Photo::Photo(photo)) = &p.photo {
                if let Some(size) = largest_photo_size(photo) {
                    item.width = size.w;
                    item.height = size.h;
                    item.size_bytes = i64::from(size.size);
                }
            }
        }
        tl::enums::MessageMedia::Document(d) => {
            if let Some(tl::enums::Document::Document(doc)) = &d.document {
                item.mime_type = doc.mime_type.clone();
                item.size_bytes = doc.size;
                for attribute in &doc.attributes {
                    if let tl::enums::DocumentAttribute::Video(video) = attribute {
                        item.kind = StoryMediaKind::Video;
                        item.duration_secs = video.duration.max(0.0);
                        item.width = video.w;
                        item.height = video.h;
                        item.no_sound = video.nosound;
                        item.video_codec = video.video_codec.clone();
                    }
                }
                if item.kind != StoryMediaKind::Video && doc.mime_type.starts_with("video/") {
                    item.kind = StoryMediaKind::Video;
                }
                if item.kind != StoryMediaKind::Video && doc.mime_type.starts_with("image/") {
                    item.kind = StoryMediaKind::Photo;
                }
            }
        }
        _ => {}
    }
    item
}

/// Idem a partir do enum; deletada/pulada (`Deleted`/`Skipped`)
/// vira `None`.
pub fn story_item_from_enum(
    raw: &tl::enums::StoryItem,
    peer_name: &str,
    peer_id: &str,
) -> Option<StoryItem> {
    match raw {
        tl::enums::StoryItem::Item(item) => Some(story_item(item, peer_name, peer_id)),
        tl::enums::StoryItem::Deleted(_) | tl::enums::StoryItem::Skipped(_) => None,
    }
}

/// `stories.allStories` cru → página achatada (todas as histórias
/// de todos os peers, nomes resolvidos de `users`/`chats`),
/// mais recentes primeiro. `NotModified` = página vazia com o
/// `state` preservado (cache continua válido).
pub fn stories_page(all: &tl::enums::stories::AllStories) -> StoriesPage {
    match all {
        tl::enums::stories::AllStories::NotModified(n) => StoriesPage {
            has_more: false,
            state: n.state.clone(),
            items: Vec::new(),
        },
        tl::enums::stories::AllStories::Stories(s) => {
            let names = peer_names(&s.users, &s.chats);
            let mut items = Vec::new();
            for peer_stories in &s.peer_stories {
                let tl::enums::PeerStories::Stories(ps) = peer_stories;
                let name = resolve_peer_name(&names, &ps.peer);
                let peer_id = peer_dialog_id(&ps.peer);
                for raw in &ps.stories {
                    if let Some(item) = story_item_from_enum(raw, &name, &peer_id) {
                        items.push(item);
                    }
                }
            }
            sort_stories(&mut items);
            StoriesPage {
                has_more: s.has_more,
                state: s.state.clone(),
                items,
            }
        }
    }
}

/// Só os itens de um `stories.allStories`.
pub fn parse_all_stories(all: &tl::enums::stories::AllStories) -> Vec<StoryItem> {
    stories_page(all).items
}

/// Mais recentes primeiro; desempate estável por peer/id. Puro.
pub fn sort_stories(items: &mut [StoryItem]) {
    items.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| a.peer_id.cmp(&b.peer_id))
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// `stories.getAllStories` cru. 1ª chamada: `next=false`,
/// `state=None`; paginação: `next=true` + `state` da página
/// anterior. `hidden=true` pede as histórias ocultas/arquivadas.
pub fn build_get_all_stories(
    next: bool,
    hidden: bool,
    state: Option<String>,
) -> tl::functions::stories::GetAllStories {
    tl::functions::stories::GetAllStories {
        next,
        hidden,
        state: state.filter(|s| !s.is_empty()),
    }
}

/// Atalho: primeira página de histórias visíveis.
pub fn build_get_all_stories_first() -> tl::functions::stories::GetAllStories {
    build_get_all_stories(false, false, None)
}

/// `stories.readStories`: marca como vistas até `max_id` no peer.
pub fn build_read_stories(
    peer: tl::enums::InputPeer,
    max_id: i32,
) -> tl::functions::stories::ReadStories {
    tl::functions::stories::ReadStories { peer, max_id }
}

/// `stories.incrementStoryViews`: conta a visualização (o servidor
/// só conta de fato dentro das regras dele; chamar ao abrir).
pub fn build_increment_story_views(
    peer: tl::enums::InputPeer,
    ids: Vec<i32>,
) -> tl::functions::stories::IncrementStoryViews {
    tl::functions::stories::IncrementStoryViews { peer, id: ids }
}

/// Mídias cruas de um `stories.allStories`, por (peer_id, story_id)
/// — o serviço guarda p/ baixar depois sem expor `file_reference`
/// à UI.
pub fn story_raw_media(
    all: &tl::enums::stories::AllStories,
) -> Vec<((String, i32), tl::enums::MessageMedia)> {
    let tl::enums::stories::AllStories::Stories(s) = all else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for peer_stories in &s.peer_stories {
        let tl::enums::PeerStories::Stories(ps) = peer_stories;
        let peer_id = peer_dialog_id(&ps.peer);
        for raw in &ps.stories {
            if let tl::enums::StoryItem::Item(item) = raw {
                out.push(((peer_id.clone(), item.id), item.media.clone()));
            }
        }
    }
    out
}

/// `InputPeer` (com access_hash) de cada dono de história, a partir
/// das listas `users`/`chats` da resposta — necessário p/
/// `readStories`/`incrementStoryViews` de peers fora da lista de
/// diálogos. Peer sem access_hash conhecido fica de fora.
pub fn story_input_peers(
    all: &tl::enums::stories::AllStories,
) -> Vec<(String, tl::enums::InputPeer)> {
    let tl::enums::stories::AllStories::Stories(s) = all else {
        return Vec::new();
    };
    let mut hashes: HashMap<(u8, i64), i64> = HashMap::new();
    for user in &s.users {
        if let tl::enums::User::User(u) = user {
            if let Some(hash) = u.access_hash {
                hashes.insert((0, u.id), hash);
            }
        }
    }
    for chat in &s.chats {
        if let tl::enums::Chat::Channel(c) = chat {
            if let Some(hash) = c.access_hash {
                hashes.insert((2, c.id), hash);
            }
        }
    }
    let mut out = Vec::new();
    for peer_stories in &s.peer_stories {
        let tl::enums::PeerStories::Stories(ps) = peer_stories;
        let input = match &ps.peer {
            tl::enums::Peer::User(u) => hashes.get(&(0, u.user_id)).map(|hash| {
                tl::enums::InputPeer::User(tl::types::InputPeerUser {
                    user_id: u.user_id,
                    access_hash: *hash,
                })
            }),
            tl::enums::Peer::Chat(c) => {
                Some(tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                    chat_id: c.chat_id,
                }))
            }
            tl::enums::Peer::Channel(c) => hashes.get(&(2, c.channel_id)).map(|hash| {
                tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: c.channel_id,
                    access_hash: *hash,
                })
            }),
        };
        if let Some(input) = input {
            out.push((peer_dialog_id(&ps.peer), input));
        }
    }
    out
}

/// Localização de download da mídia de uma história. `thumb=true`
/// pede o pôster (maior thumb do documento / tamanho médio da
/// foto) em vez do arquivo inteiro — é o que o player mostra p/
/// vídeo MP4/H.264, que não decodifica em Rust puro aqui.
pub fn story_download_location(
    media: &tl::enums::MessageMedia,
    thumb: bool,
) -> Option<tl::enums::InputFileLocation> {
    match media {
        tl::enums::MessageMedia::Photo(p) => {
            let Some(tl::enums::Photo::Photo(photo)) = &p.photo else {
                return None;
            };
            let size = largest_photo_size(photo)?;
            Some(tl::enums::InputFileLocation::InputPhotoFileLocation(
                tl::types::InputPhotoFileLocation {
                    id: photo.id,
                    access_hash: photo.access_hash,
                    file_reference: photo.file_reference.clone(),
                    thumb_size: size.r#type.clone(),
                },
            ))
        }
        tl::enums::MessageMedia::Document(d) => {
            let Some(tl::enums::Document::Document(doc)) = &d.document else {
                return None;
            };
            let thumb_size = if thumb {
                doc.thumbs
                    .as_ref()
                    .and_then(|thumbs| {
                        thumbs
                            .iter()
                            .filter_map(|size| match size {
                                tl::enums::PhotoSize::Size(s) => Some(s),
                                _ => None,
                            })
                            .max_by_key(|s| i64::from(s.w) * i64::from(s.h))
                    })
                    .map(|s| s.r#type.clone())?
            } else {
                String::new()
            };
            Some(tl::enums::InputFileLocation::InputDocumentFileLocation(
                tl::types::InputDocumentFileLocation {
                    id: doc.id,
                    access_hash: doc.access_hash,
                    file_reference: doc.file_reference.clone(),
                    thumb_size,
                },
            ))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------
// Comentários de canal (messages.getReplies)
// ---------------------------------------------------------------------

/// `messages.getReplies` cru, página completa. Para comentários de
/// um post de canal: `peer` = canal (ou grupo de discussão),
/// `msg_id` = id do post. `hash=0` (sem cache de diferença).
#[allow(clippy::too_many_arguments)]
pub fn build_get_replies_page(
    peer: tl::enums::InputPeer,
    msg_id: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
    limit: i32,
    max_id: i32,
    min_id: i32,
) -> tl::functions::messages::GetReplies {
    tl::functions::messages::GetReplies {
        peer,
        msg_id,
        offset_id,
        offset_date,
        add_offset,
        limit: clamp_limit(limit),
        max_id,
        min_id,
        hash: 0,
    }
}

/// Atalho: comentários a partir de `offset_id` (0 = mais recentes),
/// sem janela min/max.
pub fn build_get_replies(
    peer: tl::enums::InputPeer,
    msg_id: i32,
    offset_id: i32,
    limit: i32,
) -> tl::functions::messages::GetReplies {
    build_get_replies_page(peer, msg_id, offset_id, 0, 0, limit, 0, 0)
}

fn reactions_from_raw(reactions: &Option<tl::enums::MessageReactions>) -> Vec<ReactionItem> {
    let Some(tl::enums::MessageReactions::Reactions(r)) = reactions else {
        return Vec::new();
    };
    r.results
        .iter()
        .filter_map(|entry| {
            let tl::enums::ReactionCount::Count(count) = entry;
            let emoji = match &count.reaction {
                tl::enums::Reaction::Emoji(e) => e.emoticon.clone(),
                tl::enums::Reaction::CustomEmoji(e) => {
                    format!("custom:{}", e.document_id)
                }
                tl::enums::Reaction::Paid => "⭐".to_string(),
                tl::enums::Reaction::Empty => return None,
            };
            Some(ReactionItem {
                emoji,
                count: count.count,
                chosen: count.chosen_order.is_some(),
                chosen_order: count.chosen_order,
                custom_emoji_id: match &count.reaction {
                    tl::enums::Reaction::CustomEmoji(e) => Some(e.document_id),
                    _ => None,
                },
                paid: matches!(count.reaction, tl::enums::Reaction::Paid),
            })
        })
        .collect()
}

/// Uma mensagem crua → [`MessageItem`] existente, resolvendo o
/// remetente de `users`/`chats`. Mensagem de serviço/vazia = `None`.
/// `sticker`/`web_app_buttons`/`reply_preview` ficam vazios aqui —
/// quem integra pode enriquecer como o service já faz no histórico.
pub fn message_item_from_raw(
    raw: &tl::enums::Message,
    users: &[tl::enums::User],
    chats: &[tl::enums::Chat],
) -> Option<MessageItem> {
    let names = peer_names(users, chats);
    message_item_with_names(raw, &names)
}

fn message_item_with_names(
    raw: &tl::enums::Message,
    names: &HashMap<(u8, i64), String>,
) -> Option<MessageItem> {
    let tl::enums::Message::Message(m) = raw else {
        return None;
    };
    let reply_to = m.reply_to.as_ref().and_then(|r| match r {
        tl::enums::MessageReplyHeader::Header(h) => h.reply_to_msg_id,
        tl::enums::MessageReplyHeader::MessageReplyStoryHeader(_) => None,
    });
    let mut item = MessageItem {
        id: m.id,
        text: m.message.clone(),
        outgoing: m.out,
        date: i64::from(m.date),
        sender: m
            .from_id
            .as_ref()
            .map(|peer| resolve_peer_name(names, peer))
            .or_else(|| m.post_author.clone()),
        media_label: m
            .media
            .as_ref()
            .map(|media| media_label_of(media).to_string()),
        reply_to,
        edited: m.edit_date.is_some() && !m.edit_hide,
        reactions: reactions_from_raw(&m.reactions),
        views: m.views,
        reply_preview: None,
        pinned: m.pinned,
        sticker: None,
        web_app_buttons: Vec::new(),
        poll: m.media.as_ref().and_then(poll_info_from_media),
        ..Default::default()
    };
    crate::tl_map::enrich_message_v2(&mut item, raw);
    Some(item)
}

/// `messages.Messages` cru (resposta do `getReplies`) → comentários
/// como [`MessageItem`], na ordem do servidor (mais recentes
/// primeiro). `NotModified` = vazio.
pub fn replies_items(messages: &tl::enums::messages::Messages) -> Vec<MessageItem> {
    let (list, users, chats) = match messages {
        tl::enums::messages::Messages::Messages(m) => (&m.messages, &m.users, &m.chats),
        tl::enums::messages::Messages::Slice(m) => (&m.messages, &m.users, &m.chats),
        tl::enums::messages::Messages::ChannelMessages(m) => (&m.messages, &m.users, &m.chats),
        tl::enums::messages::Messages::NotModified(_) => return Vec::new(),
    };
    let names = peer_names(users, chats);
    list.iter()
        .filter_map(|raw| message_item_with_names(raw, &names))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str, option: &[u8]) -> tl::enums::PollAnswer {
        tl::enums::PollAnswer::Answer(tl::types::PollAnswer {
            text: text_with_entities(text),
            option: option.to_vec(),
            media: None,
            added_by: None,
            date: None,
        })
    }

    fn poll_fixture() -> tl::types::Poll {
        tl::types::Poll {
            id: 42,
            closed: false,
            public_voters: true,
            multiple_choice: false,
            quiz: true,
            open_answers: false,
            revoting_disabled: false,
            shuffle_answers: false,
            hide_results_until_close: false,
            creator: false,
            subscribers_only: false,
            question: text_with_entities("Capital do Brasil?"),
            answers: vec![answer("Brasília", b"a"), answer("Rio", b"b")],
            close_period: None,
            close_date: None,
            countries_iso2: None,
            hash: 7,
        }
    }

    fn voters(
        option: &[u8],
        count: i32,
        chosen: bool,
        correct: bool,
    ) -> tl::enums::PollAnswerVoters {
        tl::enums::PollAnswerVoters::Voters(tl::types::PollAnswerVoters {
            chosen,
            correct,
            option: option.to_vec(),
            voters: Some(count),
            recent_voters: None,
        })
    }

    fn results_fixture() -> tl::types::PollResults {
        tl::types::PollResults {
            min: false,
            has_unread_votes: false,
            can_view_stats: false,
            // Ordem invertida de propósito: casa pelo option, não índice.
            results: Some(vec![
                voters(b"b", 1, false, false),
                voters(b"a", 3, true, true),
            ]),
            total_voters: Some(4),
            recent_voters: None,
            solution: None,
            solution_entities: None,
            solution_media: None,
        }
    }

    #[test]
    fn percent_puro() {
        assert_eq!(poll_percent(0, 0), 0.0);
        assert_eq!(poll_percent(5, 0), 0.0);
        assert_eq!(poll_percent(1, 4), 25.0);
        assert_eq!(poll_percent(9, 4), 100.0); // clamp dado torto
        assert_eq!(poll_percent(-1, 4), 0.0);
    }

    #[test]
    fn poll_parse_casa_pelo_option() {
        let info = poll_info(&poll_fixture(), &results_fixture());
        assert_eq!(info.question, "Capital do Brasil?");
        assert_eq!(info.total_votes, 4);
        assert!(info.quiz && info.public_voters && !info.closed && !info.multiple);
        assert_eq!(info.options[0].text, "Brasília");
        assert_eq!(info.options[0].votes, 3);
        assert_eq!(info.options[0].percent, 75.0);
        assert!(info.options[0].chosen && info.options[0].correct);
        assert_eq!(info.options[1].percent, 25.0);
        assert!(info.voted());
        assert_eq!(info.chosen_indices(), vec![0]);

        // Via mídia da mensagem.
        let media = tl::enums::MessageMedia::Poll(Box::new(tl::types::MessageMediaPoll {
            poll: tl::enums::Poll::Poll(poll_fixture()),
            results: tl::enums::PollResults::Results(Box::new(results_fixture())),
            attached_media: None,
        }));
        assert_eq!(poll_info_from_media(&media).expect("enquete"), info);
        assert_eq!(poll_info_from_media(&tl::enums::MessageMedia::Empty), None);

        // Sem resultados (antes de votar): total do servidor, 0/opção.
        let mut hidden = results_fixture();
        hidden.results = None;
        let info = poll_info(&poll_fixture(), &hidden);
        assert_eq!(info.total_votes, 4);
        assert!(info
            .options
            .iter()
            .all(|o| o.votes == 0 && o.percent == 0.0));
        assert!(!info.voted());
    }

    #[test]
    fn send_vote_builder() {
        let info = poll_info(&poll_fixture(), &results_fixture());
        assert_eq!(
            vote_options_for_indices(&info, &[1, 99]),
            vec![b"b".to_vec()]
        );
        let req = build_send_vote_indices(tl::enums::InputPeer::PeerSelf, 10, &info, &[0]);
        assert_eq!(req.msg_id, 10);
        assert_eq!(req.options, vec![b"a".to_vec()]);
        // Retirar voto = options vazio.
        assert!(
            build_send_vote(tl::enums::InputPeer::PeerSelf, 10, Vec::new())
                .options
                .is_empty()
        );
    }

    #[test]
    fn poll_draft_valida_e_monta() {
        let draft = PollDraft {
            question: "  Café ou chá? ".into(),
            options: vec!["Café".into(), "Chá".into()],
            quiz: true,
            correct_index: Some(0),
            ..PollDraft::default()
        };
        let media = draft.to_input_media().expect("rascunho válido");
        let tl::enums::InputMedia::Poll(p) = media else {
            panic!("esperava InputMedia::Poll");
        };
        let tl::enums::Poll::Poll(poll) = &p.poll;
        assert!(poll.quiz);
        assert_eq!(text_of(&poll.question), "Café ou chá?");
        assert_eq!(poll.answers.len(), 2);
        assert!(matches!(
            poll.answers[0],
            tl::enums::PollAnswer::InputPollAnswer(_)
        ));
        assert_eq!(p.correct_answers, Some(vec![0]));

        for bad in [
            PollDraft::default(), // sem pergunta/opções
            PollDraft {
                question: "q".into(),
                options: vec!["só uma".into()],
                ..PollDraft::default()
            },
            PollDraft {
                question: "q".into(),
                options: vec!["a".into(), " ".into()],
                ..PollDraft::default()
            },
            PollDraft {
                // quiz sem correta
                question: "q".into(),
                options: vec!["a".into(), "b".into()],
                quiz: true,
                ..PollDraft::default()
            },
            PollDraft {
                // correta sem quiz
                question: "q".into(),
                options: vec!["a".into(), "b".into()],
                correct_index: Some(0),
                ..PollDraft::default()
            },
            PollDraft {
                // quiz + múltipla
                question: "q".into(),
                options: vec!["a".into(), "b".into()],
                quiz: true,
                multiple: true,
                correct_index: Some(1),
                ..PollDraft::default()
            },
        ] {
            assert!(bad.validate().is_err(), "deveria falhar: {bad:?}");
            assert!(bad.to_input_media().is_err());
        }
    }

    #[test]
    fn inline_query_parse() {
        assert_eq!(
            parse_inline_query("@gif gatos fofos"),
            Some(("gif".into(), "gatos fofos".into()))
        );
        assert_eq!(
            parse_inline_query("@vid"),
            Some(("vid".into(), String::new()))
        );
        assert_eq!(parse_inline_query("oi @gif x"), None);
        assert_eq!(parse_inline_query("@ gif"), None);
        assert_eq!(parse_inline_query("@gif! x"), None);
        assert_eq!(parse_inline_query(""), None);
    }

    fn inline_text_result() -> tl::enums::BotInlineResult {
        tl::enums::BotInlineResult::Result(tl::types::BotInlineResult {
            id: "r1".into(),
            r#type: "gif".into(),
            title: Some("Gato".into()),
            description: Some("um gato".into()),
            url: Some("https://example.com/gato.gif".into()),
            thumb: Some(tl::enums::WebDocument::NoProxy(
                tl::types::WebDocumentNoProxy {
                    url: "https://example.com/thumb.jpg".into(),
                    size: 10,
                    mime_type: "image/jpeg".into(),
                    attributes: Vec::new(),
                },
            )),
            content: Some(tl::enums::WebDocument::Document(tl::types::WebDocument {
                url: "https://example.com/gato.mp4".into(),
                access_hash: 5,
                size: 1234,
                mime_type: "video/mp4".into(),
                attributes: vec![
                    tl::enums::DocumentAttribute::Animated,
                    tl::enums::DocumentAttribute::Video(tl::types::DocumentAttributeVideo {
                        round_message: false,
                        supports_streaming: false,
                        nosound: true,
                        duration: 2.5,
                        w: 320,
                        h: 240,
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: None,
                    }),
                ],
            })),
            send_message: tl::enums::BotInlineMessage::Text(tl::types::BotInlineMessageText {
                no_webpage: false,
                invert_media: false,
                message: "gato".into(),
                entities: None,
                reply_markup: None,
            }),
        })
    }

    #[test]
    fn inline_results_parse_e_builders() {
        let page = inline_results_page(&tl::enums::messages::BotResults::Results(
            tl::types::messages::BotResults {
                gallery: true,
                query_id: 99,
                next_offset: Some("next".into()),
                switch_pm: None,
                switch_webview: None,
                results: vec![inline_text_result()],
                cache_time: 0,
                users: Vec::new(),
            },
        ));
        assert_eq!(page.query_id, 99);
        assert_eq!(page.next_offset.as_deref(), Some("next"));
        assert!(page.gallery);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].title, "Gato");
        assert_eq!(
            page.items[0].thumb_url.as_deref(),
            Some("https://example.com/thumb.jpg")
        );
        assert_eq!(page.items[0].kind, "gif");
        assert!(page.items[0].is_gif());
        assert!(page.items[0].animated);
        assert_eq!(
            page.items[0].content_url.as_deref(),
            Some("https://example.com/gato.mp4")
        );
        assert_eq!(page.items[0].content_mime.as_deref(), Some("video/mp4"));
        assert_eq!(page.items[0].thumb_mime.as_deref(), Some("image/jpeg"));
        assert_eq!((page.items[0].width, page.items[0].height), (320, 240));
        assert_eq!(gif_results_page(&page).items.len(), 1);

        let get = build_get_inline_bot_results(
            tl::enums::InputUser::UserSelf,
            tl::enums::InputPeer::PeerSelf,
            "gatos",
            "",
        );
        assert_eq!(get.query, "gatos");
        assert!(get.geo_point.is_none());

        let send = build_send_inline_bot_result(
            tl::enums::InputPeer::PeerSelf,
            page.query_id,
            page.items[0].id.clone(),
            1234,
        );
        assert_eq!(send.query_id, 99);
        assert_eq!(send.id, "r1");
        assert_eq!(send.random_id, 1234);
    }

    #[test]
    fn inline_media_result_documento_gif() {
        let doc = tl::types::Document {
            id: 777,
            access_hash: 42,
            file_reference: vec![1, 2],
            date: 1_700_000_000,
            mime_type: "video/mp4".into(),
            size: 9999,
            thumbs: Some(vec![tl::enums::PhotoSize::Size(tl::types::PhotoSize {
                r#type: "m".into(),
                w: 160,
                h: 120,
                size: 100,
            })]),
            video_thumbs: None,
            dc_id: 2,
            attributes: vec![
                tl::enums::DocumentAttribute::Animated,
                tl::enums::DocumentAttribute::Video(tl::types::DocumentAttributeVideo {
                    round_message: false,
                    supports_streaming: true,
                    nosound: true,
                    duration: 1.0,
                    w: 480,
                    h: 360,
                    preload_prefix_size: None,
                    video_start_ts: None,
                    video_codec: None,
                }),
            ],
        };
        let results = tl::enums::messages::BotResults::Results(tl::types::messages::BotResults {
            gallery: true,
            query_id: 100,
            next_offset: None,
            switch_pm: None,
            switch_webview: None,
            results: vec![tl::enums::BotInlineResult::BotInlineMediaResult(
                tl::types::BotInlineMediaResult {
                    id: "m1".into(),
                    r#type: "gif".into(),
                    photo: None,
                    document: Some(tl::enums::Document::Document(doc)),
                    title: None,
                    description: Some("cachorro".into()),
                    send_message: tl::enums::BotInlineMessage::MediaAuto(
                        tl::types::BotInlineMessageMediaAuto {
                            invert_media: false,
                            message: String::new(),
                            entities: None,
                            reply_markup: None,
                        },
                    ),
                },
            )],
            cache_time: 0,
            users: Vec::new(),
        });
        let page = inline_results_page(&results);
        assert_eq!(page.items[0].document_id, Some(777));
        assert!(page.items[0].is_gif());
        assert_eq!((page.items[0].width, page.items[0].height), (480, 360));
        assert!(page.items[0].thumb_url.is_none());
        let docs = inline_media_documents(&results);
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].0, "m1");
        assert_eq!(docs[0].1.id, 777);
    }

    fn topic_fixture(id: i32, title: &str, unread: i32, pinned: bool) -> tl::enums::ForumTopic {
        tl::enums::ForumTopic::Topic(tl::types::ForumTopic {
            my: false,
            closed: id == 3,
            pinned,
            short: false,
            hidden: false,
            title_missing: false,
            id,
            date: 1_700_000_000,
            peer: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 5 }),
            title: title.into(),
            icon_color: 0x6FB9F0,
            icon_emoji_id: None,
            top_message: id,
            read_inbox_max_id: 0,
            read_outbox_max_id: 0,
            unread_count: unread,
            unread_mentions_count: 0,
            unread_reactions_count: 0,
            unread_poll_votes_count: 0,
            from_id: tl::enums::Peer::User(tl::types::PeerUser { user_id: 1 }),
            notify_settings: tl::enums::PeerNotifySettings::Settings(
                tl::types::PeerNotifySettings {
                    show_previews: None,
                    silent: None,
                    mute_until: None,
                    ios_sound: None,
                    android_sound: None,
                    other_sound: None,
                    stories_muted: None,
                    stories_hide_sender: None,
                    stories_ios_sound: None,
                    stories_android_sound: None,
                    stories_other_sound: None,
                },
            ),
            draft: None,
        })
    }

    #[test]
    fn forum_topics_parse_sort_e_builder() {
        let page = forum_topics_page(&tl::enums::messages::ForumTopics::Topics(
            tl::types::messages::ForumTopics {
                order_by_create_date: false,
                count: 3,
                topics: vec![
                    topic_fixture(1, "geral", 2, false),
                    topic_fixture(2, "avisos", 0, true),
                    topic_fixture(3, "arquivo", 9, false),
                ],
                messages: Vec::new(),
                chats: Vec::new(),
                users: Vec::new(),
                pts: 0,
            },
        ));
        assert_eq!(page.count, 3);
        assert!(page.topics[2].closed);
        let mut topics = page.topics;
        sort_forum_topics(&mut topics);
        let titles: Vec<&str> = topics.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, vec!["avisos", "arquivo", "geral"]); // fixado, unread desc

        let req = build_get_forum_topics_first(tl::enums::InputPeer::PeerSelf, 500);
        assert_eq!(req.limit, 100); // clamp
        assert!(req.q.is_none());
        assert_eq!(clamp_limit(0), 1);
    }

    #[test]
    fn nomes_e_dialog_id_puros() {
        assert_eq!(
            user_display_name(Some("Rian"), Some("Lucas"), Some("r1an")),
            Some("Rian Lucas".into())
        );
        assert_eq!(
            user_display_name(None, None, Some("r1an")),
            Some("@r1an".into())
        );
        assert_eq!(user_display_name(Some(" "), None, None), None);
        assert_eq!(
            peer_dialog_id(&tl::enums::Peer::User(tl::types::PeerUser { user_id: 7 })),
            "7"
        );
        assert_eq!(
            peer_dialog_id(&tl::enums::Peer::Chat(tl::types::PeerChat { chat_id: 7 })),
            "-7"
        );
        assert_eq!(
            peer_dialog_id(&tl::enums::Peer::Channel(tl::types::PeerChannel {
                channel_id: 7
            })),
            "-1007"
        );
    }

    fn user_fixture(id: i64, first: &str) -> tl::enums::User {
        tl::enums::User::User(tl::types::User {
            is_self: false,
            contact: false,
            mutual_contact: false,
            deleted: false,
            bot: false,
            bot_chat_history: false,
            bot_nochats: false,
            verified: false,
            restricted: false,
            min: false,
            bot_inline_geo: false,
            support: false,
            scam: false,
            apply_min_photo: false,
            fake: false,
            bot_attach_menu: false,
            premium: false,
            attach_menu_enabled: false,
            bot_can_edit: false,
            close_friend: false,
            stories_hidden: false,
            stories_unavailable: false,
            contact_require_premium: false,
            bot_business: false,
            bot_has_main_app: false,
            bot_forum_view: false,
            bot_forum_can_manage_topics: false,
            bot_can_manage_bots: false,
            bot_guestchat: false,
            bot_guard: false,
            bot_forum_sidebar: false,
            id,
            access_hash: Some(1),
            first_name: Some(first.into()),
            last_name: None,
            username: None,
            phone: None,
            photo: None,
            status: None,
            bot_info_version: None,
            restriction_reason: None,
            bot_inline_placeholder: None,
            lang_code: None,
            emoji_status: None,
            usernames: None,
            stories_max_id: None,
            color: None,
            profile_color: None,
            bot_active_users: None,
            bot_verification_icon: None,
            send_paid_messages_stars: None,
            linked_community_id: None,
        })
    }

    fn story_fixture(id: i32, date: i32) -> tl::enums::StoryItem {
        tl::enums::StoryItem::Item(Box::new(tl::types::StoryItem {
            pinned: false,
            public: true,
            close_friends: false,
            min: false,
            noforwards: false,
            edited: false,
            contacts: false,
            selected_contacts: false,
            out: false,
            id,
            date,
            from_id: None,
            fwd_from: None,
            expire_date: date + 86_400,
            caption: Some("oi".into()),
            entities: None,
            media: tl::enums::MessageMedia::Photo(tl::types::MessageMediaPhoto {
                spoiler: false,
                live_photo: false,
                photo: None,
                ttl_seconds: None,
                video: None,
            }),
            media_areas: None,
            privacy: None,
            views: Some(tl::enums::StoryViews::Views(tl::types::StoryViews {
                has_viewers: true,
                views_count: 12,
                forwards_count: None,
                reactions: None,
                reactions_count: None,
                recent_viewers: None,
            })),
            sent_reaction: None,
            albums: None,
            music: None,
        }))
    }

    #[test]
    fn stories_parse_e_builder() {
        let page = stories_page(&tl::enums::stories::AllStories::Stories(
            tl::types::stories::AllStories {
                has_more: true,
                count: 2,
                state: "st".into(),
                peer_stories: vec![tl::enums::PeerStories::Stories(tl::types::PeerStories {
                    peer: tl::enums::Peer::User(tl::types::PeerUser { user_id: 7 }),
                    max_read_id: None,
                    stories: vec![story_fixture(1, 100), story_fixture(2, 200)],
                })],
                chats: Vec::new(),
                users: vec![user_fixture(7, "Ana")],
                stealth_mode: tl::enums::StoriesStealthMode::Mode(tl::types::StoriesStealthMode {
                    active_until_date: None,
                    cooldown_until_date: None,
                }),
            },
        ));
        assert!(page.has_more);
        assert_eq!(page.state, "st");
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].id, 2); // mais recente primeiro
        assert_eq!(page.items[0].peer_name, "Ana");
        assert_eq!(page.items[0].peer_id, "7");
        assert_eq!(page.items[0].media_label, "foto");
        assert_eq!(page.items[0].views, 12);
        assert_eq!(page.items[0].caption, "oi");

        let not_modified = stories_page(&tl::enums::stories::AllStories::NotModified(
            tl::types::stories::AllStoriesNotModified {
                state: "st2".into(),
                stealth_mode: tl::enums::StoriesStealthMode::Mode(tl::types::StoriesStealthMode {
                    active_until_date: None,
                    cooldown_until_date: None,
                }),
            },
        ));
        assert!(not_modified.items.is_empty() && !not_modified.has_more);
        assert_eq!(not_modified.state, "st2");

        let first = build_get_all_stories_first();
        assert!(!first.next && !first.hidden && first.state.is_none());
        let next = build_get_all_stories(true, false, Some("st".into()));
        assert!(next.next);
        assert_eq!(next.state.as_deref(), Some("st"));
    }

    fn message_fixture(id: i32, text: &str, from: i64) -> tl::enums::Message {
        tl::enums::Message::Message(tl::types::Message {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id,
            from_id: Some(tl::enums::Peer::User(tl::types::PeerUser { user_id: from })),
            from_boosts_applied: None,
            from_rank: None,
            peer_id: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 5 }),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to: Some(tl::enums::MessageReplyHeader::Header(
                tl::types::MessageReplyHeader {
                    reply_to_scheduled: false,
                    forum_topic: false,
                    quote: false,
                    reply_to_ephemeral: false,
                    reply_to_msg_id: Some(50),
                    reply_to_peer_id: None,
                    reply_from: None,
                    reply_media: None,
                    reply_to_top_id: None,
                    quote_text: None,
                    quote_entities: None,
                    quote_offset: None,
                    todo_item_id: None,
                    poll_option: None,
                    quote_rich: None,
                },
            )),
            date: 1_700_000_000,
            message: text.into(),
            media: None,
            reply_markup: None,
            entities: None,
            views: Some(3),
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: Some(tl::enums::MessageReactions::Reactions(
                tl::types::MessageReactions {
                    min: false,
                    can_see_list: false,
                    reactions_as_tags: false,
                    results: vec![tl::enums::ReactionCount::Count(tl::types::ReactionCount {
                        chosen_order: Some(0),
                        reaction: tl::enums::Reaction::Emoji(tl::types::ReactionEmoji {
                            emoticon: "👍".into(),
                        }),
                        count: 2,
                    })],
                    recent_reactions: None,
                    top_reactors: None,
                },
            )),
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        })
    }

    #[test]
    fn replies_parse_e_builder() {
        let items = replies_items(&tl::enums::messages::Messages::ChannelMessages(
            tl::types::messages::ChannelMessages {
                inexact: false,
                pts: 0,
                count: 1,
                offset_id_offset: None,
                messages: vec![message_fixture(51, "primeiro!", 7)],
                topics: Vec::new(),
                chats: Vec::new(),
                users: vec![user_fixture(7, "Ana")],
            },
        ));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "primeiro!");
        assert_eq!(items[0].sender.as_deref(), Some("Ana"));
        assert_eq!(items[0].reply_to, Some(50));
        assert_eq!(items[0].views, Some(3));
        assert_eq!(items[0].reactions.len(), 1);
        assert!(items[0].reactions[0].chosen);

        assert!(replies_items(&tl::enums::messages::Messages::NotModified(
            tl::types::messages::MessagesNotModified { count: 0 }
        ))
        .is_empty());

        let req = build_get_replies(tl::enums::InputPeer::PeerSelf, 50, 0, 20);
        assert_eq!(req.msg_id, 50);
        assert_eq!(req.limit, 20);
        assert_eq!(req.hash, 0);
    }

    #[test]
    fn modelos_roundtrip_serde_e_json_minimo() {
        let info = poll_info(&poll_fixture(), &results_fixture());
        let json = serde_json::to_string(&info).expect("serializa");
        assert_eq!(
            serde_json::from_str::<PollInfo>(&json).expect("desserializa"),
            info
        );

        // JSON só com os campos do contrato (extras têm default).
        let minimo = r#"{"question":"q","options":[{"text":"a","votes":1,
            "percent":100.0,"chosen":true}],"total_votes":1,
            "closed":false,"quiz":false,"multiple":false}"#;
        let parsed: PollInfo = serde_json::from_str(minimo).expect("json mínimo");
        assert_eq!(parsed.id, 0);
        assert!(parsed.options[0].option.is_empty());

        let story: StoryItem = serde_json::from_str(
            r#"{"id":1,"peer_name":"Ana","date":10,"caption":"",
                "media_label":"foto","views":0}"#,
        )
        .expect("story mínima");
        assert_eq!(story.peer_id, "");

        let topic: ForumTopicItem = serde_json::from_str(
            r#"{"id":1,"title":"geral","unread":0,"pinned":false,"closed":false}"#,
        )
        .expect("tópico mínimo");
        assert_eq!(topic.icon_color, 0);
    }

    #[test]
    fn envio_no_topico_usa_top_msg_id() {
        let req = build_send_to_topic(
            tl::enums::InputPeer::PeerSelf,
            42,
            "oi tópico",
            777,
            None,
            false,
            None,
        )
        .expect("monta");
        match req.reply_to {
            Some(tl::enums::InputReplyTo::Message(r)) => {
                assert_eq!(r.top_msg_id, Some(42), "roteia p/ o tópico");
                assert_eq!(r.reply_to_msg_id, 42, "sem resposta específica: raiz");
            }
            other => panic!("reply_to inesperado: {other:?}"),
        }
        // Resposta a mensagem específica mantém o top_msg_id.
        let req = build_send_to_topic(
            tl::enums::InputPeer::PeerSelf,
            42,
            "resposta",
            778,
            Some(100),
            true,
            Some(1_900_000_000),
        )
        .expect("monta");
        assert!(req.silent);
        assert_eq!(req.schedule_date, Some(1_900_000_000));
        match req.reply_to {
            Some(tl::enums::InputReplyTo::Message(r)) => {
                assert_eq!(r.top_msg_id, Some(42));
                assert_eq!(r.reply_to_msg_id, 100);
            }
            other => panic!("reply_to inesperado: {other:?}"),
        }
        assert_eq!(
            build_send_to_topic(tl::enums::InputPeer::PeerSelf, 0, "x", 1, None, false, None).err(),
            Some(TopicSendError::InvalidTopicId(0))
        );
        assert_eq!(
            build_send_to_topic(
                tl::enums::InputPeer::PeerSelf,
                1,
                "  ",
                1,
                None,
                false,
                None
            )
            .err(),
            Some(TopicSendError::EmptyText)
        );
        assert_eq!(
            build_send_to_topic(tl::enums::InputPeer::PeerSelf, 1, "x", 0, None, false, None).err(),
            Some(TopicSendError::ZeroRandomId)
        );
    }

    #[test]
    fn historia_video_extrai_midia_do_player() {
        let media = tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: true,
            round: false,
            voice: false,
            document: Some(tl::enums::Document::Document(tl::types::Document {
                id: 9,
                access_hash: 3,
                file_reference: vec![1, 2],
                date: 100,
                mime_type: "video/mp4".into(),
                size: 123_456,
                thumbs: Some(vec![tl::enums::PhotoSize::Size(tl::types::PhotoSize {
                    r#type: "m".into(),
                    w: 320,
                    h: 568,
                    size: 999,
                })]),
                video_thumbs: None,
                dc_id: 2,
                attributes: vec![tl::enums::DocumentAttribute::Video(
                    tl::types::DocumentAttributeVideo {
                        round_message: false,
                        supports_streaming: true,
                        nosound: true,
                        duration: 12.5,
                        w: 720,
                        h: 1280,
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: Some("h264".into()),
                    },
                )],
            })),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        let raw = tl::types::StoryItem {
            pinned: false,
            public: true,
            close_friends: false,
            min: false,
            noforwards: false,
            edited: false,
            contacts: false,
            selected_contacts: false,
            out: false,
            id: 5,
            date: 1_700_000_000,
            from_id: None,
            fwd_from: None,
            expire_date: 1_700_086_400,
            caption: Some("legenda".into()),
            entities: None,
            media: media.clone(),
            media_areas: None,
            privacy: None,
            views: Some(tl::enums::StoryViews::Views(tl::types::StoryViews {
                has_viewers: true,
                views_count: 30,
                forwards_count: Some(2),
                reactions: None,
                reactions_count: Some(4),
                recent_viewers: None,
            })),
            sent_reaction: None,
            albums: None,
            music: None,
        };
        let item = story_item(&raw, "Ana", "7");
        assert_eq!(item.kind, StoryMediaKind::Video);
        assert_eq!(item.mime_type, "video/mp4");
        assert_eq!(item.duration_secs, 12.5);
        assert_eq!((item.width, item.height), (720, 1280));
        assert_eq!(item.size_bytes, 123_456);
        assert_eq!(item.views, 30);
        assert_eq!(item.forwards, 2);
        assert_eq!(item.reactions, 4);
        assert!(item.no_sound);
        assert_eq!(item.display_secs(), 12.5);
        assert_eq!(item.file_extension(), "mp4");
        assert!(!item.is_webm_video(), "MP4/H.264 não é WebM");

        // Download: arquivo inteiro (thumb_size vazio) vs pôster.
        match story_download_location(&media, false) {
            Some(tl::enums::InputFileLocation::InputDocumentFileLocation(loc)) => {
                assert_eq!(loc.id, 9);
                assert_eq!(loc.thumb_size, "");
            }
            other => panic!("location inesperada: {other:?}"),
        }
        match story_download_location(&media, true) {
            Some(tl::enums::InputFileLocation::InputDocumentFileLocation(loc)) => {
                assert_eq!(loc.thumb_size, "m");
            }
            other => panic!("location inesperada: {other:?}"),
        }
        // Foto: display padrão de 5s.
        let mut photo = item.clone();
        photo.kind = StoryMediaKind::Photo;
        assert_eq!(photo.display_secs(), 5.0);
        assert_eq!(photo.file_extension(), "jpg");
    }
}

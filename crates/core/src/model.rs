//! Modelos de apresentação, independentes do grammers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatKind {
    #[default]
    User,
    Group,
    Channel,
    Community,
}

impl ChatKind {
    pub fn label(self) -> &'static str {
        match self {
            ChatKind::User => "conversa",
            ChatKind::Group => "grupo",
            ChatKind::Channel => "canal",
            ChatKind::Community => "comunidade",
        }
    }
}

/// Presença detalhada do peer (last seen), como o servidor informa.
/// `Offline`/`Online` trazem o instante em [`ChatSummary::last_seen`]
/// (offline = última vez online; online = expiração do status).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LastSeenKind {
    #[default]
    Unknown,
    Online,
    Offline,
    Recently,
    LastWeek,
    LastMonth,
    Empty,
}

impl LastSeenKind {
    pub fn label(self) -> &'static str {
        match self {
            LastSeenKind::Online => "online",
            LastSeenKind::Offline => "visto por último",
            LastSeenKind::Recently => "visto recentemente",
            LastSeenKind::LastWeek => "visto na última semana",
            LastSeenKind::LastMonth => "visto no último mês",
            LastSeenKind::Empty | LastSeenKind::Unknown => "",
        }
    }
}

/// Resumo de um chat na lista (modelo v2, wave 1A).
///
/// Campos novos são aditivos com `#[serde(default)]`: JSON antigo
/// continua legível e literais novos podem usar `..Default::default()`.
/// `None`/0/`false` = o servidor não informou (nunca inventado).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatSummary {
    /// Chave estável (Bot API dialog id em texto).
    pub id: String,
    pub name: String,
    pub username: Option<String>,
    pub kind: ChatKind,
    pub preview: String,
    /// Unix seconds da última mensagem (0 = sem mensagem).
    pub last_date: i64,
    pub unread: i32,
    pub pinned: bool,
    pub outgoing_last: bool,
    /// Usuário online agora (sempre `false` para grupo/canal).
    #[serde(default)]
    pub online: bool,
    /// Rascunho não enviado neste chat (vazio = sem rascunho).
    #[serde(default)]
    pub draft: String,
    /// Foto de perfil já baixada em cache local, se houver.
    #[serde(default)]
    pub photo_path: Option<String>,
    /// Maior id de mensagem nossa já lida pelo outro lado (recibo).
    #[serde(default)]
    pub read_outbox_max_id: i32,
    /// É um bot (pode ter menu/mini app).
    #[serde(default)]
    pub is_bot: bool,
    // --- modelo v2 (wave 1A) ---
    /// Notificações silenciadas agora (`mute_until` no futuro).
    #[serde(default)]
    pub muted: bool,
    /// Unix seconds até quando está silenciado (`None` = não silenciado;
    /// valor muito alto = para sempre, como o Telegram manda).
    #[serde(default)]
    pub mute_until: Option<i64>,
    /// Selo de verificado (usuário/canal/grupo).
    #[serde(default)]
    pub verified: bool,
    /// Marcado como scam pelo Telegram.
    #[serde(default)]
    pub scam: bool,
    /// Marcado como fake pelo Telegram.
    #[serde(default)]
    pub fake: bool,
    /// Peer com Telegram Premium (só usuários).
    #[serde(default)]
    pub premium: bool,
    /// Conta/chat com restrição aplicada.
    #[serde(default)]
    pub restricted: bool,
    /// Texto da restrição, quando informado.
    #[serde(default)]
    pub restriction_reason: Option<String>,
    /// Arquivado (`folder_id == 1` no diálogo).
    #[serde(default)]
    pub archived: bool,
    /// Pasta do diálogo (1 = arquivados); `None` = lista principal.
    #[serde(default)]
    pub folder_id: Option<i32>,
    /// Pastas (filtros) que contêm este chat, quando conhecidas
    /// (preenchido ao carregar as pastas; vazio = não calculado).
    #[serde(default)]
    pub folder_ids: Vec<i32>,
    /// Menções não lidas (badge `@`).
    #[serde(default)]
    pub mention_unread: i32,
    /// Reações não vistas.
    #[serde(default)]
    pub reaction_unread: i32,
    /// Votos em enquete não vistos.
    #[serde(default)]
    pub poll_vote_unread: i32,
    /// Marcado manualmente como não lido.
    #[serde(default)]
    pub unread_mark: bool,
    /// Maior id de mensagem recebida já lida por nós.
    #[serde(default)]
    pub read_inbox_max_id: i32,
    /// Id da última mensagem do diálogo (0 = sem mensagem).
    #[serde(default)]
    pub top_message_id: i32,
    /// Ordem entre os fixados (0 = primeiro); `None` = não fixado
    /// ou ordem desconhecida.
    #[serde(default)]
    pub pinned_order: Option<i32>,
    /// Tipo de presença detalhada (usuários).
    #[serde(default)]
    pub last_seen_kind: LastSeenKind,
    /// Unix seconds da última vez online (offline) ou da expiração
    /// do status online; `None` quando o servidor esconde.
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// Membros/inscritos, quando o peer informa (grupo/canal).
    #[serde(default)]
    pub member_count: Option<i32>,
    /// Membros online agora (só via info completa do chat).
    #[serde(default)]
    pub online_count: Option<i32>,
    /// Canal de transmissão (broadcast).
    #[serde(default)]
    pub is_channel: bool,
    /// Grupo (básico ou supergrupo).
    #[serde(default)]
    pub is_group: bool,
    /// Supergrupo (megagroup).
    #[serde(default)]
    pub is_megagroup: bool,
    /// Grupo com tópicos (fórum).
    #[serde(default)]
    pub is_forum: bool,
    /// Somos o criador/dono.
    #[serde(default)]
    pub is_creator: bool,
    /// Saímos/fomos removidos (left).
    #[serde(default)]
    pub is_left: bool,
    /// É nosso contato.
    #[serde(default)]
    pub is_contact: bool,
    /// Contato mútuo.
    #[serde(default)]
    pub is_mutual_contact: bool,
    /// É a nossa própria conta (Mensagens salvas).
    #[serde(default)]
    pub is_self: bool,
    /// Conta excluída.
    #[serde(default)]
    pub is_deleted: bool,
    /// Tem história não vista / história ativa conhecida.
    #[serde(default)]
    pub has_story: bool,
    /// Maior id de história ativa conhecida.
    #[serde(default)]
    pub story_max_id: Option<i32>,
    /// Emoji status (document id do custom emoji), se houver.
    #[serde(default)]
    pub emoji_status_id: Option<i64>,
    /// Bio/descrição (só via info completa; `None` na lista).
    #[serde(default)]
    pub bio: Option<String>,
    /// Telefone visível (só via info completa e se a privacidade
    /// do peer permite; nunca logar).
    #[serde(default)]
    pub phone: Option<String>,
    /// Autor da prévia em grupo (nome), p/ pintar em cor de serviço.
    #[serde(default)]
    pub preview_sender: Option<String>,
    /// Tipo de mídia da prévia, quando a última msg é mídia.
    #[serde(default)]
    pub preview_media_kind: Option<MediaKind>,
    /// Unix seconds do rascunho do servidor (0/`None` = sem).
    #[serde(default)]
    pub draft_date: Option<i64>,
    /// Mensagem respondida pelo rascunho do servidor.
    #[serde(default)]
    pub draft_reply_to: Option<i32>,
    /// Entidades de formatação do rascunho do servidor.
    #[serde(default)]
    pub draft_entities: Vec<MessageEntityItem>,
    /// Rascunho sem prévia de link.
    #[serde(default)]
    pub draft_no_webpage: bool,
}

/// Alias do nome usado nas auditorias/UI wave.
pub type ChatItem = ChatSummary;

/// Botão de mini app (web_app) numa mensagem de bot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WebAppButton {
    pub text: String,
    pub url: String,
    /// `true` = simple webview (menu/attachment), sem query_id;
    /// `false` = webview de botão inline (sendData volta ao bot).
    pub simple: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReactionItem {
    /// Emoticon da reação. Emoji customizado vem como
    /// `custom:<document_id>` (não há glifo Unicode para ele).
    pub emoji: String,
    pub count: i32,
    /// Nós reagimos com este emoji.
    pub chosen: bool,
    /// Ordem da nossa escolha (0 = primeira); `None` = não escolhemos.
    #[serde(default)]
    pub chosen_order: Option<i32>,
    /// Document id quando é custom emoji.
    #[serde(default)]
    pub custom_emoji_id: Option<i64>,
    /// Reação paga (Stars).
    #[serde(default)]
    pub paid: bool,
}

/// Quem reagiu recentemente (detalhe p/ tooltip/lista da UI).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReactionPeerItem {
    /// Dialog id do peer (mesmo formato de [`ChatSummary::id`]).
    pub peer_id: String,
    pub emoji: String,
    #[serde(default)]
    pub custom_emoji_id: Option<i64>,
    #[serde(default)]
    pub paid: bool,
    /// Unix seconds da reação (0 = desconhecido, ex. top reactors).
    #[serde(default)]
    pub date: i64,
    /// É a nossa reação.
    #[serde(default)]
    pub mine: bool,
    /// Ainda não vista por nós.
    #[serde(default)]
    pub unread: bool,
    /// Quantas vezes este peer reagiu (top reactors; 1 nos recentes).
    #[serde(default = "default_one_i32")]
    pub count: i32,
}

fn default_one_i32() -> i32 {
    1
}

/// Mensagem na conversa (modelo v2, wave 1A). Campos novos são
/// aditivos com `#[serde(default)]`; literais podem usar
/// `..Default::default()`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageItem {
    pub id: i32,
    pub text: String,
    pub outgoing: bool,
    pub date: i64,
    pub sender: Option<String>,
    /// Rótulo da mídia ("foto", "documento", "sticker"...) se houver.
    pub media_label: Option<String>,
    pub reply_to: Option<i32>,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub reactions: Vec<ReactionItem>,
    /// Visualizações (canais), quando o Telegram informa.
    #[serde(default)]
    pub views: Option<i32>,
    /// Trecho da mensagem respondida, quando ela está no histórico
    /// carregado; `None` quando não deu para resolver localmente.
    #[serde(default)]
    pub reply_preview: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    /// Sticker da mensagem (id/emoji/tipo), se a mídia for sticker.
    #[serde(default)]
    pub sticker: Option<StickerInfo>,
    /// Botões de mini app da mensagem (reply markup web_app).
    #[serde(default)]
    pub web_app_buttons: Vec<WebAppButton>,
    /// Enquete da mensagem, se a mídia for poll.
    #[serde(default)]
    pub poll: Option<crate::surface_polls::PollInfo>,
    // --- modelo v2 (wave 1A) ---
    /// Entidades de formatação (offset/length em unidades UTF-16,
    /// como o Telegram manda; ver [`entity_byte_range`]).
    #[serde(default)]
    pub entities: Vec<MessageEntityItem>,
    /// Dialog id do remetente (cor do nome/avatar por peer, não por nome).
    #[serde(default)]
    pub sender_id: Option<String>,
    /// @username do remetente, quando conhecido.
    #[serde(default)]
    pub sender_username: Option<String>,
    /// Encaminhada de (cabeçalho de forward), se for forward.
    #[serde(default)]
    pub forwarded_from: Option<ForwardInfo>,
    /// Bot inline que gerou a mensagem (dialog id), se via bot.
    #[serde(default)]
    pub via_bot_id: Option<String>,
    /// Nome do bot inline, quando resolvível localmente.
    #[serde(default)]
    pub via_bot_name: Option<String>,
    /// Mensagem de serviço (entrou/fixou/chamada/…), se for.
    #[serde(default)]
    pub service: Option<ServiceMessage>,
    /// Mídia detalhada (foto/vídeo/voz/arquivo/…), se houver.
    /// `media_label` continua p/ compatibilidade da UI atual.
    #[serde(default)]
    pub media: Option<MediaInfo>,
    /// Id do álbum (media group); mensagens com o mesmo id formam grade.
    #[serde(default)]
    pub grouped_id: Option<i64>,
    /// Teclado completo (inline ou reply), se houver.
    /// `web_app_buttons` continua derivado p/ compatibilidade.
    #[serde(default)]
    pub reply_markup: Option<ReplyMarkupInfo>,
    /// Encaminhamentos (canais), quando informado.
    #[serde(default)]
    pub forwards: Option<i32>,
    /// Unix seconds da última edição.
    #[serde(default)]
    pub edit_date: Option<i64>,
    /// Autor do post em canal com assinatura.
    #[serde(default)]
    pub post_author: Option<String>,
    /// Post de canal (broadcast).
    #[serde(default)]
    pub post: bool,
    /// Enviada sem som.
    #[serde(default)]
    pub silent: bool,
    /// Menciona a gente.
    #[serde(default)]
    pub mentioned: bool,
    /// Mídia ainda não aberta por nós.
    #[serde(default)]
    pub media_unread: bool,
    /// Quem reagiu recentemente / top reactors (detalhe).
    #[serde(default)]
    pub reaction_peers: Vec<ReactionPeerItem>,
    /// Podemos ver a lista de quem reagiu.
    #[serde(default)]
    pub can_see_reaction_list: bool,
    /// Stars pagos por esta mensagem/mídia paga, se houver.
    #[serde(default)]
    pub paid_stars: Option<i64>,
    /// Checklist/to-do da mensagem, se a mídia for todo.
    #[serde(default)]
    pub checklist: Option<ChecklistInfo>,
    /// Prévia de link (webpage), se houver.
    #[serde(default)]
    pub webpage: Option<WebPageInfo>,
    /// Autor da mensagem respondida (nome), quando resolvível.
    #[serde(default)]
    pub reply_sender: Option<String>,
    /// Dialog id do autor da mensagem respondida.
    #[serde(default)]
    pub reply_sender_id: Option<String>,
    /// Trecho citado no reply (quote), se houver.
    #[serde(default)]
    pub quote_text: Option<String>,
    /// Entidades do trecho citado.
    #[serde(default)]
    pub quote_entities: Vec<MessageEntityItem>,
    /// Miniatura da mídia da mensagem respondida (bytes de imagem),
    /// p/ o thumb no bloco de reply. `None` = ainda não baixada
    /// (ver `reply_has_thumb`) ou sem thumb.
    #[serde(default)]
    pub reply_thumb: Option<Vec<u8>>,
    /// A mensagem respondida tem mídia visual com thumb (embutida
    /// ou baixável): a UI reserva o placeholder e pede
    /// `Command::LoadReplyThumb` se `reply_thumb` ainda é `None`.
    #[serde(default)]
    pub reply_has_thumb: bool,
    /// Respostas/comentários (canal com discussão).
    #[serde(default)]
    pub replies_count: Option<i32>,
    /// TTL de autodestruição em segundos, se houver.
    #[serde(default)]
    pub ttl_period: Option<i32>,
    /// Efeito de mensagem (document id), se houver.
    #[serde(default)]
    pub effect_id: Option<i64>,
    /// Texto da restrição aplicada à mensagem, se houver.
    #[serde(default)]
    pub restriction_reason: Option<String>,
}

// ---------------------------------------------------------------------
// Modelo v2 (wave 1A): entidades, mídia, botões, serviço, forward,
// checklist, webpage, contato, info completa, pastas editáveis.
// ---------------------------------------------------------------------

/// Tipo de entidade de formatação de texto.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntityKind {
    #[default]
    Unknown,
    Mention,
    Hashtag,
    BotCommand,
    Url,
    Email,
    Bold,
    Italic,
    Code,
    /// Bloco de código (com `language`).
    Pre,
    /// Link com texto próprio (`url`).
    TextUrl,
    /// Menção a usuário por id (`user_id`).
    MentionName,
    Phone,
    Cashtag,
    Underline,
    Strike,
    BankCard,
    Spoiler,
    /// Emoji customizado (`document_id`).
    CustomEmoji,
    Blockquote,
    FormattedDate,
}

/// Entidade de formatação. `offset`/`length` em unidades UTF-16
/// (padrão do Telegram) — use [`entity_byte_range`]/[`entity_text`]
/// p/ converter p/ índices de bytes do `String` Rust.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageEntityItem {
    pub kind: EntityKind,
    pub offset: i32,
    pub length: i32,
    /// Destino (TextUrl).
    #[serde(default)]
    pub url: Option<String>,
    /// Dialog id do usuário (MentionName).
    #[serde(default)]
    pub user_id: Option<String>,
    /// Linguagem do bloco (Pre).
    #[serde(default)]
    pub language: Option<String>,
    /// Document id (CustomEmoji).
    #[serde(default)]
    pub document_id: Option<i64>,
    /// Citação recolhida (Blockquote).
    #[serde(default)]
    pub collapsed: bool,
    /// Unix seconds (FormattedDate).
    #[serde(default)]
    pub date: Option<i64>,
}

impl MessageEntityItem {
    pub fn new(kind: EntityKind, offset: i32, length: i32) -> Self {
        Self {
            kind,
            offset,
            length,
            ..Default::default()
        }
    }
}

/// Converte offset/length UTF-16 p/ faixa de bytes em `text`.
/// `None` se a faixa sai do texto ou corta um par substituto.
pub fn entity_byte_range(text: &str, offset: i32, length: i32) -> Option<std::ops::Range<usize>> {
    if offset < 0 || length < 0 {
        return None;
    }
    let start_u16 = offset as usize;
    let end_u16 = start_u16.checked_add(length as usize)?;
    let mut u16_pos = 0usize;
    let mut start = None;
    let mut end = None;
    for (byte_pos, ch) in text.char_indices() {
        if u16_pos == start_u16 {
            start = Some(byte_pos);
        }
        if u16_pos == end_u16 {
            end = Some(byte_pos);
        }
        u16_pos += ch.len_utf16();
    }
    if u16_pos == start_u16 {
        start = Some(text.len());
    }
    if u16_pos == end_u16 {
        end = Some(text.len());
    }
    match (start, end) {
        (Some(s), Some(e)) if s <= e => Some(s..e),
        _ => None,
    }
}

/// Trecho de `text` coberto pela entidade, se a faixa for válida.
pub fn entity_text<'a>(text: &'a str, entity: &MessageEntityItem) -> Option<&'a str> {
    let range = entity_byte_range(text, entity.offset, entity.length)?;
    text.get(range)
}

/// Origem de mensagem encaminhada.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ForwardInfo {
    /// Dialog id da origem (usuário/canal), quando visível.
    #[serde(default)]
    pub sender_id: Option<String>,
    /// Nome da origem (ou nome oculto informado pelo servidor).
    #[serde(default)]
    pub sender_name: Option<String>,
    /// Unix seconds da mensagem original (0 = desconhecido).
    #[serde(default)]
    pub date: i64,
    /// Id do post no canal de origem.
    #[serde(default)]
    pub channel_post_id: Option<i32>,
    /// Autor assinado do post de origem.
    #[serde(default)]
    pub post_author: Option<String>,
    /// Importada de outro app (histórico importado).
    #[serde(default)]
    pub imported: bool,
}

/// Tipo de mensagem de serviço.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceKind {
    #[default]
    Other,
    ChatCreated,
    TitleChanged,
    PhotoChanged,
    PhotoRemoved,
    MemberAdded,
    MemberRemoved,
    JoinedByLink,
    JoinedByRequest,
    ChannelCreated,
    MigratedTo,
    MigratedFrom,
    Pinned,
    HistoryCleared,
    GameScore,
    PaymentSent,
    PhoneCall,
    ScreenshotTaken,
    Custom,
    BotAllowed,
    ContactSignUp,
    GroupCall,
    GroupCallScheduled,
    InviteToGroupCall,
    MessagesTtlChanged,
    ChatThemeChanged,
    TopicCreated,
    TopicEdited,
    WallPaperChanged,
    GiftPremium,
    GiftStars,
    StarGift,
    BoostApplied,
    TodoCompletions,
    TodoAppendTasks,
    PollAnswerChanged,
    ConferenceCall,
}

/// Mensagem de serviço renderizável como pílula centrada.
/// `text` já vem em pt-BR (com nome do autor quando conhecido).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceMessage {
    pub kind: ServiceKind,
    pub text: String,
    /// Dialog id de quem fez a ação, quando informado.
    #[serde(default)]
    pub actor_id: Option<String>,
    /// Duração em segundos (chamada), quando houver.
    #[serde(default)]
    pub duration_secs: Option<i32>,
    /// Chamada de vídeo.
    #[serde(default)]
    pub video_call: bool,
    /// Chamada perdida/recusada (quando o servidor diz).
    #[serde(default)]
    pub call_missed: bool,
}

/// Tipo de mídia de uma mensagem.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    #[default]
    Unsupported,
    Photo,
    Video,
    Voice,
    Audio,
    Gif,
    Document,
    RoundVideo,
    Sticker,
    Poll,
    WebPage,
    Geo,
    GeoLive,
    Contact,
    Dice,
    Venue,
    Invoice,
    Game,
    Todo,
    PaidMedia,
    Story,
    Giveaway,
}

impl MediaKind {
    /// Rótulo curto pt-BR (mesmo vocabulário do `media_label` antigo).
    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Photo => "foto",
            MediaKind::Video => "vídeo",
            MediaKind::Voice => "mensagem de voz",
            MediaKind::Audio => "áudio",
            MediaKind::Gif => "GIF",
            MediaKind::Document => "documento",
            MediaKind::RoundVideo => "vídeo redondo",
            MediaKind::Sticker => "sticker",
            MediaKind::Poll => "enquete",
            MediaKind::WebPage => "link",
            MediaKind::Geo | MediaKind::GeoLive => "localização",
            MediaKind::Contact => "contato",
            MediaKind::Dice => "dado",
            MediaKind::Venue => "local",
            MediaKind::Invoice => "fatura",
            MediaKind::Game => "jogo",
            MediaKind::Todo => "checklist",
            MediaKind::PaidMedia => "mídia paga",
            MediaKind::Story => "história",
            MediaKind::Giveaway => "sorteio",
            MediaKind::Unsupported => "mídia",
        }
    }
}

/// Mídia detalhada de uma mensagem. Tudo opcional: o que o TL não
/// traz fica `None` (nunca inventado). `thumbnail` são os bytes da
/// miniatura embutida (stripped/cached size), quando o servidor manda.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub kind: MediaKind,
    #[serde(default)]
    pub width: Option<i32>,
    #[serde(default)]
    pub height: Option<i32>,
    /// Duração em segundos (vídeo/voz/áudio/GIF).
    #[serde(default)]
    pub duration_secs: Option<f64>,
    /// Tamanho do arquivo em bytes.
    #[serde(default)]
    pub file_size: Option<i64>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    /// Título (áudio/vídeo/documento com atributo).
    #[serde(default)]
    pub title: Option<String>,
    /// Artista (áudio).
    #[serde(default)]
    pub performer: Option<String>,
    /// Waveform da voz (bytes 0..=31 por barra, como o Telegram manda).
    #[serde(default)]
    pub waveform: Option<Vec<u8>>,
    /// Miniatura embutida (bytes crus stripped/cached).
    #[serde(default)]
    pub thumbnail: Option<Vec<u8>>,
    #[serde(default)]
    pub thumb_width: Option<i32>,
    #[serde(default)]
    pub thumb_height: Option<i32>,
    /// Mídia com spoiler (borrada até clicar).
    #[serde(default)]
    pub spoiler: bool,
    /// TTL de autodestruição da mídia em segundos.
    #[serde(default)]
    pub ttl_seconds: Option<i32>,
    /// Document id (documento/sticker/áudio/vídeo…).
    #[serde(default)]
    pub document_id: Option<i64>,
    /// Photo id (foto).
    #[serde(default)]
    pub photo_id: Option<i64>,
    /// Animado (GIF/sticker animado).
    #[serde(default)]
    pub animated: bool,
    /// Vídeo redondo (round message).
    #[serde(default)]
    pub round: bool,
    /// Mensagem de voz.
    #[serde(default)]
    pub voice: bool,
    /// Suporta streaming progressivo.
    #[serde(default)]
    pub supports_streaming: bool,
    /// Emoji/alt do sticker ou custom emoji.
    #[serde(default)]
    pub alt_text: Option<String>,
    /// Latitude/longitude (geo/local).
    #[serde(default)]
    pub latitude: Option<f64>,
    #[serde(default)]
    pub longitude: Option<f64>,
    /// Nome do local/contato/jogo/fatura.
    #[serde(default)]
    pub name: Option<String>,
    /// Endereço (local) ou descrição (fatura/jogo).
    #[serde(default)]
    pub description: Option<String>,
    /// Telefone (contato compartilhado; nunca logar).
    #[serde(default)]
    pub phone_number: Option<String>,
    /// Valor do dado.
    #[serde(default)]
    pub dice_value: Option<i32>,
    /// Moeda/valor (fatura, em centavos da moeda).
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub total_amount: Option<i64>,
    /// Stars p/ desbloquear (mídia paga).
    #[serde(default)]
    pub paid_stars: Option<i64>,
}

/// Tipo de botão de teclado (inline ou reply).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ButtonKind {
    #[default]
    Text,
    Callback,
    Url,
    WebApp,
    SwitchInline,
    SwitchInlineSamePeer,
    Buy,
    Game,
    UrlAuth,
    UserProfile,
    CopyText,
    Disabled,
    RequestPhone,
    RequestGeo,
    RequestPoll,
    RequestPeer,
}

/// Botão de teclado de bot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ButtonInfo {
    pub text: String,
    pub kind: ButtonKind,
    /// Dados do callback (botões Callback).
    #[serde(default)]
    pub callback_data: Option<Vec<u8>>,
    /// Destino (Url/UrlAuth/WebApp).
    #[serde(default)]
    pub url: Option<String>,
    /// Query pré-preenchida (SwitchInline).
    #[serde(default)]
    pub switch_inline_query: Option<String>,
    /// Texto p/ copiar (CopyText).
    #[serde(default)]
    pub copy_text: Option<String>,
    /// Dialog id do perfil (UserProfile).
    #[serde(default)]
    pub user_id: Option<String>,
    /// Callback exige senha 2FA.
    #[serde(default)]
    pub requires_password: bool,
}

/// Teclado completo da mensagem (grade de linhas).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplyMarkupInfo {
    /// `true` = inline (sob a bolha); `false` = reply keyboard.
    pub inline: bool,
    pub rows: Vec<Vec<ButtonInfo>>,
    /// Placeholder do composer (reply keyboard/force reply).
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub resize: bool,
    #[serde(default)]
    pub single_use: bool,
    #[serde(default)]
    pub persistent: bool,
    #[serde(default)]
    pub selective: bool,
    /// Esconder o teclado reply.
    #[serde(default)]
    pub hidden: bool,
    /// Forçar resposta (force reply).
    #[serde(default)]
    pub force_reply: bool,
}

/// Item de checklist/to-do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChecklistItem {
    pub id: i32,
    pub title: String,
    #[serde(default)]
    pub title_entities: Vec<MessageEntityItem>,
    #[serde(default)]
    pub completed: bool,
    /// Dialog id de quem concluiu.
    #[serde(default)]
    pub completed_by_id: Option<String>,
    /// Unix seconds da conclusão.
    #[serde(default)]
    pub completed_date: Option<i64>,
}

/// Checklist/to-do de uma mensagem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChecklistInfo {
    pub title: String,
    #[serde(default)]
    pub title_entities: Vec<MessageEntityItem>,
    pub items: Vec<ChecklistItem>,
    #[serde(default)]
    pub others_can_append: bool,
    #[serde(default)]
    pub others_can_complete: bool,
}

/// Prévia de link (webpage) de uma mensagem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WebPageInfo {
    pub url: String,
    #[serde(default)]
    pub display_url: Option<String>,
    /// Tipo ("article", "photo", "video"…).
    #[serde(default)]
    pub page_type: Option<String>,
    #[serde(default)]
    pub site_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// Photo id da imagem da prévia.
    #[serde(default)]
    pub photo_id: Option<i64>,
    #[serde(default)]
    pub photo_width: Option<i32>,
    #[serde(default)]
    pub photo_height: Option<i32>,
    /// Miniatura embutida da foto da prévia.
    #[serde(default)]
    pub thumbnail: Option<Vec<u8>>,
    /// Document id (GIF/vídeo da prévia).
    #[serde(default)]
    pub document_id: Option<i64>,
    #[serde(default)]
    pub embed_url: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<i32>,
    /// Mídia grande na prévia.
    #[serde(default)]
    pub has_large_media: bool,
}

/// Contato da agenda.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContactItem {
    /// Dialog id do usuário.
    pub chat_id: String,
    pub name: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub last_seen_kind: LastSeenKind,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub mutual: bool,
    #[serde(default)]
    pub premium: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub photo_path: Option<String>,
}

/// Info completa de um chat (painel de perfil/info da UI).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub chat: ChatSummary,
    /// Bio/descrição completa.
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub member_count: Option<i32>,
    #[serde(default)]
    pub online_count: Option<i32>,
    #[serde(default)]
    pub admins_count: Option<i32>,
    /// Mensagem fixada atual.
    #[serde(default)]
    pub pinned_message_id: Option<i32>,
    /// Contagens de mídia compartilhada por filtro
    /// (fotos/vídeos/arquivos/links/voz/música/GIFs), quando pedidas.
    #[serde(default)]
    pub shared_counts: Vec<SharedMediaCount>,
    /// Bloqueado por nós (usuário/canal).
    #[serde(default)]
    pub blocked: bool,
    /// Podemos fixar mensagens aqui.
    #[serde(default)]
    pub can_pin_message: bool,
    /// Link de convite exportado, quando visível p/ nós.
    #[serde(default)]
    pub invite_link: Option<String>,
    /// Id do grupo de discussão ligado (canal), dialog id.
    #[serde(default)]
    pub linked_chat_id: Option<String>,
    /// Slow mode em segundos (grupo).
    #[serde(default)]
    pub slowmode_seconds: Option<i32>,
    /// TTL padrão de autodestruição em segundos.
    #[serde(default)]
    pub ttl_period: Option<i32>,
}

/// Contagem de mídia compartilhada de um filtro.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SharedMediaCount {
    pub filter: SearchFilterKind,
    pub count: i32,
}

/// Filtro de busca de mensagens/mídia compartilhada.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchFilterKind {
    #[default]
    All,
    Photos,
    Videos,
    PhotoVideo,
    Documents,
    Links,
    Gifs,
    Voice,
    Music,
    RoundVideo,
    Mentions,
    Geo,
    Contacts,
    Pinned,
    Polls,
    ChatPhotos,
    PhoneCalls,
}

impl SearchFilterKind {
    pub fn label(self) -> &'static str {
        match self {
            SearchFilterKind::All => "todas",
            SearchFilterKind::Photos => "fotos",
            SearchFilterKind::Videos => "vídeos",
            SearchFilterKind::PhotoVideo => "fotos e vídeos",
            SearchFilterKind::Documents => "arquivos",
            SearchFilterKind::Links => "links",
            SearchFilterKind::Gifs => "GIFs",
            SearchFilterKind::Voice => "voz",
            SearchFilterKind::Music => "música",
            SearchFilterKind::RoundVideo => "vídeos redondos",
            SearchFilterKind::Mentions => "menções",
            SearchFilterKind::Geo => "locais",
            SearchFilterKind::Contacts => "contatos",
            SearchFilterKind::Pinned => "fixadas",
            SearchFilterKind::Polls => "enquetes",
            SearchFilterKind::ChatPhotos => "fotos do chat",
            SearchFilterKind::PhoneCalls => "chamadas",
        }
    }
}

/// Perfil próprio editável.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OwnProfile {
    pub chat_id: String,
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub premium: bool,
    #[serde(default)]
    pub photo_path: Option<String>,
}

/// Pasta editável (criar/editar): regras + peers por dialog id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderDraft {
    pub title: String,
    #[serde(default)]
    pub title_entities: Vec<MessageEntityItem>,
    #[serde(default)]
    pub emoticon: Option<String>,
    /// Cor da pasta (índice do Telegram), quando houver.
    #[serde(default)]
    pub color: Option<i32>,
    #[serde(default)]
    pub contacts: bool,
    #[serde(default)]
    pub non_contacts: bool,
    #[serde(default)]
    pub groups: bool,
    #[serde(default)]
    pub broadcasts: bool,
    #[serde(default)]
    pub bots: bool,
    #[serde(default)]
    pub exclude_muted: bool,
    #[serde(default)]
    pub exclude_read: bool,
    #[serde(default)]
    pub exclude_archived: bool,
    #[serde(default)]
    pub pinned_chat_ids: Vec<String>,
    #[serde(default)]
    pub include_chat_ids: Vec<String>,
    #[serde(default)]
    pub exclude_chat_ids: Vec<String>,
}

/// Resposta de botão callback de bot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CallbackAnswer {
    #[serde(default)]
    pub message: Option<String>,
    /// Mostrar como alerta (modal) em vez de toast.
    #[serde(default)]
    pub alert: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub cache_time: i32,
}

/// Prévia de convite (link de entrada) antes de entrar.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InvitePreview {
    pub title: String,
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub member_count: Option<i32>,
    #[serde(default)]
    pub is_channel: bool,
    #[serde(default)]
    pub is_group: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub scam: bool,
    #[serde(default)]
    pub fake: bool,
    /// Precisa de aprovação p/ entrar.
    #[serde(default)]
    pub request_needed: bool,
    /// Já somos membros (chat_id conhecido).
    #[serde(default)]
    pub already_member_chat_id: Option<String>,
}

/// Formato do arquivo de um sticker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StickerKind {
    /// WebP/PNG estático.
    Static,
    /// Animado TGS (Lottie gzipado, `application/x-tgsticker`).
    AnimatedTgs,
    /// Vídeo WebM (VP9 + alpha, `video/webm`).
    VideoWebm,
    #[default]
    Unknown,
}

impl StickerKind {
    /// Classifica pelo MIME type do documento.
    pub fn from_mime(mime: &str) -> Self {
        match mime {
            "application/x-tgsticker" => StickerKind::AnimatedTgs,
            "video/webm" => StickerKind::VideoWebm,
            "image/webp" | "image/png" | "image/jpeg" => StickerKind::Static,
            _ => StickerKind::Unknown,
        }
    }

    /// Extensão do arquivo em cache.
    pub fn extension(self) -> &'static str {
        match self {
            StickerKind::AnimatedTgs => "tgs",
            StickerKind::VideoWebm => "webm",
            StickerKind::Static => "webp",
            StickerKind::Unknown => "bin",
        }
    }

    pub fn is_animated(self) -> bool {
        matches!(self, StickerKind::AnimatedTgs | StickerKind::VideoWebm)
    }
}

/// Sticker anexado a uma mensagem; `id` é o document id em texto,
/// a chave do cache local de arquivos (`data_dir()/stickers/`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickerInfo {
    pub id: String,
    pub emoji: String,
    #[serde(default)]
    pub kind: StickerKind,
}

/// Pasta de chats (filtro de diálogos do Telegram).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderItem {
    pub id: i32,
    pub title: String,
    /// Ids no mesmo formato de [`ChatSummary::id`]
    /// (fixados da pasta primeiro, depois incluídos, sem repetir).
    pub chat_ids: Vec<String>,
    // --- modelo v2 (wave 1A): regras p/ editar a pasta ---
    #[serde(default)]
    pub title_entities: Vec<MessageEntityItem>,
    #[serde(default)]
    pub emoticon: Option<String>,
    #[serde(default)]
    pub color: Option<i32>,
    /// Pasta compartilhada (chatlist).
    #[serde(default)]
    pub is_chatlist: bool,
    #[serde(default)]
    pub contacts: bool,
    #[serde(default)]
    pub non_contacts: bool,
    #[serde(default)]
    pub groups: bool,
    #[serde(default)]
    pub broadcasts: bool,
    #[serde(default)]
    pub bots: bool,
    #[serde(default)]
    pub exclude_muted: bool,
    #[serde(default)]
    pub exclude_read: bool,
    #[serde(default)]
    pub exclude_archived: bool,
    #[serde(default)]
    pub pinned_chat_ids: Vec<String>,
    #[serde(default)]
    pub include_chat_ids: Vec<String>,
    #[serde(default)]
    pub exclude_chat_ids: Vec<String>,
}

impl FolderItem {
    /// Rascunho editável a partir desta pasta.
    pub fn to_draft(&self) -> FolderDraft {
        FolderDraft {
            title: self.title.clone(),
            title_entities: self.title_entities.clone(),
            emoticon: self.emoticon.clone(),
            color: self.color,
            contacts: self.contacts,
            non_contacts: self.non_contacts,
            groups: self.groups,
            broadcasts: self.broadcasts,
            bots: self.bots,
            exclude_muted: self.exclude_muted,
            exclude_read: self.exclude_read,
            exclude_archived: self.exclude_archived,
            pinned_chat_ids: self.pinned_chat_ids.clone(),
            include_chat_ids: self.include_chat_ids.clone(),
            exclude_chat_ids: self.exclude_chat_ids.clone(),
        }
    }
}

/// Sticker recente; `id` é o document id em texto.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StickerItem {
    pub id: String,
    /// Emoji associado ao sticker (pode vir vazio).
    pub emoji: String,
    #[serde(default)]
    pub kind: StickerKind,
}

/// Resultado da busca global de mensagens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub chat_id: String,
    pub chat_name: String,
    pub message: MessageItem,
}

/// Tipo de chamada: 1:1 (E2E, `phone.requestCall`) ou de grupo
/// (video chat/livestream do chat, `phone.joinGroupCall`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallKind {
    Direct,
    Group,
}

/// Fase de uma chamada p/ a UI desenhar estado/timer/botões.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallPhase {
    /// Ligamos, esperando o outro atender (1:1).
    Calling,
    /// Chamada entrando, esperando aceitar/recusar (1:1).
    Ringing,
    /// Aceita/entramos: fechando DH (1:1) ou join+ICE (grupo).
    Connecting,
    /// Em chamada (timer correndo).
    Active,
    /// Encerrada/recusada/perdida (a UI fecha a tela).
    Ended,
}

impl CallPhase {
    pub fn label(self) -> &'static str {
        match self {
            CallPhase::Calling => "chamando…",
            CallPhase::Ringing => "chamada recebida",
            CallPhase::Connecting => "conectando…",
            CallPhase::Active => "em chamada",
            CallPhase::Ended => "chamada encerrada",
        }
    }
}

/// Resumo da chamada atual (ou da que acabou de encerrar).
/// Sem segredo de sessão: nada de access_hash/chave DH aqui.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallSummary {
    /// Chat dono da chamada (usuário no 1:1, grupo/canal no grupo).
    pub chat_id: String,
    /// Nome p/ a tela de chamada (usuário ou título do grupo).
    pub title: String,
    pub kind: CallKind,
    pub phase: CallPhase,
    /// `true` se fomos nós que ligamos/entramos.
    pub outgoing: bool,
    /// Nosso microfone mutado.
    pub muted: bool,
    /// Podemos desmutar sozinhos (grupo: `can_self_unmute`).
    #[serde(default = "default_true")]
    pub can_self_unmute: bool,
    /// Participantes conhecidos (grupo; 2 no 1:1 ativo).
    #[serde(default)]
    pub participants_count: i32,
    /// Unix seconds em que a mídia/DH fechou (0 = ainda não).
    #[serde(default)]
    pub started_unix: i64,
    /// Foto em cache local do outro lado/grupo, se houver.
    #[serde(default)]
    pub photo_path: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Participante de group call p/ a lista da tela de chamada.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallParticipantItem {
    /// Dialog id do peer (mesmo formato de [`ChatSummary::id`]).
    pub chat_id: String,
    pub name: String,
    #[serde(default)]
    pub photo_path: Option<String>,
    pub muted: bool,
    #[serde(default)]
    pub can_self_unmute: bool,
    pub is_self: bool,
    /// SSRC de áudio (`source`): a mídia mapeia nível RTP → quem fala.
    #[serde(default)]
    pub source: Option<u32>,
    /// Volume 1..=20000 (10000 = 100%), quando o servidor informa.
    #[serde(default)]
    pub volume: Option<i32>,
    /// Falando agora (nível RTP; preenchido pela UI/mídia, não pelo TL).
    #[serde(default)]
    pub speaking: bool,
    /// Fontes de vídeo (SSRC primário, SSRC RTX) p/ a mídia assinar.
    #[serde(default)]
    pub video_sources: Vec<(u32, Option<u32>)>,
}

/// "HH:MM" local aproximado a partir de unix seconds + offset em segundos.
/// Sem dependência de timezone: a UI passa o offset detectado.
pub fn hh_mm(unix: i64, offset_secs: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let t = (unix + offset_secs).rem_euclid(86_400);
    format!("{:02}:{:02}", t / 3600, (t % 3600) / 60)
}

/// Iniciais para o avatar desenhado (sem foto).
pub fn initials(name: &str) -> String {
    let mut out = String::new();
    for word in name
        .split_whitespace()
        .filter(|w| w.chars().next().is_some_and(|c| c.is_alphanumeric()))
        .take(2)
    {
        if let Some(c) = word.chars().next() {
            out.extend(c.to_uppercase());
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out
}

/// Cor estável do avatar a partir do nome (paleta do Telegram).
pub fn avatar_color_index(name: &str) -> usize {
    let mut hash: u32 = 5381;
    for b in name.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    (hash % 7) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modelos_novos_roundtrip_e_json_antigo() {
        let folder = FolderItem {
            id: 2,
            title: "Trabalho".into(),
            chat_ids: vec!["123".into(), "-100456".into()],
            ..Default::default()
        };
        let json = serde_json::to_string(&folder).expect("serializa");
        assert_eq!(
            serde_json::from_str::<FolderItem>(&json).expect("desserializa"),
            folder
        );

        let hit = SearchHit {
            chat_id: "123".into(),
            chat_name: "Rian".into(),
            message: MessageItem {
                id: 7,
                text: "oi".into(),
                outgoing: false,
                date: 1,
                sender: None,
                media_label: None,
                reply_to: Some(6),
                edited: true,
                reactions: vec![ReactionItem {
                    emoji: "👍".into(),
                    count: 3,
                    chosen: true,
                    ..Default::default()
                }],
                views: Some(42),
                reply_preview: Some("antes".into()),
                pinned: true,
                web_app_buttons: Vec::new(),
                poll: None,
                sticker: Some(StickerInfo {
                    id: "42".into(),
                    emoji: "🎉".into(),
                    kind: StickerKind::AnimatedTgs,
                }),
                ..Default::default()
            },
        };
        let json = serde_json::to_string(&hit).expect("serializa");
        assert_eq!(
            serde_json::from_str::<SearchHit>(&json).expect("desserializa"),
            hit
        );

        // JSON gravado antes dos campos novos continua legível.
        let antigo = r#"{"id":"1","name":"A","username":null,"kind":"User",
            "preview":"","last_date":0,"unread":0,"pinned":false,
            "outgoing_last":false}"#;
        let chat: ChatSummary = serde_json::from_str(antigo).expect("json antigo");
        assert!(!chat.online && chat.draft.is_empty());
        assert_eq!(chat.photo_path, None);
        assert_eq!(chat.read_outbox_max_id, 0);

        let antiga = r#"{"id":1,"text":"x","outgoing":true,"date":1,
            "sender":null,"media_label":null,"reply_to":null}"#;
        let msg: MessageItem = serde_json::from_str(antiga).expect("json antigo");
        assert!(!msg.edited && msg.reactions.is_empty() && !msg.pinned);
        assert_eq!(msg.views, None);
        assert_eq!(msg.reply_preview, None);
        assert_eq!(msg.sticker, None);
        assert!(msg.entities.is_empty() && msg.media.is_none());
        assert!(msg.forwarded_from.is_none() && msg.service.is_none());
        assert!(!chat.muted && !chat.verified && !chat.archived);
        assert_eq!(chat.mention_unread, 0);
        assert_eq!(chat.last_seen_kind, LastSeenKind::Unknown);
    }

    #[test]
    fn entidades_utf16_com_emoji_e_acentos() {
        // "a😀bé" em UTF-16: a=0, 😀=1..3, b=3, é=4.
        let text = "a😀bé fim";
        let bold = MessageEntityItem::new(EntityKind::Bold, 3, 2);
        assert_eq!(entity_text(text, &bold), Some("bé"));
        let emoji = MessageEntityItem::new(EntityKind::CustomEmoji, 1, 2);
        assert_eq!(entity_text(text, &emoji), Some("😀"));
        // Cortar o par substituto é inválido, não panica.
        assert_eq!(entity_byte_range(text, 2, 1), None);
        assert_eq!(entity_byte_range(text, 99, 1), None);
        assert_eq!(entity_byte_range(text, -1, 1), None);
        assert_eq!(entity_byte_range(text, 0, 0), Some(0..0));
    }

    #[test]
    fn modelo_v2_roundtrip() {
        let msg = MessageItem {
            id: 9,
            text: "oi **mundo**".into(),
            entities: vec![MessageEntityItem::new(EntityKind::Bold, 3, 9)],
            sender_id: Some("42".into()),
            media: Some(MediaInfo {
                kind: MediaKind::Voice,
                duration_secs: Some(3.5),
                waveform: Some(vec![1, 31, 7]),
                voice: true,
                ..Default::default()
            }),
            grouped_id: Some(777),
            reply_markup: Some(ReplyMarkupInfo {
                inline: true,
                rows: vec![vec![ButtonInfo {
                    text: "OK".into(),
                    kind: ButtonKind::Callback,
                    callback_data: Some(vec![1, 2]),
                    ..Default::default()
                }]],
                ..Default::default()
            }),
            paid_stars: Some(50),
            checklist: Some(ChecklistInfo {
                title: "tarefas".into(),
                items: vec![ChecklistItem {
                    id: 1,
                    title: "feito".into(),
                    completed: true,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).expect("serializa");
        assert_eq!(
            serde_json::from_str::<MessageItem>(&json).expect("desserializa"),
            msg
        );
        assert_eq!(MediaKind::Voice.label(), "mensagem de voz");
        assert_eq!(SearchFilterKind::Links.label(), "links");
    }

    #[test]
    fn modelos_de_chamada_roundtrip() {
        let call = CallSummary {
            chat_id: "-100123".into(),
            title: "Rust Brasil".into(),
            kind: CallKind::Group,
            phase: CallPhase::Active,
            outgoing: true,
            muted: false,
            can_self_unmute: true,
            participants_count: 3,
            started_unix: 1_700_000_000,
            photo_path: None,
        };
        let json = serde_json::to_string(&call).expect("serializa");
        assert_eq!(
            serde_json::from_str::<CallSummary>(&json).expect("desserializa"),
            call
        );
        let participant = CallParticipantItem {
            chat_id: "42".into(),
            name: "Ana".into(),
            photo_path: None,
            muted: true,
            can_self_unmute: false,
            is_self: false,
            source: Some(777),
            volume: Some(10_000),
            speaking: false,
            video_sources: vec![(778, Some(779))],
        };
        let json = serde_json::to_string(&participant).expect("serializa");
        assert_eq!(
            serde_json::from_str::<CallParticipantItem>(&json).expect("desserializa"),
            participant
        );
        assert_eq!(CallPhase::Calling.label(), "chamando…");
    }

    #[test]
    fn iniciais_e_hora() {
        assert_eq!(initials("Rian Lucas"), "RL");
        assert_eq!(initials(""), "?");
        assert_eq!(hh_mm(0, 0), "");
        assert_eq!(hh_mm(3_661, 0), "01:01");
        assert_eq!(hh_mm(3_661, -3 * 3600), "22:01");
    }
}

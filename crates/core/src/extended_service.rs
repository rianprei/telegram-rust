//! Wave 1A — comandos estendidos do core (ações de chat, paginação,
//! busca com filtro, convite/deep-link, pastas CRUD, contatos,
//! perfil próprio, callback de bot, envio de mídia/formatado,
//! rascunho sincronizado, info completa e histórias).
//!
//! A UI fala por `Command::Extended(ExtendedCommand)` e recebe
//! `Event::Extended(ExtendedEvent)` (além dos eventos clássicos
//! `Sent`/`Folders`/`Resolved`/`SearchResults`, reusados quando o
//! formato já existia). `Service` tem métodos de conveniência com
//! os mesmos nomes p/ a UI não montar o enum na mão.
//!
//! Já existia e NÃO foi duplicado: block/unblock
//! (`SurfaceCommand::SetBlocked`), inline bots
//! (`SurfaceCommand::InlineQuery/InlineSend`), typing básico
//! (`Command::Typing`), pastas leitura (`Command::LoadFolders`),
//! resolver username (`Command::ResolveUsername`).

use std::path::PathBuf;

use grammers_client::peer::{Peer, User};
use grammers_client::tl;
use grammers_session::types::PeerKind;

use super::*;
use crate::model::{
    CallbackAnswer, ChatInfo, ContactItem, FolderDraft, InvitePreview, MessageEntityItem,
    OwnProfile, SearchFilterKind, SharedMediaCount,
};

/// Tipo de mídia p/ envio a partir de bytes/caminho.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMediaKind {
    Photo,
    Video,
    Voice,
    Audio,
    Gif,
    Document,
    RoundVideo,
}

impl SendMediaKind {
    fn default_mime(self) -> &'static str {
        match self {
            SendMediaKind::Photo => "image/jpeg",
            SendMediaKind::Video | SendMediaKind::RoundVideo | SendMediaKind::Gif => "video/mp4",
            SendMediaKind::Voice => "audio/ogg",
            SendMediaKind::Audio => "audio/mpeg",
            SendMediaKind::Document => "application/octet-stream",
        }
    }
}

/// Ação de presença ("digitando…", gravando voz, enviando foto…).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypingActionKind {
    Typing,
    Cancel,
    RecordVoice,
    UploadVoice,
    RecordVideo,
    UploadVideo,
    UploadPhoto,
    UploadDocument,
    RecordRound,
    UploadRound,
    ChooseSticker,
    GeoLocation,
    ChooseContact,
    GamePlay,
}

/// Privacidade de história ao postar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryPrivacyKind {
    Everyone,
    Contacts,
    CloseFriends,
    Nobody,
}

pub enum ExtendedCommand {
    /// Silenciar (`muted=true`, `mute_until` unix ou `None`=para
    /// sempre) ou dessilenciar um chat.
    SetChatMuted {
        chat_id: String,
        muted: bool,
        mute_until: Option<i64>,
    },
    SetChatPinned {
        chat_id: String,
        pinned: bool,
    },
    SetChatArchived {
        chat_id: String,
        archived: bool,
    },
    /// Marcar como não lido (`unread=true`) ou desfazer a marca.
    MarkChatUnread {
        chat_id: String,
        unread: bool,
    },
    /// Marcar tudo como lido (histórico + menções + reações).
    MarkChatRead {
        chat_id: String,
    },
    /// Apagar/limpar histórico do chat. `just_clear` limpa sem
    /// apagar o diálogo; `revoke` apaga p/ todos quando permitido.
    DeleteChat {
        chat_id: String,
        revoke: bool,
        just_clear: bool,
    },
    /// Sair de grupo/canal (usuário: use DeleteChat/block).
    LeaveChat {
        chat_id: String,
    },
    /// Página de histórico anterior a `before_id` (exclusivo).
    LoadOlderHistory {
        chat_id: String,
        before_id: i32,
        limit: usize,
    },
    /// Busca dentro do chat, com filtro/remetente/datas.
    SearchInChat {
        chat_id: String,
        query: String,
        filter: SearchFilterKind,
        from_chat_id: Option<String>,
        min_date: Option<i64>,
        max_date: Option<i64>,
        offset_id: i32,
        limit: usize,
    },
    /// Busca global com filtro (resposta em `Event::SearchResults`).
    SearchGlobalFiltered {
        query: String,
        filter: SearchFilterKind,
        folder_id: Option<i32>,
        broadcasts_only: bool,
        groups_only: bool,
        users_only: bool,
        min_date: Option<i64>,
        max_date: Option<i64>,
        limit: usize,
    },
    /// Prévia de link de convite (sem entrar).
    CheckInviteLink {
        link: String,
    },
    /// Entrar por link/hash de convite.
    JoinInviteLink {
        link: String,
    },
    /// Resolver deep link (`t.me/…`, `tg://…`, `@user`, convite):
    /// username vira `Event::Resolved`, convite vira prévia
    /// (nunca entra sozinho — entrar é `JoinInviteLink`).
    ResolveDeepLink {
        link: String,
    },
    CreateFolder {
        draft: FolderDraft,
    },
    UpdateFolder {
        id: i32,
        draft: FolderDraft,
    },
    DeleteFolder {
        id: i32,
    },
    ReorderFolders {
        order: Vec<i32>,
    },
    /// Reordenar chats fixados (`folder_id` 0=principal, 1=arquivados).
    ReorderPinnedChats {
        folder_id: i32,
        chat_ids: Vec<String>,
    },
    LoadContacts,
    LoadOwnProfile,
    /// Editar perfil próprio; `None` = não mexer. Username vazio
    /// (`Some("")`) remove o @username.
    EditOwnProfile {
        first_name: Option<String>,
        last_name: Option<String>,
        bio: Option<String>,
        username: Option<String>,
    },
    /// Responder botão callback de bot (dados do `ButtonInfo`).
    AnswerCallback {
        chat_id: String,
        message_id: i32,
        data: Vec<u8>,
    },
    /// Enviar mídia de bytes em memória (voz gravada, foto colada…).
    SendMediaBytes {
        chat_id: String,
        kind: SendMediaKind,
        file_name: String,
        mime_type: Option<String>,
        bytes: Vec<u8>,
        caption: String,
        caption_entities: Vec<MessageEntityItem>,
        duration_secs: Option<f64>,
        width: Option<i32>,
        height: Option<i32>,
        waveform: Option<Vec<u8>>,
        spoiler: bool,
        reply_to: Option<i32>,
    },
    /// Enviar mídia de arquivo local (picker/drag&drop da UI).
    SendMediaPath {
        chat_id: String,
        kind: SendMediaKind,
        path: PathBuf,
        caption: String,
        caption_entities: Vec<MessageEntityItem>,
        duration_secs: Option<f64>,
        width: Option<i32>,
        height: Option<i32>,
        waveform: Option<Vec<u8>>,
        spoiler: bool,
        reply_to: Option<i32>,
    },
    /// Enviar texto com entidades de formatação.
    SendTextFormatted {
        chat_id: String,
        text: String,
        entities: Vec<MessageEntityItem>,
        reply_to: Option<i32>,
        no_webpage: bool,
        silent: bool,
    },
    /// Salvar rascunho no servidor (`messages.saveDraft`);
    /// texto vazio limpa o rascunho.
    SaveDraft {
        chat_id: String,
        text: String,
        entities: Vec<MessageEntityItem>,
        reply_to: Option<i32>,
        no_webpage: bool,
    },
    ClearDraft {
        chat_id: String,
    },
    SetTypingAction {
        chat_id: String,
        action: TypingActionKind,
    },
    /// Info completa do chat (bio/membros/contagens compartilhadas).
    LoadChatInfo {
        chat_id: String,
        with_shared_counts: bool,
    },
    /// Postar história (foto ou vídeo) no próprio perfil ou num
    /// chat/canal onde temos permissão (`chat_id=None` = nós).
    PostStory {
        chat_id: Option<String>,
        file_name: String,
        mime_type: Option<String>,
        bytes: Vec<u8>,
        caption: String,
        caption_entities: Vec<MessageEntityItem>,
        privacy: StoryPrivacyKind,
        period_secs: Option<i32>,
        pinned: bool,
    },
    /// Reagir a história (`emoji=None` remove; `custom:<id>` vale).
    ReactStory {
        peer_chat_id: String,
        story_id: i32,
        emoji: Option<String>,
    },
}

#[derive(Debug)]
pub enum ExtendedEvent {
    ChatMuted {
        chat_id: String,
        muted: bool,
        mute_until: Option<i64>,
    },
    ChatPinned {
        chat_id: String,
        pinned: bool,
    },
    ChatArchived {
        chat_id: String,
        archived: bool,
    },
    ChatMarkedUnread {
        chat_id: String,
        unread: bool,
    },
    ChatMarkedRead {
        chat_id: String,
    },
    ChatDeleted {
        chat_id: String,
    },
    ChatLeft {
        chat_id: String,
    },
    /// Página antiga em ordem cronológica (mais velha primeiro).
    OlderHistory {
        chat_id: String,
        before_id: i32,
        messages: Vec<MessageItem>,
        /// `true` se a página veio cheia (pode haver mais antigas).
        has_more: bool,
    },
    SearchInChatResults {
        chat_id: String,
        query: String,
        filter: SearchFilterKind,
        /// Mais recentes primeiro (ordem do servidor).
        messages: Vec<MessageItem>,
        /// Total de resultados, quando o servidor informa.
        total: Option<i32>,
    },
    InvitePreview(InvitePreview),
    JoinedChat {
        /// Resumo do chat entrado, quando resolvível.
        chat: Option<ChatSummary>,
        title: String,
    },
    Contacts(Vec<ContactItem>),
    OwnProfile(OwnProfile),
    CallbackAnswered {
        chat_id: String,
        message_id: i32,
        answer: CallbackAnswer,
    },
    ChatInfo(ChatInfo),
    DraftSaved {
        chat_id: String,
    },
    StoryPosted {
        chat_id: Option<String>,
    },
    StoryReacted {
        peer_chat_id: String,
        story_id: i32,
    },
}

fn emit(evt_tx: &Sender<Event>, event: ExtendedEvent) {
    let _ = evt_tx.send(Event::Extended(event));
}

fn input_peer(peer: PeerRef) -> tl::enums::InputPeer {
    tl::enums::InputPeer::from(peer)
}

fn dialog_peer(peer: PeerRef) -> tl::enums::InputDialogPeer {
    tl::types::InputDialogPeer {
        peer: input_peer(peer),
    }
    .into()
}

/// Entidades do modelo → TL, resolvendo menção por id quando o
/// peer é conhecido. Erro honesto se alguma não for enviável
/// (nunca descarta formatação em silêncio).
fn entities_to_tl(
    state: &State,
    entities: &[MessageEntityItem],
) -> Result<Vec<tl::enums::MessageEntity>, String> {
    let mut out = Vec::with_capacity(entities.len());
    for entity in entities {
        let mention_user = entity
            .user_id
            .as_ref()
            .and_then(|user_id| state.peers.get(user_id).map(tl::enums::InputUser::from));
        match crate::tl_map::entity_to_tl(entity, mention_user) {
            Some(tl_entity) => out.push(tl_entity),
            None => {
                return Err(format!(
                    "entidade {:?} não enviável (menção sem peer conhecido ou faixa inválida)",
                    entity.kind
                ))
            }
        }
    }
    Ok(out)
}

fn filter_to_tl(filter: SearchFilterKind) -> tl::enums::MessagesFilter {
    use tl::enums::MessagesFilter as F;
    match filter {
        SearchFilterKind::All => F::InputMessagesFilterEmpty,
        SearchFilterKind::Photos => F::InputMessagesFilterPhotos,
        SearchFilterKind::Videos => F::InputMessagesFilterVideo,
        SearchFilterKind::PhotoVideo => F::InputMessagesFilterPhotoVideo,
        SearchFilterKind::Documents => F::InputMessagesFilterDocument,
        SearchFilterKind::Links => F::InputMessagesFilterUrl,
        SearchFilterKind::Gifs => F::InputMessagesFilterGif,
        SearchFilterKind::Voice => F::InputMessagesFilterVoice,
        SearchFilterKind::Music => F::InputMessagesFilterMusic,
        SearchFilterKind::RoundVideo => F::InputMessagesFilterRoundVideo,
        SearchFilterKind::Mentions => F::InputMessagesFilterMyMentions,
        SearchFilterKind::Geo => F::InputMessagesFilterGeo,
        SearchFilterKind::Contacts => F::InputMessagesFilterContacts,
        SearchFilterKind::Pinned => F::InputMessagesFilterPinned,
        SearchFilterKind::Polls => F::InputMessagesFilterPoll,
        SearchFilterKind::ChatPhotos => F::InputMessagesFilterChatPhotos,
        SearchFilterKind::PhoneCalls => {
            F::InputMessagesFilterPhoneCalls(tl::types::InputMessagesFilterPhoneCalls {
                missed: false,
            })
        }
    }
}

fn filter_from_tl(filter: &tl::enums::MessagesFilter) -> SearchFilterKind {
    use tl::enums::MessagesFilter as F;
    match filter {
        F::InputMessagesFilterPhotos => SearchFilterKind::Photos,
        F::InputMessagesFilterVideo => SearchFilterKind::Videos,
        F::InputMessagesFilterPhotoVideo => SearchFilterKind::PhotoVideo,
        F::InputMessagesFilterDocument => SearchFilterKind::Documents,
        F::InputMessagesFilterUrl => SearchFilterKind::Links,
        F::InputMessagesFilterGif => SearchFilterKind::Gifs,
        F::InputMessagesFilterVoice => SearchFilterKind::Voice,
        F::InputMessagesFilterMusic => SearchFilterKind::Music,
        F::InputMessagesFilterRoundVideo => SearchFilterKind::RoundVideo,
        F::InputMessagesFilterMyMentions => SearchFilterKind::Mentions,
        F::InputMessagesFilterGeo => SearchFilterKind::Geo,
        F::InputMessagesFilterContacts => SearchFilterKind::Contacts,
        F::InputMessagesFilterPinned => SearchFilterKind::Pinned,
        F::InputMessagesFilterPoll => SearchFilterKind::Polls,
        F::InputMessagesFilterChatPhotos => SearchFilterKind::ChatPhotos,
        F::InputMessagesFilterPhoneCalls(_) => SearchFilterKind::PhoneCalls,
        _ => SearchFilterKind::All,
    }
}

/// Deep link interpretado (puro, testável).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    Username(String),
    InviteHash(String),
}

/// Interpreta `t.me/…`, `telegram.me/…`, `tg://…`, `@user`,
/// username puro e hash de convite puro. `None` = não é deep link
/// conhecido (a UI mostra erro, nunca chuta).
pub fn parse_deep_link(link: &str) -> Option<DeepLink> {
    let link = link.trim();
    if link.is_empty() {
        return None;
    }
    // tg://resolve?domain=x / tg://join?invite=hash
    if let Some(rest) = link.strip_prefix("tg://") {
        let (host, query) = rest.split_once('?').unwrap_or((rest, ""));
        let param = |name: &str| {
            query.split('&').find_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                (key == name).then(|| value.to_string())
            })
        };
        return match host {
            "resolve" => param("domain")
                .filter(|u| valid_username(u))
                .map(DeepLink::Username),
            "join" => param("invite")
                .filter(|h| valid_invite_hash(h))
                .map(DeepLink::InviteHash),
            _ => None,
        };
    }
    let path = link
        .strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"))
        .unwrap_or(link);
    for host in ["t.me/", "telegram.me/", "www.t.me/"] {
        if let Some(rest) = path.strip_prefix(host) {
            let rest = rest.split(['?', '#']).next().unwrap_or(rest);
            let mut parts = rest.split('/').filter(|p| !p.is_empty());
            let first = parts.next()?;
            if let Some(hash) = first.strip_prefix('+') {
                return valid_invite_hash(hash).then(|| DeepLink::InviteHash(hash.to_string()));
            }
            if first == "joinchat" {
                let hash = parts.next()?;
                return valid_invite_hash(hash).then(|| DeepLink::InviteHash(hash.to_string()));
            }
            // t.me/username ou t.me/username/123 (link de mensagem:
            // resolve o chat; o id da mensagem fica p/ a UI pular).
            return valid_username(first).then(|| DeepLink::Username(first.to_string()));
        }
    }
    if let Some(username) = link.strip_prefix('@') {
        return valid_username(username).then(|| DeepLink::Username(username.to_string()));
    }
    if valid_username(link) {
        return Some(DeepLink::Username(link.to_string()));
    }
    None
}

fn valid_username(username: &str) -> bool {
    (4..=64).contains(&username.len())
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && username
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
}

fn valid_invite_hash(hash: &str) -> bool {
    (8..=64).contains(&hash.len())
        && hash
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Hash de convite de um link ou do hash puro.
fn invite_hash_of(link: &str) -> Option<String> {
    match parse_deep_link(link) {
        Some(DeepLink::InviteHash(hash)) => Some(hash),
        _ if valid_invite_hash(link.trim()) => Some(link.trim().to_string()),
        _ => None,
    }
}

async fn register_peer(state: &mut State, peer: Peer) -> Option<ChatSummary> {
    let summary = peer_summary(&peer, DialogMeta::default());
    if let Ok(Some(peer_ref)) = peer.to_ref().await {
        state.peers.insert(summary.id.clone(), peer_ref);
    }
    state.peer_objs.insert(summary.id.clone(), peer);
    state.online.insert(summary.id.clone(), summary.online);
    Some(summary)
}

fn register_raw_users(state: &mut State, client: &Client, users: &[tl::enums::User]) {
    for user in users {
        if let tl::enums::User::User(u) = user {
            if let Some(access_hash) = u.access_hash {
                let input = tl::enums::InputPeer::User(tl::types::InputPeerUser {
                    user_id: u.id,
                    access_hash,
                });
                if let Some(peer_ref) = input_peer_ref(&input) {
                    state
                        .peers
                        .entry(crate::tl_map::user_dialog_id(u.id))
                        .or_insert(peer_ref);
                }
            }
        }
        let peer = Peer::User(User::from_raw(client, user.clone()));
        state.peer_objs.entry(peer.id().to_string()).or_insert(peer);
    }
}

fn register_raw_chats(state: &mut State, client: &Client, chats: &[tl::enums::Chat]) {
    for chat in chats {
        let peer = Peer::from_raw(client, chat.clone());
        let id = peer.id().to_string();
        state.peer_objs.entry(id).or_insert(peer);
    }
}

/// Nome de exibição por dialog id a partir de users/chats crus.
fn raw_names(
    users: &[tl::enums::User],
    chats: &[tl::enums::Chat],
) -> std::collections::HashMap<String, String> {
    let mut names = std::collections::HashMap::new();
    for user in users {
        if let tl::enums::User::User(u) = user {
            let name = [u.first_name.as_deref(), u.last_name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            if !name.trim().is_empty() {
                names.insert(crate::tl_map::user_dialog_id(u.id), name);
            }
        }
    }
    for chat in chats {
        let (id, title) = match chat {
            tl::enums::Chat::Chat(c) => (PeerId::chat_unchecked(c.id).to_string(), c.title.clone()),
            tl::enums::Chat::Channel(c) => {
                (PeerId::channel_unchecked(c.id).to_string(), c.title.clone())
            }
            tl::enums::Chat::Forbidden(c) => {
                (PeerId::chat_unchecked(c.id).to_string(), c.title.clone())
            }
            tl::enums::Chat::ChannelForbidden(c) => {
                (PeerId::channel_unchecked(c.id).to_string(), c.title.clone())
            }
            _ => continue,
        };
        names.insert(id, title);
    }
    names
}

/// Mensagem crua (busca) → MessageItem completo v2.
fn raw_message_item(
    state: &mut State,
    chat_id: &str,
    raw: &tl::enums::Message,
    names: &std::collections::HashMap<String, String>,
) -> Option<MessageItem> {
    let (id, text, outgoing, date, sender_id, media_label, reply_to, edited, views, pinned) =
        match raw {
            tl::enums::Message::Message(m) => (
                m.id,
                m.message.clone(),
                m.out,
                i64::from(m.date),
                m.from_id.as_ref().map(crate::tl_map::peer_dialog_id),
                m.media
                    .as_ref()
                    .map(|media| crate::tl_map::media_of(media).kind.label().to_string()),
                m.reply_to.as_ref().and_then(|r| match r {
                    tl::enums::MessageReplyHeader::Header(h) => h.reply_to_msg_id,
                    _ => None,
                }),
                m.edit_date.is_some() && !m.edit_hide,
                m.views,
                m.pinned,
            ),
            tl::enums::Message::Service(m) => (
                m.id,
                String::new(),
                m.out,
                i64::from(m.date),
                m.from_id.as_ref().map(crate::tl_map::peer_dialog_id),
                None,
                None,
                false,
                None,
                false,
            ),
            tl::enums::Message::Empty(_) => return None,
        };
    let sender = sender_id
        .as_ref()
        .and_then(|id| names.get(id).cloned())
        .or_else(|| match raw {
            tl::enums::Message::Message(m) => m.post_author.clone(),
            _ => None,
        });
    let mut item = MessageItem {
        id,
        text,
        outgoing,
        date,
        sender,
        media_label,
        reply_to,
        edited,
        views,
        pinned,
        web_app_buttons: web_app_buttons_of(raw),
        poll: match raw {
            tl::enums::Message::Message(m) => m
                .media
                .as_ref()
                .and_then(crate::surface_polls::poll_info_from_media),
            _ => None,
        },
        ..Default::default()
    };
    crate::tl_map::enrich_message_v2(&mut item, raw);
    if item.sender_id.is_none() {
        item.sender_id = sender_id;
    }
    if item.sticker.is_none() {
        if let tl::enums::Message::Message(m) = raw {
            if let Some(tl::enums::MessageMedia::Document(doc_media)) = &m.media {
                if let Some(tl::enums::Document::Document(doc)) = &doc_media.document {
                    let alt = doc.attributes.iter().find_map(|attr| match attr {
                        tl::enums::DocumentAttribute::Sticker(a) => Some(a.alt.clone()),
                        _ => None,
                    });
                    if let Some(emoji) = alt {
                        item.sticker = Some(StickerInfo {
                            id: doc.id.to_string(),
                            emoji,
                            kind: StickerKind::from_mime(&doc.mime_type),
                        });
                        state.stickers.insert(doc.id.to_string(), doc.clone());
                    }
                }
            }
        }
    }
    // Mídia crua/thumb embutida p/ thumb de quem citar esta
    // (mesmo registro do item_for do histórico).
    if let tl::enums::Message::Message(m) = raw {
        if let Some(media) = &m.media {
            state
                .media_raw
                .insert((chat_id.to_string(), item.id), media.clone());
        }
        if let Some(tl::enums::MessageReplyHeader::Header(h)) = &m.reply_to {
            if let (Some(reply_to), Some(reply_media)) = (h.reply_to_msg_id, &h.reply_media) {
                state
                    .reply_media_raw
                    .insert((chat_id.to_string(), reply_to), reply_media.clone());
            }
        }
    }
    if let Some(thumb) = item.media.as_ref().and_then(|m| m.thumbnail.clone()) {
        state
            .embedded_thumbs
            .insert((chat_id.to_string(), item.id), thumb);
    }
    super::fill_reply_thumb(state, chat_id, &mut item);
    register_preview(state, chat_id, &item);
    Some(item)
}

fn messages_page(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    result: tl::enums::messages::Messages,
) -> (Vec<MessageItem>, Option<i32>) {
    let (messages, users, chats, total) = match result {
        tl::enums::messages::Messages::Messages(m) => {
            let total = m.messages.len() as i32;
            (m.messages, m.users, m.chats, Some(total))
        }
        tl::enums::messages::Messages::Slice(m) => (m.messages, m.users, m.chats, Some(m.count)),
        tl::enums::messages::Messages::ChannelMessages(m) => {
            (m.messages, m.users, m.chats, Some(m.count))
        }
        tl::enums::messages::Messages::NotModified(_) => (Vec::new(), Vec::new(), Vec::new(), None),
    };
    register_raw_users(state, client, &users);
    register_raw_chats(state, client, &chats);
    let names = raw_names(&users, &chats);
    let items = messages
        .iter()
        .filter_map(|raw| raw_message_item(state, chat_id, raw, &names))
        .collect();
    (items, total)
}

fn folder_draft_to_tl(
    state: &State,
    id: i32,
    draft: &FolderDraft,
) -> Result<tl::enums::DialogFilter, String> {
    let peers = |chat_ids: &[String]| -> Result<Vec<tl::enums::InputPeer>, String> {
        chat_ids
            .iter()
            .map(|chat_id| {
                state
                    .peers
                    .get(chat_id)
                    .copied()
                    .map(input_peer)
                    .ok_or_else(|| format!("chat desconhecido na pasta: {chat_id}"))
            })
            .collect()
    };
    if draft.title.trim().is_empty() {
        return Err("pasta sem título".into());
    }
    Ok(tl::types::DialogFilter {
        contacts: draft.contacts,
        non_contacts: draft.non_contacts,
        groups: draft.groups,
        broadcasts: draft.broadcasts,
        bots: draft.bots,
        exclude_muted: draft.exclude_muted,
        exclude_read: draft.exclude_read,
        exclude_archived: draft.exclude_archived,
        title_noanimate: false,
        id,
        title: tl::types::TextWithEntities {
            text: draft.title.clone(),
            entities: entities_to_tl(state, &draft.title_entities)?,
        }
        .into(),
        emoticon: draft.emoticon.clone(),
        color: draft.color,
        pinned_peers: peers(&draft.pinned_chat_ids)?,
        include_peers: peers(&draft.include_chat_ids)?,
        exclude_peers: peers(&draft.exclude_chat_ids)?,
    }
    .into())
}

async fn emit_folders(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    match load_folders(state, client).await {
        Ok(folders) => {
            let _ = evt_tx.send(Event::Folders(folders));
        }
        Err(e) => send_err(evt_tx, e),
    }
}

fn invite_preview_of(invite: &tl::enums::ChatInvite) -> InvitePreview {
    match invite {
        tl::enums::ChatInvite::Invite(i) => InvitePreview {
            title: i.title.clone(),
            about: i.about.clone(),
            member_count: Some(i.participants_count),
            is_channel: i.broadcast,
            is_group: !i.broadcast,
            verified: i.verified,
            scam: i.scam,
            fake: i.fake,
            request_needed: i.request_needed,
            already_member_chat_id: None,
        },
        tl::enums::ChatInvite::Already(a) => {
            let (title, chat_id) = match &a.chat {
                tl::enums::Chat::Chat(c) => {
                    (c.title.clone(), PeerId::chat_unchecked(c.id).to_string())
                }
                tl::enums::Chat::Channel(c) => {
                    (c.title.clone(), PeerId::channel_unchecked(c.id).to_string())
                }
                _ => (String::new(), String::new()),
            };
            InvitePreview {
                title,
                already_member_chat_id: (!chat_id.is_empty()).then_some(chat_id),
                ..Default::default()
            }
        }
        tl::enums::ChatInvite::Peek(p) => {
            let title = match &p.chat {
                tl::enums::Chat::Chat(c) => c.title.clone(),
                tl::enums::Chat::Channel(c) => c.title.clone(),
                _ => String::new(),
            };
            InvitePreview {
                title,
                ..Default::default()
            }
        }
    }
}

async fn own_profile(state: &mut State, client: &Client) -> Result<OwnProfile, String> {
    let me = client
        .get_me()
        .await
        .map_err(|e| format!("perfil próprio: {e}"))?;
    let chat_id = me.id().to_string();
    let (first_name, last_name, username, phone, premium) = match &me.raw {
        tl::enums::User::User(u) => (
            u.first_name.clone().unwrap_or_default(),
            u.last_name.clone(),
            u.username.clone(),
            u.phone.clone(),
            u.premium,
        ),
        tl::enums::User::Empty(_) => (me.full_name(), None, None, None, false),
    };
    let bio = match client
        .invoke(&tl::functions::users::GetFullUser {
            id: tl::enums::InputUser::UserSelf,
        })
        .await
    {
        Ok(tl::enums::users::UserFull::Full(full)) => {
            let tl::enums::UserFull::Full(full_user) = full.full_user;
            full_user.about
        }
        _ => None,
    };
    let photo_path = avatar_cached_path(&chat_id);
    register_peer(state, Peer::User(me)).await;
    Ok(OwnProfile {
        chat_id,
        first_name,
        last_name,
        username,
        bio,
        phone,
        premium,
        photo_path,
    })
}

#[allow(clippy::too_many_arguments)]
async fn send_media_bytes(
    state: &mut State,
    client: &Client,
    evt_tx: &Sender<Event>,
    chat_id: String,
    kind: SendMediaKind,
    file_name: String,
    mime_type: Option<String>,
    bytes: Vec<u8>,
    caption: String,
    caption_entities: Vec<MessageEntityItem>,
    duration_secs: Option<f64>,
    width: Option<i32>,
    height: Option<i32>,
    waveform: Option<Vec<u8>>,
    spoiler: bool,
    reply_to: Option<i32>,
) {
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        return;
    };
    if bytes.is_empty() {
        send_err(evt_tx, "arquivo vazio: nada para enviar".into());
        return;
    }
    let entities = match entities_to_tl(state, &caption_entities) {
        Ok(entities) => entities,
        Err(e) => {
            send_err(evt_tx, e);
            return;
        }
    };
    let size = bytes.len();
    let mut cursor = std::io::Cursor::new(bytes);
    let uploaded = match client
        .upload_stream(&mut cursor, size, file_name.clone())
        .await
    {
        Ok(uploaded) => uploaded,
        Err(e) => {
            send_err(evt_tx, format!("upload: {e}"));
            return;
        }
    };
    let mime = mime_type
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| kind.default_mime().to_string());
    let media: tl::enums::InputMedia = if kind == SendMediaKind::Photo {
        tl::types::InputMediaUploadedPhoto {
            spoiler,
            live_photo: false,
            file: uploaded.raw,
            stickers: None,
            ttl_seconds: None,
            video: None,
        }
        .into()
    } else {
        let mut attributes: Vec<tl::enums::DocumentAttribute> = Vec::new();
        match kind {
            SendMediaKind::Video | SendMediaKind::RoundVideo | SendMediaKind::Gif => {
                attributes.push(
                    tl::types::DocumentAttributeVideo {
                        round_message: kind == SendMediaKind::RoundVideo,
                        supports_streaming: true,
                        nosound: kind == SendMediaKind::Gif,
                        duration: duration_secs.unwrap_or(0.0),
                        w: width.unwrap_or(0),
                        h: height.unwrap_or(0),
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: None,
                    }
                    .into(),
                );
                if kind == SendMediaKind::Gif {
                    attributes.push(tl::enums::DocumentAttribute::Animated);
                }
            }
            SendMediaKind::Voice | SendMediaKind::Audio => {
                attributes.push(
                    tl::types::DocumentAttributeAudio {
                        voice: kind == SendMediaKind::Voice,
                        duration: duration_secs.unwrap_or(0.0).round() as i32,
                        title: None,
                        performer: None,
                        waveform,
                    }
                    .into(),
                );
            }
            SendMediaKind::Document => {
                if let (Some(w), Some(h)) = (width, height) {
                    attributes.push(tl::types::DocumentAttributeImageSize { w, h }.into());
                }
            }
            SendMediaKind::Photo => unreachable!(),
        }
        attributes.push(tl::types::DocumentAttributeFilename { file_name }.into());
        tl::types::InputMediaUploadedDocument {
            nosound_video: kind == SendMediaKind::Gif,
            force_file: kind == SendMediaKind::Document,
            spoiler,
            file: uploaded.raw,
            thumb: None,
            mime_type: mime,
            attributes,
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        }
        .into()
    };
    let input = InputMessage::new()
        .text(caption)
        .fmt_entities(entities)
        .media(media)
        .reply_to(reply_to);
    match client.send_message(peer, input).await {
        Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
        Err(e) => send_err(evt_tx, format!("enviar mídia: {e}")),
    }
}

#[allow(private_interfaces)]
pub(crate) async fn handle_extended(
    state: &mut State,
    client: &Client,
    cmd: ExtendedCommand,
    evt_tx: &Sender<Event>,
) {
    match cmd {
        ExtendedCommand::SetChatMuted {
            chat_id,
            muted,
            mute_until,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            // Para sempre = mute_until muito alto, como os oficiais.
            let until = if muted {
                Some(mute_until.unwrap_or(2_147_483_647))
            } else {
                Some(0)
            };
            let req = tl::functions::account::UpdateNotifySettings {
                peer: tl::types::InputNotifyPeer {
                    peer: input_peer(peer),
                }
                .into(),
                settings: tl::types::InputPeerNotifySettings {
                    show_previews: None,
                    silent: None,
                    mute_until: until.map(|u| u.clamp(0, i64::from(i32::MAX)) as i32),
                    sound: None,
                    stories_muted: None,
                    stories_hide_sender: None,
                    stories_sound: None,
                }
                .into(),
            };
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    ExtendedEvent::ChatMuted {
                        chat_id,
                        muted,
                        mute_until: if muted { until } else { None },
                    },
                ),
                Err(e) => send_err(evt_tx, format!("silenciar: {e}")),
            }
        }
        ExtendedCommand::SetChatPinned { chat_id, pinned } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::messages::ToggleDialogPin {
                pinned,
                peer: dialog_peer(peer),
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::ChatPinned { chat_id, pinned }),
                Err(e) => send_err(evt_tx, format!("fixar chat: {e}")),
            }
        }
        ExtendedCommand::SetChatArchived { chat_id, archived } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::folders::EditPeerFolders {
                folder_peers: vec![tl::types::InputFolderPeer {
                    peer: input_peer(peer),
                    folder_id: if archived { 1 } else { 0 },
                }
                .into()],
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::ChatArchived { chat_id, archived }),
                Err(e) => send_err(evt_tx, format!("arquivar: {e}")),
            }
        }
        ExtendedCommand::MarkChatUnread { chat_id, unread } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::messages::MarkDialogUnread {
                unread,
                parent_peer: None,
                peer: dialog_peer(peer),
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::ChatMarkedUnread { chat_id, unread }),
                Err(e) => send_err(evt_tx, format!("marcar não lido: {e}")),
            }
        }
        ExtendedCommand::MarkChatRead { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let history = if peer.id.kind() == PeerKind::Channel {
                client
                    .invoke(&tl::functions::channels::ReadHistory {
                        channel: tl::enums::InputChannel::from(&peer),
                        max_id: 0,
                    })
                    .await
                    .map(|_| ())
            } else {
                client
                    .invoke(&tl::functions::messages::ReadHistory {
                        peer: input_peer(peer),
                        max_id: 0,
                    })
                    .await
                    .map(|_| ())
            };
            // Menções/reações: best-effort, não derruba o marcar-lido.
            let _ = client
                .invoke(&tl::functions::messages::ReadMentions {
                    peer: input_peer(peer),
                    top_msg_id: None,
                })
                .await;
            let _ = client
                .invoke(&tl::functions::messages::ReadReactions {
                    peer: input_peer(peer),
                    top_msg_id: None,
                    saved_peer_id: None,
                })
                .await;
            match history {
                Ok(()) => emit(evt_tx, ExtendedEvent::ChatMarkedRead { chat_id }),
                Err(e) => send_err(evt_tx, format!("marcar lido: {e}")),
            }
        }
        ExtendedCommand::DeleteChat {
            chat_id,
            revoke,
            just_clear,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let result = if peer.id.kind() == PeerKind::Channel {
                client
                    .invoke(&tl::functions::channels::DeleteHistory {
                        for_everyone: revoke,
                        channel: tl::enums::InputChannel::from(&peer),
                        max_id: 0,
                    })
                    .await
                    .map(|_| ())
            } else {
                client
                    .invoke(&tl::functions::messages::DeleteHistory {
                        just_clear,
                        revoke,
                        peer: input_peer(peer),
                        max_id: 0,
                        min_date: None,
                        max_date: None,
                    })
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) => emit(evt_tx, ExtendedEvent::ChatDeleted { chat_id }),
                Err(e) => send_err(evt_tx, format!("apagar chat: {e}")),
            }
        }
        ExtendedCommand::LeaveChat { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let result = match peer.id.kind() {
                PeerKind::Channel => client
                    .invoke(&tl::functions::channels::LeaveChannel {
                        channel: tl::enums::InputChannel::from(&peer),
                    })
                    .await
                    .map(|_| ()),
                PeerKind::Chat => {
                    let Some(bare_id) = peer.id.bare_id() else {
                        send_err(evt_tx, "grupo sem id utilizável".into());
                        return;
                    };
                    client
                        .invoke(&tl::functions::messages::DeleteChatUser {
                            revoke_history: false,
                            chat_id: bare_id,
                            user_id: tl::enums::InputUser::UserSelf,
                        })
                        .await
                        .map(|_| ())
                }
                PeerKind::User => {
                    send_err(
                        evt_tx,
                        "conversa com usuário não tem 'sair': apague o chat ou bloqueie".into(),
                    );
                    return;
                }
            };
            match result {
                Ok(()) => emit(evt_tx, ExtendedEvent::ChatLeft { chat_id }),
                Err(e) => send_err(evt_tx, format!("sair do chat: {e}")),
            }
        }
        ExtendedCommand::LoadOlderHistory {
            chat_id,
            before_id,
            limit,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let limit = limit.clamp(1, 200);
            let mut iter = client.iter_messages(peer).offset_id(before_id).limit(limit);
            let mut messages = Vec::new();
            loop {
                match iter.next().await {
                    Ok(Some(msg)) => {
                        if let Some(media) = msg.media() {
                            state.media.insert((chat_id.clone(), msg.id()), media);
                        }
                        messages.push(item_for(state, &chat_id, &msg));
                    }
                    Ok(None) => break,
                    Err(e) => {
                        send_err(evt_tx, format!("histórico antigo: {e}"));
                        return;
                    }
                }
            }
            let has_more = messages.len() >= limit;
            messages.reverse();
            emit(
                evt_tx,
                ExtendedEvent::OlderHistory {
                    chat_id,
                    before_id,
                    messages,
                    has_more,
                },
            );
        }
        ExtendedCommand::SearchInChat {
            chat_id,
            query,
            filter,
            from_chat_id,
            min_date,
            max_date,
            offset_id,
            limit,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let from_id = match &from_chat_id {
                Some(from) => match state.peers.get(from).copied() {
                    Some(from_peer) => Some(input_peer(from_peer)),
                    None => {
                        send_err(evt_tx, "remetente da busca desconhecido".into());
                        return;
                    }
                },
                None => None,
            };
            let req = tl::functions::messages::Search {
                peer: input_peer(peer),
                q: query.clone(),
                from_id,
                saved_peer_id: None,
                saved_reaction: None,
                top_msg_id: None,
                filter: filter_to_tl(filter),
                min_date: min_date.unwrap_or(0).clamp(0, i64::from(i32::MAX)) as i32,
                max_date: max_date.unwrap_or(0).clamp(0, i64::from(i32::MAX)) as i32,
                offset_id,
                add_offset: 0,
                limit: limit.clamp(1, 200) as i32,
                max_id: 0,
                min_id: 0,
                hash: 0,
            };
            match client.invoke(&req).await {
                Ok(result) => {
                    let (messages, total) = messages_page(state, client, &chat_id, result);
                    emit(
                        evt_tx,
                        ExtendedEvent::SearchInChatResults {
                            chat_id,
                            query,
                            filter,
                            messages,
                            total,
                        },
                    );
                }
                Err(e) => send_err(evt_tx, format!("buscar no chat: {e}")),
            }
        }
        ExtendedCommand::SearchGlobalFiltered {
            query,
            filter,
            folder_id,
            broadcasts_only,
            groups_only,
            users_only,
            min_date,
            max_date,
            limit,
        } => {
            let req = tl::functions::messages::SearchGlobal {
                broadcasts_only,
                groups_only,
                users_only,
                folder_id,
                community: None,
                q: query,
                filter: filter_to_tl(filter),
                min_date: min_date.unwrap_or(0).clamp(0, i64::from(i32::MAX)) as i32,
                max_date: max_date.unwrap_or(0).clamp(0, i64::from(i32::MAX)) as i32,
                offset_rate: 0,
                offset_peer: tl::enums::InputPeer::Empty,
                offset_id: 0,
                limit: limit.clamp(1, 200) as i32,
            };
            match client.invoke(&req).await {
                Ok(result) => {
                    // Agrupa por chat de origem p/ montar SearchHit.
                    let (messages, users, chats) = match result {
                        tl::enums::messages::Messages::Messages(m) => {
                            (m.messages, m.users, m.chats)
                        }
                        tl::enums::messages::Messages::Slice(m) => (m.messages, m.users, m.chats),
                        tl::enums::messages::Messages::ChannelMessages(m) => {
                            (m.messages, m.users, m.chats)
                        }
                        tl::enums::messages::Messages::NotModified(_) => {
                            (Vec::new(), Vec::new(), Vec::new())
                        }
                    };
                    register_raw_users(state, client, &users);
                    register_raw_chats(state, client, &chats);
                    let names = raw_names(&users, &chats);
                    let mut hits = Vec::new();
                    for raw in &messages {
                        let chat_id = match raw {
                            tl::enums::Message::Message(m) => {
                                crate::tl_map::peer_dialog_id(&m.peer_id)
                            }
                            tl::enums::Message::Service(m) => {
                                crate::tl_map::peer_dialog_id(&m.peer_id)
                            }
                            tl::enums::Message::Empty(_) => continue,
                        };
                        let chat_name = names
                            .get(&chat_id)
                            .cloned()
                            .unwrap_or_else(|| chat_id.clone());
                        if let Some(message) = raw_message_item(state, &chat_id, raw, &names) {
                            hits.push(SearchHit {
                                chat_id,
                                chat_name,
                                message,
                            });
                        }
                    }
                    let _ = evt_tx.send(Event::SearchResults(hits));
                }
                Err(e) => send_err(evt_tx, format!("busca global: {e}")),
            }
        }
        ExtendedCommand::CheckInviteLink { link } => {
            let Some(hash) = invite_hash_of(&link) else {
                send_err(evt_tx, "link de convite não reconhecido".into());
                return;
            };
            match client
                .invoke(&tl::functions::messages::CheckChatInvite { hash })
                .await
            {
                Ok(invite) => emit(
                    evt_tx,
                    ExtendedEvent::InvitePreview(invite_preview_of(&invite)),
                ),
                Err(e) => send_err(evt_tx, format!("convite: {e}")),
            }
        }
        ExtendedCommand::JoinInviteLink { link } => {
            let Some(hash) = invite_hash_of(&link) else {
                send_err(evt_tx, "link de convite não reconhecido".into());
                return;
            };
            match client
                .invoke(&tl::functions::messages::ImportChatInvite { hash })
                .await
            {
                Ok(tl::enums::messages::ChatInviteJoinResult::Ok(result)) => {
                    let (chat, title) = match &result.updates {
                        tl::enums::Updates::Updates(updates) => {
                            register_raw_users(state, client, &updates.users);
                            register_raw_chats(state, client, &updates.chats);
                            let mut found = None;
                            for chat in &updates.chats {
                                let peer = Peer::from_raw(client, chat.clone());
                                found = register_peer(state, peer).await;
                            }
                            let title = found.as_ref().map(|c| c.name.clone()).unwrap_or_default();
                            (found, title)
                        }
                        _ => (None, String::new()),
                    };
                    emit(evt_tx, ExtendedEvent::JoinedChat { chat, title });
                }
                Ok(tl::enums::messages::ChatInviteJoinResult::WebView(_)) => {
                    send_err(
                        evt_tx,
                        "convite exige verificação web do bot (não suportado ainda)".into(),
                    );
                }
                Err(e) => send_err(evt_tx, format!("entrar pelo convite: {e}")),
            }
        }
        ExtendedCommand::ResolveDeepLink { link } => match parse_deep_link(&link) {
            Some(DeepLink::Username(username)) => match client.resolve_username(&username).await {
                Ok(Some(peer)) => {
                    if let Some(summary) = register_peer(state, peer).await {
                        if state.peers.contains_key(&summary.id) {
                            let _ = evt_tx.send(Event::Resolved { chat: summary });
                        } else {
                            send_err(evt_tx, "usuário sem referência utilizável".into());
                        }
                    }
                }
                Ok(None) => send_err(evt_tx, format!("@{username} não encontrado")),
                Err(e) => send_err(evt_tx, format!("buscar @{username}: {e}")),
            },
            Some(DeepLink::InviteHash(hash)) => {
                match client
                    .invoke(&tl::functions::messages::CheckChatInvite { hash })
                    .await
                {
                    Ok(invite) => emit(
                        evt_tx,
                        ExtendedEvent::InvitePreview(invite_preview_of(&invite)),
                    ),
                    Err(e) => send_err(evt_tx, format!("convite: {e}")),
                }
            }
            None => send_err(evt_tx, "link não reconhecido".into()),
        },
        ExtendedCommand::CreateFolder { draft } => {
            // Próximo id livre (>= 2; 1 é arquivados).
            let existing = match client
                .invoke(&tl::functions::messages::GetDialogFilters {})
                .await
            {
                Ok(tl::enums::messages::DialogFilters::Filters(filters)) => filters,
                Err(e) => {
                    send_err(evt_tx, format!("listar pastas: {e}"));
                    return;
                }
            };
            let max_id = existing
                .filters
                .iter()
                .filter_map(|f| match f {
                    tl::enums::DialogFilter::Filter(f) => Some(f.id),
                    tl::enums::DialogFilter::Chatlist(f) => Some(f.id),
                    tl::enums::DialogFilter::Default => None,
                })
                .max()
                .unwrap_or(1);
            let id = (max_id + 1).max(2);
            let filter = match folder_draft_to_tl(state, id, &draft) {
                Ok(filter) => filter,
                Err(e) => {
                    send_err(evt_tx, e);
                    return;
                }
            };
            match client
                .invoke(&tl::functions::messages::UpdateDialogFilter {
                    id,
                    filter: Some(filter),
                })
                .await
            {
                Ok(_) => emit_folders(state, client, evt_tx).await,
                Err(e) => send_err(evt_tx, format!("criar pasta: {e}")),
            }
        }
        ExtendedCommand::UpdateFolder { id, draft } => {
            let filter = match folder_draft_to_tl(state, id, &draft) {
                Ok(filter) => filter,
                Err(e) => {
                    send_err(evt_tx, e);
                    return;
                }
            };
            match client
                .invoke(&tl::functions::messages::UpdateDialogFilter {
                    id,
                    filter: Some(filter),
                })
                .await
            {
                Ok(_) => emit_folders(state, client, evt_tx).await,
                Err(e) => send_err(evt_tx, format!("editar pasta: {e}")),
            }
        }
        ExtendedCommand::DeleteFolder { id } => {
            match client
                .invoke(&tl::functions::messages::UpdateDialogFilter { id, filter: None })
                .await
            {
                Ok(_) => emit_folders(state, client, evt_tx).await,
                Err(e) => send_err(evt_tx, format!("apagar pasta: {e}")),
            }
        }
        ExtendedCommand::ReorderFolders { order } => {
            match client
                .invoke(&tl::functions::messages::UpdateDialogFiltersOrder { order })
                .await
            {
                Ok(_) => emit_folders(state, client, evt_tx).await,
                Err(e) => send_err(evt_tx, format!("reordenar pastas: {e}")),
            }
        }
        ExtendedCommand::ReorderPinnedChats {
            folder_id,
            chat_ids,
        } => {
            let mut order = Vec::with_capacity(chat_ids.len());
            for chat_id in &chat_ids {
                match state.peers.get(chat_id).copied() {
                    Some(peer) => order.push(dialog_peer(peer)),
                    None => {
                        send_err(evt_tx, format!("chat desconhecido: {chat_id}"));
                        return;
                    }
                }
            }
            match client
                .invoke(&tl::functions::messages::ReorderPinnedDialogs {
                    force: true,
                    folder_id,
                    order,
                })
                .await
            {
                Ok(_) => {
                    let _ = evt_tx.send(Event::Status("fixados reordenados".into()));
                }
                Err(e) => send_err(evt_tx, format!("reordenar fixados: {e}")),
            }
        }
        ExtendedCommand::LoadContacts => {
            match client
                .invoke(&tl::functions::contacts::GetContacts { hash: 0 })
                .await
            {
                Ok(tl::enums::contacts::Contacts::Contacts(contacts)) => {
                    register_raw_users(state, client, &contacts.users);
                    let mutual: std::collections::HashMap<i64, bool> = contacts
                        .contacts
                        .iter()
                        .map(|c| {
                            let tl::enums::Contact::Contact(c) = c;
                            (c.user_id, c.mutual)
                        })
                        .collect();
                    let mut out = Vec::new();
                    for user in &contacts.users {
                        let tl::enums::User::User(u) = user else {
                            continue;
                        };
                        let (kind, seen, online) = crate::tl_map::last_seen_of(u.status.as_ref());
                        let chat_id = crate::tl_map::user_dialog_id(u.id);
                        out.push(ContactItem {
                            name: [u.first_name.as_deref(), u.last_name.as_deref()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" "),
                            username: u.username.clone(),
                            phone: u.phone.clone(),
                            online,
                            last_seen_kind: kind,
                            last_seen: seen,
                            mutual: mutual.get(&u.id).copied().unwrap_or(u.mutual_contact),
                            premium: u.premium,
                            verified: u.verified,
                            is_bot: u.bot,
                            photo_path: avatar_cached_path(&chat_id),
                            chat_id,
                        });
                    }
                    out.sort_by_key(|c| c.name.to_lowercase());
                    emit(evt_tx, ExtendedEvent::Contacts(out));
                }
                Ok(tl::enums::contacts::Contacts::NotModified) => {
                    emit(evt_tx, ExtendedEvent::Contacts(Vec::new()));
                }
                Err(e) => send_err(evt_tx, format!("contatos: {e}")),
            }
        }
        ExtendedCommand::LoadOwnProfile => match own_profile(state, client).await {
            Ok(profile) => emit(evt_tx, ExtendedEvent::OwnProfile(profile)),
            Err(e) => send_err(evt_tx, e),
        },
        ExtendedCommand::EditOwnProfile {
            first_name,
            last_name,
            bio,
            username,
        } => {
            if first_name.is_some() || last_name.is_some() || bio.is_some() {
                let req = tl::functions::account::UpdateProfile {
                    first_name,
                    last_name,
                    about: bio,
                };
                if let Err(e) = client.invoke(&req).await {
                    send_err(evt_tx, format!("editar perfil: {e}"));
                    return;
                }
            }
            if let Some(username) = username {
                let username = username.trim().trim_start_matches('@').to_string();
                if let Err(e) = client
                    .invoke(&tl::functions::account::UpdateUsername { username })
                    .await
                {
                    send_err(evt_tx, format!("editar @username: {e}"));
                    return;
                }
            }
            match own_profile(state, client).await {
                Ok(profile) => emit(evt_tx, ExtendedEvent::OwnProfile(profile)),
                Err(e) => send_err(evt_tx, e),
            }
        }
        ExtendedCommand::AnswerCallback {
            chat_id,
            message_id,
            data,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::messages::GetBotCallbackAnswer {
                game: false,
                peer: input_peer(peer),
                msg_id: message_id,
                data: Some(data),
                password: None,
            };
            match client.invoke(&req).await {
                Ok(tl::enums::messages::BotCallbackAnswer::Answer(answer)) => {
                    emit(
                        evt_tx,
                        ExtendedEvent::CallbackAnswered {
                            chat_id,
                            message_id,
                            answer: CallbackAnswer {
                                message: answer.message,
                                alert: answer.alert,
                                url: answer.url,
                                cache_time: answer.cache_time,
                            },
                        },
                    );
                }
                Err(e) => send_err(evt_tx, format!("botão do bot: {e}")),
            }
        }
        ExtendedCommand::SendMediaBytes {
            chat_id,
            kind,
            file_name,
            mime_type,
            bytes,
            caption,
            caption_entities,
            duration_secs,
            width,
            height,
            waveform,
            spoiler,
            reply_to,
        } => {
            send_media_bytes(
                state,
                client,
                evt_tx,
                chat_id,
                kind,
                file_name,
                mime_type,
                bytes,
                caption,
                caption_entities,
                duration_secs,
                width,
                height,
                waveform,
                spoiler,
                reply_to,
            )
            .await;
        }
        ExtendedCommand::SendMediaPath {
            chat_id,
            kind,
            path,
            caption,
            caption_entities,
            duration_secs,
            width,
            height,
            waveform,
            spoiler,
            reply_to,
        } => {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    send_err(evt_tx, format!("ler arquivo: {e}"));
                    return;
                }
            };
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "arquivo".into());
            send_media_bytes(
                state,
                client,
                evt_tx,
                chat_id,
                kind,
                file_name,
                match mime_guess(&path.to_string_lossy()) {
                    "application/octet-stream" => None,
                    mime => Some(mime.to_string()),
                },
                bytes,
                caption,
                caption_entities,
                duration_secs,
                width,
                height,
                waveform,
                spoiler,
                reply_to,
            )
            .await;
        }
        ExtendedCommand::SendTextFormatted {
            chat_id,
            text,
            entities,
            reply_to,
            no_webpage,
            silent,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let entities = match entities_to_tl(state, &entities) {
                Ok(entities) => entities,
                Err(e) => {
                    send_err(evt_tx, e);
                    return;
                }
            };
            let input = InputMessage::new()
                .text(text)
                .fmt_entities(entities)
                .reply_to(reply_to)
                .link_preview(!no_webpage)
                .silent(silent);
            match client.send_message(peer, input).await {
                Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
                Err(e) => send_err(evt_tx, format!("enviar: {e}")),
            }
        }
        ExtendedCommand::SaveDraft {
            chat_id,
            text,
            entities,
            reply_to,
            no_webpage,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let entities = match entities_to_tl(state, &entities) {
                Ok(entities) => entities,
                Err(e) => {
                    send_err(evt_tx, e);
                    return;
                }
            };
            let req = tl::functions::messages::SaveDraft {
                no_webpage,
                invert_media: false,
                reply_to: reply_to.map(|reply_to_msg_id| {
                    tl::types::InputReplyToMessage {
                        reply_to_msg_id,
                        top_msg_id: None,
                        reply_to_peer_id: None,
                        quote_text: None,
                        quote_entities: None,
                        quote_offset: None,
                        monoforum_peer_id: None,
                        todo_item_id: None,
                        poll_option: None,
                        quote_rich: None,
                    }
                    .into()
                }),
                peer: input_peer(peer),
                message: text,
                entities: (!entities.is_empty()).then_some(entities),
                media: None,
                effect: None,
                suggested_post: None,
                rich_message: None,
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::DraftSaved { chat_id }),
                Err(e) => send_err(evt_tx, format!("salvar rascunho: {e}")),
            }
        }
        ExtendedCommand::ClearDraft { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::messages::SaveDraft {
                no_webpage: false,
                invert_media: false,
                reply_to: None,
                peer: input_peer(peer),
                message: String::new(),
                entities: None,
                media: None,
                effect: None,
                suggested_post: None,
                rich_message: None,
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::DraftSaved { chat_id }),
                Err(e) => send_err(evt_tx, format!("limpar rascunho: {e}")),
            }
        }
        ExtendedCommand::SetTypingAction { chat_id, action } => {
            // Best-effort, igual ao Typing clássico.
            if let Some(peer) = state.peers.get(&chat_id).copied() {
                use tl::enums::SendMessageAction as A;
                let action =
                    match action {
                        TypingActionKind::Typing => A::SendMessageTypingAction,
                        TypingActionKind::Cancel => A::SendMessageCancelAction,
                        TypingActionKind::RecordVoice => A::SendMessageRecordAudioAction,
                        TypingActionKind::UploadVoice => A::SendMessageUploadAudioAction(
                            tl::types::SendMessageUploadAudioAction { progress: 0 },
                        ),
                        TypingActionKind::RecordVideo => A::SendMessageRecordVideoAction,
                        TypingActionKind::UploadVideo => A::SendMessageUploadVideoAction(
                            tl::types::SendMessageUploadVideoAction { progress: 0 },
                        ),
                        TypingActionKind::UploadPhoto => A::SendMessageUploadPhotoAction(
                            tl::types::SendMessageUploadPhotoAction { progress: 0 },
                        ),
                        TypingActionKind::UploadDocument => A::SendMessageUploadDocumentAction(
                            tl::types::SendMessageUploadDocumentAction { progress: 0 },
                        ),
                        TypingActionKind::RecordRound => A::SendMessageRecordRoundAction,
                        TypingActionKind::UploadRound => A::SendMessageUploadRoundAction(
                            tl::types::SendMessageUploadRoundAction { progress: 0 },
                        ),
                        TypingActionKind::ChooseSticker => A::SendMessageChooseStickerAction,
                        TypingActionKind::GeoLocation => A::SendMessageGeoLocationAction,
                        TypingActionKind::ChooseContact => A::SendMessageChooseContactAction,
                        TypingActionKind::GamePlay => A::SendMessageGamePlayAction,
                    };
                let _ = client
                    .invoke(&tl::functions::messages::SetTyping {
                        peer: input_peer(peer),
                        top_msg_id: None,
                        action,
                    })
                    .await;
            }
        }
        ExtendedCommand::LoadChatInfo {
            chat_id,
            with_shared_counts,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let base = state
                .peer_objs
                .get(&chat_id)
                .map(|peer| peer_summary(peer, DialogMeta::default()))
                .unwrap_or_else(|| ChatSummary {
                    id: chat_id.clone(),
                    ..Default::default()
                });
            let mut info = ChatInfo {
                chat: base,
                ..Default::default()
            };
            let result: Result<(), String> = async {
                match peer.id.kind() {
                    PeerKind::User => {
                        let full = client
                            .invoke(&tl::functions::users::GetFullUser {
                                id: tl::enums::InputUser::from(&peer),
                            })
                            .await
                            .map_err(|e| format!("info do usuário: {e}"))?;
                        let tl::enums::users::UserFull::Full(full) = full;
                        register_raw_users(state, client, &full.users);
                        register_raw_chats(state, client, &full.chats);
                        let tl::enums::UserFull::Full(full_user) = full.full_user;
                        info.about = full_user.about.clone();
                        info.blocked = full_user.blocked;
                        info.can_pin_message = full_user.can_pin_message;
                        info.pinned_message_id = full_user.pinned_msg_id;
                        info.ttl_period = full_user.ttl_period;
                        info.chat.bio = full_user.about;
                        if let Some(user) = full.users.iter().find_map(|u| match u {
                            tl::enums::User::User(u)
                                if crate::tl_map::user_dialog_id(u.id) == chat_id =>
                            {
                                Some(u)
                            }
                            _ => None,
                        }) {
                            info.chat.phone = user.phone.clone();
                            info.chat.name =
                                [user.first_name.as_deref(), user.last_name.as_deref()]
                                    .into_iter()
                                    .flatten()
                                    .collect::<Vec<_>>()
                                    .join(" ");
                            info.chat.username = user.username.clone();
                        }
                    }
                    PeerKind::Chat => {
                        let bare_id = peer
                            .id
                            .bare_id()
                            .ok_or_else(|| "grupo sem id utilizável".to_string())?;
                        let full = client
                            .invoke(&tl::functions::messages::GetFullChat { chat_id: bare_id })
                            .await
                            .map_err(|e| format!("info do grupo: {e}"))?;
                        let tl::enums::messages::ChatFull::Full(full) = full;
                        register_raw_users(state, client, &full.users);
                        register_raw_chats(state, client, &full.chats);
                        if let tl::enums::ChatFull::Full(full_chat) = full.full_chat {
                            info.about = Some(full_chat.about.clone());
                            info.chat.bio = Some(full_chat.about);
                            info.pinned_message_id = full_chat.pinned_msg_id;
                            info.ttl_period = full_chat.ttl_period;
                            info.invite_link = exported_link(full_chat.exported_invite);
                            if let tl::enums::ChatParticipants::Participants(p) =
                                full_chat.participants
                            {
                                info.member_count = Some(p.participants.len() as i32);
                                info.chat.member_count = info.member_count;
                            }
                        }
                    }
                    PeerKind::Channel => {
                        let full = client
                            .invoke(&tl::functions::channels::GetFullChannel {
                                channel: tl::enums::InputChannel::from(&peer),
                            })
                            .await
                            .map_err(|e| format!("info do canal/grupo: {e}"))?;
                        let tl::enums::messages::ChatFull::Full(full) = full;
                        register_raw_users(state, client, &full.users);
                        register_raw_chats(state, client, &full.chats);
                        // Atualiza o resumo com o peer completo.
                        if let Some(chat) = full.chats.iter().find(|c| {
                            Peer::from_raw(client, (*c).clone()).id().to_string() == chat_id
                        }) {
                            let peer_obj = Peer::from_raw(client, chat.clone());
                            let fresh = peer_summary(&peer_obj, DialogMeta::default());
                            info.chat.verified = fresh.verified;
                            info.chat.scam = fresh.scam;
                            info.chat.fake = fresh.fake;
                            info.chat.member_count = fresh.member_count;
                            info.chat.is_forum = fresh.is_forum;
                            info.chat.is_megagroup = fresh.is_megagroup;
                            info.chat.name = fresh.name;
                            info.chat.username = fresh.username;
                        }
                        if let tl::enums::ChatFull::ChannelFull(full_chat) = full.full_chat {
                            info.about = Some(full_chat.about.clone());
                            info.chat.bio = Some(full_chat.about);
                            info.member_count = full_chat.participants_count;
                            info.chat.member_count = full_chat.participants_count;
                            info.online_count = full_chat.online_count;
                            info.chat.online_count = full_chat.online_count;
                            info.admins_count = full_chat.admins_count;
                            info.pinned_message_id = full_chat.pinned_msg_id;
                            info.blocked = full_chat.blocked;
                            info.invite_link = exported_link(full_chat.exported_invite);
                            info.linked_chat_id = full_chat
                                .linked_chat_id
                                .map(|id| PeerId::channel_unchecked(id).to_string());
                            info.slowmode_seconds = full_chat.slowmode_seconds;
                            info.ttl_period = full_chat.ttl_period;
                            info.chat.read_inbox_max_id = full_chat.read_inbox_max_id;
                            info.chat.read_outbox_max_id = full_chat.read_outbox_max_id;
                            info.chat.unread = full_chat.unread_count;
                        }
                    }
                }
                if with_shared_counts {
                    let filters = [
                        SearchFilterKind::PhotoVideo,
                        SearchFilterKind::Documents,
                        SearchFilterKind::Links,
                        SearchFilterKind::Voice,
                        SearchFilterKind::Music,
                        SearchFilterKind::Gifs,
                    ];
                    let counters = client
                        .invoke(&tl::functions::messages::GetSearchCounters {
                            peer: input_peer(peer),
                            saved_peer_id: None,
                            top_msg_id: None,
                            filters: filters.iter().map(|f| filter_to_tl(*f)).collect(),
                        })
                        .await
                        .map_err(|e| format!("contagens de mídia: {e}"))?;
                    info.shared_counts = counters
                        .iter()
                        .map(|counter| {
                            let tl::enums::messages::SearchCounter::Counter(counter) = counter;
                            SharedMediaCount {
                                filter: filter_from_tl(&counter.filter),
                                count: counter.count,
                            }
                        })
                        .collect();
                }
                Ok(())
            }
            .await;
            match result {
                Ok(()) => emit(evt_tx, ExtendedEvent::ChatInfo(info)),
                Err(e) => send_err(evt_tx, e),
            }
        }
        ExtendedCommand::PostStory {
            chat_id,
            file_name,
            mime_type,
            bytes,
            caption,
            caption_entities,
            privacy,
            period_secs,
            pinned,
        } => {
            if bytes.is_empty() {
                send_err(evt_tx, "história vazia: nada para postar".into());
                return;
            }
            let peer = match &chat_id {
                Some(chat_id) => match lookup_peer(state, chat_id, evt_tx) {
                    Some(peer) => input_peer(peer),
                    None => return,
                },
                None => tl::enums::InputPeer::PeerSelf,
            };
            let entities = match entities_to_tl(state, &caption_entities) {
                Ok(entities) => entities,
                Err(e) => {
                    send_err(evt_tx, e);
                    return;
                }
            };
            let size = bytes.len();
            let mut cursor = std::io::Cursor::new(bytes);
            let uploaded = match client
                .upload_stream(&mut cursor, size, file_name.clone())
                .await
            {
                Ok(uploaded) => uploaded,
                Err(e) => {
                    send_err(evt_tx, format!("upload da história: {e}"));
                    return;
                }
            };
            let mime = mime_type.unwrap_or_default();
            let is_video = mime.starts_with("video/")
                || file_name.to_lowercase().ends_with(".mp4")
                || file_name.to_lowercase().ends_with(".webm");
            let media: tl::enums::InputMedia = if is_video {
                tl::types::InputMediaUploadedDocument {
                    nosound_video: false,
                    force_file: false,
                    spoiler: false,
                    file: uploaded.raw,
                    thumb: None,
                    mime_type: if mime.is_empty() {
                        "video/mp4".into()
                    } else {
                        mime
                    },
                    attributes: vec![
                        tl::types::DocumentAttributeVideo {
                            round_message: false,
                            supports_streaming: true,
                            nosound: false,
                            duration: 0.0,
                            w: 0,
                            h: 0,
                            preload_prefix_size: None,
                            video_start_ts: None,
                            video_codec: None,
                        }
                        .into(),
                        tl::types::DocumentAttributeFilename { file_name }.into(),
                    ],
                    stickers: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                }
                .into()
            } else {
                tl::types::InputMediaUploadedPhoto {
                    spoiler: false,
                    live_photo: false,
                    file: uploaded.raw,
                    stickers: None,
                    ttl_seconds: None,
                    video: None,
                }
                .into()
            };
            let privacy_rules = vec![match privacy {
                StoryPrivacyKind::Everyone => {
                    tl::enums::InputPrivacyRule::InputPrivacyValueAllowAll
                }
                StoryPrivacyKind::Contacts => {
                    tl::enums::InputPrivacyRule::InputPrivacyValueAllowContacts
                }
                StoryPrivacyKind::CloseFriends => {
                    tl::enums::InputPrivacyRule::InputPrivacyValueAllowCloseFriends
                }
                StoryPrivacyKind::Nobody => {
                    tl::enums::InputPrivacyRule::InputPrivacyValueDisallowAll
                }
            }];
            let req = tl::functions::stories::SendStory {
                pinned,
                noforwards: false,
                fwd_modified: false,
                peer,
                media,
                media_areas: None,
                caption: (!caption.is_empty()).then_some(caption),
                entities: (!entities.is_empty()).then_some(entities),
                privacy_rules,
                random_id: random_i64(),
                period: period_secs,
                fwd_from_id: None,
                fwd_from_story: None,
                albums: None,
                music: None,
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, ExtendedEvent::StoryPosted { chat_id }),
                Err(e) => send_err(evt_tx, format!("postar história: {e}")),
            }
        }
        ExtendedCommand::ReactStory {
            peer_chat_id,
            story_id,
            emoji,
        } => {
            let Some(peer) = lookup_peer(state, &peer_chat_id, evt_tx) else {
                return;
            };
            let reaction =
                match emoji.as_deref().map(str::trim) {
                    Some(e) if !e.is_empty() => {
                        if let Some(id) = e.strip_prefix("custom:") {
                            match id.parse::<i64>() {
                                Ok(document_id) => tl::enums::Reaction::CustomEmoji(
                                    tl::types::ReactionCustomEmoji { document_id },
                                ),
                                Err(_) => {
                                    send_err(evt_tx, "custom emoji inválido".into());
                                    return;
                                }
                            }
                        } else {
                            tl::enums::Reaction::Emoji(tl::types::ReactionEmoji {
                                emoticon: e.to_string(),
                            })
                        }
                    }
                    _ => tl::enums::Reaction::Empty,
                };
            let req = tl::functions::stories::SendReaction {
                add_to_recent: false,
                peer: input_peer(peer),
                story_id,
                reaction,
            };
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    ExtendedEvent::StoryReacted {
                        peer_chat_id,
                        story_id,
                    },
                ),
                Err(e) => send_err(evt_tx, format!("reagir à história: {e}")),
            }
        }
    }
}

fn exported_link(invite: Option<tl::enums::ExportedChatInvite>) -> Option<String> {
    match invite {
        Some(tl::enums::ExportedChatInvite::ChatInviteExported(invite)) => Some(invite.link),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_links() {
        assert_eq!(
            parse_deep_link("https://t.me/durov"),
            Some(DeepLink::Username("durov".into()))
        );
        assert_eq!(
            parse_deep_link("t.me/durov/123"),
            Some(DeepLink::Username("durov".into()))
        );
        assert_eq!(
            parse_deep_link("@durov"),
            Some(DeepLink::Username("durov".into()))
        );
        assert_eq!(
            parse_deep_link("https://t.me/+AbCdEfGh1234"),
            Some(DeepLink::InviteHash("AbCdEfGh1234".into()))
        );
        assert_eq!(
            parse_deep_link("https://t.me/joinchat/AbCdEfGh1234"),
            Some(DeepLink::InviteHash("AbCdEfGh1234".into()))
        );
        assert_eq!(
            parse_deep_link("tg://resolve?domain=durov"),
            Some(DeepLink::Username("durov".into()))
        );
        assert_eq!(
            parse_deep_link("tg://join?invite=AbCdEfGh1234"),
            Some(DeepLink::InviteHash("AbCdEfGh1234".into()))
        );
        assert_eq!(parse_deep_link("https://example.org/durov"), None);
        assert_eq!(parse_deep_link(""), None);
        assert_eq!(parse_deep_link("ab"), None);
        assert_eq!(invite_hash_of("AbCdEfGh1234"), Some("AbCdEfGh1234".into()));
    }

    #[test]
    fn filtros_ida_e_volta() {
        for filter in [
            SearchFilterKind::All,
            SearchFilterKind::Photos,
            SearchFilterKind::Links,
            SearchFilterKind::Voice,
            SearchFilterKind::Pinned,
        ] {
            assert_eq!(filter_from_tl(&filter_to_tl(filter)), filter);
        }
    }
}

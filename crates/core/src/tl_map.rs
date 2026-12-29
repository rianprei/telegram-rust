//! Mapeamento puro TL (grammers 0.12) → modelo v2 (`model.rs`).
//!
//! Sem rede e sem estado: tudo aqui é testável com structs TL
//! montadas à mão. Regra da wave 1A: o que o TL não traz vira
//! `None`/default — nunca inventado; o mapeamento antigo
//! (`media_label`, `web_app_buttons`, `sticker`, `poll`) continua
//! sendo preenchido por quem chama, sem regressão.

use grammers_client::peer::Peer;
use grammers_client::tl;
use grammers_session::types::PeerId;

use crate::model::{
    ButtonInfo, ButtonKind, ChatSummary, ChecklistInfo, ChecklistItem, EntityKind, ForwardInfo,
    LastSeenKind, MediaInfo, MediaKind, MessageEntityItem, MessageItem, ReactionItem,
    ReactionPeerItem, ReplyMarkupInfo, ServiceKind, ServiceMessage, WebPageInfo,
};

/// Dialog id em texto (formato Bot API) de um `Peer` cru.
pub fn peer_dialog_id(peer: &tl::enums::Peer) -> String {
    match peer {
        tl::enums::Peer::User(u) => PeerId::user_unchecked(u.user_id).to_string(),
        tl::enums::Peer::Chat(c) => PeerId::chat_unchecked(c.chat_id).to_string(),
        tl::enums::Peer::Channel(c) => PeerId::channel_unchecked(c.channel_id).to_string(),
    }
}

/// Dialog id de usuário a partir do id cru.
pub fn user_dialog_id(user_id: i64) -> String {
    PeerId::user_unchecked(user_id).to_string()
}

fn restriction_text(reasons: &Option<Vec<tl::enums::RestrictionReason>>) -> Option<String> {
    let reasons = reasons.as_ref()?;
    let texts: Vec<String> = reasons
        .iter()
        .map(|r| {
            let tl::enums::RestrictionReason::Reason(r) = r;
            if r.text.is_empty() {
                r.reason.clone()
            } else {
                r.text.clone()
            }
        })
        .filter(|t| !t.is_empty())
        .collect();
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("; "))
    }
}

fn emoji_status_id(status: &Option<tl::enums::EmojiStatus>) -> Option<i64> {
    match status {
        Some(tl::enums::EmojiStatus::Status(s)) => Some(s.document_id),
        _ => None,
    }
}

fn story_max_id(story: &Option<tl::enums::RecentStory>) -> Option<i32> {
    match story {
        Some(tl::enums::RecentStory::Story(s)) => s.max_id,
        _ => None,
    }
}

/// Presença detalhada de um `UserStatus` cru.
pub fn last_seen_of(status: Option<&tl::enums::UserStatus>) -> (LastSeenKind, Option<i64>, bool) {
    match status {
        Some(tl::enums::UserStatus::Online(s)) => {
            (LastSeenKind::Online, Some(i64::from(s.expires)), true)
        }
        Some(tl::enums::UserStatus::Offline(s)) => {
            (LastSeenKind::Offline, Some(i64::from(s.was_online)), false)
        }
        Some(tl::enums::UserStatus::Recently(_)) => (LastSeenKind::Recently, None, false),
        Some(tl::enums::UserStatus::LastWeek(_)) => (LastSeenKind::LastWeek, None, false),
        Some(tl::enums::UserStatus::LastMonth(_)) => (LastSeenKind::LastMonth, None, false),
        Some(tl::enums::UserStatus::Empty) => (LastSeenKind::Empty, None, false),
        None => (LastSeenKind::Unknown, None, false),
    }
}

/// Preenche os campos v2 do resumo a partir do peer cru
/// (verified/scam/premium/membros/presença/flags de tipo).
pub fn apply_peer_v2(chat: &mut ChatSummary, peer: &Peer) {
    match peer {
        Peer::User(user) => {
            chat.is_channel = false;
            chat.is_group = false;
            if let tl::enums::User::User(u) = &user.raw {
                chat.verified = u.verified;
                chat.scam = u.scam;
                chat.fake = u.fake;
                chat.premium = u.premium;
                chat.restricted = u.restricted;
                chat.restriction_reason = restriction_text(&u.restriction_reason);
                chat.is_contact = u.contact;
                chat.is_mutual_contact = u.mutual_contact;
                chat.is_self = u.is_self;
                chat.is_deleted = u.deleted;
                chat.emoji_status_id = emoji_status_id(&u.emoji_status);
                chat.story_max_id = story_max_id(&u.stories_max_id);
                chat.has_story = chat.story_max_id.is_some();
                let (kind, seen, online) = last_seen_of(u.status.as_ref());
                chat.last_seen_kind = kind;
                chat.last_seen = seen;
                chat.online = online;
            }
        }
        Peer::Channel(channel) => {
            let c = &channel.raw;
            chat.is_channel = c.broadcast;
            chat.is_group = !c.broadcast;
            chat.is_megagroup = c.megagroup;
            chat.is_forum = c.forum;
            chat.is_creator = c.creator;
            chat.is_left = c.left;
            chat.verified = c.verified;
            chat.scam = c.scam;
            chat.fake = c.fake;
            chat.restricted = c.restricted;
            chat.restriction_reason = restriction_text(&c.restriction_reason);
            chat.member_count = c.participants_count;
            chat.emoji_status_id = emoji_status_id(&c.emoji_status);
            chat.story_max_id = story_max_id(&c.stories_max_id);
            chat.has_story = chat.story_max_id.is_some();
        }
        Peer::Group(group) => {
            chat.is_group = true;
            match &group.raw {
                tl::enums::Chat::Chat(c) => {
                    chat.is_creator = c.creator;
                    chat.is_left = c.left;
                    chat.member_count = Some(c.participants_count);
                }
                tl::enums::Chat::Channel(c) => {
                    chat.is_channel = c.broadcast;
                    chat.is_megagroup = c.megagroup;
                    chat.is_forum = c.forum;
                    chat.is_creator = c.creator;
                    chat.is_left = c.left;
                    chat.verified = c.verified;
                    chat.scam = c.scam;
                    chat.fake = c.fake;
                    chat.restricted = c.restricted;
                    chat.restriction_reason = restriction_text(&c.restriction_reason);
                    chat.member_count = c.participants_count;
                    chat.emoji_status_id = emoji_status_id(&c.emoji_status);
                    chat.story_max_id = story_max_id(&c.stories_max_id);
                    chat.has_story = chat.story_max_id.is_some();
                }
                tl::enums::Chat::Forbidden(c) => {
                    chat.is_left = true;
                    chat.member_count = None;
                    let _ = c;
                }
                _ => {}
            }
        }
        Peer::Community(community) => {
            chat.is_group = true;
            chat.is_creator = community.raw.creator;
            chat.is_left = community.raw.left;
        }
    }
}

/// `mute_until` ainda vigente em `now` (unix seconds)?
pub fn is_muted_until(mute_until: Option<i64>, now: i64) -> bool {
    mute_until.is_some_and(|until| until > now)
}

/// Preenche os campos v2 do resumo a partir do diálogo cru
/// (mute/arquivado/menções/rascunho do servidor/ordem de fixado é
/// responsabilidade de quem lista, que conhece a posição).
pub fn apply_dialog_v2(chat: &mut ChatSummary, dialog: &tl::types::Dialog, now: i64) {
    chat.unread_mark = dialog.unread_mark;
    chat.read_inbox_max_id = dialog.read_inbox_max_id;
    chat.read_outbox_max_id = dialog.read_outbox_max_id;
    chat.top_message_id = dialog.top_message;
    chat.mention_unread = dialog.unread_mentions_count;
    chat.reaction_unread = dialog.unread_reactions_count;
    chat.poll_vote_unread = dialog.unread_poll_votes_count;
    chat.folder_id = dialog.folder_id;
    chat.archived = dialog.folder_id == Some(1);
    if chat.archived && !chat.folder_ids.contains(&1) {
        chat.folder_ids.push(1);
    }
    let tl::enums::PeerNotifySettings::Settings(settings) = &dialog.notify_settings;
    chat.mute_until = settings.mute_until.map(i64::from);
    chat.muted = is_muted_until(chat.mute_until, now);
    apply_draft_v2(chat, dialog.draft.as_ref());
}

/// Rascunho do servidor → campos `draft*` do resumo.
pub fn apply_draft_v2(chat: &mut ChatSummary, draft: Option<&tl::enums::DraftMessage>) {
    if let Some(tl::enums::DraftMessage::Message(d)) = draft {
        chat.draft = d.message.clone();
        chat.draft_date = Some(i64::from(d.date));
        chat.draft_no_webpage = d.no_webpage;
        chat.draft_entities = d.entities.as_deref().map(entities_of).unwrap_or_default();
        chat.draft_reply_to = match &d.reply_to {
            Some(tl::enums::InputReplyTo::Message(m)) => Some(m.reply_to_msg_id),
            _ => None,
        };
    }
}

/// Entidade TL → modelo.
pub fn entity_of(entity: &tl::enums::MessageEntity) -> MessageEntityItem {
    use tl::enums::MessageEntity as E;
    let (kind, offset, length) = match entity {
        E::Unknown(e) => (EntityKind::Unknown, e.offset, e.length),
        E::Mention(e) => (EntityKind::Mention, e.offset, e.length),
        E::Hashtag(e) => (EntityKind::Hashtag, e.offset, e.length),
        E::BotCommand(e) => (EntityKind::BotCommand, e.offset, e.length),
        E::Url(e) => (EntityKind::Url, e.offset, e.length),
        E::Email(e) => (EntityKind::Email, e.offset, e.length),
        E::Bold(e) => (EntityKind::Bold, e.offset, e.length),
        E::Italic(e) => (EntityKind::Italic, e.offset, e.length),
        E::Code(e) => (EntityKind::Code, e.offset, e.length),
        E::Pre(e) => (EntityKind::Pre, e.offset, e.length),
        E::TextUrl(e) => (EntityKind::TextUrl, e.offset, e.length),
        E::MentionName(e) => (EntityKind::MentionName, e.offset, e.length),
        E::InputMessageEntityMentionName(e) => (EntityKind::MentionName, e.offset, e.length),
        E::Phone(e) => (EntityKind::Phone, e.offset, e.length),
        E::Cashtag(e) => (EntityKind::Cashtag, e.offset, e.length),
        E::Underline(e) => (EntityKind::Underline, e.offset, e.length),
        E::Strike(e) => (EntityKind::Strike, e.offset, e.length),
        E::BankCard(e) => (EntityKind::BankCard, e.offset, e.length),
        E::Spoiler(e) => (EntityKind::Spoiler, e.offset, e.length),
        E::CustomEmoji(e) => (EntityKind::CustomEmoji, e.offset, e.length),
        E::Blockquote(e) => (EntityKind::Blockquote, e.offset, e.length),
        E::FormattedDate(e) => (EntityKind::FormattedDate, e.offset, e.length),
        E::DiffInsert(e) => (EntityKind::Unknown, e.offset, e.length),
        E::DiffReplace(e) => (EntityKind::Unknown, e.offset, e.length),
        E::DiffDelete(e) => (EntityKind::Unknown, e.offset, e.length),
        E::TonAddress(e) => (EntityKind::Unknown, e.offset, e.length),
    };
    let mut out = MessageEntityItem::new(kind, offset, length);
    match entity {
        E::Pre(e) => out.language = Some(e.language.clone()),
        E::TextUrl(e) => out.url = Some(e.url.clone()),
        E::MentionName(e) => out.user_id = Some(user_dialog_id(e.user_id)),
        E::CustomEmoji(e) => out.document_id = Some(e.document_id),
        E::Blockquote(e) => out.collapsed = e.collapsed,
        E::FormattedDate(e) => out.date = Some(i64::from(e.date)),
        _ => {}
    }
    out
}

pub fn entities_of(entities: &[tl::enums::MessageEntity]) -> Vec<MessageEntityItem> {
    entities.iter().map(entity_of).collect()
}

/// Entidade do modelo → TL p/ enviar (texto formatado/rascunho).
/// `mention_user` é o `InputUser` resolvido p/ MentionName (o
/// modelo só guarda o dialog id, sem access_hash). `None` =
/// entidade não enviável assim (desconhecida ou menção sem peer).
pub fn entity_to_tl(
    entity: &MessageEntityItem,
    mention_user: Option<tl::enums::InputUser>,
) -> Option<tl::enums::MessageEntity> {
    use tl::enums::MessageEntity as E;
    let (offset, length) = (entity.offset, entity.length);
    if offset < 0 || length <= 0 {
        return None;
    }
    Some(match entity.kind {
        EntityKind::Unknown => return None,
        EntityKind::Mention => E::Mention(tl::types::MessageEntityMention { offset, length }),
        EntityKind::Hashtag => E::Hashtag(tl::types::MessageEntityHashtag { offset, length }),
        EntityKind::BotCommand => {
            E::BotCommand(tl::types::MessageEntityBotCommand { offset, length })
        }
        EntityKind::Url => E::Url(tl::types::MessageEntityUrl { offset, length }),
        EntityKind::Email => E::Email(tl::types::MessageEntityEmail { offset, length }),
        EntityKind::Bold => E::Bold(tl::types::MessageEntityBold { offset, length }),
        EntityKind::Italic => E::Italic(tl::types::MessageEntityItalic { offset, length }),
        EntityKind::Code => E::Code(tl::types::MessageEntityCode { offset, length }),
        EntityKind::Pre => E::Pre(tl::types::MessageEntityPre {
            offset,
            length,
            language: entity.language.clone().unwrap_or_default(),
        }),
        EntityKind::TextUrl => E::TextUrl(tl::types::MessageEntityTextUrl {
            offset,
            length,
            url: entity.url.clone()?,
        }),
        EntityKind::MentionName => {
            E::InputMessageEntityMentionName(tl::types::InputMessageEntityMentionName {
                offset,
                length,
                user_id: mention_user?,
            })
        }
        EntityKind::Phone => E::Phone(tl::types::MessageEntityPhone { offset, length }),
        EntityKind::Cashtag => E::Cashtag(tl::types::MessageEntityCashtag { offset, length }),
        EntityKind::Underline => E::Underline(tl::types::MessageEntityUnderline { offset, length }),
        EntityKind::Strike => E::Strike(tl::types::MessageEntityStrike { offset, length }),
        EntityKind::BankCard => E::BankCard(tl::types::MessageEntityBankCard { offset, length }),
        EntityKind::Spoiler => E::Spoiler(tl::types::MessageEntitySpoiler { offset, length }),
        EntityKind::CustomEmoji => E::CustomEmoji(tl::types::MessageEntityCustomEmoji {
            offset,
            length,
            document_id: entity.document_id?,
        }),
        EntityKind::Blockquote => E::Blockquote(tl::types::MessageEntityBlockquote {
            collapsed: entity.collapsed,
            offset,
            length,
        }),
        EntityKind::FormattedDate => E::FormattedDate(tl::types::MessageEntityFormattedDate {
            relative: false,
            short_time: false,
            long_time: false,
            short_date: true,
            long_date: false,
            day_of_week: false,
            offset,
            length,
            date: i32::try_from(entity.date?).ok()?,
        }),
    })
}

/// Cabeçalho de forward → modelo.
pub fn forward_of(header: &tl::enums::MessageFwdHeader) -> ForwardInfo {
    let tl::enums::MessageFwdHeader::Header(h) = header;
    ForwardInfo {
        sender_id: h.from_id.as_ref().map(peer_dialog_id),
        sender_name: h.from_name.clone(),
        date: i64::from(h.date),
        channel_post_id: h.channel_post,
        post_author: h.post_author.clone(),
        imported: h.imported,
    }
}

fn reaction_label(reaction: &tl::enums::Reaction) -> Option<(String, Option<i64>, bool)> {
    match reaction {
        tl::enums::Reaction::Emoji(e) => Some((e.emoticon.clone(), None, false)),
        tl::enums::Reaction::CustomEmoji(e) => Some((
            format!("custom:{}", e.document_id),
            Some(e.document_id),
            false,
        )),
        tl::enums::Reaction::Paid => Some(("⭐".to_string(), None, true)),
        tl::enums::Reaction::Empty => None,
    }
}

/// Reações detalhadas: (contadores, quem reagiu, pode ver lista).
pub fn reactions_detailed(
    reactions: &tl::enums::MessageReactions,
) -> (Vec<ReactionItem>, Vec<ReactionPeerItem>, bool) {
    let tl::enums::MessageReactions::Reactions(r) = reactions;
    let items = r
        .results
        .iter()
        .filter_map(|result| {
            let tl::enums::ReactionCount::Count(count) = result;
            let (emoji, custom_emoji_id, paid) = reaction_label(&count.reaction)?;
            Some(ReactionItem {
                emoji,
                count: count.count,
                chosen: count.chosen_order.is_some(),
                chosen_order: count.chosen_order,
                custom_emoji_id,
                paid,
            })
        })
        .collect();
    let mut peers = Vec::new();
    if let Some(recent) = &r.recent_reactions {
        for recent in recent {
            let tl::enums::MessagePeerReaction::Reaction(recent) = recent;
            if let Some((emoji, custom_emoji_id, paid)) = reaction_label(&recent.reaction) {
                peers.push(ReactionPeerItem {
                    peer_id: peer_dialog_id(&recent.peer_id),
                    emoji,
                    custom_emoji_id,
                    paid,
                    date: i64::from(recent.date),
                    mine: recent.my,
                    unread: recent.unread,
                    count: 1,
                });
            }
        }
    }
    if peers.is_empty() {
        if let Some(top) = &r.top_reactors {
            for reactor in top {
                let tl::enums::MessageReactor::Reactor(reactor) = reactor;
                if let Some(peer) = &reactor.peer_id {
                    peers.push(ReactionPeerItem {
                        peer_id: peer_dialog_id(peer),
                        emoji: String::new(),
                        custom_emoji_id: None,
                        paid: false,
                        date: 0,
                        mine: reactor.my,
                        unread: false,
                        count: reactor.count,
                    });
                }
            }
        }
    }
    (items, peers, r.can_see_list)
}

/// Expande uma thumb stripped do Telegram p/ JPEG completo.
/// O payload stripped é um JPEG sem o cabeçalho fixo (tabelas
/// DQT/DHT padrão do protocolo, ver core.telegram.org/api/files
/// #stripped-thumbnails): byte 0 = versão 1, bytes 1/2 =
/// altura/largura, resto = scan. Sem expandir, nenhum decoder
/// de imagem abre esses bytes. Cabeçalho é a constante do
/// protocolo (a mesma que o grammers carrega).
pub(crate) fn expand_stripped_thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 3 || bytes[0] != 0x01 {
        return None;
    }
    const HEADER: [u8; 623] = [
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x28, 0x1c, 0x1e, 0x23, 0x1e,
        0x19, 0x28, 0x23, 0x21, 0x23, 0x2d, 0x2b, 0x28, 0x30, 0x3c, 0x64, 0x41, 0x3c, 0x37, 0x37,
        0x3c, 0x7b, 0x58, 0x5d, 0x49, 0x64, 0x91, 0x80, 0x99, 0x96, 0x8f, 0x80, 0x8c, 0x8a, 0xa0,
        0xb4, 0xe6, 0xc3, 0xa0, 0xaa, 0xda, 0xad, 0x8a, 0x8c, 0xc8, 0xff, 0xcb, 0xda, 0xee, 0xf5,
        0xff, 0xff, 0xff, 0x9b, 0xc1, 0xff, 0xff, 0xff, 0xfa, 0xff, 0xe6, 0xfd, 0xff, 0xf8, 0xff,
        0xdb, 0x00, 0x43, 0x01, 0x2b, 0x2d, 0x2d, 0x3c, 0x35, 0x3c, 0x76, 0x41, 0x41, 0x76, 0xf8,
        0xa5, 0x8c, 0xa5, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8,
        0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8,
        0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8,
        0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xf8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x00,
        0x00, 0x00, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00,
        0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
        0xff, 0xc4, 0x00, 0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
        0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a,
        0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
        0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6,
        0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7,
        0xf8, 0xf9, 0xfa, 0xff, 0xc4, 0x00, 0x1f, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
        0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x11, 0x00, 0x02, 0x01, 0x02,
        0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02,
        0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15,
        0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
        0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47,
        0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84,
        0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a,
        0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7,
        0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4,
        0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
        0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00, 0x0c, 0x03, 0x01,
        0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00,
    ];
    let mut out = Vec::with_capacity(HEADER.len() + bytes.len());
    out.extend_from_slice(&HEADER);
    out[164] = bytes[1];
    out[166] = bytes[2];
    out.extend_from_slice(&bytes[3..]);
    out.extend_from_slice(&[0xff, 0xd9]);
    Some(out)
}

/// Miniatura embutida + dimensões dos `PhotoSize`s. Prefere o
/// menor cached size (JPEG de verdade, maior que a stripped);
/// stripped só entra expandida p/ JPEG — crua ela não decodifica.
fn thumbnail_of(sizes: &[tl::enums::PhotoSize]) -> (Option<Vec<u8>>, Option<i32>, Option<i32>) {
    let mut stripped = None;
    let mut cached: Option<(i32, i32, Vec<u8>)> = None;
    for size in sizes {
        match size {
            tl::enums::PhotoSize::PhotoStrippedSize(s) => {
                stripped = expand_stripped_thumbnail(&s.bytes)
                    .map(|bytes| (i32::from(s.bytes[2]), i32::from(s.bytes[1]), bytes));
            }
            tl::enums::PhotoSize::PhotoCachedSize(s) => {
                let area = s.w.saturating_mul(s.h);
                if cached
                    .as_ref()
                    .is_none_or(|(w, h, _)| area < w.saturating_mul(*h))
                {
                    cached = Some((s.w, s.h, s.bytes.clone()));
                }
            }
            _ => {}
        }
    }
    if let Some((w, h, bytes)) = cached {
        (Some(bytes), Some(w), Some(h))
    } else if let Some((w, h, bytes)) = stripped {
        (Some(bytes), Some(w), Some(h))
    } else {
        (None, None, None)
    }
}

/// Maiores dimensões entre os `PhotoSize`s.
fn photo_dimensions(sizes: &[tl::enums::PhotoSize]) -> (Option<i32>, Option<i32>) {
    let mut best: Option<(i32, i32)> = None;
    for size in sizes {
        let dims = match size {
            tl::enums::PhotoSize::Size(s) => Some((s.w, s.h)),
            tl::enums::PhotoSize::Progressive(s) => Some((s.w, s.h)),
            tl::enums::PhotoSize::PhotoCachedSize(s) => Some((s.w, s.h)),
            _ => None,
        };
        if let Some((w, h)) = dims {
            if best.is_none_or(|(bw, bh)| w.saturating_mul(h) > bw.saturating_mul(bh)) {
                best = Some((w, h));
            }
        }
    }
    match best {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    }
}

fn photo_info(photo: &tl::enums::Photo) -> MediaInfo {
    let mut info = MediaInfo {
        kind: MediaKind::Photo,
        ..Default::default()
    };
    if let tl::enums::Photo::Photo(photo) = photo {
        info.photo_id = Some(photo.id);
        let (w, h) = photo_dimensions(&photo.sizes);
        info.width = w;
        info.height = h;
        let (thumb, tw, th) = thumbnail_of(&photo.sizes);
        info.thumbnail = thumb;
        info.thumb_width = tw;
        info.thumb_height = th;
    }
    info
}

fn document_info(
    doc: &tl::types::Document,
    media_video: bool,
    media_round: bool,
    media_voice: bool,
) -> MediaInfo {
    let mut info = MediaInfo {
        kind: MediaKind::Document,
        document_id: Some(doc.id),
        file_size: Some(doc.size),
        mime_type: Some(doc.mime_type.clone()),
        ..Default::default()
    };
    if let Some(thumbs) = &doc.thumbs {
        let (thumb, tw, th) = thumbnail_of(thumbs);
        info.thumbnail = thumb;
        info.thumb_width = tw;
        info.thumb_height = th;
        if info.width.is_none() {
            let (w, h) = photo_dimensions(thumbs);
            // Dimensão da thumb só vale como dimensão da mídia
            // quando nenhum atributo melhor aparece (ajustado abaixo).
            info.thumb_width = info.thumb_width.or(w);
            info.thumb_height = info.thumb_height.or(h);
        }
    }
    let mut is_sticker = false;
    let mut is_animated = false;
    for attribute in &doc.attributes {
        match attribute {
            tl::enums::DocumentAttribute::ImageSize(a) => {
                info.width = Some(a.w);
                info.height = Some(a.h);
            }
            tl::enums::DocumentAttribute::Animated => is_animated = true,
            tl::enums::DocumentAttribute::Sticker(a) => {
                is_sticker = true;
                info.alt_text = Some(a.alt.clone());
            }
            tl::enums::DocumentAttribute::CustomEmoji(a) => {
                is_sticker = true;
                info.alt_text = Some(a.alt.clone());
            }
            tl::enums::DocumentAttribute::Video(a) => {
                info.width = Some(a.w);
                info.height = Some(a.h);
                info.duration_secs = Some(a.duration);
                info.round = a.round_message;
                info.supports_streaming = a.supports_streaming;
                if info.kind == MediaKind::Document {
                    info.kind = MediaKind::Video;
                }
            }
            tl::enums::DocumentAttribute::Audio(a) => {
                info.duration_secs = Some(f64::from(a.duration));
                info.title = a.title.clone();
                info.performer = a.performer.clone();
                info.waveform = a.waveform.clone();
                info.voice = a.voice;
                if info.kind == MediaKind::Document {
                    info.kind = if a.voice {
                        MediaKind::Voice
                    } else {
                        MediaKind::Audio
                    };
                }
            }
            tl::enums::DocumentAttribute::Filename(a) => {
                info.file_name = Some(a.file_name.clone());
            }
            tl::enums::DocumentAttribute::HasStickers => {}
        }
    }
    info.animated = is_animated;
    if media_round {
        info.round = true;
    }
    if media_voice {
        info.voice = true;
    }
    // Classificação final (sticker/GIF/round/voz vencem o genérico).
    if is_sticker {
        info.kind = MediaKind::Sticker;
    } else if info.round {
        info.kind = MediaKind::RoundVideo;
    } else if info.voice {
        info.kind = MediaKind::Voice;
    } else if is_animated || doc.mime_type == "image/gif" {
        info.kind = MediaKind::Gif;
        info.animated = true;
    } else if media_video && info.kind == MediaKind::Document {
        info.kind = MediaKind::Video;
    } else if info.kind == MediaKind::Document
        && matches!(
            doc.mime_type.as_str(),
            "image/jpeg" | "image/png" | "image/webp"
        )
    {
        info.kind = MediaKind::Photo;
    }
    info
}

/// Checklist (todo) → modelo, com conclusões aplicadas.
pub fn checklist_of(
    todo: &tl::enums::TodoList,
    completions: Option<&[tl::enums::TodoCompletion]>,
) -> ChecklistInfo {
    let tl::enums::TodoList::List(todo) = todo;
    let tl::enums::TextWithEntities::Entities(title) = &todo.title;
    let items = todo
        .list
        .iter()
        .map(|item| {
            let tl::enums::TodoItem::Item(item) = item;
            let tl::enums::TextWithEntities::Entities(item_title) = &item.title;
            let completion = completions.and_then(|list| {
                list.iter().find_map(|c| {
                    let tl::enums::TodoCompletion::Completion(c) = c;
                    (c.id == item.id).then_some(c)
                })
            });
            ChecklistItem {
                id: item.id,
                title: item_title.text.clone(),
                title_entities: entities_of(&item_title.entities),
                completed: completion.is_some(),
                completed_by_id: completion.map(|c| peer_dialog_id(&c.completed_by)),
                completed_date: completion.map(|c| i64::from(c.date)),
            }
        })
        .collect();
    ChecklistInfo {
        title: title.text.clone(),
        title_entities: entities_of(&title.entities),
        items,
        others_can_append: todo.others_can_append,
        others_can_complete: todo.others_can_complete,
    }
}

/// Webpage → prévia de link (`None` p/ vazia/pendente).
pub fn webpage_of(webpage: &tl::enums::WebPage) -> Option<WebPageInfo> {
    let tl::enums::WebPage::Page(page) = webpage else {
        return None;
    };
    let mut info = WebPageInfo {
        url: page.url.clone(),
        display_url: Some(page.display_url.clone()),
        page_type: page.r#type.clone(),
        site_name: page.site_name.clone(),
        title: page.title.clone(),
        description: page.description.clone(),
        author: page.author.clone(),
        embed_url: page.embed_url.clone(),
        duration_secs: page.duration,
        has_large_media: page.has_large_media,
        ..Default::default()
    };
    if let Some(photo) = &page.photo {
        let photo = photo_info(photo);
        info.photo_id = photo.photo_id;
        info.photo_width = photo.width;
        info.photo_height = photo.height;
        info.thumbnail = photo.thumbnail;
    }
    if let Some(tl::enums::Document::Document(doc)) = &page.document {
        info.document_id = Some(doc.id);
    }
    Some(info)
}

fn geo_of(geo: &tl::enums::GeoPoint) -> (Option<f64>, Option<f64>) {
    match geo {
        tl::enums::GeoPoint::Point(p) => (Some(p.lat), Some(p.long)),
        tl::enums::GeoPoint::Empty => (None, None),
    }
}

/// Mídia crua → `MediaInfo` detalhada.
pub fn media_of(media: &tl::enums::MessageMedia) -> MediaInfo {
    use tl::enums::MessageMedia as M;
    match media {
        M::Photo(m) => {
            let mut info = m
                .photo
                .as_ref()
                .map(photo_info)
                .unwrap_or_else(|| MediaInfo {
                    kind: MediaKind::Photo,
                    ..Default::default()
                });
            info.spoiler = m.spoiler;
            info.ttl_seconds = m.ttl_seconds;
            info
        }
        M::Document(m) => {
            let mut info = match &m.document {
                Some(tl::enums::Document::Document(doc)) => {
                    document_info(doc, m.video, m.round, m.voice)
                }
                _ => MediaInfo {
                    kind: if m.voice {
                        MediaKind::Voice
                    } else if m.round {
                        MediaKind::RoundVideo
                    } else if m.video {
                        MediaKind::Video
                    } else {
                        MediaKind::Document
                    },
                    round: m.round,
                    voice: m.voice,
                    ..Default::default()
                },
            };
            info.spoiler = m.spoiler;
            info.ttl_seconds = m.ttl_seconds;
            info
        }
        M::WebPage(_) => MediaInfo {
            kind: MediaKind::WebPage,
            ..Default::default()
        },
        M::Geo(m) => {
            let (lat, long) = geo_of(&m.geo);
            MediaInfo {
                kind: MediaKind::Geo,
                latitude: lat,
                longitude: long,
                ..Default::default()
            }
        }
        M::GeoLive(m) => {
            let (lat, long) = geo_of(&m.geo);
            MediaInfo {
                kind: MediaKind::GeoLive,
                latitude: lat,
                longitude: long,
                duration_secs: Some(f64::from(m.period)),
                ..Default::default()
            }
        }
        M::Contact(m) => MediaInfo {
            kind: MediaKind::Contact,
            name: Some(
                format!("{} {}", m.first_name, m.last_name)
                    .trim()
                    .to_string(),
            ),
            phone_number: Some(m.phone_number.clone()),
            ..Default::default()
        },
        M::Dice(m) => MediaInfo {
            kind: MediaKind::Dice,
            dice_value: Some(m.value),
            alt_text: Some(m.emoticon.clone()),
            ..Default::default()
        },
        M::Venue(m) => {
            let (lat, long) = geo_of(&m.geo);
            MediaInfo {
                kind: MediaKind::Venue,
                latitude: lat,
                longitude: long,
                name: Some(m.title.clone()),
                description: Some(m.address.clone()),
                ..Default::default()
            }
        }
        M::Invoice(m) => MediaInfo {
            kind: MediaKind::Invoice,
            name: Some(m.title.clone()),
            description: Some(m.description.clone()),
            currency: Some(m.currency.clone()),
            total_amount: Some(m.total_amount),
            ..Default::default()
        },
        M::Game(m) => {
            let tl::enums::Game::Game(game) = &m.game;
            MediaInfo {
                kind: MediaKind::Game,
                name: Some(game.title.clone()),
                description: Some(game.description.clone()),
                ..Default::default()
            }
        }
        M::Poll(_) => MediaInfo {
            kind: MediaKind::Poll,
            ..Default::default()
        },
        M::Story(_) => MediaInfo {
            kind: MediaKind::Story,
            ..Default::default()
        },
        M::Giveaway(_) | M::GiveawayResults(_) => MediaInfo {
            kind: MediaKind::Giveaway,
            ..Default::default()
        },
        M::PaidMedia(m) => {
            let mut info = MediaInfo {
                kind: MediaKind::PaidMedia,
                paid_stars: Some(m.stars_amount),
                ..Default::default()
            };
            if let Some(first) = m.extended_media.first() {
                match first {
                    tl::enums::MessageExtendedMedia::Preview(p) => {
                        info.width = p.w;
                        info.height = p.h;
                        info.duration_secs = p.video_duration.map(f64::from);
                        if let Some(thumb) = &p.thumb {
                            let (bytes, tw, th) = thumbnail_of(std::slice::from_ref(thumb));
                            info.thumbnail = bytes;
                            info.thumb_width = tw;
                            info.thumb_height = th;
                        }
                    }
                    tl::enums::MessageExtendedMedia::Media(inner) => {
                        let inner = media_of(&inner.media);
                        info.width = inner.width;
                        info.height = inner.height;
                        info.duration_secs = inner.duration_secs;
                        info.thumbnail = inner.thumbnail;
                        info.thumb_width = inner.thumb_width;
                        info.thumb_height = inner.thumb_height;
                    }
                }
            }
            info
        }
        M::ToDo(_) => MediaInfo {
            kind: MediaKind::Todo,
            ..Default::default()
        },
        M::VideoStream(_) | M::Widget(_) | M::Empty | M::Unsupported => MediaInfo::default(),
    }
}

fn inline_button_of(button: &tl::types::KeyboardInlineButton) -> ButtonInfo {
    use tl::enums::InlineButtonType as T;
    let mut info = ButtonInfo {
        text: button.text.clone(),
        ..Default::default()
    };
    match &button.r#type {
        T::Url(b) => {
            info.kind = ButtonKind::Url;
            info.url = Some(b.url.clone());
        }
        T::UrlAuth(b) => {
            info.kind = ButtonKind::UrlAuth;
            info.url = Some(b.url.clone());
        }
        T::InputInlineButtonTypeUrlAuth(b) => {
            info.kind = ButtonKind::UrlAuth;
            info.url = Some(b.url.clone());
        }
        T::WebView(b) => {
            info.kind = ButtonKind::WebApp;
            info.url = Some(b.url.clone());
        }
        T::Callback(b) => {
            info.kind = ButtonKind::Callback;
            info.callback_data = Some(b.data.clone());
            info.requires_password = b.requires_password;
        }
        T::SwitchInline(b) => {
            info.kind = if b.same_peer {
                ButtonKind::SwitchInlineSamePeer
            } else {
                ButtonKind::SwitchInline
            };
            info.switch_inline_query = Some(b.query.clone());
        }
        T::UserProfile(b) => {
            info.kind = ButtonKind::UserProfile;
            info.user_id = Some(user_dialog_id(b.user_id));
        }
        T::InputInlineButtonTypeUserProfile(_) => {
            info.kind = ButtonKind::UserProfile;
        }
        T::Copy(b) => {
            info.kind = ButtonKind::CopyText;
            info.copy_text = Some(b.copy_text.clone());
        }
        T::Game => info.kind = ButtonKind::Game,
        T::Buy => info.kind = ButtonKind::Buy,
        T::Disabled => info.kind = ButtonKind::Disabled,
    }
    info
}

fn reply_button_of(button: &tl::types::KeyboardButton) -> ButtonInfo {
    use tl::enums::ButtonType as T;
    let mut info = ButtonInfo {
        text: button.text.clone(),
        kind: ButtonKind::Text,
        ..Default::default()
    };
    match &button.r#type {
        T::Default => {}
        T::RequestPhone => info.kind = ButtonKind::RequestPhone,
        T::RequestGeoLocation => info.kind = ButtonKind::RequestGeo,
        T::RequestPoll(_) => info.kind = ButtonKind::RequestPoll,
        T::RequestPeer(_) | T::InputButtonTypeRequestPeer(_) => info.kind = ButtonKind::RequestPeer,
        T::SimpleWebView(b) => {
            info.kind = ButtonKind::WebApp;
            info.url = Some(b.url.clone());
        }
    }
    info
}

/// Reply markup cru → teclado completo do modelo.
pub fn markup_of(markup: &tl::enums::ReplyMarkup) -> ReplyMarkupInfo {
    match markup {
        tl::enums::ReplyMarkup::ReplyInlineMarkup(m) => ReplyMarkupInfo {
            inline: true,
            rows: m
                .rows
                .iter()
                .map(|row| {
                    let tl::enums::KeyboardInlineButtonRow::Row(row) = row;
                    row.buttons
                        .iter()
                        .map(|b| {
                            let tl::enums::KeyboardInlineButton::Button(b) = b;
                            inline_button_of(b)
                        })
                        .collect()
                })
                .collect(),
            force_reply: m.force_reply,
            ..Default::default()
        },
        tl::enums::ReplyMarkup::ReplyKeyboardMarkup(m) => ReplyMarkupInfo {
            inline: false,
            rows: m
                .rows
                .iter()
                .map(|row| {
                    let tl::enums::KeyboardButtonRow::Row(row) = row;
                    row.buttons
                        .iter()
                        .map(|b| {
                            let tl::enums::KeyboardButton::Button(b) = b;
                            reply_button_of(b)
                        })
                        .collect()
                })
                .collect(),
            placeholder: m.placeholder.clone(),
            resize: m.resize,
            single_use: m.single_use,
            persistent: m.persistent,
            selective: m.selective,
            force_reply: m.force_reply,
            ..Default::default()
        },
        tl::enums::ReplyMarkup::ReplyKeyboardHide(m) => ReplyMarkupInfo {
            inline: false,
            hidden: true,
            selective: m.selective,
            ..Default::default()
        },
        tl::enums::ReplyMarkup::ReplyKeyboardForceReply(m) => ReplyMarkupInfo {
            inline: false,
            force_reply: true,
            single_use: m.single_use,
            selective: m.selective,
            placeholder: m.placeholder.clone(),
            ..Default::default()
        },
    }
}

/// Mensagem de serviço → tipo + texto pt-BR p/ pílula.
/// `actor` é o nome de quem fez a ação, quando conhecido.
pub fn service_of(action: &tl::enums::MessageAction, actor: Option<&str>) -> ServiceMessage {
    use tl::enums::MessageAction as A;
    let who = actor.unwrap_or("Alguém");
    let (kind, text) = match action {
        A::Empty => (ServiceKind::Other, String::new()),
        A::ChatCreate(a) => (
            ServiceKind::ChatCreated,
            format!("{who} criou o grupo \"{}\"", a.title),
        ),
        A::ChatEditTitle(a) => (
            ServiceKind::TitleChanged,
            format!("{who} mudou o nome para \"{}\"", a.title),
        ),
        A::ChatEditPhoto(_) => (
            ServiceKind::PhotoChanged,
            format!("{who} mudou a foto do grupo"),
        ),
        A::ChatDeletePhoto => (
            ServiceKind::PhotoRemoved,
            format!("{who} removeu a foto do grupo"),
        ),
        A::ChatAddUser(_) => (
            ServiceKind::MemberAdded,
            format!("{who} adicionou um membro"),
        ),
        A::ChatDeleteUser(_) => (
            ServiceKind::MemberRemoved,
            format!("{who} removeu um membro"),
        ),
        A::ChatJoinedByLink(_) => (
            ServiceKind::JoinedByLink,
            format!("{who} entrou pelo link de convite"),
        ),
        A::ChatJoinedByRequest => (
            ServiceKind::JoinedByRequest,
            format!("{who} entrou (pedido aprovado)"),
        ),
        A::ChannelCreate(a) => (
            ServiceKind::ChannelCreated,
            format!("Canal \"{}\" criado", a.title),
        ),
        A::ChatMigrateTo(_) => (
            ServiceKind::MigratedTo,
            "Grupo atualizado para supergrupo".to_string(),
        ),
        A::ChannelMigrateFrom(_) => (
            ServiceKind::MigratedFrom,
            "Grupo atualizado para supergrupo".to_string(),
        ),
        A::PinMessage => (ServiceKind::Pinned, format!("{who} fixou uma mensagem")),
        A::HistoryClear => (
            ServiceKind::HistoryCleared,
            format!("{who} limpou o histórico"),
        ),
        A::GameScore(a) => (
            ServiceKind::GameScore,
            format!("{who} fez {} pontos no jogo", a.score),
        ),
        A::PaymentSentMe(_) | A::PaymentSent(_) => {
            (ServiceKind::PaymentSent, "Pagamento enviado".to_string())
        }
        A::PhoneCall(a) => {
            let label = if a.video {
                "Chamada de vídeo"
            } else {
                "Chamada"
            };
            (ServiceKind::PhoneCall, label.to_string())
        }
        A::ScreenshotTaken => (
            ServiceKind::ScreenshotTaken,
            format!("{who} tirou uma captura de tela"),
        ),
        A::CustomAction(a) => (ServiceKind::Custom, a.message.clone()),
        A::BotAllowed(_) => (
            ServiceKind::BotAllowed,
            format!("{who} permitiu que o bot escreva"),
        ),
        A::ContactSignUp => (
            ServiceKind::ContactSignUp,
            format!("{who} entrou no Telegram"),
        ),
        A::GroupCall(a) => (
            ServiceKind::GroupCall,
            if a.duration.is_some() {
                "Chamada de grupo encerrada".to_string()
            } else {
                "Chamada de grupo iniciada".to_string()
            },
        ),
        A::GroupCallScheduled(_) => (
            ServiceKind::GroupCallScheduled,
            "Chamada de grupo agendada".to_string(),
        ),
        A::InviteToGroupCall(_) => (
            ServiceKind::InviteToGroupCall,
            format!("{who} convidou para a chamada de grupo"),
        ),
        A::SetMessagesTtl(a) => (
            ServiceKind::MessagesTtlChanged,
            if a.period > 0 {
                format!("{who} ativou mensagens autodestrutivas")
            } else {
                format!("{who} desativou mensagens autodestrutivas")
            },
        ),
        A::SetChatTheme(_) => (
            ServiceKind::ChatThemeChanged,
            format!("{who} mudou o tema da conversa"),
        ),
        A::TopicCreate(a) => (
            ServiceKind::TopicCreated,
            format!("{who} criou o tópico \"{}\"", a.title),
        ),
        A::TopicEdit(_) => (ServiceKind::TopicEdited, format!("{who} editou o tópico")),
        A::SetChatWallPaper(_) => (
            ServiceKind::WallPaperChanged,
            format!("{who} mudou o papel de parede"),
        ),
        A::GiftPremium(_) => (
            ServiceKind::GiftPremium,
            format!("{who} presenteou Telegram Premium"),
        ),
        A::GiftStars(_) | A::PrizeStars(_) => {
            (ServiceKind::GiftStars, format!("{who} presenteou Stars"))
        }
        A::StarGift(_) | A::StarGiftUnique(_) => {
            (ServiceKind::StarGift, format!("{who} enviou um presente"))
        }
        A::BoostApply(a) => (
            ServiceKind::BoostApplied,
            format!("{who} impulsionou o canal ({}x)", a.boosts),
        ),
        A::TodoCompletions(_) => (
            ServiceKind::TodoCompletions,
            format!("{who} atualizou o checklist"),
        ),
        A::TodoAppendTasks(_) => (
            ServiceKind::TodoAppendTasks,
            format!("{who} adicionou itens ao checklist"),
        ),
        A::PollAppendAnswer(_) | A::PollDeleteAnswer(_) => (
            ServiceKind::PollAnswerChanged,
            format!("{who} atualizou as opções da enquete"),
        ),
        A::ConferenceCall(_) => (ServiceKind::ConferenceCall, "Chamada em conferência".into()),
        _ => (ServiceKind::Other, "Mensagem de serviço".to_string()),
    };
    let mut out = ServiceMessage {
        kind,
        text,
        ..Default::default()
    };
    if let A::PhoneCall(a) = action {
        out.duration_secs = a.duration;
        out.video_call = a.video;
        out.call_missed = matches!(
            a.reason,
            Some(tl::enums::PhoneCallDiscardReason::Missed)
                | Some(tl::enums::PhoneCallDiscardReason::Busy)
        );
    }
    if let A::ConferenceCall(a) = action {
        out.duration_secs = a.duration;
        out.video_call = a.video;
        out.call_missed = a.missed;
    }
    out
}

/// Preenche todos os campos v2 de um `MessageItem` a partir da
/// mensagem crua. Não mexe nos campos antigos (texto/remetente/
/// label/sticker/poll/web_app), que quem chama já preencheu.
pub fn enrich_message_v2(item: &mut MessageItem, raw: &tl::enums::Message) {
    match raw {
        tl::enums::Message::Message(m) => {
            item.entities = m.entities.as_deref().map(entities_of).unwrap_or_default();
            item.sender_id = m.from_id.as_ref().map(peer_dialog_id);
            item.forwarded_from = m.fwd_from.as_ref().map(forward_of);
            item.via_bot_id = m.via_bot_id.map(user_dialog_id);
            item.grouped_id = m.grouped_id;
            item.forwards = m.forwards;
            item.edit_date = m.edit_date.map(i64::from);
            item.post_author = m.post_author.clone();
            item.post = m.post;
            item.silent = m.silent;
            item.mentioned = m.mentioned;
            item.media_unread = m.media_unread;
            item.ttl_period = m.ttl_period;
            item.effect_id = m.effect;
            item.paid_stars = m.paid_message_stars;
            item.restriction_reason = restriction_text(&m.restriction_reason);
            item.replies_count = m.replies.as_ref().map(|r| {
                let tl::enums::MessageReplies::Replies(r) = r;
                r.replies
            });
            if let Some(tl::enums::MessageReplyHeader::Header(h)) = &m.reply_to {
                {
                    item.quote_text = h.quote_text.clone();
                    item.quote_entities = h
                        .quote_entities
                        .as_deref()
                        .map(entities_of)
                        .unwrap_or_default();
                    if let Some(from) = &h.reply_from {
                        let fwd = forward_of(from);
                        item.reply_sender = fwd.sender_name;
                        item.reply_sender_id = fwd.sender_id;
                    }
                    // Mídia citada no header: thumb embutida já
                    // entra na bolha; sem embutida, `reply_has_thumb`
                    // faz a UI pedir o download assíncrono.
                    if let Some(reply_media) = &h.reply_media {
                        let info = media_of(reply_media);
                        if matches!(
                            info.kind,
                            MediaKind::Photo
                                | MediaKind::Video
                                | MediaKind::RoundVideo
                                | MediaKind::Gif
                                | MediaKind::Sticker
                                | MediaKind::Document
                                | MediaKind::WebPage
                        ) {
                            item.reply_has_thumb = true;
                            if item.reply_thumb.is_none() {
                                item.reply_thumb = info.thumbnail;
                            }
                        }
                    }
                }
            }
            if let Some(markup) = &m.reply_markup {
                item.reply_markup = Some(markup_of(markup));
            }
            if let Some(reactions) = &m.reactions {
                let (items, peers, can_see) = reactions_detailed(reactions);
                item.reactions = items;
                item.reaction_peers = peers;
                item.can_see_reaction_list = can_see;
            }
            if let Some(media) = &m.media {
                let info = media_of(media);
                if item.paid_stars.is_none() {
                    item.paid_stars = info.paid_stars;
                }
                item.media = Some(info);
                match media {
                    tl::enums::MessageMedia::WebPage(w) => {
                        item.webpage = webpage_of(&w.webpage);
                    }
                    tl::enums::MessageMedia::ToDo(t) => {
                        item.checklist = Some(checklist_of(&t.todo, t.completions.as_deref()));
                    }
                    _ => {}
                }
            }
        }
        tl::enums::Message::Service(m) => {
            item.sender_id = m.from_id.as_ref().map(peer_dialog_id);
            item.post = m.post;
            item.silent = m.silent;
            item.mentioned = m.mentioned;
            item.media_unread = m.media_unread;
            item.ttl_period = m.ttl_period;
            let mut service = service_of(&m.action, item.sender.as_deref());
            service.actor_id = item.sender_id.clone();
            if item.text.is_empty() {
                item.text = service.text.clone();
            }
            item.service = Some(service);
            if let Some(reactions) = &m.reactions {
                let (items, peers, can_see) = reactions_detailed(reactions);
                item.reactions = items;
                item.reaction_peers = peers;
                item.can_see_reaction_list = can_see;
            }
        }
        tl::enums::Message::Empty(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entity_text;

    fn bold(offset: i32, length: i32) -> tl::enums::MessageEntity {
        tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold { offset, length })
    }

    #[test]
    fn entidade_tl_modelo_e_volta() {
        let entities = entities_of(&[
            bold(0, 2),
            tl::enums::MessageEntity::TextUrl(tl::types::MessageEntityTextUrl {
                offset: 3,
                length: 4,
                url: "https://example.org".into(),
            }),
            tl::enums::MessageEntity::Spoiler(tl::types::MessageEntitySpoiler {
                offset: 8,
                length: 3,
            }),
            tl::enums::MessageEntity::CustomEmoji(tl::types::MessageEntityCustomEmoji {
                offset: 12,
                length: 2,
                document_id: 99,
            }),
            tl::enums::MessageEntity::Blockquote(tl::types::MessageEntityBlockquote {
                collapsed: true,
                offset: 15,
                length: 5,
            }),
        ]);
        assert_eq!(entities[0].kind, EntityKind::Bold);
        assert_eq!(entities[1].url.as_deref(), Some("https://example.org"));
        assert_eq!(entities[2].kind, EntityKind::Spoiler);
        assert_eq!(entities[3].document_id, Some(99));
        assert!(entities[4].collapsed);
        // Volta p/ TL (envio formatado).
        for entity in &entities {
            assert!(entity_to_tl(entity, None).is_some(), "{entity:?}");
        }
        // Menção por id sem peer resolvido não é enviável.
        let mention = MessageEntityItem {
            kind: EntityKind::MentionName,
            offset: 0,
            length: 3,
            user_id: Some("42".into()),
            ..Default::default()
        };
        assert!(entity_to_tl(&mention, None).is_none());
        assert!(entity_to_tl(
            &mention,
            Some(tl::enums::InputUser::User(tl::types::InputUser {
                user_id: 42,
                access_hash: 7,
            }))
        )
        .is_some());
        assert_eq!(entity_text("oi mundo", &entities[0]), Some("oi"));
    }

    #[test]
    fn midia_documento_voz_e_video() {
        let voice_doc = tl::types::Document {
            id: 10,
            access_hash: 1,
            file_reference: vec![],
            date: 0,
            mime_type: "audio/ogg".into(),
            size: 2048,
            thumbs: None,
            video_thumbs: None,
            dc_id: 2,
            attributes: vec![tl::enums::DocumentAttribute::Audio(
                tl::types::DocumentAttributeAudio {
                    voice: true,
                    duration: 7,
                    title: None,
                    performer: None,
                    waveform: Some(vec![1, 2, 3]),
                },
            )],
        };
        let media = tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: true,
            document: Some(tl::enums::Document::Document(voice_doc)),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        let info = media_of(&media);
        assert_eq!(info.kind, MediaKind::Voice);
        assert_eq!(info.duration_secs, Some(7.0));
        assert_eq!(info.waveform.as_deref(), Some(&[1, 2, 3][..]));
        assert_eq!(info.file_size, Some(2048));

        let video_doc = tl::types::Document {
            id: 11,
            access_hash: 1,
            file_reference: vec![],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 99_000,
            thumbs: Some(vec![tl::enums::PhotoSize::PhotoStrippedSize(
                tl::types::PhotoStrippedSize {
                    r#type: "i".into(),
                    // stripped válida: versão 1, altura 40, largura 40, scan
                    bytes: vec![1, 40, 40, 0x12, 0x34],
                },
            )]),
            video_thumbs: None,
            dc_id: 2,
            attributes: vec![
                tl::enums::DocumentAttribute::Video(tl::types::DocumentAttributeVideo {
                    round_message: true,
                    supports_streaming: true,
                    nosound: false,
                    duration: 12.5,
                    w: 240,
                    h: 240,
                    preload_prefix_size: None,
                    video_start_ts: None,
                    video_codec: None,
                }),
                tl::enums::DocumentAttribute::Filename(tl::types::DocumentAttributeFilename {
                    file_name: "round.mp4".into(),
                }),
            ],
        };
        let info = document_info(&video_doc, true, true, false);
        assert_eq!(info.kind, MediaKind::RoundVideo);
        assert_eq!(info.width, Some(240));
        assert_eq!(info.file_name.as_deref(), Some("round.mp4"));
        // Stripped entra expandida p/ JPEG (magic + EOI), nunca crua.
        let thumb = info.thumbnail.expect("thumb stripped expandida");
        assert_eq!(&thumb[..3], &[0xff, 0xd8, 0xff]);
        assert_eq!(&thumb[thumb.len() - 2..], &[0xff, 0xd9]);
        assert_eq!(thumb[164], 40);
        assert_eq!(thumb[166], 40);
        assert!(info.supports_streaming);
    }

    #[test]
    fn servico_e_botoes_e_checklist() {
        let service = service_of(&tl::enums::MessageAction::PinMessage, Some("Ana"));
        assert_eq!(service.kind, ServiceKind::Pinned);
        assert_eq!(service.text, "Ana fixou uma mensagem");

        let markup = tl::enums::ReplyMarkup::ReplyInlineMarkup(tl::types::ReplyInlineMarkup {
            force_reply: false,
            rows: vec![tl::enums::KeyboardInlineButtonRow::Row(
                tl::types::KeyboardInlineButtonRow {
                    buttons: vec![
                        tl::enums::KeyboardInlineButton::Button(tl::types::KeyboardInlineButton {
                            style: None,
                            text: "Sim".into(),
                            r#type: tl::enums::InlineButtonType::Callback(
                                tl::types::InlineButtonTypeCallback {
                                    requires_password: false,
                                    data: vec![1],
                                },
                            ),
                        }),
                        tl::enums::KeyboardInlineButton::Button(tl::types::KeyboardInlineButton {
                            style: None,
                            text: "Site".into(),
                            r#type: tl::enums::InlineButtonType::Url(
                                tl::types::InlineButtonTypeUrl {
                                    url: "https://example.org".into(),
                                },
                            ),
                        }),
                    ],
                },
            )],
        });
        let info = markup_of(&markup);
        assert!(info.inline);
        assert_eq!(info.rows[0][0].kind, ButtonKind::Callback);
        assert_eq!(info.rows[0][0].callback_data.as_deref(), Some(&[1][..]));
        assert_eq!(info.rows[0][1].kind, ButtonKind::Url);

        let todo = tl::enums::TodoList::List(tl::types::TodoList {
            others_can_append: true,
            others_can_complete: false,
            title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
                text: "lista".into(),
                entities: vec![],
            }),
            list: vec![tl::enums::TodoItem::Item(tl::types::TodoItem {
                id: 1,
                title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
                    text: "item".into(),
                    entities: vec![],
                }),
            })],
        });
        let completions = vec![tl::enums::TodoCompletion::Completion(
            tl::types::TodoCompletion {
                id: 1,
                completed_by: tl::enums::Peer::User(tl::types::PeerUser { user_id: 42 }),
                date: 123,
            },
        )];
        let checklist = checklist_of(&todo, Some(&completions));
        assert!(checklist.items[0].completed);
        assert_eq!(checklist.items[0].completed_by_id.as_deref(), Some("42"));
    }

    #[test]
    fn mute_e_presenca() {
        assert!(is_muted_until(Some(200), 100));
        assert!(!is_muted_until(Some(100), 100));
        assert!(!is_muted_until(None, 100));
        let (kind, seen, online) = last_seen_of(Some(&tl::enums::UserStatus::Offline(
            tl::types::UserStatusOffline { was_online: 555 },
        )));
        assert_eq!(kind, LastSeenKind::Offline);
        assert_eq!(seen, Some(555));
        assert!(!online);
    }
}

//! Superfície restante: enquetes, bots inline, tópicos, histórias,
//! comentários, privacidade, sessões, bloqueio, tradução, criar
//! grupo/canal, admin, agendar/silencioso e múltiplas contas.
//! TL cru via builders/parsers dos módulos `surface_*`.

use std::sync::mpsc::Sender;

use grammers_client::media::Downloadable;
use grammers_client::tl;
use grammers_client::Client;

use super::{lookup_peer, random_i64, send_err, Event, State};
use crate::accounts::{AccountProfile, AccountStore};
use crate::config::data_dir;
use crate::gif_search;
use crate::model::MessageItem;
use crate::surface_account::{
    self, AdminRights, BannedRights, InviteLinkDraft, InviteLinkItem, MemberItem,
    ParticipantFilter, PrivacyKeyKind, PrivacyRuleKind, PrivacySetting, SessionItem,
};
use crate::surface_polls::{self, ForumTopicItem, InlineResultsPage, PollDraft, StoriesPage};
use crate::surface_schedule::{self, ScheduledItem, SendOptions};

pub enum SurfaceCommand {
    VotePoll {
        chat_id: String,
        message_id: i32,
        options: Vec<Vec<u8>>,
    },
    CreatePoll {
        chat_id: String,
        draft: PollDraft,
    },
    InlineQuery {
        chat_id: String,
        bot_username: String,
        query: String,
        /// Paginação: vazio = 1ª página; depois o `next_offset`.
        offset: String,
    },
    InlineSend {
        chat_id: String,
        query_id: i64,
        result_id: String,
    },
    /// Thumb de um resultado inline (GIF): URL https do WebDocument
    /// ou documento já no Telegram (`query_id`+`result_id` casam com
    /// o Document guardado no core). Resposta: `GifThumb`/
    /// `GifThumbFailed` com a mesma `key`.
    LoadGifThumb {
        key: String,
        thumb_url: Option<String>,
        thumb_mime: Option<String>,
        query_id: i64,
        result_id: String,
    },
    LoadTopics {
        chat_id: String,
    },
    LoadTopicHistory {
        chat_id: String,
        topic_id: i32,
    },
    SendToTopic {
        chat_id: String,
        topic_id: i32,
        text: String,
        /// Responder a uma mensagem específica do tópico.
        reply_to_msg_id: Option<i32>,
    },
    LoadStories,
    /// Baixa a mídia (ou o pôster, `thumb=true`) de uma história
    /// p/ o cache local e emite `StoryMedia` com o caminho.
    LoadStoryMedia {
        peer_id: String,
        story_id: i32,
        thumb: bool,
        /// Extensão do cache (de `StoryItem::file_extension`).
        extension: String,
    },
    /// Marca a história como vista (readStories + increment views).
    MarkStorySeen {
        peer_id: String,
        story_id: i32,
    },
    LoadComments {
        chat_id: String,
        message_id: i32,
    },
    SendComment {
        chat_id: String,
        message_id: i32,
        text: String,
    },
    LoadPrivacy,
    SetPrivacy {
        key: PrivacyKeyKind,
        rule: PrivacyRuleKind,
    },
    LoadSessions,
    ResetSession {
        hash: String,
    },
    SetBlocked {
        chat_id: String,
        blocked: bool,
    },
    Translate {
        chat_id: String,
        message_id: i32,
        text: String,
        to_lang: String,
    },
    CreateChannel {
        title: String,
        about: String,
        megagroup: bool,
    },
    CreateGroup {
        title: String,
        usernames: Vec<String>,
    },
    LoadMembers {
        chat_id: String,
    },
    SetAdmin {
        chat_id: String,
        user_chat_id: String,
        admin: bool,
    },
    /// Permissões finas de admin (+ cargo personalizado).
    SetAdminRights {
        chat_id: String,
        user_chat_id: String,
        rights: AdminRights,
        rank: Option<String>,
    },
    /// Restrições granulares de um membro (0 em `until_date` =
    /// para sempre; tudo desligado = liberar/desbanir).
    SetBannedRights {
        chat_id: String,
        user_chat_id: String,
        rights: BannedRights,
        until_date: i32,
    },
    /// Permissões padrão de todos os membros do grupo/canal.
    SetDefaultBannedRights {
        chat_id: String,
        rights: BannedRights,
    },
    CreateInviteLink {
        chat_id: String,
        draft: InviteLinkDraft,
    },
    LoadInviteLinks {
        chat_id: String,
    },
    /// Editar link; `revoked=true` revoga.
    EditInviteLink {
        chat_id: String,
        link: String,
        draft: InviteLinkDraft,
        revoked: bool,
    },
    DeleteInviteLink {
        chat_id: String,
        link: String,
    },
    KickMember {
        chat_id: String,
        user_chat_id: String,
    },
    InviteMember {
        chat_id: String,
        username: String,
    },
    SendScheduled {
        chat_id: String,
        text: String,
        schedule_date: Option<i64>,
        silent: bool,
    },
    LoadScheduled {
        chat_id: String,
    },
    DeleteScheduled {
        chat_id: String,
        message_ids: Vec<i32>,
    },
    /// Disparar agora mensagens da fila de agendadas.
    SendScheduledNow {
        chat_id: String,
        message_ids: Vec<i32>,
    },
    ListAccounts,
    AddAccount {
        label: String,
    },
    SwitchAccount {
        id: String,
    },
    RemoveAccount {
        id: String,
    },
}

#[derive(Debug)]
pub enum SurfaceEvent {
    InlineResults {
        chat_id: String,
        bot_username: String,
        query: String,
        /// Offset pedido (vazio = 1ª página, senão append).
        offset: String,
        page: InlineResultsPage,
    },
    /// Thumb de GIF em cache local, pronta p/ textura.
    GifThumb {
        key: String,
        path: String,
    },
    GifThumbFailed {
        key: String,
        message: String,
    },
    Topics {
        chat_id: String,
        topics: Vec<ForumTopicItem>,
    },
    TopicHistory {
        chat_id: String,
        topic_id: i32,
        messages: Vec<MessageItem>,
    },
    Stories(StoriesPage),
    /// Arquivo local da mídia/pôster de uma história (player).
    StoryMedia {
        peer_id: String,
        story_id: i32,
        path: String,
        thumb: bool,
    },
    InviteLinks {
        chat_id: String,
        links: Vec<InviteLinkItem>,
    },
    /// Link criado/editado (a UI insere/atualiza na lista).
    InviteLink {
        chat_id: String,
        link: InviteLinkItem,
    },
    Comments {
        chat_id: String,
        message_id: i32,
        messages: Vec<MessageItem>,
    },
    Privacy(Vec<PrivacySetting>),
    Sessions(Vec<SessionItem>),
    Blocked {
        chat_id: String,
        blocked: bool,
    },
    Translated {
        chat_id: String,
        message_id: i32,
        text: String,
    },
    Created {
        title: String,
    },
    Members {
        chat_id: String,
        members: Vec<MemberItem>,
    },
    Scheduled {
        chat_id: String,
        items: Vec<ScheduledItem>,
    },
    Accounts {
        accounts: Vec<AccountProfile>,
        active_id: Option<String>,
    },
    /// Conta ativa trocou: a UI deve reconectar (Connect) para usar
    /// a sessão da nova conta (login se for conta nova).
    AccountSwitched {
        id: String,
    },
    Done(String),
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn emit(evt_tx: &Sender<Event>, ev: SurfaceEvent) {
    let _ = evt_tx.send(Event::Surface(ev));
}

/// Downloadable da thumb de um Document (tipo de thumb escolhido).
struct DocThumbDownload<'a> {
    doc: &'a tl::types::Document,
    thumb_size: String,
}

impl Downloadable for DocThumbDownload<'_> {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(
            tl::types::InputDocumentFileLocation {
                id: self.doc.id,
                access_hash: self.doc.access_hash,
                file_reference: self.doc.file_reference.clone(),
                thumb_size: self.thumb_size.clone(),
            }
            .into(),
        )
    }

    fn size(&self) -> Option<usize> {
        None
    }

    fn dc_id(&self) -> Option<i32> {
        Some(self.doc.dc_id)
    }
}

/// Melhor tipo de thumb do documento p/ grade (~160-320px): a maior
/// que não passa de 320 de largura, senão a menor disponível.
fn best_thumb_type(doc: &tl::types::Document) -> Option<String> {
    let mut sizes: Vec<(i32, String)> = doc
        .thumbs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|thumb| match thumb {
            tl::enums::PhotoSize::Size(s) => Some((s.w, s.r#type.clone())),
            tl::enums::PhotoSize::Progressive(s) => Some((s.w, s.r#type.clone())),
            tl::enums::PhotoSize::PhotoCachedSize(s) => Some((s.w, s.r#type.clone())),
            _ => None,
        })
        .collect();
    sizes.sort();
    sizes
        .iter()
        .rev()
        .find(|(w, _)| *w <= 320)
        .or_else(|| sizes.first())
        .map(|(_, t)| t.clone())
}

/// Thumb de GIF: cache em disco primeiro; depois https do
/// WebDocument (fora da thread do service, com teto) ou MTProto do
/// documento guardado. Sempre responde GifThumb/GifThumbFailed.
#[allow(clippy::too_many_arguments)]
async fn load_gif_thumb(
    doc: Option<tl::types::Document>,
    client: &Client,
    key: String,
    thumb_url: Option<String>,
    thumb_mime: Option<String>,
    evt_tx: &Sender<Event>,
) {
    let dir = data_dir().join("gif-thumbs");
    let failed = |evt_tx: &Sender<Event>, message: String| {
        emit(
            evt_tx,
            SurfaceEvent::GifThumbFailed {
                key: key.clone(),
                message,
            },
        );
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        failed(evt_tx, format!("pasta de thumbs: {e}"));
        return;
    }
    if let Some(url) = thumb_url.as_deref().filter(|u| !u.is_empty()) {
        if let Some(path) = gif_search::thumb_cached(&dir, url) {
            emit(
                evt_tx,
                SurfaceEvent::GifThumb {
                    key,
                    path: path.to_string_lossy().into_owned(),
                },
            );
            return;
        }
        let url_owned = url.to_string();
        let fetched =
            tokio::task::spawn_blocking(move || gif_search::fetch_thumb(&url_owned)).await;
        match fetched {
            Ok(Ok(bytes)) => {
                let path = gif_search::thumb_cache_path(&dir, url, thumb_mime.as_deref());
                match std::fs::write(&path, &bytes) {
                    Ok(()) => {
                        gif_search::prune_thumb_cache(
                            &dir,
                            gif_search::GIF_CACHE_MAX_FILES,
                            gif_search::GIF_CACHE_MAX_BYTES,
                        );
                        emit(
                            evt_tx,
                            SurfaceEvent::GifThumb {
                                key,
                                path: path.to_string_lossy().into_owned(),
                            },
                        );
                    }
                    Err(e) => failed(evt_tx, format!("gravar thumb: {e}")),
                }
            }
            Ok(Err(e)) => failed(evt_tx, e),
            Err(e) => failed(evt_tx, format!("baixar thumb: {e}")),
        }
        return;
    }
    // Sem URL: documento já no Telegram.
    let Some(doc) = doc else {
        failed(evt_tx, "thumb indisponível p/ este GIF".into());
        return;
    };
    let Some(thumb_type) = best_thumb_type(&doc) else {
        failed(evt_tx, "GIF sem thumb no servidor".into());
        return;
    };
    let path = dir.join(format!("doc-{}-{thumb_type}.jpg", doc.id));
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
        emit(
            evt_tx,
            SurfaceEvent::GifThumb {
                key,
                path: path.to_string_lossy().into_owned(),
            },
        );
        return;
    }
    let download = DocThumbDownload {
        doc: &doc,
        thumb_size: thumb_type,
    };
    match client.download_media(&download, &path).await {
        Ok(()) => {
            gif_search::prune_thumb_cache(
                &dir,
                gif_search::GIF_CACHE_MAX_FILES,
                gif_search::GIF_CACHE_MAX_BYTES,
            );
            emit(
                evt_tx,
                SurfaceEvent::GifThumb {
                    key,
                    path: path.to_string_lossy().into_owned(),
                },
            );
        }
        Err(e) => failed(evt_tx, format!("baixar thumb: {e}")),
    }
}

#[allow(private_interfaces)]
pub(crate) async fn handle_surface(
    state: &mut State,
    client: &Client,
    cmd: SurfaceCommand,
    evt_tx: &Sender<Event>,
) {
    match cmd {
        SurfaceCommand::VotePoll {
            chat_id,
            message_id,
            options,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = surface_polls::build_send_vote(
                tl::enums::InputPeer::from(peer),
                message_id,
                options,
            );
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("voto registrado".into())),
                Err(e) => send_err(evt_tx, format!("votar: {e}")),
            }
        }
        SurfaceCommand::CreatePoll { chat_id, draft } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let media = match surface_polls::build_input_media_poll(&draft) {
                Ok(m) => m,
                Err(e) => {
                    send_err(evt_tx, format!("enquete inválida: {e}"));
                    return;
                }
            };
            let req = tl::functions::messages::SendMedia {
                silent: false,
                background: false,
                clear_draft: false,
                noforwards: false,
                update_stickersets_order: false,
                invert_media: false,
                allow_paid_floodskip: false,
                peer: tl::enums::InputPeer::from(peer),
                reply_to: None,
                media,
                message: String::new(),
                random_id: random_i64(),
                reply_markup: None,
                entities: None,
                schedule_date: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                allow_paid_stars: None,
                suggested_post: None,
                schedule_repeat_period: None,
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("enquete criada".into())),
                Err(e) => send_err(evt_tx, format!("criar enquete: {e}")),
            }
        }
        SurfaceCommand::InlineQuery {
            chat_id,
            bot_username,
            query,
            offset,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let bot_name = bot_username.trim().trim_start_matches('@').to_string();
            // Bot resolvido uma vez por sessão (@gif busca a cada
            // debounce/página; resolve_username toda vez é desperdício
            // e risco de flood).
            let bot_ref = match state.inline_bots.get(&bot_name).copied() {
                Some(bot_ref) => bot_ref,
                None => {
                    let bot_peer = match client.resolve_username(&bot_name).await {
                        Ok(Some(p)) => p,
                        Ok(None) => {
                            send_err(evt_tx, format!("@{bot_name} não encontrado"));
                            return;
                        }
                        Err(e) => {
                            send_err(evt_tx, format!("buscar bot: {e}"));
                            return;
                        }
                    };
                    let Ok(Some(bot_ref)) = bot_peer.to_ref().await else {
                        send_err(evt_tx, "bot sem referência utilizável".into());
                        return;
                    };
                    state.inline_bots.insert(bot_name.clone(), bot_ref);
                    bot_ref
                }
            };
            let req = surface_polls::build_get_inline_bot_results(
                tl::enums::InputUser::from(&bot_ref),
                tl::enums::InputPeer::from(peer),
                query.clone(),
                offset.clone(),
            );
            match client.invoke(&req).await {
                Ok(results) => {
                    let page = surface_polls::inline_results_page(&results);
                    // Documentos crus p/ thumb MTProto (teto simples).
                    if state.inline_docs.len() > 500 {
                        state.inline_docs.clear();
                    }
                    for (result_id, doc) in surface_polls::inline_media_documents(&results) {
                        state.inline_docs.insert((page.query_id, result_id), doc);
                    }
                    emit(
                        evt_tx,
                        SurfaceEvent::InlineResults {
                            chat_id,
                            bot_username: bot_name,
                            query,
                            offset,
                            page,
                        },
                    );
                }
                Err(e) => send_err(evt_tx, format!("bot inline: {e}")),
            }
        }
        SurfaceCommand::InlineSend {
            chat_id,
            query_id,
            result_id,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = surface_polls::build_send_inline_bot_result(
                tl::enums::InputPeer::from(peer),
                query_id,
                result_id,
                random_i64(),
            );
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    SurfaceEvent::Done("resultado inline enviado".into()),
                ),
                Err(e) => send_err(evt_tx, format!("enviar inline: {e}")),
            }
        }
        SurfaceCommand::LoadGifThumb {
            key,
            thumb_url,
            thumb_mime,
            query_id,
            result_id,
        } => {
            // Task separada: baixar 50 thumbs não pode travar o
            // loop de comandos/updates do service.
            let doc = state
                .inline_docs
                .get(&(query_id, result_id.clone()))
                .cloned();
            let client = client.clone();
            let evt_tx = evt_tx.clone();
            tokio::spawn(async move {
                load_gif_thumb(doc, &client, key, thumb_url, thumb_mime, &evt_tx).await;
            });
        }
        SurfaceCommand::LoadTopics { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req =
                surface_polls::build_get_forum_topics_first(tl::enums::InputPeer::from(peer), 100);
            match client.invoke(&req).await {
                Ok(topics) => emit(
                    evt_tx,
                    SurfaceEvent::Topics {
                        chat_id,
                        topics: surface_polls::parse_forum_topics(&topics),
                    },
                ),
                Err(e) => send_err(evt_tx, format!("tópicos: {e}")),
            }
        }
        SurfaceCommand::LoadTopicHistory { chat_id, topic_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = tl::functions::messages::GetReplies {
                peer: tl::enums::InputPeer::from(peer),
                msg_id: topic_id,
                offset_id: 0,
                offset_date: 0,
                add_offset: 0,
                limit: 80,
                max_id: 0,
                min_id: 0,
                hash: 0,
            };
            match client.invoke(&req).await {
                Ok(messages) => emit(
                    evt_tx,
                    SurfaceEvent::TopicHistory {
                        chat_id,
                        topic_id,
                        messages: surface_polls::replies_items(&messages),
                    },
                ),
                Err(e) => send_err(evt_tx, format!("histórico do tópico: {e}")),
            }
        }
        SurfaceCommand::SendToTopic {
            chat_id,
            topic_id,
            text,
            reply_to_msg_id,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_polls::build_send_to_topic(
                tl::enums::InputPeer::from(peer),
                topic_id,
                &text,
                random_i64(),
                reply_to_msg_id,
                false,
                None,
            ) {
                Ok(req) => req,
                Err(e) => {
                    send_err(evt_tx, format!("enviar no tópico: {e}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(_) => {
                    emit(evt_tx, SurfaceEvent::Done("enviado no tópico".into()));
                    // Recarrega o tópico p/ a mensagem aparecer.
                    let history = tl::functions::messages::GetReplies {
                        peer: tl::enums::InputPeer::from(peer),
                        msg_id: topic_id,
                        offset_id: 0,
                        offset_date: 0,
                        add_offset: 0,
                        limit: 80,
                        max_id: 0,
                        min_id: 0,
                        hash: 0,
                    };
                    if let Ok(messages) = client.invoke(&history).await {
                        emit(
                            evt_tx,
                            SurfaceEvent::TopicHistory {
                                chat_id,
                                topic_id,
                                messages: surface_polls::replies_items(&messages),
                            },
                        );
                    }
                }
                Err(e) => send_err(evt_tx, format!("enviar no tópico: {e}")),
            }
        }
        SurfaceCommand::LoadStories => {
            let req = surface_polls::build_get_all_stories_first();
            match client.invoke(&req).await {
                Ok(all) => {
                    for (key, media) in surface_polls::story_raw_media(&all) {
                        state.story_media.insert(key, media);
                    }
                    for (peer_id, input) in surface_polls::story_input_peers(&all) {
                        state.story_peers.insert(peer_id, input);
                    }
                    emit(
                        evt_tx,
                        SurfaceEvent::Stories(surface_polls::stories_page(&all)),
                    );
                }
                Err(e) => send_err(evt_tx, format!("histórias: {e}")),
            }
        }
        SurfaceCommand::LoadStoryMedia {
            peer_id,
            story_id,
            thumb,
            extension,
        } => {
            load_story_media(state, client, peer_id, story_id, thumb, &extension, evt_tx).await;
        }
        SurfaceCommand::MarkStorySeen { peer_id, story_id } => {
            let Some(peer) = state.story_peers.get(&peer_id).cloned() else {
                return;
            };
            let _ = client
                .invoke(&surface_polls::build_read_stories(peer.clone(), story_id))
                .await;
            let _ = client
                .invoke(&surface_polls::build_increment_story_views(
                    peer,
                    vec![story_id],
                ))
                .await;
        }
        SurfaceCommand::LoadComments {
            chat_id,
            message_id,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = surface_polls::build_get_replies(
                tl::enums::InputPeer::from(peer),
                message_id,
                0,
                80,
            );
            match client.invoke(&req).await {
                Ok(messages) => emit(
                    evt_tx,
                    SurfaceEvent::Comments {
                        chat_id,
                        message_id,
                        messages: surface_polls::replies_items(&messages),
                    },
                ),
                Err(e) => send_err(evt_tx, format!("comentários: {e}")),
            }
        }
        SurfaceCommand::SendComment {
            chat_id,
            message_id,
            text,
        } => {
            send_reply(state, client, chat_id, message_id, text, evt_tx, "comentar").await;
        }
        SurfaceCommand::LoadPrivacy => {
            let keys = [
                PrivacyKeyKind::Photo,
                PrivacyKeyKind::Online,
                PrivacyKeyKind::Phone,
                PrivacyKeyKind::Forward,
                PrivacyKeyKind::Calls,
                PrivacyKeyKind::Groups,
            ];
            let mut out = Vec::new();
            for key in keys {
                match client
                    .invoke(&surface_account::get_privacy_request(key))
                    .await
                {
                    Ok(rules) => {
                        if let Some(setting) = surface_account::parse_privacy_rules(key, &rules) {
                            out.push(setting);
                        }
                    }
                    Err(e) => {
                        send_err(evt_tx, format!("privacidade: {e}"));
                        return;
                    }
                }
            }
            emit(evt_tx, SurfaceEvent::Privacy(out));
        }
        SurfaceCommand::SetPrivacy { key, rule } => {
            match client
                .invoke(&surface_account::set_privacy_request(key, rule))
                .await
            {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("privacidade atualizada".into())),
                Err(e) => send_err(evt_tx, format!("privacidade: {e}")),
            }
        }
        SurfaceCommand::LoadSessions => {
            match client
                .invoke(&surface_account::get_authorizations_request())
                .await
            {
                Ok(raw) => emit(
                    evt_tx,
                    SurfaceEvent::Sessions(surface_account::parse_authorizations(&raw)),
                ),
                Err(e) => send_err(evt_tx, format!("sessões: {e}")),
            }
        }
        SurfaceCommand::ResetSession { hash } => {
            let Some(req) = surface_account::reset_authorization_request_str(&hash) else {
                send_err(evt_tx, "hash de sessão inválido".into());
                return;
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("sessão encerrada".into())),
                Err(e) => send_err(evt_tx, format!("encerrar sessão: {e}")),
            }
        }
        SurfaceCommand::SetBlocked { chat_id, blocked } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let input = tl::enums::InputPeer::from(peer);
            let result = if blocked {
                client
                    .invoke(&surface_account::block_request(input))
                    .await
                    .map(|_| ())
            } else {
                client
                    .invoke(&surface_account::unblock_request(input))
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) => emit(evt_tx, SurfaceEvent::Blocked { chat_id, blocked }),
                Err(e) => send_err(evt_tx, format!("bloqueio: {e}")),
            }
        }
        SurfaceCommand::Translate {
            chat_id,
            message_id,
            text,
            to_lang,
        } => {
            let Some(req) = surface_account::translate_text_request(&text, &to_lang) else {
                send_err(evt_tx, "idioma de tradução inválido".into());
                return;
            };
            match client.invoke(&req).await {
                Ok(raw) => {
                    let translated =
                        surface_account::parse_translated_first(&raw).unwrap_or_default();
                    emit(
                        evt_tx,
                        SurfaceEvent::Translated {
                            chat_id,
                            message_id,
                            text: translated,
                        },
                    );
                }
                Err(e) => send_err(evt_tx, format!("traduzir: {e}")),
            }
        }
        SurfaceCommand::CreateChannel {
            title,
            about,
            megagroup,
        } => {
            let Some(req) = surface_account::create_channel_request(&title, &about, megagroup)
            else {
                send_err(evt_tx, "título inválido".into());
                return;
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Created { title }),
                Err(e) => send_err(evt_tx, format!("criar canal/grupo: {e}")),
            }
        }
        SurfaceCommand::CreateGroup { title, usernames } => {
            let mut users = Vec::new();
            for name in &usernames {
                let name = name.trim().trim_start_matches('@');
                if name.is_empty() {
                    continue;
                }
                match client.resolve_username(name).await {
                    Ok(Some(p)) => {
                        if let Ok(Some(r)) = p.to_ref().await {
                            users.push(tl::enums::InputUser::from(&r));
                        }
                    }
                    _ => {
                        send_err(evt_tx, format!("@{name} não encontrado"));
                        return;
                    }
                }
            }
            let Some(req) = surface_account::create_chat_request(&title, users) else {
                send_err(
                    evt_tx,
                    "grupo precisa de título e ao menos um membro".into(),
                );
                return;
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Created { title }),
                Err(e) => send_err(evt_tx, format!("criar grupo: {e}")),
            }
        }
        SurfaceCommand::LoadMembers { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let channel = tl::enums::InputChannel::from(peer);
            let req = surface_account::get_participants_request(
                channel,
                ParticipantFilter::Recent,
                "",
                0,
                100,
            );
            match client.invoke(&req).await {
                Ok(raw) => emit(
                    evt_tx,
                    SurfaceEvent::Members {
                        chat_id,
                        members: surface_account::parse_channel_participants(&raw)
                            .map(|page| page.members)
                            .unwrap_or_default(),
                    },
                ),
                Err(e) => send_err(evt_tx, format!("membros: {e}")),
            }
        }
        SurfaceCommand::SetAdmin {
            chat_id,
            user_chat_id,
            admin,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let Some(user) = lookup_peer(state, &user_chat_id, evt_tx) else {
                return;
            };
            let rights = if admin {
                AdminRights::full()
            } else {
                AdminRights::default()
            };
            let req = surface_account::edit_admin_request(
                tl::enums::InputChannel::from(peer),
                tl::enums::InputUser::from(&user),
                rights,
                None,
            );
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("admin atualizado".into())),
                Err(e) => send_err(evt_tx, format!("admin: {e}")),
            }
        }
        SurfaceCommand::KickMember {
            chat_id,
            user_chat_id,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let Some(user) = lookup_peer(state, &user_chat_id, evt_tx) else {
                return;
            };
            let reqs = surface_account::kick_requests(
                tl::enums::InputChannel::from(peer),
                tl::enums::InputPeer::from(user),
            );
            for req in &reqs {
                if let Err(e) = client.invoke(req).await {
                    send_err(evt_tx, format!("remover membro: {e}"));
                    return;
                }
            }
            emit(evt_tx, SurfaceEvent::Done("membro removido".into()));
        }
        SurfaceCommand::InviteMember { chat_id, username } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let name = username.trim().trim_start_matches('@');
            let user_peer = match client.resolve_username(name).await {
                Ok(Some(p)) => p,
                _ => {
                    send_err(evt_tx, format!("@{name} não encontrado"));
                    return;
                }
            };
            let Ok(Some(user_ref)) = user_peer.to_ref().await else {
                send_err(evt_tx, "usuário sem referência utilizável".into());
                return;
            };
            let Some(req) = surface_account::invite_to_channel_request(
                tl::enums::InputChannel::from(peer),
                vec![tl::enums::InputUser::from(&user_ref)],
            ) else {
                send_err(evt_tx, "convite inválido".into());
                return;
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("convite enviado".into())),
                Err(e) => send_err(evt_tx, format!("convidar: {e}")),
            }
        }
        SurfaceCommand::SendScheduled {
            chat_id,
            text,
            schedule_date,
            silent,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let options = SendOptions {
                silent,
                schedule_date,
                ..SendOptions::default()
            };
            let req = match surface_schedule::build_send_message(
                tl::enums::InputPeer::from(peer),
                &text,
                random_i64(),
                &options,
                now_unix(),
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("agendar: {e:?}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    SurfaceEvent::Done(if schedule_date.is_some() {
                        "mensagem agendada".into()
                    } else {
                        "mensagem enviada".into()
                    }),
                ),
                Err(e) => send_err(evt_tx, format!("enviar/agendar: {e}")),
            }
        }
        SurfaceCommand::LoadScheduled { chat_id } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req =
                surface_schedule::build_get_scheduled_history(tl::enums::InputPeer::from(peer));
            match client.invoke(&req).await {
                Ok(raw) => emit(
                    evt_tx,
                    SurfaceEvent::Scheduled {
                        chat_id,
                        items: surface_schedule::parse_scheduled_messages(&raw),
                    },
                ),
                Err(e) => send_err(evt_tx, format!("agendadas: {e}")),
            }
        }
        SurfaceCommand::DeleteScheduled {
            chat_id,
            message_ids,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_schedule::build_delete_scheduled_messages(
                tl::enums::InputPeer::from(peer),
                &message_ids,
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("apagar agendada: {e:?}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("agendada apagada".into())),
                Err(e) => send_err(evt_tx, format!("apagar agendada: {e}")),
            }
        }
        SurfaceCommand::SendScheduledNow {
            chat_id,
            message_ids,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_schedule::build_send_scheduled_messages(
                tl::enums::InputPeer::from(peer),
                &message_ids,
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("enviar agendada agora: {e}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("agendada enviada agora".into())),
                Err(e) => send_err(evt_tx, format!("enviar agendada agora: {e}")),
            }
        }
        SurfaceCommand::SetAdminRights {
            chat_id,
            user_chat_id,
            rights,
            rank,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let Some(user) = lookup_peer(state, &user_chat_id, evt_tx) else {
                return;
            };
            let req = surface_account::edit_admin_request(
                tl::enums::InputChannel::from(peer),
                tl::enums::InputUser::from(&user),
                rights,
                rank.as_deref(),
            );
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    SurfaceEvent::Done("permissões de admin salvas".into()),
                ),
                Err(e) => send_err(evt_tx, format!("permissões de admin: {e}")),
            }
        }
        SurfaceCommand::SetBannedRights {
            chat_id,
            user_chat_id,
            rights,
            until_date,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let Some(user) = lookup_peer(state, &user_chat_id, evt_tx) else {
                return;
            };
            let req = surface_account::edit_banned_request(
                tl::enums::InputChannel::from(peer),
                tl::enums::InputPeer::from(user),
                rights,
                until_date,
            );
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("restrições salvas".into())),
                Err(e) => send_err(evt_tx, format!("restrições: {e}")),
            }
        }
        SurfaceCommand::SetDefaultBannedRights { chat_id, rights } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = surface_account::edit_default_banned_rights_request(
                tl::enums::InputPeer::from(peer),
                rights,
            );
            match client.invoke(&req).await {
                Ok(_) => emit(
                    evt_tx,
                    SurfaceEvent::Done("permissões padrão salvas".into()),
                ),
                Err(e) => send_err(evt_tx, format!("permissões padrão: {e}")),
            }
        }
        SurfaceCommand::CreateInviteLink { chat_id, draft } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_account::export_chat_invite_request(
                tl::enums::InputPeer::from(peer),
                &draft,
                now_unix(),
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("criar link: {e}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(raw) => match surface_account::parse_created_chat_invite(&raw) {
                    Some(link) => emit(evt_tx, SurfaceEvent::InviteLink { chat_id, link }),
                    None => emit(evt_tx, SurfaceEvent::Done("link criado".into())),
                },
                Err(e) => send_err(evt_tx, format!("criar link: {e}")),
            }
        }
        SurfaceCommand::LoadInviteLinks { chat_id } => {
            load_invite_links(state, client, chat_id, evt_tx).await;
        }
        SurfaceCommand::EditInviteLink {
            chat_id,
            link,
            draft,
            revoked,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_account::edit_exported_chat_invite_request(
                tl::enums::InputPeer::from(peer),
                &link,
                &draft,
                revoked,
                now_unix(),
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("editar link: {e}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(raw) => match surface_account::parse_exported_chat_invite(&raw) {
                    Some(link) => emit(evt_tx, SurfaceEvent::InviteLink { chat_id, link }),
                    None => emit(
                        evt_tx,
                        SurfaceEvent::Done(if revoked {
                            "link revogado".into()
                        } else {
                            "link editado".into()
                        }),
                    ),
                },
                Err(e) => send_err(evt_tx, format!("editar link: {e}")),
            }
        }
        SurfaceCommand::DeleteInviteLink { chat_id, link } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let req = match surface_account::delete_exported_chat_invite_request(
                tl::enums::InputPeer::from(peer),
                &link,
            ) {
                Ok(r) => r,
                Err(e) => {
                    send_err(evt_tx, format!("apagar link: {e}"));
                    return;
                }
            };
            match client.invoke(&req).await {
                Ok(_) => emit(evt_tx, SurfaceEvent::Done("link apagado".into())),
                Err(e) => send_err(evt_tx, format!("apagar link: {e}")),
            }
        }
        SurfaceCommand::ListAccounts => emit_accounts(evt_tx),
        SurfaceCommand::AddAccount { label } => {
            match AccountStore::open_default().and_then(|mut store| {
                let profile = store.add(&label, None)?;
                store.set_active(&profile.id)?;
                Ok(profile)
            }) {
                Ok(profile) => {
                    emit_accounts(evt_tx);
                    emit(evt_tx, SurfaceEvent::AccountSwitched { id: profile.id });
                }
                Err(e) => send_err(evt_tx, format!("contas: {e}")),
            }
        }
        SurfaceCommand::SwitchAccount { id } => {
            match AccountStore::open_default().and_then(|mut store| store.set_active(&id)) {
                Ok(()) => {
                    emit_accounts(evt_tx);
                    emit(evt_tx, SurfaceEvent::AccountSwitched { id });
                }
                Err(e) => send_err(evt_tx, format!("contas: {e}")),
            }
        }
        SurfaceCommand::RemoveAccount { id } => {
            match AccountStore::open_default().and_then(|mut store| store.remove(&id, true)) {
                Ok(_) => emit_accounts(evt_tx),
                Err(e) => send_err(evt_tx, format!("contas: {e}")),
            }
        }
    }
}

fn emit_accounts(evt_tx: &Sender<Event>) {
    match AccountStore::open_default() {
        Ok(store) => emit(
            evt_tx,
            SurfaceEvent::Accounts {
                accounts: store.accounts().to_vec(),
                active_id: store.active_id().map(str::to_string),
            },
        ),
        Err(e) => send_err(evt_tx, format!("contas: {e}")),
    }
}

/// Downloadable a partir da localização crua da história.
struct StoryDownload(tl::enums::InputFileLocation);

impl Downloadable for StoryDownload {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.0.clone())
    }
}

/// Baixa mídia/pôster da história p/ `data_dir/stories/` (cache por
/// peer+id; arquivo já baixado emite direto).
async fn load_story_media(
    state: &State,
    client: &Client,
    peer_id: String,
    story_id: i32,
    thumb: bool,
    extension: &str,
    evt_tx: &Sender<Event>,
) {
    // peer_id/extension viram nome de arquivo: só o esperado.
    if peer_id.is_empty()
        || !peer_id.chars().all(|c| c.is_ascii_digit() || c == '-')
        || extension.is_empty()
        || !extension.chars().all(|c| c.is_ascii_alphanumeric())
    {
        send_err(evt_tx, "história inválida".into());
        return;
    }
    let ext = if thumb { "jpg" } else { extension };
    let suffix = if thumb { "-poster" } else { "" };
    let path = data_dir()
        .join("stories")
        .join(format!("{peer_id}-{story_id}{suffix}.{ext}"));
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 0 {
        emit(
            evt_tx,
            SurfaceEvent::StoryMedia {
                peer_id,
                story_id,
                path: path.to_string_lossy().into_owned(),
                thumb,
            },
        );
        return;
    }
    let Some(media) = state.story_media.get(&(peer_id.clone(), story_id)) else {
        send_err(
            evt_tx,
            "história desconhecida: recarregue as histórias".into(),
        );
        return;
    };
    let Some(location) = surface_polls::story_download_location(media, thumb) else {
        send_err(evt_tx, "história sem mídia baixável".into());
        return;
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            send_err(evt_tx, format!("pasta de histórias: {e}"));
            return;
        }
    }
    match client.download_media(&StoryDownload(location), &path).await {
        Ok(()) => emit(
            evt_tx,
            SurfaceEvent::StoryMedia {
                peer_id,
                story_id,
                path: path.to_string_lossy().into_owned(),
                thumb,
            },
        ),
        Err(e) => send_err(evt_tx, format!("baixar história: {e}")),
    }
}

/// Lista os links de convite de TODOS os admins: a API é por admin,
/// então busca os admins (com access_hash) e junta as listas,
/// deduplicando pelo link. Teto de 20 admins consultados.
async fn load_invite_links(
    state: &State,
    client: &Client,
    chat_id: String,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        return;
    };
    let input_peer = tl::enums::InputPeer::from(peer);
    // Nós mesmos primeiro (funciona mesmo sem listar admins).
    let mut admins: Vec<tl::enums::InputUser> = vec![tl::enums::InputUser::UserSelf];
    let participants_req = surface_account::get_participants_request(
        tl::enums::InputChannel::from(peer),
        ParticipantFilter::Admins,
        "",
        0,
        100,
    );
    if let Ok(tl::enums::channels::ChannelParticipants::Participants(page)) =
        client.invoke(&participants_req).await
    {
        for user in &page.users {
            if let tl::enums::User::User(user) = user {
                if let Some(access_hash) = user.access_hash {
                    admins.push(surface_account::input_user(user.id, access_hash));
                }
            }
        }
    }
    let mut links: Vec<InviteLinkItem> = Vec::new();
    let mut last_err: Option<String> = None;
    for admin in admins.into_iter().take(21) {
        let req = surface_account::get_exported_chat_invites_request(
            input_peer.clone(),
            admin,
            false,
            100,
        );
        match client.invoke(&req).await {
            Ok(raw) => {
                for link in surface_account::parse_exported_chat_invites(&raw) {
                    if !links.iter().any(|l| l.link == link.link) {
                        links.push(link);
                    }
                }
            }
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    if links.is_empty() {
        if let Some(err) = last_err {
            send_err(evt_tx, format!("links de convite: {err}"));
            return;
        }
    }
    links.sort_by(|a, b| {
        b.permanent
            .cmp(&a.permanent)
            .then_with(|| b.date.cmp(&a.date))
    });
    emit(evt_tx, SurfaceEvent::InviteLinks { chat_id, links });
}

async fn send_reply(
    state: &mut State,
    client: &Client,
    chat_id: String,
    reply_to: i32,
    text: String,
    evt_tx: &Sender<Event>,
    what: &str,
) {
    let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
        return;
    };
    let input = grammers_client::message::InputMessage::new()
        .text(text)
        .reply_to(Some(reply_to));
    match client.send_message(peer, input).await {
        Ok(_) => emit(evt_tx, SurfaceEvent::Done(format!("{what}: enviado"))),
        Err(e) => send_err(evt_tx, format!("{what}: {e}")),
    }
}

//! Chamadas em Rust puro: tradução TL cru (`phone.*`, grammers
//! layer 233 — ver `docs/calls-tl-map.md`) <-> `telegram-calls`
//! (sinalização/protocolo sem TL) + estado da chamada atual.
//!
//! Desenho igual ao secret chat: módulo de protocolo isolado, estado
//! efêmero no `State`, handler próprio de update raw
//! ([`handle_call_update`], depois do secret — variantes disjuntas).
//! A mídia (ICE/DTLS/SRTP/Opus/cpal) é da UI via `telegram-callmedia`:
//! o core entrega o envelope do SFU em `Event::GroupCallConnection` e
//! recebe o envelope de join pronto em `Command::GroupCallJoin`.
//! Quem-fala vem do nível RTP por SSRC na mídia, não do TL.
//!
//! Mídia 1:1 V2/V3: anunciamos 13/12 (V3 gzip+SCTP, Telegram Web)
//! e 9/8 (V2 registros, nativos); o servidor mescla e o
//! `protocol` final decide o enquadramento. O DH E2E fecha aqui e
//! a sinalização cifrada
//! (`phone.sendSignalingData`) é só cifrada/decifrada pelo core —
//! o JSON de controle (initialSetup/candidates/negotiateChannels/
//! mediaState) vai p/ a UI em `Event::CallSignaling` e volta em
//! `Command::CallSignaling`; quem roda ICE/DTLS/SRTP/Opus é o
//! driver P2P da UI (telegram-callmedia), avisado em
//! `Event::DirectCallEstablished` com os servidores STUN dos
//! endpoints. Group call tem mídia completa pelo caminho acima.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::Sender;

use grammers_client::{tl, Client};
use grammers_session::types::{PeerId, PeerKind};
use telegram_calls::group::{
    GroupCall as GroupMachine, GroupState, Participant as SigParticipant, ParticipantVideo,
    SsrcGroup,
};
use telegram_calls::p2p::{ControlMessage, DhConfig, P2pCall, P2pState};
use telegram_calls::signaling::SignalingVersion;
use telegram_calls::signaling::{
    CallProtocol as SigProtocol, CallRef, CallRequest, DiscardReason as SigReason, GroupCallRef,
    PeerRef as SigPeer, PhoneConnection as SigConnection,
};

use crate::model::{CallKind, CallParticipantItem, CallPhase, CallSummary};

use super::{avatar_cached_path, dh_params, now_unix, send_err, Event, State};

/// Estado efêmero das chamadas (nada persiste: DH é efêmero e
/// restart no meio da chamada perde a chamada, igual cliente oficial).
#[derive(Default)]
pub(super) struct CallState {
    p2p: Option<P2pSession>,
    group: Option<GroupSession>,
    /// Nomes aprendidos de `users`/`chats` que acompanham updates e
    /// retornos (participante de group call só traz o peer).
    names: HashMap<String, String>,
}

struct P2pSession {
    call: P2pCall,
    chat_id: String,
    title: String,
    muted: bool,
    /// Último mediaState do outro lado (sinalização cifrada).
    peer_muted: bool,
    started_unix: i64,
    crypto: Option<SignalingCrypto>,
    /// Último estado de vídeo/tela conhecido (p/ o mediaState do
    /// mute não desligar câmera/screencast do outro lado).
    video_state: String,
    screencast_state: String,
}

/// Enquadramento da sinalização 1:1 negociado: V2 registros
/// confiáveis ou V3 gzip sobre SCTP tunelado (Telegram Web).
enum SignalingCrypto {
    V2(Box<telegram_calls::p2p::PacketCrypto>),
    V3(Box<telegram_calls::v3::V3Signaling>),
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct GroupSession {
    chat_id: String,
    title: String,
    call_ref: Option<GroupCallRef>,
    machine: GroupMachine,
    participants: BTreeMap<String, ParticipantState>,
    participants_count: i32,
    call_title: Option<String>,
    schedule_date: Option<i32>,
    version: i32,
    join_muted: bool,
    /// Join aceito pelo servidor (updateGroupCallConnection chegou).
    joined: bool,
    muted: bool,
    can_self_unmute: bool,
    join_as: Option<tl::enums::InputPeer>,
    default_join_as: Option<tl::enums::Peer>,
    started_unix: i64,
    /// Último envelope do SFU entregue à mídia (dedup invoke × stream:
    /// o mesmo updateGroupCallConnection chega pelos dois caminhos).
    last_connection_json: Option<String>,
}

#[derive(Clone)]
struct ParticipantState {
    chat_id: String,
    name: String,
    source: Option<u32>,
    muted: bool,
    can_self_unmute: bool,
    is_self: bool,
    volume: Option<i32>,
    video_sources: Vec<(u32, Option<u32>)>,
}

impl GroupSession {
    fn new(chat_id: String, title: String) -> Self {
        Self {
            chat_id,
            title,
            call_ref: None,
            machine: GroupMachine::new(),
            participants: BTreeMap::new(),
            participants_count: 0,
            call_title: None,
            schedule_date: None,
            version: 0,
            join_muted: false,
            joined: false,
            muted: false,
            can_self_unmute: true,
            join_as: None,
            default_join_as: None,
            started_unix: 0,
            last_connection_json: None,
        }
    }

    fn summary(&self, phase: CallPhase) -> CallSummary {
        CallSummary {
            chat_id: self.chat_id.clone(),
            title: self
                .call_title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| self.title.clone()),
            kind: CallKind::Group,
            phase,
            outgoing: true,
            muted: self.muted,
            can_self_unmute: self.can_self_unmute,
            participants_count: self.participants_count.max(self.participants.len() as i32),
            started_unix: self.started_unix,
            photo_path: avatar_cached_path(&self.chat_id),
        }
    }

    fn participant_items(&self) -> Vec<CallParticipantItem> {
        let mut items: Vec<CallParticipantItem> = self
            .participants
            .values()
            .map(|p| CallParticipantItem {
                chat_id: p.chat_id.clone(),
                name: p.name.clone(),
                photo_path: avatar_cached_path(&p.chat_id),
                muted: p.muted,
                can_self_unmute: p.can_self_unmute,
                is_self: p.is_self,
                source: p.source,
                volume: p.volume,
                speaking: false,
                video_sources: p.video_sources.clone(),
            })
            .collect();
        // Nós primeiro, depois quem pode falar, depois nome (estável).
        items.sort_by(|a, b| {
            b.is_self
                .cmp(&a.is_self)
                .then_with(|| a.muted.cmp(&b.muted))
                .then_with(|| a.name.cmp(&b.name))
        });
        items
    }
}

// ---------------------------------------------------------------------
// Tradução TL <-> telegram-calls (pura, testável sem login)
// ---------------------------------------------------------------------

fn protocol_to_tl(protocol: &SigProtocol) -> tl::enums::PhoneCallProtocol {
    tl::types::PhoneCallProtocol {
        udp_p2p: protocol.udp_p2p,
        udp_reflector: protocol.udp_reflector,
        min_layer: protocol.min_layer,
        max_layer: protocol.max_layer,
        library_versions: protocol.library_versions.clone(),
    }
    .into()
}

fn protocol_from_tl(protocol: &tl::enums::PhoneCallProtocol) -> SigProtocol {
    let tl::enums::PhoneCallProtocol::Protocol(p) = protocol;
    SigProtocol {
        udp_p2p: p.udp_p2p,
        udp_reflector: p.udp_reflector,
        min_layer: p.min_layer,
        max_layer: p.max_layer,
        library_versions: p.library_versions.clone(),
    }
}

/// `custom_parameters` (DataJSON) cru do `phoneCall` final.
fn custom_parameters_text(params: &Option<tl::enums::DataJson>) -> Option<String> {
    params
        .as_ref()
        .map(|tl::enums::DataJson::Json(d)| d.data.clone())
}

fn reason_to_tl(reason: SigReason) -> tl::enums::PhoneCallDiscardReason {
    match reason {
        SigReason::Missed => tl::enums::PhoneCallDiscardReason::Missed,
        SigReason::Disconnect => tl::enums::PhoneCallDiscardReason::Disconnect,
        SigReason::Hangup => tl::enums::PhoneCallDiscardReason::Hangup,
        SigReason::Busy => tl::enums::PhoneCallDiscardReason::Busy,
    }
}

fn reason_from_tl(reason: &tl::enums::PhoneCallDiscardReason) -> Option<SigReason> {
    match reason {
        tl::enums::PhoneCallDiscardReason::Missed => Some(SigReason::Missed),
        tl::enums::PhoneCallDiscardReason::Disconnect => Some(SigReason::Disconnect),
        tl::enums::PhoneCallDiscardReason::Hangup => Some(SigReason::Hangup),
        tl::enums::PhoneCallDiscardReason::Busy => Some(SigReason::Busy),
        // Upgrade p/ conferência E2E: fora de escopo (erro tipado lá).
        tl::enums::PhoneCallDiscardReason::MigrateConferenceCall(_) => None,
    }
}

fn reason_label(reason: Option<&tl::enums::PhoneCallDiscardReason>) -> &'static str {
    match reason {
        Some(tl::enums::PhoneCallDiscardReason::Missed) => "não atendida/recusada",
        Some(tl::enums::PhoneCallDiscardReason::Busy) => "ocupado",
        Some(tl::enums::PhoneCallDiscardReason::Disconnect) => "conexão caiu",
        Some(tl::enums::PhoneCallDiscardReason::MigrateConferenceCall(_)) => {
            "migrada p/ conferência (não suportado)"
        }
        _ => "encerrada",
    }
}

fn connection_from_tl(connection: &tl::enums::PhoneConnection) -> SigConnection {
    match connection {
        tl::enums::PhoneConnection::Connection(c) => SigConnection::Reflector {
            id: c.id,
            ip: c.ip.clone(),
            ipv6: c.ipv6.clone(),
            port: c.port,
            peer_tag: c.peer_tag.clone(),
        },
        tl::enums::PhoneConnection::Webrtc(c) => SigConnection::Webrtc {
            id: c.id,
            ip: c.ip.clone(),
            ipv6: c.ipv6.clone(),
            port: c.port,
            username: c.username.clone(),
            password: c.password.clone(),
            turn: c.turn,
            stun: c.stun,
        },
    }
}

fn input_phone_call(call: CallRef) -> tl::enums::InputPhoneCall {
    tl::types::InputPhoneCall {
        id: call.id,
        access_hash: call.access_hash,
    }
    .into()
}

fn input_group_call(call: GroupCallRef) -> tl::enums::InputGroupCall {
    tl::types::InputGroupCall {
        id: call.id,
        access_hash: call.access_hash,
    }
    .into()
}

fn group_call_ref_from_tl(call: &tl::enums::InputGroupCall) -> Option<GroupCallRef> {
    match call {
        tl::enums::InputGroupCall::Call(c) => Some(GroupCallRef {
            id: c.id,
            access_hash: c.access_hash,
        }),
        // Slug/convite: sem id+hash não dá p/ operar a call daqui.
        _ => None,
    }
}

/// Dialog id (texto) de um `Peer` TL.
fn peer_chat_id(peer: &tl::enums::Peer) -> Option<String> {
    let id = match peer {
        tl::enums::Peer::User(u) => PeerId::user(u.user_id),
        tl::enums::Peer::Chat(c) => PeerId::chat(c.chat_id),
        tl::enums::Peer::Channel(c) => PeerId::channel(c.channel_id),
    };
    id.map(|id| id.to_string())
}

fn peer_to_sig(peer: &tl::enums::Peer) -> SigPeer {
    // Peer TL não carrega access_hash; quem precisa dele resolve pelo
    // mapa de peers do service (input_peer_from_sig).
    match peer {
        tl::enums::Peer::User(u) => SigPeer::User {
            id: u.user_id,
            access_hash: 0,
        },
        tl::enums::Peer::Chat(c) => SigPeer::Chat { id: c.chat_id },
        tl::enums::Peer::Channel(c) => SigPeer::Channel {
            id: c.channel_id,
            access_hash: 0,
        },
    }
}

fn sig_peer_chat_id(peer: &SigPeer) -> Option<String> {
    let id = match peer {
        SigPeer::SelfPeer => None,
        SigPeer::User { id, .. } => PeerId::user(*id),
        SigPeer::Chat { id } => PeerId::chat(*id),
        SigPeer::Channel { id, .. } => PeerId::channel(*id),
    };
    id.map(|id| id.to_string())
}

fn input_peer_to_sig(peer: &tl::enums::InputPeer) -> SigPeer {
    match peer {
        tl::enums::InputPeer::PeerSelf => SigPeer::SelfPeer,
        tl::enums::InputPeer::User(u) => SigPeer::User {
            id: u.user_id,
            access_hash: u.access_hash,
        },
        tl::enums::InputPeer::Chat(c) => SigPeer::Chat { id: c.chat_id },
        tl::enums::InputPeer::Channel(c) => SigPeer::Channel {
            id: c.channel_id,
            access_hash: c.access_hash,
        },
        tl::enums::InputPeer::UserFromMessage(u) => SigPeer::User {
            id: u.user_id,
            access_hash: 0,
        },
        tl::enums::InputPeer::ChannelFromMessage(c) => SigPeer::Channel {
            id: c.channel_id,
            access_hash: 0,
        },
        tl::enums::InputPeer::Empty => SigPeer::SelfPeer,
    }
}

/// `SigPeer` -> `InputPeer`, resolvendo access_hash pelo mapa do
/// service quando o peer veio sem ele (participante/join_as).
fn input_peer_from_sig(state: &State, peer: &SigPeer) -> tl::enums::InputPeer {
    if let Some(chat_id) = sig_peer_chat_id(peer) {
        if let Some(peer_ref) = state.peers.get(&chat_id) {
            return tl::enums::InputPeer::from(peer_ref);
        }
    }
    match peer {
        SigPeer::SelfPeer => tl::enums::InputPeer::PeerSelf,
        SigPeer::User { id, access_hash } => tl::enums::InputPeer::User(tl::types::InputPeerUser {
            user_id: *id,
            access_hash: *access_hash,
        }),
        SigPeer::Chat { id } => {
            tl::enums::InputPeer::Chat(tl::types::InputPeerChat { chat_id: *id })
        }
        SigPeer::Channel { id, access_hash } => {
            tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: *id,
                access_hash: *access_hash,
            })
        }
    }
}

fn input_user_from_sig(peer: &SigPeer) -> Result<tl::enums::InputUser, String> {
    match peer {
        SigPeer::SelfPeer => Ok(tl::enums::InputUser::UserSelf),
        SigPeer::User { id, access_hash } => Ok(tl::types::InputUser {
            user_id: *id,
            access_hash: *access_hash,
        }
        .into()),
        _ => Err("chamada 1:1 é só com usuário".into()),
    }
}

/// Updates internos de um retorno `Updates` de invoke. É daqui que
/// sai o `updateGroupCallConnection` do join — retorno de invoke não
/// passa pelo stream de updates.
fn updates_inner(updates: &tl::enums::Updates) -> Vec<tl::enums::Update> {
    match updates {
        tl::enums::Updates::Updates(u) => u.updates.clone(),
        tl::enums::Updates::Combined(u) => u.updates.clone(),
        tl::enums::Updates::UpdateShort(u) => vec![u.update.clone()],
        _ => Vec::new(),
    }
}

fn video_from_tl(video: &tl::enums::GroupCallParticipantVideo) -> ParticipantVideo {
    let tl::enums::GroupCallParticipantVideo::Video(v) = video;
    let mut ssrcs: Vec<u32> = Vec::new();
    let mut ssrc_groups = Vec::new();
    for group in &v.source_groups {
        let tl::enums::GroupCallParticipantVideoSourceGroup::Group(g) = group;
        let sources: Vec<u32> = g.sources.iter().map(|s| *s as u32).collect();
        ssrcs.extend(sources.iter().copied());
        ssrc_groups.push(SsrcGroup {
            semantics: g.semantics.clone(),
            sources,
        });
    }
    if let Some(audio_source) = v.audio_source {
        if audio_source != 0 {
            ssrcs.push(audio_source as u32);
        }
    }
    ParticipantVideo {
        endpoint: v.endpoint.clone(),
        ssrcs,
        ssrc_groups,
    }
}

/// Participante TL -> (modelo do telegram-calls, estado p/ UI, left).
/// O nome é resolvido fora (precisa do State) e entra depois.
fn participant_from_tl(
    p: &tl::types::GroupCallParticipant,
) -> (SigParticipant, ParticipantState, bool) {
    let peer = peer_to_sig(&p.peer);
    let chat_id = peer_chat_id(&p.peer).unwrap_or_default();
    // source é int32 no TL e SSRC u32 na mídia: mesmo bit pattern.
    let source = if p.source == 0 {
        None
    } else {
        Some(p.source as u32)
    };
    let sig = SigParticipant {
        peer,
        source,
        date: p.date,
        active_date: p.active_date,
        volume: p.volume,
        muted: p.muted,
        can_self_unmute: p.can_self_unmute,
        just_joined: p.just_joined,
        video: p.video.as_ref().map(video_from_tl),
        presentation: p.presentation.as_ref().map(video_from_tl),
    };
    let mut video_sources: Vec<(u32, Option<u32>)> = Vec::new();
    for video in [&sig.video, &sig.presentation].into_iter().flatten() {
        for primary in video.primary_ssrcs() {
            video_sources.push((primary, video.rtx_ssrc_for(primary)));
        }
    }
    let item = ParticipantState {
        chat_id,
        name: String::new(),
        source,
        muted: p.muted,
        can_self_unmute: p.can_self_unmute,
        is_self: p.is_self,
        volume: p.volume,
        video_sources,
    };
    (sig, item, p.left)
}

// ---------------------------------------------------------------------
// Nomes / títulos
// ---------------------------------------------------------------------

fn register_users(state: &mut State, users: &[tl::enums::User]) {
    for user in users {
        if let tl::enums::User::User(u) = user {
            let name = [u.first_name.as_deref(), u.last_name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            let name = if name.trim().is_empty() {
                u.username.clone().unwrap_or_default()
            } else {
                name
            };
            if !name.trim().is_empty() {
                if let Some(chat_id) = PeerId::user(u.id).map(|id| id.to_string()) {
                    state.call.names.insert(chat_id, name);
                }
            }
        }
    }
}

fn register_chats(state: &mut State, chats: &[tl::enums::Chat]) {
    for chat in chats {
        let (id, title) = match chat {
            tl::enums::Chat::Chat(c) => (PeerId::chat(c.id), Some(c.title.clone())),
            tl::enums::Chat::Forbidden(c) => (PeerId::chat(c.id), Some(c.title.clone())),
            tl::enums::Chat::Channel(c) => (PeerId::channel(c.id), Some(c.title.clone())),
            tl::enums::Chat::ChannelForbidden(c) => (PeerId::channel(c.id), Some(c.title.clone())),
            tl::enums::Chat::Community(c) => (PeerId::channel(c.id), Some(c.title.clone())),
            _ => (None, None),
        };
        if let (Some(id), Some(title)) = (id, title) {
            if !title.trim().is_empty() {
                state.call.names.insert(id.to_string(), title);
            }
        }
    }
}

fn register_from_updates(state: &mut State, updates: &tl::enums::Updates) {
    match updates {
        tl::enums::Updates::Updates(u) => {
            register_users(state, &u.users);
            register_chats(state, &u.chats);
        }
        tl::enums::Updates::Combined(u) => {
            register_users(state, &u.users);
            register_chats(state, &u.chats);
        }
        _ => {}
    }
}

/// Nome conhecido do chat (objeto Peer carregado ou nome aprendido).
fn known_name(state: &State, chat_id: &str) -> Option<String> {
    state
        .peer_objs
        .get(chat_id)
        .and_then(|peer| peer.name().map(str::to_string))
        .filter(|name| !name.trim().is_empty())
        .or_else(|| state.call.names.get(chat_id).cloned())
}

fn title_for_chat(state: &State, chat_id: &str) -> String {
    known_name(state, chat_id).unwrap_or_else(|| "Telegram".into())
}

// ---------------------------------------------------------------------
// Executor: CallRequest (telegram-calls) -> invoke TL cru
// ---------------------------------------------------------------------

enum Executed {
    PhoneCall(tl::enums::PhoneCall),
    Updates(Box<tl::enums::Updates>),
    Bool,
    Sources(Vec<i32>),
}

/// Executa um pedido de sinalização. `GetDhConfig`/
/// `GetGroupParticipants` não passam por aqui (têm caminho próprio
/// com cache/paginação) e viram erro honesto se chegarem.
async fn execute(
    state: &mut State,
    client: &Client,
    request: CallRequest,
) -> Result<Executed, String> {
    match request {
        CallRequest::RequestCall {
            user,
            random_id,
            g_a_hash,
            protocol,
            video,
        } => {
            let result = client
                .invoke(&tl::functions::phone::RequestCall {
                    video,
                    user_id: input_user_from_sig(&user)?,
                    random_id,
                    g_a_hash,
                    protocol: protocol_to_tl(&protocol),
                })
                .await
                .map_err(|e| format!("phone.requestCall: {e}"))?;
            let tl::enums::phone::PhoneCall::Call(wrapper) = result;
            register_users(state, &wrapper.users);
            Ok(Executed::PhoneCall(wrapper.phone_call))
        }
        CallRequest::AcceptCall {
            call,
            g_b,
            protocol,
        } => {
            let result = client
                .invoke(&tl::functions::phone::AcceptCall {
                    peer: input_phone_call(call),
                    g_b,
                    protocol: protocol_to_tl(&protocol),
                })
                .await
                .map_err(|e| format!("phone.acceptCall: {e}"))?;
            let tl::enums::phone::PhoneCall::Call(wrapper) = result;
            register_users(state, &wrapper.users);
            Ok(Executed::PhoneCall(wrapper.phone_call))
        }
        CallRequest::ConfirmCall {
            call,
            g_a,
            key_fingerprint,
            protocol,
        } => {
            let result = client
                .invoke(&tl::functions::phone::ConfirmCall {
                    peer: input_phone_call(call),
                    g_a,
                    key_fingerprint,
                    protocol: protocol_to_tl(&protocol),
                })
                .await
                .map_err(|e| format!("phone.confirmCall: {e}"))?;
            let tl::enums::phone::PhoneCall::Call(wrapper) = result;
            register_users(state, &wrapper.users);
            Ok(Executed::PhoneCall(wrapper.phone_call))
        }
        CallRequest::DiscardCall {
            call,
            duration_secs,
            reason,
            connection_id,
        } => client
            .invoke(&tl::functions::phone::DiscardCall {
                video: false,
                peer: input_phone_call(call),
                duration: duration_secs,
                reason: reason_to_tl(reason),
                connection_id,
            })
            .await
            .map(|updates| Executed::Updates(Box::new(updates)))
            .map_err(|e| format!("phone.discardCall: {e}")),
        CallRequest::SendSignalingData { call, data } => client
            .invoke(&tl::functions::phone::SendSignalingData {
                peer: input_phone_call(call),
                data,
            })
            .await
            .map(|_| Executed::Bool)
            .map_err(|e| format!("phone.sendSignalingData: {e}")),
        CallRequest::JoinGroupCall {
            call,
            join_as,
            muted,
            video_stopped,
            invite_hash,
            params_json,
        } => {
            let join_as = input_peer_from_sig(state, &join_as);
            client
                .invoke(&tl::functions::phone::JoinGroupCall {
                    muted,
                    video_stopped,
                    call: input_group_call(call),
                    join_as,
                    invite_hash,
                    public_key: None,
                    block: None,
                    params: tl::types::DataJson { data: params_json }.into(),
                })
                .await
                .map(|updates| Executed::Updates(Box::new(updates)))
                .map_err(|e| format!("phone.joinGroupCall: {e}"))
        }
        CallRequest::LeaveGroupCall { call, source } => client
            .invoke(&tl::functions::phone::LeaveGroupCall {
                call: input_group_call(call),
                source: source as i32,
            })
            .await
            .map(|updates| Executed::Updates(Box::new(updates)))
            .map_err(|e| format!("phone.leaveGroupCall: {e}")),
        CallRequest::CheckGroupCall { call, sources } => client
            .invoke(&tl::functions::phone::CheckGroupCall {
                call: input_group_call(call),
                sources: sources.iter().map(|s| *s as i32).collect(),
            })
            .await
            .map(Executed::Sources)
            .map_err(|e| format!("phone.checkGroupCall: {e}")),
        CallRequest::EditGroupParticipant {
            call,
            participant,
            muted,
            volume,
        } => {
            let participant = input_peer_from_sig(state, &participant);
            client
                .invoke(&tl::functions::phone::EditGroupCallParticipant {
                    call: input_group_call(call),
                    participant,
                    muted,
                    volume,
                    raise_hand: None,
                    video_stopped: None,
                    video_paused: None,
                    presentation_paused: None,
                })
                .await
                .map(|updates| Executed::Updates(Box::new(updates)))
                .map_err(|e| format!("phone.editGroupCallParticipant: {e}"))
        }
        CallRequest::GetDhConfig | CallRequest::GetGroupParticipants { .. } => {
            Err("pedido com caminho próprio no core (DH/paginação)".into())
        }
    }
}

/// Varre o retorno `Updates` de um invoke alimentando cada update
/// interno no mesmo handler do stream (é onde mora o
/// `updateGroupCallConnection` do join/create/edit/leave).
async fn process_updates(state: &mut State, updates: &tl::enums::Updates, evt_tx: &Sender<Event>) {
    register_from_updates(state, updates);
    for update in updates_inner(updates) {
        handle_call_update(state, &update, evt_tx).await;
    }
}

/// DH atual via `messages.getDhConfig` (cache/validação do caminho
/// secret) convertido p/ o `DhConfig` do telegram-calls, que valida
/// primo seguro/g/limites antes de gerar expoente.
async fn dh_config(state: &mut State, client: &Client) -> Result<DhConfig, String> {
    let (g, p, _server_random) = dh_params(state, client).await?;
    let p: [u8; 256] = p
        .try_into()
        .map_err(|p: Vec<u8>| format!("getDhConfig: p com {} bytes (esperado 256)", p.len()))?;
    let config = DhConfig { p, g };
    config.validate().map_err(|e| e.to_string())?;
    Ok(config)
}

fn random_i32() -> i32 {
    match telegram_calls::random_bytes::<4>() {
        Ok(bytes) => i32::from_le_bytes(bytes),
        Err(_) => now_unix() as i32,
    }
}

// ---------------------------------------------------------------------
// Emissão de estado p/ a UI
// ---------------------------------------------------------------------

fn p2p_phase(state: &P2pState) -> CallPhase {
    match state {
        P2pState::Requesting => CallPhase::Calling,
        P2pState::Ringing => CallPhase::Ringing,
        P2pState::Accepting | P2pState::ExchangingKeys => CallPhase::Connecting,
        P2pState::Established => CallPhase::Active,
        P2pState::Idle => CallPhase::Calling,
        P2pState::Discarding | P2pState::Discarded { .. } | P2pState::Failed { .. } => {
            CallPhase::Ended
        }
    }
}

fn p2p_summary(session: &P2pSession) -> CallSummary {
    CallSummary {
        chat_id: session.chat_id.clone(),
        title: session.title.clone(),
        kind: CallKind::Direct,
        phase: p2p_phase(session.call.state()),
        outgoing: session.call.is_outgoing(),
        muted: session.muted,
        can_self_unmute: true,
        participants_count: 2,
        started_unix: session.started_unix,
        photo_path: avatar_cached_path(&session.chat_id),
    }
}

fn emit_p2p(state: &State, evt_tx: &Sender<Event>) {
    if let Some(session) = &state.call.p2p {
        let _ = evt_tx.send(Event::CallUpdated(p2p_summary(session)));
    }
}

fn end_p2p(state: &mut State, evt_tx: &Sender<Event>, reason: &str) {
    if let Some(session) = state.call.p2p.take() {
        let _ = evt_tx.send(Event::CallEnded {
            chat_id: session.chat_id,
            title: session.title,
            reason: reason.to_string(),
        });
    }
}

fn emit_group(state: &State, evt_tx: &Sender<Event>, phase: CallPhase) {
    if let Some(session) = &state.call.group {
        let _ = evt_tx.send(Event::CallUpdated(session.summary(phase)));
        let _ = evt_tx.send(Event::GroupCallParticipants {
            chat_id: session.chat_id.clone(),
            participants: session.participant_items(),
        });
    }
}

fn emit_group_info(state: &State, evt_tx: &Sender<Event>) {
    if let Some(session) = &state.call.group {
        let scheduled = session
            .schedule_date
            .is_some_and(|date| i64::from(date) > now_unix());
        let _ = evt_tx.send(Event::GroupCallInfo {
            chat_id: session.chat_id.clone(),
            active: session.call_ref.is_some(),
            scheduled,
            participants_count: session
                .participants_count
                .max(session.participants.len() as i32),
            title: session.call_title.clone(),
        });
    }
}

fn group_busy_other(state: &State, chat_id: &str) -> bool {
    state
        .call
        .group
        .as_ref()
        .is_some_and(|g| g.joined && g.chat_id != chat_id)
}

// ---------------------------------------------------------------------
// Chamada 1:1 (E2E V2): start/accept/discard/mute + updates
// ---------------------------------------------------------------------

pub(super) async fn call_start(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    evt_tx: &Sender<Event>,
) {
    if state.call.p2p.is_some() || group_busy_other(state, chat_id) {
        send_err(evt_tx, "já há uma chamada em andamento".into());
        return;
    }
    let Some(peer) = state.peers.get(chat_id).copied() else {
        send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
        return;
    };
    if peer.id.kind() != PeerKind::User {
        send_err(
            evt_tx,
            "chamada 1:1 é só com usuário; grupo/canal usa chamada de grupo".into(),
        );
        return;
    }
    let Some(user_id) = peer.id.bare_id().filter(|id| *id > 0) else {
        send_err(evt_tx, "não dá para ligar para si mesmo".into());
        return;
    };
    if state
        .peer_objs
        .get(chat_id)
        .is_some_and(|p| matches!(p, grammers_client::peer::Peer::User(u) if u.is_bot()))
    {
        send_err(evt_tx, "bot não atende chamada".into());
        return;
    }
    let config = match dh_config(state, client).await {
        Ok(config) => config,
        Err(e) => return send_err(evt_tx, e),
    };
    let user = SigPeer::User {
        id: user_id,
        access_hash: peer.auth.hash(),
    };
    let (call, request) = match P2pCall::start_outgoing(user, config, SigProtocol::p2p(), false) {
        Ok(pair) => pair,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    state.call.p2p = Some(P2pSession {
        call,
        chat_id: chat_id.to_string(),
        title: title_for_chat(state, chat_id),
        muted: false,
        peer_muted: false,
        started_unix: 0,
        crypto: None,
        video_state: "inactive".into(),
        screencast_state: "inactive".into(),
    });
    emit_p2p(state, evt_tx);
    match execute(state, client, request).await {
        Ok(Executed::PhoneCall(phone_call)) => {
            process_phone_call(state, &phone_call, evt_tx).await;
            emit_p2p(state, evt_tx);
        }
        Ok(_) => send_err(evt_tx, "requestCall retornou tipo inesperado".into()),
        Err(e) => {
            end_p2p(state, evt_tx, "não foi possível ligar");
            send_err(evt_tx, e);
        }
    }
}

pub(super) async fn call_accept(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    let ringing = state
        .call
        .p2p
        .as_ref()
        .is_some_and(|s| matches!(s.call.state(), P2pState::Ringing));
    if !ringing {
        send_err(evt_tx, "nenhuma chamada recebida aguardando aceite".into());
        return;
    }
    let config = match dh_config(state, client).await {
        Ok(config) => config,
        Err(e) => return send_err(evt_tx, e),
    };
    let request = match state.call.p2p.as_mut() {
        Some(session) => match session.call.accept(config) {
            Ok(request) => request,
            Err(e) => return send_err(evt_tx, e.to_string()),
        },
        None => return,
    };
    emit_p2p(state, evt_tx);
    match execute(state, client, request).await {
        Ok(Executed::PhoneCall(phone_call)) => {
            process_phone_call(state, &phone_call, evt_tx).await;
            emit_p2p(state, evt_tx);
        }
        Ok(_) => send_err(evt_tx, "acceptCall retornou tipo inesperado".into()),
        Err(e) => {
            end_p2p(state, evt_tx, "não foi possível aceitar");
            send_err(evt_tx, e);
        }
    }
}

pub(super) async fn call_discard(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    let Some(session) = state.call.p2p.as_mut() else {
        send_err(evt_tx, "nenhuma chamada 1:1 em andamento".into());
        return;
    };
    let ringing_incoming =
        matches!(session.call.state(), P2pState::Ringing) && !session.call.is_outgoing();
    let reason = if ringing_incoming {
        SigReason::Missed
    } else {
        SigReason::Hangup
    };
    let duration = if session.started_unix > 0 {
        (now_unix() - session.started_unix).clamp(0, i64::from(i32::MAX)) as i32
    } else {
        0
    };
    let request = match session.call.discard(reason, duration) {
        Ok(request) => request,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    if let Some(request) = request {
        match execute(state, client, request).await {
            Ok(Executed::Updates(updates)) => process_updates(state, &updates, evt_tx).await,
            Ok(_) => {}
            Err(e) => send_err(evt_tx, e),
        }
    }
    // O update phoneCallDiscarded pode já ter encerrado na varredura.
    end_p2p(
        state,
        evt_tx,
        if ringing_incoming {
            "recusada"
        } else {
            "encerrada"
        },
    );
}

pub(super) async fn call_mute(
    state: &mut State,
    client: &Client,
    muted: bool,
    evt_tx: &Sender<Event>,
) {
    let Some(session) = state.call.p2p.as_mut() else {
        send_err(evt_tx, "nenhuma chamada 1:1 em andamento".into());
        return;
    };
    session.muted = muted;
    let established = session.crypto.is_some();
    emit_p2p(state, evt_tx);
    // Avisa o outro lado pela sinalização cifrada (mediaState), se a
    // chave já fechou; antes disso o estado local já vale e o
    // mediaState inicial sai quando a mídia conecta.
    if established {
        let (video_state, screencast_state) = state
            .call
            .p2p
            .as_ref()
            .map(|s| (s.video_state.clone(), s.screencast_state.clone()))
            .unwrap_or_else(|| ("inactive".into(), "inactive".into()));
        let message = ControlMessage::MediaState {
            muted,
            low_battery: false,
            video_state,
            screencast_state,
            video_rotation: 0,
        };
        match message.to_json() {
            Ok(json) => call_signaling(state, client, json, evt_tx).await,
            Err(e) => {
                let _ = evt_tx.send(Event::Status(format!("mediaState não enviado: {e}")));
            }
        }
    }
}

/// Manda pacotes de sinalização já enquadrados (V2: um; V3: os
/// pacotes SCTP) em `phone.sendSignalingData`, um invoke por pacote.
async fn send_signaling_packets(
    state: &mut State,
    client: &Client,
    call_ref: CallRef,
    packets: Vec<Vec<u8>>,
    evt_tx: &Sender<Event>,
) {
    for data in packets {
        let request = CallRequest::SendSignalingData {
            call: call_ref,
            data,
        };
        if let Err(e) = execute(state, client, request).await {
            let _ = evt_tx.send(Event::Status(format!("sinalização não enviada: {e}")));
            return;
        }
    }
}

/// JSON de controle da mídia 1:1 vindo da UI: enquadra conforme a
/// versão negociada (V2 cifra o registro; V3 gzip+SCTP) e manda em
/// `phone.sendSignalingData`. Também registra video/screencast
/// state do MediaState p/ o mute preservar.
pub(super) async fn call_signaling(
    state: &mut State,
    client: &Client,
    json: String,
    evt_tx: &Sender<Event>,
) {
    if let Ok(ControlMessage::MediaState {
        video_state,
        screencast_state,
        ..
    }) = ControlMessage::parse(&json)
    {
        if let Some(session) = state.call.p2p.as_mut() {
            session.video_state = video_state;
            session.screencast_state = screencast_state;
        }
    }
    let (call_ref, packets) = match state.call.p2p.as_mut() {
        Some(session) => {
            let Some(call_ref) = session.call.call_ref() else {
                return;
            };
            let packets = match &mut session.crypto {
                Some(SignalingCrypto::V2(crypto)) => match crypto.seal(json.as_bytes()) {
                    Ok(data) => vec![data],
                    Err(e) => {
                        let _ = evt_tx.send(Event::Status(format!("sinalização não cifrada: {e}")));
                        return;
                    }
                },
                Some(SignalingCrypto::V3(v3)) => {
                    // Tick oportunista: retransmissões SCTP pendentes
                    // saem junto (o loop periódico é hook do service).
                    let mut packets = v3.tick(now_ms());
                    match v3.send_json(&json, now_ms()) {
                        Ok(mut sent) => {
                            packets.append(&mut sent);
                            packets
                        }
                        Err(e) => {
                            let _ = evt_tx.send(Event::Status(format!("sinalização V3: {e}")));
                            return;
                        }
                    }
                }
                None => {
                    let _ = evt_tx.send(Event::Status(
                        "sinalização 1:1 descartada: DH ainda não fechou".into(),
                    ));
                    return;
                }
            };
            (call_ref, packets)
        }
        None => {
            let _ = evt_tx.send(Event::Status(
                "sinalização 1:1 descartada: nenhuma chamada em andamento".into(),
            ));
            return;
        }
    };
    send_signaling_packets(state, client, call_ref, packets, evt_tx).await;
}

/// Retransmissões/heartbeat do SCTP V3. HOOK: o loop do service
/// deve chamar a cada 100–400 ms enquanto houver chamada V3 (sem
/// isso, perda de pacote só recupera no próximo send/receive).
#[allow(dead_code)] // hook do loop do service (ver doc acima)
pub(super) async fn call_signaling_tick(
    state: &mut State,
    client: &Client,
    evt_tx: &Sender<Event>,
) {
    let (call_ref, packets) = match state.call.p2p.as_mut() {
        Some(session) => {
            let Some(call_ref) = session.call.call_ref() else {
                return;
            };
            match &mut session.crypto {
                Some(SignalingCrypto::V3(v3)) => (call_ref, v3.tick(now_ms())),
                _ => return,
            }
        }
        None => return,
    };
    if !packets.is_empty() {
        send_signaling_packets(state, client, call_ref, packets, evt_tx).await;
    }
}

/// Servidores STUN dos endpoints Webrtc confirmados (ip e ipv6,
/// quando presentes). Username/password do endpoint nunca saem
/// daqui — a UI só precisa de host+porta p/ o binding request.
fn stun_servers(endpoints: &[SigConnection]) -> Vec<(String, u16)> {
    let mut servers: Vec<(String, u16)> = Vec::new();
    for endpoint in endpoints {
        let SigConnection::Webrtc {
            ip,
            ipv6,
            port,
            stun: true,
            ..
        } = endpoint
        else {
            continue;
        };
        let Ok(port) = u16::try_from(*port) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        for host in [ip, ipv6] {
            let host = host.trim();
            if !host.is_empty() && !servers.iter().any(|(h, p)| h == host && *p == port) {
                servers.push((host.to_string(), port));
            }
        }
    }
    servers
}

/// DH fechado dos dois lados: monta o enquadramento negociado
/// (V2 ou V3 — no V3 quem ligou já manda o INIT do SCTP), avisa a
/// UI p/ subir o driver de mídia P2P.
async fn p2p_established(state: &mut State, evt_tx: &Sender<Event>) {
    let established = match state.call.p2p.as_mut() {
        Some(session) => {
            session.started_unix = now_unix();
            let version = session.call.signaling_version();
            let (crypto, start_packets) = match version {
                SignalingVersion::V3 => match session.call.v3_signaling() {
                    Ok(mut v3) => {
                        let packets = v3.start(now_ms());
                        (Some(SignalingCrypto::V3(Box::new(v3))), packets)
                    }
                    Err(e) => {
                        let _ =
                            evt_tx.send(Event::Status(format!("sinalização V3 não montou: {e}")));
                        (None, Vec::new())
                    }
                },
                _ => (
                    session
                        .call
                        .signaling_crypto()
                        .ok()
                        .map(|c| SignalingCrypto::V2(Box::new(c))),
                    Vec::new(),
                ),
            };
            session.crypto = crypto;
            Some((
                session.chat_id.clone(),
                session.call.is_outgoing(),
                stun_servers(session.call.endpoints()),
                telegram_calls::signaling::classify_connections(session.call.endpoints()),
                session.call.call_ref(),
                start_packets,
                version,
            ))
        }
        None => None,
    };
    emit_p2p(state, evt_tx);
    if let Some((chat_id, outgoing, stun_servers, classified, call_ref, packets, version)) =
        established
    {
        if let (Some(call_ref), Some(client)) = (call_ref, state.client.clone()) {
            if !packets.is_empty() {
                send_signaling_packets(state, &client, call_ref, packets, evt_tx).await;
            }
        }
        let _ = evt_tx.send(Event::DirectCallEstablished {
            chat_id,
            outgoing,
            stun_servers,
            classified,
        });
        let _ = evt_tx.send(Event::Status(format!(
            "chamada 1:1 conectada (DH E2E conferido, sinalização {}); conectando áudio…",
            match version {
                SignalingVersion::V3 => "V3 gzip/SCTP",
                _ => "V2",
            }
        )));
    }
}

async fn incoming_call(
    state: &mut State,
    requested: &tl::types::PhoneCallRequested,
    evt_tx: &Sender<Event>,
) {
    let call_ref = CallRef {
        id: requested.id,
        access_hash: requested.access_hash,
    };
    if let Some(session) = &state.call.p2p {
        if session.call.call_ref().map(|c| c.id) == Some(requested.id) {
            return; // mesmo pedido repetido (outro aparelho/stream)
        }
    }
    let busy = state.call.p2p.is_some() || state.call.group.as_ref().is_some_and(|g| g.joined);
    if busy {
        // Ocupado: recusa com Busy sem derrubar a chamada atual.
        if let Some(client) = state.client.clone() {
            let _ = execute(
                state,
                &client,
                CallRequest::DiscardCall {
                    call: call_ref,
                    duration_secs: 0,
                    reason: SigReason::Busy,
                    connection_id: 0,
                },
            )
            .await;
        }
        let _ = evt_tx.send(Event::Status(
            "chamada recebida recusada: já estamos em chamada".into(),
        ));
        return;
    }
    let Some(chat_id) = PeerId::user(requested.admin_id).map(|id| id.to_string()) else {
        return;
    };
    let protocol = protocol_from_tl(&requested.protocol);
    let supports = protocol.supports_p2p();
    let call = match P2pCall::incoming(call_ref, &requested.g_a_hash, protocol) {
        Ok(call) => call,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let title = title_for_chat(state, &chat_id);
    state.call.p2p = Some(P2pSession {
        call,
        chat_id,
        title,
        muted: false,
        peer_muted: false,
        started_unix: 0,
        crypto: None,
        video_state: "inactive".into(),
        screencast_state: "inactive".into(),
    });
    if let Some(session) = &state.call.p2p {
        let _ = evt_tx.send(Event::CallIncoming(p2p_summary(session)));
    }
    if !supports {
        let _ = evt_tx.send(Event::Status(
            "o outro lado não anunciou V2/V3 P2P; a mídia pode não fechar".into(),
        ));
    }
    // Marca ocupado p/ os outros aparelhos/chamadas (best-effort).
    if let Some(client) = state.client.clone() {
        let _ = client
            .invoke(&tl::functions::phone::ReceivedCall {
                peer: input_phone_call(call_ref),
            })
            .await;
    }
}

/// Um `PhoneCall` TL (update ou retorno de invoke) na máquina 1:1.
async fn process_phone_call(
    state: &mut State,
    phone_call: &tl::enums::PhoneCall,
    evt_tx: &Sender<Event>,
) {
    match phone_call {
        tl::enums::PhoneCall::Empty(_) => {}
        tl::enums::PhoneCall::Waiting(w) => {
            if let Some(session) = state.call.p2p.as_mut() {
                if session.call.is_outgoing() {
                    let _ = session.call.on_waiting(CallRef {
                        id: w.id,
                        access_hash: w.access_hash,
                    });
                }
            }
            emit_p2p(state, evt_tx);
        }
        tl::enums::PhoneCall::Requested(r) => incoming_call(state, r, evt_tx).await,
        tl::enums::PhoneCall::Accepted(a) => {
            let request = match state.call.p2p.as_mut() {
                Some(session)
                    if session.call.is_outgoing()
                        && matches!(session.call.state(), P2pState::Requesting) =>
                {
                    // Merge do servidor: só a melhor versão comum.
                    session
                        .call
                        .set_negotiated_protocol(&protocol_from_tl(&a.protocol), None);
                    match session.call.on_accepted(
                        CallRef {
                            id: a.id,
                            access_hash: a.access_hash,
                        },
                        &a.g_b,
                    ) {
                        Ok(request) => Some(request),
                        Err(e) => {
                            send_err(evt_tx, e.to_string());
                            None
                        }
                    }
                }
                _ => None,
            };
            emit_p2p(state, evt_tx);
            let Some(request) = request else { return };
            let Some(client) = state.client.clone() else {
                return;
            };
            match execute(state, &client, request).await {
                Ok(Executed::PhoneCall(tl::enums::PhoneCall::Call(c))) => {
                    confirm_response(state, &c, evt_tx).await;
                }
                Ok(Executed::PhoneCall(tl::enums::PhoneCall::Discarded(d))) => {
                    end_p2p(state, evt_tx, reason_label(d.reason.as_ref()));
                }
                Ok(_) => {
                    let _ = evt_tx.send(Event::Status(
                        "confirmCall retornou estado inesperado".into(),
                    ));
                }
                Err(e) => {
                    end_p2p(state, evt_tx, "falha ao confirmar a chamada");
                    send_err(evt_tx, e);
                }
            }
        }
        tl::enums::PhoneCall::Call(c) => {
            let Some(session) = state.call.p2p.as_mut() else {
                return;
            };
            session.call.set_negotiated_protocol(
                &protocol_from_tl(&c.protocol),
                custom_parameters_text(&c.custom_parameters),
            );
            let connections: Vec<SigConnection> =
                c.connections.iter().map(connection_from_tl).collect();
            let result = if session.call.is_outgoing() {
                if matches!(session.call.state(), P2pState::ExchangingKeys) {
                    session.call.on_confirm_response(connections, c.p2p_allowed)
                } else {
                    return; // já estabelecida (update repetido)
                }
            } else if matches!(session.call.state(), P2pState::Accepting) {
                session.call.on_confirmed(
                    &c.g_a_or_b,
                    c.key_fingerprint,
                    connections,
                    c.p2p_allowed,
                )
            } else {
                return;
            };
            match result {
                Ok(()) => p2p_established(state, evt_tx).await,
                Err(e) => {
                    end_p2p(state, evt_tx, "DH não conferiu");
                    send_err(evt_tx, e.to_string());
                }
            }
        }
        tl::enums::PhoneCall::Discarded(d) => {
            let ours = state
                .call
                .p2p
                .as_ref()
                .is_some_and(|s| s.call.call_ref().map(|c| c.id) == Some(d.id));
            if ours {
                if let Some(session) = state.call.p2p.as_mut() {
                    session
                        .call
                        .on_discarded(d.reason.as_ref().and_then(reason_from_tl));
                }
                if d.need_rating {
                    let _ = evt_tx.send(Event::Status(
                        "o Telegram pediu avaliação da chamada (não enviada)".into(),
                    ));
                }
                end_p2p(state, evt_tx, reason_label(d.reason.as_ref()));
            }
        }
    }
}

async fn confirm_response(state: &mut State, c: &tl::types::PhoneCall, evt_tx: &Sender<Event>) {
    let connections: Vec<SigConnection> = c.connections.iter().map(connection_from_tl).collect();
    let result = match state.call.p2p.as_mut() {
        Some(session) => {
            session.call.set_negotiated_protocol(
                &protocol_from_tl(&c.protocol),
                custom_parameters_text(&c.custom_parameters),
            );
            session.call.on_confirm_response(connections, c.p2p_allowed)
        }
        None => return,
    };
    match result {
        Ok(()) => p2p_established(state, evt_tx).await,
        Err(e) => {
            end_p2p(state, evt_tx, "falha ao confirmar a chamada");
            send_err(evt_tx, e.to_string());
        }
    }
}

/// `updatePhoneCallSignalingData`: pacote do peer. V2: abre o
/// registro e devolve ACKs. V3: pacote SCTP (handshake/DATA/SACK)
/// — JSONs entregues vão à UI e pacotes de volta (INIT-ACK, SACK,
/// retransmissão) saem em `phone.sendSignalingData`. Consome
/// mediaState (peer_muted/status) e repassa TODOS os JSONs à UI
/// (`Event::CallSignaling`); pacote inválido loga e não derruba.
async fn signaling_data(
    state: &mut State,
    update: &tl::types::UpdatePhoneCallSignalingData,
    evt_tx: &Sender<Event>,
) {
    let (jsons, back_packets, call_ref) = {
        let Some(session) = state.call.p2p.as_mut() else {
            return;
        };
        if session.call.call_ref().map(|c| c.id) != Some(update.phone_call_id) {
            return;
        }
        let Some(call_ref) = session.call.call_ref() else {
            return;
        };
        match &mut session.crypto {
            Some(SignalingCrypto::V2(crypto)) => match crypto.open(&update.data) {
                Ok(payloads) => {
                    let jsons: Vec<String> = payloads
                        .into_iter()
                        .filter_map(|payload| match String::from_utf8(payload) {
                            Ok(json) => Some(json),
                            Err(_) => {
                                let _ = evt_tx.send(Event::Status(
                                    "sinalização inválida: payload não é UTF-8".into(),
                                ));
                                None
                            }
                        })
                        .collect();
                    let acks = crypto.drain_acks();
                    let back = if acks.is_empty() {
                        Vec::new()
                    } else {
                        match crypto.seal_acks(&acks) {
                            Ok(Some(data)) => vec![data],
                            Ok(None) => Vec::new(),
                            Err(e) => {
                                let _ =
                                    evt_tx.send(Event::Status(format!("ACK de sinalização: {e}")));
                                Vec::new()
                            }
                        }
                    };
                    (jsons, back, call_ref)
                }
                Err(e) => {
                    let _ = evt_tx.send(Event::Status(format!("sinalização rejeitada: {e}")));
                    return;
                }
            },
            Some(SignalingCrypto::V3(v3)) => match v3.receive_packet(&update.data, now_ms()) {
                Ok((jsons, mut back)) => {
                    back.extend(v3.tick(now_ms()));
                    (jsons, back, call_ref)
                }
                Err(e) => {
                    let _ = evt_tx.send(Event::Status(format!("sinalização V3 rejeitada: {e}")));
                    return;
                }
            },
            None => return,
        }
    };
    for json in jsons {
        if let Ok(ControlMessage::MediaState { muted, .. }) = ControlMessage::parse(&json) {
            if let Some(session) = state.call.p2p.as_mut() {
                session.peer_muted = muted;
            }
            let _ = evt_tx.send(Event::Status(
                if muted {
                    "o outro lado mutou o microfone"
                } else {
                    "o outro lado desmutou o microfone"
                }
                .into(),
            ));
        }
        let _ = evt_tx.send(Event::CallSignaling { json });
    }
    if !back_packets.is_empty() {
        if let Some(client) = state.client.clone() {
            send_signaling_packets(state, &client, call_ref, back_packets, evt_tx).await;
        }
    }
}

// ---------------------------------------------------------------------
// Group call: descoberta, join/leave/mute/check + updates
// ---------------------------------------------------------------------

/// Garante sessão de grupo p/ o chat (troca a anterior se não
/// estivermos dentro dela). Título vem do chat conhecido.
fn ensure_group_session(state: &mut State, chat_id: &str) {
    let replace = match &state.call.group {
        None => true,
        Some(g) => g.chat_id != chat_id && !g.joined,
    };
    if replace {
        let title = title_for_chat(state, chat_id);
        state.call.group = Some(GroupSession::new(chat_id.to_string(), title));
    }
}

/// Descobre a group call do chat via `getFullChat`/`getFullChannel`
/// (`call` + `groupcall_default_join_as` do full).
async fn discover_group_call(
    state: &mut State,
    client: &Client,
    chat_id: &str,
) -> Result<Option<(GroupCallRef, Option<tl::enums::Peer>)>, String> {
    let Some(peer) = state.peers.get(chat_id).copied() else {
        return Err("chat desconhecido: recarregue a lista".into());
    };
    let result = match peer.id.kind() {
        PeerKind::Chat => {
            let chat_id_bare = peer.id.bare_id().ok_or("grupo sem id utilizável")?;
            client
                .invoke(&tl::functions::messages::GetFullChat {
                    chat_id: chat_id_bare,
                })
                .await
                .map_err(|e| format!("messages.getFullChat: {e}"))?
        }
        PeerKind::Channel => client
            .invoke(&tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::from(&peer),
            })
            .await
            .map_err(|e| format!("channels.getFullChannel: {e}"))?,
        PeerKind::User => {
            return Err("chamada de grupo é em grupo/canal; usuário usa chamada 1:1".into())
        }
    };
    let tl::enums::messages::ChatFull::Full(full) = result;
    register_users(state, &full.users);
    register_chats(state, &full.chats);
    let (call, default_join_as) = match &full.full_chat {
        tl::enums::ChatFull::Full(f) => (f.call.clone(), f.groupcall_default_join_as.clone()),
        tl::enums::ChatFull::ChannelFull(f) => {
            (f.call.clone(), f.groupcall_default_join_as.clone())
        }
        tl::enums::ChatFull::CommunityFull(_) => (None, None),
    };
    Ok(call
        .as_ref()
        .and_then(group_call_ref_from_tl)
        .map(|call_ref| (call_ref, default_join_as)))
}

/// Aplica o `groupCall` TL na sessão (contagem/título/agenda/versão).
fn apply_group_call_tl(session: &mut GroupSession, call: &tl::enums::GroupCall) {
    if let tl::enums::GroupCall::Call(c) = call {
        session.call_ref = Some(GroupCallRef {
            id: c.id,
            access_hash: c.access_hash,
        });
        session.participants_count = c.participants_count;
        session.call_title = c.title.clone();
        session.schedule_date = c.schedule_date;
        session.version = c.version;
        session.join_muted = c.join_muted;
    }
}

/// Upsert de participantes TL na sessão + máquina (left remove).
/// Nomes resolvidos antes de emprestar a sessão (borrow do State).
fn apply_participants(state: &mut State, participants: &[tl::enums::GroupCallParticipant]) {
    let mut prepared = Vec::with_capacity(participants.len());
    for participant in participants {
        let tl::enums::GroupCallParticipant::Participant(p) = participant;
        let (sig, mut item, left) = participant_from_tl(p);
        item.name = known_name(state, &item.chat_id).unwrap_or_else(|| {
            if item.is_self {
                "Você".into()
            } else {
                "Participante".into()
            }
        });
        prepared.push((sig, item, left));
    }
    let Some(session) = state.call.group.as_mut() else {
        return;
    };
    for (sig, item, left) in prepared {
        if left {
            session.participants.remove(&item.chat_id);
            session.machine.remove_participant(&sig.peer);
            continue;
        }
        if item.is_self {
            session.muted = item.muted;
            session.can_self_unmute = item.can_self_unmute;
        }
        session.participants.insert(item.chat_id.clone(), item);
        session.machine.upsert_participants(vec![sig]);
    }
}

/// Descobre + lê estado/participantes da group call do chat (sem
/// entrar). Emite GroupCallInfo + participantes. `false` = sem call.
async fn refresh_group_call(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    evt_tx: &Sender<Event>,
) -> Result<bool, String> {
    let discovered = discover_group_call(state, client, chat_id).await?;
    ensure_group_session(state, chat_id);
    let Some((call_ref, default_join_as)) = discovered else {
        if let Some(session) = state.call.group.as_mut() {
            if session.chat_id == chat_id && !session.joined {
                session.call_ref = None;
                session.participants.clear();
                session.participants_count = 0;
                session.schedule_date = None;
            }
        }
        emit_group_info(state, evt_tx);
        return Ok(false);
    };
    if let Some(session) = state.call.group.as_mut() {
        session.call_ref = Some(call_ref);
        if default_join_as.is_some() {
            session.default_join_as = default_join_as;
        }
    }
    let result = client
        .invoke(&tl::functions::phone::GetGroupCall {
            call: input_group_call(call_ref),
            limit: 100,
        })
        .await
        .map_err(|e| format!("phone.getGroupCall: {e}"))?;
    let tl::enums::phone::GroupCall::Call(wrapper) = result;
    register_users(state, &wrapper.users);
    register_chats(state, &wrapper.chats);
    if let tl::enums::GroupCall::Discarded(_) = wrapper.call {
        if let Some(session) = state.call.group.as_mut() {
            session.call_ref = None;
            session.participants.clear();
            session.participants_count = 0;
        }
        emit_group_info(state, evt_tx);
        return Ok(false);
    }
    if let Some(session) = state.call.group.as_mut() {
        apply_group_call_tl(session, &wrapper.call);
    }
    apply_participants(state, &wrapper.participants);
    // Paginação dos participantes (teto p/ não travar o loop).
    let mut offset = wrapper.participants_next_offset.clone();
    for _ in 0..5 {
        if offset.is_empty() {
            break;
        }
        let page = client
            .invoke(&tl::functions::phone::GetGroupParticipants {
                call: input_group_call(call_ref),
                ids: Vec::new(),
                sources: Vec::new(),
                offset: offset.clone(),
                limit: 100,
            })
            .await
            .map_err(|e| format!("phone.getGroupParticipants: {e}"))?;
        let tl::enums::phone::GroupParticipants::Participants(page) = page;
        register_users(state, &page.users);
        register_chats(state, &page.chats);
        offset = page.next_offset.clone();
        apply_participants(state, &page.participants);
    }
    emit_group_info(state, evt_tx);
    if let Some(session) = &state.call.group {
        let _ = evt_tx.send(Event::GroupCallParticipants {
            chat_id: session.chat_id.clone(),
            participants: session.participant_items(),
        });
    }
    Ok(true)
}

pub(super) async fn group_call_load(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    evt_tx: &Sender<Event>,
) {
    // Dentro da call de outro chat: só informa, sem tocar na sessão.
    if group_busy_other(state, chat_id) {
        match discover_group_call(state, client, chat_id).await {
            Ok(discovered) => {
                let _ = evt_tx.send(Event::GroupCallInfo {
                    chat_id: chat_id.to_string(),
                    active: discovered.is_some(),
                    scheduled: false,
                    participants_count: 0,
                    title: None,
                });
            }
            Err(e) => send_err(evt_tx, e),
        }
        return;
    }
    if let Err(e) = refresh_group_call(state, client, chat_id, evt_tx).await {
        send_err(evt_tx, e);
    }
}

/// `join_as`: default salvo do chat se permitido, senão o primeiro
/// peer de `phone.getGroupCallJoinAs`, senão nós mesmos.
async fn resolve_join_as(
    state: &mut State,
    client: &Client,
    chat_id: &str,
) -> tl::enums::InputPeer {
    let Some(peer) = state.peers.get(chat_id).copied() else {
        return tl::enums::InputPeer::PeerSelf;
    };
    let default_join_as = state
        .call
        .group
        .as_ref()
        .and_then(|g| g.default_join_as.clone());
    let result = client
        .invoke(&tl::functions::phone::GetGroupCallJoinAs {
            peer: tl::enums::InputPeer::from(peer),
        })
        .await;
    if let Ok(tl::enums::phone::JoinAsPeers::Peers(wrapper)) = result {
        register_users(state, &wrapper.users);
        register_chats(state, &wrapper.chats);
        let chosen = default_join_as
            .as_ref()
            .and_then(|default| {
                wrapper
                    .peers
                    .iter()
                    .find(|p| peer_chat_id(p) == peer_chat_id(default))
            })
            .or_else(|| wrapper.peers.first());
        if let Some(chosen) = chosen {
            return input_peer_from_sig(state, &peer_to_sig(chosen));
        }
    }
    // Sem lista utilizável: default do full ou nós mesmos.
    match &default_join_as {
        Some(default) => input_peer_from_sig(state, &peer_to_sig(default)),
        None => tl::enums::InputPeer::PeerSelf,
    }
}

pub(super) async fn group_call_join(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    params_json: String,
    ssrc: u32,
    muted: bool,
    evt_tx: &Sender<Event>,
) {
    let fail = |evt_tx: &Sender<Event>, message: String| {
        let _ = evt_tx.send(Event::GroupCallJoinFailed {
            chat_id: chat_id.to_string(),
            ssrc_duplicate: false,
            message,
        });
    };
    if state.call.p2p.is_some() {
        return fail(evt_tx, "já há uma chamada 1:1 em andamento".into());
    }
    if group_busy_other(state, chat_id) {
        return fail(evt_tx, "já estamos em outra chamada de grupo".into());
    }
    if ssrc == 0 {
        return fail(evt_tx, "SSRC inválido (0)".into());
    }
    // Rejoin no mesmo chat: o join anterior está superseded (SSRC
    // novo); se este falhar, não ficamos "dentro" de mentira.
    if let Some(session) = state.call.group.as_mut() {
        if session.chat_id == chat_id {
            session.joined = false;
        }
    }
    // Descobre (e já lê participantes); cria/inicia se não houver.
    match refresh_group_call(state, client, chat_id, evt_tx).await {
        Ok(true) => {}
        Ok(false) => {
            let Some(peer) = state.peers.get(chat_id).copied() else {
                return fail(evt_tx, "chat desconhecido: recarregue a lista".into());
            };
            if peer.id.kind() == PeerKind::User {
                return fail(
                    evt_tx,
                    "chamada de grupo é em grupo/canal; usuário usa chamada 1:1".into(),
                );
            }
            let created = client
                .invoke(&tl::functions::phone::CreateGroupCall {
                    rtmp_stream: false,
                    peer: tl::enums::InputPeer::from(peer),
                    random_id: random_i32(),
                    title: None,
                    schedule_date: None,
                })
                .await;
            match created {
                Ok(updates) => process_updates(state, &updates, evt_tx).await,
                Err(e) => return fail(evt_tx, format!("phone.createGroupCall: {e}")),
            }
            match refresh_group_call(state, client, chat_id, evt_tx).await {
                Ok(true) => {}
                Ok(false) => {
                    return fail(
                        evt_tx,
                        "chamada de grupo criada, mas não apareceu no chat".into(),
                    )
                }
                Err(e) => return fail(evt_tx, e),
            }
        }
        Err(e) => return fail(evt_tx, e),
    }
    // Agendada: só começa com startScheduledGroupCall.
    let scheduled = state.call.group.as_ref().is_some_and(|g| {
        g.schedule_date
            .is_some_and(|date| i64::from(date) > now_unix())
    });
    if scheduled {
        let Some(call_ref) = state.call.group.as_ref().and_then(|g| g.call_ref) else {
            return fail(evt_tx, "chamada agendada sem referência".into());
        };
        match client
            .invoke(&tl::functions::phone::StartScheduledGroupCall {
                call: input_group_call(call_ref),
            })
            .await
        {
            Ok(updates) => process_updates(state, &updates, evt_tx).await,
            Err(e) => return fail(evt_tx, format!("phone.startScheduledGroupCall: {e}")),
        }
        if let Err(e) = refresh_group_call(state, client, chat_id, evt_tx).await {
            return fail(evt_tx, e);
        }
    }
    let Some(call_ref) = state.call.group.as_ref().and_then(|g| g.call_ref) else {
        return fail(evt_tx, "sem group call ativa neste chat".into());
    };
    let join_as = resolve_join_as(state, client, chat_id).await;
    // Máquina nova a cada join/rejoin (SSRC novo), participantes
    // conhecidos reaplicados p/ pinagem SSRC -> peer.
    if let Some(session) = state.call.group.as_mut() {
        session.machine = GroupMachine::new();
        session.joined = false;
        session.muted = muted;
        session.started_unix = 0;
        session.last_connection_json = None;
        session.join_as = Some(join_as.clone());
        if let Err(e) = session.machine.begin_join(ssrc) {
            return fail(evt_tx, e.to_string());
        }
    }
    emit_group(state, evt_tx, CallPhase::Connecting);
    let request = CallRequest::JoinGroupCall {
        call: call_ref,
        join_as: input_peer_to_sig(&join_as),
        muted,
        video_stopped: false,
        invite_hash: None,
        params_json,
    };
    match execute(state, client, request).await {
        Ok(Executed::Updates(updates)) => {
            process_updates(state, &updates, evt_tx).await;
            let joined = state
                .call
                .group
                .as_ref()
                .is_some_and(|g| g.joined && g.chat_id == chat_id);
            if joined {
                emit_group(state, evt_tx, CallPhase::Connecting);
            } else {
                let _ = evt_tx.send(Event::Status(
                    "join enviado; aguardando o servidor (updateGroupCallConnection)".into(),
                ));
                emit_group(state, evt_tx, CallPhase::Connecting);
            }
        }
        Ok(_) => fail(evt_tx, "joinGroupCall retornou tipo inesperado".into()),
        Err(e) => {
            let duplicate = e.contains("GROUPCALL_SSRC_DUPLICATE");
            if let Some(session) = state.call.group.as_mut() {
                session.machine.on_join_failed(e.clone(), duplicate);
                session.joined = false;
            }
            let _ = evt_tx.send(Event::GroupCallJoinFailed {
                chat_id: chat_id.to_string(),
                ssrc_duplicate: duplicate,
                message: e,
            });
        }
    }
}

pub(super) async fn group_call_leave(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    let Some(session) = state.call.group.as_mut() else {
        send_err(evt_tx, "nenhuma chamada de grupo em andamento".into());
        return;
    };
    if !session.joined && !matches!(session.machine.state(), GroupState::Joining { .. }) {
        send_err(evt_tx, "não estamos dentro de uma chamada de grupo".into());
        return;
    }
    let chat_id = session.chat_id.clone();
    let title = session.title.clone();
    let call_ref = session.call_ref;
    let source = session.machine.begin_leave().ok();
    if let (Some(call_ref), Some(source)) = (call_ref, source) {
        match execute(
            state,
            client,
            CallRequest::LeaveGroupCall {
                call: call_ref,
                source,
            },
        )
        .await
        {
            Ok(Executed::Updates(updates)) => process_updates(state, &updates, evt_tx).await,
            Ok(_) => {}
            Err(e) => send_err(evt_tx, e),
        }
    }
    if let Some(session) = state.call.group.as_mut() {
        session.machine.on_left();
        session.joined = false;
        session.started_unix = 0;
        session.last_connection_json = None;
    }
    let _ = evt_tx.send(Event::CallEnded {
        chat_id: chat_id.clone(),
        title,
        reason: "você saiu da chamada".into(),
    });
    // Banner volta a refletir a call (segue ativa p/ os outros).
    let _ = refresh_group_call(state, client, &chat_id, evt_tx).await;
}

pub(super) async fn group_call_mute(
    state: &mut State,
    client: &Client,
    muted: bool,
    evt_tx: &Sender<Event>,
) {
    let (call_ref, participant) = match &state.call.group {
        Some(session) if session.joined => {
            let participant = session
                .join_as
                .as_ref()
                .map(input_peer_to_sig)
                .unwrap_or(SigPeer::SelfPeer);
            (session.call_ref, participant)
        }
        _ => {
            send_err(evt_tx, "não estamos dentro de uma chamada de grupo".into());
            return;
        }
    };
    let Some(call_ref) = call_ref else {
        send_err(evt_tx, "chamada de grupo sem referência".into());
        return;
    };
    match execute(
        state,
        client,
        CallRequest::EditGroupParticipant {
            call: call_ref,
            participant,
            muted: Some(muted),
            volume: None,
        },
    )
    .await
    {
        Ok(Executed::Updates(updates)) => {
            process_updates(state, &updates, evt_tx).await;
            if let Some(session) = state.call.group.as_mut() {
                session.muted = muted;
            }
            emit_group(state, evt_tx, CallPhase::Connecting);
        }
        Ok(_) => send_err(
            evt_tx,
            "editGroupCallParticipant retornou tipo inesperado".into(),
        ),
        Err(e) => {
            send_err(evt_tx, e);
            emit_group(state, evt_tx, CallPhase::Connecting);
        }
    }
}

pub(super) async fn group_call_check(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    let (chat_id, call_ref, ssrc) = match &state.call.group {
        Some(session) if session.joined => {
            let ssrc = match session.machine.state() {
                GroupState::Joined { ssrc, .. } => Some(*ssrc),
                _ => None,
            };
            (session.chat_id.clone(), session.call_ref, ssrc)
        }
        _ => return,
    };
    let (Some(call_ref), Some(ssrc)) = (call_ref, ssrc) else {
        return;
    };
    let lost = match execute(
        state,
        client,
        CallRequest::CheckGroupCall {
            call: call_ref,
            sources: vec![ssrc],
        },
    )
    .await
    {
        Ok(Executed::Sources(recognized)) => {
            let recognized: Vec<u32> = recognized.iter().map(|s| *s as u32).collect();
            match state.call.group.as_mut() {
                Some(session) => session.machine.on_check_sources(&recognized).is_some(),
                None => false,
            }
        }
        Ok(_) => false,
        // Erro RPC no check = rejoin (doc oficial de group calls).
        Err(_) => match state.call.group.as_mut() {
            Some(session) => session.machine.on_connection_lost().is_some(),
            None => false,
        },
    };
    if lost {
        if let Some(session) = state.call.group.as_mut() {
            session.joined = false;
        }
        let _ = evt_tx.send(Event::GroupCallConnectionLost { chat_id });
    }
}

// ---------------------------------------------------------------------
// Updates crus de chamada (stream + varredura de invoke)
// ---------------------------------------------------------------------

/// Consome updates de chamada; `false` = não é nosso (segue o fluxo
/// normal de presença/recibo/reação do service).
pub(super) async fn handle_call_update(
    state: &mut State,
    raw: &tl::enums::Update,
    evt_tx: &Sender<Event>,
) -> bool {
    match raw {
        tl::enums::Update::PhoneCall(update) => {
            process_phone_call(state, &update.phone_call, evt_tx).await;
            true
        }
        tl::enums::Update::PhoneCallSignalingData(update) => {
            signaling_data(state, update, evt_tx).await;
            true
        }
        tl::enums::Update::GroupCall(update) => {
            group_call_update(state, update, evt_tx);
            true
        }
        tl::enums::Update::GroupCallParticipants(update) => {
            participants_update(state, update, evt_tx);
            true
        }
        tl::enums::Update::GroupCallConnection(update) => {
            connection_update(state, update, evt_tx);
            true
        }
        // Conferência E2E / mensagens na call: fora de escopo, mas são
        // nossos — não cair no descarte genérico nem virar reação.
        tl::enums::Update::GroupCallChainBlocks(_)
        | tl::enums::Update::GroupCallMessage(_)
        | tl::enums::Update::GroupCallEncryptedMessage(_)
        | tl::enums::Update::DeleteGroupCallMessages(_) => true,
        _ => false,
    }
}

fn group_call_update(
    state: &mut State,
    update: &tl::types::UpdateGroupCall,
    evt_tx: &Sender<Event>,
) {
    let chat_id = update.peer.as_ref().and_then(peer_chat_id);
    match &update.call {
        tl::enums::GroupCall::Discarded(discarded) => {
            let ours = state.call.group.as_ref().is_some_and(|g| {
                g.call_ref.map(|c| c.id) == Some(discarded.id)
                    || chat_id.as_deref() == Some(g.chat_id.as_str())
            });
            if ours {
                if let Some(session) = state.call.group.take() {
                    if session.joined {
                        let _ = evt_tx.send(Event::CallEnded {
                            chat_id: session.chat_id.clone(),
                            title: session.title.clone(),
                            reason: "chamada de grupo encerrada".into(),
                        });
                    }
                    let _ = evt_tx.send(Event::GroupCallInfo {
                        chat_id: session.chat_id,
                        active: false,
                        scheduled: false,
                        participants_count: 0,
                        title: None,
                    });
                }
            } else if let Some(chat_id) = chat_id {
                let _ = evt_tx.send(Event::GroupCallInfo {
                    chat_id,
                    active: false,
                    scheduled: false,
                    participants_count: 0,
                    title: None,
                });
            }
        }
        tl::enums::GroupCall::Call(call) => {
            // Sessão de outro chat dentro da call: só informa o banner.
            if let Some(chat_id) = &chat_id {
                if group_busy_other(state, chat_id) {
                    let _ = evt_tx.send(Event::GroupCallInfo {
                        chat_id: chat_id.clone(),
                        active: true,
                        scheduled: call
                            .schedule_date
                            .is_some_and(|date| i64::from(date) > now_unix()),
                        participants_count: call.participants_count,
                        title: call.title.clone(),
                    });
                    return;
                }
                ensure_group_session(state, chat_id);
            }
            let Some(session) = state.call.group.as_mut() else {
                return;
            };
            // Update sem peer só vale p/ a sessão atual (mesma call).
            if chat_id.is_none()
                && session.call_ref.map(|c| c.id) != Some(call.id)
                && session.call_ref.is_some()
            {
                return;
            }
            apply_group_call_tl(session, &update.call);
            let joined = session.joined;
            emit_group_info(state, evt_tx);
            if joined {
                emit_group(state, evt_tx, CallPhase::Connecting);
            }
        }
    }
}

fn participants_update(
    state: &mut State,
    update: &tl::types::UpdateGroupCallParticipants,
    evt_tx: &Sender<Event>,
) {
    let call_id = group_call_ref_from_tl(&update.call).map(|c| c.id);
    let ours = state
        .call
        .group
        .as_ref()
        .is_some_and(|g| g.call_ref.map(|c| c.id) == call_id || g.call_ref.is_none());
    if !ours {
        return;
    }
    if let Some(session) = state.call.group.as_mut() {
        session.version = update.version;
        if session.call_ref.is_none() {
            session.call_ref = group_call_ref_from_tl(&update.call);
        }
    }
    apply_participants(state, &update.participants);
    if let Some(session) = &state.call.group {
        let joined = session.joined;
        let _ = evt_tx.send(Event::GroupCallParticipants {
            chat_id: session.chat_id.clone(),
            participants: session.participant_items(),
        });
        if joined {
            emit_group(state, evt_tx, CallPhase::Connecting);
        } else {
            emit_group_info(state, evt_tx);
        }
    }
}

fn connection_update(
    state: &mut State,
    update: &tl::types::UpdateGroupCallConnection,
    evt_tx: &Sender<Event>,
) {
    if update.presentation {
        return; // screen-share: fora de escopo
    }
    let tl::enums::DataJson::Json(params) = &update.params;
    let params_json = params.data.clone();
    let Some(session) = state.call.group.as_mut() else {
        return;
    };
    if session.last_connection_json.as_deref() == Some(params_json.as_str()) {
        return; // mesmo envelope via invoke + stream
    }
    let chat_id = session.chat_id.clone();
    match session.machine.on_connection(&params_json) {
        Ok(()) => {
            session.joined = true;
            session.started_unix = now_unix();
            session.last_connection_json = Some(params_json.clone());
            let _ = evt_tx.send(Event::GroupCallConnection {
                chat_id,
                params_json,
            });
            emit_group(state, evt_tx, CallPhase::Connecting);
        }
        Err(e) => {
            // Já joined e veio envelope novo (renegociação) ou modo
            // não suportado (stream/RTMP): entrega à mídia decidir,
            // salvo erro de parse que a mídia também rejeitaria.
            let already_joined = matches!(session.machine.state(), GroupState::Joined { .. });
            if already_joined {
                session.last_connection_json = Some(params_json.clone());
                let _ = evt_tx.send(Event::GroupCallConnection {
                    chat_id,
                    params_json,
                });
            } else {
                session.joined = false;
                let _ = evt_tx.send(Event::GroupCallJoinFailed {
                    chat_id,
                    ssrc_duplicate: false,
                    message: e.to_string(),
                });
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn protocolo_roundtrip_tl() {
        let protocol = SigProtocol::p2p();
        let tl = protocol_to_tl(&protocol);
        assert_eq!(protocol_from_tl(&tl), protocol);
        assert!(protocol.supports_v2_p2p());
    }

    #[test]
    fn motivos_e_conexoes_tl() {
        for reason in [
            SigReason::Missed,
            SigReason::Disconnect,
            SigReason::Hangup,
            SigReason::Busy,
        ] {
            assert_eq!(reason_from_tl(&reason_to_tl(reason)), Some(reason));
        }
        let migrate = tl::enums::PhoneCallDiscardReason::MigrateConferenceCall(
            tl::types::PhoneCallDiscardReasonMigrateConferenceCall { slug: "abc".into() },
        );
        assert_eq!(reason_from_tl(&migrate), None);
        assert_eq!(
            reason_label(Some(&tl::enums::PhoneCallDiscardReason::Busy)),
            "ocupado"
        );

        let webrtc = tl::enums::PhoneConnection::Webrtc(tl::types::PhoneConnectionWebrtc {
            turn: true,
            stun: true,
            id: 7,
            ip: "91.108.56.1".into(),
            ipv6: String::new(),
            port: 14001,
            username: "u".into(),
            password: "p".into(),
        });
        assert_eq!(connection_from_tl(&webrtc).id(), 7);
        let reflector = tl::enums::PhoneConnection::Connection(tl::types::PhoneConnection {
            tcp: false,
            id: 8,
            ip: "91.108.56.2".into(),
            ipv6: String::new(),
            port: 14002,
            peer_tag: vec![1, 2, 3],
        });
        assert!(matches!(
            connection_from_tl(&reflector),
            SigConnection::Reflector { id: 8, .. }
        ));
    }

    #[test]
    fn stun_servers_so_webrtc_com_stun() {
        let webrtc = |ip: &str, ipv6: &str, port: i32, stun: bool| SigConnection::Webrtc {
            id: 1,
            ip: ip.into(),
            ipv6: ipv6.into(),
            port,
            username: "u".into(),
            password: "p".into(),
            turn: true,
            stun,
        };
        let endpoints = vec![
            webrtc("91.108.56.1", "2001:db8::1", 14001, true),
            webrtc("91.108.56.2", "", 14002, false), // só TURN: fora
            webrtc("", "", 14003, true),             // sem host: fora
            webrtc("91.108.56.3", "", 0, true),      // porta inválida
            webrtc("91.108.56.1", "", 14001, true),  // duplicado
            SigConnection::Reflector {
                id: 2,
                ip: "91.108.56.4".into(),
                ipv6: String::new(),
                port: 14004,
                peer_tag: vec![1],
            },
        ];
        assert_eq!(
            stun_servers(&endpoints),
            vec![
                ("91.108.56.1".to_string(), 14001),
                ("2001:db8::1".to_string(), 14001),
            ]
        );
        assert!(stun_servers(&[]).is_empty());
    }

    #[test]
    fn participante_tl_vira_modelo_e_item() {
        let p = tl::types::GroupCallParticipant {
            muted: true,
            left: false,
            can_self_unmute: false,
            just_joined: true,
            versioned: false,
            min: false,
            muted_by_you: false,
            volume_by_admin: false,
            is_self: true,
            video_joined: false,
            peer: tl::types::PeerUser { user_id: 42 }.into(),
            date: 100,
            active_date: Some(101),
            // SSRC com bit alto: int32 negativo no TL, u32 na mídia.
            source: -1,
            volume: Some(10_000),
            about: None,
            raise_hand_rating: None,
            video: Some(
                tl::types::GroupCallParticipantVideo {
                    paused: false,
                    endpoint: "ep".into(),
                    source_groups: vec![tl::types::GroupCallParticipantVideoSourceGroup {
                        semantics: "SIM".into(),
                        sources: vec![11, 12],
                    }
                    .into()],
                    audio_source: Some(13),
                }
                .into(),
            ),
            presentation: None,
            paid_stars_total: None,
        };
        let (sig, item, left) = participant_from_tl(&p);
        assert!(!left);
        assert_eq!(sig.source, Some(u32::MAX));
        assert_eq!(sig.peer.key(), "user:42");
        assert_eq!(item.chat_id, "42");
        assert!(item.is_self && item.muted && !item.can_self_unmute);
        let video = sig.video.expect("video");
        assert_eq!(video.ssrcs, vec![11, 12, 13]);
        assert_eq!(video.ssrc_groups[0].semantics, "SIM");
    }

    #[test]
    fn varredura_de_updates_de_invoke() {
        let connection =
            tl::enums::Update::GroupCallConnection(tl::types::UpdateGroupCallConnection {
                presentation: false,
                params: tl::types::DataJson {
                    data: "{\"transport\":{}}".into(),
                }
                .into(),
            });
        let updates = tl::enums::Updates::Updates(tl::types::Updates {
            updates: vec![connection],
            users: Vec::new(),
            chats: Vec::new(),
            date: 0,
            seq: 0,
        });
        let inner = updates_inner(&updates);
        assert_eq!(inner.len(), 1);
        assert!(matches!(
            inner[0],
            tl::enums::Update::GroupCallConnection(_)
        ));
        assert!(updates_inner(&tl::enums::Updates::TooLong).is_empty());
    }

    #[test]
    fn peers_sig_e_tl() {
        let user = tl::enums::Peer::User(tl::types::PeerUser { user_id: 42 });
        assert_eq!(peer_chat_id(&user).as_deref(), Some("42"));
        assert_eq!(peer_to_sig(&user).key(), "user:42");
        let channel = tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 123 });
        assert_eq!(peer_chat_id(&channel).as_deref(), Some("-1000000000123"));
        assert_eq!(
            sig_peer_chat_id(&SigPeer::Channel {
                id: 123,
                access_hash: 9
            })
            .as_deref(),
            Some("-1000000000123")
        );
        let input = tl::enums::InputPeer::User(tl::types::InputPeerUser {
            user_id: 42,
            access_hash: 9,
        });
        assert_eq!(
            input_peer_to_sig(&input),
            SigPeer::User {
                id: 42,
                access_hash: 9
            }
        );
        assert_eq!(
            input_peer_to_sig(&tl::enums::InputPeer::PeerSelf),
            SigPeer::SelfPeer
        );
        assert!(input_user_from_sig(&SigPeer::Chat { id: 1 }).is_err());
    }

    #[test]
    fn fases_e_lista_de_participantes() {
        assert_eq!(p2p_phase(&P2pState::Requesting), CallPhase::Calling);
        assert_eq!(p2p_phase(&P2pState::Ringing), CallPhase::Ringing);
        assert_eq!(p2p_phase(&P2pState::Established), CallPhase::Active);
        assert_eq!(
            p2p_phase(&P2pState::Discarded { reason: None }),
            CallPhase::Ended
        );

        let mut session = GroupSession::new("-100123".into(), "Grupo".into());
        for (chat_id, name, is_self, muted) in [
            ("2", "Bia", false, false),
            ("1", "Você", true, true),
            ("3", "Ana", false, true),
        ] {
            session.participants.insert(
                chat_id.into(),
                ParticipantState {
                    chat_id: chat_id.into(),
                    name: name.into(),
                    source: None,
                    muted,
                    can_self_unmute: true,
                    is_self,
                    volume: None,
                    video_sources: Vec::new(),
                },
            );
        }
        let items = session.participant_items();
        assert_eq!(items[0].name, "Você", "nós primeiro");
        assert_eq!(items[1].name, "Bia", "quem pode falar antes de mutado");
        assert_eq!(items[2].name, "Ana");
    }
}

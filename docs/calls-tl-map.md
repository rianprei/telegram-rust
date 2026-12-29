# Mapa TL de chamadas — grammers 0.12 (layer 233)

Pesquisa somente-leitura (frente C). Fontes conferidas localmente:

- `~/.cargo/registry/src/index.crates.io-*/grammers-tl-types-0.12.0/tl/api.tl`
  (primeira linha: `// LAYER 233`; `tl::LAYER == 233` no código gerado) e o
  código Rust gerado em build (`target/debug/build/grammers-tl-types/*/out/
  generated_{types,enums,functions}.rs` — gerado por `build.rs`, não vem
  pronto no crate).
- `grammers-client-0.12.0/src/` (grep: **zero** ocorrências de
  `phoneCall|groupCall|requestCall|joinGroupCall` — não há nenhum helper
  de chamada de alto nível; tudo é TL cru via `Client::invoke`).
- Docs oficiais: https://core.telegram.org/api/calls ,
  https://core.telegram.org/api/group-calls ,
  https://core.telegram.org/method/phone.joinGroupCall
  (a doc pública está no layer 225; os construtores citados são idênticos
  aos do layer 233 local, salvo `channelFull`, que ganhou campos — ver §6).
- Projeto: `crates/core/src/service.rs` (3568 linhas), `model.rs`, `lib.rs`,
  `secret.rs`, `surface_account.rs`.

Convenções de nome no grammers (valem para tudo abaixo):

- `use grammers_client::tl;` — `grammers-client` re-exporta
  `grammers_tl_types as tl` (`lib.rs:117`). Não precisa adicionar
  `grammers-tl-types` ao `Cargo.toml` do core.
- Construtor TL `fooBar` → `tl::types::FooBar` (struct, campos `pub`);
  tipo boxed `FooBar` → `tl::enums::FooBar` (enum, variantes = construtores
  sem o prefixo do tipo: `phoneCallRequested` → `enums::PhoneCall::Requested
  (types::PhoneCallRequested)`).
- Função `phone.joinGroupCall` → `tl::functions::phone::JoinGroupCall`;
  retorno é o `type Return` do `impl tl::RemoteCall`.
- Flags `flags.N?true` → campo `bool`; `flags.N?T` → `Option<T>`;
  `Bool` → `bool` (e `Option<bool>` quando condicional); `long`→`i64`,
  `int`→`i32`, `bytes`→`Vec<u8>`, `int256`→`[u8; 32]`, `string`→`String`,
  `Vector<T>`→`Vec<T>`.
- `From<types::X> for enums::X` existe (feature `impl-from-type`, default),
  então `tl::types::InputGroupCall { id, access_hash }.into()` funciona
  onde se espera `enums::InputGroupCall` — mesmo padrão já usado no
  `service.rs` (ex.: `InputMediaDocument{...}.into()`, linha ~847).
- Renomeações: campo TL `self` → `is_self` (`GroupCallParticipant`);
  `type` → `r#type` (não ocorre em chamadas).

---

## 1. Inventário TL exato (layer 233)

### 1.1 Funções `phone.*` — `tl::functions::phone::*`

Assinatura TL (api.tl linhas 3122–3164) + struct Rust + retorno:

```tl
phone.getCallConfig#55451fa9 = DataJSON;
phone.requestCall#42ff96ed flags:# video:flags.0?true user_id:InputUser random_id:int g_a_hash:bytes protocol:PhoneCallProtocol = phone.PhoneCall;
phone.acceptCall#3bd2b4a0 peer:InputPhoneCall g_b:bytes protocol:PhoneCallProtocol = phone.PhoneCall;
phone.confirmCall#2efe1722 peer:InputPhoneCall g_a:bytes key_fingerprint:long protocol:PhoneCallProtocol = phone.PhoneCall;
phone.receivedCall#17d54f61 peer:InputPhoneCall = Bool;
phone.discardCall#b2cbc1c0 flags:# video:flags.0?true peer:InputPhoneCall duration:int reason:PhoneCallDiscardReason connection_id:long = Updates;
phone.setCallRating#59ead627 flags:# user_initiative:flags.0?true peer:InputPhoneCall rating:int comment:string = Updates;
phone.saveCallDebug#277add7e peer:InputPhoneCall debug:DataJSON = Bool;
phone.sendSignalingData#ff7a9383 peer:InputPhoneCall data:bytes = Bool;
phone.createGroupCall#48cdc6d8 flags:# rtmp_stream:flags.2?true peer:InputPeer random_id:int title:flags.0?string schedule_date:flags.1?int = Updates;
phone.joinGroupCall#8fb53057 flags:# muted:flags.0?true video_stopped:flags.2?true call:InputGroupCall join_as:InputPeer invite_hash:flags.1?string public_key:flags.3?int256 block:flags.3?bytes params:DataJSON = Updates;
phone.leaveGroupCall#500377f9 call:InputGroupCall source:int = Updates;
phone.inviteToGroupCall#7b393160 call:InputGroupCall users:Vector<InputUser> = Updates;
phone.discardGroupCall#7a777135 call:InputGroupCall = Updates;
phone.toggleGroupCallSettings#974392f2 flags:# reset_invite_hash:flags.1?true call:InputGroupCall join_muted:flags.0?Bool messages_enabled:flags.2?Bool send_paid_messages_stars:flags.3?long = Updates;
phone.getGroupCall#41845db call:InputGroupCall limit:int = phone.GroupCall;
phone.getGroupParticipants#c558d8ab call:InputGroupCall ids:Vector<InputPeer> sources:Vector<int> offset:string limit:int = phone.GroupParticipants;
phone.checkGroupCall#b59cf977 call:InputGroupCall sources:Vector<int> = Vector<int>;
phone.toggleGroupCallRecord#f128c708 flags:# start:flags.0?true video:flags.2?true call:InputGroupCall title:flags.1?string video_portrait:flags.2?Bool = Updates;
phone.editGroupCallParticipant#a5273abf flags:# call:InputGroupCall participant:InputPeer muted:flags.0?Bool volume:flags.1?int raise_hand:flags.2?Bool video_stopped:flags.3?Bool video_paused:flags.4?Bool presentation_paused:flags.5?Bool = Updates;
phone.editGroupCallTitle#1ca6ac0a call:InputGroupCall title:string = Updates;
phone.getGroupCallJoinAs#ef7c213a peer:InputPeer = phone.JoinAsPeers;
phone.exportGroupCallInvite#e6aa647f flags:# can_self_unmute:flags.0?true call:InputGroupCall = phone.ExportedGroupCallInvite;
phone.toggleGroupCallStartSubscription#219c34e6 call:InputGroupCall subscribed:Bool = Updates;
phone.startScheduledGroupCall#5680e342 call:InputGroupCall = Updates;
phone.saveDefaultGroupCallJoinAs#575e1f8c peer:InputPeer join_as:InputPeer = Bool;
phone.joinGroupCallPresentation#cbea6bc4 call:InputGroupCall params:DataJSON = Updates;
phone.leaveGroupCallPresentation#1c50d144 call:InputGroupCall = Updates;
phone.getGroupCallStreamChannels#1ab21940 call:InputGroupCall = phone.GroupCallStreamChannels;
phone.getGroupCallStreamRtmpUrl#5af4c73a flags:# live_story:flags.0?true peer:InputPeer revoke:Bool = phone.GroupCallStreamRtmpUrl;
phone.saveCallLog#41248786 peer:InputPhoneCall file:InputFile = Bool;
phone.createConferenceCall#7d0444bb flags:# muted:flags.0?true video_stopped:flags.2?true join:flags.3?true random_id:int public_key:flags.3?int256 block:flags.3?bytes params:flags.3?DataJSON = Updates;
phone.deleteConferenceCallParticipants#8ca60525 flags:# only_left:flags.0?true kick:flags.1?true call:InputGroupCall ids:Vector<long> block:bytes = Updates;
phone.sendConferenceCallBroadcast#c6701900 call:InputGroupCall block:bytes = Updates;
phone.inviteConferenceCallParticipant#bcf22685 flags:# video:flags.0?true call:InputGroupCall user_id:InputUser = Updates;
phone.declineConferenceCallInvite#3c479971 msg_id:int = Updates;
phone.getGroupCallChainBlocks#ee9f88a6 call:InputGroupCall sub_chain_id:int offset:int limit:int = Updates;
phone.sendGroupCallMessage#b1d11410 flags:# call:InputGroupCall random_id:long message:TextWithEntities allow_paid_stars:flags.0?long send_as:flags.1?InputPeer = Updates;
phone.sendGroupCallEncryptedMessage#e5afa56d call:InputGroupCall encrypted_message:bytes = Bool;
phone.deleteGroupCallMessages#f64f54f7 flags:# report_spam:flags.0?true call:InputGroupCall messages:Vector<int> = Updates;
phone.deleteGroupCallParticipantMessages#1dbfeca0 flags:# report_spam:flags.0?true call:InputGroupCall participant:InputPeer = Updates;
phone.getGroupCallStars#6f636302 call:InputGroupCall = phone.GroupCallStars;
phone.saveDefaultSendAs#4167add1 call:InputGroupCall send_as:InputPeer = Bool;
```

Structs Rust correspondentes (campos exatos, do código gerado):

```rust
// tl::functions::phone::*
pub struct GetCallConfig {}                                    // -> enums::DataJson
pub struct RequestCall { pub video: bool, pub user_id: enums::InputUser,
    pub random_id: i32, pub g_a_hash: Vec<u8>,
    pub protocol: enums::PhoneCallProtocol }                   // -> enums::phone::PhoneCall
pub struct AcceptCall { pub peer: enums::InputPhoneCall, pub g_b: Vec<u8>,
    pub protocol: enums::PhoneCallProtocol }                   // -> enums::phone::PhoneCall
pub struct ConfirmCall { pub peer: enums::InputPhoneCall, pub g_a: Vec<u8>,
    pub key_fingerprint: i64, pub protocol: enums::PhoneCallProtocol }
                                                               // -> enums::phone::PhoneCall
pub struct ReceivedCall { pub peer: enums::InputPhoneCall }    // -> bool
pub struct DiscardCall { pub video: bool, pub peer: enums::InputPhoneCall,
    pub duration: i32, pub reason: enums::PhoneCallDiscardReason,
    pub connection_id: i64 }                                   // -> enums::Updates
pub struct SetCallRating { pub user_initiative: bool,
    pub peer: enums::InputPhoneCall, pub rating: i32,
    pub comment: String }                                      // -> enums::Updates
pub struct SaveCallDebug { pub peer: enums::InputPhoneCall,
    pub debug: enums::DataJson }                               // -> bool
pub struct SendSignalingData { pub peer: enums::InputPhoneCall,
    pub data: Vec<u8> }                                        // -> bool
pub struct CreateGroupCall { pub rtmp_stream: bool, pub peer: enums::InputPeer,
    pub random_id: i32, pub title: Option<String>,
    pub schedule_date: Option<i32> }                           // -> enums::Updates
pub struct JoinGroupCall { pub muted: bool, pub video_stopped: bool,
    pub call: enums::InputGroupCall, pub join_as: enums::InputPeer,
    pub invite_hash: Option<String>, pub public_key: Option<[u8; 32]>,
    pub block: Option<Vec<u8>>, pub params: enums::DataJson }  // -> enums::Updates
pub struct LeaveGroupCall { pub call: enums::InputGroupCall,
    pub source: i32 }                                          // -> enums::Updates
pub struct InviteToGroupCall { pub call: enums::InputGroupCall,
    pub users: Vec<enums::InputUser> }                         // -> enums::Updates
pub struct DiscardGroupCall { pub call: enums::InputGroupCall }// -> enums::Updates
pub struct ToggleGroupCallSettings { pub reset_invite_hash: bool,
    pub call: enums::InputGroupCall, pub join_muted: Option<bool>,
    pub messages_enabled: Option<bool>,
    pub send_paid_messages_stars: Option<i64> }                // -> enums::Updates
pub struct GetGroupCall { pub call: enums::InputGroupCall,
    pub limit: i32 }                                           // -> enums::phone::GroupCall
pub struct GetGroupParticipants { pub call: enums::InputGroupCall,
    pub ids: Vec<enums::InputPeer>, pub sources: Vec<i32>,
    pub offset: String, pub limit: i32 }                       // -> enums::phone::GroupParticipants
pub struct CheckGroupCall { pub call: enums::InputGroupCall,
    pub sources: Vec<i32> }                                    // -> Vec<i32>
pub struct EditGroupCallParticipant { pub call: enums::InputGroupCall,
    pub participant: enums::InputPeer, pub muted: Option<bool>,
    pub volume: Option<i32>, pub raise_hand: Option<bool>,
    pub video_stopped: Option<bool>, pub video_paused: Option<bool>,
    pub presentation_paused: Option<bool> }                    // -> enums::Updates
pub struct StartScheduledGroupCall { pub call: enums::InputGroupCall }
                                                               // -> enums::Updates
pub struct GetGroupCallJoinAs { pub peer: enums::InputPeer }   // -> enums::phone::JoinAsPeers
pub struct ExportGroupCallInvite { pub can_self_unmute: bool,
    pub call: enums::InputGroupCall }                          // -> enums::phone::ExportedGroupCallInvite
pub struct ToggleGroupCallStartSubscription {
    pub call: enums::InputGroupCall, pub subscribed: bool }    // -> enums::Updates
pub struct JoinGroupCallPresentation { pub call: enums::InputGroupCall,
    pub params: enums::DataJson }                              // -> enums::Updates
pub struct LeaveGroupCallPresentation { pub call: enums::InputGroupCall }
                                                               // -> enums::Updates
pub struct CreateConferenceCall { pub muted: bool, pub video_stopped: bool,
    pub join: bool, pub random_id: i32,
    pub public_key: Option<[u8; 32]>, pub block: Option<Vec<u8>>,
    pub params: Option<enums::DataJson> }                      // -> enums::Updates
```

Todas as funções pedidas na tarefa existem: `requestCall`, `acceptCall`,
`confirmCall`, `discardCall`, `receivedCall`, `setCallRating`,
`saveCallDebug`, `getGroupCall`, `createGroupCall`, `joinGroupCall`,
`leaveGroupCall`, `editGroupCallParticipant`, `checkGroupCall`,
`getGroupParticipants`, `toggleGroupCallSettings`,
`startScheduledGroupCall` — mais `sendSignalingData`, `getCallConfig`
(deprecated, era config p/ libtgvoip), apresentação, conferência E2E,
mensagens na chamada etc.

### 1.2 Tipos 1:1

```rust
// tl::enums::PhoneCall
pub enum PhoneCall {
    Empty(types::PhoneCallEmpty),
    Waiting(types::PhoneCallWaiting),
    Requested(types::PhoneCallRequested),
    Accepted(types::PhoneCallAccepted),
    Call(types::PhoneCall),            // <- construtor phoneCall#30535af5
    Discarded(types::PhoneCallDiscarded),
}

pub struct PhoneCallEmpty { pub id: i64 }
pub struct PhoneCallWaiting {          // retorno do requestCall p/ quem liga
    pub video: bool, pub id: i64, pub access_hash: i64, pub date: i32,
    pub admin_id: i64, pub participant_id: i64,
    pub protocol: enums::PhoneCallProtocol, pub receive_date: Option<i32> }
pub struct PhoneCallRequested {        // update p/ quem recebe
    pub video: bool, pub id: i64, pub access_hash: i64, pub date: i32,
    pub admin_id: i64, pub participant_id: i64, pub g_a_hash: Vec<u8>,
    pub protocol: enums::PhoneCallProtocol }
pub struct PhoneCallAccepted {         // retorno do acceptCall + update p/ quem ligou
    pub video: bool, pub id: i64, pub access_hash: i64, pub date: i32,
    pub admin_id: i64, pub participant_id: i64, pub g_b: Vec<u8>,
    pub protocol: enums::PhoneCallProtocol }
pub struct PhoneCall {                 // estado final, os dois lados
    pub p2p_allowed: bool, pub video: bool, pub conference_supported: bool,
    pub id: i64, pub access_hash: i64, pub date: i32, pub admin_id: i64,
    pub participant_id: i64, pub g_a_or_b: Vec<u8>, pub key_fingerprint: i64,
    pub protocol: enums::PhoneCallProtocol,
    pub connections: Vec<enums::PhoneConnection>, pub start_date: i32,
    pub custom_parameters: Option<enums::DataJson> }
pub struct PhoneCallDiscarded {
    pub need_rating: bool, pub need_debug: bool, pub video: bool,
    pub id: i64, pub reason: Option<enums::PhoneCallDiscardReason>,
    pub duration: Option<i32> }

pub struct InputPhoneCall { pub id: i64, pub access_hash: i64 }
// enums::InputPhoneCall::Call(types::InputPhoneCall)  (variante única)

pub struct PhoneCallProtocol {
    pub udp_p2p: bool, pub udp_reflector: bool,
    pub min_layer: i32, pub max_layer: i32,
    pub library_versions: Vec<String> }
// enums::PhoneCallProtocol::Protocol(types::PhoneCallProtocol)

// tl::enums::PhoneConnection
pub enum PhoneConnection {
    Connection(types::PhoneConnection),        // legado libtgvoip (reflector)
    Webrtc(types::PhoneConnectionWebrtc),      // tgcalls atual
}
pub struct PhoneConnection { pub tcp: bool, pub id: i64, pub ip: String,
    pub ipv6: String, pub port: i32, pub peer_tag: Vec<u8> }
pub struct PhoneConnectionWebrtc { pub turn: bool, pub stun: bool,
    pub id: i64, pub ip: String, pub ipv6: String, pub port: i32,
    pub username: String, pub password: String }

// tl::enums::PhoneCallDiscardReason
pub enum PhoneCallDiscardReason {
    Missed, Disconnect, Hangup, Busy,
    MigrateConferenceCall(types::PhoneCallDiscardReasonMigrateConferenceCall),
}
pub struct PhoneCallDiscardReasonMigrateConferenceCall { pub slug: String }

// retorno de request/accept/confirm: enums::phone::PhoneCall
pub enum /* enums::phone:: */ PhoneCall { Call(types::phone::PhoneCall) }
pub struct /* types::phone:: */ PhoneCall {
    pub phone_call: enums::PhoneCall, pub users: Vec<enums::User> }
```

Atenção à colisão de nomes: `tl::types::PhoneCall` (construtor final),
`tl::enums::PhoneCall` (boxed) e `tl::types::phone::PhoneCall` /
`tl::enums::phone::PhoneCall` (wrapper `phone.phoneCall` com `users`).
Idem `GroupCall` (§1.3). Qualificar sempre.

### 1.3 Tipos group call

```rust
// tl::enums::GroupCall
pub enum GroupCall {
    Discarded(types::GroupCallDiscarded),
    Call(types::GroupCall),
}
pub struct GroupCallDiscarded { pub id: i64, pub access_hash: i64,
    pub duration: i32 }
pub struct GroupCall {
    pub join_muted: bool, pub can_change_join_muted: bool,
    pub join_date_asc: bool, pub schedule_start_subscribed: bool,
    pub can_start_video: bool, pub record_video_active: bool,
    pub rtmp_stream: bool, pub listeners_hidden: bool,
    pub conference: bool, pub creator: bool, pub messages_enabled: bool,
    pub can_change_messages_enabled: bool, pub min: bool,
    pub id: i64, pub access_hash: i64, pub participants_count: i32,
    pub title: Option<String>, pub stream_dc_id: Option<i32>,
    pub record_start_date: Option<i32>, pub schedule_date: Option<i32>,
    pub unmuted_video_count: Option<i32>, pub unmuted_video_limit: i32,
    pub version: i32, pub invite_link: Option<String>,
    pub send_paid_messages_stars: Option<i64>,
    pub default_send_as: Option<enums::Peer> }

// tl::enums::InputGroupCall
pub enum InputGroupCall {
    Call(types::InputGroupCall),                       // id + access_hash
    Slug(types::InputGroupCallSlug),                   // link/conferência
    InviteMessage(types::InputGroupCallInviteMessage), // msg_id do convite
}
pub struct InputGroupCall { pub id: i64, pub access_hash: i64 }
pub struct InputGroupCallSlug { pub slug: String }
pub struct InputGroupCallInviteMessage { pub msg_id: i32 }

// tl::enums::GroupCallParticipant::Participant(types::GroupCallParticipant)
pub struct GroupCallParticipant {
    pub muted: bool, pub left: bool, pub can_self_unmute: bool,
    pub just_joined: bool, pub versioned: bool, pub min: bool,
    pub muted_by_you: bool, pub volume_by_admin: bool,
    pub is_self: bool,              // TL: self (flags.12)
    pub video_joined: bool,
    pub peer: enums::Peer,          // PeerUser/PeerChat/PeerChannel
    pub date: i32, pub active_date: Option<i32>,
    pub source: i32,                // SSRC de áudio principal (source ID)
    pub volume: Option<i32>, pub about: Option<String>,
    pub raise_hand_rating: Option<i64>,
    pub video: Option<enums::GroupCallParticipantVideo>,
    pub presentation: Option<enums::GroupCallParticipantVideo>,
    pub paid_stars_total: Option<i64> }

pub struct GroupCallParticipantVideo {
    pub paused: bool, pub endpoint: String,
    pub source_groups: Vec<enums::GroupCallParticipantVideoSourceGroup>,
    pub audio_source: Option<i32> }
pub struct GroupCallParticipantVideoSourceGroup {
    pub semantics: String, pub sources: Vec<i32> }

// retorno de getGroupCall: enums::phone::GroupCall::Call(types::phone::GroupCall)
pub struct /* types::phone:: */ GroupCall {
    pub call: enums::GroupCall,
    pub participants: Vec<enums::GroupCallParticipant>,
    pub participants_next_offset: String,
    pub chats: Vec<enums::Chat>, pub users: Vec<enums::User> }

// retorno de getGroupParticipants:
// enums::phone::GroupParticipants::Participants(types::phone::GroupParticipants)
pub struct /* types::phone:: */ GroupParticipants {
    pub count: i32, pub participants: Vec<enums::GroupCallParticipant>,
    pub next_offset: String, pub chats: Vec<enums::Chat>,
    pub users: Vec<enums::User>, pub version: i32 }

// retorno de getGroupCallJoinAs:
// enums::phone::JoinAsPeers::Peers(types::phone::JoinAsPeers)
pub struct /* types::phone:: */ JoinAsPeers {
    pub peers: Vec<enums::Peer>, pub chats: Vec<enums::Chat>,
    pub users: Vec<enums::User> }

// retorno de exportGroupCallInvite:
// enums::phone::ExportedGroupCallInvite::Invite(types::phone::ExportedGroupCallInvite)
pub struct /* types::phone:: */ ExportedGroupCallInvite { pub link: String }
```

### 1.4 DataJSON e updates

```rust
pub struct DataJson { pub data: String }        // tl::types::DataJson
// enums::DataJson::Json(types::DataJson) — data é JSON em texto, opaco p/ TL

// variantes de tl::enums::Update relevantes:
PhoneCall(types::UpdatePhoneCall)
PhoneCallSignalingData(types::UpdatePhoneCallSignalingData)
GroupCall(types::UpdateGroupCall)
GroupCallParticipants(types::UpdateGroupCallParticipants)
GroupCallConnection(types::UpdateGroupCallConnection)
GroupCallChainBlocks(types::UpdateGroupCallChainBlocks)          // conferência E2E
GroupCallMessage(types::UpdateGroupCallMessage)                  // msg na chamada
GroupCallEncryptedMessage(types::UpdateGroupCallEncryptedMessage)
DeleteGroupCallMessages(types::UpdateDeleteGroupCallMessages)

pub struct UpdatePhoneCall { pub phone_call: enums::PhoneCall }
pub struct UpdatePhoneCallSignalingData { pub phone_call_id: i64,
    pub data: Vec<u8> }
pub struct UpdateGroupCall { pub live_story: bool,
    pub peer: Option<enums::Peer>, pub call: enums::GroupCall }
pub struct UpdateGroupCallParticipants { pub call: enums::InputGroupCall,
    pub participants: Vec<enums::GroupCallParticipant>, pub version: i32 }
pub struct UpdateGroupCallConnection { pub presentation: bool,
    pub params: enums::DataJson }
```

Construtores TL dos updates (api.tl 383, 405, 414, 415, 420):

```tl
updatePhoneCall#ab0f6b1e phone_call:PhoneCall = Update;
updatePhoneCallSignalingData#2661bf09 phone_call_id:long data:bytes = Update;
updateGroupCallParticipants#f2ebdb4e call:InputGroupCall participants:Vector<GroupCallParticipant> version:int = Update;
updateGroupCall#9d2216e0 flags:# live_story:flags.2?true peer:flags.1?Peer call:GroupCall = Update;
updateGroupCallConnection#b783982 flags:# presentation:flags.0?true params:DataJSON = Update;
```

Outros construtores úteis:

```tl
messageActionPhoneCall#80e11a7f flags:# video:flags.2?true call_id:long reason:flags.0?PhoneCallDiscardReason duration:flags.1?int = MessageAction;
messageActionGroupCall#7a0d7f42 flags:# call:InputGroupCall duration:flags.0?int = MessageAction;
messageActionInviteToGroupCall#502f92f7 call:InputGroupCall users:Vector<long> = MessageAction;
messageActionGroupCallScheduled#b3a07661 call:InputGroupCall schedule_date:int = MessageAction;
inputGroupCallStream#598a92a flags:# call:InputGroupCall time_ms:long scale:int video_channel:flags.0?int video_quality:flags.0?int = InputFileLocation; // stream mode
speakingInGroupCallAction#d92c2285 = SendMessageAction; // "falando na chamada" no chat
```

### 1.5 Onde a call de um chat aparece (descoberta)

```tl
chatFull#2633421b ... call:flags.12?InputGroupCall ... groupcall_default_join_as:flags.15?Peer ... = ChatFull;
channelFull#c4c4dd40 ... call:flags.21?InputGroupCall ... groupcall_default_join_as:flags.26?Peer ... = ChatFull;
```

Rust: `types::ChatFull.call: Option<enums::InputGroupCall>` e
`types::ChannelFull.call: Option<enums::InputGroupCall>` (idem
`groupcall_default_join_as: Option<enums::Peer>` nos dois).
Busca: `tl::functions::messages::GetFullChat { chat_id: i64 }` (grupo
básico) ou `tl::functions::channels::GetFullChannel { channel:
enums::InputChannel }` (supergroupo/canal), ambos retornam
`enums::messages::ChatFull::Full(types::messages::ChatFull { full_chat:
enums::ChatFull, chats, users })`, com
`enums::ChatFull::{Full(types::ChatFull), ChannelFull(types::ChannelFull),
CommunityFull(...)}`.

---

## 2. Fluxo group call (video chat / livestream)

1. **Descobrir a call do chat.** `messages.getFullChat` /
   `channels.getFullChannel` → `full_chat.call: Option<InputGroupCall>`
   (presente se há call ativa **ou agendada**). Alternativas: service
   messages `messageActionGroupCall` / `messageActionGroupCallScheduled`
   (campo `call`), `updateGroupCall` (campo `peer` = chat dono, quando
   presente), link de convite → `InputGroupCallSlug`, mensagem de convite
   → `InputGroupCallInviteMessage { msg_id }`.
   Depois: `phone.getGroupCall { call, limit }` → `phone.GroupCall`
   (estado + primeiros participantes + `participants_next_offset`;
   `limit=0` = número do servidor; retorno mínimo de 3 participantes
   mesmo com `limit` menor, mas o offset aponta p/ o `limit`-ésimo).
   Paginação: `phone.getGroupParticipants { call, ids, sources, offset,
   limit }` (offset vazio = acabou; `ids`/`sources` filtram por peer/SSRC).
2. **Join.** O motor WebRTC local (tgcalls ou equivalente Rust) gera o
   *join payload* JSON e o cliente invoca:

   ```rust
   client.invoke(&tl::functions::phone::JoinGroupCall {
       muted, video_stopped,           // bool; obrigatórios true p/ live story/RTMP viewer
       call,                            // enums::InputGroupCall
       join_as,                         // enums::InputPeer (PeerSelf p/ live story/conferência)
       invite_hash: None,               // hash do link, se houver (dá direito a falar)
       public_key: None, block: None,   // só conferência E2E
       params: tl::types::DataJson { data: join_payload_json }.into(),
   }).await  // -> enums::Updates
   ```

   Join payload sem vídeo (forma documentada):

   ```json
   { "ssrc": 123456789, "ufrag": "...", "pwd": "...",
     "fingerprints": [{ "hash": "sha-256", "fingerprint": "...",
                        "setup": "passive" }] }
   ```

   `ssrc` = source ID de áudio, aleatório **não-zero** (i32 no TL:
   `source`, `sources`); com vídeo publicado entram `ssrc-groups`.
   Erro `GROUPCALL_SSRC_DUPLICATE_MUCH` → gerar novo SSRC e repetir.
   `join_as`: peers permitidos via `phone.getGroupCallJoinAs { peer }`;
   default salvo em `groupcall_default_join_as` /
   `phone.saveDefaultGroupCallJoinAs`.
3. **O que volta.** Retorno é `enums::Updates` — é preciso **varrer os
   updates internos** (não vem tipado): dentro vêm
   `Update::GroupCallConnection(UpdateGroupCallConnection { presentation:
   false, params })` com o *join response payload* JSON p/ entregar ao
   motor WebRTC (transport: ufrag/pwd/fingerprints/candidates; em stream
   mode `{"stream":true}` ou `{"stream":true,"rtmp":true}`), além de
   `Update::GroupCall` / `Update::GroupCallParticipants` com estado e
   participantes (incl. o próprio, `is_self`). Os mesmos updates também
   chegam pelo stream de updates. `presentation: true` = conexão separada
   de screen-share (`phone.joinGroupCallPresentation`).
4. **Durante.** `updateGroupCall` (estado da call; `GroupCall::Discarded`
   = acabou, aplicar na hora) e `updateGroupCallParticipants` (delta de
   participantes; `left` = remover, `just_joined`, `versioned`).
   Aplicação correta usa o algoritmo de `version` da doc oficial
   (comparar com `groupCall.version` em cache; gap > 1 → esperar 1s e
   refazer `getGroupCall`; flag `min` = não sobrescrever certos campos).
   Resumo em §2.1.
5. **Mute/volume/mão/vídeo.** `phone.editGroupCallParticipant { call,
   participant, muted: Some(bool), volume, raise_hand, video_stopped,
   video_paused, presentation_paused }` — só preencher o que muda
   (`None` nos demais). Serve p/ si mesmo e, com direito `manage_call`,
   p/ outros. Semântica do resultado: `muted && !can_self_unmute` =
   mutado à força; `muted && can_self_unmute` = mutado mas pode
   desmutar; `!muted` = falando liberado. Admin desmutando quem foi
   mutado à força só liga `can_self_unmute`. `volume` 1..=20000
   (10000 = 100%). O servidor emite `updateGroupCallParticipants` com o
   novo estado (inclusive no retorno `Updates` do próprio invoke).
   Atenção: mutar localmente (parar de enviar áudio) é do motor; o TL só
   sinaliza o estado — os dois precisam andar juntos.
6. **Leave / encerrar.** `phone.leaveGroupCall { call, source }` com o
   SSRC principal usado no join (sai sem encerrar p/ os outros);
   `phone.discardGroupCall { call }` encerra p/ todos (admin/criador).
   Criar: `phone.createGroupCall { peer, random_id, title, schedule_date,
   rtmp_stream }` → `Updates` (dentro: `updateGroupCall` + service
   message); agendada só começa com `phone.startScheduledGroupCall
   { call }` (não auto-inicia); `phone.toggleGroupCallStartSubscription
   { call, subscribed }` pede aviso. Settings de admin:
   `phone.toggleGroupCallSettings { call, join_muted, messages_enabled,
   reset_invite_hash, send_paid_messages_stars }` (só campos `Some`).
7. **Manter conexão.** Se o WebRTC cair, `phone.checkGroupCall { call,
   sources: vec![ssrc_principal, ssrc_apresentação?] }` a cada 4s
   enquanto tenta reconectar → `Vec<i32>` com os sources ainda
   reconhecidos. Source principal ausente ou erro RPC → novo join payload
   + `joinGroupCall` de novo (e rejoin da apresentação depois).
8. **Quem está falando.** **Não há update TL de speaking.** O
   `groupCallParticipant` não tem flag de fala; tem `source` (SSRC),
   `active_date` (última atividade, granularidade de segundos — clientes
   oficiais usam como fallback "falou recentemente") e `muted`.
   Quem-fala em tempo real vem do **nível de áudio RTP por SSRC** no
   motor WebRTC (tgcalls expõe callback de audio levels: uids/SSRCs +
   níveis + voice flag); mapeia-se SSRC → participante via
   `participant.source` (e `video.audio_source` p/ apresentação).
   `speakingInGroupCallAction` é só o indicador "falando na chamada"
   como typing action no chat, não serve p/ UI da call.

### 2.1 Algoritmo de version (resumo da doc oficial)

- `updateGroupCall` com `Discarded`: aplicar já, descartar participantes.
- Ativa: `version < cached+1` ignora; `== cached+1` aplica (respeitando
  `min`); `> cached+1` espera até 1s o update que falta, senão refetch
  via `getGroupCall`. Sem cache: aplica, exceto se `min`.
- `updateGroupCallParticipants`: se algum participante tem
  `versioned|left|just_joined`, vale a mesma lógica de versão
  (`== cached` só aplica se for o primeiro update de participantes da
  call); sem nenhuma dessas flags, aplica incondicionalmente.

---

## 3. Fluxo 1:1 (E2E)

DH igual ao secret chat: `messages.getDhConfig { version, random_length }`
→ `enums::messages::DhConfig::{Config(types::messages::DhConfig { g: i32,
p: Vec<u8>, version: i32, random: Vec<u8> }), NotModified(...)}`.
O projeto já tem tudo em `secret.rs`: `validate_dh_params(g, &p)`,
`DhExchange::generate(g, &p, &random)` → `{ private: [u8;256], public:
Vec<u8> }` (256 bytes), `shared_secret(&remote_public, &p) -> [u8;256]`,
`validate_dh_value`, `key_fingerprint(&key) -> i64` (últimos 64 bits do
SHA1, LE — exatamente a definição da chamada), `random_i32()`.

Sequência (A liga, B recebe):

1. A: gera `a`, `g_a = g^a mod p` (256 B), `g_a_hash = SHA256(g_a)` (32 B).
   `phone.requestCall { video, user_id: InputUser, random_id: i32,
   g_a_hash, protocol }` → `phone.PhoneCall` com
   `PhoneCall::Waiting` (id + access_hash da call).
2. Servidor → B: `updatePhoneCall` com `PhoneCall::Requested`
   (`g_a_hash`, `admin_id` = A, `participant_id` = B, `protocol` de A).
   B pode chamar `phone.receivedCall { peer: InputPhoneCall }` (opcional;
   marca ocupado — novas chamadas caem com `Busy`; omitir permite
   chamadas paralelas). Recusar: `phone.discardCall` com
   `reason: Missed`.
3. B aceita: gera `b`, `g_b = g^b mod p`, guarda `g_a_hash`, invoca
   `phone.acceptCall { peer, g_b, protocol }` → retorna
   `PhoneCall::Accepted`. Servidor manda `Discarded` p/ os outros
   aparelhos de B e `updatePhoneCall(Accepted { g_b, protocol de B })`
   p/ A.
4. A: valida `g_b`, `key = g_b^a mod p`, `key_fingerprint`, invoca
   `phone.confirmCall { peer, g_a, key_fingerprint, protocol }` →
   retorna `PhoneCall::Call` final: `g_a_or_b` (= `g_b` p/ A),
   `key_fingerprint`, `protocol` negociado, `connections:
   Vec<PhoneConnection>`, `p2p_allowed`, `conference_supported`,
   `custom_parameters: Option<DataJson>`, `start_date`.
5. Servidor → B: `updatePhoneCall(Call { g_a_or_b: g_a, ... })`. B valida
   `SHA256(g_a) == g_a_hash` guardado, `key = g_a^b mod p`, confere
   `key_fingerprint`. A partir daí os dois têm a chave E2E de 256 B e os
   endpoints; entrega-se `protocol` + `connections` ao motor (tgcalls).
   - `connections`: `PhoneConnection::Webrtc { turn, stun, id, ip, ipv6,
     port, username, password }` — TURN (reflector) sempre; STUN P2P só
     se a privacidade `privacyKeyPhoneP2P` permitir (`p2p_allowed`).
     `PhoneConnection::Connection { tcp, id, ip, ipv6, port, peer_tag }`
     é o formato legado libtgvoip.
6. Sinalização do motor: `phone.sendSignalingData { peer, data }` →
   outro lado recebe `updatePhoneCallSignalingData { phone_call_id,
   data }` e entrega `data` ao motor. Só depois do handshake completo.
7. Encerrar: `phone.discardCall { video, peer, duration, reason,
   connection_id }` → `Updates`; os dois lados recebem
   `updatePhoneCall(Discarded { need_rating, need_debug, reason,
   duration })`. `video: true` se algum lado teve vídeo (mesmo que a
   call tenha começado só áudio). `connection_id` = id do relay
   preferido (legado libtgvoip; com tgcalls, o id da conexão usada ou 0 —
   a doc só diz "Preferred libtgvoip relay ID"). Reasons: `Missed`
   (recusou/não atendeu), `Busy`, `Hangup` (desligou), `Disconnect`
   (caiu), `MigrateConferenceCall { slug }` (upgrade p/ conferência:
   criar via `phone.createConferenceCall { join: true, ... }`, extrair
   slug do `invite_link`, descartar a 1:1 com esse reason; o outro lado
   faz `getGroupCall` com `InputGroupCallSlug` e entra sozinho — só
   oferecer se `conference_supported`).
8. Pós-call: se `need_rating`, pedir nota e invocar
   `phone.setCallRating { user_initiative: false, peer, rating: 1..=5,
   comment }` (`user_initiative: true` só quando o usuário avalia por
   conta própria pelo menu da service message; hashtags de problema no
   comment: `#echo #noise #interruptions #distorted_speech #silent_local
   #silent_remote #dropped #distorted_video #pixelated_video`).
   Se `need_debug`, `phone.saveCallDebug { peer, debug: DataJson }` com o
   JSON de debug do motor. `peer` aqui é o `InputPhoneCall` montado do
   `Discarded` — **mas `PhoneCallDiscarded` não tem `access_hash`** (só
   `id`): é preciso ter guardado o `access_hash` dos estados anteriores.

### 3.1 `phoneCallProtocol` — como preencher

```rust
tl::types::PhoneCallProtocol {
    udp_p2p: true,          // deprecated (libtgvoip), doc manda true
    udp_reflector: true,    // deprecated (libtgvoip), doc manda true
    min_layer: 65,          // deprecated, fixo
    max_layer: 92,          // deprecated, fixo
    library_versions: vec![/* versões tgcalls suportadas, preferida 1ª */],
}.into()
```

- Reenviar o **mesmo** conjunto local nos três RPCs (request/accept/
  confirm); o `protocol` que vem dentro de Waiting/Requested/Accepted é
  o do outro lado/servidor e não dispensa anunciar o seu.
- O servidor funde as `library_versions` dos dois e devolve só a melhor
  comum no retorno do `acceptCall` e no `Accepted` p/ quem ligou.
- Erros possíveis: `CALL_PROTOCOL_FLAGS_INVALID`,
  `CALL_PROTOCOL_LAYER_INVALID`, `PARTICIPANT_VERSION_OUTDATED`.
- **Lacuna:** quais strings de versão um motor Rust puro deve anunciar
  (e o que o servidor aceita de um cliente que não é tgcalls) não está
  no TL nem na doc — depende do motor de mídia escolhido (frentes A/B).

---

## 4. Como o projeto invoca TL cru e recebe updates hoje

### 4.1 Invoke

`Client::invoke` (grammers-client `client/net.rs:91`):

```rust
pub async fn invoke<R: tl::RemoteCall>(&self, request: &R)
    -> Result<R::Return, InvocationError>
```

Padrão já usado em `service.rs` (exemplos reais):

```rust
client.invoke(&tl::functions::messages::DeleteMessages { revoke: false, id })
    .await.map(|_| ())                                    // linha ~709
client.invoke(&tl::functions::messages::SetEncryptedTyping { peer, typing: true })
    .await                                                // linha ~902
let bot: tl::enums::InputUser = tl::enums::InputUser::from(&peer);
client.invoke(&tl::functions::bots::GetBotMenuButton { .. }).await  // ~996
tl::enums::InputPeer::from(peer)                          // ~1077 (PeerRef -> InputPeer)
tl::enums::DataJson::Json(tl::types::DataJson { data })   // webview_theme_params, ~962
```

Ou seja: `state.peers: HashMap<String, PeerRef>` (chat_id texto →
PeerRef, populado em `load_dialogs`) + `lookup_peer(state, chat_id,
evt_tx)` (linha 1440) já resolvem `InputPeer`/`InputUser` p/ qualquer
comando de chamada; `random_i64()` local (linha 978) e
`secret::random_i32()` cobrem `random_id`.

### 4.2 Updates raw

Em `run()` (linhas ~367–455): canal std → tokio unbounded, `tokio::select!`
entre comandos e `update_stream.next()`. O stream é criado em `connect()`
(linha ~482) via `client.stream_updates(updates,
UpdatesConfiguration::default())` — **só se já autorizado**; após login
novo a UI reconecta p/ ativar (ver `authorized()`, linha ~1101).

`Update::next()` do grammers embrulha só mensagem/edição/remoção/
callback/inline; **todo o resto cai em `Update::Raw(Raw { raw:
tl::enums::Update, state })`** — inclusive `PhoneCall`,
`PhoneCallSignalingData`, `GroupCall`, `GroupCallParticipants`,
`GroupCallConnection`. No projeto:

```rust
Ok(Some(Update::Raw(raw))) => {
    handle_raw_update(&mut state, &raw.raw, &evt_tx).await;
}
```

`handle_raw_update` (linha 1815): 1º `handle_secret_update` (retorna
`bool` consumiu?), depois presença (`raw_presence`), recibo
(`raw_read_receipt`), reação/fixado (refetch) e o resto é **descartado**
(`_ => return`). Updates de chamada hoje caem nesse descarte.

Alternativa do grammers: `UpdateStream::next_raw()` devolve
`(tl::enums::Update, State, PeerMap)` sem embrulho — trocar `next()` por
`next_raw()` mexeria no tratamento de mensagens; não é necessário, o
`Raw` já entrega o `enums::Update` intacto.

**Armadilha:** retornos `enums::Updates` de invoke (join, create,
discard, edit participant, toggle settings, start scheduled, discardCall,
setCallRating) **não** passam pelo `handle_raw_update` — quem invoca
precisa varrer `Updates::{Updates(u) | Combined(u) | UpdateShort(s) |
..}` e alimentar cada `enums::Update` interno no mesmo handler de
chamada (é de lá que sai o `updateGroupCallConnection` do join).
`enums::Updates` variantes: `TooLong`, `UpdateShortMessage`,
`UpdateShortChatMessage`, `UpdateShort(types::UpdateShort { update,
date })`, `Combined(types::UpdatesCombined { updates, users, chats, .. })`,
`Updates(types::Updates { updates, users, chats, .. })`,
`UpdateShortSentMessage`.

### 4.3 Contrato Command/Event e onde encaixar

- `Command` (linha 33) e `Event` (linha 194) são enums planos no
  `service.rs`, com seções comentadas: base, `// --- Secret chats (E2E)
  ---`, `// --- Mini apps (WebApp) ---`, depois `Logout/Shutdown`.
  `handle()` (linha ~519) é um `match` exaustivo; cada comando delega p/
  função `async fn xxx(state, &client, ..., evt_tx)` (padrão
  `secret_start`, `open_bot_mini_app`).
- `model.rs` é só apresentação serde, sem grammers ("Modelos de
  apresentação, independentes do grammers") — tipos de chamada p/ UI
  (resumo de call, participante) entram aqui, sem vazar TL.
- `secret.rs` é o precedente de módulo de protocolo isolado + estado no
  `State` (`vault`, `sent_blobs`) + handler próprio de update
  (`handle_secret_update -> bool`). Chamada pede o mesmo desenho:
  módulo novo (ex.: `calls.rs`) com estado da call ativa no `State`,
  `handle_call_update(state, raw, evt_tx) -> bool` chamado em
  `handle_raw_update` **depois** do secret (sem colidir: variantes de
  update são disjuntas — secret usa `Encryption/NewEncryptedMessage/
  EncryptedChatTyping/EncryptedMessagesRead`; chamada usa
  `PhoneCall/PhoneCallSignalingData/GroupCall*`).
- `surface_account.rs` / `surface_polls.rs` / `surface_schedule.rs`:
  padrão "módulo isolado: só modelos serde + builders/parsers de TL cru,
  sem rede; o service invoca". **Hoje não estão declarados no `lib.rs`**
  (só `config/model/secret/service/session`) — arquivos órfãos, não
  compilam no crate. Se a frente de chamadas seguir o padrão surface,
  precisa declarar o módulo; se seguir o padrão secret (estado +
  handshake), o módulo entra no `lib.rs` e é re-exportado como
  `secret::{...}` é hoje.
- Nomes sugeridos sem colisão: comandos `CallStart { chat_id, video }`,
  `CallAccept { id }`, `CallDiscard { id }`, `GroupCallLoad { chat_id }`,
  `GroupCallCreate { chat_id, title, schedule_date }`,
  `GroupCallJoin { chat_id, muted }`, `GroupCallLeave`,
  `GroupCallSetMuted { muted }`, `GroupCallStartScheduled { chat_id }`,
  `GroupCallToggleJoinMuted { join_muted }`; eventos
  `CallIncoming`, `CallUpdated`, `CallDiscarded`, `GroupCallUpdated {
  chat_id, .. }`, `GroupCallParticipants { .. }`. (Sugestão de encaixe,
  não contrato fechado — quem implementa decide com a UI.)
- Estado mínimo no `State`: call 1:1 ativa (id, access_hash, lado,
  expoente DH privado, `g_a_hash` guardado, chave, `start_date`,
  `connections`), group call ativa (InputGroupCall, chat_id, SSRC
  principal/apresentação, `version` em cache, mapa de participantes por
  peer/source, join_as). Nada disso pode ir p/ `model.rs`/serde da UI
  (chave DH e access_hash são segredo de sessão, mesmo cuidado do
  cofre secret e do `RedactedUrl`).
- O loop é single-thread de comandos (`select!`): invoke longo de
  chamada bloqueia comandos/updates seguintes enquanto aguarda — mesmo
  comportamento dos comandos atuais; polling de `checkGroupCall` (4s) e
  timeout de version-gap (1s) pedem tarefa tokio separada ou timer no
  `select!`, não `sleep` dentro de handler.

---

## 5. Lacunas — o que o grammers 0.12 não expõe

1. **Nenhum helper de chamada.** Zero métodos em `grammers-client`
   (grep em `src/`): sem request/accept/join, sem tipos amigáveis de
   call/participante, sem máquina de estados. Tudo TL cru + estado
   próprio. (É o esperado: o crate só embrulha mensagens/dialogs/auth.)
2. **Nenhum motor de mídia.** TL entrega sinalização e endpoints; WebRTC/
   ICE/DTLS/SRTP, Opus, jitter buffer, níveis de áudio (quem-fala),
   join payload/response JSON — nada disso existe no grammers. O JSON de
   `params`/`updateGroupCallConnection` é opaco (`DataJson.data:
   String`), sem schema tipado no crate.
3. **`library_versions` sem valores.** O TL só define o campo; quais
   versões anunciar p/ o servidor aceitar e o par negociar depende do
   motor (tgcalls) — não documentado p/ cliente alternativo.
4. **Updates de chamada só via `Raw`.** Não há variante amigável em
   `grammers_client::update::Update`; e o retorno `Updates` de invoke
   precisa ser varrido à mão (§4.2). `next_raw()` existe, mas o projeto
   usa `next()`.
5. **Sem `access_hash` no `PhoneCallDiscarded`** (limite do próprio TL):
   rating/debug exigem guardar o access_hash de antes.
6. **Sem persistência de estado de call** na sessão do grammers
   (`grammers-session` guarda peers/auth, não calls): restart no meio da
   chamada = call perdida (igual secret sem cofre, mas aqui nem cofre
   faz sentido — DH é efêmero).
7. **Conferência E2E** (chain blocks, `public_key`/`block`,
   `updateGroupCallChainBlocks`, mensagens cifradas na call) está no TL,
   mas o protocolo E2E de grupo é outro documento inteiro — fora deste
   mapa além dos nomes.
8. **Stream/RTMP mode**: `inputGroupCallStream`, `getGroupCallStreamChannels`,
   `getGroupCallStreamRtmpUrl` existem no TL; baixar chunks de broadcast
   é outro fluxo (não WebRTC), não detalhado aqui.
9. **Layer travado em 233** nesta versão (doc pública já mostra 225 como
   referência e o schema segue andando): campos novos de call em layers
   futuros só vêm com bump do grammers; tipos TL não são semver-estáveis
   (aviso do próprio `lib.rs` do grammers-client).

## 6. Divergências doc pública × layer 233 local

- `channelFull`: doc (layer 225) mostra `#e4e0b29d` sem
  `welcome_messages`/`bot_verification`/`main_tab`; local 233 é
  `#c4c4dd40` com esses campos. `call:flags.21?InputGroupCall` e
  `groupcall_default_join_as:flags.26?Peer` iguais nos dois.
- Todos os construtores/funções de chamada citados são byte-idênticos
  entre a doc e o `api.tl` local.

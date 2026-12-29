//! Serviço MTProto rodando em thread própria com runtime tokio.
//!
//! A UI fala com ele por canais (`Command` →, `Event` ←), sem bloquear
//! o frame. Login: QR (`auth.exportLoginToken`/`importLoginToken`,
//! ver `qr_login`) ou telefone → código → senha 2FA, tudo na UI do
//! próprio usuário; nada passa por chat/log.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use grammers_client::media::{Downloadable, Media};
use grammers_client::message::{InputMessage, InputReactions, Message};
use grammers_client::peer::Peer;
use grammers_client::sender::UpdatesConfiguration;
use grammers_client::tl;
use grammers_client::update::Update;
use grammers_client::{Client, SenderPool, SignInError};
use grammers_session::types::{PeerId, PeerKind, PeerRef};

use crate::cloud_secret_ext::{self, ReactionRoute};
use crate::cloud_sync::{self, CloudOp, CloudOutcome, CloudWriteQueue};
use crate::config::{data_dir, Config};
use crate::model::{
    CallParticipantItem, CallSummary, ChatKind, ChatSummary, FolderItem, MessageItem, ReactionItem,
    SearchHit, StickerInfo, StickerItem, StickerKind, WebAppButton,
};
use crate::qr_login::{self, QrPollState};
use crate::secret::{
    self, DhExchange, SecretAction, SecretChatState, SecretChatStatus, SecretChatSummary,
    SecretInner, SecretMedia, SecretMessageItem, SecretReactionItem, SecretSticker,
    SecretStoredFile, SecretStoredMessage, SecretVault, SECRET_LAYER,
};
use crate::session::FileSession;

#[path = "surface_service.rs"]
pub(crate) mod surface_service;
pub use surface_service::{SurfaceCommand, SurfaceEvent};

/// Wave 1A: ações de chat/paginação/busca/pastas/contatos/perfil/
/// callback/mídia/formatado/rascunho/info/histórias.
#[path = "extended_service.rs"]
pub(crate) mod extended_service;
pub use extended_service::{
    parse_deep_link, DeepLink, ExtendedCommand, ExtendedEvent, SendMediaKind, StoryPrivacyKind,
    TypingActionKind,
};

/// Chamadas (1:1 V2 + group call): tradução TL cru <-> telegram-calls,
/// estado e handlers. Módulo irmão do secret, submódulo daqui p/
/// enxergar `State` sem vazar tipo TL p/ a UI.
#[path = "call_service.rs"]
pub(crate) mod call_service;

/// Login por QR (export/polling/import/migração/2FA).
#[path = "qr_service.rs"]
pub(crate) mod qr_service;

/// Reply thumb real, transcrição, denúncia e gestão 2FA.
#[path = "actions_service.rs"]
pub(crate) mod actions_service;
pub use actions_service::{ReportOptionItem, ReportReasonKind, TwoFactorStatus};
use qr_service::{qr_export_once, qr_poll_due};

pub enum Command {
    Connect {
        api_id: i32,
        api_hash: String,
        /// Proxy ativo (SOCKS5/HTTP/MTProxy) ou `None` p/ direto.
        proxy: Option<crate::proxy::ProxyConfig>,
    },
    /// Testa um proxy de ponta a ponta (req_pq até o DC), sem
    /// mexer na conexão atual. Resposta: `Event::ProxyTestResult`.
    TestProxy {
        proxy: crate::proxy::ProxyConfig,
    },
    /// Começa (ou reinicia) o login por QR: exporta token, emite
    /// `Event::QrLoginToken` e faz polling de aceite/refresh até
    /// logar, cair no 2FA, falhar de vez ou receber `StopQrLogin`.
    StartQrLogin,
    /// Cancela o polling do QR (troca p/ telefone, fecha a tela).
    StopQrLogin,
    RequestCode {
        phone: String,
    },
    SignIn {
        code: String,
    },
    CheckPassword {
        password: String,
    },
    LoadDialogs {
        limit: usize,
    },
    LoadHistory {
        chat_id: String,
        limit: usize,
    },
    SendText {
        chat_id: String,
        text: String,
    },
    SendFile {
        chat_id: String,
        path: PathBuf,
        caption: String,
    },
    DownloadMedia {
        chat_id: String,
        message_id: i32,
    },
    MarkRead {
        chat_id: String,
    },
    ResolveUsername {
        username: String,
    },
    EditMessage {
        chat_id: String,
        message_id: i32,
        text: String,
    },
    DeleteMessages {
        chat_id: String,
        message_ids: Vec<i32>,
        /// `true` apaga para todo mundo; `false` só para nós
        /// (em canal/supergroupo o Telegram sempre apaga para todos).
        revoke: bool,
    },
    ReplyText {
        chat_id: String,
        reply_to: i32,
        text: String,
    },
    ForwardMessage {
        from_chat_id: String,
        to_chat_id: String,
        message_id: i32,
    },
    PinMessage {
        chat_id: String,
        message_id: i32,
        pin: bool,
    },
    React {
        chat_id: String,
        message_id: i32,
        /// `None` (ou vazio) remove nossa reação.
        emoji: Option<String>,
    },
    LoadFolders,
    SearchMessages {
        query: String,
    },
    LoadRecentStickers,
    /// Baixa (ou lê do cache) o arquivo de um sticker p/ a UI animar.
    LoadSticker {
        sticker_id: String,
    },
    SendSticker {
        chat_id: String,
        sticker_id: String,
    },
    /// Avisa "digitando…" (best-effort, sem evento de confirmação).
    Typing {
        chat_id: String,
    },
    LoadAvatar {
        chat_id: String,
    },
    /// Baixa/cacheia a thumb da mensagem citada (`message_id` é a
    /// citada, não a resposta) p/ bolha e composer. Assíncrono:
    /// resposta em `Event::ReplyThumb`, sem travar a UI.
    LoadReplyThumb {
        chat_id: String,
        message_id: i32,
    },
    /// Transcreve a voz (`messages.transcribeAudio`, Premium/
    /// trial). Resposta em `Event::Transcription` (pode vir
    /// `pending` e concluir depois) ou `TranscriptionFailed`.
    TranscribeAudio {
        chat_id: String,
        message_id: i32,
    },
    /// Uma etapa da denúncia de mensagem (`messages.report`):
    /// `option` vazio começa e o servidor devolve os motivos
    /// (`Event::ReportOptions`); depois volta o `option`
    /// escolhido, com `message` se pedirem comentário.
    ReportMessage {
        chat_id: String,
        message_ids: Vec<i32>,
        option: Vec<u8>,
        message: String,
    },
    /// Denuncia o chat/usuário inteiro (`account.reportPeer`)
    /// com motivo oficial + comentário opcional.
    ReportPeer {
        chat_id: String,
        reason: ReportReasonKind,
        message: String,
    },
    /// Status do 2FA (`account.getPassword`).
    LoadTwoFactorStatus,
    /// Define/troca/remove a senha 2FA e a dica
    /// (`account.updatePasswordSettings` com SRP).
    /// `new_password: None` remove; `current_password` é
    /// obrigatório se já houver senha. Senhas nunca são logadas.
    UpdateTwoFactor {
        current_password: Option<String>,
        new_password: Option<String>,
        hint: String,
        email: Option<String>,
    },
    /// Confirma o e-mail de recuperação com o código recebido.
    ConfirmTwoFactorEmail {
        code: String,
    },
    /// Cancela a confirmação pendente do e-mail de recuperação.
    CancelTwoFactorEmail,
    // --- Secret chats (E2E) ---
    SecretList,
    SecretStart {
        /// chat_id normal do usuário com quem abrir o secreto.
        user_chat_id: String,
    },
    SecretAccept {
        id: i32,
    },
    SecretDiscard {
        id: i32,
        delete_history: bool,
    },
    SecretHistory {
        id: i32,
    },
    SecretSendText {
        id: i32,
        text: String,
    },
    SecretSendFile {
        id: i32,
        path: PathBuf,
        caption: String,
    },
    SecretSetTtl {
        id: i32,
        ttl_seconds: i32,
    },
    SecretMarkRead {
        id: i32,
    },
    SecretTyping {
        id: i32,
    },
    SecretDownload {
        id: i32,
        random_id: i64,
    },
    SecretDeleteMessages {
        id: i32,
        random_ids: Vec<i64>,
    },
    SecretFlush {
        id: i32,
    },
    /// Reply oficial em chat secreto (`reply_to_random_id`).
    SecretReplyText {
        id: i32,
        reply_to_random_id: i64,
        text: String,
    },
    /// Reage a uma mensagem secreta. Rota negociada: extensão só
    /// p/ par que já mandou uma ou com opt-in
    /// (`SecretSetReactionExt`); senão emoji como reply oficial
    /// (visível) ou, p/ remoção/custom, erro honesto sem enviar.
    /// `emoji: None`/vazio = remover nossa reação.
    SecretReact {
        id: i32,
        target_random_id: i64,
        emoji: Option<String>,
        /// Custom emoji (0 = nenhum); só via extensão.
        custom_emoji_id: i64,
    },
    /// Opt-in do usuário p/ reação estendida neste chat secreto.
    SecretSetReactionExt {
        id: i32,
        enabled: bool,
    },
    /// Envia um sticker conhecido (recentes/histórico) como
    /// documento secreto oficial com atributo sticker.
    SecretSendSticker {
        id: i32,
        sticker_id: String,
    },
    // --- Mini apps (WebApp) ---
    /// Abre o mini app do menu do bot (requestSimpleWebView).
    OpenBotMiniApp {
        chat_id: String,
    },
    /// Abre mini app de botão web_app (requestWebView ou simple).
    OpenWebAppButton {
        chat_id: String,
        url: String,
        simple: bool,
    },
    /// `Telegram.WebApp.sendData` de volta ao bot.
    SendWebViewData {
        chat_id: String,
        button_text: String,
        data: String,
    },
    /// CloudStorage do mini app do bot `chat_id`, sincronizado de
    /// verdade via `bots.invokeWebViewCustomMethod`
    /// (save/get/deleteStorageValues, getStorageKeys). Escrita
    /// (Set/Remove) que falhar na rede entra na fila offline com
    /// retry/backoff e o resultado final volta no mesmo `req_id`
    /// (pode demorar; `queued: true` no evento avisa a espera —
    /// ver `Event::CloudStorageResult`). Leitura nunca enfileira.
    CloudStorage {
        chat_id: String,
        req_id: String,
        op: CloudOp,
    },
    /// `Telegram.WebApp.invokeCustomMethod(method, params, cb)`:
    /// método customizado do bot via
    /// `bots.invokeWebViewCustomMethod`, validado antes da rede.
    InvokeCustomMethod {
        chat_id: String,
        req_id: String,
        method: String,
        params_json: String,
    },
    // --- Chamadas (1:1 V2 + group call) ---
    /// Liga 1:1 p/ o usuário do chat (`phone.requestCall`, DH novo).
    CallStart {
        chat_id: String,
    },
    /// Aceita a chamada 1:1 recebida (`phone.acceptCall`).
    CallAccept,
    /// Recusa/encerra a chamada 1:1 atual (`phone.discardCall`).
    CallDiscard,
    /// Muta/desmuta nosso microfone na chamada 1:1 (estado local +
    /// `mediaState` cifrado p/ o outro lado).
    CallMute {
        muted: bool,
    },
    /// JSON de controle da mídia 1:1 (initialSetup/candidates/
    /// negotiateChannels/mediaState) montado pelo driver da UI: o
    /// core cifra com a chave DH e manda em `phone.sendSignalingData`.
    CallSignaling {
        json: String,
    },
    /// Descobre se o grupo/canal tem group call ativa/agendada e
    /// quem está nela, sem entrar (banner "entrar na chamada").
    GroupCallLoad {
        chat_id: String,
    },
    /// Entra na group call do chat (cria/inicia se não houver).
    /// `params_json`/`ssrc` vêm do motor de mídia da UI
    /// (telegram-callmedia): envelope de join já montado.
    GroupCallJoin {
        chat_id: String,
        params_json: String,
        ssrc: u32,
        muted: bool,
    },
    /// Sai da group call atual (`phone.leaveGroupCall`).
    GroupCallLeave,
    /// Muta/desmuta a si mesmo na group call
    /// (`phone.editGroupCallParticipant`).
    GroupCallMute {
        muted: bool,
    },
    /// `phone.checkGroupCall`: nossa fonte ainda é reconhecida?
    /// (a UI chama a cada ~4s enquanto a mídia está de pé).
    GroupCallCheck,
    Surface(SurfaceCommand),
    Extended(ExtendedCommand),
    Logout,
    Shutdown,
}

#[derive(Debug)]
pub enum Event {
    Status(String),
    /// Resultado do `Command::TestProxy`.
    ProxyTestResult {
        ok: bool,
        detail: String,
    },
    /// Conectado, mas sem login: pedir telefone (ou QR).
    NeedPhone,
    /// QR de login p/ pintar (matriz pronta; o token não sai do
    /// core). Reemitido quando o token renova.
    QrLoginToken {
        matrix: qr_login::QrMatrix,
        expires_unix: i64,
    },
    /// Polling do QR parou com erro (a UI mostra e oferece retry/
    /// telefone). Erros transitórios com backoff não emitem isto.
    QrLoginFailed {
        message: String,
    },
    /// Código enviado: pedir código.
    NeedCode,
    /// 2FA: pedir senha (dica, se houver).
    NeedPassword {
        hint: Option<String>,
    },
    Authorized {
        name: String,
    },
    Dialogs(Vec<ChatSummary>),
    History {
        chat_id: String,
        messages: Vec<MessageItem>,
    },
    /// Mensagem nova/edição em tempo real.
    Incoming {
        chat_id: String,
        message: MessageItem,
    },
    Sent {
        chat_id: String,
        message: MessageItem,
    },
    Downloaded {
        path: PathBuf,
    },
    Resolved {
        chat: ChatSummary,
    },
    /// Mensagens apagadas. Em conversa privada/grupo pequeno o
    /// Telegram não diz o chat: `chat_id` vem vazio e os ids
    /// (únicos na conta) devem ser removidos de onde estiverem.
    MessageDeleted {
        chat_id: String,
        message_ids: Vec<i32>,
    },
    Folders(Vec<FolderItem>),
    SearchResults(Vec<SearchHit>),
    RecentStickers(Vec<StickerItem>),
    /// Arquivo de sticker em cache local, pronto p/ o player da UI.
    StickerFile {
        sticker_id: String,
        path: String,
        kind: StickerKind,
    },
    /// Foto de perfil em cache local (baixada ou já existente).
    Avatar {
        chat_id: String,
        path: String,
    },
    Presence {
        chat_id: String,
        online: bool,
        typing: bool,
    },
    /// O outro lado leu nossas mensagens até `max_id`.
    ReadReceipt {
        chat_id: String,
        max_id: i32,
    },
    // --- Secret chats (E2E) ---
    SecretChats(Vec<SecretChatSummary>),
    SecretChatUpdated(SecretChatSummary),
    /// Pedido recebido: a UI pede consentimento (nunca auto-aceita).
    SecretRequested(SecretChatSummary),
    SecretDiscarded {
        id: i32,
    },
    SecretHistory {
        id: i32,
        messages: Vec<SecretMessageItem>,
    },
    SecretIncoming {
        id: i32,
        message: SecretMessageItem,
    },
    SecretSent {
        id: i32,
        message: SecretMessageItem,
    },
    SecretTyping {
        id: i32,
        typing: bool,
    },
    /// Outro lado leu até esta data (unix) / ids marcados.
    SecretRead {
        id: i32,
    },
    /// Reação secreta aplicada (nossa confirmada ou do outro lado
    /// via extensão; fallback emoji-reply chega como mensagem).
    SecretReaction {
        id: i32,
        target_random_id: i64,
        emoji: String,
        custom_emoji_id: i64,
        removed: bool,
        outgoing: bool,
    },
    /// URL do mini app pronta (com initData no fragmento — o
    /// Debug é redigido, nunca logue a URL).
    MiniAppReady {
        chat_id: String,
        url: RedactedUrl,
        query_id: Option<i64>,
    },
    /// Resposta de `Command::CloudStorage` (mesmo `req_id`).
    /// `queued: true` = escrita aceita na fila offline, ainda sem
    /// confirmação do servidor: outro evento com o mesmo
    /// `req_id` e `queued: false` chega quando confirmar/falhar
    /// de vez (a UI/miniapp não deve resolver o callback no
    /// evento `queued` se precisa de confirmação).
    CloudStorageResult {
        chat_id: String,
        req_id: String,
        queued: bool,
        outcome: Result<CloudOutcome, String>,
    },
    /// Resposta de `Command::InvokeCustomMethod`: JSON cru do
    /// servidor (`custom_method_invoked` da ponte) ou erro.
    CustomMethodResult {
        chat_id: String,
        req_id: String,
        outcome: Result<String, String>,
    },
    // --- Chamadas (1:1 V2 + group call) ---
    /// Estado da chamada mudou (ligando/tocando/conectando/ativa).
    CallUpdated(CallSummary),
    /// Chamada 1:1 recebida: UI mostra aceitar/recusar (nunca
    /// auto-aceita, igual secret chat).
    CallIncoming(CallSummary),
    /// DH 1:1 fechado dos dois lados: a UI sobe o driver de mídia
    /// P2P (ICE/DTLS/SRTP/Opus). `stun_servers` são os endpoints
    /// Webrtc com STUN do `phoneCall` confirmado (host + porta;
    /// username/password nunca saem do core).
    DirectCallEstablished {
        chat_id: String,
        outgoing: bool,
        stun_servers: Vec<(String, u16)>,
        /// Endpoints TURN/reflector classificados p/ relay (NAT
        /// restritivo). Contém credenciais do endpoint: Debug é
        /// redigido em `ClassifiedConnections`, nunca logue o resto.
        classified: telegram_calls::signaling::ClassifiedConnections,
    },
    /// JSON de controle 1:1 decifrado vindo do outro lado
    /// (`updatePhoneCallSignalingData`): entregar ao driver de mídia.
    CallSignaling {
        json: String,
    },
    /// Chamada encerrada/recusada/perdida ou saímos do grupo.
    CallEnded {
        chat_id: String,
        title: String,
        /// Motivo legível ("recusada", "ocupado", "encerrada"…).
        reason: String,
    },
    /// Group call do chat (descoberta sem entrar, ou estado dela).
    GroupCallInfo {
        chat_id: String,
        active: bool,
        scheduled: bool,
        participants_count: i32,
        title: Option<String>,
    },
    /// Participantes da group call (quem fala vem da mídia/UI).
    GroupCallParticipants {
        chat_id: String,
        participants: Vec<CallParticipantItem>,
    },
    /// Resposta do SFU (`updateGroupCallConnection`): entregar o
    /// JSON ao motor de mídia (apply_remote).
    GroupCallConnection {
        chat_id: String,
        params_json: String,
    },
    /// Join falhou; `ssrc_duplicate` = gerar SSRC novo e tentar de
    /// novo (a UI recria o transporte e reenvia GroupCallJoin).
    GroupCallJoinFailed {
        chat_id: String,
        ssrc_duplicate: bool,
        message: String,
    },
    /// Nossa fonte sumiu do `checkGroupCall`: rejoin com SSRC novo.
    GroupCallConnectionLost {
        chat_id: String,
    },
    /// Thumb da mensagem citada pronta (`bytes`), citada sem
    /// mídia visual (`bytes`/`error` vazios) ou falha (`error`).
    ReplyThumb {
        chat_id: String,
        message_id: i32,
        bytes: Option<Vec<u8>>,
        error: Option<String>,
    },
    /// Transcrição da voz: `pending=true` = servidor ainda
    /// processando (texto parcial pode vir junto); o resultado
    /// final chega em outro evento igual com `pending=false`.
    Transcription {
        chat_id: String,
        message_id: i32,
        pending: bool,
        text: String,
        trial_remains_num: Option<i32>,
        trial_remains_until_date: Option<i32>,
    },
    TranscriptionFailed {
        chat_id: String,
        message_id: i32,
        message: String,
        /// `true` = exige Premium/trial acabou (erro honesto,
        /// sem texto inventado).
        premium_required: bool,
    },
    /// Motivos oficiais de denúncia de mensagem (do servidor).
    ReportOptions {
        chat_id: String,
        message_ids: Vec<i32>,
        title: String,
        options: Vec<ReportOptionItem>,
    },
    /// Servidor pede comentário p/ concluir a denúncia.
    ReportComment {
        chat_id: String,
        message_ids: Vec<i32>,
        option: Vec<u8>,
        optional: bool,
    },
    /// Denúncia aceita pelo servidor (mensagem ou peer).
    Reported {
        chat_id: String,
        peer_report: bool,
    },
    ReportFailed {
        chat_id: String,
        message: String,
    },
    TwoFactorStatus {
        status: TwoFactorStatus,
    },
    TwoFactorUpdated {
        status: Option<TwoFactorStatus>,
        message: String,
    },
    TwoFactorFailed {
        message: String,
        /// Tamanho do código mandado ao e-mail de recuperação,
        /// quando a troca aguarda confirmação dele.
        email_code_len: Option<i32>,
    },
    Surface(SurfaceEvent),
    Extended(ExtendedEvent),
    LoggedOut,
    Error(String),
}

/// URL que pode carregar initData: Debug nunca mostra o conteúdo.
#[derive(Clone)]
pub struct RedactedUrl(pub String);

impl std::fmt::Debug for RedactedUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RedactedUrl(<redacted>)")
    }
}

pub struct Service {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

impl Service {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel::<Event>();
        std::thread::Builder::new()
            .name("telegram-mtproto".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                match runtime {
                    Ok(rt) => rt.block_on(run(cmd_rx, evt_tx)),
                    Err(e) => {
                        let _ = evt_tx.send(Event::Error(format!("runtime tokio: {e}")));
                    }
                }
            })
            .ok();
        Self {
            commands: cmd_tx,
            events: evt_rx,
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }

    /// CloudStorage sincronizado do bot `chat_id` (mini app).
    /// Resposta em `Event::CloudStorageResult` com o mesmo
    /// `req_id` (`queued: true` = escrita na fila offline, ainda
    /// sem confirmação; o evento final vem depois).
    pub fn cloud_storage(
        &self,
        chat_id: impl Into<String>,
        req_id: impl Into<String>,
        op: CloudOp,
    ) {
        self.send(Command::CloudStorage {
            chat_id: chat_id.into(),
            req_id: req_id.into(),
            op,
        });
    }

    /// `invokeCustomMethod` do mini app do bot `chat_id`.
    /// Resposta em `Event::CustomMethodResult` (JSON cru).
    pub fn invoke_custom_method(
        &self,
        chat_id: impl Into<String>,
        req_id: impl Into<String>,
        method: impl Into<String>,
        params_json: impl Into<String>,
    ) {
        self.send(Command::InvokeCustomMethod {
            chat_id: chat_id.into(),
            req_id: req_id.into(),
            method: method.into(),
            params_json: params_json.into(),
        });
    }

    // --- Wave 1A: atalhos p/ ExtendedCommand (respostas em
    // Event::Extended, salvo onde o evento clássico já existia) ---

    fn extended(&self, cmd: ExtendedCommand) {
        self.send(Command::Extended(cmd));
    }

    pub fn set_chat_muted(&self, chat_id: impl Into<String>, muted: bool, mute_until: Option<i64>) {
        self.extended(ExtendedCommand::SetChatMuted {
            chat_id: chat_id.into(),
            muted,
            mute_until,
        });
    }

    pub fn set_chat_pinned(&self, chat_id: impl Into<String>, pinned: bool) {
        self.extended(ExtendedCommand::SetChatPinned {
            chat_id: chat_id.into(),
            pinned,
        });
    }

    pub fn set_chat_archived(&self, chat_id: impl Into<String>, archived: bool) {
        self.extended(ExtendedCommand::SetChatArchived {
            chat_id: chat_id.into(),
            archived,
        });
    }

    pub fn mark_chat_unread(&self, chat_id: impl Into<String>, unread: bool) {
        self.extended(ExtendedCommand::MarkChatUnread {
            chat_id: chat_id.into(),
            unread,
        });
    }

    pub fn mark_chat_read(&self, chat_id: impl Into<String>) {
        self.extended(ExtendedCommand::MarkChatRead {
            chat_id: chat_id.into(),
        });
    }

    pub fn delete_chat(&self, chat_id: impl Into<String>, revoke: bool, just_clear: bool) {
        self.extended(ExtendedCommand::DeleteChat {
            chat_id: chat_id.into(),
            revoke,
            just_clear,
        });
    }

    pub fn leave_chat(&self, chat_id: impl Into<String>) {
        self.extended(ExtendedCommand::LeaveChat {
            chat_id: chat_id.into(),
        });
    }

    /// Histórico anterior a `before_id` (exclusivo).
    pub fn load_older_history(&self, chat_id: impl Into<String>, before_id: i32, limit: usize) {
        self.extended(ExtendedCommand::LoadOlderHistory {
            chat_id: chat_id.into(),
            before_id,
            limit,
        });
    }

    pub fn search_in_chat(
        &self,
        chat_id: impl Into<String>,
        query: impl Into<String>,
        filter: crate::model::SearchFilterKind,
        limit: usize,
    ) {
        self.extended(ExtendedCommand::SearchInChat {
            chat_id: chat_id.into(),
            query: query.into(),
            filter,
            from_chat_id: None,
            min_date: None,
            max_date: None,
            offset_id: 0,
            limit,
        });
    }

    pub fn check_invite_link(&self, link: impl Into<String>) {
        self.extended(ExtendedCommand::CheckInviteLink { link: link.into() });
    }

    pub fn join_invite_link(&self, link: impl Into<String>) {
        self.extended(ExtendedCommand::JoinInviteLink { link: link.into() });
    }

    pub fn resolve_deep_link(&self, link: impl Into<String>) {
        self.extended(ExtendedCommand::ResolveDeepLink { link: link.into() });
    }

    pub fn create_folder(&self, draft: crate::model::FolderDraft) {
        self.extended(ExtendedCommand::CreateFolder { draft });
    }

    pub fn update_folder(&self, id: i32, draft: crate::model::FolderDraft) {
        self.extended(ExtendedCommand::UpdateFolder { id, draft });
    }

    pub fn delete_folder(&self, id: i32) {
        self.extended(ExtendedCommand::DeleteFolder { id });
    }

    pub fn reorder_folders(&self, order: Vec<i32>) {
        self.extended(ExtendedCommand::ReorderFolders { order });
    }

    pub fn load_contacts(&self) {
        self.extended(ExtendedCommand::LoadContacts);
    }

    pub fn load_own_profile(&self) {
        self.extended(ExtendedCommand::LoadOwnProfile);
    }

    pub fn edit_own_profile(
        &self,
        first_name: Option<String>,
        last_name: Option<String>,
        bio: Option<String>,
        username: Option<String>,
    ) {
        self.extended(ExtendedCommand::EditOwnProfile {
            first_name,
            last_name,
            bio,
            username,
        });
    }

    pub fn answer_callback(&self, chat_id: impl Into<String>, message_id: i32, data: Vec<u8>) {
        self.extended(ExtendedCommand::AnswerCallback {
            chat_id: chat_id.into(),
            message_id,
            data,
        });
    }

    pub fn send_text_formatted(
        &self,
        chat_id: impl Into<String>,
        text: impl Into<String>,
        entities: Vec<crate::model::MessageEntityItem>,
        reply_to: Option<i32>,
    ) {
        self.extended(ExtendedCommand::SendTextFormatted {
            chat_id: chat_id.into(),
            text: text.into(),
            entities,
            reply_to,
            no_webpage: false,
            silent: false,
        });
    }

    /// Rascunho sincronizado no servidor (debounce é da UI).
    pub fn save_draft(
        &self,
        chat_id: impl Into<String>,
        text: impl Into<String>,
        entities: Vec<crate::model::MessageEntityItem>,
        reply_to: Option<i32>,
    ) {
        self.extended(ExtendedCommand::SaveDraft {
            chat_id: chat_id.into(),
            text: text.into(),
            entities,
            reply_to,
            no_webpage: false,
        });
    }

    pub fn clear_draft(&self, chat_id: impl Into<String>) {
        self.extended(ExtendedCommand::ClearDraft {
            chat_id: chat_id.into(),
        });
    }

    pub fn set_typing_action(&self, chat_id: impl Into<String>, action: TypingActionKind) {
        self.extended(ExtendedCommand::SetTypingAction {
            chat_id: chat_id.into(),
            action,
        });
    }

    pub fn load_chat_info(&self, chat_id: impl Into<String>, with_shared_counts: bool) {
        self.extended(ExtendedCommand::LoadChatInfo {
            chat_id: chat_id.into(),
            with_shared_counts,
        });
    }

    pub fn react_story(
        &self,
        peer_chat_id: impl Into<String>,
        story_id: i32,
        emoji: Option<String>,
    ) {
        self.extended(ExtendedCommand::ReactStory {
            peer_chat_id: peer_chat_id.into(),
            story_id,
            emoji,
        });
    }

    /// Reply oficial em chat secreto.
    pub fn secret_reply(&self, id: i32, reply_to_random_id: i64, text: impl Into<String>) {
        self.send(Command::SecretReplyText {
            id,
            reply_to_random_id,
            text: text.into(),
        });
    }

    /// Thumb da mensagem citada (resposta em `Event::ReplyThumb`).
    pub fn load_reply_thumb(&self, chat_id: impl Into<String>, message_id: i32) {
        self.send(Command::LoadReplyThumb {
            chat_id: chat_id.into(),
            message_id,
        });
    }

    /// Transcrição da voz (resposta em `Event::Transcription*`).
    pub fn transcribe_audio(&self, chat_id: impl Into<String>, message_id: i32) {
        self.send(Command::TranscribeAudio {
            chat_id: chat_id.into(),
            message_id,
        });
    }

    /// Status do 2FA (resposta em `Event::TwoFactorStatus`).
    pub fn load_two_factor_status(&self) {
        self.send(Command::LoadTwoFactorStatus);
    }

    /// Reação secreta negociada (`emoji: None` remove a nossa).
    pub fn secret_react(&self, id: i32, target_random_id: i64, emoji: Option<String>) {
        self.send(Command::SecretReact {
            id,
            target_random_id,
            emoji,
            custom_emoji_id: 0,
        });
    }
}

#[derive(Default)]
struct State {
    client: Option<Client>,
    api_id: i32,
    api_hash: String,
    /// Sessão em arquivo da conta ativa (p/ trocar o home DC na
    /// migração do QR e cachear o próprio peer no sucesso).
    session: Option<Arc<FileSession>>,
    authorized: bool,
    /// Polling do login QR em andamento + próximo poll.
    qr: Option<QrPollState>,
    qr_next_poll: Option<std::time::Instant>,
    /// Relay local do proxy ativo (vive com a conexão) + handle do
    /// pool p/ encerrar o runner ao reconectar/trocar de proxy.
    proxy_relay: Option<crate::proxy::ProxyRelay>,
    pool_handle: Option<grammers_client::sender::SenderPoolFatHandle>,
    login_token: Option<grammers_client::client::LoginToken>,
    password_token: Option<grammers_client::client::PasswordToken>,
    peers: HashMap<String, PeerRef>,
    /// Objetos Peer completos (foto/presença), por chat_id.
    peer_objs: HashMap<String, Peer>,
    /// Mídia baixável por (chat_id, message_id), guardada ao ler histórico.
    media: HashMap<(String, i32), Media>,
    /// Stickers recentes por id, para reenviar sem baixar de novo.
    stickers: HashMap<String, tl::types::Document>,
    recent_stickers: Vec<StickerItem>,
    /// Trecho por (chat_id, message_id) para resolver reply_preview.
    previews: HashMap<(String, i32), String>,
    /// Autor (id, nome) por (chat_id, message_id) p/ reply_sender.
    senders: HashMap<(String, i32), (Option<String>, Option<String>)>,
    /// Pastas por chat_id (preenchido ao carregar as pastas).
    folder_membership: HashMap<String, Vec<i32>>,
    /// Último online conhecido por chat_id (para Presence coerente).
    online: HashMap<String, bool>,
    /// Cofre cifrado dos secret chats (carregado no Connect).
    vault: Option<SecretVault>,
    /// Blobs enviados p/ resend: chat -> [(wire_seq, blob, service)].
    sent_blobs: HashMap<i32, std::collections::VecDeque<(i32, Vec<u8>, bool)>>,
    /// Estado das chamadas (1:1 + group call), efêmero de sessão.
    call: call_service::CallState,
    /// Superfície (histórias): mídia crua por (peer_id, story_id),
    /// guardada ao listar p/ baixar sem expor file_reference à UI.
    story_media: HashMap<(String, i32), tl::enums::MessageMedia>,
    /// Superfície (histórias): InputPeer com access_hash por peer_id.
    story_peers: HashMap<String, tl::enums::InputPeer>,
    /// Fila offline de escritas CloudStorage por bot (chat_id),
    /// com o `req_id` aguardando confirmação por seq da fila.
    cloud_queues: HashMap<String, CloudWriteQueue>,
    cloud_pending_reqs: HashMap<(String, u64), Vec<String>>,
    /// Cache local reconciliado por bot (servidor vence; escrita
    /// pendente preserva a chave até o ack). Só memória de
    /// sessão: a fonte é o servidor, não este cache.
    cloud_cache: HashMap<String, std::collections::BTreeMap<String, String>>,
    /// Documentos crus de resultados inline (GIF etc.) por
    /// (query_id, result_id), p/ baixar thumb pelo MTProto sem
    /// expor file_reference à UI. Teto simples: limpa ao passar.
    inline_docs: HashMap<(i64, String), tl::types::Document>,
    /// PeerRef de bots inline já resolvidos (@gif etc.), por username.
    inline_bots: HashMap<String, PeerRef>,
    /// Mídia crua por (chat_id, message_id) p/ thumb do reply
    /// sem reler o servidor (a `media` acima é o tipo do
    /// grammers p/ download inteiro; esta guarda o TL).
    media_raw: HashMap<(String, i32), tl::enums::MessageMedia>,
    /// `reply_media` do header por (chat_id, id da citada):
    /// thumb da citada mesmo fora do histórico carregado.
    reply_media_raw: HashMap<(String, i32), tl::enums::MessageMedia>,
    /// Thumb embutida (já expandida) por (chat_id, message_id).
    embedded_thumbs: HashMap<(String, i32), Vec<u8>>,
    /// Downloads de thumb de reply em andamento (dedup).
    reply_thumb_in_flight:
        std::sync::Arc<std::sync::Mutex<std::collections::HashSet<(String, i32)>>>,
    /// Transcrições em andamento/polling (dedup).
    transcription_in_flight:
        std::sync::Arc<std::sync::Mutex<std::collections::HashSet<(String, i32)>>>,
}

async fn run(cmd_rx: Receiver<Command>, evt_tx: Sender<Event>) {
    // Ponte canal std -> tokio para usar select! com updates.
    let (tokio_cmd_tx, mut tokio_cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
    std::thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            if tokio_cmd_tx.send(cmd).is_err() {
                break;
            }
        }
    });

    let mut state = State::default();
    let mut update_stream: Option<grammers_client::client::UpdateStream> = None;
    // Tick periódico: retransmissões/heartbeat do SCTP V3 das
    // chamadas 1:1 (100–400 ms pedidos pelo call_service) e o
    // flush da fila offline do CloudStorage vencida. Sem chamada
    // V3 nem fila, os dois são no-op baratos.
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Some(client) = state.client.clone() {
                    call_service::call_signaling_tick(&mut state, &client, &evt_tx).await;
                    cloud_flush_due(&mut state, &client, &evt_tx).await;
                    qr_poll_due(&mut state, &client, &evt_tx).await;
                }
            }
            cmd = tokio_cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    Command::Shutdown => break,
                    Command::TestProxy { proxy } => {
                        let evt_tx = evt_tx.clone();
                        tokio::spawn(async move {
                            let event = match crate::proxy::test_proxy(&proxy, 2).await {
                                Ok(probe) => Event::ProxyTestResult {
                                    ok: true,
                                    detail: format!(
                                        "{} ({} ms)",
                                        probe.detail, probe.latency_ms
                                    ),
                                },
                                Err(e) => Event::ProxyTestResult {
                                    ok: false,
                                    detail: e,
                                },
                            };
                            let _ = evt_tx.send(event);
                        });
                    }
                    Command::Connect {
                        api_id,
                        api_hash,
                        proxy,
                    } => {
                        // Reconectar invalida qualquer login em curso
                        // e encerra pool/relay anteriores.
                        state.qr = None;
                        state.qr_next_poll = None;
                        if let Some(handle) = state.pool_handle.take() {
                            handle.quit();
                        }
                        if let Some(relay) = state.proxy_relay.take() {
                            relay.shutdown();
                        }
                        state.client = None;
                        update_stream = None;
                        match connect(api_id, proxy, &evt_tx).await {
                            Ok((client, stream, session, authorized, relay, handle)) => {
                                state.api_id = api_id;
                                state.api_hash = api_hash;
                                state.session = Some(session);
                                state.authorized = authorized;
                                state.client = Some(client);
                                state.proxy_relay = relay;
                                state.pool_handle = Some(handle);
                                update_stream = stream;
                                load_vault(&mut state, &evt_tx);
                            }
                            Err(e) => send_err(&evt_tx, e),
                        }
                    }
                    other => handle(&mut state, other, &evt_tx).await,
                }
            }
            update = async {
                match update_stream.as_mut() {
                    Some(stream) => stream.next().await.map(Some),
                    None => std::future::pending().await,
                }
            } => {
                match update {
                    Ok(Some(Update::NewMessage(msg))) | Ok(Some(Update::MessageEdited(msg))) => {
                        let chat_id = msg.peer_id().to_string();
                        if let Some(peer) = msg.peer() {
                            state.peer_objs.insert(chat_id.clone(), peer.clone());
                        }
                        let message = item_for(&mut state, &chat_id, &msg);
                        let _ = evt_tx.send(Event::Incoming { chat_id, message });
                    }
                    Ok(Some(Update::MessageDeleted(deletion))) => {
                        // Canal informa o chat; privada/grupo pequeno, não.
                        let chat_id = deletion
                            .channel_id()
                            .and_then(PeerId::channel)
                            .map(|id| id.to_string())
                            .unwrap_or_default();
                        let _ = evt_tx.send(Event::MessageDeleted {
                            chat_id,
                            message_ids: deletion.messages().to_vec(),
                        });
                    }
                    Ok(Some(Update::Raw(raw))) => {
                        handle_raw_update(&mut state, &raw.raw, &evt_tx).await;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = evt_tx.send(Event::Status(format!("updates: {e}")));
                        update_stream = None;
                    }
                }
            }
        }
    }
}

fn send_err(evt_tx: &Sender<Event>, e: String) {
    let _ = evt_tx.send(Event::Error(e));
}

type ConnectOutcome = (
    Client,
    Option<grammers_client::client::UpdateStream>,
    Arc<FileSession>,
    bool,
    Option<crate::proxy::ProxyRelay>,
    grammers_client::sender::SenderPoolFatHandle,
);

/// Conecta direto ou via proxy. Com proxy + `fallback_direct`, uma
/// falha da tentativa via proxy (timeout de 20 s) cai p/ direto com
/// aviso no status — nunca silencioso.
async fn connect(
    api_id: i32,
    proxy: Option<crate::proxy::ProxyConfig>,
    evt_tx: &Sender<Event>,
) -> Result<ConnectOutcome, String> {
    let Some(proxy) = proxy else {
        return connect_attempt(api_id, None, evt_tx).await;
    };
    proxy.validate()?;
    let _ = evt_tx.send(Event::Status(format!(
        "conectando via {}…",
        proxy.describe()
    )));
    match connect_attempt(api_id, Some(&proxy), evt_tx).await {
        Ok(outcome) => Ok(outcome),
        Err(e) if proxy.fallback_direct => {
            let _ = evt_tx.send(Event::Status(format!(
                "proxy falhou ({e}); tentando conexão direta…"
            )));
            connect_attempt(api_id, None, evt_tx).await
        }
        Err(e) => Err(format!("via {}: {e}", proxy.describe())),
    }
}

async fn connect_attempt(
    api_id: i32,
    proxy: Option<&crate::proxy::ProxyConfig>,
    evt_tx: &Sender<Event>,
) -> Result<ConnectOutcome, String> {
    let session_path = crate::accounts::AccountStore::open_default()
        .ok()
        .and_then(|store| store.active_session_path())
        .unwrap_or_else(|| data_dir().join("session.json"));
    let session = Arc::new(FileSession::open(session_path).map_err(|e| format!("sessão: {e}"))?);

    // Com proxy: relay loopback por DC + sessão mascarada + (MTProxy)
    // transporte obfuscated2 com secret. Sem proxy: caminho original.
    let mut relay = None;
    let SenderPool {
        runner,
        handle,
        updates,
    } = match proxy {
        Some(proxy) => {
            let started = crate::proxy::ProxyRelay::start(proxy.clone()).await?;
            let params = grammers_client::sender::ConnectionParams {
                transport: crate::proxy::transport_factory(proxy)?,
                ..Default::default()
            };
            let masked = Arc::new(crate::proxy::ProxySession::new(
                Arc::clone(&session),
                &started,
            ));
            relay = Some(started);
            SenderPool::with_configuration(masked, api_id, params)
        }
        None => SenderPool::new(Arc::clone(&session), api_id),
    };
    let pool_handle = handle.clone();
    let client = Client::new(handle);
    tokio::spawn(runner.run());

    let _ = evt_tx.send(Event::Status("conectando ao Telegram…".into()));
    // Via proxy o teto é curto p/ o fallback (ou o erro) não demorar;
    // direto mantém o comportamento histórico sem timeout nosso.
    let authorized = if proxy.is_some() {
        match tokio::time::timeout(std::time::Duration::from_secs(20), client.is_authorized()).await
        {
            Ok(result) => result.map_err(|e| format!("conexão: {e}")),
            Err(_) => Err("conexão: timeout de 20 s via proxy".to_string()),
        }
    } else {
        client
            .is_authorized()
            .await
            .map_err(|e| format!("conexão: {e}"))
    };
    let authorized = match authorized {
        Ok(authorized) => authorized,
        Err(e) => {
            pool_handle.quit();
            if let Some(relay) = relay.take() {
                relay.shutdown();
            }
            return Err(e);
        }
    };

    // Stream de updates só faz sentido logado; sem login, o runner
    // continua e o stream é criado no próximo Connect após login.
    let stream = if authorized {
        match client
            .stream_updates(updates, UpdatesConfiguration::default())
            .await
        {
            Ok(stream) => Some(stream),
            Err(e) => {
                let _ = evt_tx.send(Event::Status(format!("updates indisponíveis: {e}")));
                None
            }
        }
    } else {
        None
    };

    if authorized {
        match client.get_me().await {
            Ok(me) => {
                let _ = evt_tx.send(Event::Authorized {
                    name: me.full_name(),
                });
            }
            Err(e) => {
                pool_handle.quit();
                if let Some(relay) = relay.take() {
                    relay.shutdown();
                }
                return Err(format!("get_me: {e}"));
            }
        }
    } else {
        let _ = evt_tx.send(Event::NeedPhone);
    }
    Ok((client, stream, session, authorized, relay, pool_handle))
}

async fn handle(state: &mut State, cmd: Command, evt_tx: &Sender<Event>) {
    let Some(client) = state.client.clone() else {
        // Mini app espera resposta no req_id: nunca deixar o
        // callback pendurado por falta de conexão.
        match cmd {
            Command::CloudStorage {
                chat_id, req_id, ..
            } => cloud_result(
                evt_tx,
                &chat_id,
                &req_id,
                false,
                Err("não conectado".into()),
            ),
            Command::InvokeCustomMethod {
                chat_id, req_id, ..
            } => {
                let _ = evt_tx.send(Event::CustomMethodResult {
                    chat_id,
                    req_id,
                    outcome: Err("não conectado".into()),
                });
            }
            _ => send_err(evt_tx, "não conectado: configure api_id/api_hash".into()),
        }
        return;
    };
    match cmd {
        Command::Connect { .. } | Command::TestProxy { .. } | Command::Shutdown => {}
        Command::StartQrLogin => {
            if state.authorized {
                send_err(evt_tx, "já está logado".into());
                return;
            }
            if state.api_id == 0 || state.api_hash.is_empty() {
                let _ = evt_tx.send(Event::QrLoginFailed {
                    message: "configure api_id/api_hash primeiro".into(),
                });
                return;
            }
            state.qr = Some(QrPollState::new());
            state.qr_next_poll = None;
            qr_export_once(state, &client, evt_tx).await;
        }
        Command::StopQrLogin => {
            state.qr = None;
            state.qr_next_poll = None;
        }
        Command::RequestCode { phone } => {
            // Trocar p/ telefone cancela o polling do QR.
            state.qr = None;
            state.qr_next_poll = None;
            let phone = phone.trim().to_string();
            match client.request_login_code(&phone, &state.api_hash).await {
                Ok(token) => {
                    state.login_token = Some(token);
                    let _ = evt_tx.send(Event::NeedCode);
                }
                Err(e) => send_err(evt_tx, format!("enviar código: {e}")),
            }
        }
        Command::SignIn { code } => {
            let Some(token) = state.login_token.take() else {
                send_err(evt_tx, "peça o código primeiro".into());
                return;
            };
            match client.sign_in(&token, code.trim()).await {
                Ok(user) => authorized(state, &client, user.full_name(), evt_tx).await,
                Err(SignInError::PasswordRequired(pw)) => {
                    let hint = pw.hint().map(str::to_string);
                    state.password_token = Some(pw);
                    let _ = evt_tx.send(Event::NeedPassword { hint });
                }
                Err(SignInError::InvalidCode) => {
                    state.login_token = Some(token);
                    send_err(evt_tx, "código inválido, confere e tenta de novo".into());
                }
                Err(SignInError::SignUpRequired) => send_err(
                    evt_tx,
                    "conta inexistente: crie primeiro no app oficial".into(),
                ),
                Err(e) => send_err(evt_tx, format!("login: {e}")),
            }
        }
        Command::CheckPassword { password } => {
            let Some(pw) = state.password_token.take() else {
                send_err(evt_tx, "sem etapa de senha pendente".into());
                return;
            };
            match client.check_password(pw, password.trim()).await {
                Ok(user) => authorized(state, &client, user.full_name(), evt_tx).await,
                Err(SignInError::InvalidPassword(pw)) => {
                    state.password_token = Some(pw);
                    send_err(evt_tx, "senha 2FA inválida".into());
                }
                Err(e) => send_err(evt_tx, format!("senha 2FA: {e}")),
            }
        }
        Command::LoadDialogs { limit } => match load_dialogs(state, &client, limit).await {
            Ok(dialogs) => {
                let _ = evt_tx.send(Event::Dialogs(dialogs));
            }
            Err(e) => send_err(evt_tx, e),
        },
        Command::LoadHistory { chat_id, limit } => {
            let Some(peer) = state.peers.get(&chat_id).copied() else {
                send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
                return;
            };
            match load_history(state, &client, &chat_id, peer, limit).await {
                Ok(messages) => {
                    let _ = evt_tx.send(Event::History { chat_id, messages });
                }
                Err(e) => send_err(evt_tx, e),
            }
        }
        Command::SendText { chat_id, text } => {
            let Some(peer) = state.peers.get(&chat_id).copied() else {
                send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
                return;
            };
            match client.send_message(peer, text.as_str()).await {
                Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
                Err(e) => send_err(evt_tx, format!("enviar: {e}")),
            }
        }
        Command::SendFile {
            chat_id,
            path,
            caption,
        } => {
            let Some(peer) = state.peers.get(&chat_id).copied() else {
                send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
                return;
            };
            let result = async {
                let uploaded = client
                    .upload_file(&path)
                    .await
                    .map_err(|e| format!("upload: {e}"))?;
                let is_photo = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "jpg" | "jpeg" | "png" | "webp"
                    )
                });
                let input = if is_photo {
                    InputMessage::new().text(caption).photo(uploaded)
                } else {
                    InputMessage::new().text(caption).document(uploaded)
                };
                client
                    .send_message(peer, input)
                    .await
                    .map_err(|e| format!("enviar arquivo: {e}"))
            }
            .await;
            match result {
                Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
                Err(e) => send_err(evt_tx, e),
            }
        }
        Command::DownloadMedia {
            chat_id,
            message_id,
        } => {
            let Some(media) = state.media.get(&(chat_id.clone(), message_id)) else {
                send_err(evt_tx, "mídia não está no histórico carregado".into());
                return;
            };
            let dir = data_dir().join("downloads");
            if let Err(e) = std::fs::create_dir_all(&dir) {
                send_err(evt_tx, format!("pasta de downloads: {e}"));
                return;
            }
            let path = dir.join(format!("{chat_id}-{message_id}.bin"));
            match client.download_media(media, &path).await {
                Ok(()) => {
                    let _ = evt_tx.send(Event::Downloaded { path });
                }
                Err(e) => send_err(evt_tx, format!("download: {e}")),
            }
        }
        Command::MarkRead { chat_id } => {
            if let Some(peer) = state.peers.get(&chat_id).copied() {
                let _ = client.mark_as_read(peer).await;
            }
        }
        Command::ResolveUsername { username } => {
            let username = username.trim().trim_start_matches('@');
            match client.resolve_username(username).await {
                Ok(Some(peer)) => {
                    if let Ok(Some(peer_ref)) = peer.to_ref().await {
                        let summary = peer_summary(&peer, DialogMeta::default());
                        state.peers.insert(summary.id.clone(), peer_ref);
                        state.peer_objs.insert(summary.id.clone(), peer.clone());
                        state.online.insert(summary.id.clone(), summary.online);
                        let _ = evt_tx.send(Event::Resolved { chat: summary });
                    } else {
                        send_err(evt_tx, "usuário sem referência utilizável".into());
                    }
                }
                Ok(None) => send_err(evt_tx, format!("@{username} não encontrado")),
                Err(e) => send_err(evt_tx, format!("buscar @{username}: {e}")),
            }
        }
        Command::EditMessage {
            chat_id,
            message_id,
            text,
        } => {
            if text.trim().is_empty() {
                send_err(evt_tx, "texto vazio: nada para editar".into());
                return;
            }
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            match client.edit_message(peer, message_id, text.as_str()).await {
                Ok(()) => {
                    refetch(state, &client, &chat_id, peer, &[message_id], evt_tx).await;
                }
                Err(e) => send_err(evt_tx, format!("editar: {e}")),
            }
        }
        Command::DeleteMessages {
            chat_id,
            message_ids,
            revoke,
        } => {
            if message_ids.is_empty() {
                send_err(evt_tx, "nada para excluir".into());
                return;
            }
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            // O método do grammers sempre revoga; para apagar só
            // para nós é preciso o TL cru (canal sempre revoga).
            let result = if peer.id.kind() == PeerKind::Channel || revoke {
                client.delete_messages(peer, &message_ids).await.map(|_| ())
            } else {
                client
                    .invoke(&tl::functions::messages::DeleteMessages {
                        revoke: false,
                        id: message_ids.clone(),
                    })
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) => {
                    for id in &message_ids {
                        state.previews.remove(&(chat_id.clone(), *id));
                        state.media.remove(&(chat_id.clone(), *id));
                    }
                    let _ = evt_tx.send(Event::MessageDeleted {
                        chat_id,
                        message_ids,
                    });
                }
                Err(e) => send_err(evt_tx, format!("excluir: {e}")),
            }
        }
        Command::ReplyText {
            chat_id,
            reply_to,
            text,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let input = InputMessage::new().text(text).reply_to(Some(reply_to));
            match client.send_message(peer, input).await {
                Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
                Err(e) => send_err(evt_tx, format!("responder: {e}")),
            }
        }
        Command::ForwardMessage {
            from_chat_id,
            to_chat_id,
            message_id,
        } => {
            let Some(from) = lookup_peer(state, &from_chat_id, evt_tx) else {
                return;
            };
            let Some(to) = lookup_peer(state, &to_chat_id, evt_tx) else {
                return;
            };
            match client.forward_messages(to, &[message_id], from).await {
                Ok(messages) => match messages.into_iter().flatten().next() {
                    Some(msg) => emit_sent(state, evt_tx, to_chat_id, &msg),
                    None => send_err(evt_tx, "não foi possível encaminhar".into()),
                },
                Err(e) => send_err(evt_tx, format!("encaminhar: {e}")),
            }
        }
        Command::PinMessage {
            chat_id,
            message_id,
            pin,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let result = if pin {
                client.pin_message(peer, message_id).await
            } else {
                client.unpin_message(peer, message_id).await
            };
            match result {
                Ok(()) => {
                    refetch(state, &client, &chat_id, peer, &[message_id], evt_tx).await;
                }
                Err(e) => send_err(
                    evt_tx,
                    format!("{}: {e}", if pin { "fixar" } else { "desafixar" }),
                ),
            }
        }
        Command::React {
            chat_id,
            message_id,
            emoji,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let reactions = match emoji.as_deref().map(str::trim) {
                Some(e) if !e.is_empty() => InputReactions::emoticon(e.to_string()),
                _ => InputReactions::remove(),
            };
            match client.send_reactions(peer, message_id, reactions).await {
                Ok(()) => {
                    refetch(state, &client, &chat_id, peer, &[message_id], evt_tx).await;
                }
                Err(e) => send_err(evt_tx, format!("reagir: {e}")),
            }
        }
        Command::LoadFolders => match load_folders(state, &client).await {
            Ok(folders) => {
                let _ = evt_tx.send(Event::Folders(folders));
            }
            Err(e) => send_err(evt_tx, e),
        },
        Command::SearchMessages { query } => {
            let query = query.trim().to_string();
            if query.is_empty() {
                let _ = evt_tx.send(Event::SearchResults(Vec::new()));
                return;
            }
            match search_messages(state, &client, &query).await {
                Ok(hits) => {
                    let _ = evt_tx.send(Event::SearchResults(hits));
                }
                Err(e) => send_err(evt_tx, e),
            }
        }
        Command::LoadRecentStickers => match load_recent_stickers(state, &client).await {
            Ok(stickers) => {
                let _ = evt_tx.send(Event::RecentStickers(stickers));
            }
            Err(e) => send_err(evt_tx, e),
        },
        Command::LoadSticker { sticker_id } => {
            load_sticker_file(state, &client, sticker_id, evt_tx).await;
        }
        Command::SendSticker {
            chat_id,
            sticker_id,
        } => {
            let Some(peer) = lookup_peer(state, &chat_id, evt_tx) else {
                return;
            };
            let Some(doc) = state.stickers.get(&sticker_id).cloned() else {
                send_err(
                    evt_tx,
                    "sticker desconhecido: recarregue os recentes".into(),
                );
                return;
            };
            let media: tl::enums::InputMedia = tl::types::InputMediaDocument {
                spoiler: false,
                id: tl::types::InputDocument {
                    id: doc.id,
                    access_hash: doc.access_hash,
                    file_reference: doc.file_reference,
                }
                .into(),
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
                query: None,
            }
            .into();
            let input = InputMessage::new().media(media);
            match client.send_message(peer, input).await {
                Ok(msg) => emit_sent(state, evt_tx, chat_id, &msg),
                Err(e) => send_err(evt_tx, format!("enviar sticker: {e}")),
            }
        }
        Command::Typing { chat_id } => {
            // Best-effort: falha de "digitando" não vira erro na UI.
            if let Some(peer) = state.peers.get(&chat_id).copied() {
                let _ = client
                    .action(peer)
                    .oneshot(tl::enums::SendMessageAction::SendMessageTypingAction)
                    .await;
            }
        }
        Command::LoadAvatar { chat_id } => {
            load_avatar(state, &client, chat_id, evt_tx).await;
        }
        Command::LoadReplyThumb {
            chat_id,
            message_id,
        } => {
            actions_service::load_reply_thumb(state, &client, chat_id, message_id, evt_tx);
        }
        Command::TranscribeAudio {
            chat_id,
            message_id,
        } => {
            actions_service::transcribe_audio(state, &client, chat_id, message_id, evt_tx);
        }
        Command::ReportMessage {
            chat_id,
            message_ids,
            option,
            message,
        } => {
            actions_service::report_message(
                state,
                &client,
                chat_id,
                message_ids,
                option,
                message,
                evt_tx,
            );
        }
        Command::ReportPeer {
            chat_id,
            reason,
            message,
        } => {
            actions_service::report_peer(state, &client, chat_id, reason, message, evt_tx);
        }
        Command::LoadTwoFactorStatus => {
            actions_service::load_two_factor_status(&client, evt_tx);
        }
        Command::UpdateTwoFactor {
            current_password,
            new_password,
            hint,
            email,
        } => {
            actions_service::update_two_factor(
                &client,
                current_password,
                new_password,
                hint,
                email,
                evt_tx,
            );
        }
        Command::ConfirmTwoFactorEmail { code } => {
            actions_service::confirm_two_factor_email(&client, code, evt_tx);
        }
        Command::CancelTwoFactorEmail => {
            actions_service::cancel_two_factor_email(&client, evt_tx);
        }
        Command::SecretList => emit_secret_list(state, evt_tx),
        Command::SecretStart { user_chat_id } => {
            secret_start(state, &client, &user_chat_id, evt_tx).await;
        }
        Command::SecretAccept { id } => secret_accept(state, &client, id, evt_tx).await,
        Command::SecretDiscard { id, delete_history } => {
            secret_discard(state, &client, id, delete_history, evt_tx).await;
        }
        Command::SecretHistory { id } => secret_history(state, id, evt_tx),
        Command::SecretSendText { id, text } => {
            secret_send_text(state, &client, id, text, evt_tx).await;
        }
        Command::SecretSendFile { id, path, caption } => {
            secret_send_file(state, &client, id, path, caption, evt_tx).await;
        }
        Command::SecretSetTtl { id, ttl_seconds } => {
            secret_set_ttl(state, &client, id, ttl_seconds, evt_tx).await;
        }
        Command::SecretMarkRead { id } => secret_mark_read(state, &client, id, evt_tx).await,
        Command::SecretTyping { id } => {
            if let Some(chat) = vault_chat(state, id) {
                let peer = input_encrypted_chat(chat);
                let _ = client
                    .invoke(&tl::functions::messages::SetEncryptedTyping { peer, typing: true })
                    .await;
            }
        }
        Command::SecretDownload { id, random_id } => {
            secret_download(state, &client, id, random_id, evt_tx).await;
        }
        Command::SecretDeleteMessages { id, random_ids } => {
            secret_delete_messages(state, &client, id, random_ids, evt_tx).await;
        }
        Command::SecretFlush { id } => secret_flush(state, &client, id, evt_tx).await,
        Command::SecretReplyText {
            id,
            reply_to_random_id,
            text,
        } => {
            secret_send_text_inner(state, &client, id, text, Some(reply_to_random_id), evt_tx)
                .await;
        }
        Command::SecretReact {
            id,
            target_random_id,
            emoji,
            custom_emoji_id,
        } => {
            secret_react(
                state,
                &client,
                id,
                target_random_id,
                emoji,
                custom_emoji_id,
                evt_tx,
            )
            .await;
        }
        Command::SecretSetReactionExt { id, enabled } => {
            if let Some(chat) = vault_chat_mut(state, id) {
                chat.ext_reaction_user_enabled = enabled;
                save_vault(state, evt_tx);
                let _ = evt_tx.send(Event::Status(format!(
                    "reação estendida no chat secreto: {}",
                    if enabled { "ligada" } else { "desligada" }
                )));
            } else {
                send_err(evt_tx, "chat secreto desconhecido".into());
            }
        }
        Command::SecretSendSticker { id, sticker_id } => {
            secret_send_sticker(state, &client, id, sticker_id, evt_tx).await;
        }
        Command::OpenBotMiniApp { chat_id } => {
            open_bot_mini_app(state, &client, &chat_id, evt_tx).await;
        }
        Command::OpenWebAppButton {
            chat_id,
            url,
            simple,
        } => {
            open_web_app_button(state, &client, &chat_id, url, simple, evt_tx).await;
        }
        Command::SendWebViewData {
            chat_id,
            button_text,
            data,
        } => {
            if data.len() > 4096 {
                send_err(evt_tx, "sendData acima de 4096 bytes".into());
            } else if let Some(peer) = lookup_peer(state, &chat_id, evt_tx) {
                let random_id = random_i64();
                if let Err(e) = client
                    .invoke(&tl::functions::messages::SendWebViewData {
                        bot: tl::enums::InputUser::from(&peer),
                        random_id,
                        button_text,
                        data,
                    })
                    .await
                {
                    send_err(evt_tx, format!("sendData: {e}"));
                }
            }
        }
        Command::CloudStorage {
            chat_id,
            req_id,
            op,
        } => {
            cloud_storage(state, &client, chat_id, req_id, op, evt_tx).await;
        }
        Command::InvokeCustomMethod {
            chat_id,
            req_id,
            method,
            params_json,
        } => {
            invoke_custom_method(state, &client, chat_id, req_id, method, params_json, evt_tx)
                .await;
        }
        Command::CallStart { chat_id } => {
            call_service::call_start(state, &client, &chat_id, evt_tx).await;
        }
        Command::CallAccept => call_service::call_accept(state, &client, evt_tx).await,
        Command::CallDiscard => call_service::call_discard(state, &client, evt_tx).await,
        Command::CallMute { muted } => {
            call_service::call_mute(state, &client, muted, evt_tx).await;
        }
        Command::CallSignaling { json } => {
            call_service::call_signaling(state, &client, json, evt_tx).await;
        }
        Command::GroupCallLoad { chat_id } => {
            call_service::group_call_load(state, &client, &chat_id, evt_tx).await;
        }
        Command::GroupCallJoin {
            chat_id,
            params_json,
            ssrc,
            muted,
        } => {
            call_service::group_call_join(
                state,
                &client,
                &chat_id,
                params_json,
                ssrc,
                muted,
                evt_tx,
            )
            .await;
        }
        Command::GroupCallLeave => {
            call_service::group_call_leave(state, &client, evt_tx).await;
        }
        Command::GroupCallMute { muted } => {
            call_service::group_call_mute(state, &client, muted, evt_tx).await;
        }
        Command::GroupCallCheck => {
            call_service::group_call_check(state, &client, evt_tx).await;
        }
        Command::Surface(cmd) => {
            surface_service::handle_surface(state, &client, cmd, evt_tx).await;
        }
        Command::Extended(cmd) => {
            extended_service::handle_extended(state, &client, cmd, evt_tx).await;
        }
        Command::Logout => match client.sign_out().await {
            Ok(_) => {
                state.authorized = false;
                state.qr = None;
                state.qr_next_poll = None;
                state.inline_docs.clear();
                state.peers.clear();
                state.peer_objs.clear();
                state.media.clear();
                state.stickers.clear();
                state.recent_stickers.clear();
                state.previews.clear();
                state.senders.clear();
                state.folder_membership.clear();
                state.online.clear();
                state.call = call_service::CallState::default();
                state.cloud_queues.clear();
                state.cloud_pending_reqs.clear();
                state.cloud_cache.clear();
                state.media_raw.clear();
                state.reply_media_raw.clear();
                state.embedded_thumbs.clear();
                let _ = evt_tx.send(Event::LoggedOut);
            }
            Err(e) => send_err(evt_tx, format!("sair: {e}")),
        },
    }
}

// ---------------------------------------------------------------------
// CloudStorage sincronizado + invokeCustomMethod (mini apps)
// Rota oficial: bots.invokeWebViewCustomMethod na sessão do
// usuário, com o InputUser do bot (ver cloud_sync). Escrita que
// falha na rede vai p/ fila offline com retry/backoff; leitura
// reconcilia o cache local (servidor vence, pendente preserva).
// ---------------------------------------------------------------------

/// Tentativas de uma escrita enfileirada antes de desistir e
/// responder erro final no `req_id` (backoff 2s..60s do
/// cloud_sync: ~2–3 min de janela).
const CLOUD_MAX_ATTEMPTS: u32 = 8;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn cloud_result(
    evt_tx: &Sender<Event>,
    chat_id: &str,
    req_id: &str,
    queued: bool,
    outcome: Result<CloudOutcome, String>,
) {
    let _ = evt_tx.send(Event::CloudStorageResult {
        chat_id: chat_id.to_string(),
        req_id: req_id.to_string(),
        queued,
        outcome,
    });
}

fn cloud_op_keys(op: &CloudOp) -> Vec<String> {
    match op {
        CloudOp::Get { keys } | CloudOp::Remove { keys } => keys.clone(),
        CloudOp::Set { items } => items.iter().map(|(k, _)| k.clone()).collect(),
        CloudOp::Keys => Vec::new(),
    }
}

fn cloud_is_write(op: &CloudOp) -> bool {
    matches!(op, CloudOp::Set { .. } | CloudOp::Remove { .. })
}

/// Chaves com escrita pendente na fila deste bot.
fn cloud_pending_keys(state: &State, chat_id: &str) -> Vec<String> {
    state
        .cloud_queues
        .get(chat_id)
        .map(|q| {
            q.due(u64::MAX)
                .iter()
                .flat_map(|p| cloud_op_keys(&p.op))
                .collect()
        })
        .unwrap_or_default()
}

/// Executa todas as chamadas planejadas de uma operação e funde
/// os resultados. Erro de qualquer chamada = erro da operação
/// (escrita é idempotente: retry reaplica o mesmo valor).
async fn cloud_exec_op(
    client: &Client,
    bot: tl::enums::InputUser,
    op: &CloudOp,
) -> Result<CloudOutcome, String> {
    let calls = cloud_sync::plan_calls(op).map_err(|e| e.to_string())?;
    let requested = cloud_op_keys(op);
    let mut outcome = CloudOutcome::default();
    for call in &calls {
        let req = cloud_sync::build_tl_request(bot.clone(), call);
        let result = client
            .invoke(&req)
            .await
            .map_err(|e| format!("{}: {e}", call.custom_method))?;
        let part = cloud_sync::parse_call_result(
            call.custom_method,
            &requested,
            cloud_sync::data_json_text(&result),
        )
        .map_err(|e| e.to_string())?;
        cloud_sync::merge_outcomes(&mut outcome, part);
    }
    Ok(outcome)
}

/// Atualiza o cache local após sucesso confirmado do servidor.
fn cloud_apply_cache(state: &mut State, chat_id: &str, op: &CloudOp, outcome: &CloudOutcome) {
    let pending = cloud_pending_keys(state, chat_id);
    let cache = state.cloud_cache.entry(chat_id.to_string()).or_default();
    match op {
        CloudOp::Set { items } => {
            for (key, value) in items {
                cache.insert(key.clone(), value.clone());
            }
        }
        CloudOp::Remove { keys } => {
            for key in keys {
                if !pending.contains(key) {
                    cache.remove(key);
                }
            }
        }
        CloudOp::Get { .. } => {
            if let Some(values) = &outcome.values {
                // Reconciliação: servidor vence nas chaves lidas;
                // chave lida ausente sai do cache (apagada em outro
                // aparelho), salvo escrita pendente; chaves não
                // lidas ficam como estão.
                let mut remote: std::collections::BTreeMap<String, Option<String>> = cache
                    .iter()
                    .map(|(k, v)| (k.clone(), Some(v.clone())))
                    .collect();
                for (key, value) in values {
                    remote.insert(key.clone(), value.clone());
                }
                *cache = cloud_sync::reconcile(cache, &remote, &pending);
            }
        }
        CloudOp::Keys => {
            if let Some(keys) = &outcome.keys {
                cache.retain(|key, _| keys.contains(key) || pending.contains(key));
            }
        }
    }
}

async fn cloud_storage(
    state: &mut State,
    client: &Client,
    chat_id: String,
    req_id: String,
    op: CloudOp,
    evt_tx: &Sender<Event>,
) {
    // Validação oficial antes de qualquer rede/fila.
    if let Err(e) = cloud_sync::plan_calls(&op) {
        cloud_result(evt_tx, &chat_id, &req_id, false, Err(e.to_string()));
        return;
    }
    let Some(peer) = state.peers.get(&chat_id).copied() else {
        cloud_result(
            evt_tx,
            &chat_id,
            &req_id,
            false,
            Err("bot desconhecido: recarregue a lista de chats".into()),
        );
        return;
    };
    let bot = tl::enums::InputUser::from(&peer);
    match cloud_exec_op(client, bot, &op).await {
        Ok(outcome) => {
            cloud_apply_cache(state, &chat_id, &op, &outcome);
            cloud_result(evt_tx, &chat_id, &req_id, false, Ok(outcome));
        }
        Err(e) if cloud_is_write(&op) => {
            // Fila offline: coalescência da fila pode aposentar
            // seqs antigos da mesma chave — os req_ids deles
            // migram p/ a escrita nova (ninguém fica sem resposta).
            let queue = state.cloud_queues.entry(chat_id.clone()).or_default();
            let before: Vec<u64> = queue.due(u64::MAX).iter().map(|p| p.seq).collect();
            match queue.enqueue(op) {
                Ok(seq) => {
                    let after: Vec<u64> = queue.due(u64::MAX).iter().map(|p| p.seq).collect();
                    let mut reqs = vec![req_id.clone()];
                    for old in before.iter().filter(|seq| !after.contains(seq)) {
                        if let Some(mut old_reqs) =
                            state.cloud_pending_reqs.remove(&(chat_id.clone(), *old))
                        {
                            reqs.append(&mut old_reqs);
                        }
                    }
                    state
                        .cloud_pending_reqs
                        .insert((chat_id.clone(), seq), reqs);
                    cloud_result(
                        evt_tx,
                        &chat_id,
                        &req_id,
                        true,
                        Err(format!(
                            "sem confirmação do servidor ({e}); escrita na fila offline"
                        )),
                    );
                }
                Err(queue_err) => {
                    cloud_result(evt_tx, &chat_id, &req_id, false, Err(queue_err.to_string()));
                }
            }
        }
        Err(e) => cloud_result(evt_tx, &chat_id, &req_id, false, Err(e)),
    }
}

/// Flush das escritas vencidas (chamado no tick de 250 ms).
async fn cloud_flush_due(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    let now = now_ms();
    let chat_ids: Vec<String> = state
        .cloud_queues
        .iter()
        .filter(|(_, q)| !q.due(now).is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    for chat_id in chat_ids {
        let due = state
            .cloud_queues
            .get(&chat_id)
            .map(|q| q.due(now))
            .unwrap_or_default();
        for pending in due {
            let reqs = state
                .cloud_pending_reqs
                .get(&(chat_id.clone(), pending.seq))
                .cloned()
                .unwrap_or_default();
            if pending.attempts >= CLOUD_MAX_ATTEMPTS {
                if let Some(queue) = state.cloud_queues.get_mut(&chat_id) {
                    queue.ack(pending.seq);
                }
                state
                    .cloud_pending_reqs
                    .remove(&(chat_id.clone(), pending.seq));
                for req_id in &reqs {
                    cloud_result(
                        evt_tx,
                        &chat_id,
                        req_id,
                        false,
                        Err("CloudStorage: servidor não confirmou após retries".into()),
                    );
                }
                continue;
            }
            let Some(peer) = state.peers.get(&chat_id).copied() else {
                if let Some(queue) = state.cloud_queues.get_mut(&chat_id) {
                    queue.fail(pending.seq, now);
                }
                continue;
            };
            let bot = tl::enums::InputUser::from(&peer);
            match cloud_exec_op(client, bot, &pending.op).await {
                Ok(outcome) => {
                    if let Some(queue) = state.cloud_queues.get_mut(&chat_id) {
                        queue.ack(pending.seq);
                    }
                    state
                        .cloud_pending_reqs
                        .remove(&(chat_id.clone(), pending.seq));
                    cloud_apply_cache(state, &chat_id, &pending.op, &outcome);
                    for req_id in &reqs {
                        cloud_result(evt_tx, &chat_id, req_id, false, Ok(outcome.clone()));
                    }
                }
                Err(_) => {
                    if let Some(queue) = state.cloud_queues.get_mut(&chat_id) {
                        queue.fail(pending.seq, now_ms());
                    }
                }
            }
        }
    }
}

async fn invoke_custom_method(
    state: &mut State,
    client: &Client,
    chat_id: String,
    req_id: String,
    method: String,
    params_json: String,
    evt_tx: &Sender<Event>,
) {
    let outcome = async {
        let call = cloud_sync::generic_call(&method, &params_json).map_err(|e| e.to_string())?;
        let peer = state
            .peers
            .get(&chat_id)
            .copied()
            .ok_or_else(|| "bot desconhecido: recarregue a lista de chats".to_string())?;
        let req = call.build_tl_request(tl::enums::InputUser::from(&peer));
        let result = client
            .invoke(&req)
            .await
            .map_err(|e| format!("invokeCustomMethod {method}: {e}"))?;
        Ok::<String, String>(cloud_sync::data_json_text(&result).to_string())
    }
    .await;
    let _ = evt_tx.send(Event::CustomMethodResult {
        chat_id,
        req_id,
        outcome,
    });
}

/// theme_params p/ requestWebView (DataJSON com cores do tema dark).
fn webview_theme_params() -> tl::enums::DataJson {
    tl::enums::DataJson::Json(tl::types::DataJson {
        data: serde_json::json!({
            "bg_color": "#0e1621", "text_color": "#ffffff",
            "hint_color": "#708499", "link_color": "#6ab3f3",
            "button_color": "#5288c1", "button_text_color": "#ffffff",
            "secondary_bg_color": "#17212b", "header_bg_color": "#17212b",
            "accent_text_color": "#6ab3f3", "section_bg_color": "#17212b",
            "section_header_text_color": "#6ab3f3",
            "subtitle_text_color": "#708499",
            "destructive_text_color": "#ec3942"
        })
        .to_string(),
    })
}

fn random_i64() -> i64 {
    let mut buf = [0u8; 8];
    let _ = getrandom::fill(&mut buf);
    i64::from_le_bytes(buf)
}

/// Menu do bot -> requestSimpleWebView -> URL com initData.
async fn open_bot_mini_app(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = lookup_peer(state, chat_id, evt_tx) else {
        return;
    };
    let bot = tl::enums::InputUser::from(&peer);
    let menu = client
        .invoke(&tl::functions::bots::GetBotMenuButton {
            user_id: bot.clone(),
        })
        .await;
    let url = match menu {
        Ok(tl::enums::BotMenuButton::Button(b)) => Some(b.url),
        Ok(_) => None,
        Err(e) => {
            send_err(evt_tx, format!("menu do bot: {e}"));
            return;
        }
    };
    let result = client
        .invoke(&tl::functions::messages::RequestSimpleWebView {
            from_switch_webview: false,
            from_side_menu: false,
            compact: false,
            fullscreen: false,
            bot,
            url,
            start_param: None,
            theme_params: Some(webview_theme_params()),
            platform: "tdesktop".into(),
        })
        .await;
    match result {
        Ok(tl::enums::WebViewResult::Url(r)) => {
            let _ = evt_tx.send(Event::MiniAppReady {
                chat_id: chat_id.to_string(),
                url: RedactedUrl(r.url),
                query_id: None,
            });
        }
        Err(e) => send_err(evt_tx, format!("abrir mini app: {e}")),
    }
}

/// Botão web_app -> requestWebView (inline) ou simple.
async fn open_web_app_button(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    url: String,
    simple: bool,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = lookup_peer(state, chat_id, evt_tx) else {
        return;
    };
    if simple {
        let result = client
            .invoke(&tl::functions::messages::RequestSimpleWebView {
                from_switch_webview: false,
                from_side_menu: false,
                compact: false,
                fullscreen: false,
                bot: tl::enums::InputUser::from(&peer),
                url: Some(url),
                start_param: None,
                theme_params: Some(webview_theme_params()),
                platform: "tdesktop".into(),
            })
            .await;
        match result {
            Ok(tl::enums::WebViewResult::Url(r)) => {
                let _ = evt_tx.send(Event::MiniAppReady {
                    chat_id: chat_id.to_string(),
                    url: RedactedUrl(r.url),
                    query_id: None,
                });
            }
            Err(e) => send_err(evt_tx, format!("abrir mini app: {e}")),
        }
        return;
    }
    let result = client
        .invoke(&tl::functions::messages::RequestWebView {
            from_bot_menu: false,
            silent: false,
            compact: false,
            fullscreen: false,
            peer: tl::enums::InputPeer::from(peer),
            bot: tl::enums::InputUser::from(&peer),
            url: Some(url),
            start_param: None,
            theme_params: Some(webview_theme_params()),
            platform: "tdesktop".into(),
            reply_to: None,
            send_as: None,
        })
        .await;
    match result {
        Ok(tl::enums::WebViewResult::Url(r)) => {
            let _ = evt_tx.send(Event::MiniAppReady {
                chat_id: chat_id.to_string(),
                url: RedactedUrl(r.url),
                query_id: r.query_id,
            });
        }
        Err(e) => send_err(evt_tx, format!("abrir mini app: {e}")),
    }
}

/// Após login novo, updates em tempo real exigem reconectar (o stream
/// é criado no Connect). Avisamos e a UI reconecta sozinha.
async fn authorized(state: &mut State, _client: &Client, name: String, evt_tx: &Sender<Event>) {
    state.authorized = true;
    state.qr = None;
    state.qr_next_poll = None;
    let _ = evt_tx.send(Event::Authorized { name });
    let _ = evt_tx.send(Event::Status(
        "logado; reconectando para ativar updates em tempo real…".into(),
    ));
}

async fn load_dialogs(
    state: &mut State,
    client: &Client,
    limit: usize,
) -> Result<Vec<ChatSummary>, String> {
    let mut iter = client.iter_dialogs().limit(limit);
    let mut out = Vec::new();
    let mut pinned_order = 0i32;
    while let Some(dialog) = iter
        .next()
        .await
        .map_err(|e| format!("listar chats: {e}"))?
    {
        let peer_ref = dialog.peer_ref();
        let mut meta = DialogMeta::default();
        if let tl::enums::Dialog::Dialog(d) = &dialog.raw {
            meta.unread = d.unread_count;
            meta.pinned = d.pinned;
            if d.pinned {
                meta.pinned_order = Some(pinned_order);
                pinned_order += 1;
            }
            meta.read_outbox_max_id = d.read_outbox_max_id;
            meta.draft = draft_text(d.draft.as_ref());
            meta.dialog = Some(d.clone());
        }
        if let Some(msg) = &dialog.last_message {
            meta.preview = preview_of(msg);
            meta.last_date = msg.date().as_second();
            meta.outgoing_last = msg.outgoing();
            meta.preview_sender = if msg.outgoing() {
                None
            } else {
                msg.sender().and_then(|p| p.name()).map(str::to_string)
            };
            meta.preview_media_kind = match &msg.raw {
                tl::enums::Message::Message(m) => m
                    .media
                    .as_ref()
                    .map(|media| crate::tl_map::media_of(media).kind),
                _ => None,
            };
        }
        let mut summary = peer_summary(dialog.peer(), meta);
        if let Some(folders) = state.folder_membership.get(&summary.id) {
            for folder_id in folders {
                if !summary.folder_ids.contains(folder_id) {
                    summary.folder_ids.push(*folder_id);
                }
            }
        }
        state.peers.insert(summary.id.clone(), peer_ref);
        state
            .peer_objs
            .insert(summary.id.clone(), dialog.peer().clone());
        state.online.insert(summary.id.clone(), summary.online);
        out.push(summary);
    }
    // Fixados primeiro (na ordem do servidor), depois mais recentes.
    out.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| a.pinned_order.cmp(&b.pinned_order))
            .then_with(|| b.last_date.cmp(&a.last_date))
    });
    Ok(out)
}

async fn load_history(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    peer: PeerRef,
    limit: usize,
) -> Result<Vec<MessageItem>, String> {
    let mut iter = client.iter_messages(peer).limit(limit);
    let mut out = Vec::new();
    while let Some(msg) = iter.next().await.map_err(|e| format!("histórico: {e}"))? {
        if let Some(media) = msg.media() {
            state.media.insert((chat_id.to_string(), msg.id()), media);
        }
        out.push(item_for(state, chat_id, &msg));
    }
    out.reverse(); // cronológica, como no Telegram
                   // Segunda passada: a mensagem respondida pode ter sido lida
                   // depois da resposta na iteração (mais novas primeiro).
    for item in &mut out {
        if let Some(reply_to) = item.reply_to {
            if item.reply_preview.is_none() {
                item.reply_preview = state
                    .previews
                    .get(&(chat_id.to_string(), reply_to))
                    .cloned();
            }
            if item.reply_sender.is_none() {
                if let Some((sender_id, sender_name)) =
                    state.senders.get(&(chat_id.to_string(), reply_to))
                {
                    item.reply_sender_id = sender_id.clone();
                    item.reply_sender = sender_name.clone();
                }
            }
            fill_reply_thumb(state, chat_id, item);
        }
    }
    Ok(out)
}

/// Metadados do diálogo que acompanham o Peer no resumo.
#[derive(Default)]
struct DialogMeta {
    preview: String,
    last_date: i64,
    unread: i32,
    pinned: bool,
    pinned_order: Option<i32>,
    outgoing_last: bool,
    draft: String,
    read_outbox_max_id: i32,
    preview_sender: Option<String>,
    preview_media_kind: Option<crate::model::MediaKind>,
    /// Diálogo cru (mute/arquivado/menções/rascunho v2).
    dialog: Option<tl::types::Dialog>,
}

fn peer_summary(peer: &Peer, meta: DialogMeta) -> ChatSummary {
    let kind = match peer {
        Peer::User(_) => ChatKind::User,
        Peer::Group(_) => ChatKind::Group,
        Peer::Channel(_) => ChatKind::Channel,
        Peer::Community(_) => ChatKind::Community,
    };
    let id = peer.id().to_string();
    let mut summary = ChatSummary {
        photo_path: avatar_cached_path(&id),
        id,
        name: peer
            .name()
            .map(str::to_string)
            .unwrap_or_else(|| "Conta excluída".into()),
        username: peer.username().map(str::to_string),
        kind,
        preview: meta.preview,
        last_date: meta.last_date,
        unread: meta.unread,
        pinned: meta.pinned,
        pinned_order: meta.pinned_order,
        outgoing_last: meta.outgoing_last,
        draft: meta.draft,
        read_outbox_max_id: meta.read_outbox_max_id,
        preview_sender: meta.preview_sender,
        preview_media_kind: meta.preview_media_kind,
        is_bot: match peer {
            Peer::User(user) => user.is_bot(),
            _ => false,
        },
        ..Default::default()
    };
    // Modelo v2: flags do peer + diálogo cru, sem inventar nada.
    crate::tl_map::apply_peer_v2(&mut summary, peer);
    if let Some(dialog) = &meta.dialog {
        crate::tl_map::apply_dialog_v2(&mut summary, dialog, now_unix());
    }
    summary
}

/// Texto do rascunho do diálogo cru (vazio sem rascunho).
fn draft_text(draft: Option<&tl::enums::DraftMessage>) -> String {
    match draft {
        Some(tl::enums::DraftMessage::Message(d)) => d.message.clone(),
        _ => String::new(),
    }
}

fn media_label(media: &Media) -> &'static str {
    match media {
        Media::Photo(_) => "foto",
        Media::Document(_) => "documento",
        Media::Sticker(_) => "sticker",
        Media::Contact(_) => "contato",
        Media::Poll(_) => "enquete",
        Media::Geo(_) | Media::GeoLive(_) => "localização",
        Media::Dice(_) => "dado",
        Media::Venue(_) => "local",
        Media::WebPage(_) => "link",
        _ => "mídia",
    }
}

fn preview_of(msg: &Message) -> String {
    let text = msg.text().trim();
    if !text.is_empty() {
        return text.replace('\n', " ");
    }
    if let tl::enums::Message::Service(service) = &msg.raw {
        let actor = msg.sender().and_then(|p| p.name());
        let text = crate::tl_map::service_of(&service.action, actor).text;
        if !text.is_empty() {
            return text;
        }
    }
    match msg.media() {
        Some(media) => format!("[{}]", media_label(&media)),
        None => "[mensagem de serviço]".into(),
    }
}

fn message_item(msg: &Message) -> MessageItem {
    let mut item = MessageItem {
        id: msg.id(),
        text: msg.text().to_string(),
        outgoing: msg.outgoing(),
        date: msg.date().as_second(),
        sender: msg.sender().and_then(|p| p.name()).map(str::to_string),
        sender_username: msg.sender().and_then(|p| p.username()).map(str::to_string),
        media_label: msg.media().as_ref().map(media_label).map(str::to_string),
        reply_to: msg.reply_to_message_id(),
        edited: msg.edit_date().is_some() && !msg.edit_hide(),
        reactions: reactions_of(&msg.raw),
        views: msg.view_count(),
        // Resolvido por item_for a partir do histórico carregado.
        reply_preview: None,
        pinned: msg.pinned(),
        sticker: sticker_info_of(msg),
        web_app_buttons: web_app_buttons_of(&msg.raw),
        poll: match &msg.raw {
            tl::enums::Message::Message(m) => m
                .media
                .as_ref()
                .and_then(crate::surface_polls::poll_info_from_media),
            _ => None,
        },
        ..Default::default()
    };
    // Modelo v2: entidades/mídia/botões/serviço/forward/reações
    // detalhadas a partir do TL cru (campos antigos intactos).
    crate::tl_map::enrich_message_v2(&mut item, &msg.raw);
    if item.sender_id.is_none() {
        item.sender_id = msg.sender_id().map(|id| id.to_string());
    }
    item
}

/// Botões web_app do reply markup cru da mensagem.
fn web_app_buttons_of(raw: &tl::enums::Message) -> Vec<WebAppButton> {
    let tl::enums::Message::Message(m) = raw else {
        return Vec::new();
    };
    let Some(markup) = &m.reply_markup else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match markup {
        tl::enums::ReplyMarkup::ReplyInlineMarkup(markup) => {
            for row in &markup.rows {
                let tl::enums::KeyboardInlineButtonRow::Row(row) = row;
                for button in &row.buttons {
                    let tl::enums::KeyboardInlineButton::Button(button) = button;
                    if let tl::enums::InlineButtonType::WebView(web) = &button.r#type {
                        out.push(WebAppButton {
                            text: button.text.clone(),
                            url: web.url.clone(),
                            simple: false,
                        });
                    }
                }
            }
        }
        tl::enums::ReplyMarkup::ReplyKeyboardMarkup(markup) => {
            for row in &markup.rows {
                let tl::enums::KeyboardButtonRow::Row(row) = row;
                for button in &row.buttons {
                    let tl::enums::KeyboardButton::Button(button) = button;
                    if let tl::enums::ButtonType::SimpleWebView(web) = &button.r#type {
                        out.push(WebAppButton {
                            text: button.text.clone(),
                            url: web.url.clone(),
                            simple: true,
                        });
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Info do sticker da mensagem (id/emoji/tipo), se a mídia for sticker.
fn sticker_info_of(msg: &Message) -> Option<StickerInfo> {
    let media = msg.media()?;
    let Media::Sticker(sticker) = &media else {
        return None;
    };
    let doc = document_of(&sticker.document.raw.document)?;
    Some(StickerInfo {
        id: doc.id.to_string(),
        emoji: sticker.emoji().to_string(),
        kind: StickerKind::from_mime(&doc.mime_type),
    })
}

/// Document TL completo de um `tl::enums::Document`, se não for Empty.
fn document_of(document: &Option<tl::enums::Document>) -> Option<&tl::types::Document> {
    match document {
        Some(tl::enums::Document::Document(doc)) => Some(doc),
        _ => None,
    }
}

/// Reações da mensagem crua (vazio sem reações).
fn reactions_of(raw: &tl::enums::Message) -> Vec<ReactionItem> {
    match raw {
        tl::enums::Message::Message(m) => match &m.reactions {
            Some(reactions) => reactions_from_tl(reactions),
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn reactions_from_tl(reactions: &tl::enums::MessageReactions) -> Vec<ReactionItem> {
    crate::tl_map::reactions_detailed(reactions).0
}

/// Monta o item resolvendo reply_preview do que já foi carregado
/// e registra o trecho desta mensagem para respostas futuras.
fn item_for(state: &mut State, chat_id: &str, msg: &Message) -> MessageItem {
    let mut item = message_item(msg);
    // Mídia baixável + crua + thumb embutida desta mensagem:
    // download inteiro, thumb de quem citar esta e composer.
    // (Antes só o histórico registrava `media`; mensagem nova
    // em tempo real ficava sem download/thumb.)
    if let Some(media) = msg.media() {
        if state.media.len() > 10_000 {
            state.media.clear();
        }
        state.media.insert((chat_id.to_string(), item.id), media);
    }
    if let tl::enums::Message::Message(m) = &msg.raw {
        if let Some(media) = &m.media {
            if state.media_raw.len() > 10_000 {
                state.media_raw.clear();
            }
            state
                .media_raw
                .insert((chat_id.to_string(), item.id), media.clone());
        }
        if let Some(tl::enums::MessageReplyHeader::Header(h)) = &m.reply_to {
            if let (Some(reply_to), Some(reply_media)) = (h.reply_to_msg_id, &h.reply_media) {
                if state.reply_media_raw.len() > 10_000 {
                    state.reply_media_raw.clear();
                }
                state
                    .reply_media_raw
                    .insert((chat_id.to_string(), reply_to), reply_media.clone());
            }
        }
    }
    if let Some(thumb) = item.media.as_ref().and_then(|m| m.thumbnail.clone()) {
        if state.embedded_thumbs.len() > 10_000 {
            state.embedded_thumbs.clear();
        }
        state
            .embedded_thumbs
            .insert((chat_id.to_string(), item.id), thumb);
    }
    // Registra o Document do sticker p/ baixar/animar e reenviar depois.
    if let Some(info) = &item.sticker {
        if let Some(Media::Sticker(sticker)) = msg.media() {
            if let Some(doc) = document_of(&sticker.document.raw.document) {
                state.stickers.insert(info.id.clone(), doc.clone());
            }
        }
    }
    if let Some(reply_to) = item.reply_to {
        item.reply_preview = state
            .previews
            .get(&(chat_id.to_string(), reply_to))
            .cloned();
        if item.reply_sender.is_none() {
            if let Some((sender_id, sender_name)) =
                state.senders.get(&(chat_id.to_string(), reply_to))
            {
                item.reply_sender_id = sender_id.clone();
                item.reply_sender = sender_name.clone();
            }
        }
        fill_reply_thumb(state, chat_id, &mut item);
    }
    if item.via_bot_name.is_none() {
        if let Some(via_bot_id) = &item.via_bot_id {
            item.via_bot_name = state
                .peer_objs
                .get(via_bot_id)
                .and_then(|peer| peer.name())
                .map(str::to_string);
        }
    }
    if let Some(forwarded) = &mut item.forwarded_from {
        if forwarded.sender_name.is_none() {
            if let Some(sender_id) = &forwarded.sender_id {
                forwarded.sender_name = state
                    .peer_objs
                    .get(sender_id)
                    .and_then(|peer| peer.name())
                    .map(str::to_string);
            }
        }
    }
    register_preview(state, chat_id, &item);
    item
}

/// Preenche thumb/placeholder do reply a partir do que já se
/// sabe da citada (embutida, mídia crua, `reply_media` ou o
/// rótulo do preview). Sem thumb embutida mas com mídia visual,
/// `reply_has_thumb` fica ligado p/ a UI pedir o download.
fn fill_reply_thumb(state: &State, chat_id: &str, item: &mut MessageItem) {
    let Some(reply_to) = item.reply_to else {
        return;
    };
    let key = (chat_id.to_string(), reply_to);
    if item.reply_thumb.is_none() {
        item.reply_thumb = state.embedded_thumbs.get(&key).cloned();
    }
    if item.reply_thumb.is_some() {
        item.reply_has_thumb = true;
        return;
    }
    if item.reply_has_thumb {
        return; // reply_media do header já disse que tem
    }
    let raw = state
        .reply_media_raw
        .get(&key)
        .or_else(|| state.media_raw.get(&key));
    if let Some(media) = raw {
        item.reply_has_thumb = actions_service::media_has_reply_thumb(media);
        return;
    }
    // Citada fora do carregado e sem reply_media: o preview
    // "[foto]"/"[documento]"/… indica mídia visual.
    if let Some(preview) = &item.reply_preview {
        item.reply_has_thumb = matches!(
            preview.as_str(),
            "[foto]" | "[documento]" | "[sticker]" | "[mídia]"
        );
    }
}

fn register_preview(state: &mut State, chat_id: &str, item: &MessageItem) {
    let text = item.text.trim();
    let preview = if !text.is_empty() {
        truncate_chars(&text.replace('\n', " "), 80)
    } else {
        match &item.media_label {
            Some(label) => format!("[{label}]"),
            None => return,
        }
    };
    // Teto simples: sem crescimento infinito numa sessão longa.
    if state.previews.len() > 10_000 {
        state.previews.clear();
    }
    state
        .previews
        .insert((chat_id.to_string(), item.id), preview);
    if state.senders.len() > 10_000 {
        state.senders.clear();
    }
    state.senders.insert(
        (chat_id.to_string(), item.id),
        (item.sender_id.clone(), item.sender.clone()),
    );
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn emit_sent(state: &mut State, evt_tx: &Sender<Event>, chat_id: String, msg: &Message) {
    let message = item_for(state, &chat_id, msg);
    let _ = evt_tx.send(Event::Sent { chat_id, message });
}

/// PeerRef do chat ou erro amigável já enviado.
fn lookup_peer(state: &State, chat_id: &str, evt_tx: &Sender<Event>) -> Option<PeerRef> {
    match state.peers.get(chat_id).copied() {
        Some(peer) => Some(peer),
        None => {
            send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
            None
        }
    }
}

/// Relê mensagens do servidor e emite como Incoming (edição):
/// é assim que edição/fixado/reação confirmam o estado real.
async fn refetch(
    state: &mut State,
    client: &Client,
    chat_id: &str,
    peer: PeerRef,
    message_ids: &[i32],
    evt_tx: &Sender<Event>,
) {
    match client.get_messages_by_id(peer, message_ids).await {
        Ok(messages) => {
            let mut emitted = false;
            for msg in messages.into_iter().flatten() {
                let message = item_for(state, chat_id, &msg);
                let _ = evt_tx.send(Event::Incoming {
                    chat_id: chat_id.to_string(),
                    message,
                });
                emitted = true;
            }
            if !emitted {
                let _ = evt_tx.send(Event::Status(
                    "aplicado; recarregue o histórico para ver".into(),
                ));
            }
        }
        Err(e) => {
            let _ = evt_tx.send(Event::Status(format!("aplicado, mas reler falhou: {e}")));
        }
    }
}

/// Pastas via TL cru (`messages.getDialogFilters`): o grammers
/// não tem método pronto. A pasta padrão ("todos os chats", sem
/// lista de peers) fica de fora — a UI já tem a visão completa.
async fn load_folders(state: &mut State, client: &Client) -> Result<Vec<FolderItem>, String> {
    let result = client
        .invoke(&tl::functions::messages::GetDialogFilters {})
        .await
        .map_err(|e| format!("listar pastas: {e}"))?;
    let tl::enums::messages::DialogFilters::Filters(filters) = result;
    let mut out = Vec::new();
    for filter in &filters.filters {
        // Registra os peers da pasta para o chat abrir mesmo se
        // ele não estiver na lista de diálogos carregada.
        for peer in folder_input_peers(filter) {
            if let (Some(chat_id), Some(peer_ref)) =
                (input_peer_chat_id(peer), input_peer_ref(peer))
            {
                state.peers.entry(chat_id).or_insert(peer_ref);
            }
        }
        if let Some(folder) = folder_item(filter) {
            for chat_id in &folder.chat_ids {
                let entry = state.folder_membership.entry(chat_id.clone()).or_default();
                if !entry.contains(&folder.id) {
                    entry.push(folder.id);
                }
            }
            out.push(folder);
        }
    }
    Ok(out)
}

fn folder_input_peers(filter: &tl::enums::DialogFilter) -> Vec<&tl::enums::InputPeer> {
    match filter {
        tl::enums::DialogFilter::Filter(f) => f
            .pinned_peers
            .iter()
            .chain(f.include_peers.iter())
            .collect(),
        tl::enums::DialogFilter::Chatlist(f) => f
            .pinned_peers
            .iter()
            .chain(f.include_peers.iter())
            .collect(),
        tl::enums::DialogFilter::Default => Vec::new(),
    }
}

/// Mapeamento puro pasta TL → FolderItem (`None` = pasta padrão).
fn folder_item(filter: &tl::enums::DialogFilter) -> Option<FolderItem> {
    fn ids(peers: &[tl::enums::InputPeer]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for peer in peers {
            if let Some(chat_id) = input_peer_chat_id(peer) {
                if !out.contains(&chat_id) {
                    out.push(chat_id);
                }
            }
        }
        out
    }
    match filter {
        tl::enums::DialogFilter::Filter(f) => {
            let tl::enums::TextWithEntities::Entities(title) = &f.title;
            let pinned_chat_ids = ids(&f.pinned_peers);
            let include_chat_ids = ids(&f.include_peers);
            let mut chat_ids = pinned_chat_ids.clone();
            for chat_id in &include_chat_ids {
                if !chat_ids.contains(chat_id) {
                    chat_ids.push(chat_id.clone());
                }
            }
            Some(FolderItem {
                id: f.id,
                title: title.text.clone(),
                title_entities: crate::tl_map::entities_of(&title.entities),
                emoticon: f.emoticon.clone(),
                color: f.color,
                contacts: f.contacts,
                non_contacts: f.non_contacts,
                groups: f.groups,
                broadcasts: f.broadcasts,
                bots: f.bots,
                exclude_muted: f.exclude_muted,
                exclude_read: f.exclude_read,
                exclude_archived: f.exclude_archived,
                pinned_chat_ids,
                include_chat_ids,
                exclude_chat_ids: ids(&f.exclude_peers),
                chat_ids,
                ..Default::default()
            })
        }
        tl::enums::DialogFilter::Chatlist(f) => {
            let tl::enums::TextWithEntities::Entities(title) = &f.title;
            let pinned_chat_ids = ids(&f.pinned_peers);
            let include_chat_ids = ids(&f.include_peers);
            let mut chat_ids = pinned_chat_ids.clone();
            for chat_id in &include_chat_ids {
                if !chat_ids.contains(chat_id) {
                    chat_ids.push(chat_id.clone());
                }
            }
            Some(FolderItem {
                id: f.id,
                title: title.text.clone(),
                title_entities: crate::tl_map::entities_of(&title.entities),
                emoticon: f.emoticon.clone(),
                color: f.color,
                is_chatlist: true,
                pinned_chat_ids,
                include_chat_ids,
                chat_ids,
                ..Default::default()
            })
        }
        tl::enums::DialogFilter::Default => None,
    }
}

/// chat_id (Bot API dialog id em texto) de um InputPeer.
fn input_peer_chat_id(peer: &tl::enums::InputPeer) -> Option<String> {
    let id = match peer {
        tl::enums::InputPeer::User(u) => PeerId::user(u.user_id),
        tl::enums::InputPeer::Chat(c) => PeerId::chat(c.chat_id),
        tl::enums::InputPeer::Channel(c) => PeerId::channel(c.channel_id),
        tl::enums::InputPeer::UserFromMessage(u) => PeerId::user(u.user_id),
        tl::enums::InputPeer::ChannelFromMessage(c) => PeerId::channel(c.channel_id),
        // "Mensagens salvas" não tem dialog id próprio aqui.
        tl::enums::InputPeer::Empty | tl::enums::InputPeer::PeerSelf => None,
    };
    id.map(|id| id.to_string())
}

/// PeerRef utilizável de um InputPeer completo (com access_hash).
fn input_peer_ref(peer: &tl::enums::InputPeer) -> Option<PeerRef> {
    match peer {
        tl::enums::InputPeer::User(u) => Some(PeerRef::from(u)),
        tl::enums::InputPeer::Chat(c) => Some(PeerRef::from(c)),
        tl::enums::InputPeer::Channel(c) => Some(PeerRef::from(c)),
        _ => None,
    }
}

/// Busca global (`messages.searchGlobal` via iterador do grammers),
/// registrando os peers encontrados para o chat abrir direto.
async fn search_messages(
    state: &mut State,
    client: &Client,
    query: &str,
) -> Result<Vec<SearchHit>, String> {
    let mut iter = client.search_all_messages().query(query).limit(50);
    let mut out = Vec::new();
    while let Some(msg) = iter.next().await.map_err(|e| format!("buscar: {e}"))? {
        let chat_id = msg.peer_id().to_string();
        let chat_name = match msg.peer() {
            Some(peer) => {
                state.peer_objs.insert(chat_id.clone(), peer.clone());
                if !state.peers.contains_key(&chat_id) {
                    if let Ok(Some(peer_ref)) = peer.to_ref().await {
                        state.peers.insert(chat_id.clone(), peer_ref);
                    }
                }
                peer.name()
                    .map(str::to_string)
                    .unwrap_or_else(|| chat_id.clone())
            }
            None => chat_id.clone(),
        };
        let message = item_for(state, &chat_id, &msg);
        out.push(SearchHit {
            chat_id,
            chat_name,
            message,
        });
    }
    Ok(out)
}

/// Stickers recentes via TL cru (`messages.getRecentStickers`);
/// os Document ficam guardados para o SendSticker reenviar.
async fn load_recent_stickers(
    state: &mut State,
    client: &Client,
) -> Result<Vec<StickerItem>, String> {
    let result = client
        .invoke(&tl::functions::messages::GetRecentStickers {
            attached: false,
            hash: 0,
        })
        .await
        .map_err(|e| format!("stickers recentes: {e}"))?;
    match result {
        tl::enums::messages::RecentStickers::NotModified => Ok(state.recent_stickers.clone()),
        tl::enums::messages::RecentStickers::Stickers(recent) => {
            let mut out = Vec::new();
            for document in recent.stickers {
                let tl::enums::Document::Document(doc) = document else {
                    continue;
                };
                let item = StickerItem {
                    id: doc.id.to_string(),
                    emoji: sticker_emoji(&doc),
                    kind: StickerKind::from_mime(&doc.mime_type),
                };
                state.stickers.insert(item.id.clone(), doc);
                out.push(item);
            }
            state.recent_stickers = out.clone();
            Ok(out)
        }
    }
}

/// Emoji associado ao sticker (atributo Sticker), se houver.
fn sticker_emoji(doc: &tl::types::Document) -> String {
    for attribute in &doc.attributes {
        if let tl::enums::DocumentAttribute::Sticker(sticker) = attribute {
            return sticker.alt.clone();
        }
    }
    String::new()
}

fn avatar_path(chat_id: &str) -> PathBuf {
    data_dir().join("avatars").join(format!("{chat_id}.jpg"))
}

/// Caminho da foto em cache, se já baixada (e não vazia).
fn avatar_cached_path(chat_id: &str) -> Option<String> {
    let path = avatar_path(chat_id);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > 0 => Some(path.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// Baixa a foto de perfil (pequena) para o cache local, ou emite
/// direto se já estiver lá. Sem foto/sem peer conhecido = erro
/// honesto, nunca um arquivo inventado.
async fn load_avatar(state: &mut State, client: &Client, chat_id: String, evt_tx: &Sender<Event>) {
    // chat_id vira nome de arquivo: só dígitos e sinal.
    if chat_id.is_empty() || !chat_id.chars().all(|c| c.is_ascii_digit() || c == '-') {
        send_err(evt_tx, "chat inválido para avatar".into());
        return;
    }
    if let Some(path) = avatar_cached_path(&chat_id) {
        let _ = evt_tx.send(Event::Avatar { chat_id, path });
        return;
    }
    let Some(peer) = state.peer_objs.get(&chat_id).cloned() else {
        send_err(evt_tx, "chat desconhecido: recarregue a lista".into());
        return;
    };
    let photo = match peer.photo(false).await {
        Ok(Some(photo)) => photo,
        Ok(None) => {
            send_err(evt_tx, "esse chat não tem foto de perfil".into());
            return;
        }
        Err(e) => {
            send_err(evt_tx, format!("foto de perfil: {e}"));
            return;
        }
    };
    let path = avatar_path(&chat_id);
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            send_err(evt_tx, format!("pasta de avatares: {e}"));
            return;
        }
    }
    match client.download_media(&photo, &path).await {
        Ok(()) => {
            let _ = evt_tx.send(Event::Avatar {
                chat_id,
                path: path.to_string_lossy().into_owned(),
            });
        }
        Err(e) => send_err(evt_tx, format!("baixar avatar: {e}")),
    }
}

/// Downloadable a partir do Document TL cru (sticker recente ou de
/// mensagem): mesma localização que o grammers monta p/ Document.
struct StickerDownload<'a>(&'a tl::types::Document);

impl Downloadable for StickerDownload<'_> {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(
            tl::types::InputDocumentFileLocation {
                id: self.0.id,
                access_hash: self.0.access_hash,
                file_reference: self.0.file_reference.clone(),
                thumb_size: String::new(),
            }
            .into(),
        )
    }

    fn size(&self) -> Option<usize> {
        usize::try_from(self.0.size).ok()
    }

    fn dc_id(&self) -> Option<i32> {
        Some(self.0.dc_id)
    }
}

fn sticker_cache_path(sticker_id: &str, kind: StickerKind) -> PathBuf {
    data_dir()
        .join("stickers")
        .join(format!("{sticker_id}.{}", kind.extension()))
}

/// Arquivo de sticker já em cache (qualquer extensão conhecida).
fn sticker_cached(sticker_id: &str) -> Option<(String, StickerKind)> {
    for kind in [
        StickerKind::AnimatedTgs,
        StickerKind::VideoWebm,
        StickerKind::Static,
        StickerKind::Unknown,
    ] {
        let path = sticker_cache_path(sticker_id, kind);
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > 0 {
                return Some((path.to_string_lossy().into_owned(), kind));
            }
        }
    }
    None
}

/// Baixa o arquivo do sticker p/ o cache local (ou emite direto se
/// já estiver lá), p/ a UI tocar TGS/WebM/WebP. O Document precisa
/// ter sido visto (recentes ou histórico); sem ele, erro honesto.
async fn load_sticker_file(
    state: &State,
    client: &Client,
    sticker_id: String,
    evt_tx: &Sender<Event>,
) {
    // sticker_id vira nome de arquivo: só dígitos e sinal.
    if sticker_id.is_empty() || !sticker_id.chars().all(|c| c.is_ascii_digit() || c == '-') {
        send_err(evt_tx, "sticker inválido".into());
        return;
    }
    if let Some((path, kind)) = sticker_cached(&sticker_id) {
        let _ = evt_tx.send(Event::StickerFile {
            sticker_id,
            path,
            kind,
        });
        return;
    }
    let Some(doc) = state.stickers.get(&sticker_id) else {
        send_err(
            evt_tx,
            "sticker desconhecido: recarregue recentes/histórico".into(),
        );
        return;
    };
    let kind = StickerKind::from_mime(&doc.mime_type);
    let path = sticker_cache_path(&sticker_id, kind);
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            send_err(evt_tx, format!("pasta de stickers: {e}"));
            return;
        }
    }
    match client.download_media(&StickerDownload(doc), &path).await {
        Ok(()) => {
            let _ = evt_tx.send(Event::StickerFile {
                sticker_id,
                path: path.to_string_lossy().into_owned(),
                kind,
            });
        }
        Err(e) => send_err(evt_tx, format!("baixar sticker: {e}")),
    }
}

/// Updates crus que o grammers não embrulha: presença, digitando,
/// recibos de leitura, reações e fixados. Rascunho
/// (UpdateDraftMessage) não tem evento no contrato e é ignorado —
/// ele chega atualizado no próximo LoadDialogs.
async fn handle_raw_update(state: &mut State, raw: &tl::enums::Update, evt_tx: &Sender<Event>) {
    // QR aceito no celular: se houver stream, o servidor avisa —
    // poll imediato em vez de esperar o intervalo.
    if matches!(raw, tl::enums::Update::LoginToken) && state.qr.is_some() {
        state.qr_next_poll = Some(std::time::Instant::now());
        return;
    }
    if handle_secret_update(state, raw, evt_tx).await {
        return;
    }
    if call_service::handle_call_update(state, raw, evt_tx).await {
        return;
    }
    if let Some((chat_id, online, typing)) = raw_presence(raw) {
        // Digitando não informa online: mantém o último conhecido
        // (digitar implica estar online agora).
        let online = match online {
            Some(online) => {
                state.online.insert(chat_id.clone(), online);
                online
            }
            None => typing || state.online.get(&chat_id).copied().unwrap_or(false),
        };
        let _ = evt_tx.send(Event::Presence {
            chat_id,
            online,
            typing,
        });
        return;
    }
    if let Some((chat_id, max_id)) = raw_read_receipt(raw) {
        let _ = evt_tx.send(Event::ReadReceipt { chat_id, max_id });
        return;
    }
    // Transcrição pronta/pendente empurrada pelo servidor
    // (o polling do actions_service é o fallback).
    if let tl::enums::Update::TranscribedAudio(u) = raw {
        let _ = evt_tx.send(Event::Transcription {
            chat_id: PeerId::from(&u.peer).to_string(),
            message_id: u.msg_id,
            pending: u.pending,
            text: u.text.clone(),
            trial_remains_num: None,
            trial_remains_until_date: None,
        });
        return;
    }
    // Reação/fixado: relê a mensagem para emitir o estado real.
    let (chat_id, message_ids) = match raw {
        tl::enums::Update::MessageReactions(u) => {
            (PeerId::from(&u.peer).to_string(), vec![u.msg_id])
        }
        tl::enums::Update::PinnedMessages(u) => {
            (PeerId::from(&u.peer).to_string(), u.messages.clone())
        }
        tl::enums::Update::PinnedChannelMessages(u) => match PeerId::channel(u.channel_id) {
            Some(id) => (id.to_string(), u.messages.clone()),
            None => return,
        },
        _ => return,
    };
    if let (Some(client), Some(peer)) = (state.client.clone(), state.peers.get(&chat_id).copied()) {
        refetch(state, &client, &chat_id, peer, &message_ids, evt_tx).await;
    }
}

/// (chat_id, online se informado, digitando) de um update cru.
fn raw_presence(raw: &tl::enums::Update) -> Option<(String, Option<bool>, bool)> {
    let typing = |action: &tl::enums::SendMessageAction| {
        !matches!(
            action,
            tl::enums::SendMessageAction::SendMessageCancelAction
        )
    };
    match raw {
        tl::enums::Update::UserStatus(u) => Some((
            PeerId::user(u.user_id)?.to_string(),
            Some(matches!(u.status, tl::enums::UserStatus::Online(_))),
            false,
        )),
        tl::enums::Update::UserTyping(u) => Some((
            PeerId::user(u.user_id)?.to_string(),
            None,
            typing(&u.action),
        )),
        tl::enums::Update::ChatUserTyping(u) => Some((
            PeerId::chat(u.chat_id)?.to_string(),
            None,
            typing(&u.action),
        )),
        tl::enums::Update::ChannelUserTyping(u) => Some((
            PeerId::channel(u.channel_id)?.to_string(),
            None,
            typing(&u.action),
        )),
        _ => None,
    }
}

/// Recibo de leitura (outbox) de um update cru. Inbox é a nossa
/// própria leitura e não vira recibo.
fn raw_read_receipt(raw: &tl::enums::Update) -> Option<(String, i32)> {
    match raw {
        tl::enums::Update::ReadHistoryOutbox(u) => {
            Some((PeerId::from(&u.peer).to_string(), u.max_id))
        }
        tl::enums::Update::ReadChannelOutbox(u) => {
            Some((PeerId::channel(u.channel_id)?.to_string(), u.max_id))
        }
        _ => None,
    }
}

/// Config carregada do ambiente/arquivo, para a UI pré-preencher.
pub fn load_config() -> Config {
    Config::load()
}

// ---------------------------------------------------------------------
// Secret chats (E2E): handshake, mensagens, arquivos, re-keying.
// Protocolo: core.telegram.org/api/end-to-end. Nada de auto-aceitar
// pedido: consentimento é da UI/usuário.
// ---------------------------------------------------------------------

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn load_vault(state: &mut State, evt_tx: &Sender<Event>) {
    if state.api_hash.is_empty() {
        return;
    }
    match SecretVault::load(&state.api_hash) {
        Ok(vault) => {
            state.vault = Some(vault);
            emit_secret_list(state, evt_tx);
        }
        Err(e) => send_err(evt_tx, format!("secret chats: {e}")),
    }
}

fn save_vault(state: &State, evt_tx: &Sender<Event>) {
    if let Some(vault) = &state.vault {
        if let Err(e) = vault.save(&state.api_hash) {
            send_err(evt_tx, format!("salvar cofre secreto: {e}"));
        }
    }
}

fn emit_secret_list(state: &State, evt_tx: &Sender<Event>) {
    let mut list: Vec<SecretChatSummary> = state
        .vault
        .as_ref()
        .map(|v| {
            v.chats
                .values()
                .filter(|c| c.status != SecretChatStatus::Discarded)
                .map(|c| c.summary())
                .collect()
        })
        .unwrap_or_default();
    list.sort_by_key(|c| std::cmp::Reverse(c.last_date));
    let _ = evt_tx.send(Event::SecretChats(list));
}

fn emit_secret_updated(state: &State, id: i32, evt_tx: &Sender<Event>) {
    if let Some(chat) = vault_chat(state, id) {
        let _ = evt_tx.send(Event::SecretChatUpdated(chat.summary()));
    }
}

fn vault_chat(state: &State, id: i32) -> Option<&SecretChatState> {
    state.vault.as_ref().and_then(|v| v.chats.get(&id))
}

fn vault_chat_mut(state: &mut State, id: i32) -> Option<&mut SecretChatState> {
    state.vault.as_mut().and_then(|v| v.chats.get_mut(&id))
}

fn input_encrypted_chat(chat: &SecretChatState) -> tl::enums::InputEncryptedChat {
    tl::types::InputEncryptedChat {
        chat_id: chat.id,
        access_hash: chat.access_hash,
    }
    .into()
}

/// Parâmetros DH atuais (cache no cofre; valida primo seguro só
/// quando o servidor troca a versão — Miller-Rabin é caro).
async fn dh_params(state: &mut State, client: &Client) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
    let version = state.vault.as_ref().map(|v| v.dh_version).unwrap_or(0);
    let result = client
        .invoke(&tl::functions::messages::GetDhConfig {
            version,
            random_length: 256,
        })
        .await
        .map_err(|e| format!("getDhConfig: {e}"))?;
    match result {
        tl::enums::messages::DhConfig::Config(cfg) => {
            secret::validate_dh_params(cfg.g, &cfg.p).map_err(|e| e.to_string())?;
            if let Some(vault) = &mut state.vault {
                vault.dh_g = cfg.g;
                vault.dh_p_hex = secret::to_hex(&cfg.p);
                vault.dh_version = cfg.version;
            }
            Ok((cfg.g, cfg.p, cfg.random))
        }
        tl::enums::messages::DhConfig::NotModified(cfg) => {
            let vault = state.vault.as_ref().ok_or("cofre secreto não carregado")?;
            let p = secret::from_hex(&vault.dh_p_hex)
                .filter(|p| !p.is_empty())
                .ok_or("dhConfigNotModified sem cache local")?;
            Ok((vault.dh_g, p, cfg.random))
        }
    }
}

async fn secret_start(
    state: &mut State,
    client: &Client,
    user_chat_id: &str,
    evt_tx: &Sender<Event>,
) {
    let Some(peer) = state.peers.get(user_chat_id).copied() else {
        send_err(evt_tx, "usuário desconhecido: recarregue a lista".into());
        return;
    };
    if peer.id.kind() != PeerKind::User {
        send_err(evt_tx, "chat secreto é só com usuário, um a um".into());
        return;
    }
    let peer_user_id = peer.id.bare_id().unwrap_or(0);
    if peer_user_id <= 0 {
        send_err(
            evt_tx,
            "não dá para abrir chat secreto consigo mesmo".into(),
        );
        return;
    }
    let peer_name = state
        .peer_objs
        .get(user_chat_id)
        .map(|p| p.name().unwrap_or("usuário").to_string())
        .unwrap_or_else(|| "usuário".into());
    if state.vault.is_none() {
        load_vault(state, evt_tx);
    }
    // Já existe secreto ativo com esse usuário? Reaproveita.
    if let Some(existing) = state.vault.as_ref().and_then(|v| {
        v.chats
            .values()
            .find(|c| c.peer_user_id == peer_user_id && c.status != SecretChatStatus::Discarded)
    }) {
        let summary = existing.summary();
        let _ = evt_tx.send(Event::SecretChatUpdated(summary));
        return;
    }
    let (g, p, server_random) = match dh_params(state, client).await {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e),
    };
    let dh = match DhExchange::generate(g, &p, &server_random) {
        Ok(dh) => dh,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let random_id = match secret::random_i32() {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let input_user: tl::enums::InputUser = (&peer).into();
    let result = client
        .invoke(&tl::functions::messages::RequestEncryption {
            user_id: input_user,
            random_id,
            g_a: dh.public.clone(),
        })
        .await;
    match result {
        Ok(tl::enums::EncryptedChat::Waiting(w)) => {
            let chat = SecretChatState::new_waiting(
                w.id,
                w.access_hash,
                peer_user_id,
                peer_name,
                &dh.private,
                now_unix(),
            );
            if let Some(vault) = &mut state.vault {
                vault.chats.insert(w.id, chat);
            }
            save_vault(state, evt_tx);
            emit_secret_updated(state, w.id, evt_tx);
            let _ = evt_tx.send(Event::Status(
                "pedido de chat secreto enviado; aguardando o outro lado aceitar".into(),
            ));
        }
        Ok(other) => send_err(
            evt_tx,
            format!("requestEncryption retornou estado inesperado: {other:?}"),
        ),
        Err(e) => send_err(evt_tx, format!("pedir chat secreto: {e}")),
    }
}

async fn secret_accept(state: &mut State, client: &Client, id: i32, evt_tx: &Sender<Event>) {
    let Some(chat) = vault_chat(state, id).cloned() else {
        send_err(evt_tx, "chat secreto desconhecido".into());
        return;
    };
    if chat.status != SecretChatStatus::Requested {
        send_err(evt_tx, "esse chat não está aguardando aceite".into());
        return;
    }
    let Some(g_a) = chat.pending_g_a_hex.as_deref().and_then(secret::from_hex) else {
        send_err(evt_tx, "pedido sem g_a guardado".into());
        return;
    };
    let (g, p, server_random) = match dh_params(state, client).await {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e),
    };
    let dh = match DhExchange::generate(g, &p, &server_random) {
        Ok(dh) => dh,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let key = match dh.shared_secret(&g_a, &p) {
        Ok(k) => k,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let result = client
        .invoke(&tl::functions::messages::AcceptEncryption {
            peer: input_encrypted_chat(&chat),
            g_b: dh.public.clone(),
            key_fingerprint: secret::key_fingerprint(&key),
        })
        .await;
    match result {
        Ok(_) => {
            if let Some(chat) = vault_chat_mut(state, id) {
                chat.set_ready(key, now_unix());
            }
            save_vault(state, evt_tx);
            emit_secret_updated(state, id, evt_tx);
            send_notify_layer(state, client, id).await;
            save_vault(state, evt_tx);
        }
        Err(e) => send_err(evt_tx, format!("aceitar chat secreto: {e}")),
    }
}

async fn secret_discard(
    state: &mut State,
    client: &Client,
    id: i32,
    delete_history: bool,
    evt_tx: &Sender<Event>,
) {
    // Avisa o outro lado dentro do E2E (flush) antes de descartar,
    // se a chave já existe — igual ao oficial ao apagar histórico.
    if delete_history {
        let _ = send_secret_service(state, client, id, SecretAction::FlushHistory).await;
    }
    let result = client
        .invoke(&tl::functions::messages::DiscardEncryption {
            delete_history,
            chat_id: id,
        })
        .await;
    match result {
        Ok(_) => {
            if let Some(vault) = &mut state.vault {
                vault.chats.remove(&id);
            }
            state.sent_blobs.remove(&id);
            save_vault(state, evt_tx);
            let _ = evt_tx.send(Event::SecretDiscarded { id });
        }
        Err(e) => send_err(evt_tx, format!("encerrar chat secreto: {e}")),
    }
}

fn purge_expired(chat: &mut SecretChatState, now: i64) {
    chat.messages
        .retain(|m| m.ttl <= 0 || m.date + i64::from(m.ttl) > now);
}

fn secret_history(state: &mut State, id: i32, evt_tx: &Sender<Event>) {
    let now = now_unix();
    let messages = match vault_chat_mut(state, id) {
        Some(chat) => {
            purge_expired(chat, now);
            chat.unread = 0;
            chat.messages.iter().map(SecretMessageItem::from).collect()
        }
        None => Vec::new(),
    };
    save_vault(state, evt_tx);
    let _ = evt_tx.send(Event::SecretHistory { id, messages });
    emit_secret_updated(state, id, evt_tx);
}

/// Envia blob cifrado já montado e guarda p/ resend.
async fn send_blob(
    state: &mut State,
    client: &Client,
    id: i32,
    blob: Vec<u8>,
    service: bool,
) -> Result<(), String> {
    let chat = vault_chat(state, id).ok_or("chat secreto desconhecido")?;
    let peer = input_encrypted_chat(chat);
    let wire_seq = chat.wire_out_seq() - 2; // seq usado neste blob
    let random_id = secret::random_i64().map_err(|e| e.to_string())?;
    let result = if service {
        client
            .invoke(&tl::functions::messages::SendEncryptedService {
                peer,
                random_id,
                data: blob.clone(),
            })
            .await
            .map(|_| ())
    } else {
        client
            .invoke(&tl::functions::messages::SendEncrypted {
                silent: false,
                peer,
                random_id,
                data: blob.clone(),
            })
            .await
            .map(|_| ())
    };
    result.map_err(|e| format!("enviar mensagem secreta: {e}"))?;
    let queue = state.sent_blobs.entry(id).or_default();
    queue.push_back((wire_seq, blob, service));
    while queue.len() > 100 {
        queue.pop_front();
    }
    Ok(())
}

/// Cifra e envia uma ação de serviço (TTL, leitura, rekey...).
async fn send_secret_service(
    state: &mut State,
    client: &Client,
    id: i32,
    action: SecretAction,
) -> Result<(), String> {
    let random_id = secret::random_i64().map_err(|e| e.to_string())?;
    let blob = {
        let chat = vault_chat_mut(state, id).ok_or("chat secreto desconhecido")?;
        if chat.status != SecretChatStatus::Ready {
            return Err("chat secreto ainda não está pronto".into());
        }
        chat.encrypt_outgoing(SecretInner::Service { random_id, action })
            .map_err(|e| e.to_string())?
    };
    send_blob(state, client, id, blob, true).await
}

async fn send_notify_layer(state: &mut State, client: &Client, id: i32) {
    let Some(chat) = vault_chat(state, id) else {
        return;
    };
    let Some(key) = chat.auth_key() else { return };
    let admin = chat.admin;
    let peer = input_encrypted_chat(chat);
    let Ok(plain) = secret::serialize_notify_layer8(SECRET_LAYER) else {
        return;
    };
    let Ok(blob) = secret::encrypt_message(&key, &plain, admin) else {
        return;
    };
    if let Ok(random_id) = secret::random_i64() {
        let _ = client
            .invoke(&tl::functions::messages::SendEncryptedService {
                peer,
                random_id,
                data: blob,
            })
            .await;
    }
}

/// PFS: dispara re-keying se venceu (antes de enviar a mensagem do
/// usuário, p/ não bagunçar a ordem dos seq).
async fn maybe_rekey(state: &mut State, client: &Client, id: i32) {
    let should = vault_chat(state, id)
        .map(|c| c.should_rekey(now_unix()))
        .unwrap_or(false);
    if !should {
        return;
    }
    let Ok((g, p, server_random)) = dh_params(state, client).await else {
        return;
    };
    let Ok(dh) = DhExchange::generate(g, &p, &server_random) else {
        return;
    };
    let Ok(exchange_id) = secret::random_i64() else {
        return;
    };
    if let Some(chat) = vault_chat_mut(state, id) {
        chat.rekey_exchange_id = Some(exchange_id);
        chat.rekey_private_hex = Some(secret::to_hex(&dh.private));
        chat.rekey_new_key_hex = None;
    }
    let _ = send_secret_service(
        state,
        client,
        id,
        SecretAction::RequestKey {
            exchange_id,
            g_a: dh.public,
        },
    )
    .await;
}

async fn secret_send_text(
    state: &mut State,
    client: &Client,
    id: i32,
    text: String,
    evt_tx: &Sender<Event>,
) {
    secret_send_text_inner(state, client, id, text, None, evt_tx).await;
}

async fn secret_send_text_inner(
    state: &mut State,
    client: &Client,
    id: i32,
    text: String,
    reply_to_random_id: Option<i64>,
    evt_tx: &Sender<Event>,
) {
    if text.trim().is_empty() {
        return;
    }
    maybe_rekey(state, client, id).await;
    let random_id = match secret::random_i64() {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let (blob, stored) = {
        let Some(chat) = vault_chat_mut(state, id) else {
            return send_err(evt_tx, "chat secreto desconhecido".into());
        };
        if chat.status != SecretChatStatus::Ready {
            return send_err(
                evt_tx,
                "chat secreto ainda não foi aceito pelo outro lado".into(),
            );
        }
        let ttl = chat.ttl;
        let mut inner = SecretInner::text(random_id, ttl, text.clone(), SecretMedia::Empty);
        if let Some(target) = reply_to_random_id {
            inner = inner.with_reply(target);
        }
        let blob = match chat.encrypt_outgoing(inner) {
            Ok(b) => b,
            Err(e) => return send_err(evt_tx, e.to_string()),
        };
        let stored = SecretStoredMessage {
            random_id,
            text,
            outgoing: true,
            date: now_unix(),
            ttl,
            media_label: None,
            file: None,
            read: false,
            reply_to_random_id,
            sticker_alt: None,
            reactions: Vec::new(),
        };
        chat.messages.push(stored.clone());
        (blob, stored)
    };
    match send_blob(state, client, id, blob, false).await {
        Ok(()) => {
            save_vault(state, evt_tx);
            let _ = evt_tx.send(Event::SecretSent {
                id,
                message: SecretMessageItem::from(&stored),
            });
            emit_secret_updated(state, id, evt_tx);
        }
        Err(e) => {
            // Não finge que enviou: remove do histórico local.
            if let Some(chat) = vault_chat_mut(state, id) {
                chat.messages.retain(|m| m.random_id != random_id);
            }
            save_vault(state, evt_tx);
            send_err(evt_tx, e);
        }
    }
}

async fn secret_send_file(
    state: &mut State,
    client: &Client,
    id: i32,
    path: PathBuf,
    caption: String,
    evt_tx: &Sender<Event>,
) {
    let ready = vault_chat(state, id)
        .map(|c| c.status == SecretChatStatus::Ready)
        .unwrap_or(false);
    if !ready {
        send_err(evt_tx, "chat secreto ainda não está pronto".into());
        return;
    }
    let plain = match std::fs::read(&path) {
        Ok(p) => p,
        Err(e) => return send_err(evt_tx, format!("ler arquivo: {e}")),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("arquivo")
        .to_string();
    let mime = mime_guess(&file_name).to_string();
    secret_send_bytes(
        state, client, id, plain, file_name, mime, caption, None, evt_tx,
    )
    .await;
}

/// Envia bytes como arquivo secreto cifrado (foto/documento/
/// sticker). `sticker` presente força documento com atributo
/// sticker oficial (webp de sticker não vira foto).
#[allow(clippy::too_many_arguments)]
async fn secret_send_bytes(
    state: &mut State,
    client: &Client,
    id: i32,
    plain: Vec<u8>,
    file_name: String,
    mime: String,
    caption: String,
    sticker: Option<SecretSticker>,
    evt_tx: &Sender<Event>,
) {
    if plain.len() > 512 * 1024 * 1024 {
        send_err(
            evt_tx,
            "arquivo secreto acima de 512 MiB não suportado".into(),
        );
        return;
    }
    maybe_rekey(state, client, id).await;
    let is_photo =
        sticker.is_none() && matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/webp");
    let (key, iv, ciphertext) = match secret::file_encrypt(&plain) {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    // Upload em partes de 512 KiB (big file a partir de 10 MiB).
    let file_id = match secret::random_i64() {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let part_size = 512 * 1024;
    let parts = ciphertext.len().div_ceil(part_size).max(1) as i32;
    let big = ciphertext.len() >= 10 * 1024 * 1024;
    for (i, chunk) in ciphertext.chunks(part_size).enumerate() {
        let ok = if big {
            client
                .invoke(&tl::functions::upload::SaveBigFilePart {
                    file_id,
                    file_part: i as i32,
                    file_total_parts: parts,
                    bytes: chunk.to_vec(),
                })
                .await
        } else {
            client
                .invoke(&tl::functions::upload::SaveFilePart {
                    file_id,
                    file_part: i as i32,
                    bytes: chunk.to_vec(),
                })
                .await
        };
        match ok {
            Ok(true) => {}
            Ok(false) => {
                return send_err(evt_tx, format!("upload da parte {i} recusado"));
            }
            Err(e) => return send_err(evt_tx, format!("upload secreto: {e}")),
        }
    }
    let fingerprint = secret::file_key_fingerprint(&key, &iv);
    let input_file: tl::enums::InputEncryptedFile = if big {
        tl::types::InputEncryptedFileBigUploaded {
            id: file_id,
            parts,
            key_fingerprint: fingerprint,
        }
        .into()
    } else {
        tl::types::InputEncryptedFileUploaded {
            id: file_id,
            parts,
            md5_checksum: secret::to_hex(&md5::compute(&ciphertext).0),
            key_fingerprint: fingerprint,
        }
        .into()
    };
    let random_id = match secret::random_i64() {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let media = if is_photo {
        SecretMedia::Photo {
            thumb: Vec::new(),
            thumb_w: 0,
            thumb_h: 0,
            w: 0,
            h: 0,
            size: plain.len() as i32,
            key: key.to_vec(),
            iv: iv.to_vec(),
            caption: caption.clone(),
        }
    } else {
        SecretMedia::Document {
            thumb: Vec::new(),
            thumb_w: 0,
            thumb_h: 0,
            mime_type: mime.clone(),
            size: plain.len() as i64,
            key: key.to_vec(),
            iv: iv.to_vec(),
            file_name: if sticker.is_some() {
                None
            } else {
                Some(file_name.clone())
            },
            caption: caption.clone(),
            sticker: sticker.clone(),
            attrs_raw: None,
        }
    };
    let (blob, stored, peer) = {
        let Some(chat) = vault_chat_mut(state, id) else {
            return send_err(evt_tx, "chat secreto desconhecido".into());
        };
        let ttl = chat.ttl;
        let blob = match chat.encrypt_outgoing(SecretInner::text(
            random_id,
            ttl,
            caption.clone(),
            media.clone(),
        )) {
            Ok(b) => b,
            Err(e) => return send_err(evt_tx, e.to_string()),
        };
        let stored = SecretStoredMessage {
            random_id,
            text: caption,
            outgoing: true,
            date: now_unix(),
            ttl,
            media_label: media.label(),
            // Sem file_id do servidor até ele responder; download do
            // próprio envio usa o arquivo local original.
            file: None,
            read: false,
            reply_to_random_id: None,
            sticker_alt: media.sticker_alt().map(str::to_string),
            reactions: Vec::new(),
        };
        chat.messages.push(stored.clone());
        (blob, stored, input_encrypted_chat(chat))
    };
    let result = client
        .invoke(&tl::functions::messages::SendEncryptedFile {
            silent: false,
            peer,
            random_id,
            data: blob,
            file: input_file,
        })
        .await;
    match result {
        Ok(_) => {
            save_vault(state, evt_tx);
            let _ = evt_tx.send(Event::SecretSent {
                id,
                message: SecretMessageItem::from(&stored),
            });
            emit_secret_updated(state, id, evt_tx);
        }
        Err(e) => {
            if let Some(chat) = vault_chat_mut(state, id) {
                chat.messages.retain(|m| m.random_id != random_id);
            }
            save_vault(state, evt_tx);
            send_err(evt_tx, format!("enviar arquivo secreto: {e}"));
        }
    }
}

/// Reação secreta com negociação honesta (ver cloud_secret_ext):
/// extensão só com prova/opt-in; par oficial recebe emoji como
/// reply de texto visível; remoção/custom sem extensão não sai.
async fn secret_react(
    state: &mut State,
    client: &Client,
    id: i32,
    target_random_id: i64,
    emoji: Option<String>,
    custom_emoji_id: i64,
    evt_tx: &Sender<Event>,
) {
    let emoji = emoji.unwrap_or_default().trim().to_string();
    let removed = emoji.is_empty() && custom_emoji_id == 0;
    let Some(capability) = vault_chat(state, id).map(|c| c.ext_capability()) else {
        return send_err(evt_tx, "chat secreto desconhecido".into());
    };
    let reaction = cloud_secret_ext::SecretReaction {
        target_random_id,
        emoji: emoji.clone(),
        custom_emoji_id,
        removed,
    };
    match cloud_secret_ext::reaction_route(capability, &reaction) {
        ReactionRoute::Extension => {
            let action = SecretAction::Reaction {
                target_random_id,
                emoji: emoji.clone(),
                custom_emoji_id,
                removed,
            };
            match send_secret_service(state, client, id, action).await {
                Ok(()) => {
                    if let Some(chat) = vault_chat_mut(state, id) {
                        chat.apply_reaction(
                            target_random_id,
                            SecretReactionItem {
                                emoji: emoji.clone(),
                                custom_emoji_id,
                                outgoing: true,
                            },
                            removed,
                        );
                    }
                    save_vault(state, evt_tx);
                    let _ = evt_tx.send(Event::SecretReaction {
                        id,
                        target_random_id,
                        emoji,
                        custom_emoji_id,
                        removed,
                        outgoing: true,
                    });
                    emit_secret_updated(state, id, evt_tx);
                }
                Err(e) => send_err(evt_tx, e),
            }
        }
        ReactionRoute::EmojiReplyFallback => {
            let _ = evt_tx.send(Event::Status(
                "reação em chat secreto oficial vai como emoji citando a mensagem \
                 (o outro lado não fala a extensão de reação)"
                    .into(),
            ));
            secret_send_text_inner(state, client, id, emoji, Some(target_random_id), evt_tx).await;
        }
        ReactionRoute::Unsupported => {
            send_err(
                evt_tx,
                "remover/customizar reação secreta exige a extensão negociada \
                 (ligue a reação estendida neste chat ou espere o outro lado mandar uma)"
                    .into(),
            );
        }
    }
}

/// Sticker conhecido -> documento secreto oficial. Baixa p/ o
/// cache se preciso (mesma rota do LoadSticker), cifra e sobe
/// como arquivo secreto com atributo sticker (alt + set).
async fn secret_send_sticker(
    state: &mut State,
    client: &Client,
    id: i32,
    sticker_id: String,
    evt_tx: &Sender<Event>,
) {
    if sticker_id.is_empty() || !sticker_id.chars().all(|c| c.is_ascii_digit() || c == '-') {
        send_err(evt_tx, "sticker inválido".into());
        return;
    }
    let Some(doc) = state.stickers.get(&sticker_id).cloned() else {
        send_err(
            evt_tx,
            "sticker desconhecido: recarregue recentes/histórico".into(),
        );
        return;
    };
    let kind = StickerKind::from_mime(&doc.mime_type);
    let path = match sticker_cached(&sticker_id) {
        Some((path, _)) => PathBuf::from(path),
        None => {
            let path = sticker_cache_path(&sticker_id, kind);
            if let Some(parent) = path.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    return send_err(evt_tx, format!("pasta de stickers: {e}"));
                }
            }
            if let Err(e) = client.download_media(&StickerDownload(&doc), &path).await {
                return send_err(evt_tx, format!("baixar sticker: {e}"));
            }
            path
        }
    };
    let plain = match std::fs::read(&path) {
        Ok(p) => p,
        Err(e) => return send_err(evt_tx, format!("ler sticker em cache: {e}")),
    };
    let mut sticker = SecretSticker {
        alt: sticker_emoji(&doc),
        set_short_name: None,
        set_id: None,
        width: 0,
        height: 0,
    };
    for attribute in &doc.attributes {
        match attribute {
            tl::enums::DocumentAttribute::Sticker(attr) => {
                sticker.alt = attr.alt.clone();
                match &attr.stickerset {
                    tl::enums::InputStickerSet::ShortName(set) => {
                        sticker.set_short_name = Some(set.short_name.clone());
                    }
                    tl::enums::InputStickerSet::Id(set) => {
                        sticker.set_id = Some((set.id, set.access_hash));
                    }
                    _ => {}
                }
            }
            tl::enums::DocumentAttribute::ImageSize(size) => {
                sticker.width = size.w;
                sticker.height = size.h;
            }
            _ => {}
        }
    }
    let file_name = format!("sticker.{}", kind.extension());
    secret_send_bytes(
        state,
        client,
        id,
        plain,
        file_name,
        doc.mime_type.clone(),
        String::new(),
        Some(sticker),
        evt_tx,
    )
    .await;
}

fn mime_guess(file_name: &str) -> &'static str {
    let ext = file_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

async fn secret_set_ttl(
    state: &mut State,
    client: &Client,
    id: i32,
    ttl_seconds: i32,
    evt_tx: &Sender<Event>,
) {
    let ttl_seconds = ttl_seconds.max(0);
    if let Some(chat) = vault_chat_mut(state, id) {
        chat.ttl = ttl_seconds;
    }
    match send_secret_service(state, client, id, SecretAction::SetTtl { ttl_seconds }).await {
        Ok(()) => {
            save_vault(state, evt_tx);
            emit_secret_updated(state, id, evt_tx);
        }
        Err(e) => send_err(evt_tx, e),
    }
}

async fn secret_mark_read(state: &mut State, client: &Client, id: i32, evt_tx: &Sender<Event>) {
    let (peer, unread_ids) = {
        let Some(chat) = vault_chat_mut(state, id) else {
            return;
        };
        let ids: Vec<i64> = chat
            .messages
            .iter()
            .filter(|m| !m.outgoing && !m.read)
            .map(|m| m.random_id)
            .collect();
        for m in &mut chat.messages {
            if !m.outgoing {
                m.read = true;
            }
        }
        chat.unread = 0;
        (input_encrypted_chat(chat), ids)
    };
    // Recibo externo (updateEncryptedMessagesRead no outro lado) +
    // ação interna com os ids exatos.
    let _ = client
        .invoke(&tl::functions::messages::ReadEncryptedHistory {
            peer,
            max_date: now_unix() as i32,
        })
        .await;
    if !unread_ids.is_empty() {
        let _ = send_secret_service(
            state,
            client,
            id,
            SecretAction::ReadMessages {
                random_ids: unread_ids,
            },
        )
        .await;
    }
    save_vault(state, evt_tx);
    emit_secret_updated(state, id, evt_tx);
}

async fn secret_delete_messages(
    state: &mut State,
    client: &Client,
    id: i32,
    random_ids: Vec<i64>,
    evt_tx: &Sender<Event>,
) {
    if let Some(chat) = vault_chat_mut(state, id) {
        chat.messages.retain(|m| !random_ids.contains(&m.random_id));
    }
    let _ = send_secret_service(
        state,
        client,
        id,
        SecretAction::DeleteMessages { random_ids },
    )
    .await;
    save_vault(state, evt_tx);
    secret_history(state, id, evt_tx);
}

async fn secret_flush(state: &mut State, client: &Client, id: i32, evt_tx: &Sender<Event>) {
    if let Some(chat) = vault_chat_mut(state, id) {
        chat.messages.clear();
        chat.unread = 0;
    }
    let _ = send_secret_service(state, client, id, SecretAction::FlushHistory).await;
    save_vault(state, evt_tx);
    secret_history(state, id, evt_tx);
}

async fn secret_download(
    state: &mut State,
    client: &Client,
    id: i32,
    random_id: i64,
    evt_tx: &Sender<Event>,
) {
    let stored_file = vault_chat(state, id).and_then(|chat| {
        chat.messages
            .iter()
            .find(|m| m.random_id == random_id)
            .and_then(|m| m.file.clone())
    });
    let Some(file) = stored_file else {
        send_err(evt_tx, "arquivo secreto não está nesta mensagem".into());
        return;
    };
    // Download em partes de 512 KiB no DC do arquivo, com teto.
    let mut ciphertext = Vec::new();
    let mut offset: i64 = 0;
    let limit: i32 = 512 * 1024;
    let max_bytes = file.size.saturating_add(1024 * 1024).max(1024 * 1024);
    loop {
        let result = client
            .invoke_in_dc(
                file.dc_id,
                &tl::functions::upload::GetFile {
                    precise: true,
                    cdn_supported: false,
                    location: tl::types::InputEncryptedFileLocation {
                        id: file.file_id,
                        access_hash: file.access_hash,
                    }
                    .into(),
                    offset,
                    limit,
                },
            )
            .await;
        match result {
            Ok(tl::enums::upload::File::File(f)) => {
                let got = f.bytes.len();
                ciphertext.extend_from_slice(&f.bytes);
                offset += got as i64;
                if got < limit as usize || ciphertext.len() >= max_bytes {
                    break;
                }
            }
            Ok(tl::enums::upload::File::CdnRedirect(_)) => {
                return send_err(
                    evt_tx,
                    "arquivo secreto veio via CDN, download não suportado".into(),
                );
            }
            Err(e) => return send_err(evt_tx, format!("baixar arquivo secreto: {e}")),
        }
    }
    let key = secret::from_hex(&file.key_hex).unwrap_or_default();
    let iv = secret::from_hex(&file.iv_hex).unwrap_or_default();
    let plain = match secret::file_decrypt(&ciphertext, &key, &iv, file.size) {
        Ok(p) => p,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let dir = data_dir().join("downloads");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return send_err(evt_tx, format!("pasta de downloads: {e}"));
    }
    let safe_name: String = file
        .file_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("secreto-{id}-{safe_name}"));
    match std::fs::write(&path, &plain) {
        Ok(()) => {
            let _ = evt_tx.send(Event::Downloaded { path });
        }
        Err(e) => send_err(evt_tx, format!("salvar arquivo secreto: {e}")),
    }
}

/// Updates secretos. Retorna true se consumiu o update.
async fn handle_secret_update(
    state: &mut State,
    raw: &tl::enums::Update,
    evt_tx: &Sender<Event>,
) -> bool {
    match raw {
        tl::enums::Update::Encryption(u) => {
            handle_encryption_update(state, &u.chat, evt_tx).await;
            true
        }
        tl::enums::Update::NewEncryptedMessage(u) => {
            let qts = u.qts;
            handle_encrypted_message(state, &u.message, evt_tx).await;
            // Ack depois de processar (mesmo em erro de decifra, p/
            // não virar mensagem venenosa reentregue para sempre).
            if qts > 0 {
                if let Some(client) = state.client.clone() {
                    let _ = client
                        .invoke(&tl::functions::messages::ReceivedQueue { max_qts: qts })
                        .await;
                }
                if let Some(vault) = &mut state.vault {
                    vault.max_qts = vault.max_qts.max(qts);
                }
                save_vault(state, evt_tx);
            }
            true
        }
        tl::enums::Update::EncryptedChatTyping(u) => {
            let _ = evt_tx.send(Event::SecretTyping {
                id: u.chat_id,
                typing: true,
            });
            true
        }
        tl::enums::Update::EncryptedMessagesRead(u) => {
            if let Some(chat) = vault_chat_mut(state, u.chat_id) {
                for m in &mut chat.messages {
                    if m.outgoing && m.date <= i64::from(u.max_date) {
                        m.read = true;
                    }
                }
            }
            save_vault(state, evt_tx);
            let _ = evt_tx.send(Event::SecretRead { id: u.chat_id });
            true
        }
        _ => false,
    }
}

async fn handle_encryption_update(
    state: &mut State,
    chat: &tl::enums::EncryptedChat,
    evt_tx: &Sender<Event>,
) {
    if state.vault.is_none() {
        load_vault(state, evt_tx);
    }
    match chat {
        tl::enums::EncryptedChat::Requested(req) => {
            // Pedido novo: guarda e pede consentimento à UI.
            // Nunca aceita sozinho.
            let exists = vault_chat(state, req.id).is_some();
            if !exists {
                let peer_name = peer_name_by_id(state, req.admin_id);
                let state_chat = SecretChatState::new_requested(
                    req.id,
                    req.access_hash,
                    req.admin_id,
                    peer_name,
                    &req.g_a,
                    now_unix(),
                );
                if let Some(vault) = &mut state.vault {
                    vault.chats.insert(req.id, state_chat);
                }
                save_vault(state, evt_tx);
            }
            if let Some(chat) = vault_chat(state, req.id) {
                if chat.status == SecretChatStatus::Requested {
                    let _ = evt_tx.send(Event::SecretRequested(chat.summary()));
                }
            }
        }
        tl::enums::EncryptedChat::Chat(established) => {
            // O outro lado aceitou nosso pedido: fecha o DH.
            let Some(existing) = vault_chat(state, established.id).cloned() else {
                return;
            };
            if existing.status == SecretChatStatus::Ready {
                return; // redelivery
            }
            let Some(private_hex) = existing.pending_private_hex.clone() else {
                send_err(
                    evt_tx,
                    "chat secreto aceito, mas o expoente local se perdeu (restart?)".into(),
                );
                return;
            };
            let Some(private_bytes) = secret::from_hex(&private_hex) else {
                return;
            };
            let Ok(private) = <[u8; 256]>::try_from(private_bytes) else {
                return;
            };
            let Some(client) = state.client.clone() else {
                return;
            };
            let (_, p, _) = match dh_params(state, &client).await {
                Ok(v) => v,
                Err(e) => return send_err(evt_tx, e),
            };
            let key = match secret::shared_from_private(&private, &established.g_a_or_b, &p) {
                Ok(k) => k,
                Err(e) => return send_err(evt_tx, e.to_string()),
            };
            if secret::key_fingerprint(&key) != established.key_fingerprint {
                // Fingerprint não confere: descarta e avisa (spec).
                let _ = client
                    .invoke(&tl::functions::messages::DiscardEncryption {
                        delete_history: false,
                        chat_id: established.id,
                    })
                    .await;
                if let Some(vault) = &mut state.vault {
                    vault.chats.remove(&established.id);
                }
                save_vault(state, evt_tx);
                send_err(
                    evt_tx,
                    "ALERTA: fingerprint do chat secreto não conferiu; chat descartado".into(),
                );
                let _ = evt_tx.send(Event::SecretDiscarded { id: established.id });
                return;
            }
            if let Some(chat) = vault_chat_mut(state, established.id) {
                chat.access_hash = established.access_hash;
                chat.set_ready(key, now_unix());
            }
            save_vault(state, evt_tx);
            emit_secret_updated(state, established.id, evt_tx);
            send_notify_layer(state, &client, established.id).await;
            save_vault(state, evt_tx);
        }
        tl::enums::EncryptedChat::Discarded(d) => {
            if let Some(vault) = &mut state.vault {
                vault.chats.remove(&d.id);
            }
            state.sent_blobs.remove(&d.id);
            save_vault(state, evt_tx);
            let _ = evt_tx.send(Event::SecretDiscarded { id: d.id });
        }
        tl::enums::EncryptedChat::Waiting(_) | tl::enums::EncryptedChat::Empty(_) => {}
    }
}

fn peer_name_by_id(state: &State, user_id: i64) -> String {
    state
        .peer_objs
        .get(&user_id.to_string())
        .and_then(|p| p.name().map(str::to_string))
        .unwrap_or_else(|| format!("usuário {user_id}"))
}

async fn handle_encrypted_message(
    state: &mut State,
    message: &tl::enums::EncryptedMessage,
    evt_tx: &Sender<Event>,
) {
    let (chat_id, date, bytes, file) = match message {
        tl::enums::EncryptedMessage::Message(m) => (
            m.chat_id,
            i64::from(m.date),
            m.bytes.clone(),
            Some(m.file.clone()),
        ),
        tl::enums::EncryptedMessage::Service(m) => {
            (m.chat_id, i64::from(m.date), m.bytes.clone(), None)
        }
    };
    if state.vault.is_none() {
        load_vault(state, evt_tx);
    }
    let Some(chat) = vault_chat_mut(state, chat_id) else {
        // Mensagem de chat que não conhecemos (outro aparelho ou
        // estado perdido): não dá para decifrar, ignora.
        return;
    };
    if chat.status != SecretChatStatus::Ready {
        return;
    }
    let (layer, gap) = match chat.decrypt_incoming(&bytes) {
        Ok(v) => v,
        Err(e) => {
            // Replay/duplicado é esperado em resend; resto avisa.
            if !e.to_string().contains("replay") {
                let _ = evt_tx.send(Event::Status(format!("mensagem secreta não decifrou: {e}")));
            }
            save_vault(state, evt_tx);
            return;
        }
    };
    if let Some((start, end)) = gap {
        if let Some(client) = state.client.clone() {
            let _ = send_secret_service(
                state,
                &client,
                chat_id,
                SecretAction::Resend {
                    start_seq_no: start,
                    end_seq_no: end,
                },
            )
            .await;
        }
    }
    match layer.message {
        SecretInner::Text {
            random_id,
            ttl,
            text,
            media,
            reply_to_random_id,
            ..
        } => {
            let stored_file = match (&file, media.file_key_iv_size()) {
                (Some(tl::enums::EncryptedFile::File(f)), Some((key, iv, size))) => {
                    Some(SecretStoredFile {
                        file_id: f.id,
                        access_hash: f.access_hash,
                        dc_id: f.dc_id,
                        key_hex: secret::to_hex(key),
                        iv_hex: secret::to_hex(iv),
                        size,
                        file_name: match &media {
                            SecretMedia::Document { file_name, .. } => {
                                file_name.clone().unwrap_or_else(|| "arquivo".into())
                            }
                            _ => "foto.jpg".into(),
                        },
                    })
                }
                _ => None,
            };
            let caption = match &media {
                SecretMedia::Photo { caption, .. } | SecretMedia::Document { caption, .. } => {
                    caption.clone()
                }
                _ => String::new(),
            };
            let display_text = if text.is_empty() { caption } else { text };
            let stored = SecretStoredMessage {
                random_id,
                text: display_text,
                outgoing: false,
                date,
                ttl,
                media_label: media.label(),
                file: stored_file,
                read: false,
                reply_to_random_id,
                sticker_alt: media.sticker_alt().map(str::to_string),
                reactions: Vec::new(),
            };
            let mut duplicate = false;
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                if chat.messages.iter().any(|m| m.random_id == random_id) {
                    duplicate = true;
                } else {
                    chat.messages.push(stored.clone());
                    chat.unread += 1;
                    // Teto do histórico local.
                    if chat.messages.len() > 1000 {
                        let excess = chat.messages.len() - 1000;
                        chat.messages.drain(..excess);
                    }
                }
            }
            save_vault(state, evt_tx);
            if !duplicate {
                let _ = evt_tx.send(Event::SecretIncoming {
                    id: chat_id,
                    message: SecretMessageItem::from(&stored),
                });
                emit_secret_updated(state, chat_id, evt_tx);
            }
            maybe_rekey_after_receive(state, chat_id).await;
        }
        SecretInner::Service { action, .. } => {
            handle_secret_action(state, chat_id, action, evt_tx).await;
            save_vault(state, evt_tx);
        }
        SecretInner::Unknown { .. } => {
            save_vault(state, evt_tx);
        }
    }
}

async fn maybe_rekey_after_receive(state: &mut State, chat_id: i32) {
    if let Some(client) = state.client.clone() {
        maybe_rekey(state, &client, chat_id).await;
    }
}

async fn handle_secret_action(
    state: &mut State,
    chat_id: i32,
    action: SecretAction,
    evt_tx: &Sender<Event>,
) {
    match action {
        SecretAction::NotifyLayer { layer } => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                if layer > chat.remote_layer {
                    chat.remote_layer = layer;
                }
            }
        }
        SecretAction::SetTtl { ttl_seconds } => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                chat.ttl = ttl_seconds.max(0);
            }
            emit_secret_updated(state, chat_id, evt_tx);
            let _ = evt_tx.send(Event::Status(format!(
                "timer de autodestruição do chat secreto: {}",
                if ttl_seconds <= 0 {
                    "desligado".to_string()
                } else {
                    format!("{ttl_seconds}s")
                }
            )));
        }
        SecretAction::ReadMessages { random_ids } => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                for m in &mut chat.messages {
                    if m.outgoing && random_ids.contains(&m.random_id) {
                        m.read = true;
                    }
                }
            }
            let _ = evt_tx.send(Event::SecretRead { id: chat_id });
        }
        SecretAction::DeleteMessages { random_ids } => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                chat.messages.retain(|m| !random_ids.contains(&m.random_id));
            }
            secret_history(state, chat_id, evt_tx);
        }
        SecretAction::FlushHistory => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                chat.messages.clear();
                chat.unread = 0;
            }
            secret_history(state, chat_id, evt_tx);
        }
        SecretAction::ScreenshotMessages { .. } => {
            let _ = evt_tx.send(Event::Status(
                "o outro lado tirou screenshot do chat secreto".into(),
            ));
        }
        SecretAction::Typing { .. } => {
            let _ = evt_tx.send(Event::SecretTyping {
                id: chat_id,
                typing: true,
            });
        }
        SecretAction::Resend {
            start_seq_no,
            end_seq_no,
        } => {
            // Reenvia os blobs guardados no intervalo (verbatim).
            let blobs: Vec<(Vec<u8>, bool)> = state
                .sent_blobs
                .get(&chat_id)
                .map(|q| {
                    q.iter()
                        .filter(|(seq, _, _)| *seq >= start_seq_no && *seq <= end_seq_no)
                        .map(|(_, blob, service)| (blob.clone(), *service))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(client) = state.client.clone() {
                for (blob, service) in blobs {
                    // Replay não consome seq novo: manda direto.
                    if let Some(chat) = vault_chat(state, chat_id) {
                        let peer = input_encrypted_chat(chat);
                        if let Ok(random_id) = secret::random_i64() {
                            if service {
                                let _ = client
                                    .invoke(&tl::functions::messages::SendEncryptedService {
                                        peer,
                                        random_id,
                                        data: blob,
                                    })
                                    .await;
                            } else {
                                let _ = client
                                    .invoke(&tl::functions::messages::SendEncrypted {
                                        silent: false,
                                        peer,
                                        random_id,
                                        data: blob,
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
        }
        SecretAction::RequestKey { exchange_id, g_a } => {
            handle_rekey_request(state, chat_id, exchange_id, g_a, evt_tx).await;
        }
        SecretAction::AcceptKey {
            exchange_id,
            g_b,
            key_fingerprint,
        } => {
            handle_rekey_accept(state, chat_id, exchange_id, g_b, key_fingerprint, evt_tx).await;
        }
        SecretAction::CommitKey {
            exchange_id,
            key_fingerprint,
        } => {
            // O commit chega cifrado na chave nova; decrypt_incoming
            // já promoveu a chave pendente se ela decifrou. Aqui só
            // confirma e responde Noop na chave nova.
            let matches = vault_chat(state, chat_id)
                .and_then(|c| c.auth_key())
                .map(|k| secret::key_fingerprint(&k) == key_fingerprint)
                .unwrap_or(false);
            if matches {
                if let Some(chat) = vault_chat_mut(state, chat_id) {
                    chat.rekey_exchange_id = None;
                    chat.rekey_private_hex = None;
                    chat.rekey_new_key_hex = None;
                    chat.key_since = now_unix();
                    chat.msgs_with_key = 0;
                }
                if let Some(client) = state.client.clone() {
                    let _ = send_secret_service(state, &client, chat_id, SecretAction::Noop).await;
                }
                let _ = exchange_id;
            } else if let Some(client) = state.client.clone() {
                let _ = send_secret_service(
                    state,
                    &client,
                    chat_id,
                    SecretAction::AbortKey { exchange_id },
                )
                .await;
            }
        }
        SecretAction::AbortKey { exchange_id } => {
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                if chat.rekey_exchange_id == Some(exchange_id) {
                    chat.rekey_exchange_id = None;
                    chat.rekey_private_hex = None;
                    chat.rekey_new_key_hex = None;
                }
            }
        }
        SecretAction::Reaction {
            target_random_id,
            emoji,
            custom_emoji_id,
            removed,
        } => {
            // Prova simétrica da extensão: daqui em diante nossa
            // reação pode ir pela extensão neste chat.
            if let Some(chat) = vault_chat_mut(state, chat_id) {
                chat.ext_peer_sent_reaction = true;
                chat.apply_reaction(
                    target_random_id,
                    SecretReactionItem {
                        emoji: emoji.clone(),
                        custom_emoji_id,
                        outgoing: false,
                    },
                    removed,
                );
            }
            let _ = evt_tx.send(Event::SecretReaction {
                id: chat_id,
                target_random_id,
                emoji,
                custom_emoji_id,
                removed,
                outgoing: false,
            });
            emit_secret_updated(state, chat_id, evt_tx);
        }
        SecretAction::Noop | SecretAction::Unknown { .. } => {}
    }
}

async fn handle_rekey_request(
    state: &mut State,
    chat_id: i32,
    exchange_id: i64,
    g_a: Vec<u8>,
    evt_tx: &Sender<Event>,
) {
    // Colisão: se nós também pedimos, o maior exchange_id vence.
    if let Some(chat) = vault_chat(state, chat_id) {
        if let Some(ours) = chat.rekey_exchange_id {
            if chat.rekey_private_hex.is_some() && ours > exchange_id {
                return; // o outro lado aceita o nosso
            }
        }
    }
    let Some(client) = state.client.clone() else {
        return;
    };
    let (g, p, server_random) = match dh_params(state, &client).await {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e),
    };
    let dh = match DhExchange::generate(g, &p, &server_random) {
        Ok(dh) => dh,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    let new_key = match dh.shared_secret(&g_a, &p) {
        Ok(k) => k,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    if let Some(chat) = vault_chat_mut(state, chat_id) {
        chat.rekey_exchange_id = Some(exchange_id);
        chat.rekey_private_hex = None;
        chat.rekey_new_key_hex = Some(secret::to_hex(&new_key));
    }
    let _ = send_secret_service(
        state,
        &client,
        chat_id,
        SecretAction::AcceptKey {
            exchange_id,
            g_b: dh.public,
            key_fingerprint: secret::key_fingerprint(&new_key),
        },
    )
    .await;
}

async fn handle_rekey_accept(
    state: &mut State,
    chat_id: i32,
    exchange_id: i64,
    g_b: Vec<u8>,
    key_fingerprint: i64,
    evt_tx: &Sender<Event>,
) {
    let Some(chat) = vault_chat(state, chat_id).cloned() else {
        return;
    };
    if chat.rekey_exchange_id != Some(exchange_id) {
        return;
    }
    let Some(private) = chat
        .rekey_private_hex
        .as_deref()
        .and_then(secret::from_hex)
        .and_then(|b| <[u8; 256]>::try_from(b).ok())
    else {
        return;
    };
    let Some(client) = state.client.clone() else {
        return;
    };
    let (_, p, _) = match dh_params(state, &client).await {
        Ok(v) => v,
        Err(e) => return send_err(evt_tx, e),
    };
    let new_key = match secret::shared_from_private(&private, &g_b, &p) {
        Ok(k) => k,
        Err(e) => return send_err(evt_tx, e.to_string()),
    };
    if secret::key_fingerprint(&new_key) != key_fingerprint {
        if let Some(chat) = vault_chat_mut(state, chat_id) {
            chat.rekey_exchange_id = None;
            chat.rekey_private_hex = None;
        }
        let _ = send_secret_service(
            state,
            &client,
            chat_id,
            SecretAction::AbortKey { exchange_id },
        )
        .await;
        send_err(
            evt_tx,
            "re-keying do chat secreto abortado: fingerprint não conferiu".into(),
        );
        return;
    }
    // Rotaciona e manda o commit já na chave nova (o outro lado
    // decifra com a chave pendente que ele guardou).
    if let Some(chat) = vault_chat_mut(state, chat_id) {
        chat.auth_key_hex = Some(secret::to_hex(&new_key));
        chat.rekey_exchange_id = None;
        chat.rekey_private_hex = None;
        chat.rekey_new_key_hex = None;
        chat.key_since = now_unix();
        chat.msgs_with_key = 0;
    }
    save_vault(state, evt_tx);
    let _ = send_secret_service(
        state,
        &client,
        chat_id,
        SecretAction::CommitKey {
            exchange_id,
            key_fingerprint,
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reaction_count(emoji: &str, count: i32, chosen: bool) -> tl::enums::ReactionCount {
        tl::types::ReactionCount {
            chosen_order: chosen.then_some(0),
            reaction: tl::types::ReactionEmoji {
                emoticon: emoji.into(),
            }
            .into(),
            count,
        }
        .into()
    }

    #[test]
    fn reacoes_do_tl() {
        let reactions: tl::enums::MessageReactions = tl::types::MessageReactions {
            min: false,
            can_see_list: true,
            reactions_as_tags: false,
            results: vec![
                reaction_count("👍", 3, true),
                tl::types::ReactionCount {
                    chosen_order: None,
                    reaction: tl::types::ReactionCustomEmoji { document_id: 99 }.into(),
                    count: 1,
                }
                .into(),
                tl::types::ReactionCount {
                    chosen_order: None,
                    reaction: tl::enums::Reaction::Empty,
                    count: 5,
                }
                .into(),
            ],
            recent_reactions: None,
            top_reactors: None,
        }
        .into();
        assert_eq!(
            reactions_from_tl(&reactions),
            vec![
                ReactionItem {
                    emoji: "👍".into(),
                    count: 3,
                    chosen: true,
                    chosen_order: Some(0),
                    ..Default::default()
                },
                ReactionItem {
                    emoji: "custom:99".into(),
                    count: 1,
                    chosen: false,
                    custom_emoji_id: Some(99),
                    ..Default::default()
                },
            ]
        );
        // Mensagem de serviço/sem reações não inventa nada.
        let service: tl::enums::Message = tl::types::MessageService {
            out: false,
            mentioned: false,
            media_unread: false,
            reactions_are_possible: false,
            silent: false,
            post: false,
            legacy: false,
            id: 1,
            from_id: None,
            peer_id: tl::types::PeerUser { user_id: 7 }.into(),
            saved_peer_id: None,
            reply_to: None,
            date: 0,
            action: tl::types::MessageActionChatCreate {
                title: "x".into(),
                users: vec![],
            }
            .into(),
            reactions: None,
            ttl_period: None,
        }
        .into();
        assert!(reactions_of(&service).is_empty());
    }

    fn input_user(id: i64) -> tl::enums::InputPeer {
        tl::types::InputPeerUser {
            user_id: id,
            access_hash: 0,
        }
        .into()
    }

    #[test]
    fn pasta_mapeia_peers_sem_repetir() {
        let filter: tl::enums::DialogFilter = tl::types::DialogFilter {
            contacts: false,
            non_contacts: false,
            groups: false,
            broadcasts: false,
            bots: false,
            exclude_muted: false,
            exclude_read: false,
            exclude_archived: false,
            title_noanimate: false,
            id: 3,
            title: tl::types::TextWithEntities {
                text: "Trabalho".into(),
                entities: vec![],
            }
            .into(),
            emoticon: None,
            color: None,
            pinned_peers: vec![input_user(10)],
            include_peers: vec![
                input_user(10),
                tl::types::InputPeerChat { chat_id: 20 }.into(),
                tl::types::InputPeerChannel {
                    channel_id: 30,
                    access_hash: 0,
                }
                .into(),
                tl::enums::InputPeer::PeerSelf,
            ],
            exclude_peers: vec![],
        }
        .into();
        assert_eq!(
            folder_item(&filter),
            Some(FolderItem {
                id: 3,
                title: "Trabalho".into(),
                // Dialog ids: usuário positivo, grupo negativo,
                // canal com prefixo -100; PeerSelf fica de fora.
                chat_ids: vec!["10".into(), "-20".into(), "-1000000000030".into()],
                pinned_chat_ids: vec!["10".into()],
                include_chat_ids: vec!["10".into(), "-20".into(), "-1000000000030".into(),],
                ..Default::default()
            })
        );
        assert_eq!(folder_item(&tl::enums::DialogFilter::Default), None);
    }

    #[test]
    fn presenca_e_recibo_dos_updates_crus() {
        let status: tl::enums::Update = tl::types::UpdateUserStatus {
            user_id: 42,
            status: tl::types::UserStatusOnline { expires: 0 }.into(),
        }
        .into();
        assert_eq!(
            raw_presence(&status),
            Some(("42".into(), Some(true), false))
        );

        let typing: tl::enums::Update = tl::types::UpdateChannelUserTyping {
            channel_id: 30,
            top_msg_id: None,
            from_id: tl::types::PeerUser { user_id: 42 }.into(),
            action: tl::enums::SendMessageAction::SendMessageTypingAction,
        }
        .into();
        assert_eq!(
            raw_presence(&typing),
            Some(("-1000000000030".into(), None, true))
        );

        let cancel: tl::enums::Update = tl::types::UpdateUserTyping {
            user_id: 42,
            top_msg_id: None,
            action: tl::enums::SendMessageAction::SendMessageCancelAction,
        }
        .into();
        assert_eq!(raw_presence(&cancel), Some(("42".into(), None, false)));

        let receipt: tl::enums::Update = tl::types::UpdateReadHistoryOutbox {
            peer: tl::types::PeerUser { user_id: 42 }.into(),
            max_id: 123,
            pts: 0,
            pts_count: 0,
        }
        .into();
        assert_eq!(raw_read_receipt(&receipt), Some(("42".into(), 123)));
        // Presença não é recibo e vice-versa.
        assert_eq!(raw_read_receipt(&status), None);
        assert_eq!(raw_presence(&receipt), None);
    }

    #[test]
    fn rascunho_e_emoji_do_sticker() {
        let draft: tl::enums::DraftMessage = tl::types::DraftMessage {
            no_webpage: false,
            invert_media: false,
            reply_to: None,
            message: "oi, tudo bem?".into(),
            entities: None,
            media: None,
            date: 0,
            effect: None,
            suggested_post: None,
            rich_message: None,
        }
        .into();
        assert_eq!(draft_text(Some(&draft)), "oi, tudo bem?");
        assert_eq!(draft_text(None), "");

        let doc = tl::types::Document {
            id: 5,
            access_hash: 0,
            file_reference: vec![],
            date: 0,
            mime_type: "image/webp".into(),
            size: 0,
            thumbs: None,
            video_thumbs: None,
            dc_id: 0,
            attributes: vec![tl::types::DocumentAttributeSticker {
                mask: false,
                alt: "😀".into(),
                stickerset: tl::enums::InputStickerSet::Empty,
                mask_coords: None,
            }
            .into()],
        };
        assert_eq!(sticker_emoji(&doc), "😀");
    }
    #[test]
    fn cloud_cache_reconcilia_e_fila_preserva_pendente() {
        let mut state = State::default();
        let chat = "42";
        // Set confirmado entra no cache.
        let set = CloudOp::Set {
            items: vec![("a".into(), "1".into()), ("b".into(), "2".into())],
        };
        cloud_apply_cache(&mut state, chat, &set, &CloudOutcome::default());
        assert_eq!(state.cloud_cache[chat]["a"], "1");

        // Get: servidor vence em "a", "b" ausente sai (apagada em
        // outro aparelho), "c" nova entra.
        let get = CloudOp::Get {
            keys: vec!["a".into(), "b".into(), "c".into()],
        };
        let outcome = CloudOutcome {
            values: Some(
                [
                    ("a".to_string(), Some("novo".to_string())),
                    ("b".to_string(), None),
                    ("c".to_string(), Some("3".to_string())),
                ]
                .into_iter()
                .collect(),
            ),
            keys: None,
        };
        cloud_apply_cache(&mut state, chat, &get, &outcome);
        assert_eq!(state.cloud_cache[chat]["a"], "novo");
        assert!(!state.cloud_cache[chat].contains_key("b"));
        assert_eq!(state.cloud_cache[chat]["c"], "3");

        // Com escrita pendente em "c", Get ausente não apaga o cache.
        let queue = state.cloud_queues.entry(chat.into()).or_default();
        queue
            .enqueue(CloudOp::Set {
                items: vec![("c".into(), "pendente".into())],
            })
            .expect("enfileira");
        assert_eq!(cloud_pending_keys(&state, chat), vec!["c".to_string()]);
        let outcome = CloudOutcome {
            values: Some([("c".to_string(), None)].into_iter().collect()),
            keys: None,
        };
        cloud_apply_cache(
            &mut state,
            chat,
            &CloudOp::Get {
                keys: vec!["c".into()],
            },
            &outcome,
        );
        assert_eq!(state.cloud_cache[chat]["c"], "3", "pendente preserva");

        // Keys poda o cache p/ o que o servidor tem (+ pendente).
        let outcome = CloudOutcome {
            values: None,
            keys: Some(vec!["a".into()]),
        };
        cloud_apply_cache(&mut state, chat, &CloudOp::Keys, &outcome);
        assert!(state.cloud_cache[chat].contains_key("a"));
        assert!(state.cloud_cache[chat].contains_key("c"), "pendente fica");

        assert!(cloud_is_write(&set));
        assert!(!cloud_is_write(&get));
        assert_eq!(cloud_op_keys(&set), vec!["a".to_string(), "b".to_string()]);
    }
}

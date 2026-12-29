//! Núcleo do Telegram Rust: 100% Rust puro.
//!
//! - Protocolo MTProto via `grammers` (Rust puro, sem TDLib/C++).
//! - Sessão persistida pelo nosso [`session::FileSession`] em JSON
//!   (sem SQLite/C), arquivo com permissão 0600.
//! - `api_id`/`api_hash` do próprio usuário (my.telegram.org), via
//!   variáveis de ambiente ou config local — nunca hardcoded, nunca
//!   enviados a lugar nenhum além do Telegram.

pub mod accounts;
pub mod cloud_secret_ext;
pub mod cloud_sync;
pub mod config;
pub mod gif_search;
pub mod model;
pub mod proxy;
pub mod qr_login;
pub mod secret;
pub mod service;
pub mod session;
pub mod surface_account;
pub mod surface_polls;
pub mod surface_schedule;
pub(crate) mod tl_map;

pub use cloud_secret_ext::{ExtCapability, ReactionRoute, SecretReaction};
pub use cloud_sync::{CloudError, CloudOp, CloudOutcome, CloudWriteQueue};
pub use config::Config;
pub use gif_search::GifPanelState;
pub use model::{
    entity_byte_range, entity_text, ButtonInfo, ButtonKind, CallKind, CallParticipantItem,
    CallPhase, CallSummary, CallbackAnswer, ChatInfo, ChatItem, ChatKind, ChatSummary,
    ChecklistInfo, ChecklistItem, ContactItem, EntityKind, FolderDraft, FolderItem, ForwardInfo,
    InvitePreview, LastSeenKind, MediaInfo, MediaKind, MessageEntityItem, MessageItem, OwnProfile,
    ReactionItem, ReactionPeerItem, ReplyMarkupInfo, SearchFilterKind, SearchHit, ServiceKind,
    ServiceMessage, SharedMediaCount, StickerInfo, StickerItem, StickerKind, WebPageInfo,
};
pub use proxy::{ProxyConfig, ProxyKind};
pub use qr_login::QrMatrix;
pub use secret::{
    SecretChatStatus, SecretChatSummary, SecretMessageItem, SecretReactionItem, SecretSticker,
};
pub use service::{
    parse_deep_link, Command, DeepLink, Event, ExtendedCommand, ExtendedEvent, ReportOptionItem,
    ReportReasonKind, SendMediaKind, Service, StoryPrivacyKind, SurfaceCommand, SurfaceEvent,
    TwoFactorStatus, TypingActionKind,
};

//! Superfície de conta/administração: privacidade, sessões ativas,
//! bloquear/desbloquear, tradução, criar grupo/canal e admin básico.
//!
//! Módulo propositalmente isolado: só modelos `serde`, funções puras e
//! construtores/parsers do TL cru (`grammers_client::tl`). Nada aqui faz
//! rede — o `service` monta o pedido com um builder daqui, chama
//! `client.invoke(&pedido)` e devolve a resposta para o parser daqui.
//!
//! Peers entram já como TL (`tl::enums::InputPeer`/`InputUser`/
//! `InputChannel`). No `service`, a conversão a partir do cache é:
//! `tl::enums::InputPeer::from(&peer_ref)` (idem `InputUser`/
//! `InputChannel`, via `grammers-session`). Atenção: `InputUser` de um
//! peer que não é usuário vira `Empty`, e `InputChannel` de quem não é
//! canal/grupo também — valide o tipo do chat antes de invocar.
//!
//! Nomes/campos TL conferidos na fonte do grammers 0.12
//! (`grammers-tl-types/tl/api.tl` + código gerado).

use grammers_client::tl;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------
// Privacidade
// ---------------------------------------------------------------------

/// Chave de privacidade exposta na UI (subconjunto do TL).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrivacyKeyKind {
    /// Foto de perfil (`inputPrivacyKeyProfilePhoto`).
    Photo,
    /// Último acesso/online (`inputPrivacyKeyStatusTimestamp`).
    Online,
    /// Número de telefone (`inputPrivacyKeyPhoneNumber`).
    Phone,
    /// Encaminhamentos: link para a conta ao encaminhar
    /// (`inputPrivacyKeyForwards`).
    Forward,
    /// Chamadas de voz/vídeo (`inputPrivacyKeyPhoneCall`).
    Calls,
    /// Quem pode te adicionar a grupos/canais
    /// (`inputPrivacyKeyChatInvite`).
    Groups,
}

impl PrivacyKeyKind {
    pub fn all() -> [PrivacyKeyKind; 6] {
        [
            PrivacyKeyKind::Photo,
            PrivacyKeyKind::Online,
            PrivacyKeyKind::Phone,
            PrivacyKeyKind::Forward,
            PrivacyKeyKind::Calls,
            PrivacyKeyKind::Groups,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            PrivacyKeyKind::Photo => "Foto de perfil",
            PrivacyKeyKind::Online => "Último acesso e online",
            PrivacyKeyKind::Phone => "Número de telefone",
            PrivacyKeyKind::Forward => "Mensagens encaminhadas",
            PrivacyKeyKind::Calls => "Chamadas",
            PrivacyKeyKind::Groups => "Grupos e canais",
        }
    }

    pub fn to_input_key(self) -> tl::enums::InputPrivacyKey {
        match self {
            PrivacyKeyKind::Photo => tl::enums::InputPrivacyKey::ProfilePhoto,
            PrivacyKeyKind::Online => tl::enums::InputPrivacyKey::StatusTimestamp,
            PrivacyKeyKind::Phone => tl::enums::InputPrivacyKey::PhoneNumber,
            PrivacyKeyKind::Forward => tl::enums::InputPrivacyKey::Forwards,
            PrivacyKeyKind::Calls => tl::enums::InputPrivacyKey::PhoneCall,
            PrivacyKeyKind::Groups => tl::enums::InputPrivacyKey::ChatInvite,
        }
    }

    /// `None` para chaves TL fora do subconjunto da UI.
    pub fn from_input_key(key: &tl::enums::InputPrivacyKey) -> Option<Self> {
        match key {
            tl::enums::InputPrivacyKey::ProfilePhoto => Some(PrivacyKeyKind::Photo),
            tl::enums::InputPrivacyKey::StatusTimestamp => Some(PrivacyKeyKind::Online),
            tl::enums::InputPrivacyKey::PhoneNumber => Some(PrivacyKeyKind::Phone),
            tl::enums::InputPrivacyKey::Forwards => Some(PrivacyKeyKind::Forward),
            tl::enums::InputPrivacyKey::PhoneCall => Some(PrivacyKeyKind::Calls),
            tl::enums::InputPrivacyKey::ChatInvite => Some(PrivacyKeyKind::Groups),
            _ => None,
        }
    }

    /// `None` para chaves TL fora do subconjunto da UI.
    pub fn from_privacy_key(key: &tl::enums::PrivacyKey) -> Option<Self> {
        match key {
            tl::enums::PrivacyKey::ProfilePhoto => Some(PrivacyKeyKind::Photo),
            tl::enums::PrivacyKey::StatusTimestamp => Some(PrivacyKeyKind::Online),
            tl::enums::PrivacyKey::PhoneNumber => Some(PrivacyKeyKind::Phone),
            tl::enums::PrivacyKey::Forwards => Some(PrivacyKeyKind::Forward),
            tl::enums::PrivacyKey::PhoneCall => Some(PrivacyKeyKind::Calls),
            tl::enums::PrivacyKey::ChatInvite => Some(PrivacyKeyKind::Groups),
            _ => None,
        }
    }
}

/// Regra base de privacidade exposta na UI (sem exceções por usuário).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrivacyRuleKind {
    Everyone,
    Contacts,
    Nobody,
}

impl PrivacyRuleKind {
    pub fn all() -> [PrivacyRuleKind; 3] {
        [
            PrivacyRuleKind::Everyone,
            PrivacyRuleKind::Contacts,
            PrivacyRuleKind::Nobody,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            PrivacyRuleKind::Everyone => "Todos",
            PrivacyRuleKind::Contacts => "Meus contatos",
            PrivacyRuleKind::Nobody => "Ninguém",
        }
    }

    pub fn to_input_rule(self) -> tl::enums::InputPrivacyRule {
        match self {
            PrivacyRuleKind::Everyone => tl::enums::InputPrivacyRule::InputPrivacyValueAllowAll,
            PrivacyRuleKind::Contacts => {
                tl::enums::InputPrivacyRule::InputPrivacyValueAllowContacts
            }
            PrivacyRuleKind::Nobody => tl::enums::InputPrivacyRule::InputPrivacyValueDisallowAll,
        }
    }
}

/// Uma linha da tela de privacidade: chave + regra base atual.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacySetting {
    pub key: PrivacyKeyKind,
    pub rule: PrivacyRuleKind,
}

/// Regra base a partir da lista crua de `PrivacyRule`.
///
/// Exceções (`AllowUsers`/`DisallowUsers`/participantes/premium/etc.)
/// são ignoradas na classificação: vale a regra ampla presente, nesta
/// prioridade — `AllowAll` > `AllowContacts` > `DisallowAll`. Assim,
/// `[AllowContacts, DisallowAll]` (forma comum de "só contatos" com
/// exceções) classifica como [`PrivacyRuleKind::Contacts`], e
/// `[DisallowAll, AllowUsers(...)]` como [`PrivacyRuleKind::Nobody`].
/// `None` quando não há nenhuma regra ampla (só exceções).
pub fn privacy_rule_kind(rules: &[tl::enums::PrivacyRule]) -> Option<PrivacyRuleKind> {
    let mut contacts = false;
    let mut nobody = false;
    for rule in rules {
        match rule {
            tl::enums::PrivacyRule::PrivacyValueAllowAll => {
                return Some(PrivacyRuleKind::Everyone);
            }
            tl::enums::PrivacyRule::PrivacyValueAllowContacts => contacts = true,
            tl::enums::PrivacyRule::PrivacyValueDisallowAll => nobody = true,
            _ => {}
        }
    }
    if contacts {
        Some(PrivacyRuleKind::Contacts)
    } else if nobody {
        Some(PrivacyRuleKind::Nobody)
    } else {
        None
    }
}

/// Parse da resposta de `account.getPrivacy`/`account.setPrivacy`.
/// A chave não vem na resposta TL, por isso entra como parâmetro.
pub fn parse_privacy_rules(
    key: PrivacyKeyKind,
    raw: &tl::enums::account::PrivacyRules,
) -> Option<PrivacySetting> {
    let tl::enums::account::PrivacyRules::Rules(rules) = raw;
    privacy_rule_kind(&rules.rules).map(|rule| PrivacySetting { key, rule })
}

/// Builder de `account.getPrivacy`.
pub fn get_privacy_request(key: PrivacyKeyKind) -> tl::functions::account::GetPrivacy {
    tl::functions::account::GetPrivacy {
        key: key.to_input_key(),
    }
}

/// Builder de `account.setPrivacy` com uma única regra base.
///
/// Atenção: isto substitui a lista inteira no servidor — exceções por
/// usuário/chat configuradas em outro cliente são apagadas.
pub fn set_privacy_request(
    key: PrivacyKeyKind,
    rule: PrivacyRuleKind,
) -> tl::functions::account::SetPrivacy {
    tl::functions::account::SetPrivacy {
        key: key.to_input_key(),
        rules: vec![rule.to_input_rule()],
    }
}

// ---------------------------------------------------------------------
// Sessões ativas (autorizações)
// ---------------------------------------------------------------------

/// Uma sessão ativa da conta (`Authorization` do TL).
///
/// `hash` vai como texto: é um `i64` que a UI só exibe e devolve para
/// encerrar a sessão, sem fazer conta com ele.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionItem {
    pub hash: String,
    /// `device_model` do TL (ex.: "Desktop", modelo do aparelho).
    pub device: String,
    pub platform: String,
    pub app_name: String,
    pub ip: String,
    pub country: String,
    /// Unix seconds.
    pub date_created: i64,
    /// Unix seconds da última atividade.
    pub date_active: i64,
    /// É a sessão deste cliente.
    pub current: bool,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub system_version: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub official_app: bool,
    /// Sessão ainda não confirmada (login recente aguardando confirmação).
    #[serde(default)]
    pub unconfirmed: bool,
}

impl SessionItem {
    /// Rótulo curto para a lista: "Telegram Desktop — Desktop (Linux)".
    pub fn label(&self) -> String {
        let mut out = if self.app_name.trim().is_empty() {
            "Sessão".to_string()
        } else {
            self.app_name.clone()
        };
        if !self.device.trim().is_empty() {
            out.push_str(" — ");
            out.push_str(&self.device);
        }
        if !self.platform.trim().is_empty() {
            out.push_str(" (");
            out.push_str(&self.platform);
            out.push(')');
        }
        out
    }
}

/// Ordena para exibição: sessão atual primeiro, depois atividade mais
/// recente. Estável para empates.
pub fn sort_sessions(sessions: &mut [SessionItem]) {
    sessions.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then_with(|| b.date_active.cmp(&a.date_active))
    });
}

/// Parse da resposta de `account.getAuthorizations`, já ordenada.
pub fn parse_authorizations(raw: &tl::enums::account::Authorizations) -> Vec<SessionItem> {
    let tl::enums::account::Authorizations::Authorizations(list) = raw;
    let mut sessions: Vec<SessionItem> = list
        .authorizations
        .iter()
        .map(|auth| {
            let tl::enums::Authorization::Authorization(a) = auth;
            SessionItem {
                hash: a.hash.to_string(),
                device: a.device_model.clone(),
                platform: a.platform.clone(),
                app_name: a.app_name.clone(),
                ip: a.ip.clone(),
                country: a.country.clone(),
                date_created: i64::from(a.date_created),
                date_active: i64::from(a.date_active),
                current: a.current,
                app_version: a.app_version.clone(),
                system_version: a.system_version.clone(),
                region: a.region.clone(),
                official_app: a.official_app,
                unconfirmed: a.unconfirmed,
            }
        })
        .collect();
    sort_sessions(&mut sessions);
    sessions
}

/// Builder de `account.getAuthorizations`.
pub fn get_authorizations_request() -> tl::functions::account::GetAuthorizations {
    tl::functions::account::GetAuthorizations {}
}

/// Builder de `account.resetAuthorization` (encerra uma sessão).
///
/// Não use para a sessão atual (`SessionItem::current`): encerrar a
/// própria sessão derruba este cliente. A UI deve esconder/desabilitar
/// a ação nela.
pub fn reset_authorization_request(hash: i64) -> tl::functions::account::ResetAuthorization {
    tl::functions::account::ResetAuthorization { hash }
}

/// Hash de sessão em texto (como vem em [`SessionItem::hash`]) → `i64`.
pub fn parse_session_hash(hash: &str) -> Option<i64> {
    hash.trim().parse::<i64>().ok()
}

/// [`reset_authorization_request`] a partir do hash em texto.
/// `None` se o texto não for um `i64` válido.
pub fn reset_authorization_request_str(
    hash: &str,
) -> Option<tl::functions::account::ResetAuthorization> {
    parse_session_hash(hash).map(reset_authorization_request)
}

// ---------------------------------------------------------------------
// Bloquear / desbloquear
// ---------------------------------------------------------------------

/// Builder de `contacts.block` (bloqueio completo, `my_stories_from`
/// desligado).
pub fn block_request(peer: tl::enums::InputPeer) -> tl::functions::contacts::Block {
    block_request_ex(peer, false)
}

/// Builder de `contacts.unblock` (desbloqueio completo).
pub fn unblock_request(peer: tl::enums::InputPeer) -> tl::functions::contacts::Unblock {
    unblock_request_ex(peer, false)
}

/// `contacts.block` com a flag crua. `my_stories_from = true` restringe
/// o bloqueio à visualização dos seus stories, sem bloquear a conversa.
pub fn block_request_ex(
    peer: tl::enums::InputPeer,
    my_stories_from: bool,
) -> tl::functions::contacts::Block {
    tl::functions::contacts::Block {
        my_stories_from,
        id: peer,
    }
}

/// `contacts.unblock` com a flag crua (ver [`block_request_ex`]).
pub fn unblock_request_ex(
    peer: tl::enums::InputPeer,
    my_stories_from: bool,
) -> tl::functions::contacts::Unblock {
    tl::functions::contacts::Unblock {
        my_stories_from,
        id: peer,
    }
}

// ---------------------------------------------------------------------
// Tradução
// ---------------------------------------------------------------------

/// Normaliza um código de idioma para `messages.translateText`:
/// minúsculas, `pt`, `en`, `pt-br`/`pt_BR` → `pt-br`. `None` para
/// qualquer outra forma (vazio, dígitos, nome por extenso...).
pub fn normalize_lang(lang: &str) -> Option<String> {
    let lower = lang.trim().to_ascii_lowercase().replace('_', "-");
    let mut parts = lower.split('-');
    let base = parts.next()?;
    if base.len() != 2 || !base.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    match parts.next() {
        None => Some(base.to_string()),
        Some(region) => {
            if parts.next().is_some()
                || region.len() != 2
                || !region.bytes().all(|b| b.is_ascii_alphabetic())
            {
                return None;
            }
            Some(format!("{base}-{region}"))
        }
    }
}

fn text_with_entities(text: &str) -> tl::enums::TextWithEntities {
    tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
        text: text.to_string(),
        entities: Vec::new(),
    })
}

/// Builder de `messages.translateText` para um texto solto.
/// `None` se o texto estiver vazio ou o idioma for inválido
/// (ver [`normalize_lang`]).
pub fn translate_text_request(
    text: &str,
    to_lang: &str,
) -> Option<tl::functions::messages::TranslateText> {
    translate_texts_request(&[text.to_string()], to_lang)
}

/// Builder de `messages.translateText` para vários textos de uma vez
/// (a resposta volta na mesma ordem). Textos vazios são descartados;
/// `None` se não sobrar nenhum ou o idioma for inválido.
pub fn translate_texts_request(
    texts: &[String],
    to_lang: &str,
) -> Option<tl::functions::messages::TranslateText> {
    let to_lang = normalize_lang(to_lang)?;
    let text: Vec<tl::enums::TextWithEntities> = texts
        .iter()
        .filter(|t| !t.trim().is_empty())
        .map(|t| text_with_entities(t))
        .collect();
    if text.is_empty() {
        return None;
    }
    Some(tl::functions::messages::TranslateText {
        peer: None,
        id: None,
        text: Some(text),
        to_lang,
        tone: None,
    })
}

/// Builder de `messages.translateText` para mensagens existentes de um
/// chat (por id). `None` sem ids ou com idioma inválido.
pub fn translate_message_request(
    peer: tl::enums::InputPeer,
    message_ids: &[i32],
    to_lang: &str,
) -> Option<tl::functions::messages::TranslateText> {
    let to_lang = normalize_lang(to_lang)?;
    if message_ids.is_empty() {
        return None;
    }
    Some(tl::functions::messages::TranslateText {
        peer: Some(peer),
        id: Some(message_ids.to_vec()),
        text: None,
        to_lang,
        tone: None,
    })
}

/// Parse da resposta de `messages.translateText`
/// (`messages.translateResult`): os textos traduzidos, na ordem pedida.
pub fn parse_translated_text(raw: &tl::enums::messages::TranslatedText) -> Vec<String> {
    let tl::enums::messages::TranslatedText::TranslateResult(result) = raw;
    result
        .result
        .iter()
        .map(|item| {
            let tl::enums::TextWithEntities::Entities(t) = item;
            t.text.clone()
        })
        .collect()
}

/// Primeira tradução da resposta, se houver.
pub fn parse_translated_first(raw: &tl::enums::messages::TranslatedText) -> Option<String> {
    parse_translated_text(raw).into_iter().next()
}

// ---------------------------------------------------------------------
// Criar grupo / canal
// ---------------------------------------------------------------------

/// Tipo de conversa nova (para a UI).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NewChatKind {
    /// Canal de transmissão (`channels.createChannel` com broadcast).
    BroadcastChannel,
    /// Supergrupo (`channels.createChannel` com megagroup).
    Megagroup,
    /// Grupo básico (`messages.createChat`).
    BasicGroup,
}

impl NewChatKind {
    pub fn label(self) -> &'static str {
        match self {
            NewChatKind::BroadcastChannel => "Canal",
            NewChatKind::Megagroup => "Supergrupo",
            NewChatKind::BasicGroup => "Grupo",
        }
    }
}

/// Limite de título aplicado no cliente (caracteres).
pub const MAX_TITLE_CHARS: usize = 128;
/// Limite de descrição ("about") aplicado no cliente (caracteres).
pub const MAX_ABOUT_CHARS: usize = 255;

/// Título válido: sem espaços nas pontas, não vazio, até
/// [`MAX_TITLE_CHARS`] caracteres. Devolve o título já aparado.
pub fn validate_title(title: &str) -> Option<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return None;
    }
    Some(title.to_string())
}

fn validate_about(about: &str) -> Option<String> {
    let about = about.trim();
    if about.chars().count() > MAX_ABOUT_CHARS {
        return None;
    }
    Some(about.to_string())
}

/// Builder de `channels.createChannel`: canal de transmissão
/// (`megagroup = false`) ou supergrupo (`megagroup = true`).
/// `None` com título/descrição inválidos (ver [`validate_title`]).
pub fn create_channel_request(
    title: &str,
    about: &str,
    megagroup: bool,
) -> Option<tl::functions::channels::CreateChannel> {
    Some(tl::functions::channels::CreateChannel {
        broadcast: !megagroup,
        megagroup,
        for_import: false,
        forum: false,
        title: validate_title(title)?,
        about: validate_about(about)?,
        geo_point: None,
        address: None,
        ttl_period: None,
    })
}

/// Atalho: canal de transmissão.
pub fn create_broadcast_channel_request(
    title: &str,
    about: &str,
) -> Option<tl::functions::channels::CreateChannel> {
    create_channel_request(title, about, false)
}

/// Atalho: supergrupo.
pub fn create_megagroup_request(
    title: &str,
    about: &str,
) -> Option<tl::functions::channels::CreateChannel> {
    create_channel_request(title, about, true)
}

/// Builder de `messages.createChat` (grupo básico com os usuários
/// dados). `None` com título inválido ou sem nenhum usuário.
pub fn create_chat_request(
    title: &str,
    users: Vec<tl::enums::InputUser>,
) -> Option<tl::functions::messages::CreateChat> {
    let users = dedup_input_users(users);
    if users.is_empty() {
        return None;
    }
    Some(tl::functions::messages::CreateChat {
        users,
        title: validate_title(title)?,
        ttl_period: None,
    })
}

// ---------------------------------------------------------------------
// Admin básico: membros, promover, banir/expulsar, convidar
// ---------------------------------------------------------------------

/// Papel de um membro de canal/supergrupo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MemberRole {
    Creator,
    Admin,
    Member,
    Banned,
    Left,
}

impl MemberRole {
    pub fn label(self) -> &'static str {
        match self {
            MemberRole::Creator => "dono",
            MemberRole::Admin => "admin",
            MemberRole::Member => "membro",
            MemberRole::Banned => "banido",
            MemberRole::Left => "saiu",
        }
    }

    pub fn is_admin(self) -> bool {
        matches!(self, MemberRole::Creator | MemberRole::Admin)
    }
}

/// Um participante de canal/supergrupo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberItem {
    /// Id cru do usuário. Para banidos/que saíram o TL traz um `Peer`;
    /// se ele for chat/canal (raro), este é o id desse peer.
    pub user_id: i64,
    pub name: String,
    pub role: MemberRole,
    #[serde(default)]
    pub username: Option<String>,
    /// Cargo personalizado (rank), se houver.
    #[serde(default)]
    pub rank: Option<String>,
    /// Somos nós.
    #[serde(default)]
    pub is_self: bool,
    /// Permissões atuais, se admin/dono (p/ a UI de permissões
    /// finas partir do estado real, não de tudo-ligado).
    #[serde(default)]
    pub admin_rights: Option<AdminRights>,
    /// Restrições atuais, se banido/restrito.
    #[serde(default)]
    pub banned_rights: Option<BannedRights>,
    /// Unix seconds até quando vale a restrição (0 = para sempre).
    #[serde(default)]
    pub banned_until: i32,
}

/// Uma página de participantes + total no servidor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantsPage {
    pub count: i32,
    pub members: Vec<MemberItem>,
}

/// Filtro de `channels.getParticipants` exposto na UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParticipantFilter {
    Recent,
    Admins,
    Bots,
    Contacts,
    Kicked,
    Banned,
    /// Busca por nome/username (usa o `query` do builder).
    Search,
}

impl ParticipantFilter {
    pub fn to_tl(self, query: &str) -> tl::enums::ChannelParticipantsFilter {
        match self {
            ParticipantFilter::Recent => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsRecent
            }
            ParticipantFilter::Admins => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsAdmins
            }
            ParticipantFilter::Bots => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsBots
            }
            ParticipantFilter::Contacts => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsContacts(
                    tl::types::ChannelParticipantsContacts {
                        q: query.to_string(),
                    },
                )
            }
            ParticipantFilter::Kicked => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsKicked(
                    tl::types::ChannelParticipantsKicked {
                        q: query.to_string(),
                    },
                )
            }
            ParticipantFilter::Banned => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsBanned(
                    tl::types::ChannelParticipantsBanned {
                        q: query.to_string(),
                    },
                )
            }
            ParticipantFilter::Search => {
                tl::enums::ChannelParticipantsFilter::ChannelParticipantsSearch(
                    tl::types::ChannelParticipantsSearch {
                        q: query.to_string(),
                    },
                )
            }
        }
    }
}

/// Builder de `channels.getParticipants`. `offset` é limitado a ≥ 0 e
/// `limit` a 1..=200 (teto do servidor por página); `hash = 0` pede a
/// lista completa da página (sem cache/`NotModified`).
pub fn get_participants_request(
    channel: tl::enums::InputChannel,
    filter: ParticipantFilter,
    query: &str,
    offset: i32,
    limit: i32,
) -> tl::functions::channels::GetParticipants {
    tl::functions::channels::GetParticipants {
        channel,
        filter: filter.to_tl(query.trim()),
        offset: offset.max(0),
        limit: limit.clamp(1, 200),
        hash: 0,
    }
}

fn peer_id(peer: &tl::enums::Peer) -> i64 {
    match peer {
        tl::enums::Peer::User(u) => u.user_id,
        tl::enums::Peer::Chat(c) => c.chat_id,
        tl::enums::Peer::Channel(c) => c.channel_id,
    }
}

/// Nome de exibição a partir do `User` cru; `None` se não der.
fn user_display_name(user: &tl::types::User) -> Option<String> {
    let first = user.first_name.as_deref().unwrap_or("").trim();
    let last = user.last_name.as_deref().unwrap_or("").trim();
    let full = match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_string(),
        (true, false) => last.to_string(),
        (true, true) => String::new(),
    };
    if !full.is_empty() {
        return Some(full);
    }
    user.username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| format!("@{u}"))
}

/// Parse da resposta de `channels.getParticipants`, resolvendo nomes
/// pela lista `users` que acompanha a resposta. `None` apenas para
/// `NotModified` (não ocorre com o `hash = 0` do builder daqui).
pub fn parse_channel_participants(
    raw: &tl::enums::channels::ChannelParticipants,
) -> Option<ParticipantsPage> {
    let tl::enums::channels::ChannelParticipants::Participants(page) = raw else {
        return None;
    };
    let users: Vec<&tl::types::User> = page
        .users
        .iter()
        .filter_map(|u| match u {
            tl::enums::User::User(user) => Some(user),
            tl::enums::User::Empty(_) => None,
        })
        .collect();
    let lookup = |user_id: i64| users.iter().find(|u| u.id == user_id).copied();

    let members = page
        .participants
        .iter()
        .map(|participant| {
            let (user_id, role, rank, is_self, admin_rights, banned_rights, banned_until) =
                match participant {
                    tl::enums::ChannelParticipant::Participant(p) => (
                        p.user_id,
                        MemberRole::Member,
                        p.rank.clone(),
                        false,
                        None,
                        None,
                        0,
                    ),
                    tl::enums::ChannelParticipant::ParticipantSelf(p) => (
                        p.user_id,
                        MemberRole::Member,
                        p.rank.clone(),
                        true,
                        None,
                        None,
                        0,
                    ),
                    tl::enums::ChannelParticipant::Creator(p) => (
                        p.user_id,
                        MemberRole::Creator,
                        p.rank.clone(),
                        false,
                        Some(AdminRights::from_tl(&p.admin_rights)),
                        None,
                        0,
                    ),
                    tl::enums::ChannelParticipant::Admin(p) => (
                        p.user_id,
                        MemberRole::Admin,
                        p.rank.clone(),
                        p.is_self,
                        Some(AdminRights::from_tl(&p.admin_rights)),
                        None,
                        0,
                    ),
                    tl::enums::ChannelParticipant::Banned(p) => (
                        peer_id(&p.peer),
                        MemberRole::Banned,
                        p.rank.clone(),
                        false,
                        None,
                        Some(BannedRights::from_tl(&p.banned_rights)),
                        BannedRights::until_from_tl(&p.banned_rights),
                    ),
                    tl::enums::ChannelParticipant::Left(p) => (
                        peer_id(&p.peer),
                        MemberRole::Left,
                        None,
                        false,
                        None,
                        None,
                        0,
                    ),
                };
            let user = lookup(user_id);
            let name = user
                .and_then(user_display_name)
                .unwrap_or_else(|| format!("Usuário {user_id}"));
            MemberItem {
                user_id,
                name,
                role,
                username: user.and_then(|u| u.username.clone()),
                rank: rank.filter(|r| !r.trim().is_empty()),
                is_self,
                admin_rights,
                banned_rights,
                banned_until,
            }
        })
        .collect();
    Some(ParticipantsPage {
        count: page.count,
        members,
    })
}

/// Permissões de admin (`ChatAdminRights`), todas desligadas por padrão.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminRights {
    #[serde(default)]
    pub change_info: bool,
    #[serde(default)]
    pub post_messages: bool,
    #[serde(default)]
    pub edit_messages: bool,
    #[serde(default)]
    pub delete_messages: bool,
    #[serde(default)]
    pub ban_users: bool,
    #[serde(default)]
    pub invite_users: bool,
    #[serde(default)]
    pub pin_messages: bool,
    #[serde(default)]
    pub add_admins: bool,
    #[serde(default)]
    pub anonymous: bool,
    #[serde(default)]
    pub manage_call: bool,
    #[serde(default)]
    pub other: bool,
    #[serde(default)]
    pub manage_topics: bool,
    #[serde(default)]
    pub post_stories: bool,
    #[serde(default)]
    pub edit_stories: bool,
    #[serde(default)]
    pub delete_stories: bool,
    #[serde(default)]
    pub manage_direct_messages: bool,
    #[serde(default)]
    pub manage_ranks: bool,
    #[serde(default)]
    pub manage_linked_peers: bool,
    #[serde(default)]
    pub manage_welcome_messages: bool,
}

impl AdminRights {
    /// Nenhuma permissão — usado para rebaixar (ver
    /// [`demote_admin_request`]).
    pub fn none() -> Self {
        AdminRights::default()
    }

    /// Tudo ligado, exceto `anonymous` (admin anônimo é opt-in).
    pub fn full() -> Self {
        AdminRights {
            change_info: true,
            post_messages: true,
            edit_messages: true,
            delete_messages: true,
            ban_users: true,
            invite_users: true,
            pin_messages: true,
            add_admins: true,
            anonymous: false,
            manage_call: true,
            other: true,
            manage_topics: true,
            post_stories: true,
            edit_stories: true,
            delete_stories: true,
            manage_direct_messages: true,
            manage_ranks: true,
            manage_linked_peers: true,
            manage_welcome_messages: true,
        }
    }

    pub fn is_none(self) -> bool {
        self == AdminRights::none()
    }

    /// Quantas permissões estão ligadas (resumo p/ UI).
    pub fn count(self) -> u32 {
        [
            self.change_info,
            self.post_messages,
            self.edit_messages,
            self.delete_messages,
            self.ban_users,
            self.invite_users,
            self.pin_messages,
            self.add_admins,
            self.anonymous,
            self.manage_call,
            self.other,
            self.manage_topics,
            self.post_stories,
            self.edit_stories,
            self.delete_stories,
            self.manage_direct_messages,
            self.manage_ranks,
            self.manage_linked_peers,
            self.manage_welcome_messages,
        ]
        .iter()
        .filter(|on| **on)
        .count() as u32
    }

    /// Do TL cru (permissões atuais de um admin/dono).
    pub fn from_tl(rights: &tl::enums::ChatAdminRights) -> Self {
        let tl::enums::ChatAdminRights::Rights(r) = rights;
        AdminRights {
            change_info: r.change_info,
            post_messages: r.post_messages,
            edit_messages: r.edit_messages,
            delete_messages: r.delete_messages,
            ban_users: r.ban_users,
            invite_users: r.invite_users,
            pin_messages: r.pin_messages,
            add_admins: r.add_admins,
            anonymous: r.anonymous,
            manage_call: r.manage_call,
            other: r.other,
            manage_topics: r.manage_topics,
            post_stories: r.post_stories,
            edit_stories: r.edit_stories,
            delete_stories: r.delete_stories,
            manage_direct_messages: r.manage_direct_messages,
            manage_ranks: r.manage_ranks,
            manage_linked_peers: r.manage_linked_peers,
            manage_welcome_messages: r.manage_welcome_messages,
        }
    }

    pub fn to_tl(self) -> tl::enums::ChatAdminRights {
        tl::enums::ChatAdminRights::Rights(tl::types::ChatAdminRights {
            change_info: self.change_info,
            post_messages: self.post_messages,
            edit_messages: self.edit_messages,
            delete_messages: self.delete_messages,
            ban_users: self.ban_users,
            invite_users: self.invite_users,
            pin_messages: self.pin_messages,
            add_admins: self.add_admins,
            anonymous: self.anonymous,
            manage_call: self.manage_call,
            other: self.other,
            manage_topics: self.manage_topics,
            post_stories: self.post_stories,
            edit_stories: self.edit_stories,
            delete_stories: self.delete_stories,
            manage_direct_messages: self.manage_direct_messages,
            manage_ranks: self.manage_ranks,
            manage_linked_peers: self.manage_linked_peers,
            manage_welcome_messages: self.manage_welcome_messages,
        })
    }
}

/// Builder de `channels.editAdmin` (promover/alterar permissões).
/// `rank` vazio/`None` = sem cargo personalizado.
pub fn edit_admin_request(
    channel: tl::enums::InputChannel,
    user: tl::enums::InputUser,
    rights: AdminRights,
    rank: Option<&str>,
) -> tl::functions::channels::EditAdmin {
    tl::functions::channels::EditAdmin {
        channel,
        user_id: user,
        admin_rights: rights.to_tl(),
        rank: rank
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string),
    }
}

/// Rebaixar admin: `channels.editAdmin` com todas as permissões
/// desligadas (é assim que o TL remove o cargo).
pub fn demote_admin_request(
    channel: tl::enums::InputChannel,
    user: tl::enums::InputUser,
) -> tl::functions::channels::EditAdmin {
    edit_admin_request(channel, user, AdminRights::none(), None)
}

/// Restrições granulares de um membro (`ChatBannedRights`): campo
/// ligado = proibido. `view_messages` ligado expulsa/bane; os
/// demais restringem sem expulsar (silenciar, sem mídia, etc.).
/// O prazo (`until_date`) vai separado no builder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BannedRights {
    #[serde(default)]
    pub view_messages: bool,
    #[serde(default)]
    pub send_messages: bool,
    #[serde(default)]
    pub send_media: bool,
    #[serde(default)]
    pub send_stickers: bool,
    #[serde(default)]
    pub send_gifs: bool,
    #[serde(default)]
    pub send_games: bool,
    #[serde(default)]
    pub send_inline: bool,
    #[serde(default)]
    pub embed_links: bool,
    #[serde(default)]
    pub send_polls: bool,
    #[serde(default)]
    pub change_info: bool,
    #[serde(default)]
    pub invite_users: bool,
    #[serde(default)]
    pub pin_messages: bool,
    #[serde(default)]
    pub manage_topics: bool,
    #[serde(default)]
    pub send_photos: bool,
    #[serde(default)]
    pub send_videos: bool,
    #[serde(default)]
    pub send_roundvideos: bool,
    #[serde(default)]
    pub send_audios: bool,
    #[serde(default)]
    pub send_voices: bool,
    #[serde(default)]
    pub send_docs: bool,
    #[serde(default)]
    pub send_plain: bool,
    #[serde(default)]
    pub edit_rank: bool,
    #[serde(default)]
    pub send_reactions: bool,
    #[serde(default)]
    pub manage_linked_peers: bool,
}

impl BannedRights {
    /// Nenhuma restrição (desbanir / liberar tudo).
    pub fn none() -> Self {
        BannedRights::default()
    }

    /// Banimento total (nem ver mensagens).
    pub fn ban() -> Self {
        BannedRights {
            view_messages: true,
            ..BannedRights::default()
        }
    }

    /// Silenciar: pode ver, não pode enviar nada.
    pub fn mute() -> Self {
        BannedRights {
            send_messages: true,
            send_media: true,
            send_stickers: true,
            send_gifs: true,
            send_games: true,
            send_inline: true,
            send_polls: true,
            send_photos: true,
            send_videos: true,
            send_roundvideos: true,
            send_audios: true,
            send_voices: true,
            send_docs: true,
            send_plain: true,
            send_reactions: true,
            ..BannedRights::default()
        }
    }

    pub fn is_none(self) -> bool {
        self == BannedRights::none()
    }

    pub fn count(self) -> u32 {
        [
            self.view_messages,
            self.send_messages,
            self.send_media,
            self.send_stickers,
            self.send_gifs,
            self.send_games,
            self.send_inline,
            self.embed_links,
            self.send_polls,
            self.change_info,
            self.invite_users,
            self.pin_messages,
            self.manage_topics,
            self.send_photos,
            self.send_videos,
            self.send_roundvideos,
            self.send_audios,
            self.send_voices,
            self.send_docs,
            self.send_plain,
            self.edit_rank,
            self.send_reactions,
            self.manage_linked_peers,
        ]
        .iter()
        .filter(|on| **on)
        .count() as u32
    }

    pub fn from_tl(rights: &tl::enums::ChatBannedRights) -> Self {
        let tl::enums::ChatBannedRights::Rights(r) = rights;
        BannedRights {
            view_messages: r.view_messages,
            send_messages: r.send_messages,
            send_media: r.send_media,
            send_stickers: r.send_stickers,
            send_gifs: r.send_gifs,
            send_games: r.send_games,
            send_inline: r.send_inline,
            embed_links: r.embed_links,
            send_polls: r.send_polls,
            change_info: r.change_info,
            invite_users: r.invite_users,
            pin_messages: r.pin_messages,
            manage_topics: r.manage_topics,
            send_photos: r.send_photos,
            send_videos: r.send_videos,
            send_roundvideos: r.send_roundvideos,
            send_audios: r.send_audios,
            send_voices: r.send_voices,
            send_docs: r.send_docs,
            send_plain: r.send_plain,
            edit_rank: r.edit_rank,
            send_reactions: r.send_reactions,
            manage_linked_peers: r.manage_linked_peers,
        }
    }

    /// `until_date` do TL cru (0 = para sempre).
    pub fn until_from_tl(rights: &tl::enums::ChatBannedRights) -> i32 {
        let tl::enums::ChatBannedRights::Rights(r) = rights;
        r.until_date
    }

    /// P/ o TL cru com prazo (unix seconds; 0 = para sempre;
    /// negativo vira 0).
    pub fn to_tl(self, until_date: i32) -> tl::enums::ChatBannedRights {
        tl::enums::ChatBannedRights::Rights(tl::types::ChatBannedRights {
            view_messages: self.view_messages,
            send_messages: self.send_messages,
            send_media: self.send_media,
            send_stickers: self.send_stickers,
            send_gifs: self.send_gifs,
            send_games: self.send_games,
            send_inline: self.send_inline,
            embed_links: self.embed_links,
            send_polls: self.send_polls,
            change_info: self.change_info,
            invite_users: self.invite_users,
            pin_messages: self.pin_messages,
            manage_topics: self.manage_topics,
            send_photos: self.send_photos,
            send_videos: self.send_videos,
            send_roundvideos: self.send_roundvideos,
            send_audios: self.send_audios,
            send_voices: self.send_voices,
            send_docs: self.send_docs,
            send_plain: self.send_plain,
            edit_rank: self.edit_rank,
            send_reactions: self.send_reactions,
            manage_linked_peers: self.manage_linked_peers,
            until_date: until_date.max(0),
        })
    }
}

fn banned_rights(view_messages: bool, until_date: i32) -> tl::enums::ChatBannedRights {
    BannedRights {
        view_messages,
        ..BannedRights::default()
    }
    .to_tl(until_date)
}

/// Builder de `channels.editBanned` com restrições granulares e
/// prazo (`until_date` unix; 0 = para sempre). Sem nenhuma
/// restrição = desbanir/liberar.
pub fn edit_banned_request(
    channel: tl::enums::InputChannel,
    participant: tl::enums::InputPeer,
    rights: BannedRights,
    until_date: i32,
) -> tl::functions::channels::EditBanned {
    tl::functions::channels::EditBanned {
        channel,
        participant,
        banned_rights: rights.to_tl(until_date),
    }
}

/// Builder de `messages.editChatDefaultBannedRights`: permissões
/// padrão de todos os membros (o que um membro comum NÃO pode).
/// `view_messages` aqui não faz sentido e é forçado desligado.
pub fn edit_default_banned_rights_request(
    peer: tl::enums::InputPeer,
    mut rights: BannedRights,
) -> tl::functions::messages::EditChatDefaultBannedRights {
    rights.view_messages = false;
    tl::functions::messages::EditChatDefaultBannedRights {
        peer,
        banned_rights: rights.to_tl(0),
    }
}

/// Builder de `channels.editBanned` para banir: `view_messages`
/// ligado expulsa e impede voltar até `until_date` (unix seconds;
/// `0` = para sempre).
pub fn ban_request(
    channel: tl::enums::InputChannel,
    participant: tl::enums::InputPeer,
    until_date: i32,
) -> tl::functions::channels::EditBanned {
    tl::functions::channels::EditBanned {
        channel,
        participant,
        banned_rights: banned_rights(true, until_date.max(0)),
    }
}

/// Desbanir: `channels.editBanned` com todas as restrições desligadas.
pub fn unban_request(
    channel: tl::enums::InputChannel,
    participant: tl::enums::InputPeer,
) -> tl::functions::channels::EditBanned {
    tl::functions::channels::EditBanned {
        channel,
        participant,
        banned_rights: banned_rights(false, 0),
    }
}

/// Expulsar sem banir: banir e desbanir em sequência (o TL não tem
/// "kick" direto). Invoke os dois nesta ordem; se o segundo falhar, a
/// pessoa fica banida — trate o erro ou tente o [`unban_request`] de
/// novo.
pub fn kick_requests(
    channel: tl::enums::InputChannel,
    participant: tl::enums::InputPeer,
) -> [tl::functions::channels::EditBanned; 2] {
    [
        ban_request(channel.clone(), participant.clone(), 0),
        unban_request(channel, participant),
    ]
}

/// Remove duplicados (mesmo `user_id`) mantendo a ordem. Variantes sem
/// id (`Empty`/`UserSelf`/`FromMessage`) são mantidas como estão.
pub fn dedup_input_users(users: Vec<tl::enums::InputUser>) -> Vec<tl::enums::InputUser> {
    let mut seen: Vec<i64> = Vec::new();
    let mut out = Vec::with_capacity(users.len());
    for user in users {
        if let tl::enums::InputUser::User(u) = &user {
            if seen.contains(&u.user_id) {
                continue;
            }
            seen.push(u.user_id);
        }
        out.push(user);
    }
    out
}

/// Builder de `channels.inviteToChannel` (duplicados removidos).
/// `None` sem nenhum usuário.
pub fn invite_to_channel_request(
    channel: tl::enums::InputChannel,
    users: Vec<tl::enums::InputUser>,
) -> Option<tl::functions::channels::InviteToChannel> {
    let users = dedup_input_users(users);
    if users.is_empty() {
        return None;
    }
    Some(tl::functions::channels::InviteToChannel { channel, users })
}

// ---------------------------------------------------------------------
// Links de convite (messages.exportChatInvite e família)
// ---------------------------------------------------------------------

/// Um link de convite exportado, pronto p/ UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteLinkItem {
    pub link: String,
    #[serde(default)]
    pub title: Option<String>,
    /// Admin que criou (id cru).
    pub admin_id: i64,
    /// Unix seconds da criação.
    pub date: i32,
    /// Unix seconds da expiração (None = nunca).
    #[serde(default)]
    pub expire_date: Option<i32>,
    /// Limite de usos (None = ilimitado).
    #[serde(default)]
    pub usage_limit: Option<i32>,
    /// Usos até agora.
    #[serde(default)]
    pub usage: i32,
    /// Pedidos pendentes (quando `request_needed`).
    #[serde(default)]
    pub requested: i32,
    /// Entrada só com aprovação de admin.
    #[serde(default)]
    pub request_needed: bool,
    /// Link principal/permanente do grupo.
    #[serde(default)]
    pub permanent: bool,
    #[serde(default)]
    pub revoked: bool,
}

/// Rascunho de link novo/edição. `None` = sem limite/expiração.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteLinkDraft {
    #[serde(default)]
    pub title: Option<String>,
    /// Unix seconds; precisa ser futuro.
    #[serde(default)]
    pub expire_date: Option<i64>,
    /// 1..=99999 (teto do servidor).
    #[serde(default)]
    pub usage_limit: Option<i32>,
    #[serde(default)]
    pub request_needed: bool,
}

/// Erro de validação local de link de convite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteLinkError {
    TitleTooLong { chars: usize, max: usize },
    ExpireInPast { expire_date: i64, now_unix: i64 },
    UsageLimitOutOfRange(i32),
    EmptyLink,
}

impl std::fmt::Display for InviteLinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TitleTooLong { chars, max } => {
                write!(f, "título do link com {chars} caracteres (máximo {max})")
            }
            Self::ExpireInPast { .. } => write!(f, "expiração do link precisa ser no futuro"),
            Self::UsageLimitOutOfRange(n) => {
                write!(f, "limite de usos inválido: {n} (1 a 99999)")
            }
            Self::EmptyLink => write!(f, "link vazio"),
        }
    }
}

impl std::error::Error for InviteLinkError {}

/// Título de link: até 32 caracteres (limite do Telegram).
pub const MAX_INVITE_TITLE_CHARS: usize = 32;
/// Limite de usos máximo aceito pelo servidor.
pub const MAX_INVITE_USAGE_LIMIT: i32 = 99_999;

impl InviteLinkDraft {
    /// Valida e normaliza (título aparado; vazio vira `None`).
    pub fn validated(mut self, now_unix: i64) -> Result<Self, InviteLinkError> {
        self.title = self
            .title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if let Some(title) = &self.title {
            let chars = title.chars().count();
            if chars > MAX_INVITE_TITLE_CHARS {
                return Err(InviteLinkError::TitleTooLong {
                    chars,
                    max: MAX_INVITE_TITLE_CHARS,
                });
            }
        }
        if let Some(expire) = self.expire_date {
            if expire <= now_unix {
                return Err(InviteLinkError::ExpireInPast {
                    expire_date: expire,
                    now_unix,
                });
            }
        }
        if let Some(limit) = self.usage_limit {
            if !(1..=MAX_INVITE_USAGE_LIMIT).contains(&limit) {
                return Err(InviteLinkError::UsageLimitOutOfRange(limit));
            }
        }
        Ok(self)
    }
}

/// Builder de `messages.exportChatInvite` (criar link).
pub fn export_chat_invite_request(
    peer: tl::enums::InputPeer,
    draft: &InviteLinkDraft,
    now_unix: i64,
) -> Result<tl::functions::messages::ExportChatInvite, InviteLinkError> {
    let draft = draft.clone().validated(now_unix)?;
    Ok(tl::functions::messages::ExportChatInvite {
        legacy_revoke_permanent: false,
        request_needed: draft.request_needed,
        peer,
        expire_date: draft.expire_date.and_then(|d| i32::try_from(d).ok()),
        usage_limit: draft.usage_limit,
        title: draft.title,
        subscription_pricing: None,
    })
}

/// Builder de `messages.editExportedChatInvite`. Com
/// `revoked=true` revoga o link (ele para de funcionar; a edição
/// dos demais campos é ignorada pelo servidor nesse caso).
pub fn edit_exported_chat_invite_request(
    peer: tl::enums::InputPeer,
    link: &str,
    draft: &InviteLinkDraft,
    revoked: bool,
    now_unix: i64,
) -> Result<tl::functions::messages::EditExportedChatInvite, InviteLinkError> {
    if link.trim().is_empty() {
        return Err(InviteLinkError::EmptyLink);
    }
    let draft = draft.clone().validated(now_unix)?;
    Ok(tl::functions::messages::EditExportedChatInvite {
        revoked,
        peer,
        link: link.trim().to_string(),
        expire_date: draft.expire_date.and_then(|d| i32::try_from(d).ok()),
        usage_limit: draft.usage_limit,
        request_needed: Some(draft.request_needed),
        title: draft.title,
    })
}

/// Builder de `messages.deleteExportedChatInvite` (apagar de vez;
/// revogar é o `edit` com `revoked=true`).
pub fn delete_exported_chat_invite_request(
    peer: tl::enums::InputPeer,
    link: &str,
) -> Result<tl::functions::messages::DeleteExportedChatInvite, InviteLinkError> {
    if link.trim().is_empty() {
        return Err(InviteLinkError::EmptyLink);
    }
    Ok(tl::functions::messages::DeleteExportedChatInvite {
        peer,
        link: link.trim().to_string(),
    })
}

/// Builder de `messages.getExportedChatInvites`: links criados por
/// UM admin (`admin_id`); p/ listar os de todos, chame por admin e
/// junte (é o que o serviço faz). `revoked=true` lista revogados.
pub fn get_exported_chat_invites_request(
    peer: tl::enums::InputPeer,
    admin_id: tl::enums::InputUser,
    revoked: bool,
    limit: i32,
) -> tl::functions::messages::GetExportedChatInvites {
    tl::functions::messages::GetExportedChatInvites {
        revoked,
        peer,
        admin_id,
        offset_date: None,
        offset_link: None,
        limit: limit.clamp(1, 100),
    }
}

/// Um `chatInviteExported` cru → item de UI.
pub fn invite_link_item(raw: &tl::types::ChatInviteExported) -> InviteLinkItem {
    InviteLinkItem {
        link: raw.link.clone(),
        title: raw.title.clone().filter(|t| !t.trim().is_empty()),
        admin_id: raw.admin_id,
        date: raw.date,
        expire_date: raw.expire_date,
        usage_limit: raw.usage_limit,
        usage: raw.usage.unwrap_or(0).max(0),
        requested: raw.requested.unwrap_or(0).max(0),
        request_needed: raw.request_needed,
        permanent: raw.permanent,
        revoked: raw.revoked,
    }
}

/// Parse de `messages.exportedChatInvites` (lista). O marcador
/// `chatInvitePublicJoinRequests` (sem link) é ignorado.
pub fn parse_exported_chat_invites(
    raw: &tl::enums::messages::ExportedChatInvites,
) -> Vec<InviteLinkItem> {
    let tl::enums::messages::ExportedChatInvites::Invites(list) = raw;
    list.invites
        .iter()
        .filter_map(|invite| match invite {
            tl::enums::ExportedChatInvite::ChatInviteExported(item) => Some(invite_link_item(item)),
            tl::enums::ExportedChatInvite::ChatInvitePublicJoinRequests => None,
        })
        .collect()
}

/// Parse da resposta de criar (`exportedChatInvite` cru, retorno de
/// `messages.exportChatInvite` nesta layer).
pub fn parse_created_chat_invite(raw: &tl::enums::ExportedChatInvite) -> Option<InviteLinkItem> {
    match raw {
        tl::enums::ExportedChatInvite::ChatInviteExported(item) => Some(invite_link_item(item)),
        tl::enums::ExportedChatInvite::ChatInvitePublicJoinRequests => None,
    }
}

/// Parse da resposta de editar (`messages.exportedChatInvite`,
/// incluindo a variante `Replaced` de quando o link principal é
/// trocado — vale o link novo).
pub fn parse_exported_chat_invite(
    raw: &tl::enums::messages::ExportedChatInvite,
) -> Option<InviteLinkItem> {
    let invite = match raw {
        tl::enums::messages::ExportedChatInvite::Invite(invite) => &invite.invite,
        tl::enums::messages::ExportedChatInvite::Replaced(replaced) => &replaced.new_invite,
    };
    match invite {
        tl::enums::ExportedChatInvite::ChatInviteExported(item) => Some(invite_link_item(item)),
        tl::enums::ExportedChatInvite::ChatInvitePublicJoinRequests => None,
    }
}

// ---------------------------------------------------------------------
// Helpers de peer cru (quando só há id + access_hash)
// ---------------------------------------------------------------------

/// `InputUser` a partir de id + access_hash conhecidos.
pub fn input_user(user_id: i64, access_hash: i64) -> tl::enums::InputUser {
    tl::enums::InputUser::User(tl::types::InputUser {
        user_id,
        access_hash,
    })
}

/// `InputChannel` a partir de id + access_hash conhecidos.
pub fn input_channel(channel_id: i64, access_hash: i64) -> tl::enums::InputChannel {
    tl::enums::InputChannel::Channel(tl::types::InputChannel {
        channel_id,
        access_hash,
    })
}

/// `InputPeer` de usuário a partir de id + access_hash conhecidos.
pub fn input_peer_user(user_id: i64, access_hash: i64) -> tl::enums::InputPeer {
    tl::enums::InputPeer::User(tl::types::InputPeerUser {
        user_id,
        access_hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacidade_chaves_roundtrip_e_labels() {
        for key in PrivacyKeyKind::all() {
            assert_eq!(
                PrivacyKeyKind::from_input_key(&key.to_input_key()),
                Some(key)
            );
            assert!(!key.label().is_empty());
        }
        assert_eq!(
            PrivacyKeyKind::from_privacy_key(&tl::enums::PrivacyKey::ChatInvite),
            Some(PrivacyKeyKind::Groups)
        );
        assert_eq!(
            PrivacyKeyKind::from_input_key(&tl::enums::InputPrivacyKey::About),
            None
        );
        for rule in PrivacyRuleKind::all() {
            assert!(!rule.label().is_empty());
        }
    }

    #[test]
    fn privacidade_parse_regra_base_com_excecoes() {
        use tl::enums::PrivacyRule as R;
        assert_eq!(privacy_rule_kind(&[]), None);
        assert_eq!(
            privacy_rule_kind(&[R::PrivacyValueAllowAll]),
            Some(PrivacyRuleKind::Everyone)
        );
        assert_eq!(
            privacy_rule_kind(&[R::PrivacyValueAllowContacts, R::PrivacyValueDisallowAll]),
            Some(PrivacyRuleKind::Contacts)
        );
        assert_eq!(
            privacy_rule_kind(&[
                R::PrivacyValueDisallowAll,
                R::PrivacyValueAllowUsers(tl::types::PrivacyValueAllowUsers { users: vec![1, 2] }),
            ]),
            Some(PrivacyRuleKind::Nobody)
        );
        assert_eq!(privacy_rule_kind(&[R::PrivacyValueAllowPremium]), None);

        let raw = tl::enums::account::PrivacyRules::Rules(tl::types::account::PrivacyRules {
            rules: vec![R::PrivacyValueAllowContacts],
            chats: Vec::new(),
            users: Vec::new(),
        });
        assert_eq!(
            parse_privacy_rules(PrivacyKeyKind::Photo, &raw),
            Some(PrivacySetting {
                key: PrivacyKeyKind::Photo,
                rule: PrivacyRuleKind::Contacts,
            })
        );

        let get = get_privacy_request(PrivacyKeyKind::Online);
        assert_eq!(get.key, tl::enums::InputPrivacyKey::StatusTimestamp);
        let set = set_privacy_request(PrivacyKeyKind::Calls, PrivacyRuleKind::Nobody);
        assert_eq!(set.key, tl::enums::InputPrivacyKey::PhoneCall);
        assert_eq!(
            set.rules,
            vec![tl::enums::InputPrivacyRule::InputPrivacyValueDisallowAll]
        );
    }

    fn authorization(hash: i64, current: bool, date_active: i32) -> tl::enums::Authorization {
        tl::enums::Authorization::Authorization(tl::types::Authorization {
            current,
            official_app: true,
            password_pending: false,
            encrypted_requests_disabled: false,
            call_requests_disabled: false,
            unconfirmed: false,
            hash,
            device_model: "Desktop".into(),
            platform: "Linux".into(),
            system_version: "6.1".into(),
            api_id: 1,
            app_name: "Telegram Desktop".into(),
            app_version: "5.0".into(),
            date_created: 100,
            date_active,
            ip: "203.0.113.7".into(),
            country: "Brazil".into(),
            region: "SC".into(),
        })
    }

    #[test]
    fn sessoes_parse_ordem_e_hash() {
        let raw = tl::enums::account::Authorizations::Authorizations(
            tl::types::account::Authorizations {
                authorization_ttl_days: 180,
                authorizations: vec![
                    authorization(10, false, 500),
                    authorization(-20, true, 100),
                    authorization(30, false, 900),
                ],
            },
        );
        let sessions = parse_authorizations(&raw);
        let hashes: Vec<&str> = sessions.iter().map(|s| s.hash.as_str()).collect();
        assert_eq!(hashes, ["-20", "30", "10"]); // atual primeiro, depois recentes
        assert!(sessions[0].current);
        assert_eq!(sessions[0].device, "Desktop");
        assert_eq!(sessions[0].date_active, 100);
        assert_eq!(sessions[0].label(), "Telegram Desktop — Desktop (Linux)");

        assert_eq!(parse_session_hash(" -20 "), Some(-20));
        assert_eq!(parse_session_hash("abc"), None);
        assert_eq!(parse_session_hash(""), None);
        let reset = reset_authorization_request_str("30").expect("hash válido");
        assert_eq!(reset.hash, 30);
        assert!(reset_authorization_request_str("x").is_none());
        let _ = get_authorizations_request();
    }

    #[test]
    fn bloquear_e_desbloquear_builders() {
        let peer = input_peer_user(42, 7);
        let block = block_request(peer.clone());
        assert!(!block.my_stories_from);
        assert_eq!(block.id, peer);
        let unblock = unblock_request(peer.clone());
        assert!(!unblock.my_stories_from);
        assert_eq!(unblock.id, peer);
        assert!(block_request_ex(peer, true).my_stories_from);
    }

    #[test]
    fn traducao_lang_builder_e_parse() {
        assert_eq!(normalize_lang(" PT "), Some("pt".into()));
        assert_eq!(normalize_lang("pt_BR"), Some("pt-br".into()));
        assert_eq!(normalize_lang("en-US"), Some("en-us".into()));
        assert_eq!(normalize_lang(""), None);
        assert_eq!(normalize_lang("português"), None);
        assert_eq!(normalize_lang("p1"), None);
        assert_eq!(normalize_lang("pt-br-x"), None);

        let req = translate_text_request("olá", "EN").expect("válido");
        assert_eq!(req.to_lang, "en");
        assert!(req.peer.is_none() && req.id.is_none());
        assert_eq!(req.text.as_ref().map(Vec::len), Some(1));
        assert!(translate_text_request("  ", "en").is_none());
        assert!(translate_text_request("olá", "xx1").is_none());

        let multi =
            translate_texts_request(&["a".into(), " ".into(), "b".into()], "pt").expect("válido");
        assert_eq!(multi.text.as_ref().map(Vec::len), Some(2));

        let by_id =
            translate_message_request(input_peer_user(1, 2), &[10, 11], "es").expect("válido");
        assert_eq!(by_id.id, Some(vec![10, 11]));
        assert!(by_id.text.is_none());
        assert!(translate_message_request(input_peer_user(1, 2), &[], "es").is_none());

        let raw = tl::enums::messages::TranslatedText::TranslateResult(
            tl::types::messages::TranslateResult {
                result: vec![text_with_entities("hello"), text_with_entities("world")],
            },
        );
        assert_eq!(parse_translated_text(&raw), ["hello", "world"]);
        assert_eq!(parse_translated_first(&raw), Some("hello".into()));
    }

    #[test]
    fn criar_canal_grupo_e_titulo() {
        assert_eq!(validate_title("  Meu canal "), Some("Meu canal".into()));
        assert_eq!(validate_title("   "), None);
        assert_eq!(validate_title(&"a".repeat(MAX_TITLE_CHARS + 1)), None);
        assert!(validate_title(&"á".repeat(MAX_TITLE_CHARS)).is_some());

        let channel = create_broadcast_channel_request("Avisos", "desc").expect("válido");
        assert!(channel.broadcast && !channel.megagroup && !channel.forum);
        assert_eq!(channel.title, "Avisos");
        assert_eq!(channel.about, "desc");

        let group = create_megagroup_request("Turma", "").expect("válido");
        assert!(group.megagroup && !group.broadcast);
        assert!(create_channel_request("", "", false).is_none());
        assert!(create_channel_request("Ok", &"a".repeat(MAX_ABOUT_CHARS + 1), false).is_none());

        let chat = create_chat_request("Família", vec![input_user(1, 10), input_user(1, 10)])
            .expect("válido");
        assert_eq!(chat.users.len(), 1); // duplicado removido
        assert!(create_chat_request("Família", Vec::new()).is_none());
        assert!(!NewChatKind::Megagroup.label().is_empty());
    }

    #[test]
    fn membros_parse_papeis_e_fallback() {
        let raw = tl::enums::channels::ChannelParticipants::Participants(
            tl::types::channels::ChannelParticipants {
                count: 4,
                participants: vec![
                    tl::enums::ChannelParticipant::Creator(tl::types::ChannelParticipantCreator {
                        user_id: 1,
                        admin_rights: AdminRights::full().to_tl(),
                        rank: Some("chefão".into()),
                    }),
                    tl::enums::ChannelParticipant::Admin(tl::types::ChannelParticipantAdmin {
                        can_edit: true,
                        is_self: true,
                        user_id: 2,
                        inviter_id: Some(1),
                        promoted_by: 1,
                        date: 100,
                        admin_rights: AdminRights::none().to_tl(),
                        rank: None,
                    }),
                    tl::enums::ChannelParticipant::ParticipantSelf(
                        tl::types::ChannelParticipantSelf {
                            via_request: false,
                            user_id: 3,
                            inviter_id: 1,
                            date: 100,
                            subscription_until_date: None,
                            rank: Some("  ".into()),
                        },
                    ),
                    tl::enums::ChannelParticipant::Banned(tl::types::ChannelParticipantBanned {
                        left: false,
                        peer: tl::enums::Peer::User(tl::types::PeerUser { user_id: 4 }),
                        kicked_by: 1,
                        date: 100,
                        banned_rights: banned_rights(true, 0),
                        rank: None,
                    }),
                ],
                chats: Vec::new(),
                users: Vec::new(), // sem users: nome cai no fallback
            },
        );
        let page = parse_channel_participants(&raw).expect("página");
        assert_eq!(page.count, 4);
        assert_eq!(page.members[0].role, MemberRole::Creator);
        assert_eq!(page.members[0].rank.as_deref(), Some("chefão"));
        assert_eq!(page.members[1].role, MemberRole::Admin);
        assert!(page.members[1].is_self);
        assert_eq!(page.members[2].role, MemberRole::Member);
        assert!(page.members[2].is_self);
        assert_eq!(page.members[2].rank, None); // rank em branco some
        assert_eq!(page.members[3].role, MemberRole::Banned);
        assert_eq!(page.members[3].user_id, 4);
        assert_eq!(page.members[0].name, "Usuário 1");
        assert!(MemberRole::Creator.is_admin() && !MemberRole::Member.is_admin());

        assert!(
            parse_channel_participants(&tl::enums::channels::ChannelParticipants::NotModified)
                .is_none()
        );
    }

    #[test]
    fn admin_builders_e_clamps() {
        let channel = input_channel(100, 5);
        let page_req = get_participants_request(
            channel.clone(),
            ParticipantFilter::Search,
            " ana ",
            -3,
            9999,
        );
        assert_eq!(page_req.offset, 0);
        assert_eq!(page_req.limit, 200);
        assert_eq!(page_req.hash, 0);
        match page_req.filter {
            tl::enums::ChannelParticipantsFilter::ChannelParticipantsSearch(s) => {
                assert_eq!(s.q, "ana")
            }
            other => panic!("filtro inesperado: {other:?}"),
        }
        let admins = get_participants_request(channel.clone(), ParticipantFilter::Admins, "", 0, 0);
        assert_eq!(admins.limit, 1);

        assert!(AdminRights::none().is_none());
        assert!(!AdminRights::full().is_none());
        let promote = edit_admin_request(
            channel.clone(),
            input_user(2, 20),
            AdminRights::full(),
            Some(" mod "),
        );
        assert_eq!(promote.rank.as_deref(), Some("mod"));
        match promote.admin_rights {
            tl::enums::ChatAdminRights::Rights(r) => {
                assert!(r.ban_users && r.add_admins && !r.anonymous)
            }
        }
        let demote = demote_admin_request(channel.clone(), input_user(2, 20));
        assert_eq!(demote.rank, None);
        match demote.admin_rights {
            tl::enums::ChatAdminRights::Rights(r) => assert!(!r.ban_users && !r.change_info),
        }

        let peer = input_peer_user(9, 90);
        let ban = ban_request(channel.clone(), peer.clone(), 0);
        match ban.banned_rights {
            tl::enums::ChatBannedRights::Rights(r) => {
                assert!(r.view_messages);
                assert_eq!(r.until_date, 0);
            }
        }
        let [kick_ban, kick_unban] = kick_requests(channel.clone(), peer.clone());
        match kick_ban.banned_rights {
            tl::enums::ChatBannedRights::Rights(r) => assert!(r.view_messages),
        }
        match kick_unban.banned_rights {
            tl::enums::ChatBannedRights::Rights(r) => assert!(!r.view_messages),
        }
        let unban = unban_request(channel.clone(), peer);
        match unban.banned_rights {
            tl::enums::ChatBannedRights::Rights(r) => assert!(!r.view_messages),
        }

        let invite = invite_to_channel_request(
            channel.clone(),
            vec![input_user(1, 10), input_user(2, 20), input_user(1, 10)],
        )
        .expect("válido");
        assert_eq!(invite.users.len(), 2);
        assert!(invite_to_channel_request(channel, Vec::new()).is_none());
    }

    #[test]
    fn modelos_serde_roundtrip_e_json_antigo() {
        let setting = PrivacySetting {
            key: PrivacyKeyKind::Groups,
            rule: PrivacyRuleKind::Contacts,
        };
        let json = serde_json::to_string(&setting).expect("serializa");
        assert_eq!(
            serde_json::from_str::<PrivacySetting>(&json).expect("desserializa"),
            setting
        );

        // JSON gravado antes dos campos extras continua legível.
        let antiga = r#"{"hash":"30","device":"Desktop","platform":"Linux",
            "app_name":"Telegram Desktop","ip":"203.0.113.7","country":"Brazil",
            "date_created":100,"date_active":900,"current":false}"#;
        let session: SessionItem = serde_json::from_str(antiga).expect("json antigo");
        assert!(!session.official_app && session.region.is_empty());

        let membro_antigo = r#"{"user_id":1,"name":"Ana","role":"Admin"}"#;
        let member: MemberItem = serde_json::from_str(membro_antigo).expect("json antigo");
        assert_eq!(member.username, None);
        assert!(!member.is_self);

        let rights: AdminRights =
            serde_json::from_str(r#"{"ban_users":true}"#).expect("json parcial");
        assert!(rights.ban_users && !rights.add_admins);
    }

    #[test]
    fn permissoes_finas_roundtrip_tl() {
        let mut rights = AdminRights::none();
        rights.ban_users = true;
        rights.manage_topics = true;
        assert_eq!(rights.count(), 2);
        assert_eq!(AdminRights::from_tl(&rights.to_tl()), rights);
        assert_eq!(
            AdminRights::from_tl(&AdminRights::full().to_tl()),
            AdminRights::full()
        );

        let mut banned = BannedRights::mute();
        assert!(!banned.view_messages && banned.send_messages && banned.send_plain);
        banned.embed_links = true;
        assert_eq!(BannedRights::from_tl(&banned.to_tl(123)), banned);
        assert_eq!(BannedRights::until_from_tl(&banned.to_tl(123)), 123);
        assert!(BannedRights::ban().view_messages);
        assert!(BannedRights::none().is_none());

        let channel = input_channel(5, 50);
        let req = edit_banned_request(
            channel.clone(),
            input_peer_user(2, 20),
            banned,
            1_900_000_000,
        );
        assert_eq!(BannedRights::from_tl(&req.banned_rights), banned);
        assert_eq!(
            BannedRights::until_from_tl(&req.banned_rights),
            1_900_000_000
        );

        // Permissões padrão: view_messages é forçado desligado.
        let def =
            edit_default_banned_rights_request(tl::enums::InputPeer::PeerSelf, BannedRights::ban());
        assert!(!BannedRights::from_tl(&def.banned_rights).view_messages);
    }

    #[test]
    fn links_de_convite_builders_e_parse() {
        let now = 1_800_000_000;
        let peer = tl::enums::InputPeer::PeerSelf;
        let draft = InviteLinkDraft {
            title: Some("  campanha  ".into()),
            expire_date: Some(now + 86_400),
            usage_limit: Some(50),
            request_needed: true,
        };
        let req = export_chat_invite_request(peer.clone(), &draft, now).expect("cria");
        assert_eq!(req.title.as_deref(), Some("campanha"));
        assert_eq!(req.expire_date, Some((now + 86_400) as i32));
        assert_eq!(req.usage_limit, Some(50));
        assert!(req.request_needed && !req.legacy_revoke_permanent);

        // Validações locais.
        assert!(matches!(
            export_chat_invite_request(
                peer.clone(),
                &InviteLinkDraft {
                    expire_date: Some(now - 1),
                    ..Default::default()
                },
                now
            ),
            Err(InviteLinkError::ExpireInPast { .. })
        ));
        assert!(matches!(
            export_chat_invite_request(
                peer.clone(),
                &InviteLinkDraft {
                    usage_limit: Some(0),
                    ..Default::default()
                },
                now
            ),
            Err(InviteLinkError::UsageLimitOutOfRange(0))
        ));
        assert!(matches!(
            export_chat_invite_request(
                peer.clone(),
                &InviteLinkDraft {
                    title: Some("x".repeat(33)),
                    ..Default::default()
                },
                now
            ),
            Err(InviteLinkError::TitleTooLong { .. })
        ));

        let revoke = edit_exported_chat_invite_request(
            peer.clone(),
            "https://t.me/+abc",
            &InviteLinkDraft::default(),
            true,
            now,
        )
        .expect("revoga");
        assert!(revoke.revoked);
        assert_eq!(revoke.link, "https://t.me/+abc");
        assert_eq!(
            delete_exported_chat_invite_request(peer.clone(), "  ").err(),
            Some(InviteLinkError::EmptyLink)
        );
        let list =
            get_exported_chat_invites_request(peer, tl::enums::InputUser::UserSelf, false, 500);
        assert_eq!(list.limit, 100, "clamp de paginação");

        let raw = tl::enums::messages::ExportedChatInvites::Invites(
            tl::types::messages::ExportedChatInvites {
                count: 2,
                invites: vec![
                    tl::enums::ExportedChatInvite::ChatInviteExported(
                        tl::types::ChatInviteExported {
                            revoked: false,
                            permanent: true,
                            request_needed: false,
                            link: "https://t.me/+principal".into(),
                            admin_id: 7,
                            date: 100,
                            start_date: None,
                            expire_date: None,
                            usage_limit: None,
                            usage: Some(12),
                            requested: None,
                            subscription_expired: None,
                            title: None,
                            subscription_pricing: None,
                        },
                    ),
                    tl::enums::ExportedChatInvite::ChatInvitePublicJoinRequests,
                ],
                users: Vec::new(),
            },
        );
        let items = parse_exported_chat_invites(&raw);
        assert_eq!(items.len(), 1, "marcador sem link fora");
        assert!(items[0].permanent);
        assert_eq!(items[0].usage, 12);
        assert_eq!(items[0].admin_id, 7);
    }
}

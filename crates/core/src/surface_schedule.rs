//! Mensagens agendadas e envio silencioso, via TL cru do grammers.
//!
//! O grammers 0.12 não expõe agendamento/silencioso na API de alto
//! nível, então aqui ficam só os builders das funções TL e o parse
//! da resposta — quem invoca (`client.invoke(&builder)`) é o
//! serviço, com o `PeerRef` que ele já resolve. Nenhuma função
//! daqui faz rede, lê relógio ou gera `random_id`: `now_unix` e
//! `random_id` entram por parâmetro, o que mantém tudo testável
//! como função pura.
//!
//! Limites do Telegram (validação local, o servidor é a autoridade):
//! - `schedule_date` a menos de 10s no futuro **não agenda**: o
//!   servidor envia na hora (documentado em core.telegram.org/api/
//!   scheduled-messages). Por isso o mínimo aqui é 10s — agendar
//!   para "daqui a 5s" viraria envio imediato sem aviso.
//! - O máximo não é publicado oficialmente; os clientes oferecem
//!   até ~365 dias e o servidor recusa além disso com
//!   `SCHEDULE_DATE_TOO_LATE`. Usamos 365 dias como teto local.
//! - Fila por chat também tem teto no servidor (`SCHEDULE_TOO_MUCH`,
//!   observado ~100/chat); não dá para validar localmente sem
//!   consultar a fila, então só fica a constante de referência.
//!
//! Este módulo não é declarado em `lib.rs` ainda; a integração é
//! `pub mod surface_schedule;` (e, se quiser, reexportar os tipos).

use grammers_client::tl;
use serde::{Deserialize, Serialize};

/// Antecedência mínima para agendar de verdade (abaixo disso o
/// servidor envia imediatamente em vez de enfileirar).
pub const MIN_SCHEDULE_LEAD_SECS: i64 = 10;
/// Antecedência máxima aceita localmente (~1 ano; teto observado
/// nos clientes oficiais, erro do servidor: `SCHEDULE_DATE_TOO_LATE`).
pub const MAX_SCHEDULE_LEAD_SECS: i64 = 365 * 24 * 60 * 60;
/// Teto de caracteres de uma mensagem de texto do Telegram.
pub const MAX_TEXT_CHARS: usize = 4096;
/// Referência do teto de agendadas por chat (não publicado
/// oficialmente; erro do servidor: `SCHEDULE_TOO_MUCH`).
pub const MAX_SCHEDULED_PER_CHAT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    /// Texto vazio (ou só espaços) não é mensagem.
    EmptyText,
    TextTooLong {
        chars: usize,
        max: usize,
    },
    /// `random_id` zero quebra a deduplicação do servidor.
    ZeroRandomId,
    /// Data no passado ou a menos de [`MIN_SCHEDULE_LEAD_SECS`]:
    /// o servidor enviaria na hora em vez de agendar.
    DateTooSoon {
        date_unix: i64,
        now_unix: i64,
    },
    /// Data além de [`MAX_SCHEDULE_LEAD_SECS`] no futuro.
    DateTooLate {
        date_unix: i64,
        now_unix: i64,
    },
    /// Data fora do `int` de 32 bits que o TL usa.
    DateOutOfRange {
        date_unix: i64,
    },
    /// Lista de ids vazia para apagar/enviar agendadas.
    EmptyIds,
    /// Id de mensagem agendada deve ser positivo.
    InvalidId(i32),
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyText => write!(f, "mensagem vazia"),
            Self::TextTooLong { chars, max } => {
                write!(f, "mensagem com {chars} caracteres (máximo {max})")
            }
            Self::ZeroRandomId => write!(f, "random_id não pode ser zero"),
            Self::DateTooSoon { .. } => write!(
                f,
                "data de agendamento muito próxima: precisa ser pelo menos \
                 {MIN_SCHEDULE_LEAD_SECS}s no futuro, senão o Telegram envia na hora"
            ),
            Self::DateTooLate { .. } => {
                write!(f, "data de agendamento distante demais (máximo ~365 dias)")
            }
            Self::DateOutOfRange { date_unix } => {
                write!(
                    f,
                    "data de agendamento fora do intervalo suportado: {date_unix}"
                )
            }
            Self::EmptyIds => write!(f, "nenhuma mensagem agendada selecionada"),
            Self::InvalidId(id) => write!(f, "id de mensagem agendada inválido: {id}"),
        }
    }
}

impl std::error::Error for ScheduleError {}

/// Valida uma data de agendamento e devolve o `schedule_date`
/// pronto para o TL (`int` Unix). Pura: `now_unix` vem de fora.
pub fn validate_schedule_date(now_unix: i64, date_unix: i64) -> Result<i32, ScheduleError> {
    let lead = date_unix
        .checked_sub(now_unix)
        .ok_or(ScheduleError::DateOutOfRange { date_unix })?;
    if lead < MIN_SCHEDULE_LEAD_SECS {
        return Err(ScheduleError::DateTooSoon {
            date_unix,
            now_unix,
        });
    }
    if lead > MAX_SCHEDULE_LEAD_SECS {
        return Err(ScheduleError::DateTooLate {
            date_unix,
            now_unix,
        });
    }
    i32::try_from(date_unix).map_err(|_| ScheduleError::DateOutOfRange { date_unix })
}

/// Opções de um envio de texto: silencioso e/ou agendado (os dois
/// combinam — agendada silenciosa não notifica ao disparar).
/// `reply_to`/`entities` são repasse opcional para quem já monta
/// esses tipos no serviço; o padrão é `None`.
#[derive(Clone, Debug, Default)]
pub struct SendOptions {
    /// `silent`: entrega sem som/notificação (flags.5 do TL).
    pub silent: bool,
    /// Unix seconds do disparo; `None` envia agora. Validado por
    /// [`validate_schedule_date`] no builder.
    pub schedule_date: Option<i64>,
    /// `no_webpage`: não gerar preview de link.
    pub no_webpage: bool,
    /// `clear_draft`: limpar o rascunho do chat ao enviar.
    pub clear_draft: bool,
    pub reply_to: Option<tl::enums::InputReplyTo>,
    pub entities: Option<Vec<tl::enums::MessageEntity>>,
}

impl SendOptions {
    /// Envio imediato silencioso.
    pub fn silent() -> Self {
        Self {
            silent: true,
            ..Self::default()
        }
    }

    /// Envio agendado para `date_unix` (Unix seconds).
    pub fn scheduled(date_unix: i64) -> Self {
        Self {
            schedule_date: Some(date_unix),
            ..Self::default()
        }
    }

    /// Envio agendado e silencioso.
    pub fn scheduled_silent(date_unix: i64) -> Self {
        Self {
            silent: true,
            schedule_date: Some(date_unix),
            ..Self::default()
        }
    }
}

/// Monta `messages.sendMessage` com `silent`/`schedule_date`.
/// Retorna `Updates` ao invocar; para agendada, o update traz a
/// mensagem já na fila (id próprio da fila, `date` = disparo).
///
/// Não define `schedule_repeat_period` (repetição de agendadas é
/// recurso separado, Premium) nem `send_as`/`effect`/etc.
pub fn build_send_message(
    peer: tl::enums::InputPeer,
    text: &str,
    random_id: i64,
    options: &SendOptions,
    now_unix: i64,
) -> Result<tl::functions::messages::SendMessage, ScheduleError> {
    if text.trim().is_empty() {
        return Err(ScheduleError::EmptyText);
    }
    let chars = text.chars().count();
    if chars > MAX_TEXT_CHARS {
        return Err(ScheduleError::TextTooLong {
            chars,
            max: MAX_TEXT_CHARS,
        });
    }
    if random_id == 0 {
        return Err(ScheduleError::ZeroRandomId);
    }
    let schedule_date = match options.schedule_date {
        Some(date) => Some(validate_schedule_date(now_unix, date)?),
        None => None,
    };
    Ok(tl::functions::messages::SendMessage {
        no_webpage: options.no_webpage,
        silent: options.silent,
        background: false,
        clear_draft: options.clear_draft,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer,
        reply_to: options.reply_to.clone(),
        message: text.to_string(),
        random_id,
        reply_markup: None,
        entities: options.entities.clone(),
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

/// Monta `messages.getScheduledHistory`: a fila de agendadas do
/// chat. `hash: 0` = sem cache, sempre a lista completa (a fila é
/// pequena, teto ~100). A resposta é `messages.Messages` — nesta
/// layer não existe um tipo `messages.ScheduledMessages` separado;
/// ver [`parse_scheduled_messages`].
pub fn build_get_scheduled_history(
    peer: tl::enums::InputPeer,
) -> tl::functions::messages::GetScheduledHistory {
    tl::functions::messages::GetScheduledHistory { peer, hash: 0 }
}

fn validate_ids(ids: &[i32]) -> Result<Vec<i32>, ScheduleError> {
    if ids.is_empty() {
        return Err(ScheduleError::EmptyIds);
    }
    let mut unique: Vec<i32> = Vec::with_capacity(ids.len());
    for &id in ids {
        if id <= 0 {
            return Err(ScheduleError::InvalidId(id));
        }
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    Ok(unique)
}

/// Monta `messages.deleteScheduledMessages`: cancela agendadas da
/// fila do chat pelos ids da fila (os de [`ScheduledItem::id`],
/// que não são ids do histórico normal). Ids duplicados são
/// removidos mantendo a ordem.
pub fn build_delete_scheduled_messages(
    peer: tl::enums::InputPeer,
    ids: &[i32],
) -> Result<tl::functions::messages::DeleteScheduledMessages, ScheduleError> {
    Ok(tl::functions::messages::DeleteScheduledMessages {
        peer,
        id: validate_ids(ids)?,
    })
}

/// Monta `messages.sendScheduledMessages`: dispara agora as
/// agendadas selecionadas ("enviar agora" da fila). Bônus além do
/// pedido, mesma forma do delete.
pub fn build_send_scheduled_messages(
    peer: tl::enums::InputPeer,
    ids: &[i32],
) -> Result<tl::functions::messages::SendScheduledMessages, ScheduleError> {
    Ok(tl::functions::messages::SendScheduledMessages {
        peer,
        id: validate_ids(ids)?,
    })
}

/// Uma mensagem na fila de agendadas, pronta para a UI.
/// `date` é o Unix seconds do disparo programado.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledItem {
    pub id: i32,
    pub text: String,
    pub date: i64,
    pub silent: bool,
    /// Agendada de mídia (foto/documento/...) — texto pode ser a
    /// legenda ou vazio. Editar mídia agendada é outro caminho.
    #[serde(default)]
    pub has_media: bool,
}

/// Converte uma `Message` TL da fila em [`ScheduledItem`].
/// `MessageEmpty` (buraco na fila) vira `None`; mensagem de
/// serviço entra com texto vazio para o id continuar visível/
/// apagável na UI em vez de sumir silenciosamente.
pub fn scheduled_item(message: &tl::enums::Message) -> Option<ScheduledItem> {
    match message {
        tl::enums::Message::Message(m) => Some(ScheduledItem {
            id: m.id,
            text: m.message.clone(),
            date: i64::from(m.date),
            silent: m.silent,
            has_media: m.media.is_some(),
        }),
        tl::enums::Message::Service(m) => Some(ScheduledItem {
            id: m.id,
            text: String::new(),
            date: i64::from(m.date),
            silent: m.silent,
            has_media: false,
        }),
        tl::enums::Message::Empty(_) => None,
    }
}

/// Parse da lista crua de mensagens da fila, ordenada por data de
/// disparo (desempate por id) — a ordem em que vão sair.
pub fn parse_scheduled_items(messages: &[tl::enums::Message]) -> Vec<ScheduledItem> {
    let mut items: Vec<ScheduledItem> = messages.iter().filter_map(scheduled_item).collect();
    items.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
    items
}

/// Parse da resposta de `messages.getScheduledHistory`
/// (`messages.Messages`). Todas as variantes com lista são
/// tratadas; `NotModified` (só viria com `hash != 0`, que não
/// usamos) vira lista vazia.
pub fn parse_scheduled_messages(response: &tl::enums::messages::Messages) -> Vec<ScheduledItem> {
    match response {
        tl::enums::messages::Messages::Messages(m) => parse_scheduled_items(&m.messages),
        tl::enums::messages::Messages::Slice(m) => parse_scheduled_items(&m.messages),
        tl::enums::messages::Messages::ChannelMessages(m) => parse_scheduled_items(&m.messages),
        tl::enums::messages::Messages::NotModified(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// Calendário de agendamento (grade de mês estilo Telegram)
// ---------------------------------------------------------------------
//
// Matemática civil pura (algoritmo days-from-civil de Hinnant), sem
// crate de data no core: a UI passa o offset local em segundos
// (jiff na borda) e tudo aqui é testável sem relógio.

/// Data civil (ano/mês/dia) + hora/minuto escolhidos no calendário.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleSelection {
    pub year: i32,
    /// 1..=12
    pub month: u32,
    /// 1..=31
    pub day: u32,
    /// 0..=23
    pub hour: u32,
    /// 0..=59
    pub minute: u32,
}

/// Dias desde 1970-01-01 p/ uma data civil (pode ser negativo).
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverso de [`days_from_civil`]: (ano, mês, dia).
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + i64::from(month <= 2)) as i32, month, day)
}

/// Dias no mês (ano bissexto incluído). Mês fora de 1..=12 = 0.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Dia da semana: 0=segunda .. 6=domingo (grade do Telegram BR).
pub fn weekday_monday_first(year: i32, month: u32, day: u32) -> u32 {
    // 1970-01-01 foi quinta-feira (=3 com segunda=0).
    (days_from_civil(year, month, day) + 3).rem_euclid(7) as u32
}

/// Grade de 6 semanas × 7 dias do mês: `Some(dia)` ou `None`
/// (célula vazia antes/depois). Segunda primeiro.
pub fn month_grid(year: i32, month: u32) -> [Option<u32>; 42] {
    let mut grid = [None; 42];
    let first = weekday_monday_first(year, month, 1) as usize;
    for day in 1..=days_in_month(year, month) {
        if let Some(cell) = grid.get_mut(first + day as usize - 1) {
            *cell = Some(day);
        }
    }
    grid
}

/// Mês anterior/seguinte com virada de ano: (ano, mês).
pub fn shift_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total = i64::from(year) * 12 + i64::from(month) - 1 + i64::from(delta);
    (
        total.div_euclid(12) as i32,
        (total.rem_euclid(12) + 1) as u32,
    )
}

impl ScheduleSelection {
    /// Seleção a partir de um instante Unix no fuso `offset_secs`
    /// (segundos a leste de UTC; ex.: -3h = -10800).
    pub fn from_unix(unix: i64, offset_secs: i64) -> Self {
        let local = unix + offset_secs;
        let days = local.div_euclid(86_400);
        let secs = local.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        ScheduleSelection {
            year,
            month,
            day,
            hour: (secs / 3600) as u32,
            minute: ((secs % 3600) / 60) as u32,
        }
    }

    /// Unix seconds da seleção no fuso `offset_secs`.
    pub fn to_unix(self, offset_secs: i64) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            - offset_secs
    }

    /// Data civil existe e hora/minuto estão no intervalo.
    pub fn is_valid(self) -> bool {
        (1..=12).contains(&self.month)
            && self.day >= 1
            && self.day <= days_in_month(self.year, self.month)
            && self.hour < 24
            && self.minute < 60
    }

    /// Atalho "hoje": mesma hora escolhida, data de hoje (local).
    pub fn shortcut_today(now_unix: i64, offset_secs: i64, hour: u32, minute: u32) -> Self {
        let today = Self::from_unix(now_unix, offset_secs);
        ScheduleSelection {
            hour: hour.min(23),
            minute: minute.min(59),
            ..today
        }
    }

    /// Atalho "amanhã": mesma hora escolhida, data de amanhã.
    pub fn shortcut_tomorrow(now_unix: i64, offset_secs: i64, hour: u32, minute: u32) -> Self {
        let tomorrow = Self::from_unix(now_unix + 86_400, offset_secs);
        ScheduleSelection {
            hour: hour.min(23),
            minute: minute.min(59),
            ..tomorrow
        }
    }

    /// Valida p/ agendar: data válida + janela do servidor
    /// ([`validate_schedule_date`]). Devolve o Unix do disparo.
    pub fn validate(self, now_unix: i64, offset_secs: i64) -> Result<i64, ScheduleError> {
        if !self.is_valid() {
            return Err(ScheduleError::DateOutOfRange {
                date_unix: self.to_unix(offset_secs),
            });
        }
        let unix = self.to_unix(offset_secs);
        validate_schedule_date(now_unix, unix)?;
        Ok(unix)
    }
}

/// Nome do mês em português (1..=12; fora disso, vazio).
pub fn month_name_pt(month: u32) -> &'static str {
    match month {
        1 => "janeiro",
        2 => "fevereiro",
        3 => "março",
        4 => "abril",
        5 => "maio",
        6 => "junho",
        7 => "julho",
        8 => "agosto",
        9 => "setembro",
        10 => "outubro",
        11 => "novembro",
        12 => "dezembro",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn peer() -> tl::enums::InputPeer {
        tl::types::InputPeerUser {
            user_id: 7,
            access_hash: 42,
        }
        .into()
    }

    #[test]
    fn valida_data_futura_nos_limites() {
        // Passado e "quase agora" não agendam (servidor enviaria já).
        assert!(matches!(
            validate_schedule_date(NOW, NOW - 1),
            Err(ScheduleError::DateTooSoon { .. })
        ));
        assert!(matches!(
            validate_schedule_date(NOW, NOW + MIN_SCHEDULE_LEAD_SECS - 1),
            Err(ScheduleError::DateTooSoon { .. })
        ));
        // Exatamente o mínimo agenda.
        assert_eq!(
            validate_schedule_date(NOW, NOW + MIN_SCHEDULE_LEAD_SECS),
            Ok((NOW + MIN_SCHEDULE_LEAD_SECS) as i32)
        );
        // Exatamente o máximo agenda; um segundo além, não.
        assert!(validate_schedule_date(NOW, NOW + MAX_SCHEDULE_LEAD_SECS).is_ok());
        assert!(matches!(
            validate_schedule_date(NOW, NOW + MAX_SCHEDULE_LEAD_SECS + 1),
            Err(ScheduleError::DateTooLate { .. })
        ));
        // Overflow de i64 não vira panic nem data maluca.
        assert!(matches!(
            validate_schedule_date(NOW, i64::MAX),
            Err(ScheduleError::DateTooLate { .. }) | Err(ScheduleError::DateOutOfRange { .. })
        ));
        assert!(matches!(
            validate_schedule_date(i64::MIN, NOW),
            Err(ScheduleError::DateOutOfRange { .. })
        ));
    }

    #[test]
    fn builder_agendado_e_silencioso() {
        let date = NOW + 3600;
        let req = build_send_message(
            peer(),
            "lembrete",
            12345,
            &SendOptions::scheduled_silent(date),
            NOW,
        )
        .expect("monta");
        assert!(req.silent);
        assert_eq!(req.schedule_date, Some(date as i32));
        assert_eq!(req.message, "lembrete");
        assert_eq!(req.random_id, 12345);
        assert!(req.reply_to.is_none());
        assert!(req.schedule_repeat_period.is_none());
    }

    #[test]
    fn builder_silencioso_imediato_sem_data() {
        let req =
            build_send_message(peer(), "psiu", 999, &SendOptions::silent(), NOW).expect("monta");
        assert!(req.silent);
        assert_eq!(req.schedule_date, None);
    }

    #[test]
    fn builder_rejeita_texto_e_random_id_invalidos() {
        let opts = SendOptions::scheduled(NOW + 3600);
        assert_eq!(
            build_send_message(peer(), "   ", 1, &opts, NOW).err(),
            Some(ScheduleError::EmptyText)
        );
        assert_eq!(
            build_send_message(peer(), "oi", 0, &opts, NOW).err(),
            Some(ScheduleError::ZeroRandomId)
        );
        let long = "a".repeat(MAX_TEXT_CHARS + 1);
        assert!(matches!(
            build_send_message(peer(), &long, 1, &opts, NOW),
            Err(ScheduleError::TextTooLong { .. })
        ));
        // Data inválida é barrada no builder, não só no validador.
        assert!(matches!(
            build_send_message(peer(), "oi", 1, &SendOptions::scheduled(NOW + 5), NOW),
            Err(ScheduleError::DateTooSoon { .. })
        ));
    }

    #[test]
    fn builders_de_fila() {
        let history = build_get_scheduled_history(peer());
        assert_eq!(history.hash, 0);

        let delete = build_delete_scheduled_messages(peer(), &[3, 1, 3]).expect("delete");
        assert_eq!(delete.id, vec![3, 1], "dedup mantendo ordem");

        let send_now = build_send_scheduled_messages(peer(), &[9]).expect("send now");
        assert_eq!(send_now.id, vec![9]);

        assert_eq!(
            build_delete_scheduled_messages(peer(), &[]).err(),
            Some(ScheduleError::EmptyIds)
        );
        assert_eq!(
            build_delete_scheduled_messages(peer(), &[0]).err(),
            Some(ScheduleError::InvalidId(0))
        );
        assert_eq!(
            build_send_scheduled_messages(peer(), &[-2]).err(),
            Some(ScheduleError::InvalidId(-2))
        );
    }

    fn tl_message(id: i32, text: &str, date: i32, silent: bool) -> tl::enums::Message {
        tl::types::Message {
            out: true,
            mentioned: false,
            media_unread: false,
            silent,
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
            from_id: None,
            from_boosts_applied: None,
            from_rank: None,
            peer_id: tl::types::PeerUser { user_id: 7 }.into(),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to: None,
            date,
            message: text.to_string(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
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
        }
        .into()
    }

    #[test]
    fn parse_ordena_e_ignora_vazias() {
        let messages = vec![
            tl_message(2, "depois", (NOW + 7200) as i32, false),
            tl::types::MessageEmpty {
                id: 99,
                peer_id: None,
            }
            .into(),
            tl_message(1, "antes", (NOW + 3600) as i32, true),
        ];
        let items = parse_scheduled_items(&messages);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, 1);
        assert_eq!(items[0].text, "antes");
        assert_eq!(items[0].date, NOW + 3600);
        assert!(items[0].silent);
        assert!(!items[0].has_media);
        assert_eq!(items[1].id, 2);
    }

    #[test]
    fn parse_resposta_get_scheduled_history() {
        let response: tl::enums::messages::Messages = tl::types::messages::Messages {
            messages: vec![tl_message(5, "oi", (NOW + 60) as i32, false)],
            topics: Vec::new(),
            chats: Vec::new(),
            users: Vec::new(),
        }
        .into();
        let items = parse_scheduled_messages(&response);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "oi");

        let channel: tl::enums::messages::Messages = tl::types::messages::ChannelMessages {
            inexact: false,
            pts: 1,
            count: 1,
            offset_id_offset: None,
            messages: vec![tl_message(6, "canal", (NOW + 120) as i32, true)],
            topics: Vec::new(),
            chats: Vec::new(),
            users: Vec::new(),
        }
        .into();
        let items = parse_scheduled_messages(&channel);
        assert_eq!(items.len(), 1);
        assert!(items[0].silent);

        let not_modified: tl::enums::messages::Messages =
            tl::types::messages::MessagesNotModified { count: 3 }.into();
        assert!(parse_scheduled_messages(&not_modified).is_empty());
    }

    #[test]
    fn calendario_civil_roundtrip_e_grade() {
        // 2026-12-25 (sexta-feira) conhecido.
        assert_eq!(weekday_monday_first(2026, 12, 25), 4);
        assert_eq!(
            civil_from_days(days_from_civil(2026, 12, 25)),
            (2026, 12, 25)
        );
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        // Dez/2026 começa numa terça (segunda=0 => 1 célula vazia).
        let grid = month_grid(2026, 12);
        assert_eq!(grid[0], None);
        assert_eq!(grid[1], Some(1));
        assert_eq!(grid[31], Some(31));
        assert_eq!(grid[32], None);
        assert_eq!(grid.iter().flatten().count(), 31);
        assert_eq!(shift_month(2026, 12, 1), (2027, 1));
        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(month_name_pt(12), "dezembro");
    }

    #[test]
    fn calendario_selecao_fuso_e_atalhos() {
        // 2026-12-25T12:00 em UTC-3 = 15:00 UTC.
        let offset = -3 * 3600;
        let sel = ScheduleSelection {
            year: 2026,
            month: 12,
            day: 25,
            hour: 12,
            minute: 0,
        };
        let unix = sel.to_unix(offset);
        assert_eq!(ScheduleSelection::from_unix(unix, offset), sel);
        assert_eq!(ScheduleSelection::from_unix(unix, 0).hour, 15);

        let now = unix; // meio-dia local
        let hoje = ScheduleSelection::shortcut_today(now, offset, 18, 30);
        assert_eq!((hoje.day, hoje.hour, hoje.minute), (25, 18, 30));
        assert!(hoje.validate(now, offset).is_ok());
        // Hoje em hora já passada não valida (não envia na hora).
        let passado = ScheduleSelection::shortcut_today(now, offset, 9, 0);
        assert!(matches!(
            passado.validate(now, offset),
            Err(ScheduleError::DateTooSoon { .. })
        ));
        let amanha = ScheduleSelection::shortcut_tomorrow(now, offset, 9, 0);
        assert_eq!(amanha.day, 26);
        assert!(amanha.validate(now, offset).is_ok());
        // Virada de ano no atalho.
        let vespera = ScheduleSelection {
            year: 2026,
            month: 12,
            day: 31,
            hour: 23,
            minute: 0,
        }
        .to_unix(offset);
        let ano_novo = ScheduleSelection::shortcut_tomorrow(vespera, offset, 8, 0);
        assert_eq!((ano_novo.year, ano_novo.month, ano_novo.day), (2027, 1, 1));
        // Data inexistente e longe demais são recusadas.
        let invalida = ScheduleSelection {
            year: 2026,
            month: 2,
            day: 30,
            hour: 10,
            minute: 0,
        };
        assert!(!invalida.is_valid());
        assert!(invalida.validate(now, offset).is_err());
        let longe = ScheduleSelection {
            year: 2028,
            month: 6,
            day: 1,
            hour: 10,
            minute: 0,
        };
        assert!(matches!(
            longe.validate(now, offset),
            Err(ScheduleError::DateTooLate { .. })
        ));
    }
}

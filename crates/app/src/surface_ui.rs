//! Painel "Mais recursos": enquetes, bots inline, tópicos, histórias,
//! comentários, privacidade, sessões, bloqueio, tradução, criar
//! grupo/canal, admin, agendar/silencioso e múltiplas contas.

use std::collections::{HashMap, HashSet};

use egui::{self, RichText};
use telegram_core::accounts::AccountProfile;
use telegram_core::model::MessageItem;
use telegram_core::surface_account::{
    AdminRights, BannedRights, InviteLinkDraft, InviteLinkItem, MemberItem, PrivacyKeyKind,
    PrivacyRuleKind, PrivacySetting, SessionItem,
};
use telegram_core::surface_polls::{
    ForumTopicItem, InlineResultsPage, PollDraft, StoriesPage, StoryItem, StoryMediaKind,
};
use telegram_core::surface_schedule::{
    month_grid, month_name_pt, shift_month, ScheduleSelection, ScheduledItem,
};
use telegram_core::{SurfaceCommand, SurfaceEvent};

use crate::sticker_webm::{decode_webm, RgbaFrame};
use crate::theme::{self, Palette};
use crate::widgets;

// Demux MP4 + H.264/AAC puros p/ histórias. Declarado aqui (não no
// main.rs) p/ não colidir com edições paralelas do coordenador.
#[path = "story_mp4.rs"]
mod story_mp4;

use story_mp4::{spawn_mp4_decode, Mp4Header, Mp4Msg};

#[derive(Default)]
pub struct SurfaceUi {
    pub open: bool,
    pub tab: usize,
    // enquete
    pub poll_question: String,
    pub poll_options: String,
    pub poll_multiple: bool,
    pub poll_quiz: bool,
    pub poll_correct: String,
    // inline
    pub inline_bot: String,
    pub inline_query: String,
    pub inline_results: Option<InlineResultsPage>,
    // tópicos/comentários
    pub topics: Vec<ForumTopicItem>,
    pub topic_messages: Vec<MessageItem>,
    /// Tópico aberto (composer dedicado aparece p/ ele).
    pub open_topic: Option<ForumTopicItem>,
    pub topic_text: String,
    pub topic_reply_to: Option<i32>,
    pub comments: Vec<MessageItem>,
    pub comment_text: String,
    pub comment_target: Option<i32>,
    // histórias
    pub stories: Option<StoriesPage>,
    pub player: Option<StoryPlayer>,
    /// Arquivos locais baixados: (peer_id, story_id, pôster) -> caminho.
    story_files: HashMap<(String, i32, bool), String>,
    story_requested: HashSet<(String, i32, bool)>,
    story_seen_sent: HashSet<(String, i32)>,
    story_textures: HashMap<String, egui::TextureHandle>,
    webm: Option<WebmPlayback>,
    mp4: Option<Mp4Playback>,
    // privacidade/sessões
    pub privacy: Vec<PrivacySetting>,
    pub sessions: Vec<SessionItem>,
    // tradução
    pub translate_lang: String,
    pub translated: String,
    // criar/admin
    pub new_title: String,
    pub new_about: String,
    pub new_members: String,
    pub members: Vec<MemberItem>,
    pub invite_username: String,
    /// Membro em edição de permissões de admin / restrições.
    pub admin_edit_user: Option<i64>,
    pub admin_edit_rights: AdminRights,
    pub admin_edit_rank: String,
    pub banned_edit_user: Option<i64>,
    pub banned_edit_rights: BannedRights,
    /// Prazo da restrição em segundos (0 = para sempre).
    pub banned_until_secs: i64,
    pub default_rights: BannedRights,
    // links de convite
    pub invite_links: Vec<InviteLinkItem>,
    pub link_title: String,
    pub link_usage_limit: String,
    pub link_expire_days: String,
    pub link_request_needed: bool,
    pub link_editing: Option<String>,
    // agendar
    pub schedule_text: String,
    pub sched_sel: Option<ScheduleSelection>,
    /// Mês em exibição no calendário (ano, mês); (0,0) = inicializar.
    pub sched_view: (i32, u32),
    pub silent: bool,
    pub scheduled: Vec<ScheduledItem>,
    // contas
    pub accounts: Vec<AccountProfile>,
    pub active_account: Option<String>,
    pub new_account_label: String,
}

pub enum SurfaceAction {
    Send(SurfaceCommand),
}

/// Estado do player de histórias (puro/testável): índice atual,
/// pausa e tempo decorrido na história atual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoryPlayer {
    pub index: usize,
    pub paused: bool,
    pub elapsed: f64,
}

/// O que o tick do player decidiu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerTick {
    Stay,
    /// Avançou p/ a próxima história.
    Next,
    /// Era a última: fechar o player.
    Close,
}

impl StoryPlayer {
    pub fn new(index: usize) -> Self {
        StoryPlayer {
            index,
            paused: false,
            elapsed: 0.0,
        }
    }

    /// Avança o relógio (se não pausado). `display_secs` é a
    /// duração da história atual; `len` o total.
    pub fn tick(&mut self, dt: f64, display_secs: f64, len: usize) -> PlayerTick {
        if self.paused || dt <= 0.0 || len == 0 {
            return PlayerTick::Stay;
        }
        self.elapsed += dt;
        if self.elapsed < display_secs.max(0.1) {
            return PlayerTick::Stay;
        }
        if self.index + 1 < len {
            self.index += 1;
            self.elapsed = 0.0;
            PlayerTick::Next
        } else {
            PlayerTick::Close
        }
    }

    pub fn next(&mut self, len: usize) -> bool {
        if self.index + 1 < len {
            self.index += 1;
            self.elapsed = 0.0;
            true
        } else {
            false
        }
    }

    pub fn prev(&mut self) -> bool {
        if self.elapsed > 2.0 {
            // Como no Telegram: voltar no meio reinicia a atual.
            self.elapsed = 0.0;
            return true;
        }
        if self.index > 0 {
            self.index -= 1;
            self.elapsed = 0.0;
            true
        } else {
            self.elapsed = 0.0;
            false
        }
    }

    pub fn progress(&self, display_secs: f64) -> f32 {
        if display_secs <= 0.0 {
            return 0.0;
        }
        (self.elapsed / display_secs).clamp(0.0, 1.0) as f32
    }
}

/// Vídeo WebM/VP9 decodificado em memória p/ o player.
struct WebmPlayback {
    key: (String, i32),
    fps: f32,
    frames: Vec<RgbaFrame>,
    shown_frame: Option<usize>,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
}

/// Saída de áudio do SO via callmedia (desktop cpal, Android
/// AAudio direto — mesma API nos dois alvos).
type StoryAudioOut = Option<telegram_callmedia::audio_cpal::CpalPlayback>;

/// Vídeo MP4/H.264+AAC tocando: decode numa thread
/// ([`spawn_mp4_decode`]), frames RGBA em ordem de apresentação num
/// buffer limitado e áudio mono 48 kHz alimentando o ring de
/// reprodução conforme o relógio do player (pausa = para de
/// alimentar e drena o ring).
struct Mp4Playback {
    key: (String, i32),
    path: String,
    rx: Option<std::sync::mpsc::Receiver<Mp4Msg>>,
    header: Option<Mp4Header>,
    frames: std::collections::VecDeque<(f64, RgbaFrame)>,
    pending_frame: Option<(f64, RgbaFrame)>,
    shown_pts: Option<f64>,
    texture: Option<egui::TextureHandle>,
    /// Áudio mono 48 kHz já decodificado; `audio_buf_pts` é o PTS da
    /// primeira amostra e `audio_fed` quantas já foram p/ o ring.
    audio_buf: std::collections::VecDeque<f32>,
    audio_buf_pts: f64,
    audio_fed: usize,
    audio_out: StoryAudioOut,
    audio_out_tried: bool,
    audio_note: Option<String>,
    error: Option<String>,
    done: bool,
    last_elapsed: f64,
}

impl Mp4Playback {
    fn new(key: (String, i32), path: String) -> Self {
        let rx = spawn_mp4_decode(path.clone(), 720);
        Mp4Playback {
            key,
            path,
            rx: Some(rx),
            header: None,
            frames: std::collections::VecDeque::new(),
            pending_frame: None,
            shown_pts: None,
            texture: None,
            audio_buf: std::collections::VecDeque::new(),
            audio_buf_pts: 0.0,
            audio_fed: 0,
            audio_out: None,
            audio_out_tried: false,
            audio_note: None,
            error: None,
            done: false,
            last_elapsed: 0.0,
        }
    }

    /// Drena o canal sem bloquear; frames só entram no buffer se
    /// houver espaço (o decoder paceia pelo consumo).
    fn poll(&mut self) {
        if let Some(frame) = self.pending_frame.take() {
            if self.frames.len() < 48 {
                self.frames.push_back(frame);
            } else {
                self.pending_frame = Some(frame);
                return;
            }
        }
        let Some(rx) = self.rx.take() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok(Mp4Msg::Header(header)) => self.header = Some(header),
                Ok(Mp4Msg::AudioNote(note)) => self.audio_note = Some(note),
                Ok(Mp4Msg::Audio { pts_secs, mono48 }) => self.append_audio(pts_secs, &mono48),
                Ok(Mp4Msg::Frame { pts_secs, frame }) => {
                    if self.frames.len() < 48 {
                        self.frames.push_back((pts_secs, frame));
                    } else {
                        self.pending_frame = Some((pts_secs, frame));
                        self.rx = Some(rx);
                        return;
                    }
                }
                Ok(Mp4Msg::Done) => {
                    self.done = true;
                    self.rx = None;
                    return;
                }
                Ok(Mp4Msg::Error(e)) => {
                    self.error = Some(e);
                    self.done = true;
                    self.rx = None;
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.rx = Some(rx);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.done = true;
                    self.rx = None;
                    return;
                }
            }
        }
    }

    fn append_audio(&mut self, pts_secs: f64, mono48: &[f32]) {
        const RATE: f64 = story_mp4::AUDIO_RATE_HZ as f64;
        if self.audio_buf.is_empty() {
            self.audio_buf_pts = pts_secs;
            self.audio_fed = 0;
        } else {
            let expected = self.audio_buf_pts + self.audio_buf.len() as f64 / RATE;
            if pts_secs > expected + 0.05 {
                // Buraco na trilha: silêncio p/ manter o sync.
                let silence = ((pts_secs - expected) * RATE) as usize;
                self.audio_buf
                    .extend(std::iter::repeat_n(0.0, silence.min(48_000 * 5)));
            } else if pts_secs < expected - 0.05 {
                // Sobreposição: descarta o começo repetido.
                let skip = ((expected - pts_secs) * RATE) as usize;
                if skip >= mono48.len() {
                    return;
                }
                self.audio_buf.extend(&mono48[skip..]);
                return;
            }
        }
        self.audio_buf.extend(mono48);
    }

    /// Alimenta o ring até `elapsed + 0.18 s`; pausado, drena o ring
    /// e rebobina o cursor (o que não tocou volta a ser alimentado).
    fn feed_audio(&mut self, elapsed: f64, paused: bool) {
        if self.header.as_ref().map(|h| h.has_audio) != Some(true) {
            return;
        }
        if !self.audio_out_tried {
            self.audio_out_tried = true;
            match telegram_callmedia::audio_cpal::start_playback() {
                Ok(playback) => self.audio_out = Some(playback),
                Err(e) => {
                    self.audio_note = Some(format!("sem saída de áudio ({e}); tocando sem som"))
                }
            }
        }
        {
            const RATE: f64 = story_mp4::AUDIO_RATE_HZ as f64;
            let Some(out) = &self.audio_out else {
                return;
            };
            if paused {
                let mut scratch = [0.0f32; 8192];
                let mut drained = 0usize;
                loop {
                    let n = out.ring.pop_into(&mut scratch);
                    drained += n;
                    if n < scratch.len() {
                        break;
                    }
                }
                self.audio_fed = self.audio_fed.saturating_sub(drained);
                return;
            }
            // Áudio muito atrasado (decode lento): pula p/ o relógio.
            let next_pts = self.audio_buf_pts + self.audio_fed as f64 / RATE;
            if next_pts < elapsed - 0.35 && !self.audio_buf.is_empty() {
                let skip = (((elapsed - next_pts) * RATE) as usize)
                    .min(self.audio_buf.len() - self.audio_fed);
                self.audio_fed += skip;
            }
            let target = elapsed + 0.18;
            loop {
                let next_pts = self.audio_buf_pts + self.audio_fed as f64 / RATE;
                if next_pts >= target || self.audio_fed >= self.audio_buf.len() {
                    break;
                }
                let want = (((target - next_pts) * RATE) as usize).max(1);
                let take = want.min(self.audio_buf.len() - self.audio_fed);
                let chunk: Vec<f32> = self
                    .audio_buf
                    .iter()
                    .skip(self.audio_fed)
                    .take(take)
                    .copied()
                    .collect();
                out.ring.push(&chunk);
                self.audio_fed += take;
            }
            // Evicta o já tocado (mantém 2 s p/ rebobinar na pausa).
            let keep_from = elapsed - 2.0;
            if self.audio_buf_pts < keep_from && self.audio_fed > 0 {
                let evict =
                    (((keep_from - self.audio_buf_pts) * RATE) as usize).min(self.audio_fed);
                self.audio_buf.drain(..evict);
                self.audio_buf_pts += evict as f64 / RATE;
                self.audio_fed -= evict;
            }
        }
    }
}

/// Botão oficial da surface (sem visual stock do egui): texto
/// acento, destrutivo quando o rótulo indica exclusão/banimento.
fn tg_btn(ui: &mut egui::Ui, p: Palette, label: &str) -> egui::Response {
    let danger = [
        "Excluir", "Revogar", "Apagar", "Banir", "Encerrar", "Remover", "Rebaixar",
    ]
    .iter()
    .any(|w| label.contains(w));
    if danger {
        widgets::button_danger(ui, p, label)
    } else {
        widgets::button_secondary(ui, p, label)
    }
}

/// Aba/pílula selecionável oficial (substitui selectable_label).
fn tg_tab(ui: &mut egui::Ui, p: Palette, active: bool, label: &str) -> egui::Response {
    let resp = ui.add(
        egui::Label::new(
            RichText::new(label)
                .font(theme::semibold(13.0))
                .color(if active { p.accent_text } else { p.muted }),
        )
        .sense(egui::Sense::click()),
    );
    if active {
        ui.painter().hline(
            resp.rect.x_range(),
            resp.rect.bottom() + 3.0,
            egui::Stroke::new(2.0_f32, p.accent),
        );
    }
    resp
}

const TABS: [&str; 8] = [
    "Enquete",
    "Inline",
    "Tópicos",
    "Histórias",
    "Conta",
    "Criar/Admin",
    "Agendar",
    "Contas",
];

impl SurfaceUi {
    pub fn on_event(&mut self, ev: &SurfaceEvent) {
        match ev {
            SurfaceEvent::InlineResults { page, .. } => self.inline_results = Some(page.clone()),
            SurfaceEvent::Topics { topics, .. } => self.topics = topics.clone(),
            SurfaceEvent::TopicHistory { messages, .. } => self.topic_messages = messages.clone(),
            SurfaceEvent::Stories(page) => self.stories = Some(page.clone()),
            SurfaceEvent::Comments { messages, .. } => self.comments = messages.clone(),
            SurfaceEvent::Privacy(list) => self.privacy = list.clone(),
            SurfaceEvent::Sessions(list) => self.sessions = list.clone(),
            SurfaceEvent::Translated { text, .. } => self.translated = text.clone(),
            SurfaceEvent::Members { members, .. } => self.members = members.clone(),
            SurfaceEvent::Scheduled { items, .. } => self.scheduled = items.clone(),
            SurfaceEvent::StoryMedia {
                peer_id,
                story_id,
                path,
                thumb,
            } => {
                self.story_files
                    .insert((peer_id.clone(), *story_id, *thumb), path.clone());
            }
            SurfaceEvent::InviteLinks { links, .. } => self.invite_links = links.clone(),
            SurfaceEvent::InviteLink { link, .. } => {
                if let Some(existing) = self.invite_links.iter_mut().find(|l| l.link == link.link) {
                    *existing = link.clone();
                } else {
                    self.invite_links.insert(0, link.clone());
                }
            }
            SurfaceEvent::Accounts {
                accounts,
                active_id,
            } => {
                self.accounts = accounts.clone();
                self.active_account = active_id.clone();
            }
            _ => {}
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        p: Palette,
        selected_chat: Option<&str>,
        demo: bool,
    ) -> Vec<SurfaceAction> {
        let mut actions = Vec::new();
        if !self.open {
            self.mp4 = None;
            return actions;
        }
        let mut open = true;
        // Box oficial centrado (véu layerBg, raio 3, título h56),
        // não a janela stock do egui.
        let alpha = theme::paint_modal_veil(ctx, p, "surface");
        let width = 560.0_f32.min((ctx.content_rect().width() - 48.0).max(320.0));
        let max_h = (ctx.content_rect().height() - 80.0).max(320.0);
        egui::Area::new(egui::Id::new("surface-modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                theme::modal_frame(p).show(ui, |ui| {
                    ui.set_width(width);
                    ui.set_min_height(max_h.min(560.0));
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    if widgets::modal_header(ui, p, "Mais recursos") {
                        open = false;
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        ui.vertical(|ui| {
                            ui.set_width((width - 44.0).max(200.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::Vec2::new(14.0, 6.0);
                                for (i, tab) in TABS.iter().enumerate() {
                                    if tg_tab(ui, p, self.tab == i, tab).clicked() {
                                        self.tab = i;
                                    }
                                }
                            });
                            ui.add_space(10.0);
                            let sep = ui.available_rect_before_wrap();
                            ui.painter().hline(
                                sep.x_range(),
                                sep.top(),
                                egui::Stroke::new(1.0_f32, p.separator),
                            );
                            ui.add_space(12.0);
                            let _ = demo;
                            let chat = selected_chat.unwrap_or_default().to_string();
                            let scroll_h = (max_h - 130.0).max(200.0);
                            let output = egui::ScrollArea::vertical()
                                .max_height(scroll_h)
                                .min_scrolled_height(scroll_h)
                                .auto_shrink([false, false])
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = egui::Vec2::new(8.0, 8.0);
                                    ui.set_width((width - 44.0).max(200.0));
                                    match self.tab {
                                        0 => self.tab_poll(ui, p, &chat, &mut actions),
                                        1 => self.tab_inline(ui, p, &chat, &mut actions),
                                        2 => self.tab_topics(ui, p, &chat, &mut actions),
                                        3 => self.tab_stories(ui, p, &mut actions),
                                        4 => self.tab_account(ui, p, &chat, &mut actions),
                                        5 => self.tab_create(ui, p, &chat, &mut actions),
                                        6 => self.tab_schedule(ui, p, &chat, &mut actions),
                                        _ => self.tab_accounts(ui, p, &mut actions),
                                    }
                                });
                            crate::widgets::paint_scrollbar_for(ui, &output, p, false);
                            ui.add_space(16.0);
                        });
                    });
                });
            });
        if !open {
            self.open = false;
            self.mp4 = None;
        }
        actions
    }

    fn need_chat(&self, ui: &mut egui::Ui, p: Palette, chat: &str) -> bool {
        if chat.is_empty() {
            ui.label(RichText::new("Abra uma conversa primeiro.").color(p.muted));
            true
        } else {
            false
        }
    }

    fn tab_poll(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        ui.label(
            RichText::new("Nova enquete nesta conversa")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        widgets::text_field_underline(ui, p, &mut self.poll_question, "Pergunta", false);
        widgets::text_field_multiline_underline(
            ui,
            p,
            &mut self.poll_options,
            "Uma opção por linha (2 a 10)",
            4,
        );
        widgets::toggle_row(ui, p, "Múltiplas respostas", &mut self.poll_multiple);
        widgets::toggle_row(ui, p, "Quiz", &mut self.poll_quiz);
        if self.poll_quiz {
            widgets::text_field_underline(
                ui,
                p,
                &mut self.poll_correct,
                "Nº da opção correta (1, 2, …)",
                false,
            );
        }
        if tg_btn(ui, p, "Criar enquete").clicked() && !self.need_chat(ui, p, chat) {
            let options: Vec<String> = self
                .poll_options
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            out.push(SurfaceAction::Send(SurfaceCommand::CreatePoll {
                chat_id: chat.to_string(),
                draft: PollDraft {
                    question: self.poll_question.trim().to_string(),
                    options,
                    multiple: self.poll_multiple && !self.poll_quiz,
                    quiz: self.poll_quiz,
                    correct_index: self
                        .poll_correct
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| n.checked_sub(1)),
                    public_voters: false,
                    close_period: None,
                },
            }));
        }
        ui.label(
            RichText::new("Votar: clique numa opção da enquete na conversa.")
                .color(p.muted)
                .size(12.0),
        );
    }

    fn tab_inline(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        ui.label(
            RichText::new("Bot inline")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        ui.label(
            RichText::new("Dica: no composer, \"@gif gatos\" + Enter também busca.")
                .color(p.muted)
                .size(12.0),
        );
        widgets::text_field_underline(ui, p, &mut self.inline_bot, "@bot (ex.: gif)", false);
        widgets::text_field_underline(ui, p, &mut self.inline_query, "Consulta", false);
        if tg_btn(ui, p, "Buscar").clicked() && !chat.is_empty() {
            out.push(SurfaceAction::Send(SurfaceCommand::InlineQuery {
                chat_id: chat.to_string(),
                bot_username: self.inline_bot.clone(),
                query: self.inline_query.clone(),
                offset: String::new(),
            }));
        }
        if let Some(page) = &self.inline_results {
            let query_id = page.query_id;
            for item in page.items.clone() {
                let label = match &item.description {
                    Some(d) if !d.is_empty() => format!("{} — {}", item.title, d),
                    _ => item.title.clone(),
                };
                if tg_btn(ui, p, &label).clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::InlineSend {
                        chat_id: chat.to_string(),
                        query_id,
                        result_id: item.id.clone(),
                    }));
                }
            }
        }
    }

    /// Abre um tópico (o coordenador/main pode chamar ao clicar num
    /// tópico na lista de chats) e devolve o comando de histórico.
    pub fn open_topic(&mut self, topic: ForumTopicItem, chat_id: &str) -> Vec<SurfaceAction> {
        let topic_id = topic.id;
        self.open_topic = Some(topic);
        self.topic_reply_to = None;
        self.topic_messages.clear();
        vec![SurfaceAction::Send(SurfaceCommand::LoadTopicHistory {
            chat_id: chat_id.to_string(),
            topic_id,
        })]
    }

    pub fn close_topic(&mut self) {
        self.open_topic = None;
        self.topic_reply_to = None;
        self.topic_text.clear();
    }

    /// Composer dedicado do tópico aberto. Público p/ o main poder
    /// colocá-lo sob a conversa quando um tópico estiver aberto;
    /// dentro do painel "Mais recursos" a aba Tópicos já o usa.
    pub fn show_topic_composer(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat_id: &str,
    ) -> Vec<SurfaceAction> {
        let mut out = Vec::new();
        let Some(topic) = self.open_topic.clone() else {
            return out;
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Tópico: {}", topic.title))
                    .font(theme::semibold(13.0))
                    .color(p.text),
            );
            if topic.closed {
                ui.label(RichText::new("(fechado)").color(p.danger).size(12.0));
            }
            if tg_btn(ui, p, "Fechar tópico").clicked() {
                self.close_topic();
            }
        });
        if let Some(reply_id) = self.topic_reply_to {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Respondendo à mensagem #{reply_id}"))
                        .color(p.muted)
                        .size(12.0),
                );
                if tg_btn(ui, p, "✕").clicked() {
                    self.topic_reply_to = None;
                }
            });
        }
        let can_send = !topic.closed && !chat_id.is_empty() && !self.topic_text.trim().is_empty();
        let edit = ui.add_enabled(
            !topic.closed,
            egui::TextEdit::multiline(&mut self.topic_text)
                .frame(false)
                .font(theme::text_base())
                .text_color(p.text)
                .hint_text(if topic.closed {
                    "Tópico fechado"
                } else {
                    "Mensagem no tópico… (Enter envia, Shift+Enter quebra linha)"
                })
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        let enter =
            edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
        if (widgets::tg_button(
            ui,
            p,
            widgets::ButtonKind::Primary,
            "Enviar no tópico",
            can_send,
        )
        .clicked()
            || (enter && can_send))
            && !chat_id.is_empty()
        {
            out.push(SurfaceAction::Send(SurfaceCommand::SendToTopic {
                chat_id: chat_id.to_string(),
                topic_id: topic.id,
                text: self.topic_text.trim().to_string(),
                reply_to_msg_id: self.topic_reply_to,
            }));
            self.topic_text.clear();
            self.topic_reply_to = None;
        }
        out
    }

    fn tab_topics(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        if tg_btn(ui, p, "Carregar tópicos do grupo").clicked() && !chat.is_empty() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadTopics {
                chat_id: chat.to_string(),
            }));
        }
        for topic in self.topics.clone() {
            let is_open = self.open_topic.as_ref().map(|t| t.id) == Some(topic.id);
            let label = format!(
                "{}{}{} ({} não lidas{})",
                if is_open { "▸ " } else { "" },
                if topic.pinned { "📌 " } else { "" },
                topic.title,
                topic.unread,
                if topic.closed { ", fechado" } else { "" }
            );
            if tg_tab(ui, p, is_open, &label).clicked() && !chat.is_empty() {
                out.extend(self.open_topic(topic, chat));
            }
        }
        if self.open_topic.is_some() {
            ui.separator();
            if !self.topic_messages.is_empty() {
                ui.label(
                    RichText::new("Mensagens do tópico")
                        .font(theme::semibold(13.0))
                        .color(p.text),
                );
                for msg in self.topic_messages.clone() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{}: {}",
                                msg.sender.clone().unwrap_or_default(),
                                msg.text
                            ))
                            .color(p.text)
                            .size(13.0),
                        );
                        if tg_btn(ui, p, "Responder").clicked() {
                            self.topic_reply_to = Some(msg.id);
                        }
                    });
                }
            } else {
                ui.label(RichText::new("Sem mensagens neste tópico.").color(p.muted));
            }
            ui.separator();
            out.extend(self.show_topic_composer(ui, p, chat));
        }
        ui.separator();
        ui.label(
            RichText::new("Comentários de canal")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        ui.label(
            RichText::new("Botão direito numa mensagem do canal → Comentários.")
                .color(p.muted)
                .size(12.0),
        );
        for msg in &self.comments {
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    msg.sender.clone().unwrap_or_default(),
                    msg.text
                ))
                .color(p.text)
                .size(13.0),
            );
        }
        if let Some(target) = self.comment_target {
            widgets::text_field_underline(ui, p, &mut self.comment_text, "Comentar…", false);
            if tg_btn(ui, p, "Enviar comentário").clicked() && !chat.is_empty() {
                out.push(SurfaceAction::Send(SurfaceCommand::SendComment {
                    chat_id: chat.to_string(),
                    message_id: target,
                    text: self.comment_text.clone(),
                }));
                self.comment_text.clear();
            }
        }
    }

    fn request_story_media(&mut self, item: &StoryItem, out: &mut Vec<SurfaceAction>) {
        // Foto e WebM: arquivo inteiro. Vídeo MP4/H.264: pôster p/
        // exibir enquanto baixa/decodifica + arquivo inteiro p/ o
        // player puro (story_mp4).
        let wants: &[bool] = match item.kind {
            StoryMediaKind::Video if !item.is_webm_video() => &[true, false],
            _ => &[false],
        };
        for &thumb in wants {
            let key = (item.peer_id.clone(), item.id, thumb);
            if !self.story_files.contains_key(&key) && self.story_requested.insert(key) {
                out.push(SurfaceAction::Send(SurfaceCommand::LoadStoryMedia {
                    peer_id: item.peer_id.clone(),
                    story_id: item.id,
                    thumb,
                    extension: item.file_extension().to_string(),
                }));
            }
        }
        let seen_key = (item.peer_id.clone(), item.id);
        if self.story_seen_sent.insert(seen_key) {
            out.push(SurfaceAction::Send(SurfaceCommand::MarkStorySeen {
                peer_id: item.peer_id.clone(),
                story_id: item.id,
            }));
        }
    }

    fn story_texture(&mut self, ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
        if let Some(texture) = self.story_textures.get(path) {
            return Some(texture.clone());
        }
        let image = image::open(path).ok()?;
        let thumb = image.thumbnail(720, 1280).to_rgba8();
        let size = [thumb.width() as usize, thumb.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, thumb.as_raw());
        let texture =
            ctx.load_texture(format!("story:{path}"), color, egui::TextureOptions::LINEAR);
        self.story_textures
            .insert(path.to_string(), texture.clone());
        Some(texture)
    }

    fn tab_stories(&mut self, ui: &mut egui::Ui, p: Palette, out: &mut Vec<SurfaceAction>) {
        if tg_btn(ui, p, "Carregar histórias").clicked() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadStories));
        }
        let Some(page) = self.stories.clone() else {
            ui.label(RichText::new("Carregue para ver as histórias.").color(p.muted));
            return;
        };
        if page.items.is_empty() {
            ui.label(RichText::new("Nenhuma história agora.").color(p.muted));
            return;
        }
        if self.player.is_some() {
            self.story_player_ui(ui, p, &page.items, out);
            ui.separator();
        }
        for (index, story) in page.items.iter().enumerate() {
            let icon = match story.kind {
                StoryMediaKind::Photo => "🖼",
                StoryMediaKind::Video => "▶",
                StoryMediaKind::Other => "•",
            };
            let label = format!(
                "{icon} {} · {} · {} · 👁 {}",
                story.peer_name,
                story.media_label,
                time_ago(story.date, now_unix()),
                story.views
            );
            if tg_btn(ui, p, &label).clicked() {
                self.player = Some(StoryPlayer::new(index));
                self.request_story_media(story, out);
            }
            if !story.caption.is_empty() {
                ui.label(RichText::new(&story.caption).color(p.muted).size(12.0));
            }
        }
    }

    fn story_player_ui(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        items: &[StoryItem],
        out: &mut Vec<SurfaceAction>,
    ) {
        let Some(mut player) = self.player else {
            return;
        };
        if player.index >= items.len() {
            self.player = None;
            return;
        }
        let item = items[player.index].clone();
        self.request_story_media(&item, out);
        // Relógio igual p/ foto, WebM e MP4/H.264 (decoder puro em
        // thread, story_mp4). Duração do MP4 vem do demux quando o
        // header já chegou; antes, a do servidor.
        let display_secs = self.mp4_display_secs(&item);
        let dt = ui.input(|i| f64::from(i.unstable_dt));
        match player.tick(dt, display_secs, items.len()) {
            PlayerTick::Stay => {}
            PlayerTick::Next => {
                let next = items[player.index].clone();
                self.request_story_media(&next, out);
            }
            PlayerTick::Close => {
                self.player = None;
                self.mp4 = None;
                return;
            }
        }
        if !player.paused {
            ui.ctx().request_repaint();
        }
        // Teclado: ←/→ navega, espaço pausa, Esc fecha.
        let (left, right, space, esc) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if esc {
            self.player = None;
            self.mp4 = None;
            return;
        }
        if space {
            player.paused = !player.paused;
        }
        if left {
            player.prev();
        }
        if right && !player.next(items.len()) {
            self.player = None;
            self.mp4 = None;
            return;
        }
        let item = items[player.index].clone();
        self.request_story_media(&item, out);
        // Saiu do MP4 (foto/WebM/outra mídia): para o áudio dele.
        if item.kind != StoryMediaKind::Video || item.is_webm_video() {
            self.mp4 = None;
        }
        let display_secs = self.mp4_display_secs(&item);

        // Segmentos de progresso (histórias do mesmo dono).
        let same_peer: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, s)| s.peer_id == item.peer_id)
            .map(|(i, _)| i)
            .collect();
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
        if !same_peer.is_empty() {
            let gap = 3.0;
            let seg_w =
                (rect.width() - gap * (same_peer.len() as f32 - 1.0)) / same_peer.len() as f32;
            for (pos, &idx) in same_peer.iter().enumerate() {
                let x = rect.left() + pos as f32 * (seg_w + gap);
                let seg =
                    egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(seg_w, 4.0));
                ui.painter().rect_filled(seg, 2.0, p.chip);
                let fill = if idx < player.index {
                    1.0
                } else if idx == player.index {
                    player.progress(display_secs)
                } else {
                    0.0
                };
                if fill > 0.0 {
                    let filled = egui::Rect::from_min_size(
                        seg.min,
                        egui::vec2(seg.width() * fill, seg.height()),
                    );
                    ui.painter().rect_filled(filled, 2.0, p.accent);
                }
            }
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&item.peer_name)
                    .font(theme::semibold(13.0))
                    .color(p.text),
            );
            ui.label(
                RichText::new(time_ago(item.date, now_unix()))
                    .color(p.muted)
                    .size(12.0),
            );
            if tg_btn(ui, p, "✕ Fechar").clicked() {
                self.player = None;
                self.mp4 = None;
            }
        });
        if self.player.is_none() {
            return;
        }

        // Mídia.
        let ctx = ui.ctx().clone();
        let full_path = self
            .story_files
            .get(&(item.peer_id.clone(), item.id, false))
            .cloned();
        let poster_path = self
            .story_files
            .get(&(item.peer_id.clone(), item.id, true))
            .cloned();
        let max_h = 460.0;
        match item.kind {
            StoryMediaKind::Photo => match full_path
                .as_deref()
                .and_then(|path| self.story_texture(&ctx, path))
            {
                Some(texture) => {
                    ui.add(
                        egui::Image::new(&texture)
                            .max_height(max_h)
                            .maintain_aspect_ratio(true),
                    );
                }
                None => {
                    ui.label(RichText::new("Baixando foto…").color(p.muted));
                    widgets::radial_loader(ui, p, 20.0);
                }
            },
            StoryMediaKind::Video if item.is_webm_video() => {
                self.webm_player_ui(ui, p, &item, full_path.as_deref(), player.elapsed, max_h);
            }
            StoryMediaKind::Video => {
                self.mp4_player_ui(
                    ui,
                    p,
                    &item,
                    full_path.as_deref(),
                    poster_path.as_deref(),
                    player.elapsed,
                    player.paused,
                    max_h,
                );
            }
            StoryMediaKind::Other => {
                ui.label(RichText::new(format!("Mídia: {}", item.media_label)).color(p.muted));
            }
        }

        if !item.caption.is_empty() {
            ui.label(RichText::new(&item.caption).color(p.text));
        }
        ui.label(
            RichText::new(format!(
                "👁 {} · ↗ {} · ❤ {}",
                item.views, item.forwards, item.reactions
            ))
            .color(p.muted)
            .size(12.0),
        );
        ui.horizontal(|ui| {
            if tg_btn(ui, p, "⏮ Anterior").clicked() {
                player.prev();
            }
            let pause_label = if player.paused {
                "▶ Continuar"
            } else {
                "⏸ Pausar"
            };
            if tg_btn(ui, p, pause_label).clicked() {
                player.paused = !player.paused;
            }
            if tg_btn(ui, p, "Próxima ⏭").clicked() && !player.next(items.len()) {
                self.player = None;
                self.mp4 = None;
                return;
            }
            ui.label(
                RichText::new(format!("{}/{}", player.index + 1, items.len()))
                    .color(p.muted)
                    .size(12.0),
            );
        });
        if self.player.is_some() {
            self.player = Some(player);
        }
    }

    /// Duração de exibição: a do demux MP4 quando conhecida (história
    /// atual), senão a do servidor/foto.
    fn mp4_display_secs(&self, item: &StoryItem) -> f64 {
        if item.kind == StoryMediaKind::Video && !item.is_webm_video() {
            if let Some(mp4) = &self.mp4 {
                if mp4.key == (item.peer_id.clone(), item.id) {
                    if let Some(header) = &mp4.header {
                        if header.duration_secs > 0.0 {
                            return header.duration_secs.clamp(0.1, 600.0);
                        }
                    }
                }
            }
        }
        item.display_secs()
    }

    /// Player MP4/H.264+AAC: decode em thread (story_mp4), frames em
    /// ordem de apresentação pelo relógio do player, áudio no ring
    /// de reprodução. Pôster enquanto baixa/decodifica o 1º frame;
    /// erro de decode mostra o pôster + abrir no player do sistema.
    #[allow(clippy::too_many_arguments)]
    fn mp4_player_ui(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        item: &StoryItem,
        path: Option<&str>,
        poster_path: Option<&str>,
        elapsed: f64,
        paused: bool,
        max_h: f32,
    ) {
        let ctx = ui.ctx().clone();
        let poster_texture = poster_path.and_then(|path| self.story_texture(&ctx, path));
        let poster = |ui: &mut egui::Ui| match &poster_texture {
            Some(texture) => {
                ui.add(
                    egui::Image::new(texture)
                        .max_height(max_h)
                        .maintain_aspect_ratio(true),
                );
            }
            None => {
                widgets::radial_loader(ui, p, 20.0);
            }
        };
        let Some(path) = path else {
            poster(ui);
            ui.label(RichText::new("Baixando vídeo…").color(p.muted));
            return;
        };
        let key = (item.peer_id.clone(), item.id);
        let needs_new = self
            .mp4
            .as_ref()
            .map(|mp4| mp4.key != key || mp4.path != path)
            .unwrap_or(true);
        // Relógio voltou (anterior no meio reinicia a atual): o
        // buffer já evictou o começo, decodifica de novo.
        let rewound = self
            .mp4
            .as_ref()
            .map(|mp4| elapsed + 0.25 < mp4.last_elapsed)
            .unwrap_or(false);
        if needs_new || rewound {
            self.mp4 = Some(Mp4Playback::new(key, path.to_string()));
        }
        let Some(mp4) = &mut self.mp4 else {
            return;
        };
        mp4.poll();
        mp4.feed_audio(elapsed, paused);
        mp4.last_elapsed = elapsed;
        if !mp4.done {
            ui.ctx().request_repaint();
        }
        if let Some(error) = mp4.error.clone() {
            poster(ui);
            ui.label(
                RichText::new(format!(
                    "Vídeo {} ({}): {error}",
                    item.mime_type,
                    format_duration(item.duration_secs)
                ))
                .color(p.danger)
                .size(12.0),
            );
            if tg_btn(ui, p, "Abrir vídeo no player do sistema").clicked() {
                ctx.open_url(egui::OpenUrl::new_tab(format!("file://{path}")));
            }
            return;
        }
        // Frame atual: último com PTS <= elapsed; evicta os anteriores.
        while mp4.frames.len() > 1 && mp4.frames[1].0 <= elapsed + 0.001 {
            mp4.frames.pop_front();
        }
        let current = mp4
            .frames
            .front()
            .filter(|(pts, _)| *pts <= elapsed + 0.05)
            .map(|(pts, _)| *pts);
        match current {
            Some(pts) => {
                if mp4.shown_pts != Some(pts) {
                    if let Some((_, frame)) = mp4.frames.front() {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width as usize, frame.height as usize],
                            &frame.rgba,
                        );
                        match &mut mp4.texture {
                            Some(texture) => texture.set(color, egui::TextureOptions::LINEAR),
                            None => {
                                mp4.texture = Some(ui.ctx().load_texture(
                                    "story-mp4",
                                    color,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                        }
                    }
                    mp4.shown_pts = Some(pts);
                }
                if let Some(texture) = &mp4.texture {
                    ui.add(
                        egui::Image::new(texture)
                            .max_height(max_h)
                            .maintain_aspect_ratio(true),
                    );
                }
            }
            None => {
                poster(ui);
                ui.label(RichText::new("Decodificando vídeo…").color(p.muted));
                widgets::radial_loader(ui, p, 20.0);
            }
        }
        if let Some(note) = &mp4.audio_note {
            ui.label(RichText::new(note.clone()).color(p.muted).size(12.0));
        }
    }

    fn webm_player_ui(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        item: &StoryItem,
        path: Option<&str>,
        elapsed: f64,
        max_h: f32,
    ) {
        let key = (item.peer_id.clone(), item.id);
        let needs_load = self.webm.as_ref().map(|w| &w.key) != Some(&key);
        if needs_load {
            self.webm = Some(match path {
                Some(path) => match std::fs::read(path) {
                    Ok(bytes) => match decode_webm(&bytes, 720) {
                        Ok(anim) => WebmPlayback {
                            key: key.clone(),
                            fps: anim.fps,
                            frames: anim.frames,
                            shown_frame: None,
                            texture: None,
                            error: None,
                        },
                        Err(e) => WebmPlayback {
                            key: key.clone(),
                            fps: 0.0,
                            frames: Vec::new(),
                            shown_frame: None,
                            texture: None,
                            error: Some(e),
                        },
                    },
                    Err(e) => WebmPlayback {
                        key: key.clone(),
                        fps: 0.0,
                        frames: Vec::new(),
                        shown_frame: None,
                        texture: None,
                        error: Some(format!("ler vídeo: {e}")),
                    },
                },
                None => {
                    ui.label(RichText::new("Baixando vídeo…").color(p.muted));
                    widgets::radial_loader(ui, p, 20.0);
                    return;
                }
            });
        }
        let Some(webm) = &mut self.webm else {
            return;
        };
        if let Some(error) = &webm.error {
            ui.label(RichText::new(format!("Vídeo WebM: {error}")).color(p.danger));
            return;
        }
        if webm.frames.is_empty() {
            ui.label(RichText::new("Vídeo sem frames.").color(p.muted));
            return;
        }
        let fps = if webm.fps > 0.0 {
            f64::from(webm.fps)
        } else {
            30.0
        };
        let idx = ((elapsed * fps) as usize).min(webm.frames.len() - 1);
        if webm.shown_frame != Some(idx) {
            let frame = &webm.frames[idx];
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            match &mut webm.texture {
                Some(texture) => texture.set(color, egui::TextureOptions::LINEAR),
                None => {
                    webm.texture = Some(ui.ctx().load_texture(
                        "story-webm",
                        color,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            webm.shown_frame = Some(idx);
        }
        if let Some(texture) = &webm.texture {
            ui.add(
                egui::Image::new(texture)
                    .max_height(max_h)
                    .maintain_aspect_ratio(true),
            );
        }
    }

    fn tab_account(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        ui.label(
            RichText::new("Privacidade")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        if tg_btn(ui, p, "Carregar privacidade").clicked() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadPrivacy));
        }
        for setting in self.privacy.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(key_label(setting.key)).color(p.text));
                for rule in [
                    PrivacyRuleKind::Everyone,
                    PrivacyRuleKind::Contacts,
                    PrivacyRuleKind::Nobody,
                ] {
                    if tg_tab(ui, p, setting.rule == rule, rule_label(rule)).clicked()
                        && setting.rule != rule
                    {
                        out.push(SurfaceAction::Send(SurfaceCommand::SetPrivacy {
                            key: setting.key,
                            rule,
                        }));
                    }
                }
            });
        }
        ui.separator();
        ui.label(
            RichText::new("Sessões ativas")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        if tg_btn(ui, p, "Carregar sessões").clicked() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadSessions));
        }
        for session in self.sessions.clone() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{}{} · {} · {}",
                        if session.current { "★ " } else { "" },
                        session.device,
                        session.platform,
                        session.country
                    ))
                    .color(p.text)
                    .size(13.0),
                );
                if !session.current && tg_btn(ui, p, "Encerrar").clicked() {
                    out.push(SurfaceAction::Send(SurfaceCommand::ResetSession {
                        hash: session.hash.clone(),
                    }));
                }
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            if tg_btn(ui, p, "Bloquear contato").clicked() && !chat.is_empty() {
                out.push(SurfaceAction::Send(SurfaceCommand::SetBlocked {
                    chat_id: chat.to_string(),
                    blocked: true,
                }));
            }
            if tg_btn(ui, p, "Desbloquear").clicked() && !chat.is_empty() {
                out.push(SurfaceAction::Send(SurfaceCommand::SetBlocked {
                    chat_id: chat.to_string(),
                    blocked: false,
                }));
            }
        });
        ui.separator();
        ui.label(
            RichText::new("Tradução")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        ui.label(
            RichText::new("Botão direito numa mensagem → Traduzir (usa o idioma abaixo).")
                .color(p.muted)
                .size(12.0),
        );
        widgets::text_field_underline(ui, p, &mut self.translate_lang, "pt, en, es…", false);
        if !self.translated.is_empty() {
            ui.label(RichText::new(&self.translated).color(p.text));
        }
    }

    fn tab_create(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        ui.label(
            RichText::new("Criar canal ou supergrupo")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        widgets::text_field_underline(ui, p, &mut self.new_title, "Título", false);
        widgets::text_field_underline(ui, p, &mut self.new_about, "Descrição", false);
        ui.horizontal(|ui| {
            if tg_btn(ui, p, "Criar canal").clicked() {
                out.push(SurfaceAction::Send(SurfaceCommand::CreateChannel {
                    title: self.new_title.clone(),
                    about: self.new_about.clone(),
                    megagroup: false,
                }));
            }
            if tg_btn(ui, p, "Criar supergrupo").clicked() {
                out.push(SurfaceAction::Send(SurfaceCommand::CreateChannel {
                    title: self.new_title.clone(),
                    about: self.new_about.clone(),
                    megagroup: true,
                }));
            }
        });
        widgets::text_field_underline(
            ui,
            p,
            &mut self.new_members,
            "Grupo comum: @usuarios separados por espaço",
            false,
        );
        if tg_btn(ui, p, "Criar grupo comum").clicked() {
            out.push(SurfaceAction::Send(SurfaceCommand::CreateGroup {
                title: self.new_title.clone(),
                usernames: self
                    .new_members
                    .split_whitespace()
                    .map(str::to_string)
                    .collect(),
            }));
        }
        ui.separator();
        ui.label(
            RichText::new("Admin do grupo/canal aberto")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        if tg_btn(ui, p, "Carregar membros").clicked() && !chat.is_empty() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadMembers {
                chat_id: chat.to_string(),
            }));
        }
        for member in self.members.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("{} · {}", member.name, member.role.label()))
                        .color(p.text)
                        .size(13.0),
                );
                let user_chat_id = member.user_id.to_string();
                if tg_btn(ui, p, "Permissões").clicked() {
                    self.admin_edit_user = Some(member.user_id);
                    self.admin_edit_rights = member.admin_rights.unwrap_or_default();
                    self.admin_edit_rank = member.rank.clone().unwrap_or_default();
                }
                if tg_btn(ui, p, "Restringir").clicked() {
                    self.banned_edit_user = Some(member.user_id);
                    self.banned_edit_rights = member.banned_rights.unwrap_or_default();
                }
                if tg_btn(ui, p, "Admin total").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::SetAdmin {
                        chat_id: chat.to_string(),
                        user_chat_id: user_chat_id.clone(),
                        admin: true,
                    }));
                }
                if tg_btn(ui, p, "Remover").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::KickMember {
                        chat_id: chat.to_string(),
                        user_chat_id,
                    }));
                }
            });
        }
        ui.horizontal(|ui| {
            widgets::text_field_underline(ui, p, &mut self.invite_username, "@usuario", false);
            if tg_btn(ui, p, "Convidar").clicked() && !chat.is_empty() {
                out.push(SurfaceAction::Send(SurfaceCommand::InviteMember {
                    chat_id: chat.to_string(),
                    username: self.invite_username.clone(),
                }));
            }
        });

        // Permissões finas de admin.
        if let Some(user_id) = self.admin_edit_user {
            ui.separator();
            let name = self
                .members
                .iter()
                .find(|m| m.user_id == user_id)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| user_id.to_string());
            ui.label(
                RichText::new(format!(
                    "Permissões de admin — {name} ({} ligadas)",
                    self.admin_edit_rights.count()
                ))
                .font(theme::semibold(13.0))
                .color(p.text),
            );
            admin_rights_checkboxes(ui, p, &mut self.admin_edit_rights);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Cargo:").color(p.text));
                widgets::text_field_underline(
                    ui,
                    p,
                    &mut self.admin_edit_rank,
                    "cargo personalizado (opcional)",
                    false,
                );
            });
            ui.horizontal(|ui| {
                if tg_btn(ui, p, "Tudo").clicked() {
                    self.admin_edit_rights = AdminRights::full();
                }
                if tg_btn(ui, p, "Nada").clicked() {
                    self.admin_edit_rights = AdminRights::none();
                }
                if tg_btn(ui, p, "Salvar permissões").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::SetAdminRights {
                        chat_id: chat.to_string(),
                        user_chat_id: user_id.to_string(),
                        rights: self.admin_edit_rights,
                        rank: Some(self.admin_edit_rank.clone()).filter(|r| !r.trim().is_empty()),
                    }));
                }
                if tg_btn(ui, p, "Rebaixar").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::SetAdmin {
                        chat_id: chat.to_string(),
                        user_chat_id: user_id.to_string(),
                        admin: false,
                    }));
                    self.admin_edit_rights = AdminRights::none();
                }
                if tg_btn(ui, p, "Fechar").clicked() {
                    self.admin_edit_user = None;
                }
            });
        }

        // Restrições granulares de membro.
        if let Some(user_id) = self.banned_edit_user {
            ui.separator();
            let name = self
                .members
                .iter()
                .find(|m| m.user_id == user_id)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| user_id.to_string());
            ui.label(
                RichText::new(format!(
                    "Restrições — {name} ({} ativas; marcado = proibido)",
                    self.banned_edit_rights.count()
                ))
                .font(theme::semibold(13.0))
                .color(p.text),
            );
            banned_rights_checkboxes(ui, p, &mut self.banned_edit_rights, true);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Prazo:").color(p.text));
                for (label, secs) in [
                    ("1 hora", 3600_i64),
                    ("1 dia", 86_400),
                    ("1 semana", 604_800),
                    ("para sempre", 0),
                ] {
                    if tg_tab(ui, p, self.banned_until_secs == secs, label).clicked() {
                        self.banned_until_secs = secs;
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if tg_btn(ui, p, "Silenciar").clicked() {
                    self.banned_edit_rights = BannedRights::mute();
                }
                if tg_btn(ui, p, "Banir").clicked() {
                    self.banned_edit_rights = BannedRights::ban();
                }
                if tg_btn(ui, p, "Liberar tudo").clicked() {
                    self.banned_edit_rights = BannedRights::none();
                }
                if tg_btn(ui, p, "Salvar restrições").clicked() && !chat.is_empty() {
                    let until = if self.banned_until_secs > 0 {
                        (now_unix() + self.banned_until_secs) as i32
                    } else {
                        0
                    };
                    out.push(SurfaceAction::Send(SurfaceCommand::SetBannedRights {
                        chat_id: chat.to_string(),
                        user_chat_id: user_id.to_string(),
                        rights: self.banned_edit_rights,
                        until_date: until,
                    }));
                }
                if tg_btn(ui, p, "Fechar").clicked() {
                    self.banned_edit_user = None;
                }
            });
        }

        // Permissões padrão de todos os membros.
        ui.separator();
        ui.collapsing(
            "Permissões padrão dos membros (marcado = proibido)",
            |ui| {
                banned_rights_checkboxes(ui, p, &mut self.default_rights, false);
                if tg_btn(ui, p, "Salvar permissões padrão").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(
                        SurfaceCommand::SetDefaultBannedRights {
                            chat_id: chat.to_string(),
                            rights: self.default_rights,
                        },
                    ));
                }
            },
        );

        // Links de convite.
        ui.separator();
        ui.label(
            RichText::new("Links de convite")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        widgets::text_field_underline(
            ui,
            p,
            &mut self.link_title,
            "Título do link (opcional, até 32 caracteres)",
            false,
        );
        ui.horizontal(|ui| {
            widgets::text_field_underline_sized(
                ui,
                p,
                &mut self.link_usage_limit,
                "Limite de usos (vazio = ilimitado)",
                180.0,
            );
            widgets::text_field_underline_sized(
                ui,
                p,
                &mut self.link_expire_days,
                "Expira em dias (vazio = nunca)",
                180.0,
            );
        });
        widgets::toggle_row(
            ui,
            p,
            "Exigir aprovação de admin para entrar",
            &mut self.link_request_needed,
        );
        ui.horizontal(|ui| {
            if self.link_editing.is_none() {
                if tg_btn(ui, p, "Criar link").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::CreateInviteLink {
                        chat_id: chat.to_string(),
                        draft: self.link_draft(),
                    }));
                }
            } else {
                if tg_btn(ui, p, "Salvar edição do link").clicked() && !chat.is_empty() {
                    if let Some(link) = self.link_editing.clone() {
                        out.push(SurfaceAction::Send(SurfaceCommand::EditInviteLink {
                            chat_id: chat.to_string(),
                            link,
                            draft: self.link_draft(),
                            revoked: false,
                        }));
                    }
                    self.link_editing = None;
                }
                if tg_btn(ui, p, "Cancelar edição").clicked() {
                    self.link_editing = None;
                }
            }
            if tg_btn(ui, p, "Carregar links").clicked() && !chat.is_empty() {
                out.push(SurfaceAction::Send(SurfaceCommand::LoadInviteLinks {
                    chat_id: chat.to_string(),
                }));
            }
        });
        for link in self.invite_links.clone() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{}{}",
                        link.title.clone().unwrap_or_else(|| "Link".into()),
                        if link.permanent { " (principal)" } else { "" }
                    ))
                    .font(theme::semibold(13.0))
                    .color(p.text),
                );
                if link.revoked {
                    ui.label(RichText::new("revogado").color(p.danger).size(12.0));
                }
            });
            ui.label(RichText::new(&link.link).color(p.link_in).size(13.0));
            let usage = match link.usage_limit {
                Some(limit) => format!("{}/{} usos", link.usage, limit),
                None => format!("{} usos", link.usage),
            };
            let expire = match link.expire_date {
                Some(date) => {
                    let when = ScheduleSelection::from_unix(i64::from(date), local_offset_secs());
                    format!(
                        " · expira {:02}/{:02}/{} {:02}:{:02}",
                        when.day, when.month, when.year, when.hour, when.minute
                    )
                }
                None => String::new(),
            };
            ui.label(
                RichText::new(format!(
                    "{usage}{expire}{}",
                    if link.request_needed {
                        format!(" · aprovação ({} pendentes)", link.requested)
                    } else {
                        String::new()
                    }
                ))
                .color(p.muted)
                .size(12.0),
            );
            ui.horizontal_wrapped(|ui| {
                if tg_btn(ui, p, "Copiar").clicked() {
                    ui.ctx().copy_text(link.link.clone());
                }
                if tg_btn(ui, p, "Editar").clicked() {
                    self.link_editing = Some(link.link.clone());
                    self.link_title = link.title.clone().unwrap_or_default();
                    self.link_usage_limit =
                        link.usage_limit.map(|n| n.to_string()).unwrap_or_default();
                    self.link_expire_days = link
                        .expire_date
                        .map(|date| {
                            let days = (i64::from(date) - now_unix()).max(0) / 86_400;
                            days.to_string()
                        })
                        .unwrap_or_default();
                    self.link_request_needed = link.request_needed;
                }
                if !link.revoked && tg_btn(ui, p, "Revogar").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::EditInviteLink {
                        chat_id: chat.to_string(),
                        link: link.link.clone(),
                        draft: InviteLinkDraft::default(),
                        revoked: true,
                    }));
                }
                if tg_btn(ui, p, "Apagar").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::DeleteInviteLink {
                        chat_id: chat.to_string(),
                        link: link.link.clone(),
                    }));
                    self.invite_links.retain(|l| l.link != link.link);
                }
            });
        }
    }

    fn link_draft(&self) -> InviteLinkDraft {
        InviteLinkDraft {
            title: Some(self.link_title.clone()).filter(|t| !t.trim().is_empty()),
            expire_date: self
                .link_expire_days
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|days| *days > 0)
                .map(|days| now_unix() + days * 86_400),
            usage_limit: self.link_usage_limit.trim().parse::<i32>().ok(),
            request_needed: self.link_request_needed,
        }
    }

    fn tab_schedule(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        chat: &str,
        out: &mut Vec<SurfaceAction>,
    ) {
        ui.label(
            RichText::new("Agendar mensagem")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        widgets::text_field_multiline_underline(ui, p, &mut self.schedule_text, "Mensagem", 3);
        let offset = local_offset_secs();
        let now = now_unix();
        // Seleção inicial: daqui a 1 hora, arredondada p/ o minuto.
        let mut sel = self
            .sched_sel
            .unwrap_or_else(|| ScheduleSelection::from_unix(now + 3600, offset));
        if self.sched_view == (0, 0) {
            self.sched_view = (sel.year, sel.month);
        }
        let today = ScheduleSelection::from_unix(now, offset);

        // Atalhos estilo Telegram.
        ui.horizontal(|ui| {
            if tg_btn(ui, p, "Hoje").clicked() {
                sel = ScheduleSelection::shortcut_today(now, offset, sel.hour, sel.minute);
                self.sched_view = (sel.year, sel.month);
            }
            if tg_btn(ui, p, "Amanhã").clicked() {
                sel = ScheduleSelection::shortcut_tomorrow(now, offset, sel.hour, sel.minute);
                self.sched_view = (sel.year, sel.month);
            }
            if tg_btn(ui, p, "Daqui a 1 hora").clicked() {
                sel = ScheduleSelection::from_unix(now + 3600, offset);
                self.sched_view = (sel.year, sel.month);
            }
        });

        // Cabeçalho do mês + navegação.
        let (view_year, view_month) = self.sched_view;
        ui.horizontal(|ui| {
            let can_prev = (view_year, view_month) > (today.year, today.month);
            if widgets::tg_button(ui, p, widgets::ButtonKind::Secondary, "◀", can_prev).clicked()
            {
                self.sched_view = shift_month(view_year, view_month, -1);
            }
            ui.label(
                RichText::new(format!("{} de {}", month_name_pt(view_month), view_year))
                    .font(theme::semibold(13.0))
                    .color(p.text),
            );
            if tg_btn(ui, p, "▶").clicked() {
                self.sched_view = shift_month(view_year, view_month, 1);
            }
        });
        ui.horizontal(|ui| {
            for day_name in ["seg", "ter", "qua", "qui", "sex", "sáb", "dom"] {
                ui.add_sized(
                    egui::vec2(38.0, 16.0),
                    egui::Label::new(RichText::new(day_name).color(p.muted).size(11.0)),
                );
            }
        });
        let grid = month_grid(view_year, view_month);
        for week in grid.chunks(7) {
            ui.horizontal(|ui| {
                for cell in week {
                    match cell {
                        Some(day) => {
                            let is_past = (view_year, view_month, *day)
                                < (today.year, today.month, today.day);
                            let is_selected =
                                (sel.year, sel.month, sel.day) == (view_year, view_month, *day);
                            let (cell, resp) = ui.allocate_exact_size(
                                egui::vec2(38.0, 30.0),
                                if is_past {
                                    egui::Sense::hover()
                                } else {
                                    egui::Sense::click()
                                },
                            );
                            let is_today = (today.year, today.month, today.day)
                                == (view_year, view_month, *day);
                            if is_selected {
                                ui.painter().circle_filled(cell.center(), 14.0, p.accent);
                            } else if resp.hovered() && !is_past {
                                ui.painter()
                                    .circle_filled(cell.center(), 14.0, p.menu_hover);
                            }
                            if is_today && !is_selected {
                                ui.painter().circle_stroke(
                                    cell.center(),
                                    14.0,
                                    egui::Stroke::new(1.0_f32, p.accent),
                                );
                            }
                            ui.painter().text(
                                cell.center(),
                                egui::Align2::CENTER_CENTER,
                                day.to_string(),
                                egui::FontId::proportional(13.0),
                                if is_selected {
                                    egui::Color32::WHITE
                                } else if is_past {
                                    p.menu_disabled
                                } else {
                                    p.text
                                },
                            );
                            if resp.hovered() && !is_past {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                sel.year = view_year;
                                sel.month = view_month;
                                sel.day = *day;
                            }
                        }
                        None => {
                            ui.add_sized(egui::vec2(38.0, 30.0), egui::Label::new(""));
                        }
                    }
                }
            });
        }

        // Hora/minuto.
        ui.horizontal(|ui| {
            ui.label(RichText::new("Hora:").color(p.text));
            if tg_btn(ui, p, "−").clicked() {
                sel.hour = (sel.hour + 23) % 24;
            }
            ui.label(
                RichText::new(format!("{:02}", sel.hour))
                    .font(theme::semibold(14.0))
                    .color(p.text),
            );
            if tg_btn(ui, p, "+").clicked() {
                sel.hour = (sel.hour + 1) % 24;
            }
            ui.label(RichText::new(":").color(p.text));
            if tg_btn(ui, p, "−").clicked() {
                sel.minute = (sel.minute + 55) % 60;
            }
            ui.label(
                RichText::new(format!("{:02}", sel.minute))
                    .font(theme::semibold(14.0))
                    .color(p.text),
            );
            if tg_btn(ui, p, "+").clicked() {
                sel.minute = (sel.minute + 5) % 60;
            }
            widgets::toggle_row(ui, p, "Silenciosa (sem notificação)", &mut self.silent);
        });
        self.sched_sel = Some(sel);

        let validation = sel.validate(now, offset);
        match &validation {
            Ok(unix) => {
                ui.label(
                    RichText::new(format!(
                        "Enviar em {:02}/{:02}/{} às {:02}:{:02} ({})",
                        sel.day,
                        sel.month,
                        sel.year,
                        sel.hour,
                        sel.minute,
                        time_until(*unix, now)
                    ))
                    .color(p.muted)
                    .size(13.0),
                );
            }
            Err(e) => {
                ui.label(RichText::new(e.to_string()).color(p.danger).size(13.0));
            }
        }
        let can_send =
            validation.is_ok() && !chat.is_empty() && !self.schedule_text.trim().is_empty();
        ui.horizontal(|ui| {
            if widgets::tg_button(ui, p, widgets::ButtonKind::Primary, "Agendar", can_send)
                .clicked()
            {
                if let Ok(unix) = validation {
                    out.push(SurfaceAction::Send(SurfaceCommand::SendScheduled {
                        chat_id: chat.to_string(),
                        text: self.schedule_text.clone(),
                        schedule_date: Some(unix),
                        silent: self.silent,
                    }));
                    self.schedule_text.clear();
                }
            }
            if widgets::tg_button(
                ui,
                p,
                widgets::ButtonKind::Secondary,
                "Enviar agora",
                !chat.is_empty() && !self.schedule_text.trim().is_empty(),
            )
            .clicked()
            {
                out.push(SurfaceAction::Send(SurfaceCommand::SendScheduled {
                    chat_id: chat.to_string(),
                    text: self.schedule_text.clone(),
                    schedule_date: None,
                    silent: self.silent,
                }));
                self.schedule_text.clear();
            }
        });

        ui.separator();
        if tg_btn(ui, p, "Ver agendadas").clicked() && !chat.is_empty() {
            out.push(SurfaceAction::Send(SurfaceCommand::LoadScheduled {
                chat_id: chat.to_string(),
            }));
        }
        for item in self.scheduled.clone() {
            let when = ScheduleSelection::from_unix(item.date, offset);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{:02}/{:02} {:02}:{:02}{} — {}",
                        when.day,
                        when.month,
                        when.hour,
                        when.minute,
                        if item.silent { " 🔕" } else { "" },
                        if item.text.is_empty() && item.has_media {
                            "[mídia]"
                        } else {
                            item.text.as_str()
                        }
                    ))
                    .color(p.text)
                    .size(13.0),
                );
                if tg_btn(ui, p, "Enviar agora").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::SendScheduledNow {
                        chat_id: chat.to_string(),
                        message_ids: vec![item.id],
                    }));
                }
                if tg_btn(ui, p, "Apagar").clicked() && !chat.is_empty() {
                    out.push(SurfaceAction::Send(SurfaceCommand::DeleteScheduled {
                        chat_id: chat.to_string(),
                        message_ids: vec![item.id],
                    }));
                }
            });
        }
    }

    fn tab_accounts(&mut self, ui: &mut egui::Ui, p: Palette, out: &mut Vec<SurfaceAction>) {
        ui.label(
            RichText::new("Múltiplas contas")
                .font(theme::semibold(13.0))
                .color(p.text),
        );
        if tg_btn(ui, p, "Carregar contas").clicked() {
            out.push(SurfaceAction::Send(SurfaceCommand::ListAccounts));
        }
        for account in self.accounts.clone() {
            ui.horizontal(|ui| {
                let active = self.active_account.as_deref() == Some(account.id.as_str());
                ui.label(
                    RichText::new(format!(
                        "{}{}",
                        if active { "★ " } else { "" },
                        account.label
                    ))
                    .color(p.text),
                );
                if !active && tg_btn(ui, p, "Usar").clicked() {
                    out.push(SurfaceAction::Send(SurfaceCommand::SwitchAccount {
                        id: account.id.clone(),
                    }));
                }
                if tg_btn(ui, p, "Remover").clicked() {
                    out.push(SurfaceAction::Send(SurfaceCommand::RemoveAccount {
                        id: account.id.clone(),
                    }));
                }
            });
        }
        ui.horizontal(|ui| {
            widgets::text_field_underline(
                ui,
                p,
                &mut self.new_account_label,
                "Nome da nova conta",
                false,
            );
            if tg_btn(ui, p, "Adicionar conta").clicked()
                && !self.new_account_label.trim().is_empty()
            {
                out.push(SurfaceAction::Send(SurfaceCommand::AddAccount {
                    label: self.new_account_label.clone(),
                }));
                self.new_account_label.clear();
            }
        });
        ui.label(
            RichText::new("Trocar/adicionar reconecta com a sessão daquela conta (login se nova).")
                .color(p.muted)
                .size(12.0),
        );
    }
}

fn admin_rights_checkboxes(ui: &mut egui::Ui, p: Palette, r: &mut AdminRights) {
    let fields: [(&str, &mut bool); 19] = [
        ("Alterar informações", &mut r.change_info),
        ("Postar mensagens", &mut r.post_messages),
        ("Editar mensagens", &mut r.edit_messages),
        ("Apagar mensagens", &mut r.delete_messages),
        ("Banir usuários", &mut r.ban_users),
        ("Convidar usuários", &mut r.invite_users),
        ("Fixar mensagens", &mut r.pin_messages),
        ("Adicionar admins", &mut r.add_admins),
        ("Admin anônimo", &mut r.anonymous),
        ("Gerenciar chamadas", &mut r.manage_call),
        ("Outras ações", &mut r.other),
        ("Gerenciar tópicos", &mut r.manage_topics),
        ("Postar histórias", &mut r.post_stories),
        ("Editar histórias", &mut r.edit_stories),
        ("Apagar histórias", &mut r.delete_stories),
        ("Mensagens diretas", &mut r.manage_direct_messages),
        ("Gerenciar cargos", &mut r.manage_ranks),
        ("Peers vinculados", &mut r.manage_linked_peers),
        ("Mensagens de boas-vindas", &mut r.manage_welcome_messages),
    ];
    checkbox_grid(ui, p, fields);
}

fn banned_rights_checkboxes(
    ui: &mut egui::Ui,
    p: Palette,
    r: &mut BannedRights,
    include_view: bool,
) {
    let mut fields: Vec<(&str, &mut bool)> = Vec::new();
    if include_view {
        fields.push(("Ver mensagens (bane)", &mut r.view_messages));
    }
    fields.extend([
        ("Enviar mensagens", &mut r.send_messages),
        ("Enviar mídia", &mut r.send_media),
        ("Stickers", &mut r.send_stickers),
        ("GIFs", &mut r.send_gifs),
        ("Jogos", &mut r.send_games),
        ("Inline", &mut r.send_inline),
        ("Links", &mut r.embed_links),
        ("Enquetes", &mut r.send_polls),
        ("Alterar informações", &mut r.change_info),
        ("Convidar usuários", &mut r.invite_users),
        ("Fixar mensagens", &mut r.pin_messages),
        ("Gerenciar tópicos", &mut r.manage_topics),
        ("Fotos", &mut r.send_photos),
        ("Vídeos", &mut r.send_videos),
        ("Vídeos redondos", &mut r.send_roundvideos),
        ("Áudios", &mut r.send_audios),
        ("Voz", &mut r.send_voices),
        ("Documentos", &mut r.send_docs),
        ("Texto puro", &mut r.send_plain),
        ("Editar cargo", &mut r.edit_rank),
        ("Reações", &mut r.send_reactions),
        ("Peers vinculados", &mut r.manage_linked_peers),
    ]);
    checkbox_grid(ui, p, fields);
}

fn checkbox_grid<'a>(
    ui: &mut egui::Ui,
    p: Palette,
    fields: impl IntoIterator<Item = (&'a str, &'a mut bool)>,
) {
    let mut fields: Vec<_> = fields.into_iter().collect();
    for pair in fields.chunks_mut(2) {
        ui.horizontal(|ui| {
            for (label, value) in pair {
                widgets::checkbox_round(ui, p, value, label);
                ui.add_space(10.0);
            }
        });
        ui.add_space(4.0);
    }
}

/// "há 5 min" / "há 2 h" / "há 3 d" (puro).
fn time_ago(date_unix: i64, now: i64) -> String {
    let diff = (now - date_unix).max(0);
    if diff < 60 {
        "agora".to_string()
    } else if diff < 3600 {
        format!("há {} min", diff / 60)
    } else if diff < 86_400 {
        format!("há {} h", diff / 3600)
    } else {
        format!("há {} d", diff / 86_400)
    }
}

/// "em 5 min" / "em 2 h" / "em 3 d" (puro).
fn time_until(date_unix: i64, now: i64) -> String {
    let diff = (date_unix - now).max(0);
    if diff < 60 {
        format!("em {diff}s")
    } else if diff < 3600 {
        format!("em {} min", diff / 60)
    } else if diff < 86_400 {
        format!("em {} h", diff / 3600)
    } else {
        format!("em {} d", diff / 86_400)
    }
}

/// Duração de vídeo "0:12" (puro).
fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as i64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Offset local em segundos (jiff, mesma fonte do main).
fn local_offset_secs() -> i64 {
    i64::from(jiff::Zoned::now().offset().seconds())
}

fn key_label(key: PrivacyKeyKind) -> &'static str {
    match key {
        PrivacyKeyKind::Photo => "Foto",
        PrivacyKeyKind::Online => "Online",
        PrivacyKeyKind::Phone => "Telefone",
        PrivacyKeyKind::Forward => "Encaminhamento",
        PrivacyKeyKind::Calls => "Chamadas",
        PrivacyKeyKind::Groups => "Grupos",
    }
}

fn rule_label(rule: PrivacyRuleKind) -> &'static str {
    match rule {
        PrivacyRuleKind::Everyone => "Todos",
        PrivacyRuleKind::Contacts => "Contatos",
        PrivacyRuleKind::Nobody => "Ninguém",
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_navega_pausa_e_avanca() {
        let mut player = StoryPlayer::new(0);
        assert_eq!(player.tick(2.0, 5.0, 3), PlayerTick::Stay);
        assert_eq!(player.progress(5.0), 0.4);
        player.paused = true;
        assert_eq!(
            player.tick(10.0, 5.0, 3),
            PlayerTick::Stay,
            "pausado não avança"
        );
        player.paused = false;
        assert_eq!(player.tick(3.0, 5.0, 3), PlayerTick::Next);
        assert_eq!(player.index, 1);
        assert_eq!(player.elapsed, 0.0);
        // Voltar no meio (>2s) reinicia a atual; no início, volta.
        player.elapsed = 3.0;
        assert!(player.prev());
        assert_eq!(player.index, 1);
        assert!(player.prev());
        assert_eq!(player.index, 0);
        assert!(!player.prev());
        assert!(player.next(3));
        assert!(player.next(3));
        assert!(!player.next(3), "última: next não move");
        assert_eq!(player.tick(5.0, 5.0, 3), PlayerTick::Close);
    }

    #[test]
    fn formatos_de_tempo() {
        assert_eq!(time_ago(1000, 1030), "agora");
        assert_eq!(time_ago(1000, 1000 + 300), "há 5 min");
        assert_eq!(time_ago(1000, 1000 + 7200), "há 2 h");
        assert_eq!(time_until(1000 + 3600, 1000), "em 1 h");
        assert_eq!(format_duration(12.4), "0:12");
        assert_eq!(format_duration(125.0), "2:05");
    }
}

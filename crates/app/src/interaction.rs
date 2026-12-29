//! Polimento de interação + performance percebida (frente 5/6).
//!
//! Módulo transversal: curvas/timings oficiais do Telegram Desktop
//! (spec `docs/UI-FIDELITY-SPEC.md` §4), física de scroll, limites de
//! painéis/janela, cache de alturas p/ virtualização do histórico e
//! medição de frame (`TG_PERF=1`). Não desenha layout: quem chama
//! aplica os valores nos painéis/bolhas que já existem.
//!
//! Timings (ms, tokens do fonte oficial): micro 120
//! (`universalDuration`), fade/modal/menu/topbar 200 (`boxDuration`,
//! `defaultPopupMenu` abrir; fechar 150), slide de seção 240 com
//! deslocamento 100 (`slideDuration/slideShift`, easeOutCirc),
//! ripple 650/200, reveal de item novo 150 (`kItemRevealDuration`),
//! scrollbar some após 1000 parado com fade 150
//! (`defaultScrollArea.duration/hiding`), tooltip após 500.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::theme::{anim, metrics};

/// Durações oficiais que faltavam em `theme::anim` (segundos).
pub mod dur {
    /// Reveal da bolha nova (`kItemRevealDuration`).
    pub const ITEM_REVEAL: f32 = 0.150;
    /// Slide de pasta (`dialogsFilterSlideDuration`).
    pub const FOLDER_SLIDE: f32 = 0.200;
    /// Swipe de pasta (`dialogsFilterSwipeDuration`).
    #[allow(dead_code)] // token oficial, gesto ainda sem consumidor
    pub const FOLDER_SWIPE: f32 = 0.140;
    /// Data flutuante do histórico (`historyDateFadeDuration`).
    #[allow(dead_code)] // token oficial, data flutuante ainda sem consumidor
    pub const DATE_FADE: f32 = 0.200;
    /// Destaque de mensagem: fade-in (`activeFadeInDuration`).
    pub const HIGHLIGHT_IN: f32 = 0.500;
    /// Destaque de mensagem: fade-out (`activeFadeOutDuration`).
    pub const HIGHLIGHT_OUT: f32 = 3.000;
    /// X de cancelar busca (`dialogsCancelSearch.duration`).
    #[allow(dead_code)] // token oficial, X da busca ainda sem consumidor
    pub const CANCEL_SEARCH: f32 = 0.150;
    /// Largura da lista ao colapsar (`dialogsWidthDuration`).
    #[allow(dead_code)] // token oficial, colapso da lista ainda sem consumidor
    pub const LIST_WIDTH: f32 = 0.120;
    /// Troca de tema (crossfade curto; o oficial troca sem flash).
    pub const THEME: f32 = 0.200;
}

// ------------------------------------------------------------------ easing

fn clamp01(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

/// `easeOutCirc` do Qt — curva do slide de seção/gaveta oficial.
pub fn ease_out_circ(t: f32) -> f32 {
    let t = clamp01(t) - 1.0;
    (1.0 - t * t).max(0.0).sqrt()
}

/// `easeOutCubic` — ripple, reveal, scroll animado curto.
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = 1.0 - clamp01(t);
    1.0 - t * t * t
}

/// `easeOutQuart` — assentamento de painel/modal.
pub fn ease_out_quart(t: f32) -> f32 {
    let t = 1.0 - clamp01(t);
    1.0 - t * t * t * t
}

/// `easeInOutCirc` — micro-transições reversíveis (toggle, largura).
#[allow(dead_code)] // curva oficial testada, sem consumidor ainda
pub fn ease_in_out_circ(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        (1.0 - (1.0 - 4.0 * t * t).max(0.0).sqrt()) / 2.0
    } else {
        ((1.0 - (2.0 - 2.0 * t).powi(2)).max(0.0).sqrt() + 1.0) / 2.0
    }
}

/// Curva do painel de menu popup (`defaultPanelAnimation`): começa
/// com opacidade 0.2, largura 0.5→1 nos primeiros 60% do tempo e
/// altura 0.3→1 nos primeiros 90%. Retorna (opacidade, escala_x,
/// escala_y) p/ `t` linear 0..=1 (abrir 200ms; fechar usa o inverso
/// em 150ms).
pub fn menu_panel(t: f32) -> (f32, f32, f32) {
    let t = clamp01(t);
    let opacity = 0.2 + 0.8 * ease_out_cubic(t);
    let sx = 0.5 + 0.5 * ease_out_cubic(t / 0.6);
    let sy = 0.3 + 0.7 * ease_out_cubic(t / 0.9);
    (opacity, sx.min(1.0), sy.min(1.0))
}

/// Escala do box/modal ao abrir: 0.96→1 com easeOutQuart em 200ms.
pub fn modal_scale(t: f32) -> f32 {
    0.96 + 0.04 * ease_out_quart(t)
}

/// Reveal da bolha nova (150ms): (opacidade, deslocamento Y em px
/// p/ baixo no início). A altura total não muda — sem salto de
/// scroll, a bolha assenta de +12px p/ 0 esmaecendo.
pub fn bubble_reveal(age_secs: f32) -> (f32, f32) {
    let t = clamp01(age_secs / dur::ITEM_REVEAL);
    let e = ease_out_cubic(t);
    (e, 12.0 * (1.0 - e))
}

/// Shake de erro (`shakeDuration` 300ms, `shakeShift` 4px):
/// deslocamento X senoidal amortecido.
#[allow(dead_code)] // shake oficial testado, login ainda não consome
pub fn shake_offset(age_secs: f32) -> f32 {
    if !(0.0..=anim::SHAKE).contains(&age_secs) {
        return 0.0;
    }
    let t = age_secs / anim::SHAKE;
    (t * std::f32::consts::TAU * 2.0).sin() * 4.0 * (1.0 - t)
}

/// Alpha do tooltip: aparece após `TOOLTIP_DELAY` (500ms) com fade
/// micro (120ms); some na hora ao sair (quem chama zera a idade).
#[allow(dead_code)] // alpha oficial testado, tooltip usa fade próprio
pub fn tooltip_alpha(hover_age_secs: f32) -> f32 {
    ease_out_cubic((hover_age_secs - anim::TOOLTIP_DELAY) / anim::MICRO)
}

/// Alpha do destaque de mensagem (jump): fade-in 500ms, segura,
/// fade-out 3000ms. `age` desde o jump.
pub fn highlight_alpha(age_secs: f32) -> f32 {
    if age_secs < 0.0 {
        0.0
    } else if age_secs < dur::HIGHLIGHT_IN {
        age_secs / dur::HIGHLIGHT_IN
    } else {
        (1.0 - (age_secs - dur::HIGHLIGHT_IN) / dur::HIGHLIGHT_OUT).clamp(0.0, 1.0)
    }
}

// -------------------------------------------------------------- transição

/// Transição reversível 0..=1 (drawer, painel, modal): avança em
/// direção ao alvo com a duração oficial; inverter no meio não
/// salta. Com animações desligadas, salta direto ao alvo.
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)] // transição oficial testada, painéis usam animate_* do egui
pub struct Transition {
    pub value: f32,
    pub target: f32,
}

#[allow(dead_code)]
impl Transition {
    pub fn new(value: f32) -> Self {
        Self {
            value: clamp01(value),
            target: clamp01(value),
        }
    }

    pub fn set(&mut self, open: bool) {
        self.target = if open { 1.0 } else { 0.0 };
    }

    /// Avança `dt` segundos; retorna `true` se ainda está animando
    /// (quem chama pede repaint).
    pub fn advance(&mut self, dt: f32, duration: f32, animations: bool) -> bool {
        if !animations || duration <= 0.0 {
            self.value = self.target;
            return false;
        }
        let step = dt.max(0.0) / duration;
        if self.value < self.target {
            self.value = (self.value + step).min(self.target);
        } else if self.value > self.target {
            self.value = (self.value - step).max(self.target);
        }
        self.animating()
    }

    pub fn animating(&self) -> bool {
        (self.value - self.target).abs() > f32::EPSILON
    }

    pub fn visible(&self) -> bool {
        self.value > 0.0 || self.target > 0.0
    }
}

// ------------------------------------------------------------------ scroll

/// Duração do scroll animado (jump/ir-ao-fim/PageUp): cresce com a
/// distância e satura — perto é rápido (150ms), longe não arrasta
/// (teto 420ms), como o assentamento do oficial.
pub fn scroll_duration(distance_px: f32) -> f32 {
    let d = distance_px.abs();
    (0.150 + d / 4000.0).clamp(0.150, 0.420)
}

/// Scroll animado até um offset absoluto (easeOutCirc). Cancelado
/// por gesto do usuário (roda/drag) — quem chama chama `cancel`.
#[derive(Clone, Copy, Debug)]
pub struct ScrollAnim {
    pub from: f32,
    pub to: f32,
    pub started: Instant,
    pub duration: f32,
}

impl ScrollAnim {
    pub fn new(from: f32, to: f32, animations: bool) -> Self {
        Self {
            from,
            to,
            started: Instant::now(),
            duration: if animations {
                scroll_duration(to - from)
            } else {
                0.0
            },
        }
    }

    /// Offset no instante `now`; `None` quando terminou (vale `to`).
    pub fn offset_at(&self, now: Instant) -> Option<f32> {
        if self.duration <= 0.0 {
            return None;
        }
        let t = now.duration_since(self.started).as_secs_f32() / self.duration;
        if t >= 1.0 {
            None
        } else {
            Some(self.from + (self.to - self.from) * ease_out_circ(t))
        }
    }
}

/// Inércia (fling) do scroll: velocidade decai exponencialmente
/// (tau ~180ms, sensação do oficial/trackpad). `step` devolve o
/// deslocamento do frame e diz se ainda vale pedir repaint.
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)] // inércia testada, scroll usa física do egui/trackpad
pub struct Inertia {
    pub velocity: f32, // px/s
}

#[allow(dead_code)]
impl Inertia {
    pub fn fling(&mut self, velocity_px_s: f32) {
        self.velocity = velocity_px_s.clamp(-6000.0, 6000.0);
    }

    pub fn stop(&mut self) {
        self.velocity = 0.0;
    }

    pub fn step(&mut self, dt: f32) -> Option<f32> {
        if self.velocity.abs() < 12.0 || dt <= 0.0 {
            self.velocity = 0.0;
            return None;
        }
        let delta = self.velocity * dt;
        self.velocity *= (-dt / 0.180).exp();
        Some(delta)
    }
}

/// Multiplicador da roda com Shift (oficial: Shift+roda acelera o
/// scroll vertical em vez de virar horizontal como no egui stock).
pub const SHIFT_WHEEL_FACTOR: f32 = 4.0;

/// Alpha da scrollbar oficial: cheia rolando/hover, some após
/// 1000ms parado com fade de 150ms.
pub fn scrollbar_alpha(secs_since_scroll: f32, hovered: bool) -> f32 {
    if hovered || secs_since_scroll <= anim::SCROLL_HIDE_AFTER {
        1.0
    } else {
        (1.0 - (secs_since_scroll - anim::SCROLL_HIDE_AFTER) / anim::SCROLL_FADE).clamp(0.0, 1.0)
    }
}

// -------------------------------------------------------- geometria/painéis

/// Largura da lista clampada nos limites oficiais (260–540).
pub fn clamp_list_width(w: f32) -> f32 {
    w.clamp(metrics::LIST_MIN, metrics::LIST_MAX)
}

/// Largura da 3ª coluna (info) nos limites oficiais (292–392).
pub fn clamp_info_width(w: f32) -> f32 {
    w.clamp(292.0, 392.0)
}

/// Largura padrão da lista: razão 5/14 da área útil (sem o trilho
/// de pastas), clampada — ou a largura lembrada do usuário.
pub fn list_default_width(window_w: f32, rail_w: f32, remembered: Option<f32>) -> f32 {
    if let Some(w) = remembered {
        return clamp_list_width(w);
    }
    clamp_list_width((window_w - rail_w).max(0.0) * metrics::LIST_RATIO)
}

/// Abaixo disto o layout vira 1 coluna: trilho (72) + lista mínima
/// (260) + conversa mínima (380) = 712 com trilho, 640 sem.
pub fn narrow_breakpoint(has_rail: bool) -> f32 {
    let rail = if has_rail { metrics::FOLDER_RAIL } else { 0.0 };
    rail + metrics::LIST_MIN + 380.0
}

/// Tamanho mínimo da janela oficial.
pub const WINDOW_MIN: [f32; 2] = [380.0, 480.0];
/// Tamanho padrão da janela oficial.
pub const WINDOW_DEFAULT: [f32; 2] = [800.0, 600.0];

// ------------------------------------------------- virtualização (alturas)

/// Altura medida de uma bolha + impressão digital do conteúdo que
/// afeta a altura. Se a impressão ou a largura mudam, remede.
#[derive(Clone, Copy, Debug)]
pub struct CachedHeight {
    pub height: f32,
    pub fingerprint: u64,
    pub width: f32,
}

/// Cache de alturas do histórico: depois da 1ª medição, bolhas fora
/// da viewport (+overscan) viram espaço exato sem layout/pintura —
/// scroll longo e digitação não pagam o histórico inteiro.
#[derive(Default)]
pub struct HeightCache {
    map: HashMap<(String, i32), CachedHeight>,
}

impl HeightCache {
    /// Altura válida p/ (chat,msg) nesta largura/impressão, se houver.
    pub fn get(&self, chat: &str, id: i32, fingerprint: u64, width: f32) -> Option<f32> {
        let entry = self.map.get(&(chat.to_string(), id))?;
        if entry.fingerprint == fingerprint && (entry.width - width).abs() <= 1.0 {
            Some(entry.height)
        } else {
            None
        }
    }

    pub fn put(&mut self, chat: &str, id: i32, fingerprint: u64, width: f32, height: f32) {
        // Teto simples: histórico paginado cresce sem limite; ao
        // passar de ~20k bolhas, limpa (remede no próximo frame).
        if self.map.len() > 20_000 {
            self.map.clear();
        }
        self.map.insert(
            (chat.to_string(), id),
            CachedHeight {
                height,
                fingerprint,
                width,
            },
        );
    }

    #[allow(dead_code)] // diagnóstico/teste
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[allow(dead_code)] // diagnóstico/teste
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Impressão digital barata do que muda a altura da bolha (texto,
/// entidades, mídia, reações, reply, edição, escala de fonte).
/// Não é hash criptográfico — é chave de invalidação de layout.
pub fn bubble_fingerprint(parts: &[u64]) -> u64 {
    // FNV-1a 64.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// Altura estimada de uma bolha ainda não medida (placeholder de
/// virtualização na 1ª abertura de histórico grande): linhas pelo
/// comprimento do texto + mídia/reply/reações. Ao entrar na
/// viewport a bolha é medida de verdade e o cache assume.
pub fn estimate_bubble_height(
    text_chars: usize,
    avail_width: f32,
    has_media: bool,
    has_reply_or_forward: bool,
    has_reactions: bool,
) -> f32 {
    let content_w = (avail_width.min(502.0) - 72.0 - 22.0).max(120.0);
    let chars_per_line = (content_w / 6.5).max(10.0);
    let lines = (text_chars as f32 / chars_per_line).ceil().max(1.0);
    let mut height = lines * 18.0 + 24.0;
    if has_media {
        height += 240.0;
    }
    if has_reply_or_forward {
        height += 36.0;
    }
    if has_reactions {
        height += 28.0;
    }
    height
}

/// Janela visível (índices) de uma lista de alturas variáveis, com
/// overscan em px dos dois lados. Retorna (início, fim-exclusivo,
/// altura do espaço antes do início).
#[allow(dead_code)] // janela testada; histórico virtualiza inline
pub fn visible_window(
    heights: &[f32],
    offset: f32,
    viewport_h: f32,
    overscan: f32,
) -> (usize, usize, f32) {
    let top = (offset - overscan).max(0.0);
    let bottom = offset + viewport_h + overscan;
    let mut y = 0.0_f32;
    let mut start = heights.len();
    let mut end = heights.len();
    let mut space_before = 0.0_f32;
    for (i, h) in heights.iter().enumerate() {
        if start == heights.len() && y + h > top {
            start = i;
            space_before = y;
        }
        if y >= bottom {
            end = i;
            break;
        }
        y += h;
    }
    if start == heights.len() {
        start = heights.len();
        space_before = y;
    }
    (start, end.max(start), space_before)
}

// -------------------------------------------------------------------- perf

/// Estatísticas de frame (anel das últimas 240 amostras de CPU do
/// `update()`), p/ medir abertura/troca de chat/scroll/digitação.
#[derive(Default)]
pub struct FrameStats {
    samples: Vec<f32>, // ms
    next: usize,
}

impl FrameStats {
    pub fn push(&mut self, ms: f32) {
        if self.samples.len() < 240 {
            self.samples.push(ms);
        } else {
            self.samples[self.next] = ms;
            self.next = (self.next + 1) % 240;
        }
    }

    pub fn count(&self) -> usize {
        self.samples.len()
    }

    fn percentile(&self, q: f32) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((sorted.len() - 1) as f32 * q).round() as usize;
        sorted[idx]
    }

    pub fn mean(&self) -> f32 {
        if self.samples.is_empty() {
            0.0
        } else {
            self.samples.iter().sum::<f32>() / self.samples.len() as f32
        }
    }

    pub fn p50(&self) -> f32 {
        self.percentile(0.50)
    }

    pub fn p95(&self) -> f32 {
        self.percentile(0.95)
    }

    pub fn max(&self) -> f32 {
        self.samples.iter().copied().fold(0.0, f32::max)
    }

    /// Frames acima do orçamento de 60fps (16.7ms).
    pub fn over_budget(&self) -> usize {
        self.samples.iter().filter(|ms| **ms > 16.7).count()
    }
}

/// Sonda de performance opt-in (`TG_PERF=1`): imprime em stderr a
/// cada 90 frames e marca abertura/troca de chat. Sem a env, custo
/// é um `bool` por frame.
pub struct PerfProbe {
    pub enabled: bool,
    pub stats: FrameStats,
    frames: u64,
    boot_at: Instant,
    first_frame_done: bool,
    switch_at: Option<Instant>,
}

impl Default for PerfProbe {
    fn default() -> Self {
        Self {
            enabled: std::env::var_os("TG_PERF").is_some(),
            stats: FrameStats::default(),
            frames: 0,
            boot_at: Instant::now(),
            first_frame_done: false,
            switch_at: None,
        }
    }
}

impl PerfProbe {
    pub fn mark_switch(&mut self) {
        if self.enabled {
            self.switch_at = Some(Instant::now());
        }
    }

    /// Fecha um frame: `cpu` = tempo do `update()`, contexto p/
    /// correlacionar (chats na lista, msgs no histórico aberto).
    pub fn frame(&mut self, cpu: Duration, chats: usize, history_msgs: usize) {
        if !self.enabled {
            return;
        }
        self.frames += 1;
        if !self.first_frame_done {
            self.first_frame_done = true;
            eprintln!(
                "[perf] abertura: 1º frame em {:.1}ms (cpu {:.2}ms) chats={} msgs={}",
                self.boot_at.elapsed().as_secs_f32() * 1000.0,
                cpu.as_secs_f32() * 1000.0,
                chats,
                history_msgs
            );
        }
        if let Some(at) = self.switch_at.take() {
            eprintln!(
                "[perf] troca de chat: frame em {:.1}ms (cpu {:.2}ms) msgs={}",
                at.elapsed().as_secs_f32() * 1000.0,
                cpu.as_secs_f32() * 1000.0,
                history_msgs
            );
        }
        self.stats.push(cpu.as_secs_f32() * 1000.0);
        if self.frames.is_multiple_of(90) {
            eprintln!(
                "[perf] frames={} cpu mean={:.2}ms p50={:.2} p95={:.2} max={:.2} >16.7ms={}/{} chats={} msgs={}",
                self.frames,
                self.stats.mean(),
                self.stats.p50(),
                self.stats.p95(),
                self.stats.max(),
                self.stats.over_budget(),
                self.stats.count(),
                chats,
                history_msgs
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn easing_endpoints_and_shape() {
        for f in [
            ease_out_circ,
            ease_out_cubic,
            ease_out_quart,
            ease_in_out_circ,
        ] {
            assert!(near(f(0.0), 0.0));
            assert!(near(f(1.0), 1.0));
            assert!(f(0.5) > 0.5 || near(f(0.5), 0.5));
        }
        // easeOutCirc é a mais rápida no começo (slide oficial).
        assert!(ease_out_circ(0.25) > ease_out_cubic(0.25));
        assert!(near(ease_in_out_circ(0.5), 0.5));
    }

    #[test]
    fn menu_panel_official_curve() {
        let (op, sx, sy) = menu_panel(0.0);
        assert!(near(op, 0.2) && near(sx, 0.5) && near(sy, 0.3));
        // Largura fecha em 60% do tempo, altura em 90%.
        assert!(near(menu_panel(0.6).1, 1.0));
        assert!(menu_panel(0.6).2 < 1.0);
        assert!(near(menu_panel(0.9).2, 1.0));
        let (op, sx, sy) = menu_panel(1.0);
        assert!(near(op, 1.0) && near(sx, 1.0) && near(sy, 1.0));
    }

    #[test]
    fn reveal_shake_tooltip_highlight_timings() {
        assert!(near(bubble_reveal(0.0).0, 0.0));
        assert!(near(bubble_reveal(dur::ITEM_REVEAL).0, 1.0));
        assert!(near(bubble_reveal(dur::ITEM_REVEAL).1, 0.0));
        assert_eq!(shake_offset(-0.1), 0.0);
        assert_eq!(shake_offset(anim::SHAKE + 0.1), 0.0);
        assert!(shake_offset(anim::SHAKE / 8.0).abs() > 1.0);
        assert_eq!(tooltip_alpha(anim::TOOLTIP_DELAY - 0.01), 0.0);
        assert!(near(tooltip_alpha(anim::TOOLTIP_DELAY + anim::MICRO), 1.0));
        assert!(near(highlight_alpha(dur::HIGHLIGHT_IN), 1.0));
        assert!(near(
            highlight_alpha(dur::HIGHLIGHT_IN + dur::HIGHLIGHT_OUT),
            0.0
        ));
    }

    #[test]
    fn transition_reverses_without_jump() {
        let mut tr = Transition::new(0.0);
        tr.set(true);
        assert!(tr.advance(0.12, 0.24, true));
        assert!(near(tr.value, 0.5));
        tr.set(false);
        assert!(tr.advance(0.06, 0.24, true));
        assert!(near(tr.value, 0.25));
        assert!(!tr.advance(1.0, 0.24, true));
        assert_eq!(tr.value, 0.0);
        // Animações desligadas: salta.
        tr.set(true);
        assert!(!tr.advance(0.0, 0.24, false));
        assert_eq!(tr.value, 1.0);
    }

    #[test]
    fn scroll_duration_and_anim() {
        assert!(near(scroll_duration(0.0), 0.150));
        assert!(scroll_duration(10_000.0) <= 0.420);
        assert!(scroll_duration(-500.0) > scroll_duration(100.0));
        let anim = ScrollAnim::new(0.0, 1000.0, true);
        let mid = anim
            .offset_at(anim.started + Duration::from_millis(100))
            .expect("meio da animação");
        assert!(mid > 500.0 && mid < 1000.0, "easeOutCirc adianta: {mid}");
        assert!(anim
            .offset_at(anim.started + Duration::from_secs(2))
            .is_none());
        let instant = ScrollAnim::new(0.0, 1000.0, false);
        assert!(instant.offset_at(Instant::now()).is_none());
    }

    #[test]
    fn inertia_decays_and_stops() {
        let mut inertia = Inertia::default();
        inertia.fling(2000.0);
        let mut total = 0.0;
        for _ in 0..600 {
            match inertia.step(1.0 / 60.0) {
                Some(d) => total += d,
                None => break,
            }
        }
        // Integral de v0*tau ≈ 2000*0.18 = 360px.
        assert!((total - 360.0).abs() < 40.0, "total={total}");
        assert_eq!(inertia.velocity, 0.0);
    }

    #[test]
    fn panel_geometry_official_limits() {
        assert_eq!(clamp_list_width(100.0), 260.0);
        assert_eq!(clamp_list_width(900.0), 540.0);
        assert_eq!(clamp_info_width(100.0), 292.0);
        assert_eq!(clamp_info_width(900.0), 392.0);
        assert_eq!(narrow_breakpoint(true), 712.0);
        assert_eq!(narrow_breakpoint(false), 640.0);
        // 1280 com trilho: (1280-72)*5/14 ≈ 431.
        assert!((list_default_width(1280.0, 72.0, None) - 431.4).abs() < 1.0);
        assert_eq!(list_default_width(1280.0, 72.0, Some(300.0)), 300.0);
        assert!((list_default_width(800.0, 0.0, None) - 285.7).abs() < 0.1);
    }

    #[test]
    fn height_cache_invalidates_on_fingerprint_or_width() {
        let mut cache = HeightCache::default();
        cache.put("3", 7, 111, 800.0, 64.0);
        assert_eq!(cache.get("3", 7, 111, 800.5), Some(64.0));
        assert_eq!(cache.get("3", 7, 222, 800.0), None);
        assert_eq!(cache.get("3", 7, 111, 700.0), None);
        assert_eq!(cache.get("3", 8, 111, 800.0), None);
        assert_ne!(bubble_fingerprint(&[1, 2]), bubble_fingerprint(&[2, 1]));
    }

    #[test]
    fn visible_window_with_overscan() {
        let heights = vec![50.0; 100];
        let (start, end, before) = visible_window(&heights, 1000.0, 500.0, 100.0);
        assert_eq!(start, 18); // 900/50
        assert_eq!(before, 900.0);
        assert_eq!(end, 32); // (1000+500+100)/50
        let (start, end, _) = visible_window(&heights, 0.0, 500.0, 0.0);
        assert_eq!((start, end), (0, 10));
        let (start, end, before) = visible_window(&heights, 99_999.0, 500.0, 0.0);
        assert_eq!((start, end), (100, 100));
        assert_eq!(before, 5000.0);
    }

    #[test]
    fn estimate_bubble_height_grows_with_content() {
        let short = estimate_bubble_height(5, 800.0, false, false, false);
        let long = estimate_bubble_height(500, 800.0, false, false, false);
        let media = estimate_bubble_height(5, 800.0, true, true, true);
        assert!(short >= 36.0 && long > short + 80.0);
        assert!(media > short + 250.0);
    }

    #[test]
    fn frame_stats_percentiles() {
        let mut stats = FrameStats::default();
        for i in 1..=100 {
            stats.push(i as f32);
        }
        assert!(near(stats.mean(), 50.5));
        assert!(near(stats.p50(), 50.0) || near(stats.p50(), 51.0));
        assert!(stats.p95() >= 95.0);
        assert_eq!(stats.max(), 100.0);
        assert_eq!(stats.over_budget(), 84); // 17..=100ms
    }

    #[test]
    fn scrollbar_alpha_official() {
        assert_eq!(scrollbar_alpha(0.5, false), 1.0);
        assert_eq!(scrollbar_alpha(5.0, true), 1.0);
        assert!(near(scrollbar_alpha(1.075, false), 0.5));
        assert_eq!(scrollbar_alpha(2.0, false), 0.0);
    }
}

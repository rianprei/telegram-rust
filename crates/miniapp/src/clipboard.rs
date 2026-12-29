//! `navigator.clipboard.writeText` real + `navigator.vibrate`
//! honesto para o mini app.
//!
//! Hoje o shim em `dom_extra.js` **finge**: `writeText` resolve a
//! Promise sem copiar nada e `vibrate` devolve `true` sempre. Este
//! módulo é a metade Rust da correção — sem conhecer egui (o crate
//! do motor não depende da UI):
//!
//! - **Escrita**: o JS enfileira pedidos ([`ClipboardQueue::request_write`]);
//!   o host egui drena a fila uma vez por frame chamando
//!   [`ClipboardQueue::pump`] com um closure que faz
//!   `ctx.copy_text(texto)` — só então o resultado sai como
//!   [`ClipboardOutcome`] e o motor resolve a Promise. Se o host
//!   nunca drenar (janela fechada), [`ClipboardQueue::fail_all`]
//!   rejeita tudo: Promise pendurada para sempre também é fingir.
//! - **Leitura**: assíncrona de verdade via [`ClipboardHost`]. O JS
//!   enfileira ([`ClipboardQueue::request_read`]) com o contexto de
//!   acesso (contexto seguro, foco, ativação do usuário); o host
//!   começa a leitura em [`ClipboardHost::begin_read`] — prompt de
//!   permissão, `ClipboardManager` do Android, arboard no desktop ou
//!   espera de um paste real do usuário ([`PasteEventHost`], o caminho
//!   nativo da egui) — e a fila pergunta em
//!   [`ClipboardHost::poll_read`] a cada frame até concluir, falhar
//!   ou expirar ([`READ_TIMEOUT_MS`]). Sem host ligado, a leitura
//!   rejeita `NotSupportedError` ([`read_text`] legado) — nunca
//!   resolve `""` fingindo clipboard vazio. Clipboard vazio de
//!   verdade, confirmado pelo host, resolve `""`.
//!   (`Telegram.WebApp.readTextFromClipboard` é outra rota, já
//!   existente na ponte; não confundir.)
//! - **Vibrate**: só devolve `true` se um host de vibração de
//!   verdade confirmar ([`VibrationHost`]). No desktop egui não há
//!   vibrador: [`UnsupportedVibration`] devolve `false`, que é o
//!   retorno honesto da spec quando não há suporte. Nada de mapear
//!   para haptic e fingir que vibrou pelo padrão pedido.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Teto do texto copiado por chamada (clipboard não é canal de dados).
pub const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;
/// Teto de pedidos aguardando o host drenar.
pub const MAX_PENDING_WRITES: usize = 16;
/// Teto de leituras aguardando o host (prompt/paste demoram; fila
/// grande de leitura é abuso, não uso).
pub const MAX_PENDING_READS: usize = 4;
/// Prazo de uma leitura (prompt de permissão ou paste do usuário).
/// Estourou: cancela no host e rejeita — Promise pendurada é fingir.
pub const READ_TIMEOUT_MS: u64 = 60_000;
/// Teto de trechos num padrão de vibração.
pub const MAX_VIBRATE_PATTERN: usize = 32;
/// Teto de cada trecho (ms) e do padrão inteiro (ms).
pub const MAX_VIBRATE_SEGMENT_MS: u64 = 10_000;
pub const MAX_VIBRATE_TOTAL_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardError {
    /// Host sem o recurso (leitura no egui, escrita sem host ligado).
    NaoSuportado(String),
    /// Texto acima do teto.
    GrandeDemais { limite: usize },
    /// Fila de pedidos cheia.
    FilaCheia,
    /// Página/host fechou antes de executar.
    Cancelado,
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardError::NaoSuportado(m) => write!(f, "clipboard não suportado: {m}"),
            ClipboardError::GrandeDemais { limite } => {
                write!(f, "texto acima de {limite} bytes para o clipboard")
            }
            ClipboardError::FilaCheia => write!(f, "fila de clipboard cheia"),
            ClipboardError::Cancelado => write!(f, "pedido de clipboard cancelado"),
        }
    }
}

impl std::error::Error for ClipboardError {}

/// Resultado de um pedido, para o motor resolver/rejeitar a Promise
/// do JS com o `id` que o shim gerou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardOutcome {
    pub id: u64,
    pub result: Result<(), ClipboardError>,
}

struct PendingWrite {
    id: u64,
    text: String,
}

/// Fila de `writeText` aguardando o frame do host. O motor guarda
/// uma por mini app; o host egui chama [`ClipboardQueue::pump`] a
/// cada frame (é quando o `egui::Context` existe).
#[derive(Default)]
pub struct ClipboardQueue {
    pending: VecDeque<PendingWrite>,
    pending_reads: VecDeque<PendingRead>,
}

struct PendingRead {
    id: u64,
    context: ClipboardAccessContext,
    /// `None` até o host começar; depois, relógio do host (ms).
    started_at_ms: Option<u64>,
}

impl ClipboardQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enfileira um `writeText`. Erro síncrono = rejeitar a Promise
    /// já (teto/fila), sem esperar o host.
    pub fn request_write(&mut self, id: u64, text: &str) -> Result<(), ClipboardError> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(ClipboardError::GrandeDemais {
                limite: MAX_CLIPBOARD_BYTES,
            });
        }
        if self.pending.len() >= MAX_PENDING_WRITES {
            return Err(ClipboardError::FilaCheia);
        }
        if self.pending.iter().any(|p| p.id == id) || self.pending_reads.iter().any(|p| p.id == id)
        {
            return Err(ClipboardError::Cancelado);
        }
        self.pending.push_back(PendingWrite {
            id,
            text: text.to_string(),
        });
        Ok(())
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_read_count(&self) -> usize {
        self.pending_reads.len()
    }

    /// Enfileira um `readText`. Erro síncrono = rejeitar a Promise já
    /// (contexto inseguro, fila cheia, id duplicado). Foco/ativação/
    /// permissão são avaliados no [`ClipboardQueue::pump_host`],
    /// quando o host (e a permissão dele) é conhecido.
    pub fn request_read(
        &mut self,
        id: u64,
        context: ClipboardAccessContext,
    ) -> Result<(), ClipboardReadError> {
        if !context.secure_context {
            return Err(ClipboardReadError::PermissaoNegada(
                "clipboard exige contexto seguro (https)".into(),
            ));
        }
        if self.pending_reads.len() >= MAX_PENDING_READS {
            return Err(ClipboardReadError::FilaCheia);
        }
        if self.pending.iter().any(|p| p.id == id) || self.pending_reads.iter().any(|p| p.id == id)
        {
            return Err(ClipboardReadError::Cancelado);
        }
        self.pending_reads.push_back(PendingRead {
            id,
            context,
            started_at_ms: None,
        });
        Ok(())
    }

    /// Frame do host com leitura: executa as escritas pendentes,
    /// começa as leituras novas (gate de permissão/foco/ativação) e
    /// colhe as que o host concluiu. `now_ms` é o relógio monotônico
    /// do host (o mesmo do tick do motor). Devolve os resultados de
    /// escrita e de leitura para o motor resolver as Promises.
    pub fn pump_host(
        &mut self,
        host: &mut dyn ClipboardHost,
        now_ms: u64,
    ) -> (Vec<ClipboardOutcome>, Vec<ClipboardReadOutcome>) {
        let mut writes = Vec::with_capacity(self.pending.len());
        while let Some(write) = self.pending.pop_front() {
            let result = host.write_text(&write.text);
            writes.push(ClipboardOutcome {
                id: write.id,
                result,
            });
        }
        let mut reads = Vec::new();
        let mut still_pending: VecDeque<PendingRead> = VecDeque::new();
        while let Some(mut read) = self.pending_reads.pop_front() {
            if read.started_at_ms.is_none() {
                match check_read_gate(host.read_permission(), &read.context) {
                    Ok(()) => match host.begin_read(read.id) {
                        Ok(()) => read.started_at_ms = Some(now_ms),
                        Err(e) => {
                            reads.push(ClipboardReadOutcome {
                                id: read.id,
                                result: Err(e),
                            });
                            continue;
                        }
                    },
                    Err(e) => {
                        reads.push(ClipboardReadOutcome {
                            id: read.id,
                            result: Err(e),
                        });
                        continue;
                    }
                }
            }
            match host.poll_read(read.id) {
                Some(Ok(text)) => {
                    let result = if text.len() > MAX_CLIPBOARD_BYTES {
                        Err(ClipboardReadError::GrandeDemais {
                            limite: MAX_CLIPBOARD_BYTES,
                        })
                    } else {
                        Ok(text)
                    };
                    reads.push(ClipboardReadOutcome {
                        id: read.id,
                        result,
                    });
                }
                Some(Err(e)) => reads.push(ClipboardReadOutcome {
                    id: read.id,
                    result: Err(e),
                }),
                None => {
                    let started = read.started_at_ms.unwrap_or(now_ms);
                    if now_ms.saturating_sub(started) > READ_TIMEOUT_MS {
                        host.cancel_read(read.id);
                        reads.push(ClipboardReadOutcome {
                            id: read.id,
                            result: Err(ClipboardReadError::Timeout),
                        });
                    } else {
                        still_pending.push_back(read);
                    }
                }
            }
        }
        self.pending_reads = still_pending;
        (writes, reads)
    }

    /// Janela fechando / host desligado: rejeita as leituras
    /// pendentes (e cancela no host, se houver um).
    pub fn fail_all_reads(
        &mut self,
        error: ClipboardReadError,
        host: Option<&mut dyn ClipboardHost>,
    ) -> Vec<ClipboardReadOutcome> {
        let mut host = host;
        self.pending_reads
            .drain(..)
            .map(|read| {
                if read.started_at_ms.is_some() {
                    if let Some(host) = host.as_deref_mut() {
                        host.cancel_read(read.id);
                    }
                }
                ClipboardReadOutcome {
                    id: read.id,
                    result: Err(error.clone()),
                }
            })
            .collect()
    }

    /// Executa todos os pedidos pendentes no host e devolve os
    /// resultados. O closure é a ligação com o egui:
    ///
    /// ```ignore
    /// // no frame do host (crates/app), com o ctx na mão:
    /// let outcomes = queue.pump(|texto| ctx.copy_text(texto));
    /// // outcomes -> motor resolve as Promises (__clipboard_resolve)
    /// ```
    ///
    /// `ctx.copy_text` não devolve erro: se o closure rodou, o texto
    /// foi entregue ao clipboard da plataforma e o resultado é `Ok`.
    pub fn pump(&mut self, mut copy_text: impl FnMut(String)) -> Vec<ClipboardOutcome> {
        let mut outcomes = Vec::with_capacity(self.pending.len());
        while let Some(write) = self.pending.pop_front() {
            copy_text(write.text);
            outcomes.push(ClipboardOutcome {
                id: write.id,
                result: Ok(()),
            });
        }
        outcomes
    }

    /// Host sem clipboard ligado (ou janela fechando): rejeita tudo
    /// que está pendente em vez de deixar Promise pendurada.
    pub fn fail_all(&mut self, error: ClipboardError) -> Vec<ClipboardOutcome> {
        self.pending
            .drain(..)
            .map(|write| ClipboardOutcome {
                id: write.id,
                result: Err(error.clone()),
            })
            .collect()
    }
}

/// Escrita direta quando o chamador já tem o mecanismo do host na
/// mão (mesma validação da fila, sem enfileirar).
pub fn write_text_with(
    text: &str,
    mut copy_text: impl FnMut(String),
) -> Result<(), ClipboardError> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(ClipboardError::GrandeDemais {
            limite: MAX_CLIPBOARD_BYTES,
        });
    }
    copy_text(text.to_string());
    Ok(())
}

/// Leitura síncrona legada: **não suportada** sem host. A leitura de
/// verdade é a assíncrona ([`ClipboardQueue::request_read`] +
/// [`ClipboardQueue::pump_host`] com um [`ClipboardHost`] do app).
/// Sem host ligado, o shim rejeita a Promise (nunca resolve `""`
/// fingindo vazio).
pub fn read_text() -> Result<String, ClipboardError> {
    Err(ClipboardError::NaoSuportado(
        "leitura de clipboard não disponível neste cliente; \
         use Telegram.WebApp.readTextFromClipboard"
            .into(),
    ))
}

// ---------------------------------------------------------------------------
// Leitura assíncrona via host (permissão, foco, ativação)
// ---------------------------------------------------------------------------

/// Contexto de acesso no momento do `readText()` do JS. O motor
/// preenche: mini app é sempre https (`secure_context`), foco da
/// janela/documento e ativação transitória (clique/tecla recente).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardAccessContext {
    pub secure_context: bool,
    pub document_focused: bool,
    pub user_activation: bool,
}

impl ClipboardAccessContext {
    pub fn new(document_focused: bool, user_activation: bool) -> Self {
        Self {
            secure_context: true,
            document_focused,
            user_activation,
        }
    }
}

/// Permissão de leitura que o host reporta para esta origem.
/// O host guarda a decisão por origem (nunca global para todos os
/// mini apps) e mostra o prompt atribuído à origem quando `Prompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardPermission {
    /// Usuário já autorizou esta origem (ou o gesto de paste é o
    /// consentimento, ver [`PasteEventHost`]).
    Granted,
    /// Precisa perguntar: `begin_read` mostra o prompt do host.
    Prompt,
    /// Usuário negou esta origem.
    Denied,
    /// Host sem leitura nenhuma (rejeita `NotSupportedError`).
    Unsupported,
}

/// Erro de leitura, com o nome da DOMException que o shim deve usar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardReadError {
    NaoSuportado(String),
    PermissaoNegada(String),
    GrandeDemais {
        limite: usize,
    },
    FilaCheia,
    Cancelado,
    Timeout,
    /// Falha do mecanismo do host (sem conteúdo do clipboard).
    Host(String),
}

impl ClipboardReadError {
    pub fn dom_exception_name(&self) -> &'static str {
        match self {
            Self::NaoSuportado(_) => "NotSupportedError",
            Self::PermissaoNegada(_) => "NotAllowedError",
            Self::GrandeDemais { .. } | Self::FilaCheia => "QuotaExceededError",
            Self::Cancelado | Self::Timeout => "AbortError",
            Self::Host(_) => "NotReadableError",
        }
    }
}

impl std::fmt::Display for ClipboardReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NaoSuportado(m) => write!(f, "leitura de clipboard não suportada: {m}"),
            Self::PermissaoNegada(m) => write!(f, "leitura de clipboard negada: {m}"),
            Self::GrandeDemais { limite } => {
                write!(f, "clipboard acima de {limite} bytes")
            }
            Self::FilaCheia => write!(f, "fila de leitura de clipboard cheia"),
            Self::Cancelado => write!(f, "leitura de clipboard cancelada"),
            Self::Timeout => write!(f, "leitura de clipboard expirou"),
            Self::Host(m) => write!(f, "falha do host ao ler clipboard: {m}"),
        }
    }
}

impl std::error::Error for ClipboardReadError {}

/// Resultado de uma leitura. O texto vai só para a Promise do `id`
/// que pediu; `Debug` redige o conteúdo.
pub struct ClipboardReadOutcome {
    pub id: u64,
    pub result: Result<String, ClipboardReadError>,
}

impl std::fmt::Debug for ClipboardReadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let estado = match &self.result {
            Ok(text) => format!("Ok({} bytes)", text.len()),
            Err(e) => format!("Err({e})"),
        };
        write!(
            f,
            "ClipboardReadOutcome {{ id: {}, result: {estado} }}",
            self.id
        )
    }
}

fn check_read_gate(
    permission: ClipboardPermission,
    context: &ClipboardAccessContext,
) -> Result<(), ClipboardReadError> {
    match permission {
        ClipboardPermission::Unsupported => {
            return Err(ClipboardReadError::NaoSuportado(
                "host sem leitura de clipboard".into(),
            ));
        }
        ClipboardPermission::Denied => {
            return Err(ClipboardReadError::PermissaoNegada(
                "permissão de clipboard negada para esta origem".into(),
            ));
        }
        ClipboardPermission::Granted | ClipboardPermission::Prompt => {}
    }
    if !context.document_focused {
        return Err(ClipboardReadError::PermissaoNegada(
            "documento sem foco".into(),
        ));
    }
    // Como no Chrome: com permissão concedida basta o foco; sem ela,
    // precisa de ativação do usuário para nem mostrar o prompt.
    if permission == ClipboardPermission::Prompt && !context.user_activation {
        return Err(ClipboardReadError::PermissaoNegada(
            "leitura de clipboard exige gesto do usuário ou permissão prévia".into(),
        ));
    }
    Ok(())
}

/// Host de clipboard do app (egui desktop, Android, testes).
///
/// Contrato: `begin_read` só **começa** (prompt, chamada ao sistema,
/// espera de paste); o resultado sai em `poll_read` num frame
/// seguinte — ou no mesmo, se o mecanismo for síncrono. Nunca
/// bloquear a thread da UI esperando o usuário. O texto lido não
/// pode ser logado nem guardado além de entregar ao `id`.
///
/// Implementações esperadas no host (hook, fora deste crate):
/// - **egui desktop**: escrita `ctx.copy_text`; leitura via
///   [`PasteEventHost`] alimentado por `egui::Event::Paste` (só
///   paste real do usuário na janela focada) ou via arboard
///   (`Clipboard::get_text`, síncrono) dentro de um
///   [`ClosureClipboardHost`] atrás de prompt próprio por origem —
///   o crate do motor não ganha dependência de plataforma;
/// - **Android**: `ClipboardManager.getPrimaryClip()` na Activity em
///   primeiro plano e com foco (Android 10+ nega leitura em
///   background; o sistema mostra toast de acesso). Sem foco/
///   foreground, devolver `PermissaoNegada`, nunca texto velho.
pub trait ClipboardHost {
    fn write_text(&mut self, text: &str) -> Result<(), ClipboardError>;
    fn read_permission(&self) -> ClipboardPermission {
        ClipboardPermission::Prompt
    }
    /// Começa a leitura do `id`. Erro aqui rejeita a Promise já.
    fn begin_read(&mut self, id: u64) -> Result<(), ClipboardReadError>;
    /// `None` = ainda pendente (prompt aberto, esperando paste).
    fn poll_read(&mut self, id: u64) -> Option<Result<String, ClipboardReadError>>;
    /// Cancela uma leitura pendente (timeout/fechamento). Default: nada.
    fn cancel_read(&mut self, _id: u64) {}
}

/// Host síncrono por closures (arboard no desktop, JNI no Android):
/// a leitura roda no `begin_read` e o `poll_read` entrega. Continua
/// assíncrono para o JS — a Promise só resolve no pump do host.
pub struct ClosureClipboardHost<W, R>
where
    W: FnMut(&str) -> Result<(), ClipboardError>,
    R: FnMut() -> Result<String, ClipboardReadError>,
{
    write: W,
    read: R,
    permission: ClipboardPermission,
    ready: HashMap<u64, Result<String, ClipboardReadError>>,
}

impl<W, R> ClosureClipboardHost<W, R>
where
    W: FnMut(&str) -> Result<(), ClipboardError>,
    R: FnMut() -> Result<String, ClipboardReadError>,
{
    pub fn new(write: W, read: R, permission: ClipboardPermission) -> Self {
        Self {
            write,
            read,
            permission,
            ready: HashMap::new(),
        }
    }
}

impl<W, R> ClipboardHost for ClosureClipboardHost<W, R>
where
    W: FnMut(&str) -> Result<(), ClipboardError>,
    R: FnMut() -> Result<String, ClipboardReadError>,
{
    fn write_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        (self.write)(text)
    }
    fn read_permission(&self) -> ClipboardPermission {
        self.permission
    }
    fn begin_read(&mut self, id: u64) -> Result<(), ClipboardReadError> {
        let result = (self.read)();
        self.ready.insert(id, result);
        Ok(())
    }
    fn poll_read(&mut self, id: u64) -> Option<Result<String, ClipboardReadError>> {
        self.ready.remove(&id)
    }
    fn cancel_read(&mut self, id: u64) {
        self.ready.remove(&id);
    }
}

/// Estado compartilhado do caminho egui: leituras esperando um paste
/// real do usuário. O host alimenta com `egui::Event::Paste(texto)`
/// **só** da janela do mini app focada. Paste sem leitura pendente é
/// descartado na hora — texto de clipboard nunca fica guardado
/// "para depois".
#[derive(Default)]
pub struct PasteCapture {
    waiters: VecDeque<u64>,
    delivered: HashMap<u64, Result<String, ClipboardReadError>>,
}

pub type SharedPasteCapture = Arc<Mutex<PasteCapture>>;

impl PasteCapture {
    pub fn new_shared() -> SharedPasteCapture {
        Arc::new(Mutex::new(Self::default()))
    }

    /// Paste real do usuário chegou. Entrega à leitura mais antiga;
    /// devolve `false` se ninguém esperava (texto descartado).
    pub fn on_paste_event(&mut self, text: &str) -> bool {
        match self.waiters.pop_front() {
            Some(id) => {
                self.delivered.insert(id, Ok(text.to_string()));
                true
            }
            None => false,
        }
    }

    /// Janela perdeu o foco: leituras esperando paste falham em vez
    /// de capturar um paste futuro fora de contexto.
    pub fn on_focus_lost(&mut self) {
        for id in self.waiters.drain(..) {
            self.delivered.insert(
                id,
                Err(ClipboardReadError::PermissaoNegada(
                    "janela perdeu o foco antes do paste".into(),
                )),
            );
        }
    }

    pub fn waiting_count(&self) -> usize {
        self.waiters.len()
    }
}

fn lock_capture(capture: &SharedPasteCapture) -> std::sync::MutexGuard<'_, PasteCapture> {
    match capture.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Host de leitura pelo paste do usuário (egui): a escrita é o
/// closure do frame (`ctx.copy_text`); a leitura só conclui quando o
/// usuário cola de verdade. Por isso a permissão é `Granted` — o
/// consentimento é o gesto de paste, não um prompt — mas o gate de
/// foco continua valendo, e o host deve mostrar a dica ("pressione
/// Ctrl+V") enquanto houver leitura esperando.
pub struct PasteEventHost<W>
where
    W: FnMut(String),
{
    capture: SharedPasteCapture,
    copy_text: W,
}

impl<W> PasteEventHost<W>
where
    W: FnMut(String),
{
    pub fn new(capture: SharedPasteCapture, copy_text: W) -> Self {
        Self { capture, copy_text }
    }
}

impl<W> ClipboardHost for PasteEventHost<W>
where
    W: FnMut(String),
{
    fn write_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        (self.copy_text)(text.to_string());
        Ok(())
    }
    fn read_permission(&self) -> ClipboardPermission {
        ClipboardPermission::Granted
    }
    fn begin_read(&mut self, id: u64) -> Result<(), ClipboardReadError> {
        let mut capture = lock_capture(&self.capture);
        if !capture.waiters.contains(&id) {
            capture.waiters.push_back(id);
        }
        Ok(())
    }
    fn poll_read(&mut self, id: u64) -> Option<Result<String, ClipboardReadError>> {
        lock_capture(&self.capture).delivered.remove(&id)
    }
    fn cancel_read(&mut self, id: u64) {
        let mut capture = lock_capture(&self.capture);
        capture.waiters.retain(|waiter| *waiter != id);
        capture.delivered.remove(&id);
    }
}

// ---------------------------------------------------------------------------
// Vibrate honesto
// ---------------------------------------------------------------------------

/// Host capaz de vibrar de verdade (ex.: Android via JNI/NDK no app).
/// Devolve `true` **só** se o padrão foi aceito pelo hardware.
pub trait VibrationHost {
    fn vibrate(&mut self, pattern_ms: &[u64]) -> bool;
    /// `false` = sem vibrador neste host; `navigator.vibrate`
    /// devolve `false` sem nem tentar.
    fn is_supported(&self) -> bool {
        true
    }
}

impl<F> VibrationHost for F
where
    F: FnMut(&[u64]) -> bool,
{
    fn vibrate(&mut self, pattern_ms: &[u64]) -> bool {
        self(pattern_ms)
    }
}

/// Host desktop (egui sem vibrador): suporte real = nenhum.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedVibration;

impl VibrationHost for UnsupportedVibration {
    fn vibrate(&mut self, _pattern_ms: &[u64]) -> bool {
        false
    }
    fn is_supported(&self) -> bool {
        false
    }
}

/// Valida/normaliza o padrão do JS (`number | number[]` já virado
/// `&[u64]` pelo shim/motor): trechos e total limitados; padrão
/// vazio ou `[0]` é "cancelar" (spec) e vira fatia vazia.
pub fn validate_vibrate_pattern(pattern_ms: &[u64]) -> Result<Vec<u64>, ClipboardError> {
    if pattern_ms.len() > MAX_VIBRATE_PATTERN {
        return Err(ClipboardError::GrandeDemais {
            limite: MAX_VIBRATE_PATTERN,
        });
    }
    if pattern_ms.iter().all(|&ms| ms == 0) {
        return Ok(Vec::new());
    }
    let mut total: u64 = 0;
    let mut out = Vec::with_capacity(pattern_ms.len());
    for &ms in pattern_ms {
        let clamped = ms.min(MAX_VIBRATE_SEGMENT_MS);
        total = total.saturating_add(clamped);
        if total > MAX_VIBRATE_TOTAL_MS {
            return Err(ClipboardError::GrandeDemais {
                limite: MAX_VIBRATE_TOTAL_MS as usize,
            });
        }
        out.push(clamped);
    }
    Ok(out)
}

/// `navigator.vibrate(pattern)`: devolve exatamente o que o host
/// confirmou. Sem host capaz, `false` — nunca `true` de fachada.
/// Padrão inválido também é `false` (a spec não lança aqui).
pub fn vibrate(pattern_ms: &[u64], host: &mut dyn VibrationHost) -> bool {
    if !host.is_supported() {
        return false;
    }
    match validate_vibrate_pattern(pattern_ms) {
        Ok(pattern) => host.vibrate(&pattern),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn write_so_resolve_depois_do_host_copiar() {
        let mut queue = ClipboardQueue::new();
        queue.request_write(1, "código 1234").expect("enfileira");
        queue.request_write(2, "outro").expect("enfileira 2");
        assert_eq!(queue.pending_count(), 2);
        // Antes do pump, nada foi copiado (nada de fingir sucesso).
        let copiado: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let destino = Rc::clone(&copiado);
        let outcomes = queue.pump(move |texto| destino.borrow_mut().push(texto));
        assert_eq!(
            *copiado.borrow(),
            vec!["código 1234".to_string(), "outro".to_string()]
        );
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        assert_eq!(queue.pending_count(), 0);
    }

    #[test]
    fn write_caps_fila_e_cancelamento() {
        let mut queue = ClipboardQueue::new();
        let grande = "x".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert!(matches!(
            queue.request_write(1, &grande),
            Err(ClipboardError::GrandeDemais { .. })
        ));
        for id in 0..MAX_PENDING_WRITES as u64 {
            queue.request_write(id, "a").expect("enche");
        }
        assert!(matches!(
            queue.request_write(999, "a"),
            Err(ClipboardError::FilaCheia)
        ));
        let outcomes = queue.fail_all(ClipboardError::Cancelado);
        assert_eq!(outcomes.len(), MAX_PENDING_WRITES);
        assert!(outcomes
            .iter()
            .all(|o| o.result == Err(ClipboardError::Cancelado)));
    }

    #[test]
    fn write_direto_e_leitura_honesta() {
        let mut destino: Vec<String> = Vec::new();
        write_text_with("oi", |texto| destino.push(texto)).expect("direto");
        assert_eq!(destino, vec!["oi".to_string()]);
        // Leitura não finge string vazia: erro explícito.
        assert!(matches!(read_text(), Err(ClipboardError::NaoSuportado(_))));
    }

    #[test]
    fn vibrate_sem_suporte_e_falso() {
        let mut host = UnsupportedVibration;
        assert!(!vibrate(&[200], &mut host));
        assert!(!vibrate(&[100, 50, 100], &mut host));
        assert!(!vibrate(&[0], &mut host));
    }

    #[test]
    fn vibrate_com_host_real_respeita_confirmacao_e_caps() {
        // Host que confirma: recebe o padrão normalizado.
        let recebido: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
        let destino = Rc::clone(&recebido);
        let mut host = move |pattern: &[u64]| {
            *destino.borrow_mut() = pattern.to_vec();
            true
        };
        assert!(vibrate(&[100, 50, 100], &mut host));
        assert_eq!(*recebido.borrow(), vec![100, 50, 100]);
        // Cancelar vira padrão vazio entregue ao host.
        assert!(vibrate(&[0], &mut host));
        assert!(recebido.borrow().is_empty());
        // Host que recusa: false, sem maquiagem.
        let mut recusa = |_pattern: &[u64]| false;
        assert!(!vibrate(&[100], &mut recusa));
        // Padrão abusivo: nem chega ao host.
        let mut chamado = false;
        let mut espiao = |_pattern: &[u64]| {
            chamado = true;
            true
        };
        // Trecho gigante é limitado (clamp), não recusado.
        assert!(vibrate(&[60_000], &mut espiao));
        assert!(chamado);
        assert_eq!(
            validate_vibrate_pattern(&[60_000]).expect("clamp"),
            vec![MAX_VIBRATE_SEGMENT_MS]
        );
        assert!(validate_vibrate_pattern(&[10_000; 4]).is_err()); // total > 30s
        assert!(validate_vibrate_pattern(&[1; MAX_VIBRATE_PATTERN + 1]).is_err());
    }
    #[test]
    fn leitura_async_closure_e_gate() {
        let mut queue = ClipboardQueue::new();
        let ctx = ClipboardAccessContext::new(true, true);
        queue.request_read(1, ctx).expect("enfileira leitura");
        assert_eq!(queue.pending_read_count(), 1);
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || Ok("colado-123".to_string()),
            ClipboardPermission::Prompt,
        );
        let (_writes, reads) = queue.pump_host(&mut host, 1_000);
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].result.as_deref(), Ok("colado-123"));
        assert_eq!(queue.pending_read_count(), 0);
        // Debug não vaza o conteúdo.
        assert!(!format!("{:?}", reads[0]).contains("colado-123"));

        // Sem ativação e sem permissão prévia: nem começa no host.
        let mut queue = ClipboardQueue::new();
        queue
            .request_read(2, ClipboardAccessContext::new(true, false))
            .expect("enfileira");
        let mut chamado = false;
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || {
                chamado = true;
                Ok("x".to_string())
            },
            ClipboardPermission::Prompt,
        );
        let (_w, reads) = queue.pump_host(&mut host, 0);
        assert!(matches!(
            reads[0].result,
            Err(ClipboardReadError::PermissaoNegada(_))
        ));
        assert_eq!(
            reads[0]
                .result
                .as_ref()
                .err()
                .map(|e| e.dom_exception_name()),
            Some("NotAllowedError")
        );
        drop(host);
        assert!(!chamado, "host não pode ler sem gate");

        // Permissão concedida + foco: lê sem ativação. Sem foco: não.
        let mut queue = ClipboardQueue::new();
        queue
            .request_read(3, ClipboardAccessContext::new(true, false))
            .expect("enfileira");
        queue
            .request_read(4, ClipboardAccessContext::new(false, true))
            .expect("enfileira sem foco");
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || Ok("ok".to_string()),
            ClipboardPermission::Granted,
        );
        let (_w, reads) = queue.pump_host(&mut host, 0);
        assert_eq!(reads[0].result.as_deref(), Ok("ok"));
        assert!(matches!(
            reads[1].result,
            Err(ClipboardReadError::PermissaoNegada(_))
        ));

        // Denied/Unsupported e contexto inseguro.
        let mut queue = ClipboardQueue::new();
        let insecure = ClipboardAccessContext {
            secure_context: false,
            document_focused: true,
            user_activation: true,
        };
        assert!(queue.request_read(5, insecure).is_err());
        queue.request_read(6, ctx).expect("enfileira");
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || Ok("x".to_string()),
            ClipboardPermission::Denied,
        );
        let (_w, reads) = queue.pump_host(&mut host, 0);
        assert!(matches!(
            reads[0].result,
            Err(ClipboardReadError::PermissaoNegada(_))
        ));
    }

    #[test]
    fn leitura_paste_event_egui_e_timeout() {
        let capture = PasteCapture::new_shared();
        let mut queue = ClipboardQueue::new();
        // Paste sem leitura pendente é descartado, nunca guardado.
        assert!(!lock_capture(&capture).on_paste_event("cedo demais"));
        queue
            .request_read(1, ClipboardAccessContext::new(true, false))
            .expect("enfileira");
        let copiado: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let destino = Rc::clone(&copiado);
        let mut host = PasteEventHost::new(Arc::clone(&capture), move |text| {
            destino.borrow_mut().push(text);
        });
        // Primeiro pump: começa e fica esperando o paste do usuário.
        let (_w, reads) = queue.pump_host(&mut host, 10_000);
        assert!(reads.is_empty());
        assert_eq!(lock_capture(&capture).waiting_count(), 1);
        // Usuário cola: próximo pump entrega.
        assert!(lock_capture(&capture).on_paste_event("texto colado"));
        let (_w, reads) = queue.pump_host(&mut host, 11_000);
        assert_eq!(reads[0].result.as_deref(), Ok("texto colado"));

        // Timeout: ninguém colou, cancela e rejeita.
        queue
            .request_read(2, ClipboardAccessContext::new(true, false))
            .expect("enfileira 2");
        let (_w, reads) = queue.pump_host(&mut host, 20_000);
        assert!(reads.is_empty());
        let (_w, reads) = queue.pump_host(&mut host, 20_000 + READ_TIMEOUT_MS + 1);
        assert_eq!(reads[0].result, Err(ClipboardReadError::Timeout));
        assert_eq!(lock_capture(&capture).waiting_count(), 0);

        // Perda de foco falha a espera em vez de capturar paste futuro.
        queue
            .request_read(3, ClipboardAccessContext::new(true, false))
            .expect("enfileira 3");
        let (_w, _r) = queue.pump_host(&mut host, 30_000);
        lock_capture(&capture).on_focus_lost();
        let (_w, reads) = queue.pump_host(&mut host, 31_000);
        assert!(matches!(
            reads[0].result,
            Err(ClipboardReadError::PermissaoNegada(_))
        ));

        // Escrita pelo mesmo host continua indo para o closure.
        queue.request_write(9, "copia isso").expect("write");
        let (writes, _r) = queue.pump_host(&mut host, 40_000);
        assert!(writes[0].result.is_ok());
        assert_eq!(*copiado.borrow(), vec!["copia isso".to_string()]);
    }

    #[test]
    fn leitura_caps_fila_e_cancelamento() {
        let mut queue = ClipboardQueue::new();
        let ctx = ClipboardAccessContext::new(true, true);
        for id in 0..MAX_PENDING_READS as u64 {
            queue.request_read(id, ctx).expect("enche");
        }
        assert_eq!(
            queue.request_read(999, ctx),
            Err(ClipboardReadError::FilaCheia)
        );
        // Id duplicado entre leitura e escrita também recusa.
        assert_eq!(queue.request_write(0, "x"), Err(ClipboardError::Cancelado));
        let outcomes = queue.fail_all_reads(ClipboardReadError::Cancelado, None);
        assert_eq!(outcomes.len(), MAX_PENDING_READS);
        assert!(outcomes
            .iter()
            .all(|o| o.result == Err(ClipboardReadError::Cancelado)));
        // Texto acima do teto rejeita, não trunca em silêncio.
        let mut queue = ClipboardQueue::new();
        queue.request_read(1, ctx).expect("enfileira");
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || Ok("x".repeat(MAX_CLIPBOARD_BYTES + 1)),
            ClipboardPermission::Granted,
        );
        let (_w, reads) = queue.pump_host(&mut host, 0);
        assert!(matches!(
            reads[0].result,
            Err(ClipboardReadError::GrandeDemais { .. })
        ));
        // Clipboard vazio confirmado pelo host resolve "" honesto.
        let mut queue = ClipboardQueue::new();
        queue.request_read(1, ctx).expect("enfileira");
        let mut host = ClosureClipboardHost::new(
            |_text: &str| Ok(()),
            || Ok(String::new()),
            ClipboardPermission::Granted,
        );
        let (_w, reads) = queue.pump_host(&mut host, 0);
        assert_eq!(reads[0].result.as_deref(), Ok(""));
    }
}

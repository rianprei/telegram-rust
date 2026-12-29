//! Runner próprio egui + glow + winit (substitui o eframe).
//!
//! Por que sair do eframe: ele liga a feature `links` do
//! egui-winit incondicionalmente, que puxa webbrowser → url →
//! idna → ICU 2.4 inteiros só p/ abrir link no navegador.
//! Aqui a integração é nossa, viewport único (o app nunca usou
//! viewports múltiplos/imediatos nem persistência do eframe —
//! settings/drafts são arquivos próprios), sem `links`:
//! `ctx.open_url` é interceptado e aberto via `xdg-open`
//! (desktop) — mesmo comportamento visível, sem a árvore ICU.
//!
//! Preservado do comportamento anterior:
//! - janela oculta até o primeiro frame pintado (sem flash branco);
//! - contexto GL corrente durante o `update` inteiro (é o que dá
//!   o `readPixels` síncrono do mini app no mesmo turno JS);
//! - clear antes do update com a cor do tema;
//! - clipboard/IME/cursor/accesskit via egui-winit (sem links);
//! - comandos de viewport (Close, Screenshot, Fullscreen, ...)
//!   via `egui_winit::process_viewport_commands` + ações
//!   Screenshot/Cut/Copy/Paste;
//! - repaint agendado por `request_repaint_after` (proxy do
//!   event loop, descartando pedidos obsoletos por pass nr);
//! - Android: suspend derruba janela/surface e torna o contexto
//!   não-corrente; resume recria — o estado do app sobrevive
//!   (o eframe não conseguia reinicializar após suspend).

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;

use glutin::context::NotCurrentGlContext as _;
use glutin::display::GetGlDisplay as _;
use glutin::prelude::{GlDisplay as _, PossiblyCurrentGlContext as _};
use glutin::surface::GlSurface as _;
use raw_window_handle::HasWindowHandle as _;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

pub type AppUpdate = Box<dyn FnMut(&egui::Context)>;
pub type AppCreator = Box<dyn FnOnce(&egui::Context, Arc<glow::Context>) -> AppUpdate>;

enum UserEvent {
    RequestRepaint {
        when: Instant,
        pass_nr: u64,
    },
    #[cfg(not(target_os = "android"))]
    AccessKit(egui_winit::accesskit_winit::Event),
}

#[cfg(not(target_os = "android"))]
impl From<egui_winit::accesskit_winit::Event> for UserEvent {
    fn from(inner: egui_winit::accesskit_winit::Event) -> Self {
        Self::AccessKit(inner)
    }
}

struct Running {
    egui_ctx: egui::Context,
    app: AppUpdate,
    painter: Option<egui_glow::Painter>,
    gl_config: glutin::config::Config,
    current: Option<glutin::context::PossiblyCurrentContext>,
    not_current: Option<glutin::context::NotCurrentContext>,
    window: Option<Arc<Window>>,
    surface: Option<glutin::surface::Surface<glutin::surface::WindowSurface>>,
    state: Option<egui_winit::State>,
    info: egui::ViewportInfo,
    actions: Vec<egui_winit::ActionRequested>,
    beginning: Instant,
    first_frame: bool,
    close: bool,
}

pub struct Runner {
    builder: egui::ViewportBuilder,
    creator: Option<AppCreator>,
    proxy: EventLoopProxy<UserEvent>,
    running: Option<Running>,
    next_repaint: Option<Instant>,
    error: Option<String>,
}

impl Runner {
    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let egui_ctx = egui::Context::default();
        // Desktop: viewports embutidos desligados (igual ao
        // eframe); Android: embutidos. Multi-pass (request_discard)
        // com teto 2, idem.
        egui_ctx.set_embed_viewports(cfg!(target_os = "android"));
        egui_ctx.options_mut(|o| {
            o.max_passes = std::num::NonZeroUsize::new(2).unwrap_or(std::num::NonZeroUsize::MIN);
        });

        let builder = self.builder.clone().with_visible(false);
        let config_template = glutin::config::ConfigTemplateBuilder::new()
            .prefer_hardware_accelerated(None)
            .with_depth_size(0)
            .with_stencil_size(0)
            .with_transparency(builder.transparent.unwrap_or(false));
        let display_builder = glutin_winit::DisplayBuilder::new()
            .with_preference(glutin_winit::ApiPreference::FallbackEgl)
            .with_window_attributes(Some(egui_winit::create_winit_window_attributes(
                &egui_ctx,
                builder.clone(),
            )));
        let (window, gl_config) = display_builder
            .build(event_loop, config_template, |mut it| {
                it.next().expect("sem config GL compatível")
            })
            .map_err(|e| format!("glutin DisplayBuilder: {e}"))?;
        if let Some(window) = &window {
            egui_winit::apply_viewport_builder_to_window(&egui_ctx, window, &builder);
        }

        let raw_handle = window
            .as_ref()
            .and_then(|w| w.window_handle().ok().map(|h| h.as_raw()));
        let attrs = glutin::context::ContextAttributesBuilder::new().build(raw_handle);
        let fallback = glutin::context::ContextAttributesBuilder::new()
            .with_context_api(glutin::context::ContextApi::Gles(None))
            .build(raw_handle);
        // SAFETY: handles vivos (janela/config) durante a chamada.
        let not_current = unsafe {
            match gl_config.display().create_context(&gl_config, &attrs) {
                Ok(ctx) => ctx,
                Err(_) => gl_config
                    .display()
                    .create_context(&gl_config, &fallback)
                    .map_err(|e| format!("criar contexto GL: {e}"))?,
            }
        };

        let mut info = egui::ViewportInfo::default();
        if let Some(window) = &window {
            egui_winit::update_viewport_info(&mut info, &egui_ctx, window, true);
            let ppp = egui_winit::pixels_per_point(&egui_ctx, window);
            egui_ctx.input_mut(|i| {
                i.raw.viewports.insert(egui::ViewportId::ROOT, info.clone());
                i.pixels_per_point = ppp;
            });
        }

        let mut running = Running {
            egui_ctx,
            // Substituído abaixo, depois do painter (precisa do gl).
            app: Box::new(|_| {}),
            painter: None,
            gl_config,
            current: None,
            not_current: Some(not_current),
            window: window.map(Arc::new),
            surface: None,
            state: None,
            info,
            actions: Vec::new(),
            beginning: Instant::now(),
            first_frame: true,
            close: false,
        };
        Self::init_window(&mut running, event_loop, &builder)?;
        let painter = running
            .painter
            .as_ref()
            .ok_or_else(|| "painter ausente".to_string())?;
        let gl = painter.gl().clone();
        let max_side = painter.max_texture_side();
        if let Some(state) = running.state.as_mut() {
            state.set_max_texture_side(max_side);
        }

        {
            let proxy = self.proxy.clone();
            running.egui_ctx.set_request_repaint_callback(move |info| {
                let _ = proxy.send_event(UserEvent::RequestRepaint {
                    when: Instant::now() + info.delay,
                    pass_nr: info.current_cumulative_pass_nr,
                });
            });
        }
        #[cfg(not(target_os = "android"))]
        if let (Some(window), Some(state)) = (running.window.clone(), running.state.as_mut()) {
            state.init_accesskit(event_loop, &window, self.proxy.clone());
        }

        let creator = self
            .creator
            .take()
            .ok_or_else(|| "creator já consumido".to_string())?;
        running.app = creator(&running.egui_ctx, gl);
        self.running = Some(running);
        Ok(())
    }

    fn init_window(
        running: &mut Running,
        event_loop: &ActiveEventLoop,
        builder: &egui::ViewportBuilder,
    ) -> Result<(), String> {
        if running.window.is_none() {
            let attrs =
                egui_winit::create_winit_window_attributes(&running.egui_ctx, builder.clone());
            let window = glutin_winit::finalize_window(event_loop, attrs, &running.gl_config)
                .map_err(|e| format!("criar janela: {e}"))?;
            egui_winit::apply_viewport_builder_to_window(&running.egui_ctx, &window, builder);
            egui_winit::update_viewport_info(&mut running.info, &running.egui_ctx, &window, true);
            running.window = Some(Arc::new(window));
        }
        let window = running
            .window
            .clone()
            .ok_or_else(|| "janela ausente".to_string())?;
        if running.state.is_none() {
            running.state = Some(egui_winit::State::new(
                running.egui_ctx.clone(),
                egui::ViewportId::ROOT,
                event_loop,
                Some(window.scale_factor() as f32),
                event_loop.system_theme(),
                None,
            ));
        }
        if running.surface.is_none() {
            let (w, h): (u32, u32) = window.inner_size().into();
            let attrs =
                glutin::surface::SurfaceAttributesBuilder::<glutin::surface::WindowSurface>::new()
                    .build(
                        window
                            .window_handle()
                            .map_err(|e| format!("window handle: {e}"))?
                            .as_raw(),
                        NonZeroU32::new(w).unwrap_or(NonZeroU32::MIN),
                        NonZeroU32::new(h).unwrap_or(NonZeroU32::MIN),
                    );
            // SAFETY: config/janela vivos durante a chamada.
            let surface = unsafe {
                running
                    .gl_config
                    .display()
                    .create_window_surface(&running.gl_config, &attrs)
                    .map_err(|e| format!("criar surface GL: {e}"))?
            };
            let not_current = match running.not_current.take() {
                Some(ctx) => ctx,
                None => running
                    .current
                    .take()
                    .ok_or_else(|| "sem contexto GL".to_string())?
                    .make_not_current()
                    .map_err(|e| format!("make_not_current: {e}"))?,
            };
            let current = not_current
                .make_current(&surface)
                .map_err(|e| format!("make_current: {e}"))?;
            let _ = surface.set_swap_interval(
                &current,
                glutin::surface::SwapInterval::Wait(NonZeroU32::MIN),
            );
            running.surface = Some(surface);
            running.current = Some(current);

            // Contexto corrente: agora sim o painter real (shaders,
            // max_texture_side). O placeholder é destruído com o
            // contexto corrente p/ liberar o que tiver alocado.
            let gl = Arc::new(unsafe {
                glow::Context::from_loader_function(|s| {
                    let Ok(c) = std::ffi::CString::new(s) else {
                        return std::ptr::null();
                    };
                    running.gl_config.display().get_proc_address(&c)
                })
            });
            // Resume pós-suspend: painter antigo tem recursos do
            // contexto anterior; destrói com contexto corrente.
            if let Some(mut old) = running.painter.take() {
                old.destroy();
            }
            running.painter = Some(
                egui_glow::Painter::new(gl, "", None, true)
                    .map_err(|e| format!("egui_glow Painter: {e}"))?,
            );
        }
        Ok(())
    }

    fn paint(&mut self) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let (Some(window), Some(surface)) = (running.window.clone(), running.surface.as_ref())
        else {
            return;
        };
        if running.state.is_none() {
            return;
        }
        egui_winit::update_viewport_info(&mut running.info, &running.egui_ctx, &window, false);
        let mut raw_input = match running.state.as_mut() {
            Some(state) => state.take_egui_input(&window),
            None => return,
        };
        raw_input.time = Some(running.beginning.elapsed().as_secs_f64());
        raw_input
            .viewports
            .insert(egui::ViewportId::ROOT, running.info.clone());
        let close_requested = raw_input.viewport().close_requested();

        // Tema p/ clear_color certo já no primeiro frame.
        running
            .egui_ctx
            .options_mut(|opt| opt.begin_pass(&raw_input));
        // Mesmo clear_color padrão do eframe (cinza escuro
        // translúcido p/ sombras não estranharem).
        let clear =
            egui::Color32::from_rgba_unmultiplied(12, 12, 12, 180).to_normalized_gamma_f32();
        let size: [u32; 2] = window.inner_size().into();
        // Contexto corrente durante clear + update + paint: é o
        // contrato do readPixels síncrono do mini app.
        let Some(painter) = running.painter.as_mut() else {
            return;
        };
        painter.clear(size, clear);

        let egui_ctx = running.egui_ctx.clone();
        let full_output = egui_ctx.run(raw_input, |ctx| (running.app)(ctx));
        let egui::FullOutput {
            mut platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
        } = full_output;

        // Sem feature `links`: abrir URL é nosso (xdg-open).
        platform_output.commands.retain(|cmd| match cmd {
            egui::OutputCommand::OpenUrl(open) => {
                open_url(&open.url);
                false
            }
            _ => true,
        });
        if let Some(state) = running.state.as_mut() {
            state.handle_platform_output(&window, platform_output);
        }
        let primitives = egui_ctx.tessellate(shapes, pixels_per_point);
        if let Some(painter) = running.painter.as_mut() {
            painter.paint_and_update_textures(size, pixels_per_point, &primitives, &textures_delta);
        }

        // Ações pedidas pelos comandos do frame anterior
        // (screenshot lê o framebuffer ainda corrente).
        for action in std::mem::take(&mut running.actions) {
            let screenshot = match &action {
                egui_winit::ActionRequested::Screenshot(_) => {
                    running.painter.as_ref().map(|p| p.read_screen_rgba(size))
                }
                _ => None,
            };
            let Some(state) = running.state.as_mut() else {
                break;
            };
            match action {
                egui_winit::ActionRequested::Screenshot(user_data) => {
                    state.egui_input_mut().events.push(egui::Event::Screenshot {
                        viewport_id: egui::ViewportId::ROOT,
                        user_data,
                        image: Arc::new(screenshot.unwrap_or_default()),
                    });
                }
                egui_winit::ActionRequested::Cut => {
                    state.egui_input_mut().events.push(egui::Event::Cut);
                }
                egui_winit::ActionRequested::Copy => {
                    state.egui_input_mut().events.push(egui::Event::Copy);
                }
                egui_winit::ActionRequested::Paste => {
                    if let Some(text) = state.clipboard_text() {
                        let text = text.replace("\r\n", "\n");
                        if !text.is_empty() {
                            state.egui_input_mut().events.push(egui::Event::Paste(text));
                        }
                    }
                }
            }
        }

        if running.first_frame {
            running.first_frame = false;
            window.set_visible(true);
        }
        if let Some(current) = running.current.as_ref() {
            let _ = surface.swap_buffers(current);
        }

        // Comandos de viewport deste frame (Close/Fullscreen/...).
        let mut commands = Vec::new();
        if let Some(out) = viewport_output.get(&egui::ViewportId::ROOT) {
            commands = out.commands.clone();
        }
        let canceled = commands.contains(&egui::ViewportCommand::CancelClose);
        egui_winit::process_viewport_commands(
            &egui_ctx,
            &mut running.info,
            commands,
            &window,
            &mut running.actions,
        );
        if cfg!(target_os = "linux") {
            let new_size = window.inner_size();
            if [new_size.width, new_size.height] != size
                && new_size.width > 0
                && new_size.height > 0
            {
                if let Some(current) = running.current.as_ref() {
                    surface.resize(
                        current,
                        NonZeroU32::new(new_size.width).unwrap_or(NonZeroU32::MIN),
                        NonZeroU32::new(new_size.height).unwrap_or(NonZeroU32::MIN),
                    );
                }
            }
        }
        // Close via comando vira ViewportEvent::Close no info; o
        // próximo frame enxerga close_requested e encerra (mesmo
        // fluxo do eframe). Screenshot pede repaint p/ entregar.
        if running.info.events.contains(&egui::ViewportEvent::Close) && !canceled {
            running.close = true;
        }
        if close_requested && !canceled {
            running.close = true;
        }
        if !running.actions.is_empty() {
            window.request_redraw();
        }
    }
}

#[cfg(not(target_os = "android"))]
fn open_url(url: &str) {
    // Só http/https/file (o app só pede esses); nunca shell.
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("file://") {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(target_os = "android")]
fn open_url(_url: &str) {
    // Sem intent VIEW fiado ainda (o webbrowser do eframe também
    // não abria nada útil no Android sem Activity helper).
}

impl ApplicationHandler<UserEvent> for Runner {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.running.is_none() {
            if let Err(e) = self.init(event_loop) {
                self.error = Some(e);
                event_loop.exit();
                return;
            }
        } else if let Some(running) = self.running.as_mut() {
            // Resume pós-suspend (Android): recria janela/surface.
            let builder = self.builder.clone();
            if let Err(e) = Self::init_window(running, event_loop, &builder) {
                self.error = Some(e);
                event_loop.exit();
                return;
            }
        }
        if let Some(window) = self.running.as_ref().and_then(|r| r.window.clone()) {
            window.request_redraw();
        }
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(running) = self.running.as_mut() {
            running.surface = None;
            running.window = None;
            running.state = None;
            running.first_frame = true;
            if let Some(current) = running.current.take() {
                running.not_current = current.make_not_current().ok();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::RequestRepaint { when, pass_nr } => {
                let current = self
                    .running
                    .as_ref()
                    .map_or(0, |r| r.egui_ctx.cumulative_pass_nr());
                if current == pass_nr || current == pass_nr + 1 {
                    self.next_repaint = Some(match self.next_repaint {
                        Some(prev) => prev.min(when),
                        None => when,
                    });
                    self.check_repaint(event_loop);
                }
            }
            #[cfg(not(target_os = "android"))]
            UserEvent::AccessKit(event) => {
                if let Some(running) = self.running.as_mut() {
                    match event.window_event {
                        egui_winit::accesskit_winit::WindowEvent::InitialTreeRequested => {
                            running.egui_ctx.enable_accesskit();
                            if let Some(window) = &running.window {
                                window.request_redraw();
                            }
                        }
                        egui_winit::accesskit_winit::WindowEvent::ActionRequested(request) => {
                            if let Some(state) = running.state.as_mut() {
                                state.on_accesskit_action_request(request);
                            }
                            if let Some(window) = &running.window {
                                window.request_redraw();
                            }
                        }
                        egui_winit::accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                            running.egui_ctx.disable_accesskit();
                        }
                    }
                }
            }
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, _cause: winit::event::StartCause) {
        self.check_repaint(event_loop);
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta } = event {
            if let Some(running) = self.running.as_mut() {
                if let Some(state) = running.state.as_mut() {
                    state.on_mouse_motion(delta);
                }
                if let Some(window) = &running.window {
                    window.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::RedrawRequested => {
                self.paint();
                if self.running.as_ref().is_some_and(|r| r.close) {
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    if let Some(running) = self.running.as_mut() {
                        if let (Some(surface), Some(current)) =
                            (running.surface.as_ref(), running.current.as_ref())
                        {
                            surface.resize(
                                current,
                                NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN),
                                NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN),
                            );
                        }
                        if let Some(window) = &running.window {
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::CloseRequested => {
                if let Some(running) = self.running.as_mut() {
                    running.info.events.push(egui::ViewportEvent::Close);
                    running.egui_ctx.request_repaint();
                    if let Some(window) = &running.window {
                        window.request_redraw();
                    }
                }
            }
            event => {
                if let Some(running) = self.running.as_mut() {
                    if let (Some(window), Some(state)) =
                        (running.window.clone(), running.state.as_mut())
                    {
                        let response = state.on_window_event(&window, &event);
                        if response.repaint {
                            window.request_redraw();
                        }
                    }
                }
            }
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(running) = self.running.as_mut() {
            if let Some(painter) = running.painter.as_mut() {
                painter.destroy();
            }
        }
    }
}

impl Runner {
    fn check_repaint(&mut self, event_loop: &ActiveEventLoop) {
        let Some(when) = self.next_repaint else {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        };
        if Instant::now() >= when {
            self.next_repaint = None;
            event_loop.set_control_flow(ControlFlow::Poll);
            if let Some(window) = self.running.as_ref().and_then(|r| r.window.clone()) {
                window.request_redraw();
            }
        } else {
            event_loop.set_control_flow(ControlFlow::WaitUntil(when));
        }
    }
}

/// Roda o app até fechar a janela. Desktop e Android (este com
/// `android_app` vindo do `android_main`).
pub fn run(
    builder: egui::ViewportBuilder,
    #[cfg(target_os = "android")] android_app: android_activity::AndroidApp,
    creator: AppCreator,
) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    let mut event_loop_builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "android")]
    let mut event_loop_builder = {
        use winit::platform::android::EventLoopBuilderExtAndroid as _;
        let mut builder = EventLoop::<UserEvent>::with_user_event();
        builder.with_android_app(android_app);
        builder
    };
    let event_loop = event_loop_builder
        .build()
        .map_err(|e| format!("event loop: {e}"))?;
    let proxy = event_loop.create_proxy();
    let mut runner = Runner {
        builder,
        creator: Some(creator),
        proxy,
        running: None,
        next_repaint: None,
        error: None,
    };
    event_loop
        .run_app(&mut runner)
        .map_err(|e| format!("event loop run: {e}"))?;
    match runner.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

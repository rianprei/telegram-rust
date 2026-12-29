//! WebGL1 + WebGL2: record no Boa + replay validado via glow.
//!
//! ## Modelo (igual ao canvas 2D)
//! `canvas.getContext("webgl")` no shim JS ([`WEBGL_JS_SHIM`]) não
//! chama GL nenhum: grava comandos JSON e os manda como mutação
//! `kind:"webgl"` no sync do motor. Aqui cada comando passa pelo
//! [`GlValidator`] — whitelist de enums, tetos de tamanho/contagem,
//! ranges de buffer/atributo/índice conferidos contra o estado
//! rastreado, shader com teto e tradução ES 1.00 -> GLSL 330/GLES 3.00
//! — antes de entrar na fila de replay. Comando inválido vira erro GL
//! na fila (`getError`) e é descartado, igual ao WebGL de verdade;
//! nada hostil chega ao driver sem passar por essa peneira (a defesa
//! anti-crash/hang de driver é: caps + ranges + enums + shader
//! traduzido por nós; um shader válido ainda pode ser lento na GPU —
//! isso nenhum validador resolve, e o contexto pode ser perdido e
//! recriado pelo host).
//!
//! ## Replay / composição no egui
//! [`ReplayEngine`] executa a fila num FBO próprio por canvas
//! (textura de cor + renderbuffer depth/stencil, `preserveDrawingBuffer`
//! sempre ligado) através de um [`GlBackend`]. A implementação real é
//! [`GlowBackend`] atrás da feature `webgl-glow` (glow já vem no app
//! via runner; o crate miniapp não ganha dependência de UI). O app
//! compõe a textura do FBO no retângulo do canvas dentro de um
//! `egui::PaintCallback` (`egui_glow::CallbackFn`); o replay em si
//! roda no callback (caminho assíncrono) ou já no turno do JS
//! (caminho síncrono, seção abaixo), sempre no mesmo
//! `ReplayEngine`/FBO por canvas. Estado GL da egui é
//! salvo/restaurado ao redor do replay.
//! No Android o mesmo código roda sobre GLES: alvo detectado da
//! string de versão ([`GlTarget::detect`]); ES 1.00 passa direto num
//! contexto GLES2 e é traduzido p/ `#version 300 es` num GLES3.
//!
//! WebGL2 incluído: VAO com estado por objeto, instancing +
//! atributos inteiros, transform feedback (varyings/interleaved/
//! separate, pause/resume, rasterizer discard, conferência de
//! capacidade do buffer de captura), MRT (`drawBuffers`/
//! `readBuffer`/`clearBuffer*`, blit, invalidate, multisample
//! renderbuffer, `framebufferTextureLayer`), queries de oclusão e
//! `TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN`, timer query via
//! `EXT_disjoint_timer_query_webgl2` quando o driver expõe
//! (`EXT_disjoint_timer_query`/`ARB_timer_query`; sem a extensão o
//! comando é aceito e o resultado volta indisponível), sync objects
//! (fence/`waitSync`/`clientWaitSync` com timeout limitado),
//! sampler objects, texturas 3D/2D-array, `copyTex*`, texturas
//! comprimidas ETC2/EAC, uniform blocks (`uniformBlockBinding`
//! resolvido por nome no replay), buffer targets completos
//! (copy/uniform/TF/pixel pack/unpack, `bindBufferBase/Range`,
//! `copyBufferSubData`, `getBufferSubData`), `drawRangeElements` e
//! `readPixels` com format/type e destino PBO. Extensões WebGL1
//! mapeadas p/ os comandos WebGL2: `OES_vertex_array_object`,
//! `ANGLE_instanced_arrays`; derivatives é nativo no 330/ES3.
//!
//! ## Resultados síncronos no mesmo turno JS (egui/desktop e Android)
//! `readPixels`/`getBufferSubData`/`getQueryParameter`/
//! `clientWaitSync` retornam no MESMO turno JS, como no navegador,
//! quando o host passa [`GlowSyncHost`] em
//! `LoadOptions::webgl_sync_host`. A arquitetura não precisa de
//! contexto offscreen nem de canal com a thread de UI porque, no
//! runner/glow, a thread do motor É a thread de UI e o contexto GL
//! está corrente durante todo o `update()` (viewport único: o
//! o runner torna o contexto corrente antes do `update` p/ o clear e
//! só troca de superfície entre viewports; o `PaintCallback` é só
//! onde o composite acontece, não o único lugar com contexto). O
//! app captura o `Arc<glow::Context>` do runner,
//! cria um [`GlowSyncHost`] por mini app e compartilha o MESMO mapa
//! de [`ReplayEngine`] por canvas ([`SharedGlReplays`], chaveado
//! pelo id JS do canvas) entre o hook síncrono e o `PaintCallback`:
//! o replay imediato desenha no mesmo FBO que o composite do frame
//! exibe, sem cópia, sem compartilhamento entre contextos e sem
//! deadlock (o `Mutex` nunca está tomado durante o tick/JS; o
//! callback só o toma depois, no paint). Estado GL do host é
//! salvo/restaurado por `begin_frame`/`end_frame` igual ao replay
//! do callback — durante o `update` a egui ainda nem pintou.
//!
//! O shim chama o nativo `__webgl_sync_call(node, json)`; o motor
//! delega p/ [`GlContext::handle_sync_call_json`] com o host, que
//! replaya a fila validada na hora e responde a leitura antes de o
//! JS continuar. Recusas honestas (retornam `None`, comandos voltam
//! p/ a fila e o caminho assíncrono de sempre executa no
//! `PaintCallback`, com resultado via `deliver_webgl_results`):
//! sem contexto GL corrente na thread (guarda
//! [`gl_context_current`]: EGL/GLX no Linux, EGL no Android — JS
//! rodando fora do `update` nunca chama GL às cegas) e lote com
//! `texImage2D`/`texSubImage2D` de nó (`<img>`/canvas/bitmap/
//! vídeo), cuja fonte RGBA só o host resolve antes do replay
//! assíncrono — replayar síncrono subiria textura zerada/velha e
//! consumiria o comando. Query ainda não disponível volta
//! `available:false` no mesmo turno, igual ao navegador.
//!
//! ## texImage de canvas/bitmap/vídeo
//! Fonte `<img>`/canvas/`ImageBitmap`/`<video>` vira
//! [`GlCommand::TexImageNode`]/[`GlCommand::TexSubImageNode`] com
//! o tipo da fonte; o host resolve o nó p/ RGBA e entrega via
//! [`ReplayEngine::set_image`] antes do replay (canvas WebGL: o
//! host lê a superfície da outra canvas com
//! [`ReplayEngine::surface_rgba`]; canvas 2D: raster do host;
//! vídeo: frame corrente decodificado pelo motor (`video.rs`,
//! MP4/H.264 puro — poster só antes do load). Fonte sem pixels
//! resolvidos sobe textura zerada do tamanho declarado).

use std::collections::HashMap;

use serde_json::Value;

/// Reexport p/ o host nomear `Arc<glow::Context>` (o de
/// `Arc<glow::Context>` do runner) sem dependência direta.
#[cfg(feature = "webgl-glow")]
pub use glow;

pub const MAX_GL_DIM: u32 = 4096;
pub const MAX_GL_PIXELS: u64 = 16_777_216;
pub const MAX_COMMANDS_PER_BATCH: usize = 20_000;
pub const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_TOTAL_BUFFER_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_TEXTURE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SHADER_BYTES: usize = 256 * 1024;
pub const MAX_DRAW_COUNT: i64 = 10_000_000;
pub const MAX_ATTRIBS: u32 = 16;
pub const MAX_TEXTURE_UNITS: u32 = 16;
/// MRT: teto de draw buffers/anexos de cor (spec exige >= 4; o
/// shim anuncia 8 e o validador impõe 8 — memória previsível).
pub const MAX_DRAW_BUFFERS: u32 = 8;
/// Bindings indexados de uniform buffer (shim anuncia 24).
pub const MAX_UNIFORM_BUFFER_BINDINGS: u32 = 24;
/// Bindings indexados de transform feedback (spec: >= 4).
pub const MAX_TRANSFORM_FEEDBACK_BINDINGS: u32 = 4;
/// Teto de objetos vivos por tipo (anti-exaustão por create em loop).
pub const MAX_GL_OBJECTS: usize = 4096;
/// Teto de uma leitura `getBufferSubData`/`readPixels` (bytes).
pub const MAX_READBACK_BYTES: usize = 64 * 1024 * 1024;
/// Teto do `clientWaitSync` no replay: nunca trava a thread de UI
/// além disso (o resultado volta assíncrono p/ o cache do JS).
pub const MAX_SYNC_WAIT_NS: u64 = 100_000_000;
/// Teto de amostras de renderbuffer multisample.
pub const MAX_SAMPLES: i32 = 8;
/// Teto de profundidade/layers de textura 3D e 2D-array.
pub const MAX_TEXTURE_DEPTH: u32 = 256;

// Erros GL (fila do getError).
pub const GL_INVALID_ENUM: u32 = 0x0500;
pub const GL_INVALID_VALUE: u32 = 0x0501;
pub const GL_INVALID_OPERATION: u32 = 0x0502;
pub const GL_OUT_OF_MEMORY: u32 = 0x0505;

// Enums usados na validação (valores da spec WebGL/GL).
pub mod gl {
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    pub const FRAMEBUFFER: u32 = 0x8D40;
    pub const RENDERBUFFER: u32 = 0x8D41;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
    pub const STENCIL_BUFFER_BIT: u32 = 0x0400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const RGBA: u32 = 0x1908;
    pub const RGB: u32 = 0x1907;
    pub const LUMINANCE: u32 = 0x1909;
    pub const LUMINANCE_ALPHA: u32 = 0x190A;
    pub const ALPHA: u32 = 0x1906;
    // WebGL2.
    pub const COPY_READ_BUFFER: u32 = 0x8F36;
    pub const COPY_WRITE_BUFFER: u32 = 0x8F37;
    pub const TRANSFORM_FEEDBACK_BUFFER: u32 = 0x8C8E;
    pub const UNIFORM_BUFFER: u32 = 0x8A11;
    pub const PIXEL_PACK_BUFFER: u32 = 0x88EB;
    pub const PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
    pub const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
    pub const READ_FRAMEBUFFER: u32 = 0x8CA8;
    pub const TEXTURE_3D: u32 = 0x806F;
    pub const TEXTURE_2D_ARRAY: u32 = 0x8C1A;
    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
    pub const STENCIL_ATTACHMENT: u32 = 0x8D20;
    pub const DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
    pub const NONE: u32 = 0;
    pub const BACK: u32 = 0x0405;
    pub const FRONT: u32 = 0x0404;
    pub const ANY_SAMPLES_PASSED: u32 = 0x8C2F;
    pub const ANY_SAMPLES_PASSED_CONSERVATIVE: u32 = 0x8D6A;
    pub const TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: u32 = 0x8C88;
    /// EXT_disjoint_timer_query_webgl2.
    pub const TIME_ELAPSED_EXT: u32 = 0x88BF;
    pub const TIMESTAMP_EXT: u32 = 0x8E28;
    pub const INTERLEAVED_ATTRIBS: u32 = 0x8C8C;
    pub const SEPARATE_ATTRIBS: u32 = 0x8C8D;
    pub const RASTERIZER_DISCARD: u32 = 0x8C89;
    pub const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
    pub const SYNC_FLUSH_COMMANDS_BIT: u32 = 0x0000_0001;
    pub const ALREADY_SIGNALED: u32 = 0x911A;
    pub const TIMEOUT_EXPIRED: u32 = 0x911B;
    pub const CONDITION_SATISFIED: u32 = 0x911C;
    pub const WAIT_FAILED: u32 = 0x911D;
    pub const TIMEOUT_IGNORED: u64 = u64::MAX;
    pub const COLOR: u32 = 0x1800;
    pub const DEPTH: u32 = 0x1801;
    pub const STENCIL: u32 = 0x1802;
}

fn is_finite_f32(v: f64) -> bool {
    v.is_finite() && v.abs() <= f64::from(f32::MAX)
}

// ---------------------------------------------------------------------------
// Comandos gravados
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum UniformValue {
    Floats(Vec<f32>),
    Ints(Vec<i32>),
    Uints(Vec<u32>),
    Matrix {
        transpose: bool,
        /// (colunas, linhas): 2x2..4x4, incl. não-quadradas.
        shape: (u8, u8),
        values: Vec<f32>,
    },
}

/// Tipo da fonte de um `texImage2D`/`texSubImage2D` por nó.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TexSourceKind {
    #[default]
    Image,
    Canvas,
    Bitmap,
    Video,
}

impl TexSourceKind {
    pub fn parse(name: &str) -> TexSourceKind {
        match name {
            "canvas" => TexSourceKind::Canvas,
            "bitmap" => TexSourceKind::Bitmap,
            "video" => TexSourceKind::Video,
            _ => TexSourceKind::Image,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            TexSourceKind::Image => "img",
            TexSourceKind::Canvas => "canvas",
            TexSourceKind::Bitmap => "bitmap",
            TexSourceKind::Video => "video",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GlCommand {
    CreateBuffer {
        id: u32,
    },
    DeleteBuffer {
        id: u32,
    },
    BindBuffer {
        target: u32,
        id: Option<u32>,
    },
    BufferData {
        target: u32,
        usage: u32,
        data: Vec<u8>,
    },
    BufferDataSize {
        target: u32,
        usage: u32,
        size: usize,
    },
    BufferSubData {
        target: u32,
        offset: usize,
        data: Vec<u8>,
    },
    CreateTexture {
        id: u32,
    },
    DeleteTexture {
        id: u32,
    },
    BindTexture {
        target: u32,
        id: Option<u32>,
    },
    ActiveTexture {
        unit: u32,
    },
    TexImage2D {
        target: u32,
        level: i32,
        internal_format: u32,
        width: u32,
        height: u32,
        format: u32,
        ty: u32,
        data: Option<Vec<u8>>,
        /// Upload a partir do PIXEL_UNPACK_BUFFER neste offset.
        src_offset: Option<i64>,
    },
    TexSubImage2D {
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        format: u32,
        ty: u32,
        data: Vec<u8>,
        src_offset: Option<i64>,
    },
    /// texImage2D a partir de <img>/canvas: o host resolve o nó p/
    /// RGBA (igual drawImage do canvas 2D) e entrega via
    /// [`BackendCtx::images`] antes do replay.
    TexImageNode {
        target: u32,
        level: i32,
        internal_format: u32,
        node: i64,
        width: u32,
        height: u32,
        /// Fonte declarada pelo shim: "img" | "canvas" | "bitmap" |
        /// "video" (o host resolve o nó p/ RGBA; ver doc do módulo).
        kind: TexSourceKind,
    },
    /// texSubImage2D a partir de <img>/canvas/bitmap/vídeo.
    TexSubImageNode {
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        node: i64,
        width: u32,
        height: u32,
        kind: TexSourceKind,
    },
    TexStorage2D {
        target: u32,
        levels: i32,
        internal_format: u32,
        width: u32,
        height: u32,
    },
    TexParameteri {
        target: u32,
        pname: u32,
        param: i32,
    },
    GenerateMipmap {
        target: u32,
    },
    CreateShader {
        id: u32,
        shader_type: u32,
    },
    DeleteShader {
        id: u32,
    },
    ShaderSource {
        id: u32,
        source: String,
    },
    CompileShader {
        id: u32,
    },
    CreateProgram {
        id: u32,
    },
    DeleteProgram {
        id: u32,
    },
    AttachShader {
        program: u32,
        shader: u32,
    },
    DetachShader {
        program: u32,
        shader: u32,
    },
    BindAttribLocation {
        program: u32,
        index: u32,
        name: String,
    },
    LinkProgram {
        id: u32,
    },
    UseProgram {
        id: Option<u32>,
    },
    Uniform {
        program: u32,
        name: String,
        value: UniformValue,
    },
    VertexAttribPointer {
        index: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: i64,
    },
    EnableVertexAttribArray {
        index: u32,
    },
    DisableVertexAttribArray {
        index: u32,
    },
    VertexAttribDivisor {
        index: u32,
        divisor: u32,
    },
    VertexAttribConst {
        index: u32,
        values: [f32; 4],
    },
    CreateFramebuffer {
        id: u32,
    },
    DeleteFramebuffer {
        id: u32,
    },
    BindFramebuffer {
        target: u32,
        id: Option<u32>,
    },
    FramebufferTexture2D {
        target: u32,
        attachment: u32,
        tex_target: u32,
        texture: Option<u32>,
        level: i32,
    },
    FramebufferRenderbuffer {
        target: u32,
        attachment: u32,
        renderbuffer: Option<u32>,
    },
    CreateRenderbuffer {
        id: u32,
    },
    DeleteRenderbuffer {
        id: u32,
    },
    BindRenderbuffer {
        id: Option<u32>,
    },
    RenderbufferStorage {
        internal_format: u32,
        width: u32,
        height: u32,
    },
    CreateVertexArray {
        id: u32,
    },
    DeleteVertexArray {
        id: u32,
    },
    BindVertexArray {
        id: Option<u32>,
    },
    Viewport {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Scissor {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    ClearColor {
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    },
    ClearDepth {
        depth: f32,
    },
    ClearStencil {
        s: i32,
    },
    Clear {
        mask: u32,
    },
    Enable {
        cap: u32,
    },
    Disable {
        cap: u32,
    },
    BlendFunc {
        src: u32,
        dst: u32,
    },
    BlendFuncSeparate {
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    },
    BlendEquation {
        mode: u32,
    },
    BlendColor {
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    },
    DepthFunc {
        func: u32,
    },
    DepthMask {
        flag: bool,
    },
    DepthRange {
        near: f32,
        far: f32,
    },
    CullFace {
        mode: u32,
    },
    FrontFace {
        mode: u32,
    },
    StencilFunc {
        func: u32,
        reference: i32,
        mask: u32,
    },
    StencilOp {
        fail: u32,
        zfail: u32,
        zpass: u32,
    },
    StencilMask {
        mask: u32,
    },
    ColorMask {
        r: bool,
        g: bool,
        b: bool,
        a: bool,
    },
    PolygonOffset {
        factor: f32,
        units: f32,
    },
    SampleCoverage {
        value: f32,
        invert: bool,
    },
    LineWidth {
        width: f32,
    },
    PixelStorei {
        pname: u32,
        param: i32,
    },
    DrawArrays {
        mode: u32,
        first: i64,
        count: i64,
    },
    DrawElements {
        mode: u32,
        count: i64,
        ty: u32,
        offset: i64,
    },
    DrawArraysInstanced {
        mode: u32,
        first: i64,
        count: i64,
        instances: i64,
    },
    DrawElementsInstanced {
        mode: u32,
        count: i64,
        ty: u32,
        offset: i64,
        instances: i64,
    },
    /// Leitura de pixels do read framebuffer. Sem hook síncrono o
    /// host lê no replay e devolve ao JS (assíncrono declarado);
    /// com [`SyncGlHost`] o shim preenche o array na hora.
    /// `offset` presente = destino é o PIXEL_PACK_BUFFER (WebGL2).
    ReadPixels {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        format: u32,
        ty: u32,
        offset: Option<i64>,
        /// Id da requisição (casa o resultado com o array do JS).
        request: u32,
    },
    // ---- WebGL2: buffers indexados / cópia / leitura ----
    BindBufferBase {
        target: u32,
        index: u32,
        id: Option<u32>,
    },
    BindBufferRange {
        target: u32,
        index: u32,
        id: Option<u32>,
        offset: i64,
        size: i64,
    },
    CopyBufferSubData {
        read_target: u32,
        write_target: u32,
        read_offset: i64,
        write_offset: i64,
        size: i64,
    },
    /// Resultado volta assíncrono (`__webgl_buffer_sub_data`) ou
    /// síncrono pelo hook.
    GetBufferSubData {
        target: u32,
        offset: i64,
        size: usize,
        request: u32,
    },
    // ---- WebGL2: MRT / framebuffer ----
    DrawBuffers {
        buffers: Vec<u32>,
    },
    ReadBuffer {
        src: u32,
    },
    ClearBufferFloat {
        buffer: u32,
        draw_buffer: u32,
        values: [f32; 4],
    },
    ClearBufferInt {
        buffer: u32,
        draw_buffer: u32,
        values: [i32; 4],
    },
    ClearBufferUint {
        buffer: u32,
        draw_buffer: u32,
        values: [u32; 4],
    },
    ClearBufferDepthStencil {
        depth: f32,
        stencil: i32,
    },
    BlendEquationSeparate {
        mode_rgb: u32,
        mode_alpha: u32,
    },
    StencilFuncSeparate {
        face: u32,
        func: u32,
        reference: i32,
        mask: u32,
    },
    StencilOpSeparate {
        face: u32,
        fail: u32,
        zfail: u32,
        zpass: u32,
    },
    StencilMaskSeparate {
        face: u32,
        mask: u32,
    },
    FramebufferTextureLayer {
        target: u32,
        attachment: u32,
        texture: Option<u32>,
        level: i32,
        layer: i32,
    },
    BlitFramebuffer {
        src: [i32; 4],
        dst: [i32; 4],
        mask: u32,
        filter: u32,
    },
    InvalidateFramebuffer {
        target: u32,
        attachments: Vec<u32>,
    },
    InvalidateSubFramebuffer {
        target: u32,
        attachments: Vec<u32>,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    RenderbufferStorageMultisample {
        samples: i32,
        internal_format: u32,
        width: u32,
        height: u32,
    },
    // ---- WebGL2: texturas 3D / cópia / comprimidas ----
    TexImage3D {
        target: u32,
        level: i32,
        internal_format: u32,
        width: u32,
        height: u32,
        depth: u32,
        format: u32,
        ty: u32,
        data: Option<Vec<u8>>,
    },
    TexSubImage3D {
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: u32,
        height: u32,
        depth: u32,
        format: u32,
        ty: u32,
        data: Vec<u8>,
    },
    TexStorage3D {
        target: u32,
        levels: i32,
        internal_format: u32,
        width: u32,
        height: u32,
        depth: u32,
    },
    CopyTexImage2D {
        target: u32,
        level: i32,
        internal_format: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    CopyTexSubImage2D {
        target: u32,
        level: i32,
        x_offset: i32,
        y_offset: i32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    CopyTexSubImage3D {
        target: u32,
        level: i32,
        x_offset: i32,
        y_offset: i32,
        z_offset: i32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    CompressedTexImage2D {
        target: u32,
        level: i32,
        internal_format: u32,
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    CompressedTexSubImage2D {
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        format: u32,
        data: Vec<u8>,
    },
    TexParameterf {
        target: u32,
        pname: u32,
        param: f32,
    },
    // ---- WebGL2: sampler objects ----
    CreateSampler {
        id: u32,
    },
    DeleteSampler {
        id: u32,
    },
    BindSampler {
        unit: u32,
        id: Option<u32>,
    },
    SamplerParameteri {
        sampler: u32,
        pname: u32,
        param: i32,
    },
    SamplerParameterf {
        sampler: u32,
        pname: u32,
        param: f32,
    },
    // ---- WebGL2: queries (oclusão/TF/timer EXT) ----
    CreateQuery {
        id: u32,
    },
    DeleteQuery {
        id: u32,
    },
    BeginQuery {
        target: u32,
        id: u32,
    },
    EndQuery {
        target: u32,
    },
    /// `queryCounterEXT` (timer): carimbo instantâneo.
    QueryCounter {
        id: u32,
        target: u32,
    },
    // ---- WebGL2: transform feedback ----
    CreateTransformFeedback {
        id: u32,
    },
    DeleteTransformFeedback {
        id: u32,
    },
    BindTransformFeedback {
        id: Option<u32>,
    },
    TransformFeedbackVaryings {
        program: u32,
        varyings: Vec<String>,
        buffer_mode: u32,
    },
    BeginTransformFeedback {
        primitive_mode: u32,
    },
    EndTransformFeedback,
    PauseTransformFeedback,
    ResumeTransformFeedback,
    // ---- WebGL2: sync objects ----
    FenceSync {
        id: u32,
        condition: u32,
        flags: u32,
    },
    DeleteSync {
        id: u32,
    },
    ClientWaitSync {
        id: u32,
        flags: u32,
        /// Nanossegundos; limitado a [`MAX_SYNC_WAIT_NS`] no replay.
        timeout: u64,
    },
    WaitSync {
        id: u32,
        flags: u32,
        timeout: u64,
    },
    // ---- WebGL2: uniform blocks / atributos inteiros / range ----
    /// O índice do bloco é resolvido por nome no replay (o JS só
    /// conhece a ordem de declaração; o driver é a verdade).
    UniformBlockBinding {
        program: u32,
        name: String,
        binding: u32,
    },
    VertexAttribIPointer {
        index: u32,
        size: i32,
        ty: u32,
        stride: i32,
        offset: i64,
    },
    VertexAttribIConst {
        index: u32,
        values: [i32; 4],
        unsigned: bool,
    },
    DrawRangeElements {
        mode: u32,
        start: u32,
        end: u32,
        count: i64,
        ty: u32,
        offset: i64,
    },
    // ---- OES_draw_buffers_indexed ----
    ColorMaskIndexed {
        index: u32,
        r: bool,
        g: bool,
        b: bool,
        a: bool,
    },
    BlendFuncSeparateIndexed {
        index: u32,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    },
    BlendEquationSeparateIndexed {
        index: u32,
        mode_rgb: u32,
        mode_alpha: u32,
    },
    EnableIndexed {
        cap: u32,
        index: u32,
    },
    DisableIndexed {
        cap: u32,
        index: u32,
    },
    Flush,
    Finish,
}

fn jnum(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}
fn ji64(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64)
        .or_else(|| jnum(v).map(|n| n as i64))
}
fn ju32(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64)
        .filter(|n| *n <= u64::from(u32::MAX))
        .map(|n| n as u32)
}
fn jid(v: Option<&Value>) -> Option<Option<u32>> {
    match v {
        None | Some(Value::Null) => Some(None),
        Some(other) => ju32(Some(other)).map(Some),
    }
}
fn jstr(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}
fn jbool(v: Option<&Value>) -> bool {
    v.and_then(Value::as_bool).unwrap_or(false)
}
fn jf32s(v: Option<&Value>, max: usize) -> Option<Vec<f32>> {
    let arr = v.and_then(Value::as_array)?;
    if arr.len() > max {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let n = item.as_f64().filter(|n| is_finite_f32(*n))?;
        out.push(n as f32);
    }
    Some(out)
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) || bytes.len() / 4 * 3 > MAX_BUFFER_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0.iter() {
        let pad = chunk.iter().filter(|c| **c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = if *c == b'=' { 0 } else { val(*c)? };
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

fn jdata(v: Option<&Value>) -> Option<Vec<u8>> {
    base64_decode(jstr(v)?)
}
fn ju32s(v: Option<&Value>, max: usize) -> Option<Vec<u32>> {
    let arr = v.and_then(Value::as_array)?;
    if arr.len() > max {
        return None;
    }
    arr.iter().map(|item| ju32(Some(item))).collect()
}
fn jstrs(v: Option<&Value>, max: usize) -> Option<Vec<String>> {
    let arr = v.and_then(Value::as_array)?;
    if arr.len() > max {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let text = item.as_str()?;
        if text.len() > 128 {
            return None;
        }
        out.push(text.to_string());
    }
    Some(out)
}
fn ji32s<const N: usize>(v: Option<&Value>) -> Option<[i32; N]> {
    let arr = v.and_then(Value::as_array)?;
    if arr.len() != N {
        return None;
    }
    let mut out = [0i32; N];
    for (slot, item) in out.iter_mut().zip(arr.iter()) {
        *slot = ji64(Some(item))? as i32;
    }
    Some(out)
}
fn jf32_arr<const N: usize>(v: Option<&Value>) -> Option<[f32; N]> {
    let values = jf32s(v, N)?;
    if values.len() != N {
        return None;
    }
    let mut out = [0.0f32; N];
    out.copy_from_slice(&values);
    Some(out)
}
fn ju64(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
        .or_else(|| jnum(v).filter(|n| *n >= 0.0).map(|n| n as u64))
}

/// Parse de um comando JSON do shim. `None` = malformado (descarta).
pub fn parse_command(cmd: &Value) -> Option<GlCommand> {
    let op = jstr(cmd.get("op"))?;
    let id = || ju32(cmd.get("id"));
    Some(match op {
        "createBuffer" => GlCommand::CreateBuffer { id: id()? },
        "deleteBuffer" => GlCommand::DeleteBuffer { id: id()? },
        "bindBuffer" => GlCommand::BindBuffer {
            target: ju32(cmd.get("target"))?,
            id: jid(cmd.get("id"))?,
        },
        "bufferData" => {
            let target = ju32(cmd.get("target"))?;
            let usage = ju32(cmd.get("usage"))?;
            match cmd.get("data") {
                Some(Value::Null) | None => GlCommand::BufferDataSize {
                    target,
                    usage,
                    size: ju32(cmd.get("size"))? as usize,
                },
                Some(_) => GlCommand::BufferData {
                    target,
                    usage,
                    data: jdata(cmd.get("data"))?,
                },
            }
        }
        "bufferSubData" => GlCommand::BufferSubData {
            target: ju32(cmd.get("target"))?,
            offset: ju32(cmd.get("offset"))? as usize,
            data: jdata(cmd.get("data"))?,
        },
        "createTexture" => GlCommand::CreateTexture { id: id()? },
        "deleteTexture" => GlCommand::DeleteTexture { id: id()? },
        "bindTexture" => GlCommand::BindTexture {
            target: ju32(cmd.get("target"))?,
            id: jid(cmd.get("id"))?,
        },
        "activeTexture" => GlCommand::ActiveTexture {
            unit: ju32(cmd.get("unit"))?,
        },
        "texImage2D" => GlCommand::TexImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            format: ju32(cmd.get("format"))?,
            ty: ju32(cmd.get("type"))?,
            data: match cmd.get("data") {
                None | Some(Value::Null) => None,
                Some(_) => Some(jdata(cmd.get("data"))?),
            },
            src_offset: match cmd.get("srcOffset") {
                None | Some(Value::Null) => None,
                Some(v) => Some(ji64(Some(v))?),
            },
        },
        "texSubImage2D" => GlCommand::TexSubImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            format: ju32(cmd.get("format"))?,
            ty: ju32(cmd.get("type"))?,
            data: match cmd.get("data") {
                None | Some(Value::Null) => Vec::new(),
                Some(_) => jdata(cmd.get("data"))?,
            },
            src_offset: match cmd.get("srcOffset") {
                None | Some(Value::Null) => None,
                Some(v) => Some(ji64(Some(v))?),
            },
        },
        "texImageNode" => GlCommand::TexImageNode {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            node: ji64(cmd.get("node"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            kind: TexSourceKind::parse(jstr(cmd.get("kind")).unwrap_or("img")),
        },
        "texSubImageNode" => GlCommand::TexSubImageNode {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            node: ji64(cmd.get("node"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            kind: TexSourceKind::parse(jstr(cmd.get("kind")).unwrap_or("img")),
        },
        "texStorage2D" => GlCommand::TexStorage2D {
            target: ju32(cmd.get("target"))?,
            levels: ji64(cmd.get("levels"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "texParameteri" => GlCommand::TexParameteri {
            target: ju32(cmd.get("target"))?,
            pname: ju32(cmd.get("pname"))?,
            param: ji64(cmd.get("param"))? as i32,
        },
        "generateMipmap" => GlCommand::GenerateMipmap {
            target: ju32(cmd.get("target"))?,
        },
        "createShader" => GlCommand::CreateShader {
            id: id()?,
            shader_type: ju32(cmd.get("type"))?,
        },
        "deleteShader" => GlCommand::DeleteShader { id: id()? },
        "shaderSource" => GlCommand::ShaderSource {
            id: id()?,
            source: jstr(cmd.get("source"))?.to_string(),
        },
        "compileShader" => GlCommand::CompileShader { id: id()? },
        "createProgram" => GlCommand::CreateProgram { id: id()? },
        "deleteProgram" => GlCommand::DeleteProgram { id: id()? },
        "attachShader" => GlCommand::AttachShader {
            program: ju32(cmd.get("program"))?,
            shader: ju32(cmd.get("shader"))?,
        },
        "detachShader" => GlCommand::DetachShader {
            program: ju32(cmd.get("program"))?,
            shader: ju32(cmd.get("shader"))?,
        },
        "bindAttribLocation" => GlCommand::BindAttribLocation {
            program: ju32(cmd.get("program"))?,
            index: ju32(cmd.get("index"))?,
            name: jstr(cmd.get("name"))?.to_string(),
        },
        "linkProgram" => GlCommand::LinkProgram { id: id()? },
        "useProgram" => GlCommand::UseProgram {
            id: jid(cmd.get("id"))?,
        },
        "uniform" => {
            let program = ju32(cmd.get("program"))?;
            let name = jstr(cmd.get("name"))?.to_string();
            let kind = jstr(cmd.get("kind"))?;
            let value = match kind {
                "float" => UniformValue::Floats(jf32s(cmd.get("values"), 1024)?),
                "int" => UniformValue::Ints(
                    cmd.get("values")
                        .and_then(Value::as_array)
                        .filter(|a| a.len() <= 1024)?
                        .iter()
                        .map(|v| v.as_i64().map(|n| n as i32))
                        .collect::<Option<Vec<i32>>>()?,
                ),
                "uint" => UniformValue::Uints(
                    cmd.get("values")
                        .and_then(Value::as_array)
                        .filter(|a| a.len() <= 1024)?
                        .iter()
                        .map(|v| {
                            v.as_u64()
                                .filter(|n| *n <= u64::from(u32::MAX))
                                .map(|n| n as u32)
                        })
                        .collect::<Option<Vec<u32>>>()?,
                ),
                "matrix" => {
                    let values = jf32s(cmd.get("values"), 1024)?;
                    let shape = match cmd.get("shape").and_then(Value::as_array) {
                        Some(parts) if parts.len() == 2 => {
                            let cols = ju32(parts.first())?;
                            let rows = ju32(parts.get(1))?;
                            if !(2..=4).contains(&cols) || !(2..=4).contains(&rows) {
                                return None;
                            }
                            (cols as u8, rows as u8)
                        }
                        _ => match values.len() {
                            4 => (2, 2),
                            9 => (3, 3),
                            16 => (4, 4),
                            _ => return None,
                        },
                    };
                    UniformValue::Matrix {
                        transpose: jbool(cmd.get("transpose")),
                        shape,
                        values,
                    }
                }
                _ => return None,
            };
            GlCommand::Uniform {
                program,
                name,
                value,
            }
        }
        "vertexAttribPointer" => GlCommand::VertexAttribPointer {
            index: ju32(cmd.get("index"))?,
            size: ji64(cmd.get("size"))? as i32,
            ty: ju32(cmd.get("type"))?,
            normalized: jbool(cmd.get("normalized")),
            stride: ji64(cmd.get("stride"))? as i32,
            offset: ji64(cmd.get("offset"))?,
        },
        "enableVertexAttribArray" => GlCommand::EnableVertexAttribArray {
            index: ju32(cmd.get("index"))?,
        },
        "disableVertexAttribArray" => GlCommand::DisableVertexAttribArray {
            index: ju32(cmd.get("index"))?,
        },
        "vertexAttribDivisor" => GlCommand::VertexAttribDivisor {
            index: ju32(cmd.get("index"))?,
            divisor: ju32(cmd.get("divisor"))?,
        },
        "vertexAttribConst" => {
            let v = jf32s(cmd.get("values"), 4)?;
            let mut values = [0.0f32, 0.0, 0.0, 1.0];
            for (slot, value) in values.iter_mut().zip(v.iter()) {
                *slot = *value;
            }
            GlCommand::VertexAttribConst {
                index: ju32(cmd.get("index"))?,
                values,
            }
        }
        "createFramebuffer" => GlCommand::CreateFramebuffer { id: id()? },
        "deleteFramebuffer" => GlCommand::DeleteFramebuffer { id: id()? },
        "bindFramebuffer" => GlCommand::BindFramebuffer {
            target: ju32(cmd.get("target"))?,
            id: jid(cmd.get("id"))?,
        },
        "framebufferTexture2D" => GlCommand::FramebufferTexture2D {
            target: ju32(cmd.get("target"))?,
            attachment: ju32(cmd.get("attachment"))?,
            tex_target: ju32(cmd.get("texTarget"))?,
            texture: jid(cmd.get("texture"))?,
            level: ji64(cmd.get("level"))? as i32,
        },
        "framebufferRenderbuffer" => GlCommand::FramebufferRenderbuffer {
            target: ju32(cmd.get("target"))?,
            attachment: ju32(cmd.get("attachment"))?,
            renderbuffer: jid(cmd.get("renderbuffer"))?,
        },
        "createRenderbuffer" => GlCommand::CreateRenderbuffer { id: id()? },
        "deleteRenderbuffer" => GlCommand::DeleteRenderbuffer { id: id()? },
        "bindRenderbuffer" => GlCommand::BindRenderbuffer {
            id: jid(cmd.get("id"))?,
        },
        "renderbufferStorage" => GlCommand::RenderbufferStorage {
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "createVertexArray" => GlCommand::CreateVertexArray { id: id()? },
        "deleteVertexArray" => GlCommand::DeleteVertexArray { id: id()? },
        "bindVertexArray" => GlCommand::BindVertexArray {
            id: jid(cmd.get("id"))?,
        },
        "viewport" => GlCommand::Viewport {
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ji64(cmd.get("width"))? as i32,
            height: ji64(cmd.get("height"))? as i32,
        },
        "scissor" => GlCommand::Scissor {
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ji64(cmd.get("width"))? as i32,
            height: ji64(cmd.get("height"))? as i32,
        },
        "clearColor" => GlCommand::ClearColor {
            r: jnum(cmd.get("r"))? as f32,
            g: jnum(cmd.get("g"))? as f32,
            b: jnum(cmd.get("b"))? as f32,
            a: jnum(cmd.get("a"))? as f32,
        },
        "clearDepth" => GlCommand::ClearDepth {
            depth: jnum(cmd.get("depth"))? as f32,
        },
        "clearStencil" => GlCommand::ClearStencil {
            s: ji64(cmd.get("s"))? as i32,
        },
        "clear" => GlCommand::Clear {
            mask: ju32(cmd.get("mask"))?,
        },
        "enable" => GlCommand::Enable {
            cap: ju32(cmd.get("cap"))?,
        },
        "disable" => GlCommand::Disable {
            cap: ju32(cmd.get("cap"))?,
        },
        "blendFunc" => GlCommand::BlendFunc {
            src: ju32(cmd.get("src"))?,
            dst: ju32(cmd.get("dst"))?,
        },
        "blendFuncSeparate" => GlCommand::BlendFuncSeparate {
            src_rgb: ju32(cmd.get("srcRGB"))?,
            dst_rgb: ju32(cmd.get("dstRGB"))?,
            src_alpha: ju32(cmd.get("srcAlpha"))?,
            dst_alpha: ju32(cmd.get("dstAlpha"))?,
        },
        "blendEquation" => GlCommand::BlendEquation {
            mode: ju32(cmd.get("mode"))?,
        },
        "blendColor" => GlCommand::BlendColor {
            r: jnum(cmd.get("r"))? as f32,
            g: jnum(cmd.get("g"))? as f32,
            b: jnum(cmd.get("b"))? as f32,
            a: jnum(cmd.get("a"))? as f32,
        },
        "depthFunc" => GlCommand::DepthFunc {
            func: ju32(cmd.get("func"))?,
        },
        "depthMask" => GlCommand::DepthMask {
            flag: jbool(cmd.get("flag")),
        },
        "depthRange" => GlCommand::DepthRange {
            near: jnum(cmd.get("near"))? as f32,
            far: jnum(cmd.get("far"))? as f32,
        },
        "cullFace" => GlCommand::CullFace {
            mode: ju32(cmd.get("mode"))?,
        },
        "frontFace" => GlCommand::FrontFace {
            mode: ju32(cmd.get("mode"))?,
        },
        "stencilFunc" => GlCommand::StencilFunc {
            func: ju32(cmd.get("func"))?,
            reference: ji64(cmd.get("ref"))? as i32,
            mask: ju32(cmd.get("mask"))?,
        },
        "stencilOp" => GlCommand::StencilOp {
            fail: ju32(cmd.get("fail"))?,
            zfail: ju32(cmd.get("zfail"))?,
            zpass: ju32(cmd.get("zpass"))?,
        },
        "stencilMask" => GlCommand::StencilMask {
            mask: ju32(cmd.get("mask"))?,
        },
        "colorMask" => GlCommand::ColorMask {
            r: jbool(cmd.get("r")),
            g: jbool(cmd.get("g")),
            b: jbool(cmd.get("b")),
            a: jbool(cmd.get("a")),
        },
        "polygonOffset" => GlCommand::PolygonOffset {
            factor: jnum(cmd.get("factor"))? as f32,
            units: jnum(cmd.get("units"))? as f32,
        },
        "sampleCoverage" => GlCommand::SampleCoverage {
            value: jnum(cmd.get("value"))? as f32,
            invert: jbool(cmd.get("invert")),
        },
        "lineWidth" => GlCommand::LineWidth {
            width: jnum(cmd.get("width"))? as f32,
        },
        "pixelStorei" => GlCommand::PixelStorei {
            pname: ju32(cmd.get("pname"))?,
            param: ji64(cmd.get("param"))? as i32,
        },
        "drawArrays" => GlCommand::DrawArrays {
            mode: ju32(cmd.get("mode"))?,
            first: ji64(cmd.get("first"))?,
            count: ji64(cmd.get("count"))?,
        },
        "drawElements" => GlCommand::DrawElements {
            mode: ju32(cmd.get("mode"))?,
            count: ji64(cmd.get("count"))?,
            ty: ju32(cmd.get("type"))?,
            offset: ji64(cmd.get("offset"))?,
        },
        "drawArraysInstanced" => GlCommand::DrawArraysInstanced {
            mode: ju32(cmd.get("mode"))?,
            first: ji64(cmd.get("first"))?,
            count: ji64(cmd.get("count"))?,
            instances: ji64(cmd.get("instances"))?,
        },
        "drawElementsInstanced" => GlCommand::DrawElementsInstanced {
            mode: ju32(cmd.get("mode"))?,
            count: ji64(cmd.get("count"))?,
            ty: ju32(cmd.get("type"))?,
            offset: ji64(cmd.get("offset"))?,
            instances: ji64(cmd.get("instances"))?,
        },
        "readPixels" => GlCommand::ReadPixels {
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            format: ju32(cmd.get("format")).unwrap_or(gl::RGBA),
            ty: ju32(cmd.get("type")).unwrap_or(gl::UNSIGNED_BYTE),
            offset: match cmd.get("offset") {
                None | Some(Value::Null) => None,
                Some(v) => Some(ji64(Some(v))?),
            },
            request: ju32(cmd.get("request")).unwrap_or(0),
        },
        "bindBufferBase" => GlCommand::BindBufferBase {
            target: ju32(cmd.get("target"))?,
            index: ju32(cmd.get("index"))?,
            id: jid(cmd.get("id"))?,
        },
        "bindBufferRange" => GlCommand::BindBufferRange {
            target: ju32(cmd.get("target"))?,
            index: ju32(cmd.get("index"))?,
            id: jid(cmd.get("id"))?,
            offset: ji64(cmd.get("offset"))?,
            size: ji64(cmd.get("size"))?,
        },
        "copyBufferSubData" => GlCommand::CopyBufferSubData {
            read_target: ju32(cmd.get("readTarget"))?,
            write_target: ju32(cmd.get("writeTarget"))?,
            read_offset: ji64(cmd.get("readOffset"))?,
            write_offset: ji64(cmd.get("writeOffset"))?,
            size: ji64(cmd.get("size"))?,
        },
        "getBufferSubData" => GlCommand::GetBufferSubData {
            target: ju32(cmd.get("target"))?,
            offset: ji64(cmd.get("offset"))?,
            size: ju32(cmd.get("size"))? as usize,
            request: ju32(cmd.get("request")).unwrap_or(0),
        },
        "drawBuffers" => GlCommand::DrawBuffers {
            buffers: ju32s(cmd.get("buffers"), MAX_DRAW_BUFFERS as usize)?,
        },
        "readBuffer" => GlCommand::ReadBuffer {
            src: ju32(cmd.get("src"))?,
        },
        "clearBufferfv" => GlCommand::ClearBufferFloat {
            buffer: ju32(cmd.get("buffer"))?,
            draw_buffer: ju32(cmd.get("drawbuffer"))?,
            values: jf32_arr::<4>(cmd.get("values"))?,
        },
        "clearBufferiv" => GlCommand::ClearBufferInt {
            buffer: ju32(cmd.get("buffer"))?,
            draw_buffer: ju32(cmd.get("drawbuffer"))?,
            values: ji32s::<4>(cmd.get("values"))?,
        },
        "clearBufferuiv" => GlCommand::ClearBufferUint {
            buffer: ju32(cmd.get("buffer"))?,
            draw_buffer: ju32(cmd.get("drawbuffer"))?,
            values: {
                let v = ju32s(cmd.get("values"), 4)?;
                if v.len() != 4 {
                    return None;
                }
                [v[0], v[1], v[2], v[3]]
            },
        },
        "clearBufferfi" => GlCommand::ClearBufferDepthStencil {
            depth: jnum(cmd.get("depth"))? as f32,
            stencil: ji64(cmd.get("stencil"))? as i32,
        },
        "blendEquationSeparate" => GlCommand::BlendEquationSeparate {
            mode_rgb: ju32(cmd.get("modeRGB"))?,
            mode_alpha: ju32(cmd.get("modeAlpha"))?,
        },
        "stencilFuncSeparate" => GlCommand::StencilFuncSeparate {
            face: ju32(cmd.get("face"))?,
            func: ju32(cmd.get("func"))?,
            reference: ji64(cmd.get("ref"))? as i32,
            mask: ju32(cmd.get("mask"))?,
        },
        "stencilOpSeparate" => GlCommand::StencilOpSeparate {
            face: ju32(cmd.get("face"))?,
            fail: ju32(cmd.get("fail"))?,
            zfail: ju32(cmd.get("zfail"))?,
            zpass: ju32(cmd.get("zpass"))?,
        },
        "stencilMaskSeparate" => GlCommand::StencilMaskSeparate {
            face: ju32(cmd.get("face"))?,
            mask: ju32(cmd.get("mask"))?,
        },
        "framebufferTextureLayer" => GlCommand::FramebufferTextureLayer {
            target: ju32(cmd.get("target"))?,
            attachment: ju32(cmd.get("attachment"))?,
            texture: jid(cmd.get("texture"))?,
            level: ji64(cmd.get("level"))? as i32,
            layer: ji64(cmd.get("layer"))? as i32,
        },
        "blitFramebuffer" => GlCommand::BlitFramebuffer {
            src: ji32s::<4>(cmd.get("src"))?,
            dst: ji32s::<4>(cmd.get("dst"))?,
            mask: ju32(cmd.get("mask"))?,
            filter: ju32(cmd.get("filter"))?,
        },
        "invalidateFramebuffer" => GlCommand::InvalidateFramebuffer {
            target: ju32(cmd.get("target"))?,
            attachments: ju32s(cmd.get("attachments"), 16)?,
        },
        "invalidateSubFramebuffer" => GlCommand::InvalidateSubFramebuffer {
            target: ju32(cmd.get("target"))?,
            attachments: ju32s(cmd.get("attachments"), 16)?,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ji64(cmd.get("width"))? as i32,
            height: ji64(cmd.get("height"))? as i32,
        },
        "renderbufferStorageMultisample" => GlCommand::RenderbufferStorageMultisample {
            samples: ji64(cmd.get("samples"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "texImage3D" => GlCommand::TexImage3D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            depth: ju32(cmd.get("depth"))?,
            format: ju32(cmd.get("format"))?,
            ty: ju32(cmd.get("type"))?,
            data: match cmd.get("data") {
                None | Some(Value::Null) => None,
                Some(_) => Some(jdata(cmd.get("data"))?),
            },
        },
        "texSubImage3D" => GlCommand::TexSubImage3D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            z: ji64(cmd.get("z"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            depth: ju32(cmd.get("depth"))?,
            format: ju32(cmd.get("format"))?,
            ty: ju32(cmd.get("type"))?,
            data: jdata(cmd.get("data"))?,
        },
        "texStorage3D" => GlCommand::TexStorage3D {
            target: ju32(cmd.get("target"))?,
            levels: ji64(cmd.get("levels"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            depth: ju32(cmd.get("depth"))?,
        },
        "copyTexImage2D" => GlCommand::CopyTexImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "copyTexSubImage2D" => GlCommand::CopyTexSubImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x_offset: ji64(cmd.get("xoffset"))? as i32,
            y_offset: ji64(cmd.get("yoffset"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "copyTexSubImage3D" => GlCommand::CopyTexSubImage3D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x_offset: ji64(cmd.get("xoffset"))? as i32,
            y_offset: ji64(cmd.get("yoffset"))? as i32,
            z_offset: ji64(cmd.get("zoffset"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
        },
        "compressedTexImage2D" => GlCommand::CompressedTexImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            internal_format: ju32(cmd.get("internalFormat"))?,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            data: jdata(cmd.get("data"))?,
        },
        "compressedTexSubImage2D" => GlCommand::CompressedTexSubImage2D {
            target: ju32(cmd.get("target"))?,
            level: ji64(cmd.get("level"))? as i32,
            x: ji64(cmd.get("x"))? as i32,
            y: ji64(cmd.get("y"))? as i32,
            width: ju32(cmd.get("width"))?,
            height: ju32(cmd.get("height"))?,
            format: ju32(cmd.get("format"))?,
            data: jdata(cmd.get("data"))?,
        },
        "texParameterf" => GlCommand::TexParameterf {
            target: ju32(cmd.get("target"))?,
            pname: ju32(cmd.get("pname"))?,
            param: jnum(cmd.get("param"))? as f32,
        },
        "createSampler" => GlCommand::CreateSampler { id: id()? },
        "deleteSampler" => GlCommand::DeleteSampler { id: id()? },
        "bindSampler" => GlCommand::BindSampler {
            unit: ju32(cmd.get("unit"))?,
            id: jid(cmd.get("id"))?,
        },
        "samplerParameteri" => GlCommand::SamplerParameteri {
            sampler: ju32(cmd.get("sampler"))?,
            pname: ju32(cmd.get("pname"))?,
            param: ji64(cmd.get("param"))? as i32,
        },
        "samplerParameterf" => GlCommand::SamplerParameterf {
            sampler: ju32(cmd.get("sampler"))?,
            pname: ju32(cmd.get("pname"))?,
            param: jnum(cmd.get("param"))? as f32,
        },
        "createQuery" => GlCommand::CreateQuery { id: id()? },
        "deleteQuery" => GlCommand::DeleteQuery { id: id()? },
        "beginQuery" => GlCommand::BeginQuery {
            target: ju32(cmd.get("target"))?,
            id: id()?,
        },
        "endQuery" => GlCommand::EndQuery {
            target: ju32(cmd.get("target"))?,
        },
        "queryCounter" => GlCommand::QueryCounter {
            id: id()?,
            target: ju32(cmd.get("target"))?,
        },
        "createTransformFeedback" => GlCommand::CreateTransformFeedback { id: id()? },
        "deleteTransformFeedback" => GlCommand::DeleteTransformFeedback { id: id()? },
        "bindTransformFeedback" => GlCommand::BindTransformFeedback {
            id: jid(cmd.get("id"))?,
        },
        "transformFeedbackVaryings" => GlCommand::TransformFeedbackVaryings {
            program: ju32(cmd.get("program"))?,
            varyings: jstrs(cmd.get("varyings"), 64)?,
            buffer_mode: ju32(cmd.get("bufferMode"))?,
        },
        "beginTransformFeedback" => GlCommand::BeginTransformFeedback {
            primitive_mode: ju32(cmd.get("primitiveMode"))?,
        },
        "endTransformFeedback" => GlCommand::EndTransformFeedback,
        "pauseTransformFeedback" => GlCommand::PauseTransformFeedback,
        "resumeTransformFeedback" => GlCommand::ResumeTransformFeedback,
        "fenceSync" => GlCommand::FenceSync {
            id: id()?,
            condition: ju32(cmd.get("condition"))?,
            flags: ju32(cmd.get("flags"))?,
        },
        "deleteSync" => GlCommand::DeleteSync { id: id()? },
        "clientWaitSync" => GlCommand::ClientWaitSync {
            id: id()?,
            flags: ju32(cmd.get("flags"))?,
            timeout: ju64(cmd.get("timeout"))?,
        },
        "waitSync" => GlCommand::WaitSync {
            id: id()?,
            flags: ju32(cmd.get("flags"))?,
            timeout: ju64(cmd.get("timeout"))?,
        },
        "uniformBlockBinding" => GlCommand::UniformBlockBinding {
            program: ju32(cmd.get("program"))?,
            name: jstr(cmd.get("name"))?.to_string(),
            binding: ju32(cmd.get("binding"))?,
        },
        "vertexAttribIPointer" => GlCommand::VertexAttribIPointer {
            index: ju32(cmd.get("index"))?,
            size: ji64(cmd.get("size"))? as i32,
            ty: ju32(cmd.get("type"))?,
            stride: ji64(cmd.get("stride"))? as i32,
            offset: ji64(cmd.get("offset"))?,
        },
        "vertexAttribIConst" => GlCommand::VertexAttribIConst {
            index: ju32(cmd.get("index"))?,
            values: ji32s::<4>(cmd.get("values"))?,
            unsigned: jbool(cmd.get("unsigned")),
        },
        "drawRangeElements" => GlCommand::DrawRangeElements {
            mode: ju32(cmd.get("mode"))?,
            start: ju32(cmd.get("start"))?,
            end: ju32(cmd.get("end"))?,
            count: ji64(cmd.get("count"))?,
            ty: ju32(cmd.get("type"))?,
            offset: ji64(cmd.get("offset"))?,
        },
        "colorMaskIndexed" => GlCommand::ColorMaskIndexed {
            index: ju32(cmd.get("index"))?,
            r: jbool(cmd.get("r")),
            g: jbool(cmd.get("g")),
            b: jbool(cmd.get("b")),
            a: jbool(cmd.get("a")),
        },
        "blendFuncSeparateIndexed" => GlCommand::BlendFuncSeparateIndexed {
            index: ju32(cmd.get("index"))?,
            src_rgb: ju32(cmd.get("srcRGB"))?,
            dst_rgb: ju32(cmd.get("dstRGB"))?,
            src_alpha: ju32(cmd.get("srcAlpha"))?,
            dst_alpha: ju32(cmd.get("dstAlpha"))?,
        },
        "blendEquationSeparateIndexed" => GlCommand::BlendEquationSeparateIndexed {
            index: ju32(cmd.get("index"))?,
            mode_rgb: ju32(cmd.get("modeRGB"))?,
            mode_alpha: ju32(cmd.get("modeAlpha"))?,
        },
        "enableIndexed" => GlCommand::EnableIndexed {
            cap: ju32(cmd.get("cap"))?,
            index: ju32(cmd.get("index"))?,
        },
        "disableIndexed" => GlCommand::DisableIndexed {
            cap: ju32(cmd.get("cap"))?,
            index: ju32(cmd.get("index"))?,
        },
        "flush" => GlCommand::Flush,
        "finish" => GlCommand::Finish,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Validador com estado (peneira anti-driver)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct AttribState {
    enabled: bool,
    buffer: Option<u32>,
    size: i32,
    ty: u32,
    stride: i32,
    offset: i64,
    divisor: u32,
}

#[derive(Debug, Clone, Copy)]
struct TextureInfo {
    width: u32,
    height: u32,
    depth: u32,
    // Guardado p/ diagnóstico/validações de formato.
    #[allow(dead_code)]
    internal_format: u32,
    /// texStorage*: texImage posterior é erro (immutable format).
    immutable: bool,
}

impl TextureInfo {
    fn empty() -> TextureInfo {
        TextureInfo {
            width: 0,
            height: 0,
            depth: 1,
            internal_format: gl::RGBA,
            immutable: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ShaderInfo {
    shader_type: u32,
    has_source: bool,
    compiled: bool,
    /// Fonte guardada p/ conferir varyings de transform feedback
    /// e tipos (capacidade do buffer de captura) no link/draw.
    source: String,
}

#[derive(Debug, Clone, Default)]
struct ProgramInfo {
    attached: Vec<u32>,
    linked: bool,
    tf_varyings: Vec<String>,
    tf_buffer_mode: u32,
    tf_declared: bool,
    /// Uniforms inteiros (unidades de sampler) p/ feedback loop.
    int_uniforms: HashMap<String, i32>,
}

/// Estado de um VAO: atributos + element buffer são do objeto
/// (WebGL2; no WebGL1 com a extensão, idem). O VAO default é um
/// estado próprio, igual ao GL.
#[derive(Debug, Clone, Copy)]
struct VaoState {
    attribs: [AttribState; MAX_ATTRIBS as usize],
    element_buffer: Option<u32>,
}

impl Default for VaoState {
    fn default() -> Self {
        VaoState {
            attribs: [AttribState::default(); MAX_ATTRIBS as usize],
            element_buffer: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attachment {
    Texture(u32),
    Renderbuffer(u32),
}

/// Estado de um FBO: anexos + draw/read buffers (MRT).
#[derive(Debug, Clone)]
struct FbState {
    attachments: HashMap<u32, Attachment>,
    draw_buffers: Vec<u32>,
    read_buffer: u32,
}

impl Default for FbState {
    fn default() -> Self {
        FbState {
            attachments: HashMap::new(),
            draw_buffers: vec![gl::COLOR_ATTACHMENT0],
            read_buffer: gl::COLOR_ATTACHMENT0,
        }
    }
}

/// Binding indexado (uniform/TF): buffer + faixa (None = inteiro).
#[derive(Debug, Clone, Copy)]
struct IndexedBinding {
    buffer: u32,
    offset: usize,
    size: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default)]
struct QueryInfo {
    target: Option<u32>,
    active: bool,
}

/// Transform feedback ativo (não pausado) ou pausado.
#[derive(Debug, Clone, Copy)]
struct TfActive {
    primitive_mode: u32,
    paused: bool,
    program: Option<u32>,
}

/// Estado rastreado + validação. Persistente entre lotes (o contexto
/// GL também é). `validate` devolve `Ok` se o comando pode ir ao
/// replay; `Err(código GL)` entra na fila de `getError`.
#[derive(Debug, Clone)]
pub struct GlValidator {
    pub version: u32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    buffers: HashMap<u32, usize>,
    /// Cópia dos dados de index buffers (teto) p/ conferir índices.
    index_data: HashMap<u32, Vec<u8>>,
    textures: HashMap<u32, TextureInfo>,
    shaders: HashMap<u32, ShaderInfo>,
    programs: HashMap<u32, ProgramInfo>,
    framebuffers: HashMap<u32, FbState>,
    renderbuffers: HashMap<u32, (u32, u32, u32)>,
    vertex_arrays: HashMap<u32, VaoState>,
    samplers: HashMap<u32, ()>,
    queries: HashMap<u32, QueryInfo>,
    transform_feedbacks: HashMap<u32, ()>,
    syncs: HashMap<u32, ()>,
    bound_array_buffer: Option<u32>,
    /// Targets genéricos WebGL2 (copy/uniform/TF/pixel).
    bound_generic_buffers: HashMap<u32, Option<u32>>,
    uniform_bindings: [Option<IndexedBinding>; MAX_UNIFORM_BUFFER_BINDINGS as usize],
    tf_bindings: [Option<IndexedBinding>; MAX_TRANSFORM_FEEDBACK_BINDINGS as usize],
    bound_textures: [Option<u32>; MAX_TEXTURE_UNITS as usize],
    bound_samplers: [Option<u32>; MAX_TEXTURE_UNITS as usize],
    active_unit: u32,
    current_program: Option<u32>,
    bound_draw_framebuffer: Option<u32>,
    bound_read_framebuffer: Option<u32>,
    /// Draw/read buffers do framebuffer default (canvas).
    default_draw_buffers: Vec<u32>,
    default_read_buffer: u32,
    bound_renderbuffer: Option<u32>,
    bound_vertex_array: Option<u32>,
    default_vao: VaoState,
    bound_transform_feedback: Option<u32>,
    tf_active: Option<TfActive>,
    active_queries: HashMap<u32, u32>,
    total_buffer_bytes: usize,
    errors: Vec<u32>,
    unpack_flip_y: bool,
    unpack_premultiply: bool,
}

impl GlValidator {
    pub fn new(version: u32, canvas_width: u32, canvas_height: u32) -> Self {
        GlValidator {
            version: if version >= 2 { 2 } else { 1 },
            canvas_width: canvas_width.clamp(1, MAX_GL_DIM),
            canvas_height: canvas_height.clamp(1, MAX_GL_DIM),
            buffers: HashMap::new(),
            index_data: HashMap::new(),
            textures: HashMap::new(),
            shaders: HashMap::new(),
            programs: HashMap::new(),
            framebuffers: HashMap::new(),
            renderbuffers: HashMap::new(),
            vertex_arrays: HashMap::new(),
            samplers: HashMap::new(),
            queries: HashMap::new(),
            transform_feedbacks: HashMap::new(),
            syncs: HashMap::new(),
            bound_array_buffer: None,
            bound_generic_buffers: HashMap::new(),
            uniform_bindings: [None; MAX_UNIFORM_BUFFER_BINDINGS as usize],
            tf_bindings: [None; MAX_TRANSFORM_FEEDBACK_BINDINGS as usize],
            bound_textures: [None; MAX_TEXTURE_UNITS as usize],
            bound_samplers: [None; MAX_TEXTURE_UNITS as usize],
            active_unit: 0,
            current_program: None,
            bound_draw_framebuffer: None,
            bound_read_framebuffer: None,
            default_draw_buffers: vec![gl::BACK],
            default_read_buffer: gl::BACK,
            bound_renderbuffer: None,
            bound_vertex_array: None,
            default_vao: VaoState::default(),
            bound_transform_feedback: None,
            tf_active: None,
            active_queries: HashMap::new(),
            total_buffer_bytes: 0,
            errors: Vec::new(),
            unpack_flip_y: false,
            unpack_premultiply: false,
        }
    }
    pub fn take_error(&mut self) -> u32 {
        if self.errors.is_empty() {
            0
        } else {
            self.errors.remove(0)
        }
    }
    pub fn error_count(&self) -> usize {
        self.errors.len()
    }
    fn fail(&mut self, code: u32) -> Result<(), u32> {
        if self.errors.len() < 64 {
            self.errors.push(code);
        }
        Err(code)
    }
    fn bound_buffer(&self, target: u32) -> Option<u32> {
        match target {
            gl::ARRAY_BUFFER => self.bound_array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.cur_vao().element_buffer,
            _ => self.bound_generic_buffers.get(&target).copied().flatten(),
        }
    }
    fn cur_vao(&self) -> &VaoState {
        match self.bound_vertex_array {
            Some(id) => self.vertex_arrays.get(&id).unwrap_or(&self.default_vao),
            None => &self.default_vao,
        }
    }
    fn cur_vao_mut(&mut self) -> &mut VaoState {
        match self.bound_vertex_array {
            Some(id) => self.vertex_arrays.entry(id).or_default(),
            None => &mut self.default_vao,
        }
    }
    fn require_v2(&mut self) -> Result<(), u32> {
        if self.version >= 2 {
            Ok(())
        } else {
            self.fail(GL_INVALID_OPERATION)
        }
    }
    /// Buffer está capturado por um binding indexado de TF?
    fn tf_bound_buffer(&self, buffer: u32) -> bool {
        self.tf_bindings
            .iter()
            .any(|b| b.is_some_and(|binding| binding.buffer == buffer))
    }
    /// FBO ligado p/ um target (None = default/canvas).
    fn fb_for_target(&self, target: u32) -> Option<u32> {
        match target {
            gl::READ_FRAMEBUFFER => self.bound_read_framebuffer,
            _ => self.bound_draw_framebuffer,
        }
    }
    /// Estado do draw FBO (None = canvas/default).
    fn draw_fb_state(&self) -> Option<&FbState> {
        self.bound_draw_framebuffer
            .and_then(|id| self.framebuffers.get(&id))
    }

    pub fn validate(&mut self, cmd: &GlCommand) -> Result<(), u32> {
        match cmd {
            GlCommand::CreateBuffer { id } => {
                if self.buffers.len() >= MAX_GL_OBJECTS && !self.buffers.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.buffers.entry(*id).or_insert(0);
                Ok(())
            }
            GlCommand::DeleteBuffer { id } => {
                // Buffer referenciado por VAO/binding indexado continua
                // vivo no GL (delete só marca); mantém o tamanho p/ a
                // validação de draw não rejeitar uso legítimo.
                let referenced = self.default_vao.element_buffer == Some(*id)
                    || self
                        .default_vao
                        .attribs
                        .iter()
                        .any(|a| a.buffer == Some(*id))
                    || self.vertex_arrays.values().any(|vao| {
                        vao.element_buffer == Some(*id)
                            || vao.attribs.iter().any(|a| a.buffer == Some(*id))
                    })
                    || self.tf_bound_buffer(*id)
                    || self
                        .uniform_bindings
                        .iter()
                        .any(|b| b.is_some_and(|binding| binding.buffer == *id));
                if !referenced {
                    if let Some(size) = self.buffers.remove(id) {
                        self.total_buffer_bytes = self.total_buffer_bytes.saturating_sub(size);
                    }
                    self.index_data.remove(id);
                }
                if self.bound_array_buffer == Some(*id) {
                    self.bound_array_buffer = None;
                }
                if self.cur_vao().element_buffer == Some(*id) {
                    self.cur_vao_mut().element_buffer = None;
                }
                for slot in self.bound_generic_buffers.values_mut() {
                    if *slot == Some(*id) {
                        *slot = None;
                    }
                }
                Ok(())
            }
            GlCommand::BindBuffer { target, id } => {
                if !valid_buffer_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                // Com TF ativo, mexer no binding genérico de TF ou
                // ligar um buffer capturado como ARRAY é erro.
                if self.tf_active.is_some_and(|tf| !tf.paused)
                    && (*target == gl::TRANSFORM_FEEDBACK_BUFFER
                        || id.is_some_and(|id| self.tf_bound_buffer(id)))
                {
                    return self.fail(GL_INVALID_OPERATION);
                }
                if let Some(id) = id {
                    self.buffers.entry(*id).or_insert(0);
                }
                match *target {
                    gl::ARRAY_BUFFER => self.bound_array_buffer = *id,
                    gl::ELEMENT_ARRAY_BUFFER => self.cur_vao_mut().element_buffer = *id,
                    other => {
                        self.bound_generic_buffers.insert(other, *id);
                    }
                }
                Ok(())
            }
            GlCommand::BufferData {
                target,
                usage,
                data,
            } => self.buffer_data(*target, *usage, data.len(), Some(data)),
            GlCommand::BufferDataSize {
                target,
                usage,
                size,
            } => self.buffer_data(*target, *usage, *size, None),
            GlCommand::BufferSubData {
                target,
                offset,
                data,
            } => {
                if !valid_buffer_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                let Some(id) = self.bound_buffer(*target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                if self.tf_active.is_some_and(|tf| !tf.paused) && self.tf_bound_buffer(id) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let size = self.buffers.get(&id).copied().unwrap_or(0);
                if offset.saturating_add(data.len()) > size {
                    return self.fail(GL_INVALID_VALUE);
                }
                if *target == gl::ELEMENT_ARRAY_BUFFER {
                    if let Some(copy) = self.index_data.get_mut(&id) {
                        if offset + data.len() <= copy.len() {
                            copy[*offset..*offset + data.len()].copy_from_slice(data);
                        }
                    }
                }
                Ok(())
            }
            GlCommand::CreateTexture { id } => {
                if self.textures.len() >= MAX_GL_OBJECTS && !self.textures.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.textures.entry(*id).or_insert_with(TextureInfo::empty);
                Ok(())
            }
            GlCommand::DeleteTexture { id } => {
                self.textures.remove(id);
                for slot in self.bound_textures.iter_mut() {
                    if *slot == Some(*id) {
                        *slot = None;
                    }
                }
                for fb in self.framebuffers.values_mut() {
                    fb.attachments
                        .retain(|_, att| *att != Attachment::Texture(*id));
                }
                Ok(())
            }
            GlCommand::BindTexture { target, id } => {
                if !valid_texture_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if let Some(id) = id {
                    self.textures.entry(*id).or_insert_with(TextureInfo::empty);
                }
                self.bound_textures[self.active_unit as usize] = *id;
                Ok(())
            }
            GlCommand::ActiveTexture { unit } => {
                // Shim manda o índice (0..), não TEXTURE0+n.
                if *unit >= MAX_TEXTURE_UNITS {
                    return self.fail(GL_INVALID_ENUM);
                }
                self.active_unit = *unit;
                Ok(())
            }
            GlCommand::TexImage2D {
                target,
                level,
                internal_format,
                width,
                height,
                format,
                ty,
                data,
                src_offset,
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_format(*internal_format, *format, *ty, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *level > 12 {
                    return self.fail(GL_INVALID_VALUE);
                }
                if *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                if u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                let expected = tex_byte_len(*width, *height, *format, *ty);
                if expected > MAX_TEXTURE_BYTES {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                if let Some(data) = data {
                    if data.len() != expected {
                        return self.fail(GL_INVALID_VALUE);
                    }
                }
                if let Some(src_offset) = src_offset {
                    if self.version < 2 || *src_offset < 0 {
                        return self.fail(GL_INVALID_VALUE);
                    }
                    let Some(unpack) = self.bound_buffer(gl::PIXEL_UNPACK_BUFFER) else {
                        return self.fail(GL_INVALID_OPERATION);
                    };
                    let size = self.buffers.get(&unpack).copied().unwrap_or(0);
                    if (*src_offset as usize).saturating_add(expected) > size {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    if *level == 0 {
                        self.textures.insert(
                            id,
                            TextureInfo {
                                width: *width,
                                height: *height,
                                depth: 1,
                                internal_format: *internal_format,
                                immutable: false,
                            },
                        );
                    }
                }
                Ok(())
            }
            GlCommand::TexSubImage2D {
                target,
                level,
                x,
                y,
                width,
                height,
                format,
                ty,
                data,
                src_offset,
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_format(*format, *format, *ty, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                let Some(id) = self.bound_textures[self.active_unit as usize] else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let info = self.textures.get(&id).copied();
                let (tw, th) = info.map(|i| (i.width, i.height)).unwrap_or((0, 0));
                if *level < 0
                    || *x < 0
                    || *y < 0
                    || (*x as u32).saturating_add(*width) > tw.max(*width)
                    || (*y as u32).saturating_add(*height) > th.max(*height)
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                let expected = tex_byte_len(*width, *height, *format, *ty);
                match src_offset {
                    Some(src_offset) => {
                        if self.version < 2 || *src_offset < 0 {
                            return self.fail(GL_INVALID_VALUE);
                        }
                        let Some(unpack) = self.bound_buffer(gl::PIXEL_UNPACK_BUFFER) else {
                            return self.fail(GL_INVALID_OPERATION);
                        };
                        let size = self.buffers.get(&unpack).copied().unwrap_or(0);
                        if (*src_offset as usize).saturating_add(expected) > size {
                            return self.fail(GL_INVALID_OPERATION);
                        }
                    }
                    None => {
                        if data.len() != expected {
                            return self.fail(GL_INVALID_VALUE);
                        }
                    }
                }
                Ok(())
            }
            GlCommand::TexImageNode {
                target,
                level,
                internal_format,
                width,
                height,
                ..
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_format(
                        *internal_format,
                        gl::RGBA,
                        gl::UNSIGNED_BYTE,
                        self.version,
                    ) && *internal_format != gl::RGBA
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                if *width > 0 && u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    if *level == 0 {
                        self.textures.insert(
                            id,
                            TextureInfo {
                                width: *width,
                                height: *height,
                                depth: 1,
                                internal_format: *internal_format,
                                immutable: false,
                            },
                        );
                    }
                }
                Ok(())
            }
            GlCommand::TexSubImageNode {
                target,
                level,
                x,
                y,
                width,
                height,
                ..
            } => {
                if !valid_texture_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *x < 0 || *y < 0 || *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_textures[self.active_unit as usize].is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::TexStorage2D {
                target,
                levels,
                internal_format,
                width,
                height,
            } => {
                if self.version < 2 {
                    return self.fail(GL_INVALID_OPERATION);
                }
                if !valid_texture_target(*target, self.version)
                    || !valid_sized_format(*internal_format)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *levels < 1 || *levels > 13 || *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                if u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    self.textures.insert(
                        id,
                        TextureInfo {
                            width: *width,
                            height: *height,
                            depth: 1,
                            internal_format: *internal_format,
                            immutable: true,
                        },
                    );
                }
                Ok(())
            }
            GlCommand::TexParameteri {
                target,
                pname,
                param,
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_param(*pname, *param, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                // WebGL1: NPOT não pode repeat/mipmap (viraria textura
                // incompleta silenciosa; aqui é erro explícito).
                if self.version == 1 {
                    if let Some(id) = self.bound_textures[self.active_unit as usize] {
                        if let Some(info) = self.textures.get(&id) {
                            let npot =
                                !info.width.is_power_of_two() || !info.height.is_power_of_two();
                            let wrap_repeat = matches!(*pname, 0x2802 | 0x2803)
                                && matches!(*param, 0x2901 | 0x8370);
                            let mipmap_filter =
                                *pname == 0x2801 && matches!(*param, 0x2700..=0x2703);
                            if npot && info.width > 0 && (wrap_repeat || mipmap_filter) {
                                return self.fail(GL_INVALID_OPERATION);
                            }
                        }
                    }
                }
                Ok(())
            }
            GlCommand::GenerateMipmap { target } => {
                if !valid_texture_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.version == 1 {
                    if let Some(id) = self.bound_textures[self.active_unit as usize] {
                        if let Some(info) = self.textures.get(&id) {
                            if info.width == 0
                                || !info.width.is_power_of_two()
                                || !info.height.is_power_of_two()
                            {
                                return self.fail(GL_INVALID_OPERATION);
                            }
                        }
                    }
                }
                Ok(())
            }
            GlCommand::CreateShader { id, shader_type } => {
                if !matches!(*shader_type, gl::VERTEX_SHADER | gl::FRAGMENT_SHADER) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.shaders.len() >= MAX_GL_OBJECTS && !self.shaders.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.shaders.insert(
                    *id,
                    ShaderInfo {
                        shader_type: *shader_type,
                        has_source: false,
                        compiled: false,
                        source: String::new(),
                    },
                );
                Ok(())
            }
            GlCommand::DeleteShader { id } => {
                self.shaders.remove(id);
                Ok(())
            }
            GlCommand::ShaderSource { id, source } => {
                if source.len() > MAX_SHADER_BYTES {
                    return self.fail(GL_INVALID_VALUE);
                }
                if shader_source_rejected(source, self.version) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                match self.shaders.get_mut(id) {
                    Some(info) => {
                        info.has_source = true;
                        info.compiled = false;
                        info.source = source.clone();
                        Ok(())
                    }
                    None => self.fail(GL_INVALID_OPERATION),
                }
            }
            GlCommand::CompileShader { id } => match self.shaders.get_mut(id) {
                Some(info) if info.has_source => {
                    // Compilação real é do driver no replay; aqui só
                    // marcamos (o log volta pelo host se falhar).
                    info.compiled = true;
                    Ok(())
                }
                _ => self.fail(GL_INVALID_OPERATION),
            },
            GlCommand::CreateProgram { id } => {
                self.programs.entry(*id).or_default();
                Ok(())
            }
            GlCommand::DeleteProgram { id } => {
                self.programs.remove(id);
                if self.current_program == Some(*id) {
                    self.current_program = None;
                }
                Ok(())
            }
            GlCommand::AttachShader { program, shader } => {
                if !self.shaders.contains_key(shader) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                match self.programs.get_mut(program) {
                    Some(info) => {
                        if !info.attached.contains(shader) {
                            if info.attached.len() >= 8 {
                                return self.fail(GL_INVALID_OPERATION);
                            }
                            info.attached.push(*shader);
                        }
                        Ok(())
                    }
                    None => self.fail(GL_INVALID_OPERATION),
                }
            }
            GlCommand::DetachShader { program, shader } => {
                if let Some(info) = self.programs.get_mut(program) {
                    info.attached.retain(|s| s != shader);
                }
                Ok(())
            }
            GlCommand::BindAttribLocation {
                program,
                index,
                name,
            } => {
                if *index >= MAX_ATTRIBS || !valid_glsl_name(name) {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.programs.contains_key(program) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_OPERATION)
                }
            }
            GlCommand::LinkProgram { id } => {
                let Some(info) = self.programs.get(id).cloned() else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let vertex_source = info.attached.iter().find_map(|s| {
                    self.shaders.get(s).and_then(|sh| {
                        (sh.shader_type == gl::VERTEX_SHADER).then(|| sh.source.clone())
                    })
                });
                let has_fragment = info.attached.iter().any(|s| {
                    self.shaders
                        .get(s)
                        .is_some_and(|sh| sh.shader_type == gl::FRAGMENT_SHADER)
                });
                // Varyings de TF precisam existir como `out` do VS.
                let tf_ok = if info.tf_declared {
                    match &vertex_source {
                        Some(source) => {
                            let outs = parse_glsl_outs(source);
                            info.tf_varyings
                                .iter()
                                .all(|name| outs.iter().any(|(out, _)| out == name))
                        }
                        None => false,
                    }
                } else {
                    true
                };
                let linked = vertex_source.is_some() && has_fragment && tf_ok;
                if let Some(info) = self.programs.get_mut(id) {
                    info.linked = linked;
                }
                if linked {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_OPERATION)
                }
            }
            GlCommand::UseProgram { id } => {
                if self.tf_active.is_some_and(|tf| !tf.paused)
                    && *id != self.tf_active.and_then(|tf| tf.program)
                {
                    return self.fail(GL_INVALID_OPERATION);
                }
                match id {
                    None => {
                        self.current_program = None;
                        Ok(())
                    }
                    Some(id) => match self.programs.get(id) {
                        Some(info) if info.linked => {
                            self.current_program = Some(*id);
                            Ok(())
                        }
                        _ => self.fail(GL_INVALID_OPERATION),
                    },
                }
            }
            GlCommand::Uniform {
                program,
                name,
                value,
            } => {
                if !valid_glsl_name(name) {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !self.programs.contains_key(program) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let count = match value {
                    UniformValue::Floats(v) => v.len(),
                    UniformValue::Ints(v) => v.len(),
                    UniformValue::Uints(v) => v.len(),
                    UniformValue::Matrix { values, .. } => values.len(),
                };
                if count == 0 || count > 1024 {
                    return self.fail(GL_INVALID_VALUE);
                }
                if let UniformValue::Matrix { shape, values, .. } = value {
                    let per_matrix = usize::from(shape.0) * usize::from(shape.1);
                    if per_matrix == 0 || values.len() % per_matrix != 0 || values.len() > 64 {
                        return self.fail(GL_INVALID_VALUE);
                    }
                }
                if let UniformValue::Ints(values) = value {
                    if let Some(info) = self.programs.get_mut(program) {
                        if let Some(first) = values.first() {
                            info.int_uniforms.insert(name.clone(), *first);
                        }
                    }
                }
                Ok(())
            }
            GlCommand::VertexAttribPointer {
                index,
                size,
                ty,
                normalized: _,
                stride,
                offset,
            } => {
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !(1..=4).contains(size) || !valid_attrib_type(*ty, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *stride < 0 || *stride > 255 || *offset < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                let type_size = attrib_type_size(*ty) as i64;
                if type_size > 0 && offset % type_size != 0 {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let Some(buffer) = self.bound_array_buffer else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let attrib = &mut self.cur_vao_mut().attribs[*index as usize];
                attrib.buffer = Some(buffer);
                attrib.size = *size;
                attrib.ty = *ty;
                attrib.stride = *stride;
                attrib.offset = *offset;
                Ok(())
            }
            GlCommand::EnableVertexAttribArray { index } => {
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.cur_vao_mut().attribs[*index as usize].enabled = true;
                Ok(())
            }
            GlCommand::DisableVertexAttribArray { index } => {
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.cur_vao_mut().attribs[*index as usize].enabled = false;
                Ok(())
            }
            GlCommand::VertexAttribDivisor { index, divisor } => {
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.cur_vao_mut().attribs[*index as usize].divisor = *divisor;
                Ok(())
            }
            GlCommand::VertexAttribConst { index, .. } => {
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::CreateFramebuffer { id } => {
                if self.framebuffers.len() >= MAX_GL_OBJECTS && !self.framebuffers.contains_key(id)
                {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.framebuffers.entry(*id).or_default();
                Ok(())
            }
            GlCommand::DeleteFramebuffer { id } => {
                self.framebuffers.remove(id);
                if self.bound_draw_framebuffer == Some(*id) {
                    self.bound_draw_framebuffer = None;
                }
                if self.bound_read_framebuffer == Some(*id) {
                    self.bound_read_framebuffer = None;
                }
                Ok(())
            }
            GlCommand::BindFramebuffer { target, id } => {
                if !matches!(
                    *target,
                    gl::FRAMEBUFFER | gl::DRAW_FRAMEBUFFER | gl::READ_FRAMEBUFFER
                ) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.version == 1 && *target != gl::FRAMEBUFFER {
                    return self.fail(GL_INVALID_ENUM);
                }
                if let Some(id) = id {
                    self.framebuffers.entry(*id).or_default();
                }
                match *target {
                    gl::DRAW_FRAMEBUFFER => self.bound_draw_framebuffer = *id,
                    gl::READ_FRAMEBUFFER => self.bound_read_framebuffer = *id,
                    _ => {
                        self.bound_draw_framebuffer = *id;
                        self.bound_read_framebuffer = *id;
                    }
                }
                Ok(())
            }
            GlCommand::FramebufferTexture2D {
                target,
                attachment,
                tex_target,
                texture,
                level,
            } => {
                if !valid_framebuffer_target(*target, self.version)
                    || !valid_attachment(*attachment)
                    || !valid_texture_target(*tex_target, self.version)
                    || *level < 0
                    || *level > 12
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if let Some(texture) = texture {
                    if !self.textures.contains_key(texture) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
                let Some(fb_id) = self.fb_for_target(*target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let state = self.framebuffers.entry(fb_id).or_default();
                match texture {
                    Some(texture) => {
                        state
                            .attachments
                            .insert(*attachment, Attachment::Texture(*texture));
                    }
                    None => {
                        state.attachments.remove(attachment);
                    }
                }
                Ok(())
            }
            GlCommand::FramebufferRenderbuffer {
                target,
                attachment,
                renderbuffer,
            } => {
                if !valid_framebuffer_target(*target, self.version)
                    || !valid_attachment(*attachment)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if let Some(rb) = renderbuffer {
                    if !self.renderbuffers.contains_key(rb) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
                let Some(fb_id) = self.fb_for_target(*target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let state = self.framebuffers.entry(fb_id).or_default();
                match renderbuffer {
                    Some(rb) => {
                        state
                            .attachments
                            .insert(*attachment, Attachment::Renderbuffer(*rb));
                    }
                    None => {
                        state.attachments.remove(attachment);
                    }
                }
                Ok(())
            }
            GlCommand::CreateRenderbuffer { id } => {
                self.renderbuffers.entry(*id).or_insert((0, 0, 0));
                Ok(())
            }
            GlCommand::DeleteRenderbuffer { id } => {
                self.renderbuffers.remove(id);
                if self.bound_renderbuffer == Some(*id) {
                    self.bound_renderbuffer = None;
                }
                for fb in self.framebuffers.values_mut() {
                    fb.attachments
                        .retain(|_, att| *att != Attachment::Renderbuffer(*id));
                }
                Ok(())
            }
            GlCommand::BindRenderbuffer { id } => {
                if let Some(id) = id {
                    self.renderbuffers.entry(*id).or_insert((0, 0, 0));
                }
                self.bound_renderbuffer = *id;
                Ok(())
            }
            GlCommand::RenderbufferStorage {
                internal_format,
                width,
                height,
            } => {
                if !valid_renderbuffer_format(*internal_format, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                    || u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_renderbuffer.is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                if let Some(id) = self.bound_renderbuffer {
                    self.renderbuffers
                        .insert(id, (*internal_format, *width, *height));
                }
                Ok(())
            }
            GlCommand::CreateVertexArray { id } => {
                if self.vertex_arrays.len() >= MAX_GL_OBJECTS
                    && !self.vertex_arrays.contains_key(id)
                {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.vertex_arrays.entry(*id).or_default();
                Ok(())
            }
            GlCommand::DeleteVertexArray { id } => {
                self.vertex_arrays.remove(id);
                if self.bound_vertex_array == Some(*id) {
                    self.bound_vertex_array = None;
                }
                Ok(())
            }
            GlCommand::BindVertexArray { id } => {
                if let Some(id) = id {
                    self.vertex_arrays.entry(*id).or_default();
                }
                self.bound_vertex_array = *id;
                Ok(())
            }
            GlCommand::Viewport { width, height, .. }
            | GlCommand::Scissor { width, height, .. } => {
                if *width < 0 || *height < 0 || *width > 8192 || *height > 8192 {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::Clear { mask } => {
                let allowed = gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT;
                if mask & !allowed != 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::Enable { cap } | GlCommand::Disable { cap } => {
                if valid_cap(*cap, self.version) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::BlendFunc { src, dst } => {
                if valid_blend_factor(*src) && valid_blend_factor(*dst) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::BlendFuncSeparate {
                src_rgb,
                dst_rgb,
                src_alpha,
                dst_alpha,
            } => {
                if [*src_rgb, *dst_rgb, *src_alpha, *dst_alpha]
                    .iter()
                    .all(|f| valid_blend_factor(*f))
                {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::BlendEquation { mode } => {
                if valid_blend_equation(*mode) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::DepthFunc { func } | GlCommand::StencilFunc { func, .. } => {
                if matches!(*func, 0x0200..=0x0207) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::CullFace { mode } => {
                if matches!(*mode, 0x0404 | 0x0405 | 0x0408) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::FrontFace { mode } => {
                if matches!(*mode, 0x0900 | 0x0901) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::StencilOp { fail, zfail, zpass } => {
                let ok =
                    |v: u32| matches!(v, 0 | 0x1E00 | 0x1E01 | 0x1E02 | 0x1E03 | 0x8507 | 0x8508);
                if ok(*fail) && ok(*zfail) && ok(*zpass) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::LineWidth { width } => {
                if *width <= 0.0 || !width.is_finite() {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::PixelStorei { pname, param } => {
                match *pname {
                    // UNPACK_ALIGNMENT / PACK_ALIGNMENT
                    0x0CF5 | 0x0D05 => {
                        if matches!(*param, 1 | 2 | 4 | 8) {
                            Ok(())
                        } else {
                            self.fail(GL_INVALID_VALUE)
                        }
                    }
                    0x9240 => {
                        self.unpack_flip_y = *param != 0;
                        Ok(())
                    }
                    0x9241 => {
                        self.unpack_premultiply = *param != 0;
                        Ok(())
                    }
                    // UNPACK_COLORSPACE_CONVERSION_WEBGL
                    0x9243 => {
                        if matches!(*param, 0x9244 | 0) {
                            Ok(())
                        } else {
                            self.fail(GL_INVALID_VALUE)
                        }
                    }
                    // WebGL2: row length / skip / image height.
                    0x0CF2 | 0x0CF3 | 0x0CF4 | 0x0D02 | 0x0D03 | 0x0D04 | 0x806D | 0x806E
                        if self.version >= 2 =>
                    {
                        if (0..=MAX_GL_DIM as i32).contains(param) {
                            Ok(())
                        } else {
                            self.fail(GL_INVALID_VALUE)
                        }
                    }
                    _ => self.fail(GL_INVALID_ENUM),
                }
            }
            GlCommand::DrawArrays { mode, first, count } => {
                self.validate_draw_arrays(*mode, *first, *count, 1)
            }
            GlCommand::DrawArraysInstanced {
                mode,
                first,
                count,
                instances,
            } => {
                if *instances < 0 || *instances > MAX_DRAW_COUNT {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.validate_draw_arrays(*mode, *first, *count, *instances)
            }
            GlCommand::DrawElements {
                mode,
                count,
                ty,
                offset,
            } => self.validate_draw_elements(*mode, *count, *ty, *offset, 1),
            GlCommand::DrawElementsInstanced {
                mode,
                count,
                ty,
                offset,
                instances,
            } => {
                if *instances < 0 || *instances > MAX_DRAW_COUNT {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.validate_draw_elements(*mode, *count, *ty, *offset, *instances)
            }
            GlCommand::ReadPixels {
                x,
                y,
                width,
                height,
                format,
                ty,
                offset,
                ..
            } => {
                if *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                    || u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !valid_read_pixels_format(*format, *ty, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                let bytes = tex_byte_len(*width, *height, *format, *ty);
                if bytes > MAX_READBACK_BYTES {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                if let Some(offset) = offset {
                    // Destino PBO (WebGL2).
                    if self.version < 2 || *offset < 0 {
                        return self.fail(GL_INVALID_VALUE);
                    }
                    let Some(pack) = self.bound_buffer(gl::PIXEL_PACK_BUFFER) else {
                        return self.fail(GL_INVALID_OPERATION);
                    };
                    let size = self.buffers.get(&pack).copied().unwrap_or(0);
                    if (*offset as usize).saturating_add(bytes) > size {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
                let _ = (x, y); // origem pode ser negativa (clipa no GL)
                Ok(())
            }

            // ---- WebGL2: buffers indexados / cópia / leitura ----
            GlCommand::BindBufferBase { target, index, id } => {
                self.bind_buffer_indexed(*target, *index, *id, 0, None)
            }
            GlCommand::BindBufferRange {
                target,
                index,
                id,
                offset,
                size,
            } => {
                if *offset < 0 || *size <= 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.bind_buffer_indexed(
                    *target,
                    *index,
                    *id,
                    *offset as usize,
                    Some(*size as usize),
                )
            }
            GlCommand::CopyBufferSubData {
                read_target,
                write_target,
                read_offset,
                write_offset,
                size,
            } => {
                self.require_v2()?;
                if !valid_buffer_target(*read_target, self.version)
                    || !valid_buffer_target(*write_target, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *read_offset < 0 || *write_offset < 0 || *size < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                let (Some(read_id), Some(write_id)) = (
                    self.bound_buffer(*read_target),
                    self.bound_buffer(*write_target),
                ) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let read_size = self.buffers.get(&read_id).copied().unwrap_or(0);
                let write_size = self.buffers.get(&write_id).copied().unwrap_or(0);
                if (*read_offset as usize).saturating_add(*size as usize) > read_size
                    || (*write_offset as usize).saturating_add(*size as usize) > write_size
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if read_id == write_id {
                    let (r, w, n) = (
                        *read_offset as usize,
                        *write_offset as usize,
                        *size as usize,
                    );
                    if r < w + n && w < r + n {
                        return self.fail(GL_INVALID_VALUE);
                    }
                }
                if self.tf_active.is_some_and(|tf| !tf.paused)
                    && (self.tf_bound_buffer(read_id) || self.tf_bound_buffer(write_id))
                {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::GetBufferSubData {
                target,
                offset,
                size,
                ..
            } => {
                self.require_v2()?;
                if !valid_buffer_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *offset < 0 || *size > MAX_READBACK_BYTES {
                    return self.fail(GL_INVALID_VALUE);
                }
                let Some(id) = self.bound_buffer(*target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let buffer_size = self.buffers.get(&id).copied().unwrap_or(0);
                if (*offset as usize).saturating_add(*size) > buffer_size {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            // ---- WebGL2: MRT / framebuffer ----
            GlCommand::DrawBuffers { buffers } => {
                self.require_v2()?;
                if buffers.is_empty() || buffers.len() > MAX_DRAW_BUFFERS as usize {
                    return self.fail(GL_INVALID_VALUE);
                }
                let on_default = self.bound_draw_framebuffer.is_none();
                let mut seen: Vec<u32> = Vec::new();
                for buffer in buffers {
                    let ok = if on_default {
                        matches!(*buffer, gl::NONE | gl::BACK)
                    } else {
                        *buffer == gl::NONE
                            || (gl::COLOR_ATTACHMENT0..gl::COLOR_ATTACHMENT0 + MAX_DRAW_BUFFERS)
                                .contains(buffer)
                    };
                    if !ok {
                        return self.fail(GL_INVALID_ENUM);
                    }
                    if *buffer != gl::NONE && seen.contains(buffer) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    seen.push(*buffer);
                }
                match self.bound_draw_framebuffer {
                    Some(id) => {
                        self.framebuffers.entry(id).or_default().draw_buffers = buffers.clone();
                    }
                    None => self.default_draw_buffers = buffers.clone(),
                }
                Ok(())
            }
            GlCommand::ReadBuffer { src } => {
                self.require_v2()?;
                let on_default = self.bound_read_framebuffer.is_none();
                let ok = if on_default {
                    matches!(*src, gl::NONE | gl::BACK | gl::FRONT)
                } else {
                    *src == gl::NONE
                        || (gl::COLOR_ATTACHMENT0..gl::COLOR_ATTACHMENT0 + MAX_DRAW_BUFFERS)
                            .contains(src)
                };
                if !ok {
                    return self.fail(GL_INVALID_ENUM);
                }
                match self.bound_read_framebuffer {
                    Some(id) => {
                        self.framebuffers.entry(id).or_default().read_buffer = *src;
                    }
                    None => self.default_read_buffer = *src,
                }
                Ok(())
            }
            GlCommand::ClearBufferFloat {
                buffer,
                draw_buffer,
                ..
            }
            | GlCommand::ClearBufferInt {
                buffer,
                draw_buffer,
                ..
            }
            | GlCommand::ClearBufferUint {
                buffer,
                draw_buffer,
                ..
            } => {
                self.require_v2()?;
                if *buffer != gl::COLOR || *draw_buffer >= MAX_DRAW_BUFFERS {
                    return self.fail(GL_INVALID_ENUM);
                }
                Ok(())
            }
            GlCommand::ClearBufferDepthStencil { depth, .. } => {
                self.require_v2()?;
                if !depth.is_finite() {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::BlendEquationSeparate {
                mode_rgb,
                mode_alpha,
            } => {
                if valid_blend_equation(*mode_rgb) && valid_blend_equation(*mode_alpha) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::StencilFuncSeparate { face, func, .. } => {
                if valid_face(*face) && matches!(*func, 0x0200..=0x0207) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::StencilOpSeparate {
                face,
                fail,
                zfail,
                zpass,
            } => {
                let ok =
                    |v: u32| matches!(v, 0 | 0x1E00 | 0x1E01 | 0x1E02 | 0x1E03 | 0x8507 | 0x8508);
                if valid_face(*face) && ok(*fail) && ok(*zfail) && ok(*zpass) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::StencilMaskSeparate { face, .. } => {
                if valid_face(*face) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::FramebufferTextureLayer {
                target,
                attachment,
                texture,
                level,
                layer,
            } => {
                self.require_v2()?;
                if !valid_framebuffer_target(*target, self.version)
                    || !valid_attachment(*attachment)
                    || *level < 0
                    || *level > 12
                    || *layer < 0
                    || *layer >= MAX_TEXTURE_DEPTH as i32
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if let Some(texture) = texture {
                    match self.textures.get(texture) {
                        Some(info) if *layer < info.depth.max(1) as i32 => {}
                        Some(_) => return self.fail(GL_INVALID_VALUE),
                        None => return self.fail(GL_INVALID_OPERATION),
                    }
                }
                let Some(fb_id) = self.fb_for_target(*target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let state = self.framebuffers.entry(fb_id).or_default();
                match texture {
                    Some(texture) => {
                        state
                            .attachments
                            .insert(*attachment, Attachment::Texture(*texture));
                    }
                    None => {
                        state.attachments.remove(attachment);
                    }
                }
                Ok(())
            }
            GlCommand::BlitFramebuffer {
                src,
                dst,
                mask,
                filter,
            } => {
                self.require_v2()?;
                let allowed = gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT;
                if mask & !allowed != 0 || *mask == 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !matches!(*filter, 0x2600 | 0x2601) {
                    return self.fail(GL_INVALID_ENUM);
                }
                // LINEAR só p/ cor; depth/stencil exigem NEAREST.
                if *filter == 0x2601 && mask & (gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT) != 0
                {
                    return self.fail(GL_INVALID_OPERATION);
                }
                for rect in [src, dst] {
                    let w = (i64::from(rect[2]) - i64::from(rect[0])).abs();
                    let h = (i64::from(rect[3]) - i64::from(rect[1])).abs();
                    if w > i64::from(MAX_GL_DIM) || h > i64::from(MAX_GL_DIM) {
                        return self.fail(GL_INVALID_VALUE);
                    }
                }
                if self.bound_read_framebuffer.is_some()
                    && self.bound_read_framebuffer == self.bound_draw_framebuffer
                {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::InvalidateFramebuffer {
                target,
                attachments,
            } => self.validate_invalidate(*target, attachments),
            GlCommand::InvalidateSubFramebuffer {
                target,
                attachments,
                width,
                height,
                ..
            } => {
                if *width < 0 || *height < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.validate_invalidate(*target, attachments)
            }
            GlCommand::RenderbufferStorageMultisample {
                samples,
                internal_format,
                width,
                height,
            } => {
                self.require_v2()?;
                if !valid_renderbuffer_format(*internal_format, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *samples < 0
                    || *samples > MAX_SAMPLES
                    || *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                    || u64::from(*width) * u64::from(*height) > MAX_GL_PIXELS
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_renderbuffer.is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                if let Some(id) = self.bound_renderbuffer {
                    self.renderbuffers
                        .insert(id, (*internal_format, *width, *height));
                }
                Ok(())
            }
            // ---- WebGL2: texturas 3D / cópia / comprimidas ----
            GlCommand::TexImage3D {
                target,
                level,
                internal_format,
                width,
                height,
                depth,
                format,
                ty,
                data,
            } => {
                self.require_v2()?;
                if !matches!(*target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY)
                    || !valid_tex_format(*internal_format, *format, *ty, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0
                    || *level > 12
                    || *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                    || *depth > MAX_TEXTURE_DEPTH
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                let volume = u64::from(*width) * u64::from(*height) * u64::from(*depth);
                if volume > MAX_GL_PIXELS {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                let expected =
                    tex_byte_len(*width, *height, *format, *ty).saturating_mul(*depth as usize);
                if expected > MAX_TEXTURE_BYTES {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                if let Some(data) = data {
                    if data.len() != expected {
                        return self.fail(GL_INVALID_VALUE);
                    }
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    if *level == 0 {
                        self.textures.insert(
                            id,
                            TextureInfo {
                                width: *width,
                                height: *height,
                                depth: *depth,
                                internal_format: *internal_format,
                                immutable: false,
                            },
                        );
                    }
                }
                Ok(())
            }
            GlCommand::TexSubImage3D {
                target,
                level,
                x,
                y,
                z,
                width,
                height,
                depth,
                format,
                ty,
                data,
            } => {
                self.require_v2()?;
                if !matches!(*target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY)
                    || !valid_tex_format(*format, *format, *ty, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *x < 0 || *y < 0 || *z < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                let Some(id) = self.bound_textures[self.active_unit as usize] else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let info = self
                    .textures
                    .get(&id)
                    .copied()
                    .unwrap_or_else(TextureInfo::empty);
                if (*x as u32).saturating_add(*width) > info.width.max(*width)
                    || (*y as u32).saturating_add(*height) > info.height.max(*height)
                    || (*z as u32).saturating_add(*depth) > info.depth.max(*depth)
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                let expected =
                    tex_byte_len(*width, *height, *format, *ty).saturating_mul(*depth as usize);
                if data.len() != expected {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::TexStorage3D {
                target,
                levels,
                internal_format,
                width,
                height,
                depth,
            } => {
                self.require_v2()?;
                if !matches!(*target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY)
                    || !valid_sized_format(*internal_format)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *levels < 1
                    || *levels > 13
                    || *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                    || *depth > MAX_TEXTURE_DEPTH
                    || u64::from(*width) * u64::from(*height) * u64::from(*depth) > MAX_GL_PIXELS
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    self.textures.insert(
                        id,
                        TextureInfo {
                            width: *width,
                            height: *height,
                            depth: *depth,
                            internal_format: *internal_format,
                            immutable: true,
                        },
                    );
                }
                Ok(())
            }
            GlCommand::CopyTexImage2D {
                target,
                level,
                internal_format,
                width,
                height,
                ..
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_format(
                        *internal_format,
                        gl::RGBA,
                        gl::UNSIGNED_BYTE,
                        self.version,
                    ) && !valid_sized_format(*internal_format)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    if *level == 0 {
                        self.textures.insert(
                            id,
                            TextureInfo {
                                width: *width,
                                height: *height,
                                depth: 1,
                                internal_format: *internal_format,
                                immutable: false,
                            },
                        );
                    }
                }
                Ok(())
            }
            GlCommand::CopyTexSubImage2D {
                target,
                level,
                x_offset,
                y_offset,
                width,
                height,
                ..
            } => {
                if !valid_texture_target(*target, self.version) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0
                    || *x_offset < 0
                    || *y_offset < 0
                    || *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_textures[self.active_unit as usize].is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::CopyTexSubImage3D {
                target,
                level,
                x_offset,
                y_offset,
                z_offset,
                width,
                height,
                ..
            } => {
                self.require_v2()?;
                if !matches!(*target, gl::TEXTURE_3D | gl::TEXTURE_2D_ARRAY) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0
                    || *x_offset < 0
                    || *y_offset < 0
                    || *z_offset < 0
                    || *width > MAX_GL_DIM
                    || *height > MAX_GL_DIM
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_textures[self.active_unit as usize].is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::CompressedTexImage2D {
                target,
                level,
                internal_format,
                width,
                height,
                data,
            } => {
                if !valid_texture_target(*target, self.version)
                    || compressed_block_bytes(*internal_format).is_none()
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *width > MAX_GL_DIM || *height > MAX_GL_DIM {
                    return self.fail(GL_INVALID_VALUE);
                }
                let expected = compressed_byte_len(*internal_format, *width, *height);
                if data.len() != expected || expected > MAX_TEXTURE_BYTES {
                    return self.fail(GL_INVALID_VALUE);
                }
                if let Some(id) = self.bound_textures[self.active_unit as usize] {
                    if self.textures.get(&id).is_some_and(|info| info.immutable) {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                    if *level == 0 {
                        self.textures.insert(
                            id,
                            TextureInfo {
                                width: *width,
                                height: *height,
                                depth: 1,
                                internal_format: *internal_format,
                                immutable: false,
                            },
                        );
                    }
                }
                Ok(())
            }
            GlCommand::CompressedTexSubImage2D {
                target,
                level,
                x,
                y,
                width,
                height,
                format,
                data,
            } => {
                if !valid_texture_target(*target, self.version)
                    || compressed_block_bytes(*format).is_none()
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *level < 0 || *x < 0 || *y < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                if data.len() != compressed_byte_len(*format, *width, *height) {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.bound_textures[self.active_unit as usize].is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::TexParameterf {
                target,
                pname,
                param,
            } => {
                if !valid_texture_target(*target, self.version)
                    || !valid_tex_param_f(*pname, *param, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                Ok(())
            }
            // ---- WebGL2: sampler objects ----
            GlCommand::CreateSampler { id } => {
                self.require_v2()?;
                if self.samplers.len() >= MAX_GL_OBJECTS && !self.samplers.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.samplers.entry(*id).or_insert(());
                Ok(())
            }
            GlCommand::DeleteSampler { id } => {
                self.samplers.remove(id);
                for slot in self.bound_samplers.iter_mut() {
                    if *slot == Some(*id) {
                        *slot = None;
                    }
                }
                Ok(())
            }
            GlCommand::BindSampler { unit, id } => {
                self.require_v2()?;
                if *unit >= MAX_TEXTURE_UNITS {
                    return self.fail(GL_INVALID_VALUE);
                }
                if let Some(id) = id {
                    self.samplers.entry(*id).or_insert(());
                }
                self.bound_samplers[*unit as usize] = *id;
                Ok(())
            }
            GlCommand::SamplerParameteri {
                sampler,
                pname,
                param,
            } => {
                self.require_v2()?;
                if !self.samplers.contains_key(sampler)
                    || !valid_tex_param(*pname, *param, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                Ok(())
            }
            GlCommand::SamplerParameterf {
                sampler,
                pname,
                param,
            } => {
                self.require_v2()?;
                if !self.samplers.contains_key(sampler)
                    || !valid_tex_param_f(*pname, *param, self.version)
                {
                    return self.fail(GL_INVALID_ENUM);
                }
                Ok(())
            }
            // ---- WebGL2: queries ----
            GlCommand::CreateQuery { id } => {
                self.require_v2()?;
                if self.queries.len() >= MAX_GL_OBJECTS && !self.queries.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.queries.entry(*id).or_default();
                Ok(())
            }
            GlCommand::DeleteQuery { id } => {
                if self.queries.get(id).is_some_and(|q| q.active) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                self.queries.remove(id);
                Ok(())
            }
            GlCommand::BeginQuery { target, id } => {
                self.require_v2()?;
                if !valid_query_target(*target) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.active_queries.contains_key(target) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let Some(query) = self.queries.get_mut(id) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                if query.active || query.target.is_some_and(|t| t != *target) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                query.target = Some(*target);
                query.active = true;
                self.active_queries.insert(*target, *id);
                Ok(())
            }
            GlCommand::EndQuery { target } => {
                self.require_v2()?;
                if !valid_query_target(*target) {
                    return self.fail(GL_INVALID_ENUM);
                }
                let Some(id) = self.active_queries.remove(target) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                if let Some(query) = self.queries.get_mut(&id) {
                    query.active = false;
                }
                Ok(())
            }
            GlCommand::QueryCounter { id, target } => {
                self.require_v2()?;
                if *target != gl::TIMESTAMP_EXT {
                    return self.fail(GL_INVALID_ENUM);
                }
                let Some(query) = self.queries.get_mut(id) else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                if query.active {
                    return self.fail(GL_INVALID_OPERATION);
                }
                query.target = Some(*target);
                Ok(())
            }
            // ---- WebGL2: transform feedback ----
            GlCommand::CreateTransformFeedback { id } => {
                self.require_v2()?;
                if self.transform_feedbacks.len() >= MAX_GL_OBJECTS
                    && !self.transform_feedbacks.contains_key(id)
                {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.transform_feedbacks.entry(*id).or_insert(());
                Ok(())
            }
            GlCommand::DeleteTransformFeedback { id } => {
                if self.tf_active.is_some() && self.bound_transform_feedback == Some(*id) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                self.transform_feedbacks.remove(id);
                if self.bound_transform_feedback == Some(*id) {
                    self.bound_transform_feedback = None;
                }
                Ok(())
            }
            GlCommand::BindTransformFeedback { id } => {
                self.require_v2()?;
                if self.tf_active.is_some() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                if let Some(id) = id {
                    self.transform_feedbacks.entry(*id).or_insert(());
                }
                self.bound_transform_feedback = *id;
                Ok(())
            }
            GlCommand::TransformFeedbackVaryings {
                program,
                varyings,
                buffer_mode,
            } => {
                self.require_v2()?;
                if !matches!(*buffer_mode, gl::INTERLEAVED_ATTRIBS | gl::SEPARATE_ATTRIBS) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if varyings.len() > MAX_TRANSFORM_FEEDBACK_BINDINGS as usize
                    && *buffer_mode == gl::SEPARATE_ATTRIBS
                {
                    return self.fail(GL_INVALID_VALUE);
                }
                if varyings.iter().any(|name| !valid_glsl_name(name)) {
                    return self.fail(GL_INVALID_VALUE);
                }
                match self.programs.get_mut(program) {
                    Some(info) => {
                        info.tf_varyings = varyings.clone();
                        info.tf_buffer_mode = *buffer_mode;
                        info.tf_declared = true;
                        info.linked = false; // exige relink
                        Ok(())
                    }
                    None => self.fail(GL_INVALID_OPERATION),
                }
            }
            GlCommand::BeginTransformFeedback { primitive_mode } => {
                self.require_v2()?;
                if !matches!(*primitive_mode, 0 | 1 | 4) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.tf_active.is_some() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let Some(program) = self.current_program else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let info = self.programs.get(&program);
                let varyings = info.map(|i| i.tf_varyings.len()).unwrap_or(0);
                if varyings == 0 {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let mode = info.map(|i| i.tf_buffer_mode).unwrap_or(0);
                let needed = if mode == gl::SEPARATE_ATTRIBS {
                    varyings
                } else {
                    1
                };
                for index in 0..needed {
                    if self.tf_bindings.get(index).copied().flatten().is_none() {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
                self.tf_active = Some(TfActive {
                    primitive_mode: *primitive_mode,
                    paused: false,
                    program: Some(program),
                });
                Ok(())
            }
            GlCommand::EndTransformFeedback => {
                if self.tf_active.take().is_none() {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::PauseTransformFeedback => match self.tf_active.as_mut() {
                Some(tf) if !tf.paused => {
                    tf.paused = true;
                    Ok(())
                }
                _ => self.fail(GL_INVALID_OPERATION),
            },
            GlCommand::ResumeTransformFeedback => match self.tf_active.as_mut() {
                Some(tf) if tf.paused => {
                    tf.paused = false;
                    Ok(())
                }
                _ => self.fail(GL_INVALID_OPERATION),
            },
            // ---- WebGL2: sync objects ----
            GlCommand::FenceSync {
                id,
                condition,
                flags,
            } => {
                self.require_v2()?;
                if *condition != gl::SYNC_GPU_COMMANDS_COMPLETE || *flags != 0 {
                    return self.fail(GL_INVALID_ENUM);
                }
                if self.syncs.len() >= MAX_GL_OBJECTS && !self.syncs.contains_key(id) {
                    return self.fail(GL_OUT_OF_MEMORY);
                }
                self.syncs.entry(*id).or_insert(());
                Ok(())
            }
            GlCommand::DeleteSync { id } => {
                self.syncs.remove(id);
                Ok(())
            }
            GlCommand::ClientWaitSync { id, flags, .. } => {
                self.require_v2()?;
                if flags & !gl::SYNC_FLUSH_COMMANDS_BIT != 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !self.syncs.contains_key(id) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            GlCommand::WaitSync { id, flags, timeout } => {
                self.require_v2()?;
                if *flags != 0 || *timeout != gl::TIMEOUT_IGNORED {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !self.syncs.contains_key(id) {
                    return self.fail(GL_INVALID_OPERATION);
                }
                Ok(())
            }
            // ---- WebGL2: uniform blocks / atributos inteiros ----
            GlCommand::UniformBlockBinding {
                program,
                name,
                binding,
            } => {
                self.require_v2()?;
                if *binding >= MAX_UNIFORM_BUFFER_BINDINGS || !valid_glsl_name(name) {
                    return self.fail(GL_INVALID_VALUE);
                }
                if self.programs.contains_key(program) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_OPERATION)
                }
            }
            GlCommand::VertexAttribIPointer {
                index,
                size,
                ty,
                stride,
                offset,
            } => {
                self.require_v2()?;
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                if !(1..=4).contains(size) || !matches!(*ty, 0x1400..=0x1405) {
                    return self.fail(GL_INVALID_ENUM);
                }
                if *stride < 0 || *stride > 255 || *offset < 0 {
                    return self.fail(GL_INVALID_VALUE);
                }
                let type_size = attrib_type_size(*ty) as i64;
                if type_size > 0 && offset % type_size != 0 {
                    return self.fail(GL_INVALID_OPERATION);
                }
                let Some(buffer) = self.bound_array_buffer else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                let attrib = &mut self.cur_vao_mut().attribs[*index as usize];
                attrib.buffer = Some(buffer);
                attrib.size = *size;
                attrib.ty = *ty;
                attrib.stride = *stride;
                attrib.offset = *offset;
                Ok(())
            }
            GlCommand::VertexAttribIConst { index, .. } => {
                self.require_v2()?;
                if *index >= MAX_ATTRIBS {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::DrawRangeElements {
                mode,
                start,
                end,
                count,
                ty,
                offset,
            } => {
                self.require_v2()?;
                if start > end {
                    return self.fail(GL_INVALID_VALUE);
                }
                self.validate_draw_elements(*mode, *count, *ty, *offset, 1)
            }
            // ---- OES_draw_buffers_indexed ----
            GlCommand::ColorMaskIndexed { index, .. }
            | GlCommand::EnableIndexed { index, .. }
            | GlCommand::DisableIndexed { index, .. } => {
                self.require_v2()?;
                if *index >= MAX_DRAW_BUFFERS {
                    return self.fail(GL_INVALID_VALUE);
                }
                Ok(())
            }
            GlCommand::BlendFuncSeparateIndexed {
                index,
                src_rgb,
                dst_rgb,
                src_alpha,
                dst_alpha,
            } => {
                self.require_v2()?;
                if *index >= MAX_DRAW_BUFFERS {
                    return self.fail(GL_INVALID_VALUE);
                }
                if [*src_rgb, *dst_rgb, *src_alpha, *dst_alpha]
                    .iter()
                    .all(|f| valid_blend_factor(*f))
                {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            GlCommand::BlendEquationSeparateIndexed {
                index,
                mode_rgb,
                mode_alpha,
            } => {
                self.require_v2()?;
                if *index >= MAX_DRAW_BUFFERS {
                    return self.fail(GL_INVALID_VALUE);
                }
                if valid_blend_equation(*mode_rgb) && valid_blend_equation(*mode_alpha) {
                    Ok(())
                } else {
                    self.fail(GL_INVALID_ENUM)
                }
            }
            // Sem parâmetros perigosos.
            GlCommand::ClearColor { .. }
            | GlCommand::ClearDepth { .. }
            | GlCommand::ClearStencil { .. }
            | GlCommand::BlendColor { .. }
            | GlCommand::DepthMask { .. }
            | GlCommand::DepthRange { .. }
            | GlCommand::StencilMask { .. }
            | GlCommand::ColorMask { .. }
            | GlCommand::PolygonOffset { .. }
            | GlCommand::SampleCoverage { .. }
            | GlCommand::Flush
            | GlCommand::Finish => Ok(()),
        }
    }

    fn bind_buffer_indexed(
        &mut self,
        target: u32,
        index: u32,
        id: Option<u32>,
        offset: usize,
        size: Option<usize>,
    ) -> Result<(), u32> {
        self.require_v2()?;
        let limit = match target {
            gl::UNIFORM_BUFFER => MAX_UNIFORM_BUFFER_BINDINGS,
            gl::TRANSFORM_FEEDBACK_BUFFER => MAX_TRANSFORM_FEEDBACK_BINDINGS,
            _ => return self.fail(GL_INVALID_ENUM),
        };
        if index >= limit {
            return self.fail(GL_INVALID_VALUE);
        }
        if target == gl::TRANSFORM_FEEDBACK_BUFFER && self.tf_active.is_some_and(|tf| !tf.paused) {
            return self.fail(GL_INVALID_OPERATION);
        }
        // Alinhamento: uniform = UNIFORM_BUFFER_OFFSET_ALIGNMENT
        // anunciado (256); TF = 4.
        let alignment = if target == gl::UNIFORM_BUFFER { 256 } else { 4 };
        if !offset.is_multiple_of(alignment) {
            return self.fail(GL_INVALID_VALUE);
        }
        if let Some(id) = id {
            self.buffers.entry(id).or_insert(0);
            let buffer_size = self.buffers.get(&id).copied().unwrap_or(0);
            if buffer_size > 0 {
                let end = offset.saturating_add(size.unwrap_or(buffer_size));
                if end > buffer_size {
                    return self.fail(GL_INVALID_VALUE);
                }
            }
        }
        let binding = id.map(|buffer| IndexedBinding {
            buffer,
            offset,
            size,
        });
        match target {
            gl::UNIFORM_BUFFER => self.uniform_bindings[index as usize] = binding,
            _ => self.tf_bindings[index as usize] = binding,
        }
        // bindBufferBase/Range também liga o target genérico.
        self.bound_generic_buffers.insert(target, id);
        Ok(())
    }

    fn validate_invalidate(&mut self, target: u32, attachments: &[u32]) -> Result<(), u32> {
        self.require_v2()?;
        if !valid_framebuffer_target(target, self.version) {
            return self.fail(GL_INVALID_ENUM);
        }
        let on_default = self.fb_for_target(target).is_none();
        for attachment in attachments {
            let ok = if on_default {
                matches!(
                    *attachment,
                    gl::COLOR_ATTACHMENT0 | gl::DEPTH_ATTACHMENT | gl::STENCIL_ATTACHMENT | 0x821A
                )
            } else {
                valid_attachment(*attachment)
            };
            if !ok {
                return self.fail(GL_INVALID_ENUM);
            }
        }
        Ok(())
    }

    /// Feedback loop MRT: textura anexada ao draw FBO e amostrada
    /// por uma unidade que o programa usa (uniforms inteiros
    /// registrados; sem registro, assume a unidade 0).
    fn check_feedback_loop(&mut self) -> Result<(), u32> {
        let Some(fb) = self.draw_fb_state() else {
            return Ok(());
        };
        let attached: Vec<u32> = fb
            .attachments
            .values()
            .filter_map(|att| match att {
                Attachment::Texture(id) => Some(*id),
                Attachment::Renderbuffer(_) => None,
            })
            .collect();
        if attached.is_empty() {
            return Ok(());
        }
        let units: Vec<u32> = match self.current_program.and_then(|id| self.programs.get(&id)) {
            Some(info) if !info.int_uniforms.is_empty() => info
                .int_uniforms
                .values()
                .filter(|v| (0..MAX_TEXTURE_UNITS as i32).contains(v))
                .map(|v| *v as u32)
                .collect(),
            _ => vec![0],
        };
        for unit in units {
            if let Some(texture) = self.bound_textures[unit as usize] {
                if attached.contains(&texture) {
                    return self.fail(GL_INVALID_OPERATION);
                }
            }
        }
        Ok(())
    }

    /// Draw com TF ativo: modo primitivo compatível, buffer de
    /// captura não lido como atributo e capacidade suficiente p/
    /// os vértices escritos (tipos parseados do VS).
    fn check_transform_feedback(&mut self, mode: u32, vertices: i64) -> Result<(), u32> {
        let Some(tf) = self.tf_active else {
            return Ok(());
        };
        if tf.paused {
            return Ok(());
        }
        let family = |m: u32| match m {
            0 => 0,     // POINTS
            1..=3 => 1, // LINES/LINE_LOOP/LINE_STRIP
            _ => 4,     // TRIANGLES/*
        };
        if family(mode) != family(tf.primitive_mode) {
            return self.fail(GL_INVALID_OPERATION);
        }
        for attrib in self.cur_vao().attribs.iter() {
            if attrib.enabled
                && attrib
                    .buffer
                    .is_some_and(|buffer| self.tf_bound_buffer(buffer))
            {
                return self.fail(GL_INVALID_OPERATION);
            }
        }
        let Some(program) = tf.program.and_then(|id| self.programs.get(&id).cloned()) else {
            return self.fail(GL_INVALID_OPERATION);
        };
        let vertex_source = program.attached.iter().find_map(|s| {
            self.shaders
                .get(s)
                .and_then(|sh| (sh.shader_type == gl::VERTEX_SHADER).then(|| sh.source.clone()))
        });
        let outs = vertex_source
            .as_deref()
            .map(parse_glsl_outs)
            .unwrap_or_default();
        let bytes_per_varying: Vec<usize> = program
            .tf_varyings
            .iter()
            .map(|name| {
                let components = outs
                    .iter()
                    .find(|(out, _)| out == name)
                    .map(|(_, ty)| glsl_type_components(ty))
                    .unwrap_or(4);
                components * 4
            })
            .collect();
        let written_vertices = match tf.primitive_mode {
            1 => vertices - vertices % 2,
            4 => vertices - vertices % 3,
            _ => vertices,
        }
        .max(0) as usize;
        let capacity_of = |binding: IndexedBinding| -> usize {
            let buffer_size = self.buffers.get(&binding.buffer).copied().unwrap_or(0);
            let available = buffer_size.saturating_sub(binding.offset);
            binding.size.map_or(available, |size| size.min(available))
        };
        if program.tf_buffer_mode == gl::SEPARATE_ATTRIBS {
            for (index, bytes) in bytes_per_varying.iter().enumerate() {
                let Some(binding) = self.tf_bindings.get(index).copied().flatten() else {
                    return self.fail(GL_INVALID_OPERATION);
                };
                if written_vertices.saturating_mul(*bytes) > capacity_of(binding) {
                    return self.fail(GL_INVALID_OPERATION);
                }
            }
        } else {
            let per_vertex: usize = bytes_per_varying.iter().sum();
            let Some(binding) = self.tf_bindings[0] else {
                return self.fail(GL_INVALID_OPERATION);
            };
            if written_vertices.saturating_mul(per_vertex) > capacity_of(binding) {
                return self.fail(GL_INVALID_OPERATION);
            }
        }
        Ok(())
    }

    fn buffer_data(
        &mut self,
        target: u32,
        usage: u32,
        size: usize,
        data: Option<&[u8]>,
    ) -> Result<(), u32> {
        if !valid_buffer_target(target, self.version) {
            return self.fail(GL_INVALID_ENUM);
        }
        // STATIC/DYNAMIC/STREAM x DRAW/READ/COPY (READ/COPY só v2).
        let usage_ok = matches!(usage, 0x88E4 | 0x88E8 | 0x88E0)
            || (self.version >= 2
                && matches!(usage, 0x88E1 | 0x88E2 | 0x88E5 | 0x88E6 | 0x88E9 | 0x88EA));
        if !usage_ok {
            return self.fail(GL_INVALID_ENUM);
        }
        if size > MAX_BUFFER_BYTES {
            return self.fail(GL_OUT_OF_MEMORY);
        }
        let Some(id) = self.bound_buffer(target) else {
            return self.fail(GL_INVALID_OPERATION);
        };
        if self.tf_active.is_some_and(|tf| !tf.paused) && self.tf_bound_buffer(id) {
            return self.fail(GL_INVALID_OPERATION);
        }
        let old = self.buffers.get(&id).copied().unwrap_or(0);
        let total = self.total_buffer_bytes - old + size;
        if total > MAX_TOTAL_BUFFER_BYTES {
            return self.fail(GL_OUT_OF_MEMORY);
        }
        self.total_buffer_bytes = total;
        self.buffers.insert(id, size);
        if target == gl::ELEMENT_ARRAY_BUFFER {
            match data {
                Some(data) if data.len() <= 16 * 1024 * 1024 => {
                    self.index_data.insert(id, data.to_vec());
                }
                _ => {
                    self.index_data.remove(&id);
                }
            }
        }
        Ok(())
    }

    fn attrib_capacity(&self, attrib: &AttribState) -> Option<i64> {
        let buffer = attrib.buffer?;
        let size = *self.buffers.get(&buffer)? as i64;
        let elem = i64::from(attrib.size) * attrib_type_size(attrib.ty) as i64;
        if elem <= 0 {
            return None;
        }
        let stride = if attrib.stride == 0 {
            elem
        } else {
            i64::from(attrib.stride)
        };
        if size <= attrib.offset {
            return Some(0);
        }
        Some((size - attrib.offset - elem) / stride + 1)
    }

    fn validate_draw_arrays(
        &mut self,
        mode: u32,
        first: i64,
        count: i64,
        instances: i64,
    ) -> Result<(), u32> {
        if !valid_draw_mode(mode) {
            return self.fail(GL_INVALID_ENUM);
        }
        if first < 0 || !(0..=MAX_DRAW_COUNT).contains(&count) {
            return self.fail(GL_INVALID_VALUE);
        }
        if self.current_program.is_none() {
            return self.fail(GL_INVALID_OPERATION);
        }
        if count == 0 || instances == 0 {
            return Ok(());
        }
        self.check_feedback_loop()?;
        self.check_transform_feedback(mode, count.saturating_mul(instances))?;
        let attribs = self.cur_vao().attribs;
        for attrib in attribs.iter() {
            if !attrib.enabled {
                continue;
            }
            let Some(capacity) = self.attrib_capacity(attrib) else {
                return self.fail(GL_INVALID_OPERATION);
            };
            let need = if attrib.divisor > 0 {
                (instances + i64::from(attrib.divisor) - 1) / i64::from(attrib.divisor)
            } else {
                first + count
            };
            if need > capacity {
                return self.fail(GL_INVALID_OPERATION);
            }
        }
        Ok(())
    }

    fn validate_draw_elements(
        &mut self,
        mode: u32,
        count: i64,
        ty: u32,
        offset: i64,
        instances: i64,
    ) -> Result<(), u32> {
        if !valid_draw_mode(mode) {
            return self.fail(GL_INVALID_ENUM);
        }
        let index_size: i64 = match ty {
            gl::UNSIGNED_BYTE => 1,
            gl::UNSIGNED_SHORT => 2,
            gl::UNSIGNED_INT if self.version >= 2 => 4,
            _ => return self.fail(GL_INVALID_ENUM),
        };
        if !(0..=MAX_DRAW_COUNT).contains(&count) || offset < 0 || offset % index_size != 0 {
            return self.fail(GL_INVALID_VALUE);
        }
        if self.current_program.is_none() {
            return self.fail(GL_INVALID_OPERATION);
        }
        let Some(element_buffer) = self.cur_vao().element_buffer else {
            return self.fail(GL_INVALID_OPERATION);
        };
        let size = self.buffers.get(&element_buffer).copied().unwrap_or(0) as i64;
        if offset + count * index_size > size {
            return self.fail(GL_INVALID_OPERATION);
        }
        if count == 0 || instances == 0 {
            return Ok(());
        }
        self.check_feedback_loop()?;
        self.check_transform_feedback(mode, count.saturating_mul(instances))?;
        // Confere o maior índice contra a capacidade dos atributos
        // (quando temos cópia dos dados; sem cópia, o range do buffer
        // de índices já foi conferido e o driver lê dentro dele).
        if let Some(data) = self.index_data.get(&element_buffer) {
            let start = offset as usize;
            let end = start + (count as usize) * (index_size as usize);
            if end <= data.len() && count <= 4_000_000 {
                let mut max_index: i64 = -1;
                let mut i = start;
                while i < end {
                    let v = match index_size {
                        1 => i64::from(data[i]),
                        2 => i64::from(u16::from_le_bytes([data[i], data[i + 1]])),
                        _ => i64::from(u32::from_le_bytes([
                            data[i],
                            data[i + 1],
                            data[i + 2],
                            data[i + 3],
                        ])),
                    };
                    if v > max_index {
                        max_index = v;
                    }
                    i += index_size as usize;
                }
                let attribs = self.cur_vao().attribs;
                for attrib in attribs.iter() {
                    if !attrib.enabled || attrib.divisor > 0 {
                        continue;
                    }
                    let Some(capacity) = self.attrib_capacity(attrib) else {
                        return self.fail(GL_INVALID_OPERATION);
                    };
                    if max_index >= capacity {
                        return self.fail(GL_INVALID_OPERATION);
                    }
                }
            }
        }
        // Atributos instanciados: capacidade p/ as instâncias.
        let attribs = self.cur_vao().attribs;
        for attrib in attribs.iter() {
            if !attrib.enabled || attrib.divisor == 0 {
                continue;
            }
            let Some(capacity) = self.attrib_capacity(attrib) else {
                return self.fail(GL_INVALID_OPERATION);
            };
            let need = (instances + i64::from(attrib.divisor) - 1) / i64::from(attrib.divisor);
            if need > capacity {
                return self.fail(GL_INVALID_OPERATION);
            }
        }
        Ok(())
    }
}

fn valid_texture_target(target: u32, version: u32) -> bool {
    matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP)
        || (version >= 2 && matches!(target, 0x8515..=0x851A | 0x8C1A | 0x806F))
        || matches!(target, 0x8515..=0x851A)
}
fn valid_draw_mode(mode: u32) -> bool {
    mode <= 0x0006
}
fn valid_cap(cap: u32, version: u32) -> bool {
    matches!(
        cap,
        0x0BE2 // BLEND
        | 0x0B44 // CULL_FACE
        | 0x0B71 // DEPTH_TEST
        | 0x0BD0 // DITHER
        | 0x8037 // POLYGON_OFFSET_FILL
        | 0x80A0 // SAMPLE_ALPHA_TO_COVERAGE
        | 0x80A8 // SAMPLE_COVERAGE
        | 0x0C11 // SCISSOR_TEST
        | 0x0B90 // STENCIL_TEST
    ) || (version >= 2 && matches!(cap, 0x8DB9 | 0x8642 | gl::RASTERIZER_DISCARD))
}
fn valid_buffer_target(target: u32, version: u32) -> bool {
    matches!(target, gl::ARRAY_BUFFER | gl::ELEMENT_ARRAY_BUFFER)
        || (version >= 2
            && matches!(
                target,
                gl::COPY_READ_BUFFER
                    | gl::COPY_WRITE_BUFFER
                    | gl::TRANSFORM_FEEDBACK_BUFFER
                    | gl::UNIFORM_BUFFER
                    | gl::PIXEL_PACK_BUFFER
                    | gl::PIXEL_UNPACK_BUFFER
            ))
}
fn valid_framebuffer_target(target: u32, version: u32) -> bool {
    target == gl::FRAMEBUFFER
        || (version >= 2 && matches!(target, gl::DRAW_FRAMEBUFFER | gl::READ_FRAMEBUFFER))
}
fn valid_face(face: u32) -> bool {
    matches!(face, 0x0404 | 0x0405 | 0x0408)
}
fn valid_blend_equation(mode: u32) -> bool {
    // FUNC_ADD/SUBTRACT/REVERSE_SUBTRACT + MIN/MAX (core v2,
    // EXT_blend_minmax no v1).
    matches!(mode, 0x8006 | 0x800A | 0x800B | 0x8007 | 0x8008)
}
fn valid_query_target(target: u32) -> bool {
    matches!(
        target,
        gl::ANY_SAMPLES_PASSED
            | gl::ANY_SAMPLES_PASSED_CONSERVATIVE
            | gl::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN
            | gl::TIME_ELAPSED_EXT
    )
}
/// Combos format/type de readPixels aceitos (RGBA/UBYTE sempre;
/// inteiros/float p/ MRT WebGL2).
fn valid_read_pixels_format(format: u32, ty: u32, version: u32) -> bool {
    if format == gl::RGBA && ty == gl::UNSIGNED_BYTE {
        return true;
    }
    if version < 2 {
        return false;
    }
    matches!(
        (format, ty),
        (gl::RGBA, 0x1406)          // FLOAT
            | (0x8D99, 0x1405)      // RGBA_INTEGER/UNSIGNED_INT
            | (0x8D99, 0x1404)      // RGBA_INTEGER/INT
            | (0x8D98, 0x1405)
            | (0x8D98, 0x1404)
            | (0x8228, 0x1405)      // RG_INTEGER
            | (0x8228, 0x1404)
            | (0x8D94, 0x1405)      // RED_INTEGER
            | (0x8D94, 0x1404)
            | (gl::RGBA, 0x140B) // HALF_FLOAT
    )
}
/// Bytes por bloco 4x4 dos formatos comprimidos core WebGL2
/// (ETC2/EAC) + S3TC (EXT). None = formato fora da whitelist.
fn compressed_block_bytes(format: u32) -> Option<usize> {
    match format {
        // EAC R11/RG11, ETC2 RGB8/RGB8A1, S3TC DXT1
        0x9270 | 0x9271 | 0x9274 | 0x9275 | 0x83F0 | 0x83F1 => Some(8),
        // EAC RG11, ETC2 RGBA8, S3TC DXT3/DXT5
        0x9272 | 0x9273 | 0x9276 | 0x9277 | 0x9278 | 0x9279 | 0x83F2 | 0x83F3 => Some(16),
        _ => None,
    }
}
fn compressed_byte_len(format: u32, width: u32, height: u32) -> usize {
    let block = compressed_block_bytes(format).unwrap_or(0);
    let blocks_w = (width as usize).div_ceil(4);
    let blocks_h = (height as usize).div_ceil(4);
    blocks_w.saturating_mul(blocks_h).saturating_mul(block)
}
/// Declarações `out <tipo> <nome>;` (e `varying` ES 1.00) do VS,
/// p/ conferir varyings de TF e o tamanho capturado por vértice.
fn parse_glsl_outs(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for stmt in source.split(';') {
        let words: Vec<&str> = stmt.split_whitespace().collect();
        // [layout(...)] out|varying [precisão] tipo nome [ [n] ]
        let mut i = 0;
        if words.first().is_some_and(|w| w.starts_with("layout")) {
            while i < words.len() && !words[i].contains(')') {
                i += 1;
            }
            i += 1;
        }
        if !matches!(words.get(i), Some(&"out") | Some(&"varying")) {
            continue;
        }
        i += 1;
        if matches!(
            words.get(i),
            Some(&"highp") | Some(&"mediump") | Some(&"lowp")
        ) {
            i += 1;
        }
        let (Some(ty), Some(name)) = (words.get(i), words.get(i + 1)) else {
            continue;
        };
        let name = name.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
        if !name.is_empty() {
            out.push((name.to_string(), ty.to_string()));
        }
    }
    out
}
fn glsl_type_components(ty: &str) -> usize {
    match ty {
        "float" | "int" | "uint" | "bool" => 1,
        "vec2" | "ivec2" | "uvec2" | "bvec2" => 2,
        "vec3" | "ivec3" | "uvec3" | "bvec3" => 3,
        "mat2" => 4,
        "mat3" => 9,
        "mat4" => 16,
        _ => 4, // vec4 e desconhecidos: teto conservador
    }
}
fn valid_blend_factor(f: u32) -> bool {
    matches!(
        f,
        0 | 1
            | 0x0300
            | 0x0301
            | 0x0302
            | 0x0303
            | 0x0304
            | 0x0305
            | 0x0306
            | 0x0307
            | 0x0308
            | 0x8001
            | 0x8002
            | 0x8003
            | 0x8004
    )
}
fn valid_attrib_type(ty: u32, version: u32) -> bool {
    matches!(ty, 0x1400 | 0x1401 | 0x1402 | 0x1403 | 0x1406)
        || (version >= 2 && matches!(ty, 0x1404 | 0x1405 | 0x140B | 0x8D9F))
}
fn attrib_type_size(ty: u32) -> usize {
    match ty {
        0x1400 | 0x1401 => 1,
        0x1402 | 0x1403 | 0x140B => 2,
        0x1404..=0x1406 => 4,
        _ => 0,
    }
}
fn valid_attachment(attachment: u32) -> bool {
    (gl::COLOR_ATTACHMENT0..gl::COLOR_ATTACHMENT0 + MAX_DRAW_BUFFERS).contains(&attachment)
        || matches!(
            attachment,
            gl::DEPTH_ATTACHMENT | gl::STENCIL_ATTACHMENT | gl::DEPTH_STENCIL_ATTACHMENT
        )
}
fn valid_renderbuffer_format(format: u32, version: u32) -> bool {
    matches!(format, 0x8D62 | 0x81A5 | 0x8D48 | 0x8058)
        || (version >= 2
            && matches!(
                format,
                0x8D62
                    | 0x81A5
                    | 0x8D48
                    | 0x8058
                    | 0x8056
                    | 0x8057
                    | 0x8814
                    | 0x881A
                    | 0x8C41
                    | 0x8CAC
                    | 0x8229
                    | 0x822A
                    | 0x8F94
                    | 0x8F95
            ))
}
fn valid_sized_format(format: u32) -> bool {
    matches!(
        format,
        0x8058 // RGBA8
            | 0x8051 // RGB8
            | 0x8056 // RGBA4
            | 0x8057 // RGB5_A1
            | 0x8059 // RGB10_A2
            | 0x906F // RGB10_A2UI
            | 0x8814 // RGBA32F
            | 0x881A // RGBA16F
            | 0x8815 // RGB32F
            | 0x881B // RGB16F
            | 0x8C3A // R11F_G11F_B10F
            | 0x8C3D // RGB9_E5
            | 0x8229 // R8
            | 0x822B // RG8
            | 0x822D // R16F
            | 0x822E // R32F
            | 0x822F // RG16F
            | 0x8230 // RG32F
            | 0x8F94 // R8_SNORM
            | 0x8F95 // RG8_SNORM
            | 0x8F96 // RGB8_SNORM
            | 0x8F97 // RGBA8_SNORM
            | 0x8231 // R8I
            | 0x8232 // R8UI
            | 0x8233 // R16I
            | 0x8234 // R16UI
            | 0x8235 // R32I
            | 0x8236 // R32UI
            | 0x8237 // RG8I
            | 0x8238 // RG8UI
            | 0x8239 // RG16I
            | 0x823A // RG16UI
            | 0x823B // RG32I
            | 0x823C // RG32UI
            | 0x8D70 // RGBA32UI
            | 0x8D71 // RGB32UI
            | 0x8D76 // RGBA16UI
            | 0x8D77 // RGB16UI
            | 0x8D7C // RGBA8UI
            | 0x8D7D // RGB8UI
            | 0x8D82 // RGBA32I
            | 0x8D83 // RGB32I
            | 0x8D88 // RGBA16I
            | 0x8D89 // RGB16I
            | 0x8D8E // RGBA8I
            | 0x8D8F // RGB8I
            | 0x8C41 // SRGB8
            | 0x8C43 // SRGB8_ALPHA8
            | 0x81A5 // DEPTH_COMPONENT16
            | 0x81A6 // DEPTH_COMPONENT24
            | 0x8CAC // DEPTH_COMPONENT32F
            | 0x88F0 // DEPTH24_STENCIL8
            | 0x8CAD // DEPTH32F_STENCIL8
            | 0x8D62 // RGB565
            | 0x8D48 // STENCIL_INDEX8
    )
}
/// Combos (internalFormat, format, type) aceitos. WebGL1 é estrito
/// (internalFormat == format); WebGL2 aceita sized formats comuns.
fn valid_tex_format(internal: u32, format: u32, ty: u32, version: u32) -> bool {
    let type_ok = matches!(
        ty,
        gl::UNSIGNED_BYTE | 0x8363 | 0x8033 | 0x8034 | 0x1406 | 0x140B | 0x1403 | 0x1405
    );
    if !type_ok {
        return false;
    }
    if version == 1 {
        return internal == format
            && matches!(
                format,
                gl::RGBA | gl::RGB | gl::LUMINANCE | gl::LUMINANCE_ALPHA | gl::ALPHA
            );
    }
    (matches!(
        format,
        gl::RGBA
            | gl::RGB
            | 0x1903 // RED
            | 0x8227 // RG
            | 0x8228 // RG_INTEGER
            | 0x8D94 // RED_INTEGER
            | 0x8D98 // RGB_INTEGER
            | 0x8D99 // RGBA_INTEGER
            | 0x1902 // DEPTH_COMPONENT
            | 0x84F9 // DEPTH_STENCIL
    ) && (valid_sized_format(internal) || internal == format))
        || (internal == format
            && matches!(
                format,
                gl::RGBA | gl::RGB | gl::LUMINANCE | gl::LUMINANCE_ALPHA | gl::ALPHA
            ))
}
fn tex_channels(format: u32) -> usize {
    match format {
        gl::RGBA | 0x8D99 => 4,
        gl::RGB | 0x8D98 => 3,
        gl::LUMINANCE_ALPHA | 0x8227 | 0x8228 => 2,
        _ => 1,
    }
}
fn tex_byte_len(width: u32, height: u32, format: u32, ty: u32) -> usize {
    let per_channel = match ty {
        0x1406 | 0x1405 => 4,
        0x140B | 0x1403 => 2,
        0x8363 | 0x8033 | 0x8034 => {
            // Tipos packed: 2 bytes por pixel no total.
            return (width as usize) * (height as usize) * 2;
        }
        _ => 1,
    };
    (width as usize) * (height as usize) * tex_channels(format) * per_channel
}
fn valid_tex_param(pname: u32, param: i32, version: u32) -> bool {
    match pname {
        0x2800 | 0x2801 => matches!(param, 0x2600 | 0x2601 | 0x2700 | 0x2701 | 0x2702 | 0x2703),
        0x2802 | 0x2803 => matches!(param, 0x2901 | 0x812F | 0x8370),
        0x8072 if version >= 2 => matches!(param, 0x2901 | 0x812F | 0x8370), // WRAP_R
        0x813A | 0x813B => (-12..=12).contains(&param),                      // MIN/MAX_LOD (int)
        0x813C | 0x813D if version >= 2 => (0..=12).contains(&param),        // BASE/MAX_LEVEL
        0x884D if version >= 2 => matches!(param, 0 | 0x884E),               // COMPARE_MODE
        0x884C if version >= 2 => matches!(param, 0x0200..=0x0207),          // COMPARE_FUNC
        _ => false,
    }
}
fn valid_tex_param_f(pname: u32, param: f32, version: u32) -> bool {
    if !param.is_finite() {
        return false;
    }
    match pname {
        // MIN/MAX_LOD, MAX_ANISOTROPY_EXT
        0x813A | 0x813B => (-32.0..=32.0).contains(&param),
        0x84FE => (1.0..=16.0).contains(&param),
        0x2800..=0x2803 => valid_tex_param(pname, param as i32, version),
        _ => false,
    }
}
fn valid_glsl_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '[' || c == ']' || c == '.')
        && !name.starts_with("gl_")
}
fn shader_source_rejected(source: &str, version: u32) -> bool {
    // Diretivas que escapam da tradução ou pedem recursos fora do
    // subset. `#version` é tratado na tradução (removido/reposto).
    for line in source.lines() {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix("#extension") {
            let name = rest.trim();
            let allowed = name.starts_with("GL_OES_standard_derivatives")
                || name.starts_with("GL_EXT_shader_texture_lod")
                || name.starts_with("GL_OES_EGL_image_external");
            if !allowed {
                return true;
            }
        }
        if line.starts_with("#pragma") && line.contains("optimize") {
            return true;
        }
    }
    if version == 1 && source.contains("#version 300") {
        return true;
    }
    source.contains("gl_FragDepthEXT") || source.contains("texture2DLodEXT")
}

// ---------------------------------------------------------------------------
// Tradução de shader ES 1.00 -> desktop 330 / GLES 3.00
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlTarget {
    /// OpenGL desktop 3.3 core (egui/glow no Linux).
    Desktop330,
    /// OpenGL ES 3.0 (Android runner/glow).
    Gles300,
    /// OpenGL ES 2.0: ES 1.00 passa como veio.
    Gles200,
}

impl GlTarget {
    /// Da string `GL_VERSION` do contexto real.
    pub fn detect(version_string: &str) -> GlTarget {
        let v = version_string.to_ascii_lowercase();
        if v.contains("opengl es 3") || v.contains("gles 3") {
            GlTarget::Gles300
        } else if v.contains("opengl es") || v.contains("gles") {
            GlTarget::Gles200
        } else {
            GlTarget::Desktop330
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

/// Remove declarações `precision <qual> <tipo>;` (sintaxe ES) de um
/// shader traduzido p/ desktop. Só casa o padrão completo com
/// qualificadores/tipos conhecidos; qualquer outro uso da palavra
/// fica intacto.
fn strip_precision_statements(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(pos) = rest.find("precision") {
        let before_ok = pos == 0
            || !rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let tail = &rest[pos + "precision".len()..];
        let mut parts = tail.splitn(2, ';');
        let stmt = parts.next().unwrap_or("");
        let words: Vec<&str> = stmt.split_whitespace().collect();
        let is_stmt = before_ok
            && words.len() == 2
            && matches!(words[0], "lowp" | "mediump" | "highp")
            && matches!(
                words[1],
                "float" | "int" | "sampler2D" | "samplerCube" | "sampler3D"
            );
        if is_stmt {
            out.push_str(&rest[..pos]);
            rest = &tail[stmt.len() + 1..];
        } else {
            out.push_str(&rest[..pos + "precision".len()]);
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Traduz um shader WebGL p/ o alvo. ES 3.00 (`#version 300 es`, do
/// WebGL2) só ganha o cabeçalho do alvo; ES 1.00 ganha `#define`s
/// (attribute/varying/texture2D/gl_FragColor) — a técnica clássica,
/// suficiente p/ o subset e sem parser de GLSL.
pub fn translate_shader(source: &str, stage: ShaderStage, target: GlTarget) -> String {
    let is_es300 = source
        .lines()
        .any(|l| l.trim_start().starts_with("#version 300"));
    if target == GlTarget::Gles200 && !is_es300 {
        return source.to_string();
    }
    let mut body = String::with_capacity(source.len() + 256);
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#version") {
            continue;
        }
        if trimmed.starts_with("#extension GL_OES_standard_derivatives")
            || trimmed.starts_with("#extension GL_EXT_shader_texture_lod")
        {
            continue; // nativo no 330/ES3
        }
        body.push_str(line);
        body.push('\n');
    }
    // Desktop não tem precision statement. Remove a declaração onde
    // ela estiver — shader de uma linha só ("precision mediump
    // float; varying ...; void main() {...}") não pode perder a
    // linha inteira.
    let body = if target == GlTarget::Desktop330 {
        strip_precision_statements(&body)
    } else {
        body
    };
    let header = match target {
        GlTarget::Desktop330 => "#version 330 core\n",
        GlTarget::Gles300 => "#version 300 es\n",
        GlTarget::Gles200 => "",
    };
    if is_es300 {
        // Já é in/out/texture(); só o cabeçalho muda. No desktop,
        // precision default de fragment precisa sumir (acima) e
        // `precision` em declarações inline é aceito pelo 330? Não:
        // remove qualificadores soltos mais comuns.
        let body = if target == GlTarget::Desktop330 {
            body.replace(" highp ", " ")
                .replace(" mediump ", " ")
                .replace(" lowp ", " ")
        } else {
            body
        };
        return format!("{header}{body}");
    }
    let mut defines = String::new();
    match stage {
        ShaderStage::Vertex => {
            defines.push_str("#define attribute in\n");
            defines.push_str("#define varying out\n");
        }
        ShaderStage::Fragment => {
            defines.push_str("#define varying in\n");
            defines.push_str("out vec4 __webgl_frag_color;\n");
            defines.push_str("#define gl_FragColor __webgl_frag_color\n");
            if target == GlTarget::Gles300 {
                // ES3 exige precisão default no fragment; se o shader
                // já declarou, a segunda declaração é legal (redefine).
                defines.push_str("precision mediump float;\n");
            }
        }
    }
    defines.push_str("#define texture2D texture\n");
    defines.push_str("#define textureCube texture\n");
    defines.push_str("#define texture2DProj textureProj\n");
    format!("{header}{defines}{body}")
}

// ---------------------------------------------------------------------------
// Contexto: acumula comandos validados p/ o replay
// ---------------------------------------------------------------------------

/// Um canvas WebGL: estado do validador + fila pendente de replay.
/// O engine guarda um por nó canvas (igual `canvas_scenes`).
#[derive(Debug)]
pub struct GlContext {
    pub validator: GlValidator,
    pub width: u32,
    pub height: u32,
    pub version: u32,
    /// Sobe a cada lote aceito (a UI sabe se precisa repintar).
    pub frame_version: u64,
    pending: Vec<GlCommand>,
    read_pixels_pending: Vec<ReadPixelsRequest>,
}

/// Pedido de `readPixels` drenado p/ o host (formato/tipo/PBO).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadPixelsRequest {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub ty: u32,
    pub offset: Option<i64>,
    pub request: u32,
}

impl ReadPixelsRequest {
    pub fn byte_len(&self) -> usize {
        tex_byte_len(self.width, self.height, self.format, self.ty)
    }
}

impl GlContext {
    pub fn new(version: u32, width: u32, height: u32) -> Self {
        GlContext {
            validator: GlValidator::new(version, width, height),
            width: width.clamp(1, MAX_GL_DIM),
            height: height.clamp(1, MAX_GL_DIM),
            version: if version >= 2 { 2 } else { 1 },
            frame_version: 0,
            pending: Vec::new(),
            read_pixels_pending: Vec::new(),
        }
    }
    /// Aplica um lote JSON do shim:
    /// `{"width":w,"height":h,"version":1,"commands":[...]}`.
    /// Resize do canvas marca a superfície p/ recriar no replay.
    /// Retorna quantos comandos entraram na fila.
    pub fn apply_json(&mut self, raw: &str) -> usize {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return 0;
        };
        // Versão do lote manda: o contexto pode ter nascido no
        // hook síncrono com o default v1 antes da mutação async
        // declarar webgl2 — sem isto, comandos v2 do primeiro
        // turno (getBufferSubData/query) eram recusados.
        if let Some(version) = ju32(value.get("version")) {
            let version = if version >= 2 { 2 } else { 1 };
            if version > self.version {
                self.version = version;
                self.validator.version = version;
            }
        }
        if let (Some(w), Some(h)) = (ju32(value.get("width")), ju32(value.get("height"))) {
            let (w, h) = (w.clamp(1, MAX_GL_DIM), h.clamp(1, MAX_GL_DIM));
            if (w, h) != (self.width, self.height) {
                self.width = w;
                self.height = h;
                self.validator.canvas_width = w;
                self.validator.canvas_height = h;
                self.frame_version += 1;
            }
        }
        let Some(commands) = value.get("commands").and_then(Value::as_array) else {
            return 0;
        };
        let mut accepted = 0usize;
        for raw_cmd in commands.iter().take(MAX_COMMANDS_PER_BATCH) {
            let Some(cmd) = parse_command(raw_cmd) else {
                continue;
            };
            if self.validator.validate(&cmd).is_ok() {
                if let GlCommand::ReadPixels {
                    x,
                    y,
                    width,
                    height,
                    format,
                    ty,
                    offset,
                    request,
                } = cmd
                {
                    self.read_pixels_pending.push(ReadPixelsRequest {
                        x,
                        y,
                        width,
                        height,
                        format,
                        ty,
                        offset,
                        request,
                    });
                }
                self.pending.push(cmd);
                accepted += 1;
            }
        }
        if accepted > 0 {
            self.frame_version += 1;
        }
        accepted
    }
    pub fn take_pending(&mut self) -> Vec<GlCommand> {
        std::mem::take(&mut self.pending)
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
    /// Compat: só os pedidos RGBA/UNSIGNED_BYTE sem PBO, como
    /// tuplas (o host antigo lê a superfície e devolve base64).
    pub fn take_read_pixels_requests(&mut self) -> Vec<(i32, i32, u32, u32)> {
        let all = std::mem::take(&mut self.read_pixels_pending);
        all.iter()
            .filter(|req| {
                req.format == gl::RGBA && req.ty == gl::UNSIGNED_BYTE && req.offset.is_none()
            })
            .map(|req| (req.x, req.y, req.width, req.height))
            .collect()
    }
    /// Todos os pedidos (formato/tipo/PBO/request) p/ o host novo:
    /// replay + [`ReplayEngine::read_pixels_request`], resultado
    /// devolvido com o `request` via `__webgl_read_pixels`.
    pub fn take_read_pixels_requests_full(&mut self) -> Vec<ReadPixelsRequest> {
        std::mem::take(&mut self.read_pixels_pending)
    }

    /// Hook síncrono (ver doc do módulo): o motor registra
    /// `__webgl_sync_call(node, json) -> json|null` no Boa e chama
    /// isto com o [`SyncGlHost`] do app. O JSON de entrada é
    /// `{"batch": <lote do shim>, "call": {...}}`; a fila do lote é
    /// validada/aplicada, drenada e entregue ao host p/ replay
    /// imediato + resposta, tudo antes de o JS continuar — é o
    /// `readPixels`/`getBufferSubData`/`getQueryParameter`/
    /// `clientWaitSync` síncrono de verdade. Devolve JSON
    /// `{"ok":true,...}` ou `{"ok":false}` (shim cai p/ o caminho
    /// assíncrono). Nunca inventa valor: sem host capaz de replay
    /// imediato, `ok:false`.
    pub fn handle_sync_call_json(
        &mut self,
        canvas: i64,
        raw: &str,
        host: &mut dyn SyncGlHost,
    ) -> String {
        let fail = || "{\"ok\":false}".to_string();
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return fail();
        };
        if let Some(batch) = value.get("batch") {
            self.apply_json(&batch.to_string());
        }
        let Some(call) = value.get("call") else {
            return fail();
        };
        let commands = self.take_pending();
        let _ = self.take_read_pixels_requests_full();
        let (width, height) = (self.width, self.height);
        let kind = jstr(call.get("kind")).unwrap_or("");
        let result = match kind {
            "readPixels" => {
                let Some(req) = parse_read_pixels_request(call) else {
                    return fail();
                };
                if self
                    .validator
                    .validate(&GlCommand::ReadPixels {
                        x: req.x,
                        y: req.y,
                        width: req.width,
                        height: req.height,
                        format: req.format,
                        ty: req.ty,
                        offset: req.offset,
                        request: req.request,
                    })
                    .is_err()
                {
                    return fail();
                }
                host.replay_and_read_pixels(canvas, width, height, &commands, &req)
                    .map(|bytes| {
                        serde_json::json!({
                            "ok": true,
                            "data": base64_encode(&bytes),
                        })
                        .to_string()
                    })
            }
            "getBufferSubData" => {
                let (Some(target), Some(offset), Some(size)) = (
                    ju32(call.get("target")),
                    ji64(call.get("offset")),
                    ju32(call.get("size")),
                ) else {
                    return fail();
                };
                if self
                    .validator
                    .validate(&GlCommand::GetBufferSubData {
                        target,
                        offset,
                        size: size as usize,
                        request: 0,
                    })
                    .is_err()
                {
                    return fail();
                }
                host.replay_and_get_buffer_sub_data(
                    canvas,
                    width,
                    height,
                    &commands,
                    target,
                    offset,
                    size as usize,
                )
                .map(|bytes| {
                    serde_json::json!({
                        "ok": true,
                        "data": base64_encode(&bytes),
                    })
                    .to_string()
                })
            }
            "getQueryParameter" => {
                let Some(id) = ju32(call.get("id")) else {
                    return fail();
                };
                host.replay_and_query_result(canvas, width, height, &commands, id)
                    .map(|(available, result)| {
                        serde_json::json!({
                            "ok": true,
                            "available": available,
                            "result": result,
                        })
                        .to_string()
                    })
            }
            "clientWaitSync" => {
                let (Some(id), Some(flags), Some(timeout)) = (
                    ju32(call.get("id")),
                    ju32(call.get("flags")),
                    ju64(call.get("timeout")),
                ) else {
                    return fail();
                };
                host.replay_and_client_wait_sync(
                    canvas,
                    width,
                    height,
                    &commands,
                    id,
                    flags,
                    timeout.min(MAX_SYNC_WAIT_NS),
                )
                .map(|status| serde_json::json!({ "ok": true, "status": status }).to_string())
            }
            _ => None,
        };
        // Se o host não respondeu, os comandos drenados voltam p/ a
        // fila (o replay assíncrono normal os executa depois).
        match result {
            Some(json) => json,
            None => {
                self.pending.splice(0..0, commands);
                fail()
            }
        }
    }
}

fn parse_read_pixels_request(call: &Value) -> Option<ReadPixelsRequest> {
    Some(ReadPixelsRequest {
        x: ji64(call.get("x"))? as i32,
        y: ji64(call.get("y"))? as i32,
        width: ju32(call.get("width"))?,
        height: ju32(call.get("height"))?,
        format: ju32(call.get("format")).unwrap_or(gl::RGBA),
        ty: ju32(call.get("type")).unwrap_or(gl::UNSIGNED_BYTE),
        offset: match call.get("offset") {
            None | Some(Value::Null) => None,
            Some(v) => Some(ji64(Some(v))?),
        },
        request: ju32(call.get("request")).unwrap_or(0),
    })
}

/// Base64 padrão (resultados p/ o JS; o decode já existia).
pub fn base64_encode(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        out.push(CHARS[(b[0] >> 2) as usize] as char);
        out.push(CHARS[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            CHARS[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            CHARS[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Host capaz de replay imediato na thread do motor, com o
/// contexto GL corrente nela (no egui/runner: durante o
/// `update()` inteiro, não só no `PaintCallback` — ver doc do
/// módulo). `canvas` é o id JS do canvas (`_node` do shim): um
/// host com vários canvases replaya cada um no seu
/// [`ReplayEngine`], nunca mistura superfícies. Cada método
/// replaya `commands` (já validados) na superfície do canvas e
/// responde a leitura no mesmo turno JS. `None` = não deu (sem
/// contexto corrente, fonte de textura não resolvida…): o shim
/// usa o caminho assíncrono e os comandos voltam p/ a fila.
/// Implementações: [`GlowSyncHost`] (egui/desktop/Android, feature
/// `webgl-glow`) e o `ReplayEngine` isolado (host de um canvas só,
/// p/ quem já tem o contexto corrente e o engine na mão).
#[allow(clippy::too_many_arguments)]
pub trait SyncGlHost {
    fn replay_and_read_pixels(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        request: &ReadPixelsRequest,
    ) -> Option<Vec<u8>>;
    fn replay_and_get_buffer_sub_data(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        target: u32,
        offset: i64,
        size: usize,
    ) -> Option<Vec<u8>>;
    /// (disponível, resultado) da query `id`.
    fn replay_and_query_result(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        query_id: u32,
    ) -> Option<(bool, u64)>;
    /// Status do `clientWaitSync` (timeout já limitado).
    fn replay_and_client_wait_sync(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        sync_id: u32,
        flags: u32,
        timeout_ns: u64,
    ) -> Option<u32>;
}

/// O lote contém `texImage2D`/`texSubImage2D` de nó
/// (`<img>`/canvas/`ImageBitmap`/vídeo)? A fonte RGBA só o host
/// resolve (`ReplayEngine::set_image`) antes do replay assíncrono;
/// replay síncrono sem ela subiria textura zerada/velha e
/// consumiria o comando, então o host síncrono recusa o lote e o
/// caminho assíncrono executa com a imagem certa.
pub fn commands_need_host_images(commands: &[GlCommand]) -> bool {
    commands.iter().any(|cmd| {
        matches!(
            cmd,
            GlCommand::TexImageNode { .. } | GlCommand::TexSubImageNode { .. }
        )
    })
}

// ---------------------------------------------------------------------------
// Replay: fila validada -> backend GL (FBO por canvas)
// ---------------------------------------------------------------------------

/// Superfície do canvas: FBO + textura de cor composta no egui.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surface {
    pub width: u32,
    pub height: u32,
    /// Handle opaco da textura de cor no backend (o app resolve p/
    /// `glow::Texture` via [`GlowBackend::texture_handle`]).
    pub color_texture: u32,
    pub framebuffer: u32,
    pub version: u64,
}

/// Resultados produzidos no replay p/ devolver ao JS (callbacks
/// `__webgl_query_result`, `__webgl_sync_result`,
/// `__webgl_buffer_sub_data`, `__webgl_read_pixels` com request).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct GlHostResults {
    /// (query id, disponível, resultado).
    pub query_results: Vec<(u32, bool, u64)>,
    /// (sync id, status de clientWaitSync/getSyncParameter).
    pub sync_results: Vec<(u32, u32)>,
    /// (request, bytes) de getBufferSubData.
    pub buffer_data: Vec<(u32, Vec<u8>)>,
    /// (request, bytes) de readPixels com formato/PBO (o caminho
    /// RGBA simples continua pelo host via read_pixels).
    pub read_pixels: Vec<(u32, Vec<u8>)>,
}

impl GlHostResults {
    pub fn is_empty(&self) -> bool {
        self.query_results.is_empty()
            && self.sync_results.is_empty()
            && self.buffer_data.is_empty()
            && self.read_pixels.is_empty()
    }
}

/// Estado GL do JS rastreado pelo backend p/ reaplicar a cada
/// `begin_frame` (o estado persiste entre lotes igual ao WebGL;
/// sem isso cada frame resetava blend/depth/bindings).
#[derive(Debug, Clone)]
pub struct JsGlState {
    pub enables: std::collections::HashSet<u32>,
    pub viewport: Option<[i32; 4]>,
    pub scissor: Option<[i32; 4]>,
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_alpha: u32,
    pub blend_dst_alpha: u32,
    pub blend_equation_rgb: u32,
    pub blend_equation_alpha: u32,
    pub blend_color: [f32; 4],
    pub depth_func: u32,
    pub depth_mask: bool,
    pub depth_range: [f32; 2],
    pub cull_face: u32,
    pub front_face: u32,
    pub stencil_func: (u32, i32, u32),
    pub stencil_op: (u32, u32, u32),
    pub stencil_mask: u32,
    pub color_mask: [bool; 4],
    pub polygon_offset: [f32; 2],
    pub line_width: f32,
}

impl Default for JsGlState {
    fn default() -> Self {
        JsGlState {
            enables: std::collections::HashSet::new(),
            viewport: None,
            scissor: None,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            blend_src_rgb: 1,
            blend_dst_rgb: 0,
            blend_src_alpha: 1,
            blend_dst_alpha: 0,
            blend_equation_rgb: 0x8006,
            blend_equation_alpha: 0x8006,
            blend_color: [0.0; 4],
            depth_func: 0x0201,
            depth_mask: true,
            depth_range: [0.0, 1.0],
            cull_face: 0x0405,
            front_face: 0x0901,
            stencil_func: (0x0207, 0, u32::MAX),
            stencil_op: (0x1E00, 0x1E00, 0x1E00),
            stencil_mask: u32::MAX,
            color_mask: [true; 4],
            polygon_offset: [0.0, 0.0],
            line_width: 1.0,
        }
    }
}

/// Mapas id-JS -> handle do backend + estado de binding que o
/// backend precisa (programa atual p/ uniforms, unidade ativa…).
#[derive(Debug, Default)]
pub struct BackendCtx {
    pub buffers: HashMap<u32, u32>,
    pub textures: HashMap<u32, u32>,
    pub shaders: HashMap<u32, u32>,
    pub programs: HashMap<u32, u32>,
    pub framebuffers: HashMap<u32, u32>,
    pub renderbuffers: HashMap<u32, u32>,
    pub vertex_arrays: HashMap<u32, u32>,
    pub samplers: HashMap<u32, u32>,
    pub queries: HashMap<u32, u32>,
    pub transform_feedbacks: HashMap<u32, u32>,
    pub syncs: HashMap<u32, u32>,
    pub shader_types: HashMap<u32, u32>,
    pub current_program: Option<u32>,
    pub active_unit: u32,
    pub unpack_flip_y: bool,
    pub unpack_premultiply: bool,
    /// Bindings correntes (id JS) p/ reaplicar entre lotes.
    pub bound_buffers: HashMap<u32, Option<u32>>,
    #[allow(clippy::type_complexity)]
    pub bound_buffer_indexed: HashMap<(u32, u32), Option<(u32, i64, i64)>>,
    pub bound_textures: [Option<u32>; MAX_TEXTURE_UNITS as usize],
    pub bound_texture_targets: [u32; MAX_TEXTURE_UNITS as usize],
    pub bound_samplers: [Option<u32>; MAX_TEXTURE_UNITS as usize],
    pub bound_draw_framebuffer: Option<u32>,
    pub bound_read_framebuffer: Option<u32>,
    pub bound_renderbuffer: Option<u32>,
    pub bound_vertex_array: Option<u32>,
    pub bound_transform_feedback: Option<u32>,
    /// (modo primitivo, pausado pelo JS) do TF ativo.
    pub tf_active: Option<(u32, bool)>,
    pub active_queries: HashMap<u32, u32>,
    pub draw_buffers_by_fb: HashMap<Option<u32>, Vec<u32>>,
    pub read_buffer_by_fb: HashMap<Option<u32>, u32>,
    pub state: JsGlState,
    /// Resultados pendentes p/ o host devolver ao JS.
    pub results: GlHostResults,
    /// Pixels RGBA resolvidos pelo host p/ TexImageNode (nó -> (w,h,rgba)).
    pub images: HashMap<i64, (u32, u32, Vec<u8>)>,
    next_handle: u32,
}

impl BackendCtx {
    pub fn new() -> Self {
        BackendCtx {
            next_handle: 1,
            bound_texture_targets: [gl::TEXTURE_2D; MAX_TEXTURE_UNITS as usize],
            ..Default::default()
        }
    }
    pub fn take_results(&mut self) -> GlHostResults {
        std::mem::take(&mut self.results)
    }
    pub fn alloc_handle(&mut self) -> u32 {
        let handle = self.next_handle;
        self.next_handle += 1;
        handle
    }
}

/// Backend de replay. A implementação real é o glow (feature
/// `webgl-glow`); testes usam um mock que grava os comandos.
/// Todos os métodos recebem comandos já validados.
pub trait GlBackend {
    fn target(&self) -> GlTarget;
    /// Cria/recria o FBO do canvas. `old` deve ser destruído.
    fn create_surface(
        &mut self,
        ctx: &mut BackendCtx,
        width: u32,
        height: u32,
        old: Option<Surface>,
    ) -> Result<Surface, String>;
    fn destroy_surface(&mut self, ctx: &mut BackendCtx, surface: Surface);
    /// Salva o estado GL do host (egui) e liga o FBO + VAO próprio.
    fn begin_frame(&mut self, ctx: &mut BackendCtx, surface: &Surface);
    /// Desliga o FBO e restaura o estado do host.
    fn end_frame(&mut self, ctx: &mut BackendCtx, surface: &Surface);
    fn exec(&mut self, ctx: &mut BackendCtx, cmd: &GlCommand) -> Result<(), String>;
    /// Lê pixels do FBO (snapshot assíncrono do readPixels).
    fn read_pixels(
        &mut self,
        ctx: &mut BackendCtx,
        surface: &Surface,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String>;
    /// readPixels completo (formato/tipo, read FBO/MRT, PBO).
    fn read_pixels_request(
        &mut self,
        ctx: &mut BackendCtx,
        surface: &Surface,
        request: &ReadPixelsRequest,
    ) -> Result<Vec<u8>, String> {
        if request.format == gl::RGBA && request.ty == gl::UNSIGNED_BYTE && request.offset.is_none()
        {
            self.read_pixels(
                ctx,
                surface,
                request.x,
                request.y,
                request.width,
                request.height,
            )
        } else {
            Err("readPixels format/type/PBO não suportado neste backend".to_string())
        }
    }
    /// getBufferSubData imediato (hook síncrono).
    fn get_buffer_sub_data(
        &mut self,
        _ctx: &mut BackendCtx,
        _target: u32,
        _offset: i64,
        _size: usize,
    ) -> Result<Vec<u8>, String> {
        Err("getBufferSubData não suportado neste backend".to_string())
    }
    /// (disponível, resultado) de uma query já encerrada.
    fn query_result(&mut self, _ctx: &mut BackendCtx, _query_id: u32) -> Option<(bool, u64)> {
        None
    }
    /// clientWaitSync imediato (timeout já limitado pelo chamador).
    fn client_wait_sync(
        &mut self,
        _ctx: &mut BackendCtx,
        _sync_id: u32,
        _flags: u32,
        _timeout_ns: u64,
    ) -> Option<u32> {
        None
    }
    /// Coleta resultados prontos (queries/syncs) p/ `ctx.results`.
    fn poll_results(&mut self, _ctx: &mut BackendCtx) {}
}

/// Um canvas no lado do replay (vive na UI, junto da textura egui).
pub struct ReplayEngine<B: GlBackend> {
    pub backend: B,
    ctx: BackendCtx,
    surface: Option<Surface>,
    surface_version: u64,
    pub last_error: Option<String>,
    pub shader_logs: HashMap<u32, String>,
    pub program_logs: HashMap<u32, String>,
}

impl<B: GlBackend> ReplayEngine<B> {
    pub fn new(backend: B) -> Self {
        ReplayEngine {
            backend,
            ctx: BackendCtx::new(),
            surface: None,
            surface_version: 0,
            last_error: None,
            shader_logs: HashMap::new(),
            program_logs: HashMap::new(),
        }
    }
    pub fn surface(&self) -> Option<Surface> {
        self.surface
    }
    /// Pixels RGBA resolvidos pelo host p/ um `TexImageNode`
    /// (`<img>`/canvas como textura), antes do replay.
    pub fn set_image(&mut self, node: i64, width: u32, height: u32, rgba: Vec<u8>) {
        self.ctx.images.insert(node, (width, height, rgba));
    }
    /// Executa os comandos pendentes do contexto no FBO (criando ou
    /// recriando a superfície se o canvas mudou de tamanho).
    /// Chamar dentro do PaintCallback, com o contexto GL corrente.
    pub fn replay(&mut self, context: &mut GlContext) -> Option<Surface> {
        let commands = context.take_pending();
        self.replay_commands(context.width, context.height, &commands)
    }

    /// Replay de comandos já validados e drenados do [`GlContext`]
    /// pelo motor (o host egui recebe o lote no `PaintCallback`,
    /// longe do contexto do motor). Mesma semântica de
    /// [`ReplayEngine::replay`].
    pub fn replay_commands(
        &mut self,
        width: u32,
        height: u32,
        commands: &[GlCommand],
    ) -> Option<Surface> {
        let needs_surface = match self.surface {
            None => true,
            Some(s) => s.width != width || s.height != height,
        };
        if needs_surface {
            match self
                .backend
                .create_surface(&mut self.ctx, width, height, self.surface)
            {
                Ok(mut surface) => {
                    self.surface_version += 1;
                    surface.version = self.surface_version;
                    self.surface = Some(surface);
                }
                Err(e) => {
                    self.last_error = Some(e);
                    return self.surface;
                }
            }
        }
        let surface = self.surface?;
        if commands.is_empty() {
            return Some(surface);
        }
        self.backend.begin_frame(&mut self.ctx, &surface);
        for cmd in commands {
            if let Err(e) = self.backend.exec(&mut self.ctx, cmd) {
                // Erro de driver num comando não derruba o frame:
                // registra e segue (contexto perdido é do host).
                self.last_error = Some(e);
            }
        }
        self.backend.end_frame(&mut self.ctx, &surface);
        self.backend.poll_results(&mut self.ctx);
        // Imagens resolvidas valem só p/ este lote: sem limpar, o
        // último frame de cada <video>/img ficava retido p/ sempre
        // (e um texImage futuro sem set_image reusaria pixel velho).
        self.ctx.images.clear();
        Some(surface)
    }
    pub fn read_pixels(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let surface = self.surface.ok_or("sem superfície")?;
        self.backend
            .read_pixels(&mut self.ctx, &surface, x, y, width, height)
    }
    /// readPixels completo (formato/tipo/MRT/PBO) após o replay.
    pub fn read_pixels_request(&mut self, request: &ReadPixelsRequest) -> Result<Vec<u8>, String> {
        let surface = self.surface.ok_or("sem superfície")?;
        self.backend
            .read_pixels_request(&mut self.ctx, &surface, request)
    }
    /// RGBA da superfície inteira (origem embaixo, como o GL):
    /// é o que o host entrega via `set_image` quando outra canvas
    /// usa esta como textura (`texImage2D(canvas)`), virando a
    /// imagem de cabeça p/ baixo se o UNPACK_FLIP_Y não estiver
    /// ligado no destino.
    pub fn surface_rgba(&mut self) -> Result<(u32, u32, Vec<u8>), String> {
        let surface = self.surface.ok_or("sem superfície")?;
        let pixels = self.backend.read_pixels(
            &mut self.ctx,
            &surface,
            0,
            0,
            surface.width,
            surface.height,
        )?;
        Ok((surface.width, surface.height, pixels))
    }
    /// Resultados de query/sync/getBufferSubData/readPixels
    /// produzidos no replay, p/ o host devolver ao JS.
    pub fn take_results(&mut self) -> GlHostResults {
        self.backend.poll_results(&mut self.ctx);
        self.ctx.take_results()
    }
    pub fn destroy(&mut self) {
        if let Some(surface) = self.surface.take() {
            self.backend.destroy_surface(&mut self.ctx, surface);
        }
    }
}

/// [`SyncGlHost`] de um canvas só: replay imediato no próprio
/// [`ReplayEngine`]. Só é síncrono de verdade se o chamador tiver
/// o contexto GL corrente na thread que chama (no egui/runner ele
/// está durante o `update()`; [`GlowSyncHost`] é o host multi-
/// canvas com a guarda de contexto). Lote com fonte de textura de
/// nó é recusado (ver [`commands_need_host_images`]).
impl<B: GlBackend> SyncGlHost for ReplayEngine<B> {
    fn replay_and_read_pixels(
        &mut self,
        _canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        request: &ReadPixelsRequest,
    ) -> Option<Vec<u8>> {
        if commands_need_host_images(commands) {
            return None;
        }
        self.replay_commands(width, height, commands)?;
        self.read_pixels_request(request).ok()
    }
    fn replay_and_get_buffer_sub_data(
        &mut self,
        _canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        target: u32,
        offset: i64,
        size: usize,
    ) -> Option<Vec<u8>> {
        if commands_need_host_images(commands) {
            return None;
        }
        self.replay_commands(width, height, commands)?;
        self.backend
            .get_buffer_sub_data(&mut self.ctx, target, offset, size)
            .ok()
    }
    fn replay_and_query_result(
        &mut self,
        _canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        query_id: u32,
    ) -> Option<(bool, u64)> {
        if commands_need_host_images(commands) {
            return None;
        }
        self.replay_commands(width, height, commands)?;
        self.backend.query_result(&mut self.ctx, query_id)
    }
    fn replay_and_client_wait_sync(
        &mut self,
        _canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        sync_id: u32,
        flags: u32,
        timeout_ns: u64,
    ) -> Option<u32> {
        if commands_need_host_images(commands) {
            return None;
        }
        self.replay_commands(width, height, commands)?;
        self.backend
            .client_wait_sync(&mut self.ctx, sync_id, flags, timeout_ns)
    }
}

// ---------------------------------------------------------------------------
// Host síncrono egui/desktop/Android: mesmo contexto, mesmo FBO
// ---------------------------------------------------------------------------

/// Há um contexto GL corrente NESTA thread? Guarda do caminho
/// síncrono: sem contexto, chamar GL é UB/crash conforme o driver,
/// então o host recusa e o caminho assíncrono executa. Linux:
/// EGL (Wayland/X11-EGL) ou GLX (X11 do glutin); Android: EGL.
/// Link direto por soname (libglvnd, já dependência de runtime do
/// app) — nenhuma dependência nova, nenhum `cc`. Outras
/// plataformas: assume corrente (o host só é ligado onde o
/// contrato do runner vale; desktop/Android são os alvos).
#[cfg(feature = "webgl-glow")]
pub fn gl_context_current() -> bool {
    #[cfg(target_os = "linux")]
    {
        #[link(name = ":libEGL.so.1")]
        extern "C" {
            fn eglGetCurrentContext() -> *mut std::ffi::c_void;
        }
        #[link(name = ":libGL.so.1")]
        extern "C" {
            fn glXGetCurrentContext() -> *mut std::ffi::c_void;
        }
        // SAFETY: getters puros de estado da thread, sem efeitos.
        unsafe { !eglGetCurrentContext().is_null() || !glXGetCurrentContext().is_null() }
    }
    #[cfg(target_os = "android")]
    {
        #[link(name = "EGL")]
        extern "C" {
            fn eglGetCurrentContext() -> *mut std::ffi::c_void;
        }
        // SAFETY: getter puro de estado da thread, sem efeitos.
        unsafe { !eglGetCurrentContext().is_null() }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        true
    }
}

/// Mapa de replays por canvas (id JS) compartilhado entre o hook
/// síncrono (durante o tick/JS, dentro do `update()` da egui) e o
/// `PaintCallback` (composite). Os handles GL não são `Send`, mas
/// só são tocados na thread de UI/motor — a mesma — e o `Mutex`
/// serializa; o wrapper declara isso p/ o callback e o
/// `LoadOptions` poderem capturar o mapa.
#[cfg(feature = "webgl-glow")]
#[derive(Clone)]
#[allow(clippy::arc_with_non_send_sync)]
pub struct SharedGlReplays(
    std::sync::Arc<std::sync::Mutex<HashMap<i64, ReplayEngine<GlowBackend>>>>,
);

#[cfg(feature = "webgl-glow")]
// SAFETY: ver doc acima — acesso só na thread de UI/motor, sob Mutex.
unsafe impl Send for SharedGlReplays {}
#[cfg(feature = "webgl-glow")]
// SAFETY: idem.
unsafe impl Sync for SharedGlReplays {}

#[cfg(feature = "webgl-glow")]
impl SharedGlReplays {
    pub fn new() -> Self {
        #[allow(clippy::arc_with_non_send_sync)]
        SharedGlReplays(std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())))
    }
    pub fn lock(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, HashMap<i64, ReplayEngine<GlowBackend>>>>
    {
        self.0.lock()
    }
}

#[cfg(feature = "webgl-glow")]
impl Default for SharedGlReplays {
    fn default() -> Self {
        Self::new()
    }
}

/// [`SyncGlHost`] do caminho egui/desktop/Android: replay imediato
/// no mesmo contexto GL do runner (corrente durante o `update()`)
/// e no mesmo [`ReplayEngine`]/FBO que o `PaintCallback` compõe —
/// `readPixels` e afins retornam no mesmo turno JS e o frame
/// exibido é o mesmo que foi lido. Um por mini app: o app cria com
/// o `Arc<glow::Context>` do runner, passa um clone
/// em `LoadOptions::webgl_sync_host` e usa [`GlowSyncHost::replays`]
/// no callback de paint. Sem contexto corrente na thread ou com
/// fonte de textura de nó no lote, recusa (`None`) e o caminho
/// assíncrono executa — nunca chama GL às cegas nem inventa valor.
#[cfg(feature = "webgl-glow")]
#[derive(Clone)]
pub struct GlowSyncHost {
    gl: std::sync::Arc<glow::Context>,
    replays: SharedGlReplays,
}

#[cfg(feature = "webgl-glow")]
impl GlowSyncHost {
    pub fn new(gl: std::sync::Arc<glow::Context>) -> Self {
        GlowSyncHost {
            gl,
            replays: SharedGlReplays::new(),
        }
    }
    /// Mapa compartilhado com o `PaintCallback` do host.
    pub fn replays(&self) -> SharedGlReplays {
        self.replays.clone()
    }
    /// Contexto glow do runner (o mesmo do composite).
    pub fn gl(&self) -> &std::sync::Arc<glow::Context> {
        &self.gl
    }
    fn with_engine<R>(
        &mut self,
        canvas: i64,
        commands: &[GlCommand],
        f: impl FnOnce(&mut ReplayEngine<GlowBackend>) -> Option<R>,
    ) -> Option<R> {
        if !gl_context_current() || commands_need_host_images(commands) {
            return None;
        }
        let mut replays = self.replays.lock().ok()?;
        let gl = std::sync::Arc::clone(&self.gl);
        let engine = replays
            .entry(canvas)
            .or_insert_with(|| ReplayEngine::new(GlowBackend::new(gl)));
        f(engine)
    }
}

#[cfg(feature = "webgl-glow")]
impl SyncGlHost for GlowSyncHost {
    fn replay_and_read_pixels(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        request: &ReadPixelsRequest,
    ) -> Option<Vec<u8>> {
        self.with_engine(canvas, commands, |engine| {
            engine.replay_and_read_pixels(canvas, width, height, commands, request)
        })
    }
    fn replay_and_get_buffer_sub_data(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        target: u32,
        offset: i64,
        size: usize,
    ) -> Option<Vec<u8>> {
        self.with_engine(canvas, commands, |engine| {
            engine.replay_and_get_buffer_sub_data(
                canvas, width, height, commands, target, offset, size,
            )
        })
    }
    fn replay_and_query_result(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        query_id: u32,
    ) -> Option<(bool, u64)> {
        self.with_engine(canvas, commands, |engine| {
            engine.replay_and_query_result(canvas, width, height, commands, query_id)
        })
    }
    fn replay_and_client_wait_sync(
        &mut self,
        canvas: i64,
        width: u32,
        height: u32,
        commands: &[GlCommand],
        sync_id: u32,
        flags: u32,
        timeout_ns: u64,
    ) -> Option<u32> {
        self.with_engine(canvas, commands, |engine| {
            engine.replay_and_client_wait_sync(
                canvas, width, height, commands, sync_id, flags, timeout_ns,
            )
        })
    }
}

// ---------------------------------------------------------------------------
// Backend glow (feature `webgl-glow`)
// ---------------------------------------------------------------------------

/// Backend real sobre `glow::Context` (o mesmo da egui/runner).
/// Vive dentro do PaintCallback: o app constrói com
/// `painter.gl().clone()` (Arc) uma vez por canvas e reusa.
#[cfg(feature = "webgl-glow")]
pub struct GlowBackend {
    gl: std::sync::Arc<glow::Context>,
    target: GlTarget,
    buffers: HashMap<u32, glow::Buffer>,
    textures: HashMap<u32, glow::Texture>,
    shaders: HashMap<u32, glow::Shader>,
    programs: HashMap<u32, glow::Program>,
    framebuffers: HashMap<u32, glow::Framebuffer>,
    renderbuffers: HashMap<u32, glow::Renderbuffer>,
    vertex_arrays: HashMap<u32, glow::VertexArray>,
    samplers: HashMap<u32, glow::Sampler>,
    queries: HashMap<u32, glow::Query>,
    transform_feedbacks: HashMap<u32, glow::TransformFeedback>,
    syncs: HashMap<u32, glow::Fence>,
    /// Query JS id -> target (timer lê u64, resto u32).
    query_targets: HashMap<u32, u32>,
    /// Queries encerradas aguardando resultado disponível.
    pending_queries: Vec<u32>,
    /// Query ativa atravessando frames: end_frame encerra o
    /// segmento (senão os draws da egui contam na oclusão) e
    /// begin_frame retoma; segmentos acumulam aqui.
    query_accum: HashMap<u32, u64>,
    /// Último resultado coletado por query: `getQueryParameter`
    /// repetido (AVAILABLE depois RESULT) devolve o mesmo valor,
    /// igual ao navegador; invalida no próximo begin/counter.
    last_query_results: HashMap<u32, (bool, u64)>,
    query_started: std::collections::HashSet<u32>,
    /// Timer query do driver (EXT_disjoint_timer_query/ARB).
    timer_supported: bool,
    uniform_locations: HashMap<(u32, String), Option<glow::UniformLocation>>,
    shader_sources: HashMap<u32, String>,
    pub shader_logs: HashMap<u32, String>,
    pub program_logs: HashMap<u32, String>,
    surface_fbo: Option<glow::Framebuffer>,
    default_vao: Option<glow::VertexArray>,
    saved: Option<SavedGlState>,
    composite_program: Option<glow::Program>,
    composite_vao: Option<glow::VertexArray>,
    composite_vbo: Option<glow::Buffer>,
}

#[cfg(feature = "webgl-glow")]
#[derive(Debug, Clone, Copy)]
struct SavedGlState {
    viewport: [i32; 4],
    scissor: [i32; 4],
    blend: bool,
    depth_test: bool,
    cull_face: bool,
    scissor_test: bool,
    stencil_test: bool,
}

#[cfg(feature = "webgl-glow")]
impl GlowBackend {
    pub fn new(gl: std::sync::Arc<glow::Context>) -> Self {
        use glow::HasContext as _;
        // SAFETY: só lê a string de versão do contexto corrente.
        let version = unsafe { gl.get_parameter_string(glow::VERSION) };
        let extensions = gl.supported_extensions();
        let timer_supported = extensions.contains("GL_EXT_disjoint_timer_query")
            || extensions.contains("GL_ARB_timer_query")
            || extensions.contains("GL_EXT_disjoint_timer_query_webgl2");
        GlowBackend {
            target: GlTarget::detect(&version),
            gl,
            buffers: HashMap::new(),
            textures: HashMap::new(),
            shaders: HashMap::new(),
            programs: HashMap::new(),
            framebuffers: HashMap::new(),
            renderbuffers: HashMap::new(),
            vertex_arrays: HashMap::new(),
            samplers: HashMap::new(),
            queries: HashMap::new(),
            transform_feedbacks: HashMap::new(),
            syncs: HashMap::new(),
            query_targets: HashMap::new(),
            pending_queries: Vec::new(),
            query_accum: HashMap::new(),
            last_query_results: HashMap::new(),
            query_started: std::collections::HashSet::new(),
            timer_supported,
            uniform_locations: HashMap::new(),
            shader_sources: HashMap::new(),
            shader_logs: HashMap::new(),
            program_logs: HashMap::new(),
            surface_fbo: None,
            default_vao: None,
            saved: None,
            composite_program: None,
            composite_vao: None,
            composite_vbo: None,
        }
    }
    /// Textura de cor da superfície p/ `register_native_texture`.
    pub fn texture_handle(&self, surface: &Surface) -> Option<glow::Texture> {
        self.textures.get(&surface.color_texture).copied()
    }
    /// Timer query disponível no driver?
    pub fn timer_supported(&self) -> bool {
        self.timer_supported
    }
    fn buffer_of(&self, ctx: &BackendCtx, id: Option<u32>) -> Option<glow::Buffer> {
        id.and_then(|id| ctx.buffers.get(&id))
            .and_then(|h| self.buffers.get(h))
            .copied()
    }
    fn texture_of(&self, ctx: &BackendCtx, id: Option<u32>) -> Option<glow::Texture> {
        id.and_then(|id| ctx.textures.get(&id))
            .and_then(|h| self.textures.get(h))
            .copied()
    }
    /// Lê o resultado de um segmento de query encerrado e acumula.
    /// `blocking` força a leitura (antes de retomar a query no
    /// próximo frame; begin novo descartaria o resultado).
    fn collect_query_segment(&mut self, ctx: &BackendCtx, query_id: u32, blocking: bool) -> bool {
        use glow::HasContext as _;
        let Some(query) = ctx
            .queries
            .get(&query_id)
            .and_then(|h| self.queries.get(h))
            .copied()
        else {
            return true;
        };
        // SAFETY: query própria, segmento já encerrado.
        unsafe {
            let available = self
                .gl
                .get_query_parameter_u32(query, glow::QUERY_RESULT_AVAILABLE)
                != 0;
            if !available && !blocking {
                return false;
            }
            let target = self.query_targets.get(&query_id).copied().unwrap_or(0);
            let result = if matches!(target, gl::TIME_ELAPSED_EXT | gl::TIMESTAMP_EXT) {
                let mut value: u64 = 0;
                self.gl.get_query_parameter_u64_with_offset(
                    query,
                    glow::QUERY_RESULT,
                    &mut value as *mut u64 as usize,
                );
                value
            } else {
                u64::from(self.gl.get_query_parameter_u32(query, glow::QUERY_RESULT))
            };
            let accum = self.query_accum.entry(query_id).or_insert(0);
            if matches!(
                target,
                gl::ANY_SAMPLES_PASSED | gl::ANY_SAMPLES_PASSED_CONSERVATIVE
            ) {
                *accum = (*accum).max(result);
            } else {
                *accum = accum.saturating_add(result);
            }
        }
        true
    }
    fn framebuffer_of(&self, ctx: &BackendCtx, id: Option<u32>) -> Option<glow::Framebuffer> {
        match id {
            None => self.surface_fbo,
            Some(id) => ctx
                .framebuffers
                .get(&id)
                .and_then(|h| self.framebuffers.get(h))
                .copied(),
        }
    }

    /// Compõe a textura do FBO no retângulo dado (pixels do
    /// framebuffer, origem embaixo-esquerda como no GL), com alpha.
    /// Chamar no mesmo PaintCallback, depois do replay. Sem flip de
    /// V: o topo do FBO (v=1) é o topo do quad (clip y=+1) — prova
    /// visual na screenshot demo (triângulo com ápice p/ cima).
    pub fn composite(
        &mut self,
        surface: &Surface,
        viewport: [i32; 4],
        alpha: f32,
    ) -> Result<(), String> {
        self.composite_clipped(surface, viewport, alpha, None)
    }

    /// Como [`GlowBackend::composite`], respeitando um scissor
    /// (clip do scroll da egui) em pixels GL (origem embaixo).
    pub fn composite_clipped(
        &mut self,
        surface: &Surface,
        viewport: [i32; 4],
        alpha: f32,
        scissor: Option<[i32; 4]>,
    ) -> Result<(), String> {
        use glow::HasContext as _;
        let gl = &self.gl;
        let texture = self
            .textures
            .get(&surface.color_texture)
            .copied()
            .ok_or("superfície sem textura")?;
        // SAFETY: programa/VAO/VBO próprios, criados e usados aqui;
        // estado restaurado no fim (programa/VAO desvinculados,
        // blend/depth como a egui espera).
        unsafe {
            if self.composite_program.is_none() {
                let (vs_src, fs_src) = match self.target {
                    GlTarget::Gles200 => (
                        "attribute vec2 pos; varying vec2 uv; \
                         void main(){ uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }",
                        "precision mediump float; varying vec2 uv; \
                         uniform sampler2D tex; uniform float alpha; \
                         void main(){ vec4 c = texture2D(tex, uv); \
                         gl_FragColor = vec4(c.rgb, c.a * alpha); }",
                    ),
                    GlTarget::Gles300 => (
                        "#version 300 es\nlayout(location=0) in vec2 pos; out vec2 uv; \
                         void main(){ uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }",
                        "#version 300 es\nprecision mediump float; in vec2 uv; \
                         uniform sampler2D tex; uniform float alpha; out vec4 out_color; \
                         void main(){ vec4 c = texture(tex, uv); \
                         out_color = vec4(c.rgb, c.a * alpha); }",
                    ),
                    GlTarget::Desktop330 => (
                        "#version 330 core\nlayout(location=0) in vec2 pos; out vec2 uv; \
                         void main(){ uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }",
                        "#version 330 core\nin vec2 uv; uniform sampler2D tex; \
                         uniform float alpha; out vec4 out_color; \
                         void main(){ vec4 c = texture(tex, uv); \
                         out_color = vec4(c.rgb, c.a * alpha); }",
                    ),
                };
                let compile = |ty: u32, src: &str| -> Result<glow::Shader, String> {
                    let shader = gl.create_shader(ty)?;
                    gl.shader_source(shader, src);
                    gl.compile_shader(shader);
                    if gl.get_shader_compile_status(shader) {
                        Ok(shader)
                    } else {
                        let log = gl.get_shader_info_log(shader);
                        gl.delete_shader(shader);
                        Err(log)
                    }
                };
                let vs = compile(glow::VERTEX_SHADER, vs_src)?;
                let fs = compile(glow::FRAGMENT_SHADER, fs_src)?;
                let program = gl.create_program()?;
                gl.attach_shader(program, vs);
                gl.attach_shader(program, fs);
                if self.target == GlTarget::Gles200 {
                    gl.bind_attrib_location(program, 0, "pos");
                }
                gl.link_program(program);
                gl.delete_shader(vs);
                gl.delete_shader(fs);
                if !gl.get_program_link_status(program) {
                    let log = gl.get_program_info_log(program);
                    gl.delete_program(program);
                    return Err(log);
                }
                let vao = gl.create_vertex_array()?;
                let vbo = gl.create_buffer()?;
                gl.bind_vertex_array(Some(vao));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                let quad: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
                let bytes: Vec<u8> = quad.iter().flat_map(|f| f.to_le_bytes()).collect();
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                gl.enable_vertex_attrib_array(0);
                gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
                gl.bind_vertex_array(None);
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
                self.composite_program = Some(program);
                self.composite_vao = Some(vao);
                self.composite_vbo = Some(vbo);
            }
            let program = self.composite_program.ok_or("sem programa de composição")?;
            let mut saved_viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut saved_viewport);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            match scissor {
                Some([x, y, w, h]) => {
                    gl.enable(glow::SCISSOR_TEST);
                    gl.scissor(x, y, w, h);
                }
                None => gl.disable(glow::SCISSOR_TEST),
            }
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.color_mask(true, true, true, true);
            gl.use_program(Some(program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let tex_loc = gl.get_uniform_location(program, "tex");
            gl.uniform_1_i32(tex_loc.as_ref(), 0);
            let alpha_loc = gl.get_uniform_location(program, "alpha");
            gl.uniform_1_f32(alpha_loc.as_ref(), alpha.clamp(0.0, 1.0));
            gl.bind_vertex_array(self.composite_vao);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.use_program(None);
            gl.viewport(
                saved_viewport[0],
                saved_viewport[1],
                saved_viewport[2],
                saved_viewport[3],
            );
        }
        Ok(())
    }
}

#[cfg(feature = "webgl-glow")]
const ALL_CAPS: [u32; 11] = [
    0x0BE2, // BLEND
    0x0B44, // CULL_FACE
    0x0B71, // DEPTH_TEST
    0x0BD0, // DITHER
    0x8037, // POLYGON_OFFSET_FILL
    0x80A0, // SAMPLE_ALPHA_TO_COVERAGE
    0x80A8, // SAMPLE_COVERAGE
    0x0C11, // SCISSOR_TEST
    0x0B90, // STENCIL_TEST
    0x8DB9, // PRIMITIVE_RESTART_FIXED_INDEX (v2)
    0x8C89, // RASTERIZER_DISCARD (v2)
];

/// Atualiza bindings/estado rastreados do JS a partir de um
/// comando (p/ reaplicar no próximo `begin_frame`).
#[cfg(feature = "webgl-glow")]
fn track_command(ctx: &mut BackendCtx, cmd: &GlCommand) {
    match cmd {
        GlCommand::BindBuffer { target, id } => {
            ctx.bound_buffers.insert(*target, *id);
        }
        GlCommand::BindBufferBase { target, index, id } => {
            ctx.bound_buffers.insert(*target, *id);
            ctx.bound_buffer_indexed
                .insert((*target, *index), id.map(|id| (id, 0, -1)));
        }
        GlCommand::BindBufferRange {
            target,
            index,
            id,
            offset,
            size,
        } => {
            ctx.bound_buffers.insert(*target, *id);
            ctx.bound_buffer_indexed
                .insert((*target, *index), id.map(|id| (id, *offset, *size)));
        }
        GlCommand::DeleteBuffer { id } => {
            for slot in ctx.bound_buffers.values_mut() {
                if *slot == Some(*id) {
                    *slot = None;
                }
            }
            for slot in ctx.bound_buffer_indexed.values_mut() {
                if slot.is_some_and(|(buffer, _, _)| buffer == *id) {
                    *slot = None;
                }
            }
        }
        GlCommand::BindTexture { target, id } => {
            let unit = ctx.active_unit as usize;
            if unit < MAX_TEXTURE_UNITS as usize {
                ctx.bound_textures[unit] = *id;
                ctx.bound_texture_targets[unit] = *target;
            }
        }
        GlCommand::DeleteTexture { id } => {
            for slot in ctx.bound_textures.iter_mut() {
                if *slot == Some(*id) {
                    *slot = None;
                }
            }
        }
        GlCommand::ActiveTexture { unit } => ctx.active_unit = *unit,
        GlCommand::BindSampler { unit, id } => {
            if (*unit as usize) < MAX_TEXTURE_UNITS as usize {
                ctx.bound_samplers[*unit as usize] = *id;
            }
        }
        GlCommand::DeleteSampler { id } => {
            for slot in ctx.bound_samplers.iter_mut() {
                if *slot == Some(*id) {
                    *slot = None;
                }
            }
        }
        GlCommand::UseProgram { id } => ctx.current_program = *id,
        GlCommand::DeleteProgram { id } => {
            if ctx.current_program == Some(*id) {
                ctx.current_program = None;
            }
        }
        GlCommand::BindFramebuffer { target, id } => match *target {
            gl::DRAW_FRAMEBUFFER => ctx.bound_draw_framebuffer = *id,
            gl::READ_FRAMEBUFFER => ctx.bound_read_framebuffer = *id,
            _ => {
                ctx.bound_draw_framebuffer = *id;
                ctx.bound_read_framebuffer = *id;
            }
        },
        GlCommand::DeleteFramebuffer { id } => {
            if ctx.bound_draw_framebuffer == Some(*id) {
                ctx.bound_draw_framebuffer = None;
            }
            if ctx.bound_read_framebuffer == Some(*id) {
                ctx.bound_read_framebuffer = None;
            }
            ctx.draw_buffers_by_fb.remove(&Some(*id));
            ctx.read_buffer_by_fb.remove(&Some(*id));
        }
        GlCommand::DrawBuffers { buffers } => {
            ctx.draw_buffers_by_fb
                .insert(ctx.bound_draw_framebuffer, buffers.clone());
        }
        GlCommand::ReadBuffer { src } => {
            ctx.read_buffer_by_fb
                .insert(ctx.bound_read_framebuffer, *src);
        }
        GlCommand::BindRenderbuffer { id } => ctx.bound_renderbuffer = *id,
        GlCommand::DeleteRenderbuffer { id } => {
            if ctx.bound_renderbuffer == Some(*id) {
                ctx.bound_renderbuffer = None;
            }
        }
        GlCommand::BindVertexArray { id } => ctx.bound_vertex_array = *id,
        GlCommand::DeleteVertexArray { id } => {
            if ctx.bound_vertex_array == Some(*id) {
                ctx.bound_vertex_array = None;
            }
        }
        GlCommand::BindTransformFeedback { id } => ctx.bound_transform_feedback = *id,
        GlCommand::DeleteTransformFeedback { id } => {
            if ctx.bound_transform_feedback == Some(*id) {
                ctx.bound_transform_feedback = None;
            }
        }
        GlCommand::BeginTransformFeedback { primitive_mode } => {
            ctx.tf_active = Some((*primitive_mode, false));
        }
        GlCommand::EndTransformFeedback => ctx.tf_active = None,
        GlCommand::PauseTransformFeedback => {
            if let Some((_, paused)) = ctx.tf_active.as_mut() {
                *paused = true;
            }
        }
        GlCommand::ResumeTransformFeedback => {
            if let Some((_, paused)) = ctx.tf_active.as_mut() {
                *paused = false;
            }
        }
        GlCommand::BeginQuery { target, id } => {
            ctx.active_queries.insert(*target, *id);
        }
        GlCommand::EndQuery { target } => {
            ctx.active_queries.remove(target);
        }
        GlCommand::Viewport {
            x,
            y,
            width,
            height,
        } => ctx.state.viewport = Some([*x, *y, *width, *height]),
        GlCommand::Scissor {
            x,
            y,
            width,
            height,
        } => ctx.state.scissor = Some([*x, *y, *width, *height]),
        GlCommand::ClearColor { r, g, b, a } => ctx.state.clear_color = [*r, *g, *b, *a],
        GlCommand::ClearDepth { depth } => ctx.state.clear_depth = *depth,
        GlCommand::ClearStencil { s } => ctx.state.clear_stencil = *s,
        GlCommand::Enable { cap } => {
            ctx.state.enables.insert(*cap);
        }
        GlCommand::Disable { cap } => {
            ctx.state.enables.remove(cap);
        }
        GlCommand::BlendFunc { src, dst } => {
            ctx.state.blend_src_rgb = *src;
            ctx.state.blend_dst_rgb = *dst;
            ctx.state.blend_src_alpha = *src;
            ctx.state.blend_dst_alpha = *dst;
        }
        GlCommand::BlendFuncSeparate {
            src_rgb,
            dst_rgb,
            src_alpha,
            dst_alpha,
        } => {
            ctx.state.blend_src_rgb = *src_rgb;
            ctx.state.blend_dst_rgb = *dst_rgb;
            ctx.state.blend_src_alpha = *src_alpha;
            ctx.state.blend_dst_alpha = *dst_alpha;
        }
        GlCommand::BlendEquation { mode } => {
            ctx.state.blend_equation_rgb = *mode;
            ctx.state.blend_equation_alpha = *mode;
        }
        GlCommand::BlendEquationSeparate {
            mode_rgb,
            mode_alpha,
        } => {
            ctx.state.blend_equation_rgb = *mode_rgb;
            ctx.state.blend_equation_alpha = *mode_alpha;
        }
        GlCommand::BlendColor { r, g, b, a } => ctx.state.blend_color = [*r, *g, *b, *a],
        GlCommand::DepthFunc { func } => ctx.state.depth_func = *func,
        GlCommand::DepthMask { flag } => ctx.state.depth_mask = *flag,
        GlCommand::DepthRange { near, far } => ctx.state.depth_range = [*near, *far],
        GlCommand::CullFace { mode } => ctx.state.cull_face = *mode,
        GlCommand::FrontFace { mode } => ctx.state.front_face = *mode,
        GlCommand::StencilFunc {
            func,
            reference,
            mask,
        } => ctx.state.stencil_func = (*func, *reference, *mask),
        GlCommand::StencilOp { fail, zfail, zpass } => {
            ctx.state.stencil_op = (*fail, *zfail, *zpass)
        }
        GlCommand::StencilMask { mask } => ctx.state.stencil_mask = *mask,
        GlCommand::ColorMask { r, g, b, a } => ctx.state.color_mask = [*r, *g, *b, *a],
        GlCommand::PolygonOffset { factor, units } => ctx.state.polygon_offset = [*factor, *units],
        GlCommand::LineWidth { width } => ctx.state.line_width = *width,
        _ => {}
    }
}

#[cfg(feature = "webgl-glow")]
impl GlBackend for GlowBackend {
    fn target(&self) -> GlTarget {
        self.target
    }

    fn create_surface(
        &mut self,
        ctx: &mut BackendCtx,
        width: u32,
        height: u32,
        old: Option<Surface>,
    ) -> Result<Surface, String> {
        use glow::HasContext as _;
        if let Some(old) = old {
            self.destroy_surface(ctx, old);
        }
        let gl = &self.gl;
        // SAFETY: objetos novos, tamanhos já limitados pelo validador;
        // bindings restaurados p/ None no fim.
        unsafe {
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            let internal = if self.target == GlTarget::Gles200 {
                glow::RGBA as i32
            } else {
                glow::RGBA8 as i32
            };
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                internal,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            let depth = gl.create_renderbuffer()?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
            let depth_format = if self.target == GlTarget::Gles200 {
                0x8D48 // DEPTH24_STENCIL8 (OES)
            } else {
                glow::DEPTH24_STENCIL8
            };
            gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                depth_format,
                width as i32,
                height as i32,
            );
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth),
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                gl.delete_renderbuffer(depth);
                gl.delete_texture(texture);
                return Err(format!("FBO incompleto: {status:#x}"));
            }
            let color_handle = ctx.alloc_handle();
            let fbo_handle = ctx.alloc_handle();
            let depth_handle = ctx.alloc_handle();
            self.textures.insert(color_handle, texture);
            self.framebuffers.insert(fbo_handle, fbo);
            self.renderbuffers.insert(depth_handle, depth);
            Ok(Surface {
                width,
                height,
                color_texture: color_handle,
                framebuffer: fbo_handle,
                version: 0,
            })
        }
    }

    fn destroy_surface(&mut self, _ctx: &mut BackendCtx, surface: Surface) {
        use glow::HasContext as _;
        // SAFETY: handles criados por create_surface; delete de
        // objeto inexistente é no-op no GL.
        unsafe {
            if let Some(fbo) = self.framebuffers.remove(&surface.framebuffer) {
                self.gl.delete_framebuffer(fbo);
            }
            if let Some(tex) = self.textures.remove(&surface.color_texture) {
                self.gl.delete_texture(tex);
            }
        }
    }

    fn begin_frame(&mut self, ctx: &mut BackendCtx, surface: &Surface) {
        use glow::HasContext as _;
        let gl = self.gl.clone();
        let gl = &gl;
        // SAFETY: salva estado do host e reaplica o estado do JS
        // rastreado (bindings/estado persistem entre lotes).
        unsafe {
            let mut viewport = [0i32; 4];
            let mut scissor = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
            self.saved = Some(SavedGlState {
                viewport,
                scissor,
                blend: gl.is_enabled(glow::BLEND),
                depth_test: gl.is_enabled(glow::DEPTH_TEST),
                cull_face: gl.is_enabled(glow::CULL_FACE),
                scissor_test: gl.is_enabled(glow::SCISSOR_TEST),
                stencil_test: gl.is_enabled(glow::STENCIL_TEST),
            });
            if self.default_vao.is_none() && self.target != GlTarget::Gles200 {
                self.default_vao = gl.create_vertex_array().ok();
            }
            let fbo = self.framebuffers.get(&surface.framebuffer).copied();
            self.surface_fbo = fbo;
            // Framebuffers (draw/read; None = superfície do canvas).
            if self.target == GlTarget::Gles200 {
                gl.bind_framebuffer(
                    glow::FRAMEBUFFER,
                    self.framebuffer_of(ctx, ctx.bound_draw_framebuffer),
                );
            } else {
                gl.bind_framebuffer(
                    glow::DRAW_FRAMEBUFFER,
                    self.framebuffer_of(ctx, ctx.bound_draw_framebuffer),
                );
                gl.bind_framebuffer(
                    glow::READ_FRAMEBUFFER,
                    self.framebuffer_of(ctx, ctx.bound_read_framebuffer),
                );
                if let Some(buffers) = ctx.draw_buffers_by_fb.get(&ctx.bound_draw_framebuffer) {
                    // BACK/FRONT do canvas = COLOR_ATTACHMENT0 do FBO.
                    let translated: Vec<u32> = buffers
                        .iter()
                        .map(|b| {
                            if matches!(*b, gl::BACK | gl::FRONT) {
                                gl::COLOR_ATTACHMENT0
                            } else {
                                *b
                            }
                        })
                        .collect();
                    gl.draw_buffers(&translated);
                }
                if let Some(src) = ctx.read_buffer_by_fb.get(&ctx.bound_read_framebuffer) {
                    gl.read_buffer(if matches!(*src, gl::BACK | gl::FRONT) {
                        gl::COLOR_ATTACHMENT0
                    } else {
                        *src
                    });
                }
            }
            // VAO + programa.
            if self.target != GlTarget::Gles200 {
                let vao = match ctx.bound_vertex_array {
                    Some(id) => ctx
                        .vertex_arrays
                        .get(&id)
                        .and_then(|h| self.vertex_arrays.get(h))
                        .copied()
                        .or(self.default_vao),
                    None => self.default_vao,
                };
                gl.bind_vertex_array(vao);
            }
            let program = ctx
                .current_program
                .and_then(|id| ctx.programs.get(&id))
                .and_then(|h| self.programs.get(h))
                .copied();
            gl.use_program(program);
            // Buffers genéricos + indexados (uniform/TF).
            for (target, id) in ctx.bound_buffers.iter() {
                if *target == gl::ELEMENT_ARRAY_BUFFER {
                    continue; // estado do VAO
                }
                gl.bind_buffer(*target, self.buffer_of(ctx, *id));
            }
            if self.target != GlTarget::Gles200 {
                for ((target, index), binding) in ctx.bound_buffer_indexed.iter() {
                    match binding {
                        Some((id, offset, size)) => {
                            let buffer = self.buffer_of(ctx, Some(*id));
                            if *size < 0 {
                                gl.bind_buffer_base(*target, *index, buffer);
                            } else {
                                gl.bind_buffer_range(
                                    *target,
                                    *index,
                                    buffer,
                                    *offset as i32,
                                    *size as i32,
                                );
                            }
                        }
                        None => gl.bind_buffer_base(*target, *index, None),
                    }
                }
            }
            // Texturas + samplers por unidade.
            for unit in 0..MAX_TEXTURE_UNITS {
                let texture = ctx.bound_textures[unit as usize];
                let sampler = ctx.bound_samplers[unit as usize];
                if texture.is_none() && sampler.is_none() {
                    continue;
                }
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(
                    ctx.bound_texture_targets[unit as usize],
                    self.texture_of(ctx, texture),
                );
                if self.target != GlTarget::Gles200 {
                    let sampler_obj = sampler
                        .and_then(|id| ctx.samplers.get(&id))
                        .and_then(|h| self.samplers.get(h))
                        .copied();
                    gl.bind_sampler(unit, sampler_obj);
                }
            }
            gl.active_texture(glow::TEXTURE0 + ctx.active_unit);
            // Renderbuffer.
            let rb = ctx
                .bound_renderbuffer
                .and_then(|id| ctx.renderbuffers.get(&id))
                .and_then(|h| self.renderbuffers.get(h))
                .copied();
            gl.bind_renderbuffer(glow::RENDERBUFFER, rb);
            // Transform feedback: religa e retoma se estava ativo
            // (end_frame pausa p/ poder desvincular).
            if self.target != GlTarget::Gles200 {
                let tf = ctx
                    .bound_transform_feedback
                    .and_then(|id| ctx.transform_feedbacks.get(&id))
                    .and_then(|h| self.transform_feedbacks.get(h))
                    .copied();
                gl.bind_transform_feedback(glow::TRANSFORM_FEEDBACK, tf);
                if let Some((_, paused)) = ctx.tf_active {
                    if !paused {
                        gl.resume_transform_feedback();
                    }
                }
            }
            // Queries ativas: coleta o segmento anterior e retoma
            // (end_frame encerrou p/ não contar draws do host).
            if self.target != GlTarget::Gles200 {
                let active: Vec<(u32, u32)> =
                    ctx.active_queries.iter().map(|(t, id)| (*t, *id)).collect();
                for (target, id) in active {
                    let timer = target == gl::TIME_ELAPSED_EXT;
                    if timer && !self.timer_supported {
                        continue;
                    }
                    if self.query_started.contains(&id) {
                        continue;
                    }
                    self.collect_query_segment(ctx, id, true);
                    if let Some(query) = ctx
                        .queries
                        .get(&id)
                        .and_then(|h| self.queries.get(h))
                        .copied()
                    {
                        gl.begin_query(target, query);
                        self.query_started.insert(id);
                    }
                }
            }
            // Estado fixo do JS.
            let state = &ctx.state;
            let viewport =
                state
                    .viewport
                    .unwrap_or([0, 0, surface.width as i32, surface.height as i32]);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            if let Some(scissor) = state.scissor {
                gl.scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
            }
            for cap in ALL_CAPS {
                if self.target == GlTarget::Gles200 && matches!(cap, 0x8DB9 | 0x8C89) {
                    continue;
                }
                if state.enables.contains(&cap) {
                    gl.enable(cap);
                } else {
                    gl.disable(cap);
                }
            }
            gl.clear_color(
                state.clear_color[0],
                state.clear_color[1],
                state.clear_color[2],
                state.clear_color[3],
            );
            gl.clear_depth_f32(state.clear_depth);
            gl.clear_stencil(state.clear_stencil);
            gl.blend_func_separate(
                state.blend_src_rgb,
                state.blend_dst_rgb,
                state.blend_src_alpha,
                state.blend_dst_alpha,
            );
            gl.blend_equation_separate(state.blend_equation_rgb, state.blend_equation_alpha);
            gl.blend_color(
                state.blend_color[0],
                state.blend_color[1],
                state.blend_color[2],
                state.blend_color[3],
            );
            gl.depth_func(state.depth_func);
            gl.depth_mask(state.depth_mask);
            gl.depth_range_f32(state.depth_range[0], state.depth_range[1]);
            gl.cull_face(state.cull_face);
            gl.front_face(state.front_face);
            gl.stencil_func(
                state.stencil_func.0,
                state.stencil_func.1,
                state.stencil_func.2,
            );
            gl.stencil_op(state.stencil_op.0, state.stencil_op.1, state.stencil_op.2);
            gl.stencil_mask(state.stencil_mask);
            gl.color_mask(
                state.color_mask[0],
                state.color_mask[1],
                state.color_mask[2],
                state.color_mask[3],
            );
            gl.polygon_offset(state.polygon_offset[0], state.polygon_offset[1]);
            gl.line_width(state.line_width);
        }
    }

    fn end_frame(&mut self, ctx: &mut BackendCtx, _surface: &Surface) {
        use glow::HasContext as _;
        let gl = &self.gl;
        // SAFETY: pausa TF ativo, desvincula tudo do JS e restaura
        // o estado do host salvo em begin_frame.
        unsafe {
            if self.target != GlTarget::Gles200 {
                let active: Vec<(u32, u32)> =
                    ctx.active_queries.iter().map(|(t, id)| (*t, *id)).collect();
                for (target, id) in active {
                    if self.query_started.remove(&id) {
                        gl.end_query(target);
                    }
                }
                if let Some((_, paused)) = ctx.tf_active {
                    if !paused {
                        gl.pause_transform_feedback();
                    }
                }
                gl.bind_transform_feedback(glow::TRANSFORM_FEEDBACK, None);
                for unit in 0..MAX_TEXTURE_UNITS {
                    if ctx.bound_samplers[unit as usize].is_some() {
                        gl.bind_sampler(unit, None);
                    }
                }
                gl.disable(glow::RASTERIZER_DISCARD);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if self.target != GlTarget::Gles200 {
                gl.draw_buffers(&[glow::BACK]);
                gl.read_buffer(glow::BACK);
            }
            gl.use_program(None);
            if self.target != GlTarget::Gles200 {
                gl.bind_vertex_array(None);
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
            if self.target != GlTarget::Gles200 {
                for target in [
                    gl::COPY_READ_BUFFER,
                    gl::COPY_WRITE_BUFFER,
                    gl::TRANSFORM_FEEDBACK_BUFFER,
                    gl::UNIFORM_BUFFER,
                    gl::PIXEL_PACK_BUFFER,
                    gl::PIXEL_UNPACK_BUFFER,
                ] {
                    gl.bind_buffer(target, None);
                }
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.disable(0x0BD0); // DITHER
            gl.disable(0x8037); // POLYGON_OFFSET_FILL
            gl.disable(0x80A0); // SAMPLE_ALPHA_TO_COVERAGE
            gl.disable(0x80A8); // SAMPLE_COVERAGE
            if let Some(saved) = self.saved.take() {
                gl.viewport(
                    saved.viewport[0],
                    saved.viewport[1],
                    saved.viewport[2],
                    saved.viewport[3],
                );
                gl.scissor(
                    saved.scissor[0],
                    saved.scissor[1],
                    saved.scissor[2],
                    saved.scissor[3],
                );
                let set = |cap: u32, on: bool| {
                    if on {
                        gl.enable(cap);
                    } else {
                        gl.disable(cap);
                    }
                };
                set(glow::BLEND, saved.blend);
                set(glow::DEPTH_TEST, saved.depth_test);
                set(glow::CULL_FACE, saved.cull_face);
                set(glow::SCISSOR_TEST, saved.scissor_test);
                set(glow::STENCIL_TEST, saved.stencil_test);
            }
        }
        self.surface_fbo = None;
    }

    fn read_pixels(
        &mut self,
        _ctx: &mut BackendCtx,
        surface: &Surface,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        use glow::HasContext as _;
        let gl = &self.gl;
        let fbo = self
            .framebuffers
            .get(&surface.framebuffer)
            .copied()
            .ok_or("sem FBO")?;
        let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
        // SAFETY: buffer dimensionado p/ w*h*4 RGBA/UNSIGNED_BYTE.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.read_pixels(
                x,
                y,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        // GL lê de baixo p/ cima; WebGL readPixels também — sem flip.
        Ok(pixels)
    }

    fn read_pixels_request(
        &mut self,
        ctx: &mut BackendCtx,
        surface: &Surface,
        request: &ReadPixelsRequest,
    ) -> Result<Vec<u8>, String> {
        use glow::HasContext as _;
        let gl = &self.gl;
        let surface_fbo = self
            .framebuffers
            .get(&surface.framebuffer)
            .copied()
            .ok_or("sem FBO")?;
        let saved_surface = self.surface_fbo;
        self.surface_fbo = Some(surface_fbo);
        let read_fbo = self.framebuffer_of(ctx, ctx.bound_read_framebuffer);
        let mut pixels = vec![0u8; request.byte_len()];
        // SAFETY: buffer dimensionado p/ format/type do pedido
        // (validado); read FBO/read buffer reaplicados e o binding
        // restaurado p/ None no fim.
        unsafe {
            if self.target == GlTarget::Gles200 {
                gl.bind_framebuffer(glow::FRAMEBUFFER, read_fbo);
            } else {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, read_fbo);
            }
            if self.target != GlTarget::Gles200 {
                if let Some(src) = ctx.read_buffer_by_fb.get(&ctx.bound_read_framebuffer) {
                    gl.read_buffer(*src);
                }
            }
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            match request.offset {
                Some(offset) => {
                    // Destino PBO: liga o pack buffer rastreado.
                    let pack = ctx
                        .bound_buffers
                        .get(&gl::PIXEL_PACK_BUFFER)
                        .copied()
                        .flatten();
                    gl.bind_buffer(gl::PIXEL_PACK_BUFFER, self.buffer_of(ctx, pack));
                    gl.read_pixels(
                        request.x,
                        request.y,
                        request.width as i32,
                        request.height as i32,
                        request.format,
                        request.ty,
                        glow::PixelPackData::BufferOffset(offset as u32),
                    );
                    gl.bind_buffer(gl::PIXEL_PACK_BUFFER, None);
                }
                None => {
                    gl.read_pixels(
                        request.x,
                        request.y,
                        request.width as i32,
                        request.height as i32,
                        request.format,
                        request.ty,
                        glow::PixelPackData::Slice(Some(&mut pixels)),
                    );
                }
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if self.target != GlTarget::Gles200 {
                gl.read_buffer(glow::BACK);
            }
        }
        self.surface_fbo = saved_surface;
        Ok(pixels)
    }

    fn get_buffer_sub_data(
        &mut self,
        ctx: &mut BackendCtx,
        target: u32,
        offset: i64,
        size: usize,
    ) -> Result<Vec<u8>, String> {
        use glow::HasContext as _;
        if self.target == GlTarget::Gles200 {
            return Err("getBufferSubData exige GLES3/desktop".to_string());
        }
        let gl = &self.gl;
        let bound = ctx.bound_buffers.get(&target).copied().flatten();
        let mut data = vec![0u8; size];
        // SAFETY: faixa validada contra o tamanho rastreado.
        unsafe {
            gl.bind_buffer(target, self.buffer_of(ctx, bound));
            gl.get_buffer_sub_data(target, offset as i32, &mut data);
            gl.bind_buffer(target, None);
        }
        Ok(data)
    }

    fn query_result(&mut self, ctx: &mut BackendCtx, query_id: u32) -> Option<(bool, u64)> {
        // Query desconhecida: host recusa (caminho assíncrono).
        ctx.queries
            .get(&query_id)
            .and_then(|h| self.queries.get(h))
            .copied()?;
        let target = self.query_targets.get(&query_id).copied().unwrap_or(0);
        if matches!(target, gl::TIME_ELAPSED_EXT | gl::TIMESTAMP_EXT) && !self.timer_supported {
            return Some((false, 0));
        }
        // O poll_results do próprio replay síncrono pode já ter
        // coletado o resultado p/ a fila assíncrona: o poll
        // síncrono do JS consome daí (sem entrega duplicada).
        if let Some(pos) = ctx
            .results
            .query_results
            .iter()
            .position(|(id, _, _)| *id == query_id)
        {
            let (_, available, result) = ctx.results.query_results.remove(pos);
            self.last_query_results
                .insert(query_id, (available, result));
            return Some((available, result));
        }
        // Query ainda ativa no JS (sem endQuery): resultado não
        // está disponível, igual ao navegador — mesmo que um
        // segmento de replay já tenha encerrado por baixo.
        if !self.pending_queries.contains(&query_id) {
            // Já coletado antes (poll síncrono repetido ou
            // entrega assíncrona): mesmo valor de novo.
            if let Some(last) = self.last_query_results.get(&query_id) {
                return Some(*last);
            }
            return Some((false, 0));
        }
        // Coleta o segmento encerrado p/ o acumulador (mesma
        // contabilidade do poll_results, sem contar duas vezes:
        // quem coleta tira da fila de pendentes).
        if !self.collect_query_segment(ctx, query_id, false) {
            return Some((false, 0));
        }
        self.pending_queries.retain(|id| *id != query_id);
        let result = self.query_accum.remove(&query_id).unwrap_or(0);
        self.last_query_results.insert(query_id, (true, result));
        Some((true, result))
    }

    fn client_wait_sync(
        &mut self,
        ctx: &mut BackendCtx,
        sync_id: u32,
        flags: u32,
        timeout_ns: u64,
    ) -> Option<u32> {
        use glow::HasContext as _;
        let fence = ctx
            .syncs
            .get(&sync_id)
            .and_then(|h| self.syncs.get(h))
            .copied()?;
        // SAFETY: fence própria; timeout limitado pelo chamador.
        let status = unsafe {
            self.gl
                .client_wait_sync(fence, flags, timeout_ns.min(i32::MAX as u64) as i32)
        };
        Some(status)
    }

    fn poll_results(&mut self, ctx: &mut BackendCtx) {
        if self.pending_queries.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_queries);
        for id in pending {
            let target = self.query_targets.get(&id).copied().unwrap_or(0);
            if matches!(target, gl::TIME_ELAPSED_EXT | gl::TIMESTAMP_EXT) && !self.timer_supported {
                ctx.results.query_results.push((id, false, 0));
                continue;
            }
            if self.collect_query_segment(ctx, id, false) {
                let result = self.query_accum.remove(&id).unwrap_or(0);
                self.last_query_results.insert(id, (true, result));
                ctx.results.query_results.push((id, true, result));
            } else {
                self.pending_queries.push(id);
            }
        }
    }

    fn exec(&mut self, ctx: &mut BackendCtx, cmd: &GlCommand) -> Result<(), String> {
        use glow::HasContext as _;
        let ending_query = match cmd {
            GlCommand::EndQuery { target } => ctx.active_queries.get(target).copied(),
            _ => None,
        };
        track_command(ctx, cmd);
        let gl = self.gl.clone();
        // SAFETY: comandos validados (enums/ranges/tetos) pelo
        // GlValidator antes de entrar na fila; handles resolvidos
        // dos mapas próprios, ausência = comando ignorado.
        unsafe {
            match cmd {
                GlCommand::CreateBuffer { id } => {
                    let handle = ctx.alloc_handle();
                    self.buffers.insert(handle, gl.create_buffer()?);
                    ctx.buffers.insert(*id, handle);
                }
                GlCommand::DeleteBuffer { id } => {
                    if let Some(handle) = ctx.buffers.remove(id) {
                        if let Some(buffer) = self.buffers.remove(&handle) {
                            gl.delete_buffer(buffer);
                        }
                    }
                }
                GlCommand::BindBuffer { target, id } => {
                    let buffer = id
                        .and_then(|id| ctx.buffers.get(&id))
                        .and_then(|h| self.buffers.get(h))
                        .copied();
                    gl.bind_buffer(*target, buffer);
                }
                GlCommand::BufferData {
                    target,
                    usage,
                    data,
                } => {
                    gl.buffer_data_u8_slice(*target, data, *usage);
                }
                GlCommand::BufferDataSize {
                    target,
                    usage,
                    size,
                } => {
                    let zeros = vec![0u8; *size];
                    gl.buffer_data_u8_slice(*target, &zeros, *usage);
                }
                GlCommand::BufferSubData {
                    target,
                    offset,
                    data,
                } => {
                    gl.buffer_sub_data_u8_slice(*target, *offset as i32, data);
                }
                GlCommand::CreateTexture { id } => {
                    let handle = ctx.alloc_handle();
                    self.textures.insert(handle, gl.create_texture()?);
                    ctx.textures.insert(*id, handle);
                }
                GlCommand::DeleteTexture { id } => {
                    if let Some(handle) = ctx.textures.remove(id) {
                        if let Some(texture) = self.textures.remove(&handle) {
                            gl.delete_texture(texture);
                        }
                    }
                }
                GlCommand::BindTexture { target, id } => {
                    let texture = id
                        .and_then(|id| ctx.textures.get(&id))
                        .and_then(|h| self.textures.get(h))
                        .copied();
                    gl.bind_texture(*target, texture);
                }
                GlCommand::ActiveTexture { unit } => {
                    ctx.active_unit = *unit;
                    gl.active_texture(glow::TEXTURE0 + unit);
                }
                GlCommand::TexImage2D {
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    format,
                    ty,
                    data,
                    src_offset,
                } => {
                    let (internal, upload_format, swizzle) =
                        map_tex_format(*internal_format, *format, self.target);
                    let prepared = data
                        .as_ref()
                        .map(|d| prepare_pixels(d, *width, *height, *format, *ty, ctx));
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    let unpack = match src_offset {
                        Some(offset) => glow::PixelUnpackData::BufferOffset(*offset as u32),
                        None => glow::PixelUnpackData::Slice(prepared.as_deref()),
                    };
                    gl.tex_image_2d(
                        *target,
                        *level,
                        internal,
                        *width as i32,
                        *height as i32,
                        0,
                        upload_format,
                        *ty,
                        unpack,
                    );
                    if let Some(swizzle) = swizzle {
                        for (i, value) in swizzle.iter().enumerate() {
                            gl.tex_parameter_i32(
                                *target,
                                glow::TEXTURE_SWIZZLE_R + i as u32,
                                *value as i32,
                            );
                        }
                    }
                }
                GlCommand::TexSubImage2D {
                    target,
                    level,
                    x,
                    y,
                    width,
                    height,
                    format,
                    ty,
                    data,
                    src_offset,
                } => {
                    let (_, upload_format, _) = map_tex_format(*format, *format, self.target);
                    let prepared = prepare_pixels(data, *width, *height, *format, *ty, ctx);
                    // Flip Y em subimagem inverte também o y (aproximação
                    // declarada: o shim manda y já no espaço GL).
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    let unpack = match src_offset {
                        Some(offset) => glow::PixelUnpackData::BufferOffset(*offset as u32),
                        None => glow::PixelUnpackData::Slice(Some(&prepared)),
                    };
                    gl.tex_sub_image_2d(
                        *target,
                        *level,
                        *x,
                        *y,
                        *width as i32,
                        *height as i32,
                        upload_format,
                        *ty,
                        unpack,
                    );
                }
                GlCommand::TexSubImageNode {
                    target,
                    level,
                    x,
                    y,
                    node,
                    width,
                    height,
                    ..
                } => {
                    if let Some((w, h, data)) = ctx.images.get(node).cloned() {
                        let prepared =
                            prepare_pixels(&data, w, h, gl::RGBA, gl::UNSIGNED_BYTE, ctx);
                        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                        gl.tex_sub_image_2d(
                            *target,
                            *level,
                            *x,
                            *y,
                            (*width).min(w) as i32,
                            (*height).min(h) as i32,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(&prepared)),
                        );
                    }
                }
                GlCommand::TexImageNode {
                    target,
                    level,
                    internal_format,
                    node,
                    width,
                    height,
                    ..
                } => {
                    let image = ctx.images.get(node).cloned();
                    let (w, h, data) = match image {
                        Some((w, h, data)) => (w, h, Some(data)),
                        // Fonte ainda sem frame (ex.: <video> antes
                        // do loadedmetadata, 0x0 declarado): textura
                        // zerada 1x1 em vez de tex_image_2d 0x0.
                        None => ((*width).max(1), (*height).max(1), None),
                    };
                    let (internal, upload_format, _) =
                        map_tex_format(*internal_format, gl::RGBA, self.target);
                    let prepared = data
                        .as_ref()
                        .map(|d| prepare_pixels(d, w, h, gl::RGBA, gl::UNSIGNED_BYTE, ctx));
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                    gl.tex_image_2d(
                        *target,
                        *level,
                        internal,
                        w as i32,
                        h as i32,
                        0,
                        upload_format,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(prepared.as_deref()),
                    );
                }
                GlCommand::TexStorage2D {
                    target,
                    levels,
                    internal_format,
                    width,
                    height,
                } => {
                    gl.tex_storage_2d(
                        *target,
                        *levels,
                        *internal_format,
                        *width as i32,
                        *height as i32,
                    );
                }
                GlCommand::TexParameteri {
                    target,
                    pname,
                    param,
                } => {
                    gl.tex_parameter_i32(*target, *pname, *param);
                }
                GlCommand::GenerateMipmap { target } => gl.generate_mipmap(*target),
                GlCommand::CreateShader { id, shader_type } => {
                    let handle = ctx.alloc_handle();
                    self.shaders.insert(handle, gl.create_shader(*shader_type)?);
                    ctx.shaders.insert(*id, handle);
                    ctx.shader_types.insert(*id, *shader_type);
                }
                GlCommand::DeleteShader { id } => {
                    if let Some(handle) = ctx.shaders.remove(id) {
                        if let Some(shader) = self.shaders.remove(&handle) {
                            gl.delete_shader(shader);
                        }
                        self.shader_sources.remove(&handle);
                    }
                }
                GlCommand::ShaderSource { id, source } => {
                    if let Some(handle) = ctx.shaders.get(id).copied() {
                        let stage = if ctx.shader_types.get(id) == Some(&gl::VERTEX_SHADER) {
                            ShaderStage::Vertex
                        } else {
                            ShaderStage::Fragment
                        };
                        self.shader_sources
                            .insert(handle, translate_shader(source, stage, self.target));
                    }
                }
                GlCommand::CompileShader { id } => {
                    if let Some(handle) = ctx.shaders.get(id).copied() {
                        if let (Some(shader), Some(source)) = (
                            self.shaders.get(&handle).copied(),
                            self.shader_sources.get(&handle).cloned(),
                        ) {
                            gl.shader_source(shader, &source);
                            gl.compile_shader(shader);
                            let log = gl.get_shader_info_log(shader);
                            self.shader_logs.insert(*id, log);
                        }
                    }
                }
                GlCommand::CreateProgram { id } => {
                    let handle = ctx.alloc_handle();
                    self.programs.insert(handle, gl.create_program()?);
                    ctx.programs.insert(*id, handle);
                }
                GlCommand::DeleteProgram { id } => {
                    if let Some(handle) = ctx.programs.remove(id) {
                        if let Some(program) = self.programs.remove(&handle) {
                            gl.delete_program(program);
                        }
                        self.uniform_locations.retain(|(p, _), _| *p != handle);
                    }
                }
                GlCommand::AttachShader { program, shader } => {
                    if let (Some(p), Some(s)) = (
                        ctx.programs
                            .get(program)
                            .and_then(|h| self.programs.get(h))
                            .copied(),
                        ctx.shaders
                            .get(shader)
                            .and_then(|h| self.shaders.get(h))
                            .copied(),
                    ) {
                        gl.attach_shader(p, s);
                    }
                }
                GlCommand::DetachShader { program, shader } => {
                    if let (Some(p), Some(s)) = (
                        ctx.programs
                            .get(program)
                            .and_then(|h| self.programs.get(h))
                            .copied(),
                        ctx.shaders
                            .get(shader)
                            .and_then(|h| self.shaders.get(h))
                            .copied(),
                    ) {
                        gl.detach_shader(p, s);
                    }
                }
                GlCommand::BindAttribLocation {
                    program,
                    index,
                    name,
                } => {
                    if let Some(p) = ctx
                        .programs
                        .get(program)
                        .and_then(|h| self.programs.get(h))
                        .copied()
                    {
                        gl.bind_attrib_location(p, *index, name);
                    }
                }
                GlCommand::LinkProgram { id } => {
                    if let Some(handle) = ctx.programs.get(id).copied() {
                        if let Some(program) = self.programs.get(&handle).copied() {
                            gl.link_program(program);
                            let log = gl.get_program_info_log(program);
                            self.program_logs.insert(*id, log);
                            self.uniform_locations.retain(|(p, _), _| *p != handle);
                        }
                    }
                }
                GlCommand::UseProgram { id } => {
                    ctx.current_program = *id;
                    let program = id
                        .and_then(|id| ctx.programs.get(&id))
                        .and_then(|h| self.programs.get(h))
                        .copied();
                    gl.use_program(program);
                }
                GlCommand::Uniform {
                    program,
                    name,
                    value,
                } => {
                    let Some(handle) = ctx.programs.get(program).copied() else {
                        return Ok(());
                    };
                    let Some(program_obj) = self.programs.get(&handle).copied() else {
                        return Ok(());
                    };
                    let key = (handle, name.clone());
                    if !self.uniform_locations.contains_key(&key) {
                        let location = gl.get_uniform_location(program_obj, name);
                        self.uniform_locations.insert(key.clone(), location);
                    }
                    let location = self.uniform_locations.get(&key).and_then(|l| l.as_ref());
                    match value {
                        UniformValue::Floats(v) => match v.len() {
                            1 => gl.uniform_1_f32_slice(location, v),
                            2 => gl.uniform_2_f32_slice(location, v),
                            3 => gl.uniform_3_f32_slice(location, v),
                            4 => gl.uniform_4_f32_slice(location, v),
                            _ => gl.uniform_1_f32_slice(location, v),
                        },
                        UniformValue::Ints(v) => match v.len() {
                            1 => gl.uniform_1_i32_slice(location, v),
                            2 => gl.uniform_2_i32_slice(location, v),
                            3 => gl.uniform_3_i32_slice(location, v),
                            4 => gl.uniform_4_i32_slice(location, v),
                            _ => gl.uniform_1_i32_slice(location, v),
                        },
                        UniformValue::Uints(v) => match v.len() {
                            1 => gl.uniform_1_u32_slice(location, v),
                            2 => gl.uniform_2_u32_slice(location, v),
                            3 => gl.uniform_3_u32_slice(location, v),
                            4 => gl.uniform_4_u32_slice(location, v),
                            _ => gl.uniform_1_u32_slice(location, v),
                        },
                        UniformValue::Matrix {
                            transpose,
                            shape,
                            values,
                        } => match shape {
                            (2, 2) => gl.uniform_matrix_2_f32_slice(location, *transpose, values),
                            (3, 3) => gl.uniform_matrix_3_f32_slice(location, *transpose, values),
                            (4, 4) => gl.uniform_matrix_4_f32_slice(location, *transpose, values),
                            (2, 3) => gl.uniform_matrix_2x3_f32_slice(location, *transpose, values),
                            (3, 2) => gl.uniform_matrix_3x2_f32_slice(location, *transpose, values),
                            (2, 4) => gl.uniform_matrix_2x4_f32_slice(location, *transpose, values),
                            (4, 2) => gl.uniform_matrix_4x2_f32_slice(location, *transpose, values),
                            (3, 4) => gl.uniform_matrix_3x4_f32_slice(location, *transpose, values),
                            (4, 3) => gl.uniform_matrix_4x3_f32_slice(location, *transpose, values),
                            _ => {}
                        },
                    }
                }
                GlCommand::VertexAttribPointer {
                    index,
                    size,
                    ty,
                    normalized,
                    stride,
                    offset,
                } => {
                    gl.vertex_attrib_pointer_f32(
                        *index,
                        *size,
                        *ty,
                        *normalized,
                        *stride,
                        *offset as i32,
                    );
                }
                GlCommand::EnableVertexAttribArray { index } => {
                    gl.enable_vertex_attrib_array(*index)
                }
                GlCommand::DisableVertexAttribArray { index } => {
                    gl.disable_vertex_attrib_array(*index)
                }
                GlCommand::VertexAttribDivisor { index, divisor } => {
                    if self.target != GlTarget::Gles200 {
                        gl.vertex_attrib_divisor(*index, *divisor);
                    }
                }
                GlCommand::VertexAttribConst { index, values } => {
                    gl.vertex_attrib_4_f32(*index, values[0], values[1], values[2], values[3]);
                }
                GlCommand::CreateFramebuffer { id } => {
                    let handle = ctx.alloc_handle();
                    self.framebuffers.insert(handle, gl.create_framebuffer()?);
                    ctx.framebuffers.insert(*id, handle);
                }
                GlCommand::DeleteFramebuffer { id } => {
                    if let Some(handle) = ctx.framebuffers.remove(id) {
                        if let Some(fbo) = self.framebuffers.remove(&handle) {
                            gl.delete_framebuffer(fbo);
                        }
                    }
                }
                GlCommand::BindFramebuffer { target, id } => {
                    // null no WebGL = canvas = nosso FBO da superfície.
                    let fbo = match id {
                        None => self.surface_fbo,
                        Some(id) => ctx
                            .framebuffers
                            .get(id)
                            .and_then(|h| self.framebuffers.get(h))
                            .copied(),
                    };
                    gl.bind_framebuffer(*target, fbo);
                }
                GlCommand::FramebufferTexture2D {
                    target,
                    attachment,
                    tex_target,
                    texture,
                    level,
                } => {
                    let texture = texture
                        .and_then(|id| ctx.textures.get(&id))
                        .and_then(|h| self.textures.get(h))
                        .copied();
                    gl.framebuffer_texture_2d(*target, *attachment, *tex_target, texture, *level);
                }
                GlCommand::FramebufferRenderbuffer {
                    target,
                    attachment,
                    renderbuffer,
                } => {
                    let rb = renderbuffer
                        .and_then(|id| ctx.renderbuffers.get(&id))
                        .and_then(|h| self.renderbuffers.get(h))
                        .copied();
                    gl.framebuffer_renderbuffer(*target, *attachment, glow::RENDERBUFFER, rb);
                }
                GlCommand::CreateRenderbuffer { id } => {
                    let handle = ctx.alloc_handle();
                    self.renderbuffers.insert(handle, gl.create_renderbuffer()?);
                    ctx.renderbuffers.insert(*id, handle);
                }
                GlCommand::DeleteRenderbuffer { id } => {
                    if let Some(handle) = ctx.renderbuffers.remove(id) {
                        if let Some(rb) = self.renderbuffers.remove(&handle) {
                            gl.delete_renderbuffer(rb);
                        }
                    }
                }
                GlCommand::BindRenderbuffer { id } => {
                    let rb = id
                        .and_then(|id| ctx.renderbuffers.get(&id))
                        .and_then(|h| self.renderbuffers.get(h))
                        .copied();
                    gl.bind_renderbuffer(glow::RENDERBUFFER, rb);
                }
                GlCommand::RenderbufferStorage {
                    internal_format,
                    width,
                    height,
                } => {
                    gl.renderbuffer_storage(
                        glow::RENDERBUFFER,
                        *internal_format,
                        *width as i32,
                        *height as i32,
                    );
                }
                GlCommand::CreateVertexArray { id } => {
                    if self.target != GlTarget::Gles200 {
                        let handle = ctx.alloc_handle();
                        self.vertex_arrays.insert(handle, gl.create_vertex_array()?);
                        ctx.vertex_arrays.insert(*id, handle);
                    }
                }
                GlCommand::DeleteVertexArray { id } => {
                    if let Some(handle) = ctx.vertex_arrays.remove(id) {
                        if let Some(vao) = self.vertex_arrays.remove(&handle) {
                            gl.delete_vertex_array(vao);
                        }
                    }
                }
                GlCommand::BindVertexArray { id } => {
                    if self.target != GlTarget::Gles200 {
                        let vao = match id {
                            None => self.default_vao,
                            Some(id) => ctx
                                .vertex_arrays
                                .get(id)
                                .and_then(|h| self.vertex_arrays.get(h))
                                .copied()
                                .or(self.default_vao),
                        };
                        gl.bind_vertex_array(vao);
                    }
                }
                GlCommand::Viewport {
                    x,
                    y,
                    width,
                    height,
                } => gl.viewport(*x, *y, *width, *height),
                GlCommand::Scissor {
                    x,
                    y,
                    width,
                    height,
                } => gl.scissor(*x, *y, *width, *height),
                GlCommand::ClearColor { r, g, b, a } => gl.clear_color(*r, *g, *b, *a),
                GlCommand::ClearDepth { depth } => gl.clear_depth_f32(*depth),
                GlCommand::ClearStencil { s } => gl.clear_stencil(*s),
                GlCommand::Clear { mask } => gl.clear(*mask),
                GlCommand::Enable { cap } => gl.enable(*cap),
                GlCommand::Disable { cap } => gl.disable(*cap),
                GlCommand::BlendFunc { src, dst } => gl.blend_func(*src, *dst),
                GlCommand::BlendFuncSeparate {
                    src_rgb,
                    dst_rgb,
                    src_alpha,
                    dst_alpha,
                } => gl.blend_func_separate(*src_rgb, *dst_rgb, *src_alpha, *dst_alpha),
                GlCommand::BlendEquation { mode } => gl.blend_equation(*mode),
                GlCommand::BlendColor { r, g, b, a } => gl.blend_color(*r, *g, *b, *a),
                GlCommand::DepthFunc { func } => gl.depth_func(*func),
                GlCommand::DepthMask { flag } => gl.depth_mask(*flag),
                GlCommand::DepthRange { near, far } => gl.depth_range_f32(*near, *far),
                GlCommand::CullFace { mode } => gl.cull_face(*mode),
                GlCommand::FrontFace { mode } => gl.front_face(*mode),
                GlCommand::StencilFunc {
                    func,
                    reference,
                    mask,
                } => gl.stencil_func(*func, *reference, *mask),
                GlCommand::StencilOp { fail, zfail, zpass } => gl.stencil_op(*fail, *zfail, *zpass),
                GlCommand::StencilMask { mask } => gl.stencil_mask(*mask),
                GlCommand::ColorMask { r, g, b, a } => gl.color_mask(*r, *g, *b, *a),
                GlCommand::PolygonOffset { factor, units } => gl.polygon_offset(*factor, *units),
                GlCommand::SampleCoverage { value, invert } => {
                    gl.sample_coverage(value.clamp(0.0, 1.0), *invert)
                }
                GlCommand::LineWidth { width } => gl.line_width(*width),
                GlCommand::PixelStorei { pname, param } => match *pname {
                    0x9240 => ctx.unpack_flip_y = *param != 0,
                    0x9241 => ctx.unpack_premultiply = *param != 0,
                    _ => gl.pixel_store_i32(*pname, *param),
                },
                GlCommand::DrawArrays { mode, first, count } => {
                    gl.draw_arrays(*mode, *first as i32, *count as i32)
                }
                GlCommand::DrawElements {
                    mode,
                    count,
                    ty,
                    offset,
                } => gl.draw_elements(*mode, *count as i32, *ty, *offset as i32),
                GlCommand::DrawArraysInstanced {
                    mode,
                    first,
                    count,
                    instances,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.draw_arrays_instanced(
                            *mode,
                            *first as i32,
                            *count as i32,
                            *instances as i32,
                        );
                    }
                }
                GlCommand::DrawElementsInstanced {
                    mode,
                    count,
                    ty,
                    offset,
                    instances,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.draw_elements_instanced(
                            *mode,
                            *count as i32,
                            *ty,
                            *offset as i32,
                            *instances as i32,
                        );
                    }
                }
                GlCommand::ReadPixels {
                    x,
                    y,
                    width,
                    height,
                    format,
                    ty,
                    offset,
                    request,
                } => {
                    // Lê aqui, com o read FBO/estado do momento do
                    // comando; o host devolve pelo request. O caminho
                    // antigo (tuple RGBA) continua disponível.
                    gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                    match offset {
                        Some(offset) => {
                            gl.read_pixels(
                                *x,
                                *y,
                                *width as i32,
                                *height as i32,
                                *format,
                                *ty,
                                glow::PixelPackData::BufferOffset(*offset as u32),
                            );
                        }
                        None => {
                            let mut pixels = vec![0u8; tex_byte_len(*width, *height, *format, *ty)];
                            gl.read_pixels(
                                *x,
                                *y,
                                *width as i32,
                                *height as i32,
                                *format,
                                *ty,
                                glow::PixelPackData::Slice(Some(&mut pixels)),
                            );
                            ctx.results.read_pixels.push((*request, pixels));
                        }
                    }
                }

                // ---- WebGL2 ----
                GlCommand::BindBufferBase { target, index, id } => {
                    if self.target != GlTarget::Gles200 {
                        gl.bind_buffer_base(*target, *index, self.buffer_of(ctx, *id));
                    }
                }
                GlCommand::BindBufferRange {
                    target,
                    index,
                    id,
                    offset,
                    size,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.bind_buffer_range(
                            *target,
                            *index,
                            self.buffer_of(ctx, *id),
                            *offset as i32,
                            *size as i32,
                        );
                    }
                }
                GlCommand::CopyBufferSubData {
                    read_target,
                    write_target,
                    read_offset,
                    write_offset,
                    size,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.copy_buffer_sub_data(
                            *read_target,
                            *write_target,
                            *read_offset as i32,
                            *write_offset as i32,
                            *size as i32,
                        );
                    }
                }
                GlCommand::GetBufferSubData {
                    target,
                    offset,
                    size,
                    request,
                } => {
                    if self.target != GlTarget::Gles200 {
                        let mut data = vec![0u8; *size];
                        gl.get_buffer_sub_data(*target, *offset as i32, &mut data);
                        ctx.results.buffer_data.push((*request, data));
                    }
                }
                GlCommand::DrawBuffers { buffers } => {
                    if self.target != GlTarget::Gles200 {
                        let translated: Vec<u32> = buffers
                            .iter()
                            .map(|b| {
                                if matches!(*b, gl::BACK | gl::FRONT) {
                                    gl::COLOR_ATTACHMENT0
                                } else {
                                    *b
                                }
                            })
                            .collect();
                        gl.draw_buffers(&translated);
                    }
                }
                GlCommand::ReadBuffer { src } => {
                    if self.target != GlTarget::Gles200 {
                        gl.read_buffer(if matches!(*src, gl::BACK | gl::FRONT) {
                            gl::COLOR_ATTACHMENT0
                        } else {
                            *src
                        });
                    }
                }
                GlCommand::ClearBufferFloat {
                    buffer,
                    draw_buffer,
                    values,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.clear_buffer_f32_slice(*buffer, *draw_buffer, values);
                    }
                }
                GlCommand::ClearBufferInt {
                    buffer,
                    draw_buffer,
                    values,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.clear_buffer_i32_slice(*buffer, *draw_buffer, values);
                    }
                }
                GlCommand::ClearBufferUint {
                    buffer,
                    draw_buffer,
                    values,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.clear_buffer_u32_slice(*buffer, *draw_buffer, values);
                    }
                }
                GlCommand::ClearBufferDepthStencil { depth, stencil } => {
                    if self.target != GlTarget::Gles200 {
                        gl.clear_buffer_depth_stencil(glow::DEPTH_STENCIL, 0, *depth, *stencil);
                    }
                }
                GlCommand::BlendEquationSeparate {
                    mode_rgb,
                    mode_alpha,
                } => gl.blend_equation_separate(*mode_rgb, *mode_alpha),
                GlCommand::StencilFuncSeparate {
                    face,
                    func,
                    reference,
                    mask,
                } => gl.stencil_func_separate(*face, *func, *reference, *mask),
                GlCommand::StencilOpSeparate {
                    face,
                    fail,
                    zfail,
                    zpass,
                } => gl.stencil_op_separate(*face, *fail, *zfail, *zpass),
                GlCommand::StencilMaskSeparate { face, mask } => {
                    gl.stencil_mask_separate(*face, *mask)
                }
                GlCommand::FramebufferTextureLayer {
                    target,
                    attachment,
                    texture,
                    level,
                    layer,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.framebuffer_texture_layer(
                            *target,
                            *attachment,
                            self.texture_of(ctx, *texture),
                            *level,
                            *layer,
                        );
                    }
                }
                GlCommand::BlitFramebuffer {
                    src,
                    dst,
                    mask,
                    filter,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.blit_framebuffer(
                            src[0], src[1], src[2], src[3], dst[0], dst[1], dst[2], dst[3], *mask,
                            *filter,
                        );
                    }
                }
                GlCommand::InvalidateFramebuffer {
                    target,
                    attachments,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.invalidate_framebuffer(*target, attachments);
                    }
                }
                GlCommand::InvalidateSubFramebuffer {
                    target,
                    attachments,
                    x,
                    y,
                    width,
                    height,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.invalidate_sub_framebuffer(
                            *target,
                            attachments,
                            *x,
                            *y,
                            *width,
                            *height,
                        );
                    }
                }
                GlCommand::RenderbufferStorageMultisample {
                    samples,
                    internal_format,
                    width,
                    height,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.renderbuffer_storage_multisample(
                            glow::RENDERBUFFER,
                            *samples,
                            *internal_format,
                            *width as i32,
                            *height as i32,
                        );
                    }
                }
                GlCommand::TexImage3D {
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    depth,
                    format,
                    ty,
                    data,
                } => {
                    if self.target != GlTarget::Gles200 {
                        let (internal, upload_format, _) =
                            map_tex_format(*internal_format, *format, self.target);
                        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                        gl.tex_image_3d(
                            *target,
                            *level,
                            internal,
                            *width as i32,
                            *height as i32,
                            *depth as i32,
                            0,
                            upload_format,
                            *ty,
                            glow::PixelUnpackData::Slice(data.as_deref()),
                        );
                    }
                }
                GlCommand::TexSubImage3D {
                    target,
                    level,
                    x,
                    y,
                    z,
                    width,
                    height,
                    depth,
                    format,
                    ty,
                    data,
                } => {
                    if self.target != GlTarget::Gles200 {
                        let (_, upload_format, _) = map_tex_format(*format, *format, self.target);
                        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                        gl.tex_sub_image_3d(
                            *target,
                            *level,
                            *x,
                            *y,
                            *z,
                            *width as i32,
                            *height as i32,
                            *depth as i32,
                            upload_format,
                            *ty,
                            glow::PixelUnpackData::Slice(Some(data)),
                        );
                    }
                }
                GlCommand::TexStorage3D {
                    target,
                    levels,
                    internal_format,
                    width,
                    height,
                    depth,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.tex_storage_3d(
                            *target,
                            *levels,
                            *internal_format,
                            *width as i32,
                            *height as i32,
                            *depth as i32,
                        );
                    }
                }
                GlCommand::CopyTexImage2D {
                    target,
                    level,
                    internal_format,
                    x,
                    y,
                    width,
                    height,
                } => {
                    gl.copy_tex_image_2d(
                        *target,
                        *level,
                        *internal_format,
                        *x,
                        *y,
                        *width as i32,
                        *height as i32,
                        0,
                    );
                }
                GlCommand::CopyTexSubImage2D {
                    target,
                    level,
                    x_offset,
                    y_offset,
                    x,
                    y,
                    width,
                    height,
                } => {
                    gl.copy_tex_sub_image_2d(
                        *target,
                        *level,
                        *x_offset,
                        *y_offset,
                        *x,
                        *y,
                        *width as i32,
                        *height as i32,
                    );
                }
                GlCommand::CopyTexSubImage3D {
                    target,
                    level,
                    x_offset,
                    y_offset,
                    z_offset,
                    x,
                    y,
                    width,
                    height,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.copy_tex_sub_image_3d(
                            *target,
                            *level,
                            *x_offset,
                            *y_offset,
                            *z_offset,
                            *x,
                            *y,
                            *width as i32,
                            *height as i32,
                        );
                    }
                }
                GlCommand::CompressedTexImage2D {
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    data,
                } => {
                    gl.compressed_tex_image_2d(
                        *target,
                        *level,
                        *internal_format as i32,
                        *width as i32,
                        *height as i32,
                        0,
                        data.len() as i32,
                        data,
                    );
                }
                GlCommand::CompressedTexSubImage2D {
                    target,
                    level,
                    x,
                    y,
                    width,
                    height,
                    format,
                    data,
                } => {
                    gl.compressed_tex_sub_image_2d(
                        *target,
                        *level,
                        *x,
                        *y,
                        *width as i32,
                        *height as i32,
                        *format,
                        glow::CompressedPixelUnpackData::Slice(data),
                    );
                }
                GlCommand::TexParameterf {
                    target,
                    pname,
                    param,
                } => gl.tex_parameter_f32(*target, *pname, *param),
                GlCommand::CreateSampler { id } => {
                    if self.target != GlTarget::Gles200 {
                        let handle = ctx.alloc_handle();
                        self.samplers.insert(handle, gl.create_sampler()?);
                        ctx.samplers.insert(*id, handle);
                    }
                }
                GlCommand::DeleteSampler { id } => {
                    if let Some(handle) = ctx.samplers.remove(id) {
                        if let Some(sampler) = self.samplers.remove(&handle) {
                            gl.delete_sampler(sampler);
                        }
                    }
                }
                GlCommand::BindSampler { unit, id } => {
                    if self.target != GlTarget::Gles200 {
                        let sampler = id
                            .and_then(|id| ctx.samplers.get(&id))
                            .and_then(|h| self.samplers.get(h))
                            .copied();
                        gl.bind_sampler(*unit, sampler);
                    }
                }
                GlCommand::SamplerParameteri {
                    sampler,
                    pname,
                    param,
                } => {
                    if let Some(obj) = ctx
                        .samplers
                        .get(sampler)
                        .and_then(|h| self.samplers.get(h))
                        .copied()
                    {
                        gl.sampler_parameter_i32(obj, *pname, *param);
                    }
                }
                GlCommand::SamplerParameterf {
                    sampler,
                    pname,
                    param,
                } => {
                    if let Some(obj) = ctx
                        .samplers
                        .get(sampler)
                        .and_then(|h| self.samplers.get(h))
                        .copied()
                    {
                        gl.sampler_parameter_f32(obj, *pname, *param);
                    }
                }
                GlCommand::CreateQuery { id } => {
                    if self.target != GlTarget::Gles200 {
                        let handle = ctx.alloc_handle();
                        self.queries.insert(handle, gl.create_query()?);
                        ctx.queries.insert(*id, handle);
                    }
                }
                GlCommand::DeleteQuery { id } => {
                    self.query_targets.remove(id);
                    self.query_accum.remove(id);
                    self.last_query_results.remove(id);
                    self.query_started.remove(id);
                    self.pending_queries.retain(|q| q != id);
                    if let Some(handle) = ctx.queries.remove(id) {
                        if let Some(query) = self.queries.remove(&handle) {
                            gl.delete_query(query);
                        }
                    }
                }
                GlCommand::BeginQuery { target, id } => {
                    if self.target != GlTarget::Gles200 {
                        self.last_query_results.remove(id);
                        self.query_targets.insert(*id, *target);
                        let timer = *target == gl::TIME_ELAPSED_EXT;
                        if !timer || self.timer_supported {
                            if let Some(query) = ctx
                                .queries
                                .get(id)
                                .and_then(|h| self.queries.get(h))
                                .copied()
                            {
                                gl.begin_query(*target, query);
                                self.query_started.insert(*id);
                            }
                        }
                    }
                }
                GlCommand::EndQuery { target } => {
                    if self.target != GlTarget::Gles200 {
                        let timer = *target == gl::TIME_ELAPSED_EXT;
                        if (!timer || self.timer_supported)
                            && ending_query.is_some_and(|id| self.query_started.remove(&id))
                        {
                            gl.end_query(*target);
                        }
                        // Resultado coletado em poll_results.
                        if let Some(id) = ending_query {
                            if timer && !self.timer_supported {
                                ctx.results.query_results.push((id, false, 0));
                            } else if !self.pending_queries.contains(&id) {
                                self.pending_queries.push(id);
                            }
                        }
                    }
                }
                GlCommand::QueryCounter { id, target } => {
                    if self.target != GlTarget::Gles200 {
                        self.last_query_results.remove(id);
                        self.query_targets.insert(*id, *target);
                        if self.timer_supported {
                            if let Some(query) = ctx
                                .queries
                                .get(id)
                                .and_then(|h| self.queries.get(h))
                                .copied()
                            {
                                gl.query_counter(query, *target);
                                if !self.pending_queries.contains(id) {
                                    self.pending_queries.push(*id);
                                }
                            }
                        } else {
                            ctx.results.query_results.push((*id, false, 0));
                        }
                    }
                }
                GlCommand::CreateTransformFeedback { id } => {
                    if self.target != GlTarget::Gles200 {
                        let handle = ctx.alloc_handle();
                        self.transform_feedbacks
                            .insert(handle, gl.create_transform_feedback()?);
                        ctx.transform_feedbacks.insert(*id, handle);
                    }
                }
                GlCommand::DeleteTransformFeedback { id } => {
                    if let Some(handle) = ctx.transform_feedbacks.remove(id) {
                        if let Some(tf) = self.transform_feedbacks.remove(&handle) {
                            gl.delete_transform_feedback(tf);
                        }
                    }
                }
                GlCommand::BindTransformFeedback { id } => {
                    if self.target != GlTarget::Gles200 {
                        let tf = id
                            .and_then(|id| ctx.transform_feedbacks.get(&id))
                            .and_then(|h| self.transform_feedbacks.get(h))
                            .copied();
                        gl.bind_transform_feedback(glow::TRANSFORM_FEEDBACK, tf);
                    }
                }
                GlCommand::TransformFeedbackVaryings {
                    program,
                    varyings,
                    buffer_mode,
                } => {
                    if self.target != GlTarget::Gles200 {
                        if let Some(program_obj) = ctx
                            .programs
                            .get(program)
                            .and_then(|h| self.programs.get(h))
                            .copied()
                        {
                            let names: Vec<&str> = varyings.iter().map(String::as_str).collect();
                            gl.transform_feedback_varyings(program_obj, &names, *buffer_mode);
                        }
                    }
                }
                GlCommand::BeginTransformFeedback { primitive_mode } => {
                    if self.target != GlTarget::Gles200 {
                        gl.begin_transform_feedback(*primitive_mode);
                    }
                }
                GlCommand::EndTransformFeedback => {
                    if self.target != GlTarget::Gles200 {
                        gl.end_transform_feedback();
                    }
                }
                GlCommand::PauseTransformFeedback => {
                    if self.target != GlTarget::Gles200 {
                        gl.pause_transform_feedback();
                    }
                }
                GlCommand::ResumeTransformFeedback => {
                    if self.target != GlTarget::Gles200 {
                        gl.resume_transform_feedback();
                    }
                }
                GlCommand::FenceSync {
                    id,
                    condition,
                    flags,
                } => {
                    if self.target != GlTarget::Gles200 {
                        let handle = ctx.alloc_handle();
                        self.syncs
                            .insert(handle, gl.fence_sync(*condition, *flags)?);
                        ctx.syncs.insert(*id, handle);
                    }
                }
                GlCommand::DeleteSync { id } => {
                    if let Some(handle) = ctx.syncs.remove(id) {
                        if let Some(fence) = self.syncs.remove(&handle) {
                            gl.delete_sync(fence);
                        }
                    }
                }
                GlCommand::ClientWaitSync { id, flags, timeout } => {
                    let status = if self.target == GlTarget::Gles200 {
                        gl::WAIT_FAILED
                    } else {
                        match ctx.syncs.get(id).and_then(|h| self.syncs.get(h)).copied() {
                            Some(fence) => {
                                let capped = (*timeout).min(MAX_SYNC_WAIT_NS);
                                gl.client_wait_sync(
                                    fence,
                                    *flags,
                                    capped.min(i32::MAX as u64) as i32,
                                )
                            }
                            None => gl::WAIT_FAILED,
                        }
                    };
                    ctx.results.sync_results.push((*id, status));
                }
                GlCommand::WaitSync { id, flags, timeout } => {
                    if self.target != GlTarget::Gles200 {
                        if let Some(fence) =
                            ctx.syncs.get(id).and_then(|h| self.syncs.get(h)).copied()
                        {
                            gl.wait_sync(fence, *flags, *timeout);
                        }
                    }
                }
                GlCommand::UniformBlockBinding {
                    program,
                    name,
                    binding,
                } => {
                    if self.target != GlTarget::Gles200 {
                        if let Some(program_obj) = ctx
                            .programs
                            .get(program)
                            .and_then(|h| self.programs.get(h))
                            .copied()
                        {
                            if let Some(index) = gl.get_uniform_block_index(program_obj, name) {
                                gl.uniform_block_binding(program_obj, index, *binding);
                            }
                        }
                    }
                }
                GlCommand::VertexAttribIPointer {
                    index,
                    size,
                    ty,
                    stride,
                    offset,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.vertex_attrib_pointer_i32(*index, *size, *ty, *stride, *offset as i32);
                    }
                }
                GlCommand::VertexAttribIConst {
                    index,
                    values,
                    unsigned,
                } => {
                    if self.target != GlTarget::Gles200 {
                        if *unsigned {
                            gl.vertex_attrib_4_u32(
                                *index,
                                values[0] as u32,
                                values[1] as u32,
                                values[2] as u32,
                                values[3] as u32,
                            );
                        } else {
                            gl.vertex_attrib_4_i32(
                                *index, values[0], values[1], values[2], values[3],
                            );
                        }
                    }
                }
                GlCommand::DrawRangeElements {
                    mode,
                    count,
                    ty,
                    offset,
                    ..
                } => {
                    gl.draw_elements(*mode, *count as i32, *ty, *offset as i32);
                }
                GlCommand::ColorMaskIndexed { index, r, g, b, a } => {
                    if self.target != GlTarget::Gles200 {
                        gl.color_mask_draw_buffer(*index, *r, *g, *b, *a);
                    }
                }
                GlCommand::BlendFuncSeparateIndexed {
                    index,
                    src_rgb,
                    dst_rgb,
                    src_alpha,
                    dst_alpha,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.blend_func_separate_draw_buffer(
                            *index, *src_rgb, *dst_rgb, *src_alpha, *dst_alpha,
                        );
                    }
                }
                GlCommand::BlendEquationSeparateIndexed {
                    index,
                    mode_rgb,
                    mode_alpha,
                } => {
                    if self.target != GlTarget::Gles200 {
                        gl.blend_equation_separate_draw_buffer(*index, *mode_rgb, *mode_alpha);
                    }
                }
                GlCommand::EnableIndexed { cap, index } => {
                    if self.target != GlTarget::Gles200 {
                        gl.enable_draw_buffer(*cap, *index);
                    }
                }
                GlCommand::DisableIndexed { cap, index } => {
                    if self.target != GlTarget::Gles200 {
                        gl.disable_draw_buffer(*cap, *index);
                    }
                }
                GlCommand::Flush => gl.flush(),
                GlCommand::Finish => gl.finish(),
            }
        }
        Ok(())
    }
}

/// Mapeia formatos WebGL1 sem equivalente core (LUMINANCE/ALPHA)
/// p/ R8/RG8 + swizzle. Retorna (internal, format, swizzle?).
#[cfg(feature = "webgl-glow")]
fn map_tex_format(internal: u32, format: u32, target: GlTarget) -> (i32, u32, Option<[u32; 4]>) {
    if target == GlTarget::Gles200 {
        return (internal as i32, format, None);
    }
    const RED: u32 = 0x1903;
    const RG: u32 = 0x8227;
    const R8: i32 = 0x8229;
    const RG8: i32 = 0x822B;
    match format {
        gl::LUMINANCE => (R8, RED, Some([RED, RED, RED, 1])),
        gl::ALPHA => (R8, RED, Some([0, 0, 0, RED])),
        gl::LUMINANCE_ALPHA => (RG8, RG, Some([RED, RED, RED, 0x8228])),
        _ => {
            let internal = if internal == format {
                match format {
                    gl::RGBA => 0x8058, // RGBA8
                    gl::RGB => 0x8051,  // RGB8
                    _ => internal as i32,
                }
            } else {
                internal as i32
            };
            (internal, format, None)
        }
    }
}

/// Flip Y / premultiply em CPU (UNPACK_FLIP_Y_WEBGL não existe no
/// desktop). Só p/ UNSIGNED_BYTE; outros tipos passam crus.
#[cfg(feature = "webgl-glow")]
fn prepare_pixels(
    data: &[u8],
    width: u32,
    height: u32,
    format: u32,
    ty: u32,
    ctx: &BackendCtx,
) -> Vec<u8> {
    let mut out = data.to_vec();
    if ty != gl::UNSIGNED_BYTE || width == 0 || height == 0 {
        return out;
    }
    let channels = tex_channels(format);
    let row = width as usize * channels;
    if row == 0 || out.len() < row * height as usize {
        return out;
    }
    if ctx.unpack_premultiply && channels == 4 {
        for px in out.as_chunks_mut::<4>().0.iter_mut() {
            let a = u32::from(px[3]);
            for c in px.iter_mut().take(3) {
                *c = ((u32::from(*c) * a) / 255) as u8;
            }
        }
    }
    if ctx.unpack_flip_y && height > 1 {
        let mut flipped = vec![0u8; out.len()];
        for y in 0..height as usize {
            let src = y * row;
            let dst = (height as usize - 1 - y) * row;
            flipped[dst..dst + row].copy_from_slice(&out[src..src + row]);
        }
        out = flipped;
    }
    out
}

// ---------------------------------------------------------------------------
// Shim JS (Boa)
// ---------------------------------------------------------------------------

/// Shim `getContext("webgl"|"webgl2")`: grava comandos, nunca chama
/// GL. Integração: no `getContext` do dom_extra, trocar o `return
/// null` por `return __webgl_make_ctx(el, kind === "webgl2" ? 2 : 1)`;
/// chamar `__webgl_flush_all()` dentro do `__dom_take_mutations`
/// (igual canvas). Callbacks do host: `__webgl_shader_log(node, id,
/// log)`, `__webgl_program_log(node, id, log)`,
/// `__webgl_errors(node, jsonArray)`,
/// `__webgl_read_pixels(node, base64)`.
pub const WEBGL_JS_SHIM: &str = r##"
// ---- WebGL1/2 record (replay validado no Rust) ------------------------------
var __webgl_seq = 1;
var __webgl_contexts = [];
var __GL_CONSTANTS = {
  DEPTH_BUFFER_BIT:0x0100, STENCIL_BUFFER_BIT:0x0400, COLOR_BUFFER_BIT:0x4000,
  POINTS:0, LINES:1, LINE_LOOP:2, LINE_STRIP:3, TRIANGLES:4, TRIANGLE_STRIP:5, TRIANGLE_FAN:6,
  ZERO:0, ONE:1, SRC_COLOR:0x0300, ONE_MINUS_SRC_COLOR:0x0301, SRC_ALPHA:0x0302,
  ONE_MINUS_SRC_ALPHA:0x0303, DST_ALPHA:0x0304, ONE_MINUS_DST_ALPHA:0x0305,
  DST_COLOR:0x0306, ONE_MINUS_DST_COLOR:0x0307, SRC_ALPHA_SATURATE:0x0308,
  FUNC_ADD:0x8006, BLEND_EQUATION:0x8009, BLEND_EQUATION_RGB:0x8009, BLEND_EQUATION_ALPHA:0x883D,
  FUNC_SUBTRACT:0x800A, FUNC_REVERSE_SUBTRACT:0x800B,
  BLEND_DST_RGB:0x80C8, BLEND_SRC_RGB:0x80C9, BLEND_DST_ALPHA:0x80CA, BLEND_SRC_ALPHA:0x80CB,
  CONSTANT_COLOR:0x8001, ONE_MINUS_CONSTANT_COLOR:0x8002, CONSTANT_ALPHA:0x8003,
  ONE_MINUS_CONSTANT_ALPHA:0x8004, BLEND_COLOR:0x8005,
  ARRAY_BUFFER:0x8892, ELEMENT_ARRAY_BUFFER:0x8893, ARRAY_BUFFER_BINDING:0x8894,
  ELEMENT_ARRAY_BUFFER_BINDING:0x8895, STREAM_DRAW:0x88E0, STATIC_DRAW:0x88E4, DYNAMIC_DRAW:0x88E8,
  BUFFER_SIZE:0x8764, BUFFER_USAGE:0x8765, CURRENT_VERTEX_ATTRIB:0x8626,
  FRONT:0x0404, BACK:0x0405, FRONT_AND_BACK:0x0408, CULL_FACE:0x0B44, BLEND:0x0BE2,
  DITHER:0x0BD0, STENCIL_TEST:0x0B90, DEPTH_TEST:0x0B71, SCISSOR_TEST:0x0C11,
  POLYGON_OFFSET_FILL:0x8037, SAMPLE_ALPHA_TO_COVERAGE:0x80A0, SAMPLE_COVERAGE:0x80A8,
  NO_ERROR:0, INVALID_ENUM:0x0500, INVALID_VALUE:0x0501, INVALID_OPERATION:0x0502,
  OUT_OF_MEMORY:0x0505, CONTEXT_LOST_WEBGL:0x9242,
  CW:0x0900, CCW:0x0901, LINE_WIDTH:0x0B21, ALIASED_POINT_SIZE_RANGE:0x846D,
  ALIASED_LINE_WIDTH_RANGE:0x846E, CULL_FACE_MODE:0x0B45, FRONT_FACE:0x0B46,
  DEPTH_RANGE:0x0B70, DEPTH_WRITEMASK:0x0B72, DEPTH_CLEAR_VALUE:0x0B73, DEPTH_FUNC:0x0B74,
  STENCIL_CLEAR_VALUE:0x0B91, STENCIL_FUNC:0x0B92, STENCIL_FAIL:0x0B94,
  STENCIL_PASS_DEPTH_FAIL:0x0B95, STENCIL_PASS_DEPTH_PASS:0x0B96, STENCIL_REF:0x0B97,
  STENCIL_VALUE_MASK:0x0B93, STENCIL_WRITEMASK:0x0B98, STENCIL_BACK_FUNC:0x8800,
  STENCIL_BACK_FAIL:0x8801, STENCIL_BACK_PASS_DEPTH_FAIL:0x8802,
  STENCIL_BACK_PASS_DEPTH_PASS:0x8803, STENCIL_BACK_REF:0x8CA3,
  STENCIL_BACK_VALUE_MASK:0x8CA4, STENCIL_BACK_WRITEMASK:0x8CA5,
  VIEWPORT:0x0BA2, SCISSOR_BOX:0x0C10, COLOR_CLEAR_VALUE:0x0C22, COLOR_WRITEMASK:0x0C23,
  UNPACK_ALIGNMENT:0x0CF5, PACK_ALIGNMENT:0x0D05, MAX_TEXTURE_SIZE:0x0D33,
  MAX_VIEWPORT_DIMS:0x0D3A, SUBPIXEL_BITS:0x0D50, RED_BITS:0x0D52, GREEN_BITS:0x0D53,
  BLUE_BITS:0x0D54, ALPHA_BITS:0x0D55, DEPTH_BITS:0x0D56, STENCIL_BITS:0x0D57,
  POLYGON_OFFSET_UNITS:0x2A00, POLYGON_OFFSET_FACTOR:0x8038, TEXTURE_BINDING_2D:0x8069,
  SAMPLE_BUFFERS:0x80A8, SAMPLES:0x80A9, SAMPLE_COVERAGE_VALUE:0x80AA,
  SAMPLE_COVERAGE_INVERT:0x80AB, COMPRESSED_TEXTURE_FORMATS:0x86A3,
  DONT_CARE:0x1100, FASTEST:0x1101, NICEST:0x1102, GENERATE_MIPMAP_HINT:0x8192,
  BYTE:0x1400, UNSIGNED_BYTE:0x1401, SHORT:0x1402, UNSIGNED_SHORT:0x1403, INT:0x1404,
  UNSIGNED_INT:0x1405, FLOAT:0x1406, DEPTH_COMPONENT:0x1902, ALPHA:0x1906, RGB:0x1907,
  RGBA:0x1908, LUMINANCE:0x1909, LUMINANCE_ALPHA:0x190A,
  UNSIGNED_SHORT_4_4_4_4:0x8033, UNSIGNED_SHORT_5_5_5_1:0x8034, UNSIGNED_SHORT_5_6_5:0x8363,
  FRAGMENT_SHADER:0x8B30, VERTEX_SHADER:0x8B31, MAX_VERTEX_ATTRIBS:0x8869,
  MAX_VERTEX_UNIFORM_VECTORS:0x8DFB, MAX_VARYING_VECTORS:0x8DFC,
  MAX_COMBINED_TEXTURE_IMAGE_UNITS:0x8B4D, MAX_VERTEX_TEXTURE_IMAGE_UNITS:0x8B4C,
  MAX_TEXTURE_IMAGE_UNITS:0x8872, MAX_FRAGMENT_UNIFORM_VECTORS:0x8DFD,
  SHADER_TYPE:0x8B4F, DELETE_STATUS:0x8B80, LINK_STATUS:0x8B82, VALIDATE_STATUS:0x8B83,
  ATTACHED_SHADERS:0x8B85, ACTIVE_UNIFORMS:0x8B86, ACTIVE_ATTRIBUTES:0x8B89,
  SHADING_LANGUAGE_VERSION:0x8B8C, CURRENT_PROGRAM:0x8B8D,
  NEVER:0x0200, LESS:0x0201, EQUAL:0x0202, LEQUAL:0x0203, GREATER:0x0204,
  NOTEQUAL:0x0205, GEQUAL:0x0206, ALWAYS:0x0207, KEEP:0x1E00, REPLACE:0x1E01,
  INCR:0x1E02, DECR:0x1E03, INVERT:0x150A, INCR_WRAP:0x8507, DECR_WRAP:0x8508,
  VENDOR:0x1F00, RENDERER:0x1F01, VERSION:0x1F02, NEAREST:0x2600, LINEAR:0x2601,
  NEAREST_MIPMAP_NEAREST:0x2700, LINEAR_MIPMAP_NEAREST:0x2701,
  NEAREST_MIPMAP_LINEAR:0x2702, LINEAR_MIPMAP_LINEAR:0x2703,
  TEXTURE_MAG_FILTER:0x2800, TEXTURE_MIN_FILTER:0x2801, TEXTURE_WRAP_S:0x2802,
  TEXTURE_WRAP_T:0x2803, TEXTURE_2D:0x0DE1, TEXTURE:0x1702, TEXTURE_CUBE_MAP:0x8513,
  TEXTURE_BINDING_CUBE_MAP:0x8514, TEXTURE_CUBE_MAP_POSITIVE_X:0x8515,
  TEXTURE_CUBE_MAP_NEGATIVE_X:0x8516, TEXTURE_CUBE_MAP_POSITIVE_Y:0x8517,
  TEXTURE_CUBE_MAP_NEGATIVE_Y:0x8518, TEXTURE_CUBE_MAP_POSITIVE_Z:0x8519,
  TEXTURE_CUBE_MAP_NEGATIVE_Z:0x851A, MAX_CUBE_MAP_TEXTURE_SIZE:0x851C,
  TEXTURE0:0x84C0, TEXTURE1:0x84C1, TEXTURE2:0x84C2, TEXTURE3:0x84C3,
  TEXTURE4:0x84C4, TEXTURE5:0x84C5, TEXTURE6:0x84C6, TEXTURE7:0x84C7,
  TEXTURE8:0x84C8, TEXTURE9:0x84C9, TEXTURE10:0x84CA, TEXTURE11:0x84CB,
  TEXTURE12:0x84CC, TEXTURE13:0x84CD, TEXTURE14:0x84CE, TEXTURE15:0x84CF,
  ACTIVE_TEXTURE:0x84E0, REPEAT:0x2901, CLAMP_TO_EDGE:0x812F, MIRRORED_REPEAT:0x8370,
  FLOAT_VEC2:0x8B50, FLOAT_VEC3:0x8B51, FLOAT_VEC4:0x8B52, INT_VEC2:0x8B53,
  INT_VEC3:0x8B54, INT_VEC4:0x8B55, BOOL:0x8B56, BOOL_VEC2:0x8B57, BOOL_VEC3:0x8B58,
  BOOL_VEC4:0x8B59, FLOAT_MAT2:0x8B5A, FLOAT_MAT3:0x8B5B, FLOAT_MAT4:0x8B5C,
  SAMPLER_2D:0x8B5E, SAMPLER_CUBE:0x8B60, VERTEX_ATTRIB_ARRAY_ENABLED:0x8622,
  VERTEX_ATTRIB_ARRAY_SIZE:0x8623, VERTEX_ATTRIB_ARRAY_STRIDE:0x8624,
  VERTEX_ATTRIB_ARRAY_TYPE:0x8625, VERTEX_ATTRIB_ARRAY_NORMALIZED:0x886A,
  VERTEX_ATTRIB_ARRAY_POINTER:0x8645, VERTEX_ATTRIB_ARRAY_BUFFER_BINDING:0x889F,
  COMPILE_STATUS:0x8B81, LOW_FLOAT:0x8DF0, MEDIUM_FLOAT:0x8DF1, HIGH_FLOAT:0x8DF2,
  LOW_INT:0x8DF3, MEDIUM_INT:0x8DF4, HIGH_INT:0x8DF5,
  FRAMEBUFFER:0x8D40, RENDERBUFFER:0x8D41, RGBA4:0x8056, RGB5_A1:0x8057, RGB565:0x8D62,
  DEPTH_COMPONENT16:0x81A5, STENCIL_INDEX:0x1901, STENCIL_INDEX8:0x8D48,
  DEPTH_STENCIL:0x84F9, RENDERBUFFER_WIDTH:0x8D42, RENDERBUFFER_HEIGHT:0x8D43,
  RENDERBUFFER_INTERNAL_FORMAT:0x8D44, RENDERBUFFER_RED_SIZE:0x8D50,
  RENDERBUFFER_GREEN_SIZE:0x8D51, RENDERBUFFER_BLUE_SIZE:0x8D52,
  RENDERBUFFER_ALPHA_SIZE:0x8D53, RENDERBUFFER_DEPTH_SIZE:0x8D54,
  RENDERBUFFER_STENCIL_SIZE:0x8D55, FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE:0x8CD0,
  FRAMEBUFFER_ATTACHMENT_OBJECT_NAME:0x8CD1, FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL:0x8CD2,
  FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE:0x8CD3, COLOR_ATTACHMENT0:0x8CE0,
  DEPTH_ATTACHMENT:0x8D00, STENCIL_ATTACHMENT:0x8D20, DEPTH_STENCIL_ATTACHMENT:0x821A,
  NONE:0, FRAMEBUFFER_COMPLETE:0x8CD5, FRAMEBUFFER_INCOMPLETE_ATTACHMENT:0x8CD6,
  FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT:0x8CD7, FRAMEBUFFER_INCOMPLETE_DIMENSIONS:0x8CD9,
  FRAMEBUFFER_UNSUPPORTED:0x8CDD, FRAMEBUFFER_BINDING:0x8CA6, RENDERBUFFER_BINDING:0x8CA7,
  MAX_RENDERBUFFER_SIZE:0x84E8, INVALID_FRAMEBUFFER_OPERATION:0x0506,
  UNPACK_FLIP_Y_WEBGL:0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL:0x9241,
  UNPACK_COLORSPACE_CONVERSION_WEBGL:0x9243, BROWSER_DEFAULT_WEBGL:0x9244,
  READ_BUFFER:0x0C02, UNPACK_ROW_LENGTH:0x0CF2, UNPACK_SKIP_ROWS:0x0CF3,
  UNPACK_SKIP_PIXELS:0x0CF4, PACK_ROW_LENGTH:0x0D02, PACK_SKIP_ROWS:0x0D03,
  PACK_SKIP_PIXELS:0x0D04, COLOR:0x1800, DEPTH:0x1801, STENCIL:0x1802,
  RED:0x1903, RGB8:0x8051, RGBA8:0x8058, RGB10_A2:0x8059, TEXTURE_BINDING_3D:0x806A,
  UNPACK_SKIP_IMAGES:0x806D, UNPACK_IMAGE_HEIGHT:0x806E, TEXTURE_3D:0x806F,
  TEXTURE_WRAP_R:0x8072, MAX_3D_TEXTURE_SIZE:0x8073, UNSIGNED_INT_2_10_10_10_REV:0x8368,
  MAX_ELEMENTS_VERTICES:0x80E8, MAX_ELEMENTS_INDICES:0x80E9, TEXTURE_MIN_LOD:0x813A,
  TEXTURE_MAX_LOD:0x813B, TEXTURE_BASE_LEVEL:0x813C, TEXTURE_MAX_LEVEL:0x813D,
  MIN:0x8007, MAX:0x8008, DEPTH_COMPONENT24:0x81A6, MAX_TEXTURE_LOD_BIAS:0x84FD,
  TEXTURE_COMPARE_MODE:0x884C, TEXTURE_COMPARE_FUNC:0x884D, CURRENT_QUERY:0x8865,
  QUERY_RESULT:0x8866, QUERY_RESULT_AVAILABLE:0x8867, STREAM_READ:0x88E1,
  STREAM_COPY:0x88E2, STATIC_READ:0x88E5, STATIC_COPY:0x88E6, DYNAMIC_READ:0x88E9,
  DYNAMIC_COPY:0x88EA, MAX_DRAW_BUFFERS:0x8824, DRAW_BUFFER0:0x8825,
  MAX_FRAGMENT_UNIFORM_COMPONENTS:0x8B49, MAX_VERTEX_UNIFORM_COMPONENTS:0x8B4A,
  SAMPLER_3D:0x8B5F, FRAGMENT_SHADER_DERIVATIVE_HINT:0x8B8B, PIXEL_PACK_BUFFER:0x88EB,
  PIXEL_UNPACK_BUFFER:0x88EC, FLOAT_MAT2x3:0x8B65, FLOAT_MAT2x4:0x8B66,
  FLOAT_MAT3x2:0x8B67, FLOAT_MAT3x4:0x8B68, FLOAT_MAT4x2:0x8B69, FLOAT_MAT4x3:0x8B6A,
  SRGB:0x8C40, SRGB8:0x8C41, SRGB8_ALPHA8:0x8C43, COMPARE_REF_TO_TEXTURE:0x884E,
  RGBA32F:0x8814, RGB32F:0x8815, RGBA16F:0x881A, RGB16F:0x881B,
  VERTEX_ATTRIB_ARRAY_INTEGER:0x88FD, MAX_ARRAY_TEXTURE_LAYERS:0x88FF,
  MIN_PROGRAM_TEXEL_OFFSET:0x8904, MAX_PROGRAM_TEXEL_OFFSET:0x8905,
  MAX_VARYING_COMPONENTS:0x8B4B, TEXTURE_2D_ARRAY:0x8C1A,
  TEXTURE_BINDING_2D_ARRAY:0x8C1D, R11F_G11F_B10F:0x8C3A, UNSIGNED_INT_10F_11F_11F_REV:0x8C3B,
  RGB9_E5:0x8C3D, TRANSFORM_FEEDBACK_BUFFER_MODE:0x8C7F, MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS:0x8C80,
  TRANSFORM_FEEDBACK_VARYINGS:0x8C83, TRANSFORM_FEEDBACK_BUFFER_START:0x8C84,
  TRANSFORM_FEEDBACK_BUFFER_SIZE:0x8C85, TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN:0x8C88,
  RASTERIZER_DISCARD:0x8C89, MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS:0x8C8A,
  MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS:0x8C8B, INTERLEAVED_ATTRIBS:0x8C8C,
  SEPARATE_ATTRIBS:0x8C8D, TRANSFORM_FEEDBACK_BUFFER:0x8C8E,
  TRANSFORM_FEEDBACK_BUFFER_BINDING:0x8C8F, RGBA32UI:0x8D70, RGB32UI:0x8D71,
  RGBA16UI:0x8D76, RGB16UI:0x8D77, RGBA8UI:0x8D7C, RGB8UI:0x8D7D,
  RGBA32I:0x8D82, RGB32I:0x8D83, RGBA16I:0x8D88, RGB16I:0x8D89, RGBA8I:0x8D8E,
  RGB8I:0x8D8F, RED_INTEGER:0x8D94, RGB_INTEGER:0x8D98, RGBA_INTEGER:0x8D99,
  SAMPLER_2D_ARRAY:0x8DC1, SAMPLER_2D_ARRAY_SHADOW:0x8DC4, SAMPLER_CUBE_SHADOW:0x8DC5,
  UNSIGNED_INT_VEC2:0x8DC6, UNSIGNED_INT_VEC3:0x8DC7, UNSIGNED_INT_VEC4:0x8DC8,
  INT_SAMPLER_2D:0x8DCA, INT_SAMPLER_3D:0x8DCB, INT_SAMPLER_CUBE:0x8DCC,
  INT_SAMPLER_2D_ARRAY:0x8DCF, UNSIGNED_INT_SAMPLER_2D:0x8DD2,
  UNSIGNED_INT_SAMPLER_3D:0x8DD3, UNSIGNED_INT_SAMPLER_CUBE:0x8DD4,
  UNSIGNED_INT_SAMPLER_2D_ARRAY:0x8DD7, DEPTH_COMPONENT32F:0x8CAC,
  DEPTH32F_STENCIL8:0x8CAD, FLOAT_32_UNSIGNED_INT_24_8_REV:0x8DAD,
  FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING:0x8210, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE:0x8211,
  FRAMEBUFFER_ATTACHMENT_RED_SIZE:0x8212, FRAMEBUFFER_ATTACHMENT_GREEN_SIZE:0x8213,
  FRAMEBUFFER_ATTACHMENT_BLUE_SIZE:0x8214, FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE:0x8215,
  FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE:0x8216, FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE:0x8217,
  FRAMEBUFFER_DEFAULT:0x8218, DEPTH24_STENCIL8:0x88F0, UNSIGNED_INT_24_8:0x84FA,
  HALF_FLOAT:0x140B, RG:0x8227, RG_INTEGER:0x8228, R8:0x8229, RG8:0x822B,
  R16:0x822A, RG16:0x822C, R16F:0x822D, R32F:0x822E, RG16F:0x822F, RG32F:0x8230, R8I:0x8231, R8UI:0x8232,
  RG8I:0x8237, RG8UI:0x8238, R16I:0x8233, R16UI:0x8234, RG16I:0x8239, RG16UI:0x823A,
  R32I:0x8235, R32UI:0x8236, RG32I:0x823B, RG32UI:0x823C,
  VERTEX_ARRAY_BINDING:0x85B5, R8_SNORM:0x8F94, RG8_SNORM:0x8F95, RGB8_SNORM:0x8F96,
  RGBA8_SNORM:0x8F97, SIGNED_NORMALIZED:0x8F9C, COPY_READ_BUFFER:0x8F36,
  COPY_WRITE_BUFFER:0x8F37, COPY_READ_BUFFER_BINDING:0x8F36, COPY_WRITE_BUFFER_BINDING:0x8F37,
  UNIFORM_BUFFER:0x8A11, UNIFORM_BUFFER_BINDING:0x8A28, UNIFORM_BUFFER_START:0x8A29,
  UNIFORM_BUFFER_SIZE:0x8A2A, MAX_VERTEX_UNIFORM_BLOCKS:0x8A2B,
  MAX_FRAGMENT_UNIFORM_BLOCKS:0x8A2D, MAX_COMBINED_UNIFORM_BLOCKS:0x8A2E,
  MAX_UNIFORM_BUFFER_BINDINGS:0x8A2F, MAX_UNIFORM_BLOCK_SIZE:0x8A30,
  MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS:0x8A31, MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS:0x8A33,
  UNIFORM_BUFFER_OFFSET_ALIGNMENT:0x8A34, ACTIVE_UNIFORM_BLOCKS:0x8A36,
  UNIFORM_TYPE:0x8A37, UNIFORM_SIZE:0x8A38, UNIFORM_BLOCK_INDEX:0x8A3A,
  UNIFORM_OFFSET:0x8A3B, UNIFORM_ARRAY_STRIDE:0x8A3C, UNIFORM_MATRIX_STRIDE:0x8A3D,
  UNIFORM_IS_ROW_MAJOR:0x8A3E, UNIFORM_BLOCK_BINDING:0x8A3F,
  MAX_VERTEX_OUTPUT_COMPONENTS:0x9122, MAX_FRAGMENT_INPUT_COMPONENTS:0x9125,
  MAX_SERVER_WAIT_TIMEOUT:0x9111, OBJECT_TYPE:0x9112, SYNC_CONDITION:0x9113,
  SYNC_STATUS:0x9114, SYNC_FLAGS:0x9115, SYNC_FENCE:0x9116, SYNC_GPU_COMMANDS_COMPLETE:0x9117,
  UNSIGNALED:0x9118, SIGNALED:0x9119, ALREADY_SIGNALED:0x911A, TIMEOUT_EXPIRED:0x911B,
  CONDITION_SATISFIED:0x911C, WAIT_FAILED:0x911D, SYNC_FLUSH_COMMANDS_BIT:0x00000001,
  VERTEX_ATTRIB_ARRAY_DIVISOR:0x88FE, ANY_SAMPLES_PASSED:0x8C2F,
  ANY_SAMPLES_PASSED_CONSERVATIVE:0x8D6A, SAMPLER_BINDING:0x8919,
  RGB10_A2UI:0x906F, TEXTURE_IMMUTABLE_FORMAT:0x912F, MAX_ELEMENT_INDEX:0x8D6B,
  TEXTURE_IMMUTABLE_LEVELS:0x82DF, TIMEOUT_IGNORED:0xFFFFFFFFFFFFFFFF,
  COLOR_ATTACHMENT1:0x8CE1, COLOR_ATTACHMENT2:0x8CE2, COLOR_ATTACHMENT3:0x8CE3,
  COLOR_ATTACHMENT4:0x8CE4, COLOR_ATTACHMENT5:0x8CE5, COLOR_ATTACHMENT6:0x8CE6,
  COLOR_ATTACHMENT7:0x8CE7, COLOR_ATTACHMENT8:0x8CE8, COLOR_ATTACHMENT9:0x8CE9,
  COLOR_ATTACHMENT10:0x8CEA, COLOR_ATTACHMENT11:0x8CEB, COLOR_ATTACHMENT12:0x8CEC,
  COLOR_ATTACHMENT13:0x8CED, COLOR_ATTACHMENT14:0x8CEE, COLOR_ATTACHMENT15:0x8CEF,
  DRAW_BUFFER1:0x8826, DRAW_BUFFER2:0x8827, DRAW_BUFFER3:0x8828,
  DRAW_BUFFER4:0x8829, DRAW_BUFFER5:0x882A, DRAW_BUFFER6:0x882B, DRAW_BUFFER7:0x882C,
  DRAW_BUFFER8:0x882D, DRAW_BUFFER9:0x882E, DRAW_BUFFER10:0x882F,
  DRAW_BUFFER11:0x8830, DRAW_BUFFER12:0x8831, DRAW_BUFFER13:0x8832,
  DRAW_BUFFER14:0x8833, DRAW_BUFFER15:0x8834, MAX_COLOR_ATTACHMENTS:0x8CDF,
  MAX_SAMPLES:0x8D57, MAX_UNIFORM_BUFFER_BINDINGS:0x8A2F,
  MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS:0x8C8B,
  TRANSFORM_FEEDBACK_BINDING:0x8C25, TRANSFORM_FEEDBACK_ACTIVE:0x8E24,
  TRANSFORM_FEEDBACK_PAUSED:0x8E23, QUERY_COUNTER_BITS_EXT:0x8864,
  TIME_ELAPSED_EXT:0x88BF, TIMESTAMP_EXT:0x8E28, GPU_DISJOINT_EXT:0x8FBB,
  MAX_TEXTURE_MAX_ANISOTROPY_EXT:0x84FF, TEXTURE_MAX_ANISOTROPY_EXT:0x84FE,
  HALF_FLOAT_OES:0x8D61, RGBA32F_EXT:0x8814, FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER:0x8CD4,
  RENDERBUFFER_SAMPLES:0x8CAB, DEPTH_STENCIL_ATTACHMENT:0x821A,
  MAX_ELEMENT_INDEX:0x8D6B, MAX_CLIENT_WAIT_TIMEOUT_WEBGL:0x9247
};
function __webgl_b64(bytes) {
  var chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var out = "";
  for (var i = 0; i < bytes.length; i += 3) {
    var a = bytes[i], b = i + 1 < bytes.length ? bytes[i + 1] : 0,
        c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += chars[a >> 2] + chars[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < bytes.length ? chars[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < bytes.length ? chars[c & 63] : "=");
  }
  return out;
}
function __webgl_bytes(data) {
  if (!data) return null;
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  return null;
}
function __webgl_parse_decls(source, keyword) {
  var out = [];
  var re = new RegExp("(?:^|[;{}\\n])\\s*(?:layout\\s*\\(([^)]*)\\)\\s*)?" + keyword +
    "\\s+(?:highp\\s+|mediump\\s+|lowp\\s+)?(\\w+)\\s+(\\w+)(?:\\s*\\[\\s*(\\d+)\\s*\\])?\\s*;", "g");
  var m;
  while ((m = re.exec(source)) !== null) {
    var loc = null;
    if (m[1]) {
      var lm = /location\s*=\s*(\d+)/.exec(m[1]);
      if (lm) loc = parseInt(lm[1], 10);
    }
    out.push({ type: m[2], name: m[3], size: m[4] ? parseInt(m[4], 10) : 1,
      location: loc });
  }
  return out;
}
function __webgl_parse_uniform_blocks(source) {
  var out = [];
  var re = /uniform\s+(\w+)\s*\{([^}]*)\}\s*(\w+)?\s*;/g;
  var m;
  while ((m = re.exec(source)) !== null) {
    var members = [];
    m[2].split(";").forEach(function (decl) {
      var parts = decl.trim().split(/\s+/);
      if (parts.length >= 2) {
        var name = parts[parts.length - 1];
        var size = 1;
        var am = /^(\w+)\[(\d+)\]$/.exec(name);
        if (am) { name = am[1]; size = parseInt(am[2], 10); }
        members.push({ type: parts[parts.length - 2], name: name, size: size });
      }
    });
    out.push({ name: m[1], members: members });
  }
  return out;
}
var __GL_TYPE_MAP = {
  float:0x1406, vec2:0x8B50, vec3:0x8B51, vec4:0x8B52, int:0x1404, ivec2:0x8B53,
  ivec3:0x8B54, ivec4:0x8B55, bool:0x8B56, mat2:0x8B5A, mat3:0x8B5B, mat4:0x8B5C,
  sampler2D:0x8B5E, samplerCube:0x8B60, uint:0x1405, uvec2:0x8DC6, uvec3:0x8DC7,
  uvec4:0x8DC8, sampler3D:0x8B5F
};
function __webgl_make_ctx(canvas, version) {
  if (canvas._glctx) return canvas._glctx;
  var gl = { canvas: canvas, drawingBufferWidth: canvas.width,
    drawingBufferHeight: canvas.height, _version: version, _queue: [],
    _errors: [], _programs: {}, _shaders: {}, _readPixelsTarget: null,
    _lost: false, _requestSeq: 1, _readTargets: {}, _bufferTargets: {},
    _queryCache: {}, _syncCache: {}, _bufferSizes: {}, _boundBuffers: {},
    _texParams: {}, _rbParams: {}, _fbAttachments: {}, _attribState: {},
    _uniformValues: {}, _pixelStore: {}, _drawBuffers: null,
    _readBuffer: null, _currentProgram: null, _activeUnit: 0,
    _boundTextures: {}, _boundSamplers: {}, _boundFbs: {}, _boundRb: null,
    _boundVao: null, _boundTf: null, _tfActive: false, _enables: {} };
  for (var name in __GL_CONSTANTS) gl[name] = __GL_CONSTANTS[name];
  function send(cmd) { if (!gl._lost) gl._queue.push(cmd); }
  gl._send = send;
  // Canal síncrono (hook do motor): consome a fila sempre; sucesso
  // = replay imediato no host, falha = comandos voltam p/ a fila
  // do Rust e o caminho assíncrono segue. Sem a função nativa,
  // retorna null sem tocar na fila.
  gl._syncCall = function (call) {
    if (typeof __webgl_sync_call !== "function") return null;
    var batch = { width: canvas.width, height: canvas.height,
      version: version, commands: gl._queue };
    gl._queue = [];
    try {
      var raw = __webgl_sync_call(canvas._node,
        JSON.stringify({ batch: batch, call: call }));
      if (!raw) return null;
      var result = JSON.parse(raw);
      return result && result.ok ? result : null;
    } catch (e) { return null; }
  };
  gl._b64ToBytes = function (b64) {
    var bin = atob(b64);
    var bytes = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return bytes;
  };
  function obj(kind) { return { _id: __webgl_seq++, _kind: kind }; }
  function idOf(o) { return o ? o._id : null; }
  gl.getContextAttributes = function () {
    return { alpha: true, depth: true, stencil: true, antialias: false,
      premultipliedAlpha: true, preserveDrawingBuffer: true,
      powerPreference: "default", failIfMajorPerformanceCaveat: false };
  };
  gl.isContextLost = function () { return gl._lost; };
  gl.getSupportedExtensions = function () {
    return version >= 2
      ? ["EXT_color_buffer_float", "OES_texture_float_linear",
         "EXT_texture_filter_anisotropic",
         "EXT_disjoint_timer_query_webgl2",
         "OES_draw_buffers_indexed", "WEBGL_lose_context"]
      : ["OES_vertex_array_object", "ANGLE_instanced_arrays",
         "OES_standard_derivatives", "OES_element_index_uint",
         "OES_texture_float", "OES_texture_half_float",
         "EXT_blend_minmax", "WEBGL_lose_context"];
  };
  gl.getExtension = function (name) {
    if (name === "OES_vertex_array_object") {
      return { VERTEX_ARRAY_BINDING_OES: 0x85B5,
        createVertexArrayOES: function () { return gl.createVertexArray(); },
        deleteVertexArrayOES: function (a) { gl.deleteVertexArray(a); },
        bindVertexArrayOES: function (a) { gl.bindVertexArray(a); },
        isVertexArrayOES: function () { return true; } };
    }
    if (name === "ANGLE_instanced_arrays") {
      return { VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88FE,
        drawArraysInstancedANGLE: function (m, f, c, i) { gl.drawArraysInstanced(m, f, c, i); },
        drawElementsInstancedANGLE: function (m, c, t, o, i) { gl.drawElementsInstanced(m, c, t, o, i); },
        vertexAttribDivisorANGLE: function (i, d) { gl.vertexAttribDivisor(i, d); } };
    }
    if (name === "OES_standard_derivatives") {
      return { FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B };
    }
    if (name === "OES_element_index_uint") return {};
    if (name === "WEBGL_lose_context") {
      return {
        loseContext: function () {
          gl._lost = true;
          gl._errors.push(gl.CONTEXT_LOST_WEBGL);
        },
        restoreContext: function () { gl._lost = false; }
      };
    }
    if (name === "EXT_disjoint_timer_query_webgl2" && version >= 2) {
      return { QUERY_COUNTER_BITS_EXT: 0x8864, TIME_ELAPSED_EXT: 0x88BF,
        TIMESTAMP_EXT: 0x8E28, GPU_DISJOINT_EXT: 0x8FBB,
        queryCounterEXT: function (q, target) { gl.queryCounter(q, target); },
        getQueryEXT: function (target, pname) {
          return pname === gl.QUERY_COUNTER_BITS_EXT ? 64 : null;
        } };
    }
    if (name === "EXT_texture_filter_anisotropic") {
      return { MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84FF,
        TEXTURE_MAX_ANISOTROPY_EXT: 0x84FE };
    }
    if (name === "OES_draw_buffers_indexed" && version >= 2) {
      return {
        colorMaskiOES: function (i, r, g, b, a) {
          send({ op: "colorMaskIndexed", index: i, r: !!r, g: !!g, b: !!b, a: !!a });
        },
        blendFuncSeparateiOES: function (i, sr, dr, sa, da) {
          send({ op: "blendFuncSeparateIndexed", index: i, srcRGB: sr,
            dstRGB: dr, srcAlpha: sa, dstAlpha: da });
        },
        blendEquationSeparateiOES: function (i, mr, ma) {
          send({ op: "blendEquationSeparateIndexed", index: i,
            modeRGB: mr, modeAlpha: ma });
        },
        enableiOES: function (cap, i) {
          send({ op: "enableIndexed", cap: cap, index: i });
        },
        disableiOES: function (cap, i) {
          send({ op: "disableIndexed", cap: cap, index: i });
        }
      };
    }
    if (name === "EXT_color_buffer_float" && version >= 2) {
      return { RGBA32F_EXT: 0x8814 };
    }
    if (name === "OES_texture_float" || name === "OES_texture_half_float" ||
        name === "OES_texture_float_linear" || name === "EXT_blend_minmax") {
      return {};
    }
    return null;
  };
  // Buffers
  gl.createBuffer = function () { var o = obj("buffer"); send({ op: "createBuffer", id: o._id }); return o; };
  gl.deleteBuffer = function (b) { if (b) send({ op: "deleteBuffer", id: b._id }); };
  gl.bindBuffer = function (target, b) {
    gl._boundBuffers[target] = b;
    send({ op: "bindBuffer", target: target, id: idOf(b) });
  };
  gl.bindBufferBase = function (target, index, b) {
    gl._boundBuffers[target] = b;
    send({ op: "bindBufferBase", target: target, index: index, id: idOf(b) });
  };
  gl.bindBufferRange = function (target, index, b, offset, size) {
    gl._boundBuffers[target] = b;
    send({ op: "bindBufferRange", target: target, index: index, id: idOf(b),
      offset: offset, size: size });
  };
  gl.bufferData = function (target, data, usage, srcOffset, length) {
    var bound = gl._boundBuffers[target];
    if (typeof data === "number") {
      if (bound) gl._bufferSizes[bound._id] = data;
      send({ op: "bufferData", target: target, usage: usage, size: data });
    } else {
      var bytes = __webgl_bytes(data);
      if (bytes && (srcOffset || length !== undefined)) {
        var elem = (data.BYTES_PER_ELEMENT || 1);
        var start = (srcOffset || 0) * elem;
        var end = length !== undefined ? start + length * elem : bytes.length;
        bytes = bytes.subarray(start, end);
      }
      if (bound) gl._bufferSizes[bound._id] = bytes ? bytes.length : 0;
      send({ op: "bufferData", target: target, usage: usage,
        data: bytes ? __webgl_b64(bytes) : null, size: bytes ? bytes.length : 0 });
    }
  };
  gl.bufferSubData = function (target, offset, data, srcOffset, length) {
    var bytes = __webgl_bytes(data);
    if (bytes && (srcOffset || length !== undefined)) {
      var elem = (data.BYTES_PER_ELEMENT || 1);
      var start = (srcOffset || 0) * elem;
      var end = length !== undefined ? start + length * elem : bytes.length;
      bytes = bytes.subarray(start, end);
    }
    if (bytes) send({ op: "bufferSubData", target: target, offset: offset, data: __webgl_b64(bytes) });
  };
  gl.copyBufferSubData = function (readTarget, writeTarget, readOffset, writeOffset, size) {
    send({ op: "copyBufferSubData", readTarget: readTarget,
      writeTarget: writeTarget, readOffset: readOffset,
      writeOffset: writeOffset, size: size });
  };
  gl.getBufferSubData = function (target, offset, dst, dstOffset, length) {
    if (!dst) return;
    var elem = dst.BYTES_PER_ELEMENT || 1;
    var count = length !== undefined ? length
      : dst.length - (dstOffset || 0);
    var size = count * elem;
    var sync = gl._syncCall({ kind: "getBufferSubData", target: target,
      offset: offset, size: size });
    if (sync) {
      var bytes = gl._b64ToBytes(sync.data);
      new Uint8Array(dst.buffer, dst.byteOffset + (dstOffset || 0) * elem,
        Math.min(size, bytes.length)).set(bytes.subarray(0, size));
      return;
    }
    var request = gl._requestSeq++;
    gl._bufferTargets[request] = { dst: dst, dstOffset: (dstOffset || 0) * elem };
    send({ op: "getBufferSubData", target: target, offset: offset,
      size: size, request: request });
  };
  gl.getBufferParameter = function (target, pname) {
    var bound = gl._boundBuffers[target];
    if (pname === gl.BUFFER_SIZE) {
      return bound ? (gl._bufferSizes[bound._id] || 0) : 0;
    }
    if (pname === gl.BUFFER_USAGE) return gl.STATIC_DRAW;
    return 0;
  };
  gl.isBuffer = function (b) { return !!b && b._kind === "buffer"; };
  // Texturas
  gl.createTexture = function () { var o = obj("texture"); send({ op: "createTexture", id: o._id }); return o; };
  gl.deleteTexture = function (t) { if (t) send({ op: "deleteTexture", id: t._id }); };
  gl.bindTexture = function (target, t) {
    gl._boundTextures[gl._activeUnit] = t;
    send({ op: "bindTexture", target: target, id: idOf(t) });
  };
  gl.activeTexture = function (unit) {
    gl._activeUnit = unit - 0x84C0;
    send({ op: "activeTexture", unit: unit - 0x84C0 });
  };
  function texSourceKind(source) {
    if (!source) return "img";
    if (source._isImageBitmap) return "bitmap";
    if (source.tagName === "VIDEO" || source._kind === "video") return "video";
    if (source.tagName === "CANVAS" || source._isOffscreenCanvas ||
        typeof source.getContext === "function") return "canvas";
    return "img";
  }
  function texSourceNode(source) {
    if (typeof source._node === "number") return source._node;
    if (source._source && typeof source._source._node === "number") {
      return source._source._node;
    }
    return -1;
  }
  function texImage(isSub, args) {
    var target = args[0], level = args[1];
    // Overload com pixels: texImage2D 9-10 args, texSubImage2D 9-10.
    // Overload com fonte: texImage2D 6, texSubImage2D 7.
    var pixelsOverload = args.length >= 9;
    if (pixelsOverload) {
      var w = isSub ? args[4] : args[3], h = isSub ? args[5] : args[4];
      var format = args[6], type = args[7], pixels = args[8];
      var srcOffset = args.length >= 10 ? args[9] : null;
      var bytes = __webgl_bytes(pixels);
      if (isSub) {
        send({ op: "texSubImage2D", target: target, level: level, x: args[2],
          y: args[3], width: w, height: h, format: format, type: type,
          data: bytes ? __webgl_b64(bytes) : "",
          srcOffset: bytes ? null : srcOffset });
      } else {
        send({ op: "texImage2D", target: target, level: level,
          internalFormat: args[2], width: w, height: h, format: format,
          type: type, data: bytes ? __webgl_b64(bytes) : null,
          srcOffset: bytes ? null : srcOffset });
      }
      return;
    }
    // Overload com fonte (img/canvas/bitmap/vídeo/ImageData).
    var internal = isSub ? null : args[2];
    var format2 = isSub ? args[4] : args[3];
    var type2 = isSub ? args[5] : args[4];
    var source = isSub ? args[6] : args[5];
    if (!source) return;
    if (source.data && typeof source.width === "number" &&
        !source._isImageBitmap) {
      // ImageData
      var raw = new Uint8Array(source.data.buffer || source.data,
        source.data.byteOffset || 0, source.data.byteLength);
      if (isSub) {
        send({ op: "texSubImage2D", target: target, level: level, x: args[2],
          y: args[3], width: source.width, height: source.height,
          format: format2, type: type2, data: __webgl_b64(raw) });
      } else {
        send({ op: "texImage2D", target: target, level: level,
          internalFormat: internal, width: source.width,
          height: source.height, format: format2, type: type2,
          data: __webgl_b64(raw) });
      }
      return;
    }
    var node = texSourceNode(source);
    var sw = source.naturalWidth || source.videoWidth || source.width || 0;
    var sh = source.naturalHeight || source.videoHeight || source.height || 0;
    var kind = texSourceKind(source);
    if (isSub) {
      send({ op: "texSubImageNode", target: target, level: level, x: args[2],
        y: args[3], node: node, width: sw, height: sh, kind: kind });
    } else {
      send({ op: "texImageNode", target: target, level: level,
        internalFormat: internal, node: node, width: sw, height: sh,
        kind: kind });
    }
  }
  gl.texImage2D = function () { texImage(false, arguments); };
  gl.texSubImage2D = function () { texImage(true, arguments); };
  gl.texStorage2D = function (target, levels, internal, w, h) {
    send({ op: "texStorage2D", target: target, levels: levels,
      internalFormat: internal, width: w, height: h });
  };
  gl.texParameteri = function (target, pname, param) {
    gl._texParams[target + ":" + pname] = param;
    send({ op: "texParameteri", target: target, pname: pname, param: param });
  };
  gl.texParameterf = function (target, pname, param) {
    gl._texParams[target + ":" + pname] = param;
    send({ op: "texParameterf", target: target, pname: pname, param: param });
  };
  gl.generateMipmap = function (target) { send({ op: "generateMipmap", target: target }); };
  gl.getTexParameter = function (target, pname) {
    var v = gl._texParams[target + ":" + pname];
    if (v !== undefined) return v;
    if (pname === gl.TEXTURE_MAG_FILTER) return gl.LINEAR;
    if (pname === gl.TEXTURE_MIN_FILTER) return gl.NEAREST_MIPMAP_LINEAR;
    if (pname === gl.TEXTURE_WRAP_S || pname === gl.TEXTURE_WRAP_T ||
        pname === gl.TEXTURE_WRAP_R) return gl.REPEAT;
    if (pname === gl.TEXTURE_BASE_LEVEL) return 0;
    if (pname === gl.TEXTURE_MAX_LEVEL) return 1000;
    if (pname === gl.TEXTURE_IMMUTABLE_FORMAT) return false;
    if (pname === gl.TEXTURE_IMMUTABLE_LEVELS) return 0;
    return 0;
  };
  gl.isTexture = function (t) { return !!t && t._kind === "texture"; };
  gl.texImage3D = function (target, level, internal, w, h, depth, border,
      format, type, pixels, srcOffset) {
    var bytes = __webgl_bytes(pixels);
    send({ op: "texImage3D", target: target, level: level,
      internalFormat: internal, width: w, height: h, depth: depth,
      format: format, type: type,
      data: bytes ? __webgl_b64(bytes) : null });
  };
  gl.texSubImage3D = function (target, level, x, y, z, w, h, depth,
      format, type, pixels, srcOffset) {
    var bytes = __webgl_bytes(pixels);
    if (bytes) {
      send({ op: "texSubImage3D", target: target, level: level, x: x, y: y,
        z: z, width: w, height: h, depth: depth, format: format, type: type,
        data: __webgl_b64(bytes) });
    }
  };
  gl.texStorage3D = function (target, levels, internal, w, h, depth) {
    send({ op: "texStorage3D", target: target, levels: levels,
      internalFormat: internal, width: w, height: h, depth: depth });
  };
  gl.copyTexImage2D = function (target, level, internal, x, y, w, h, border) {
    send({ op: "copyTexImage2D", target: target, level: level,
      internalFormat: internal, x: x, y: y, width: w, height: h });
  };
  gl.copyTexSubImage2D = function (target, level, xoff, yoff, x, y, w, h) {
    send({ op: "copyTexSubImage2D", target: target, level: level,
      xoffset: xoff, yoffset: yoff, x: x, y: y, width: w, height: h });
  };
  gl.copyTexSubImage3D = function (target, level, xoff, yoff, zoff, x, y, w, h) {
    send({ op: "copyTexSubImage3D", target: target, level: level,
      xoffset: xoff, yoffset: yoff, zoffset: zoff, x: x, y: y,
      width: w, height: h });
  };
  gl.compressedTexImage2D = function (target, level, internal, w, h, border,
      data, srcOffset, srcLength) {
    var bytes = __webgl_bytes(data);
    if (bytes) {
      send({ op: "compressedTexImage2D", target: target, level: level,
        internalFormat: internal, width: w, height: h,
        data: __webgl_b64(bytes) });
    }
  };
  gl.compressedTexSubImage2D = function (target, level, x, y, w, h, format,
      data, srcOffset, srcLength) {
    var bytes = __webgl_bytes(data);
    if (bytes) {
      send({ op: "compressedTexSubImage2D", target: target, level: level,
        x: x, y: y, width: w, height: h, format: format,
        data: __webgl_b64(bytes) });
    }
  };
  // Sampler objects
  gl.createSampler = function () { var o = obj("sampler"); o._params = {}; send({ op: "createSampler", id: o._id }); return o; };
  gl.deleteSampler = function (s) { if (s) send({ op: "deleteSampler", id: s._id }); };
  gl.bindSampler = function (unit, s) {
    gl._boundSamplers[unit] = s;
    send({ op: "bindSampler", unit: unit, id: idOf(s) });
  };
  gl.samplerParameteri = function (s, pname, param) {
    if (s) { s._params[pname] = param;
      send({ op: "samplerParameteri", sampler: s._id, pname: pname, param: param }); }
  };
  gl.samplerParameterf = function (s, pname, param) {
    if (s) { s._params[pname] = param;
      send({ op: "samplerParameterf", sampler: s._id, pname: pname, param: param }); }
  };
  gl.getSamplerParameter = function (s, pname) {
    if (s && s._params[pname] !== undefined) return s._params[pname];
    if (pname === gl.TEXTURE_MAG_FILTER) return gl.LINEAR;
    if (pname === gl.TEXTURE_MIN_FILTER) return gl.NEAREST_MIPMAP_LINEAR;
    return gl.REPEAT;
  };
  gl.isSampler = function (s) { return !!s && s._kind === "sampler"; };
  // Shaders/programas
  gl.createShader = function (type) {
    var o = obj("shader");
    o._type = type; o._source = ""; o._log = "";
    gl._shaders[o._id] = o;
    send({ op: "createShader", id: o._id, type: type });
    return o;
  };
  gl.deleteShader = function (s) { if (s) send({ op: "deleteShader", id: s._id }); };
  gl.shaderSource = function (s, source) {
    s._source = String(source);
    send({ op: "shaderSource", id: s._id, source: s._source });
  };
  gl.compileShader = function (s) { send({ op: "compileShader", id: s._id }); };
  gl.getShaderParameter = function (s, pname) {
    if (pname === gl.COMPILE_STATUS) return !s._log;
    if (pname === gl.SHADER_TYPE) return s._type;
    return true;
  };
  gl.getShaderInfoLog = function (s) { return s._log || ""; };
  gl.getShaderSource = function (s) { return s._source; };
  gl.isShader = function () { return true; };
  gl.createProgram = function () {
    var o = obj("program");
    o._attached = []; o._log = ""; o._attribs = []; o._uniforms = [];
    gl._programs[o._id] = o;
    send({ op: "createProgram", id: o._id });
    return o;
  };
  gl.deleteProgram = function (p) { if (p) send({ op: "deleteProgram", id: p._id }); };
  gl.attachShader = function (p, s) {
    p._attached.push(s);
    send({ op: "attachShader", program: p._id, shader: s._id });
  };
  gl.detachShader = function (p, s) {
    send({ op: "detachShader", program: p._id, shader: s._id });
  };
  gl.bindAttribLocation = function (p, index, name) {
    send({ op: "bindAttribLocation", program: p._id, index: index, name: String(name) });
  };
  gl.linkProgram = function (p) {
    // Atributos na ordem de declaração ganham locations fixas antes
    // do link: getAttribLocation fica determinístico sem round-trip.
    // layout(location=N) explícito é respeitado.
    p._attribs = [];
    p._uniforms = [];
    p._uniformBlocks = [];
    p._fragOuts = [];
    p._vertexOuts = [];
    p._attached.forEach(function (s) {
      var es300 = s._source.indexOf("#version 300") >= 0;
      if (s._type === gl.VERTEX_SHADER) {
        __webgl_parse_decls(s._source, es300 ? "in" : "attribute")
          .forEach(function (d) { p._attribs.push(d); });
        __webgl_parse_decls(s._source, es300 ? "out" : "varying")
          .forEach(function (d) { p._vertexOuts.push(d); });
      } else if (es300) {
        __webgl_parse_decls(s._source, "out")
          .forEach(function (d) { p._fragOuts.push(d); });
      }
      __webgl_parse_decls(s._source, "uniform").forEach(function (d) {
        if (!p._uniforms.some(function (u) { return u.name === d.name; })) p._uniforms.push(d);
      });
      __webgl_parse_uniform_blocks(s._source).forEach(function (b) {
        if (!p._uniformBlocks.some(function (x) { return x.name === b.name; })) {
          b.binding = 0;
          p._uniformBlocks.push(b);
        }
      });
    });
    var used = {};
    p._attribs.forEach(function (d) {
      if (d.location !== null && d.location !== undefined) used[d.location] = true;
    });
    var next = 0;
    p._attribs.forEach(function (d) {
      if (d.location === null || d.location === undefined) {
        while (used[next]) next++;
        d.location = next;
        used[next] = true;
        send({ op: "bindAttribLocation", program: p._id, index: d.location,
          name: d.name });
      }
    });
    send({ op: "linkProgram", id: p._id });
  };
  gl.transformFeedbackVaryings = function (p, varyings, bufferMode) {
    p._tfVaryings = varyings.slice();
    p._tfBufferMode = bufferMode;
    send({ op: "transformFeedbackVaryings", program: p._id,
      varyings: varyings, bufferMode: bufferMode });
  };
  gl.getTransformFeedbackVarying = function (p, index) {
    var name = (p._tfVaryings || [])[index];
    if (!name) return null;
    var decl = (p._vertexOuts || []).filter(function (d) {
      return d.name === name;
    })[0];
    return { name: name, size: decl ? decl.size : 1,
      type: decl ? (__GL_TYPE_MAP[decl.type] || gl.FLOAT) : gl.FLOAT };
  };
  gl.getFragDataLocation = function (p, name) {
    var outs = p._fragOuts || [];
    for (var i = 0; i < outs.length; i++) {
      if (outs[i].name === name) {
        return outs[i].location !== null && outs[i].location !== undefined
          ? outs[i].location : i;
      }
    }
    return -1;
  };
  gl.getUniformBlockIndex = function (p, name) {
    var blocks = p._uniformBlocks || [];
    for (var i = 0; i < blocks.length; i++) {
      if (blocks[i].name === name) return i;
    }
    return 0xFFFFFFFF;
  };
  gl.uniformBlockBinding = function (p, index, binding) {
    var block = (p._uniformBlocks || [])[index];
    if (!block) return;
    block.binding = binding;
    send({ op: "uniformBlockBinding", program: p._id, name: block.name,
      binding: binding });
  };
  gl.getActiveUniformBlockName = function (p, index) {
    var block = (p._uniformBlocks || [])[index];
    return block ? block.name : null;
  };
  gl.getActiveUniformBlockParameter = function (p, index, pname) {
    var block = (p._uniformBlocks || [])[index];
    if (!block) return 0;
    if (pname === gl.UNIFORM_BLOCK_BINDING) return block.binding || 0;
    if (pname === gl.UNIFORM_BLOCK_DATA_SIZE) {
      // Estimativa std140: 16 bytes por membro (teto usual).
      return block.members.length * 16;
    }
    if (pname === gl.UNIFORM_BLOCK_ACTIVE_UNIFORMS) return block.members.length;
    if (pname === gl.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES) {
      return new Uint32Array(block.members.map(function (_, i) { return i; }));
    }
    if (pname === gl.UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER ||
        pname === gl.UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER) return true;
    return 0;
  };
  gl.getUniformIndices = function (p, names) {
    var all = [];
    (p._uniformBlocks || []).forEach(function (b) {
      b.members.forEach(function (m) { all.push(b.name + "." + m.name); });
    });
    return names.map(function (name) {
      var i = all.indexOf(name);
      return i >= 0 ? i : 0xFFFFFFFF;
    });
  };
  gl.getActiveUniforms = function (p, indices, pname) {
    var members = [];
    (p._uniformBlocks || []).forEach(function (b) {
      b.members.forEach(function (m) { members.push(m); });
    });
    return indices.map(function (i) {
      var m = members[i];
      if (!m) return 0;
      if (pname === gl.UNIFORM_TYPE) return __GL_TYPE_MAP[m.type] || gl.FLOAT;
      if (pname === gl.UNIFORM_SIZE) return m.size;
      if (pname === gl.UNIFORM_OFFSET) return i * 16;
      if (pname === gl.UNIFORM_BLOCK_INDEX) return 0;
      if (pname === gl.UNIFORM_ARRAY_STRIDE) return m.size > 1 ? 16 : 0;
      if (pname === gl.UNIFORM_MATRIX_STRIDE) return 16;
      if (pname === gl.UNIFORM_IS_ROW_MAJOR) return false;
      return 0;
    });
  };
  gl.validateProgram = function () {};
  gl.useProgram = function (p) {
    gl._currentProgram = p;
    send({ op: "useProgram", id: idOf(p) });
  };
  gl.getProgramParameter = function (p, pname) {
    if (pname === gl.LINK_STATUS) return !p._log;
    if (pname === gl.VALIDATE_STATUS) return true;
    if (pname === gl.DELETE_STATUS) return false;
    if (pname === gl.ACTIVE_ATTRIBUTES) return p._attribs.length;
    if (pname === gl.ACTIVE_UNIFORMS) return p._uniforms.length;
    if (pname === gl.ATTACHED_SHADERS) return p._attached.length;
    if (pname === gl.ACTIVE_UNIFORM_BLOCKS) {
      return (p._uniformBlocks || []).length;
    }
    if (pname === gl.TRANSFORM_FEEDBACK_BUFFER_MODE) {
      return p._tfBufferMode || gl.INTERLEAVED_ATTRIBS;
    }
    if (pname === gl.TRANSFORM_FEEDBACK_VARYINGS) {
      return (p._tfVaryings || []).length;
    }
    return true;
  };
  gl.getProgramInfoLog = function (p) { return p._log || ""; };
  gl.isProgram = function () { return true; };
  gl.getAttachedShaders = function (p) { return p._attached.slice(); };
  gl.getAttribLocation = function (p, name) {
    for (var i = 0; i < p._attribs.length; i++) {
      if (p._attribs[i].name === name) {
        return p._attribs[i].location !== undefined &&
          p._attribs[i].location !== null ? p._attribs[i].location : i;
      }
    }
    return -1;
  };
  gl.getActiveAttrib = function (p, index) {
    var d = p._attribs[index];
    if (!d) return null;
    return { name: d.name, size: d.size, type: __GL_TYPE_MAP[d.type] || gl.FLOAT };
  };
  gl.getUniformLocation = function (p, name) {
    var found = p._uniforms.some(function (u) {
      return u.name === name || (u.name + "[0]") === name;
    });
    if (!found && p._uniforms.length) {
      // Uniform otimizado p/ fora ou nome com índice: devolve objeto
      // mesmo assim (backend ignora location ausente, igual ao GL).
    }
    return { _program: p._id, _name: String(name) };
  };
  gl.getActiveUniform = function (p, index) {
    var d = p._uniforms[index];
    if (!d) return null;
    return { name: d.size > 1 ? d.name + "[0]" : d.name, size: d.size,
      type: __GL_TYPE_MAP[d.type] || gl.FLOAT };
  };
  gl.getUniform = function (p, loc) {
    if (!loc) return 0;
    var v = gl._uniformValues[loc._program + ":" + loc._name];
    return v === undefined ? 0 : v;
  };
  function uniform(kind) {
    return function (loc) {
      if (!loc) return;
      var values = [];
      for (var i = 1; i < arguments.length; i++) {
        var a = arguments[i];
        if (typeof a === "number") values.push(a);
        else if (a && typeof a.length === "number") {
          for (var j = 0; j < a.length; j++) values.push(a[j]);
        }
      }
      gl._uniformValues[loc._program + ":" + loc._name] =
        values.length === 1 ? values[0] : values.slice();
      send({ op: "uniform", program: loc._program, name: loc._name,
        kind: kind, values: values });
    };
  }
  ["uniform1f","uniform2f","uniform3f","uniform4f","uniform1fv","uniform2fv",
   "uniform3fv","uniform4fv"].forEach(function (n) { gl[n] = uniform("float"); });
  ["uniform1i","uniform2i","uniform3i","uniform4i","uniform1iv","uniform2iv",
   "uniform3iv","uniform4iv"].forEach(function (n) { gl[n] = uniform("int"); });
  ["uniform1ui","uniform2ui","uniform3ui","uniform4ui","uniform1uiv","uniform2uiv",
   "uniform3uiv","uniform4uiv"].forEach(function (n) { gl[n] = uniform("uint"); });
  function uniformMatrix(name, cols, rows) {
    gl[name] = function (loc, transpose, values, srcOffset, srcLength) {
      if (!loc) return;
      var arr = Array.prototype.slice.call(values);
      if (srcOffset || srcLength !== undefined) {
        arr = arr.slice(srcOffset || 0,
          srcLength !== undefined ? (srcOffset || 0) + srcLength : undefined);
      }
      send({ op: "uniform", program: loc._program, name: loc._name,
        kind: "matrix", transpose: !!transpose, shape: [cols, rows],
        values: arr });
    };
  }
  [["uniformMatrix2fv",2,2],["uniformMatrix3fv",3,3],["uniformMatrix4fv",4,4],
   ["uniformMatrix2x3fv",2,3],["uniformMatrix3x2fv",3,2],
   ["uniformMatrix2x4fv",2,4],["uniformMatrix4x2fv",4,2],
   ["uniformMatrix3x4fv",3,4],["uniformMatrix4x3fv",4,3]
  ].forEach(function (entry) { uniformMatrix(entry[0], entry[1], entry[2]); });
  // Atributos
  gl.vertexAttribPointer = function (index, size, type, normalized, stride, offset) {
    gl._attribState[index] = { size: size, type: type, stride: stride,
      offset: offset, normalized: !!normalized,
      buffer: gl._boundBuffers[gl.ARRAY_BUFFER] || null };
    send({ op: "vertexAttribPointer", index: index, size: size, type: type,
      normalized: !!normalized, stride: stride, offset: offset });
  };
  gl.vertexAttribIPointer = function (index, size, type, stride, offset) {
    gl._attribState[index] = { size: size, type: type, stride: stride,
      offset: offset, integer: true,
      buffer: gl._boundBuffers[gl.ARRAY_BUFFER] || null };
    send({ op: "vertexAttribIPointer", index: index, size: size, type: type,
      stride: stride, offset: offset });
  };
  gl.enableVertexAttribArray = function (i) {
    (gl._attribState[i] = gl._attribState[i] || {}).enabled = true;
    send({ op: "enableVertexAttribArray", index: i });
  };
  gl.disableVertexAttribArray = function (i) {
    (gl._attribState[i] = gl._attribState[i] || {}).enabled = false;
    send({ op: "disableVertexAttribArray", index: i });
  };
  gl.vertexAttribDivisor = function (i, d) {
    (gl._attribState[i] = gl._attribState[i] || {}).divisor = d;
    send({ op: "vertexAttribDivisor", index: i, divisor: d });
  };
  function attribConst(n) {
    gl["vertexAttrib" + n + "f"] = function (index) {
      var values = [0, 0, 0, 1];
      for (var i = 0; i < n; i++) values[i] = arguments[i + 1];
      send({ op: "vertexAttribConst", index: index, values: values });
    };
    gl["vertexAttrib" + n + "fv"] = function (index, v) {
      var values = [0, 0, 0, 1];
      for (var i = 0; i < Math.min(n, v.length); i++) values[i] = v[i];
      send({ op: "vertexAttribConst", index: index, values: values });
    };
  }
  [1, 2, 3, 4].forEach(attribConst);
  function attribIConst(n, unsigned) {
    gl["vertexAttribI" + n + (unsigned ? "ui" : "i")] = function (index) {
      var values = [0, 0, 0, 1];
      for (var i = 0; i < n; i++) values[i] = arguments[i + 1] | 0;
      send({ op: "vertexAttribIConst", index: index, values: values,
        unsigned: unsigned });
    };
    gl["vertexAttribI" + n + (unsigned ? "uiv" : "iv")] = function (index, v) {
      var values = [0, 0, 0, 1];
      for (var i = 0; i < Math.min(n, v.length); i++) values[i] = v[i] | 0;
      send({ op: "vertexAttribIConst", index: index, values: values,
        unsigned: unsigned });
    };
  }
  [1, 2, 3, 4].forEach(function (n) {
    attribIConst(n, false);
    attribIConst(n, true);
  });
  gl.getVertexAttrib = function (index, pname) {
    var st = gl._attribState[index] || {};
    if (pname === gl.VERTEX_ATTRIB_ARRAY_ENABLED) return !!st.enabled;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_SIZE) return st.size || 4;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_STRIDE) return st.stride || 0;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_TYPE) return st.type || gl.FLOAT;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_NORMALIZED) return !!st.normalized;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_INTEGER) return !!st.integer;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_DIVISOR) return st.divisor || 0;
    if (pname === gl.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) return st.buffer || null;
    if (pname === gl.CURRENT_VERTEX_ATTRIB) return new Float32Array([0, 0, 0, 1]);
    return 0;
  };
  gl.getVertexAttribOffset = function (index) {
    var st = gl._attribState[index];
    return st ? st.offset : 0;
  };
  // Framebuffer/renderbuffer/VAO
  gl.createFramebuffer = function () { var o = obj("framebuffer"); send({ op: "createFramebuffer", id: o._id }); return o; };
  gl.deleteFramebuffer = function (f) { if (f) send({ op: "deleteFramebuffer", id: f._id }); };
  gl.bindFramebuffer = function (target, f) {
    if (target === gl.DRAW_FRAMEBUFFER) gl._boundFbs.draw = f;
    else if (target === gl.READ_FRAMEBUFFER) gl._boundFbs.read = f;
    else { gl._boundFbs.draw = f; gl._boundFbs.read = f; }
    send({ op: "bindFramebuffer", target: target, id: idOf(f) });
  };
  function fbForTarget(target) {
    return target === gl.READ_FRAMEBUFFER ? gl._boundFbs.read : gl._boundFbs.draw;
  }
  gl.framebufferTexture2D = function (target, attachment, texTarget, texture, level) {
    var fb = fbForTarget(target);
    if (fb) {
      (gl._fbAttachments[fb._id] = gl._fbAttachments[fb._id] || {})[attachment] =
        texture ? { kind: "texture", obj: texture, level: level } : null;
    }
    send({ op: "framebufferTexture2D", target: target, attachment: attachment,
      texTarget: texTarget, texture: idOf(texture), level: level });
  };
  gl.framebufferTextureLayer = function (target, attachment, texture, level, layer) {
    var fb = fbForTarget(target);
    if (fb) {
      (gl._fbAttachments[fb._id] = gl._fbAttachments[fb._id] || {})[attachment] =
        texture ? { kind: "texture", obj: texture, level: level, layer: layer } : null;
    }
    send({ op: "framebufferTextureLayer", target: target,
      attachment: attachment, texture: idOf(texture), level: level,
      layer: layer });
  };
  gl.framebufferRenderbuffer = function (target, attachment, rbTarget, rb) {
    var fb = fbForTarget(target);
    if (fb) {
      (gl._fbAttachments[fb._id] = gl._fbAttachments[fb._id] || {})[attachment] =
        rb ? { kind: "renderbuffer", obj: rb } : null;
    }
    send({ op: "framebufferRenderbuffer", target: target, attachment: attachment,
      renderbuffer: idOf(rb) });
  };
  gl.checkFramebufferStatus = function (target) {
    var fb = fbForTarget(target);
    if (!fb) return gl.FRAMEBUFFER_COMPLETE;
    var attachments = gl._fbAttachments[fb._id] || {};
    var any = Object.keys(attachments).some(function (k) { return attachments[k]; });
    return any ? gl.FRAMEBUFFER_COMPLETE
      : gl.FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
  };
  gl.getFramebufferAttachmentParameter = function (target, attachment, pname) {
    var fb = fbForTarget(target);
    var att = fb ? (gl._fbAttachments[fb._id] || {})[attachment] : null;
    if (pname === gl.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE) {
      return att ? (att.kind === "texture" ? gl.TEXTURE : gl.RENDERBUFFER) : gl.NONE;
    }
    if (pname === gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) {
      return att ? att.obj : null;
    }
    if (pname === gl.FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL) {
      return att ? (att.level || 0) : 0;
    }
    if (pname === gl.FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER) {
      return att ? (att.layer || 0) : 0;
    }
    return 0;
  };
  gl.isFramebuffer = function (f) { return !!f && f._kind === "framebuffer"; };
  gl.drawBuffers = function (buffers) {
    gl._drawBuffers = buffers.slice();
    send({ op: "drawBuffers", buffers: buffers });
  };
  gl.readBuffer = function (src) {
    gl._readBuffer = src;
    send({ op: "readBuffer", src: src });
  };
  gl.clearBufferfv = function (buffer, drawbuffer, values, srcOffset) {
    var v = Array.prototype.slice.call(values, srcOffset || 0, (srcOffset || 0) + 4);
    while (v.length < 4) v.push(0);
    send({ op: "clearBufferfv", buffer: buffer, drawbuffer: drawbuffer, values: v });
  };
  gl.clearBufferiv = function (buffer, drawbuffer, values, srcOffset) {
    var v = Array.prototype.slice.call(values, srcOffset || 0, (srcOffset || 0) + 4);
    while (v.length < 4) v.push(0);
    send({ op: "clearBufferiv", buffer: buffer, drawbuffer: drawbuffer, values: v });
  };
  gl.clearBufferuiv = function (buffer, drawbuffer, values, srcOffset) {
    var v = Array.prototype.slice.call(values, srcOffset || 0, (srcOffset || 0) + 4);
    while (v.length < 4) v.push(0);
    send({ op: "clearBufferuiv", buffer: buffer, drawbuffer: drawbuffer, values: v });
  };
  gl.clearBufferfi = function (buffer, drawbuffer, depth, stencil) {
    send({ op: "clearBufferfi", depth: depth, stencil: stencil });
  };
  gl.blitFramebuffer = function (sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
    send({ op: "blitFramebuffer", src: [sx0, sy0, sx1, sy1],
      dst: [dx0, dy0, dx1, dy1], mask: mask, filter: filter });
  };
  gl.invalidateFramebuffer = function (target, attachments) {
    send({ op: "invalidateFramebuffer", target: target, attachments: attachments });
  };
  gl.invalidateSubFramebuffer = function (target, attachments, x, y, w, h) {
    send({ op: "invalidateSubFramebuffer", target: target,
      attachments: attachments, x: x, y: y, width: w, height: h });
  };
  gl.createRenderbuffer = function () { var o = obj("renderbuffer"); send({ op: "createRenderbuffer", id: o._id }); return o; };
  gl.deleteRenderbuffer = function (r) { if (r) send({ op: "deleteRenderbuffer", id: r._id }); };
  gl.bindRenderbuffer = function (target, r) {
    gl._boundRb = r;
    send({ op: "bindRenderbuffer", id: idOf(r) });
  };
  gl.renderbufferStorage = function (target, internal, w, h) {
    if (gl._boundRb) {
      gl._rbParams[gl._boundRb._id] = { internal: internal, width: w,
        height: h, samples: 0 };
    }
    send({ op: "renderbufferStorage", internalFormat: internal, width: w, height: h });
  };
  gl.renderbufferStorageMultisample = function (target, samples, internal, w, h) {
    if (gl._boundRb) {
      gl._rbParams[gl._boundRb._id] = { internal: internal, width: w,
        height: h, samples: samples };
    }
    send({ op: "renderbufferStorageMultisample", samples: samples,
      internalFormat: internal, width: w, height: h });
  };
  gl.getRenderbufferParameter = function (target, pname) {
    var p = gl._boundRb ? gl._rbParams[gl._boundRb._id] : null;
    if (!p) return 0;
    if (pname === gl.RENDERBUFFER_WIDTH) return p.width;
    if (pname === gl.RENDERBUFFER_HEIGHT) return p.height;
    if (pname === gl.RENDERBUFFER_INTERNAL_FORMAT) return p.internal;
    if (pname === gl.RENDERBUFFER_SAMPLES) return p.samples;
    return 0;
  };
  gl.isRenderbuffer = function (r) { return !!r && r._kind === "renderbuffer"; };
  gl.createVertexArray = function () { var o = obj("vertexArray"); send({ op: "createVertexArray", id: o._id }); return o; };
  gl.deleteVertexArray = function (a) { if (a) send({ op: "deleteVertexArray", id: a._id }); };
  gl.bindVertexArray = function (a) {
    gl._boundVao = a;
    send({ op: "bindVertexArray", id: idOf(a) });
  };
  gl.isVertexArray = function (a) { return !!a && a._kind === "vertexArray"; };
  // Transform feedback
  gl.createTransformFeedback = function () { var o = obj("transformFeedback"); send({ op: "createTransformFeedback", id: o._id }); return o; };
  gl.deleteTransformFeedback = function (tf) { if (tf) send({ op: "deleteTransformFeedback", id: tf._id }); };
  gl.bindTransformFeedback = function (target, tf) {
    gl._boundTf = tf;
    send({ op: "bindTransformFeedback", id: idOf(tf) });
  };
  gl.beginTransformFeedback = function (mode) {
    gl._tfActive = true;
    send({ op: "beginTransformFeedback", primitiveMode: mode });
  };
  gl.endTransformFeedback = function () {
    gl._tfActive = false;
    send({ op: "endTransformFeedback" });
  };
  gl.pauseTransformFeedback = function () { send({ op: "pauseTransformFeedback" }); };
  gl.resumeTransformFeedback = function () { send({ op: "resumeTransformFeedback" }); };
  gl.isTransformFeedback = function (tf) {
    return !!tf && tf._kind === "transformFeedback";
  };
  // Queries
  gl.createQuery = function () { var o = obj("query"); send({ op: "createQuery", id: o._id }); return o; };
  gl.deleteQuery = function (q) { if (q) send({ op: "deleteQuery", id: q._id }); };
  gl.beginQuery = function (target, q) {
    if (q) q._target = target;
    send({ op: "beginQuery", target: target, id: q._id });
  };
  gl.endQuery = function (target) { send({ op: "endQuery", target: target }); };
  gl.queryCounter = function (q, target) {
    if (q) q._target = target;
    send({ op: "queryCounter", id: q._id, target: target });
  };
  gl.getQuery = function (target, pname) {
    if (pname === gl.CURRENT_QUERY) return null;
    return 0;
  };
  gl.getQueryParameter = function (q, pname) {
    if (!q) return 0;
    var sync = gl._syncCall({ kind: "getQueryParameter", id: q._id });
    if (sync) {
      gl._queryCache[q._id] = { available: sync.available, result: sync.result };
    }
    var cached = gl._queryCache[q._id];
    if (pname === gl.QUERY_RESULT_AVAILABLE) {
      return cached ? !!cached.available : false;
    }
    if (pname === gl.QUERY_RESULT) return cached ? cached.result : 0;
    return 0;
  };
  gl.isQuery = function (q) { return !!q && q._kind === "query"; };
  // Sync objects
  gl.fenceSync = function (condition, flags) {
    var o = obj("sync");
    send({ op: "fenceSync", id: o._id, condition: condition, flags: flags });
    return o;
  };
  gl.deleteSync = function (s) { if (s) send({ op: "deleteSync", id: s._id }); };
  gl.clientWaitSync = function (s, flags, timeout) {
    if (!s) return gl.WAIT_FAILED;
    var sync = gl._syncCall({ kind: "clientWaitSync", id: s._id,
      flags: flags, timeout: timeout });
    if (sync) {
      gl._syncCache[s._id] = sync.status;
      return sync.status;
    }
    send({ op: "clientWaitSync", id: s._id, flags: flags, timeout: timeout });
    var cached = gl._syncCache[s._id];
    return cached !== undefined ? cached : gl.TIMEOUT_EXPIRED;
  };
  gl.waitSync = function (s, flags, timeout) {
    if (s) send({ op: "waitSync", id: s._id, flags: flags, timeout: timeout });
  };
  gl.getSyncParameter = function (s, pname) {
    if (!s) return 0;
    if (pname === gl.OBJECT_TYPE) return gl.SYNC_FENCE;
    if (pname === gl.SYNC_CONDITION) return gl.SYNC_GPU_COMMANDS_COMPLETE;
    if (pname === gl.SYNC_FLAGS) return 0;
    if (pname === gl.SYNC_STATUS) {
      var cached = gl._syncCache[s._id];
      return cached === gl.ALREADY_SIGNALED || cached === gl.CONDITION_SATISFIED
        ? gl.SIGNALED : gl.UNSIGNALED;
    }
    return 0;
  };
  gl.isSync = function (s) { return !!s && s._kind === "sync"; };
  // Estado
  gl.viewport = function (x, y, w, h) { send({ op: "viewport", x: x, y: y, width: w, height: h }); };
  gl.scissor = function (x, y, w, h) { send({ op: "scissor", x: x, y: y, width: w, height: h }); };
  gl.clearColor = function (r, g, b, a) { send({ op: "clearColor", r: r, g: g, b: b, a: a }); };
  gl.clearDepth = function (d) { send({ op: "clearDepth", depth: d }); };
  gl.clearStencil = function (s) { send({ op: "clearStencil", s: s }); };
  gl.clear = function (mask) { send({ op: "clear", mask: mask }); };
  gl.enable = function (cap) {
    gl._enables[cap] = true;
    send({ op: "enable", cap: cap });
  };
  gl.disable = function (cap) {
    gl._enables[cap] = false;
    send({ op: "disable", cap: cap });
  };
  gl.isEnabled = function (cap) { return !!gl._enables[cap]; };
  gl.blendFunc = function (s, d) { send({ op: "blendFunc", src: s, dst: d }); };
  gl.blendFuncSeparate = function (sr, dr, sa, da) {
    send({ op: "blendFuncSeparate", srcRGB: sr, dstRGB: dr, srcAlpha: sa, dstAlpha: da });
  };
  gl.blendEquation = function (m) { send({ op: "blendEquation", mode: m }); };
  gl.blendEquationSeparate = function (modeRGB, modeAlpha) {
    send({ op: "blendEquationSeparate", modeRGB: modeRGB, modeAlpha: modeAlpha });
  };
  gl.blendColor = function (r, g, b, a) { send({ op: "blendColor", r: r, g: g, b: b, a: a }); };
  gl.depthFunc = function (f) { send({ op: "depthFunc", func: f }); };
  gl.depthMask = function (f) { send({ op: "depthMask", flag: !!f }); };
  gl.depthRange = function (n, f) { send({ op: "depthRange", near: n, far: f }); };
  gl.cullFace = function (m) { send({ op: "cullFace", mode: m }); };
  gl.frontFace = function (m) { send({ op: "frontFace", mode: m }); };
  gl.stencilFunc = function (f, ref, mask) { send({ op: "stencilFunc", func: f, ref: ref, mask: mask }); };
  gl.stencilFuncSeparate = function (face, f, ref, mask) {
    send({ op: "stencilFuncSeparate", face: face, func: f, ref: ref, mask: mask });
  };
  gl.stencilOp = function (fail, zfail, zpass) { send({ op: "stencilOp", fail: fail, zfail: zfail, zpass: zpass }); };
  gl.stencilOpSeparate = function (face, fail, zfail, zpass) {
    send({ op: "stencilOpSeparate", face: face, fail: fail, zfail: zfail,
      zpass: zpass });
  };
  gl.stencilMask = function (mask) { send({ op: "stencilMask", mask: mask }); };
  gl.stencilMaskSeparate = function (face, mask) {
    send({ op: "stencilMaskSeparate", face: face, mask: mask });
  };
  gl.colorMask = function (r, g, b, a) { send({ op: "colorMask", r: !!r, g: !!g, b: !!b, a: !!a }); };
  gl.polygonOffset = function (f, u) { send({ op: "polygonOffset", factor: f, units: u }); };
  gl.lineWidth = function (w) { send({ op: "lineWidth", width: w }); };
  gl.pixelStorei = function (pname, param) {
    gl._pixelStore[pname] = param;
    send({ op: "pixelStorei", pname: pname, param: param });
  };
  gl.hint = function () {};
  gl.sampleCoverage = function (value, invert) {
    send({ op: "sampleCoverage", value: value, invert: !!invert });
  };
  // Draw
  gl.drawArrays = function (mode, first, count) {
    send({ op: "drawArrays", mode: mode, first: first, count: count });
  };
  gl.drawElements = function (mode, count, type, offset) {
    send({ op: "drawElements", mode: mode, count: count, type: type, offset: offset });
  };
  gl.drawArraysInstanced = function (mode, first, count, instances) {
    send({ op: "drawArraysInstanced", mode: mode, first: first, count: count, instances: instances });
  };
  gl.drawElementsInstanced = function (mode, count, type, offset, instances) {
    send({ op: "drawElementsInstanced", mode: mode, count: count, type: type,
      offset: offset, instances: instances });
  };
  gl.drawRangeElements = function (mode, start, end, count, type, offset) {
    send({ op: "drawRangeElements", mode: mode, start: start, end: end,
      count: count, type: type, offset: offset });
  };
  gl.readPixels = function (x, y, w, h, format, type, pixels, dstOffset) {
    var request = gl._requestSeq++;
    var isPbo = !pixels || typeof pixels === "number";
    var offset = isPbo ? (typeof pixels === "number" ? pixels : 0) : null;
    if (!isPbo) {
      // Síncrono de verdade se o motor registrou o hook; senão o
      // host preenche depois via __webgl_read_pixels[_request].
      var sync = gl._syncCall({ kind: "readPixels", x: x, y: y, width: w,
        height: h, format: format, type: type, request: request });
      if (sync) {
        var bytes = gl._b64ToBytes(sync.data);
        var elem = pixels.BYTES_PER_ELEMENT || 1;
        var start = (dstOffset || 0) * elem;
        new Uint8Array(pixels.buffer, pixels.byteOffset + start,
          Math.min(bytes.length, pixels.byteLength - start))
          .set(bytes.subarray(0, pixels.byteLength - start));
        return;
      }
      gl._readPixelsTarget = pixels;
      gl._readTargets[request] = { dst: pixels, dstOffset: dstOffset || 0 };
    }
    send({ op: "readPixels", x: x, y: y, width: w, height: h,
      format: format, type: type, offset: offset, request: request });
  };
  gl.flush = function () { send({ op: "flush" }); };
  gl.finish = function () { send({ op: "finish" }); };
  gl.getError = function () { return gl._errors.length ? gl._errors.shift() : 0; };
  gl.getParameter = function (pname) {
    switch (pname) {
      case gl.VERSION: return version >= 2 ? "WebGL 2.0" : "WebGL 1.0";
      case gl.SHADING_LANGUAGE_VERSION:
        return version >= 2 ? "WebGL GLSL ES 3.00" : "WebGL GLSL ES 1.0";
      case gl.VENDOR: return "telegram-rust";
      case gl.RENDERER: return "telegram-rust miniapp (glow)";
      case gl.MAX_TEXTURE_SIZE: return 4096;
      case gl.MAX_CUBE_MAP_TEXTURE_SIZE: return 4096;
      case gl.MAX_3D_TEXTURE_SIZE: return 2048;
      case gl.MAX_ARRAY_TEXTURE_LAYERS: return 256;
      case gl.MAX_RENDERBUFFER_SIZE: return 4096;
      case gl.MAX_VERTEX_ATTRIBS: return 16;
      case gl.MAX_TEXTURE_IMAGE_UNITS: return 16;
      case gl.MAX_VERTEX_TEXTURE_IMAGE_UNITS: return 16;
      case gl.MAX_COMBINED_TEXTURE_IMAGE_UNITS: return 32;
      case gl.MAX_VERTEX_UNIFORM_VECTORS: return 224;
      case gl.MAX_FRAGMENT_UNIFORM_VECTORS: return 224;
      case gl.MAX_VERTEX_UNIFORM_COMPONENTS: return 896;
      case gl.MAX_FRAGMENT_UNIFORM_COMPONENTS: return 896;
      case gl.MAX_VARYING_VECTORS: return 15;
      case gl.MAX_VARYING_COMPONENTS: return 60;
      case gl.MAX_VERTEX_OUTPUT_COMPONENTS: return 64;
      case gl.MAX_FRAGMENT_INPUT_COMPONENTS: return 60;
      case gl.MAX_DRAW_BUFFERS: return 8;
      case gl.MAX_COLOR_ATTACHMENTS: return 8;
      case gl.MAX_SAMPLES: return 8;
      case gl.MAX_UNIFORM_BUFFER_BINDINGS: return 24;
      case gl.MAX_UNIFORM_BLOCK_SIZE: return 65536;
      case gl.UNIFORM_BUFFER_OFFSET_ALIGNMENT: return 256;
      case gl.MAX_VERTEX_UNIFORM_BLOCKS: return 12;
      case gl.MAX_FRAGMENT_UNIFORM_BLOCKS: return 12;
      case gl.MAX_COMBINED_UNIFORM_BLOCKS: return 24;
      case gl.MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: return 64;
      case gl.MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: return 4;
      case gl.MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: return 4;
      case gl.MAX_ELEMENT_INDEX: return 0xFFFFFF;
      case gl.MAX_ELEMENTS_VERTICES: return 1048576;
      case gl.MAX_ELEMENTS_INDICES: return 1048576;
      case gl.MAX_TEXTURE_LOD_BIAS: return 2;
      case gl.MIN_PROGRAM_TEXEL_OFFSET: return -8;
      case gl.MAX_PROGRAM_TEXEL_OFFSET: return 7;
      case gl.MAX_SERVER_WAIT_TIMEOUT: return 0;
      case gl.MAX_CLIENT_WAIT_TIMEOUT_WEBGL: return 100000000;
      case gl.MAX_TEXTURE_MAX_ANISOTROPY_EXT: return 16;
      case gl.VIEWPORT: return new Int32Array([0, 0, canvas.width, canvas.height]);
      case gl.SCISSOR_BOX: return new Int32Array([0, 0, canvas.width, canvas.height]);
      case gl.MAX_VIEWPORT_DIMS: return new Int32Array([4096, 4096]);
      case gl.ALIASED_LINE_WIDTH_RANGE: return new Float32Array([1, 1]);
      case gl.ALIASED_POINT_SIZE_RANGE: return new Float32Array([1, 1024]);
      case gl.RED_BITS: case gl.GREEN_BITS: case gl.BLUE_BITS:
      case gl.ALPHA_BITS: return 8;
      case gl.DEPTH_BITS: return 24;
      case gl.STENCIL_BITS: return 8;
      case gl.SUBPIXEL_BITS: return 4;
      case gl.SAMPLE_BUFFERS: return 0;
      case gl.SAMPLES: return 0;
      case gl.ACTIVE_TEXTURE: return gl.TEXTURE0 + gl._activeUnit;
      case gl.CURRENT_PROGRAM: return gl._currentProgram;
      case gl.FRAMEBUFFER_BINDING: case 0x8CA9: return gl._boundFbs.draw || null;
      case 0x8CA8: return gl._boundFbs.read || null;
      case gl.RENDERBUFFER_BINDING: return gl._boundRb;
      case gl.VERTEX_ARRAY_BINDING: return gl._boundVao;
      case gl.TRANSFORM_FEEDBACK_BINDING: return gl._boundTf;
      case gl.TRANSFORM_FEEDBACK_ACTIVE: return gl._tfActive;
      case gl.READ_BUFFER:
        return gl._readBuffer !== null && gl._readBuffer !== undefined
          ? gl._readBuffer
          : (gl._boundFbs.read ? gl.COLOR_ATTACHMENT0 : gl.BACK);
      case gl.DRAW_BUFFER0:
        return gl._drawBuffers ? gl._drawBuffers[0]
          : (gl._boundFbs.draw ? gl.COLOR_ATTACHMENT0 : gl.BACK);
      case gl.UNPACK_ALIGNMENT: case gl.PACK_ALIGNMENT:
        return gl._pixelStore[pname] || 4;
      case gl.UNPACK_FLIP_Y_WEBGL: case gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL:
        return !!gl._pixelStore[pname];
      case gl.GPU_DISJOINT_EXT: return false;
      default:
        if (pname >= gl.DRAW_BUFFER0 && pname <= gl.DRAW_BUFFER0 + 7) {
          var i = pname - gl.DRAW_BUFFER0;
          return gl._drawBuffers && gl._drawBuffers[i] !== undefined
            ? gl._drawBuffers[i] : gl.NONE;
        }
        if (gl._pixelStore[pname] !== undefined) return gl._pixelStore[pname];
        return 0;
    }
  };
  gl.getIndexedParameter = function (target, index) {
    if (target === gl.UNIFORM_BUFFER_BINDING ||
        target === gl.TRANSFORM_FEEDBACK_BUFFER_BINDING) return null;
    if (target === gl.UNIFORM_BUFFER_START ||
        target === gl.UNIFORM_BUFFER_SIZE ||
        target === gl.TRANSFORM_FEEDBACK_BUFFER_START ||
        target === gl.TRANSFORM_FEEDBACK_BUFFER_SIZE) return 0;
    return 0;
  };
  gl.getInternalformatParameter = function (target, internalformat, pname) {
    if (pname === 0x80A9) return new Int32Array([8, 4, 2, 1, 0]); // SAMPLES
    return new Int32Array(0);
  };
  gl.getShaderPrecisionFormat = function () {
    return { rangeMin: 127, rangeMax: 127, precision: 23 };
  };
  canvas._glctx = gl;
  __webgl_contexts.push(gl);
  return gl;
}
function __webgl_flush_all() {
  __webgl_contexts.forEach(function (gl) {
    if (!gl._queue.length) return;
    var batch = gl._queue;
    gl._queue = [];
    gl.drawingBufferWidth = gl.canvas.width;
    gl.drawingBufferHeight = gl.canvas.height;
    __dom_mutations.push({ kind: "webgl", node: gl.canvas._node,
      value: JSON.stringify({ width: gl.canvas.width, height: gl.canvas.height,
        version: gl._version, commands: batch }) });
  });
}
function __webgl_find(node) {
  for (var i = 0; i < __webgl_contexts.length; i++) {
    if (__webgl_contexts[i].canvas._node === node) return __webgl_contexts[i];
  }
  return null;
}
function __webgl_shader_log(node, id, log) {
  var gl = __webgl_find(node);
  if (gl && gl._shaders[id]) gl._shaders[id]._log = log;
}
function __webgl_program_log(node, id, log) {
  var gl = __webgl_find(node);
  if (gl && gl._programs[id]) gl._programs[id]._log = log;
}
function __webgl_errors(node, json) {
  var gl = __webgl_find(node);
  if (!gl) return;
  try { gl._errors = gl._errors.concat(JSON.parse(json)); } catch (e) {}
}
function __webgl_read_pixels(node, base64) {
  var gl = __webgl_find(node);
  if (!gl || !gl._readPixelsTarget) return;
  var bytes = gl._b64ToBytes(base64);
  var target = gl._readPixelsTarget;
  new Uint8Array(target.buffer, target.byteOffset, target.byteLength)
    .set(bytes.subarray(0, target.byteLength));
}
function __webgl_read_pixels_request(node, request, base64) {
  var gl = __webgl_find(node);
  if (!gl) return;
  var entry = gl._readTargets[request];
  if (!entry) return;
  delete gl._readTargets[request];
  var bytes = gl._b64ToBytes(base64);
  var elem = entry.dst.BYTES_PER_ELEMENT || 1;
  var start = entry.dstOffset * elem;
  new Uint8Array(entry.dst.buffer, entry.dst.byteOffset + start,
    Math.min(bytes.length, entry.dst.byteLength - start))
    .set(bytes.subarray(0, entry.dst.byteLength - start));
}
function __webgl_buffer_sub_data(node, request, base64) {
  var gl = __webgl_find(node);
  if (!gl) return;
  var entry = gl._bufferTargets[request];
  if (!entry) return;
  delete gl._bufferTargets[request];
  var bytes = gl._b64ToBytes(base64);
  new Uint8Array(entry.dst.buffer, entry.dst.byteOffset + entry.dstOffset,
    Math.min(bytes.length, entry.dst.byteLength - entry.dstOffset))
    .set(bytes.subarray(0, entry.dst.byteLength - entry.dstOffset));
}
function __webgl_query_result(node, id, available, result) {
  var gl = __webgl_find(node);
  if (gl) gl._queryCache[id] = { available: !!available, result: result };
}
function __webgl_sync_result(node, id, status) {
  var gl = __webgl_find(node);
  if (gl) gl._syncCache[id] = status;
}
// ImageBitmap/OffscreenCanvas mínimos p/ texImage2D (o host resolve
// o nó da fonte; bitmap de ImageData carrega os pixels).
if (typeof createImageBitmap !== "function") {
  var createImageBitmap = function (source) {
    var bitmap = { _isImageBitmap: true, _source: source,
      width: source.naturalWidth || source.videoWidth || source.width || 0,
      height: source.naturalHeight || source.videoHeight || source.height || 0,
      _node: typeof source._node === "number" ? source._node : -1,
      close: function () {} };
    if (source.data && typeof source.width === "number") {
      bitmap.data = source.data;
    }
    return Promise.resolve(bitmap);
  };
}
if (typeof OffscreenCanvas !== "function") {
  var OffscreenCanvas = function (width, height) {
    this.width = width;
    this.height = height;
    this._isOffscreenCanvas = true;
    this._node = -(__webgl_seq++);
  };
  OffscreenCanvas.prototype.getContext = function (kind) {
    if (kind === "webgl" || kind === "webgl2") {
      return __webgl_make_ctx(this, kind === "webgl2" ? 2 : 1);
    }
    return null;
  };
}
"##;

/// Contexto GL real headless p/ teste (EGL surfaceless Mesa,
/// llvmpipe): o mesmo tipo de contexto que o runner entrega em
/// contexto glow, tornado corrente na thread do teste —
/// é a prova executável do caminho síncrono sem janela. `None` =
/// ambiente sem EGL surfaceless (o teste declara e pula, nunca
/// finge). Drop desfaz o current p/ não vazar p/ outro teste na
/// mesma thread do pool.
#[cfg(all(test, feature = "webgl-glow", target_os = "linux"))]
pub(crate) struct EglTestContext {
    display: *mut std::ffi::c_void,
    context: *mut std::ffi::c_void,
    pub gl: std::sync::Arc<glow::Context>,
}

#[cfg(all(test, feature = "webgl-glow", target_os = "linux"))]
impl EglTestContext {
    pub(crate) fn new() -> Option<Self> {
        use std::ffi::{c_int, c_uint, c_void};
        #[link(name = ":libEGL.so.1")]
        extern "C" {
            fn eglGetPlatformDisplay(
                platform: c_uint,
                native: *mut c_void,
                attribs: *const isize,
            ) -> *mut c_void;
            fn eglInitialize(display: *mut c_void, major: *mut c_int, minor: *mut c_int) -> c_uint;
            fn eglBindAPI(api: c_uint) -> c_uint;
            fn eglCreateContext(
                display: *mut c_void,
                config: *mut c_void,
                share: *mut c_void,
                attribs: *const c_int,
            ) -> *mut c_void;
            fn eglMakeCurrent(
                display: *mut c_void,
                draw: *mut c_void,
                read: *mut c_void,
                context: *mut c_void,
            ) -> c_uint;
            fn eglGetProcAddress(name: *const std::ffi::c_char) -> *mut c_void;
        }
        const EGL_PLATFORM_SURFACELESS_MESA: c_uint = 0x31DD;
        const EGL_OPENGL_API: c_uint = 0x30A2;
        // SAFETY: EGL surfaceless padrão; ponteiros conferidos a
        // cada passo, contexto 3.3 core sem config/surface.
        unsafe {
            let display = eglGetPlatformDisplay(
                EGL_PLATFORM_SURFACELESS_MESA,
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if display.is_null()
                || eglInitialize(display, std::ptr::null_mut(), std::ptr::null_mut()) == 0
            {
                return None;
            }
            if eglBindAPI(EGL_OPENGL_API) == 0 {
                return None;
            }
            // EGL_CONTEXT_MAJOR_VERSION=3, MINOR=3, PROFILE_MASK=CORE.
            let attribs: [c_int; 7] = [0x3098, 3, 0x30FB, 3, 0x30FC, 0x0001, 0x3038];
            let context = eglCreateContext(
                display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                attribs.as_ptr(),
            );
            if context.is_null()
                || eglMakeCurrent(display, std::ptr::null_mut(), std::ptr::null_mut(), context) == 0
            {
                return None;
            }
            let gl = glow::Context::from_loader_function_cstr(|name| {
                eglGetProcAddress(name.as_ptr()) as *const c_void
            });
            Some(EglTestContext {
                display,
                context,
                gl: std::sync::Arc::new(gl),
            })
        }
    }
}

#[cfg(all(test, feature = "webgl-glow", target_os = "linux"))]
impl EglTestContext {
    /// Solta o contexto desta thread (prova da guarda
    /// `gl_context_current` com glow real carregado).
    pub(crate) fn release_current(&self) {
        use std::ffi::c_void;
        #[link(name = ":libEGL.so.1")]
        extern "C" {
            fn eglMakeCurrent(
                display: *mut c_void,
                draw: *mut c_void,
                read: *mut c_void,
                context: *mut c_void,
            ) -> u32;
        }
        // SAFETY: mesmo display do `new`, nesta thread.
        unsafe {
            eglMakeCurrent(
                self.display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
}

#[cfg(all(test, feature = "webgl-glow", target_os = "linux"))]
impl Drop for EglTestContext {
    fn drop(&mut self) {
        use std::ffi::c_void;
        #[link(name = ":libEGL.so.1")]
        extern "C" {
            fn eglMakeCurrent(
                display: *mut c_void,
                draw: *mut c_void,
                read: *mut c_void,
                context: *mut c_void,
            ) -> u32;
            fn eglDestroyContext(display: *mut c_void, context: *mut c_void) -> u32;
            fn eglTerminate(display: *mut c_void) -> u32;
        }
        // SAFETY: desfaz exatamente o que `new` criou, nesta thread.
        unsafe {
            eglMakeCurrent(
                self.display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            eglDestroyContext(self.display, self.context);
            eglTerminate(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle_batch() -> String {
        // Triângulo mínimo: buffer 3 vértices, shader, draw.
        let verts: Vec<u8> = [0.0f32, 0.5, -0.5, -0.5, 0.5, -0.5]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        let b64 = base64_encode_for_test(&verts);
        format!(
            r#"{{"width":300,"height":150,"version":1,"commands":[
              {{"op":"createBuffer","id":1}},
              {{"op":"bindBuffer","target":34962,"id":1}},
              {{"op":"bufferData","target":34962,"usage":35044,"data":"{b64}"}},
              {{"op":"createShader","id":2,"type":35633}},
              {{"op":"shaderSource","id":2,"source":"attribute vec2 p; void main(){{gl_Position=vec4(p,0.0,1.0);}}"}},
              {{"op":"compileShader","id":2}},
              {{"op":"createShader","id":3,"type":35632}},
              {{"op":"shaderSource","id":3,"source":"precision mediump float; void main(){{gl_FragColor=vec4(1.0);}}"}},
              {{"op":"compileShader","id":3}},
              {{"op":"createProgram","id":4}},
              {{"op":"attachShader","program":4,"shader":2}},
              {{"op":"attachShader","program":4,"shader":3}},
              {{"op":"bindAttribLocation","program":4,"index":0,"name":"p"}},
              {{"op":"linkProgram","id":4}},
              {{"op":"useProgram","id":4}},
              {{"op":"enableVertexAttribArray","index":0}},
              {{"op":"vertexAttribPointer","index":0,"size":2,"type":5126,"normalized":false,"stride":0,"offset":0}},
              {{"op":"clearColor","r":0,"g":0,"b":0,"a":1}},
              {{"op":"clear","mask":16384}},
              {{"op":"drawArrays","mode":4,"first":0,"count":3}}
            ]}}"#
        )
    }

    fn base64_encode_for_test(bytes: &[u8]) -> String {
        const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            out.push(CHARS[(b[0] >> 2) as usize] as char);
            out.push(CHARS[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                CHARS[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                CHARS[(b[2] & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    #[test]
    fn lote_valido_entra_inteiro_na_fila() {
        let mut ctx = GlContext::new(1, 300, 150);
        let accepted = ctx.apply_json(&triangle_batch());
        assert_eq!(accepted, 20);
        assert_eq!(ctx.pending_len(), 20);
        assert_eq!(ctx.validator.error_count(), 0);
    }

    #[test]
    fn draw_fora_do_buffer_e_rejeitado() {
        let mut ctx = GlContext::new(1, 300, 150);
        ctx.apply_json(&triangle_batch());
        let _ = ctx.take_pending();
        // 3 vértices no buffer; pedir 100 estoura a capacidade.
        let accepted =
            ctx.apply_json(r#"{"commands":[{"op":"drawArrays","mode":4,"first":0,"count":100}]}"#);
        assert_eq!(accepted, 0);
        assert_eq!(ctx.validator.take_error(), GL_INVALID_OPERATION);
    }

    #[test]
    fn indice_fora_do_atributo_e_rejeitado() {
        let mut ctx = GlContext::new(1, 64, 64);
        // Índice 7 com só 3 vértices.
        let indices = base64_encode_for_test(
            &[0u16, 1, 7]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let batch = format!(
            r#"{{"commands":[
              {{"op":"createBuffer","id":1}},
              {{"op":"bindBuffer","target":34963,"id":1}},
              {{"op":"bufferData","target":34963,"usage":35044,"data":"{indices}"}}
            ]}}"#
        );
        // Reusa o triângulo p/ ter programa/atributo válidos.
        ctx.apply_json(&triangle_batch());
        ctx.apply_json(&batch);
        let accepted = ctx.apply_json(
            r#"{"commands":[{"op":"drawElements","mode":4,"count":3,"type":5123,"offset":0}]}"#,
        );
        assert_eq!(accepted, 0);
    }

    #[test]
    fn enums_e_tetos_hostis() {
        let mut v = GlValidator::new(1, 300, 150);
        assert!(v.validate(&GlCommand::Enable { cap: 0xFFFF }).is_err());
        assert!(v
            .validate(&GlCommand::Viewport {
                x: 0,
                y: 0,
                width: 999_999,
                height: 10
            })
            .is_err());
        assert!(v.validate(&GlCommand::Clear { mask: 0xFFFF }).is_err());
        assert!(v
            .validate(&GlCommand::TexImage2D {
                target: gl::TEXTURE_2D,
                level: 0,
                internal_format: gl::RGBA,
                width: 8192,
                height: 8192,
                format: gl::RGBA,
                ty: gl::UNSIGNED_BYTE,
                data: None,
                src_offset: None,
            })
            .is_err());
        // Dados de textura com tamanho errado.
        assert!(v
            .validate(&GlCommand::TexImage2D {
                target: gl::TEXTURE_2D,
                level: 0,
                internal_format: gl::RGBA,
                width: 2,
                height: 2,
                format: gl::RGBA,
                ty: gl::UNSIGNED_BYTE,
                data: Some(vec![0; 3]),
                src_offset: None,
            })
            .is_err());
        // Shader gigante / extensão proibida.
        v.validate(&GlCommand::CreateShader {
            id: 1,
            shader_type: gl::FRAGMENT_SHADER,
        })
        .expect("shader");
        assert!(v
            .validate(&GlCommand::ShaderSource {
                id: 1,
                source: "x".repeat(MAX_SHADER_BYTES + 1),
            })
            .is_err());
        assert!(v
            .validate(&GlCommand::ShaderSource {
                id: 1,
                source: "#extension GL_ARB_separate_shader_objects : enable\nvoid main(){}"
                    .to_string(),
            })
            .is_err());
    }

    #[test]
    fn traducao_shader_es100_para_330_e_gles300() {
        let vs = "attribute vec2 p;\nvarying vec2 uv;\nvoid main(){ uv=p; gl_Position=vec4(p,0.0,1.0); }";
        let out = translate_shader(vs, ShaderStage::Vertex, GlTarget::Desktop330);
        assert!(out.starts_with("#version 330 core\n"));
        assert!(out.contains("#define attribute in"));
        assert!(out.contains("#define varying out"));

        let fs = "precision mediump float;\nvarying vec2 uv;\nuniform sampler2D t;\nvoid main(){ gl_FragColor = texture2D(t, uv); }";
        let out = translate_shader(fs, ShaderStage::Fragment, GlTarget::Desktop330);
        assert!(out.contains("out vec4 __webgl_frag_color;"));
        assert!(out.contains("#define gl_FragColor __webgl_frag_color"));
        assert!(out.contains("#define texture2D texture"));
        assert!(!out.contains("precision mediump"));

        let out = translate_shader(fs, ShaderStage::Fragment, GlTarget::Gles300);
        assert!(out.starts_with("#version 300 es\n"));
        assert!(out.contains("precision mediump float;"));

        // Shader de uma linha só: precision sai, o resto fica.
        let fs1 = "precision mediump float; varying vec2 v; void main() { gl_FragColor = vec4(v, 0.0, 1.0); }";
        let out = translate_shader(fs1, ShaderStage::Fragment, GlTarget::Desktop330);
        assert!(!out.contains("precision mediump"));
        assert!(out.contains("void main()"));
        assert!(out.contains("varying vec2 v;"));

        // GLES2: passa como veio.
        assert_eq!(
            translate_shader(fs, ShaderStage::Fragment, GlTarget::Gles200),
            fs
        );

        // WebGL2 ES 3.00 -> desktop: só cabeçalho + precision fora.
        let es3 =
            "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }";
        let out = translate_shader(es3, ShaderStage::Fragment, GlTarget::Desktop330);
        assert!(out.starts_with("#version 330 core\n"));
        assert!(!out.contains("#version 300"));
        assert!(!out.contains("precision mediump"));
    }

    #[test]
    fn detecta_alvo_da_versao() {
        assert_eq!(GlTarget::detect("4.6.0 NVIDIA"), GlTarget::Desktop330);
        assert_eq!(GlTarget::detect("OpenGL ES 3.2"), GlTarget::Gles300);
        assert_eq!(GlTarget::detect("OpenGL ES 2.0"), GlTarget::Gles200);
    }

    #[derive(Default)]
    struct MockBackend {
        executed: Vec<String>,
        surfaces: u32,
    }
    impl GlBackend for MockBackend {
        fn target(&self) -> GlTarget {
            GlTarget::Desktop330
        }
        fn create_surface(
            &mut self,
            ctx: &mut BackendCtx,
            width: u32,
            height: u32,
            _old: Option<Surface>,
        ) -> Result<Surface, String> {
            self.surfaces += 1;
            Ok(Surface {
                width,
                height,
                color_texture: ctx.alloc_handle(),
                framebuffer: ctx.alloc_handle(),
                version: 0,
            })
        }
        fn destroy_surface(&mut self, _ctx: &mut BackendCtx, _surface: Surface) {}
        fn begin_frame(&mut self, _ctx: &mut BackendCtx, _surface: &Surface) {
            self.executed.push("begin".to_string());
        }
        fn end_frame(&mut self, _ctx: &mut BackendCtx, _surface: &Surface) {
            self.executed.push("end".to_string());
        }
        fn exec(&mut self, _ctx: &mut BackendCtx, cmd: &GlCommand) -> Result<(), String> {
            self.executed.push(
                format!("{cmd:?}")
                    .split('(')
                    .next()
                    .unwrap_or("")
                    .split(' ')
                    .next()
                    .unwrap_or("")
                    .to_string(),
            );
            Ok(())
        }
        fn read_pixels(
            &mut self,
            _ctx: &mut BackendCtx,
            _surface: &Surface,
            _x: i32,
            _y: i32,
            width: u32,
            height: u32,
        ) -> Result<Vec<u8>, String> {
            Ok(vec![0; (width * height * 4) as usize])
        }
    }

    #[test]
    fn replay_executa_fila_e_recria_superficie_no_resize() {
        let mut ctx = GlContext::new(1, 300, 150);
        ctx.apply_json(&triangle_batch());
        let mut engine = ReplayEngine::new(MockBackend::default());
        let surface = engine.replay(&mut ctx).expect("superfície");
        assert_eq!((surface.width, surface.height), (300, 150));
        assert_eq!(engine.backend.surfaces, 1);
        assert_eq!(
            engine.backend.executed.first().map(String::as_str),
            Some("begin")
        );
        assert_eq!(
            engine.backend.executed.last().map(String::as_str),
            Some("end")
        );
        // Resize: nova superfície, sem comandos novos.
        ctx.apply_json(r#"{"width":640,"height":480,"commands":[]}"#);
        let surface = engine.replay(&mut ctx).expect("superfície 2");
        assert_eq!((surface.width, surface.height), (640, 480));
        assert_eq!(engine.backend.surfaces, 2);
    }

    #[test]
    fn webgl2_vao_e_instancing_validam() {
        let mut ctx = GlContext::new(2, 64, 64);
        let accepted = ctx.apply_json(
            r#"{"version":2,"commands":[
              {"op":"createVertexArray","id":1},
              {"op":"bindVertexArray","id":1},
              {"op":"texStorage2D","target":3553,"levels":1,"internalFormat":32856,"width":64,"height":64}
            ]}"#,
        );
        assert_eq!(accepted, 3);
        // Os mesmos comandos num contexto WebGL1: texStorage cai.
        let mut ctx1 = GlContext::new(1, 64, 64);
        let accepted = ctx1.apply_json(
            r#"{"commands":[
              {"op":"texStorage2D","target":3553,"levels":1,"internalFormat":32856,"width":64,"height":64}
            ]}"#,
        );
        assert_eq!(accepted, 0);
    }
    /// Validador WebGL2 com programa linkado (VS com `out vec2 v`)
    /// e buffer de vértices de 3 vec2 ligado no atributo 0.
    fn validator_com_programa() -> GlValidator {
        let mut v = GlValidator::new(2, 64, 64);
        let cmds = [
            GlCommand::CreateBuffer { id: 1 },
            GlCommand::BindBuffer {
                target: gl::ARRAY_BUFFER,
                id: Some(1),
            },
            GlCommand::BufferData {
                target: gl::ARRAY_BUFFER,
                usage: 0x88E4,
                data: vec![0u8; 24],
            },
            GlCommand::CreateShader {
                id: 2,
                shader_type: gl::VERTEX_SHADER,
            },
            GlCommand::ShaderSource {
                id: 2,
                source: "#version 300 es\nlayout(location=0) in vec2 p;\nout vec2 v;\nvoid main(){ v = p; gl_Position = vec4(p, 0.0, 1.0); }"
                    .to_string(),
            },
            GlCommand::CompileShader { id: 2 },
            GlCommand::CreateShader {
                id: 3,
                shader_type: gl::FRAGMENT_SHADER,
            },
            GlCommand::ShaderSource {
                id: 3,
                source: "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }"
                    .to_string(),
            },
            GlCommand::CompileShader { id: 3 },
            GlCommand::CreateProgram { id: 4 },
            GlCommand::AttachShader {
                program: 4,
                shader: 2,
            },
            GlCommand::AttachShader {
                program: 4,
                shader: 3,
            },
        ];
        for cmd in &cmds {
            v.validate(cmd).expect("setup válido");
        }
        v
    }
    fn link_e_usa(v: &mut GlValidator) {
        v.validate(&GlCommand::LinkProgram { id: 4 }).expect("link");
        v.validate(&GlCommand::UseProgram { id: Some(4) })
            .expect("use");
        v.validate(&GlCommand::EnableVertexAttribArray { index: 0 })
            .expect("enable attrib");
        v.validate(&GlCommand::VertexAttribPointer {
            index: 0,
            size: 2,
            ty: 0x1406,
            normalized: false,
            stride: 0,
            offset: 0,
        })
        .expect("attrib pointer");
    }

    #[test]
    fn transform_feedback_valida_capacidade_e_modo() {
        let mut v = validator_com_programa();
        v.validate(&GlCommand::TransformFeedbackVaryings {
            program: 4,
            varyings: vec!["v".to_string()],
            buffer_mode: gl::INTERLEAVED_ATTRIBS,
        })
        .expect("varyings");
        link_e_usa(&mut v);
        // Buffer de captura p/ 3 vértices vec2 = 24 bytes.
        v.validate(&GlCommand::CreateBuffer { id: 10 })
            .expect("buf");
        v.validate(&GlCommand::BindBuffer {
            target: gl::TRANSFORM_FEEDBACK_BUFFER,
            id: Some(10),
        })
        .expect("bind tf buffer");
        v.validate(&GlCommand::BufferDataSize {
            target: gl::TRANSFORM_FEEDBACK_BUFFER,
            usage: 0x88E4,
            size: 24,
        })
        .expect("tf size");
        v.validate(&GlCommand::BindBufferBase {
            target: gl::TRANSFORM_FEEDBACK_BUFFER,
            index: 0,
            id: Some(10),
        })
        .expect("bind base");
        v.validate(&GlCommand::CreateTransformFeedback { id: 11 })
            .expect("create tf");
        v.validate(&GlCommand::BindTransformFeedback { id: Some(11) })
            .expect("bind tf");
        v.validate(&GlCommand::BeginTransformFeedback { primitive_mode: 4 })
            .expect("begin tf");
        // Draw compatível dentro da capacidade.
        v.validate(&GlCommand::DrawArrays {
            mode: 4,
            first: 0,
            count: 3,
        })
        .expect("draw tf ok");
        // Modo primitivo incompatível.
        assert!(v
            .validate(&GlCommand::DrawArrays {
                mode: 0,
                first: 0,
                count: 3,
            })
            .is_err());
        // Pausa libera draw normal; resume volta a capturar.
        v.validate(&GlCommand::PauseTransformFeedback)
            .expect("pause");
        v.validate(&GlCommand::ResumeTransformFeedback)
            .expect("resume");
        v.validate(&GlCommand::EndTransformFeedback).expect("end");
        // Capacidade: buffer pequeno demais p/ 3 vértices.
        v.validate(&GlCommand::BufferDataSize {
            target: gl::TRANSFORM_FEEDBACK_BUFFER,
            usage: 0x88E4,
            size: 8,
        })
        .expect("tf size pequeno");
        v.validate(&GlCommand::BeginTransformFeedback { primitive_mode: 4 })
            .expect("begin tf 2");
        assert!(v
            .validate(&GlCommand::DrawArrays {
                mode: 4,
                first: 0,
                count: 3,
            })
            .is_err());
        v.validate(&GlCommand::EndTransformFeedback).expect("end 2");
        // Varying inexistente: link falha.
        let mut v2 = validator_com_programa();
        v2.validate(&GlCommand::TransformFeedbackVaryings {
            program: 4,
            varyings: vec!["nao_existe".to_string()],
            buffer_mode: gl::INTERLEAVED_ATTRIBS,
        })
        .expect("varyings ruins aceitas até o link");
        assert!(v2.validate(&GlCommand::LinkProgram { id: 4 }).is_err());
    }

    #[test]
    fn mrt_draw_buffers_clear_blit_invalidate() {
        let mut v = GlValidator::new(2, 64, 64);
        // No default FB, COLOR_ATTACHMENT0 é inválido.
        assert!(v
            .validate(&GlCommand::DrawBuffers {
                buffers: vec![gl::COLOR_ATTACHMENT0],
            })
            .is_err());
        v.validate(&GlCommand::DrawBuffers {
            buffers: vec![gl::BACK],
        })
        .expect("draw buffers default");
        for id in [1u32, 2] {
            v.validate(&GlCommand::CreateTexture { id }).expect("tex");
        }
        v.validate(&GlCommand::CreateFramebuffer { id: 5 })
            .expect("fbo");
        v.validate(&GlCommand::BindFramebuffer {
            target: gl::FRAMEBUFFER,
            id: Some(5),
        })
        .expect("bind fbo");
        for (attachment, texture) in [
            (gl::COLOR_ATTACHMENT0, 1u32),
            (gl::COLOR_ATTACHMENT0 + 1, 2u32),
        ] {
            v.validate(&GlCommand::FramebufferTexture2D {
                target: gl::FRAMEBUFFER,
                attachment,
                tex_target: gl::TEXTURE_2D,
                texture: Some(texture),
                level: 0,
            })
            .expect("attach");
        }
        v.validate(&GlCommand::DrawBuffers {
            buffers: vec![gl::COLOR_ATTACHMENT0, gl::COLOR_ATTACHMENT0 + 1],
        })
        .expect("mrt");
        // Duplicado é erro.
        assert!(v
            .validate(&GlCommand::DrawBuffers {
                buffers: vec![gl::COLOR_ATTACHMENT0, gl::COLOR_ATTACHMENT0],
            })
            .is_err());
        v.validate(&GlCommand::ReadBuffer {
            src: gl::COLOR_ATTACHMENT0 + 1,
        })
        .expect("read buffer");
        v.validate(&GlCommand::ClearBufferFloat {
            buffer: gl::COLOR,
            draw_buffer: 1,
            values: [1.0, 0.0, 0.0, 1.0],
        })
        .expect("clear buffer");
        assert!(v
            .validate(&GlCommand::ClearBufferFloat {
                buffer: gl::COLOR,
                draw_buffer: MAX_DRAW_BUFFERS,
                values: [0.0; 4],
            })
            .is_err());
        v.validate(&GlCommand::InvalidateFramebuffer {
            target: gl::FRAMEBUFFER,
            attachments: vec![gl::COLOR_ATTACHMENT0],
        })
        .expect("invalidate");
        // Blit: LINEAR com depth é erro; NEAREST ok.
        v.validate(&GlCommand::CreateFramebuffer { id: 6 })
            .expect("fbo2");
        v.validate(&GlCommand::BindFramebuffer {
            target: gl::READ_FRAMEBUFFER,
            id: Some(6),
        })
        .expect("bind read");
        assert!(v
            .validate(&GlCommand::BlitFramebuffer {
                src: [0, 0, 64, 64],
                dst: [0, 0, 64, 64],
                mask: gl::DEPTH_BUFFER_BIT,
                filter: 0x2601,
            })
            .is_err());
        v.validate(&GlCommand::BlitFramebuffer {
            src: [0, 0, 64, 64],
            dst: [0, 0, 32, 32],
            mask: gl::COLOR_BUFFER_BIT,
            filter: 0x2601,
        })
        .expect("blit cor linear");
        // Multisample acima do teto.
        v.validate(&GlCommand::CreateRenderbuffer { id: 7 })
            .expect("rb");
        v.validate(&GlCommand::BindRenderbuffer { id: Some(7) })
            .expect("bind rb");
        assert!(v
            .validate(&GlCommand::RenderbufferStorageMultisample {
                samples: MAX_SAMPLES + 1,
                internal_format: 0x8058,
                width: 64,
                height: 64,
            })
            .is_err());
        v.validate(&GlCommand::RenderbufferStorageMultisample {
            samples: 4,
            internal_format: 0x8058,
            width: 64,
            height: 64,
        })
        .expect("msaa 4");
    }

    #[test]
    fn queries_sync_sampler_validam() {
        let mut v = GlValidator::new(2, 64, 64);
        v.validate(&GlCommand::CreateQuery { id: 1 })
            .expect("query");
        v.validate(&GlCommand::BeginQuery {
            target: gl::ANY_SAMPLES_PASSED,
            id: 1,
        })
        .expect("begin query");
        // Segundo begin no mesmo target / delete ativo: erro.
        v.validate(&GlCommand::CreateQuery { id: 2 })
            .expect("query2");
        assert!(v
            .validate(&GlCommand::BeginQuery {
                target: gl::ANY_SAMPLES_PASSED,
                id: 2,
            })
            .is_err());
        assert!(v.validate(&GlCommand::DeleteQuery { id: 1 }).is_err());
        v.validate(&GlCommand::EndQuery {
            target: gl::ANY_SAMPLES_PASSED,
        })
        .expect("end query");
        assert!(v
            .validate(&GlCommand::EndQuery {
                target: gl::ANY_SAMPLES_PASSED,
            })
            .is_err());
        // Timer query (EXT).
        v.validate(&GlCommand::BeginQuery {
            target: gl::TIME_ELAPSED_EXT,
            id: 2,
        })
        .expect("begin timer");
        v.validate(&GlCommand::EndQuery {
            target: gl::TIME_ELAPSED_EXT,
        })
        .expect("end timer");
        v.validate(&GlCommand::QueryCounter {
            id: 2,
            target: gl::TIMESTAMP_EXT,
        })
        .expect("query counter");
        // Sync.
        v.validate(&GlCommand::FenceSync {
            id: 3,
            condition: gl::SYNC_GPU_COMMANDS_COMPLETE,
            flags: 0,
        })
        .expect("fence");
        assert!(v
            .validate(&GlCommand::FenceSync {
                id: 4,
                condition: 0x1234,
                flags: 0,
            })
            .is_err());
        v.validate(&GlCommand::ClientWaitSync {
            id: 3,
            flags: gl::SYNC_FLUSH_COMMANDS_BIT,
            timeout: 0,
        })
        .expect("client wait");
        assert!(v
            .validate(&GlCommand::WaitSync {
                id: 3,
                flags: 0,
                timeout: 1000,
            })
            .is_err());
        v.validate(&GlCommand::WaitSync {
            id: 3,
            flags: 0,
            timeout: gl::TIMEOUT_IGNORED,
        })
        .expect("wait sync");
        // Sampler.
        v.validate(&GlCommand::CreateSampler { id: 5 })
            .expect("sampler");
        v.validate(&GlCommand::BindSampler {
            unit: 0,
            id: Some(5),
        })
        .expect("bind sampler");
        assert!(v
            .validate(&GlCommand::BindSampler {
                unit: MAX_TEXTURE_UNITS,
                id: Some(5),
            })
            .is_err());
        v.validate(&GlCommand::SamplerParameteri {
            sampler: 5,
            pname: 0x2800,
            param: 0x2601,
        })
        .expect("sampler param");
        assert!(v
            .validate(&GlCommand::SamplerParameteri {
                sampler: 5,
                pname: 0x9999,
                param: 0,
            })
            .is_err());
        // Tudo isso num contexto WebGL1 é erro.
        let mut v1 = GlValidator::new(1, 64, 64);
        assert!(v1.validate(&GlCommand::CreateQuery { id: 1 }).is_err());
        assert!(v1.validate(&GlCommand::CreateSampler { id: 1 }).is_err());
        assert!(v1
            .validate(&GlCommand::FenceSync {
                id: 1,
                condition: gl::SYNC_GPU_COMMANDS_COMPLETE,
                flags: 0,
            })
            .is_err());
    }

    #[test]
    fn buffers_indexados_copia_e_leitura() {
        let mut v = GlValidator::new(2, 64, 64);
        v.validate(&GlCommand::CreateBuffer { id: 1 }).expect("buf");
        v.validate(&GlCommand::BindBuffer {
            target: gl::UNIFORM_BUFFER,
            id: Some(1),
        })
        .expect("bind uniform");
        v.validate(&GlCommand::BufferDataSize {
            target: gl::UNIFORM_BUFFER,
            usage: 0x88E4,
            size: 1024,
        })
        .expect("uniform size");
        // Offset sem alinhamento de 256: erro.
        assert!(v
            .validate(&GlCommand::BindBufferRange {
                target: gl::UNIFORM_BUFFER,
                index: 0,
                id: Some(1),
                offset: 16,
                size: 256,
            })
            .is_err());
        v.validate(&GlCommand::BindBufferRange {
            target: gl::UNIFORM_BUFFER,
            index: 0,
            id: Some(1),
            offset: 256,
            size: 256,
        })
        .expect("range alinhado");
        assert!(v
            .validate(&GlCommand::BindBufferBase {
                target: gl::UNIFORM_BUFFER,
                index: MAX_UNIFORM_BUFFER_BINDINGS,
                id: Some(1),
            })
            .is_err());
        // Cópia com overlap no mesmo buffer: erro.
        v.validate(&GlCommand::BindBuffer {
            target: gl::COPY_READ_BUFFER,
            id: Some(1),
        })
        .expect("bind copy read");
        v.validate(&GlCommand::BindBuffer {
            target: gl::COPY_WRITE_BUFFER,
            id: Some(1),
        })
        .expect("bind copy write");
        assert!(v
            .validate(&GlCommand::CopyBufferSubData {
                read_target: gl::COPY_READ_BUFFER,
                write_target: gl::COPY_WRITE_BUFFER,
                read_offset: 0,
                write_offset: 8,
                size: 64,
            })
            .is_err());
        v.validate(&GlCommand::CopyBufferSubData {
            read_target: gl::COPY_READ_BUFFER,
            write_target: gl::COPY_WRITE_BUFFER,
            read_offset: 0,
            write_offset: 512,
            size: 64,
        })
        .expect("copia sem overlap");
        // getBufferSubData fora da faixa: erro.
        assert!(v
            .validate(&GlCommand::GetBufferSubData {
                target: gl::COPY_READ_BUFFER,
                offset: 1000,
                size: 64,
                request: 1,
            })
            .is_err());
        v.validate(&GlCommand::GetBufferSubData {
            target: gl::COPY_READ_BUFFER,
            offset: 0,
            size: 64,
            request: 1,
        })
        .expect("get sub data");
    }

    #[test]
    fn textura_3d_comprimida_e_immutable() {
        let mut v = GlValidator::new(2, 64, 64);
        v.validate(&GlCommand::CreateTexture { id: 1 })
            .expect("tex");
        v.validate(&GlCommand::BindTexture {
            target: gl::TEXTURE_3D,
            id: Some(1),
        })
        .expect("bind 3d");
        v.validate(&GlCommand::TexStorage3D {
            target: gl::TEXTURE_3D,
            levels: 1,
            internal_format: 0x8058,
            width: 4,
            height: 4,
            depth: 4,
        })
        .expect("storage 3d");
        // Immutable: texImage3D depois é erro.
        assert!(v
            .validate(&GlCommand::TexImage3D {
                target: gl::TEXTURE_3D,
                level: 0,
                internal_format: 0x8058,
                width: 4,
                height: 4,
                depth: 4,
                format: gl::RGBA,
                ty: gl::UNSIGNED_BYTE,
                data: None,
            })
            .is_err());
        v.validate(&GlCommand::TexSubImage3D {
            target: gl::TEXTURE_3D,
            level: 0,
            x: 0,
            y: 0,
            z: 0,
            width: 4,
            height: 4,
            depth: 4,
            format: gl::RGBA,
            ty: gl::UNSIGNED_BYTE,
            data: vec![0u8; 4 * 4 * 4 * 4],
        })
        .expect("sub 3d");
        // Volume acima do teto.
        assert!(v
            .validate(&GlCommand::TexStorage3D {
                target: gl::TEXTURE_3D,
                levels: 1,
                internal_format: 0x8058,
                width: 4096,
                height: 4096,
                depth: 256,
            })
            .is_err());
        // Comprimida ETC2 RGB8: 8x8 = 4 blocos de 8 bytes.
        v.validate(&GlCommand::CreateTexture { id: 2 })
            .expect("tex2");
        v.validate(&GlCommand::BindTexture {
            target: gl::TEXTURE_2D,
            id: Some(2),
        })
        .expect("bind 2d");
        assert!(v
            .validate(&GlCommand::CompressedTexImage2D {
                target: gl::TEXTURE_2D,
                level: 0,
                internal_format: 0x9274,
                width: 8,
                height: 8,
                data: vec![0u8; 16],
            })
            .is_err());
        v.validate(&GlCommand::CompressedTexImage2D {
            target: gl::TEXTURE_2D,
            level: 0,
            internal_format: 0x9274,
            width: 8,
            height: 8,
            data: vec![0u8; 32],
        })
        .expect("etc2 ok");
    }

    #[test]
    fn vao_estado_por_objeto_e_feedback_loop() {
        let mut v = validator_com_programa();
        link_e_usa(&mut v);
        // VAO 1 captura o atributo; VAO default continua com ele.
        v.validate(&GlCommand::CreateVertexArray { id: 20 })
            .expect("vao");
        v.validate(&GlCommand::BindVertexArray { id: Some(20) })
            .expect("bind vao");
        // Neste VAO nenhum atributo habilitado: draw grande passa
        // (constantes), diferente do default com buffer de 3.
        v.validate(&GlCommand::DrawArrays {
            mode: 4,
            first: 0,
            count: 100,
        })
        .expect("draw sem atributos no vao");
        v.validate(&GlCommand::BindVertexArray { id: None })
            .expect("bind default");
        assert!(v
            .validate(&GlCommand::DrawArrays {
                mode: 4,
                first: 0,
                count: 100,
            })
            .is_err());
        // Feedback loop: textura anexada e amostrada na unidade 0.
        v.validate(&GlCommand::CreateTexture { id: 30 })
            .expect("tex");
        v.validate(&GlCommand::BindTexture {
            target: gl::TEXTURE_2D,
            id: Some(30),
        })
        .expect("bind tex");
        v.validate(&GlCommand::TexImage2D {
            target: gl::TEXTURE_2D,
            level: 0,
            internal_format: gl::RGBA,
            width: 4,
            height: 4,
            format: gl::RGBA,
            ty: gl::UNSIGNED_BYTE,
            data: None,
            src_offset: None,
        })
        .expect("tex image");
        v.validate(&GlCommand::CreateFramebuffer { id: 31 })
            .expect("fbo");
        v.validate(&GlCommand::BindFramebuffer {
            target: gl::FRAMEBUFFER,
            id: Some(31),
        })
        .expect("bind fbo");
        v.validate(&GlCommand::FramebufferTexture2D {
            target: gl::FRAMEBUFFER,
            attachment: gl::COLOR_ATTACHMENT0,
            tex_target: gl::TEXTURE_2D,
            texture: Some(30),
            level: 0,
        })
        .expect("attach");
        assert!(v
            .validate(&GlCommand::DrawArrays {
                mode: 4,
                first: 0,
                count: 3,
            })
            .is_err());
        // Desligando a textura da unidade, o draw volta.
        v.validate(&GlCommand::BindTexture {
            target: gl::TEXTURE_2D,
            id: None,
        })
        .expect("unbind tex");
        v.validate(&GlCommand::DrawArrays {
            mode: 4,
            first: 0,
            count: 3,
        })
        .expect("draw sem loop");
    }

    #[test]
    fn read_pixels_formatos_e_pbo() {
        let mut v = GlValidator::new(2, 64, 64);
        v.validate(&GlCommand::ReadPixels {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
            format: 0x8D99, // RGBA_INTEGER
            ty: gl::UNSIGNED_INT,
            offset: None,
            request: 1,
        })
        .expect("read int");
        assert!(v
            .validate(&GlCommand::ReadPixels {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
                format: 0x1234,
                ty: gl::UNSIGNED_BYTE,
                offset: None,
                request: 2,
            })
            .is_err());
        // PBO sem buffer ligado: erro; com buffer pequeno: erro.
        assert!(v
            .validate(&GlCommand::ReadPixels {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
                format: gl::RGBA,
                ty: gl::UNSIGNED_BYTE,
                offset: Some(0),
                request: 3,
            })
            .is_err());
        v.validate(&GlCommand::CreateBuffer { id: 1 }).expect("buf");
        v.validate(&GlCommand::BindBuffer {
            target: gl::PIXEL_PACK_BUFFER,
            id: Some(1),
        })
        .expect("bind pack");
        v.validate(&GlCommand::BufferDataSize {
            target: gl::PIXEL_PACK_BUFFER,
            usage: 0x88E5,
            size: 64,
        })
        .expect("pack size");
        v.validate(&GlCommand::ReadPixels {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
            format: gl::RGBA,
            ty: gl::UNSIGNED_BYTE,
            offset: Some(0),
            request: 4,
        })
        .expect("read pbo");
        assert!(v
            .validate(&GlCommand::ReadPixels {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
                format: gl::RGBA,
                ty: gl::UNSIGNED_BYTE,
                offset: Some(0),
                request: 5,
            })
            .is_err());
    }

    #[derive(Default)]
    struct FakeSyncHost {
        replayed: usize,
        fail: bool,
    }
    impl SyncGlHost for FakeSyncHost {
        fn replay_and_read_pixels(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            commands: &[GlCommand],
            request: &ReadPixelsRequest,
        ) -> Option<Vec<u8>> {
            self.replayed += commands.len();
            if self.fail {
                None
            } else {
                Some(vec![255u8; request.byte_len()])
            }
        }
        fn replay_and_get_buffer_sub_data(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            commands: &[GlCommand],
            _target: u32,
            _offset: i64,
            size: usize,
        ) -> Option<Vec<u8>> {
            self.replayed += commands.len();
            if self.fail {
                None
            } else {
                Some(vec![7u8; size])
            }
        }
        fn replay_and_query_result(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            commands: &[GlCommand],
            _query_id: u32,
        ) -> Option<(bool, u64)> {
            self.replayed += commands.len();
            if self.fail {
                None
            } else {
                Some((true, 42))
            }
        }
        fn replay_and_client_wait_sync(
            &mut self,
            _canvas: i64,
            _width: u32,
            _height: u32,
            commands: &[GlCommand],
            _sync_id: u32,
            _flags: u32,
            _timeout_ns: u64,
        ) -> Option<u32> {
            self.replayed += commands.len();
            if self.fail {
                None
            } else {
                Some(gl::ALREADY_SIGNALED)
            }
        }
    }

    #[test]
    fn hook_sincrono_read_pixels_e_fallback() {
        let mut ctx = GlContext::new(2, 4, 4);
        let mut host = FakeSyncHost::default();
        let raw = r#"{"batch":{"width":4,"height":4,"version":2,"commands":[
            {"op":"clearColor","r":1,"g":0,"b":0,"a":1},
            {"op":"clear","mask":16384}]},
          "call":{"kind":"readPixels","x":0,"y":0,"width":1,"height":1,
            "format":6408,"type":5121,"request":9}}"#;
        let out = ctx.handle_sync_call_json(7, raw, &mut host);
        assert!(out.contains("\"ok\":true"), "{out}");
        assert_eq!(host.replayed, 2);
        assert_eq!(ctx.pending_len(), 0);
        // Host incapaz: ok:false e comandos voltam p/ a fila async.
        let mut host = FakeSyncHost {
            replayed: 0,
            fail: true,
        };
        let out = ctx.handle_sync_call_json(7, raw, &mut host);
        assert!(out.contains("\"ok\":false"), "{out}");
        assert_eq!(ctx.pending_len(), 2);
    }

    #[test]
    fn replay_record_webgl2_completo() {
        let mut ctx = GlContext::new(2, 64, 64);
        let accepted = ctx.apply_json(
            r#"{"version":2,"width":64,"height":64,"commands":[
              {"op":"createSampler","id":1},
              {"op":"bindSampler","unit":0,"id":1},
              {"op":"createQuery","id":2},
              {"op":"beginQuery","target":35887,"id":2},
              {"op":"endQuery","target":35887},
              {"op":"fenceSync","id":3,"condition":37143,"flags":0},
              {"op":"clientWaitSync","id":3,"flags":1,"timeout":0},
              {"op":"createTransformFeedback","id":4},
              {"op":"bindTransformFeedback","id":4},
              {"op":"createFramebuffer","id":5},
              {"op":"bindFramebuffer","target":36160,"id":5},
              {"op":"drawBuffers","buffers":[36064,36065]},
              {"op":"readBuffer","src":36065},
              {"op":"clearBufferfv","buffer":6144,"drawbuffer":1,"values":[1,0,0,1]},
              {"op":"texStorage3D","target":32879,"levels":1,"internalFormat":32856,"width":4,"height":4,"depth":4},
              {"op":"readPixels","x":0,"y":0,"width":1,"height":1,"format":6408,"type":5121,"request":7}
            ]}"#,
        );
        assert_eq!(accepted, 16, "erros: {}", ctx.validator.error_count());
        let requests = ctx.take_read_pixels_requests_full();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].request, 7);
        let mut engine = ReplayEngine::new(MockBackend::default());
        engine.replay(&mut ctx).expect("superfície");
        let executed = &engine.backend.executed;
        for expected in [
            "CreateSampler",
            "BeginQuery",
            "FenceSync",
            "CreateTransformFeedback",
            "DrawBuffers",
            "ClearBufferFloat",
            "TexStorage3D",
            "ReadPixels",
        ] {
            assert!(
                executed.iter().any(|name| name == expected),
                "faltou {expected} em {executed:?}"
            );
        }
        assert!(engine.take_results().is_empty());
    }

    #[test]
    fn shim_expoe_api_webgl2() {
        for name in [
            "createTransformFeedback",
            "transformFeedbackVaryings",
            "beginTransformFeedback",
            "drawBuffers",
            "readBuffer",
            "clearBufferfv",
            "blitFramebuffer",
            "invalidateFramebuffer",
            "renderbufferStorageMultisample",
            "framebufferTextureLayer",
            "createQuery",
            "beginQuery",
            "getQueryParameter",
            "queryCounterEXT",
            "fenceSync",
            "clientWaitSync",
            "waitSync",
            "getSyncParameter",
            "createSampler",
            "bindSampler",
            "samplerParameteri",
            "texImage3D",
            "texStorage3D",
            "copyTexImage2D",
            "compressedTexImage2D",
            "bindBufferBase",
            "bindBufferRange",
            "copyBufferSubData",
            "getBufferSubData",
            "uniformBlockBinding",
            "getUniformBlockIndex",
            "vertexAttribIPointer",
            "vertexAttribI",
            "drawRangeElements",
            "getIndexedParameter",
            "getInternalformatParameter",
            "createImageBitmap",
            "OffscreenCanvas",
            "__webgl_sync_call",
            "__webgl_query_result",
            "__webgl_buffer_sub_data",
        ] {
            assert!(WEBGL_JS_SHIM.contains(name), "shim sem {name}");
        }
    }

    #[test]
    fn uniform_block_e_atributo_inteiro_validam() {
        let mut v = validator_com_programa();
        link_e_usa(&mut v);
        assert!(v
            .validate(&GlCommand::UniformBlockBinding {
                program: 4,
                name: "Bloco".to_string(),
                binding: MAX_UNIFORM_BUFFER_BINDINGS,
            })
            .is_err());
        v.validate(&GlCommand::UniformBlockBinding {
            program: 4,
            name: "Bloco".to_string(),
            binding: 0,
        })
        .expect("uniform block binding");
        // vertexAttribIPointer com FLOAT: erro.
        assert!(v
            .validate(&GlCommand::VertexAttribIPointer {
                index: 1,
                size: 1,
                ty: 0x1406,
                stride: 0,
                offset: 0,
            })
            .is_err());
        v.validate(&GlCommand::VertexAttribIPointer {
            index: 1,
            size: 1,
            ty: 0x1404,
            stride: 0,
            offset: 0,
        })
        .expect("attrib inteiro");
        // drawRangeElements start > end: erro.
        assert!(v
            .validate(&GlCommand::DrawRangeElements {
                mode: 4,
                start: 5,
                end: 2,
                count: 3,
                ty: gl::UNSIGNED_SHORT,
                offset: 0,
            })
            .is_err());
    }
}

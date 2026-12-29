//! Motor mini-app (Telegram WebApp) **subset, 100% Rust puro**.
//!
//! Não é um navegador: é o máximo honesto sem webview/C++ —
//! HTML/CSS/DOM/layout próprios, JavaScript via Boa (motor JS em
//! Rust), ponte `Telegram.WebApp` por contrato explícito
//! (método bridge-anything: ver `docs/WEBAPP-BRIDGE-CONTRACT.md`).
//!
//! Além do DOM/CSS/canvas 2D/fetch: WebSocket (`wss://`) e
//! EventSource/SSE com TLS pinado anti-SSRF e o jar de cookies da
//! origem compartilhado com fetch/XHR/`document.cookie`
//! (credentials fetch/XHR e `withCredentials` valem), clipboard
//! real via host (escrita e leitura com gate de permissão/foco/
//! ativação), `structuredClone` + MessageChannel, IndexedDB
//! cifrado por origem, Worker clássico e module (thread + Boa
//! próprios), módulos da página same-host (loader sem filesystem),
//! WebAudio com AudioWorklet (grafo próprio; saída cpal e decode
//! symphonia atrás de features), WebGL1 + subset WebGL2 (record
//! validado + replay glow atrás de feature; síncrono só com
//! `SyncGlHost` do host, senão resultados assíncronos),
//! WebAssembly via wasmi na página e no Worker (interpretador
//! Rust puro; ver `wasm.rs` p/ superfície e limites), elemento
//! `<video>` MP4/H.264+AAC puro (play/pause/seek/rate/loop,
//! frame corrente p/ `texImage2D`/`drawImage`, áudio no grafo
//! WebAudio; ver `video.rs`) e a ponte de
//! plataforma (Cloud/Device/SecureStorage com quotas e restore,
//! `invokeCustomMethod`, BiometricManager e sensores) via fila de
//! comandos p/ o host ([`engine::MiniAppHostCommand`]).
//!
//! Resta fora, declarado: Unity/Godot em tempo real (threads,
//! exceções WASM, WebGL2 completo e desempenho de JIT),
//! CloudStorage sincronizado com o servidor do Telegram (aqui é
//! local cifrado/memória), SecureStorage em Keystore e hardware
//! real de biometria/sensores/vibração até o host ligar os
//! comandos (desktop honesto: UNSUPPORTED/false). Frameworks
//! pesados degradam.

pub mod bridge;
/// Jar de cookies da origem: mesma instância de `fetch::cookies`
/// (alias, não cópia — o tipo do jar é um só entre fetch/WS/SSE).
pub use crate::fetch::cookies;
pub mod canvas;
pub mod clipboard;
pub mod css;
pub mod dom;
pub mod engine;
pub mod fetch;
pub mod indexeddb;
pub mod layout;
pub mod platform;
pub mod platform_storage;
pub(crate) mod shared_memory;
pub mod sse;
pub mod storage;
pub mod structured_clone;
pub mod video;
pub mod wasm;
pub(crate) mod wasm_gc;
pub(crate) mod wasm_interp;
pub(crate) mod wasm_jit;
pub(crate) mod wasm_pthread;
#[allow(dead_code)] // superfície portada do tradutor (fase B usa parte dela)
pub(crate) mod wasm_translate;
pub mod webaudio;
pub mod webgl;
pub mod websocket;
pub mod worker;

pub use bridge::{BridgeAction, BridgeEvent, ThemeParams, WebAppInit};
pub use engine::{
    LoadOptions, MiniApp, MiniAppError, MiniAppHostCommand, NetworkHandler, WebGlFrame,
    WebGlImageSource,
};

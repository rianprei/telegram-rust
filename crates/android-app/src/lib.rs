//! Entrada cdylib Android: inclui o `main.rs` do app como módulo.
//! No desktop esta crate não é membro do build padrão de testes do
//! app; dead_code é permitido aqui porque a lib só exporta
//! `android_main` (o binário desktop continua estrito).
#![allow(dead_code, unused_imports)]

// Módulos do app na raiz p/ os `crate::...` internos resolverem.
// O código do app é de outra frente: os lints estritos desta
// crate (unwrap/expect/panic) valem p/ `platform`, não p/ ele.
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "../../app/src/main.rs"]
mod app;

use app::{
    call_media, call_ui, color_emoji, icons, interaction, media_ui, miniapp_ui, runner,
    sticker_player, sticker_tgs, sticker_webm, surface_ui, theme, voice, widgets,
};

/// Integração de plataforma Android (permissões, sensores,
/// vibrador/haptics, biometria+Keystore, clipboard, gate AAudio).
/// No Android o app enxerga `crate::platform::*`; ver o módulo
/// p/ a API, eventos e a fiação esperada em app/miniapp.
pub mod platform;

/// Hook opcional do `android-activity`: roda na thread Java
/// principal durante o `Activity.onCreate`, antes do
/// `android_main` (que mora no `main.rs` do app). Captura
/// JavaVM/Activity/classe do shim p/ a plataforma — é o que
/// permite ligar JNI sem editar `crates/app`.
#[cfg(target_os = "android")]
#[no_mangle]
fn android_on_create(state: &android_activity::OnCreateState) {
    platform::android::on_create(state);
}

# Telegram Rust no Android 16 (API 36)

Mesmo código Rust puro do desktop: `android_main` em
`crates/app/src/main.rs`, UI egui em pane único com voltar,
manifest em `AndroidManifest.xml` (minSdk 26, targetSdk 36,
`android.app.NativeActivity`, lib `telegram_rust`).

**APK pronto:** `dist/telegram-rust-android.apk` (arm64-v8a,
assinado com chave debug local) + `dist/telegram-rust-android.apk.sha256`.
Instalar num aparelho Android 16 (ou qualquer Android 8+ arm64):

```bash
adb install -r dist/telegram-rust-android.apk
```

> Não foi testado em aparelho real nesta VM (sem aparelho/emulador
> com KVM). A prova é estrutural: `aapt2 dump badging`,
> `apksigner verify` (v2+v3), `zipalign -c -P 16`, `.so` AArch64
> dentro do APK exportando `ANativeActivity_onCreate` e
> `android_main`, segmentos LOAD alinhados a 16 KiB.

## Como o APK é montado (sem Gradle, sem cargo-apk)

`android/build-apk.sh` faz tudo:

1. `cargo build --release -p telegram-rust --lib --target aarch64-linux-android`
   com o linker/CC do NDK (`aarch64-linux-android26-clang`).
   O alvo `lib` é `cdylib` (`[lib] name = "telegram_rust"`,
   `path = "src/main.rs"` em `crates/app/Cargo.toml`) — é ele que
   gera `libtelegram_rust.so`; o binário desktop sai do mesmo fonte.
   `RUSTFLAGS` força `-Wl,-z,max-page-size=16384` (páginas de
   16 KiB dos aparelhos Android 15/16).
2. `aapt2 compile` dos recursos (`android/res/`: ícone adaptativo)
   e `aapt2 link` com o manifest contra `platforms/android-36/android.jar`.
3. `.so` (stripado) entra sem compressão em `lib/arm64-v8a/`
   (`extractNativeLibs=false`: mapeado direto do APK).
4. `zipalign -P 16` e `apksigner sign` com chave debug gerada
   localmente em `$ANDROID_SDK_ROOT/debug.keystore` (alias
   `androiddebugkey`, senha `android` — chave de debug padrão,
   **não** é chave de release/Play).
5. `apksigner verify`, `aapt2 dump badging`, SHA-256 em `dist/`.

## Receita reproduzível (setup do zero)

Versões usadas e provadas nesta VM (2026-12-25):

| Peça | Versão | Origem |
|---|---|---|
| Android SDK Command-line Tools | 12.0 (build 11076708) | dl.google.com |
| Platform | android-36 rev. 2 (API 36) | dl.google.com |
| Build-Tools | 36.1.0 (aapt2 2.20, apksigner 0.9) | dl.google.com |
| Platform-Tools | 37.0.3 (adb) | dl.google.com |
| NDK | r28c (28.2.13676358) | dl.google.com |
| JDK | Temurin 21.0.13.1 (17+ serve) | Adoptium |
| Rust | stable, target `aarch64-linux-android` | rustup |

Numa máquina normal (PC do Rian, Arch):

```bash
sudo pacman -S --needed jdk21-openjdk unzip
mkdir -p ~/android-sdk/cmdline-tools
cd ~/android-sdk/cmdline-tools
curl -O https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip
unzip commandlinetools-linux-11076708_latest.zip && mv cmdline-tools latest
export ANDROID_SDK_ROOT="$HOME/android-sdk"
yes | "$ANDROID_SDK_ROOT/cmdline-tools/latest/bin/sdkmanager" --licenses
"$ANDROID_SDK_ROOT/cmdline-tools/latest/bin/sdkmanager" \
  "platform-tools" "platforms;android-36" "build-tools;36.1.0" "ndk;28.2.13676358"
rustup target add aarch64-linux-android

cd telegram-rust
./android/build-apk.sh
adb install -r dist/telegram-rust-android.apk
```

### Nesta VM (o que foi feito de verdade)

O SDK ficou em `~/workspace/android-sdk/` (3,6 GB; disco tinha
130 GB livres). O `sdkmanager` não conseguiu baixar nada aqui:
a rede da VM sai por um proxy com autenticação que o Java não
negocia (`HttpURLConnection.doTunneling` falha), então os pacotes
oficiais foram baixados direto via `curl` do `dl.google.com`
(`commandlinetools-linux-11076708_latest.zip`,
`platform-36_r02.zip`, `build-tools_r36.1_linux.zip`,
`android-ndk-r28c-linux.zip`, `platform-tools-latest-linux.zip`)
e descompactados no layout padrão do SDK
(`platforms/android-36`, `build-tools/36.1.0`,
`ndk/28.2.13676358`, `platform-tools`, `cmdline-tools/latest`).
As licenças foram aceitas gravando os hashes padrão em
`licenses/android-sdk-license` etc.; depois disso
`sdkmanager --list_installed` reconhece platform/build-tools/
platform-tools normalmente. O JDK do sistema sumiu num reset da
VM (pacote apt não persiste), então o Temurin 21 ficou em
`~/workspace/android-sdk/jdk/` (`JAVA_HOME` apontando pra ele).

Build completo do zero aqui: ~26 min (deps) na VM de ~1,5 CPU
com outras frentes compilando junto; rebuild só do app: ~9 min
(LTO thin, codegen-units=1).

## Notas

- Login no Android usa o mesmo fluxo: api_id/api_hash do seu app,
  telefone, código e 2FA digitados no próprio aparelho.
- Sessão/config no Android ficam no diretório privado do app
  (HOME do processo), arquivo 0600 onde o FS permite.
- Só arm64-v8a por enquanto (aparelhos Android 16 reais são
  arm64; emulador x86_64 precisaria de outro target + .so).
- Assinatura debug: serve pra instalar/testar; publicar exige
  chave de release própria e trocar o `sign` do script.

## Áudio Android (AAudio, sem cpal/JNI)

Por que o Android estava sem áudio: gate deliberado nos Cargo do
app/android-app ("borda AAudio não provada em aparelho"), não falta
de suporte do cpal — o cpal 0.18 tem host AAudio. Só que esse host
enumera devices via JNI (`AudioManager.getDevices`) lendo
`ndk_context::android_context()`, que dá `expect()` se ninguém
inicializou; ninguém inicializa (android-activity 0.6 não,
eframe/winit não, `android_main` não). Ligar `audio`/`webaudio-cpal`
como estava = crash na primeira chamada/story/mini-app, não erro
limpo. Oboe foi descartado: é C++ e desnecessário.

O que existe agora (`crates/callmedia/src/audio_cpal.rs`, feature
`audio` ligada também no Android nos Cargo de app/android-app):

- Android: AAudio direto via crate `ndk` (bindings Rust da
  `libaaudio` do SO, API 26+ = minSdk), builder sem `device_id`
  (device primário), sem JNI/JavaVM/Context, sem C++ nosso.
  Desktop segue cpal. Mesma API pública nos dois:
  `start_capture()` / `start_playback()` /
  `start_playback_kind(PlaybackKind::VoiceCommunication)` (48 kHz
  mono f32 via `SampleRing`), `start_render_playback(rate, render)`
  (estéreo interleaved por callback, p/ WebAudio),
  `default_output_sample_rate()`, `is_disconnected()` p/ reabrir
  quando o device some. Taxa/canais/formato reais são lidos do
  stream aberto e convertidos na callback (resample/downmix/upmix,
  f32 ou i16).
- Manifest: `RECORD_AUDIO` + `MODIFY_AUDIO_SETTINGS` +
  `uses-feature microphone required=false`. Reprodução não exige
  permissão; captura exige concessão em runtime (sem ela o AAudio
  entrega silêncio).

### Fiação que falta (arquivos de outras frentes, não editados aqui)

1. `crates/app/src/call_media.rs`, `surface_ui.rs`: remover os
   `#[cfg(not(target_os = "android"))]` da borda de áudio — a API é
   a mesma; na chamada usar
   `start_playback_kind(PlaybackKind::VoiceCommunication)`.
2. Permissão em runtime: pedir `RECORD_AUDIO` antes da captura
   (ex.: no `android_main`/início da chamada, via JNI
   `Activity.requestPermissions` com `app.vm_as_ptr()` /
   `app.activity_as_ptr()` do android-activity).
3. WebAudio do mini-app (`crates/miniapp/src/webaudio.rs`, outra
   frente): NÃO ligar `webaudio-cpal` no Android (panic acima).
   Opções, em ordem de preferência:
   a. Feature nova `webaudio-aaudio` no miniapp com dep
      target-android `ndk = { version = "0.9", default-features =
      false, features = ["audio"] }` e `start_aaudio_output(graph)`
      espelhando `start_cpal_output`: builder Output (defaults Media/Music),
      2 canais, PCM_Float, taxa de `default_output_sample_rate()`
      equivalente; na callback `graph.try_lock()` + `render()` no
      buffer (lock ocupado = silêncio). O padrão completo está em
      `start_render_playback` do callmedia.
   b. Reusar `telegram_callmedia::audio_cpal::start_render_playback`
      a partir do host (`miniapp_ui.rs`): funciona sem tocar no
      miniapp, mas o grafo precisa nascer na taxa sondada e o
      `set_audio_host_rendering(true)` segue igual.
   c. Inicializar o ndk-context no `android_main`
      (`ndk_context::initialize_android_context(app.vm_as_ptr(),
      app.activity_as_ptr())`, uma vez) e só então ligar
      `webaudio-cpal` no Android. Funciona em tese, mas mantém JNI
      na enumeração e um `expect()` de terceiros no caminho.

Nota API: `setUsage`/`setContentType`/`setInputPreset` da libaaudio
são API 28 e o minSdk é 26, então a borda não os chama (símbolo
ausente derrubaria o load do .so em API 26/27); valem os defaults
Media/Music/Generic e o `PlaybackKind` só muda o performance mode.
Subir o minSdk p/ 28 + `api-level-28` na dep `ndk` do callmedia
libera roteamento de voz/preset de chamada.

## Plataforma Android (permissões, sensores, haptics, biometria, clipboard)

Implementação em `crates/android-app/src/platform/` (Rust JNI/NDK;
só essa crate + `android/` foram tocados). Inicialização sem
editar o app: `android_on_create` exportado em
`crates/android-app/src/lib.rs` é o hook opcional do
`android-activity`, chamado na thread Java principal antes do
`android_main` do app; ele captura JavaVM + Activity + a classe
do shim. No Android o código do app enxerga `crate::platform::*`
(o `main.rs` dele é incluído na crate `android-app`); fora do
Android a fachada devolve `Unsupported` honesto. Há também C ABI
mínima exportada da `.so` (`tg_android_drain_events_json`,
`tg_android_ensure_record_audio`, `tg_android_vibrate_oneshot`,
`tg_android_clipboard_write_text`, `tg_android_free_string`).

| Recurso | Como | API |
|---|---|---|
| `RECORD_AUDIO`/`VIBRATE`/`USE_BIOMETRIC` | manifest + JNI `checkSelfPermission`/`requestPermissions` (diálogo via UI thread; resultado por polling estrangulado em `drain_events` → `PermissionChanged`, pois `NativeActivity` não tem `onRequestPermissionsResult` sobrescrevível) | `permission_state`, `request_permissions`, `ensure_record_audio`, `should_show_permission_rationale` |
| Acelerômetro/giroscópio/orientação | NDK `ASensorManager` + `ALooper`, thread própria; orientação = rotation vector → alpha/beta/gamma (game rotation = fallback `absolute=false`); taxa clamp 20..=1000 ms (faixa Telegram) | `sensor_info`, `start_sensor`, `stop_sensor`, `sensor_snapshot`, eventos `SensorChanged` |
| Vibrador/haptics | JNI `VibratorManager` (API 31+)/`Vibrator` + `VibrationEffect.createWaveform` com amplitudes | `vibrate_waveform`, `vibrate_pattern` (spec `navigator.vibrate`), `vibrate_oneshot`, `haptic_impact/notification/selection`, `cancel_vibration` |
| Biometria + Keystore | `BiometricPrompt` do framework (API 28+) + chave AES-GCM AndroidKeyStore com auth obrigatória por uso e invalidação em novo cadastro; token cifrado em blob no dir privado (0600) | `biometric_status`, `biometric_authenticate`, `biometric_update_token`, `biometric_cancel`, `biometric_delete_token`, eventos `Biometric*` com `request_id` |
| Clipboard | JNI `ClipboardManager`/`ClipData` (leitura só em foreground/foco — Android 10+ nega em background) | `clipboard_read_text/write_text/has_text`, `clipboard_bridge_event` |
| Áudio de chamada | feature `audio` do `telegram-callmedia` ligada no Android (AAudio direto) + gate de permissão antes da captura | `platform::audio::start_capture_gated`, reexports de `audio_cpal` |

**Shim Java mínimo** (`android/java/dev/rian/telegramrust/PlatformBridge.java`,
compilado p/ `classes.dex` pelo `build-apk.sh` com javac+d8):
existe só porque o callback do `BiometricPrompt` é classe
abstrata Java e o prompt/`requestPermissions` precisam da UI
thread. Estado, eventos, persistência e todo o resto são Rust.
Se o dex não tiver a classe, biometria/pedido de permissão
degradam p/ erro limpo e o resto segue.

**Adaptadores p/ o mini-app** (sem editar `crates/miniapp`):
`AndroidClipboardHost` (impl `ClipboardHost`),
`AndroidVibrationHost` (impl `VibrationHost`),
`handle_haptic_action(&BridgeAction)` e
`clipboard_bridge_event(callback_id)` (monta o
`BridgeEvent::ClipboardTextReceived`). Eventos têm `to_json()`
com os nomes do Telegram WebApp (`accelerometerChanged`,
`deviceOrientationChanged`, `biometricAuthRequested`,
`biometricTokenUpdated`, `biometricManagerUpdated`, ...).

Fiação que falta (arquivos de outras frentes, não editados aqui):

1. `crates/app/src/main.rs`: no match de `BridgeAction`, trocar
   o braço vazio de haptics por
   `#[cfg(target_os = "android")] { let _ = crate::platform::handle_haptic_action(&action); }`
   e responder `ReadTextFromClipboard` com
   `crate::platform::clipboard_bridge_event(callback_id)`.
2. `crates/app/src/miniapp_ui.rs`: no Android, bombear o
   clipboard com `AndroidClipboardHost` via `pump_host` (leitura
   real) em vez de só `ctx.copy_text`; `navigator.vibrate` com
   `AndroidVibrationHost`.
3. Chamada: abrir captura com
   `crate::platform::audio::start_capture_gated()` (pede
   `RECORD_AUDIO` e falha limpo sem concessão) e drenar
   `crate::platform::drain_events()` por frame p/ permissão/
   sensores/biometria.
4. Sensores/biometria do WebApp: o shim JS do mini-app ainda
   responde stub honesto (`cb(false)`); ligar exige ações novas
   no bridge do mini-app chamando `start_sensor`/
   `biometric_authenticate` e entregando os eventos acima.

> Runtime **não testado em aparelho** nesta VM (sem aparelho/
> emulador KVM): a prova é build aarch64 + clippy + testes da
> lógica pura + símbolos/dex no APK. Diálogo de permissão,
> prompt biométrico, sensores e vibrador precisam do primeiro
> teste num Android real (8+; biometria 9+/API 28+).

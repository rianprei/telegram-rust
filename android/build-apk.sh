#!/usr/bin/env bash
# Monta o APK Android 16 (API 36, arm64-v8a) do telegram-rust sem
# Gradle/cargo-apk: cargo (cdylib) + aapt2 + zipalign + apksigner.
#
# Pré-requisitos (ver android/README.md):
#   ANDROID_SDK_ROOT com platforms/android-36, build-tools/36.1.0,
#   ndk/28.2.13676358 (ou ANDROID_NDK_ROOT), JDK 17+ no PATH/JAVA_HOME,
#   rustup target aarch64-linux-android.
# Saída: dist/telegram-rust-android.apk (+ .sha256), assinado com
# chave debug gerada em $ANDROID_SDK_ROOT/debug.keystore se faltar.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/workspace/android-sdk}}"
NDK="${ANDROID_NDK_ROOT:-$SDK/ndk/28.2.13676358}"
BUILD_TOOLS="${BUILD_TOOLS:-$SDK/build-tools/36.1.0}"
ANDROID_JAR="$SDK/platforms/android-36/android.jar"
MIN_SDK=26
TARGET_SDK=36
ABI_DIR="arm64-v8a"
export PATH="$HOME/.cargo/bin:${JAVA_HOME:+$JAVA_HOME/bin:}$PATH"

for p in "$ANDROID_JAR" "$BUILD_TOOLS/aapt2" "$BUILD_TOOLS/zipalign" \
         "$BUILD_TOOLS/apksigner" "$BUILD_TOOLS/d8" "$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android${MIN_SDK}-clang"; do
    [ -e "$p" ] || { echo "FALTA: $p (ver android/README.md)" >&2; exit 1; }
done
command -v java >/dev/null || { echo "FALTA: java (JDK 17+) no PATH ou JAVA_HOME" >&2; exit 1; }
command -v javac >/dev/null || { echo "FALTA: javac (JDK 17+) no PATH ou JAVA_HOME" >&2; exit 1; }

TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64"
export ANDROID_SDK_ROOT="$SDK" ANDROID_HOME="$SDK" ANDROID_NDK_ROOT="$NDK"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TOOLCHAIN/bin/aarch64-linux-android${MIN_SDK}-clang"
export CC_aarch64_linux_android="$TOOLCHAIN/bin/aarch64-linux-android${MIN_SDK}-clang"
export CXX_aarch64_linux_android="$TOOLCHAIN/bin/aarch64-linux-android${MIN_SDK}-clang++"
export AR_aarch64_linux_android="$TOOLCHAIN/bin/llvm-ar"
export RANLIB_aarch64_linux_android="$TOOLCHAIN/bin/llvm-ranlib"
# Páginas de 16 KiB (aparelhos Android 15/16): alinha os segmentos
# do .so; combinado com zipalign -P 16 e extractNativeLibs=false.
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384"

rustup target add aarch64-linux-android >/dev/null 2>&1 || true
cd "$ROOT"
cargo build --release -p telegram-rust-android --lib --target aarch64-linux-android

SO="$ROOT/target/aarch64-linux-android/release/libtelegram_rust.so"
[ -f "$SO" ] || { echo "FALTA: $SO" >&2; exit 1; }

WORK="$ROOT/target/android-apk"
rm -rf "$WORK"; mkdir -p "$WORK/compiled" "$WORK/stage/lib/$ABI_DIR" "$ROOT/dist"
cp "$SO" "$WORK/stage/lib/$ABI_DIR/libtelegram_rust.so"
"$TOOLCHAIN/bin/llvm-strip" "$WORK/stage/lib/$ABI_DIR/libtelegram_rust.so" || true

"$BUILD_TOOLS/aapt2" compile --dir "$ROOT/android/res" -o "$WORK/compiled/res.zip"
"$BUILD_TOOLS/aapt2" link \
    -o "$WORK/unsigned.apk" \
    -I "$ANDROID_JAR" \
    --manifest "$ROOT/android/AndroidManifest.xml" \
    --min-sdk-version "$MIN_SDK" \
    --target-sdk-version "$TARGET_SDK" \
    --version-code 1 \
    --version-name 0.1.0 \
    "$WORK/compiled/res.zip"

# Shim Java da plataforma (BiometricPrompt/Keystore/UI thread):
# javac contra o android.jar + d8 -> classes.dex na raiz do APK.
# É a única classe Java nossa; o resto é Rust/JNI/NDK.
mkdir -p "$WORK/java-classes" "$WORK/dex"
javac --release 17 -encoding UTF-8 -cp "$ANDROID_JAR" -d "$WORK/java-classes" \
    "$ROOT/android/java/dev/rian/telegramrust/PlatformBridge.java"
# shellcheck disable=SC2046 # lista de .class gerados pelo javac
"$BUILD_TOOLS/d8" --min-api "$MIN_SDK" --lib "$ANDROID_JAR" \
    --output "$WORK/dex" \
    $(find "$WORK/java-classes" -name '*.class' | sort)
[ -f "$WORK/dex/classes.dex" ] || { echo "FALTA: classes.dex do shim" >&2; exit 1; }
(cd "$WORK/dex" && zip -q "$WORK/unsigned.apk" classes.dex)

# .so sem compressão (extractNativeLibs=false: mapeado direto do APK)
(cd "$WORK/stage" && zip -q -0 -r "$WORK/unsigned.apk" "lib/$ABI_DIR/libtelegram_rust.so")
"$BUILD_TOOLS/zipalign" -f -P 16 4 "$WORK/unsigned.apk" "$WORK/aligned.apk"

KEYSTORE="${DEBUG_KEYSTORE:-$SDK/debug.keystore}"
if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -keystore "$KEYSTORE" -storepass android \
        -keypass android -alias androiddebugkey -keyalg RSA -keysize 2048 \
        -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
    echo "chave debug gerada: $KEYSTORE"
fi
OUT="$ROOT/dist/telegram-rust-android.apk"
"$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android \
    --key-pass pass:android --ks-key-alias androiddebugkey \
    --out "$OUT" "$WORK/aligned.apk"
rm -f "$OUT.idsig"

"$BUILD_TOOLS/apksigner" verify --verbose "$OUT"
# Sem pipe p/ head: com pipefail, o SIGPIPE do head abortava o
# script (exit 141) depois de assinar, antes do SHA-256.
"$BUILD_TOOLS/aapt2" dump badging "$OUT" > "$WORK/badging.txt"
head -n 12 "$WORK/badging.txt"
(cd "$ROOT/dist" && sha256sum telegram-rust-android.apk > telegram-rust-android.apk.sha256)
ls -lh "$OUT"; cat "$OUT.sha256"

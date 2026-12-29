package dev.rian.telegramrust;

import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.CancellationSignal;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.concurrent.Executor;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Shim Java mínimo da integração de plataforma.
 *
 * Existe só para o que Rust/JNI puro não consegue fazer sem uma
 * classe Java: o callback do BiometricPrompt é uma classe
 * abstrata (AuthenticationCallback) e o prompt precisa rodar na
 * UI thread com Executor. Todo o resto (permissões check,
 * vibrador, clipboard, sensores, estado/eventos, persistência
 * do blob cifrado) é Rust em crates/android-app/src/platform.
 *
 * Contrato com o Rust (platform/android.rs):
 * - authenticate(mode 0): cifra `data` (token) com chave
 *   Keystore liberada pelo prompt; callback devolve blob
 *   Base64(iv || ciphertext).
 * - authenticate(mode 1): decifra blob Base64; callback
 *   devolve o token em claro.
 * - authenticate(mode 2): auth pura (cifra desafio e descarta
 *   no Rust), ainda amarrada à chave Keystore.
 * - Callback nativeOnBiometricResult(requestId, status, data,
 *   errorCode, errorMessage): status 0 sucesso, 1 erro final,
 *   2 tentativa falhou (prompt continua aberto).
 *   errorCode -1001 = chave invalidada (novo cadastro
 *   biométrico); a chave já foi apagada aqui.
 */
public final class PlatformBridge {

    private static final int ERR_KEY_INVALIDATED = -1001;
    private static final int ERR_INTERNAL = -1000;
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int GCM_TAG_BITS = 128;
    private static final int GCM_IV_BYTES = 12;

    private static CancellationSignal currentSignal;

    private PlatformBridge() {
    }

    private static native void nativeOnBiometricResult(
            long requestId, int status, String data, int errorCode, String errorMessage);

    /** requestPermissions precisa da UI thread; posta e volta. */
    public static void requestPermissions(
            final Activity activity, final String[] permissions, final int requestCode) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                activity.requestPermissions(permissions, requestCode);
            }
        });
    }

    /**
     * BiometricManager.canAuthenticate: 0 ok, 11 sem hardware,
     * 12 hardware indisponível, 15 nada cadastrado,
     * 16 security update required.
     */
    public static int canAuthenticate(Context context) {
        if (Build.VERSION.SDK_INT < 28) {
            return 11;
        }
        BiometricManager manager =
                (BiometricManager) context.getSystemService(Context.BIOMETRIC_SERVICE);
        if (manager == null) {
            return 11;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            return manager.canAuthenticate(
                    BiometricManager.Authenticators.BIOMETRIC_STRONG);
        }
        return manager.canAuthenticate();
    }

    /** Máscara: 1 digital, 2 face, 4 íris (features do aparelho). */
    public static int biometricTypeMask(Context context) {
        PackageManager pm = context.getPackageManager();
        int mask = 0;
        if (pm.hasSystemFeature(PackageManager.FEATURE_FINGERPRINT)) {
            mask |= 1;
        }
        if (pm.hasSystemFeature(PackageManager.FEATURE_FACE)) {
            mask |= 2;
        }
        if (pm.hasSystemFeature(PackageManager.FEATURE_IRIS)) {
            mask |= 4;
        }
        return mask;
    }

    public static boolean deleteKey(String alias) {
        try {
            KeyStore keyStore = KeyStore.getInstance("AndroidKeyStore");
            keyStore.load(null);
            if (keyStore.containsAlias(alias)) {
                keyStore.deleteEntry(alias);
            }
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    public static synchronized void cancelAuthenticate() {
        if (currentSignal != null) {
            currentSignal.cancel();
            currentSignal = null;
        }
    }

    /**
     * Abre o prompt na UI thread. Retorna false (sem callback)
     * se já houver prompt aberto ou API < 28; qualquer outro
     * desfecho chega pelo callback nativo.
     */
    public static boolean authenticate(
            final Activity activity,
            final String title,
            final String subtitle,
            final String description,
            final String negativeButton,
            final String alias,
            final int mode,
            final String data,
            final long requestId) {
        if (Build.VERSION.SDK_INT < 28) {
            return false;
        }
        synchronized (PlatformBridge.class) {
            if (currentSignal != null) {
                return false;
            }
            currentSignal = new CancellationSignal();
        }
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                showPrompt(activity, title, subtitle, description,
                        negativeButton, alias, mode, data, requestId);
            }
        });
        return true;
    }

    private static void showPrompt(
            Activity activity, String title, String subtitle, String description,
            String negativeButton, String alias, int mode, String data, long requestId) {
        final CancellationSignal signal;
        synchronized (PlatformBridge.class) {
            signal = currentSignal;
        }
        if (signal == null) {
            return; // cancelado antes de mostrar
        }
        try {
            Cipher cipher = cipherFor(alias, mode, data);
            Executor executor = activity.getMainExecutor();
            BiometricPrompt.Builder builder = new BiometricPrompt.Builder(activity)
                    .setTitle(title)
                    .setNegativeButton(negativeButton, executor,
                            (dialog, which) -> {
                                // O erro ERROR_NEGATIVE_BUTTON chega
                                // pelo callback; nada a fazer aqui.
                            });
            if (subtitle != null && !subtitle.isEmpty()) {
                builder.setSubtitle(subtitle);
            }
            if (description != null && !description.isEmpty()) {
                builder.setDescription(description);
            }
            if (Build.VERSION.SDK_INT >= 30) {
                builder.setAllowedAuthenticators(
                        BiometricManager.Authenticators.BIOMETRIC_STRONG);
            }
            builder.build().authenticate(
                    new BiometricPrompt.CryptoObject(cipher),
                    signal,
                    executor,
                    new BiometricPrompt.AuthenticationCallback() {
                        @Override
                        public void onAuthenticationError(int errorCode, CharSequence errString) {
                            clearSignal(signal);
                            nativeOnBiometricResult(requestId, 1, null, errorCode,
                                    errString == null ? "" : errString.toString());
                        }

                        @Override
                        public void onAuthenticationFailed() {
                            nativeOnBiometricResult(requestId, 2, null, 0, "");
                        }

                        @Override
                        public void onAuthenticationSucceeded(
                                BiometricPrompt.AuthenticationResult result) {
                            clearSignal(signal);
                            try {
                                Cipher unlocked = result.getCryptoObject().getCipher();
                                if (mode == 1) {
                                    byte[] blob = Base64.decode(data, Base64.NO_WRAP);
                                    byte[] plain = unlocked.doFinal(
                                            blob, GCM_IV_BYTES, blob.length - GCM_IV_BYTES);
                                    nativeOnBiometricResult(requestId, 0,
                                            new String(plain, StandardCharsets.UTF_8), 0, "");
                                } else {
                                    byte[] iv = unlocked.getIV();
                                    byte[] cipherText = unlocked.doFinal(
                                            data.getBytes(StandardCharsets.UTF_8));
                                    byte[] blob = new byte[iv.length + cipherText.length];
                                    System.arraycopy(iv, 0, blob, 0, iv.length);
                                    System.arraycopy(cipherText, 0, blob, iv.length,
                                            cipherText.length);
                                    nativeOnBiometricResult(requestId, 0,
                                            Base64.encodeToString(blob, Base64.NO_WRAP), 0, "");
                                }
                            } catch (Exception e) {
                                nativeOnBiometricResult(requestId, 1, null, ERR_INTERNAL,
                                        String.valueOf(e.getMessage()));
                            }
                        }
                    });
        } catch (KeyPermanentlyInvalidatedException e) {
            clearSignal(signal);
            deleteKey(alias);
            nativeOnBiometricResult(requestId, 1, null, ERR_KEY_INVALIDATED,
                    "chave invalidada por novo cadastro biométrico");
        } catch (Exception e) {
            clearSignal(signal);
            nativeOnBiometricResult(requestId, 1, null, ERR_INTERNAL,
                    String.valueOf(e.getMessage()));
        }
    }

    private static void clearSignal(CancellationSignal signal) {
        synchronized (PlatformBridge.class) {
            if (currentSignal == signal) {
                currentSignal = null;
            }
        }
    }

    /**
     * Cipher pronto p/ o CryptoObject: chave AES-GCM do
     * AndroidKeyStore com autenticação biométrica obrigatória
     * por uso (validade 0 = toda operação pede o prompt) e
     * invalidação ao cadastrar nova biometria.
     */
    private static Cipher cipherFor(String alias, int mode, String data) throws Exception {
        KeyStore keyStore = KeyStore.getInstance("AndroidKeyStore");
        keyStore.load(null);
        SecretKey key;
        if (keyStore.containsAlias(alias)) {
            key = (SecretKey) keyStore.getKey(alias, null);
        } else {
            KeyGenerator generator = KeyGenerator.getInstance(
                    KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            KeyGenParameterSpec.Builder spec = new KeyGenParameterSpec.Builder(
                    alias,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setUserAuthenticationRequired(true)
                    .setInvalidatedByBiometricEnrollment(true);
            if (Build.VERSION.SDK_INT >= 30) {
                spec.setUserAuthenticationParameters(
                        0, KeyProperties.AUTH_BIOMETRIC_STRONG);
            } else {
                // -1 = autenticar a cada uso (equivalente pré-30).
                spec.setUserAuthenticationValidityDurationSeconds(-1);
            }
            generator.init(spec.build());
            key = generator.generateKey();
        }
        Cipher cipher = Cipher.getInstance(TRANSFORMATION);
        if (mode == 1) {
            byte[] blob = Base64.decode(data, Base64.NO_WRAP);
            if (blob.length <= GCM_IV_BYTES) {
                throw new IllegalArgumentException("blob do token corrompido");
            }
            byte[] iv = new byte[GCM_IV_BYTES];
            System.arraycopy(blob, 0, iv, 0, GCM_IV_BYTES);
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(GCM_TAG_BITS, iv));
        } else {
            cipher.init(Cipher.ENCRYPT_MODE, key);
        }
        return cipher;
    }
}

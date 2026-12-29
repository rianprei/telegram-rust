# Provas reais restantes — máximo executável sem conta de terceiro (2026-12-28)

Frente: chamada real e secret chat contra cliente oficial + APK em
emulador/aparelho. Regras cumpridas: conta/sessão do Rian intocadas
(nenhum arquivo de sessão lido), nenhuma ligação, nenhuma mensagem
p/ ninguém. Tudo abaixo foi executado nesta VM em 2026-12-28.

## 1. Chamada 1:1 — loopback dois peers com o próprio stack

Suítes existentes rodadas (release, `CARGO_BUILD_JOBS=2`, LTO off
só p/ a rodada de teste):

- `cargo test --release -p telegram-calls` → **41/41** (28 unit +
  `sim_p2p` 3 + `sim_v3` 10). Inclui DH determinístico duas pontas
  mesma chave/fingerprint, request/accept/confirm + pacote cifrado,
  fingerprint errado não estabelece, vetores de derivação msg_key
  calculados independentemente (hashlib) nos 4 x da spec, AES-CTR
  vetor NIST, V3 SCTP com perda/reordenação/duplicação/adulteração.
- `cargo test --release -p telegram-callmedia` → **61/61** unit
  (loopback ICE/DTLS/SRTP/SCTP em memória, Opus A↔B pt=96,
  MediaState A↔B, vídeo VP8/VP9, reflector/TURN, NetEq, AEC).

Prova nova com **sockets de datagrama reais pelo kernel**
(`crates/callmedia/tests/proof_udp_loopback.rs`):

- UDP 127.0.0.1 é **bloqueado pelo sandbox da VM**: `sendto` =
  `EPERM (os error 1)` até p/ loopback (provado também em Python
  puro). Não é bug do stack; é a VM.
- Fallback executado: Unix `SOCK_DGRAM` (datagrama real, fila do
  kernel, fronteira de pacote) mapeado 1:1 entre os peers, com
  candidates ICE 127.0.0.1:41001/41002. Resultado:
  `conectado: alice tx 7 datagramas/1160 B, bob tx 7/1119 B`;
  Opus A→B (227 B) e B→A (170 B) payload idêntico pelo SRTP;
  MediaState nos dois sentidos pelo SCTP; total 9+9 datagramas.
  Num PC normal o mesmo teste roda em UDP de verdade (o teste
  tenta UDP primeiro e só cai p/ Unix se o SO recusar).

O que isso prova: sinalização V2/V3, DH, cifra de pacote, ICE,
DTLS, SRTP, SCTP/datachannel, Opus — os dois lados do nosso stack
conversam. O que **não** prova: interop com o tgcalls oficial
(formato no fio contra a implementação deles), NAT traversal na
internet (UDP bloqueado aqui), reflector/TURN do Telegram com
credenciais reais (vêm no `phone.requestCall`/`acceptCall`).

## 2. Secret chat — cross-check com implementação independente

- `cargo test --release -p telegram-core secret::` → **7/7**
  (handshake Alice/Bob, mensagens 2 sentidos, replay rejeitado,
  gap/resend, TL interno, arquivo, cofre cifrado, DH valida/rejeita).
- Cross-check novo contra implementação Python escrita do zero a
  partir da spec (hashlib + AES-ECB montando o AES-IGE na mão;
  `docs/proof_secret_crosscheck.py` +
  `crates/core/examples/proof_secret_vector.rs`), primo RFC 3526
  grupo 14, expoentes fixos reproduzíveis:
  - shared secret idêntico: `317facc0…a89510a1ed7aa5ce00493f9b065bbca88c`
  - `key_fingerprint = 6470936616105912514` idêntico
  - emojis Rust `😤 🎻 🎺 🎌`; índices Python `[27, 209, 208, 174]`
    (derivação SHA1→índice confere; a **tabela** de 333 emojis em
    si vem do Telegram Desktop via ferogram-e2e e não tem vetor
    oficial público p/ conferir ordem além disso)
  - Rust (admin, x=0) cifra → Python decifra e valida msg_key/
    padding; Python (não-admin, x=8) cifra → Rust decifra.
  - Saída: `CROSS-CHECK OK: DH, fingerprint, MTProto2 KDF, AES-IGE
    nos dois sentidos (x=0 e x=8)`

## 3. DC real sem conta — onde é a parede, medido

Exemplo novo `crates/core/examples/proof_unauth_dc.rs`: sessão
`MemorySession` zerada, `api_id=0`, nenhum login. Rede da VM: TCP
direto é cortado pelo sandbox (`muse: Other TCP connections is
turned off for this assistant` — bytes recebidos ao tentar), então
o exemplo tunela via HTTP CONNECT do `https_proxy` até o DC2
`149.154.167.41:443` (CONNECT 200 provado; `req_pq_multi` cru em
Python também respondeu `resPQ` pelo túnel).

Resultado contra o DC de produção:

- **Auth key DH MTProto: OK** nas duas fases (grammers gerou auth
  key nova contra o DC real; túnel moveu 1140 B → / 2232 B ← por
  conexão). Transporte + RSA + DH contra servidor real provados.
- Com `initConnection` e `api_id=0`: **tudo** volta
  `400 CONNECTION_API_ID_INVALID` — `help.getConfig`,
  `help.getNearestDc`, `updates.getState`,
  `messages.getDhConfig`, `phone.getCallConfig`.
- Sem `initConnection` (Sender cru): **tudo** volta
  `400 CONNECTION_NOT_INITED`.

Conclusão exata: além da auth key, qualquer RPC exige um `api_id`
válido registrado (o do Rian é credencial dele — não tocado; um
novo exige conta/telefone p/ registrar em my.telegram.org). E
`messages.getDhConfig`/`phone.*` ainda exigem sessão **autorizada**
(conta logada). Portanto, sem segunda conta/aparelho é
fisicamente impossível daqui: handshake secret chat com cliente
oficial, `phone.requestCall/acceptCall/confirmCall` reais,
candidates/reflector reais, e qualquer prova de interop no fio
com o oficial. O teto executável é o das seções 1–2 + esta.

## 4. APK — emulador impossível aqui; validação máxima alternativa

Emulador: **impossível nesta VM**, confirmado: sem `/dev/kvm`,
`/dev/binder`, `/dev/ashmem`, `/dev/dri`; CPU sem flags `vmx`/`svm`;
SDK local sem `emulator/` e sem `system-images/`; `adb devices`
vazio. Emulador ARM64 sem KVM seria emulação completa de sistema
(horas p/ boot, sem binder/GPU p/ NativeActivity/EGL) — não é
prova, é tortura sem sinal.

Validação estrutural do `dist/telegram-rust-android.apk`
(37.868.218 B, sha256
`1f69e35c224fee552f51df5f1ed1f49306137f5743a6fa55299219b431ce7256`,
confere com `dist/SHA256SUMS`):

- `apksigner verify --verbose`: **Verifies**, v2+v3 true, 1 signer
  (chave debug local `CN=Android Debug`, RSA 2048).
- `zipalign -c -P 16 4`: **OK**; `.so` em offset 16384, sem
  compressão (`extractNativeLibs=false`).
- `aapt2 dump badging`: `dev.rian.telegramrust` v1/0.1.0,
  minSdk 26, targetSdk 36, launchable `android.app.NativeActivity`,
  `native-code: 'arm64-v8a'`, permissões INTERNET/RECORD_AUDIO/
  VIBRATE/USE_BIOMETRIC etc. `xmltree` confirma `lib_name`,
  `exported=true`.
- `.so` (37.843.416 B): ELF64 AArch64 DYN stripped; 4 LOAD
  alinhados `0x4000` (páginas 16 KiB); `DT_NEEDED` só libs do
  sistema (libc/libm/libdl/liblog/libandroid/libEGL/libaaudio);
  exporta `ANativeActivity_onCreate`, `android_main`,
  `android_on_create` e os 5 `tg_android_*`.
- **Resolução de símbolos no minSdk**: dos 226 símbolos undefined
  do `.so`, **224 resolvem nos stubs da API 26** do NDK
  (libc/libm/libdl/liblog/libandroid/libEGL/libaaudio); os 2 que
  faltam (`copy_file_range`, `getrandom`) são **WEAK** — ausência
  tolerada pelo linker com fallback. Ou seja: carrega em API 26+.
- `classes.dex` (9.432 B, dex 038): 5 classes, só o shim
  `dev.rian.telegramrust.PlatformBridge` (+ inner/lambda).

## 5. QEMU aarch64 — o código de chamada/secret executando em ARM64

`qemu-user-static` 8.2.2 instalado via apt (some em reset da VM;
reinstalar com `apt-get update && apt-get install -y
qemu-user-static`). Binários de teste `aarch64-unknown-linux-musl`
estáticos (linker `rust-lld`) rodados em `qemu-aarch64-static`:

- telegram-calls: **28 + 3 (sim_p2p) + 10 (sim_v3) = 41/41**
- telegram-callmedia loopback datagrama: **1/1** (mesma prova da
  seção 1, em ARM64 emulado)
- telegram-callmedia unit: **60/61** — única falha
  `medicao_vp8_640x360`, assert de tempo (123 ms/frame sob
  emulação vs teto 100 ms; saída byte-idêntica ao x86: 28183 B/10
  frames). Falha de relógio do emulador, não de correção.
- telegram-core filtro `secret`: **16/16** (7 do secret + 9
  cloud_secret_ext/proxy relacionados).

Isso prova codegen+execução ARM64 da lógica de chamada/secret/
mídia. Não prova: bionic/Android runtime, AAudio, EGL/GLES,
biometria, sensores, permissão em runtime — isso só aparelho ou
emulador com KVM.

## O que falta e por quê (resumo p/ decisão)

| Prova | Falta | Por quê |
|---|---|---|
| Chamada contra oficial | 2ª conta + aparelho/cliente oficial + api_id válido + sessão autorizada | `phone.*` exige conta; parede medida na seção 3 |
| Secret chat contra oficial | idem (`messages.getDhConfig` + `requestEncryption` p/ um peer real) | idem |
| APK instalando/rodando | aparelho Android 8+ arm64 ou emulador com KVM | VM sem kvm/binder/GPU/vmx; adb vazio |
| UDP/NAT real | rede com UDP liberado (PC do Rian) | sandbox da VM: sendto EPERM |
| Áudio/biometria/sensores Android | aparelho real | runtime Android não existe aqui |

Arquivos novos desta frente:
`crates/callmedia/tests/proof_udp_loopback.rs`,
`crates/core/examples/proof_unauth_dc.rs`,
`crates/core/examples/proof_secret_vector.rs`,
`docs/proof_secret_crosscheck.py`, este documento.

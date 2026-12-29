# telegram-callmedia — mídia de chamada em Rust puro

Frente B (mídia/áudio) da chamada pura: group call de áudio e 1:1
P2P (tgcalls). Tudo sans-I/O e testável sem rede nem placa de som;
quem dirige socket UDP, relógio e UI é o coordenador/core.

## O que tem

| Módulo | O quê |
|---|---|
| `pcm` | Traits `PcmSource`/`PcmSink` (48 kHz mono f32), ring buffer p/ callbacks, downmix/upmix, resampler linear com estado, nível `-dBov` p/ header extension |
| `codec` | Opus mono 48 kHz (`rusty-opus` 1.2, puro, zero deps): encode VoIP 20 ms FEC on/DTX off, decode + PLC + FEC, duração pelo TOC |
| `aec` | Trait `EchoCanceller` + `SonoraAec` (sonora 0.3: AEC3+NS+AGC2, port puro do WebRTC APM), frames de 10 ms com referência de render; `NoAec` passthrough |
| `jitter` | `SimpleJitter` (reordenação por seq estendido, PLC sinalizado) e `NetEqReceiver` (neteq 1.0 adaptativo + PLC, decoder Opus **nosso** injetado via `AudioDecoderFactory` — ropus fora) |
| `envelope` | JSON do group call campo-a-campo igual ao `crates/calls/src/group.rs`: join `{ssrc,ufrag,pwd,fingerprints}`, resposta `{transport{...candidates},audio{payload-types,rtp-hdrexts}}` |
| `transport` | str0m 0.26 **RTP-mode + DirectApi** (sem SDP): identidade local antes do join, `apply_remote(envelope)` pina PT/extensões e SSRCs, ICE controlling, DTLS active (SFU passive), `poll()`/`handle_datagram()`/`handle_timeout()` sans-I/O |
| `p2p` | Transporte 1:1 tgcalls (mesmo str0m/provider): identidade própria (`actpass` caller / `passive` callee), candidates SDP host/srflx p/ trickle, `apply_initial_setup` idempotente (ICE controlling/DTLS active/SCTP client = caller), datachannel negociado stream 0 label `""` (`MediaState` texto), Opus sem audio-level, PT pinado via rebuild c/ mesma identidade |
| `stun` | STUN sans-I/O mínimo (RFC 5389): `binding_request`/`parse_binding_response` (XOR-MAPPED-ADDRESS IPv4/IPv6) p/ descobrir o srflx no socket da chamada |
| `crypto_provider` | Provider RustCrypto próprio p/ o str0m (ver "Onde o C quase entrou") |
| `pipeline` | `SendPipeline` (fonte→AEC→Opus, tick 20 ms) e `ReceivePipeline` (NetEq por SSRC→mix com ganho por participante→sink, tick 10 ms) |
| `audio_cpal` | Feature `audio`: captura/reprodução do SO via cpal 0.18, convertendo canais/taxa do dispositivo ↔ 48 kHz mono nas callbacks |

Por que RTP-mode e não frame-mode do str0m: `Event::MediaData` não
carrega SSRC e group call tem um SSRC por participante. Em RTP-mode
recebemos header completo (ssrc/seq/ts/pt/marker/audio-level), que é
exatamente a entrada do NetEq por SSRC, e enviamos com
`StreamTx::write_rtp` controlando seq/ts/marker.

Dois tempos do envelope: ufrag/pwd/fingerprint nascem antes do join;
PT e extensões pinados só vêm na resposta. Guardamos cert DTLS +
credenciais ICE e, se o SFU pinar PT/ext diferente do default
(111/audio-level id 1), reconstruímos o `Rtc` com a **mesma**
identidade — o fingerprint anunciado continua válido (provado em
teste com PT 96).

## Provas (números medidos nesta VM)

```
cargo test -p telegram-callmedia            # 31/31
cargo clippy -p telegram-callmedia --all-targets -- -D warnings
cargo clippy -p telegram-callmedia --all-targets --features audio -- -D warnings
cargo fmt --check
cargo check -p telegram-callmedia --target aarch64-linux-android   # default, sem cpal
```

- **Opus loopback** (seno 440 Hz, 1 s, 50 frames de 20 ms):
  7020 B/s (≈56 kbps VBR p/ alvo 48k), energia saída/entrada ×1,002,
  correlação máx. (busca de atraso) 0,999.
- **NetEq**: 50 pacotes Opus inseridos → 100/100 frames de 10 ms
  audíveis, delay alvo 20 ms.
- **AEC sonora**: eco puro (captura = render ×0,5) após 3 s de
  convergência: energia residual ×0,0000 do eco de entrada.
- **Transporte loopback sem rede** (dois peers em memória, relógio
  simulado): ICE+DTLS+SRTP conectam, PT 96 pinado via envelope,
  pacote Opus de 227 B chega íntegro (ssrc/pt/seq/ts/marker conferem).
- **P2P 1:1 loopback sem rede** (Alice caller/Bob callee, relógio
  simulado): candidates SDP trocados antes do `initialSetup`
  (enfileirados), setup cruzado idempotente, PT 96 via rebuild c/
  mesma identidade, `Connected` + `DataChannelOpen` nos dois, Opus
  A→B e B→A payload idêntico, `MediaState` JSON texto A↔B no
  datachannel stream 0. STUN: vetores XOR-MAPPED IPv4/IPv6 +
  recusas (txid/tipo/magic/truncado).
- **Cert DTLS** próprio: 324 B cert DER, 138 B chave PKCS8 (P-256).
- Zero `unwrap`/`expect`/`panic` em produção (lints `deny` no
  Cargo.toml; testes têm `allow` local).

## Onde o C quase entrou (e como saiu)

`cargo tree -p telegram-callmedia --edges normal` (default):
**126 pacotes, nenhum** `aws-lc*`, `ring`, `openssl`, `alsa*`,
`cpal`, `cc`, `bindgen`, `cmake`. (`libc` aparece como crate de
bindings — não compila C; é usado por getrandom/sonora-simd etc.)

Três armadilhas de feature, todas provadas com `cargo tree -i`:

1. **str0m default** = `aws-lc-rs` + examples → `default-features=false`.
2. **str0m feature `rust-crypto`** também puxa C: ela liga
   `str0m-rust-crypto` → `dimpl/rcgen`, e no **dimpl 0.9** a feature
   `rcgen` força `aws-lc-rs`. O dimpl 0.10 corrigiu
   (`rcgen = ["dep:rcgen"]`), mas o str0m 0.26 fixa dimpl 0.9.
   Solução: provider próprio (`crypto_provider.rs`, adaptado do
   str0m-rust-crypto 0.7 MIT/Apache) sobre dimpl 0.9
   `rust-crypto` **sem** rcgen; certificado gerado com p256
   (assina) + rcgen só como encoder X.509
   (`default-features=false`, sem backend ring/aws-lc). Quando o
   str0m subir p/ dimpl ≥0.10, apagar o provider e voltar à feature.
3. **neteq default** (`native`) puxa cpal/alsa-sys (C), axum e o
   codec ropus → `default-features=false` + decoder nosso injetado.

O único FFI/C intencional é a feature **`audio`** (cpal →
ALSA/CoreAudio/WASAPI/AAudio), isolada na borda. Default compila na
VM e no `cargo check --target aarch64-linux-android` (sem NDK clang:
nada de C p/ compilar).

## Como o coordenador liga

```rust
// 1. identidade + join
let mut transport = GroupCallTransport::new(TransportConfig::new(ssrc), now)?;
let join_json = transport.local_join().to_json()?; // -> phone.joinGroupCall params
transport.add_local_candidate(socket.local_addr()?)?;
// 2. resposta do SFU (updateGroupCallConnection.params)
transport.apply_remote(RemoteParams::parse(&params_json)?, &participant_ssrcs, now)?;
// 3. loop: poll() -> Transmit p/ o socket, Rtp -> ReceivePipeline::insert,
//    Timeout -> dormir até lá; datagrama -> handle_datagram();
//    tick_send() 20ms -> transport.send_opus(...);
//    tick_receive() 10ms -> sink + feed_render_reference() do AEC.
```

Participante entrou/saiu: `transport.expect_remote_ssrc(ssrc)` /
`remove_remote_ssrc(ssrc)` + `ReceivePipeline::remove_participant`.
Volume do participante: `ReceivePipeline::set_gain(ssrc, volume/10000)`.

## Limites honestos

- **Não testado contra o SFU real do Telegram** (sem login nesta
  frente): envelope, PT 111 default, ICE controlling e DTLS active
  seguem a forma documentada/da frente de sinalização; o loopback é
  peer-a-peer em memória. Primeiro teste real pode revelar: SFU
  exigindo `payload-types`/`rtp-hdrexts` também no join (hoje o join
  sai mínimo, como o `JoinPayload::audio` da frente calls), TWCC/
  transport-cc, ou NACK/RTX (não declaramos RTX; FEC in-band ligado).
- Candidates remotos: só UDP host/srflx/relay (TCP recusado com erro;
  envelope do Telegram é UDP). Group call sem STUN/TURN próprios:
  candidate local é o endereço do socket bindado — atrás de NAT, o
  SFU precisa alcançar esse endereço ou o coordenador adiciona srflx
  descoberto. No 1:1, srflx sai do `stun` (binding no socket da
  chamada); TURN/relay não implementado.
- SCTP/datachannel só no 1:1 (`p2p`, stream 0 negociado); group
  call não usa. Sem vídeo. `declare_remote_audio` com PT novo depois
  de conectado reconstrói o `Rtc` e derruba a associação — declarar
  antes de conectar.
- Resampler da borda cpal é linear (voz ok, música não). Callback do
  cpal aloca Vec em formatos i16/u16 e no downmix — aceitável p/
  primeira versão, otimizar se virar hot path.
- `seq`/`timestamp` RTP iniciais derivam do SSRC se o coordenador
  não randomizar (RFC 3550 recomenda aleatório; `TransportConfig`
  aceita os dois).
- AEC: convergência provada em eco sintético estacionário; eco real
  com delay variável depende de `set_stream_delay_ms` e do relógio
  de reprodução do coordenador.
- NetEq por SSRC sem teto de participantes: group call gigante =
  muitos NetEqs; limitar/mutar os inaudíveis é decisão do core.

## Vídeo + NAT (itens 5–6, 2026-12-25)

- **Codec puro existe e é realtime**: VP8 encode+decode via
  `vp8-encoder`/`vp8-decoder` =0.1.3 (zero deps, MIT/Apache +
  NOTICE BSD-3 do decoder de referência RFC 6386 em `NOTICE-vp8`),
  VP9 via `rusty_vp9` 0.4 (já era dep do app p/ stickers). Medição
  release nesta VM (1,5 core): 640×360, enc 7,46 ms/frame + dec
  1,51 ms/frame a ~434 kbps. VP8 é o primário (PLI nativo); VP9
  secundário (PLI = recriar encoder, rusty_vp9 não expõe keyframe
  forçado). H.264 puro existe (`rusty_h264`) mas o Telegram não o
  negocia nas chamadas WebRTC — fora do caminho.
- Módulos: `video` (I420, test pattern, conversões, encoder/decoder),
  `rtp_video` (packetizer/depacketizer RFC 7741/9628, RTX),
  `camera` (feature `camera`, V4L2/YUYV; sem device = erro limpo e
  test pattern), transporte group/1:1 com mid de vídeo, simulcast
  SIM/FID no join, PTs pinados pelo SFU/peer, PLI.
- **NAT**: `turn` é cliente TURN RFC 5766 completo (Allocate com
  long-term auth MD5, Refresh, CreatePermission, ChannelBind,
  ChannelData/Send indication, retransmissão) testado contra
  servidor simulado em memória que valida MESSAGE-INTEGRITY.
  `reflector` é o relay proprietário do tgcalls (candidate hostname
  `reflector-<id>-<tag>.reflector`, header de 24B reconstruído de
  fontes públicas — **não provado contra o servidor real**).
  `relay` junta os dois no ICE do str0m (relay candidate real no
  TURN, sintético TEST-NET-1 no reflector, nunca no fio).
- Simulação Alice/Bob: vídeo VP8 real atravessando ICE/DTLS/SRTP
  **só via reflector** (sem candidate host) + PLI; group com PT
  pinado ≠ default. O sim de grupo tem flake conhecido do relógio
  simulado (~1/6 sem pacotes; teste tenta o cenário 3×).
- Limites: câmera runtime não provada (VM sem `/dev/video*`, só
  compilação da feature); PTs 1:1 assumidos estilo libwebrtc
  (96/97/98/99, não verificados contra peer real); SFU/peer reais
  só com login; screencast não implementado.

# telegram-calls

Sinalização/protocolo de chamadas em Rust puro (sem C, sem TL/grammers,
sem mídia). O core traduz `signaling::{CallRequest, CallEvent}` de/para
grammers; ICE/DTLS/SRTP/Opus são de outra frente.

- `group` — group call de áudio: envelope JSON do `phone.joinGroupCall`
  (ssrc/ufrag/pwd/fingerprints DTLS, ssrc-groups, payload-types opus),
  parse da resposta do SFU (`transport` + candidates + `audio`/`video`,
  PT de opus pinado), participantes (pinagem SSRC → peer) e estado com
  rejoin (backoff, SSRC duplicado, `checkGroupCall`).
- `p2p` — 1:1 V2 P2P: DH 2048 (validação de primo seguro/g, limites
  do público), `g_a_hash`, fingerprint, derivação MTProto 2.0 de
  pacote + AES-256-CTR (x por direção/canal) com o enquadramento de
  registros do tgcalls (custom `0x7f` com len, empty `0xfe`, ack
  `0xff`, bits single/requires-ack, anti-replay por contador com
  janela de 64, fila de acks), JSON de controle capitalizado
  (`InitialSetup` com `renomination`, `Candidates`,
  `NegotiateChannels` com `exchangeId` + `audio_content` opus,
  `MediaState` com `lowBattery`; parse aceita o minúsculo legado,
  desconhecido preservado), negociação de canais offer/answer e
  máquina request/accept/confirm/discard. `udp_reflector` é anunciado
  só p/ o servidor entregar endpoints STUN/TURN; o transporte via
  reflector não é implementado.
- `signaling` — tipos TL-agnósticos (pedidos/eventos, protocolo,
  endpoints STUN/TURN/reflector, motivos de descarte).

## Provado aqui (sem login)

- Vetores: AES-CTR NIST SP 800-38A; derivação msg_key/aes_key/aes_iv
  nos 4 valores de `x` calculada independentemente; fingerprint.
- Roundtrip JSON do envelope de join e do controle V2; parse de
  envelope de resposta na forma documentada (candidates com números
  como strings); RTMP/sem-transport → `UnsupportedMode`.
- Simulação local de duas pontas 1:1: request/accept/confirm com DH
  real (primo RFC 3526 só no teste), mesma chave/fingerprint, pacotes
  de sinalização cifrados nos dois sentidos com ack de volta,
  negociação de canais offer/answer completa, replay/adulteração/
  fingerprint errado rejeitados.
- `cargo test -p telegram-calls` 20/20 (17 unit + 3 simulação),
  `cargo clippy -p telegram-calls --all-targets -- -D warnings`
  limpo, `rustfmt`, zero `unwrap`/`expect`/`panic` em produção.

## Só login/peer real prova

- Servidor aceitar o envelope mínimo de join e a forma exata da
  resposta (campos extras são tolerados/preservados, mas não vistos).
- Peer real aceitar o `phoneCallProtocol` V2 anunciado (camadas
  65..=92, versões `"9.0.0"`/`"8.0.0"` — 12+ seria V3 gzip/SCTP) e
  responder no mesmo enquadramento/JSON (tipos novos caem em
  `Unknown` sem derrubar a chamada).
- DH com o `p`/`g` reais do `messages.getDhConfig` e os endpoints
  STUN/TURN devolvidos no `phoneCall`.
- Conference calls E2E e RTMP/stream: fora de escopo (erro tipado).

## Integração

Integrado ao workspace (members + sem `[workspace]` vazio): o core
depende deste crate e traduz TL cru <-> sinalização em
`crates/core/src/call_service.rs`; a mídia é do `telegram-callmedia`
dirigido pela UI (`crates/app/src/call_media.rs`). Deps nas mesmas
versões do core: serde/serde_json, aes, sha1, sha2, num-bigint,
num-traits, getrandom — tudo Rust puro.

## Vídeo + NAT (itens 5–6, 2026-12-25)

- Group: `JoinPayload::with_video(base, layers)` anuncia SIM/FID +
  payload-types opus/VP8/rtx/VP9/rtx + extensões do tgcalls já no
  join (câmera liga depois sem rejoin; o joinGroupCall deve ir com
  `video_stopped: false`). `MediaSection` lê PTs de vídeo/RTX da
  resposta; `ParticipantVideo::primary_ssrcs/rtx_ssrc_for` extrai as
  fontes p/ a mídia esperar.
- 1:1: `video_content(ssrc, rtx)` + `ChannelNegotiation::set_local_video`
  negociam áudio+vídeo no `NegotiateChannels` (FID, VP8 96/rtx 97,
  VP9 98/rtx 99 — PTs libwebrtc assumidos, não provados contra peer
  real); ligar/desligar câmera é `MediaState.videoState`.
- NAT: `signaling::classify_connections` separa STUN, TURN RFC 5766
  e reflector (clássico ou disfarçado com username `"reflector"` +
  password hex do peer_tag, que NÃO fala RFC 5766) p/ o driver de
  mídia montar os relay candidates.

## V3 Telegram Web + screencast (2026-12-25)

- Versões anunciadas `13.0.0/12.0.0/9.0.0/8.0.0` (V3 p/ Web,
  V2 p/ nativos; servidor mescla). 10/11 (SDP) e 14+ não são
  anunciados. Core captura o `protocol` mesclado +
  `custom_parameters` e escolhe o enquadramento.
- `v3` — JSON → gzip (flate2/miniz_oxide puro, teto 2 MiB na
  volta) → pacote cru `seq_be||gzip` cifrado MTProto 2.0
  (x 128/136, anti-replay) → SCTP próprio sans-I/O tunelado no
  signaling (5000/5000, stream 0 binário ordenado PPID 53,
  INIT/cookie/DATA/SACK/fragmentação/retransmissão/heartbeat/
  shutdown, sem extensões p/ o dcsctp usar DATA comum).
  Timers `network_sctp_*` dos custom parameters; fast-path TGFP
  só se o servidor ligar.
- Screencast no fio = segundo conteúdo `video` (ordem áudio,
  câmera, tela) + `MediaState.screencastState`; ligar/desligar
  no meio = renegociação `NegotiateChannels` com novo
  `exchangeId` (`ChannelNegotiation::set/clear_local_screencast`).
- Captura: X11 cru (GetImage, sem cursor); Wayland
  `zwlr_screencopy` cru + wl_shm (feature `screencast-wayland`);
  portal ScreenCast com D-Bus cru + fd PipeWire e cliente
  PipeWire nativo Core/Registry (feature `screencast-portal`) —
  pump de frames ClientNode do portal ainda não implementado
  (grant+fd prontos; GNOME/KDE dependem disso). Encode VP8 é do
  callmedia via UI (`ScreencastParams` sugere 1.2/2.5/4 Mbps).
- Simulação Alice/Bob V3 em `tests/sim_v3.rs`: handshake,
  fila pré-handshake, screencast on/off, fragmentação, perda+
  retransmissão, reordenação/duplicação, CRC adulterado,
  fast-path sem duplicar, frame sintético→I420, X11 real gated
  por `TELEGRAM_TEST_X11_DISPLAY`.
- Só peer real prova: interop com WebK/WebA (quem inicia o SCTP,
  cookie do dcsctp, timers), portal/PipeWire e compositor
  Wayland reais, cursor no X11.

//! Simulação Alice/Bob V3 (Telegram Web): handshake SCTP tunelado,
//! JSON gzip cifrado, negociação áudio+vídeo+screencast,
//! renegociação de tela, perda/reordenação/fragmentação.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use telegram_calls::p2p::{CallKey, ChannelNegotiation, ControlMessage};
use telegram_calls::screencast::{
    PixelFormat, ScreenFrame, ScreenSource, ScreencastParams, SyntheticScreenSource,
};
use telegram_calls::signaling::{CallProtocol, SignalingVersion};
use telegram_calls::v3::{SctpOptions, V3Signaling};

fn test_key() -> CallKey {
    let mut raw = [0u8; 256];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = (i * 7 + 3) as u8;
    }
    CallKey(raw)
}

fn pair(options: SctpOptions) -> (V3Signaling, V3Signaling) {
    let key = test_key();
    (
        V3Signaling::new(&key, true, options).unwrap(),
        V3Signaling::new(&key, false, options).unwrap(),
    )
}

/// Entrega pacotes alternando lados até esvaziar; devolve JSONs
/// recebidos por (alice, bob).
fn pump(
    alice: &mut V3Signaling,
    bob: &mut V3Signaling,
    mut to_bob: Vec<Vec<u8>>,
    mut to_alice: Vec<Vec<u8>>,
    now_ms: u64,
) -> (Vec<String>, Vec<String>) {
    let (mut alice_json, mut bob_json) = (Vec::new(), Vec::new());
    for _ in 0..64 {
        if to_bob.is_empty() && to_alice.is_empty() {
            break;
        }
        for packet in std::mem::take(&mut to_bob) {
            let (jsons, back) = bob.receive_packet(&packet, now_ms).unwrap();
            bob_json.extend(jsons);
            to_alice.extend(back);
        }
        for packet in std::mem::take(&mut to_alice) {
            let (jsons, back) = alice.receive_packet(&packet, now_ms).unwrap();
            alice_json.extend(jsons);
            to_bob.extend(back);
        }
    }
    (alice_json, bob_json)
}

fn establish(alice: &mut V3Signaling, bob: &mut V3Signaling) {
    let init = alice.start(0);
    assert_eq!(init.len(), 1, "caller manda INIT");
    let (_, bob_json) = pump(alice, bob, init, Vec::new(), 0);
    assert!(bob_json.is_empty());
    assert!(alice.is_established() && bob.is_established());
}

#[test]
fn negociacao_de_versao_web_v3_nativo_v2() {
    let ours = CallProtocol::p2p();
    assert_eq!(
        ours.library_versions,
        vec!["13.0.0", "12.0.0", "9.0.0", "8.0.0"]
    );
    let web = CallProtocol {
        library_versions: vec!["13.0.0".into(), "12.0.0".into()],
        ..ours.clone()
    };
    let merged = ours.negotiated_with(&web).unwrap();
    assert_eq!(
        SignalingVersion::of_library_version(&merged),
        SignalingVersion::V3
    );
    let native = CallProtocol {
        library_versions: vec!["9.0.0".into(), "8.0.0".into()],
        ..ours.clone()
    };
    let merged = ours.negotiated_with(&native).unwrap();
    assert_eq!(
        SignalingVersion::of_library_version(&merged),
        SignalingVersion::V2
    );
}

#[test]
fn handshake_e_json_gzip_dos_dois_lados() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    // Mensagem antes do handshake fica na fila e sai com o cookie.
    let early = alice
        .send_json(r#"{"@type":"InitialSetup","ufrag":"alice"}"#, 0)
        .unwrap();
    let init = alice.start(0);
    let mut to_bob = init;
    to_bob.extend(early);
    let (_, bob_json) = pump(&mut alice, &mut bob, to_bob, Vec::new(), 0);
    assert!(alice.is_established() && bob.is_established());
    assert_eq!(bob_json.len(), 1);
    assert!(bob_json[0].contains("alice"));

    let reply = bob
        .send_json(r#"{"@type":"InitialSetup","ufrag":"bob"}"#, 10)
        .unwrap();
    let (alice_json, _) = pump(&mut alice, &mut bob, Vec::new(), reply, 10);
    assert_eq!(alice_json.len(), 1);
    assert!(alice_json[0].contains("bob"));
}

#[test]
fn screencast_negocia_renegocia_e_desliga() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    establish(&mut alice, &mut bob);

    let mut alice_neg = ChannelNegotiation::new();
    alice_neg.set_local_video(1000, 1001);
    alice_neg.set_local_screencast(2000, 2001);
    let proposal = alice_neg.propose(500).unwrap();
    let packets = alice.send_message(&proposal, 20).unwrap();
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 20);
    assert_eq!(bob_json.len(), 1);
    let received = ControlMessage::parse(&bob_json[0]).unwrap();

    let mut bob_neg = ChannelNegotiation::new();
    bob_neg.set_local_video(3000, 3001);
    let (reply, ready) = bob_neg.apply_remote(&received, 600);
    assert!(ready);
    assert_eq!(bob_neg.peer_audio_ssrc(), Some(500));
    assert_eq!(
        bob_neg.peer_video_ssrc(),
        Some(1000),
        "primeiro vídeo = câmera"
    );
    assert_eq!(bob_neg.peer_screencast_ssrc(), Some(2000), "segundo = tela");
    assert_eq!(bob_neg.peer_screencast_rtx_ssrc(), Some(2001));
    assert_eq!(bob_neg.peer_screencast_vp8_pt(), Some(96));

    // Reply de bob volta p/ alice.
    let packets = bob.send_message(&reply.unwrap(), 30).unwrap();
    let (alice_json, _) = pump(&mut alice, &mut bob, Vec::new(), packets, 30);
    let received = ControlMessage::parse(&alice_json[0]).unwrap();
    let (none, ready) = alice_neg.apply_remote(&received, 500);
    assert!(ready && none.is_none());
    assert_eq!(alice_neg.peer_video_ssrc(), Some(3000));
    assert_eq!(alice_neg.peer_screencast_ssrc(), None);

    // MediaState com screencastState active.
    let state = ControlMessage::MediaState {
        muted: false,
        low_battery: false,
        video_state: "active".into(),
        screencast_state: "active".into(),
        video_rotation: 0,
    };
    let packets = alice.send_message(&state, 40).unwrap();
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 40);
    match ControlMessage::parse(&bob_json[0]).unwrap() {
        ControlMessage::MediaState {
            screencast_state, ..
        } => assert_eq!(screencast_state, "active"),
        other => panic!("esperado MediaState, veio {other:?}"),
    }

    // Desligar a tela renegocia sem o segundo conteúdo.
    alice_neg.clear_local_screencast();
    let proposal = alice_neg.propose(500).unwrap();
    let packets = alice.send_message(&proposal, 50).unwrap();
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 50);
    let received = ControlMessage::parse(&bob_json[0]).unwrap();
    let (_, ready) = bob_neg.apply_remote(&received, 600);
    assert!(ready);
    assert_eq!(bob_neg.peer_video_ssrc(), Some(1000));
    assert_eq!(
        bob_neg.peer_screencast_ssrc(),
        None,
        "tela desligada limpa SSRC"
    );
    // Sem mudança, propose não repete.
    assert!(alice_neg.propose(500).is_none());
}

#[test]
fn fragmentacao_mensagem_grande() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    establish(&mut alice, &mut bob);
    // JSON bem maior que um pacote SCTP (1200B): fragmenta e remonta.
    let big = format!(
        "{{\"@type\":\"Candidates\",\"candidates\":[{}]}}",
        (0..200)
            .map(|i| format!(
                "{{\"sdpString\":\"candidate:{i} 1 udp 1 10.0.0.{i} 5000 typ host\"}}"
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(big.len() > 4096);
    let packets = alice.send_json(&big, 100).unwrap();
    assert!(
        packets.iter().all(|p| p.len() <= 1200),
        "nenhum pacote SCTP passa de 1200B (fragmentação + cwnd)"
    );
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 100);
    assert_eq!(bob_json, vec![big]);
}

#[test]
fn perda_e_retransmissao_por_tick() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    establish(&mut alice, &mut bob);
    let packets = alice
        .send_json(r#"{"@type":"Candidates","n":1}"#, 1000)
        .unwrap();
    assert!(!packets.is_empty());
    // Perde tudo; tick antes do RTO não reenvia, depois reenvia.
    assert!(alice.tick(1100).is_empty());
    let resent = alice.tick(2000);
    assert!(!resent.is_empty(), "RTO retransmite DATA não confirmado");
    let (_, bob_json) = pump(&mut alice, &mut bob, resent, Vec::new(), 2000);
    assert_eq!(bob_json.len(), 1);
    assert!(bob_json[0].contains("Candidates"));
}

#[test]
fn reordenacao_e_duplicacao() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    establish(&mut alice, &mut bob);
    let mut packets = Vec::new();
    for n in 0..3 {
        packets.extend(
            alice
                .send_json(&format!("{{\"@type\":\"Candidates\",\"n\":{n}}}"), 100)
                .unwrap(),
        );
    }
    packets.reverse();
    packets.push(packets[0].clone()); // duplicado
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 100);
    assert_eq!(bob_json.len(), 3, "ordenado e sem duplicar: {bob_json:?}");
    assert!(bob_json[0].contains("\"n\":0"));
    assert!(bob_json[2].contains("\"n\":2"));
}

#[test]
fn pacote_adulterado_e_rejeitado_sem_derrubar() {
    let (mut alice, mut bob) = pair(SctpOptions::default());
    establish(&mut alice, &mut bob);
    let mut packets = alice.send_json(r#"{"@type":"Candidates"}"#, 100).unwrap();
    packets[0][20] ^= 0xff; // quebra CRC32c
    assert!(bob.receive_packet(&packets[0], 100).is_err());
    // Associação continua viva: a próxima mensagem fica retida
    // atrás do TSN perdido e a retransmissão entrega as duas.
    let packets = alice.send_json(r#"{"@type":"MediaState"}"#, 200).unwrap();
    let (_, bob_json) = pump(&mut alice, &mut bob, packets, Vec::new(), 200);
    assert!(bob_json.is_empty(), "ordenado: espera o TSN perdido");
    let resent = alice.tick(2000);
    let (_, bob_json) = pump(&mut alice, &mut bob, resent, Vec::new(), 2000);
    assert_eq!(bob_json.len(), 2);
}

#[test]
fn fast_path_entrega_antes_do_handshake_sem_duplicar() {
    let options = SctpOptions {
        fast_path: true,
        ..SctpOptions::default()
    };
    let (mut alice, mut bob) = pair(options);
    let init = alice.start(0);
    let early = alice.send_json(r#"{"@type":"InitialSetup"}"#, 0).unwrap();
    assert!(!early.is_empty(), "envelope TGFP sai já; SCTP fica na fila");
    // Envelope chega antes do INIT: bob entrega o JSON já.
    let envelope = early[0].clone();
    let (jsons, _) = bob.receive_packet(&envelope, 0).unwrap();
    assert_eq!(jsons.len(), 1);
    // Handshake completa e a cópia SCTP não duplica.
    let mut to_bob = init;
    to_bob.extend(early.into_iter().skip(1));
    let (_, bob_json) = pump(&mut alice, &mut bob, to_bob, Vec::new(), 0);
    assert!(bob_json.is_empty(), "dedup envelope×SCTP: {bob_json:?}");
    assert!(alice.is_established() && bob.is_established());
}

#[test]
fn frame_sintetico_escala_e_i420() {
    let mut source = SyntheticScreenSource::new(1920, 1080);
    let frame = source.next_frame().unwrap().unwrap();
    assert_eq!((frame.width, frame.height), (1920, 1080));
    let scaled = frame.scaled_to_fit(1280, 720);
    assert_eq!((scaled.width, scaled.height), (1280, 720));
    let i420 = scaled.to_i420();
    assert_eq!(i420.len(), 1280 * 720 * 3 / 2);
    let params = ScreencastParams::for_size(1920, 1080);
    assert_eq!(params.bitrate_bps, 2_500_000);

    // BGRA → RGBA troca canais.
    let frame = ScreenFrame {
        width: 1,
        height: 1,
        stride: 4,
        format: PixelFormat::Bgra,
        data: vec![10, 20, 30, 40],
        timestamp_us: 0,
    };
    assert_eq!(frame.to_rgba(), vec![30, 20, 10, 255], "alfa forçado opaco");
}

/// X11 real (Xvfb): `TELEGRAM_TEST_X11_DISPLAY=:99 cargo test`.
#[test]
fn x11_captura_real_se_display_dado() {
    let Ok(display) = std::env::var("TELEGRAM_TEST_X11_DISPLAY") else {
        return;
    };
    let mut source = telegram_calls::screencast::X11ScreenSource::open(Some(&display)).unwrap();
    let (width, height) = source.dimensions();
    assert!(width > 0 && height > 0);
    let frame = source.next_frame().unwrap().unwrap();
    assert_eq!((frame.width, frame.height), (width, height));
    assert_eq!(frame.data.len(), frame.stride * height as usize);
    assert_eq!(frame.to_i420().len(), (width * height * 3 / 2) as usize);
}

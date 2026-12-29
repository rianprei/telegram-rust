//! Simulação local de duas pontas 1:1 V2: DH completo
//! (request/accept/confirm) + pacotes de sinalização cifrados nos dois
//! sentidos, acks e negociação de canais offer/answer, sem servidor e sem login.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use telegram_calls::p2p::{
    ChannelNegotiation, ControlMessage, DhConfig, DhExchange, IceCandidate, P2pCall,
};
use telegram_calls::signaling::{
    CallProtocol, CallRef, CallRequest, DiscardReason, PeerRef, PhoneConnection,
};

/// Primo seguro RFC 3526 (grupo 14, 2048 bits) só p/ teste local;
/// em produção p/g vêm do `messages.getDhConfig`.
fn test_config() -> DhConfig {
    let hex = concat!(
        "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74",
        "020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f1437",
        "4fe1356d6d51c245e485b576625e7ec6f44c42e9a637ed6b0bff5cb6f406b7ed",
        "ee386bfb5a899fa5ae9f24117c4b1fe649286651ece45b3dc2007cb8a163bf05",
        "98da48361c55d39a69163fa8fd24cf5f83655d23dca3ad961c62f356208552bb",
        "9ed529077096966d670c354e4abc9804f1746c08ca18217c32905e462e36ce3b",
        "e39e772c180e86039b2783a2ec07a28fb5c55df06f4c52c9de2bcbf695581718",
        "3995497cea956ae515d2261898fa051015728e5a8aacaa68ffffffffffffffff",
    );
    let mut p = [0u8; 256];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        p[i] = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap();
    }
    DhConfig { p, g: 2 }
}

#[test]
fn dh_deterministico_duas_pontas_mesma_chave() {
    let config = test_config();
    config.validate().unwrap();
    let mut a_priv = [0u8; 256];
    a_priv[254] = 0x30;
    a_priv[255] = 0x39; // 12345
    let mut b_priv = [0u8; 256];
    b_priv[253] = 0x01;
    b_priv[254] = 0x09;
    b_priv[255] = 0x32; // 67890
    let a = DhExchange::with_private(config.clone(), a_priv).unwrap();
    let b = DhExchange::with_private(config, b_priv).unwrap();
    let key_a = a.finish(&b.public()).unwrap();
    let key_b = b.finish(&a.public()).unwrap();
    assert_eq!(key_a.0, key_b.0);
    assert_eq!(key_a.fingerprint(), key_b.fingerprint());
    assert_eq!(
        key_a.verification_hash(&a.public()),
        key_b.verification_hash(&a.public())
    );
    // Público fora dos limites é rejeitado.
    assert!(a.finish(&[0u8; 256]).is_err());
    assert!(a.finish(&[1u8; 10]).is_err());
}

#[test]
fn simulacao_request_accept_confirm_e_pacote_cifrado() {
    let config = test_config();
    let protocol = CallProtocol::v2_p2p();
    // V2 no fio: versões 9/8 (12+ seria V3), reflector anunciado só
    // p/ o servidor entregar endpoints STUN/TURN.
    assert_eq!(protocol.library_versions, vec!["9.0.0", "8.0.0"]);
    assert!(protocol.udp_p2p && protocol.udp_reflector);
    assert_eq!((protocol.min_layer, protocol.max_layer), (65, 92));
    assert!(protocol.supports_v2_p2p());
    let call_ref = CallRef {
        id: 42,
        access_hash: 43,
    };

    // A liga: requestCall leva só o hash.
    let (mut caller, request) = P2pCall::start_outgoing(
        PeerRef::User {
            id: 7,
            access_hash: 8,
        },
        config.clone(),
        protocol.clone(),
        false,
    )
    .unwrap();
    let g_a_hash = match request {
        CallRequest::RequestCall { g_a_hash, .. } => g_a_hash,
        other => panic!("pedido inesperado: {other:?}"),
    };
    assert_eq!(g_a_hash.len(), 32);
    caller.on_waiting(call_ref).unwrap();

    // B recebe, aceita: acceptCall leva g_b.
    let mut callee = P2pCall::incoming(call_ref, &g_a_hash, protocol).unwrap();
    let g_b = match callee.accept(config).unwrap() {
        CallRequest::AcceptCall { g_b, .. } => g_b,
        other => panic!("pedido inesperado: {other:?}"),
    };

    // A fecha DH e confirma com g_a + fingerprint.
    let (g_a, fingerprint) = match caller.on_accepted(call_ref, &g_b).unwrap() {
        CallRequest::ConfirmCall {
            g_a,
            key_fingerprint,
            ..
        } => (g_a, key_fingerprint),
        other => panic!("pedido inesperado: {other:?}"),
    };
    let endpoints = vec![PhoneConnection::Webrtc {
        id: 1,
        ip: "91.108.56.1".to_string(),
        ipv6: String::new(),
        port: 14001,
        username: "u".to_string(),
        password: "p".to_string(),
        turn: true,
        stun: true,
    }];
    caller.on_confirm_response(endpoints.clone(), true).unwrap();
    callee
        .on_confirmed(&g_a, fingerprint, endpoints, true)
        .unwrap();
    assert_eq!(caller.state().name(), "established");
    assert_eq!(callee.state().name(), "established");
    assert_eq!(
        caller.key().unwrap().fingerprint(),
        callee.key().unwrap().fingerprint()
    );

    // Sinalização cifrada A -> B e B -> A (JSON de controle dentro
    // do registro custom, com ack de volta).
    let mut a_crypto = caller.signaling_crypto().unwrap();
    let mut b_crypto = callee.signaling_crypto().unwrap();
    let msg = ControlMessage::Candidates {
        candidates: vec![IceCandidate {
            sdp_string: "candidate:1 1 udp 2130706431 192.168.0.2 54321 typ host".to_string(),
        }],
    };
    let packet = a_crypto.seal(msg.to_json().unwrap().as_bytes()).unwrap();
    let payloads = b_crypto.open(&packet).unwrap();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        ControlMessage::parse(std::str::from_utf8(&payloads[0]).unwrap()).unwrap(),
        msg
    );
    // B confirma o seq de A (contador 1 | requires-ack); o pacote de
    // acks abre vazio em A e não pede ack de volta.
    let acks = b_crypto.drain_acks();
    assert_eq!(acks, vec![1 | (1 << 30)]);
    let ack_packet = b_crypto.seal_acks(&acks).unwrap().unwrap();
    assert!(a_crypto.open(&ack_packet).unwrap().is_empty());
    assert!(a_crypto.drain_acks().is_empty());
    assert_eq!(b_crypto.seal_acks(&[]).unwrap(), None);

    let media = ControlMessage::MediaState {
        muted: true,
        low_battery: false,
        video_state: "inactive".to_string(),
        screencast_state: "inactive".to_string(),
        video_rotation: 0,
    };
    let reply = b_crypto.seal(media.to_json().unwrap().as_bytes()).unwrap();
    let payloads = a_crypto.open(&reply).unwrap();
    assert_eq!(
        ControlMessage::parse(std::str::from_utf8(&payloads[0]).unwrap()).unwrap(),
        media
    );
    // Ack do MediaState também volta e abre vazio em B.
    let acks = a_crypto.drain_acks();
    assert_eq!(acks.len(), 1);
    let ack_packet = a_crypto.seal_acks(&acks).unwrap().unwrap();
    assert!(b_crypto.open(&ack_packet).unwrap().is_empty());

    // Negociação de canais completa: Alice propõe, Bob responde com
    // o mesmo exchangeId, Alice fecha sem novo reply.
    const ALICE_SSRC: u32 = 0x1111_1111;
    const BOB_SSRC: u32 = 0x2222_2222;
    let mut alice_neg = ChannelNegotiation::new();
    let mut bob_neg = ChannelNegotiation::new();
    let offer = alice_neg.propose(ALICE_SSRC).unwrap();
    assert!(alice_neg.propose(ALICE_SSRC).is_none());
    let offer_json = offer.to_json().unwrap();
    assert!(offer_json.contains(r#""@type":"NegotiateChannels""#));
    assert!(offer_json.contains(r#""subtype":"""#));
    let packet = a_crypto.seal(offer_json.as_bytes()).unwrap();
    let payloads = b_crypto.open(&packet).unwrap();
    let offer_at_bob = ControlMessage::parse(std::str::from_utf8(&payloads[0]).unwrap()).unwrap();
    assert_eq!(offer_at_bob, offer);
    let (reply, ready) = bob_neg.apply_remote(&offer_at_bob, BOB_SSRC);
    assert!(ready);
    assert_eq!(bob_neg.peer_audio_ssrc(), Some(ALICE_SSRC));
    assert_eq!(bob_neg.peer_opus_pt(), Some(111));
    let reply = reply.unwrap();
    let packet = b_crypto.seal(reply.to_json().unwrap().as_bytes()).unwrap();
    let payloads = a_crypto.open(&packet).unwrap();
    let reply_at_alice = ControlMessage::parse(std::str::from_utf8(&payloads[0]).unwrap()).unwrap();
    assert_eq!(reply_at_alice, reply);
    let (none, ready) = alice_neg.apply_remote(&reply_at_alice, ALICE_SSRC);
    assert!(none.is_none() && ready);
    assert_eq!(alice_neg.peer_audio_ssrc(), Some(BOB_SSRC));
    assert_eq!(alice_neg.peer_opus_pt(), Some(111));
    assert_eq!(alice_neg.peer_audio_level_ext(), None);
    // Acks da negociação drenam e confirmam nos dois sentidos.
    let acks = b_crypto.drain_acks();
    assert_eq!(acks.len(), 1);
    let ack_packet = b_crypto.seal_acks(&acks).unwrap().unwrap();
    assert!(a_crypto.open(&ack_packet).unwrap().is_empty());
    let acks = a_crypto.drain_acks();
    assert_eq!(acks.len(), 1);
    let ack_packet = a_crypto.seal_acks(&acks).unwrap().unwrap();
    assert!(b_crypto.open(&ack_packet).unwrap().is_empty());

    // Descarte.
    let discard = caller.discard(DiscardReason::Hangup, 61).unwrap();
    assert!(matches!(
        discard,
        Some(CallRequest::DiscardCall {
            duration_secs: 61,
            ..
        })
    ));
    caller.on_discarded(Some(DiscardReason::Hangup));
    assert_eq!(caller.state().name(), "discarded");
    assert!(caller.key().is_none());
}

#[test]
fn fingerprint_errado_nao_estabelece() {
    let config = test_config();
    let protocol = CallProtocol::v2_p2p();
    let call_ref = CallRef {
        id: 1,
        access_hash: 2,
    };
    let (mut caller, request) = P2pCall::start_outgoing(
        PeerRef::User {
            id: 7,
            access_hash: 8,
        },
        config.clone(),
        protocol.clone(),
        false,
    )
    .unwrap();
    let g_a_hash = match request {
        CallRequest::RequestCall { g_a_hash, .. } => g_a_hash,
        other => panic!("pedido inesperado: {other:?}"),
    };
    let mut callee = P2pCall::incoming(call_ref, &g_a_hash, protocol).unwrap();
    let g_b = match callee.accept(config).unwrap() {
        CallRequest::AcceptCall { g_b, .. } => g_b,
        other => panic!("pedido inesperado: {other:?}"),
    };
    let g_a = match caller.on_accepted(call_ref, &g_b).unwrap() {
        CallRequest::ConfirmCall { g_a, .. } => g_a,
        other => panic!("pedido inesperado: {other:?}"),
    };
    assert!(callee.on_confirmed(&g_a, 12345, Vec::new(), true).is_err());
    assert_eq!(callee.state().name(), "failed");
}

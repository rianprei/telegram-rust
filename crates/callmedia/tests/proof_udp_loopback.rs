//! Prova de chamada 1:1 com SOCKETS DE DATAGRAMA REAIS:
//! dois `P2pTransport` (caller/callee) trocando datagramas pelo
//! kernel — ICE/DTLS/SRTP/SCTP de verdade, Opus nos dois sentidos
//! e MediaState no datachannel. É o máximo de "chamada real" sem
//! segunda conta/aparelho: o par é o nosso próprio stack, não o
//! cliente oficial (ver docs/PROVAS-REAIS-20261228.md).
//!
//! Transporte: UDP 127.0.0.1 quando o SO permite. Na VM do Muse o
//! envio UDP é bloqueado pelo sandbox (sendto = EPERM até p/
//! loopback, provado 2026-12-28), então o teste cai p/ sockets
//! Unix SOCK_DGRAM (mesma semântica de datagrama, fila do kernel,
//! fronteira de pacote preservada) e diz isso em voz alta. Num PC
//! normal o caminho UDP é o que roda.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{SocketAddr, UdpSocket};
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

use telegram_callmedia::codec::{sine_frame, EncoderConfig, VoiceEncoder};
use telegram_callmedia::p2p::{P2pOutput, P2pTransport};
use telegram_callmedia::FRAME_20MS;

enum Wire {
    Udp(UdpSocket),
    Unix(UnixDatagram, String), // socket + caminho do peer
}

struct Peer {
    rtc: P2pTransport,
    wire: Wire,
    addr: SocketAddr,
    seen: Vec<P2pOutput>,
    tx_datagrams: u64,
    tx_bytes: u64,
}

fn udp_allowed() -> bool {
    let a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").unwrap();
    match a.send_to(b"probe", b.local_addr().unwrap()) {
        Ok(_) => true,
        Err(e) => {
            println!("UDP loopback bloqueado neste ambiente: {e} (sendto EPERM)");
            false
        }
    }
}

impl Peer {
    fn new(outgoing: bool, ssrc: u32, addr: SocketAddr, wire: Wire) -> Self {
        Self {
            rtc: P2pTransport::new(outgoing, ssrc, Instant::now()).unwrap(),
            wire,
            addr,
            seen: Vec::new(),
            tx_datagrams: 0,
            tx_bytes: 0,
        }
    }

    /// Um passo: drena o socket p/ o RTC, depois drena o RTC
    /// p/ o socket (Transmit) e p/ `seen` (eventos).
    fn step(&mut self, peer_addr: SocketAddr) {
        let mut buf = [0u8; 65536];
        loop {
            let got = match &self.wire {
                Wire::Udp(sock) => sock.recv_from(&mut buf),
                Wire::Unix(sock, _) => sock.recv(&mut buf).map(|n| (n, peer_addr)),
            };
            match got {
                Ok((n, src)) => {
                    self.rtc
                        .handle_datagram(Instant::now(), src, self.addr, &buf[..n])
                        .unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("recv: {e}"),
            }
        }
        let (outputs, _timeout) = self.rtc.poll().unwrap();
        for output in outputs {
            match output {
                P2pOutput::Transmit {
                    destination,
                    contents,
                    ..
                } => {
                    self.tx_datagrams += 1;
                    self.tx_bytes += contents.len() as u64;
                    match &self.wire {
                        Wire::Udp(sock) => {
                            sock.send_to(&contents, destination).unwrap();
                        }
                        Wire::Unix(sock, peer_path) => {
                            sock.send_to(&contents, peer_path).unwrap();
                        }
                    }
                }
                other => self.seen.push(other),
            }
        }
        self.rtc.handle_timeout(Instant::now()).unwrap();
    }

    fn has_connected(&self) -> bool {
        self.seen.iter().any(|o| matches!(o, P2pOutput::Connected))
    }
    fn has_channel_open(&self) -> bool {
        self.seen
            .iter()
            .any(|o| matches!(o, P2pOutput::DataChannelOpen))
    }
}

fn drive(a: &mut Peer, b: &mut Peer, mut done: impl FnMut(&Peer, &Peer) -> bool) {
    let (addr_a, addr_b) = (a.addr, b.addr);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(a, b) {
        assert!(
            Instant::now() < deadline,
            "timeout no loopback de datagramas"
        );
        a.step(addr_b);
        b.step(addr_a);
        std::thread::sleep(Duration::from_millis(1));
    }
    for _ in 0..10 {
        a.step(addr_b);
        b.step(addr_a);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn chamada_1a1_sockets_datagrama_reais_loopback() {
    let (mut alice, mut bob, modo) = if udp_allowed() {
        let mk = |outgoing: bool, ssrc: u32| {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            sock.set_nonblocking(true).unwrap();
            let addr = sock.local_addr().unwrap();
            Peer::new(outgoing, ssrc, addr, Wire::Udp(sock))
        };
        (mk(true, 111_111), mk(false, 222_222), "UDP 127.0.0.1")
    } else {
        println!("caindo p/ Unix SOCK_DGRAM (datagrama real pelo kernel, sem IP/UDP)");
        let dir = std::env::temp_dir().join(format!("tg-call-proof-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path_a = dir.join("alice.sock");
        let path_b = dir.join("bob.sock");
        let _ = std::fs::remove_file(&path_a);
        let _ = std::fs::remove_file(&path_b);
        let sock_a = UnixDatagram::bind(&path_a).unwrap();
        sock_a.set_nonblocking(true).unwrap();
        let sock_b = UnixDatagram::bind(&path_b).unwrap();
        sock_b.set_nonblocking(true).unwrap();
        // Endereços IP sintéticos só p/ os candidates ICE; o fio
        // real é o socket Unix mapeado 1:1 (alice<->bob).
        let addr_a: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41002".parse().unwrap();
        (
            Peer::new(
                true,
                111_111,
                addr_a,
                Wire::Unix(sock_a, path_b.to_string_lossy().into_owned()),
            ),
            Peer::new(
                false,
                222_222,
                addr_b,
                Wire::Unix(sock_b, path_a.to_string_lossy().into_owned()),
            ),
            "Unix SOCK_DGRAM (UDP bloqueado na VM)",
        )
    };
    println!("modo={modo} alice={} bob={}", alice.addr, bob.addr);

    let (ufrag_a, pwd_a, fp_a) = alice.rtc.local_identity();
    let (ufrag_b, pwd_b, fp_b) = bob.rtc.local_identity();
    let cand_a = alice.rtc.add_local_candidate(alice.addr).unwrap();
    let cand_b = bob.rtc.add_local_candidate(bob.addr).unwrap();
    alice.rtc.add_remote_candidate(&cand_b).unwrap();
    bob.rtc.add_remote_candidate(&cand_a).unwrap();
    alice
        .rtc
        .apply_initial_setup(&ufrag_b, &pwd_b, &fp_b, Instant::now())
        .unwrap();
    bob.rtc
        .apply_initial_setup(&ufrag_a, &pwd_a, &fp_a, Instant::now())
        .unwrap();
    alice
        .rtc
        .declare_remote_audio(222_222, 96, Instant::now())
        .unwrap();
    bob.rtc
        .declare_remote_audio(111_111, 96, Instant::now())
        .unwrap();

    drive(&mut alice, &mut bob, |a, b| {
        a.has_connected() && b.has_connected() && a.has_channel_open() && b.has_channel_open()
    });
    assert!(alice.rtc.is_connected() && bob.rtc.is_connected());
    println!(
        "conectado via {modo}: alice tx {} datagramas/{} B, bob tx {} datagramas/{} B",
        alice.tx_datagrams, alice.tx_bytes, bob.tx_datagrams, bob.tx_bytes
    );
    assert!(alice.tx_datagrams > 0 && bob.tx_datagrams > 0);

    // Opus A -> B e B -> A pelo SRTP, payload idêntico.
    let mut enc = VoiceEncoder::new(EncoderConfig::default()).unwrap();
    for (freq, from_alice) in [(440.0f32, true), (660.0, false)] {
        let mut pcm = [0.0f32; FRAME_20MS];
        sine_frame(freq, 0.5, 0, &mut pcm);
        let payload = enc.encode_20ms(&pcm).unwrap().to_vec();
        if from_alice {
            alice.rtc.send_opus(&payload, Instant::now(), true).unwrap();
        } else {
            bob.rtc.send_opus(&payload, Instant::now(), true).unwrap();
        }
        let expected = payload.clone();
        drive(&mut alice, &mut bob, |a, b| {
            let peer = if from_alice { b } else { a };
            peer.seen.iter().any(|o| {
                matches!(o, P2pOutput::Rtp(rtp) if rtp.payload == expected && rtp.payload_type == 96)
            })
        });
        println!(
            "opus {} ok ({} B)",
            if from_alice { "A->B" } else { "B->A" },
            payload.len()
        );
    }

    // MediaState no datachannel SCTP, nos dois sentidos.
    let state_a = r#"{"@type":"MediaState","isMuted":false,"isVideoEnabled":false}"#;
    assert!(alice.rtc.send_data_text(state_a).unwrap());
    drive(&mut alice, &mut bob, |_a, b| {
        b.seen
            .iter()
            .any(|o| matches!(o, P2pOutput::DataChannelText(t) if t == state_a))
    });
    let state_b = r#"{"@type":"MediaState","isMuted":true}"#;
    assert!(bob.rtc.send_data_text(state_b).unwrap());
    drive(&mut alice, &mut bob, |a, _b| {
        a.seen
            .iter()
            .any(|o| matches!(o, P2pOutput::DataChannelText(t) if t == state_b))
    });
    println!(
        "loopback {modo} OK: ICE/DTLS/SRTP/SCTP, opus A<->B, MediaState A<->B; total tx alice {} datagramas/{} B, bob {} datagramas/{} B",
        alice.tx_datagrams, alice.tx_bytes, bob.tx_datagrams, bob.tx_bytes
    );
}

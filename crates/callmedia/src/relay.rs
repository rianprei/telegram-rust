//! Mux de relay p/ o ICE: junta TURN (RFC 5766) e reflector do
//! Telegram atrás da interface que o driver precisa.
//!
//! O str0m só conhece `SocketAddr`. O relay entra assim:
//! - **TURN**: candidate local = endereço alocado (real). Transmit
//!   com `source == alocado` é encapsulado (ChannelData/Send
//!   indication) p/ o servidor TURN; dados que voltam do servidor
//!   são desembrulhados e entregues ao str0m como vindos do peer
//!   p/ o endereço alocado.
//! - **Reflector**: candidate local/remoto = endereço sintético
//!   TEST-NET-1 (ver [`crate::reflector`]); o SDP sinalizado usa o
//!   hostname `reflector-<id>-<tag>.reflector`. Transmit p/ destino
//!   sintético (ou de origem sintética) é embrulhado com o header
//!   de 24B e enviado ao servidor reflector.
//!
//! Quem dirige socket/relógio é o chamador: métodos devolvem
//! datagramas `(destino, bytes)` p/ enviar.

use std::net::SocketAddr;
use std::time::Instant;

use crate::reflector::{
    is_synthetic_addr, parse_reflector_candidate, synthetic_addr, ReflectorEndpoint,
};
use crate::turn::{is_turn_datagram, TurnClient, TurnEvent, TurnState};

/// Servidor de relay configurado (vem dos endpoints do `phoneCall`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayServerConfig {
    Turn {
        server: SocketAddr,
        username: String,
        password: String,
    },
    Reflector(ReflectorEndpoint),
}

/// Candidate relay local pronto p/ o str0m + SDP p/ sinalizar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayCandidate {
    /// Endereço p/ `Candidate::relayed(addr, base, "udp")`.
    pub addr: SocketAddr,
    /// String SDP `candidate:... typ relay` p/ o peer.
    pub sdp: String,
}

/// Evento do mux p/ o driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayEvent {
    /// Novo candidate relay local (adicionar ao ICE e sinalizar).
    LocalCandidate(RelayCandidate),
    /// Relay falhou (servidor recusou/sem resposta).
    Failed(String),
}

/// Resultado de processar um datagrama recebido.
#[derive(Debug, Default)]
pub struct RelayOutcome {
    pub events: Vec<RelayEvent>,
    /// Datagramas p/ enviar (respostas TURN, retries).
    pub send: Vec<(SocketAddr, Vec<u8>)>,
    /// Mídia desembrulhada: (origem, destino, payload) p/ o str0m.
    pub media: Option<(SocketAddr, SocketAddr, Vec<u8>)>,
    /// `true` se o datagrama era do relay (não entregar ao str0m).
    pub consumed: bool,
}

struct RemoteReflector {
    synthetic: SocketAddr,
    endpoint_index: usize,
    target_tag: u32,
}

/// Transmit embrulhado: (destino no fio, bytes, requests extras
/// p/ enviar antes — permissão/canal TURN).
pub type WrappedTransmit = (SocketAddr, Vec<u8>, Vec<(SocketAddr, Vec<u8>)>);

pub struct RelayMux {
    turn_clients: Vec<TurnClient>,
    reflectors: Vec<ReflectorEndpoint>,
    remote_reflectors: Vec<RemoteReflector>,
    /// Endereço local base (host) p/ raddr/rport e candidate relay.
    base: SocketAddr,
    announced_turn: Vec<bool>,
}

impl RelayMux {
    pub fn new(configs: Vec<RelayServerConfig>, base: SocketAddr) -> Self {
        let mut turn_clients = Vec::new();
        let mut reflectors = Vec::new();
        for config in configs {
            match config {
                RelayServerConfig::Turn {
                    server,
                    username,
                    password,
                } => turn_clients.push(TurnClient::new(server, username, password)),
                RelayServerConfig::Reflector(endpoint) => reflectors.push(endpoint),
            }
        }
        let announced_turn = vec![false; turn_clients.len()];
        Self {
            turn_clients,
            reflectors,
            remote_reflectors: Vec::new(),
            base,
            announced_turn,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.turn_clients.is_empty() && self.reflectors.is_empty()
    }

    /// Datagramas iniciais (Allocate de cada TURN). Reflector não
    /// tem handshake: candidate sai em [`Self::local_candidates`].
    pub fn start(&mut self, now: Instant) -> Vec<(SocketAddr, Vec<u8>)> {
        self.turn_clients
            .iter_mut()
            .map(|client| (client.server(), client.start_allocate(now)))
            .collect()
    }

    /// Candidates relay locais já disponíveis (reflector imediato;
    /// TURN após Allocate).
    pub fn local_candidates(&self) -> Vec<RelayCandidate> {
        let mut out = Vec::new();
        for endpoint in &self.reflectors {
            out.push(RelayCandidate {
                addr: endpoint.local_synthetic_addr(),
                sdp: endpoint.local_candidate_sdp(),
            });
        }
        for client in &self.turn_clients {
            if let (Some(relayed), Some(sdp)) =
                (client.relayed_addr(), client.relay_candidate_sdp(self.base))
            {
                out.push(RelayCandidate { addr: relayed, sdp });
            }
        }
        out
    }

    /// Candidate remoto do reflector (hostname sintético): registra
    /// o mapeamento e devolve o endereço sintético p/ adicionar
    /// como candidate remoto no str0m. `None` se não é reflector ou
    /// não temos esse servidor.
    pub fn add_remote_reflector_candidate(&mut self, sdp: &str) -> Option<SocketAddr> {
        let (server_id, tag, port) = parse_reflector_candidate(sdp)?;
        let endpoint_index = self
            .reflectors
            .iter()
            .position(|e| e.server_id == server_id)?;
        let synthetic = synthetic_addr(server_id, tag, port);
        if !self
            .remote_reflectors
            .iter()
            .any(|r| r.synthetic == synthetic)
        {
            self.remote_reflectors.push(RemoteReflector {
                synthetic,
                endpoint_index,
                target_tag: tag,
            });
        }
        Some(synthetic)
    }

    /// Intercepta um Transmit do str0m. `Some((destino_fio, bytes,
    /// extras))` se o pacote sai via relay (extras = requests TURN
    /// de permissão/canal p/ enviar antes); `None` = direto.
    pub fn wrap_transmit(
        &mut self,
        source: SocketAddr,
        destination: SocketAddr,
        contents: &[u8],
        now: Instant,
    ) -> Option<WrappedTransmit> {
        // Destino sintético = peer via reflector.
        if is_synthetic_addr(destination) {
            if let Some(remote) = self
                .remote_reflectors
                .iter()
                .find(|r| r.synthetic == destination)
            {
                let endpoint = &self.reflectors[remote.endpoint_index];
                let wrapped = endpoint.wrap(remote.target_tag, contents);
                return Some((endpoint.server, wrapped, Vec::new()));
            }
            // Sintético desconhecido: nunca deixar vazar p/ o fio.
            return Some((destination, Vec::new(), Vec::new()));
        }
        // Origem sintética local, destino real (host/srflx do peer):
        // sai pelo reflector com o IP do peer no header.
        if is_synthetic_addr(source) {
            if let Some(endpoint) = self
                .reflectors
                .iter()
                .find(|e| e.local_synthetic_addr() == source)
            {
                let wrapped = endpoint.wrap(0, contents);
                return Some((endpoint.server, wrapped, Vec::new()));
            }
        }
        // Origem = endereço alocado TURN: encapsula p/ o peer.
        for client in &mut self.turn_clients {
            if client.relayed_addr() == Some(source) && client.state() == TurnState::Allocated {
                let mut extras = Vec::new();
                if let Some(req) = client.create_permission(destination, now) {
                    extras.push((client.server(), req));
                }
                if let Some(req) = client.bind_channel(destination, now) {
                    extras.push((client.server(), req));
                }
                let wrapped = client.encapsulate(destination, contents)?;
                return Some((client.server(), wrapped, extras));
            }
        }
        None
    }

    /// Processa um datagrama recebido no socket. Se for do relay
    /// (servidor TURN/reflector), consome e devolve mídia/eventos.
    pub fn handle_datagram(
        &mut self,
        source: SocketAddr,
        data: &[u8],
        now: Instant,
    ) -> RelayOutcome {
        let mut outcome = RelayOutcome::default();
        // Reflector: origem é um servidor reflector conhecido.
        if let Some(endpoint) = self.reflectors.iter().find(|e| e.server == source) {
            if let Some((sender_tag, payload)) = endpoint.unwrap(data) {
                let remote_synthetic =
                    synthetic_addr(endpoint.server_id, sender_tag, endpoint.server.port());
                // Registra o remetente p/ respostas futuras.
                if !self
                    .remote_reflectors
                    .iter()
                    .any(|r| r.synthetic == remote_synthetic)
                {
                    let endpoint_index = self
                        .reflectors
                        .iter()
                        .position(|e| e.server == source)
                        .unwrap_or(0);
                    self.remote_reflectors.push(RemoteReflector {
                        synthetic: remote_synthetic,
                        endpoint_index,
                        target_tag: sender_tag,
                    });
                }
                outcome.consumed = true;
                outcome.media = Some((
                    remote_synthetic,
                    endpoint.local_synthetic_addr(),
                    payload.to_vec(),
                ));
                return outcome;
            }
            // Veio do servidor mas não desembrulha: consome mesmo
            // assim (não é mídia direta).
            outcome.consumed = true;
            return outcome;
        }
        // TURN: origem é um servidor TURN e o datagrama tem cara de
        // STUN/ChannelData.
        for (index, client) in self.turn_clients.iter_mut().enumerate() {
            if client.server() == source && is_turn_datagram(data) {
                outcome.consumed = true;
                let (event, reply) = client.handle_datagram(data, now);
                if let Some(reply) = reply {
                    if !reply.is_empty() {
                        outcome.send.push((client.server(), reply));
                    }
                }
                match event {
                    TurnEvent::Allocated { relayed, .. } => {
                        if !self.announced_turn[index] {
                            self.announced_turn[index] = true;
                            if let Some(sdp) = client.relay_candidate_sdp(self.base) {
                                outcome
                                    .events
                                    .push(RelayEvent::LocalCandidate(RelayCandidate {
                                        addr: relayed,
                                        sdp,
                                    }));
                            }
                        }
                    }
                    TurnEvent::Data { peer, data } => {
                        if let Some(relayed) = client.relayed_addr() {
                            outcome.media = Some((peer, relayed, data));
                        }
                    }
                    TurnEvent::Error { code, reason } if code != 401 && code != 438 => {
                        outcome.events.push(RelayEvent::Failed(format!(
                            "turn {}: {code} {reason}",
                            client.server()
                        )));
                    }
                    _ => {}
                }
                return outcome;
            }
        }
        outcome
    }

    /// Manutenção periódica: retransmissões e refresh de alocação.
    pub fn tick(&mut self, now: Instant) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        for client in &mut self.turn_clients {
            for datagram in client.retransmit_due(now) {
                out.push((client.server(), datagram));
            }
            if client.refresh_due(now) {
                if let Some(req) = client.refresh(crate::turn::TURN_LIFETIME_SECS, now) {
                    out.push((client.server(), req));
                }
            }
        }
        out
    }

    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.turn_clients
            .iter()
            .filter_map(|c| c.next_deadline(now))
            .min()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn reflector_pair() -> (RelayMux, RelayMux, SocketAddr) {
        let server: SocketAddr = "91.108.56.10:598".parse().unwrap();
        let mut alice_tag = [0u8; 16];
        alice_tag[..12].copy_from_slice(b"chamada12345");
        alice_tag[12..].copy_from_slice(&1111u32.to_le_bytes());
        let mut bob_tag = alice_tag;
        bob_tag[12..].copy_from_slice(&2222u32.to_le_bytes());
        let alice = RelayMux::new(
            vec![RelayServerConfig::Reflector(
                ReflectorEndpoint::new(1, server, &alice_tag, false).unwrap(),
            )],
            "192.168.0.10:50000".parse().unwrap(),
        );
        let bob = RelayMux::new(
            vec![RelayServerConfig::Reflector(
                ReflectorEndpoint::new(1, server, &bob_tag, false).unwrap(),
            )],
            "192.168.0.11:50000".parse().unwrap(),
        );
        (alice, bob, server)
    }

    #[test]
    fn reflector_alice_bob_via_mux() {
        let now = Instant::now();
        let (mut alice, mut bob, server) = reflector_pair();
        let alice_candidates = alice.local_candidates();
        let bob_candidates = bob.local_candidates();
        assert_eq!(alice_candidates.len(), 1);
        assert!(alice_candidates[0]
            .sdp
            .contains("reflector-1-1111.reflector"));
        // Cada um registra o candidate do outro.
        let bob_synthetic = alice
            .add_remote_reflector_candidate(&bob_candidates[0].sdp)
            .unwrap();
        let alice_synthetic = bob
            .add_remote_reflector_candidate(&alice_candidates[0].sdp)
            .unwrap();
        assert!(is_synthetic_addr(bob_synthetic));

        // Alice manda um datagrama ICE p/ o sintético do Bob: sai
        // embrulhado p/ o servidor; o "servidor" entrega ao Bob.
        let (wire_dest, wire, extras) = alice
            .wrap_transmit(alice_candidates[0].addr, bob_synthetic, b"ice-check", now)
            .unwrap();
        assert_eq!(wire_dest, server);
        assert!(extras.is_empty());
        let outcome = bob.handle_datagram(server, &wire, now);
        assert!(outcome.consumed);
        let (source, destination, payload) = outcome.media.unwrap();
        assert_eq!(source, alice_synthetic);
        assert_eq!(destination, bob_candidates[0].addr);
        assert_eq!(payload, b"ice-check");

        // Direto não é interceptado.
        assert!(alice
            .wrap_transmit(
                "192.168.0.10:50000".parse().unwrap(),
                "203.0.113.7:60000".parse().unwrap(),
                b"direto",
                now,
            )
            .is_none());
        // Datagrama estranho não é consumido.
        let outcome = alice.handle_datagram("203.0.113.7:60000".parse().unwrap(), b"oi", now);
        assert!(!outcome.consumed && outcome.media.is_none());
    }

    #[test]
    fn turn_mux_aloca_e_encapsula() {
        use crate::turn::tests::SimTurnServer;
        let now = Instant::now();
        let server: SocketAddr = "91.108.56.10:3478".parse().unwrap();
        let base: SocketAddr = "192.168.0.10:50000".parse().unwrap();
        let mut mux = RelayMux::new(
            vec![RelayServerConfig::Turn {
                server,
                username: "user".into(),
                password: "pass".into(),
            }],
            base,
        );
        let mut sim = SimTurnServer::new();
        // Allocate -> 401 -> retry autenticado -> alocado.
        let mut queue = mux.start(now);
        let mut candidate = None;
        for _ in 0..6 {
            let mut next = Vec::new();
            for (dest, datagram) in queue {
                assert_eq!(dest, server);
                if let Some(response) = sim.handle(&datagram) {
                    let outcome = mux.handle_datagram(server, &response, now);
                    assert!(outcome.consumed);
                    next.extend(outcome.send);
                    for event in outcome.events {
                        if let RelayEvent::LocalCandidate(c) = event {
                            candidate = Some(c);
                        }
                    }
                }
            }
            queue = next;
            if candidate.is_some() {
                break;
            }
        }
        let candidate = candidate.expect("candidate relay TURN");
        assert_eq!(
            candidate.addr,
            "91.108.56.10:50000".parse::<SocketAddr>().unwrap()
        );
        assert!(candidate.sdp.contains("typ relay"), "{}", candidate.sdp);
        assert_eq!(mux.local_candidates(), vec![candidate.clone()]);

        // Transmit do str0m (source=alocado) sai encapsulado; o sim
        // ecoa e o mux desembrulha como mídia do peer.
        let peer: SocketAddr = "203.0.113.7:60000".parse().unwrap();
        let (wire_dest, wire, extras) = mux
            .wrap_transmit(candidate.addr, peer, b"ice-check", now)
            .unwrap();
        assert_eq!(wire_dest, server);
        for (_, datagram) in extras {
            if let Some(response) = sim.handle(&datagram) {
                mux.handle_datagram(server, &response, now);
            }
        }
        let echoed = sim.handle(&wire).expect("sim ecoa dados");
        let outcome = mux.handle_datagram(server, &echoed, now);
        assert!(outcome.consumed);
        let (source, destination, payload) = outcome.media.expect("mídia desembrulhada");
        assert_eq!(destination, candidate.addr);
        assert_eq!(payload, b"ice-check");
        let _ = source;
    }
}

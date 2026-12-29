//! STUN mínimo sans-I/O p/ descobrir o candidate srflx (RFC 5389).
//!
//! Só o necessário p/ o 1:1: montar um Binding Request sem atributos e
//! extrair o `XOR-MAPPED-ADDRESS` da Binding Success Response. Quem
//! abre o socket UDP, envia p/ o servidor STUN do Telegram (endereço
//! vem da sinalização) e trata retransmissão/timeout é o chamador —
//! aqui não há I/O nem relógio.
//!
//! Fluxo esperado do coordenador:
//! ```text
//! let txid = stun::random_txid();
//! socket.send_to(&stun::binding_request(txid), stun_server)?;
//! // ... recv_from no mesmo socket da chamada ...
//! if let Some(srflx) = stun::parse_binding_response(&buf[..n], txid) {
//!     let sdp = transport.add_local_srflx(srflx, socket.local_addr()?)?;
//!     // sinaliza `sdp` p/ o peer
//! }
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Magic cookie RFC 5389 (também é a máscara XOR do IPv4/porta).
const MAGIC_COOKIE: u32 = 0x2112_a442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const HEADER_LEN: usize = 20;

/// Transaction ID aleatório de 96 bits (getrandom, já é dep do crate).
///
/// A assinatura não devolve `Result` (é só um nonce); se o getrandom
/// falhar — praticamente inalcançável — cai p/ uma mistura de relógio
/// + pid p/ não panicar nem devolver txid zerado/previsível demais.
pub fn random_txid() -> [u8; 12] {
    let mut txid = [0u8; 12];
    if getrandom::fill(&mut txid).is_ok() {
        return txid;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut state = (nanos as u64) ^ (u64::from(std::process::id()) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    for byte in &mut txid {
        // xorshift64*: só fallback, não é fonte de entropia de verdade.
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
    }
    txid
}

/// Binding Request de 20 bytes, sem atributos (RFC 5389 §6).
pub fn binding_request(txid: [u8; 12]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    out.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // message length
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(&txid);
    out
}

/// Extrai o endereço reflexivo de uma Binding Success Response.
///
/// Valida tipo, magic cookie, transaction ID e o comprimento
/// declarado; qualquer inconsistência (ou ausência de
/// `XOR-MAPPED-ADDRESS`) devolve `None` — datagrama estranho no
/// socket da chamada é simplesmente ignorado pelo chamador.
/// Suporta família IPv4 (0x01) e IPv6 (0x02), com a máscara XOR
/// `magic cookie || txid` no caso v6 (RFC 5389 §15.2).
pub fn parse_binding_response(data: &[u8], txid: [u8; 12]) -> Option<SocketAddr> {
    if data.len() < HEADER_LEN {
        return None;
    }
    let msg_type = u16::from_be_bytes([data[0], data[1]]);
    if msg_type != BINDING_SUCCESS_RESPONSE {
        return None;
    }
    let msg_len = usize::from(u16::from_be_bytes([data[2], data[3]]));
    // Comprimento é múltiplo de 4 e cobre só os atributos; datagrama
    // pode trazer lixo depois (ignorado), mas nunca menos que isso.
    if msg_len % 4 != 0 || data.len() < HEADER_LEN + msg_len {
        return None;
    }
    if data[4..8] != MAGIC_COOKIE.to_be_bytes() {
        return None;
    }
    if data[8..HEADER_LEN] != txid {
        return None;
    }

    let mut offset = HEADER_LEN;
    let end = HEADER_LEN + msg_len;
    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([data[offset], data[offset + 1]]);
        let attr_len = usize::from(u16::from_be_bytes([data[offset + 2], data[offset + 3]]));
        let value_start = offset + 4;
        let value_end = value_start.checked_add(attr_len)?;
        if value_end > end {
            return None;
        }
        if attr_type == ATTR_XOR_MAPPED_ADDRESS {
            return parse_xor_mapped(&data[value_start..value_end], &txid);
        }
        // Atributos são alinhados a 4 bytes com padding.
        offset = value_start + attr_len.div_ceil(4) * 4;
    }
    None
}

fn parse_xor_mapped(value: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    // value = reserved(1) || family(1) || x-port(2) || x-address(4|16)
    if value.len() < 4 {
        return None;
    }
    let family = value[1];
    let x_port = u16::from_be_bytes([value[2], value[3]]);
    let port = x_port ^ ((MAGIC_COOKIE >> 16) as u16);
    match family {
        0x01 => {
            if value.len() < 8 {
                return None;
            }
            let x_addr = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
            let ip = Ipv4Addr::from(x_addr ^ MAGIC_COOKIE);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 => {
            if value.len() < 20 {
                return None;
            }
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            let mut octets = [0u8; 16];
            for (i, octet) in octets.iter_mut().enumerate() {
                *octet = value[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const TXID: [u8; 12] = [
        0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
    ];

    /// Monta uma Binding Success Response com XOR-MAPPED-ADDRESS p/
    /// `addr`, opcionalmente precedida de um atributo desconhecido
    /// (p/ provar o salto com padding).
    fn response(addr: SocketAddr, txid: [u8; 12], prefix_attr: bool) -> Vec<u8> {
        let mut attrs = Vec::new();
        if prefix_attr {
            // SOFTWARE (0x8022) "x" — 1 byte + 3 de padding.
            attrs.extend_from_slice(&0x8022u16.to_be_bytes());
            attrs.extend_from_slice(&1u16.to_be_bytes());
            attrs.extend_from_slice(b"x\0\0\0");
        }
        let x_port = addr.port() ^ ((MAGIC_COOKIE >> 16) as u16);
        match addr.ip() {
            IpAddr::V4(ip) => {
                attrs.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
                attrs.extend_from_slice(&8u16.to_be_bytes());
                attrs.push(0);
                attrs.push(0x01);
                attrs.extend_from_slice(&x_port.to_be_bytes());
                attrs.extend_from_slice(&(u32::from(ip) ^ MAGIC_COOKIE).to_be_bytes());
            }
            IpAddr::V6(ip) => {
                let mut mask = [0u8; 16];
                mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
                mask[4..].copy_from_slice(&txid);
                let octets = ip.octets();
                attrs.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
                attrs.extend_from_slice(&20u16.to_be_bytes());
                attrs.push(0);
                attrs.push(0x02);
                attrs.extend_from_slice(&x_port.to_be_bytes());
                for i in 0..16 {
                    attrs.push(octets[i] ^ mask[i]);
                }
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&BINDING_SUCCESS_RESPONSE.to_be_bytes());
        out.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
        out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(&txid);
        out.extend_from_slice(&attrs);
        out
    }

    #[test]
    fn binding_request_forma_rfc5389() {
        let req = binding_request(TXID);
        assert_eq!(req.len(), 20);
        assert_eq!(&req[0..2], &0x0001u16.to_be_bytes());
        assert_eq!(&req[2..4], &0u16.to_be_bytes());
        assert_eq!(&req[4..8], &MAGIC_COOKIE.to_be_bytes());
        assert_eq!(&req[8..20], &TXID);
        // Um request não é uma response válida.
        assert_eq!(parse_binding_response(&req, TXID), None);
    }

    #[test]
    fn parse_xor_mapped_ipv4_vetor() {
        // Vetor calculado à mão: 192.0.2.1:54321, txid fixo.
        // x-port = 54321 ^ 0x2112 = 0xF523; x-addr = 192.0.2.1 ^ 0x2112A442.
        let addr: SocketAddr = "192.0.2.1:54321".parse().unwrap();
        let resp = response(addr, TXID, false);
        assert_eq!(&resp[26..28], &[0xf5, 0x23], "x-port do vetor");
        assert_eq!(parse_binding_response(&resp, TXID), Some(addr));
        // Com atributo antes (padding), continua achando.
        let resp = response(addr, TXID, true);
        assert_eq!(parse_binding_response(&resp, TXID), Some(addr));
    }

    #[test]
    fn parse_xor_mapped_ipv6_vetor() {
        let addr: SocketAddr = "[2001:db8::1]:40000".parse().unwrap();
        let resp = response(addr, TXID, true);
        assert_eq!(parse_binding_response(&resp, TXID), Some(addr));
    }

    #[test]
    fn parse_recusa_txid_errado_truncado_e_tipo_errado() {
        let addr: SocketAddr = "203.0.113.7:9999".parse().unwrap();
        let resp = response(addr, TXID, false);
        let mut other_txid = TXID;
        other_txid[0] ^= 0xff;
        assert_eq!(parse_binding_response(&resp, other_txid), None);
        assert_eq!(parse_binding_response(&resp[..19], TXID), None);
        assert_eq!(parse_binding_response(&resp[..resp.len() - 1], TXID), None);
        assert_eq!(parse_binding_response(&[], TXID), None);
        // Binding Error Response (0x0111) não vira srflx.
        let mut err = resp.clone();
        err[0..2].copy_from_slice(&0x0111u16.to_be_bytes());
        assert_eq!(parse_binding_response(&err, TXID), None);
        // Magic cookie errado (STUN RFC 3489 antigo) é recusado.
        let mut old = resp;
        old[4] = 0;
        assert_eq!(parse_binding_response(&old, TXID), None);
    }

    #[test]
    fn random_txid_nao_repete() {
        let a = random_txid();
        let b = random_txid();
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 12]);
    }
}

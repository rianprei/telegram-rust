//! Vetor determinístico do secret chat p/ cross-check com uma
//! implementação independente (Python/hashlib+AES-ECB, ver
//! docs/PROVAS-REAIS-20261228.md). Sem rede, sem conta.
//!
//! Uso:
//!   proof_secret_vector <priv_a_hex> <g_b_hex> <prime_hex> [blob_py_hex]
//! Imprime shared/fingerprint/emojis, um blob cifrado nosso
//! (admin, x=0) p/ o Python decifrar, e decifra o blob do Python
//! (não-admin, x=8) se ele for passado.

use telegram_core::secret::{
    decrypt_message, encrypt_message, fingerprint_emojis, fingerprint_hex, from_hex,
    key_fingerprint, shared_from_private, to_hex,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let priv_a = from_hex(&args[1]).expect("priv_a hex");
    let g_b = from_hex(&args[2]).expect("g_b hex");
    let prime = from_hex(&args[3]).expect("prime hex");
    let mut private = [0u8; 256];
    private.copy_from_slice(&priv_a);
    let shared = shared_from_private(&private, &g_b, &prime).expect("shared secret");
    println!("shared={}", to_hex(&shared));
    println!("fingerprint={}", key_fingerprint(&shared));
    println!("emojis={}", fingerprint_emojis(&shared).join(" "));
    println!("fingerprint_hex={}", fingerprint_hex(&shared));
    let plain = b"proof-cross-impl-0123456789abcdef";
    let blob = encrypt_message(&shared, plain, true).expect("encrypt admin");
    println!("blob_rust={}", to_hex(&blob));
    if let Some(blob_py) = args.get(4) {
        let blob_py = from_hex(blob_py).expect("blob_py hex");
        // Somos o admin; o blob do Python veio do não-admin (x=8).
        let back = decrypt_message(&shared, &blob_py, true).expect("decrypt blob python");
        println!("plain_from_python={}", String::from_utf8_lossy(&back));
    }
}

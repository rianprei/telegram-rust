#!/usr/bin/env python3
"""Cross-check independente do secret chat (MTProto 2.0 / E2E).

Implementação do zero a partir da spec pública (core.telegram.org
/api/end-to-end + MTProto 2.0 KDF), só com hashlib + AES-ECB da
`cryptography` p/ montar o AES-IGE na mão. Não importa nada do
projeto. Compara, nos dois sentidos, com o binário Rust
`proof_secret_vector`:

  python3 docs/proof_secret_crosscheck.py target/release/examples/proof_secret_vector

Primo: RFC 3526 grupo 14 (2048 bits) — o mesmo primo seguro de
teste das suítes; em produção p/g vêm do messages.getDhConfig.
Expoentes fixos => vetor reproduzível.
"""
import hashlib
import subprocess
import sys

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

PRIME_HEX = (
    "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74"
    "020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f1437"
    "4fe1356d6d51c245e485b576625e7ec6f44c42e9a637ed6b0bff5cb6f406b7ed"
    "ee386bfb5a899fa5ae9f24117c4b1fe649286651ece45b3dc2007cb8a163bf05"
    "98da48361c55d39a69163fa8fd24cf5f83655d23dca3ad961c62f356208552bb"
    "9ed529077096966d670c354e4abc9804f1746c08ca18217c32905e462e36ce3b"
    "e39e772c180e86039b2783a2ec07a28fb5c55df06f4c52c9de2bcbf695581718"
    "3995497cea956ae515d2261898fa051015728e5a8aacaa68ffffffffffffffff"
)
P = int(PRIME_HEX, 16)
G = 2
PRIV_A = int.from_bytes(hashlib.sha256(b"proof-priv-a").digest() * 8, "big")
PRIV_B = int.from_bytes(hashlib.sha256(b"proof-priv-b").digest() * 8, "big")


def to256(n: int) -> bytes:
    return n.to_bytes(256, "big")


def aes_ecb_block(key: bytes, block: bytes, encrypt: bool) -> bytes:
    c = Cipher(algorithms.AES(key), modes.ECB())
    ctx = c.encryptor() if encrypt else c.decryptor()
    return ctx.update(block) + ctx.finalize()


def ige(buf: bytes, key: bytes, iv: bytes, encrypt: bool) -> bytes:
    iv1, iv2 = iv[:16], iv[16:]
    out = b""
    for i in range(0, len(buf), 16):
        block = buf[i : i + 16]
        if encrypt:
            x = bytes(a ^ b for a, b in zip(block, iv1))
            y = aes_ecb_block(key, x, True)
            c = bytes(a ^ b for a, b in zip(y, iv2))
            out += c
            iv1, iv2 = c, block
        else:
            x = bytes(a ^ b for a, b in zip(block, iv2))
            y = aes_ecb_block(key, x, False)
            p = bytes(a ^ b for a, b in zip(y, iv1))
            out += p
            iv1, iv2 = block, p
    return out


def derive(auth_key: bytes, msg_key: bytes, x: int):
    sha_a = hashlib.sha256(msg_key + auth_key[x : x + 36]).digest()
    sha_b = hashlib.sha256(auth_key[40 + x : 76 + x] + msg_key).digest()
    aes_key = sha_a[:8] + sha_b[8:24] + sha_a[24:32]
    aes_iv = sha_b[:8] + sha_a[8:24] + sha_b[24:32]
    return aes_key, aes_iv


def fingerprint(auth_key: bytes) -> int:
    return int.from_bytes(hashlib.sha1(auth_key).digest()[12:20], "little", signed=True)


def encrypt(auth_key: bytes, plain: bytes, x: int, padding: bytes) -> bytes:
    body = len(plain).to_bytes(4, "little") + plain + padding
    assert len(body) % 16 == 0 and 12 <= len(padding) <= 1024
    msg_key = hashlib.sha256(auth_key[88 + x : 120 + x] + body).digest()[8:24]
    key, iv = derive(auth_key, msg_key, x)
    return fingerprint(auth_key).to_bytes(8, "little", signed=True) + msg_key + ige(body, key, iv, True)


def decrypt(auth_key: bytes, blob: bytes, x: int) -> bytes:
    fp = int.from_bytes(blob[:8], "little", signed=True)
    assert fp == fingerprint(auth_key), "key_fingerprint diverge"
    msg_key, ct = blob[8:24], blob[24:]
    key, iv = derive(auth_key, msg_key, x)
    body = ige(ct, key, iv, False)
    assert hashlib.sha256(auth_key[88 + x : 120 + x] + body).digest()[8:24] == msg_key, "msg_key diverge"
    n = int.from_bytes(body[:4], "little")
    pad = len(body) - 4 - n
    assert 12 <= pad <= 1024, f"padding {pad} fora de 12..1024"
    return body[4 : 4 + n]


def main() -> int:
    binary = sys.argv[1]
    g_a, g_b = pow(G, PRIV_A, P), pow(G, PRIV_B, P)
    shared_py = to256(pow(g_b, PRIV_A, P))
    assert shared_py == to256(pow(g_a, PRIV_B, P))
    # Blob nosso (Python = não-admin, x=8), padding fixo reproduzível.
    plain_py = b"python-para-rust-0123456789abcde"  # 32 bytes, multiplo de 4
    blob_py = encrypt(shared_py, plain_py, x=8, padding=bytes(range(12, 24)))

    out = subprocess.run(
        [binary, to256(PRIV_A).hex(), to256(g_b).hex(), PRIME_HEX, blob_py.hex()],
        capture_output=True, text=True, check=True,
    ).stdout
    fields = dict(line.split("=", 1) for line in out.strip().splitlines())
    print(out.strip())

    assert fields["shared"] == shared_py.hex(), "shared secret diverge"
    assert int(fields["fingerprint"]) == fingerprint(shared_py), "fingerprint diverge"
    # Indices dos 4 emojis (a tabela em si vem do Desktop; aqui
    # conferimos a derivacao SHA1 -> indice mod 333).
    h = hashlib.sha1(shared_py).digest()
    idx = [int.from_bytes(h[i * 2 : i * 2 + 2], "little") % 333 for i in range(4)]
    print("emoji_indices_python=", idx)
    assert len(fields["emojis"].split()) == 4
    # Rust (admin, x=0) -> Python decifra.
    plain_rust = decrypt(shared_py, bytes.fromhex(fields["blob_rust"]), x=0)
    assert plain_rust == b"proof-cross-impl-0123456789abcdef", plain_rust
    # Python (nao-admin, x=8) -> Rust decifrou.
    assert fields["plain_from_python"].encode() == plain_py
    print("CROSS-CHECK OK: DH, fingerprint, MTProto2 KDF, AES-IGE nos dois sentidos (x=0 e x=8)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

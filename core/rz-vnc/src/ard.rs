//! Apple Remote Desktop authentication (RFB security type 30).
//!
//! Server sends: generator (u16), key length (u16), prime (keylen bytes),
//! server public key (keylen bytes). Client does Diffie-Hellman, hashes the
//! shared secret with MD5 to get an AES-128 key, and encrypts a 128-byte
//! credential block (username in bytes 0..64, password in 64..128, each
//! NUL-terminated, rest random) with AES-128-ECB. Client sends the
//! ciphertext followed by its own public key.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use anyhow::{Result, bail};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use rand::RngCore;

pub struct ArdChallenge {
    pub generator: u16,
    pub prime: Vec<u8>,
    pub server_public: Vec<u8>,
}

/// Returns the bytes to send to the server: 128-byte ciphertext + client public key.
pub fn respond(ch: &ArdChallenge, username: &str, password: &str) -> Result<Vec<u8>> {
    let keylen = ch.prime.len();
    if username.len() >= 64 || password.len() >= 64 {
        bail!("username and password must each be shorter than 64 bytes");
    }
    let p = BigUint::from_bytes_be(&ch.prime);
    let g = BigUint::from(ch.generator);
    let server_pub = BigUint::from_bytes_be(&ch.server_public);

    let mut rng = rand::thread_rng();
    let mut priv_bytes = vec![0u8; keylen];
    rng.fill_bytes(&mut priv_bytes);
    let private = BigUint::from_bytes_be(&priv_bytes);

    let client_pub = g.modpow(&private, &p);
    let shared = server_pub.modpow(&private, &p);

    let key = Md5::digest(pad_left(&shared.to_bytes_be(), keylen));

    let mut creds = [0u8; 128];
    rng.fill_bytes(&mut creds);
    creds[..username.len()].copy_from_slice(username.as_bytes());
    creds[username.len()] = 0;
    creds[64..64 + password.len()].copy_from_slice(password.as_bytes());
    creds[64 + password.len()] = 0;

    let cipher = Aes128::new(GenericArray::from_slice(&key));
    for block in creds.chunks_exact_mut(16) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }

    let mut out = creds.to_vec();
    out.extend_from_slice(&pad_left(&client_pub.to_bytes_be(), keylen));
    Ok(out)
}

fn pad_left(b: &[u8], len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len.saturating_sub(b.len())];
    v.extend_from_slice(b);
    v
}

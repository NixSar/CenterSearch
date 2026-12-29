//! The cryptography of SMB 3: signing with AES-CMAC, encryption with AES-128
//! in GCM or CCM, the keys made from a sign-in, and what NTLMv2 hashes with.

use aes::Aes128;
use aes::cipher::BlockCipherEncrypt;
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use sha2::Sha256;

pub type Key = [u8; 16];
pub type Tag = [u8; 16];

/// How messages are encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cipher {
    Ccm,
    Gcm,
}

impl Cipher {
    /// `text` encrypted, and the tag over it and `aad`. Of the nonce CCM
    /// uses 11 bytes, GCM 12.
    pub fn seal(self, key: &Key, nonce: &[u8; 16], aad: &[u8], text: &[u8]) -> (Vec<u8>, Tag) {
        match self {
            Self::Ccm => {
                let mut out = text.to_vec();
                let tag = ccm_tag(key, &nonce[..11], aad, text, 16);
                ccm_stream(key, &nonce[..11], &mut out);
                (out, tag)
            }
            Self::Gcm => {
                let mut out = gcm(key)
                    .encrypt(&gcm_nonce(nonce), Payload { msg: text, aad })
                    .unwrap_or_default();
                let at = out.len().saturating_sub(16);
                let tag = out.split_off(at).try_into().unwrap_or_default();
                (out, tag)
            }
        }
    }

    /// What [`Cipher::seal`] encrypted; `None` when any of it was changed.
    pub fn open(
        self,
        key: &Key,
        nonce: &[u8; 16],
        aad: &[u8],
        sealed: &[u8],
        tag: &Tag,
    ) -> Option<Vec<u8>> {
        match self {
            Self::Ccm => {
                let mut out = sealed.to_vec();
                ccm_stream(key, &nonce[..11], &mut out);
                same(&ccm_tag(key, &nonce[..11], aad, &out, 16), tag).then_some(out)
            }
            Self::Gcm => {
                let whole = [sealed, tag].concat();
                let msg = whole.as_slice();
                gcm(key)
                    .decrypt(&gcm_nonce(nonce), Payload { msg, aad })
                    .ok()
            }
        }
    }
}

fn gcm(key: &Key) -> Aes128Gcm {
    Aes128Gcm::new(&(*key).into())
}

fn gcm_nonce(nonce: &[u8; 16]) -> Nonce<aes_gcm::aead::consts::U12> {
    let mut out = [0; 12];
    out.copy_from_slice(&nonce[..12]);
    out.into()
}

/// Compared without telling by the time taken where they differ.
pub fn same(a: &Tag, b: &Tag) -> bool {
    a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn block(aes: &Aes128, bytes: [u8; 16]) -> [u8; 16] {
    let mut block = bytes.into();
    aes.encrypt_block(&mut block);
    block.into()
}

fn xor(into: &mut [u8; 16], with: &[u8]) {
    for (a, b) in into.iter_mut().zip(with) {
        *a ^= b;
    }
}

/// The counter block `n` of AES-CCM.
fn ccm_counter(nonce: &[u8], n: u32) -> [u8; 16] {
    let mut out = [0; 16];
    out[12..].copy_from_slice(&n.to_be_bytes());
    out[0] = 14 - nonce.len() as u8;
    out[1..=nonce.len()].copy_from_slice(nonce);
    out
}

/// Encrypts or decrypts with AES-CCM's stream.
fn ccm_stream(key: &Key, nonce: &[u8], text: &mut [u8]) {
    let aes = Aes128::new(&(*key).into());
    for (part, n) in text.chunks_mut(16).zip(1..) {
        let stream = block(&aes, ccm_counter(nonce, n));
        for (a, b) in part.iter_mut().zip(stream) {
            *a ^= b;
        }
    }
}

/// AES-CCM's tag of `len` bytes, the rest 0 (NIST SP 800-38C). `aad` is
/// shorter than 65,280 bytes, `text` than 4 GB.
fn ccm_tag(key: &Key, nonce: &[u8], aad: &[u8], text: &[u8], len: usize) -> Tag {
    let aes = Aes128::new(&(*key).into());
    let mut first = ccm_counter(nonce, text.len() as u32);
    first[0] |= ((len as u8 - 2) / 2) << 3 | u8::from(!aad.is_empty()) << 6;
    let mut mac = block(&aes, first);
    if !aad.is_empty() {
        let mut named = (aad.len() as u16).to_be_bytes().to_vec();
        named.extend_from_slice(aad);
        for part in named.chunks(16) {
            xor(&mut mac, part);
            mac = block(&aes, mac);
        }
    }
    for part in text.chunks(16) {
        xor(&mut mac, part);
        mac = block(&aes, mac);
    }
    xor(&mut mac, &block(&aes, ccm_counter(nonce, 0)));
    mac[len..].fill(0);
    mac
}

/// AES-CMAC (RFC 4493) over `parts` one after the other.
pub fn cmac(key: &Key, parts: &[&[u8]]) -> Tag {
    let aes = Aes128::new(&(*key).into());
    let twice = |b: [u8; 16]| {
        let n = u128::from_be_bytes(b);
        let carry = if n >> 127 == 1 { 0x87 } else { 0 };
        (n << 1 ^ carry).to_be_bytes()
    };
    let whole = twice(block(&aes, [0; 16]));
    let (mut mac, mut last, mut filled) = ([0; 16], [0; 16], 0);
    for byte in parts.iter().copied().flatten() {
        if filled == 16 {
            xor(&mut mac, &last);
            mac = block(&aes, mac);
            filled = 0;
        }
        last[filled] = *byte;
        filled += 1;
    }
    if filled == 16 {
        xor(&mut last, &whole);
    } else {
        last[filled] = 0x80;
        last[filled + 1..].fill(0);
        xor(&mut last, &twice(whole));
    }
    xor(&mut mac, &last);
    block(&aes, mac)
}

/// A key for one use made from a session's key (SP 800-108, counter mode).
/// `label` and `context` with the 0 they end in, where they have one.
pub fn derive(key: &Key, label: &[u8], context: &[u8]) -> Key {
    let one = 1u32.to_be_bytes();
    let bits = 128u32.to_be_bytes();
    let long = hmac_sha256(key, &[&one, label, &[0], context, &bits]);
    let mut out = [0; 16];
    out.copy_from_slice(&long[..16]);
    out
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return [0; 32];
    };
    parts.iter().for_each(|p| mac.update(p));
    mac.finalize().into_bytes().into()
}

pub fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let Ok(mut mac) = Hmac::<Md5>::new_from_slice(key) else {
        return [0; 16];
    };
    parts.iter().for_each(|p| mac.update(p));
    mac.finalize().into_bytes().into()
}

/// MD4 (RFC 1320): Windows keeps passwords hashed with it.
pub fn md4(text: &[u8]) -> [u8; 16] {
    let mut padded = zeroize::Zeroizing::new(Vec::with_capacity(text.len() + 72));
    padded.extend_from_slice(text);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&(text.len() as u64 * 8).to_le_bytes());
    let mut state = [0x6745_2301_u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for part in padded.as_chunks::<64>().0 {
        let words = part.as_chunks::<4>().0;
        let word = |i: usize| u32::from_le_bytes(words[i]);
        let [mut a, mut b, mut c, mut d] = state;
        for step in 0..48 {
            let (i, row) = (step % 16, step % 4);
            let (mixed, at, turn) = match step / 16 {
                0 => (b & c | !b & d, i, [3, 7, 11, 19][row]),
                1 => (
                    (b & c | b & d | c & d).wrapping_add(0x5a82_7999),
                    i / 4 + row * 4,
                    [3, 5, 9, 13][row],
                ),
                _ => (
                    (b ^ c ^ d).wrapping_add(0x6ed9_eba1),
                    [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15][i],
                    [3, 9, 11, 15][row],
                ),
            };
            let new = a.wrapping_add(mixed).wrapping_add(word(at));
            (a, b, c, d) = (d, new.rotate_left(turn), b, c);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *o = s.to_le_bytes();
    }
    out
}

#[cfg(test)]
#[path = "crypt_tests.rs"]
mod tests;

//! The key two machines get from a pairing code.
//!
//! CPace (the IRTF CFRG document "CPace, a balanced composable PAKE") on
//! ristretto255 with SHA-512. The side that asks sends a nonce and its
//! point, the side that shows the code answers with its point; both then
//! hold the same 32 bytes only when both hold the same code. Someone who
//! listens, or who takes one side's place, learns nothing that lets the
//! codes be tried elsewhere: each try needs a connection of its own, and a
//! code takes three.

use std::io;

use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;

/// Bytes of the nonce the asking side makes for one pairing.
pub(crate) const NONCE: usize = 16;

/// A point as it is sent.
pub(crate) type Point = [u8; 32];

/// The key both sides get. Wiped from memory when it is dropped, as are
/// the code, the random bytes and what is worked out from them here.
pub(crate) type Psk = Zeroizing<[u8; 32]>;

/// 32 random bytes that stay secret.
pub(crate) type Seed = Zeroizing<[u8; 32]>;

/// A pairing code, 8 digits.
pub(crate) type Code = Zeroizing<String>;

/// The document's names for this group and hash.
const DSI: &[u8] = b"CPaceRistretto255";
const DSI_ISK: &[u8] = b"CPaceRistretto255_ISK";

/// What the key is for; part of the base point.
const CI: &[u8] = b"CenterSearch pairing 1";

/// Bytes of one SHA-512 input block.
const BLOCK: usize = 128;

/// Digits of a code.
const DIGITS: usize = 8;

fn refused(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Adds `part` with its length before it (LEB128), as the document's
/// `prepend_len` does.
fn lv(out: &mut Vec<u8>, part: &[u8]) {
    let mut len = part.len();
    loop {
        let low = (len & 0x7f) as u8;
        len >>= 7;
        if len == 0 {
            out.push(low);
            break;
        }
        out.push(low | 0x80);
    }
    out.extend_from_slice(part);
}

fn sha512(text: &[u8]) -> Zeroizing<[u8; 64]> {
    let mut out = Zeroizing::new([0u8; 64]);
    let mut hash = Sha512::new();
    hash.update(text);
    // Written straight into the wiped buffer, with no copy beside it.
    hash.finalize_into((&mut *out).into());
    out
}

/// The document's `generator_string`: the tag, the code and as many zeros
/// as fill the first hash block, then the channel name and the nonce.
fn generator_text(code: &[u8], channel: &[u8], nonce: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut text = Zeroizing::new(Vec::with_capacity(2 * BLOCK));
    lv(&mut text, DSI);
    lv(&mut text, code);
    let zeros = BLOCK.saturating_sub(text.len() + 1);
    lv(&mut text, &vec![0u8; zeros]);
    lv(&mut text, channel);
    lv(&mut text, nonce);
    text
}

/// The base point both sides work out from the code.
fn generator(code: &[u8], channel: &[u8], nonce: &[u8]) -> Zeroizing<RistrettoPoint> {
    let hash = sha512(&generator_text(code, channel, nonce));
    Zeroizing::new(RistrettoPoint::from_uniform_bytes(&hash))
}

/// A secret number from 32 random bytes.
fn scalar(seed: &[u8; 32]) -> Zeroizing<Scalar> {
    let mut text = Zeroizing::new(Vec::with_capacity(64));
    text.extend_from_slice(b"CenterSearch pairing number");
    text.extend_from_slice(seed);
    Zeroizing::new(Scalar::from_bytes_mod_order_wide(&sha512(&text)))
}

/// The point both sides reach: the other side's point times this side's
/// number. Bytes that are no point, and the identity point, are refused.
fn shared(y: &Scalar, their: &Point) -> io::Result<Zeroizing<Point>> {
    let point = CompressedRistretto(*their)
        .decompress()
        .ok_or_else(|| refused("not a point"))?;
    let k = Zeroizing::new(point * y);
    if *k == RistrettoPoint::identity() {
        return Err(refused("the identity point"));
    }
    Ok(Zeroizing::new(k.compress().to_bytes()))
}

/// The document's ISK: a hash over the tag, the nonce, the shared point
/// and the transcript, which is each side's point with its added data,
/// the asking side first.
fn isk(
    nonce: &[u8],
    k: &Point,
    asking: (&Point, &[u8]),
    answering: (&Point, &[u8]),
) -> Zeroizing<[u8; 64]> {
    let mut text = Zeroizing::new(Vec::with_capacity(2 * BLOCK));
    lv(&mut text, DSI_ISK);
    lv(&mut text, nonce);
    lv(&mut text, k);
    for (point, added) in [asking, answering] {
        lv(&mut text, point);
        lv(&mut text, added);
    }
    sha512(&text)
}

/// The key for the handshake: the ISK's first 32 bytes. Neither side adds
/// data to its point.
fn key(nonce: &[u8; NONCE], k: &Point, asking: &Point, answering: &Point) -> Psk {
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&isk(nonce, k, (asking, &[]), (answering, &[]))[..32]);
    key
}

/// The asking side, between its message and the answer.
pub(crate) struct Asking {
    y: Zeroizing<Scalar>,
    pub nonce: [u8; NONCE],
    pub point: Point,
}

/// The asking side's message for `code`, from a nonce and 32 random bytes.
pub(crate) fn ask_with(code: &str, nonce: &[u8; NONCE], seed: &[u8; 32]) -> Asking {
    let y = scalar(seed);
    Asking {
        nonce: *nonce,
        point: (*generator(code.as_bytes(), CI, nonce) * *y)
            .compress()
            .to_bytes(),
        y,
    }
}

impl Asking {
    /// The key, once the other side's point is there.
    pub fn finish(&self, their: &Point) -> io::Result<Psk> {
        let k = shared(&self.y, their)?;
        Ok(key(&self.nonce, &k, &self.point, their))
    }
}

/// The answering side: its point and the key, from the asking side's
/// nonce and point and 32 random bytes.
pub(crate) fn answer_with(
    code: &str,
    nonce: &[u8; NONCE],
    their: &Point,
    seed: &[u8; 32],
) -> io::Result<(Point, Psk)> {
    let y = scalar(seed);
    let point = (*generator(code.as_bytes(), CI, nonce) * *y)
        .compress()
        .to_bytes();
    let k = shared(&y, their)?;
    Ok((point, key(nonce, &k, their, &point)))
}

/// 32 random bytes, from the system through `snow`'s key pair maker.
pub(crate) fn random() -> io::Result<Seed> {
    let private = Zeroizing::new(crate::identity::Identity::generate()?.private);
    let mut text = Zeroizing::new(Vec::with_capacity(64));
    text.extend_from_slice(b"CenterSearch pairing random");
    text.extend_from_slice(&private);
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&sha512(&text)[..32]);
    Ok(out)
}

/// A code from random bytes: the first four of them that, as a number,
/// lie below 4,200,000,000, so every code is as likely as any other.
fn code_from(bytes: &[u8; 32]) -> Option<String> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_be_bytes(*c))
        .find(|n| *n < 4_200_000_000)
        .map(|n| format!("{:08}", n % 100_000_000))
}

/// A new code: 8 digits.
pub(crate) fn new_code() -> io::Result<Code> {
    for _ in 0..16 {
        let bytes = random()?;
        if let Some(code) = code_from(&bytes) {
            return Ok(Zeroizing::new(code));
        }
    }
    Err(io::Error::other("no random numbers"))
}

/// A code as typed, without its dash and spaces; `None` when it is not 8
/// digits.
pub fn plain_code(typed: &str) -> Option<String> {
    let code: String = typed.chars().filter(|c| *c != '-' && *c != ' ').collect();
    (code.len() == DIGITS && code.bytes().all(|b| b.is_ascii_digit())).then_some(code)
}

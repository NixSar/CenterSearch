//! The sign-in to a server: NTLMv2 (MS-NLMP), or none for a share open to
//! everybody.

use zeroize::Zeroizing;

use super::crypt::{Key, hmac_md5, md4};
use super::wire::{Bytes, utf16};

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";
/// Unicode, target, signing, NTLM, always sign, extended session security,
/// target info, 128 bit.
const FLAGS: u32 = 0x2088_8215;
const ANONYMOUS: u32 = 0x800;
/// The kinds of the server's details used here.
const END: u16 = 0;
const TIMESTAMP: u16 = 7;

/// What the server sent for the sign-in.
pub struct Challenge {
    number: [u8; 8],
    /// Its details, sent back as they are.
    info: Vec<u8>,
    /// Its clock, when it says.
    time: Option<[u8; 8]>,
}

/// Who signs in.
pub struct User<'a> {
    pub name: &'a str,
    pub domain: &'a str,
    pub password: &'a str,
}

/// The first message.
pub fn hello() -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&FLAGS.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    out
}

/// The server's answer to [`hello`], also inside another wrapping.
pub fn challenge(token: &[u8]) -> Option<Challenge> {
    let at = token.windows(8).position(|w| w == SIGNATURE)?;
    let token = &token[at..];
    if token.u32(8)? != 2 {
        return None;
    }
    let (len, from) = (token.u16(40)?, token.u32(44)?);
    let info = token.part(from as usize, len as usize)?.to_vec();
    let (mut time, mut at) = (None, 0);
    while let (Some(kind), Some(len)) = (info.u16(at), info.u16(at + 2)) {
        if kind == END {
            break;
        }
        if kind == TIMESTAMP {
            time = info.part(at + 4, 8).and_then(|t| t.try_into().ok());
        }
        at += 4 + len as usize;
    }
    Some(Challenge {
        number: token.part(24, 8)?.try_into().ok()?,
        info,
        time,
    })
}

/// The key a password makes for one user of one domain.
fn user_key(user: &User) -> Zeroizing<[u8; 16]> {
    let password = Zeroizing::new(utf16(user.password));
    let hash = Zeroizing::new(md4(&password));
    let name = utf16(&user.name.to_uppercase());
    Zeroizing::new(hmac_md5(&*hash, &[&name, &utf16(user.domain)]))
}

/// The answer that proves the password, and the key of the session.
fn proof(
    user: &User,
    challenge: &Challenge,
    time: [u8; 8],
    random: [u8; 8],
) -> (Vec<u8>, Zeroizing<Key>) {
    let key = user_key(user);
    let blob = [
        &[1, 1, 0, 0, 0, 0, 0, 0][..],
        &time,
        &random,
        &[0; 4],
        &challenge.info,
        &[0; 4],
    ]
    .concat();
    let proof = hmac_md5(&*key, &[&challenge.number, &blob]);
    let session = Zeroizing::new(hmac_md5(&*key, &[&proof]));
    ([&proof[..], &blob].concat(), session)
}

/// The last message, and the key of the session: `None` for a sign-in
/// without a user. `now`: this computer's clock as Windows counts, for a
/// server that does not send its own.
pub fn answer(
    challenge: &Challenge,
    user: Option<&User>,
    now: u64,
    random: [u8; 8],
) -> (Vec<u8>, Option<Zeroizing<Key>>) {
    let time = challenge.time.unwrap_or(now.to_le_bytes());
    let proved = user.map(|user| proof(user, challenge, time, random));
    let (nt, session) = proved.unzip();
    // Without a user the old answer is a single 0, with one it is not used.
    let old = vec![0; if user.is_some() { 24 } else { 1 }];
    let (name, domain) = user.map_or(("", ""), |u| (u.name, u.domain));
    let parts = [
        old,
        nt.unwrap_or_default(),
        utf16(domain),
        utf16(name),
        Vec::new(),
        Vec::new(),
    ];
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    let mut at = 64;
    for part in &parts {
        let len = part.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(at as u32).to_le_bytes());
        at += part.len();
    }
    let flags = FLAGS | if user.is_none() { ANONYMOUS } else { 0 };
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend(parts.into_iter().flatten());
    (out, session)
}

#[cfg(test)]
#[path = "ntlm_tests.rs"]
mod tests;

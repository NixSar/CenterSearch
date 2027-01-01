//! This machine's key pair (X25519), made once and kept in `peer.key` in
//! the service's data folder, which only the account it runs for and
//! administrators read.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use zeroize::Zeroizing;

/// A public key.
pub type Key = [u8; 32];

pub(crate) const NOISE_IK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

const FILE: &str = "peer.key";

#[derive(Clone)]
pub(crate) struct Identity {
    /// Wiped from memory after use, as is every copy of it.
    pub private: Zeroizing<Vec<u8>>,
    pub public: Key,
}

impl Identity {
    /// The key pair in `folder`, made and written there when there is none.
    /// A file of another length is an error: the key is never replaced
    /// silently, as every paired machine holds it.
    pub fn load_or_create(folder: &Path) -> io::Result<Self> {
        let path = folder.join(FILE);
        match fs::read(&path).map(Zeroizing::new) {
            Ok(bytes) => {
                let public: Key = bytes
                    .get(32..)
                    .and_then(|p| p.try_into().ok())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "key file"))?;
                Ok(Self {
                    private: Zeroizing::new(bytes[..32].to_vec()),
                    public,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let me = Self::generate()?;
                // Written beside it and renamed: the key file is whole or
                // not there.
                let part = folder.join("peer.key.part");
                let mut f = new_private_file(&part)?;
                f.write_all(&me.private)?;
                f.write_all(&me.public)?;
                f.sync_all()?;
                drop(f);
                fs::rename(&part, &path)?;
                Ok(me)
            }
            Err(e) => Err(e),
        }
    }

    pub fn generate() -> io::Result<Self> {
        let params = NOISE_IK.parse().map_err(io::Error::other)?;
        let pair = snow::Builder::new(params)
            .generate_keypair()
            .map_err(io::Error::other)?;
        let public: Key = pair
            .public
            .as_slice()
            .try_into()
            .map_err(|_| io::Error::other("key length"))?;
        Ok(Self {
            private: Zeroizing::new(pair.private),
            public,
        })
    }
}

/// A new file only its owner reads (Linux; on Windows the folder's rights
/// hold).
fn new_private_file(path: &Path) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// The short form of a public key a machine announces, so a paired
/// machine is told apart from another of the same name: 16 hex digits
/// (FNV-1a, 64 bits). It only picks whom to ask; the connection itself
/// proves the key.
pub fn key_hint(key: &Key) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub(crate) fn to_hex(key: &Key) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn from_hex(s: &str) -> Option<Key> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_reads_back_and_refuses_other_text() {
        let key: Key = std::array::from_fn(|i| (i * 7) as u8);
        assert_eq!(from_hex(&to_hex(&key)), Some(key));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex(&"zz".repeat(32)), None);
        assert_eq!(from_hex(&"é".repeat(32)), None);
    }

    #[test]
    fn the_hint_is_the_same_for_the_same_key_and_differs_between_keys() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        assert_eq!(key_hint(&a.public), key_hint(&a.public));
        assert_eq!(key_hint(&a.public).len(), 16);
        assert_ne!(key_hint(&a.public), key_hint(&b.public));
    }
}

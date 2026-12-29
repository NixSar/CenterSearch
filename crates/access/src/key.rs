//! Seals the keys of users with the service's own key, each to its user: what
//! was sealed for one user opens for no other.

use std::io;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::server::Vault;

/// The length of the service's key, in bytes.
pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;

/// Random bytes from the kernel.
fn random<const N: usize>() -> io::Result<Zeroizing<[u8; N]>> {
    let mut bytes = Zeroizing::new([0; N]);
    #[cfg(windows)]
    crate::sys::random(&mut *bytes)?;
    #[cfg(not(windows))]
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut *bytes)?;
    Ok(bytes)
}

/// A service key made at random.
pub fn new_key() -> io::Result<Zeroizing<[u8; KEY_LEN]>> {
    random()
}

pub struct OwnKey(XChaCha20Poly1305);

impl OwnKey {
    pub fn new(key: &[u8]) -> io::Result<Self> {
        let cipher = XChaCha20Poly1305::new_from_slice(key);
        let wrong = |_| io::Error::other("the key of the access service is damaged");
        cipher.map(Self).map_err(wrong)
    }
}

impl Vault for OwnKey {
    fn seal(&self, user: &str, secret: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = XNonce::from(*random::<NONCE_LEN>()?);
        let message = Payload {
            msg: secret,
            aad: user.as_bytes(),
        };
        let sealed = self.0.encrypt(&nonce, message);
        let sealed = sealed.map_err(|_| io::Error::other("the key could not be sealed"))?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    fn unseal(&self, user: &str, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let refused =
            || io::Error::new(io::ErrorKind::PermissionDenied, "not sealed for this user");
        let (nonce, msg) = sealed.split_at_checked(NONCE_LEN).ok_or_else(refused)?;
        let nonce = XNonce::try_from(nonce).map_err(|_| refused())?;
        let aad = user.as_bytes();
        let message = Payload { msg, aad };
        self.0.decrypt(&nonce, message).map_err(|_| refused())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sealed_for_a_user_opens_for_that_user_alone() {
        let service = OwnKey::new(&*new_key().unwrap()).unwrap();
        let sealed = service.seal("1000", b"secret").unwrap();
        assert_ne!(sealed, service.seal("1000", b"secret").unwrap());
        assert!(!sealed.windows(6).any(|w| w == b"secret"));
        assert_eq!(service.unseal("1000", &sealed).unwrap(), b"secret");
        assert!(service.unseal("1001", &sealed).is_err());
        assert!(service.unseal("1000", &sealed[..10]).is_err());
        let another = OwnKey::new(&*new_key().unwrap()).unwrap();
        assert!(another.unseal("1000", &sealed).is_err());
        assert!(OwnKey::new(b"short").is_err());
    }
}

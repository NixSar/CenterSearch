//! Encryption of the records and of the key they are encrypted with.
//!
//! Every record is sealed with XChaCha20-Poly1305 under the data key. The
//! data key is random and is stored only wrapped, under a key made from
//! what the user chose: the computer's key store, a password, a key file,
//! or a password and a key file.

use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use argon2::{Algorithm, Argon2, AssociatedData, ParamsBuilder, Version};
use blake2::Blake2bMac;
use blake2::digest::consts::{U24, U32};
use blake2::digest::{KeyInit as _, Mac as _};
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead as _, Payload};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha512};
use zeroize::{Zeroize as _, Zeroizing};

pub type Key = Zeroizing<[u8; 32]>;

/// Bytes of the nonce in front of every sealed record.
pub const NONCE: usize = 24;
/// Bytes the seal adds behind a record.
pub const SEAL: usize = 16;
pub const MIN_KEY_FILE: usize = 32;
pub const MAX_KEY_FILE: usize = 1024 * 1024;

/// The most Argon2id is asked for, when wrapping and by a stored head.
const MAX_KIB: u32 = 256 * 1024;
const MAX_PASSES: u32 = 8;

const NOISE: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

/// What the data key is wrapped with.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The computer's key store.
    Store,
    Password,
    KeyFile,
    /// A password and a key file.
    Both,
}

impl Kind {
    fn number(self) -> u8 {
        match self {
            Kind::Store => 0,
            Kind::Password => 1,
            Kind::KeyFile => 2,
            Kind::Both => 3,
        }
    }
}

/// How much work Argon2id does on a password.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    pub kib: u32,
    pub passes: u32,
}

impl Cost {
    /// 64 MB, three passes.
    pub const STANDARD: Cost = Cost {
        kib: 64 * 1024,
        passes: 3,
    };
}

/// The wrapped data key, as it is stored in the file.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub kind: Kind,
    pub salt: [u8; 16],
    pub cost: Cost,
    pub wrapped: Vec<u8>,
}

/// What unwraps the data key.
pub struct Secret {
    kind: Kind,
    store: Option<Key>,
    password: Option<Given>,
    key_file: Option<Zeroizing<[u8; 64]>>,
}

/// A password as it was typed, or what Argon2id made of it.
enum Given {
    Typed(Zeroizing<Vec<u8>>),
    Stretched(PasswordKey),
}

impl Given {
    fn typed(password: &str) -> Self {
        Given::Typed(Zeroizing::new(password.as_bytes().to_vec()))
    }
}

pub const PASSWORD_KEY: usize = 48;

/// What Argon2id makes of a password for one wrapped key: its salt, then
/// 32 bytes. It stands for the password with that key only, and the
/// password cannot be read from it.
pub type PasswordKey = Zeroizing<[u8; PASSWORD_KEY]>;

/// The [`PasswordKey`] of a password for this wrapped key.
pub(crate) fn password_key(password: &str, head: &Head) -> io::Result<PasswordKey> {
    let (kib, passes) = (head.cost.kib, head.cost.passes);
    let key = argon2id(password.as_bytes(), &head.salt, &[], &[], kib, passes, 1)?;
    let mut out = Zeroizing::new([0u8; PASSWORD_KEY]);
    out[..16].copy_from_slice(&head.salt);
    out[16..].copy_from_slice(&key[..]);
    Ok(out)
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

fn sha512(parts: &[&[u8]]) -> Zeroizing<[u8; 64]> {
    let mut out = Zeroizing::new([0u8; 64]);
    let mut hash = Sha512::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize_into((&mut *out).into());
    out
}

/// What a key file gives to the key that wraps: its hash.
pub fn key_file_hash(bytes: &[u8]) -> io::Result<Zeroizing<[u8; 64]>> {
    file_hash(bytes)
}

fn file_hash(bytes: &[u8]) -> io::Result<Zeroizing<[u8; 64]>> {
    if bytes.len() < MIN_KEY_FILE || bytes.len() > MAX_KEY_FILE {
        return Err(invalid("a key file is 32 bytes to 1 MB"));
    }
    Ok(sha512(&[b"CenterSearch media key file", bytes]))
}

impl Secret {
    pub fn store(key: Key) -> Self {
        Self {
            kind: Kind::Store,
            store: Some(key),
            password: None,
            key_file: None,
        }
    }

    pub fn password(password: &str) -> Self {
        Self {
            kind: Kind::Password,
            store: None,
            password: Some(Given::typed(password)),
            key_file: None,
        }
    }

    /// The secret of a password given by its [`PasswordKey`], with the key
    /// file when there is one.
    pub fn kept(password: PasswordKey, key_file: Option<&[u8]>) -> io::Result<Self> {
        Ok(Self {
            kind: match key_file {
                Some(_) => Kind::Both,
                None => Kind::Password,
            },
            store: None,
            password: Some(Given::Stretched(password)),
            key_file: key_file.map(file_hash).transpose()?,
        })
    }

    pub fn key_file(bytes: &[u8]) -> io::Result<Self> {
        Ok(Self {
            kind: Kind::KeyFile,
            store: None,
            password: None,
            key_file: Some(file_hash(bytes)?),
        })
    }

    pub fn both(password: &str, bytes: &[u8]) -> io::Result<Self> {
        if password.is_empty() {
            return Err(invalid("the password is empty"));
        }
        Ok(Self {
            kind: Kind::Both,
            store: None,
            password: Some(Given::typed(password)),
            key_file: Some(file_hash(bytes)?),
        })
    }

    /// The same secret with a key of the computer's key store joined to
    /// it: the key that wraps needs both.
    pub fn with_store(mut self, key: Key) -> Self {
        self.store = Some(key);
        self
    }

    /// A password, a key file given by its hash ([`key_file_hash`]), or
    /// both.
    pub fn of_parts(password: Option<&str>, key_file: Option<&[u8; 64]>) -> Option<Self> {
        let kind = match (password, key_file) {
            (Some(_), Some(_)) => Kind::Both,
            (Some(_), None) => Kind::Password,
            (None, Some(_)) => Kind::KeyFile,
            (None, None) => return None,
        };
        Some(Self {
            kind,
            store: None,
            password: password.map(Given::typed),
            key_file: key_file.map(|h| Zeroizing::new(*h)),
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The key that wraps the data key.
    fn wrapping(&self, salt: &[u8; 16], cost: Cost) -> io::Result<Key> {
        let stretched = match &self.password {
            Some(Given::Typed(p)) => Some(argon2id(p, salt, &[], &[], cost.kib, cost.passes, 1)?),
            Some(Given::Stretched(p)) => {
                if p[..16] != salt[..] {
                    return Err(invalid("the password's key is of another wrapped key"));
                }
                let mut key = Zeroizing::new([0u8; 32]);
                key.copy_from_slice(&p[16..]);
                Some(key)
            }
            None => None,
        };
        let kind = [self.kind.number()];
        let mut parts: Vec<&[u8]> = vec![b"CenterSearch media wrap", salt, &kind];
        if let Some(k) = &self.store {
            parts.push(&k[..]);
        }
        if let Some(k) = &stretched {
            parts.push(&k[..]);
        }
        if let Some(k) = &self.key_file {
            parts.push(&k[..]);
        }
        let hash = sha512(&parts);
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&hash[..32]);
        Ok(out)
    }
}

/// 32 random bytes, from the key maker the network part uses.
pub fn random_key() -> io::Result<Key> {
    let params = NOISE.parse().map_err(io::Error::other)?;
    let pair = snow::Builder::new(params)
        .generate_keypair()
        .map_err(io::Error::other)?;
    let private = Zeroizing::new(pair.private);
    let hash = sha512(&[b"CenterSearch media random", &private]);
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&hash[..32]);
    Ok(out)
}

pub(crate) fn encrypt(
    key: &[u8; 32],
    nonce: &[u8; NONCE],
    aad: &[u8],
    plain: &[u8],
) -> io::Result<Vec<u8>> {
    XChaCha20Poly1305::new(key.into())
        .encrypt(nonce.into(), Payload { msg: plain, aad })
        .map_err(|_| io::Error::other("encryption"))
}

fn decrypt(
    key: &[u8; 32],
    nonce: &[u8; NONCE],
    aad: &[u8],
    sealed: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    XChaCha20Poly1305::new(key.into())
        .decrypt(nonce.into(), Payload { msg: sealed, aad })
        .ok()
        .map(Zeroizing::new)
}

pub(crate) fn argon2id(
    password: &[u8],
    salt: &[u8],
    secret: &[u8],
    ad: &[u8],
    kib: u32,
    passes: u32,
    lanes: u32,
) -> io::Result<Key> {
    let mut params = ParamsBuilder::new();
    params
        .m_cost(kib)
        .t_cost(passes)
        .p_cost(lanes)
        .output_len(32)
        .data(AssociatedData::new(ad).map_err(|_| invalid("argon2 data"))?);
    let params = params.build().map_err(|_| invalid("argon2 cost"))?;
    let argon = Argon2::new_with_secret(secret, Algorithm::Argon2id, Version::V0x13, params)
        .map_err(|_| invalid("argon2 secret"))?;
    let mut out = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(password, salt, &mut out[..])
        .map_err(|_| io::Error::other("argon2"))?;
    Ok(out)
}

fn wrap_aad(kind: Kind) -> [u8; 23] {
    let mut aad = *b"CenterSearch media key\0";
    aad[22] = kind.number();
    aad
}

/// Wraps the data key under the secret.
pub fn wrap(secret: &Secret, data: &Key, cost: Cost) -> io::Result<Head> {
    // A head over the most could never be unwrapped again.
    if cost.kib > MAX_KIB || cost.passes > MAX_PASSES {
        return Err(io::Error::other("the cost is over the most"));
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&random_key()?[..16]);
    let mut nonce = [0u8; NONCE];
    nonce.copy_from_slice(&random_key()?[..NONCE]);
    let key = secret.wrapping(&salt, cost)?;
    let mut wrapped = nonce.to_vec();
    wrapped.extend(encrypt(&key, &nonce, &wrap_aad(secret.kind), &data[..])?);
    Ok(Head {
        kind: secret.kind,
        salt,
        cost,
        wrapped,
    })
}

/// The data key, or nothing when the secret is not the one that wrapped it.
pub fn unwrap(secret: &Secret, head: &Head) -> Option<Key> {
    if secret.kind != head.kind
        || head.cost.kib > MAX_KIB
        || head.cost.passes > MAX_PASSES
        || head.wrapped.len() != NONCE + 32 + SEAL
    {
        return None;
    }
    let key = secret.wrapping(&head.salt, head.cost).ok()?;
    let (nonce, sealed) = head.wrapped.split_at(NONCE);
    let plain = decrypt(&key, nonce.try_into().ok()?, &wrap_aad(head.kind), sealed)?;
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plain);
    Some(out)
}

/// Keeps memory out of the page file and of crash dumps (`true`), or gives
/// it back.
pub type KeepIn = fn(*const u8, usize, bool);

static KEEP_IN: OnceLock<KeepIn> = OnceLock::new();

/// Every store unlocked from now on has its keys kept in memory with this;
/// the first one given stays.
pub fn keep_keys_with(keep: KeepIn) {
    let _ = KEEP_IN.set(keep);
}

/// The keys of an unlocked store. They have their pages for themselves: a
/// page is kept in memory, or not, as a whole.
#[repr(align(4096))]
pub struct Keys {
    data: Key,
    /// Paths and category names are looked up by hashes under this key.
    index: Key,
    /// Nonces are made from this and a count; it is new on every start.
    nonces: OnceLock<Key>,
    count: AtomicU64,
}

impl Drop for Keys {
    fn drop(&mut self) {
        // Wiped before the memory may be written anywhere again.
        self.data.zeroize();
        self.index.zeroize();
        if let Some(seed) = self.nonces.get_mut() {
            seed.zeroize();
        }
        self.kept(false);
    }
}

fn aad(table: u8, id: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(1 + id.len());
    aad.push(table);
    aad.extend_from_slice(id);
    aad
}

impl Keys {
    pub fn new(data: Key) -> Self {
        let mut index = Zeroizing::new([0u8; 32]);
        if let Ok(mut mac) = Blake2bMac::<U32>::new_from_slice(&data[..]) {
            mac.update(b"CenterSearch media index");
            index.copy_from_slice(&mac.finalize().into_bytes());
        }
        Self {
            data,
            index,
            nonces: OnceLock::new(),
            count: AtomicU64::new(0),
        }
    }

    /// Keeps them out of the page file and of crash dumps; for keys that
    /// stay at their place from now on.
    pub(crate) fn keep_in(&self) {
        self.kept(true);
    }

    fn kept(&self, on: bool) {
        if let Some(keep) = KEEP_IN.get() {
            keep(std::ptr::from_ref(self).cast(), size_of::<Self>(), on);
        }
    }

    pub(crate) fn data(&self) -> &Key {
        &self.data
    }

    fn nonce(&self) -> io::Result<[u8; NONCE]> {
        let seed = match self.nonces.get() {
            Some(seed) => seed,
            None => {
                let fresh = random_key()?;
                self.nonces.get_or_init(|| fresh)
            }
        };
        let mut mac = Blake2bMac::<U24>::new_from_slice(&seed[..])
            .map_err(|_| io::Error::other("nonce key"))?;
        mac.update(&self.count.fetch_add(1, Ordering::Relaxed).to_be_bytes());
        let mut out = [0u8; NONCE];
        out.copy_from_slice(&mac.finalize().into_bytes());
        Ok(out)
    }

    /// Seals a record; the table and the record's key are bound to it.
    pub fn seal(&self, table: u8, id: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = self.nonce()?;
        let mut out = Vec::with_capacity(NONCE + plain.len() + SEAL);
        out.extend_from_slice(&nonce);
        out.extend(encrypt(&self.data, &nonce, &aad(table, id), plain)?);
        Ok(out)
    }

    /// The record, or nothing when it was changed, moved or cut.
    pub fn open(&self, table: u8, id: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < NONCE + SEAL {
            return None;
        }
        let (nonce, sealed) = sealed.split_at(NONCE);
        decrypt(&self.data, nonce.try_into().ok()?, &aad(table, id), sealed)
    }

    /// What a file is looked up by.
    pub(crate) fn path_tag(&self, path: &str) -> [u8; 16] {
        let mut out = [0; 16];
        out.copy_from_slice(&self.tag(1, path.as_bytes())[..16]);
        out
    }

    /// What a path or a category name is looked up by.
    pub fn tag(&self, kind: u8, text: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        if let Ok(mut mac) = Blake2bMac::<U32>::new_from_slice(&self.index[..]) {
            mac.update(&[kind]);
            mac.update(text);
            out.copy_from_slice(&mac.finalize().into_bytes());
        }
        out
    }
}

#[cfg(test)]
#[path = "crypt_tests.rs"]
mod tests;

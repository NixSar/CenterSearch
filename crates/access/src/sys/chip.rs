//! The computer's security chip on Windows, through its key storage
//! provider: a key made in the chip never leaves it, so what is sealed
//! with it opens on this computer only.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_OAEP_PADDING_INFO, BCRYPT_RSA_ALGORITHM, BCRYPT_SHA256_ALGORITHM,
    MS_PLATFORM_CRYPTO_PROVIDER, NCRYPT_LENGTH_PROPERTY, NCRYPT_PAD_OAEP_FLAG, NCRYPT_SILENT_FLAG,
    NCryptCreatePersistedKey, NCryptDecrypt, NCryptDeleteKey, NCryptEncrypt, NCryptFinalizeKey,
    NCryptFreeObject, NCryptOpenKey, NCryptOpenStorageProvider, NCryptSetProperty,
};
use zeroize::Zeroizing;

const BITS: u32 = 2048;
/// The names a lasting key may have: a chip that was cleared leaves names
/// whose keys work no more.
pub(super) const NAMES: u8 = 4;

fn name_of(number: u8) -> Vec<u16> {
    format!("CenterSearch {number}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

/// Bytes of anything encrypted with a key of that size.
const SEALED: usize = BITS as usize / 8;

struct Handle(usize);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by this module and freed once.
        unsafe { NCryptFreeObject(self.0) };
    }
}

fn checked(status: i32) -> Option<()> {
    (status >= 0).then_some(())
}

pub(super) struct Chip {
    key: Handle,
    _provider: Handle,
}

fn padding() -> BCRYPT_OAEP_PADDING_INFO {
    BCRYPT_OAEP_PADDING_INFO {
        pszAlgId: BCRYPT_SHA256_ALGORITHM,
        pbLabel: null_mut(),
        cbLabel: 0,
    }
}

impl Chip {
    fn provider() -> Option<Handle> {
        let mut provider = 0;
        // SAFETY: a constant name; the handle is owned below.
        checked(unsafe {
            NCryptOpenStorageProvider(&mut provider, MS_PLATFORM_CRYPTO_PROVIDER, 0)
        })?;
        Some(Handle(provider))
    }

    /// The service's key of that number in the chip; `None` without a chip
    /// or a key.
    pub fn open(number: u8) -> Option<Self> {
        let name = name_of(number);
        let provider = Self::provider()?;
        let mut key = 0;
        // SAFETY: the name lives through the call; the handle is owned below.
        checked(unsafe {
            NCryptOpenKey(provider.0, &mut key, name.as_ptr(), 0, NCRYPT_SILENT_FLAG)
        })?;
        Some(Self {
            key: Handle(key),
            _provider: provider,
        })
    }

    /// Takes the service's key of that number out of the chip.
    pub fn forget(number: u8) {
        if let Some(chip) = Self::open(number) {
            // SAFETY: the handle is open; the call frees it when it does
            // its work, so it is not freed again then.
            if unsafe { NCryptDeleteKey(chip.key.0, NCRYPT_SILENT_FLAG) } >= 0 {
                std::mem::forget(chip.key);
            }
        }
    }

    /// Makes a key: the service's of that number, or, without one, a key
    /// that is gone with this value.
    pub fn make(number: Option<u8>) -> Option<Self> {
        let provider = Self::provider()?;
        let name = number.map(name_of);
        let name = name.as_ref().map_or(null(), |n| n.as_ptr());
        let mut key = 0;
        // SAFETY: the name lives through the call; the handle is owned below.
        checked(unsafe {
            NCryptCreatePersistedKey(provider.0, &mut key, BCRYPT_RSA_ALGORITHM, name, 0, 0)
        })?;
        let key = Handle(key);
        // SAFETY: the size is given as the 4 bytes of a number that lives
        // through the call.
        checked(unsafe {
            NCryptSetProperty(
                key.0,
                NCRYPT_LENGTH_PROPERTY,
                std::ptr::from_ref(&BITS).cast(),
                size_of::<u32>() as u32,
                0,
            )
        })?;
        // SAFETY: the key was made above and is not in use yet.
        checked(unsafe { NCryptFinalizeKey(key.0, NCRYPT_SILENT_FLAG) })?;
        Some(Self {
            key,
            _provider: provider,
        })
    }

    pub fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; SEALED];
        let mut got = 0;
        // SAFETY: both buffers and the padding live through the call and
        // have the sizes given.
        checked(unsafe {
            NCryptEncrypt(
                self.key.0,
                plain.as_ptr(),
                plain.len() as u32,
                std::ptr::from_ref(&padding()).cast(),
                out.as_mut_ptr(),
                out.len() as u32,
                &mut got,
                NCRYPT_PAD_OAEP_FLAG | NCRYPT_SILENT_FLAG,
            )
        })?;
        out.truncate(got as usize);
        Some(out)
    }

    pub fn decrypt(&self, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let mut out = Zeroizing::new(vec![0u8; SEALED]);
        let mut got = 0;
        // SAFETY: as in `encrypt`.
        checked(unsafe {
            NCryptDecrypt(
                self.key.0,
                sealed.as_ptr(),
                sealed.len() as u32,
                std::ptr::from_ref(&padding()).cast(),
                out.as_mut_ptr(),
                out.len() as u32,
                &mut got,
                NCRYPT_PAD_OAEP_FLAG | NCRYPT_SILENT_FLAG,
            )
        })?;
        out.truncate(got as usize);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a key that is never saved; a computer without a chip passes.
    #[test]
    fn what_the_chip_sealed_only_the_same_key_opens() {
        let Some(chip) = Chip::make(None) else {
            println!("no security chip");
            return;
        };
        let sealed = chip.encrypt(&[7u8; 56]).unwrap();
        assert!(!sealed.windows(8).any(|w| w == [7u8; 8]));
        assert_eq!(chip.decrypt(&sealed).unwrap()[..], [7u8; 56]);
        let mut changed = sealed;
        changed[9] ^= 1;
        assert!(chip.decrypt(&changed).is_none());
    }
}

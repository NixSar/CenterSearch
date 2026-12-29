//! The service's key on Windows: sealed by the data protection of the
//! system account, and by the computer's security chip where there is one.
//! A copy of the whole disk then does not open it.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::Zeroizing;

use super::chip::{Chip, NAMES};
use crate::key::new_key;

/// In front of what the chip sealed too; the number of its key follows.
const CHIP: &[u8] = b"cs-chip1";

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// Copies what a call gave back and frees it, wiped.
fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if out.pbData.is_null() {
        return Zeroizing::default();
    }
    // SAFETY: the call that filled `out` gave `cbData` bytes at `pbData`,
    // allocated for us; they are copied, wiped and freed once.
    unsafe {
        let got = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Zeroizing::new(got.to_vec());
        got.fill(0);
        LocalFree(out.pbData.cast());
        copy
    }
}

/// Seals (`true`) or opens with the data protection of this account.
fn protect(bytes: &[u8], seal: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    let (input, mut out) = (blob(bytes), blob(&[]));
    out.pbData = null_mut();
    let quiet = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: `input` points to `bytes`, which live through the call; `out`
    // receives a buffer that `take` frees.
    super::done(unsafe {
        if seal {
            CryptProtectData(&input, null(), null(), null(), null(), quiet, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), quiet, &mut out)
        }
    })?;
    Ok(take(out))
}

fn seal(key: &[u8]) -> io::Result<Vec<u8>> {
    let by_chip = (0..NAMES).find_map(|n| {
        let chip = Chip::open(n).or_else(|| Chip::make(Some(n)))?;
        let sealed = chip.encrypt(key)?;
        // Only what the chip gives back is trusted to it.
        (chip.decrypt(&sealed)?[..] == *key).then_some((n, sealed))
    });
    match by_chip {
        Some((n, sealed)) => Ok([CHIP, &[n], &protect(&sealed, true)?[..]].concat()),
        None => Ok(protect(key, true)?.to_vec()),
    }
}

fn unseal(sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let Some(rest) = sealed.strip_prefix(CHIP) else {
        return protect(sealed, false);
    };
    let failed = || io::Error::other("the security chip did not open the key");
    let (&number, rest) = rest.split_first().ok_or_else(failed)?;
    let inner = protect(rest, false)?;
    Chip::open(number)
        .and_then(|chip| chip.decrypt(&inner))
        .ok_or_else(failed)
}

/// The service's key, kept sealed in `file` and made when there is none.
pub fn service_key(file: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    match fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        sealed => return unseal(&sealed?),
    }
    let key = new_key()?;
    let new = file.with_extension("new");
    let mut out = fs::File::create(&new)?;
    out.write_all(&seal(&key[..])?)?;
    out.sync_all()?;
    drop(out);
    fs::rename(&new, file)?;
    Ok(Zeroizing::new(key.to_vec()))
}

/// Takes the service's keys out of the security chip.
pub fn forget() {
    (0..NAMES).for_each(Chip::forget);
}

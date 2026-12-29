//! The key store of the account the service runs as: Windows' data
//! protection. Only this account on this computer opens what it seals.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::Zeroizing;

/// Whether what [`seal`] gave is held by the system's key store: always.
pub(crate) fn is_sealed(_sealed: &[u8]) -> bool {
    true
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// Copies what a call gave back and frees it, wiped.
fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if out.pbData.is_null() {
        return Zeroizing::new(Vec::new());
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

/// Seals a key so that only this account on this computer unseals it.
pub(crate) fn seal(key: &[u8]) -> Result<Vec<u8>, String> {
    let input = blob(key);
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: `input` points to `key`, which lives through the call; `out`
    // receives a buffer that `take` frees.
    let ok = unsafe {
        CryptProtectData(
            &input,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(format!(
            "The key could not be protected by this computer's key store: {}. Try again.",
            std::io::Error::last_os_error()
        ));
    }
    Ok(take(out).to_vec())
}

/// Opens what [`seal`] gave.
pub(crate) fn unseal(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let input = blob(sealed);
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: as in `seal`.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(format!(
            "The key could not be opened by this computer's key store: {}.",
            std::io::Error::last_os_error()
        ));
    }
    Ok(take(out))
}

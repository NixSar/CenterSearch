//! The account's own key store on Linux: `systemd-creds --user` (systemd
//! 256 and later), which seals with the computer's own secret and its
//! security chip, for this account only. Where it is missing or fails,
//! the key is kept as it is, in a file only the account reads; then the
//! password is asked for at each start, and the page says so.

use std::io::Write;
use std::process::{Command, Stdio};

use zeroize::Zeroizing;

const PROGRAMS: [&str; 2] = ["/usr/bin/systemd-creds", "/bin/systemd-creds"];
const NAME: &str = "--name=centersearch-images";
/// The first byte of what [`seal`] gives.
const SEALED: u8 = b'S';
const PLAIN: u8 = b'P';

/// Runs `systemd-creds` with this verb over `input`.
fn creds(verb: &str, input: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let program = PROGRAMS
        .iter()
        .find(|p| std::path::Path::new(p).is_file())?;
    let mut child = Command::new(program)
        .args(["--user", NAME, verb, "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child.stdin.take()?.write_all(input);
    let out = child.wait_with_output().ok()?;
    let done = out.status.success();
    let out = Zeroizing::new(out.stdout);
    (sent.is_ok() && done && !out.is_empty()).then_some(out)
}

/// Seals a key for this account on this computer.
pub(crate) fn seal(key: &[u8]) -> Result<Vec<u8>, String> {
    let (mark, body) = match creds("encrypt", key) {
        Some(sealed) => (SEALED, sealed),
        None => (PLAIN, Zeroizing::new(key.to_vec())),
    };
    let mut out = vec![mark];
    out.extend_from_slice(&body);
    Ok(out)
}

/// Unseals what [`seal`] gave.
pub(crate) fn unseal(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let failed = || "The key could not be opened by this computer's key store.".to_owned();
    match sealed.split_first() {
        Some((&SEALED, body)) => creds("decrypt", body).ok_or_else(failed),
        Some((&PLAIN, body)) => Ok(Zeroizing::new(body.to_vec())),
        _ => Err(failed()),
    }
}

/// Whether what [`seal`] gave is held by the system's key store.
pub(crate) fn is_sealed(sealed: &[u8]) -> bool {
    sealed.first() == Some(&SEALED)
}

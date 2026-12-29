//! Where keys and passwords are sealed: by the access service when
//! CenterSearch is installed with administrator rights, which opens them for
//! their owner also while nobody is signed in; otherwise by the account's
//! own key store (`sys/keystore_*.rs`).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use access::client::Access;
use zeroize::Zeroizing;

use crate::images::Images;
use crate::settings::SettingsFile;
use crate::sys;

/// In front of what the access service sealed.
const ACCESS: &[u8] = b"cs-access1";

#[derive(Clone, Default)]
pub(crate) struct KeyStore(Option<Arc<Access>>);

impl KeyStore {
    pub fn new(access: Option<Arc<Access>>) -> Self {
        Self(access)
    }

    /// Seals so that only this account on this computer unseals it.
    pub fn seal(&self, key: &[u8]) -> Result<Vec<u8>, String> {
        match &self.0 {
            None => sys::seal(key),
            Some(access) => {
                let sealed = access.seal(key);
                let sealed = sealed.map_err(|e| format!("The key could not be protected by this computer's key store: {e}. Try again."))?;
                Ok([ACCESS, &sealed].concat())
            }
        }
    }

    pub fn unseal(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        let Some(inner) = sealed.strip_prefix(ACCESS) else {
            return sys::unseal(sealed);
        };
        let failed = |why: String| {
            format!("The key could not be opened by this computer's key store: {why}.")
        };
        let access = self.0.as_ref();
        let access = access.ok_or_else(|| {
            failed("it was saved by a CenterSearch installed with administrator rights".into())
        })?;
        let mut key = access.unseal(inner).map_err(|e| failed(e.to_string()))?;
        Ok(Zeroizing::new(std::mem::take(&mut key.0)))
    }

    /// What `sealed` holds, sealed here instead; `None` when it is here.
    fn take_over(&self, opener: &Self, sealed: &[u8]) -> Result<Option<Vec<u8>>, String> {
        if sealed.starts_with(ACCESS) == self.0.is_some() {
            return Ok(None);
        }
        self.seal(&opener.unseal(sealed)?).map(Some)
    }
}

/// Seals every key and password CenterSearch keeps with `to`, where
/// something else holds them; `opener` opens them.
pub(crate) fn move_keys(
    to: &KeyStore,
    opener: &KeyStore,
    data: &Path,
    secure: bool,
    settings: &mut SettingsFile,
) -> Result<(), String> {
    let images = Images::new(data, secure, to.clone());
    for path in images.sealed_files() {
        let Ok(sealed) = fs::read(&path) else {
            continue;
        };
        if let Some(sealed) = to.take_over(opener, &sealed)? {
            save_moved(&images, &path, &sealed)?;
        }
    }
    let mut now = settings.settings.sources.clone();
    let mut changed = false;
    for source in now.iter_mut().filter(|s| !s.password.is_empty()) {
        let Some(sealed) = unhex(&source.password) else {
            continue;
        };
        if let Some(sealed) = to.take_over(opener, &sealed)? {
            // Without a key store it is typed again.
            source.password = match is_sealed(&sealed) {
                true => hex(&sealed),
                false => String::new(),
            };
            changed = true;
        }
    }
    if changed {
        settings
            .change(|s| s.sources = now)
            .map_err(|e| format!("The settings could not be saved: {e}"))?;
    }
    Ok(())
}

/// Saves a key that was moved. The password is deleted instead where no key
/// store holds it, and typed again.
fn save_moved(images: &Images, path: &Path, sealed: &[u8]) -> Result<(), String> {
    let [_, _, password] = images.sealed_files();
    if path == password && !is_sealed(sealed) {
        return images.forget_password();
    }
    images
        .save_sealed(path, sealed)
        .map_err(|e| format!("The key could not be saved: {e}"))
}

/// How the settings keep what is sealed.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() || !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// Whether a key store holds what [`KeyStore::seal`] gave: without one it
/// is kept as it is, in a file only its owner reads.
pub(crate) fn is_sealed(sealed: &[u8]) -> bool {
    sealed.starts_with(ACCESS) || sys::is_sealed(sealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_access_service_sealed_is_not_taken_for_the_accounts_own() {
        let sealed = [ACCESS, b"x"].concat();
        assert!(is_sealed(&sealed));
        let why = KeyStore::default().unseal(&sealed).unwrap_err();
        assert!(why.contains("administrator rights"), "{why}");
    }

    #[test]
    fn what_is_kept_as_text_reads_back_the_same() {
        assert_eq!(hex(&[0, 0x1f, 0xff]), "001fff");
        assert_eq!(unhex("001fff"), Some(vec![0, 0x1f, 0xff]));
        for odd in ["0", "0g", "éé"] {
            assert_eq!(unhex(odd), None, "{odd}");
        }
    }

    /// Keys sealed by an access service, which is then taken away.
    #[cfg(target_os = "linux")]
    #[test]
    fn keys_move_to_the_accounts_own_store_before_a_removal() {
        use access::key::{OwnKey, new_key};
        use access::server::Server;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join("move-keys");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let name = std::env::temp_dir().join(format!("cs-move-{}", std::process::id()));
        let name = name.display().to_string();
        let listener = channel::Listener::bind(&name, channel::Callers::OwnAccount).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server = Server {
            system: "/".into(),
            allows: Box::new(|_| true),
            vault: Box::new(OwnKey::new(&*new_key().unwrap()).unwrap()),
            start: Box::new(|_| Ok(())),
            plugin: Box::new(|_, _, _| Ok(None)),
            stop: stop.clone(),
        };
        let running = std::thread::spawn(move || server.run(&listener));

        let access = Access::new(&name, channel::current_user().unwrap());
        let theirs = KeyStore::new(Some(Arc::new(access)));
        let file = dir.join(crate::images::KEY_FILE);
        fs::write(&file, theirs.seal(b"key").unwrap()).unwrap();
        let (mut settings, _) = SettingsFile::load(&dir.join("service.toml"));
        let own = KeyStore::default();
        move_keys(&own, &theirs, &dir, false, &mut settings).unwrap();
        let sealed = fs::read(&file).unwrap();
        assert_eq!(own.unseal(&sealed).unwrap()[..], *b"key");

        // And back, as after an installation with administrator rights.
        move_keys(&theirs, &theirs, &dir, false, &mut settings).unwrap();
        assert!(own.unseal(&fs::read(&file).unwrap()).is_err());
        drop(theirs);
        stop.store(true, Ordering::SeqCst);
        channel::Listener::wake(&name);
        running.join().unwrap().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_moved_password_is_not_kept_without_a_key_store() {
        let dir = test_folders::small().join("unit").join("service");
        let dir = dir.join("move-password");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let images = Images::new(&dir, false, KeyStore::default());
        let [key, _, pass] = images.sealed_files();
        for path in [&key, &pass] {
            save_moved(&images, path, b"Ssealed").unwrap();
            assert_eq!(fs::read(path).unwrap(), b"Ssealed");
        }
        for path in [&key, &pass] {
            save_moved(&images, path, b"Pplain").unwrap();
        }
        assert_eq!(fs::read(&key).unwrap(), b"Pplain");
        assert!(!pass.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_key_kept_as_it_is_counts_as_not_sealed() {
        assert!(!is_sealed(b"Pkey"));
        assert_eq!(KeyStore::default().unseal(b"Pkey").unwrap()[..], *b"key");
    }
}

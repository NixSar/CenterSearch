//! The requests about what plugins keep: its protection, and the work
//! on files.

use std::fs;
use std::path::Path;

use ai_runtime::queue::{KINDS, task_of};
use core_protocol::images::{MIN_PASSWORD, Protection};
use core_protocol::message::TrayRequest;
use media_db::{Cost, MediaDb, Secret};
use zeroize::Zeroizing;

use crate::Shared;
use crate::images::{LOCKED, NO_KEY_STORE, protection_name, protection_of, read_key_file};
use crate::settings::ImagesConf;

const NOT_CHOSEN: &str = "Set a password, a key file, or both.";
const WRONG_PASSWORD: &str = "Wrong password.";
const NO_PASSWORD: &str = "The stored text has no password.";
const WRONG_KEY_FILE: &str = "The key file set up now is not in its place, or was changed. Put the \
     original back, then try again.";
const NOT_OPENED: &str = "The stored text could not be opened. Try again.";

/// Changes the images part of the settings and saves it. Not saved, it
/// stays as it was.
fn change(shared: &Shared, change: impl FnOnce(&mut ImagesConf)) -> Result<(), String> {
    let mut s = shared.settings();
    if !s.is_writable() {
        return Err(s.not_writable());
    }
    let before = s.settings.images.clone();
    change(&mut s.settings.images);
    s.save().map_err(|e| {
        s.settings.images = before;
        format!("The setting could not be saved: {e}. Check the free space on its drive, then try again.")
    })
}

fn conf(shared: &Shared) -> ImagesConf {
    shared.settings().settings.images.clone()
}

/// One request about what plugins keep.
pub(crate) fn request(shared: &Shared, req: &TrayRequest) -> Result<(), String> {
    use TrayRequest as R;
    match req {
        R::RetryWork { .. } => retry(shared),
        R::DeleteImageData { .. } => delete_all(shared),
        R::SetImageProtection {
            kind,
            password,
            key_file,
            old_password,
            ..
        } => set_protection(shared, *kind, &password.0, key_file, &old_password.0),
        R::UnlockImages { password, .. } => unlock(shared, &password.0),
        R::LockImages { .. } => lock(shared),
        R::SetAskPassword { ask, password, .. } => set_ask(shared, *ask, &password.0),
        _ => Err("This is not a request about images.".into()),
    }
}

const CONVERTING: &str = "The stored text is being converted. Try again when that is done.";

fn opened(shared: &Shared) -> Result<std::sync::Arc<MediaDb>, String> {
    let mut st = shared.images.state();
    let db = shared.images.db(&mut st, shared);
    db.ok_or_else(|| why_not_opened(st.store_problem.clone()))
}

fn why_not_opened(problem: Option<String>) -> String {
    problem.unwrap_or_else(|| NOT_OPENED.to_owned())
}

fn unlocked(shared: &Shared) -> Result<std::sync::Arc<MediaDb>, String> {
    let db = opened(shared)?;
    if db.locked() {
        return Err(if db.to_convert() {
            CONVERTING.into()
        } else {
            format!("{LOCKED}. Unlock it in Settings > Plugins, then try again.")
        });
    }
    Ok(db)
}

fn retry(shared: &Shared) -> Result<(), String> {
    let db = unlocked(shared)?;
    let mut st = shared.images.state();
    match &mut st.queue {
        Some(queue) => queue.retry(),
        None => {
            for kind in KINDS {
                db.retry(task_of(kind)).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// "Delete everything read from images". While it is locked the key goes
/// too: the way on after a lost password or key file.
fn delete_all(shared: &Shared) -> Result<(), String> {
    let _one = shared.images.changing();
    let db = {
        let mut st = shared.images.state();
        let db = shared.images.db(&mut st, shared);
        st.queue = None;
        db.ok_or_else(|| why_not_opened(st.store_problem.clone()))
    };
    // Those go also when the present one cannot be opened.
    shared.images.delete_set_aside()?;
    let db = db?;
    let failed = |e: media_db::Error| {
        if e.is_store() {
            shared.images.state().store_failed(shared, &e.to_string());
        }
        e.to_string()
    };
    // In this order: a conversion may end in between.
    if db.to_convert() || !db.locked() {
        db.delete_all().map_err(failed)?;
        // A new file may be in its place.
        shared.images.secure_store(shared);
        shared.images.state().convert_anew();
        shared.images.want_pass();
        return Ok(());
    }
    db.reset().map_err(failed)?;
    shared.images.secure_store(shared);
    shared.images.state().convert_anew();
    shared.peers.forget_text_keys();
    let _ = fs::remove_file(shared.images.key_path());
    let _ = fs::remove_file(shared.images.next_path());
    let forgotten = shared.images.forget_password();
    change(shared, ImagesConf::clear_protection)?;
    forgotten
}

/// The secret a kind of protection wraps the key with: the password, the
/// key file or both. The key of this computer's key store always joins it.
fn secret_for(kind: Protection, password: &str, key_file: &str) -> Result<Secret, String> {
    let file = || -> Result<Zeroizing<Vec<u8>>, String> { read_key_file(key_file) };
    let bad = |e: std::io::Error| e.to_string();
    match kind {
        Protection::None => Err(NOT_CHOSEN.into()),
        Protection::Password => Ok(Secret::password(password)),
        Protection::KeyFile => Secret::key_file(&file()?).map_err(bad),
        Protection::Both => Secret::both(password, &file()?).map_err(bad),
    }
}

/// Unlocks the store, or only checks the secret while it is open already.
fn open_or_check(db: &MediaDb, secret: &Secret) -> media_db::Result<bool> {
    if db.locked() {
        db.unlock(secret)
    } else {
        db.check(secret)
    }
}

/// Whether the typed password, with the key file in its place, is the one
/// in use; a locked store is unlocked by it.
fn is_current(
    shared: &Shared,
    db: &MediaDb,
    now: &ImagesConf,
    password: &str,
) -> Result<bool, String> {
    let kind = protection_of(&now.protection);
    let secret = || secret_for(kind, password, &now.key_file);
    let images = &shared.images;
    images.guarded(|| images.with_store_keys(secret, |s| open_or_check(db, s)))
}

/// Whether this password and this key file, given by its hash, open what
/// plugins keep. Nothing is unlocked by asking.
pub(crate) fn opens(shared: &Shared, password: &str, key_file: Option<&[u8; 64]>) -> bool {
    let kind = protection_of(&conf(shared).protection);
    let password = kind.has_password().then_some(password);
    let key_file = key_file.filter(|_| kind.has_key_file());
    if kind == Protection::None
        || password.is_some_and(str::is_empty)
        || kind.has_key_file() != key_file.is_some()
    {
        return false;
    }
    let db = {
        let mut st = shared.images.state();
        shared.images.db(&mut st, shared)
    };
    let Some(db) = db else {
        return false;
    };
    let secret = || Secret::of_parts(password, key_file).ok_or_else(|| NOT_CHOSEN.to_owned());
    shared
        .images
        .opening_key(secret, |s| db.check(s))
        .is_ok_and(|key| key.is_some())
}

/// One step of a change made of several, and what takes it back.
type Step<'a> = (&'a dyn Fn() -> Result<(), String>, &'a dyn Fn());

/// Every step in order, or none: when one fails, those before it are taken
/// back, the last first.
fn all_or_none(steps: &[Step]) -> Result<(), String> {
    for (n, (go, _)) in steps.iter().enumerate() {
        if let Err(e) = go() {
            for (_, back) in steps[..n].iter().rev() {
                back();
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Saves the key only this computer unseals. It is on the disk before the
/// store is: a store without its key is lost.
fn save_key(shared: &Shared, path: &Path, sealed: &[u8]) -> Result<(), String> {
    shared
        .images
        .save_sealed(path, sealed)
        .map_err(|e| format!("The encryption key could not be saved: {e}. Try again."))
}

/// Keeps the password that opens the store from now on, or deletes the one
/// kept before. The store is open either way; without a kept password the
/// next start asks for it.
fn keep_or_forget(shared: &Shared, db: &MediaDb, kind: Protection, password: &str) {
    let images = &shared.images;
    let keeps = kind.has_password() && !conf(shared).ask_password;
    let kept = if keeps {
        images.keep_password(db, password)
    } else {
        Ok(())
    };
    if (!keeps || kept.is_err())
        && let Err(e) = images.forget_password()
    {
        shared.log.error(e);
    }
    if let Err(e) = kept {
        shared.log.warn(e);
    }
}

/// "Ask for the password every time the service starts".
fn set_ask(shared: &Shared, ask: bool, password: &str) -> Result<(), String> {
    let _one = shared.images.changing();
    let now = conf(shared);
    let kind = protection_of(&now.protection);
    if !kind.has_password() {
        return Err(NO_PASSWORD.into());
    }
    if ask {
        change(shared, |c| c.ask_password = true)?;
        return shared.images.forget_password().inspect_err(|_| {
            let _ = change(shared, |c| *c = now.clone());
        });
    }
    let db = opened(shared)?;
    if shared.images.state().plain_key {
        return Err(NO_KEY_STORE.into());
    }
    let locked = db.locked();
    if !is_current(shared, &db, &now, password)? {
        return Err(WRONG_PASSWORD.into());
    }
    if locked {
        shared.images.state().unlocked();
        shared.images.want_pass();
    }
    shared.images.keep_password(&db, password)?;
    change(shared, |c| c.ask_password = false).inspect_err(|_| {
        let _ = shared.images.forget_password();
    })?;
    Ok(())
}

fn set_protection(
    shared: &Shared,
    kind: Protection,
    password: &str,
    key_file: &str,
    old_password: &str,
) -> Result<(), String> {
    let _one = shared.images.changing();
    let db = opened(shared)?;
    let chosen = db.protection().map_err(|e| e.to_string())?;
    let now = conf(shared);
    if kind.has_password() && password.chars().count() < MIN_PASSWORD {
        return Err(format!(
            "A password needs at least {MIN_PASSWORD} characters."
        ));
    }
    let choose = || {
        change(shared, |c| {
            c.protection = protection_name(kind).to_owned();
            c.key_file = if kind.has_key_file() {
                key_file.to_owned()
            } else {
                String::new()
            };
        })
    };
    let choose_back = || {
        let _ = change(shared, |c| *c = now.clone());
    };
    if chosen.is_none() {
        // The store is changed last: until then nothing is locked, and
        // what an interruption leaves is cleared at the next start.
        let key = media_db::crypt::random_key().map_err(|e| e.to_string())?;
        let secret = secret_for(kind, password, key_file)?.with_store(key.clone());
        let sealed = shared.images.keys.seal(&*key)?;
        all_or_none(&[
            (
                &|| save_key(shared, &shared.images.key_path(), &sealed),
                &|| {
                    let _ = fs::remove_file(shared.images.key_path());
                },
            ),
            (&choose, &choose_back),
            (
                &|| db.init(&secret, Cost::STANDARD).map_err(|e| e.to_string()),
                &|| {},
            ),
        ])?;
        shared.images.state().plain_key = !crate::keystore::is_sealed(&sealed);
    } else {
        let images = &shared.images;
        // The new half of this computer: a copy of the store as it was does
        // not open with it, nor with the old password beside it.
        let key = media_db::crypt::random_key().map_err(|e| e.to_string())?;
        let secret = secret_for(kind, password, key_file)?.with_store(key.clone());
        // What is in use now has to be given, also while the store is open.
        // A change that did not finish may have left another key file in the
        // settings: then the one chosen now may be the old one.
        let old = protection_of(&now.protection);
        let opens = |file: &str| {
            images.with_store_keys(
                || secret_for(old, old_password, file),
                |s| open_or_check(&db, s),
            )
        };
        let either = || {
            let given = opens(&now.key_file);
            let chosen = old.has_key_file()
                && !key_file.is_empty()
                && given != Ok(true)
                && opens(key_file) == Ok(true);
            if chosen { Ok(true) } else { given }
        };
        let given = if old.has_password() {
            images.guarded(either)?
        } else {
            either()?
        };
        if !given {
            let why = match old {
                Protection::KeyFile => WRONG_KEY_FILE,
                _ => WRONG_PASSWORD,
            };
            return Err(why.into());
        }
        // Its key is wrapped anew only once it is open.
        if db.to_convert() {
            return Err(CONVERTING.into());
        }
        if images.next_path().exists() {
            return Err("An earlier change could not be finished. Restart the computer.".into());
        }
        let sealed = shared.images.keys.seal(&*key)?;
        all_or_none(&[
            // It stays when a later step fails: the next unlocking tells
            // which of the two keys the store has.
            (&|| save_key(shared, &images.next_path(), &sealed), &|| {}),
            (&choose, &choose_back),
            (
                &|| {
                    db.rewrap(&secret, Cost::STANDARD)
                        .map_err(|e| e.to_string())
                },
                &|| {},
            ),
        ])?;
        // Not renamed, it is found at the next unlocking.
        if let Err(e) = fs::rename(images.next_path(), images.key_path()) {
            shared
                .log
                .warn(format!("the new encryption key keeps its first name: {e}"));
        }
        images.state().plain_key = !crate::keystore::is_sealed(&sealed);
    }
    keep_or_forget(shared, &db, kind, password);
    shared.images.protected(shared);
    shared.peers.forget_text_keys();
    shared.images.want_pass();
    Ok(())
}

fn unlock(shared: &Shared, password: &str) -> Result<(), String> {
    let _one = shared.images.changing();
    let now = conf(shared);
    let kind = protection_of(&now.protection);
    if !kind.has_password() {
        return Err(NO_PASSWORD.into());
    }
    let db = opened(shared)?;
    if db.to_convert() || !db.locked() {
        return Ok(());
    }
    if !is_current(shared, &db, &now, password)? {
        return Err(WRONG_PASSWORD.into());
    }
    keep_or_forget(shared, &db, kind, password);
    shared.images.state().unlocked();
    shared.images.want_pass();
    Ok(())
}

fn lock(shared: &Shared) -> Result<(), String> {
    // After a request that unlocks: it does not undo this one.
    let _one = shared.images.changing();
    if !protection_of(&conf(shared).protection).has_password() {
        return Err(NO_PASSWORD.into());
    }
    shared.images.state().lock();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn a_step_that_fails_takes_back_those_before_it() {
        let run = |fails: usize| {
            let done = RefCell::new(Vec::new());
            let go = |n: usize| {
                if n == fails {
                    return Err(format!("{n} failed"));
                }
                done.borrow_mut().push(n);
                Ok(())
            };
            let back = |n: usize| assert_eq!(done.borrow_mut().pop(), Some(n));
            let result = all_or_none(&[
                (&|| go(0), &|| back(0)),
                (&|| go(1), &|| back(1)),
                (&|| go(2), &|| back(2)),
            ]);
            (result, done.into_inner())
        };
        for fails in 0..3 {
            assert_eq!(run(fails), (Err(format!("{fails} failed")), Vec::new()));
        }
        assert_eq!(run(3), (Ok(()), vec![0, 1, 2]));
    }
}

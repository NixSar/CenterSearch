//! Settings > Plugins: the texts of a plugin's row, and the protection of
//! what plugins keep.

use core_protocol::images::{Password, Protection};
use core_protocol::message::{PluginState, PluginStatus, RequestId, TrayRequest};
use zeroize::Zeroizing;

use super::Model;
use crate::appearance::State;

impl Model {
    /// Sends one request of the segment.
    fn images_ask(&mut self, make: impl FnOnce(RequestId) -> TrayRequest) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(make(id));
    }

    /// "Retry failed files".
    pub fn retry_work(&mut self) {
        self.images_ask(|id| TrayRequest::RetryWork { id });
    }

    /// "Delete stored text…".
    pub fn delete_image_data(&mut self) {
        self.images_ask(|id| TrayRequest::DeleteImageData { id });
    }

    pub fn set_image_protection(
        &mut self,
        kind: Protection,
        password: &str,
        key_file: &str,
        old_password: &str,
    ) {
        let password = Password(password.to_owned());
        let old_password = Password(old_password.to_owned());
        let key_file = key_file.to_owned();
        self.images_ask(|id| TrayRequest::SetImageProtection {
            id,
            kind,
            password,
            key_file,
            old_password,
        });
    }

    /// "Unlock…".
    pub fn unlock_images(&mut self, password: &str) {
        let password = Password(password.to_owned());
        self.images_ask(|id| TrayRequest::UnlockImages { id, password });
    }

    /// "Ask for the password every time the service starts"; turned off, the
    /// password is kept.
    pub fn set_ask_password(&mut self, ask: bool, password: &str) {
        let password = Password(password.to_owned());
        self.images_ask(|id| TrayRequest::SetAskPassword { id, ask, password });
    }

    /// What the search window says while the stored text is locked.
    pub fn lock_alert(&self) -> Option<LockAlert<'_>> {
        let images = &self.status.as_ref()?.images;
        if !images.locked
            || images.protection == Protection::None
            || images.locked_at == self.alert_hidden
        {
            return None;
        }
        Some(if !images.problem.is_empty() {
            LockAlert::Problem(&images.problem)
        } else if images.protection.has_password() {
            LockAlert::Password {
                refused: self.unlock_refused.as_deref(),
                waits: self.unlock_asked.is_some(),
            }
        } else {
            // The key file is being read.
            return None;
        })
    }

    /// "Unlock" of the alert: a refusal is shown there.
    pub fn unlock_from_alert(&mut self, password: &str) {
        self.unlock_images(password);
        self.unlock_asked = Some(self.next_id);
        self.unlock_refused = None;
    }

    /// "Not now": the alert is hidden until the text is locked again.
    pub fn hide_lock_alert(&mut self) {
        if let Some(status) = &self.status {
            self.alert_hidden = status.images.locked_at;
        }
        self.unlock_refused = None;
    }

    /// The lock the alert is hidden for, kept in the window's file.
    pub fn alert_hidden(&self) -> u64 {
        self.alert_hidden
    }

    pub fn set_alert_hidden(&mut self, locked_at: u64) {
        self.alert_hidden = locked_at;
    }

    /// "Lock now".
    pub fn lock_images(&mut self) {
        self.images_ask(|id| TrayRequest::LockImages { id });
    }
}

/// The alert under the search box while the stored text is locked.
#[derive(Debug, PartialEq, Eq)]
pub enum LockAlert<'a> {
    /// The password is asked for.
    Password {
        refused: Option<&'a str>,
        /// One was sent and has no answer yet.
        waits: bool,
    },
    /// No password helps: this has to be put right first.
    Problem(&'a str),
}

pub const TEXT_LOCKED: &str = "Text in files is locked, so only file names are searched.";

/// The kind "Password and/or key file" stands for with these two ticked.
pub fn protection_kind(password: bool, key_file: bool) -> Protection {
    match (password, key_file) {
        (true, true) => Protection::Both,
        (true, false) => Protection::Password,
        (false, true) => Protection::KeyFile,
        (false, false) => Protection::None,
    }
}

/// Words so many passwords are made of that they count as one character.
const COMMON: [&str; 10] = [
    "password", "qwertz", "qwerty", "asdfgh", "admin", "welcome", "letmein", "iloveyou", "dragon",
    "monkey",
];

/// How hard a password is to guess, in one word. A character that repeats
/// the one before it or goes on from it (`111`, `abc`) counts for nothing.
pub fn password_strength(password: &str) -> &'static str {
    let mut text = Zeroizing::new(password.to_lowercase());
    for word in COMMON {
        if text.contains(word) {
            text = Zeroizing::new(text.replace(word, "a"));
        }
    }
    let mut before = None;
    let mut count = 0u32;
    for c in text.chars() {
        let n = c as u32;
        if before.is_none_or(|b: u32| n.abs_diff(b) > 1) {
            count += 1;
        }
        before = Some(n);
    }
    let has = |test: fn(char) -> bool| password.chars().any(test);
    let kinds = [
        (has(|c| c.is_ascii_lowercase()), 26),
        (has(|c| c.is_ascii_uppercase()), 26),
        (has(|c| c.is_ascii_digit()), 10),
        (has(|c| c.is_ascii() && !c.is_ascii_alphanumeric()), 33),
        (has(|c| !c.is_ascii()), 40),
    ];
    let pool: u32 = kinds.iter().filter(|(there, _)| *there).map(|k| k.1).sum();
    let bits = f64::from(count) * f64::from(pool.max(1)).log2();
    match bits {
        ..45.0 => "Weak",
        ..65.0 => "Fair",
        ..90.0 => "Good",
        _ => "Strong",
    }
}

/// What the stored text is encrypted with.
pub fn protection_text(kind: Protection) -> &'static str {
    match kind {
        Protection::None => "Not set up",
        Protection::Password => "Password",
        Protection::KeyFile => "Key file",
        Protection::Both => "Password and key file",
    }
}

/// The status of a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLine {
    pub state: State,
    pub text: String,
}

/// What a plugin is doing, or why it is disabled. `None`: the user has it
/// disabled.
pub fn plugin_line(plugin: &PluginStatus) -> Option<PluginLine> {
    let line = |state, text: String| Some(PluginLine { state, text });
    if !plugin.on {
        return match &*plugin.reason {
            "" => None,
            // Something to do first; nothing failed.
            why if why.contains("encryption") => line(State::Warning, why.to_owned()),
            why => line(State::Error, format!("Disabled: {why}")),
        };
    }
    let activity = &plugin.activity;
    if activity.is_empty() {
        return line(State::Fine, "Enabled".into());
    }
    let waits = plugin.state == PluginState::Restarting || activity.starts_with("Waiting: ");
    let state = if waits { State::Warning } else { State::Fine };
    line(state, activity.replace('\n', ". "))
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;

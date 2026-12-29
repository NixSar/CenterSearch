use core_protocol::images::{ImagesStatus, Protection};
use core_protocol::message::{
    NetworkAccess, PluginKind, PluginStatus, ServiceReply, Status, TrayRequest,
};

use super::*;
use crate::link::Event;
use crate::model::Model;

fn plugin(on: bool) -> PluginStatus {
    PluginStatus {
        folder: "ocr".into(),
        file: "ocr.csplugin".into(),
        name: "OCR".into(),
        version: "0.1.0".into(),
        kind: PluginKind::Worker,
        description: String::new(),
        network: NetworkAccess::None,
        network_enforced: true,
        on,
        state: if on {
            PluginState::Running
        } else {
            PluginState::Off
        },
        reason: String::new(),
        activity: String::new(),
        settings: Vec::new(),
    }
}

fn with_plugin(plugin: PluginStatus) -> Model {
    let mut m = Model::new();
    m.on_event(Event::Connected);
    m.on_event(Event::Reply(ServiceReply::Status(Status {
        id: 0,
        version: "0".into(),
        index_folder: String::new(),
        settings_folder: String::new(),
        administrator_rights: false,
        logs_folder: String::new(),
        sources: Vec::new(),
        fixed_drives: false,
        add_new_fixed_drives: false,
        first_start_answered: true,
        plugins: vec![plugin],
        peers: Default::default(),
        images: ImagesStatus::default(),
        index_bytes: 0,
        space: None,
        keeps_sign_in: false,
    })));
    m.take_outbox();
    m
}

#[test]
fn a_plugin_is_enabled_or_disabled_and_a_disabled_one_says_why() {
    let is = |p: &PluginStatus, state, text: &str| {
        let status = plugin_line(p).unwrap();
        assert_eq!((status.state, &*status.text), (state, text));
    };
    let mut p = plugin(true);
    p.activity = "Indexing: 1,240 of 52,000 files, 15 a second, 12 failed".into();
    is(
        &p,
        State::Fine,
        "Indexing: 1,240 of 52,000 files, 15 a second, 12 failed",
    );
    p.activity = "Waiting: drives are still being indexed".into();
    is(
        &p,
        State::Warning,
        "Waiting: drives are still being indexed",
    );
    p.activity = "Done: 9 files".into();
    is(&p, State::Fine, "Done: 9 files");
    p.activity = "Waiting: Stored text is locked, or so".into();
    is(&p, State::Warning, "Waiting: Stored text is locked, or so");
    p.activity.clear();
    is(&p, State::Fine, "Enabled");
    p.activity = "Could not start, trying again: No.".into();
    p.state = PluginState::Restarting;
    is(&p, State::Warning, "Could not start, trying again: No.");
    let mut p = plugin(false);
    assert_eq!(plugin_line(&p), None, "the empty box says it");
    p.reason = "pdfium.dll is missing from the plugin file.".into();
    is(
        &p,
        State::Error,
        "Disabled: pdfium.dll is missing from the plugin file.",
    );
    p.reason = "Set up encryption first.".into();
    is(&p, State::Warning, "Set up encryption first.");
}

#[test]
fn retry_and_delete_send_their_requests() {
    let mut m = with_plugin(plugin(true));
    m.retry_work();
    m.delete_image_data();
    let sent = m.take_outbox();
    assert!(matches!(sent[0], TrayRequest::RetryWork { .. }));
    assert!(matches!(sent[1], TrayRequest::DeleteImageData { .. }));
    assert_eq!(sent.len(), 2);
}

#[test]
fn protection_sends_what_was_typed_and_a_new_action_clears_the_message() {
    let mut m = with_plugin(plugin(true));
    m.message = Some("That password did not open it.".into());
    m.set_image_protection(Protection::Both, "secret", "/keys/k.bin", "old");
    assert!(m.message.is_none());
    m.unlock_images("secret");
    m.lock_images();
    let sent = m.take_outbox();
    assert!(matches!(
        &sent[0],
        TrayRequest::SetImageProtection { kind: Protection::Both, password, key_file, old_password, .. }
            if password.0 == "secret" && key_file == "/keys/k.bin" && old_password.0 == "old"
    ));
    assert!(
        matches!(&sent[1], TrayRequest::UnlockImages { password, .. } if password.0 == "secret")
    );
    assert!(matches!(sent[2], TrayRequest::LockImages { .. }));
    assert_eq!(sent.len(), 3);
}

#[test]
fn the_ticks_name_the_kind_of_protection() {
    assert_eq!(protection_kind(true, false), Protection::Password);
    assert_eq!(protection_kind(false, true), Protection::KeyFile);
    assert_eq!(protection_kind(true, true), Protection::Both);
    assert_eq!(protection_kind(false, false), Protection::None);
    assert_eq!(protection_text(Protection::None), "Not set up");
    assert_eq!(protection_text(Protection::Password), "Password");
    assert_eq!(protection_text(Protection::KeyFile), "Key file");
    assert_eq!(protection_text(Protection::Both), "Password and key file");
}

fn images_are(m: &mut Model, images: ImagesStatus) {
    let mut status = m.status.clone().unwrap();
    status.images = images;
    m.on_event(Event::Reply(ServiceReply::Status(status)));
}

fn locked(locked_at: u64) -> ImagesStatus {
    ImagesStatus {
        protection: Protection::Password,
        locked: true,
        locked_at,
        ..ImagesStatus::default()
    }
}

const ASKS: Option<LockAlert<'_>> = Some(LockAlert::Password {
    refused: None,
    waits: false,
});

#[test]
fn the_alert_shows_while_the_text_is_locked_and_not_without_encryption() {
    let mut m = with_plugin(plugin(false));
    assert_eq!(m.lock_alert(), None);
    images_are(&mut m, locked(5));
    assert_eq!(m.lock_alert(), ASKS);
    let mut none = locked(5);
    none.protection = Protection::None;
    images_are(&mut m, none);
    assert_eq!(m.lock_alert(), None);
    // What is wrong with the key file, also with a password beside it.
    for protection in [Protection::KeyFile, Protection::Both] {
        let mut missing = locked(5);
        missing.protection = protection;
        missing.problem = "The key file is not there.".into();
        images_are(&mut m, missing);
        assert_eq!(
            m.lock_alert(),
            Some(LockAlert::Problem("The key file is not there."))
        );
    }
    images_are(&mut m, ImagesStatus::default());
    assert_eq!(m.lock_alert(), None);
}

#[test]
fn not_now_hides_the_alert_until_the_text_is_locked_again() {
    let mut m = with_plugin(plugin(true));
    images_are(&mut m, locked(5));
    m.hide_lock_alert();
    assert_eq!(m.lock_alert(), None);
    images_are(&mut m, locked(5));
    assert_eq!(m.lock_alert(), None);
    // The window is started again, the lock is the same.
    let mut again = with_plugin(plugin(true));
    again.set_alert_hidden(m.alert_hidden());
    images_are(&mut again, locked(5));
    assert_eq!(again.lock_alert(), None);
    images_are(&mut m, locked(6));
    assert_eq!(m.lock_alert(), ASKS);
}

#[test]
fn a_refused_password_is_told_in_the_alert_only() {
    let mut m = with_plugin(plugin(true));
    images_are(&mut m, locked(5));
    m.take_outbox();
    m.unlock_from_alert("wrong");
    let sent = m.take_outbox();
    let [TrayRequest::UnlockImages { id, password }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(password.0, "wrong");
    let is = |refused, waits| Some(LockAlert::Password { refused, waits });
    assert_eq!(m.lock_alert(), is(None, true));
    m.on_event(Event::Reply(ServiceReply::Refused {
        id: *id,
        message: "Wrong password.".into(),
    }));
    assert_eq!(m.lock_alert(), is(Some("Wrong password."), false));
    assert_eq!(m.message, None);
    // Unlocked another way and locked again: nothing was refused yet.
    images_are(&mut m, ImagesStatus::default());
    images_are(&mut m, locked(6));
    assert_eq!(m.lock_alert(), ASKS);
    // The next try clears it; a lost connection leaves none waiting.
    m.unlock_from_alert("right");
    assert_eq!(m.lock_alert(), is(None, true));
    m.on_event(Event::Connected);
    assert_eq!(m.lock_alert(), ASKS);
}

#[test]
fn the_search_shown_runs_again_when_the_text_is_unlocked_or_locked() {
    let mut m = with_plugin(plugin(true));
    images_are(&mut m, locked(5));
    let queries = |m: &mut Model| -> Vec<u64> {
        let sent = m.take_outbox().into_iter();
        sent.filter_map(|r| match r {
            TrayRequest::Query(q) => Some(q.id),
            _ => None,
        })
        .collect()
    };
    m.search("invoice");
    for images in [ImagesStatus::default(), locked(6)] {
        let query = queries(&mut m)[0];
        m.on_event(Event::Reply(ServiceReply::AllDone { query }));
        assert!(queries(&mut m).is_empty());
        images_are(&mut m, images.clone());
        let again = queries(&mut m);
        assert_eq!(again.len(), 1);
        m.on_event(Event::Reply(ServiceReply::AllDone { query: again[0] }));
        images_are(&mut m, images);
        assert!(queries(&mut m).is_empty(), "once");
        m.search("invoice");
    }
}

#[test]
fn asking_at_every_start_is_sent_with_the_password_only_when_turned_off() {
    let mut m = with_plugin(plugin(true));
    m.set_ask_password(true, "");
    m.set_ask_password(false, "secret");
    let sent = m.take_outbox();
    assert!(
        matches!(&sent[0], TrayRequest::SetAskPassword { ask: true, password, .. }
        if password.0.is_empty())
    );
    assert!(
        matches!(&sent[1], TrayRequest::SetAskPassword { ask: false, password, .. }
        if password.0 == "secret")
    );
}

#[test]
fn the_strength_of_a_password_is_told_in_a_word() {
    for (password, strength) in [
        ("", "Weak"),
        ("aaaaaaaaaaaaaaaaaaaa", "Weak"),
        ("1234567890", "Weak"),
        ("Password123", "Weak"),
        ("zorblin7", "Weak"),
        ("zorblin7Quexa", "Good"),
        ("t7Rk2!pzQ", "Fair"),
        ("blue horses eat dried grass", "Strong"),
    ] {
        assert_eq!(password_strength(password), strength, "{password}");
    }
}

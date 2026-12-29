use serde::Serialize;
use serde::de::DeserializeOwned;

use super::*;
use crate::frame::{LEN_PREFIX, decode_payload, encode};
use crate::message::{
    MAX_EXCLUDED, MAX_LABEL, MAX_PATH, MAX_PLUGINS, ServiceToWorker, TrayRequest, WorkerTask,
    WorkerToService,
};
use crate::validate::Validate;

fn round<T>(msg: T)
where
    T: Serialize + DeserializeOwned + Validate + PartialEq + std::fmt::Debug,
{
    let frame = encode(&msg).unwrap();
    let back: T = decode_payload(&frame[LEN_PREFIX..]).unwrap();
    assert_eq!(back, msg);
}

/// Refused on arrival, or too large to send.
fn refused<T: Serialize + DeserializeOwned + Validate>(msg: T) {
    if let Ok(frame) = encode(&msg) {
        assert!(decode_payload::<T>(&frame[LEN_PREFIX..]).is_err());
    }
}

fn status() -> ImagesStatus {
    ImagesStatus {
        on: true,
        protection: Protection::Both,
        locked: true,
        locked_at: 1_700_000_000_000,
        problem: "The key file is not there.".into(),
        ask_password: true,
        can_keep_password: true,
        key_file: "/keys/images.key".into(),
        images: 20,
        stored_bytes: 38 << 20,
        stored_any: true,
        work: vec![WorkStatus {
            task: WorkKind::Ocr,
            waiting: 1,
            done: 17,
            failed: 1,
            cut: 1,
            skipped: 1,
            no_access: 284,
            online_only: 228,
            per_minute: 12.5,
            worker: "test-worker".into(),
        }],
        notices: vec!["What plugins keep is locked".into()],
    }
}

fn exclude(folders: Vec<String>) -> TrayRequest {
    TrayRequest::SetExcluded {
        id: 1,
        volume: 2,
        folders,
    }
}

fn exclude_from(plugins: Vec<String>) -> TrayRequest {
    TrayRequest::SetWithoutPlugins {
        id: 1,
        volume: 2,
        plugins,
    }
}

#[test]
fn every_new_tray_request_goes_there_and_back() {
    round(exclude(Vec::new()));
    // As many as a source can have, with long paths.
    round(exclude(vec!["x".repeat(4000); MAX_EXCLUDED]));
    round(exclude_from(vec!["ocr".into(), "documents".into()]));
    round(TrayRequest::RetryWork { id: 8 });
    round(TrayRequest::DeleteImageData { id: 9 });
    round(TrayRequest::SetImageProtection {
        id: 10,
        kind: Protection::Both,
        password: Password("new".into()),
        key_file: "/keys/images.key".into(),
        old_password: Password("old".into()),
    });
    round(TrayRequest::UnlockImages {
        id: 11,
        password: Password("pw".into()),
    });
    round(TrayRequest::LockImages { id: 12 });
    round(TrayRequest::SetAskPassword {
        id: 13,
        ask: true,
        password: Password::default(),
    });
    round(TrayRequest::SetAskPassword {
        id: 14,
        ask: false,
        password: Password("pw".into()),
    });
}

#[test]
fn tray_requests_over_their_limits_are_refused() {
    refused(exclude(vec!["x".into(); MAX_EXCLUDED + 1]));
    refused(exclude(vec![String::new()]));
    refused(exclude(vec!["x".repeat(MAX_PATH + 1)]));
    refused(exclude_from(vec!["x".into(); MAX_PLUGINS + 1]));
    refused(exclude_from(vec![String::new()]));
    refused(exclude_from(vec!["x".repeat(MAX_LABEL + 1)]));
    refused(TrayRequest::UnlockImages {
        id: 1,
        password: Password("x".repeat(MAX_PASSWORD + 1)),
    });
    // Asking needs no password, keeping it does.
    for (ask, password) in [(true, "pw"), (false, "")] {
        refused(TrayRequest::SetAskPassword {
            id: 1,
            ask,
            password: Password(password.into()),
        });
    }
    refused(TrayRequest::SetImageProtection {
        id: 1,
        kind: Protection::None,
        password: Password(String::new()),
        key_file: String::new(),
        old_password: Password(String::new()),
    });
    refused(TrayRequest::SetImageProtection {
        id: 1,
        kind: Protection::Password,
        password: Password(String::new()),
        key_file: String::new(),
        old_password: Password(String::new()),
    });
    refused(TrayRequest::SetImageProtection {
        id: 1,
        kind: Protection::KeyFile,
        password: Password(String::new()),
        key_file: String::new(),
        old_password: Password(String::new()),
    });
}

#[test]
fn a_password_is_not_shown_when_a_request_is_printed() {
    let request = TrayRequest::UnlockImages {
        id: 1,
        password: Password("hunter2".into()),
    };
    assert!(!format!("{request:?}").contains("hunter2"));
}

#[test]
fn the_images_status_goes_there_and_back_and_is_checked() {
    round(status());
    round(ImagesStatus::default());
    let mut s = status();
    s.work[0].per_minute = f32::NAN;
    refused(s);
    let mut s = status();
    s.work[0].worker = "x".repeat(MAX_LABEL + 1);
    refused(s);
    let mut s = status();
    s.notices = vec![String::new(); MAX_IMAGE_NOTICES + 1];
    refused(s);
}

#[test]
fn a_task_names_an_open_file_and_never_a_path() {
    round(ServiceToWorker::Task(WorkerTask::Ocr {
        id: 1,
        image: 2,
        file: 3,
        extension: "png".into(),
    }));
    round(ServiceToWorker::Task(WorkerTask::Tag {
        id: 1,
        image: 2,
        file: 3,
        extension: "jpeg".into(),
        categories: vec!["cat".into()],
    }));
    for extension in ["exe", "PNG", "", "../png"] {
        refused(ServiceToWorker::Task(WorkerTask::Ocr {
            id: 1,
            image: 2,
            file: 3,
            extension: extension.into(),
        }));
    }
}

#[test]
fn model_and_hardware_messages_go_there_and_back_and_are_checked() {
    round(ServiceToWorker::LoadModel {
        id: 1,
        task: WorkKind::Ocr,
        path: "/models/reader.gguf".into(),
    });
    refused(ServiceToWorker::LoadModel {
        id: 1,
        task: WorkKind::Ocr,
        path: String::new(),
    });
    round(WorkerToService::Progress);
    round(TrayRequest::SetIgnoreList {
        id: 1,
        volume: 2,
        on: true,
    });
    round(WorkerToService::ModelLoaded { id: 1 });
    round(WorkerToService::ModelRefused {
        id: 1,
        reason: "not a model".into(),
    });
    round(WorkerToService::GivenBack {
        id: 1,
        reason: "the GPU failed".into(),
    });
    round(WorkerToService::Hardware(Hardware {
        name: "Test card".into(),
        memory_mb: 8192,
        device: "GPU".into(),
    }));
    refused(WorkerToService::Hardware(Hardware {
        name: "x".repeat(MAX_LABEL + 1),
        memory_mb: 1,
        device: String::new(),
    }));
}

#[test]
fn work_kinds_and_extensions_have_their_names() {
    assert_eq!(WorkKind::parse("ocr"), Some(WorkKind::Ocr));
    assert_eq!(WorkKind::parse("tag"), Some(WorkKind::Tag));
    assert_eq!(WorkKind::parse("faces"), Some(WorkKind::Faces));
    assert_eq!(WorkKind::parse("OCR"), None);
    for kind in WorkKind::ALL {
        assert_eq!(WorkKind::parse(kind.name()), Some(kind));
    }
    assert_eq!(IMAGE_EXTENSIONS.len(), 22);
    for kind in [
        "avif", "heic", "heif", "pdf", "arw", "cr2", "cr3", "nef", "dng", "raf",
    ] {
        assert!(IMAGE_EXTENSIONS.contains(&kind), "{kind}");
    }
    assert!(model_file_ok("reader-v2.gguf"));
    assert!(!model_file_ok(".hidden"));
    assert!(!model_file_ok("a/b"));
    assert!(!model_file_ok("a\\b"));
    assert!(!model_file_ok(""));
}

#[test]
fn endings_are_read_as_a_person_types_them() {
    assert_eq!(
        endings_of(" log, .rs;*.PY  *.log\n.c++ "),
        ["log", "rs", "py", "c++"]
    );
    assert_eq!(endings_of("tar.gz a/b * . ,"), Vec::<String>::new());
}

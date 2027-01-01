//! core-protocol: messages, framing, handshake, peer checks and the
//! slow-worker flag, checked from outside the crate.

use std::fmt::Debug;
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::*;
use core_protocol::frame::{self, FrameDecoder, LEN_PREFIX, MAX_FRAME_LEN};
use core_protocol::handshake::*;
use core_protocol::health::*;
use core_protocol::images::Password;
use core_protocol::message::*;
use core_protocol::peer::*;
use core_protocol::sounds::{MAX_TAG, MusicFacts};
use core_protocol::{ProtocolError, Validate};
use serde::Serialize;
use serde::de::DeserializeOwned;

fn round_trip<T>(msg: &T)
where
    T: Serialize + DeserializeOwned + Validate + PartialEq + Debug,
{
    let bytes = frame::encode(msg).unwrap();
    let mut r: &[u8] = &bytes;
    let back: T = frame::read_frame(&mut r).unwrap();
    assert_eq!(&back, msg);
    assert!(r.is_empty());

    let mut d = FrameDecoder::<T>::new();
    d.push(&bytes).unwrap();
    assert_eq!(d.next_message().unwrap().as_ref(), Some(msg));
}

#[test]
fn every_message_type_round_trips() {
    round_trip(&Hello::new(Role::Tray, "Tray app"));
    round_trip(&HelloReply::Accepted);
    round_trip(&HelloReply::Refused(Refusal::BuildMismatch {
        expected: "1".into(),
        got: "2".into(),
    }));
    round_trip(&HelloReply::Refused(Refusal::WrongRole {
        expected: Role::Tray,
        got: Role::Worker,
    }));
    round_trip(&HelloReply::Refused(Refusal::ProtocolMismatch {
        expected: 1,
        got: 2,
    }));
    round_trip(&HelloReply::Refused(Refusal::PeerNotAllowed));

    round_trip(&sample_query());
    round_trip(&TrayRequest::MoreRows {
        query: 812,
        rows: RowRange {
            start: 60,
            end: 120,
        },
    });
    round_trip(&TrayRequest::Cancel { query: 812 });
    round_trip(&TrayRequest::Query(Query {
        id: 1,
        text: String::new(),
        filters: vec![
            Filter::Source(SourceKind::Network),
            Filter::Category("pets".into()),
            Filter::ModifiedFrom(Timestamp(0)),
            Filter::ModifiedUntil(Timestamp(-5)),
            Filter::SizeAtMost(u64::MAX),
        ],
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Relevance,
            descending: false,
        },
        rows: RowRange { start: 0, end: 0 },
        include_offline: false,
    }));

    round_trip(&sample_results());
    round_trip(&ServiceReply::SourceDone {
        query: 812,
        source: Source::Network {
            share: "NAS".into(),
        },
    });
    round_trip(&ServiceReply::SourceDone {
        query: 812,
        source: Source::Peer {
            machine: "laptop".into(),
        },
    });
    round_trip(&ServiceReply::SourceDone {
        query: 812,
        source: Source::Plugin {
            name: "mail".into(),
        },
    });
    round_trip(&ServiceReply::AllDone { query: 812 });
    // Added in protocol version 2.
    round_trip(&TrayRequest::Status { id: 1 });
    round_trip(&TrayRequest::Rescan { id: 2, volume: 3 });
    round_trip(&TrayRequest::Forget { id: 2, volume: 3 });
    round_trip(&TrayRequest::KeepDrive { id: 2, volume: 3 });
    round_trip(&TrayRequest::SetForgetAfter {
        id: 2,
        volume: 3,
        days: None,
    });
    round_trip(&TrayRequest::SetForgetAfter {
        id: 2,
        volume: 3,
        days: Some(30),
    });
    round_trip(&TrayRequest::SetExcluded {
        id: 4,
        volume: 3,
        folders: vec![r"Windows\WinSxS".into()],
    });
    round_trip(&TrayRequest::SetWithoutPlugins {
        id: 4,
        volume: 3,
        plugins: vec!["ocr".into()],
    });
    round_trip(&TrayRequest::Query(Query {
        id: 5,
        text: "x".into(),
        filters: vec![Filter::NoHidden],
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Attributes,
            descending: false,
        },
        rows: RowRange { start: 0, end: 1 },
        // Added in protocol version 9.
        include_offline: true,
    }));
    round_trip(&ServiceReply::QueryError {
        query: 5,
        word: "size:lots".into(),
        message: "a size is a number with a unit, such as 10mb".into(),
    });
    round_trip(&ServiceReply::Done { id: 2 });
    round_trip(&ServiceReply::Refused {
        id: 2,
        message: "no such drive".into(),
    });
    round_trip(&ServiceReply::Notice(Notice::DriveForgetSoon {
        volume: 3,
        label: "USB".into(),
        days: 7,
    }));
    round_trip(&ServiceReply::Status(Status {
        id: 1,
        version: "0.1.0".into(),
        index_folder: r"C:\data\CenterSearch".into(),
        settings_folder: r"C:\data\CenterSearch".into(),
        administrator_rights: true,
        logs_folder: r"C:\data\CenterSearch\logs".into(),
        sources: vec![SourceStatus {
            volume: 1,
            label: "Data".into(),
            root: r"E:\".into(),
            kind: "NTFS".into(),
            state: SourceState::Offline {
                last_seen: Timestamp(1_796_000_000),
            },
            entries: 12,
            memory_bytes: 4096,
            skipped: 0,
            unwatched: 3,
            forget_after_days: Some(90),
            folder: false,
            by_switch: true,
            ignore_list: Some(true),
            found: 0,
            network: true,
            owner: "tester".into(),
            rescan_minutes: 15,
            waiting_for_owner: true,
            sign_in_needed: true,
            replaces: vec![2, 7],
            folders_top: r"E:\".into(),
            excluded: vec![r"Work\old".into()],
            without_plugins: vec!["ocr".into()],
        }],
        fixed_drives: true,
        add_new_fixed_drives: false,
        first_start_answered: true,
        plugins: vec![sample_plugin_status()],
        peers: PeersStatus::default(),
        images: Default::default(),
        index_bytes: 412 << 20,
        space: Some(core_protocol::message::Space { free: 7, needed: 3 }),
        keeps_sign_in: true,
    }));
    round_trip(&TrayRequest::AddDrive {
        id: 6,
        root: r"E:\".into(),
    });
    round_trip(&TrayRequest::AddFolder {
        id: 7,
        path: r"E:\Photos".into(),
    });
    round_trip(&TrayRequest::RemoveSource { id: 8, volume: 2 });
    round_trip(&TrayRequest::SetIndexing {
        id: 9,
        fixed_drives: true,
        add_new_fixed_drives: false,
    });
    round_trip(&TrayRequest::StopService { id: 10 });
    round_trip(&TrayRequest::AddNetworkFolder {
        id: 11,
        path: r"\\nas\photos".into(),
        sign_in: None,
    });
    round_trip(&TrayRequest::SetRescanMinutes {
        id: 12,
        volume: 4,
        minutes: 30,
    });
    round_trip(&ServiceReply::Notice(Notice::WorkerSlow {
        worker: "OCR worker".into(),
        now_per_min: 12.0,
        normal_per_min: Some(40.0),
    }));
    round_trip(&ServiceReply::Notice(Notice::WorkerRecovered {
        worker: "OCR worker".into(),
    }));
    round_trip(&ServiceReply::Notice(Notice::WorkerDisabled {
        worker: "OCR worker".into(),
        reason: "crashed 3 times".into(),
    }));
    round_trip(&ServiceReply::Notice(Notice::PartRefused {
        part: "OCR worker".into(),
        message: "from a different version".into(),
    }));

    round_trip(&ServiceToWorker::Ping { id: 1 });
    round_trip(&ServiceToWorker::Settings {
        id: 2,
        values: vec![
            Setting {
                key: "model".into(),
                value: SettingValue::Text("test-ocr".into()),
            },
            Setting {
                key: "gpu".into(),
                value: SettingValue::Int(0),
            },
            Setting {
                key: "fast".into(),
                value: SettingValue::Bool(true),
            },
            Setting {
                key: "threshold".into(),
                value: SettingValue::Float(0.5),
            },
            Setting {
                key: "languages".into(),
                value: SettingValue::List(vec!["en".into(), "de".into()]),
            },
        ],
    });
    round_trip(&ServiceToWorker::Task(WorkerTask::Ocr {
        id: 5,
        image: 99_120,
        file: 3,
        extension: "jpg".into(),
    }));
    round_trip(&ServiceToWorker::Task(WorkerTask::Tag {
        id: 6,
        image: 99_120,
        file: 3,
        extension: "jpg".into(),
        categories: vec!["pets".into(), "family".into()],
    }));
    round_trip(&ServiceToWorker::CancelTask { id: 5 });
    round_trip(&ServiceToWorker::Shutdown);

    round_trip(&WorkerToService::Pong { id: 1 });
    round_trip(&WorkerToService::SettingsApplied { id: 2 });
    round_trip(&sample_ocr());
    round_trip(&sample_tagged());
    round_trip(&WorkerToService::TaskFailed {
        id: 5,
        reason: "file unreadable".into(),
    });

    // Added in protocol version 7 and plugin protocol version 1.
    round_trip(&Hello::plugin("Bookmarks"));
    round_trip(&HelloReply::Refused(Refusal::PluginProtocolMismatch {
        expected: 1,
        got: 2,
    }));
    round_trip(&TrayRequest::SetPluginOn {
        id: 15,
        plugin: "bookmarks".into(),
        on: true,
    });
    round_trip(&TrayRequest::SetPluginSetting {
        id: 16,
        plugin: "bookmarks".into(),
        setting: Setting {
            key: "limit".into(),
            value: SettingValue::Int(20),
        },
    });
    round_trip(&ServiceToWorker::Search {
        id: 17,
        text: "holiday".into(),
        rows: MAX_PLUGIN_ROWS,
    });
    round_trip(&sample_plugin_rows());
    let ServiceReply::Results(mut r) = sample_results() else {
        unreachable!()
    };
    r.source = Source::Plugin {
        name: "Bookmarks".into(),
    };
    r.rows[0].open = RowOpen::Link("https://example.org/a".into());
    r.rows[1].open = RowOpen::Path(local_path().into());
    r.rows[2].open = RowOpen::Nothing;
    round_trip(&ServiceReply::Results(r));
}

fn local_path() -> &'static str {
    if cfg!(windows) {
        r"C:\Users\tester\a.txt"
    } else {
        "/home/tester/a.txt"
    }
}

fn sample_plugin_rows() -> WorkerToService {
    WorkerToService::SearchRows {
        id: 17,
        rows: vec![
            PluginRow {
                title: "Holiday photos".into(),
                detail: "Bookmarks > Travel".into(),
                open: RowOpen::Link("https://example.org/holiday".into()),
            },
            PluginRow {
                title: "holiday.txt".into(),
                detail: String::new(),
                open: RowOpen::Nothing,
            },
        ],
        done: true,
    }
}

fn sample_plugin_status() -> PluginStatus {
    PluginStatus {
        folder: "bookmarks".into(),
        file: "Bookmarks.csplugin".into(),
        reason: "it stopped 3 times within 10 minutes".into(),
        activity: String::new(),
        name: "Bookmarks".into(),
        version: "1.0.0".into(),
        kind: PluginKind::Search,
        description: "Your browser bookmarks.".into(),
        network: NetworkAccess::None,
        network_enforced: true,
        on: true,
        state: PluginState::TurnedOff {
            reason: "it stopped 3 times within 10 minutes".into(),
        },
        settings: vec![
            PluginSetting {
                key: "limit".into(),
                label: "Rows at most".into(),
                kind: SettingKind::Int { min: 1, max: 100 },
                value: SettingValue::Int(20),
            },
            PluginSetting {
                key: "browser".into(),
                label: "Browser".into(),
                kind: SettingKind::Choice {
                    choices: vec!["Firefox".into(), "Chrome".into()],
                },
                value: SettingValue::Text("Chrome".into()),
            },
        ],
    }
}

#[test]
fn plugin_messages_out_of_bounds_refused() {
    for rows in [0, MAX_PLUGIN_ROWS + 1] {
        assert!(refused(&ServiceToWorker::Search {
            id: 1,
            text: "x".into(),
            rows,
        }));
    }
    let WorkerToService::SearchRows { rows, .. } = sample_plugin_rows() else {
        unreachable!()
    };
    let with = |f: &dyn Fn(&mut PluginRow)| {
        let mut rows = rows.clone();
        f(&mut rows[0]);
        WorkerToService::SearchRows {
            id: 1,
            rows,
            done: true,
        }
    };
    assert!(!refused(&with(&|_| {})));
    assert!(refused(&with(&|r| r.title.clear())));
    assert!(refused(&with(&|r| r.title = "t".repeat(MAX_NAME + 1))));
    assert!(refused(&with(&|r| r.detail = "d".repeat(MAX_MESSAGE + 1))));
    assert!(refused(&with(&|r| r.open = RowOpen::Own)));
    assert!(refused(&with(&|r| r.open = RowOpen::Copy)));
    assert!(refused(&with(&|r| r.open = RowOpen::Path(String::new()))));
    assert!(!refused(&with(
        &|r| r.open = RowOpen::Path(local_path().into())
    )));
    let elsewhere: &[&str] = if cfg!(windows) {
        &[
            r"\\host\share\a.txt",
            r"\\?\C:\a.txt",
            "ms-settings:display",
            "search-ms:query=a",
            "https://example.org",
            "notepad.exe",
            r"a\b.txt",
            r"C:a.txt",
            r"C:\a.txt:stream",
            r"C:\Users\..\ProgramData\a.txt",
            r"C:\Users\.\a.txt",
            "/home/tester/a.txt",
            "C:\\a\u{7}.txt",
        ]
    } else {
        &[
            "a.txt",
            "./a.txt",
            "https://example.org",
            "~/a.txt",
            "/home/../var/lib/a.txt",
            "/home/tester/a\u{7}.txt",
        ]
    };
    for path in elsewhere {
        assert!(
            refused(&with(&|r| r.open = RowOpen::Path((*path).into()))),
            "{path}"
        );
    }
    for link in [
        "file:///C:/Windows/System32/cmd.exe",
        "javascript:alert(1)",
        "https://",
        "ftp://example.org",
        "https://example.org/a b",
        "https://example.org/\u{7}",
    ] {
        assert!(
            refused(&with(&|r| r.open = RowOpen::Link(link.into()))),
            "{link}"
        );
    }
    assert!(!refused(&with(
        &|r| r.open = RowOpen::Link("HTTP://Example.org".into())
    )));
    let many = WorkerToService::SearchRows {
        id: 1,
        rows: vec![rows[0].clone(); MAX_PLUGIN_ROWS as usize + 1],
        done: true,
    };
    assert!(refused(&many));

    let mut status = sample_plugin_status();
    status.settings[0].value = SettingValue::Int(500);
    let reply = |s: PluginStatus| {
        let ServiceReply::Status(mut st) = sample_status_reply() else {
            unreachable!()
        };
        st.plugins = vec![s];
        ServiceReply::Status(st)
    };
    assert!(refused(&reply(status.clone())));
    status.settings[0].value = SettingValue::Int(5);
    assert!(!refused(&reply(status.clone())));
    status.settings[1].value = SettingValue::Text("Edge".into());
    assert!(refused(&reply(status.clone())));
    status.settings.clear();
    status.folder.clear();
    assert!(refused(&reply(status)));

    let mut status = sample_plugin_status();
    status.reason = "x".repeat(MAX_MESSAGE + 1);
    assert!(refused(&reply(status)));
    assert!(refused(&TrayRequest::SetPluginOn {
        id: 1,
        plugin: String::new(),
        on: true
    }));
    assert!(refused(&TrayRequest::SetPluginSetting {
        id: 1,
        plugin: "p".into(),
        setting: Setting {
            key: String::new(),
            value: SettingValue::Bool(true)
        }
    }));
}

fn sample_status_reply() -> ServiceReply {
    ServiceReply::Status(Status {
        id: 1,
        version: "0.1.0".into(),
        index_folder: String::new(),
        settings_folder: String::new(),
        administrator_rights: false,
        logs_folder: String::new(),
        sources: Vec::new(),
        fixed_drives: true,
        add_new_fixed_drives: true,
        first_start_answered: true,
        plugins: Vec::new(),
        peers: PeersStatus::default(),
        images: Default::default(),
        index_bytes: 0,
        space: Some(core_protocol::message::Space { free: 7, needed: 3 }),
        keeps_sign_in: false,
    })
}

#[test]
fn oversized_message_refused_on_both_sides() {
    let huge = WorkerToService::TaskFailed {
        id: 1,
        reason: "x".repeat(MAX_FRAME_LEN + 1),
    };
    assert!(matches!(
        frame::encode(&huge),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    let claim = ((MAX_FRAME_LEN + 1) as u32).to_le_bytes();
    let mut r: &[u8] = &claim;
    assert!(matches!(
        frame::read_frame::<_, WorkerToService>(&mut r),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
    let mut d = FrameDecoder::<WorkerToService>::new();
    d.push(&claim).unwrap();
    assert!(matches!(
        d.next_message(),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

fn claim_refused<T: DeserializeOwned + Validate>(len: usize) -> bool {
    let claim = (len as u32).to_le_bytes();
    let mut r: &[u8] = &claim;
    matches!(
        frame::read_frame::<_, T>(&mut r),
        Err(ProtocolError::FrameTooLarge { .. })
    )
}

#[test]
fn each_message_type_has_its_own_size_cap() {
    assert!(claim_refused::<TrayRequest>(MAX_TRAY_REQUEST_FRAME + 1));
    assert!(claim_refused::<ServiceToWorker>(
        MAX_SERVICE_TO_WORKER_FRAME + 1
    ));
    assert!(claim_refused::<WorkerToService>(
        MAX_WORKER_TO_SERVICE_FRAME + 1
    ));
    assert!(claim_refused::<Hello>(MAX_HANDSHAKE_FRAME + 1));
    assert!(claim_refused::<HelloReply>(MAX_HANDSHAKE_FRAME + 1));
    assert!(claim_refused::<ServiceReply>(MAX_FRAME_LEN + 1));

    // At the cap the length is accepted and the reader waits for the payload.
    let mut r: &[u8] = &(MAX_TRAY_REQUEST_FRAME as u32).to_le_bytes();
    assert!(matches!(
        frame::read_frame::<_, TrayRequest>(&mut r),
        Err(ProtocolError::Truncated)
    ));

    let too_big = WorkerToService::TaskFailed {
        id: 1,
        reason: "x".repeat(MAX_WORKER_TO_SERVICE_FRAME),
    };
    assert!(matches!(
        frame::encode(&too_big),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
}

/// The largest OCR answer that passes every field limit still fits the cap,
/// so an honest worker is never refused for a dense image.
#[test]
fn largest_valid_ocr_answer_fits_the_cap() {
    let largest = WorkerToService::TextRead(TextRead {
        task: u64::MAX,
        image: u64::MAX,
        model: "m".repeat(MAX_LABEL),
        text: "x".repeat(MAX_WORK_TEXT),
        cut: true,
        boxes: (0..MAX_TEXT_BOXES)
            .map(|_| TextBox {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                text: "x".repeat(MAX_BOX_TEXT),
                confidence: 1.0,
            })
            .collect(),
    });
    round_trip(&largest);
}

/// Many tiny entries inside the cap: decoding stays bounded by the cap, and
/// the count check then refuses the message.
#[test]
fn many_tiny_entries_inside_the_cap_refused() {
    let tagged = WorkerToService::Tagged(Tagged {
        task: 1,
        image: 1,
        model: "m".into(),
        categories: (0..250_000)
            .map(|_| CategoryScore {
                category: "c".into(),
                score: 0.5,
            })
            .collect(),
        description: None,
    });
    let bytes = frame::encode(&tagged).unwrap();
    assert!(bytes.len() <= LEN_PREFIX + MAX_WORKER_TO_SERVICE_FRAME);
    let mut r: &[u8] = &bytes;
    assert!(matches!(
        frame::read_frame::<_, WorkerToService>(&mut r),
        Err(ProtocolError::Invalid(_))
    ));
}

#[test]
fn message_cut_anywhere_is_refused() {
    let bytes = frame::encode(&sample_results()).unwrap();
    for cut in 0..bytes.len() {
        let mut r: &[u8] = &bytes[..cut];
        let err = frame::read_frame::<_, ServiceReply>(&mut r).unwrap_err();
        if cut == 0 {
            assert!(matches!(err, ProtocolError::Closed), "cut {cut}: {err}");
        } else {
            assert!(matches!(err, ProtocolError::Truncated), "cut {cut}: {err}");
        }
    }
}

#[test]
fn random_bytes_never_crash_the_reader() {
    let mut rng = Rng::new(0x5eed);
    for _ in 0..20_000 {
        let len = (rng.next_u64() % 300) as usize;
        let payload = rng.bytes(len);
        // Any outcome is fine except a crash.
        let _ = frame::decode_payload::<ServiceReply>(&payload);
        let _ = frame::decode_payload::<WorkerToService>(&payload);
        let _ = frame::decode_payload::<TrayRequest>(&payload);
        let _ = frame::decode_payload::<ServiceToWorker>(&payload);
        let _ = frame::decode_payload::<Hello>(&payload);

        let mut d = FrameDecoder::<WorkerToService>::new();
        d.push(&payload).unwrap();
        while let Ok(Some(_)) = d.next_message() {}
    }
}

#[test]
fn random_damage_to_real_messages_never_crashes() {
    let mut rng = Rng::new(42);
    let original = frame::encode(&sample_ocr()).unwrap();
    for _ in 0..20_000 {
        let mut bytes = original.clone();
        let flips = 1 + rng.next_u64() % 4;
        for _ in 0..flips {
            let i = LEN_PREFIX + (rng.next_u64() as usize % (bytes.len() - LEN_PREFIX));
            bytes[i] = rng.next_u64() as u8;
        }
        let mut r: &[u8] = &bytes;
        let _ = frame::read_frame::<_, WorkerToService>(&mut r);
    }
}

fn refused<T: Serialize + DeserializeOwned + Validate>(msg: &T) -> bool {
    let bytes = frame::encode(msg).unwrap();
    let mut r: &[u8] = &bytes;
    matches!(
        frame::read_frame::<_, T>(&mut r),
        Err(ProtocolError::Invalid(_))
    )
}

fn query_with(shortcuts: Vec<Shortcut>) -> TrayRequest {
    TrayRequest::Query(Query {
        id: 1,
        text: "music: enya".into(),
        filters: Vec::new(),
        shortcuts,
        sort: Sort {
            key: SortKey::Name,
            descending: false,
        },
        rows: RowRange { start: 0, end: 10 },
        include_offline: false,
    })
}

fn shortcut(name: &str, text: &str) -> Shortcut {
    Shortcut {
        name: name.into(),
        text: text.into(),
    }
}

/// Added in protocol version 8: the saved searches a search uses.
#[test]
fn query_shortcuts_round_trip_and_are_checked() {
    let ok = query_with(vec![
        shortcut("music", "audio:|video: in:\"D:\\Music\""),
        shortcut("empty", ""),
    ]);
    round_trip(&ok);
    // As many as allowed, holding all the saved text allowed: accepted,
    // and within the message's size cap.
    let each = MAX_SHORTCUT_TEXT / MAX_SHORTCUTS;
    let full = query_with(
        (0..MAX_SHORTCUTS)
            .map(|i| shortcut(&format!("{}{i:02}", "写".repeat(30)), &"x".repeat(each)))
            .collect(),
    );
    round_trip(&full);

    let name_too_long = "n".repeat(MAX_SHORTCUT_NAME + 1);
    for bad in [
        vec![shortcut("", "x")],
        vec![shortcut(&name_too_long, "x")],
        vec![shortcut("a b", "x")],
        vec![shortcut("a:", "x")],
        vec![shortcut("!a", "x")],
        vec![shortcut("a\u{200b}", "x")],
        vec![shortcut(&"č".repeat(MAX_SHORTCUT_NAME + 1), "x")],
        vec![shortcut("a", &"x".repeat(MAX_SHORTCUT_TEXT + 1))],
        vec![
            shortcut("a", &"x".repeat(MAX_SHORTCUT_TEXT / 2 + 1)),
            shortcut("b", &"x".repeat(MAX_SHORTCUT_TEXT / 2)),
        ],
        (0..=MAX_SHORTCUTS)
            .map(|i| shortcut(&format!("s{i}"), "x"))
            .collect(),
    ] {
        assert!(refused(&query_with(bad)));
    }
    for good in ["Music", "a-b_9", "reçus", &"写".repeat(MAX_SHORTCUT_NAME)] {
        assert!(!refused(&query_with(vec![shortcut(good, "x")])));
    }
}

#[test]
fn network_folder_requests_out_of_bounds_refused() {
    assert!(refused(&TrayRequest::AddNetworkFolder {
        id: 1,
        path: String::new(),
        sign_in: None,
    }));
    for minutes in [0, 4, 1441] {
        assert!(refused(&TrayRequest::SetRescanMinutes {
            id: 1,
            volume: 1,
            minutes,
        }));
    }
    for minutes in [5, 1440] {
        assert!(!refused(&TrayRequest::SetRescanMinutes {
            id: 1,
            volume: 1,
            minutes,
        }));
    }
}

#[test]
fn values_out_of_bounds_refused() {
    let WorkerToService::Tagged(mut t) = sample_tagged() else {
        unreachable!()
    };
    t.categories[0].score = f32::NAN;
    assert!(refused(&WorkerToService::Tagged(t.clone())));
    t.categories[0].score = 1.5;
    assert!(refused(&WorkerToService::Tagged(t.clone())));
    t.categories[0].score = -0.1;
    assert!(refused(&WorkerToService::Tagged(t)));

    assert!(refused(&ServiceReply::Notice(Notice::WorkerSlow {
        worker: "OCR worker".into(),
        now_per_min: f32::NAN,
        normal_per_min: None,
    })));
    assert!(refused(&ServiceReply::Notice(Notice::WorkerSlow {
        worker: "OCR worker".into(),
        now_per_min: 10.0,
        normal_per_min: Some(-1.0),
    })));

    for category in [String::new(), "c".repeat(MAX_LABEL + 1)] {
        assert!(refused(&ServiceToWorker::Task(WorkerTask::Tag {
            id: 1,
            image: 1,
            file: 3,
            extension: "jpg".into(),
            categories: vec![category],
        })));
    }

    let WorkerToService::TextRead(mut o) = sample_ocr() else {
        unreachable!()
    };
    o.boxes[0].x = 0.9;
    o.boxes[0].width = 0.5;
    assert!(refused(&WorkerToService::TextRead(o.clone())));
    o.boxes[0].x = 0.1;
    o.text = "x".repeat(MAX_WORK_TEXT + 1);
    assert!(refused(&WorkerToService::TextRead(o)));

    assert!(refused(&TrayRequest::MoreRows {
        query: 1,
        rows: RowRange { start: 10, end: 5 }
    }));
    assert!(refused(&TrayRequest::MoreRows {
        query: 1,
        rows: RowRange {
            start: 0,
            end: MAX_ROWS + 1
        }
    }));

    let ServiceReply::Results(mut r) = sample_results() else {
        unreachable!()
    };
    r.total = 10;
    assert!(refused(&ServiceReply::Results(r.clone())));
    r.total = 1342;
    r.rows[3].name.clear();
    assert!(refused(&ServiceReply::Results(r)));

    assert!(refused(&ServiceToWorker::Task(WorkerTask::Ocr {
        id: 1,
        image: 1,
        file: 3,
        extension: String::new(),
    })));
    assert!(refused(&ServiceToWorker::Settings {
        id: 1,
        values: vec![Setting {
            key: "x".into(),
            value: SettingValue::Float(f64::INFINITY)
        }],
    }));
    assert!(refused(&Hello {
        protocol: PROTOCOL_VERSION,
        role: Role::Tray,
        part: String::new(),
        build: BUILD_ID.into()
    }));
}

fn peer_row(open: RowOpen) -> ResultRow {
    ResultRow {
        name: "plan.txt".into(),
        folder: "/home/anna/work".into(),
        size: 12,
        modified: Timestamp(1_700_000_000),
        created: Timestamp(1_600_000_000),
        is_dir: false,
        hidden: false,
        system: false,
        cut: false,
        offline: false,
        open,
        line: None,
    }
}

fn sample_status() -> Status {
    match sample_status_reply() {
        ServiceReply::Status(s) => s,
        _ => unreachable!(),
    }
}

fn peer_search(text: &str) -> PeerRequest {
    peer_search_for(text, 50)
}

fn peer_search_for(text: &str, rows: u32) -> PeerRequest {
    PeerRequest::Search {
        id: 5,
        rows,
        text: text.into(),
        filters: vec![Filter::NoHidden],
        shortcuts: vec![Shortcut {
            name: "docs".into(),
            text: "ext:pdf".into(),
        }],
        sort: Sort {
            key: SortKey::Modified,
            descending: true,
        },
    }
}

#[test]
fn version_23_messages_round_trip_and_keep_their_limits() {
    const { assert!(PROTOCOL_VERSION >= 23) };
    let account = |user: &str, password: String| {
        Some(ShareSignIn {
            user: user.into(),
            password: Password(password),
            remember: true,
        })
    };
    let add = |sign_in| TrayRequest::AddNetworkFolder {
        id: 1,
        path: r"\\nas\photos".into(),
        sign_in,
    };
    let again = |sign_in| TrayRequest::SignInToNetworkFolder {
        id: 2,
        volume: 3,
        sign_in,
    };
    for request in [
        add(None),
        add(account("anna", "p".into())),
        again(None),
        again(account("anna", String::new())),
    ] {
        round_trip(&request);
    }
    assert!(refused(&add(account("", "p".into()))));
    assert!(refused(&again(account("anna", "p".repeat(1025)))));
    let shown = format!("{:?}", add(account("anna", "secret".into())));
    assert!(!shown.contains("secret"), "{shown}");
    let needed = |message: String| ServiceReply::SignInNeeded { id: 1, message };
    round_trip(&needed(String::new()));
    assert!(refused(&needed("x".repeat(MAX_MESSAGE + 1))));
}

#[test]
fn a_preview_of_music_may_be_without_a_picture() {
    const { assert!(PROTOCOL_VERSION >= 26) };
    let music = |title: &str| PreviewPicture {
        music: Some(Box::new(MusicFacts {
            length: 1000,
            title: title.into(),
            ..MusicFacts::default()
        })),
        ..PreviewPicture::default()
    };
    let reply = |preview| ServiceReply::Preview { id: 1, preview };
    round_trip(&reply(music("Étude rouge")));
    let with_cover = PreviewPicture {
        picture: vec![1],
        ..music("a")
    };
    round_trip(&reply(with_cover));
    round_trip(&reply(music(&"ž".repeat(MAX_TAG))));
    assert!(refused(&reply(music(&"a".repeat(MAX_TAG + 1)))));
    assert!(refused(&reply(music("a\nb"))));
    assert!(refused(&reply(PreviewPicture::default())));
    let both = PreviewPicture {
        problem: "no".into(),
        ..music("a")
    };
    assert!(refused(&reply(both)));
}

#[test]
fn version_12_messages_round_trip_and_keep_their_limits() {
    const { assert!(PROTOCOL_VERSION >= 12) };
    round_trip(&TrayRequest::ShowPairingCode { id: 1 });
    let pair_with = |machine: &str, code: &str| TrayRequest::PairWith {
        id: 2,
        machine: machine.into(),
        code: code.into(),
    };
    round_trip(&pair_with("desk", "1234-5678"));
    assert!(refused(&pair_with("", "1234-5678")));
    assert!(refused(&pair_with("desk", "")));
    assert!(refused(&pair_with(
        "desk",
        &"1".repeat(MAX_PAIRING_CODE + 1)
    )));

    let with = |code: &str, last_pairing| {
        let mut status = sample_status();
        status.peers = PeersStatus {
            on: true,
            name: "laptop".into(),
            code: code.into(),
            code_seconds: 119,
            last_pairing,
            ..PeersStatus::default()
        };
        ServiceReply::Status(status)
    };
    round_trip(&with("12345678", LastPairing::NoMatch));
    let paired = |machine: &str| LastPairing::Paired {
        machine: machine.into(),
    };
    round_trip(&with("", paired("desk")));
    assert!(refused(&with("123456789", LastPairing::None)));
    assert!(refused(&with("", paired(""))));
    let taken = |machine: &str| LastPairing::NameTaken {
        machine: machine.into(),
    };
    round_trip(&with("", taken("desk")));
    assert!(refused(&with("", taken(""))));
    let not_started = |len: usize| {
        let mut status = sample_status();
        status.peers.problem = "x".repeat(len);
        ServiceReply::Status(status)
    };
    let most = core_protocol::message::MAX_MESSAGE;
    round_trip(&not_started(most));
    assert!(refused(&not_started(most + 1)));

    use core_protocol::message::pairing_code_text;
    assert_eq!(pairing_code_text("12345678"), "1234-5678");
    assert_eq!(pairing_code_text(""), "");
    assert_eq!(pairing_code_text("1234"), "1234");
}

#[test]
fn version_11_messages_round_trip() {
    round_trip(&TrayRequest::SetPeersOn { id: 1, on: true });
    round_trip(&TrayRequest::Unpair {
        id: 2,
        machine: "desk".into(),
    });
    round_trip(&TrayRequest::SetMachineOn {
        id: 3,
        machine: "desk".into(),
        on: false,
    });
    round_trip(&peer_search("plan"));
    round_trip(&PeerReply::Rows {
        id: 5,
        total: 9,
        rows: vec![peer_row(RowOpen::Nothing)],
        text: false,
        files: true,
    });
    let mut status = sample_status();
    status.peers = PeersStatus {
        on: true,
        name: "laptop".into(),
        machines: vec![MachineStatus {
            name: "desk".into(),
            paired: true,
            state: MachineState::Offline,
            on: true,
            text: false,
            files: true,
        }],
        ..PeersStatus::default()
    };
    round_trip(&ServiceReply::Status(status));
}

#[test]
fn version_35_limits_of_paired_machines_keep_their_ranges() {
    const { assert!(PROTOCOL_VERSION >= 35) };
    let limits = |machines, rows| TrayRequest::SetPeerLimits {
        id: 1,
        machines,
        rows,
    };
    round_trip(&limits(1, 10));
    round_trip(&limits(32, 1000));
    let TrayRequest::Query(q) = query_with(Vec::new()) else {
        panic!("not a search");
    };
    round_trip(&TrayRequest::AskPeers(q));
    for (machines, rows) in [(0, 50), (33, 50), (10, 9), (10, 1001)] {
        assert!(refused(&limits(machines, rows)));
    }
    round_trip(&peer_search_for("plan", 1));
    round_trip(&peer_search_for("plan", MAX_PEER_ROWS));
    assert!(refused(&peer_search_for("plan", 0)));
    assert!(refused(&peer_search_for("plan", MAX_PEER_ROWS + 1)));
    let status = |machine: &str| {
        let mut status = sample_status();
        status.peers.last_pairing = LastPairing::Full {
            machine: machine.into(),
        };
        ServiceReply::Status(status)
    };
    round_trip(&status("desk"));
    assert!(refused(&status("")));
}

#[test]
fn version_36_folders_of_a_machine_are_listed_in_checked_parts() {
    const { assert!(PROTOCOL_VERSION >= 36) };
    let list = |path: &str, after: &str| PeerRequest::File {
        id: 1,
        copy: 2,
        ask: FileAsk::List {
            path: path.into(),
            after: after.into(),
        },
    };
    round_trip(&list("/a", ""));
    round_trip(&list("/a", "b.txt"));
    assert!(refused(&list("", "")));
    assert!(refused(&list("/a", &"x".repeat(MAX_NAME + 1))));

    let entry = |name: &str| FileEntry {
        name: name.into(),
        folder: false,
        size: 3,
        modified: Timestamp(-4),
        created: Some(Timestamp(5)),
    };
    let listed = |entries| PeerReply::File {
        id: 1,
        reply: FileReply::Listed {
            entries,
            more: true,
        },
    };
    round_trip(&listed(vec![entry("a:b"), entry("č.txt")]));
    round_trip(&listed(Vec::new()));
    // A name that leads elsewhere is none.
    for name in ["", ".", "..", "a/b", "/", "a\0b"] {
        assert!(refused(&listed(vec![entry(name)])), "{name:?}");
    }
    assert!(refused(&listed(vec![entry("a"); MAX_LISTED + 1])));
}

#[test]
fn version_37_every_state_of_a_machine_round_trips() {
    const { assert!(PROTOCOL_VERSION >= 37) };
    let machine = |state| MachineStatus {
        name: "desk".into(),
        paired: true,
        state,
        on: true,
        text: false,
        files: false,
    };
    let mut status = sample_status();
    status.peers.machines = [
        MachineState::Offline,
        MachineState::Connected,
        MachineState::Unpaired,
        MachineState::NotAnswering,
        MachineState::PairAgain,
        MachineState::OtherVersion,
    ]
    .map(machine)
    .to_vec();
    round_trip(&ServiceReply::Status(status));
}

#[test]
fn version_35_copies_of_a_machines_files_are_checked() {
    round_trip(&TrayRequest::SetMachineFiles {
        id: 1,
        machine: "desk".into(),
        on: true,
    });
    let ask = |ask: FileAsk| PeerRequest::File {
        id: 1,
        copy: u64::MAX,
        ask,
    };
    let of = |machine: &str, ask: FileAsk| TrayRequest::File {
        id: 1,
        machine: machine.into(),
        copy: 7,
        ask,
    };
    let open = |path: &str| FileAsk::Open { path: path.into() };
    for a in [open("/a/b"), FileAsk::Piece { offset: 9 }, FileAsk::Close] {
        round_trip(&ask(a.clone()));
        round_trip(&of("desk", a));
    }
    assert!(refused(&ask(open(""))));
    assert!(refused(&of("desk", open(&"x".repeat(MAX_PATH + 1)))));
    assert!(refused(&of("", FileAsk::Close)));

    let reply = |reply: FileReply| PeerReply::File { id: 1, reply };
    let here = |reply: FileReply| ServiceReply::File { id: 1, reply };
    let piece = |n| FileReply::Piece {
        bytes: vec![7; n],
        end: Some([3; 32]),
    };
    let opened = FileReply::Opened {
        size: 5,
        modified: Timestamp(6),
    };
    let refusal = FileReply::Refused(FileRefusal::Locked);
    let whole = piece(MAX_FILE_PIECE);
    for r in [opened, whole, FileReply::Closed, refusal, FileReply::Wait] {
        round_trip(&reply(r.clone()));
        round_trip(&here(r));
    }
    assert!(refused(&reply(piece(MAX_FILE_PIECE + 1))));
    // Only the own service says that a machine did not answer.
    let none = FileReply::NoAnswer;
    assert!(refused(&reply(none.clone())));
    round_trip(&here(none));
}

#[test]
fn peer_messages_past_their_limits_are_refused() {
    assert!(refused(&TrayRequest::Unpair {
        id: 1,
        machine: String::new(),
    }));
    assert!(refused(&peer_search(&"x".repeat(MAX_QUERY_TEXT + 1))));
    // More rows than a machine may send.
    assert!(refused(&PeerReply::Rows {
        id: 1,
        total: 2000,
        rows: vec![peer_row(RowOpen::Nothing); MAX_PEER_ROWS as usize + 1],
        text: false,
        files: false,
    }));
    // More rows than the count.
    assert!(refused(&PeerReply::Rows {
        id: 1,
        total: 0,
        rows: vec![peer_row(RowOpen::Nothing)],
        text: false,
        files: false,
    }));
    // A row of another machine opens nothing here.
    for open in [
        RowOpen::Own,
        RowOpen::Path("/etc/passwd".into()),
        RowOpen::Link("https://example.com".into()),
        RowOpen::Copy,
    ] {
        assert!(refused(&PeerReply::Rows {
            id: 1,
            total: 1,
            rows: vec![peer_row(open)],
            text: false,
            files: true,
        }));
    }
    let mut status = sample_status();
    status.peers.machines = vec![
        MachineStatus {
            name: "desk".into(),
            paired: false,
            state: MachineState::Connected,
            on: false,
            text: false,
            files: false,
        };
        MAX_MACHINES + 1
    ];
    assert!(refused(&ServiceReply::Status(status)));
}

#[test]
fn wrong_version_build_or_role_refused() {
    let good = Hello::new(Role::Worker, "OCR worker");
    assert_eq!(check_hello(&good, Role::Worker), Ok(()));

    let mut old = good.clone();
    old.protocol = PROTOCOL_VERSION - 1;
    assert!(matches!(
        check_hello(&old, Role::Worker),
        Err(Refusal::ProtocolMismatch { .. })
    ));

    let mut other = good.clone();
    other.build = "0.0.0-other".into();
    let refusal = check_hello(&other, Role::Worker).unwrap_err();
    assert!(matches!(refusal, Refusal::BuildMismatch { .. }));
    assert!(
        refusal
            .user_message("OCR worker")
            .contains("different version")
    );

    assert!(matches!(
        check_hello(&good, Role::Tray),
        Err(Refusal::WrongRole { .. })
    ));
}

#[test]
fn wrong_user_or_program_refused() {
    let policy = PeerPolicy::new("user-a", "/opt/centersearch/centersearch-tray");
    let ok = PeerInfo {
        user: "user-a".into(),
        program: "/opt/centersearch/centersearch-tray".into(),
    };
    assert_eq!(policy.check(&ok), Ok(()));
    assert_eq!(
        policy.check(&PeerInfo {
            user: "user-b".into(),
            ..ok.clone()
        }),
        Err(PeerRefusal::WrongUser)
    );
    assert_eq!(
        policy.check(&PeerInfo {
            program: "/tmp/centersearch-tray".into(),
            ..ok
        }),
        Err(PeerRefusal::WrongProgram)
    );
}

/// A stand-in worker on the other end of real operating system pipes, the
/// same kind of channel the service hands a worker it starts.
#[test]
fn stand_in_worker_over_os_pipes() {
    let (mut from_worker, mut worker_out) = std::io::pipe().unwrap();
    let (mut worker_in, mut to_worker) = std::io::pipe().unwrap();

    let worker = thread::spawn(move || {
        frame::write_frame(&mut worker_out, &Hello::new(Role::Worker, "OCR worker")).unwrap();
        let reply: HelloReply = frame::read_frame(&mut worker_in).unwrap();
        assert_eq!(reply, HelloReply::Accepted);
        loop {
            let msg: ServiceToWorker = frame::read_frame(&mut worker_in).unwrap();
            let answer = match msg {
                ServiceToWorker::Ping { id } => WorkerToService::Pong { id },
                ServiceToWorker::Task(WorkerTask::Ocr { id, image, .. }) => {
                    let WorkerToService::TextRead(mut o) = sample_ocr() else {
                        unreachable!()
                    };
                    o.task = id;
                    o.image = image;
                    WorkerToService::TextRead(o)
                }
                ServiceToWorker::Shutdown => return,
                other => panic!("unexpected {other:?}"),
            };
            frame::write_frame(&mut worker_out, &answer).unwrap();
        }
    });

    let hello: Hello = frame::read_frame(&mut from_worker).unwrap();
    assert_eq!(check_hello(&hello, Role::Worker), Ok(()));
    frame::write_frame(&mut to_worker, &HelloReply::Accepted).unwrap();

    frame::write_frame(&mut to_worker, &ServiceToWorker::Ping { id: 1 }).unwrap();
    assert_eq!(
        frame::read_frame::<_, WorkerToService>(&mut from_worker).unwrap(),
        WorkerToService::Pong { id: 1 }
    );

    let task = WorkerTask::Ocr {
        id: 9,
        image: 77,
        file: 3,
        extension: "png".into(),
    };
    frame::write_frame(&mut to_worker, &ServiceToWorker::Task(task)).unwrap();
    match frame::read_frame::<_, WorkerToService>(&mut from_worker).unwrap() {
        WorkerToService::TextRead(o) => assert_eq!((o.task, o.image), (9, 77)),
        other => panic!("unexpected {other:?}"),
    }

    frame::write_frame(&mut to_worker, &ServiceToWorker::Shutdown).unwrap();
    worker.join().unwrap();
    assert!(matches!(
        frame::read_frame::<_, WorkerToService>(&mut from_worker),
        Err(ProtocolError::Closed)
    ));
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn worker_with_normal_speed() -> WorkerHealth {
    let mut h = WorkerHealth::new(HealthConfig::default()).unwrap();
    for _ in 0..50 {
        assert_eq!(h.record_work(ms(1000)), None);
    }
    assert_eq!(h.normal_time(), Some(ms(1000)));
    h
}

#[test]
fn steady_worker_never_flagged() {
    let mut h = worker_with_normal_speed();
    for i in 0..500 {
        let took = ms(800 + (i % 5) * 100);
        assert_eq!(h.record_work(took), None);
    }
    assert!(!h.is_flagged());
}

#[test]
fn flag_after_more_than_one_in_five_far_over_normal_then_clears() {
    let mut h = worker_with_normal_speed();
    // Five times the normal time is still within it.
    let late = ms(5001);
    for _ in 0..10 {
        assert_eq!(
            h.record_work(late),
            None,
            "10 of 50 is not more than 1 in 5"
        );
    }
    match h.record_work(late) {
        Some(FlagChange::Raised {
            normal_per_min: Some(normal),
            ..
        }) => {
            assert!((normal - 60.0).abs() < 0.01);
        }
        other => panic!("expected the flag, got {other:?}"),
    }
    assert!(h.is_flagged());

    let mut cleared_after = None;
    for i in 1..=50 {
        if h.record_work(ms(1000)) == Some(FlagChange::Cleared) {
            cleared_after = Some(i);
            break;
        }
    }
    assert!(
        cleared_after.is_some(),
        "flag must clear once speed recovers"
    );
    assert!(!h.is_flagged());
}

#[test]
fn flag_when_speed_halves() {
    let mut h = worker_with_normal_speed();
    let mut raised = None;
    for _ in 0..50 {
        // No single one is far over, but all are 2.5 times slower than
        // normal.
        if let Some(change) = h.record_work(ms(2500)) {
            raised = Some(change);
            break;
        }
    }
    match raised {
        Some(FlagChange::Raised {
            now_per_min,
            normal_per_min,
        }) => {
            assert!(now_per_min < 30.0, "now {now_per_min}/min");
            assert_eq!(normal_per_min.map(|n| n.round()), Some(60.0));
        }
        other => panic!("expected the flag, got {other:?}"),
    }
    let mut cleared = false;
    for _ in 0..50 {
        if h.record_work(ms(1000)) == Some(FlagChange::Cleared) {
            cleared = true;
            break;
        }
    }
    assert!(cleared);
}

#[test]
fn reset_forgets_speed() {
    let mut h = worker_with_normal_speed();
    h.reset();
    assert_eq!(h.normal_time(), None);
}

/// Spec target: a keystroke's query and its 60-row answer must pack and
/// unpack well inside the 50 ms keystroke budget.
#[test]
fn query_and_answer_pack_quickly() {
    let query = sample_query();
    let results = sample_results();
    let rounds = 1000;
    let start = Instant::now();
    for _ in 0..rounds {
        let q = frame::encode(&query).unwrap();
        let r = frame::encode(&results).unwrap();
        let _: TrayRequest = frame::decode_payload(&q[LEN_PREFIX..]).unwrap();
        let _: ServiceReply = frame::decode_payload(&r[LEN_PREFIX..]).unwrap();
    }
    let per_round = start.elapsed() / rounds;
    let size = frame::encode(&results).unwrap().len();
    println!("query + 60 rows: {per_round:?} per round trip, answer {size} bytes");
    assert!(per_round < ms(5), "took {per_round:?}");
}

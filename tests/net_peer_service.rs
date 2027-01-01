//! The service's side of net-peer: a service inside the test program,
//! listening on loopback without announcing itself, and a plain node as
//! the other machine. The test program plays the tray app.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use centersearch_tests::test_dir;
use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, Role};
use core_protocol::message::{
    MachineState, PeersStatus, Query, RowOpen, RowRange, ServiceReply, Sort, SortKey, Source,
    SourceState, Status, TrayRequest,
};
use fs_generic::{DriveId, DriveInfo, DriveSource};
use service::{Config, Folders, Log, PeerConfig, Service, Settings, SettingsFile, Timing};

use super::{LIMIT, answers, loopback, node};

#[path = "net_peer_service_pairing.rs"]
mod pairing;

#[path = "net_peer_service_copies.rs"]
mod copies;

const WAIT: Duration = Duration::from_secs(20);
const SERIAL: u64 = 77;
const SIZE: u64 = 1 << 30;

/// One made-up drive, or none.
struct Drives(Vec<DriveInfo>);

impl DriveSource for Drives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        self.0.clone()
    }
}

struct Setup {
    dir: PathBuf,
    folders: Folders,
    channel: String,
}

impl Setup {
    /// A data folder.
    /// `drive`: the made-up drive is a source.
    fn new(name: &str, peers_on: bool, drive: bool) -> Self {
        let dir = test_dir(&format!("peer-service-{name}"));
        let folders = Folders::under(&dir.join("data"));
        fs::create_dir_all(&folders.settings).unwrap();
        let (mut file, _) = SettingsFile::load(&folders.settings_file());
        let mut s = Settings {
            peers_on,
            ..Settings::default()
        };
        if drive {
            s.sources.push(service::settings::Source {
                volume: 1,
                drive: format!("{SERIAL}-{SIZE}"),
                ..Default::default()
            });
        }
        file.settings = s;
        file.save().unwrap();
        let channel = if cfg!(windows) {
            format!(
                r"\\.\pipe\CenterSearch-test-peer-{name}-{}",
                std::process::id()
            )
        } else {
            dir.join("tray.sock").display().to_string()
        };
        Self {
            dir,
            folders,
            channel,
        }
    }

    fn start(&self, drives: Vec<DriveInfo>) -> Service {
        self.start_on(drives, 0)
    }

    fn start_on(&self, drives: Vec<DriveInfo>, port: u16) -> Service {
        Service::start(Config {
            folders: self.folders.clone(),
            secure_folders: false,
            channel: self.channel.clone(),
            tray_program: channel::current_program().unwrap(),
            drives: Box::new(Drives(drives)),
            log: Log::to_folder(self.folders.logs.as_ref().unwrap()),
            timing: Timing {
                poll: Duration::from_millis(50),
                housekeeping: Duration::from_millis(100),
                peers_retry: Duration::from_millis(300),
                ..Timing::default()
            },
            network: std::sync::Arc::new(service::SystemNetwork),
            access: None,
            on_stop_request: None,
            plugins: service::PluginConfig::default(),
            peers: PeerConfig {
                bind: Ipv4Addr::LOCALHOST.into(),
                port: Some(port),
                announce: false,
                name: Some("svc".into()),
            },
        })
        .unwrap()
    }

    /// A folder standing in for a drive: alpha.txt, beta.pdf, gamma.txt.
    fn drive(&self) -> DriveInfo {
        let root = self.dir.join("drive");
        fs::create_dir_all(&root).unwrap();
        for name in ["alpha.txt", "beta.pdf", "gamma.txt"] {
            fs::write(root.join(name), b"1").unwrap();
        }
        DriveInfo {
            root,
            id: DriveId {
                serial: SERIAL,
                size: SIZE,
            },
            file_system: "exFAT".into(),
            removable: true,
        }
    }
}

/// The test program as the tray app.
struct Tray {
    link: Framed<ServiceReply>,
    next_id: u64,
}

impl Tray {
    fn connect(s: &Setup) -> Self {
        let mut link: Framed<HelloReply> = Framed::new(channel::connect(&s.channel).unwrap());
        link.send(&Hello::new(Role::Tray, "tray app")).unwrap();
        assert_eq!(link.wait(WAIT).unwrap(), HelloReply::Accepted);
        Self {
            link: link.switch().unwrap(),
            next_id: 1,
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// The next answer that is not a notice.
    fn answer(&mut self) -> ServiceReply {
        loop {
            match self.link.wait(WAIT).expect("an answer") {
                ServiceReply::Notice(_) => {}
                r => return r,
            }
        }
    }

    fn status(&mut self) -> Status {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s,
            other => panic!("not a status: {other:?}"),
        }
    }

    fn peers(&mut self) -> PeersStatus {
        self.status().peers
    }

    /// Waits until the service tells this state of the machine.
    fn wait_state(&mut self, machine: &str, wanted: MachineState) {
        let start = Instant::now();
        loop {
            let all = self.peers().machines;
            let state = all.iter().find(|m| m.name == machine).map(|m| m.state);
            if state == Some(wanted) {
                return;
            }
            assert!(start.elapsed() < WAIT, "{machine} is {state:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// `Ok` for Done, the message for Refused.
    fn command(&mut self, make: impl FnOnce(u64) -> TrayRequest) -> Result<(), String> {
        let id = self.id();
        self.link.send(&make(id)).unwrap();
        match self.answer() {
            ServiceReply::Done { id: d } if d == id => Ok(()),
            ServiceReply::Refused { id: d, message } if d == id => Err(message),
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    /// Everything the paired machines answer to a search for `text`, up to
    /// its AllDone.
    fn search(&mut self, text: &str) -> Vec<ServiceReply> {
        self.search_sorted(text, false)
    }

    fn search_sorted(&mut self, text: &str, descending: bool) -> Vec<ServiceReply> {
        self.search_by(TrayRequest::AskPeers, text, descending)
    }

    fn search_by(
        &mut self,
        request: fn(Query) -> TrayRequest,
        text: &str,
        descending: bool,
    ) -> Vec<ServiceReply> {
        let id = self.id();
        let q = Query {
            id,
            text: text.into(),
            filters: Vec::new(),
            shortcuts: Vec::new(),
            sort: Sort {
                key: SortKey::Name,
                descending,
            },
            rows: RowRange { start: 0, end: 100 },
            include_offline: false,
        };
        self.link.send(&request(q)).unwrap();
        let mut out = Vec::new();
        loop {
            let r = self.answer();
            let end = matches!(r, ServiceReply::AllDone { query } if query == id);
            out.push(r);
            if end {
                return out;
            }
        }
    }
}

fn port(svc: &Service) -> u16 {
    svc.peer_node(|n| n.port()).expect("the node runs")
}

fn listens(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok()
}

#[test]
fn turned_off_nothing_listens_and_the_setting_is_kept() {
    let s = Setup::new("on-off", false, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    assert_eq!(tray.peers(), PeersStatus::default());
    assert!(svc.peer_node(|_| ()).is_none());

    assert_eq!(
        tray.command(|id| TrayRequest::SetPeersOn { id, on: true }),
        Ok(())
    );
    let p = tray.peers();
    assert!(p.on);
    assert_eq!(p.name, "svc");
    assert!(p.machines.is_empty());
    let was = port(&svc);
    assert!(listens(was));

    assert_eq!(
        tray.command(|id| TrayRequest::SetPeersOn { id, on: false }),
        Ok(())
    );
    assert!(!tray.peers().on);
    assert!(svc.peer_node(|_| ()).is_none());
    assert!(!listens(was));

    // Kept across a restart.
    assert_eq!(
        tray.command(|id| TrayRequest::SetPeersOn { id, on: true }),
        Ok(())
    );
    drop(tray);
    svc.stop();
    let svc = s.start(Vec::new());
    assert!(listens(port(&svc)));
    assert!(Tray::connect(&s).peers().on);
}

#[test]
fn the_limits_are_kept_and_hold_at_once() {
    let s = Setup::new("limits", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let shown = |tray: &mut Tray| {
        let p = tray.peers();
        (p.most, p.rows)
    };
    assert_eq!(shown(&mut tray), (10, 50));
    let limits = |machines, rows| move |id| TrayRequest::SetPeerLimits { id, machines, rows };
    assert_eq!(tray.command(limits(1, 20)), Ok(()));
    assert_eq!(shown(&mut tray), (1, 20));

    // The rows asked for from now on.
    let b = node("peer-service-limits", "b", answers(300));
    b.add_peer("svc", &svc.peer_node(|n| n.public_key()).unwrap())
        .unwrap();
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });
    let given = tray.search("file").iter().find_map(|r| match r {
        ServiceReply::Results(r) if matches!(r.source, Source::Peer { .. }) => {
            Some((r.rows.len(), r.total))
        }
        _ => None,
    });
    assert_eq!(given, Some((20, 300)));

    // One is paired: no code is shown and none is tried.
    let code = tray.command(|id| TrayRequest::ShowPairingCode { id });
    assert!(code.unwrap_err().contains("limit"));
    let c = node("peer-service-limits", "c", answers(0));
    svc.peer_node(|n| n.add_seen("c", loopback(&c), &c.public_key()));
    let typed = tray.command(|id| TrayRequest::PairWith {
        id,
        machine: "c".into(),
        code: "1234-5678".into(),
    });
    assert!(typed.unwrap_err().contains("limit"));

    drop(tray);
    svc.stop();
    let _svc = s.start(Vec::new());
    assert_eq!(shown(&mut Tray::connect(&s)), (1, 20));
}

/// The page in Settings says why sharing did not start, until it runs or is
/// turned off.
#[test]
fn why_sharing_could_not_be_started_is_told() {
    let s = Setup::new("no-port", true, false);
    let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let svc = s.start_on(Vec::new(), taken.local_addr().unwrap().port());
    let mut tray = Tray::connect(&s);
    let p = tray.peers();
    assert!(p.on && p.name.is_empty() && !p.problem.is_empty(), "{p:?}");
    let why = p.problem;

    let refused = tray.command(|id| TrayRequest::SetPeersOn { id, on: true });
    let refused = refused.unwrap_err();
    assert!(
        refused.starts_with("Sharing could not be started: "),
        "{refused}"
    );
    assert!(refused.contains(&why), "{refused}");

    drop(taken);
    let on = tray.command(|id| TrayRequest::SetPeersOn { id, on: true });
    assert_eq!(on, Ok(()));
    let p = tray.peers();
    assert!(p.problem.is_empty() && p.name == "svc", "{p:?}");
    drop(tray);
    svc.stop();
}

#[test]
fn sharing_that_could_not_be_started_is_tried_again_by_itself() {
    let s = Setup::new("retry", true, false);
    let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let svc = s.start_on(Vec::new(), taken.local_addr().unwrap().port());
    let mut tray = Tray::connect(&s);
    assert!(!tray.peers().problem.is_empty());
    drop(taken);
    let start = Instant::now();
    while tray.peers().name != "svc" {
        assert!(start.elapsed() < WAIT, "not started again");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(tray.peers().problem, "");
    // Turned off, it stays off.
    let off = tray.command(|id| TrayRequest::SetPeersOn { id, on: false });
    assert_eq!(off, Ok(()));
    thread::sleep(Duration::from_millis(900));
    assert!(svc.peer_node(|_| ()).is_none());
}

#[test]
fn machines_are_listed_unticked_and_unpaired() {
    let s = Setup::new("machines", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-service-machines", "b", answers(1));
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });
    let one = |tray: &mut Tray| {
        let mut m = tray.peers().machines;
        assert_eq!(m.len(), 1);
        m.remove(0)
    };
    let m = one(&mut tray);
    assert_eq!((m.name.as_str(), m.paired, m.on), ("b", true, true));
    // `b` does not hold the service paired.
    tray.wait_state("b", MachineState::Unpaired);

    let untick = |id| TrayRequest::SetMachineOn {
        id,
        machine: "b".into(),
        on: false,
    };
    assert_eq!(tray.command(untick), Ok(()));
    assert!(!one(&mut tray).on);

    let unpair = |id| TrayRequest::Unpair {
        id,
        machine: "b".into(),
    };
    assert_eq!(tray.command(unpair), Ok(()));
    assert!(!one(&mut tray).paired);
    let kept = fs::read_to_string(s.folders.data.join("peers.toml")).unwrap_or_default();
    assert!(!kept.contains("name"), "{kept}");
    assert!(tray.command(unpair).unwrap_err().contains("not paired"));
    assert!(tray.command(untick).unwrap_err().contains("not paired"));
}

#[test]
fn turned_off_the_machine_requests_are_refused() {
    let s = Setup::new("refused", false, false);
    let _svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let m = tray
        .command(|id| TrayRequest::Unpair {
            id,
            machine: "b".into(),
        })
        .unwrap_err();
    assert!(m.contains("turned off"), "{m}");
}

#[test]
fn a_search_brings_the_paired_machines_rows_under_its_name() {
    let s = Setup::new("search", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let b = node("peer-service-search", "b", answers(5));
    b.add_peer("svc", &svc.peer_node(|n| n.public_key()).unwrap())
        .unwrap();
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });

    let replies = tray.search("file");
    let from_b = Source::Peer {
        machine: "b".into(),
    };
    let rows = replies.iter().find_map(|r| match r {
        ServiceReply::Results(r) if r.source == from_b => Some(r),
        _ => None,
    });
    let rows = rows.unwrap_or_else(|| panic!("no rows of b: {replies:?}"));
    assert_eq!(rows.total, 5);
    assert_eq!(rows.rows, super::rows(5));
    assert_eq!(replies.len(), 2, "its rows and the end: {replies:?}");

    // A search of the own index does not ask it.
    let of_b =
        |r: &ServiceReply| matches!(r, ServiceReply::Results(r) if r.source == from_b.clone());
    let replies = tray.search_by(TrayRequest::Query, "file", false);
    assert!(!replies.iter().any(of_b), "{replies:?}");

    // Unticked, the machine is not asked.
    svc.peer_node(|n| n.set_on("b", false).unwrap());
    let replies = tray.search("file");
    assert_eq!(replies.len(), 1, "only the end: {replies:?}");
}

#[test]
fn a_newer_question_to_the_machines_takes_the_place_of_the_one_before() {
    let s = Setup::new("newer", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    let slow: net_peer::Answer = std::sync::Arc::new(|key, req| {
        std::thread::sleep(Duration::from_millis(300));
        answers(3)(key, req)
    });
    let b = node("peer-service-newer", "b", slow);
    b.add_peer("svc", &svc.peer_node(|n| n.public_key()).unwrap())
        .unwrap();
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });
    let ask = |id| {
        TrayRequest::AskPeers(Query {
            id,
            text: "file".into(),
            filters: Vec::new(),
            shortcuts: Vec::new(),
            sort: Sort {
                key: SortKey::Name,
                descending: false,
            },
            rows: RowRange { start: 0, end: 100 },
            include_offline: false,
        })
    };
    // Cancelled while it runs: its end comes, its rows do not.
    tray.link.send(&ask(901)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    tray.link.send(&TrayRequest::Cancel { query: 901 }).unwrap();
    assert!(matches!(
        tray.answer(),
        ServiceReply::AllDone { query: 901 }
    ));
    tray.link.send(&ask(902)).unwrap();
    assert!(matches!(tray.answer(), ServiceReply::Results(r) if r.query == 902));
    assert!(matches!(
        tray.answer(),
        ServiceReply::AllDone { query: 902 }
    ));
}

#[test]
fn every_search_asks_the_machines_again_also_one_of_the_same_text() {
    use core_protocol::message::{PeerReply, PeerRequest};
    let s = Setup::new("again", true, false);
    let svc = s.start(Vec::new());
    let mut tray = Tray::connect(&s);
    // One row; two when the order asked for is descending.
    let by_order: net_peer::Answer = std::sync::Arc::new(|_, req| {
        let PeerRequest::Search { id, sort, .. } = req else {
            return None;
        };
        let n = if sort.descending { 2 } else { 1 };
        Some(PeerReply::Rows {
            id: *id,
            total: n as u64,
            rows: super::rows(n),
            text: false,
            files: false,
        })
    });
    let b = node("peer-service-again", "b", by_order);
    b.add_peer("svc", &svc.peer_node(|n| n.public_key()).unwrap())
        .unwrap();
    svc.peer_node(|n| {
        n.add_peer("b", &b.public_key()).unwrap();
        n.add_seen("b", loopback(&b), &b.public_key());
    });
    let found = |replies: Vec<ServiceReply>| {
        let all_done = replies
            .iter()
            .filter(|r| matches!(r, ServiceReply::AllDone { .. }))
            .count();
        assert_eq!(all_done, 1, "{replies:?}");
        replies.into_iter().find_map(|r| match r {
            ServiceReply::Results(r) if matches!(r.source, Source::Peer { .. }) => Some(r.total),
            _ => None,
        })
    };
    assert_eq!(found(tray.search_sorted("file", false)), Some(1));
    assert_eq!(found(tray.search_sorted("file", true)), Some(2));
    // Unpaired: gone from the next search of the same text.
    assert!(svc.peer_node(|n| n.unpair("b").unwrap()).unwrap());
    assert_eq!(found(tray.search_sorted("file", true)), None);
}

#[test]
fn a_paired_machine_is_answered_from_the_index() {
    let s = Setup::new("answer", true, true);
    let svc = s.start(vec![s.drive()]);
    let mut tray = Tray::connect(&s);
    let start = Instant::now();
    while !tray
        .status()
        .sources
        .iter()
        .any(|d| d.state == SourceState::Online && d.entries == 3)
    {
        assert!(start.elapsed() < WAIT, "the drive was not scanned");
        thread::sleep(Duration::from_millis(50));
    }

    let a = node("peer-service-answer", "a", answers(0));
    let (key, at) = svc.peer_node(|n| (n.public_key(), loopback(n))).unwrap();
    a.add_peer("svc", &key).unwrap();
    a.add_seen("svc", at, &key);
    // Not paired on the service's side: no answer.
    assert!(super::ask(&a, LIMIT).is_empty());

    svc.peer_node(|n| n.add_peer("a", &a.public_key()).unwrap());
    let got = super::ask(&a, LIMIT);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].machine, "svc");
    // The search of the tests is "file"; the drive holds no such name.
    assert_eq!(got[0].total, 0);

    let req = core_protocol::message::PeerRequest::Search {
        id: 9,
        rows: 50,
        text: "txt".into(),
        filters: Vec::new(),
        shortcuts: Vec::new(),
        sort: Sort {
            key: SortKey::Name,
            descending: false,
        },
    };
    let got: Vec<_> = a.ask(&req, LIMIT).unwrap().iter().collect();
    assert_eq!(got[0].total, 2);
    let names: Vec<&str> = got[0].rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["alpha.txt", "gamma.txt"]);
    assert!(got[0].rows.iter().all(|r| r.open == RowOpen::Nothing));
}

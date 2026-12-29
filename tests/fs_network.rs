//! Network folders on the test network `cs-net`.
//!
//! Windows: run in the Windows test VM only, by tester, an administrator, on
//! the desktop (the service belongs to the account that is signed in), and
//! connected to `\\192.168.77.1\cs-share`. The service runs inside the
//! test program, its data in `C:\CenterSearch\test\net-share` (made
//! afresh); the share is a source belonging to tester. The test switches
//! the VM's `cs-net` card off and on again.
//!
//! Linux: run in the Linux test VM only, as root, with the share mounted as
//! CIFS at `/mnt/cs-cifs` (read only, from `/etc/fstab`). The service runs
//! inside the test program, its data in
//! `net-share` in the test folder (made afresh). The test makes and
//! removes one file in `/srv/cs-share`, and unmounts and mounts the share
//! again. Two more tests run as an ordinary user: they sign in to the Samba
//! share itself with the account `csshare`, whose password the VM keeps in
//! `/home/tester/samba-password.txt`, one of them over the tray channel.

#![cfg(any(windows, target_os = "linux"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fs_generic::{DriveInfo, DriveSource};
use index_store::{Index, VolumeId, VolumeState};
use service::settings::Source;
use service::{Config, Folders, Log, Service, Settings, SettingsFile, Timing};

/// The share's folders and files.
const ENTRIES: usize = 10_010;
const V: VolumeId = VolumeId(1);

struct NoDrives;

impl DriveSource for NoDrives {
    fn drives(&mut self) -> Vec<DriveInfo> {
        Vec::new()
    }
}

fn entries(index: &Index) -> usize {
    index.volume_stats(V).map_or(0, |(n, _)| n)
}

/// Prints the service's log when the test fails.
struct ShowLog(PathBuf);

impl Drop for ShowLog {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for f in fs::read_dir(&self.0).into_iter().flatten().flatten() {
            println!("--- {}", f.path().display());
            println!("{}", fs::read_to_string(f.path()).unwrap_or_default());
        }
    }
}

fn wait(what: &str, limit: Duration, test: impl Fn() -> bool) {
    let start = Instant::now();
    while !test() {
        assert!(start.elapsed() < limit, "{what}: not within {limit:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{what}: after {:.1} s", start.elapsed().as_secs_f64());
}

fn offline(index: &Index) -> bool {
    matches!(index.state(V), Some(VolumeState::Offline { .. }))
}

fn listed(index: &Index) -> bool {
    index.state(V) == Some(VolumeState::Online) && entries(index) == ENTRIES
}

/// The service, run inside the test program from a fresh folder, with the
/// network folder `place` as its one source, owned by `owner`.
fn start(dir: &Path, place: &str, owner: &str, channel: String, timing: Timing) -> Service {
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap();
    }
    let folders = Folders::under(&dir.join("data"));
    fs::create_dir_all(&folders.settings).unwrap();
    let (mut file, _) = SettingsFile::load(&folders.settings_file());
    file.settings = Settings {
        sources: vec![Source {
            volume: V.0,
            drive: fs_network::key_of(place),
            place: place.into(),
            owner: owner.into(),
            ..Source::default()
        }],
        next_volume: 2,
        ..Settings::default()
    };
    file.save().unwrap();
    let logs = folders.logs.clone().unwrap();
    Service::start(Config {
        folders,
        secure_folders: false,
        channel,
        tray_program: std::env::current_exe().unwrap(),
        drives: Box::new(NoDrives),
        log: Log::to_folder(&logs),
        timing,
        network: std::sync::Arc::new(service::SystemNetwork),
        access: None,
        on_stop_request: None,
        plugins: service::PluginConfig::default(),
        peers: service::PeerConfig::default(),
    })
    .unwrap()
}

#[cfg(windows)]
mod windows {
    use super::*;

    const SHARE: &str = r"\\192.168.77.1\cs-share";

    /// Switches the card with the address 192.168.77.2 off or on, by its name.
    fn card(name: &str, on: bool) {
        let verb = if on { "Enable" } else { "Disable" };
        let done = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!("{verb}-NetAdapter -Name '{name}' -Confirm:$false"),
            ])
            .status()
            .unwrap();
        assert!(done.success(), "{verb} the cs-net card");
    }

    fn card_name() -> String {
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-NetIPAddress -IPAddress 192.168.77.2).InterfaceAlias",
            ])
            .output()
            .unwrap();
        let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        assert!(!name.is_empty(), "no card with 192.168.77.2");
        name
    }

    /// The share is listed as tester, a change made on it is found within
    /// 10 s, it goes offline with its entries while the VM's `cs-net` card is
    /// off, and is listed again once the card is back.
    #[test]
    #[ignore = "Windows test VM only, on its desktop"]
    fn windows_share_is_indexed_followed_and_kept_offline() {
        let owner = fs_network::signed_in()
            .into_iter()
            .next()
            .expect("this account signed in (run on the desktop)");
        let dir = PathBuf::from(r"C:\CenterSearch\test\net-share");
        let svc = start(
            &dir,
            SHARE,
            &owner,
            format!(r"\\.\pipe\CenterSearch-test-net-{}", std::process::id()),
            Timing {
                poll: Duration::from_millis(50),
                network_retry: Duration::from_secs(1),
                restart_first: Duration::from_millis(200),
                restart_max: Duration::from_secs(2),
                ..Timing::default()
            },
        );
        let _show = ShowLog(dir.join("data").join("logs"));
        let index = svc.index().clone();

        wait("listed", Duration::from_secs(120), || listed(&index));

        let new = format!(r"{SHARE}\cs-new-file.txt");
        {
            let _as = fs_network::act_as(&owner).unwrap();
            fs::write(&new, b"x").unwrap();
        }
        wait("a new file found", Duration::from_secs(10), || {
            entries(&index) == ENTRIES + 1
        });
        {
            let _as = fs_network::act_as(&owner).unwrap();
            fs::remove_file(&new).unwrap();
        }
        wait("the file gone", Duration::from_secs(10), || {
            entries(&index) == ENTRIES
        });

        let name = card_name();
        card(&name, false);
        let gone = std::panic::catch_unwind(|| {
            wait("offline", Duration::from_secs(180), || offline(&index))
        });
        let kept = entries(&index);
        card(&name, true);
        assert!(gone.is_ok(), "never offline");
        assert_eq!(kept, ENTRIES, "entries kept while offline");
        wait("back", Duration::from_secs(180), || listed(&index));
        svc.stop();
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::os::unix::fs::MetadataExt;

    use channel::Framed;
    use core_protocol::handshake::{Hello, HelloReply, Role};
    use core_protocol::images::Password;
    use core_protocol::message::{ServiceReply, ShareSignIn, SourceStatus, TrayRequest};

    use super::*;

    const MOUNT: &str = "/mnt/cs-cifs";
    const SERVED: &str = "/srv/cs-share";

    fn run(program: &str, arg: &str) {
        let done = Command::new(program).arg(arg).status().unwrap();
        assert!(done.success(), "{program} {arg}");
    }

    /// The CIFS mount is listed, a file made on the server is found after
    /// the next scheduled rescan (5 minutes of 1 s each), and the source
    /// goes offline with its entries while the mount is gone, and is listed
    /// again once it is back.
    #[test]
    #[ignore = "Linux test VM only, as root, with the share mounted"]
    fn linux_mount_is_indexed_rescanned_and_kept_offline() {
        let mounts = fs_network::system_mounts();
        assert!(
            fs_network::mount_of(&mounts, Path::new(MOUNT)).is_some(),
            "{MOUNT} is not a network mount: mount it first"
        );
        // Run as root (user id 0), as the installed service runs.
        let owner = "0";
        let dir = centersearch_tests::small().join("net-share");
        let svc = start(
            &dir,
            MOUNT,
            owner,
            dir.join("tray.sock").to_string_lossy().into_owned(),
            Timing {
                poll: Duration::from_millis(50),
                network_retry: Duration::from_secs(1),
                restart_first: Duration::from_millis(200),
                restart_max: Duration::from_secs(2),
                rescan_minute: Duration::from_secs(1),
                ..Timing::default()
            },
        );
        let _show = ShowLog(dir.join("data").join("logs"));
        let index = svc.index().clone();

        wait("listed", Duration::from_secs(120), || listed(&index));

        let new = Path::new(SERVED).join("cs-new-file.txt");
        fs::write(&new, b"x").unwrap();
        let found = std::panic::catch_unwind(|| {
            wait("a new file found", Duration::from_secs(60), || {
                entries(&index) == ENTRIES + 1
            })
        });
        fs::remove_file(&new).unwrap();
        assert!(found.is_ok(), "the new file not found");
        wait("the file gone", Duration::from_secs(60), || {
            entries(&index) == ENTRIES
        });

        run("umount", MOUNT);
        let gone = std::panic::catch_unwind(|| {
            wait("offline", Duration::from_secs(60), || offline(&index))
        });
        let kept = entries(&index);
        run("mount", MOUNT);
        assert!(gone.is_ok(), "never offline");
        assert_eq!(kept, ENTRIES, "entries kept while offline");
        wait("back", Duration::from_secs(60), || listed(&index));
        svc.stop();
    }

    const SHARE: &str = r"\\192.168.77.1\cs-share";

    /// The test program as the window.
    struct Tray(Framed<ServiceReply>, u64);

    impl Tray {
        fn connect(channel: &str) -> Self {
            let mut hello: Framed<HelloReply> = Framed::new(channel::connect(channel).unwrap());
            hello.send(&Hello::new(Role::Tray, "test")).unwrap();
            let reply = hello.wait(Duration::from_secs(5)).unwrap();
            assert_eq!(reply, HelloReply::Accepted);
            Self(hello.switch().unwrap(), 0)
        }

        fn ask(&mut self, make: impl FnOnce(u64) -> TrayRequest) -> ServiceReply {
            self.1 += 1;
            self.0.send(&make(self.1)).unwrap();
            loop {
                match self.0.wait(Duration::from_secs(30)).unwrap() {
                    ServiceReply::Notice(_) => {}
                    reply => return reply,
                }
            }
        }

        fn source(&mut self) -> Option<SourceStatus> {
            match self.ask(|id| TrayRequest::Status { id }) {
                ServiceReply::Status(s) => s.sources.into_iter().next(),
                other => panic!("not a status: {other:?}"),
            }
        }

        fn add(&mut self, path: &str, sign_in: Option<ShareSignIn>) -> ServiceReply {
            let path = path.to_owned();
            self.ask(|id| TrayRequest::AddNetworkFolder { id, path, sign_in })
        }
    }

    fn message(reply: ServiceReply) -> String {
        match reply {
            ServiceReply::Refused { message, .. } => message,
            ServiceReply::SignInNeeded { message, .. } => format!("sign in: {message}"),
            other => panic!("not refused: {other:?}"),
        }
    }

    fn mounted() -> Vec<String> {
        let ours = fs_network::system_mounts().into_iter().map(|m| m.point);
        ours.filter(|p| p.starts_with(&fs_network::net_dir()))
            .collect()
    }

    /// What a folder shows.
    fn names(folder: &str) -> Vec<String> {
        let all = fs::read_dir(folder).unwrap();
        all.map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// What `sudo` runs, for the server's side of a test.
    fn as_root(args: &[&str]) {
        let done = Command::new("sudo").arg("-n").args(args).status().unwrap();
        assert!(done.success(), "{args:?}");
    }

    fn open(share: &str, password: &str) -> Result<fs_network::Folder, fs_network::Problem> {
        let folder = fs_network::folder_at(share, &[]).unwrap();
        let sign_in = fs_network::SignIn {
            user: "csshare".into(),
            password: password.to_owned().into(),
        };
        let away = std::sync::atomic::AtomicBool::new(false);
        fs_network::open(&folder, "", Some(&sign_in), true, &away).map(|_| folder)
    }

    /// A share is a folder like any other for the user's programs, and for
    /// nobody else: read, saved to, renamed in and deleted from. With its
    /// server gone every question is answered within the time limits, and
    /// it works again once the server is back.
    #[test]
    #[ignore = "Linux test VM only, as an ordinary user, with the Samba share"]
    fn linux_share_is_a_folder_of_the_user() {
        let password = fs::read_to_string("/home/tester/samba-password.txt").unwrap();
        let password = password.trim();
        assert_eq!(
            open(SHARE, "wrong").unwrap_err(),
            fs_network::Problem::SignIn
        );
        let folder = open(SHARE, password).unwrap();
        let top = Path::new(&folder.path);
        let start = Instant::now();
        let (mut files, mut todo) = (0, vec![top.to_path_buf()]);
        while let Some(at) = todo.pop() {
            for f in fs::read_dir(at).unwrap() {
                let f = f.unwrap();
                files += 1;
                if f.metadata().unwrap().is_dir() {
                    todo.push(f.path());
                }
            }
        }
        println!("{files} listed in {:?}", start.elapsed());
        assert!(files >= 10_000);
        let md = fs::metadata(top).unwrap();
        assert_eq!(md.mode() & 0o777, 0o700);
        let as_other = |who: &str| {
            let ls = ["-n", "-u", who, "ls", &folder.path];
            let done = Command::new("sudo").args(ls).output().unwrap();
            assert!(!done.status.success(), "{who} can read it");
        };
        as_other("nobody");
        as_other("root");

        let own = top.join("cstrial-folder");
        fs::create_dir(&own).unwrap();
        let text: Vec<u8> = (0..3_000_001u32).map(|n| (n % 251) as u8).collect();
        let file = own.join("Grün 図.bin");
        fs::write(&file, &text).unwrap();
        assert!(fs::read(&file).unwrap() == text, "read as written");
        // Saved shorter over the old one, as editors do.
        let new = own.join("new.tmp");
        fs::write(&new, b"short").unwrap();
        fs::rename(&new, &file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"short");
        assert!(!new.exists());
        let names = fs::read_dir(&own).unwrap().count();
        assert_eq!(names, 1);

        as_root(&["systemctl", "stop", "smbd"]);
        let start = Instant::now();
        let away = fs::read_dir(&own).is_err() && fs::read(&file).is_err();
        let took = start.elapsed();
        as_root(&["systemctl", "start", "smbd"]);
        assert!(away && took < Duration::from_secs(20), "{away} {took:?}");
        wait("the share back", Duration::from_secs(30), || {
            fs::read(&file).is_ok_and(|t| t == b"short")
        });
        fs::remove_dir_all(&own).unwrap();

        // A share that wants everything encrypted (made for this run).
        let sealed = open(r"\\192.168.77.1\cstrial-sealed", password).unwrap();
        assert!(fs::read_dir(&sealed.path).unwrap().count() > 0);
        fs_network::close_others(&[]);
        assert!(!top.exists());
    }

    /// A share with a password: refused without it, with a wrong one and for
    /// a folder that is not there; added with the right one, connected for
    /// its owner only, kept over a restart when remembered, asked for again
    /// when not, and disconnected when removed.
    #[test]
    #[ignore = "Linux test VM only, as an ordinary user, with the Samba share"]
    fn linux_share_is_signed_in_to_and_remembered() {
        let password = fs::read_to_string("/home/tester/samba-password.txt")
            .unwrap()
            .trim()
            .to_owned();
        let sign_in = |password: &str, remember| {
            Some(ShareSignIn {
                user: "csshare".into(),
                password: Password(password.into()),
                remember,
            })
        };
        let dir = centersearch_tests::small().join("net-sign-in");
        let _ = fs::remove_dir_all(&dir);
        let folders = Folders::under(&dir.join("data"));
        fs::create_dir_all(&folders.settings).unwrap();
        let socket = dir.join("tray.sock").to_string_lossy().into_owned();
        let logs = folders.logs.clone().unwrap();
        let start = || {
            Service::start(Config {
                folders: folders.clone(),
                secure_folders: false,
                channel: socket.clone(),
                tray_program: channel::current_program().unwrap(),
                drives: Box::new(NoDrives),
                network: std::sync::Arc::new(service::SystemNetwork),
                access: None,
                log: Log::to_folder(&logs),
                timing: Timing {
                    poll: Duration::from_millis(50),
                    network_retry: Duration::from_secs(1),
                    ..Timing::default()
                },
                on_stop_request: None,
                plugins: service::PluginConfig::default(),
                peers: service::PeerConfig::default(),
            })
            .unwrap()
        };
        let _show = ShowLog(logs.clone());
        let svc = start();
        let mut tray = Tray::connect(&socket);

        let not_there = message(tray.add(r"\\cs-nowhere.invalid\x", None));
        assert!(not_there.contains("not found"), "{not_there}");
        assert_eq!(message(tray.add(SHARE, None)), "sign in: ");
        let wrong = message(tray.add(SHARE, sign_in("wrong,uid=1", false)));
        assert_eq!(wrong, "sign in: The username or password is wrong.");
        let missing = format!(r"{SHARE}\not-there");
        let missing = message(tray.add(&missing, sign_in(&password, false)));
        assert!(missing.contains("does not exist"), "{missing}");
        assert!(tray.source().is_none(), "nothing was added");
        assert!(mounted().is_empty(), "{:?}", mounted());

        let done = tray.add(SHARE, sign_in(&password, true));
        assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
        let index = svc.index().clone();
        wait("listed", Duration::from_secs(60), || listed(&index));
        let source = tray.source().unwrap();
        assert_eq!(source.root, SHARE);
        let point = format!("{}/192.168.77.1/cs-share", fs_network::net_dir());
        assert_eq!(mounted(), [fs_network::net_dir()]);
        let mode = fs::metadata(&point).unwrap();
        assert_eq!(mode.mode() & 0o777, 0o700);
        assert_eq!(mode.uid().to_string(), channel::current_user().unwrap());
        let as_other = Command::new("sudo")
            .args(["-n", "-u", "nobody", "ls", &point])
            .output()
            .unwrap();
        assert!(!as_other.status.success(), "another account can read it");
        let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
        assert!(!mounts.contains(&password), "the password is in the mounts");
        // Files open and save through the connection.
        let new = Path::new(&point).join("cs-new-file.txt");
        fs::write(&new, b"x").unwrap();
        fs::remove_file(&new).unwrap();
        let kept = fs::read_to_string(folders.settings_file()).unwrap();
        assert!(kept.contains("csshare") && !kept.contains(&password));

        // Remembered: connected again without a question.
        drop(tray);
        svc.stop();
        assert!(mounted().is_empty(), "disconnected at the stop");
        let svc = start();
        let index = svc.index().clone();
        wait("listed after a restart", Duration::from_secs(60), || {
            listed(&index)
        });

        // Signed in to again without remembering: asked for after a restart,
        // with the entries kept, and not tried over and over.
        let mut tray = Tray::connect(&socket);
        let again = |sign_in| {
            move |id| TrayRequest::SignInToNetworkFolder {
                id,
                volume: source.volume,
                sign_in,
            }
        };
        let done = tray.ask(again(sign_in(&password, false)));
        assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
        drop(tray);
        svc.stop();
        let kept = fs::read_to_string(folders.settings_file()).unwrap();
        assert!(!kept.contains("csshare"), "forgotten");
        let svc = start();
        let mut tray = Tray::connect(&socket);
        let since = Instant::now();
        while !tray.source().unwrap().sign_in_needed {
            assert!(since.elapsed() < Duration::from_secs(20), "never asked");
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(tray.source().unwrap().entries, ENTRIES as u64);
        let done = tray.ask(again(sign_in(&password, false)));
        assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
        let index = svc.index().clone();
        wait("listed after signing in", Duration::from_secs(60), || {
            listed(&index)
        });

        let volume = source.volume;
        let remove = |tray: &mut Tray, volume| {
            let done = tray.ask(|id| TrayRequest::RemoveSource { id, volume });
            assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
        };
        remove(&mut tray, volume);
        // Its connection is not there for whoever adds the share next.
        assert_eq!(message(tray.add(SHARE, None)), "sign in: ");

        // A folder inside, then at once the whole share, and the reverse:
        // nothing is made or removed on the server.
        let empty = Path::new(SERVED).join("cs-empty");
        let typo = Path::new(SERVED).join("cs-typo");
        as_root(&["mkdir", "-p", empty.to_str().unwrap()]);
        let add = |tray: &mut Tray, path: &str| {
            let done = tray.add(path, sign_in(&password, false));
            assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
            tray.source().unwrap().volume
        };
        let inner = add(&mut tray, &format!(r"{SHARE}\cs-empty"));
        remove(&mut tray, inner);
        let outer = add(&mut tray, SHARE);
        std::thread::sleep(Duration::from_millis(2500));
        let kept = empty.is_dir();
        remove(&mut tray, outer);

        // The share takes the place of the folder on it, which stays
        // connected when the share cannot be.
        let inner = add(&mut tray, &format!(r"{SHARE}\cs-empty"));
        let wrong = message(tray.add(SHARE, sign_in("wrong", false)));
        assert!(wrong.contains("wrong"), "{wrong}");
        wait("the folder alone", Duration::from_secs(10), || {
            names(&point) == ["cs-empty"]
        });
        let done = tray.add(SHARE, sign_in(&password, false));
        assert!(matches!(done, ServiceReply::Done { .. }), "{done:?}");
        assert!(names(&point).len() > 1);
        let since = Instant::now();
        while tray.source().unwrap().volume == inner {
            assert!(since.elapsed() < Duration::from_secs(30), "never replaced");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(names(&point).len() > 1);
        let outer = tray.source().unwrap().volume;
        std::thread::sleep(Duration::from_millis(2500));
        remove(&mut tray, outer);

        let missing = format!(r"{SHARE}\cs-typo");
        let missing = message(tray.add(&missing, sign_in(&password, false)));
        let made = typo.exists();
        as_root(&["rmdir", empty.to_str().unwrap()]);
        if made {
            as_root(&["rmdir", typo.to_str().unwrap()]);
        }
        assert!(kept, "an empty folder on the server was removed");
        assert!(!made, "a folder was made on the server");
        assert!(missing.contains("does not exist"), "{missing}");
        wait("disconnected", Duration::from_secs(10), || {
            mounted().is_empty()
        });
        drop(tray);
        svc.stop();
    }
}

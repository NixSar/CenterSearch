use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use super::*;

const NAME: &str = "installer.bin";
/// The server does not tell the size of this one.
const NO_HEAD: &str = "no-size.bin";

fn hex(bytes: &[u8]) -> String {
    let sum = Sha256::digest(bytes);
    sum.iter().map(|b| format!("{b:02x}")).collect()
}

/// An empty test folder.
fn folder(name: &str) -> PathBuf {
    let folder = test_folders::small()
        .join("unit")
        .join("ui-tray")
        .join(format!("update-{name}"));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A release on this computer, in GitHub's place: each address leads on to
/// the file, as there.
struct Server {
    address: String,
}

impl Server {
    /// `stands`: it sends half of the installer and then stands still.
    fn start(sums: String, file: Vec<u8>, stands: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (sums, file) = (sums.clone(), file.clone());
                std::thread::spawn(move || answer(stream, &sums, &file, stands));
            }
        });
        Self { address }
    }
}

fn answer(mut stream: TcpStream, sums: &str, file: &[u8], stands: bool) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    let asked = lines.next().unwrap().unwrap();
    // The rest of what it asks, up to the empty line.
    while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
    let mut words = asked.split(' ');
    let (head, path) = (words.next() == Some("HEAD"), words.next().unwrap());
    let (state, more, body) = match path.strip_prefix("/files/") {
        None if path.starts_with("/v1.2.3/") => {
            let name = path.trim_start_matches("/v1.2.3/");
            (
                "302 Found",
                format!("Location: /files/{name}\r\n"),
                &b""[..],
            )
        }
        Some(SUMS) => ("200 OK", String::new(), sums.as_bytes()),
        Some(NO_HEAD) if head => ("403 Forbidden", String::new(), &b""[..]),
        Some(NAME | NO_HEAD) => ("200 OK", String::new(), file),
        _ => ("404 Not Found", String::new(), &b"nothing"[..]),
    };
    let headers = format!(
        "HTTP/1.1 {state}\r\nContent-Length: {}\r\n{more}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(headers.as_bytes());
    if head {
        return;
    }
    if stands && path.ends_with(NAME) {
        let _ = stream.write_all(&body[..body.len() / 2]);
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    let _ = stream.write_all(body);
}

struct Tried {
    done: Result<PathBuf, Failed>,
    shared: Arc<Shared>,
    folder: PathBuf,
}

fn try_it(name: &str, server: &Server, shared: Arc<Shared>, file: &str) -> Tried {
    let folder = folder(name);
    let get = Get {
        curl: &updates::curl().expect("curl is part of the system"),
        releases: &Releases {
            address: &server.address,
            protocols: "=http",
        },
        shared: &shared,
        wake: &|| (),
    };
    let done = get.installer("1.2.3", file, &folder);
    Tried {
        done,
        shared,
        folder,
    }
}

fn bytes() -> Vec<u8> {
    (0..300_000u32).map(|n| (n % 251) as u8).collect()
}

#[test]
fn an_installer_with_the_right_checksum_is_downloaded() {
    let sums = format!("{}  other.exe\n{}  {NAME}\n", hex(b"other"), hex(&bytes()));
    let server = Server::start(sums, bytes(), false);
    let tried = try_it("right", &server, Arc::default(), NAME);
    let file = tried.done.unwrap();
    assert_eq!(file, tried.folder.join(NAME));
    assert_eq!(fs::read(file).unwrap(), bytes());
    assert_eq!(tried.shared.percent.load(Ordering::Relaxed), 100);
}

#[test]
fn a_file_that_is_not_the_one_of_the_release_is_deleted() {
    let sums = format!("{}  {NAME}\n", hex(b"the right one"));
    let server = Server::start(sums, bytes(), false);
    let tried = try_it("damaged", &server, Arc::default(), NAME);
    assert_eq!(tried.done, Err(Failed::Damaged));
    let how = ended(Err(Failed::Damaged), &tried.shared, &tried.folder);
    assert_eq!(how, Ended::Failed(Failed::Damaged));
    assert!(!tried.folder.exists());

    // One the list does not name is not even asked for.
    let server = Server::start(format!("{}  other\n", hex(&bytes())), bytes(), false);
    let tried = try_it("not-listed", &server, Arc::default(), NAME);
    assert_eq!(tried.done, Err(Failed::Damaged));
    assert_eq!(fs::read_dir(&tried.folder).unwrap().count(), 0);
}

#[test]
fn a_release_that_cannot_be_reached_fails() {
    // No such file there.
    let server = Server::start(format!("{}  gone\n", hex(b"x")), bytes(), false);
    let tried = try_it("gone", &server, Arc::default(), "gone");
    assert_eq!(tried.done, Err(Failed::Download));
    // Nobody answers.
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", free.local_addr().unwrap());
    drop(free);
    let nobody = Server { address };
    let tried = try_it("nobody", &nobody, Arc::default(), NAME);
    assert_eq!(tried.done, Err(Failed::Download));
}

#[test]
fn only_the_given_protocol_is_used() {
    let sums = format!("{}  {NAME}\n", hex(&bytes()));
    let server = Server::start(sums, bytes(), false);
    let get = Get {
        curl: &updates::curl().unwrap(),
        releases: &Releases {
            address: &server.address,
            protocols: GITHUB.protocols,
        },
        shared: &Shared::default(),
        wake: &|| (),
    };
    let done = get.installer("1.2.3", NAME, &folder("protocol"));
    assert_eq!(done, Err(Failed::Download), "http is refused");
    assert!(GITHUB.address.starts_with("https://"));
    assert!(GITHUB.address.starts_with(updates::PROJECT));
}

#[test]
fn a_cancelled_download_ends_at_once_and_leaves_nothing() {
    let sums = format!("{}  {NAME}\n", hex(&bytes()));
    let server = Server::start(sums, bytes(), true);
    let shared = Arc::new(Shared::default());
    let own = shared.clone();
    let since = Instant::now();
    let cancels = std::thread::spawn(move || {
        while own.percent.load(Ordering::Relaxed) == 0 && since.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(10));
        }
        own.cancel();
    });
    let tried = try_it("cancel", &server, shared, NAME);
    cancels.join().unwrap();
    assert!(since.elapsed() < Duration::from_secs(15), "it did not wait");
    assert!(tried.shared.percent.load(Ordering::Relaxed) >= 1);
    let how = ended(tried.done.map(drop), &tried.shared, &tried.folder);
    assert_eq!(how, Ended::Cancelled);
    assert!(!tried.folder.exists());

    // Cancelled before anything is asked.
    let shared = Arc::new(Shared::default());
    shared.cancel();
    let get = Get {
        curl: &updates::curl().unwrap(),
        releases: &Releases {
            address: &server.address,
            protocols: "=http",
        },
        shared: &shared,
        wake: &|| (),
    };
    let since = Instant::now();
    let done = get.run(&[&format!("{}/files/{NAME}", server.address)], |_| Ok(()));
    assert_eq!(done, Err(Failed::Download));
    assert!(since.elapsed() < Duration::from_secs(15), "it did not wait");
}

#[test]
fn a_server_that_does_not_tell_the_size_is_no_failure() {
    let sums = format!("{}  {NO_HEAD}\n", hex(&bytes()));
    let server = Server::start(sums, bytes(), false);
    let tried = try_it("no-size", &server, Arc::default(), NO_HEAD);
    assert_eq!(fs::read(tried.done.unwrap()).unwrap(), bytes());
    assert_eq!(tried.shared.percent.load(Ordering::Relaxed), 0);
}

#[test]
fn a_file_that_cannot_be_saved_is_told() {
    let sums = format!("{}  {NAME}\n", hex(&bytes()));
    let server = Server::start(sums, bytes(), false);
    let get = Get {
        curl: &updates::curl().unwrap(),
        releases: &Releases {
            address: &server.address,
            protocols: "=http",
        },
        shared: &Shared::default(),
        wake: &|| (),
    };
    let nowhere = folder("save").join("not there");
    assert_eq!(get.installer("1.2.3", NAME, &nowhere), Err(Failed::Save));
}

#[test]
fn the_window_is_woken_for_each_new_percent_only() {
    let woken = AtomicUsize::new(0);
    let shared = Shared::default();
    let get = Get {
        curl: Path::new(""),
        releases: &GITHUB,
        shared: &shared,
        wake: &|| {
            woken.fetch_add(1, Ordering::Relaxed);
        },
    };
    for got in 0..=1000 {
        get.show(got, Some(1000));
    }
    assert_eq!(woken.load(Ordering::Relaxed), 100);
    get.show(5, None);
    get.show(2000, Some(1000));
    assert_eq!(shared.percent.load(Ordering::Relaxed), 100);
}

#[test]
fn a_checksum_is_read_from_the_list() {
    let sum = hex(b"x");
    let list = format!("{sum}  a.exe\r\n{sum} *b.exe\nshort  c.exe\n{sum}  a.exe.txt\n");
    let wanted: [u8; 32] = Sha256::digest(b"x").into();
    assert_eq!(sum_of(&list, "a.exe"), Some(wanted));
    assert_eq!(sum_of(&list, "b.exe"), Some(wanted));
    for none in ["c.exe", "exe", "", "d.exe"] {
        assert_eq!(sum_of(&list, none), None, "{none}");
    }
    let not_hex = format!("{}  a.exe", "é".repeat(32));
    assert_eq!(sum_of(&not_hex, "a.exe"), None);
}

#[test]
fn the_size_is_that_of_the_last_answer() {
    let first = "HTTP/1.1 302 Found\r\nContent-Length: 7\r\n\r\n";
    let last = "HTTP/2 200\r\ncontent-length: 1234\r\n\r\n";
    assert_eq!(size_in(&format!("{first}{last}")), Some(1234));
    assert_eq!(size_in(&format!("{first}HTTP/2 200\r\n\r\n")), None);
}

#[test]
fn downloads_are_deleted_once_they_are_installed() {
    let all = folder("clear");
    for name in ["999.0.0-1", "1.0.0-2", "something"] {
        fs::create_dir(all.join(name)).unwrap();
        fs::write(all.join(name).join("file"), "x").unwrap();
    }
    let installed = new_folder(&all, updates::VERSION).unwrap();
    clear(&all, |version| !updates::is_newer(version));
    assert!(!installed.exists());
    let left: Vec<_> = fs::read_dir(&all)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    // "something" is no download: it is left alone.
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(all.join("999.0.0-1").exists() && all.join("something/file").exists());
    clear(&all, |_| true);
    assert!(!all.join("999.0.0-1").exists() && all.join("something/file").exists());
    fs::remove_dir_all(all.join("something")).unwrap();
    clear(&all, |_| true);
    assert!(!all.exists());
    clear(&all, |_| true);
}

#[test]
fn only_the_folders_of_downloads_are_known() {
    assert_eq!(version_of("1.2.0-17"), Some("1.2.0"));
    for other in [
        "1.2.0",
        "1.2.0-",
        "-17",
        "My files-2",
        "1.2.0-17-copy",
        "Photos",
    ] {
        assert_eq!(version_of(other), None, "{other}");
    }
}

#[test]
fn this_system_has_the_installer_the_release_names() {
    let name = installer("1.2.3").unwrap();
    let wanted = match (cfg!(windows), cfg!(target_arch = "aarch64")) {
        (true, false) => "CenterSearch-1.2.3-windows-x64.exe",
        (true, true) => "CenterSearch-1.2.3-windows-arm64.exe",
        (false, _) => "centersearch-1.2.3-linux-x64.tar.gz",
    };
    assert_eq!(name, wanted);
    let windows = include_str!("../../../../packaging/windows/CenterSearch.iss");
    assert!(windows.contains("OutputBaseFilename=CenterSearch-{#Version}-windows-{#Arch}"));
    let linux = include_str!("../../../../packaging/linux/packages.sh");
    assert!(linux.contains("name=\"centersearch-$(bash packaging/version.sh)-linux-x64\""));
    assert!(linux.contains("$out/$name.tar.gz"));
}

#[test]
fn a_download_tells_how_it_ended() {
    let waits = |shared: &Shared| {
        let since = Instant::now();
        while !shared.is_cancelled() && since.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(5));
        }
        shared.is_cancelled()
    };
    let (tell, told) = mpsc::channel();
    let download = Download::with(
        "1.2.3",
        || (),
        move |version, shared, _| {
            assert_eq!(version, "1.2.3");
            assert!(waits(shared));
            let _ = tell.send(());
            Ended::Cancelled
        },
    );
    let download = download.unwrap();
    assert_eq!(download.ended(), None);
    download.cancel();
    told.recv_timeout(Duration::from_secs(20)).unwrap();
    let since = Instant::now();
    let how = loop {
        match download.ended() {
            None if since.elapsed().as_secs() < 10 => std::thread::yield_now(),
            how => break how,
        }
    };
    assert_eq!(how, Some(Ended::Cancelled));

    // The window goes only when CenterSearch is quit; on Linux also when it
    // is hidden.
    if cfg!(windows) {
        let (tell, told) = mpsc::channel();
        let download = Download::with(
            "1.2.3",
            || (),
            move |_, shared, _| {
                let _ = tell.send(waits(shared));
                Ended::Cancelled
            },
        );
        drop(download);
        assert_eq!(told.recv_timeout(Duration::from_secs(20)), Ok(true));
    }
}

#[cfg(not(windows))]
mod linux {
    use super::*;

    #[test]
    fn an_installer_that_is_open_keeps_its_files() {
        let all = folder("open").canonicalize().unwrap();
        let open = new_folder(&all, "1.2.3").unwrap();
        let program = open.join("installer");
        fs::copy("/bin/sleep", &program).unwrap();
        let mut runs = Command::new(&program).arg("30").spawn().unwrap();
        // The system tells which program runs a moment after it started.
        let since = Instant::now();
        while !is_open(&open) && since.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(5));
        }
        clear(&all, |_| true);
        let kept = program.exists();
        runs.kill().unwrap();
        runs.wait().unwrap();
        assert!(kept);
        clear(&all, |_| true);
        assert!(!all.exists());
    }

    #[test]
    fn cancelled_while_it_is_unpacked_it_is_not_opened() {
        let folder = folder("cancel-unpack");
        let name = "centersearch-1.2.3-linux-x64";
        fs::create_dir(folder.join(name)).unwrap();
        // Were it opened, it would leave a file.
        let setup = folder.join(name).join("centersearch-setup");
        fs::write(&setup, "#!/bin/sh\ntouch \"$0-opened\"\n").unwrap();
        let package = folder.join(format!("{name}.tar.gz"));
        let mut tar = Command::new("/usr/bin/tar");
        tar.arg("-czf")
            .arg(&package)
            .arg("-C")
            .arg(&folder)
            .arg(name);
        assert!(tar.status().unwrap().success());
        let shared = Shared::default();
        shared.cancel();
        assert_eq!(open_installer(&package, &shared), Err(Failed::Open));
        assert_eq!(fs::read_dir(folder.join(name)).unwrap().count(), 1);
    }

    #[test]
    fn the_installer_of_a_package_is_unpacked() {
        let folder = folder("unpack");
        let name = "centersearch-1.2.3-linux-x64";
        fs::create_dir(folder.join(name)).unwrap();
        fs::write(folder.join(name).join("centersearch-setup"), "x").unwrap();
        let package = folder.join(format!("{name}.tar.gz"));
        let packed = Command::new("/usr/bin/tar")
            .arg("-czf")
            .arg(&package)
            .arg("-C")
            .arg(&folder)
            .arg(name)
            .status();
        assert!(packed.unwrap().success());
        fs::remove_dir_all(folder.join(name)).unwrap();
        let setup = unpack(&package).unwrap();
        assert_eq!(setup, folder.join(name).join("centersearch-setup"));
        assert!(setup.is_file());

        fs::write(&package, "no package").unwrap();
        assert!(unpack(&package).is_err());
    }

    #[test]
    fn the_installer_shows_its_window_in_a_scope_of_its_own() {
        let setup = Path::new("/a b/centersearch-setup");
        let args = |command: &Command| -> Vec<String> {
            let args = command.get_args();
            args.map(|a| a.to_str().unwrap().to_owned()).collect()
        };
        // Any program that is there stands for systemd-run.
        let command = in_own_scope(setup, Path::new("/bin/sh"));
        assert_eq!(
            args(&command)[4..],
            ["--", "/a b/centersearch-setup", "--window"]
        );
        let command = in_own_scope(setup, Path::new("/nowhere/systemd-run"));
        assert_eq!(command.get_program(), setup);
        assert_eq!(args(&command), ["--window"]);
    }
}

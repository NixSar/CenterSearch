use super::*;

fn is_png(ending: &str) -> bool {
    ending == "png"
}

fn folders() -> Vec<String> {
    vec!["/photos".to_string()]
}

#[test]
fn an_image_inside_an_added_folder_passes() {
    let folders = folders();
    let (folder, extension) = check("/photos/2026/a.PNG", &folders, &is_png).unwrap();
    assert_eq!(folder, "/photos");
    assert_eq!(extension, "png");
}

#[test]
fn a_path_outside_every_added_folder_is_refused() {
    assert_eq!(
        check("/other/a.png", &folders(), &is_png),
        Err(Refused::Outside)
    );
    assert_eq!(check("/photos/a.png", &[], &is_png), Err(Refused::Outside));
}

#[test]
fn a_path_that_steps_up_or_stays_is_refused() {
    for path in [
        "/photos/../etc/a.png",
        "/photos/x/../../a.png",
        "/photos/./a.png",
        "/photos//a.png",
    ] {
        assert_eq!(
            check(path, &folders(), &is_png),
            Err(Refused::Outside),
            "{path}"
        );
    }
}

#[test]
fn a_file_of_another_kind_is_refused() {
    assert_eq!(
        check("/photos/a.txt", &folders(), &is_png),
        Err(Refused::NotRead)
    );
}

#[test]
fn each_refusal_says_why_without_a_path() {
    for (refused, text) in [
        (Refused::Outside, "not inside a folder worked on"),
        (Refused::NotRead, "not a kind of file it reads"),
        (Refused::Link, "a link"),
        (Refused::NotAFile, "not a plain file"),
        (Refused::TooLarge, "too large"),
        (Refused::Gone, "not there"),
        (Refused::NoAccess, "no access"),
        (Refused::OnlineOnly, "only online"),
        (Refused::InUse, "in use by another program"),
        (Refused::Fault, "cannot be opened"),
    ] {
        assert_eq!(refused.to_string(), text);
    }
}

#[test]
fn an_error_of_the_system_says_what_became_of_the_file() {
    let sorted = |code| Refused::of(&std::io::Error::from_raw_os_error(code));
    #[cfg(windows)]
    let table = [
        (2, Refused::Gone),
        (3, Refused::Gone),
        (5, Refused::NoAccess),
        (32, Refused::InUse),
        (33, Refused::InUse),
        (358, Refused::OnlineOnly),
        (362, Refused::OnlineOnly),
        (395, Refused::OnlineOnly),
        (404, Refused::OnlineOnly),
        // Not of a cloud file.
        (367, Refused::Fault),
        (376, Refused::Fault),
        (1117, Refused::Fault),
    ];
    #[cfg(target_os = "linux")]
    let table = [
        (libc::ENOENT, Refused::Gone),
        (libc::ENOTDIR, Refused::Gone),
        (libc::EACCES, Refused::NoAccess),
        (libc::EPERM, Refused::NoAccess),
        (libc::EBUSY, Refused::InUse),
        (libc::EWOULDBLOCK, Refused::InUse),
        (libc::ELOOP, Refused::Link),
        (libc::EIO, Refused::Fault),
    ];
    for (code, refused) in table {
        assert_eq!(sorted(code), refused, "{code}");
    }
}

#[test]
fn files_of_a_whole_drive_are_looked_for_from_its_root() {
    if cfg!(windows) {
        // "C:a.png" would be looked for in the current folder of C:.
        assert_eq!(top("C:\\").join("a.png").as_os_str(), "C:\\a.png");
        assert_eq!(top("C:\\x\\").join("a.png").as_os_str(), "C:\\x\\a.png");
    } else {
        assert_eq!(top("/").join("a.png").as_os_str(), "/a.png");
        assert_eq!(top("/x/").join("a.png").as_os_str(), "/x/a.png");
    }
}

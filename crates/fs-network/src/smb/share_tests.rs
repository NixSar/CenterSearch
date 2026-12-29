use std::collections::HashSet;

use super::super::change::Make;
use super::*;

fn entry(name: &str, attributes: u32, tag: u32, last: bool) -> Vec<u8> {
    let name = utf16(name);
    let len = (94 + name.len()).next_multiple_of(8);
    let mut out = Out::default()
        .u32(if last { 0 } else { len as u32 })
        .u32(0)
        .u64(1)
        .u64(2)
        .u64(3)
        .u64(4)
        .u64(5)
        .u64(8)
        .u32(attributes)
        .u32(name.len() as u32)
        .u32(tag)
        .bytes(&[0; 26])
        .bytes(&name)
        .0;
    out.resize(len, 0);
    out
}

#[test]
fn a_listing_is_read_and_a_damaged_one_refused() {
    let list = [
        entry("..", FOLDER, 0, false),
        entry("Grün.txt", 0x20, 0, false),
        entry("linked", FOLDER | REPARSE, LINKS[0], true),
    ]
    .concat();
    let mut out = Vec::new();
    entries(&list, &mut out).unwrap();
    let names: Vec<_> = out.iter().map(|f| (f.name.as_str(), f.link)).collect();
    assert_eq!(names, [("Grün.txt", false), ("linked", true)]);
    let f = &out[0];
    assert_eq!((f.created, f.accessed, f.written, f.changed), (1, 2, 3, 4));
    assert_eq!(f.size, 5);

    for cut in 1..list.len() - 8 {
        // Never read past the end; whole entries before it can be there.
        let _ = entries(&list[..cut], &mut Vec::new());
    }
    assert!(entries(&list[..50], &mut Vec::new()).is_none());
}

const SERVER: &str = "192.168.77.1";

fn connect(user: Option<(&str, &str)>, share: &str) -> io::Result<Share> {
    let user = user.map(|(name, password)| User {
        name,
        password,
        domain: "",
    });
    let ip: std::net::IpAddr = SERVER.parse().unwrap();
    let address = (ip, super::super::conn::PORT).into();
    Share::connect(address, SERVER, share, user.as_ref())
}

/// Against a real server: what is listed, read and changed over SMB is what
/// is on its disk.
#[test]
#[ignore = "Linux test VM only, with the Samba share"]
fn a_share_is_signed_in_to_read_and_changed() {
    let password = std::fs::read_to_string("/home/tester/samba-password.txt").unwrap();
    let user = Some(("csshare", password.trim()));
    let refused = |user, share| connect(user, share).err().and_then(|e| e.raw_os_error());
    let wrong = Some(("csshare", "wrong"));
    assert_eq!(refused(wrong, "cs-share"), Some(libc::EKEYREJECTED));
    assert_eq!(refused(None, "cs-share"), Some(libc::EACCES));
    assert_eq!(refused(user, "cs-nowhere"), Some(libc::ENOENT));

    let mut share = connect(user, "cs-share").unwrap();
    let mut todo = vec![String::new()];
    let mut seen = HashSet::new();
    while let Some(at) = todo.pop() {
        for f in share.list(&at).unwrap() {
            let path = if at.is_empty() {
                f.name
            } else {
                format!("{at}\\{}", f.name)
            };
            if f.attributes & FOLDER != 0 {
                todo.push(path.clone());
            }
            assert!(seen.insert(path), "listed twice");
        }
    }
    assert!(seen.len() >= 10_000, "{}", seen.len());

    let folder = "cstrial-client";
    share.make_folder(folder).unwrap();
    let file = format!(r"{folder}\Grün 図.txt");
    // More than one piece, and an odd length.
    let text: Vec<u8> = (0..200_001u32).map(|n| (n % 251) as u8).collect();
    let (id, _) = share.open_to_write(&file, Make::New).unwrap();
    for (n, part) in text.chunks(PIECE as usize).enumerate() {
        let at = n as u64 * u64::from(PIECE);
        assert_eq!(share.write(&id, at, part).unwrap() as usize, part.len());
    }
    share.flush(&id).unwrap();
    assert_eq!(share.read(&id, 0, 300_000).unwrap(), text);
    assert_eq!(share.read(&id, 199_999, 100).unwrap(), &text[199_999..]);
    share.set_length(&id, 5).unwrap();
    share.close(&id).unwrap();
    let written = EPOCH + 10_000_000;
    share.set_times(&file, None, Some(written)).unwrap();
    let found = share.look(&file).unwrap();
    assert_eq!((found.size, found.written, found.link), (5, written, false));

    let again = share.open_to_write(&file, Make::New).unwrap_err();
    assert_eq!(again.raw_os_error(), Some(libc::EEXIST));
    let full = share.delete(folder, true).unwrap_err();
    assert_eq!(full.raw_os_error(), Some(libc::ENOTEMPTY));
    let moved = format!(r"{folder}\moved.txt");
    share.rename(&file, &moved, false).unwrap();
    let gone = share.look(&file).unwrap_err();
    assert_eq!(gone.raw_os_error(), Some(libc::ENOENT));
    share.delete(&moved, false).unwrap();
    share.delete(folder, true).unwrap();
    assert!(share.space("").unwrap().total > 0);
    assert!(share.answers() && !share.is_dead());
}

//! The system's mounts, from the text of `/proc/self/mountinfo` (Linux).
//!
//! Names are kept as raw bytes: a mount point need not be valid Unicode.

/// One mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    /// Major and minor device number; the major number is 0 where the file
    /// system has no device number of its own (btrfs, network mounts).
    pub(crate) device: (u64, u64),
    pub(crate) point: Vec<u8>,
    pub(crate) file_system: String,
    /// What is mounted: `/dev/sda1`, `//server/share`, `proc`.
    pub(crate) source: Vec<u8>,
    /// btrfs: the subvolume mounted, as `/@home`.
    pub(crate) subvolume: Vec<u8>,
}

/// The mounts in `text`, in the order they were made. Lines that cannot be
/// read are skipped.
pub(crate) fn parse(text: &[u8]) -> Vec<Mount> {
    text.split(|&b| b == b'\n').filter_map(line).collect()
}

fn line(line: &[u8]) -> Option<Mount> {
    let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    // Id, parent, device, folder of the file system, mount point, options,
    // then any number of tags up to a lone "-".
    let rest = 6 + fields.get(6..)?.iter().position(|f| *f == b"-")? + 1;
    let device = std::str::from_utf8(fields[2]).ok()?;
    let (major, minor) = device.split_once(':')?;
    let options = fields.get(rest + 2).copied().unwrap_or_default();
    let subvolume = options
        .split(|&b| b == b',')
        .find_map(|o| o.strip_prefix(b"subvol="))
        .map(unescape)
        .unwrap_or_default();
    Some(Mount {
        device: (major.parse().ok()?, minor.parse().ok()?),
        point: unescape(fields[4]),
        file_system: String::from_utf8_lossy(fields.get(rest)?).into_owned(),
        source: unescape(fields.get(rest + 1)?),
        subvolume,
    })
}

/// Turns `\ooo` (three octal digits), which the system writes for space,
/// tab, line break and backslash, back into the byte it stands for.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && let Some(d) = field.get(i + 1..i + 4)
            && d.iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = d.iter().fold(0u32, |v, c| v * 8 + u32::from(c - b'0'));
            if let Ok(b) = u8::try_from(v) {
                out.push(b);
                i += 4;
                continue;
            }
        }
        out.push(field[i]);
        i += 1;
    }
    out
}

/// The mount seen at `path`, a real path: the one with the longest mount
/// point at or above it, the last made of several at one point.
pub(crate) fn holding<'a>(mounts: &'a [Mount], path: &[u8]) -> Option<&'a Mount> {
    let holds = |point: &[u8]| {
        point == b"/"
            || path
                .strip_prefix(point)
                .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
    };
    mounts
        .iter()
        .filter(|m| holds(&m.point))
        .max_by_key(|m| m.point.len())
}

/// The mounts of drives (`/dev/...`) that can be seen: of several at one
/// point, the last made.
pub(crate) fn of_drives(mounts: &[Mount]) -> Vec<&Mount> {
    let covered = |i: usize, m: &Mount| mounts[i + 1..].iter().any(|o| o.point == m.point);
    mounts
        .iter()
        .enumerate()
        .filter(|(i, m)| m.source.starts_with(b"/dev/") && !covered(*i, m))
        .map(|(_, m)| m)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &[u8] = b"22 1 0:30 /@ / rw,relatime shared:1 - btrfs /dev/sda2 rw,subvolid=256,subvol=/@\n\
        23 22 0:30 /@home /home rw shared:2 master:1 - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home\n\
        35 22 0:5 / /proc rw - proc proc rw\n\
        40 22 8:17 /data /mnt/my\\040data rw - ext4 /dev/sdb1 rw\n\
        41 22 0:40 / /mnt/back\\134slash\\011tab rw - tmpfs tmpfs rw\n\
        42 22 0:41 / /mnt/odd\\999 rw - tmpfs tmpfs rw\n\
        43 22 8:33 / /media/\xE8\xFF rw - vfat /dev/sdc1 rw\n\
        44 22 8:49 / /media/usb rw - vfat /dev/sdd1 rw\n\
        45 44 8:65 / /media/usb rw - ntfs3 /dev/sde1 rw\n\
        46 22 0:50 / /mnt/nas rw - cifs //nas/x rw\n\
        short line\n\
        \n";

    #[test]
    fn mounts_are_read_with_their_escapes() {
        let m = parse(TEXT);
        let points: Vec<&[u8]> = m.iter().map(|m| m.point.as_slice()).collect();
        assert_eq!(
            points,
            [
                b"/".as_slice(),
                b"/home",
                b"/proc",
                b"/mnt/my data",
                b"/mnt/back\\slash\ttab",
                // Not an octal escape: kept as written.
                b"/mnt/odd\\999",
                b"/media/\xE8\xFF",
                b"/media/usb",
                b"/media/usb",
                b"/mnt/nas",
            ]
        );
        assert_eq!(m[3].device, (8, 17));
        assert_eq!(m[3].source, b"/dev/sdb1");
        assert_eq!(m[9].file_system, "cifs");
    }

    #[test]
    fn btrfs_subvolumes_are_told_apart() {
        let m = parse(TEXT);
        assert_eq!(holding(&m, b"/home/a").unwrap().subvolume, b"/@home");
        assert_eq!(holding(&m, b"/homes").unwrap().subvolume, b"/@");
        assert_eq!(holding(&m, b"/").unwrap().subvolume, b"/@");
        assert_eq!(holding(&m, b"/home").unwrap().file_system, "btrfs");
    }

    #[test]
    fn drives_are_listed_as_seen_whatever_their_names() {
        let m = parse(TEXT);
        let seen: Vec<_> = of_drives(&m)
            .into_iter()
            .map(|m| (m.point.as_slice(), m.device))
            .collect();
        assert_eq!(
            seen,
            [
                (b"/".as_slice(), (0, 30)),
                (b"/home", (0, 30)),
                (b"/mnt/my data", (8, 17)),
                (b"/media/\xE8\xFF", (8, 33)),
                // Mounted over: the later one.
                (b"/media/usb", (8, 65)),
            ]
        );
    }
}

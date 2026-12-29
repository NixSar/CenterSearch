//! Builds file records and small NTFS drives in memory, for the tests.

use std::sync::atomic::Ordering::Relaxed;

/// Size of a built file record.
pub(crate) const SIZE: usize = 1024;

/// Builds a file record the way NTFS writes one.
pub(crate) struct Build {
    flags: u16,
    sequence: u16,
    base: u64,
    attrs: Vec<u8>,
}

impl Build {
    pub(crate) fn file() -> Self {
        Self {
            flags: 0x0001,
            sequence: 7,
            base: 0,
            attrs: Vec::new(),
        }
    }

    pub(crate) fn folder() -> Self {
        Self {
            flags: 0x0003,
            ..Self::file()
        }
    }

    pub(crate) fn resident(mut self, kind: u32, name: &str, value: &[u8]) -> Self {
        let name: Vec<u16> = name.encode_utf16().collect();
        let name_off = 0x18;
        let value_off = (name_off + name.len() * 2).next_multiple_of(8);
        let len = (value_off + value.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 0;
        a[9] = name.len() as u8;
        a[10..12].copy_from_slice(&(name_off as u16).to_le_bytes());
        a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&(value_off as u16).to_le_bytes());
        for (i, c) in name.iter().enumerate() {
            a[name_off + i * 2..name_off + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        a[value_off..value_off + value.len()].copy_from_slice(value);
        self.attrs.extend(a);
        self
    }

    pub(crate) fn outside(
        mut self,
        kind: u32,
        name: &str,
        lowest_vcn: u64,
        size: u64,
        runs: &[u8],
    ) -> Self {
        let name: Vec<u16> = name.encode_utf16().collect();
        let name_off = 0x40;
        let runs_off = (name_off + name.len() * 2).next_multiple_of(8);
        let len = (runs_off + runs.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[9] = name.len() as u8;
        a[10..12].copy_from_slice(&(name_off as u16).to_le_bytes());
        a[0x10..0x18].copy_from_slice(&lowest_vcn.to_le_bytes());
        a[0x20..0x22].copy_from_slice(&(runs_off as u16).to_le_bytes());
        a[0x28..0x30].copy_from_slice(&size.next_multiple_of(4096).to_le_bytes());
        a[0x30..0x38].copy_from_slice(&size.to_le_bytes());
        a[0x38..0x40].copy_from_slice(&size.to_le_bytes());
        for (i, c) in name.iter().enumerate() {
            a[name_off + i * 2..name_off + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        a[runs_off..runs_off + runs.len()].copy_from_slice(runs);
        self.attrs.extend(a);
        self
    }

    pub(crate) fn standard(self, created: u64, modified: u64, attributes: u32) -> Self {
        let mut v = vec![0u8; 0x48];
        v[0..8].copy_from_slice(&created.to_le_bytes());
        v[8..16].copy_from_slice(&modified.to_le_bytes());
        v[0x20..0x24].copy_from_slice(&attributes.to_le_bytes());
        self.resident(0x10, "", &v)
    }

    pub(crate) fn name_units(self, parent: u64, kind: u8, units: &[u16]) -> Self {
        let mut v = vec![0u8; 0x42 + units.len() * 2];
        // Parent reference: record number with sequence 3 on top.
        v[0..8].copy_from_slice(&(parent | 3 << 48).to_le_bytes());
        v[0x40] = units.len() as u8;
        v[0x41] = kind;
        for (i, c) in units.iter().enumerate() {
            v[0x42 + i * 2..0x44 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        self.resident(0x30, "", &v)
    }

    pub(crate) fn name(self, parent: u64, kind: u8, name: &str) -> Self {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.name_units(parent, kind, &units)
    }

    /// Freed: the in-use flag cleared.
    pub(crate) fn not_in_use(mut self) -> Self {
        self.flags &= !0x0001;
        self
    }

    pub(crate) fn base(mut self, base: u64) -> Self {
        self.base = base | 1 << 48;
        self
    }

    /// The record's bytes before the update sequence is applied.
    pub(crate) fn plain(&self) -> Vec<u8> {
        let mut r = vec![0u8; SIZE];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[0x10..0x12].copy_from_slice(&self.sequence.to_le_bytes());
        r[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&self.flags.to_le_bytes());
        let end = 0x38 + self.attrs.len();
        r[0x38..end].copy_from_slice(&self.attrs);
        r[end..end + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let used = (end + 8) as u32;
        r[0x18..0x1C].copy_from_slice(&used.to_le_bytes());
        r[0x1C..0x20].copy_from_slice(&(SIZE as u32).to_le_bytes());
        r[0x20..0x28].copy_from_slice(&self.base.to_le_bytes());
        r
    }

    /// As written on the drive: the last two bytes of each 512-byte
    /// part replaced by the update sequence number, the originals
    /// kept in the array after it.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let mut r = self.plain();
        let usn = 0x0042u16;
        r[0x30..0x32].copy_from_slice(&usn.to_le_bytes());
        for i in 0..SIZE / 512 {
            let end = (i + 1) * 512 - 2;
            let saved = [r[end], r[end + 1]];
            r[0x32 + i * 2..0x34 + i * 2].copy_from_slice(&saved);
            r[end..end + 2].copy_from_slice(&usn.to_le_bytes());
        }
        r
    }
}

/// Encodes runs as NTFS writes them: each run's length, then its first
/// cluster as a signed step from the run before.
pub(crate) fn encode_runs(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0i64;
    for &(clusters, lcn) in runs {
        let len: Vec<u8> = clusters
            .to_le_bytes()
            .into_iter()
            .take(8 - (clusters.leading_zeros() / 8) as usize)
            .collect();
        let step = lcn as i64 - last;
        last = lcn as i64;
        let mut off = step.to_le_bytes().to_vec();
        // Shortest signed form.
        while off.len() > 1 {
            let top = off[off.len() - 1];
            let next = off[off.len() - 2];
            if (top == 0 && next < 0x80) || (top == 0xFF && next >= 0x80) {
                off.pop();
            } else {
                break;
            }
        }
        out.push((off.len() as u8) << 4 | len.len() as u8);
        out.extend(len);
        out.extend(off);
    }
    out.push(0);
    out
}

/// A small NTFS drive in memory: a boot sector and a file table of 1 KB
/// records in 4 KB clusters, with the file table's own record and the top
/// folder in place.
pub(crate) struct Drive {
    image: Vec<u8>,
    sector: u64,
    /// Drive offset of each record, by number.
    places: Vec<u64>,
    /// Drive offsets of records that cannot be read.
    bad: Vec<u64>,
    /// Nothing can be read once a bad spot was met.
    pub(crate) gone_after_a_bad_spot: bool,
    met: std::sync::atomic::AtomicBool,
}

impl Drive {
    pub(crate) const MFT_CLUSTER: u64 = 4;
    /// [`Drive::split`]: the first record in the second piece.
    pub(crate) const SPLIT_AT: u64 = 64;
    const CLUSTER: u64 = 4096;
    const PER_CLUSTER: u64 = Self::CLUSTER / SIZE as u64;

    fn make(records: u64, split: bool) -> Self {
        let clusters = records / Self::PER_CLUSTER;
        let first = if split {
            Self::SPLIT_AT / Self::PER_CLUSTER
        } else {
            clusters
        };
        let far = Self::MFT_CLUSTER + clusters + 10;
        let end = far + (clusters - first) + 1;
        let mut d = Self {
            image: vec![0u8; (end * Self::CLUSTER) as usize],
            sector: 512,
            bad: Vec::new(),
            gone_after_a_bad_spot: false,
            met: false.into(),
            places: (0..records)
                .map(|n| {
                    let c = n / Self::PER_CLUSTER;
                    let within = n % Self::PER_CLUSTER * SIZE as u64;
                    let lcn = if c < first {
                        Self::MFT_CLUSTER + c
                    } else {
                        far + c - first
                    };
                    lcn * Self::CLUSTER + within
                })
                .collect(),
        };
        let size = records * SIZE as u64;
        let own = Build::file()
            .standard(0, 0, 0x6)
            .name(5, 3, "$MFT")
            .outside(
                0x80,
                "",
                0,
                size,
                &encode_runs(&[(first, Self::MFT_CLUSTER)]),
            );
        d.put(0, own);
        if split {
            let more = Build::file().base(0).outside(
                0x80,
                "",
                first,
                size,
                &encode_runs(&[(clusters - first, far)]),
            );
            d.put(17, more);
        }
        d.put(5, Build::folder().standard(0, 0, 0x6).name(5, 3, "."));
        d
    }

    pub(crate) fn new(records: u64) -> Self {
        Self::make(records, false)
    }

    /// The file table in two pieces far apart; record 0 knows only the
    /// first, an extension record (17) the second.
    pub(crate) fn split(records: u64) -> Self {
        Self::make(records, true)
    }

    pub(crate) fn with_sector(mut self, sector: u64) -> Self {
        self.sector = sector;
        self
    }

    pub(crate) fn boot(&self) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&(self.sector as u16).to_le_bytes());
        b[0x0D] = (Self::CLUSTER / self.sector) as u8;
        b[0x30..0x38].copy_from_slice(&Self::MFT_CLUSTER.to_le_bytes());
        // 2^10 = 1024 bytes per record, written negated.
        b[0x40] = (-10i8) as u8;
        b[0x1FE] = 0x55;
        b[0x1FF] = 0xAA;
        b
    }

    pub(crate) fn put(&mut self, number: u64, record: Build) {
        let at = self.places[number as usize] as usize;
        self.image[at..at + SIZE].copy_from_slice(&record.bytes());
    }

    /// Makes the record's place on the drive one that cannot be read.
    pub(crate) fn spoil(&mut self, number: u64) {
        self.bad.push(self.places[number as usize]);
    }

    /// The second 512-byte part of a record from an older write.
    pub(crate) fn tear(&mut self, number: u64) {
        let at = self.places[number as usize] as usize;
        self.image[at + 1022] ^= 0xFF;
    }
}

impl crate::read::Device for Drive {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        assert_eq!(offset % self.sector, 0, "reads start on a sector");
        assert_eq!(buf.len() as u64 % self.sector, 0, "reads are whole sectors");
        let end = offset + buf.len() as u64;
        let met = self
            .bad
            .iter()
            .any(|&b| b < end && b + SIZE as u64 > offset);
        if met || self.gone_after_a_bad_spot && self.met.load(Relaxed) {
            self.met.store(true, Relaxed);
            return Err(std::io::Error::other("a bad spot"));
        }
        buf.fill(0);
        let boot = self.boot();
        for (i, b) in buf.iter_mut().enumerate() {
            let at = offset as usize + i;
            *b = if at < boot.len() {
                boot[at]
            } else {
                self.image.get(at).copied().unwrap_or(0)
            };
        }
        Ok(())
    }
}

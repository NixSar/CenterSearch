//! Files and folders that are not indexed: temporary files, caches and the
//! system's own stores.
//!
//! A place on the list goes with everything in it. In a place, `*` stands
//! for any folder and `name*` for a name's beginning; upper and lower case
//! do not count on Windows.

use std::path::{Component, Path};

/// At the top of every Windows drive.
const ON_EACH_DRIVE: &[&str] = &[
    "$Recycle.Bin",
    "System Volume Information",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
];

/// In any folder on Windows.
const ANYWHERE: [&str; 2] = ["node_modules", "__pycache__"];

/// What is in it is left out on Windows; it is listed itself.
const CLOSED: &str = ".git";

const LINUX: &[&str] = &[
    "tmp",
    "var/tmp",
    "var/cache",
    "home/*/.cache",
    "home/*/.local/share/Trash",
    "root/.cache",
    "root/.local/share/Trash",
];

/// On the drive Windows is on.
const WINDOWS: &[&str] = &[
    r"Windows\Temp",
    r"Program Files\WindowsApps",
    r"$WinREAgent",
    r"Recovery",
    r"Windows.old",
    r"Windows\WinSxS",
    r"Windows\SoftwareDistribution",
    r"Windows\Installer",
    r"Windows\Prefetch",
    r"Windows\Minidump",
    r"Windows\LiveKernelReports",
    r"Windows\MEMORY.DMP",
    r"ProgramData\Package Cache",
    r"ProgramData\NVIDIA Corporation\NV_Cache",
    r"ProgramData\Microsoft\Windows\WER",
];

/// In every account's `AppData`.
const APP_DATA: &[&str] = &[
    r"Local\Temp",
    r"Local\CrashDumps",
    r"Local\Microsoft\Windows\WER",
    r"Local\Microsoft\Windows\INetCache",
    r"Local\Microsoft\Windows\Explorer\thumbcache_*",
    r"Local\Microsoft\Windows\Explorer\iconcache_*",
    r"Local\Mozilla\Firefox\Profiles\*\cache2",
    r"Local\Mozilla\Firefox\Profiles\*\startupCache",
    r"Local\D3DSCache",
    r"Local\NVIDIA\DXCache",
    r"Local\NVIDIA\GLCache",
    r"LocalLow\NVIDIA\PerDriverVersion\DXCache",
    r"LocalLow\NVIDIA\PerDriverVersion\GLCache",
    r"Local\AMD\DxCache",
    r"Local\AMD\DxcCache",
    r"Local\AMD\Dx9Cache",
    r"Local\AMD\GLCache",
    r"Local\AMD\OglCache",
    r"Local\AMD\VkCache",
    r"LocalLow\AMD\DxCache",
    r"LocalLow\AMD\DxcCache",
    r"Local\Intel\ShaderCache",
    r"LocalLow\Intel\ShaderCache",
];

/// The folders in `AppData\Local` in which browsers built on Chromium keep
/// their profiles.
const PROFILES: &[&str] = &[
    r"Google\Chrome\User Data",
    r"Microsoft\Edge\User Data",
    r"BraveSoftware\Brave-Browser\User Data",
    r"Vivaldi\User Data",
    r"Chromium\User Data",
    r"Opera Software",
    r"Opera Software\*",
];

/// The cache folders of such a profile.
const PROFILE_CACHES: &[&str] = &[
    r"Cache",
    r"Code Cache",
    r"GPUCache",
    r"DawnCache",
    r"DawnGraphiteCache",
    r"DawnWebGPUCache",
    r"Service Worker\CacheStorage",
    r"Service Worker\ScriptCache",
];

/// The cache folders beside the profiles.
const SHARED_CACHES: &[&str] = &["ShaderCache", "GrShaderCache", "GraphiteDawnCache"];

/// The names of a place, from the top of its drive.
type Rule = Vec<&'static str>;

fn rule(parts: &[&'static str]) -> Rule {
    let names = parts.iter().flat_map(|part| part.split(['\\', '/']));
    names.collect()
}

/// The rules for the drive the system is on.
fn on_system_drive() -> Vec<Rule> {
    if !cfg!(windows) {
        return LINUX.iter().map(|place| rule(&[place])).collect();
    }
    const ACCOUNT: &str = r"Users\*\AppData";
    const LOCAL: &str = r"Users\*\AppData\Local";
    let mut out: Vec<Rule> = WINDOWS.iter().map(|place| rule(&[place])).collect();
    out.extend(APP_DATA.iter().map(|place| rule(&[ACCOUNT, place])));
    for profiles in PROFILES {
        let caches = PROFILE_CACHES.iter();
        out.extend(caches.map(|cache| rule(&[LOCAL, profiles, "*", cache])));
        let shared = SHARED_CACHES.iter();
        out.extend(shared.map(|cache| rule(&[LOCAL, profiles, cache])));
    }
    out
}

/// Everything on the lists of both systems as the guide and the help write
/// it.
#[cfg(test)]
pub(crate) fn as_written() -> Vec<String> {
    const LOCAL: &str = r"C:\Users\<account>\AppData\Local";
    let own = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let mut out = own(ON_EACH_DRIVE);
    out.extend(own(&ANYWHERE));
    out.extend(own(&[CLOSED]));
    out.extend(own(PROFILE_CACHES));
    out.extend(own(SHARED_CACHES));
    out.extend(WINDOWS.iter().map(|place| format!(r"C:\{place}")));
    out.extend(APP_DATA.iter().map(|place| {
        let place = place.replace(r"\*\", r"\<profile>\");
        format!(r"C:\Users\<account>\AppData\{place}")
    }));
    let browsers = PROFILES.iter().filter(|p| !p.ends_with('*'));
    out.extend(browsers.map(|p| format!(r"{LOCAL}\{p}")));
    let linux = LINUX.iter().map(|place| place.replace('*', "<account>"));
    out.extend(linux.map(|place| format!("/{place}")));
    out
}

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `name` is the one a rule names.
fn matches(rule: &str, name: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(head) => name.get(..head.len()).is_some_and(|n| same(n, head)),
        None => same(rule, name),
    }
}

/// The names that lead from `base` to `path`; `None` when they do not.
fn below(path: &Path, base: &Path) -> Option<Vec<String>> {
    let names = |p: &Path| -> Vec<String> {
        let parts = p.components().filter(|c| *c != Component::CurDir);
        parts
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    let (mut path, base) = (names(path), names(base));
    let inside = path.len() >= base.len() && path.iter().zip(&base).all(|(a, b)| same(a, b));
    inside.then(|| path.split_off(base.len()))
}

/// What is left out on one drive. The default leaves out nothing.
#[derive(Debug, Clone, Default)]
pub struct Ignored {
    /// Names from the drive's top folder.
    rules: Vec<Rule>,
    /// With what is left out in any folder.
    anywhere: bool,
}

/// Where a folder stands among the rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Standing {
    /// The rules that lead through it, each with how many of its names are
    /// passed.
    open: Vec<(usize, usize)>,
    /// Nothing in it is listed.
    closed: bool,
}

impl Ignored {
    /// The list for the drive with the top folder `top`, `system` being the
    /// top folder of the drive the system is on. On Linux a drive can be
    /// mounted inside that one: the places below it count.
    pub fn new(top: &Path, system: &Path) -> Self {
        let mut out = Self {
            rules: Vec::new(),
            anywhere: cfg!(windows),
        };
        if cfg!(windows) {
            let places = ON_EACH_DRIVE.iter().map(|place| rule(&[place]));
            out.rules.extend(places);
        }
        out.add(on_system_drive(), top, system);
        out
    }

    /// Adds the rules that lead to `top` from `base`, less the names on the
    /// way, and on into it.
    fn add(&mut self, rules: Vec<Rule>, top: &Path, base: &Path) {
        let Some(way) = below(top, base) else {
            return;
        };
        self.rules.extend(rules.into_iter().filter_map(|mut rule| {
            let leads = rule.len() > way.len() && rule.iter().zip(&way).all(|(r, n)| matches(r, n));
            leads.then(|| rule.split_off(way.len()))
        }));
    }

    /// Whether nothing is left out at all.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && !self.anywhere
    }

    /// The top folder's standing.
    pub fn top(&self) -> Standing {
        Standing {
            open: (0..self.rules.len()).map(|i| (i, 0)).collect(),
            closed: false,
        }
    }

    /// The standing of the file or folder `name` in a folder; `None` when
    /// it is left out.
    pub fn enter(&self, folder: &Standing, name: &str) -> Option<Standing> {
        if folder.closed || self.anywhere && ANYWHERE.iter().any(|n| same(n, name)) {
            return None;
        }
        let mut open = Vec::new();
        for &(i, passed) in &folder.open {
            let rule = &self.rules[i];
            if matches(rule[passed], name) {
                if passed + 1 == rule.len() {
                    return None;
                }
                open.push((i, passed + 1));
            }
        }
        let closed = self.anywhere && same(CLOSED, name);
        Some(Standing { open, closed })
    }

    /// The standing of what `names` lead to from the top folder.
    pub fn follow<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Option<Standing> {
        let mut names = names.into_iter();
        names.try_fold(self.top(), |at, name| self.enter(&at, name))
    }

    /// Whether what `names` lead to from the top folder is left out.
    pub fn leaves_out<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> bool {
        !self.is_empty() && self.follow(names).is_none()
    }

    /// Whether nothing in the folder `names` lead to is listed.
    pub fn holds_nothing_of<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> bool {
        !self.is_empty() && self.follow(names).is_none_or(|at| at.closed)
    }
}

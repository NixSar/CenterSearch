//! `service.toml`: what is indexed (the sources and the
//! fixed-drive switches), what is left out of each source, and how long each
//! unplugged drive is kept.
//!
//! ```toml
//! administrator_rights = true
//! fixed_drives = true
//! add_new_fixed_drives = false
//! first_start_answered = true
//! next_volume = 3
//! known_fixed = ["1234567890-500107862016"]
//!
//! [drives."1234567890-500107862016"]
//! forget_after_days = 30   # 0: never
//!
//! [[sources]]               # a whole drive
//! volume = 1
//! drive = "1234567890-500107862016"
//! by_switch = true
//! index_all = true          # its ignore list is off
//! excluded = ['Work\old']   # folders not indexed, below its top folder
//! without_plugins = ["ocr"] # plugins that do not index it
//! place = 'C:\'
//! replaces = [4]            # volumes it takes the place of once it is read
//! restore = ['Work']        # folders back when the switch is turned off
//!
//! [[sources]]               # one folder on a USB drive
//! volume = 2
//! drive = "987654321-64023257088"
//! below = 'Photos\2024'
//! place = 'F:\Photos\2024'
//!
//! [[sources]]               # a network folder
//! volume = 3
//! drive = 'net:\\nas\photos'
//! place = '\\NAS\Photos'
//! owner = "S-1-5-21-..."
//! rescan_minutes = 30
//!                           # on Linux, connected by the service itself:
//! share = '\\NAS\Photos'     # what was asked for; `place` is the mount
//! user = 'anna'              # a remembered sign-in, the password sealed
//! password = '53...'
//!
//! [plugins.bookmarks]       # by the plugin file's name
//! on = true
//! values = { limit = 20 }
//! ```
//!
//! Nothing is indexed unless it is a source here.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::drives::{below_of, within};

/// Days an unplugged drive is kept when its settings do not say.
pub const FORGET_AFTER_DAYS: u32 = 90;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Installed with administrator rights: names and changes come from the
    /// access service. The installer sets it.
    pub administrator_rights: bool,
    /// Read from an older file only: folders not indexed, as full paths
    /// ([`Settings::take_over_old`]).
    #[serde(rename = "excluded", skip_serializing)]
    pub old_excluded: Vec<String>,
    /// "Index all hard drives and SSDs": turned on, every fixed drive there becomes a
    /// source; turned off, the sources the switches added are removed.
    pub fixed_drives: bool,
    /// "Also index hard drives and SSDs I connect later": a fixed drive the service has
    /// never seen before becomes a source when it appears.
    pub add_new_fixed_drives: bool,
    /// The first-start question was answered.
    pub first_start_answered: bool,
    /// The lowest section number never given to a source. Numbers are never
    /// given twice, so entries of a removed source left in an index saved
    /// before the removal cannot pass for a new source's.
    pub next_volume: u32,
    /// Every fixed drive the service has seen, by `<serial>-<size>`, so a
    /// drive counts as new only once.
    pub known_fixed: Vec<String>,
    /// Settings > Network > "Share search with paired computers".
    pub peers_on: bool,
    /// The port paired machines are listened for on; absent or taken: the
    /// first free one from 47470 on, which is kept here.
    pub peer_port: Option<u16>,
    /// "Maximum paired computers"; absent: 10. Read with
    /// `peers::Limits`, as the next one.
    pub peers_max: Option<u32>,
    /// "Maximum results per computer"; absent: 50.
    pub peer_rows: Option<u32>,
    /// Per drive, by `<serial>-<size>`.
    pub drives: BTreeMap<String, DriveSettings>,
    /// What is indexed.
    pub sources: Vec<Source>,
    /// Per plugin, by its file's name in the plugins folder.
    pub plugins: BTreeMap<String, PluginConf>,
    /// The protection of what plugins keep.
    pub images: ImagesConf,
}

/// What protects what plugins keep. Unknown keys here are
/// passed over.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImagesConf {
    /// What protects the key of what plugins keep: `store`, `password`,
    /// `key-file` or `both`; empty until a plugin that works on files is
    /// first enabled.
    pub protection: String,
    /// The key file's path; empty without one.
    pub key_file: String,
    /// The password is asked for at every start and kept nowhere.
    pub ask_password: bool,
}

impl ImagesConf {
    /// No encryption is set up.
    pub fn clear_protection(&mut self) {
        self.protection.clear();
        self.key_file.clear();
    }
}

/// A plugin's switch and the settings the user changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginConf {
    pub on: bool,
    /// Why the app switched it off; empty when the user did.
    pub reason: String,
    /// By setting key; settings not here have their `plugin.toml` default.
    pub values: BTreeMap<String, toml::Value>,
    /// Read from an older file only ([`Settings::take_over_old`]).
    #[serde(rename = "scope", skip_serializing)]
    pub old_scope: OldScope,
}

/// The part of the index a plugin works on, in an older file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct OldScope {
    /// `include` is what it works on; without this, the whole index.
    pub chosen: bool,
    pub include: Vec<String>,
}

/// A source: a whole drive, or one folder and everything below it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Source {
    /// Its section of the index.
    pub volume: u32,
    /// The drive it is on, by `<serial>-<size>`, so a new drive letter
    /// does not lose it.
    pub drive: String,
    /// A folder source: its path below the drive's top folder. Empty for a
    /// whole drive.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub below: String,
    /// Added by a fixed-drive switch, not by hand.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub by_switch: bool,
    /// A whole drive whose ignore list is off: temporary and system files
    /// are indexed too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub index_all: bool,
    /// Folders not indexed, with everything inside them, below its top
    /// folder.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<String>,
    /// The plugins that do not index it, by their files' names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_plugins: Vec<String>,
    /// The sources (by volume) this one takes the place of once it is read.
    /// Until then it is out of sight and they are searched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<u32>,
    /// A drive added by a switch: the folders chosen by hand it took the
    /// place of, below its top folder. They come back when the switch is
    /// turned off.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restore: Vec<String>,
    /// Where it was last seen, for showing only. For a network folder, its
    /// path as given (on Windows the share path).
    pub place: String,
    /// A network folder: the account it belongs to (Windows security id,
    /// Linux user id). Empty for other sources.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// A network folder: how often it is scanned again, in minutes. Absent:
    /// the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rescan_minutes: Option<u32>,
    /// A network folder this service connects itself (Linux): the share path
    /// asked for. Empty for others.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub share: String,
    /// Its remembered username; empty without one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Its remembered password, sealed by the key store, in hex digits.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl Source {
    /// A folder and everything below it, on a drive or on the network.
    pub fn is_folder(&self) -> bool {
        !self.below.is_empty() || self.is_network()
    }

    /// A network folder: `drive` is its key (`net:` and the path).
    pub fn is_network(&self) -> bool {
        fs_network::is_network_key(&self.drive)
    }

    /// Where it is, as the user knows it.
    pub fn shown_place(&self) -> &str {
        if self.share.is_empty() {
            &self.place
        } else {
            &self.share
        }
    }

    /// How often a network source is scanned again, in minutes; 0 for
    /// sources not scanned on a schedule.
    pub fn rescan_minutes(&self) -> u32 {
        if self.is_network() && fs_network::SCHEDULED {
            fs_network::rescan_minutes(self.rescan_minutes)
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DriveSettings {
    /// Absent: [`FORGET_AFTER_DAYS`]. `0`: never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forget_after_days: Option<u32>,
}

impl Settings {
    /// Days the drive is kept once unplugged; `None` for good.
    pub fn forget_after(&self, drive: Option<&str>) -> Option<u32> {
        match drive
            .and_then(|k| self.drives.get(k))
            .and_then(|d| d.forget_after_days)
        {
            None => Some(FORGET_AFTER_DAYS),
            Some(0) => None,
            Some(n) => Some(n),
        }
    }

    /// The source a path is in: of two, one inside the other, the inner one.
    fn source_of(&self, path: &str) -> Option<usize> {
        let inside = |s: &Source| !s.place.is_empty() && within(path, &s.place);
        let sources = self.sources.iter().enumerate();
        let holding = sources.filter(|(_, s)| inside(s));
        let inner = holding.max_by_key(|(_, s)| s.place.len());
        inner.map(|(at, _)| at)
    }

    /// What an older file has for all sources and for each plugin goes to
    /// the sources: a folder not indexed to the one it is in, and a plugin
    /// that worked on chosen sources to all the others.
    fn take_over_old(&mut self) {
        for folder in std::mem::take(&mut self.old_excluded) {
            let Some(at) = self.source_of(&folder) else {
                continue;
            };
            let source = &mut self.sources[at];
            let below = below_of(Path::new(&folder), Path::new(&source.place));
            if let Some(below) = below.filter(|b| !b.as_os_str().is_empty()) {
                source.excluded.push(below.display().to_string());
            }
        }
        let scopes: Vec<(String, OldScope)> = self
            .plugins
            .iter_mut()
            .map(|(name, conf)| (name.clone(), std::mem::take(&mut conf.old_scope)))
            .filter(|(_, scope)| scope.chosen)
            .collect();
        for (plugin, scope) in scopes {
            let holding: Vec<_> = scope.include.iter().map(|i| self.source_of(i)).collect();
            for (at, source) in self.sources.iter_mut().enumerate() {
                let within_one = scope.include.iter().any(|i| within(&source.place, i));
                if !within_one && !holding.contains(&Some(at)) {
                    source.without_plugins.push(plugin.clone());
                }
            }
        }
    }

    pub fn set_forget_after(&mut self, drive: &str, days: Option<u32>) {
        // Kept for good (`None`) is written as 0.
        self.drives
            .entry(drive.to_owned())
            .or_default()
            .forget_after_days = Some(days.unwrap_or(0));
    }
}

/// The settings and the file they live in.
#[derive(Debug)]
pub struct SettingsFile {
    path: PathBuf,
    pub settings: Settings,
    /// `false` when the file could not be read: the service runs with
    /// defaults and never overwrites it, so nothing the user wrote is lost.
    writable: bool,
    /// Why it could not be read; empty when it was.
    damage: String,
}

/// What reading the file found.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    Read,
    Missing,
    /// Could not be read or understood; defaults are used.
    Damaged(String),
}

impl SettingsFile {
    pub fn load(path: &Path) -> (Self, Loaded) {
        let (settings, writable, how) = match fs::read_to_string(path) {
            // An empty file is one cut short: this program always writes text.
            Ok(text) if text.trim().is_empty() => (
                Settings::default(),
                false,
                Loaded::Damaged("the file is empty".to_owned()),
            ),
            Ok(text) => match toml::from_str::<Settings>(&text) {
                Ok(mut s) => {
                    s.take_over_old();
                    (s, true, Loaded::Read)
                }
                // The parser's message may repeat a setting's value (a
                // folder name), which must not reach the log: only the line.
                Err(e) => {
                    let line = e
                        .span()
                        .map(|s| text.get(..s.start).unwrap_or("").matches('\n').count() + 1);
                    let why = match line {
                        Some(n) => format!("not valid at line {n}"),
                        None => "not valid".to_owned(),
                    };
                    (Settings::default(), false, Loaded::Damaged(why))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                (Settings::default(), true, Loaded::Missing)
            }
            Err(e) => (Settings::default(), false, Loaded::Damaged(e.to_string())),
        };
        let damage = match &how {
            Loaded::Damaged(why) => why.clone(),
            _ => String::new(),
        };
        (
            Self {
                path: path.to_path_buf(),
                settings,
                writable,
                damage,
            },
            how,
        )
    }

    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// For the user: why no setting can be changed.
    pub fn not_writable(&self) -> String {
        format!(
            "Settings cannot be changed: the file {} could not be read when the service started \
             ({}). Correct or delete it, then restart the computer.",
            self.path.display(),
            self.damage
        )
    }

    /// Changes the settings and saves them. Not saved, they stay as they
    /// were.
    pub fn change(&mut self, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
        let before = self.settings.clone();
        change(&mut self.settings);
        self.save().inspect_err(|_| self.settings = before)
    }

    /// To a new file first, which is on the disk before it takes the old
    /// one's place.
    pub fn save(&self) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::other(
                "the settings file could not be read at start, so it is left as it is",
            ));
        }
        let text = toml::to_string(&self.settings).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("toml.new");
        // A new file every time (see index-store's save).
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &self.path)?;
        #[cfg(unix)]
        if let Some(folder) = self.path.parent() {
            fs::File::open(folder)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_after_reads_absent_zero_and_days() {
        let mut s = Settings::default();
        assert_eq!(s.forget_after(Some("1-2")), Some(90));
        assert_eq!(s.forget_after(None), Some(90));
        s.set_forget_after("1-2", None);
        assert_eq!(s.forget_after(Some("1-2")), None);
        s.set_forget_after("1-2", Some(30));
        assert_eq!(s.forget_after(Some("1-2")), Some(30));
    }

    #[test]
    fn written_text_reads_back_the_same() {
        let mut s = Settings {
            administrator_rights: true,
            ..Settings::default()
        };
        s.set_forget_after("7-8", Some(5));
        s.fixed_drives = true;
        s.first_start_answered = true;
        s.known_fixed = vec!["7-8".into()];
        s.sources = vec![
            Source {
                volume: 1,
                drive: "7-8".into(),
                by_switch: true,
                excluded: vec![r"Work\old".into()],
                without_plugins: vec!["ocr".into()],
                place: r"C:\".into(),
                ..Source::default()
            },
            Source {
                volume: 2,
                drive: "9-10".into(),
                below: r"Photos\2024".into(),
                place: r"F:\Photos\2024".into(),
                ..Source::default()
            },
            Source {
                volume: 3,
                drive: r"net:\\nas\photos".into(),
                place: r"\\NAS\Photos".into(),
                owner: "S-1-5-21-1".into(),
                rescan_minutes: Some(30),
                ..Source::default()
            },
        ];
        let text = toml::to_string(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn network_sources_are_folders_with_an_owner() {
        let net = Source {
            drive: "net:/mnt/nas".into(),
            place: "/mnt/nas".into(),
            owner: "1000".into(),
            ..Source::default()
        };
        assert!(net.is_network() && net.is_folder());
        // Scheduled on Linux; on Windows the share reports its changes.
        assert_eq!(net.rescan_minutes(), if cfg!(windows) { 0 } else { 15 });
        let drive = Source {
            drive: "7-8".into(),
            ..Source::default()
        };
        assert!(!drive.is_network() && !drive.is_folder());
        assert_eq!(drive.rescan_minutes(), 0);
    }

    fn folder(name: &str) -> PathBuf {
        let base = test_folders::small();
        let dir = base.join("unit").join("service").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_empty_file_is_a_damaged_one() {
        let path = folder("settings-empty").join("service.toml");
        for text in ["", "\n"] {
            fs::write(&path, text).unwrap();
            let (file, how) = SettingsFile::load(&path);
            assert!(matches!(how, Loaded::Damaged(_)), "{how:?}");
            assert!(!file.is_writable());
            // Why, which file, and what to do.
            let said = file.not_writable();
            let Loaded::Damaged(why) = how else { continue };
            assert!(said.contains(&why), "{said}");
            assert!(said.contains(&file.path.display().to_string()), "{said}");
            assert!(said.contains("Correct or delete it"), "{said}");
        }
    }

    #[test]
    fn a_change_that_is_not_saved_is_put_back() {
        let dir = folder("settings-not-saved");
        let (mut file, _) = SettingsFile::load(&dir.join("service.toml"));
        // A folder where the new file goes: nothing can be written.
        fs::create_dir(dir.join("service.toml.new")).unwrap();
        assert!(file.change(|s| s.known_fixed = vec!["1-2".into()]).is_err());
        assert!(file.settings.known_fixed.is_empty());
    }

    #[test]
    fn an_older_file_is_read_without_a_loss() {
        let path = folder("settings-older").join("service.toml");
        let text = "excluded = ['/data/Work/old', '/data/photos/raw', '/elsewhere/x']\n\
            [[sources]]\nvolume = 1\ndrive = '1-1'\nplace = '/data'\n\
            [[sources]]\nvolume = 2\ndrive = '1-1'\nbelow = 'photos'\nplace = '/data/photos'\n\
            [[sources]]\nvolume = 3\ndrive = '2-2'\nplace = '/music'\n\
            [plugins.ocr]\non = true\n\
            [plugins.ocr.scope]\nchosen = true\ninclude = ['/data/photos', '/music/covers']\n\
            exclude = ['/data/photos/private']\n\
            [plugins.documents.scope]\nchosen = false\ninclude = ['/music']\nexclude = []\n\
            [plugins.none.scope]\nchosen = true\ninclude = []\nexclude = []\n";
        fs::write(&path, text).unwrap();
        let (file, how) = SettingsFile::load(&path);
        assert_eq!(how, Loaded::Read);
        let old = Path::new("Work").join("old").display().to_string();
        let of = |at: usize| {
            let source = &file.settings.sources[at];
            (source.excluded.clone(), source.without_plugins.clone())
        };
        // By name of the plugin: none is chosen for "none".
        assert_eq!(of(0), (vec![old], vec!["none".into(), "ocr".into()]));
        assert_eq!(of(1), (vec!["raw".into()], vec!["none".into()]));
        assert_eq!(of(2), (vec![], vec!["none".into()]), "a folder of it was");
        assert!(file.settings.plugins["ocr"].on);

        // Saved, it has none of the old settings and reads back the same.
        file.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("scope") && !text.contains("chosen"),
            "{text}"
        );
        let (again, _) = SettingsFile::load(&path);
        assert_eq!(again.settings, file.settings);
    }

    #[test]
    fn unknown_keys_are_refused() {
        assert!(toml::from_str::<Settings>("userz = []").is_err());
    }
}

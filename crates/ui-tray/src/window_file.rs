//! `window.toml` in the user settings folder: the window's size and
//! place, the column widths, the sort, the look (Settings > General),
//! the offline tick (Settings > Search) and the folder Share paths last
//! saved to.
//! A file that cannot be read is set aside and the defaults are used; an
//! Appearance value that cannot be read gives that value's default.

use std::io;
use std::path::{Path, PathBuf};

use core_protocol::message::SortKey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::appearance::{Accent, Theme};
use crate::columns;
use crate::shortcut::{Choice, HistoryChoice, PreviewChoice};
use crate::user_file::{self, Loaded};

pub const FILE_NAME: &str = "window.toml";
/// The smallest window, in points.
pub const MIN_SIZE: [f32; 2] = [480.0, 300.0];
/// The width of the preview pane: the least, a new installation's and the most.
pub const PREVIEW_WIDTH: [f32; 3] = [220.0, 360.0, 10_000.0];
/// The same of the history pane.
pub const HISTORY_WIDTH: [f32; 3] = [180.0, 280.0, 10_000.0];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct WindowFile {
    /// Inside size, in points.
    pub size: [f32; 2],
    /// Top left corner of the window, in points, and the points-to-pixels
    /// scale it was saved at.
    pub position: Option<[f32; 2]>,
    pub scale: f32,
    /// Column widths, shares of the row.
    #[serde(deserialize_with = "own_columns")]
    pub columns: columns::Widths,
    /// The same of the paired computers' table.
    #[serde(deserialize_with = "peer_columns")]
    pub peer_columns: columns::PeerWidths,
    pub sort: SortKey,
    pub descending: bool,
    /// The window opens with the saved size and place; otherwise centered.
    #[serde(deserialize_with = "or_default_true")]
    pub remember: bool,
    #[serde(deserialize_with = "or_default")]
    pub theme: Theme,
    #[serde(deserialize_with = "or_default")]
    pub accent: Accent,
    /// Settings > Search > "Show files on disconnected drives".
    #[serde(deserialize_with = "or_default")]
    pub show_offline: bool,
    /// Share paths > Save as TXT or CSV: the folder the save dialog opens
    /// in, the last one used.
    #[serde(deserialize_with = "or_default")]
    pub save_folder: Option<PathBuf>,
    /// Settings > General: the shortcut that shows or hides the window.
    #[serde(deserialize_with = "or_default")]
    pub shortcut: Choice,
    /// "Not now" of the alert that text is locked: the time of the lock it
    /// was chosen for.
    #[serde(deserialize_with = "or_default")]
    pub alert_hidden: u64,
    /// The preview pane is shown, how wide it is in points, and the
    /// shortcut that turns it on and off.
    #[serde(deserialize_with = "or_default")]
    pub preview: bool,
    #[serde(deserialize_with = "preview_width")]
    pub preview_width: f32,
    #[serde(deserialize_with = "or_default")]
    pub preview_shortcut: PreviewChoice,
    /// A Markdown file is shown as its source.
    #[serde(deserialize_with = "or_default")]
    pub preview_source: bool,
    /// The volume of videos in the preview pane, from 0 to 1.
    #[serde(deserialize_with = "volume")]
    pub preview_volume: f32,
    /// The history pane is shown, how wide it is in points, and the
    /// shortcut that opens and closes it.
    #[serde(deserialize_with = "or_default")]
    pub history: bool,
    #[serde(deserialize_with = "history_width")]
    pub history_width: f32,
    #[serde(deserialize_with = "or_default")]
    pub history_shortcut: HistoryChoice,
    /// Settings > General > "Start CenterSearch with the system".
    #[serde(deserialize_with = "or_default_true")]
    pub start_with_system: bool,
    /// Settings > General > "Start in the tray": at sign-in the window stays
    /// hidden.
    #[serde(deserialize_with = "or_default")]
    pub start_in_tray: bool,
    /// Settings > About: "Check for updates when CenterSearch starts", the
    /// newest version found, and the one "Not now" was clicked for.
    #[serde(deserialize_with = "or_default")]
    pub check_updates: bool,
    #[serde(deserialize_with = "or_default")]
    pub newest_version: String,
    #[serde(deserialize_with = "or_default")]
    pub hidden_version: String,
}

/// The value, or its default when it cannot be read.
fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(toml::Value::deserialize(d)?.try_into().unwrap_or_default())
}

fn or_default_true<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(toml::Value::deserialize(d)?.as_bool().unwrap_or(true))
}

fn preview_width<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    width_in(d, PREVIEW_WIDTH)
}

fn history_width<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    width_in(d, HISTORY_WIDTH)
}

fn own_columns<'de, D: Deserializer<'de>>(d: D) -> Result<columns::Widths, D::Error> {
    Ok(columns::saved(d)?.unwrap_or(columns::DEFAULT))
}

fn peer_columns<'de, D: Deserializer<'de>>(d: D) -> Result<columns::PeerWidths, D::Error> {
    let widths: Option<columns::PeerWidths> = toml::Value::deserialize(d)?.try_into().ok();
    Ok(widths
        .filter(|w| columns::valid(w))
        .unwrap_or(columns::PEER_DEFAULT))
}

fn volume<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    let volume: Option<f32> = toml::Value::deserialize(d)?.try_into().ok();
    Ok(volume.filter(|v| (0.0..=1.0).contains(v)).unwrap_or(1.0))
}

fn width_in<'de, D: Deserializer<'de>>(
    d: D,
    [least, new, most]: [f32; 3],
) -> Result<f32, D::Error> {
    let width: Option<f32> = toml::Value::deserialize(d)?.try_into().ok();
    Ok(width.filter(|w| (least..=most).contains(w)).unwrap_or(new))
}

impl Default for WindowFile {
    fn default() -> Self {
        Self {
            size: [960.0, 600.0],
            position: None,
            scale: 1.0,
            columns: columns::DEFAULT,
            peer_columns: columns::PEER_DEFAULT,
            sort: SortKey::Relevance,
            descending: false,
            remember: true,
            theme: Theme::System,
            accent: Accent::System,
            show_offline: false,
            save_folder: None,
            shortcut: Choice::default(),
            alert_hidden: 0,
            preview: false,
            preview_width: PREVIEW_WIDTH[1],
            preview_shortcut: PreviewChoice::default(),
            preview_source: false,
            preview_volume: 1.0,
            history: false,
            history_width: HISTORY_WIDTH[1],
            history_shortcut: HistoryChoice::default(),
            start_with_system: true,
            start_in_tray: false,
            check_updates: false,
            newest_version: String::new(),
            hidden_version: String::new(),
        }
    }
}

impl WindowFile {
    /// Whether every value can be used.
    pub fn usable(&self) -> bool {
        let finite = |v: &[f32]| v.iter().all(|x| x.is_finite());
        finite(&self.size)
            && self.size[0] >= MIN_SIZE[0]
            && self.size[1] >= MIN_SIZE[1]
            && self.size.iter().all(|s| *s <= 100_000.0)
            && self
                .position
                .is_none_or(|p| finite(&p) && p.iter().all(|v| v.abs() <= 1e6))
            && self.scale.is_finite()
            && (0.25..=8.0).contains(&self.scale)
            && columns::valid(&self.columns)
    }

    /// Takes the window's size, place and scale, while they are remembered.
    /// A place that is not known (Wayland) leaves the saved one.
    pub fn set_place(&mut self, size: [f32; 2], position: Option<[f32; 2]>, scale: f32) {
        if self.remember {
            self.size = size;
            if position.is_some() {
                self.position = position;
            }
            self.scale = scale;
        }
    }

    /// The window's top left corner in pixels, if one is saved.
    pub fn pixel_position(&self) -> Option<[i32; 2]> {
        self.position.map(|p| {
            [
                (p[0] * self.scale).round() as i32,
                (p[1] * self.scale).round() as i32,
            ]
        })
    }
}

/// The file's place.
pub fn path() -> io::Result<PathBuf> {
    Ok(crate::folders::user_settings()?.join(FILE_NAME))
}

/// Reads the file; see [`user_file::load`].
pub fn load(path: &Path) -> Loaded<WindowFile> {
    user_file::load(path, "The window's settings", WindowFile::usable)
}

/// Whether the account wants CenterSearch at its sign-in. Only read: a file
/// that cannot be used is set aside, and told, when the window opens.
pub fn starts_at_sign_in(path: &Path) -> bool {
    tick(path, "start_with_system").unwrap_or(true)
}

/// Whether only the tray icon appears then. Only read, as above.
pub fn starts_in_tray(path: &Path) -> bool {
    tick(path, "start_in_tray").unwrap_or(false)
}

fn tick(path: &Path, name: &str) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let file: toml::Table = toml::from_str(&text).ok()?;
    file.get(name)?.as_bool()
}

pub fn save(path: &Path, file: &WindowFile) -> io::Result<()> {
    user_file::save(path, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values in `text`, if they can be used.
    fn parse(text: &str) -> Option<WindowFile> {
        toml::from_str::<WindowFile>(text)
            .ok()
            .filter(WindowFile::usable)
    }

    /// Under the test folder, as the other crates' tests.
    fn folder(name: &str) -> PathBuf {
        let base = test_folders::small();
        let p = base.join("unit").join("ui-tray").join(name);
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn missing_file_gives_defaults() {
        let l = load(&folder("missing").join(FILE_NAME));
        assert_eq!(l.value, WindowFile::default());
        assert!(l.writable);
    }

    #[test]
    fn saved_and_read_back() {
        let p = folder("saved").join(FILE_NAME);
        let f = WindowFile {
            size: [1200.0, 700.0],
            position: Some([-1500.0, 40.0]),
            scale: 1.5,
            columns: [0.3, 0.1, 0.2, 0.1, 0.2, 0.1],
            peer_columns: [0.2, 0.1, 0.2, 0.1, 0.1, 0.1, 0.2],
            sort: SortKey::Size,
            descending: true,
            remember: false,
            theme: Theme::Dark,
            accent: Accent::Violet,
            show_offline: true,
            save_folder: Some(PathBuf::from("/home/user/Lists")),
            shortcut: Choice(crate::shortcut::Shortcut::parse("Alt+F2")),
            alert_hidden: 1_700_000_000_000,
            preview: true,
            preview_width: 512.0,
            preview_shortcut: PreviewChoice(crate::shortcut::Shortcut::parse("Alt+F3")),
            preview_source: true,
            preview_volume: 0.25,
            history: true,
            history_width: 333.0,
            history_shortcut: HistoryChoice(None),
            start_with_system: false,
            start_in_tray: false,
            check_updates: true,
            newest_version: "1.2.3".into(),
            hidden_version: "1.2.2".into(),
        };
        save(&p, &f).unwrap();
        let l = load(&p);
        assert_eq!(l.value, f);
        assert!(l.writable);
        assert_eq!(l.value.pixel_position(), Some([-2250, 60]));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_preview_width_that_cannot_be_used_is_a_new_installations() {
        for text in [
            "preview_width = 3.0",
            "preview_width = \"x\"",
            "preview_width = nan",
        ] {
            let f = parse(text).unwrap();
            assert_eq!(
                (f.preview, f.preview_width),
                (false, PREVIEW_WIDTH[1]),
                "{text}"
            );
        }
    }

    #[test]
    fn widths_of_the_paired_table_that_cannot_be_used_leave_the_rest() {
        for text in ["peer_columns = [0.9, 0.9]", "peer_columns = \"x\""] {
            let f = parse(&format!("sort = \"Name\"\n{text}")).unwrap();
            assert_eq!(f.peer_columns, columns::PEER_DEFAULT, "{text}");
            assert_eq!(f.sort, SortKey::Name);
        }
    }

    #[test]
    fn widths_saved_for_fewer_columns_give_way_to_the_standard_ones() {
        let text = "sort = \"Name\"\ncolumns = [0.4, 0.3, 0.1, 0.2]\n\
                    peer_columns = [0.3, 0.3, 0.1, 0.1, 0.2]";
        let f = parse(text).unwrap();
        assert_eq!(f.columns, columns::DEFAULT);
        assert_eq!(f.peer_columns, columns::PEER_DEFAULT);
        assert_eq!(f.sort, SortKey::Name);
    }

    #[test]
    fn a_damaged_file_is_set_aside() {
        let dir = folder("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE_NAME);
        for (i, text) in [
            "size = [",
            "size = [10.0, 10.0]",
            "columns = [0.9, 0.9, 0.9, 0.9, 0.9, 0.9]",
            "columns = \"x\"",
            "scale = 0.0",
            "sort = \"Nowhere\"",
            "unknown = 1",
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(&p, text).unwrap();
            let l = load(&p);
            assert_eq!(l.value, WindowFile::default(), "{text}");
            assert!(l.writable && l.problem.is_some(), "{text}");
            // Each under a name of its own.
            let number = if i == 0 {
                String::new()
            } else {
                (i + 1).to_string()
            };
            let kept = p.with_extension(format!("toml.bad{number}"));
            assert_eq!(std::fs::read_to_string(kept).unwrap(), text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_the_appearance_values_gives_their_defaults() {
        let f = parse("sort = \"Name\"\n").unwrap();
        assert!(f.remember);
        assert_eq!(f.theme, Theme::System);
        assert_eq!(f.accent, Accent::System);
        assert_eq!(f.sort, SortKey::Name);
    }

    #[test]
    fn the_appearance_values_are_written_and_read_back() {
        let f = WindowFile {
            remember: false,
            theme: Theme::SolarizedDark,
            accent: Accent::Magenta,
            ..WindowFile::default()
        };
        let text = toml::to_string(&f).unwrap();
        assert!(text.contains("theme = \"solarized-dark\""), "{text}");
        assert!(text.contains("accent = \"magenta\""), "{text}");
        assert!(text.contains("remember = false"), "{text}");
        assert_eq!(parse(&text), Some(f));
    }

    #[test]
    fn a_wrong_appearance_value_gives_its_default_and_keeps_the_rest() {
        let f =
            parse("theme = \"pink\"\naccent = 5\nremember = \"yes\"\nsort = \"Name\"\n").unwrap();
        assert!(f.remember);
        assert_eq!(f.theme, Theme::System);
        assert_eq!(f.accent, Accent::System);
        assert_eq!(f.sort, SortKey::Name);
        let f = parse("theme = \"light\"\naccent = \"pink\"\n").unwrap();
        assert_eq!(f.theme, Theme::Light);
        assert_eq!(f.accent, Accent::System);
    }

    #[test]
    fn the_offline_tick_is_off_unless_saved_on() {
        assert!(!parse("sort = \"Name\"\n").unwrap().show_offline);
        assert!(
            !parse("show_offline = \"yes\"\nsort = \"Name\"\n")
                .unwrap()
                .show_offline
        );
        let on = parse("show_offline = true\n").unwrap();
        assert!(on.show_offline);
        let text = toml::to_string(&on).unwrap();
        assert!(text.contains("show_offline = true"), "{text}");
    }

    #[test]
    fn the_shortcut_is_kept_and_a_missing_or_unreadable_one_is_ctrl_alt_s() {
        use crate::shortcut::{Choice, Shortcut};
        let default = Choice::default();
        assert_eq!(parse("sort = \"Name\"\n").unwrap().shortcut, default);
        assert_eq!(parse("shortcut = 5\n").unwrap().shortcut, default);
        assert_eq!(parse("shortcut = \"what\"\n").unwrap().shortcut, default);
        assert_eq!(parse("shortcut = \"\"\n").unwrap().shortcut, Choice(None));
        let chosen = parse("shortcut = \"Ctrl+Shift+F5\"\n").unwrap();
        assert_eq!(chosen.shortcut.0, Shortcut::parse("Ctrl+Shift+F5"));
        let text = toml::to_string(&chosen).unwrap();
        assert!(text.contains("shortcut = \"Ctrl+Shift+F5\""), "{text}");
        let none = WindowFile {
            shortcut: Choice(None),
            ..WindowFile::default()
        };
        assert_eq!(parse(&toml::to_string(&none).unwrap()), Some(none));
    }

    #[test]
    fn the_save_folder_is_none_unless_saved() {
        assert_eq!(parse("sort = \"Name\"\n").unwrap().save_folder, None);
        assert_eq!(
            parse("save_folder = 5\nsort = \"Name\"\n")
                .unwrap()
                .save_folder,
            None
        );
        assert_eq!(
            parse("save_folder = \"/tmp/lists\"\n").unwrap().save_folder,
            Some(PathBuf::from("/tmp/lists"))
        );
    }

    #[test]
    fn the_place_is_kept_while_not_remembered() {
        let mut f = WindowFile {
            remember: false,
            position: Some([10.0, 20.0]),
            ..WindowFile::default()
        };
        f.set_place([800.0, 500.0], Some([300.0, 200.0]), 1.25);
        assert_eq!(f.size, WindowFile::default().size);
        assert_eq!(f.position, Some([10.0, 20.0]));
        assert_eq!(f.scale, 1.0);
        f.remember = true;
        f.set_place([800.0, 500.0], Some([300.0, 200.0]), 1.25);
        assert_eq!(f.size, [800.0, 500.0]);
        assert_eq!(f.position, Some([300.0, 200.0]));
        assert_eq!(f.scale, 1.25);
    }

    #[test]
    fn the_size_is_kept_when_the_place_is_not_known() {
        // Wayland does not tell a window where it is.
        let mut f = WindowFile {
            position: Some([10.0, 20.0]),
            ..WindowFile::default()
        };
        f.set_place([700.0, 400.0], None, 1.0);
        assert_eq!(f.size, [700.0, 400.0]);
        assert_eq!(f.position, Some([10.0, 20.0]));
    }

    #[test]
    fn partial_file_fills_in_defaults() {
        let dir = folder("partial");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE_NAME);
        std::fs::write(&p, "sort = \"Name\"\n").unwrap();
        let l = load(&p);
        assert_eq!(l.value.sort, SortKey::Name);
        assert_eq!(l.value.size, WindowFile::default().size);
        assert!(l.writable);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_window_opens_at_sign_in_unless_the_account_turned_it_off() {
        let p = folder("sign-in").join(FILE_NAME);
        assert!(starts_at_sign_in(&p), "no file");
        let mut file = WindowFile::default();
        save(&p, &file).unwrap();
        assert!(starts_at_sign_in(&p));
        file.start_with_system = false;
        save(&p, &file).unwrap();
        assert!(!starts_at_sign_in(&p));
        assert_eq!(load(&p).value, file);
        std::fs::write(&p, "[broken").unwrap();
        assert!(starts_at_sign_in(&p));
        assert!(p.exists(), "only read");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn the_start_in_the_tray_is_off_unless_the_account_turned_it_on() {
        let p = folder("in-tray").join(FILE_NAME);
        assert!(!starts_in_tray(&p), "no file");
        let mut file = WindowFile::default();
        save(&p, &file).unwrap();
        assert!(!starts_in_tray(&p));
        file.start_in_tray = true;
        save(&p, &file).unwrap();
        assert!(starts_in_tray(&p));
        std::fs::write(&p, "start_in_tray = \"x\"").unwrap();
        assert!(!starts_in_tray(&p) && !load(&p).value.start_in_tray);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}

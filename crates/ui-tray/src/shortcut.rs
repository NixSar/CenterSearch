//! The keyboard shortcut that shows or hides the window from any program
//! (Settings > General): what it is made of and how it reads as text.

use std::fmt;

/// The keys a shortcut can end in, by the name shown and saved.
pub const KEYS: [&str; 72] = [
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "Space",
    "Enter",
    "Tab",
    "Up",
    "Down",
    "Left",
    "Right",
    "Home",
    "End",
    "Page Up",
    "Page Down",
    "Insert",
    "Delete",
    "-",
    "=",
    "[",
    "]",
    ";",
    "'",
    ",",
    ".",
    "/",
    "\\",
    "`",
];

/// A key with Ctrl or Alt, and Shift if wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// One of [`KEYS`].
    pub key: &'static str,
}

/// The shortcut of a new installation: Ctrl+Alt+S.
pub const DEFAULT: Shortcut = Shortcut {
    ctrl: true,
    alt: true,
    shift: false,
    key: "S",
};

fn key_named(name: &str) -> Option<&'static str> {
    KEYS.iter()
        .copied()
        .find(|k| k.eq_ignore_ascii_case(name.trim()))
}

impl Shortcut {
    /// The shortcut of a key pressed with these keys held. `None` when the
    /// key is not one of [`KEYS`], or neither Ctrl nor Alt is held: such a
    /// key would be taken from every program's typing.
    pub fn from_press(key: &str, ctrl: bool, alt: bool, shift: bool) -> Option<Self> {
        let key = key_named(key)?;
        (ctrl || alt).then_some(Self {
            ctrl,
            alt,
            shift,
            key,
        })
    }

    /// Reads what [`fmt::Display`] writes, in any case.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<&str> = text.split('+').collect();
        let key = parts.pop()?;
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        for part in parts {
            let held = match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" => &mut ctrl,
                "alt" => &mut alt,
                "shift" => &mut shift,
                _ => return None,
            };
            if std::mem::replace(held, true) {
                return None;
            }
        }
        Self::from_press(key, ctrl, alt, shift)
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key)
    }
}

/// What a key press means while Settings asks for a new shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    /// Escape alone: the shortcut in use stays.
    Cancel,
    Taken(Shortcut),
    /// The key is not one of [`KEYS`].
    KeyNotOffered,
    /// A key of [`KEYS`] with neither Ctrl nor Alt held.
    NeedsCtrlOrAlt,
}

/// The meaning of `key` pressed with these keys held.
pub fn pressed(key: &str, ctrl: bool, alt: bool, shift: bool) -> Pressed {
    if key == "Escape" && !(ctrl || alt || shift) {
        return Pressed::Cancel;
    }
    if key_named(key).is_none() {
        return Pressed::KeyNotOffered;
    }
    Shortcut::from_press(key, ctrl, alt, shift).map_or(Pressed::NeedsCtrlOrAlt, Pressed::Taken)
}

/// The saved choice: a shortcut, or none. As text a shortcut reads as
/// [`Shortcut`] writes it and none is empty; text that is neither gives
/// [`DEFAULT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "String")]
pub struct Choice(pub Option<Shortcut>);

impl Default for Choice {
    fn default() -> Self {
        Self(Some(DEFAULT))
    }
}

impl From<String> for Choice {
    fn from(text: String) -> Self {
        if text.trim().is_empty() {
            return Self(None);
        }
        Shortcut::parse(&text).map_or_else(Self::default, |s| Self(Some(s)))
    }
}

impl From<Choice> for String {
    fn from(choice: Choice) -> Self {
        choice.0.map(|s| s.to_string()).unwrap_or_default()
    }
}

/// The shortcut that turns the preview pane on and off inside the window:
/// Ctrl+P in a new installation. Read and written as [`Choice`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "String")]
pub struct PreviewChoice(pub Option<Shortcut>);

pub const PREVIEW_DEFAULT: Shortcut = Shortcut {
    ctrl: true,
    alt: false,
    shift: false,
    key: "P",
};

impl Default for PreviewChoice {
    fn default() -> Self {
        Self(Some(PREVIEW_DEFAULT))
    }
}

impl From<String> for PreviewChoice {
    fn from(text: String) -> Self {
        if text.trim().is_empty() {
            return Self(None);
        }
        Shortcut::parse(&text).map_or_else(Self::default, |s| Self(Some(s)))
    }
}

impl From<PreviewChoice> for String {
    fn from(choice: PreviewChoice) -> Self {
        Choice(choice.0).into()
    }
}

/// The shortcut that opens and closes the history pane inside the window:
/// Ctrl+H in a new installation. Read and written as [`Choice`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "String")]
pub struct HistoryChoice(pub Option<Shortcut>);

pub const HISTORY_DEFAULT: Shortcut = Shortcut {
    ctrl: true,
    alt: false,
    shift: false,
    key: "H",
};

impl Default for HistoryChoice {
    fn default() -> Self {
        Self(Some(HISTORY_DEFAULT))
    }
}

impl From<String> for HistoryChoice {
    fn from(text: String) -> Self {
        if text.trim().is_empty() {
            return Self(None);
        }
        Shortcut::parse(&text).map_or_else(Self::default, |s| Self(Some(s)))
    }
}

impl From<HistoryChoice> for String {
    fn from(choice: HistoryChoice) -> Self {
        Choice(choice.0).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_reads_as_text_and_back() {
        for text in [
            "Ctrl+Alt+S",
            "Ctrl+Shift+F5",
            "Alt+Space",
            "Ctrl+Page Up",
            "Alt+/",
            "Ctrl+`",
        ] {
            let shortcut = Shortcut::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(shortcut.to_string(), text);
        }
        assert_eq!(DEFAULT.to_string(), "Ctrl+Alt+S");
        assert_eq!(Shortcut::parse("ctrl + alt + s"), Some(DEFAULT));
    }

    #[test]
    fn text_that_is_no_shortcut_gives_none() {
        for text in [
            "",
            "S",
            "Shift+S",
            "Ctrl+",
            "Ctrl+Ctrl+S",
            "Win+S",
            "Ctrl+Escape",
            "Ctrl+SS",
        ] {
            assert_eq!(Shortcut::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_press_is_taken_only_with_ctrl_or_alt_and_a_key_on_offer() {
        let taken = Shortcut::from_press("f5", true, false, true).unwrap();
        assert_eq!(taken.to_string(), "Ctrl+Shift+F5");
        assert!(Shortcut::from_press("S", false, true, false).is_some());
        assert_eq!(Shortcut::from_press("S", false, false, false), None);
        assert_eq!(Shortcut::from_press("S", false, false, true), None);
        assert_eq!(Shortcut::from_press("Escape", true, true, false), None);
    }

    #[test]
    fn while_a_new_shortcut_is_asked_for_a_press_cancels_is_taken_or_is_not() {
        assert_eq!(pressed("Escape", false, false, false), Pressed::Cancel);
        assert_eq!(
            pressed("Escape", true, false, false),
            Pressed::KeyNotOffered
        );
        assert_eq!(pressed("F13", true, false, false), Pressed::KeyNotOffered);
        assert_eq!(
            pressed("Backspace", false, false, false),
            Pressed::KeyNotOffered
        );
        assert_eq!(pressed("S", false, false, false), Pressed::NeedsCtrlOrAlt);
        assert_eq!(pressed("S", false, false, true), Pressed::NeedsCtrlOrAlt);
        assert_eq!(pressed("S", true, true, false), Pressed::Taken(DEFAULT));
    }

    #[test]
    fn spaces_around_a_part_do_not_matter() {
        let shortcut = Shortcut::parse(" ctrl + page up ").unwrap();
        assert_eq!(shortcut.to_string(), "Ctrl+Page Up");
        assert_eq!(Choice::from("  ".to_owned()), Choice(None));
    }

    #[test]
    fn the_preview_shortcut_is_ctrl_p_until_another_or_none_is_chosen() {
        assert_eq!(String::from(PreviewChoice::default()), "Ctrl+P");
        assert_eq!(
            PreviewChoice::from("what".to_owned()),
            PreviewChoice::default()
        );
        assert_eq!(PreviewChoice::from(String::new()), PreviewChoice(None));
        let chosen = PreviewChoice::from("Alt+F3".to_owned());
        assert_eq!(chosen.0, Shortcut::parse("Alt+F3"));
    }

    #[test]
    fn the_history_shortcut_is_ctrl_h_until_another_or_none_is_chosen() {
        assert_eq!(String::from(HistoryChoice::default()), "Ctrl+H");
        assert_eq!(HistoryChoice::from(String::new()), HistoryChoice(None));
        let chosen = HistoryChoice::from("Alt+F4".to_owned());
        assert_eq!(chosen.0, Shortcut::parse("Alt+F4"));
    }

    #[test]
    fn the_saved_choice_is_a_shortcut_none_or_the_default() {
        assert_eq!(
            Choice::from("Alt+F2".to_owned()).0.unwrap().to_string(),
            "Alt+F2"
        );
        assert_eq!(Choice::from(String::new()), Choice(None));
        assert_eq!(Choice::from("nonsense".to_owned()), Choice::default());
        assert_eq!(String::from(Choice(None)), "");
        assert_eq!(String::from(Choice::default()), "Ctrl+Alt+S");
    }
}

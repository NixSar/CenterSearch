//! Which reading model a text line gets. No model tells a line's script,
//! so a line is read by every script the user's settings allow and the
//! best reading is taken.

/// The scripts there is a reading model for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Latin,
    Cyrillic,
    Greek,
    Chinese,
    Korean,
}

impl Script {
    pub const ALL: [Self; 5] = [
        Self::Latin,
        Self::Cyrillic,
        Self::Greek,
        Self::Chinese,
        Self::Korean,
    ];

    /// The name in the pack's file names and in the plugin's setting keys.
    pub fn id(self) -> &'static str {
        match self {
            Self::Latin => "latin",
            Self::Cyrillic => "cyrillic",
            Self::Greek => "greek",
            Self::Chinese => "chinese",
            Self::Korean => "korean",
        }
    }
}

/// The user's choice for one script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Use {
    /// Read by this script while scripts are decided automatically.
    #[default]
    Detect,
    /// Always read by this script; it wins over the others when their
    /// readings count alike.
    Always,
    Never,
}

impl Use {
    /// The choice by its text in the settings.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "Detect" => Some(Self::Detect),
            "Always use" => Some(Self::Always),
            "Never use" => Some(Self::Never),
            _ => None,
        }
    }
}

/// The settings that decide the scripts tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scripts {
    /// "Decide the script of each line automatically".
    pub auto: bool,
    /// Per script, in the order of [`Script::ALL`].
    pub uses: [Use; 5],
}

impl Default for Scripts {
    fn default() -> Self {
        Self {
            auto: true,
            uses: [Use::Detect; 5],
        }
    }
}

impl Scripts {
    fn choice(&self, script: Script) -> Use {
        self.uses[Script::ALL.iter().position(|s| *s == script).unwrap_or(0)]
    }

    /// The scripts a line is read by: first the ones on "Always use", then,
    /// while `auto` is on, the ones on "Detect". One on "Never use" is
    /// left out.
    pub fn allowed(&self) -> Vec<Script> {
        let mut allowed: Vec<Script> = Script::ALL
            .into_iter()
            .filter(|s| match self.choice(*s) {
                Use::Always => true,
                Use::Detect => self.auto,
                Use::Never => false,
            })
            .collect();
        allowed.sort_by_key(|s| self.choice(*s) != Use::Always);
        allowed
    }

    /// Whether the script is on "Always use".
    pub fn always(&self, script: Script) -> bool {
        self.choice(script) == Use::Always
    }
}

/// A line no small model is this sure of is read by the large models
/// (Chinese, Korean) too.
pub const DOUBT: f32 = 0.95;
/// A later script wins a line only when its result is better by more than
/// this.
const CLEARLY: f32 = 0.01;

/// Which of several scripts' readings of one line is taken. Each is the
/// text and how sure its model is (0 to 1). A reading counts by how sure
/// it is and by how much of the line it covers: a model that knows the
/// script reads every character, one that does not skips many. Of
/// readings that count alike the earlier wins. `None` when none has text.
pub fn best(readings: &[(&str, f32)]) -> Option<usize> {
    let length = |text: &str| text.chars().filter(|c| !c.is_whitespace()).count();
    let longest = readings
        .iter()
        .map(|r| length(r.0))
        .max()
        .filter(|n| *n > 0)?;
    let mut best: Option<(usize, f32)> = None;
    for (i, (text, sure)) in readings.iter().enumerate() {
        if length(text) == 0 {
            continue;
        }
        let counts = sure * length(text) as f32 / longest as f32;
        if best.is_none_or(|b| counts > b.1 + CLEARLY) {
            best = Some((i, counts));
        }
    }
    best.map(|b| b.0)
}

#[cfg(test)]
mod tests {
    use super::Script::{Chinese, Cyrillic, Greek, Korean, Latin};
    use super::*;

    fn with(auto: bool, set: &[(Script, Use)]) -> Scripts {
        let mut scripts = Scripts {
            auto,
            ..Scripts::default()
        };
        for (script, to) in set {
            scripts.uses[Script::ALL.iter().position(|s| s == script).unwrap()] = *to;
        }
        scripts
    }

    #[test]
    fn the_scripts_tried_follow_the_settings() {
        assert_eq!(Scripts::default().allowed(), Script::ALL);
        let set = with(true, &[(Cyrillic, Use::Always), (Korean, Use::Never)]);
        assert_eq!(set.allowed(), [Cyrillic, Latin, Greek, Chinese]);
        assert!(set.always(Cyrillic) && !set.always(Latin));
        let manual = with(false, &[(Cyrillic, Use::Always), (Latin, Use::Always)]);
        assert_eq!(manual.allowed(), [Latin, Cyrillic]);
        assert!(with(false, &[]).allowed().is_empty());
    }

    #[test]
    fn the_surest_reading_wins() {
        assert_eq!(best(&[("abc", 0.6), ("абв", 0.98), ("αβγ", 0.7)]), Some(1));
        assert_eq!(best(&[("", 0.0), ("", 0.0)]), None);
        assert_eq!(best(&[]), None);
        assert_eq!(best(&[("", 0.0), ("한국어", 0.9)]), Some(1));
    }

    #[test]
    fn a_reading_that_skips_characters_loses_to_one_that_has_them_all() {
        // The Latin model on a Greek line: sure of the letters that look
        // Latin, silent on the rest.
        assert_eq!(
            best(&[("Kahuepa oe", 0.99), ("Καλημέρα σε όλους", 0.97)]),
            Some(1)
        );
        assert_eq!(best(&[("x", 1.0), ("我们今天去公园散步", 0.9)]), Some(1));
    }

    #[test]
    fn of_readings_alike_the_earlier_wins() {
        // English is read the same by every model.
        assert_eq!(best(&[("The fox", 0.987), ("The fox", 0.990)]), Some(0));
        assert_eq!(best(&[("The fox", 0.95), ("The fox", 0.97)]), Some(1));
    }

    #[test]
    fn a_choice_is_read_from_its_text() {
        assert_eq!(Use::parse("Always use"), Some(Use::Always));
        assert_eq!(Use::parse("Never use"), Some(Use::Never));
        assert_eq!(Use::parse("Detect"), Some(Use::Detect));
        assert_eq!(Use::parse("always"), None);
    }
}

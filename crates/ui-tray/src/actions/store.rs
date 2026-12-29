//! The custom actions, kept in `actions.toml` in the user settings folder,
//! next to `window.toml` and `searches.toml`. Only Settings > Right-click menu
//! writes it: a whole new file each time, put in place of the old one.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::custom::{self, CustomAction};
use crate::user_file::{self, Loaded};

pub const FILE_NAME: &str = "actions.toml";
/// Most custom actions.
pub const MAX_ACTIONS: usize = 10;

/// Everything in `actions.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Actions {
    #[serde(default, rename = "action")]
    pub list: Vec<CustomAction>,
}

impl Actions {
    /// Adds an action, checked first.
    pub fn add(&mut self, a: CustomAction) -> Result<(), String> {
        if self.list.len() >= MAX_ACTIONS {
            return Err(format!(
                "There can be at most {MAX_ACTIONS} commands. Remove one to add another."
            ));
        }
        custom::check_new(&a)?;
        self.list.push(a);
        Ok(())
    }

    /// Changes action `i`, checked first.
    pub fn change(&mut self, i: usize, a: CustomAction) -> Result<(), String> {
        custom::check_new(&a)?;
        let Some(slot) = self.list.get_mut(i) else {
            return Err("This command is no longer in the list.".to_owned());
        };
        *slot = a;
        Ok(())
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.list.len() {
            self.list.remove(i);
        }
    }

    fn usable(&self) -> bool {
        self.list.len() <= MAX_ACTIONS && self.list.iter().all(|a| custom::check(a).is_ok())
    }
}

/// The file's place.
pub fn path() -> io::Result<PathBuf> {
    Ok(crate::folders::user_settings()?.join(FILE_NAME))
}

/// Reads the file; see [`user_file::load`].
pub fn load(path: &Path) -> Loaded<Actions> {
    user_file::load(path, "The list of your commands", Actions::usable)
}

pub fn save(path: &Path, actions: &Actions) -> io::Result<()> {
    user_file::save(path, actions)
}

#[cfg(test)]
mod tests {
    use super::super::custom::{Shell, Step};
    use super::*;

    fn step(program: &str, arguments: &str) -> Step {
        Step {
            program: program.into(),
            arguments: arguments.into(),
            ..Step::default()
        }
    }

    fn convert() -> CustomAction {
        CustomAction {
            name: "Convert to MP3".into(),
            console: true,
            steps: vec![step(
                r"C:\my tools\ffmpeg.exe",
                r#"-i "{path}" "{path}.mp3""#,
            )],
        }
    }

    fn folder(name: &str) -> PathBuf {
        let base = test_folders::small();
        let p = base.join("unit").join("ui-tray").join(name);
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn at_most_ten_and_each_checked() {
        let mut a = Actions::default();
        for _ in 0..MAX_ACTIONS {
            a.add(convert()).unwrap();
        }
        assert!(a.add(convert()).is_err());
        let mut bad = convert();
        bad.steps[0].arguments.push_str(" {paths}");
        assert!(a.change(0, bad).is_err());
        assert_eq!(a.list[0], convert());
        // A place past the end of the list is refused.
        assert!(a.change(MAX_ACTIONS, convert()).is_err());
        assert_eq!(a.list.len(), MAX_ACTIONS);
        a.remove(0);
        assert_eq!(a.list.len(), MAX_ACTIONS - 1);
    }

    #[test]
    fn the_file_round_trips() {
        let p = folder("actions").join(FILE_NAME);
        let missing = load(&p);
        assert_eq!(missing.value, Actions::default());
        assert!(missing.problem.is_none());
        let mut a = Actions::default();
        a.add(convert()).unwrap();
        a.add(CustomAction {
            name: "Pack".into(),
            console: false,
            steps: vec![step("7z", "a out.7z {paths}"), step("pack.bat", "")],
        })
        .unwrap();
        save(&p, &a).unwrap();
        let l = load(&p);
        assert!(l.problem.is_none());
        assert_eq!(l.value, a);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// `run` in the file: the command goes on running as it says.
    #[test]
    fn a_file_that_says_run_is_read() {
        let one = |command: &str, run: &str| {
            let text = format!(
                "[[action]]\nname = \"x\"\ncommand = '{command}'\nrun = \"{run}\"\nconsole = true\n"
            );
            let read: Actions = toml::from_str(&text).unwrap();
            assert!(read.usable(), "{text}");
            read.list[0].steps[0].command(&[], Shell::here())
        };
        assert_eq!(one("play", "each_file"), "play {path}");
        assert_eq!(one("play \"{path}\"", "each_file"), "play \"{path}\"");
        assert_eq!(one("pack", "all_files"), "pack");
        assert_eq!(one("pack {paths}", "all_files"), "pack {paths}");
        assert_eq!(one("pack", "list_file"), "pack");
        assert_eq!(one("pack {listfile}", "list_file"), "pack {listfile}");
    }

    #[test]
    fn a_command_without_run_runs_for_each_file() {
        let read: Actions =
            toml::from_str("[[action]]\nname = \"x\"\ncommand = \"play\"\n").unwrap();
        assert_eq!(read.list[0].steps, [step("play", "{path}")]);
    }

    #[test]
    fn a_broken_file_is_kept_as_bad() {
        let dir = folder("actions-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE_NAME);
        for text in [
            "[[action]",
            "[[action]]\nname = \"x\"\ncommand = \"a {paths} {path}\"\n",
            "[[action]]\nname = \"\"\ncommand = \"a\"\n",
            "[[action]]\nname = \"x\"\n",
            "[[action]]\nname = \"x\"\ncommand = \"a\"\nother = 1\n",
            "unknown = 1\n",
        ] {
            std::fs::write(&p, text).unwrap();
            let l = load(&p);
            assert_eq!(l.value, Actions::default(), "{text}");
            assert!(l.problem.as_deref().unwrap().contains(".bad"), "{text}");
            assert!(!p.exists());
            let kept = p.with_extension("toml.bad");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), text);
            std::fs::remove_file(kept).unwrap();
            assert!(l.writable);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

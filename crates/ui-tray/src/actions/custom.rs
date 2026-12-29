//! Custom actions: the user's own commands, given the selected paths. A
//! command is up to five programs or scripts with their arguments, which
//! run one after another. Each runs through the system shell (`cmd /s /c`
//! on Windows, `/bin/sh -c` on Linux) in the folder of its file, or of the
//! first one when it gets them all.
//!
//! The placeholders in the arguments decide how often a program runs: with
//! `{path}`, `{name}`, `{stem}` or `{folder}` once for each file; with
//! `{paths}`, `{names}`, `{stems}`, `{folders}` or `{listfile}` once, with
//! all files. What goes around each file and between two of them is set
//! for each program. A placeholder is put in quotes, for `cmd` together
//! with the text touching it, for `sh` as a parameter no quote around it
//! can break. A file or folder the user chose is filled in the same way.
//! A program with no placeholder gets the paths added at the end, as
//! `{paths}` would.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::program;

/// Longest name, in characters.
pub const MAX_NAME_CHARS: usize = 64;
/// Most programs in a command.
pub const MAX_STEPS: usize = 5;
/// Longest program with its arguments as typed, in characters.
pub const MAX_COMMAND_CHARS: usize = 4096;
/// Longest text around or between the files, in characters.
pub const MAX_AROUND_CHARS: usize = 32;
/// The most characters `cmd` takes in a command (counted over its whole
/// `/s /c "…"` argument, in UTF-16 units).
pub const MAX_WINDOWS_LINE: usize = 8_191;
/// A command that runs for each file, Open and Open folder ask first above
/// this many items.
pub const ASK_ABOVE: usize = 50;

/// How a program is given the files.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Run {
    /// The command runs once per file, one after another.
    EachFile,
    /// The command runs once, with all files.
    #[serde(alias = "list_file")]
    AllFiles,
}

/// Every placeholder there is, how it has the program run, and its name in
/// Settings. Each of the first four has its like for all files four places
/// on.
pub const PLACEHOLDERS: [(&str, Run, &str); 9] = [
    ("{path}", Run::EachFile, "[full path]"),
    ("{name}", Run::EachFile, "[file name]"),
    ("{stem}", Run::EachFile, "[file name without extension]"),
    ("{folder}", Run::EachFile, "[folder]"),
    ("{paths}", Run::AllFiles, "[full paths]"),
    ("{names}", Run::AllFiles, "[file names]"),
    ("{stems}", Run::AllFiles, "[file names without extension]"),
    ("{folders}", Run::AllFiles, "[folders]"),
    (LIST_FILE, Run::AllFiles, "[list file]"),
];

/// A text file with the paths of all files.
const LIST_FILE: &str = "{listfile}";

/// Whether this one is filled with a value for each of the files.
fn of_all(placeholder: &str) -> bool {
    placeholder != LIST_FILE
        && PLACEHOLDERS
            .iter()
            .any(|p| p.0 == placeholder && p.1 == Run::AllFiles)
}

/// One program or script of a command.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Its path. Empty in a command kept as one line that does not start
    /// with a program: the arguments are then that line.
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub arguments: String,
    /// What the program gets before and after each file. With neither, a
    /// file only stands in the quotation marks that keep it in one piece.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub before: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub after: String,
    /// What goes between two files; a space when it is empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub separator: String,
}

impl Step {
    /// How it runs, by its placeholders.
    pub fn runs(&self) -> Run {
        let shell = Shell::here();
        runs(&self.command(&[], shell), shell)
    }

    fn enclosed(&self, value: &str) -> String {
        format!("{}{value}{}", self.before, self.after)
    }

    /// What stands in the line for several values. Quotation marks stand
    /// around each value, and around whatever the shell would not take as
    /// plain text.
    fn listed(&self, values: &[String], shell: Shell) -> Vec<Bit> {
        let separator = match self.separator.as_str() {
            "" => " ",
            own => own,
        };
        let plain = |t: &str| t.chars().all(|c| c == ' ' || is_safe(c, shell));
        let only_quotes = self.before.is_empty() && self.after.is_empty();
        let mut out = Vec::new();
        if only_quotes && plain(separator) {
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    out.push(Bit::Raw(separator.to_owned()));
                }
                out.push(Bit::Word(v.clone()));
            }
            return out;
        }
        let mut word = String::new();
        let mut has_value = false;
        for (i, v) in values.iter().enumerate() {
            for c in separator.chars().filter(|_| i > 0) {
                if c != ' ' {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() {
                    let word = std::mem::take(&mut word);
                    out.push(if has_value || !plain(&word) {
                        Bit::Word(word)
                    } else {
                        Bit::Raw(word)
                    });
                    has_value = false;
                }
                out.push(Bit::Raw(" ".into()));
            }
            word.push_str(&self.enclosed(v));
            has_value = true;
        }
        if has_value {
            out.push(Bit::Word(word));
        }
        out
    }

    /// Whether it has a placeholder.
    pub fn has_slot(&self) -> bool {
        let shell = Shell::here();
        !slots(&self.command(&[], shell), shell).is_empty()
    }

    /// The line for the shell. `with`: what a script is given to, see
    /// [`program::run_with`].
    pub fn command(&self, with: &[String], shell: Shell) -> String {
        if self.program.is_empty() {
            return self.arguments.clone();
        }
        let mut words: Vec<String> = with
            .iter()
            .chain([&self.program])
            .map(|w| {
                if program::is_plain(w, shell) {
                    w.clone()
                } else {
                    quote(w, shell)
                }
            })
            .collect();
        if !self.arguments.is_empty() {
            words.push(self.arguments.clone());
        }
        words.join(" ")
    }
}

/// Whether the shell takes this character as it is, also between two
/// quotes.
fn is_safe(c: char, shell: Shell) -> bool {
    c.is_ascii_alphanumeric() || ",:=+-_./@".contains(c) || (c == ';' && shell == Shell::Cmd)
}

/// A part of what stands in the line for a placeholder.
enum Bit {
    /// Text as it is.
    Raw(String),
    /// Text that stands in quotes.
    Word(String),
}

/// How a file or folder of the user's own can be kept in the arguments: `{"C:\\My Music"}`.
const FIXED: (&str, &str) = ("{\"", "\"}");

/// The chosen file or folder a text starts with, and its length in there.
/// Only a full path is one: `{"a"}` may be meant for the program.
fn fixed(text: &str) -> Option<(&str, usize)> {
    let inside = text.strip_prefix(FIXED.0)?;
    let path = &inside[..inside.find('"')?];
    let closed = inside[path.len()..].starts_with(FIXED.1);
    (closed && Path::new(path).is_absolute())
        .then_some((path, FIXED.0.len() + path.len() + FIXED.1.len()))
}

/// The arguments as Settings shows them: `[full path]` for `{path}` and so
/// on, a chosen file or folder in quotes.
pub fn shown(arguments: &str) -> String {
    parts(arguments, Shell::here())
        .into_iter()
        .map(|p| match p {
            Part::Text(t) => t.to_owned(),
            Part::Slot { name, quote: q } => match (fixed(name), q) {
                (Some((path, _)), None) => quote(path, Shell::here()),
                (Some((path, _)), Some(_)) => path.to_owned(),
                (None, _) => PLACEHOLDERS
                    .iter()
                    .find(|p| p.0 == name)
                    .map_or(name, |p| p.2)
                    .to_owned(),
            },
        })
        .collect()
}

/// The arguments for a text [`shown`] in Settings.
pub fn kept(text: &str) -> String {
    PLACEHOLDERS
        .iter()
        .fold(text.to_owned(), |text, (kept, _, shown)| {
            text.replace(shown, kept)
        })
}

/// One custom action, as kept in `actions.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(from = "Kept")]
pub struct CustomAction {
    pub name: String,
    /// Show console window.
    pub console: bool,
    /// The programs, in the order they run.
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

/// An action as it is read. One with a `command` is one program; it runs as
/// `run` says, for each file when that is not there. A command without a
/// placeholder that runs for each file gets the placeholder that says so.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    name: String,
    command: Option<String>,
    run: Option<Run>,
    #[serde(default)]
    console: bool,
    #[serde(default)]
    step: Vec<Step>,
}

impl From<Kept> for CustomAction {
    fn from(k: Kept) -> Self {
        let mut steps = k.step;
        if let Some(mut command) = k.command {
            let shell = Shell::here();
            if k.run.unwrap_or(Run::EachFile) == Run::EachFile
                && !command.trim().is_empty()
                && slots(&command, shell).is_empty()
            {
                command.push_str(" {path}");
            }
            steps.insert(0, program::split(&command, shell));
        }
        Self {
            name: k.name,
            console: k.console,
            steps,
        }
    }
}

impl CustomAction {
    /// Whether a program of it runs once for each file.
    pub fn runs_for_each(&self) -> bool {
        self.steps.iter().any(|s| s.runs() == Run::EachFile)
    }
}

fn runs(command: &str, shell: Shell) -> Run {
    slots(command, shell)
        .first()
        .map_or(Run::AllFiles, |(_, run)| *run)
}

/// The command's placeholders and how each has it run.
fn slots(command: &str, shell: Shell) -> Vec<(&str, Run)> {
    parts(command, shell)
        .iter()
        .filter_map(|part| match part {
            Part::Slot { name, .. } => PLACEHOLDERS
                .iter()
                .find(|p| p.0 == *name)
                .map(|p| (*name, p.1)),
            Part::Text(_) => None,
        })
        .collect()
}

/// The shell a command runs through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Cmd,
    Sh,
}

impl Shell {
    pub fn here() -> Shell {
        if cfg!(windows) { Shell::Cmd } else { Shell::Sh }
    }
}

/// A part of a command: text, or a placeholder and the quote it stands in.
#[derive(Debug, PartialEq, Eq)]
enum Part<'a> {
    Text(&'a str),
    Slot { name: &'a str, quote: Option<char> },
}

/// The command cut into text and placeholders, each placeholder with the
/// quote it is inside (`"` for both shells, `'` for `sh`). In `sh`, `$( )`
/// and backticks start a new, unquoted part, inside quotes or not.
fn parts(command: &str, shell: Shell) -> Vec<Part<'_>> {
    scan(command, shell).0
}

/// The [`parts`], and whether every quote and substitution is closed.
fn scan(command: &str, shell: Shell) -> (Vec<Part<'_>>, bool) {
    let mut out = Vec::new();
    // The open quotes and `sh` substitutions, innermost last: `"`, `'`,
    // `(` for `$(`, and a backtick.
    let mut open: Vec<u8> = Vec::new();
    let mut last = 0;
    let mut i = 0;
    let bytes = command.as_bytes();
    while i < command.len() {
        let c = bytes[i];
        if c == b'{'
            && let Some(p) = PLACEHOLDERS
                .iter()
                .find(|(p, ..)| command[i..].starts_with(p))
                .map(|(p, ..)| *p)
                .or_else(|| fixed(&command[i..]).map(|(_, len)| &command[i..i + len]))
        {
            if last < i {
                out.push(Part::Text(&command[last..i]));
            }
            let quote = match open.last() {
                Some(b'"') => Some('"'),
                Some(b'\'') => Some('\''),
                _ => None,
            };
            out.push(Part::Slot { name: p, quote });
            i += p.len();
            last = i;
            continue;
        }
        let top = open.last().copied();
        match (shell, top, c) {
            (Shell::Cmd, None, b'"') => open.push(b'"'),
            (Shell::Cmd, Some(_), b'"') => {
                open.pop();
            }
            (Shell::Cmd, _, _) => {}
            (Shell::Sh, Some(b'\''), b'\'') => {
                open.pop();
            }
            (Shell::Sh, Some(b'\''), _) => {}
            // A backslash keeps the next character from doing anything.
            (Shell::Sh, _, b'\\') => i += 1,
            (Shell::Sh, Some(b'"'), b'"') => {
                open.pop();
            }
            (Shell::Sh, _, b'$') if bytes.get(i + 1) == Some(&b'(') => {
                open.push(b'(');
                i += 1;
            }
            (Shell::Sh, Some(b'`'), b'`') => {
                open.pop();
            }
            (Shell::Sh, _, b'`') => open.push(b'`'),
            (Shell::Sh, Some(b'"'), _) => {}
            (Shell::Sh, Some(b'('), b')') => {
                open.pop();
            }
            (Shell::Sh, _, b'"') => open.push(b'"'),
            (Shell::Sh, _, b'\'') => open.push(b'\''),
            (Shell::Sh, _, _) => {}
        }
        i += 1;
    }
    if last < command.len() {
        out.push(Part::Text(&command[last..]));
    }
    (out, open.is_empty())
}

/// Checks an action the user saves: [`check`], and that every quote is
/// closed.
pub fn check_new(a: &CustomAction) -> Result<(), String> {
    check(a)?;
    for (i, step) in a.steps.iter().enumerate() {
        check_quotes(step).map_err(|e| match a.steps.len() {
            1 => e.to_owned(),
            _ => format!("Program {}: {e}", i + 1),
        })?;
    }
    Ok(())
}

/// Whether `cmd` reads a quotation mark as plain text because of a `^`
/// before it: a file name after it would then stand in no quotes.
fn caret_before_quote(command: &str) -> bool {
    let (mut quoted, mut caret) = (false, false);
    for part in parts(command, Shell::Cmd) {
        let Part::Text(text) = part else {
            if caret {
                return true;
            }
            continue;
        };
        for c in text.chars() {
            if caret && c == '"' {
                return true;
            }
            quoted ^= c == '"';
            caret = c == '^' && !quoted && !caret;
        }
    }
    false
}

const CARET: &str = "^ cannot stand before a quotation mark or a file.";

/// Whether the text ends with a quotation mark that closes a quote. After
/// `D:\Out\"` a name may follow.
pub fn closed_quote(text: &str) -> bool {
    let marks: &[char] = match Shell::here() {
        Shell::Cmd => &['"'],
        Shell::Sh => &['"', '\''],
    };
    text.strip_suffix(marks)
        .is_some_and(|inside| (inside.len() - inside.trim_end_matches('\\').len()) % 2 == 0)
        && scan(text, Shell::here()).1
}

/// That every quote in the arguments is closed.
pub fn check_quotes(step: &Step) -> Result<(), &'static str> {
    if cfg!(windows) && caret_before_quote(&step.arguments) {
        Err(CARET)
    } else if scan(&step.arguments, Shell::here()).1 {
        Ok(())
    } else {
        Err("A quotation mark in the command is not closed.")
    }
}

/// Whether a `'` stands in the arguments where `sh` would take it as a
/// quote and `cmd` does not.
pub fn has_single_quote(step: &Step, shell: Shell) -> bool {
    let mut quoted = false;
    shell == Shell::Cmd
        && !step.program.is_empty()
        && parts(&step.arguments, shell).iter().any(|p| match p {
            Part::Text(t) => t.chars().any(|c| {
                quoted ^= c == '"';
                c == '\'' && !quoted
            }),
            Part::Slot { .. } => false,
        })
}

/// Checks a custom action before it is saved: the name, and each program
/// ([`check_step`]).
pub fn check(a: &CustomAction) -> Result<(), String> {
    let name = a.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("A name is 1 to {MAX_NAME_CHARS} characters."));
    }
    if a.steps.is_empty() || a.steps.len() > MAX_STEPS {
        return Err(format!("A command has 1 to {MAX_STEPS} programs."));
    }
    for (i, step) in a.steps.iter().enumerate() {
        check_step(step).map_err(|e| match a.steps.len() {
            1 => e,
            _ => format!("Program {}: {e}", i + 1),
        })?;
    }
    Ok(())
}

/// Checks a program with its arguments: the length, that the placeholders
/// have it run in one way, and that those for all files are not inside
/// quotes (each file gets its own).
pub fn check_step(step: &Step) -> Result<(), String> {
    let command = &step.command(&[], Shell::here());
    if command.trim().is_empty() {
        return Err("Choose a program.".into());
    }
    if PLACEHOLDERS.iter().any(|(p, ..)| step.program.contains(p)) {
        return Err("The selected files go into the command, not into the program.".into());
    }
    if step.program.contains('"') {
        return Err("The path of the program contains a quotation mark. Remove it.".into());
    }
    if cfg!(windows) && step.program.contains('%') {
        return Err(
            "The path of the program contains %, which cannot be passed safely through cmd. Use a path without %.".into(),
        );
    }
    // One of an older file may have got this at its end, see [`Kept`].
    let own = command.strip_suffix(" {path}").unwrap_or(command);
    if own.chars().count() > MAX_COMMAND_CHARS {
        return Err(format!(
            "A program with its arguments has at most {MAX_COMMAND_CHARS} characters."
        ));
    }
    let own_path = |p: &Part| matches!(p, Part::Slot { name, .. } if fixed(name).is_some() && name.contains('%'));
    if cfg!(windows) && parts(command, Shell::Cmd).iter().any(own_path) {
        return Err(
            "A file or folder you chose contains %, which cannot be passed safely through cmd. Choose another.".into(),
        );
    }
    let shell = Shell::here();
    for text in [&step.before, &step.after, &step.separator] {
        if text.chars().count() > MAX_AROUND_CHARS || text.chars().any(char::is_control) {
            return Err(format!(
                "What goes around or between the files has at most {MAX_AROUND_CHARS} ordinary characters."
            ));
        }
        if cfg!(windows) && text.contains(['"', '%']) {
            return Err(
                "\" and % cannot be your own characters around or between the files on Windows."
                    .into(),
            );
        }
    }
    let slots = slots(command, shell);
    let first = |run: Run| {
        let of = slots.iter().find(|s| s.1 == run)?.0;
        PLACEHOLDERS.iter().find(|p| p.0 == of).map(|p| p.2)
    };
    if let (Some(one), Some(all)) = (first(Run::EachFile), first(Run::AllFiles)) {
        return Err(format!(
            "{one} is for \"Once for each file\", {all} for \"Once with all files\": use one kind."
        ));
    }
    let quoted = parts(command, shell).into_iter().find_map(|p| match p {
        Part::Slot {
            name,
            quote: Some(_),
        } if of_all(name) => PLACEHOLDERS.iter().find(|p| p.0 == name),
        _ => None,
    });
    if let Some((.., name)) = quoted {
        return Err(format!(
            "Remove the quotation marks around {name}. Each file gets its own."
        ));
    }
    Ok(())
}

/// The line one start of the program runs, as an example; or why
/// the program cannot run. Nothing while there is no program.
pub fn example(step: &Step, with: &[String]) -> Result<Vec<String>, String> {
    let shell = Shell::here();
    if step.command(&[], shell).trim().is_empty() {
        return Ok(Vec::new());
    }
    check_step(step)?;
    let (files, list) = if cfg!(windows) {
        (
            [r"C:\Folder\File 1.ext", r"C:\Folder\File 2.ext"],
            r"C:\Temp\list.txt",
        )
    } else {
        (
            ["/home/you/Folder/File 1.ext", "/home/you/Folder/File 2.ext"],
            "/tmp/list.txt",
        )
    };
    // One start of the program: one file, or all of them at once.
    let files = files.map(PathBuf::from);
    let shown = if step.runs() == Run::EachFile { 1 } else { 2 };
    let lines = lines(step, with, &files[..shown], Some(Path::new(list)), shell)?;
    Ok(lines.iter().map(Line::shown).collect())
}

/// `text` as one word of the shell, in quotes.
pub fn quote(text: &str, shell: Shell) -> String {
    match shell {
        Shell::Cmd => format!("\"{}\"", trailing_backslashes_doubled(text)),
        Shell::Sh => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

/// Windows programs read `\"` as a quote mark, so the backslashes at the
/// end of a value written before a closing quote are doubled (`C:\` gives
/// `C:\\`).
fn trailing_backslashes_doubled(text: &str) -> String {
    let kept = text.trim_end_matches('\\');
    let ending = text.len() - kept.len();
    format!("{kept}{}", "\\".repeat(ending * 2))
}

/// One run of a command: the line for the shell and, for `sh`, the values
/// it reads as `${1}`, `${2}`, ….
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub args: Vec<String>,
}

impl Line {
    /// The line with its values in place, to show.
    fn shown(&self) -> String {
        let values = self.args.iter().enumerate();
        values.fold(self.text.clone(), |text, (i, value)| {
            text.replace(&format!("${{{}}}", i + 1), value)
        })
    }
}

/// How a value is written into the line. `cmd`: the text itself, in quotes
/// when the user did not quote it (a Windows path holds no `"`), its
/// ending backslashes doubled either way. `sh`: never
/// the text, only a reference to a positional parameter, so no file name is
/// ever read as shell code, whatever quotes surround it.
fn put(value: &str, q: Option<char>, shell: Shell, args: &mut Vec<String>) -> String {
    match shell {
        Shell::Cmd => match q {
            Some(_) => trailing_backslashes_doubled(value),
            None => quote(value, shell),
        },
        Shell::Sh => {
            args.push(value.to_owned());
            let n = args.len();
            match q {
                None => format!("\"${{{n}}}\""),
                Some('\'') => format!("'\"${{{n}}}\"'"),
                Some(_) => format!("${{{n}}}"),
            }
        }
    }
}

/// What the placeholders stand for in one run of the command.
struct Values<'a> {
    step: &'a Step,
    files: &'a [PathBuf],
    listfile: Option<&'a Path>,
}

/// A line for `cmd` in the making. A placeholder and the text touching it
/// are one word, in quotes as a whole: `D:\Out\"a b.wav"` would reach the
/// program in two pieces, as `\"` is no quote to it. A word whose
/// placeholders all stand in the user's own quotes stays as written.
#[derive(Default)]
struct Words {
    line: String,
    word: Word,
}

#[derive(Default)]
struct Word {
    /// As the user wrote it, with every value quoted by itself.
    written: String,
    /// Without quotes.
    plain: String,
    /// How much of `plain` is before the first value, once there is one.
    before: Option<usize>,
    /// Some of the text before the first value was in quotes.
    quoted_before: bool,
    /// Up to here `plain` is values or was in quotes: nothing in there ends
    /// the word.
    sure: usize,
    /// A value stands outside quotes.
    bare: bool,
    in_quote: bool,
    /// The `\"` in it, and whether one opens a quote.
    escaped: usize,
    opens_escaped: bool,
    /// It has a `""`.
    doubled: bool,
    /// The `(` less the `)`, and the `'` and backticks, outside quotes.
    open: i32,
    single: usize,
    back: usize,
}

impl Words {
    fn fill(parts: &[Part<'_>], value: impl Fn(&str) -> Vec<Bit>) -> String {
        let mut w = Self::default();
        for part in parts {
            match *part {
                Part::Text(t) => t.chars().for_each(|c| w.push(c)),
                Part::Slot { name, quote } => {
                    let put = |v: &str| put(v, quote, Shell::Cmd, &mut Vec::new());
                    let mut values = value(name).into_iter();
                    // A quote right after `D:\Out\` or another quote would
                    // be read otherwise: the first value is one word with
                    // that text.
                    let touches = w.word.written.ends_with(['\\', '"']);
                    if (!of_all(name) || touches)
                        && let Some(Bit::Word(v)) = values.next()
                    {
                        let word = &mut w.word;
                        if word.before.is_none() {
                            word.before = Some(word.plain.len());
                            word.quoted_before = word.sure > 0;
                        }
                        word.written.push_str(&put(&v));
                        word.plain.push_str(&v);
                        word.sure = word.plain.len();
                        word.bare |= quote.is_none();
                    }
                    if of_all(name) {
                        w.end();
                        for bit in values {
                            w.add(&match bit {
                                Bit::Raw(text) => text,
                                Bit::Word(v) => put(&v),
                            });
                        }
                    }
                }
            }
        }
        w.end();
        w.line
    }

    fn push(&mut self, c: char) {
        let word = &mut self.word;
        if c == '"' {
            let escaped = word.written.ends_with('\\');
            word.escaped += usize::from(escaped);
            word.opens_escaped |= escaped && !word.in_quote;
            word.doubled |= word.written.ends_with('"') && word.sure == word.plain.len();
            // `"D:\\"` is `D:\` to a program.
            let slashes = word.plain.len() - word.plain.trim_end_matches('\\').len();
            if slashes.is_multiple_of(2) {
                word.plain.truncate(word.plain.len() - slashes / 2);
            }
            word.in_quote = !word.in_quote;
            word.written.push(c);
            word.sure = word.plain.len();
            return;
        }
        if !word.in_quote {
            // What `cmd` and scripts take as the end of a word. In a name
            // the last ones are ordinary characters: after a value, or in
            // the middle, they belong to it.
            // `copy /b a+b` and `if a==b` are read by `cmd` only outside
            // quotes.
            if c == '='
                && word.before.is_some()
                && word.plain.len() > word.sure
                && word.plain.ends_with('=')
            {
                word.plain.pop();
                word.written.pop();
                self.end();
                self.line.push_str("==");
                return;
            }
            let ends = c.is_whitespace()
                || (c == '+' && word.before.is_some())
                || "<>|&^".contains(c)
                || (word.before.is_none() && ",;=".contains(c))
                || (word.written.is_empty() && "()'`".contains(c));
            if ends {
                self.end();
                self.line.push(c);
                return;
            }
            match c {
                '(' => word.open += 1,
                ')' => word.open -= 1,
                '\'' => word.single += 1,
                '`' => word.back += 1,
                _ => {}
            }
        }
        word.written.push(c);
        word.plain.push(c);
        if word.in_quote {
            word.sure = word.plain.len();
        }
    }

    fn end(&mut self) {
        let word = std::mem::take(&mut self.word).done();
        self.add(&word);
    }

    /// Two quoted words are kept apart: `""` is a quotation mark to many
    /// programs.
    fn add(&mut self, text: &str) {
        if self.line.ends_with('"') && text.starts_with('"') {
            self.line.push(' ');
        }
        self.line.push_str(text);
    }
}

impl Word {
    fn done(mut self) -> String {
        // Quotation marks meant for the program, or a quote that stays
        // open: the word is not taken apart.
        let own = self.doubled || self.escaped > 1 || self.in_quote;
        let (Some(before), false) = (self.before, own) else {
            return self.written;
        };
        if !self.bare && !self.opens_escaped {
            return self.written;
        }
        // An option such as `/D` of `start` is known only outside quotes.
        let option = Some(&self.plain[..before])
            .filter(|b| b.starts_with('/') && !b.contains('\\') && !self.quoted_before)
            .map_or(0, str::len);
        // `for /f %i in ('type {path}')`: these close what a word before
        // this one opened.
        let mut rest = String::new();
        while self.plain.len() > self.sure {
            let closes = match self.plain.chars().last() {
                Some(')') if self.open < 0 => {
                    self.open += 1;
                    ')'
                }
                Some('\'') if self.single % 2 == 1 => {
                    self.single -= 1;
                    '\''
                }
                Some('`') if self.back % 2 == 1 => {
                    self.back -= 1;
                    '`'
                }
                _ => break,
            };
            self.plain.pop();
            rest.insert(0, closes);
        }
        let quoted = quote(&self.plain[option..], Shell::Cmd);
        format!("{}{quoted}{rest}", &self.plain[..option])
    }
}

fn fill_one(command: &str, shell: Shell, v: &Values<'_>) -> Line {
    let text = |p: &Path| p.display().to_string();
    let name_of = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let stem_of = |p: &PathBuf| p.file_stem().map(|n| n.to_string_lossy().into_owned());
    let folder_of = |p: &PathBuf| p.parent().map(text);
    let value = |name: &str| -> Vec<Bit> {
        let values: Vec<String> = match name {
            "{path}" | "{paths}" => v.files.iter().map(|p| text(p)).collect(),
            "{name}" | "{names}" => v.files.iter().filter_map(name_of).collect(),
            "{stem}" | "{stems}" => v.files.iter().filter_map(stem_of).collect(),
            "{folder}" | "{folders}" => v.files.iter().filter_map(folder_of).collect(),
            other => {
                let path = match other {
                    LIST_FILE => v.listfile.map(text),
                    chosen => fixed(chosen).map(|(path, _)| path.to_owned()),
                };
                return path.into_iter().map(Bit::Word).collect();
            }
        };
        if of_all(name) {
            return v.step.listed(&values, shell);
        }
        let one = values.first();
        one.map(|f| Bit::Word(v.step.enclosed(f)))
            .into_iter()
            .collect()
    };
    let mut line = String::new();
    let mut args = Vec::new();
    let mut any = false;
    let parts = parts(command, shell);
    if shell == Shell::Cmd {
        line = Words::fill(&parts, value);
        any = parts
            .iter()
            .any(|p| matches!(p, Part::Slot { name, .. } if fixed(name).is_none()));
    }
    for part in parts.iter().filter(|_| shell == Shell::Sh) {
        match *part {
            Part::Text(t) => line.push_str(t),
            Part::Slot { name, quote: q } => {
                any |= fixed(name).is_none();
                for bit in value(name) {
                    line.push_str(&match bit {
                        Bit::Raw(text) => text,
                        Bit::Word(w) => put(&w, q, shell, &mut args),
                    });
                }
            }
        }
    }
    if !any {
        line.push(' ');
        for bit in value("{paths}") {
            line.push_str(&match bit {
                Bit::Raw(text) => text,
                Bit::Word(w) => put(&w, None, shell, &mut args),
            });
        }
    }
    Line { text: line, args }
}

/// The command lines a program makes: one per file or one for all
/// ([`Run`]). Refused on Windows when a path or the list
/// file's path holds `%`, which `cmd` would read as a variable, or when a
/// line passes [`MAX_WINDOWS_LINE`].
pub fn lines(
    step: &Step,
    with: &[String],
    files: &[PathBuf],
    listfile: Option<&Path>,
    shell: Shell,
) -> Result<Vec<Line>, String> {
    if shell == Shell::Cmd
        && let Some(p) = files
            .iter()
            .map(PathBuf::as_path)
            .chain(listfile)
            .find(|p| p.to_string_lossy().contains('%'))
    {
        return Err(format!(
            "{} contains %, which cannot be passed safely through cmd; rename it, then run the command again",
            p.display()
        ));
    }
    let command = &step.command(with, shell);
    if shell == Shell::Cmd && caret_before_quote(command) {
        return Err(CARET.trim_end_matches('.').into());
    }
    let fill = |files: &[PathBuf]| {
        let values = Values {
            step,
            files,
            listfile,
        };
        fill_one(command, shell, &values)
    };
    let out: Vec<Line> = match runs(command, shell) {
        Run::EachFile => files
            .iter()
            .map(|f| fill(std::slice::from_ref(f)))
            .collect(),
        Run::AllFiles => vec![fill(files)],
    };
    if shell == Shell::Cmd
        && out
            .iter()
            .any(|l| cmd_argument(&l.text).encode_utf16().count() > MAX_WINDOWS_LINE)
    {
        return Err(format!(
            "the command is longer than Windows allows ({} characters); select fewer files or use [list file]",
            crate::format::count(MAX_WINDOWS_LINE as u64),
        ));
    }
    Ok(out)
}

/// `cmd`'s argument for a line: `/s` with the whole line in quotes, so cmd
/// takes away exactly those two quotes and runs the rest as typed; `/v:off`
/// so `!` in a path is never read as a variable.
fn cmd_argument(line: &str) -> String {
    format!("/v:off /s /c \"{line}\"")
}

/// The list file, made new (never an existing file) and, on Linux,
/// readable by the user only.
fn write_list_file(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// The list file's contents: one path per line, UTF-8. Refused when a path
/// holds a line end, which would read as two paths.
pub fn list_text(files: &[PathBuf]) -> Result<String, String> {
    let mut s = String::new();
    for f in files {
        let path = f.display().to_string();
        if path.contains(['\n', '\r']) {
            return Err(format!(
                "{path:?} contains a line break, which a list file cannot contain; rename it, then run the command again"
            ));
        }
        s.push_str(&path);
        s.push_str(super::share::NEWLINE);
    }
    Ok(s)
}

/// The folder each of a program's lines runs in: the file's own when it
/// runs for each, otherwise the first file's.
fn folders(run: Run, files: &[PathBuf]) -> Vec<Option<&Path>> {
    let used = match run {
        Run::EachFile => files,
        Run::AllFiles => &files[..files.len().min(1)],
    };
    used.iter().map(|f| f.parent()).collect()
}

/// Linux: the terminal program "Show console window" uses, the first of
/// these that exists.
pub const TERMINALS: [&str; 3] = [
    "/usr/bin/konsole",
    "/usr/bin/gnome-terminal",
    "/usr/bin/xterm",
];

pub fn terminal() -> Option<&'static str> {
    TERMINALS.into_iter().find(|t| Path::new(t).is_file())
}

/// What went wrong with a program: `who` is "the program" or "program 2".
fn failure(who: &str, failed: &[(i32, String)], total: usize) -> Option<String> {
    match failed {
        [] => None,
        [(code, file)] if total == 1 => {
            Some(format!("{who} ended with error code {code} ({file})"))
        }
        [(code, file), ..] => Some(format!(
            "{who} ended with an error for {} of {total} files, the first {file} (error code {code})",
            failed.len()
        )),
    }
}

/// Runs the programs on the files, each when the one before is done with
/// all of them. After one that does not start or ends with an error code
/// the next ones do not run.
pub fn run(a: &CustomAction, files: &[PathBuf]) -> io::Result<()> {
    let count = a.steps.len();
    let who = |i: usize| match count {
        1 => "the program".to_owned(),
        _ => format!("program {}", i + 1),
    };
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // All are put together first: nothing runs when one cannot.
    let mut all = Vec::new();
    for (i, step) in a.steps.iter().enumerate() {
        let run = step.runs();
        let list = if step.arguments.contains(LIST_FILE) {
            let name = format!(
                "centersearch-list-{}-{started}-{}.txt",
                std::process::id(),
                i + 1
            );
            Some((
                super::temp_folder()?.join(name),
                list_text(files).map_err(io::Error::other)?,
            ))
        } else {
            None
        };
        let at = list.as_ref().map(|(path, _)| path.as_path());
        let with = program::run_with(&step.program);
        let lines = lines(step, &with, files, at, Shell::here())
            .map_err(|e| io::Error::other(format!("{}: {e}", who(i))))?;
        all.push((run, list, lines));
    }
    for (i, (run, list, lines)) in all.iter().enumerate() {
        let program = Path::new(&a.steps[i].program);
        let result = if program.is_absolute() && !program::is_there(program) {
            Err(format!(
                "{} did not start: {} is not there; choose it again in Settings > Right-click menu",
                who(i),
                program.display()
            ))
        } else {
            list.as_ref()
                .map_or(Ok(()), |(path, text)| write_list_file(path, text))
                .map_err(|e| format!("the list file could not be written: {e}"))
                .and_then(|()| run_lines(&who(i), *run, lines, files, a.console))
        };
        if let Some((path, _)) = list {
            let _ = std::fs::remove_file(path);
        }
        if let Err(e) = result {
            let rest = if i + 1 < count {
                "; the programs after it did not run"
            } else {
                ""
            };
            return Err(io::Error::other(format!("{e}{rest}")));
        }
    }
    Ok(())
}

/// Runs a program's lines one after another, waiting for each. Those that
/// end with an error code are told once all have run.
fn run_lines(
    who: &str,
    run: Run,
    lines: &[Line],
    files: &[PathBuf],
    console: bool,
) -> Result<(), String> {
    let mut failed = Vec::new();
    for (i, (line, folder)) in lines.iter().zip(folders(run, files)).enumerate() {
        let file = files[i].file_name().unwrap_or(files[i].as_os_str());
        let file = file.to_string_lossy();
        let code = run_line(line, folder, console)
            .map_err(|e| format!("{who} did not start ({file}): {e}"))?;
        if code != 0 {
            failed.push((code, file.into_owned()));
        }
    }
    failure(who, &failed, lines.len()).map_or(Ok(()), Err)
}

/// Runs a line and gives its error code, 0 when it went well.
fn run_line(line: &Line, folder: Option<&Path>, console: bool) -> io::Result<i32> {
    #[cfg(windows)]
    let mut cmd = command(line, console)?;
    #[cfg(not(windows))]
    let (mut cmd, told) = command(line, console)?;
    #[cfg(windows)]
    let mut _letter = None;
    #[cfg(windows)]
    let there = match folder.and_then(on_share) {
        Some((device, inside)) => {
            let letter = Letter::new(&device)?;
            let there = Path::new(&format!("{}\\", letter.drive)).join(inside);
            _letter = Some(letter);
            Some(there)
        }
        None => folder.map(Path::to_path_buf),
    };
    #[cfg(not(windows))]
    let there = folder;
    if let Some(f) = there {
        cmd.current_dir(f);
    }
    let ended = cmd.stdin(Stdio::null()).spawn().and_then(|mut c| c.wait());
    #[cfg(not(windows))]
    if let Some(told) = told {
        let code = std::fs::read_to_string(&told);
        let _ = std::fs::remove_file(told);
        ended?;
        // Nothing was written when the terminal was closed before the end.
        return Ok(code?.trim().parse().unwrap_or(CLOSED));
    }
    Ok(ended?.code().unwrap_or(-1))
}

#[cfg(windows)]
fn command(line: &Line, console: bool) -> io::Result<Command> {
    let line = &line.text;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let cmd_exe = crate::folders::windows_folder()?
        .join("System32")
        .join("cmd.exe");
    let mut c = Command::new(cmd_exe);
    c.raw_arg(cmd_argument(line));
    // `cmd` then looks for programs on the path only, not first in the
    // folder it runs in: that is the files' folder.
    c.env("NoDefaultCurrentDirectoryInExePath", "1");
    c.creation_flags(if console {
        CREATE_NEW_CONSOLE
    } else {
        CREATE_NO_WINDOW
    });
    Ok(c)
}

/// Linux: `sh -c LINE sh VALUE…`, so the line reads the values as `${1}`,
/// `${2}`, … and never as code. A terminal ends with a code of its own, so
/// in one the line's code is written into the file given back.
#[cfg(not(windows))]
fn command(line: &Line, console: bool) -> io::Result<(Command, Option<PathBuf>)> {
    if !console {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &line.text, "sh"])
            .args(&line.args)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        return Ok((c, None));
    }
    let mut c = in_terminal(Path::new("/bin/sh"), &["-c", TELL_CODE])?;
    let told = super::temp_folder()?.join(format!(
        "centersearch-code-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    write_list_file(&told, "")?;
    c.arg(&told).args(["/bin/sh", "-c", &line.text, "sh"]);
    c.args(&line.args);
    Ok((c, Some(told)))
}

/// Runs the words after the first and writes their code into that file.
#[cfg(not(windows))]
const TELL_CODE: &str = r#""$@"; echo $? >"$0""#;
/// The code of a program whose terminal was closed: ended by a hang-up.
#[cfg(not(windows))]
const CLOSED: i32 = 129;

/// Linux: the program run in a terminal, which ends with it.
#[cfg(not(windows))]
pub(super) fn in_terminal(
    program: &Path,
    args: &[impl AsRef<std::ffi::OsStr>],
) -> io::Result<Command> {
    let term = terminal().ok_or_else(|| {
        io::Error::other("a terminal program is needed: install Konsole, GNOME Terminal or xterm")
    })?;
    let mut c = Command::new(term);
    if term.ends_with("gnome-terminal") {
        c.args(["--wait", "--"]);
    } else {
        c.arg("-e");
    }
    c.arg(program).args(args);
    Ok(c)
}

/// The share a folder is on, as Windows' devices name it, and the folder's
/// path in it. `None` for a folder on a drive.
#[cfg(windows)]
fn on_share(folder: &Path) -> Option<(std::ffi::OsString, PathBuf)> {
    use std::path::{Component, Prefix};
    let mut parts = folder.components();
    let Some(Component::Prefix(first)) = parts.next() else {
        return None;
    };
    let (Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)) = first.kind() else {
        return None;
    };
    let mut device = std::ffi::OsString::from(r"\??\UNC\");
    device.push(server);
    device.push(r"\");
    device.push(share);
    Some((device, parts.filter(|p| *p != Component::RootDir).collect()))
}

/// A share under a free drive letter: `cmd` starts in no network folder.
/// Dropped, the letter is free again.
#[cfg(windows)]
struct Letter {
    drive: String,
    device: Vec<u16>,
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Letter {
    /// Two that are looked for at once do not get the same one.
    fn new(device: &std::ffi::OsStr) -> io::Result<Self> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let _one = ONE.lock();
        // SAFETY: plain call.
        let used = unsafe { GetLogicalDrives() };
        let free = (b'D'..=b'Z').rev().filter(|l| used >> (l - b'A') & 1 == 0);
        for l in free {
            let letter = Self {
                drive: format!("{}:", char::from(l)),
                device: device.encode_wide().chain([0]).collect(),
            };
            if !letter.define(0) {
                return Err(io::Error::last_os_error());
            }
            if letter.only_ours() {
                return Ok(letter);
            }
        }
        Err(io::Error::other("no drive letter is free"))
    }

    /// Whether no other program gave the letter to something too.
    fn only_ours(&self) -> bool {
        use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
        let drive: Vec<u16> = self.drive.encode_utf16().chain([0]).collect();
        let mut all = vec![0u16; 4096];
        // SAFETY: the string ends in a zero, the buffer is as long as said;
        // both live through the call.
        let len = unsafe { QueryDosDeviceW(drive.as_ptr(), all.as_mut_ptr(), all.len() as u32) };
        // Each target ends in a zero, and one more ends the list.
        all[..len as usize].strip_suffix(&[0]) == Some(&self.device[..])
    }

    fn define(&self, how: u32) -> bool {
        use windows_sys::Win32::Storage::FileSystem::{
            DDD_NO_BROADCAST_SYSTEM, DDD_RAW_TARGET_PATH, DefineDosDeviceW,
        };
        let drive: Vec<u16> = self.drive.encode_utf16().chain([0]).collect();
        let how = how | DDD_RAW_TARGET_PATH | DDD_NO_BROADCAST_SYSTEM;
        // SAFETY: both strings end in a zero and live through the call.
        unsafe { DefineDosDeviceW(how, drive.as_ptr(), self.device.as_ptr()) != 0 }
    }
}

#[cfg(windows)]
impl Drop for Letter {
    fn drop(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::{
            DDD_EXACT_MATCH_ON_REMOVE, DDD_REMOVE_DEFINITION,
        };
        self.define(DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(command: &str) -> CustomAction {
        CustomAction {
            name: "Convert to MP3".into(),
            console: false,
            steps: vec![program::split(command, Shell::here())],
        }
    }

    /// The lines of an action of one program.
    fn lines_of(
        a: &CustomAction,
        files: &[PathBuf],
        listfile: Option<&Path>,
        shell: Shell,
    ) -> Result<Vec<Line>, String> {
        lines(&a.steps[0], &[], files, listfile, shell)
    }

    fn files() -> Vec<PathBuf> {
        vec![
            PathBuf::from(r"C:\Music\a.wav"),
            PathBuf::from(r"C:\My Music\b.wav"),
        ]
    }

    /// The lines' text only.
    fn texts(lines: Vec<Line>) -> Vec<String> {
        lines.into_iter().map(|l| l.text).collect()
    }

    #[cfg(windows)]
    #[test]
    fn a_network_folder_is_known_by_its_share() {
        let of = |folder: &str| on_share(Path::new(folder));
        let there = Some((r"\??\UNC\srv\data".into(), PathBuf::from(r"a b\c")));
        assert_eq!(of(r"\\srv\data\a b\c"), there);
        assert_eq!(of(r"\\?\UNC\srv\data\a b\c"), there);
        assert_eq!(of(r"C:\a b\c"), None);
    }

    /// Through the VM's own share of its drive C.
    #[cfg(windows)]
    #[test]
    #[ignore = "Windows test VM only, as an administrator"]
    fn actions_start_in_their_network_folders_also_two_at_once() {
        let base = Path::new(r"\\127.0.0.1\C$\CenterSearch\test\network action");
        let _ = std::fs::remove_dir_all(base);
        let run_in = |name: &str| {
            let folder = base.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(name), "x").unwrap();
            let command = format!("if exist {name} (ping -n 2 127.0.0.1 & cd) > here.txt & rem");
            run(&action(&command), &[folder.join(name)]).unwrap();
            std::fs::read_to_string(folder.join("here.txt")).unwrap()
        };
        let (one, two) = std::thread::scope(|s| {
            let (a, b) = (s.spawn(|| run_in("one")), s.spawn(|| run_in("two")));
            (a.join().unwrap(), b.join().unwrap())
        });
        println!("{one}{two}");
        assert!(
            one.contains(r":\CenterSearch\test\network action\one"),
            "{one}"
        );
        assert!(
            two.contains(r":\CenterSearch\test\network action\two"),
            "{two}"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn each_file_fills_path_name_and_folder() {
        let a = action(r#"ffmpeg -i "{path}" "{folder}\{name}.mp3""#);
        let got = lines_of(&a, &files(), None, Shell::Cmd).unwrap();
        if cfg!(windows) {
            assert_eq!(
                texts(got),
                [
                    r#"ffmpeg -i "C:\Music\a.wav" "C:\Music\a.wav.mp3""#,
                    r#"ffmpeg -i "C:\My Music\b.wav" "C:\My Music\b.wav.mp3""#
                ]
            );
        }
        // sh: outside quotes, a quoted parameter.
        let a = action("tool {path} {name}");
        let got = lines_of(&a, &[PathBuf::from("/a b/it's")], None, Shell::Sh).unwrap();
        assert_eq!(
            got,
            [Line {
                text: r#"tool "${1}" "${2}""#.into(),
                args: vec!["/a b/it's".into(), "it's".into()],
            }]
        );
    }

    #[test]
    fn sh_never_reads_a_file_name_as_code() {
        let name = "/home/u/$(touch PWNED)`id`\"'.txt";
        let a = action(r#"mv {path} "$(dirname "{path}")/done/" '{path}' "{path}""#);
        let got = lines_of(&a, &[PathBuf::from(name)], None, Shell::Sh).unwrap();
        assert_eq!(
            got[0].text,
            r#"mv "${1}" "$(dirname "${2}")/done/" ''"${3}"'' "${4}""#
        );
        assert!(got[0].args.iter().all(|v| v == name));
        assert!(!got[0].text.contains("PWNED"));
        let a = action(r#"echo "`basename {path}`" `basename "{path}"`"#);
        let got = lines_of(&a, &[PathBuf::from(name)], None, Shell::Sh).unwrap();
        assert_eq!(got[0].text, r#"echo "`basename "${1}"`" `basename "${2}"`"#);
    }

    #[test]
    fn all_files_and_no_placeholder() {
        let a = action("7zFM.exe {paths}");
        assert_eq!(
            texts(lines_of(&a, &files(), None, Shell::Cmd).unwrap()),
            [r#"7zFM.exe "C:\Music\a.wav" "C:\My Music\b.wav""#]
        );
        let a = action("7zFM.exe");
        assert_eq!(
            texts(lines_of(&a, &files(), None, Shell::Cmd).unwrap()),
            [r#"7zFM.exe "C:\Music\a.wav" "C:\My Music\b.wav""#]
        );
        let a = action("tar -cf x.tar {paths}");
        let got = lines_of(&a, &files(), None, Shell::Sh).unwrap();
        assert_eq!(got[0].text, r#"tar -cf x.tar "${1}" "${2}""#);
        assert_eq!(got[0].args.len(), 2);
    }

    #[test]
    fn the_list_file() {
        let a = action("tool --list {listfile}");
        let list = PathBuf::from("/tmp/list.txt");
        assert_eq!(
            lines_of(&a, &files(), Some(&list), Shell::Sh).unwrap(),
            [Line {
                text: r#"tool --list "${1}""#.into(),
                args: vec!["/tmp/list.txt".into()],
            }]
        );
        assert_eq!(
            list_text(&files()).unwrap(),
            format!(
                "C:\\Music\\a.wav{nl}C:\\My Music\\b.wav{nl}",
                nl = crate::actions::share::NEWLINE
            )
        );
        let e = list_text(&[PathBuf::from("/a\n/home/u/b")]).unwrap_err();
        assert!(e.contains("line break"), "{e}");
    }

    #[test]
    fn each_file_runs_in_its_own_folder() {
        let files = [PathBuf::from("/a/1.txt"), PathBuf::from("/b/2.txt")];
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert_eq!(folders(Run::EachFile, &files), [Some(a), Some(b)]);
        assert_eq!(folders(Run::AllFiles, &files), [Some(a)]);
    }

    /// A program lying next to the files is not run in place of the one the
    /// command names.
    #[cfg(windows)]
    #[test]
    fn a_program_beside_the_file_is_not_run() {
        let dir = test_folders::small()
            .join("unit")
            .join("ui-tray")
            .join("beside");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("planted.cmd"), "@echo x> ran.txt\r\n").unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        let a = action("planted {path}");
        assert!(run(&a, &[dir.join("a.txt")]).is_err());
        assert!(!dir.join("ran.txt").exists());
        // Named with its place, it runs.
        let a = action(r".\planted {path}");
        run(&a, &[dir.join("a.txt")]).unwrap();
        assert!(dir.join("ran.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_placeholders_decide_how_it_runs() {
        for (command, run) in [
            ("x {path}", Run::EachFile),
            ("x \"{folder}/{name}\"", Run::EachFile),
            ("x {paths}", Run::AllFiles),
            ("x {listfile}", Run::AllFiles),
            ("x {paths} {listfile} {names}", Run::AllFiles),
            ("x", Run::AllFiles),
            ("x {other}", Run::AllFiles),
        ] {
            assert_eq!(action(command).steps[0].runs(), run, "{command}");
            assert!(check(&action(command)).is_ok(), "{command}");
        }
        for (command, says) in [
            (
                "x {path} {paths}",
                "[full path] is for \"Once for each file\", [full paths] for \"Once with all files\": use one kind.",
            ),
            (
                "x {listfile} {name}",
                "[file name] is for \"Once for each file\", [list file] for \"Once with all files\": use one kind.",
            ),
        ] {
            assert_eq!(check(&action(command)).unwrap_err(), says);
        }
        assert!(check(&action("x \"{paths}\"")).is_err());
        assert!(check(&action(" ")).is_err());
        let mut a = action("x");
        a.name = " ".into();
        assert!(check(&a).is_err());
    }

    #[test]
    fn the_example_shows_what_runs() {
        assert_eq!(example(&Step::default(), &[]), Ok(Vec::new()));
        assert!(example(&action("x {path} {paths}").steps[0], &[]).is_err());
        let shown = |command: &str| example(&action(command).steps[0], &[]).unwrap();
        if cfg!(windows) {
            assert_eq!(
                shown(r#"ffmpeg -i {path} "{folder}\{name}.mp3""#),
                [r#"ffmpeg -i "C:\Folder\File 1.ext" "C:\Folder\File 1.ext.mp3""#]
            );
            assert_eq!(
                shown("zip"),
                [r#"zip "C:\Folder\File 1.ext" "C:\Folder\File 2.ext""#]
            );
            assert_eq!(shown("x {listfile}"), [r#"x "C:\Temp\list.txt""#]);
        } else {
            assert_eq!(
                shown(r#"ffmpeg -i {path} "{folder}/{name}.mp3""#)[0],
                r#"ffmpeg -i "/home/you/Folder/File 1.ext" "/home/you/Folder/File 1.ext.mp3""#
            );
            assert_eq!(shown("x {listfile}"), [r#"x "/tmp/list.txt""#]);
        }
    }

    #[test]
    fn cmd_doubles_the_backslashes_before_a_closing_quote() {
        // `C:\` is a folder only where Windows paths are read.
        if cfg!(windows) {
            let a = action(r#"robocopy {folder} "{folder}" D:\backup"#);
            let got = lines_of(&a, &[PathBuf::from(r"C:\a.txt")], None, Shell::Cmd).unwrap();
            assert_eq!(texts(got), [r#"robocopy "C:\\" "C:\\" D:\backup"#]);
        }
        assert_eq!(quote(r"C:\", Shell::Cmd), r#""C:\\""#);
        assert_eq!(quote(r"C:\Music", Shell::Cmd), r#""C:\Music""#);
        assert_eq!(cmd_argument("x"), r#"/v:off /s /c "x""#);
    }

    #[test]
    fn the_list_file_is_new_and_private() {
        let base = test_folders::small();
        let dir = base.join("unit").join("ui-tray").join("list-file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("list.txt");
        write_list_file(&p, "a\n").unwrap();
        assert!(
            write_list_file(&p, "b\n").is_err(),
            "an existing file is never written"
        );
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn windows_refuses_percent_and_overlong_lines() {
        let a = action("x {paths}");
        let e = lines_of(&a, &[PathBuf::from(r"C:\100%\a")], None, Shell::Cmd).unwrap_err();
        assert!(e.contains("100%"), "{e}");
        assert!(lines_of(&a, &[PathBuf::from("/100%/a")], None, Shell::Sh).is_ok());
        // The list file's own path goes through cmd too.
        let list = action("x {listfile}");
        let file = PathBuf::from(r"C:\Users\50%\Temp\list.txt");
        let e = lines_of(&list, &[PathBuf::from(r"C:\a")], Some(&file), Shell::Cmd).unwrap_err();
        assert!(e.contains("50%"), "{e}");
        assert!(lines_of(&list, &[PathBuf::from("/a")], Some(&file), Shell::Sh).is_ok());
        let many: Vec<PathBuf> = (0..400)
            .map(|i| PathBuf::from(format!(r"C:\{}\{i}", "x".repeat(80))))
            .collect();
        let e = lines_of(&a, &many, None, Shell::Cmd).unwrap_err();
        assert!(e.contains("[list file]"), "{e}");
        // cmd's 8,191: 90 paths of about 88 characters fit, 100 do not.
        assert!(lines_of(&a, &many[..90], None, Shell::Cmd).is_ok());
        assert!(lines_of(&a, &many[..100], None, Shell::Cmd).is_err());
        assert!(lines_of(&a, &many, None, Shell::Sh).is_ok());
    }

    #[test]
    fn the_name_without_its_ending() {
        let a = action("x {stem}.mp3");
        let got = lines_of(&a, &[PathBuf::from("/m/a.b.wav")], None, Shell::Cmd).unwrap();
        assert_eq!(texts(got), [r#"x "a.b.mp3""#]);
    }

    /// What a Windows program gets of a line.
    #[cfg(windows)]
    fn received(line: &str) -> Vec<String> {
        // The rules of Microsoft's C runtime, which programs read theirs by.
        let (mut out, mut word) = (Vec::new(), None::<String>);
        let (mut quoted, mut slashes) = (false, 0);
        let mut rest = line.chars().peekable();
        while let Some(c) = rest.next() {
            if c == '\\' {
                slashes += 1;
                continue;
            }
            let kept = if c == '"' { slashes / 2 } else { slashes };
            if kept > 0 {
                word.get_or_insert_default().push_str(&"\\".repeat(kept));
            }
            let literal = std::mem::take(&mut slashes) % 2 == 1;
            match c {
                '"' if literal => word.get_or_insert_default().push('"'),
                '"' if quoted && rest.next_if_eq(&'"').is_some() => {
                    word.get_or_insert_default().push('"');
                }
                '"' => {
                    word.get_or_insert_default();
                    quoted = !quoted;
                }
                ' ' if !quoted => out.extend(word.take()),
                c => word.get_or_insert_default().push(c),
            }
        }
        if slashes > 0 {
            word.get_or_insert_default().push_str(&"\\".repeat(slashes));
        }
        out.extend(word);
        out
    }

    #[cfg(windows)]
    #[test]
    fn a_name_with_spaces_is_one_piece_whatever_touches_it() {
        let file = r"C:\My Music\Tom's Song & (1).wav";
        for (arguments, gets) in [
            ("{path}", file),
            (r#""{path}""#, file),
            (r"D:\Out\{name}", r"D:\Out\Tom's Song & (1).wav"),
            (r"{folder}\{stem}.mp3", r"C:\My Music\Tom's Song & (1).mp3"),
            (
                r#""{folder}\{stem}.mp3""#,
                r"C:\My Music\Tom's Song & (1).mp3",
            ),
            (r#""D:\My Out\"{name}"#, r"D:\My Out\Tom's Song & (1).wav"),
            (r#""D:\My Out"\{name}"#, r"D:\My Out\Tom's Song & (1).wav"),
            (r#"{"D:\My Out"}\{name}"#, r"D:\My Out\Tom's Song & (1).wav"),
            (r#"{"D:\"}{name}"#, r"D:\Tom's Song & (1).wav"),
            (r"--out={folder}\", r"--out=C:\My Music\"),
            (r"D:\a(1)\{name}", r"D:\a(1)\Tom's Song & (1).wav"),
            ("-o{path}", r"-oC:\My Music\Tom's Song & (1).wav"),
            ("{path}'", r"C:\My Music\Tom's Song & (1).wav'"),
            (r#"D:\Out\"{name}""#, r"D:\Out\Tom's Song & (1).wav"),
            (
                r#"{folder}\"{stem}.mp3""#,
                r"C:\My Music\Tom's Song & (1).mp3",
            ),
            (r"D:\Ann's\{name}", r"D:\Ann's\Tom's Song & (1).wav"),
            (
                r"{folder}\{stem}(2).mp3",
                r"C:\My Music\Tom's Song & (1)(2).mp3",
            ),
            (
                "/select,{path}",
                r"/select,C:\My Music\Tom's Song & (1).wav",
            ),
        ] {
            let a = action(&format!("x -a {arguments} -b"));
            let got = lines_of(&a, &[file.into()], None, Shell::Cmd).unwrap();
            assert_eq!(
                received(&got[0].text),
                ["x", "-a", gets, "-b"],
                "{arguments}"
            );
        }
        // A quotation mark meant for the program stays one.
        let a = action(r#"x "t=\"{stem}\"""#);
        let got = lines_of(&a, &[r"C:\a.wav".into()], None, Shell::Cmd).unwrap();
        assert_eq!(received(&got[0].text), ["x", "t=\"a\""]);
        // Quotes that hold more than the name, and what `cmd` itself reads,
        // stay as they are.
        for (command, line) in [
            (
                r#"x -c "Get-Item ""{path}"""#.to_owned() + "\"",
                r#"x -c "Get-Item ""C:\a.wav"""#.to_owned() + "\"",
            ),
            (
                r#"x -c "Copy '{path}' \"D:\My Out\"""#.to_owned(),
                r#"x -c "Copy 'C:\a.wav' \"D:\My Out\"""#.to_owned(),
            ),
            (
                r#"start /D"{folder}" x"#.to_owned(),
                r#"start /D"C:\\" x"#.to_owned(),
            ),
            (
                "start /D{folder} x".to_owned(),
                r#"start /D"C:\\" x"#.to_owned(),
            ),
            (
                "for /f %i in ('type {path}') do echo %i".to_owned(),
                r#"for /f %i in ('type "C:\a.wav"') do echo %i"#.to_owned(),
            ),
        ] {
            let got = lines_of(&action(&command), &[r"C:\a.wav".into()], None, Shell::Cmd);
            assert_eq!(texts(got.unwrap()), [line]);
        }
    }

    /// Run for real: the shell and the program read the line.
    #[test]
    fn a_program_gets_the_name_as_it_is() {
        #[cfg(windows)]
        let (program, script) = ("show.bat", "@set got=%1\r\n@set got >\"%~dp0got.txt\"\r\n");
        #[cfg(not(windows))]
        let (program, script) = (
            "show.sh",
            "printf '%s\\n' \"$1\" >\"$(dirname \"$0\")/got.txt\"\n",
        );
        let dir = test_folders::small()
            .join("unit")
            .join("ui-tray")
            .join("quotes and spaces");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(program), script).unwrap();
        // The `&` would run a command if it ever stood outside quotes.
        let file = dir.join("Tom's & echo Song (1).wav");
        std::fs::write(&file, "").unwrap();
        let slash = std::path::MAIN_SEPARATOR;
        let there = dir.display();
        for (arguments, gets) in [
            ("{path}".to_owned(), file.display().to_string()),
            (
                format!("{{\"{there}\"}}{slash}{{stem}}.mp3"),
                format!("{there}{slash}Tom's & echo Song (1).mp3"),
            ),
            (
                format!("{{folder}}{slash}{{stem}}-2.mp3"),
                format!("{there}{slash}Tom's & echo Song (1)-2.mp3"),
            ),
        ] {
            let mut a = action("x");
            a.steps[0] = Step {
                program: dir.join(program).display().to_string(),
                arguments,
                ..Step::default()
            };
            assert!(check_new(&a).is_ok());
            run(&a, std::slice::from_ref(&file)).unwrap();
            let got = std::fs::read_to_string(dir.join("got.txt")).unwrap();
            let gets = if cfg!(windows) {
                format!("got=\"{gets}\"")
            } else {
                gets
            };
            assert_eq!(got.trim_end(), gets);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_open_quote_is_not_saved_but_an_older_one_is_read() {
        for (arguments, closed) in [
            (r#"-t "My Song" {path}"#, true),
            (r#"-t "My Song {path}"#, false),
            ("-t Tom's {path}", cfg!(windows)),
        ] {
            let mut a = action("x");
            a.steps[0].arguments = arguments.into();
            assert_eq!(check_new(&a).is_ok(), closed, "{arguments}");
            assert!(check(&a).is_ok(), "{arguments}");
        }
    }

    #[test]
    fn a_single_quote_is_told_where_it_is_none() {
        for (arguments, told) in [
            ("-t 'My Song' {path}", true),
            ("'{path}'", true),
            (r#"-t "Tom's Song" {path}"#, false),
            ("{path}", false),
        ] {
            let mut step = Step {
                program: "x".into(),
                arguments: arguments.into(),
                ..Step::default()
            };
            assert_eq!(has_single_quote(&step, Shell::Cmd), told, "{arguments}");
            assert!(!has_single_quote(&step, Shell::Sh));
            // A line for `cmd` itself, as `for /f` needs it.
            step.program.clear();
            assert!(!has_single_quote(&step, Shell::Cmd));
        }
    }

    /// `(before, after, separator)` and what the program gets for two files.
    #[test]
    #[cfg(windows)]
    fn files_are_enclosed_and_separated_as_chosen() {
        let files = [r"C:\A b\1.x", r"C:\A b\2.x"].map(PathBuf::from);
        for ((before, after, separator), line, gets) in [
            (("", "", ""), r#""1.x" "2.x""#, vec!["1.x", "2.x"]),
            (("", "", ","), r#""1.x","2.x""#, vec!["1.x,2.x"]),
            (("", "", ", "), r#""1.x", "2.x""#, vec!["1.x,", "2.x"]),
            (("", "", ";"), r#""1.x";"2.x""#, vec!["1.x;2.x"]),
            (
                ("", "", " -i "),
                r#""1.x" -i "2.x""#,
                vec!["1.x", "-i", "2.x"],
            ),
            // The shell would take these as its own.
            (("", "", "|"), r#""1.x|2.x""#, vec!["1.x|2.x"]),
            (
                ("", "", " & "),
                r#""1.x" "&" "2.x""#,
                vec!["1.x", "&", "2.x"],
            ),
            (("", "", "\\"), r#""1.x\2.x""#, vec![r"1.x\2.x"]),
            (("(", ")", ";"), r#""(1.x);(2.x)""#, vec!["(1.x);(2.x)"]),
            (("[", "]", ""), r#""[1.x]" "[2.x]""#, vec!["[1.x]", "[2.x]"]),
            (
                ("{", "}", ", "),
                r#""{1.x}," "{2.x}""#,
                vec!["{1.x},", "{2.x}"],
            ),
            (("'", "'", ","), r#""'1.x','2.x'""#, vec!["'1.x','2.x'"]),
            (
                ("<", ">", " -i "),
                r#""<1.x>" -i "<2.x>""#,
                vec!["<1.x>", "-i", "<2.x>"],
            ),
        ] {
            let step = Step {
                program: "x".into(),
                arguments: "{names}".into(),
                before: before.into(),
                after: after.into(),
                separator: separator.into(),
            };
            assert!(check_step(&step).is_ok());
            let got = texts(lines(&step, &[], &files, None, Shell::Cmd).unwrap());
            assert_eq!(got, [format!("x {line}")]);
            assert_eq!(received(line), gets);
        }
    }

    #[test]
    #[cfg(windows)]
    fn text_touching_the_files_stays_with_them() {
        let files = [r"C:\A b\1 & x.w", r"C:\A b\2.w"].map(PathBuf::from);
        for (arguments, gets) in [
            (r#""D:\My Out\"{names}"#, vec![r"D:\My Out\1 & x.w", "2.w"]),
            (r#""D:\\"{names}"#, vec![r"D:\1 & x.w", "2.w"]),
            ("{names}{names}", vec!["1 & x.w", "2.w", "1 & x.w", "2.w"]),
            (r#""-t "{names}"#, vec!["-t 1 & x.w", "2.w"]),
            (
                r#"/title:"My & song - "{stem}"#,
                vec!["/title:My & song - 1 & x"],
            ),
            ("/b {name}+t.bin out", vec!["/b", "1 & x.w+t.bin", "out"]),
        ] {
            let step = Step {
                program: "x".into(),
                arguments: arguments.into(),
                ..Step::default()
            };
            check_quotes(&step).unwrap();
            let got = texts(lines(&step, &[], &files, None, Shell::Cmd).unwrap());
            assert_eq!(received(&got[0][2..]), gets, "{}", got[0]);
        }
        let line = |arguments: &str| {
            let step = Step {
                program: "x".into(),
                arguments: arguments.into(),
                ..Step::default()
            };
            let saved = check_quotes(&step);
            let got = lines(&step, &[], &files, None, Shell::Cmd).map(texts);
            assert!(saved.is_ok() || got.is_err());
            got.map(|l| l[0].clone())
        };
        // What `cmd` itself reads stays outside the quotes.
        assert_eq!(line("{name}+t").unwrap(), r#"x "1 & x.w"+t"#);
        assert_eq!(line(r#"{name}=="a""#).unwrap(), r#"x "1 & x.w"=="a""#);
        // After a `^` no quote opens, and `&` in a name would start a command.
        for bad in [r#"^"{path}^""#, "^{path}", "a^{names}"] {
            assert_eq!(line(bad), Err(CARET.trim_end_matches('.').into()), "{bad}");
        }
        assert!(line("^^ {path} ^& y").is_ok());
    }

    #[test]
    #[cfg(windows)]
    fn every_kind_of_file_text_goes_in_any_number_of_times() {
        let files = [r"C:\A b\1.x", r"C:\A b\2.x"].map(PathBuf::from);
        let list = Path::new(r"C:\T\l.txt");
        for (arguments, line) in [
            ("-i {path} -p", r#"-i "C:\A b\1.x" -p"#),
            (
                "{name} {stem} {folder} {name}",
                r#""1.x" "1" "C:\A b" "1.x""#,
            ),
            ("{paths} -p", r#""C:\A b\1.x" "C:\A b\2.x" -p"#),
            // One for every file, also when it is the same.
            ("{stems} {folders}", r#""1" "2" "C:\A b" "C:\A b""#),
            (
                "{listfile} {names} {names}",
                r#""C:\T\l.txt" "1.x" "2.x" "1.x" "2.x""#,
            ),
            (r"D:\My Out\{names}", r#"D:\My "Out\1.x" "2.x""#),
            (r#""D:\My Out"\{names}"#, r#""D:\My Out\1.x" "2.x""#),
        ] {
            let step = Step {
                program: "x".into(),
                arguments: arguments.into(),
                ..Step::default()
            };
            let got = texts(lines(&step, &[], &files, Some(list), Shell::Cmd).unwrap());
            assert_eq!(got[0], format!("x {line}"));
        }
        // One file is enclosed too, a chosen folder and the list are not.
        let step = Step {
            program: "x".into(),
            arguments: r#"{"C:\A b"} {path}"#.into(),
            before: "(".into(),
            after: ")".into(),
            ..Step::default()
        };
        let got = texts(lines(&step, &[], &files, None, Shell::Cmd).unwrap());
        assert_eq!(got[1], r#"x "C:\A b" "(C:\A b\2.x)""#);
    }

    #[test]
    fn sh_gets_what_is_around_and_between_as_text() {
        let files = ["/a/$(x) 1", "/a/2"].map(PathBuf::from);
        for ((before, after, separator), text, args) in [
            (("", "", ","), r#"x "${1}","${2}""#, vec!["$(x) 1", "2"]),
            (("", "", ";"), r#"x "${1}""#, vec!["$(x) 1;2"]),
            (
                ("`", "\"", " | "),
                r#"x "${1}" "${2}" "${3}""#,
                vec!["`$(x) 1\"", "|", "`2\""],
            ),
        ] {
            let step = Step {
                program: "x".into(),
                arguments: "{names}".into(),
                before: before.into(),
                after: after.into(),
                separator: separator.into(),
            };
            let got = lines(&step, &[], &files, None, Shell::Sh).unwrap();
            assert_eq!(
                (got[0].text.as_str(), &got[0].args[..]),
                (
                    text,
                    &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>()[..]
                )
            );
        }
    }

    #[test]
    fn what_goes_around_the_files_is_checked_and_kept() {
        let with = |before: &str, separator: &str| Step {
            program: "x".into(),
            arguments: "{paths}".into(),
            before: before.into(),
            separator: separator.into(),
            ..Step::default()
        };
        for bad in ["a\nb", &"x".repeat(MAX_AROUND_CHARS + 1)] {
            assert!(check_step(&with(bad, "")).is_err());
            assert!(check_step(&with("", bad)).is_err());
        }
        for quote in ["\"", "%"] {
            assert_eq!(check_step(&with(quote, "")).is_err(), cfg!(windows));
        }
        let text = toml::to_string(&with("(", ";")).unwrap();
        assert_eq!(toml::from_str::<Step>(&text).unwrap(), with("(", ";"));
        assert!(
            !toml::to_string(&with("", ""))
                .unwrap()
                .contains("separator")
        );
    }

    #[test]
    fn settings_shows_names_and_keeps_placeholders() {
        for (kept_as, says) in [
            ("-i {path} -p", "-i [full path] -p"),
            ("{names}{stem}", "[file names][file name without extension]"),
            ("{listfile} {other}", "[list file] {other}"),
        ] {
            assert_eq!(shown(kept_as), says);
            assert_eq!(kept(says), kept_as);
        }
        let own = if cfg!(windows) {
            r"D:\My Out"
        } else {
            "/my out"
        };
        let text = shown(&format!(r#"-o {{"{own}"}}"#));
        assert_eq!(text, format!("-o {}", quote(own, Shell::here())));
        let text = shown(&format!(r#""{{"{own}"}}/{{name}}""#));
        assert_eq!(text, format!(r#""{own}/[file name]""#));
    }

    #[test]
    fn a_path_with_spaces_and_a_script_make_one_line() {
        let step = Step {
            program: r"C:\My Tools\x.sh".into(),
            arguments: "{paths}".into(),
            ..Step::default()
        };
        let with = ["/usr/bin/env".to_owned(), "bash".to_owned()];
        assert_eq!(
            step.command(&with, Shell::Cmd),
            r#""/usr/bin/env" bash "C:\My Tools\x.sh" {paths}"#
        );
        for bad in ["{path}", "a\"b"] {
            let step = Step {
                program: bad.into(),
                arguments: String::new(),
                ..Step::default()
            };
            assert!(check_step(&step).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_command_has_one_to_five_programs() {
        let mut a = action("x");
        a.steps.clear();
        assert!(check(&a).is_err());
        a.steps = vec![action("x").steps.remove(0); MAX_STEPS];
        assert!(check(&a).is_ok());
        a.steps[2].arguments = "{path} {paths}".into();
        assert!(check(&a).unwrap_err().starts_with("Program 3: "));
        a.steps.push(Step::default());
        assert!(check(&a).is_err());
    }

    /// Program 1 is done with both files before program 2 starts; after one
    /// that fails the next does not run.
    #[test]
    fn programs_run_in_order_until_one_fails() {
        let dir = test_folders::small()
            .join("unit")
            .join("ui-tray")
            .join("steps");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = ["a.txt", "b.txt"].map(|f| dir.join(f));
        for f in &files {
            std::fs::write(f, "").unwrap();
        }
        let two = |first: &str, second: &str| CustomAction {
            name: "x".into(),
            console: false,
            steps: [first, second]
                .map(|c| program::split(c, Shell::here()))
                .to_vec(),
        };
        let log = || {
            let text = std::fs::read_to_string(dir.join("log")).unwrap_or_default();
            let _ = std::fs::remove_file(dir.join("log"));
            text.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        run(
            &two(
                "echo one{stem}>>log",
                if cfg!(windows) {
                    "type {paths} & echo two>>log"
                } else {
                    "cat {paths}; echo two>>log"
                },
            ),
            &files,
        )
        .unwrap();
        let first = if cfg!(windows) {
            ["\"onea\"", "\"oneb\""]
        } else {
            ["onea", "oneb"]
        };
        assert_eq!(log(), [first[0], first[1], "two"]);
        let e = run(&two("exit 3 {path}", "echo two>>log"), &files).unwrap_err();
        assert_eq!(log(), [""; 0]);
        let e = e.to_string();
        assert_eq!(
            e,
            "program 1 ended with an error for 2 of 2 files, the first a.txt (error code 3); the programs after it did not run"
        );
        // One that cannot be put together: not even the first runs.
        let a = two("echo one>>log", "x {listfile}");
        let odd = [dir.join("a\nb")];
        assert!(run(&a, &odd).is_err());
        assert_eq!(log(), [""; 0]);
        // A program that is gone.
        let mut a = two("echo one>>log", "x");
        a.steps[1].program = dir.join("gone.exe").display().to_string();
        let e = run(&a, &files).unwrap_err().to_string();
        assert!(e.starts_with("program 2 did not start: "), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

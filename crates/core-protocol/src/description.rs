//! A plugin's description file, `plugin.toml`, in the plugin's folder.
//!
//! ```toml
//! name = "Bookmarks"
//! version = "1.0.0"
//! kind = "search"          # "search" or "worker"
//! program = "bookmarks"    # in the same folder; ".exe" added on Windows
//! network = "none"         # "none", "local", "internet"
//! description = "Your browser bookmarks."
//!
//! [[setting]]
//! key = "limit"
//! label = "Rows at most"
//! type = "int"             # "bool", "int", "text", "choice"
//! default = 20
//! min = 1
//! max = 100
//! ```
//!
//! A worker that reads documents (`tasks = ["text"]`) lists the endings of
//! its files in `endings`. A text setting with the key `endings` adds the
//! user's own.
//!
//! `hung_after_minutes` (1 to 1440, 10 without it) says after how long
//! without a step a plugin that has work counts as hung.
//!
//! Every field is checked; unknown fields are refused.

use serde::Deserialize;

use crate::images::{MAX_ENDINGS, MAX_MODELS, WorkKind, ending_ok, model_file_ok};
use crate::message::{
    MAX_LABEL, MAX_MESSAGE, MAX_SETTINGS, NetworkAccess, PluginKind, SettingKind, SettingValue,
};

/// The file's name in a plugin's folder.
pub const FILE_NAME: &str = "plugin.toml";
/// Largest `plugin.toml` read, in bytes.
pub const MAX_FILE: usize = 256 * 1024;
/// Characters in a plugin's name, at most.
pub const MAX_NAME_CHARS: usize = 64;
/// Choices of one choice setting, at most.
pub const MAX_CHOICES: usize = 64;
/// `hung_after_minutes` of a plugin that does not set it, and at most.
pub const HUNG_AFTER_MINUTES: u32 = 10;
pub const MAX_HUNG_AFTER_MINUTES: u32 = 1440;

/// A plugin's `plugin.toml`, read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginDescription {
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    /// The program's file name in the plugin's folder, without ".exe".
    pub program: String,
    pub network: NetworkAccess,
    pub description: String,
    pub settings: Vec<SettingSpec>,
    /// A worker's kinds of work; empty for a search plugin.
    pub tasks: Vec<WorkKind>,
    /// The model files a worker brings, by their names in the plugin's
    /// file; its first is the one it is given to load.
    pub models: Vec<String>,
    /// The endings of the documents a worker reads, in small letters.
    pub endings: Vec<String>,
    /// The plugin protocol version it is made for.
    pub protocol: u32,
    /// It counts as hung after this many minutes without a step while it
    /// has work.
    pub hung_after_minutes: u32,
}

/// One setting a plugin offers.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingSpec {
    pub key: String,
    pub label: String,
    pub kind: SettingKind,
    pub default: SettingValue,
}

impl PluginDescription {
    /// The program's file name on this system.
    pub fn program_file(&self) -> String {
        if cfg!(windows) {
            format!("{}.exe", self.program)
        } else {
            self.program.clone()
        }
    }

    pub fn setting(&self, key: &str) -> Option<&SettingSpec> {
        self.settings.iter().find(|s| s.key == key)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    name: String,
    version: String,
    kind: String,
    program: String,
    network: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    setting: Vec<RawSetting>,
    tasks: Option<Vec<String>>,
    models: Option<Vec<String>>,
    endings: Option<Vec<String>>,
    protocol: u32,
    hung_after_minutes: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetting {
    key: String,
    label: String,
    #[serde(rename = "type")]
    kind: String,
    default: Option<toml::Value>,
    min: Option<i64>,
    max: Option<i64>,
    choices: Option<Vec<String>>,
}

/// Reads a `plugin.toml`. The error is a plain message for the user.
pub fn parse(text: &str) -> Result<PluginDescription, String> {
    if text.len() > MAX_FILE {
        return Err("plugin.toml is too large.".into());
    }
    let raw: Raw = toml::from_str(text).map_err(|e| format!("plugin.toml: {}", e.message()))?;
    let name = raw.name.trim().to_owned();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(format!(
            "plugin.toml: name must be 1 to {MAX_NAME_CHARS} characters."
        ));
    }
    let version = raw.version.trim().to_owned();
    if version.is_empty() || version.len() > 64 || version.chars().any(char::is_control) {
        return Err("plugin.toml: version must be 1 to 64 characters.".into());
    }
    let kind = match raw.kind.as_str() {
        "search" => PluginKind::Search,
        "worker" => PluginKind::Worker,
        _ => return Err("plugin.toml: kind must be \"search\" or \"worker\".".into()),
    };
    if !program_name_ok(&raw.program) {
        return Err(
            "plugin.toml: program must be a file name in the plugin's folder (letters, digits, '-', '_', '.')."
                .into(),
        );
    }
    let network = match raw.network.as_str() {
        "none" => NetworkAccess::None,
        "local" => NetworkAccess::Local,
        "internet" => NetworkAccess::Internet,
        _ => {
            return Err("plugin.toml: network must be \"none\", \"local\" or \"internet\".".into());
        }
    };
    if raw.description.len() > MAX_MESSAGE
        || raw.description.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err("plugin.toml: description is too long.".into());
    }
    if raw.setting.len() > MAX_SETTINGS {
        return Err(format!("plugin.toml: at most {MAX_SETTINGS} settings."));
    }
    let mut settings: Vec<SettingSpec> = Vec::with_capacity(raw.setting.len());
    for s in raw.setting {
        let spec = setting(s)?;
        if settings.iter().any(|t| t.key == spec.key) {
            return Err(format!(
                "plugin.toml: setting \"{}\" is given twice.",
                spec.key
            ));
        }
        settings.push(spec);
    }
    if kind == PluginKind::Search
        && (raw.tasks.is_some() || raw.models.is_some() || raw.endings.is_some())
    {
        return Err("plugin.toml: tasks, models and endings belong to a worker.".into());
    }
    let mut tasks: Vec<WorkKind> = Vec::new();
    if let Some(names) = raw.tasks {
        for name in &names {
            match WorkKind::parse(name) {
                Some(task) if !tasks.contains(&task) => tasks.push(task),
                _ => {
                    return Err(
                        "plugin.toml: tasks must list kinds of work CenterSearch knows, such as \"ocr\", each once."
                            .into(),
                    );
                }
            }
        }
        if tasks.is_empty() {
            return Err("plugin.toml: tasks must list at least one kind of work.".into());
        }
    }
    let models = raw.models.unwrap_or_default();
    let twice = (1..models.len()).any(|i| models[..i].contains(&models[i]));
    if models.len() > MAX_MODELS || twice || !models.iter().all(|f| model_file_ok(f)) {
        return Err("plugin.toml: models must list up to 16 plain file names, each once.".into());
    }
    let endings = raw.endings.unwrap_or_default();
    if endings.is_empty() == tasks.contains(&WorkKind::Text) {
        return Err(
            "plugin.toml: endings must list the files of the task \"text\", and belongs to it alone."
                .into(),
        );
    }
    if endings.len() > MAX_ENDINGS || !endings.iter().all(|e| ending_ok(e)) {
        return Err(
            "plugin.toml: endings must be small letters without a dot, such as \"docx\".".into(),
        );
    }
    let hung_after_minutes = match raw.hung_after_minutes {
        None => Some(HUNG_AFTER_MINUTES),
        Some(value) => value
            .as_integer()
            .and_then(|m| u32::try_from(m).ok())
            .filter(|m| (1..=MAX_HUNG_AFTER_MINUTES).contains(m)),
    };
    let Some(hung_after_minutes) = hung_after_minutes else {
        return Err(format!(
            "plugin.toml: hung_after_minutes must be a whole number from 1 to {MAX_HUNG_AFTER_MINUTES}."
        ));
    };
    Ok(PluginDescription {
        hung_after_minutes,
        endings,
        tasks,
        models,
        protocol: raw.protocol,
        name,
        version,
        kind,
        program: raw.program,
        network,
        description: raw.description,
        settings,
    })
}

fn program_name_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 128
        && !p.starts_with('.')
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn setting(s: RawSetting) -> Result<SettingSpec, String> {
    let key_ok = !s.key.is_empty()
        && s.key.len() <= 64
        && s.key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !key_ok {
        return Err(format!(
            "plugin.toml: setting key \"{}\" must be 1 to 64 of a-z, 0-9 and '_'.",
            s.key
        ));
    }
    let bad = |what: &str| format!("plugin.toml: setting \"{}\": {what}", s.key);
    if s.label.trim().is_empty()
        || s.label.len() > MAX_LABEL
        || s.label.chars().any(char::is_control)
    {
        return Err(bad("label must be 1 to 256 bytes."));
    }
    let only = |allowed: bool, field: &str| {
        if allowed {
            Ok(())
        } else {
            Err(bad(&format!("{field} does not belong to this type.")))
        }
    };
    let (kind, default) = match s.kind.as_str() {
        "bool" => {
            only(s.min.is_none() && s.max.is_none(), "min or max")?;
            only(s.choices.is_none(), "choices")?;
            let d = match s.default {
                None => false,
                Some(toml::Value::Boolean(b)) => b,
                Some(_) => return Err(bad("default must be true or false.")),
            };
            (SettingKind::Bool, SettingValue::Bool(d))
        }
        "int" => {
            only(s.choices.is_none(), "choices")?;
            let min = s.min.unwrap_or(i64::MIN);
            let max = s.max.unwrap_or(i64::MAX);
            if min > max {
                return Err(bad("min is above max."));
            }
            let d = match s.default {
                None => 0.clamp(min, max),
                Some(toml::Value::Integer(i)) if (min..=max).contains(&i) => i,
                Some(_) => return Err(bad("default must be a whole number from min to max.")),
            };
            (SettingKind::Int { min, max }, SettingValue::Int(d))
        }
        "text" => {
            only(s.min.is_none() && s.max.is_none(), "min or max")?;
            only(s.choices.is_none(), "choices")?;
            let d = match s.default {
                None => String::new(),
                Some(toml::Value::String(t)) if t.len() <= MAX_MESSAGE => t,
                Some(_) => return Err(bad("default must be text of at most 4 KB.")),
            };
            (SettingKind::Text, SettingValue::Text(d))
        }
        "choice" => {
            only(s.min.is_none() && s.max.is_none(), "min or max")?;
            let choices = s.choices.unwrap_or_default();
            if choices.is_empty() || choices.len() > MAX_CHOICES {
                return Err(bad("choices must list 1 to 64 entries."));
            }
            if choices
                .iter()
                .any(|c| c.is_empty() || c.len() > MAX_LABEL || c.chars().any(char::is_control))
            {
                return Err(bad("each choice must be 1 to 256 bytes."));
            }
            let d = match s.default {
                None => choices[0].clone(),
                Some(toml::Value::String(t)) if choices.contains(&t) => t,
                Some(_) => return Err(bad("default must be one of the choices.")),
            };
            (SettingKind::Choice { choices }, SettingValue::Text(d))
        }
        _ => {
            return Err(bad(
                "type must be \"bool\", \"int\", \"text\" or \"choice\".",
            ));
        }
    };
    Ok(SettingSpec {
        key: s.key,
        label: s.label.trim().to_owned(),
        kind,
        default,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name = "Bookmarks"
version = "1.0.0"
kind = "search"
program = "bookmarks"
network = "none"
protocol = 5
description = "Your browser bookmarks."

[[setting]]
key = "limit"
label = "Rows at most"
type = "int"
default = 20
min = 1
max = 100

[[setting]]
key = "show_folders"
label = "Show folders"
type = "bool"

[[setting]]
key = "browser"
label = "Browser"
type = "choice"
choices = ["Firefox", "Chrome"]
"#;

    #[test]
    fn good_description_reads() {
        let d = parse(GOOD).unwrap();
        assert_eq!(d.name, "Bookmarks");
        assert_eq!(d.kind, PluginKind::Search);
        assert_eq!(d.network, NetworkAccess::None);
        assert_eq!(d.settings.len(), 3);
        assert_eq!(d.settings[0].default, SettingValue::Int(20));
        assert_eq!(d.settings[0].kind, SettingKind::Int { min: 1, max: 100 });
        assert_eq!(d.settings[1].default, SettingValue::Bool(false));
        assert_eq!(d.settings[2].default, SettingValue::Text("Firefox".into()));
        assert!(d.program_file().starts_with("bookmarks"));
    }

    fn with(from: &str, to: &str) -> Result<PluginDescription, String> {
        assert!(GOOD.contains(from), "{from}");
        parse(&GOOD.replacen(from, to, 1))
    }

    #[test]
    fn each_bad_field_is_refused() {
        for (from, to) in [
            ("name = \"Bookmarks\"", "name = \"\""),
            (
                "name = \"Bookmarks\"",
                &format!("name = \"{}\"", "x".repeat(65)),
            ),
            ("version = \"1.0.0\"", "version = \"\""),
            ("kind = \"search\"", "kind = \"other\""),
            ("program = \"bookmarks\"", "program = \"../bookmarks\""),
            ("program = \"bookmarks\"", "program = \"C:\\\\x\""),
            ("program = \"bookmarks\"", "program = \".hidden\""),
            ("network = \"none\"", "network = \"all\""),
            ("default = 20", "default = 200"),
            ("default = 20", "default = \"20\""),
            ("min = 1", "min = 500"),
            ("key = \"limit\"", "key = \"Limit\""),
            ("key = \"limit\"", "key = \"show_folders\""),
            ("type = \"bool\"", "type = \"number\""),
            ("choices = [\"Firefox\", \"Chrome\"]", "choices = []"),
            ("type = \"bool\"", "type = \"bool\"\nmin = 1"),
        ] {
            assert!(with(from, to).is_err(), "{to} was taken");
        }
    }

    #[test]
    fn unknown_and_missing_fields_are_refused() {
        assert!(with("network = \"none\"", "network = \"none\"\nextra = 1").is_err());
        assert!(with("label = \"Browser\"", "label = \"Browser\"\nhelp = \"x\"").is_err());
        assert!(with("program = \"bookmarks\"\n", "").is_err());
        assert!(parse("not toml = = =").is_err());
    }

    #[test]
    fn too_many_settings_are_refused() {
        let mut text = GOOD.to_owned();
        for i in 0..MAX_SETTINGS {
            text.push_str(&format!(
                "\n[[setting]]\nkey = \"s{i}\"\nlabel = \"S\"\ntype = \"bool\"\n"
            ));
        }
        assert!(parse(&text).is_err());
    }

    const WORKER: &str = r#"
name = "Reader"
version = "1.0.0"
kind = "worker"
program = "reader"
network = "none"
protocol = 5
tasks = ["ocr", "tag"]
models = ["reader.gguf", "tagger.onnx"]
"#;

    #[test]
    fn a_worker_names_its_tasks_and_the_models_it_brings() {
        let d = parse(WORKER).unwrap();
        assert_eq!(d.tasks, [WorkKind::Ocr, WorkKind::Tag]);
        assert_eq!(d.models, ["reader.gguf", "tagger.onnx"]);
        assert_eq!(d.protocol, 5);
        assert!(parse(&WORKER.replacen("protocol = 5\n", "", 1)).is_err());
        assert!(parse(GOOD).unwrap().tasks.is_empty());
        for (from, to) in [
            ("tasks = [\"ocr\", \"tag\"]", "tasks = [\"ocr\", \"paint\"]"),
            ("tasks = [\"ocr\", \"tag\"]", "tasks = [\"ocr\", \"ocr\"]"),
            ("tasks = [\"ocr\", \"tag\"]", "tasks = []"),
            ("\"tagger.onnx\"", "\"../tagger.onnx\""),
            ("\"tagger.onnx\"", "\"\""),
            ("\"tagger.onnx\"", "\"reader.gguf\""),
            ("kind = \"worker\"", "kind = \"search\""),
        ] {
            assert!(WORKER.contains(from), "{from}");
            assert!(parse(&WORKER.replacen(from, to, 1)).is_err(), "{to}");
        }
    }

    #[test]
    fn a_plugin_may_say_when_it_counts_as_hung() {
        let minutes = |line: &str| parse(&format!("{line}\n{GOOD}")).map(|d| d.hung_after_minutes);
        assert_eq!(minutes(""), Ok(10));
        for ok in [1, 10, 1440] {
            assert_eq!(minutes(&format!("hung_after_minutes = {ok}")), Ok(ok));
        }
        for bad in ["0", "1441", "-1", "\"10\"", "1.5"] {
            let why = minutes(&format!("hung_after_minutes = {bad}")).unwrap_err();
            assert!(
                why.contains("hung_after_minutes") && why.contains("1 to 1440"),
                "{bad}: {why}"
            );
        }
    }

    #[test]
    fn kind_allows_only_its_values() {
        let d = parse(GOOD).unwrap();
        let limit = &d.setting("limit").unwrap().kind;
        assert!(limit.allows(&SettingValue::Int(1)));
        assert!(!limit.allows(&SettingValue::Int(101)));
        assert!(!limit.allows(&SettingValue::Text("1".into())));
        let browser = &d.setting("browser").unwrap().kind;
        assert!(browser.allows(&SettingValue::Text("Chrome".into())));
        assert!(!browser.allows(&SettingValue::Text("Edge".into())));
    }

    #[test]
    fn a_reader_of_documents_names_their_endings() {
        let worker = |rest: &str| {
            parse(&format!(
                "name = \"D\"\nversion = \"1\"\nkind = \"worker\"\nprogram = \"d\"\n\
                 network = \"none\"\nprotocol = 5\n{rest}"
            ))
        };
        let d = worker("tasks = [\"text\"]\nendings = [\"pdf\", \"docx\"]").unwrap();
        assert_eq!(d.endings, ["pdf", "docx"]);
        for bad in [
            "tasks = [\"text\"]",
            "tasks = [\"ocr\"]\nendings = [\"pdf\"]",
            "tasks = [\"text\"]\nendings = [\".pdf\"]",
            "tasks = [\"text\"]\nendings = [\"PDF\"]",
        ] {
            assert!(worker(bad).unwrap_err().contains("endings"), "{bad}");
        }
    }
}

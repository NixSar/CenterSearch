//! query-engine: every syntax form against a made-up index, results
//! compared with a plain check of each entry.

use std::collections::{BTreeSet, HashMap};
use std::path::MAIN_SEPARATOR as SEP;
use std::time::Instant;

use centersearch_tests::{ALPHABETS, synthetic_entries};
use index_store::{Change, Index, NewEntry, SortKey, VolumeId, VolumeInfo};
use query_engine::{
    Clock, FILTERS, Options, TextFound, parse, parse_with_shortcuts, search, search_with,
};

const V: VolumeId = VolumeId(1);
const MB: u64 = 1 << 20;

fn utc(_: i64) -> i64 {
    0
}

/// 2026-12-02 15:00 UTC, local time equal to UTC.
const CLOCK: Clock = Clock {
    now: 1_796_223_600,
    offset_at: &utc,
};

fn root() -> String {
    if cfg!(windows) {
        "C:\\".into()
    } else {
        "/".into()
    }
}

/// An entry as the plain check sees it.
struct Model {
    name: String,
    folder: String,
    path: String,
    size: u64,
    modified: i64,
    created: i64,
    is_dir: bool,
    hidden: bool,
    system: bool,
}

/// Made-up entries, with some system entries added, and files with every
/// extension of every extension group, as the generator makes neither.
fn entries(count: usize, seed: u64) -> Vec<NewEntry> {
    let mut entries = synthetic_entries(count, seed);
    let all: Vec<&str> = FILTERS
        .iter()
        .filter_map(|f| f.extensions())
        .flatten()
        .copied()
        .collect();
    for e in &mut entries {
        if e.key % 97 == 0 {
            e.system = true;
        }
        if !e.is_dir
            && e.key % 23 == 0
            && let Some(dot) = e.name.rfind('.')
        {
            let n = (e.key / 23) as usize;
            let ext = all[n % all.len()];
            e.name.truncate(dot + 1);
            // Some in upper case.
            if n.is_multiple_of(3) {
                e.name.push_str(&ext.to_uppercase());
            } else {
                e.name.push_str(ext);
            }
        }
    }
    entries
}

/// Whether `m` is a file with an extension of the group `keyword`.
fn in_group(m: &Model, keyword: &str) -> bool {
    let list = FILTERS
        .iter()
        .find(|f| f.keyword == keyword)
        .and_then(|f| f.extensions())
        .unwrap();
    let name = lc(&m.name);
    !m.is_dir
        && name
            .rsplit_once('.')
            .is_some_and(|(_, e)| list.contains(&e))
}

/// Lower case, the same way the index folds (character by character).
fn lc(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

fn models(entries: &[NewEntry]) -> Vec<Model> {
    let by_key: HashMap<u64, &NewEntry> = entries.iter().map(|e| (e.key, e)).collect();
    let mut folders: HashMap<u64, String> = HashMap::new();
    folders.insert(0, root());
    fn folder_of(
        key: u64,
        by_key: &HashMap<u64, &NewEntry>,
        folders: &mut HashMap<u64, String>,
    ) -> String {
        if let Some(p) = folders.get(&key) {
            return p.clone();
        }
        let e = by_key[&key];
        let parent = folder_of(e.parent, by_key, folders);
        let p = join(&parent, &e.name);
        folders.insert(key, p.clone());
        p
    }
    entries
        .iter()
        .map(|e| {
            let folder = folder_of(e.parent, &by_key, &mut folders);
            Model {
                path: join(&folder, &e.name),
                folder,
                name: e.name.clone(),
                size: e.size,
                modified: e.modified,
                created: e.created,
                is_dir: e.is_dir,
                hidden: e.hidden,
                system: e.system,
            }
        })
        .collect()
}

fn join(folder: &str, name: &str) -> String {
    if folder.ends_with(SEP) {
        format!("{folder}{name}")
    } else {
        format!("{folder}{SEP}{name}")
    }
}

fn build(entries: &[NewEntry]) -> Index {
    let index = Index::new();
    index
        .add_volume(VolumeInfo {
            id: V,
            root: root(),
            separator: SEP,
            label: "test".into(),
            root_key: 0,
        })
        .unwrap();
    index
        .apply(V, entries.iter().cloned().map(Change::Upsert).collect())
        .unwrap();
    index
}

/// Every match of `text`, as (folder, name).
fn found(index: &Index, text: &str) -> BTreeSet<(String, String)> {
    let q = parse(text, &CLOCK).unwrap_or_else(|e| panic!("{text}: {e}"));
    let r = search(
        index,
        &q,
        &Options {
            end: 100_000,
            ..Options::default()
        },
    );
    assert_eq!(r.total as usize, r.rows.len(), "{text}");
    r.rows.into_iter().map(|r| (r.folder, r.name)).collect()
}

fn expected(models: &[Model], check: impl Fn(&Model) -> bool) -> BTreeSet<(String, String)> {
    models
        .iter()
        .filter(|m| check(m))
        .map(|m| (m.folder.clone(), m.name.clone()))
        .collect()
}

/// `prefix`, then `digits` of 0-9 or more, then `suffix`, case ignored.
fn shaped(name: &str, prefix: &str, suffix: &str) -> bool {
    let n = lc(name);
    n.len() > prefix.len() + suffix.len()
        && n.starts_with(prefix)
        && n.ends_with(suffix)
        && n[prefix.len()..n.len() - suffix.len()]
            .bytes()
            .all(|b| b.is_ascii_digit())
}

#[test]
fn every_form_matches_a_plain_check() {
    let entries = entries(30_000, 7);
    let index = build(&entries);
    let all = models(&entries);

    // A folder directly under the root, for path words and in:.
    let top = all
        .iter()
        .find(|m| m.is_dir && m.folder == root() && !m.name.contains(' '))
        .expect("a top folder")
        .name
        .clone();
    let top_lc = lc(&top);
    let top_path = lc(&join(&root(), &top));
    // A second one, for in: under OR.
    let other = all
        .iter()
        .find(|m| m.is_dir && m.folder == root() && !m.name.contains(' ') && m.name != top)
        .expect("a second top folder")
        .name
        .clone();
    let other_path = lc(&join(&root(), &other));

    let has = |m: &Model, w: &str| lc(&m.name).contains(w);
    let ext = |m: &Model, e: &str| !m.is_dir && lc(&m.name).ends_with(&format!(".{e}"));
    let year = |y: i64| -> (i64, i64) {
        let start = |y: i64| (y - 1970) * 365 * 86_400 + ((y - 1969) / 4) * 86_400;
        (start(y), start(y + 1))
    };
    let (y21, y22) = year(2021);
    let (y18, _) = year(2018);

    type Check = Box<dyn Fn(&Model) -> bool>;
    let cases: Vec<(String, Check)> = vec![
        ("tax".into(), Box::new(move |m| has(m, "tax"))),
        (
            "TAX plan".into(),
            Box::new(move |m| has(m, "tax") && has(m, "plan")),
        ),
        ("\"tax plan\"".into(), Box::new(move |m| has(m, "tax plan"))),
        (
            "tax | plan".into(),
            Box::new(move |m| has(m, "tax") || has(m, "plan")),
        ),
        (
            "notes|letter caf\u{C9}".into(),
            Box::new(move |m| (has(m, "notes") || has(m, "letter")) && has(m, "caf\u{E9}")),
        ),
        (
            "!tax notes".into(),
            Box::new(move |m| !has(m, "tax") && has(m, "notes")),
        ),
        (
            "!\"tax\" notes".into(),
            Box::new(move |m| !has(m, "tax") && has(m, "notes")),
        ),
        ("\"TAX\"".into(), Box::new(move |m| has(m, "tax"))),
        ("\u{C9}PI".into(), Box::new(move |m| has(m, "\u{E9}pi"))),
        (
            "*.pdf".into(),
            Box::new(move |m| lc(&m.name).ends_with(".pdf")),
        ),
        (
            "notes_????.TXT".into(),
            Box::new(move |m| {
                let n = lc(&m.name);
                n.starts_with("notes_") && n.ends_with(".txt") && n.chars().count() == 14
            }),
        ),
        ("\"*\"".into(), Box::new(move |m| has(m, "*"))),
        (
            "ext:pdf;.JPG".into(),
            Box::new(move |m| ext(m, "pdf") || ext(m, "jpg")),
        ),
        (
            "size:>10mb".into(),
            Box::new(move |m| !m.is_dir && m.size > 10 * MB),
        ),
        (
            "size:1mb..2mb".into(),
            Box::new(move |m| !m.is_dir && (MB..=2 * MB).contains(&m.size)),
        ),
        (
            "size:3mb".into(),
            Box::new(move |m| !m.is_dir && (3 * MB..4 * MB).contains(&m.size)),
        ),
        (
            "dm:2021".into(),
            Box::new(move |m| (y21..y22).contains(&m.modified)),
        ),
        ("dc:<2018".into(), Box::new(move |m| m.created < y18)),
        ("folder:".into(), Box::new(move |m| m.is_dir)),
        (
            "file:tax".into(),
            Box::new(move |m| !m.is_dir && has(m, "tax")),
        ),
        (
            "!folder:tax".into(),
            Box::new(move |m| !(m.is_dir && has(m, "tax"))),
        ),
        ("case:TAX".into(), Box::new(move |m| m.name.contains("TAX"))),
        (
            r"regex:^tax_\d+\.pdf$".into(),
            Box::new(move |m| shaped(&m.name, "tax_", ".pdf")),
        ),
        (
            format!("{top}/"),
            Box::new({
                let w = format!("{top_lc}{SEP}");
                move |m| lc(&m.path).contains(&w)
            }),
        ),
        (
            format!("in:\"{}\"", join(&root(), &top).replace('\\', "/")),
            Box::new({
                let w = format!("{top_path}{SEP}");
                move |m| lc(&m.path).starts_with(&w)
            }),
        ),
        (
            format!("in:\"{}\"", join(&root(), &top).to_uppercase()),
            Box::new({
                let w = format!("{top_path}{SEP}");
                move |m| lc(&m.path).starts_with(&w)
            }),
        ),
        (format!("in:\"{}\"", root()), Box::new(|_| true)),
        (
            format!("!in:\"{}\"", join(&root(), &top)),
            Box::new({
                let w = format!("{top_path}{SEP}");
                move |m| !lc(&m.path).starts_with(&w)
            }),
        ),
        (
            format!(
                "in:\"{}\" | in:\"{}\"",
                join(&root(), &top),
                join(&root(), &other)
            ),
            Box::new({
                let (a, b) = (format!("{top_path}{SEP}"), format!("{other_path}{SEP}"));
                move |m| lc(&m.path).starts_with(&a) || lc(&m.path).starts_with(&b)
            }),
        ),
        (
            // A path test in the same group goes through the path filter.
            format!(
                "in:\"{}\" path:tax|parent:\"{}\"",
                join(&root(), &top),
                join(&root(), &top)
            ),
            Box::new({
                let (w, f) = (format!("{top_path}{SEP}"), top_path.clone());
                move |m| {
                    lc(&m.path).starts_with(&w)
                        && (lc(&m.path).contains("tax") || lc(&m.folder) == f)
                }
            }),
        ),
        (
            format!(
                "in:\"{}\" ext:md|ext:txt !dm:>=2023-06",
                join(&root(), &top)
            ),
            Box::new({
                let w = format!("{top_path}{SEP}");
                let june = year(2023).0 + (31 + 28 + 31 + 30 + 31) * 86_400;
                move |m| {
                    lc(&m.path).starts_with(&w)
                        && (ext(m, "md") || ext(m, "txt"))
                        && m.modified < june
                }
            }),
        ),
        (
            format!("{top}*"),
            Box::new({
                let w = top_lc.clone();
                move |m| lc(&m.name).starts_with(&w)
            }),
        ),
        ("".into(), Box::new(|_| true)),
        // Extension groups.
        ("audio:".into(), Box::new(|m| in_group(m, "audio"))),
        ("video:".into(), Box::new(|m| in_group(m, "video"))),
        (
            "photo:photo".into(),
            Box::new(move |m| in_group(m, "photo") && has(m, "photo")),
        ),
        ("doc:".into(), Box::new(|m| in_group(m, "doc"))),
        ("ZIP:".into(), Box::new(|m| in_group(m, "zip"))),
        ("exe:".into(), Box::new(|m| in_group(m, "exe"))),
        ("!exe:".into(), Box::new(|m| !in_group(m, "exe"))),
        // Attributes.
        ("attrib:h".into(), Box::new(|m| m.hidden)),
        ("attrib:S".into(), Box::new(|m| m.system)),
        ("attrib:dh".into(), Box::new(|m| m.is_dir && m.hidden)),
        ("!attrib:d".into(), Box::new(|m| !m.is_dir)),
        // The full path.
        (
            format!("path:{}", top.to_uppercase()),
            Box::new({
                let w = top_lc.clone();
                move |m| lc(&m.path).contains(&w)
            }),
        ),
        (
            format!("path:*{top}*.pdf"),
            Box::new({
                let w = top_lc.clone();
                move |m| {
                    let p = lc(&m.path);
                    p.ends_with(".pdf") && p.contains(&w)
                }
            }),
        ),
        (
            format!("parent:\"{}\"", join(&root(), &top)),
            Box::new({
                let w = top_path.clone();
                move |m| lc(&m.folder) == w
            }),
        ),
        (
            format!("parent:{}", root()),
            Box::new(|m| m.folder == root()),
        ),
        // No text was read from these files.
        ("ocrtext:\"tax\"".into(), Box::new(|_| false)),
        ("content:\"tax\"".into(), Box::new(|_| false)),
        ("doctext:\"tax\"".into(), Box::new(|_| false)),
        // Dates. 2026-12-02 15:00 UTC is a Wednesday; local time is UTC.
        (
            "dm:7days".into(),
            Box::new(|m| m.modified >= CLOCK.now - 7 * DAY),
        ),
        (
            "dm:monday".into(),
            Box::new(|m| (MIDNIGHT - 2 * DAY..MIDNIGHT - DAY).contains(&m.modified)),
        ),
        (
            "dm:mar".into(),
            Box::new(|m| (MARCH_2026..APRIL_2026).contains(&m.modified)),
        ),
        (
            "dm:2026-01..march".into(),
            Box::new(|m| (JANUARY_2026..APRIL_2026).contains(&m.modified)),
        ),
        (
            "dc:<9years".into(),
            Box::new(|m| m.created < MIDNIGHT + 15 * 3_600 - NINE_YEARS),
        ),
    ];

    for (text, check) in &cases {
        let want = expected(&all, check);
        let got = found(&index, text);
        assert_eq!(got.len(), want.len(), "{text}");
        assert!(got == want, "{text}: results differ");
    }
    // Each case must have something to find, or it proves little.
    for (text, check) in &cases {
        if !text.contains('"')
            || text.starts_with("in:")
            || text.starts_with("parent:")
            || text == "\"tax plan\""
        {
            assert!(!expected(&all, check).is_empty(), "{text} finds nothing");
        }
    }
    // Every extension of every group is in the test data.
    for f in FILTERS {
        for e in f.extensions().unwrap_or_default() {
            assert!(all.iter().any(|m| ext(m, e)), "no .{e} file");
        }
    }
    // Every filter has a case here.
    for f in FILTERS {
        let k = format!("{}:", f.keyword);
        assert!(
            cases.iter().any(|(t, _)| t
                .split(' ')
                .any(|w| w.trim_start_matches('!').to_lowercase().starts_with(&k))),
            "no case for {k}"
        );
    }
}

/// Every match of `text` with these saved searches, as (folder, name).
fn found_with(index: &Index, text: &str, shortcuts: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    let q = parse_with_shortcuts(text, shortcuts, &CLOCK).unwrap_or_else(|e| panic!("{text}: {e}"));
    let r = search(
        index,
        &q,
        &Options {
            end: 100_000,
            ..Options::default()
        },
    );
    assert_eq!(r.total as usize, r.rows.len(), "{text}");
    r.rows.into_iter().map(|r| (r.folder, r.name)).collect()
}

#[test]
fn a_shortcut_is_its_saved_search_as_one_unit() {
    let entries = entries(30_000, 7);
    let index = build(&entries);
    let all = models(&entries);
    let top = all
        .iter()
        .find(|m| m.is_dir && m.folder == root() && !m.name.contains(' '))
        .expect("a top folder")
        .name
        .clone();
    let below = format!("{}{SEP}", lc(&join(&root(), &top)));

    let docs_text = format!("ext:pdf|ext:txt in:\"{}\"", join(&root(), &top));
    let shortcuts = [
        ("docs", docs_text.as_str()),
        ("Taxes", "tax"),
        ("both", "docs: TAXES:"),
        ("size", "notes"),
        ("empty", ""),
    ];
    let has = |m: &Model, w: &str| lc(&m.name).contains(w);
    let docs = move |m: &Model| {
        !m.is_dir
            && (lc(&m.name).ends_with(".pdf") || lc(&m.name).ends_with(".txt"))
            && lc(&m.path).starts_with(&below)
    };

    type Check = Box<dyn Fn(&Model) -> bool>;
    let cases: Vec<(&str, Check, bool)> = vec![
        ("docs:", Box::new(docs.clone()), true),
        ("DOCS:", Box::new(docs.clone()), true),
        (
            "!docs:",
            Box::new({
                let d = docs.clone();
                move |m| !d(m)
            }),
            true,
        ),
        (
            "docs:|notes",
            Box::new({
                let d = docs.clone();
                move |m| d(m) || has(m, "notes")
            }),
            true,
        ),
        (
            "notes|docs:",
            Box::new({
                let d = docs.clone();
                move |m| d(m) || has(m, "notes")
            }),
            true,
        ),
        (
            "docs: tax",
            Box::new({
                let d = docs.clone();
                move |m| d(m) && has(m, "tax")
            }),
            true,
        ),
        (
            "docs:tax",
            Box::new({
                let d = docs.clone();
                move |m| d(m) && has(m, "tax")
            }),
            true,
        ),
        (
            "!docs:tax",
            Box::new({
                let d = docs.clone();
                move |m| !d(m) && has(m, "tax")
            }),
            true,
        ),
        ("\"docs:\"", Box::new(move |m| has(m, "docs:")), false),
        (
            "both:",
            Box::new({
                let d = docs.clone();
                move |m| d(m) && has(m, "tax")
            }),
            true,
        ),
        (
            "!both:",
            Box::new({
                let d = docs.clone();
                move |m| !(d(m) && has(m, "tax"))
            }),
            true,
        ),
        (
            "taxes:|notes",
            Box::new(move |m| has(m, "tax") || has(m, "notes")),
            true,
        ),
        (
            "taxes: notes",
            Box::new(move |m| has(m, "tax") && has(m, "notes")),
            false,
        ),
        (
            "docs:taxes:",
            Box::new({
                let d = docs.clone();
                move |m| d(m) && has(m, "tax")
            }),
            true,
        ),
        // A quote before the colon: plain text.
        ("do\"cs:\"", Box::new(move |m| has(m, "docs:")), false),
        // A filter keyword stays a filter.
        (
            "size:>10mb",
            Box::new(|m| !m.is_dir && m.size > 10 * MB),
            true,
        ),
        // An unknown name is plain text.
        ("nosuch:x", Box::new(move |m| has(m, "nosuch:x")), false),
        // An empty saved search matches everything.
        ("empty:", Box::new(|_| true), true),
        ("!empty:", Box::new(|_| false), false),
    ];
    for (text, check, finds) in &cases {
        let want = expected(&all, check);
        let got = found_with(&index, text, &shortcuts);
        assert_eq!(got.len(), want.len(), "{text}");
        assert!(got == want, "{text}: results differ");
        if *finds {
            assert!(!want.is_empty(), "{text} finds nothing");
        }
    }
}

#[test]
fn shortcut_loops_and_limits_are_refused() {
    let looped = [("a", "b: x"), ("b", "c:|y"), ("c", "!a:")];
    let e = parse_with_shortcuts("z a:", &looped, &CLOCK).unwrap_err();
    assert_eq!(e.word, "a:");
    assert!(e.message.contains("a: > b: > c: > a:"), "{}", e.message);
    let e = parse_with_shortcuts("A:", &[("a", "a:")], &CLOCK).unwrap_err();
    assert!(e.message.contains("a: > a:"), "{}", e.message);

    // 16 deep is fine, 17 is not.
    let names: Vec<String> = (0..18).map(|i| format!("s{i}")).collect();
    let texts: Vec<String> = (0..18)
        .map(|i| {
            if i == 17 {
                "x".to_owned()
            } else {
                format!("s{}:", i + 1)
            }
        })
        .collect();
    let chain: Vec<(&str, &str)> = names
        .iter()
        .zip(&texts)
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    assert!(parse_with_shortcuts("s2:", &chain, &CLOCK).is_ok());
    let e = parse_with_shortcuts("s1:", &chain, &CLOCK).unwrap_err();
    assert_eq!(e.word, "s1:");
    assert!(e.message.contains("16"), "{}", e.message);

    // Saved searches that use others twice over: past 16 KB of saved text
    // in one search, refused, and quickly.
    let doubling: Vec<(String, String)> = (0..14)
        .map(|i| {
            let text = if i == 13 {
                "x".repeat(100)
            } else {
                format!("d{}: d{}:", i + 1, i + 1)
            };
            (format!("d{i}"), text)
        })
        .collect();
    let doubling: Vec<(&str, &str)> = doubling
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let started = Instant::now();
    let e = parse_with_shortcuts("d0:", &doubling, &CLOCK).unwrap_err();
    assert!(e.message.contains("16 KB"), "{}", e.message);
    assert!(started.elapsed().as_millis() < 500);

    // A bad value inside a saved search names that word.
    let e = parse_with_shortcuts("bad:", &[("bad", "ok size:lots")], &CLOCK).unwrap_err();
    assert_eq!(e.word, "size:lots");
}

const DAY: i64 = 86_400;
/// 2026-12-02 00:00 UTC.
const MIDNIGHT: i64 = 1_796_169_600;
/// Days 20454, 20513, 20544 since 1970: 2026-01-01, 2026-03-01, 2026-04-01.
const JANUARY_2026: i64 = 20_454 * DAY;
const MARCH_2026: i64 = 20_513 * DAY;
const APRIL_2026: i64 = 20_544 * DAY;
/// 2017-12-02 to 2026-12-02: two leap days (2020, 2024).
const NINE_YEARS: i64 = (9 * 365 + 2) * DAY;

#[test]
fn the_docs_list_every_filter() {
    let doc = include_str!("../docs/search.md");
    let listed: BTreeSet<&str> = doc
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split_once(":`").map(|(k, _)| k))
        .collect();
    let table: BTreeSet<&str> = FILTERS.iter().map(|f| f.keyword).collect();
    assert_eq!(listed, table);
    // Each extension group's line lists exactly its extensions, in order.
    for f in FILTERS {
        let Some(list) = f.extensions() else {
            continue;
        };
        let start = format!("| `{}:` | files with extension ", f.keyword);
        let line = doc
            .lines()
            .find_map(|l| l.strip_prefix(start.as_str()))
            .unwrap_or_else(|| panic!("no group line for {}", f.keyword));
        let (listed, _) = line.split_once(" |").unwrap();
        assert_eq!(listed, list.join(", "), "{}", f.keyword);
    }
}

#[test]
fn sorting_and_windows_are_passed_on() {
    let entries = synthetic_entries(5_000, 3);
    let index = build(&entries);
    let q = parse("ext:pdf", &CLOCK).unwrap();
    let r = search(
        &index,
        &q,
        &Options {
            sort: SortKey::Size,
            descending: true,
            start: 5,
            end: 25,
            volumes: Some(vec![V]),
        },
    );
    assert_eq!(r.rows.len(), 20);
    assert!(r.rows.windows(2).all(|w| w[0].size >= w[1].size));
    let none = search(
        &index,
        &q,
        &Options {
            volumes: Some(vec![VolumeId(9)]),
            ..Options::default()
        },
    );
    assert_eq!(none.total, 0);
}

#[test]
fn bad_text_gives_messages_never_a_panic() {
    let bad = ["size:abc", "dm:2026-13", "regex:(", "ext:", "in:", "case:"];
    for b in bad {
        let e = parse(b, &CLOCK).unwrap_err();
        assert_eq!(e.word, b);
        assert!(!e.message.is_empty());
    }
    // Made-up text of every length up to the 4 KB message limit, one in
    // eight the full 4 KB: any answer but a panic, from parse and from a
    // search of what it read.
    let pieces = [
        "a", "\"", "|", "!", "*", "?", ":", "size:", "dm:", "ext:", "in:", "regex:", "case:",
        "file:", "..", ">", "<", "=", " ", "\\", "/", "\u{10D}", "(", "[", "{", "1", "mb", "path:",
        "parent:", "attrib:", "audio:", "days", "march", "mon", "hs", "years", "C:", "!folder:",
    ];
    // Words each valid on their own, joined by spaces, so many texts read
    // and get searched.
    let valid = [
        "a",
        "|",
        "!b",
        "*.pdf",
        "n?t",
        "\"x y\"",
        "C:/a",
        "\u{10D}",
        "path:a",
        "path:*a*",
        "attrib:hs",
        "!attrib:d",
        "audio:",
        "photo:x",
        if cfg!(windows) { "in:C:" } else { "in:/" },
        if cfg!(windows) { "in:C:/a" } else { "in:/a" },
        if cfg!(windows) {
            "parent:C:"
        } else {
            "parent:/"
        },
        "\"\"",
        "!\"in:x\"",
        "!folder:a",
        "dm:7days",
        "dm:<mon",
        "dc:march..today",
        "size:>1mb",
        "case:A",
        "regex:^a",
        "ext:pdf;txt",
        "file:",
    ];
    let index = build(&entries(1_000, 5));
    let mut seed = 99u64;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed >> 33
    };
    let (mut full, mut searched, mut full_searched) = (0, 0, 0);
    for i in 0..3_000 {
        let target = if i % 8 == 0 {
            4096
        } else {
            1 + next() as usize % 4096
        };
        // Pieces and valid words take turns, for full and shorter lengths
        // alike.
        let from_valid = (i / 8 + i) % 2 == 1;
        let mut text = String::new();
        while text.len() < target {
            if from_valid {
                text.push_str(valid[next() as usize % valid.len()]);
                text.push(' ');
            } else {
                text.push_str(pieces[next() as usize % pieces.len()]);
            }
        }
        if from_valid {
            // Cut after the last whole word, then pad with spaces.
            let end = target.min(text.len() - 1);
            let cut = text.as_bytes()[..=end]
                .iter()
                .rposition(|&b| b == b' ')
                .unwrap_or(0);
            text.truncate(cut);
            while text.len() < target {
                text.push(' ');
            }
        } else {
            while text.len() > target {
                text.pop();
            }
            // Cutting a letter of two bytes can leave one byte short.
            while text.len() < target {
                text.push('a');
            }
        }
        assert_eq!(text.len(), target);
        if text.len() == 4096 {
            full += 1;
        }
        if let Ok(q) = parse(&text, &CLOCK) {
            let _ = search(&index, &q, &Options::default());
            searched += 1;
            if text.len() == 4096 {
                full_searched += 1;
            }
        }
    }
    assert!(full >= 375, "{full} texts of 4 KB");
    assert!(searched >= 1_000, "{searched} texts searched");
    assert!(
        full_searched >= 150,
        "{full_searched} texts of 4 KB searched"
    );
}

/// Time per keystroke at 1 million made-up entries. Run in a release
/// build: `cargo test --release --test query_engine -- --ignored --nocapture`.
#[test]
#[ignore]
fn measure_1m() {
    let entries = synthetic_entries(1_000_000, 11);
    let index = build(&entries);
    let top = entries
        .iter()
        .find(|e| e.is_dir && e.parent == 0)
        .expect("a top folder")
        .name
        .clone();
    let queries = [
        "tax".to_owned(),
        "tax plan notes".to_owned(),
        "tax | plan".to_owned(),
        "*.pdf".to_owned(),
        "notes_????.txt".to_owned(),
        r"regex:^tax_\d+\.pdf$".to_owned(),
        "ext:pdf;jpg size:>10mb".to_owned(),
        "dm:2021 folder:".to_owned(),
        format!("{top}/"),
        format!("in:\"{}\"", join(&root(), &top)),
        "case:TAX".to_owned(),
        "photo:".to_owned(),
        "doc: tax".to_owned(),
        "dm:7days".to_owned(),
        "dm:march".to_owned(),
        "attrib:h".to_owned(),
        "path:tax".to_owned(),
        format!("parent:\"{}\"", join(&root(), &top)),
    ];
    for text in &queries {
        let mut times = Vec::new();
        let mut total = 0;
        for _ in 0..7 {
            let t = Instant::now();
            let q = parse(text, &CLOCK).unwrap();
            total = search(&index, &q, &Options::default()).total;
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!("{text:<40} {total:>8} matches  median {:>7.1} ms", times[3]);
    }
}

/// Every match of `text`, with the files at `by_text` found by their text.
fn found_by_text(index: &Index, text: &str, by_text: &[String]) -> BTreeSet<(String, String)> {
    let q = parse(text, &CLOCK).unwrap_or_else(|e| panic!("{text}: {e}"));
    let text_found = TextFound::new(by_text.iter().cloned());
    let r = search_with(
        index,
        &q,
        &Options {
            end: 100_000,
            ..Options::default()
        },
        Some(&text_found),
    );
    assert_eq!(r.total as usize, r.rows.len(), "{text}");
    r.rows.into_iter().map(|r| (r.folder, r.name)).collect()
}

#[test]
fn a_file_found_by_its_text_joins_the_files_found_by_name() {
    let entry = |key: u64, parent: u64, name: &str, is_dir: bool| NewEntry {
        key,
        parent,
        name: name.into(),
        size: 3 * MB,
        modified: 0,
        created: 0,
        is_dir,
        hidden: false,
        system: false,
    };
    let entries = [
        entry(1, 0, "docs", true),
        entry(2, 1, "invoice-2048.txt", false),
        entry(3, 1, "scan.pdf", false),
        entry(4, 1, "photo.png", false),
        entry(5, 0, "other", true),
        entry(6, 5, "scan.pdf", false),
        entry(7, 5, "draft-invoice.pdf", false),
    ];
    let index = build(&entries);
    let docs = join(&root(), "docs");
    let other = join(&root(), "other");
    let at = |folder: &str, name: &str| (folder.to_owned(), name.to_owned());
    let set = |rows: &[(String, String)]| rows.iter().cloned().collect::<BTreeSet<_>>();
    // The text of docs\scan.pdf and docs\photo.png holds the word.
    let by_text = [join(&docs, "scan.pdf"), join(&docs, "photo.png")];

    // Found by name or by text, each once; the other scan.pdf is not.
    assert_eq!(
        found_by_text(&index, "invoice", &by_text),
        set(&[
            at(&docs, "invoice-2048.txt"),
            at(&docs, "scan.pdf"),
            at(&docs, "photo.png"),
            at(&other, "draft-invoice.pdf"),
        ])
    );
    // Filters limit both kinds.
    assert_eq!(
        found_by_text(&index, "invoice ext:pdf", &by_text),
        set(&[at(&docs, "scan.pdf"), at(&other, "draft-invoice.pdf")])
    );
    assert_eq!(
        found_by_text(&index, "invoice *.png", &by_text),
        set(&[at(&docs, "photo.png")])
    );
    assert_eq!(
        found_by_text(&index, &format!("invoice in:\"{other}\""), &by_text),
        set(&[at(&other, "draft-invoice.pdf")])
    );
    assert_eq!(
        found_by_text(
            &index,
            &format!("invoice parent:\"{docs}\" ext:png"),
            &by_text
        ),
        set(&[at(&docs, "photo.png")])
    );
    assert!(found_by_text(&index, "invoice size:<1mb", &by_text).is_empty());
    // Sorted and counted as one list.
    let q = parse("invoice", &CLOCK).unwrap();
    let text_found = TextFound::new(by_text.iter().cloned());
    let r = search_with(&index, &q, &Options::default(), Some(&text_found));
    let names: Vec<&str> = r.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(r.total, 4);
    assert_eq!(
        names,
        [
            "draft-invoice.pdf",
            "invoice-2048.txt",
            "photo.png",
            "scan.pdf"
        ]
    );
    // Nothing found by text: the search is the plain one.
    assert_eq!(
        found_by_text(&index, "invoice", &[]),
        found(&index, "invoice")
    );
}

#[test]
fn a_search_that_nothing_passes_finds_no_file_by_its_text_either() {
    let entries = [NewEntry {
        key: 1,
        parent: 0,
        name: "scan.pdf".into(),
        size: 3 * MB,
        modified: 0,
        created: 0,
        is_dir: false,
        hidden: false,
        system: false,
    }];
    let index = build(&entries);
    let text_found = TextFound::new([join(&root(), "scan.pdf")]);
    let options = Options {
        end: 100,
        ..Options::default()
    };
    let mut q = parse("invoice", &CLOCK).unwrap();
    assert_eq!(
        search_with(&index, &q, &options, Some(&text_found)).total,
        1
    );
    q.require_nothing();
    assert_eq!(
        search_with(&index, &q, &options, Some(&text_found)).total,
        0
    );
}

#[test]
fn ocr_finds_files_by_their_text_only() {
    let entry = |key: u64, parent: u64, name: &str, is_dir: bool| NewEntry {
        key,
        parent,
        name: name.into(),
        size: MB,
        modified: 0,
        created: 0,
        is_dir,
        hidden: false,
        system: false,
    };
    let entries = [
        entry(1, 0, "docs", true),
        entry(2, 1, "invoice.txt", false),
        entry(3, 1, "scan.pdf", false),
        entry(4, 1, "invoice.png", false),
        entry(5, 0, "other", true),
        entry(6, 5, "scan.pdf", false),
        entry(7, 5, "invoice.pdf", true),
    ];
    let index = build(&entries);
    let docs = join(&root(), "docs");
    let saved = [("bills", "ocrtext:invoice"), ("old", "ocrtext:draft")];
    // The names found, with the files at `sets` holding what is asked.
    let names = |text: &str, also: &[&str], sets: &[&[&str]]| {
        let q = parse_with_shortcuts(text, &saved, &CLOCK).unwrap();
        let at = |names: &[&str]| -> Vec<String> { names.iter().map(|n| join(&docs, n)).collect() };
        let found = TextFound::new(at(also)).with_sets(sets.iter().map(|s| at(s)));
        let r = search_with(&index, &q, &Options::default(), Some(&found));
        assert_eq!(r.total as usize, r.rows.len(), "{text}");
        r.rows.into_iter().map(|r| r.name).collect::<Vec<_>>()
    };
    let scan: &[&str] = &["scan.pdf"];
    // By text only: neither a name with the word nor the other scan.pdf.
    assert_eq!(names("ocrtext:invoice", &[], &[scan]), ["scan.pdf"]);
    assert_eq!(names("ocrtext:invoice 2048", &[], &[scan]), ["scan.pdf"]);
    assert_eq!(names("bills:", &[], &[scan]), ["scan.pdf"]);
    assert!(names("ocrtext:invoice", &[], &[&[]]).is_empty());
    // Other filters limit it.
    let both: &[&str] = &["scan.pdf", "invoice.png"];
    assert_eq!(
        names("ocrtext:invoice ext:png", &[], &[both]),
        ["invoice.png"]
    );
    assert_eq!(names("ocrtext: file:scan", &[], &[both]), ["scan.pdf"]);
    assert_eq!(
        names("ocrtext:invoice|ext:txt", &[], &[scan]),
        ["invoice.txt", "scan.pdf"]
    );
    // Negated: left out, whether found by name or by text.
    let draft: &[&str] = &["invoice.png"];
    for text in ["invoice !ocrtext:draft", "invoice !old:"] {
        assert_eq!(
            names(text, both, &[draft]),
            ["invoice.pdf", "invoice.txt", "scan.pdf"],
            "{text}"
        );
    }
    // A file without text does not hold it either.
    for text in [
        "ocrtext:invoice|ext:txt !ocrtext:draft",
        "ocrtext:invoice|ext:txt !draft",
    ] {
        assert_eq!(
            names(text, &[], &[both, draft]),
            ["invoice.txt", "scan.pdf"],
            "{text}"
        );
    }
    // Found by name first, then by text only, each in the order asked for.
    let named = names("invoice", &["docs", "scan.pdf"], &[]);
    assert_eq!(
        named,
        ["invoice.pdf", "invoice.png", "invoice.txt", "scan.pdf"]
    );
    // Not looked up: nothing is found, whatever is asked.
    for text in ["ocrtext:invoice", "invoice !ocrtext:draft", "ocrtext:"] {
        assert!(names(text, both, &[]).is_empty(), "{text}");
        assert!(found_with(&index, text, &saved).is_empty(), "{text}");
    }
}

#[test]
fn files_found_by_name_come_before_those_found_by_their_text() {
    let entry = |key, name: &str| NewEntry {
        key,
        parent: 1,
        name: name.into(),
        size: key,
        modified: 0,
        created: 0,
        is_dir: key == 1,
        hidden: false,
        system: false,
    };
    let mut entries = vec![entry(1, "docs")];
    entries[0].parent = 0;
    for n in 0..100 {
        let name = if n % 3 == 0 { "tax" } else { "a" };
        entries.push(entry(n + 2, &format!("{name} {n:03}.txt")));
    }
    let index = build(&entries);
    let docs = join(&root(), "docs");
    // Every second file has the word inside.
    let inside = (0..100).filter(|n| n % 2 == 0).map(|n| {
        let name = if n % 3 == 0 { "tax" } else { "a" };
        join(&docs, &format!("{name} {n:03}.txt"))
    });
    let found = TextFound::new(inside);
    let q = parse("tax", &CLOCK).unwrap();
    for (sort, descending) in [
        (SortKey::Name, false),
        (SortKey::Name, true),
        (SortKey::Size, true),
        (SortKey::Created, false),
    ] {
        let rows = |start, end| {
            let options = Options {
                sort,
                descending,
                start,
                end,
                volumes: None,
            };
            let r = search_with(&index, &q, &options, Some(&found));
            assert_eq!(r.total, 34 + 33);
            r.rows.into_iter().map(|r| r.name).collect::<Vec<_>>()
        };
        let all = rows(0, 100);
        assert_eq!(all.len(), 67);
        let (names, text) = all.split_at(34);
        assert!(names.iter().all(|n| n.starts_with("tax")));
        assert!(text.iter().all(|n| n.starts_with('a')));
        let number = |n: &String| n[n.len() - 7..n.len() - 4].parse::<i32>().unwrap();
        for part in [names, text] {
            assert!(part.is_sorted_by_key(|n| if descending { -number(n) } else { number(n) }));
        }
        // In parts, also across the border, the rows are the same.
        for (start, end) in [(0, 10), (30, 40), (34, 60), (60, 100), (67, 70)] {
            let part = &all[start.min(67)..end.min(67)];
            assert_eq!(rows(start as u32, end as u32), part, "{start} to {end}");
        }
    }
}

#[test]
fn a_keyword_in_any_alphabet_stands_for_its_saved_search() {
    let entries = entries(5_000, 7);
    let index = build(&entries);
    let saved = [("reçus", "ext:pdf"), ("музика", "audio:")];
    let pdf = found(&index, "ext:pdf");
    assert!(!pdf.is_empty());
    assert_eq!(found_with(&index, "reçus:", &saved), pdf);
    assert_eq!(found_with(&index, "REÇUS:", &saved), pdf);
    assert_eq!(
        found_with(&index, "reçus:tax", &saved),
        found(&index, "ext:pdf tax")
    );
    assert_eq!(
        found_with(&index, "!Музика:", &saved),
        found(&index, "!audio:")
    );
    // Another word, not the keyword without its accent.
    assert!(found_with(&index, "recus:", &saved).is_empty());
    let looped = parse_with_shortcuts("š:", &[("š", "Š: x")], &CLOCK);
    assert!(looped.unwrap_err().message.contains("leads back"));
}

/// The way Help tells for a folder of which part of the name is known.
#[test]
fn photos_in_a_folder_known_by_part_of_its_name() {
    let entry = |key, parent, name: &str, is_dir| NewEntry {
        key,
        parent,
        name: name.into(),
        is_dir,
        ..synthetic_entries(1, 1).remove(0)
    };
    let index = build(&[
        entry(1, 0, "Summer Holiday 2025", true),
        entry(2, 1, "beach.jpg", false),
        entry(3, 1, "Day 2", true),
        entry(4, 3, "boat.JPG", false),
        entry(5, 1, "notes.txt", false),
        entry(6, 0, "Other", true),
        entry(7, 6, "holiday.jpg", false),
    ]);
    let names =
        |text: &str| -> Vec<String> { found(&index, text).into_iter().map(|(_, n)| n).collect() };
    let mut path = names("photo: path:holi");
    path.sort();
    assert_eq!(path, ["beach.jpg", "boat.JPG", "holiday.jpg"]);
    let mut folder = names(&format!("photo: *holi*{SEP}*"));
    folder.sort();
    assert_eq!(folder, ["beach.jpg", "boat.JPG"]);
    // Several words of it: together, in any order, and in this order.
    assert_eq!(names(r#"photo: path:"summer hol""#).len(), 2);
    assert_eq!(names("photo: path:holi path:summ").len(), 2);
    assert_eq!(names("photo: path:holi path:day path:boat"), ["boat.JPG"]);
    assert_eq!(names(&format!("photo: *summ*holi*{SEP}*")).len(), 2);
    assert!(names(&format!("photo: *holi*summ*{SEP}*")).is_empty());
    // Without `path:` a word is looked for in the name.
    assert!(names("photo: path:summer holi").is_empty());
}

/// The file types each group has to hold: those of the media type list that
/// comes with Python (`mimetypes`), without the ones long out of use, and
/// the ones the filters were made for. A type is in one group only.
const TYPES: [(&str, &str); 6] = [
    (
        "audio",
        "aac aif aiff ape flac m4a m4b mid midi mka mp2 mp3 ogg opus wav wma wv",
    ),
    (
        "video",
        "3g2 3gp avi flv m2ts m4v mkv mov mp4 mpe mpeg mpg mts ogv qt ts vob webm wmv",
    ),
    (
        "photo",
        "bmp gif heic heif ico jfif jpe jpeg jpg jxl png psd svg tif tiff webp",
    ),
    (
        "doc",
        "csv doc docm docx dot epub markdown md odp ods odt pdf pps ppt pptm pptx rtf txt xls xlsm \
         xlsx",
    ),
    (
        "zip",
        "7z bz2 cab gz iso rar tar tbz2 tgz txz xz zip zipx zst",
    ),
    (
        "exe",
        "appimage bat cmd com deb exe msi msix ps1 rpm run sh vbs",
    ),
];

#[test]
fn every_type_filter_has_the_types_of_its_kind() {
    let list = |group: &str| {
        let f = FILTERS.iter().find(|f| f.keyword == group).unwrap();
        f.extensions().unwrap()
    };
    let groups: Vec<&str> = TYPES.iter().map(|(g, _)| *g).collect();
    for f in FILTERS.iter().filter(|f| f.extensions().is_some()) {
        assert!(groups.contains(&f.keyword), "{}: is not checked", f.keyword);
    }
    let mut missing = Vec::new();
    for (group, types) in TYPES {
        for t in types
            .split_whitespace()
            .filter(|t| !list(group).contains(t))
        {
            missing.push(format!("{group}: {t}"));
        }
    }
    // What CenterSearch reads and previews by its ending.
    for t in core_protocol::images::IMAGE_EXTENSIONS {
        let group = if t == "pdf" { "doc" } else { "photo" };
        if !list(group).contains(&t) {
            missing.push(format!("{group}: {t}"));
        }
    }
    assert!(missing.is_empty(), "missing: {missing:?}");
    // What is played is what `video:` finds.
    assert_eq!(list("video"), core_protocol::videos::VIDEO_EXTENSIONS);
    // And what `audio:` finds, but for files that hold notes and no sound.
    let mut audio = list("audio").to_vec();
    audio.retain(|t| !["mid", "midi"].contains(t));
    assert_eq!(audio, core_protocol::sounds::MUSIC_EXTENSIONS);
    assert!(list("photo").contains(&core_protocol::images::PHOTOSHOP));
    let mut seen = HashMap::new();
    for group in groups {
        for t in list(group) {
            let other = seen.insert(*t, group);
            assert_eq!(other, None, "{t} is in {group}: too");
        }
    }
}

#[test]
fn an_unknown_date_matches_no_date_filter() {
    let index = Index::new();
    let info = VolumeInfo {
        id: V,
        root: root(),
        separator: SEP,
        label: "test".into(),
        root_key: 0,
    };
    index.add_volume(info).unwrap();
    // The start of 1601 is what Windows gives for no date.
    let dates = [0, -11_644_473_600, 1, 1_700_000_000];
    let entries = dates.iter().zip(1..).map(|(&date, key)| {
        Change::Upsert(NewEntry {
            key,
            parent: 0,
            name: format!("{key}.txt"),
            size: 1,
            modified: date,
            created: date,
            is_dir: false,
            hidden: false,
            system: false,
        })
    });
    index.apply(V, entries.collect()).unwrap();
    let total = |text: &str| {
        let q = parse(text, &CLOCK).unwrap();
        search(&index, &q, &Options::default()).total
    };
    for keyword in ["dm", "dc"] {
        assert_eq!(total(&format!("{keyword}:<2026")), 2);
        assert_eq!(total(&format!("{keyword}:1970")), 1);
        assert_eq!(total(&format!("!{keyword}:<2026")), 2);
    }
}

#[test]
fn names_in_any_alphabet_are_found_in_every_way() {
    let mut key = 1;
    let mut list = Vec::new();
    for (name, _) in ALPHABETS {
        // A folder of that name, and in it a file of that name.
        let entry = |key, parent, is_dir| NewEntry {
            key,
            parent,
            name: (*name).into(),
            size: 1,
            modified: 1,
            created: 1,
            is_dir,
            hidden: false,
            system: false,
        };
        list.push(entry(key, 0, true));
        list.push(entry(key + 1, key, false));
        key += 2;
    }
    let index = build(&list);
    let file = std::env::temp_dir().join(format!("cs-alphabets-{}", std::process::id()));
    index.save(&file).unwrap();
    let loaded = Index::load(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    loaded.check_orders();
    let apart = |s: &str| s.replace('ç', "c\u{327}");
    for index in [&index, &loaded] {
        for (name, part) in ALPHABETS {
            let folder = format!("{}{name}", root());
            let one: BTreeSet<_> = [(folder.clone(), (*name).to_owned())].into();
            let whole = String::from_utf8(index_store::fold::fold(name)).unwrap();
            let stem = whole.strip_suffix(".txt").unwrap();
            for text in [
                format!("file:{part}"),
                format!("file:\"{part}\""),
                format!("file: {}", part.to_uppercase()),
                format!("file: {}", apart(part)),
                format!("file: *{part}*"),
                format!("file: \"{stem}\" ext:txt"),
                format!("file: path:{part}"),
                format!("file: regex:{part}"),
                format!("in:\"{folder}\""),
                format!("in:\"{}{whole}\"", root()),
                format!("parent:\"{folder}\""),
                format!("parent:\"{}{whole}\"", root()),
                format!("file: case:\"{name}\""),
                format!("file: case:\"{}\"", index_store::fold::composed(name)),
            ] {
                assert_eq!(found(index, &text), one, "{text}");
            }
        }
        assert!(found(index, "recu").is_empty(), "accents count in names");
        // `?` is one letter, with its accent.
        assert_eq!(found(index, "file: *re?u.txt").len(), 1);
        assert!(found(index, "file: *re??u.txt").is_empty());
    }
}

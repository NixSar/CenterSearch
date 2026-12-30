//! What the real OCR plugin is taken through, as the search window would:
//! enabling it, reading the OCR test files, and searching their text.
//! `ocr_real.rs` runs it against a service it starts, `installed-check`
//! against the installed one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, Role};
use core_protocol::images::{Password, Protection, WorkKind};
use core_protocol::message::{
    PluginStatus, Query, ResultRow, Results, RowRange, ServiceReply, Setting, SettingValue, Sort,
    SortKey, Source, Status, TrayRequest,
};

pub const PLUGIN: &str = "ocr";
pub const PASSWORD: &str = "correct horse battery staple";
/// The line every "invoice" test file holds.
pub const INVOICE: &str = "Invoice number 2048 of 17 March 2025";
/// The files that hold it, below the test files' folder.
pub const INVOICES: [&str; 4] = ["text-0.png", "both.pdf", "scans.pdf", "text.pdf"];

const ANSWER: Duration = Duration::from_secs(60);

/// Rows of a search: each one's name and, for a file found by its text,
/// the matching line with the matched parts in `[ ]`.
pub type Rows = Vec<(String, Option<String>)>;

/// The test program as the search window.
pub struct Client {
    link: Framed<ServiceReply>,
    next: u64,
}

impl Client {
    pub fn connect(channel: &str) -> Self {
        let mut hello: Framed<HelloReply> =
            Framed::new(channel::connect(channel).expect("the service's channel"));
        hello.send(&Hello::new(Role::Tray, "tray app")).unwrap();
        match hello.wait(ANSWER) {
            Ok(HelloReply::Accepted) => {}
            other => panic!("the service did not take the connection: {other:?}"),
        }
        Self {
            link: hello.switch().unwrap(),
            next: 0,
        }
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn answer(&mut self) -> ServiceReply {
        loop {
            match self.link.wait(ANSWER).expect("an answer") {
                ServiceReply::Notice(_) => {}
                reply => return reply,
            }
        }
    }

    pub fn status(&mut self) -> Status {
        let id = self.id();
        self.link.send(&TrayRequest::Status { id }).unwrap();
        match self.answer() {
            ServiceReply::Status(s) if s.id == id => s,
            other => panic!("not a status: {other:?}"),
        }
    }

    pub fn command(&mut self, make: impl FnOnce(u64) -> TrayRequest) -> Result<(), String> {
        let id = self.id();
        self.link.send(&make(id)).unwrap();
        match self.answer() {
            ServiceReply::Done { id: d } if d == id => Ok(()),
            ServiceReply::Refused { id: d, message } if d == id => Err(message),
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    pub fn plugin(&mut self) -> PluginStatus {
        self.status()
            .plugins
            .into_iter()
            .find(|p| p.folder == PLUGIN)
            .expect("the OCR plugin is listed")
    }

    fn by_name(&mut self, text: &str) -> Query {
        Query {
            id: self.id(),
            text: text.into(),
            filters: Vec::new(),
            shortcuts: Vec::new(),
            sort: Sort {
                key: SortKey::Name,
                descending: false,
            },
            rows: RowRange { start: 0, end: 200 },
            include_offline: false,
        }
    }

    /// The rows the paired machines give, each with its machine.
    pub fn search_peers(&mut self, text: &str) -> Vec<(String, ResultRow)> {
        let query = self.by_name(text);
        let id = query.id;
        self.link.send(&TrayRequest::AskPeers(query)).unwrap();
        let mut found = Vec::new();
        loop {
            match self.answer() {
                ServiceReply::SourceDone { .. } => {}
                ServiceReply::Results(Results {
                    query,
                    source: Source::Peer { machine },
                    rows,
                    ..
                }) if query == id => {
                    found.extend(rows.into_iter().map(|r| (machine.clone(), r)));
                }
                ServiceReply::AllDone { query } if query == id => return found,
                other => panic!("unexpected answer to {text}: {other:?}"),
            }
        }
    }

    /// A search by name order: this computer's rows, and those its search
    /// plugins gave.
    pub fn search(&mut self, text: &str) -> (Rows, Rows) {
        let query = self.by_name(text);
        let id = query.id;
        self.link.send(&TrayRequest::Query(query)).unwrap();
        let (mut own, mut theirs) = (Vec::new(), Vec::new());
        loop {
            match self.answer() {
                ServiceReply::SourceDone { .. } => {}
                ServiceReply::Results(r) if r.query == id => {
                    let rows = match r.source {
                        // The answer with the files found by their text
                        // takes the place of the names.
                        Source::Local => {
                            own.clear();
                            &mut own
                        }
                        _ => &mut theirs,
                    };
                    for row in r.rows {
                        let line = row.line.map(|line| {
                            let mut shown = String::new();
                            let mut at = 0;
                            for (start, end) in line.bold {
                                let (start, end) = (start as usize, end as usize);
                                shown.push_str(&line.text[at..start]);
                                shown.push('[');
                                shown.push_str(&line.text[start..end]);
                                shown.push(']');
                                at = end;
                            }
                            shown.push_str(&line.text[at..]);
                            shown
                        });
                        rows.push((row.name, line));
                    }
                }
                ServiceReply::AllDone { query } if query == id => return (own, theirs),
                other => panic!("unexpected answer to {text}: {other:?}"),
            }
        }
    }
}

/// Enables the OCR plugin and waits until all `count` files are read; what
/// the plugin says it did. The plugin is not enabled before a password
/// protects what it keeps. Without a GPU it reads on the CPU by itself.
pub fn read_all(client: &mut Client, count: usize, limit: Duration) -> String {
    let found = client.plugin();
    assert_eq!(
        (found.name.as_str(), found.on, found.reason.as_str()),
        ("OCR", false, ""),
        "{found:?}"
    );
    let on = |client: &mut Client| {
        client.command(|id| TrayRequest::SetPluginOn {
            id,
            plugin: PLUGIN.into(),
            on: true,
        })
    };
    let refused = on(client).expect_err("enabled without a password or key file");
    assert!(refused.contains("encryption"), "{refused}");
    println!("without a password: {refused}");
    client
        .command(|id| TrayRequest::SetImageProtection {
            id,
            kind: Protection::Password,
            password: Password(PASSWORD.into()),
            key_file: String::new(),
            old_password: Password::default(),
        })
        .unwrap();
    on(client).unwrap();

    let start = Instant::now();
    let mut said = String::new();
    loop {
        let now = client.status();
        let plugin = now
            .plugins
            .iter()
            .find(|p| p.folder == PLUGIN)
            .expect("the OCR plugin is listed")
            .clone();
        let line = if plugin.on {
            plugin.activity.clone()
        } else {
            format!("Disabled: {}", plugin.reason)
        };
        if line != said {
            println!("{:>6.1} s  {line}", start.elapsed().as_secs_f32());
            said = line;
        }
        assert!(plugin.on, "disabled: {}", plugin.reason);
        let work = now.images.work.iter().find(|w| w.task == WorkKind::Ocr);
        if let Some(w) = work
            && w.waiting == 0
            && w.done + w.failed + w.skipped >= count as u64
        {
            assert_eq!(
                (w.done, w.failed, w.skipped),
                (count as u64, 0, 0),
                "{:?}",
                now.images
            );
            return plugin.activity;
        }
        assert!(start.elapsed() < limit, "still reading: {:?}", now.images);
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Writes `accents.pdf` among the test files: a page that holds the text
/// "reçu no. 77 of June 2025" with the cedilla as a character of its own after the "c".
pub fn write_accents_pdf(files: &Path) {
    let text = "BT /F1 24 Tf 72 700 Td <7265630175206E6F2E203737206F66204A756E652032303235> Tj ET";
    let unicode = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
        /CMapName /T def /CMapType 2 def \
        1 begincodespacerange <00> <FF> endcodespacerange \
        1 beginbfchar <01> <0327> endbfchar \
        1 beginbfrange <20> <7E> <0020> endbfrange \
        endcmap end end";
    let stream = |s: &str| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len());
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        stream(text),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R \
         /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [1 /cedilla] >> >>"
            .to_owned(),
        stream(unicode),
    ];
    let mut pdf = "%PDF-1.4\n".to_owned();
    let mut places = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        places.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let table = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for place in places {
        pdf.push_str(&format!("{place:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
        objects.len() + 1
    ));
    std::fs::write(files.join("accents.pdf"), pdf).unwrap();
}

/// The plugin that reads documents.
pub const DOCUMENTS: &str = "documents";

/// Writes documents beside the folder of test files, which holds none, and
/// gives their folder. They are read once they were not changed for a minute.
pub fn write_documents(files: &Path) -> PathBuf {
    let folder = files.with_file_name("documents-check");
    std::fs::create_dir_all(&folder).unwrap();
    write_accents_pdf(&folder);
    let rtf = r"{\rtf1\ansi\ansicpg1250 The quarterly\par budget of \b ti\b0 mber\par}";
    let page = "<title>Timber</title><script>secret</script><p>Prices of tim<b>ber</b> &amp; stone";
    for (name, text) in [
        ("budget.rtf", rtf),
        ("prices.html", page),
        ("timber.txt", "nothing about wood"),
        ("saw.log", "the timber saw stopped"),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
    folder
}

/// Enables the Documents plugin, waits until the files of
/// [`write_documents`], all it has to read, are read and searches their text.
pub fn documents(client: &mut Client, folder: &Path, limit: Duration) {
    client
        .command(|id| TrayRequest::SetPluginSetting {
            id,
            plugin: DOCUMENTS.into(),
            setting: Setting {
                key: "endings".into(),
                value: SettingValue::Text("log".into()),
            },
        })
        .unwrap();
    client
        .command(|id| TrayRequest::SetPluginOn {
            id,
            plugin: DOCUMENTS.into(),
            on: true,
        })
        .unwrap();
    let start = Instant::now();
    let mut said = String::new();
    loop {
        let now = client.status();
        let plugin = now.plugins.iter().find(|p| p.folder == DOCUMENTS);
        let plugin = plugin.expect("the Documents plugin is listed");
        assert!(plugin.on, "disabled: {}", plugin.reason);
        if plugin.activity != said {
            println!(
                "{:>6.1} s  documents: {}",
                start.elapsed().as_secs_f32(),
                plugin.activity
            );
            said.clone_from(&plugin.activity);
        }
        let work = now.images.work.iter().find(|w| w.task == WorkKind::Text);
        if work.is_some_and(|w| w.done == 5 && w.waiting == 0) {
            break;
        }
        assert!(
            start.elapsed() < limit && work.is_none_or(|w| w.failed == 0),
            "{:?}",
            now.images
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    // By name first, then by text.
    let (rows, _) = client.search("timber");
    println!("timber: {rows:?}");
    let row = |name: &str, line: &str| (name.to_owned(), Some(line.to_owned()));
    let mut own = rows.into_iter().filter(|r| {
        let name = r.0.as_str();
        ["budget.rtf", "prices.html", "saw.log", "timber.txt"].contains(&name)
    });
    assert_eq!(own.next(), Some(("timber.txt".into(), None)));
    assert_eq!(
        own.collect::<Vec<_>>(),
        [
            row("budget.rtf", "budget of [timber]"),
            row("prices.html", "[Timber]"),
            row("saw.log", "the [timber] saw stopped"),
        ]
    );
    assert_eq!(
        names(&client.search("content:timber").0),
        ["budget.rtf", "prices.html", "saw.log"]
    );
    assert!(client.search("ocrtext:timber").0.is_empty());
    assert!(client.search("content:secret ext:html").0.is_empty());
    // The PDF is not among the files OCR reads.
    let inside = format!("content:\"no. 77 of June\" in:\"{}\"", folder.display());
    assert_eq!(names(&client.search(&inside).0), ["accents.pdf"]);
}

fn names(rows: &Rows) -> Vec<&str> {
    rows.iter().map(|r| r.0.as_str()).collect()
}

/// The rows of the four invoice files, each with its line.
fn invoices(rows: &Rows) -> Vec<(&str, &str)> {
    rows.iter()
        .filter(|r| INVOICES.contains(&r.0.as_str()))
        .filter_map(|r| Some((r.0.as_str(), r.1.as_deref()?)))
        .collect()
}

/// The searches of the text the OCR test files hold, on this computer's
/// rows: plain words, a phrase, a filter, `case:`, and a locked store.
pub fn searches(client: &mut Client) {
    // Plain words, in any case: each file with its line, the words marked.
    let (rows, _) = client.search("invoice NUMBER 2048");
    println!("invoice NUMBER 2048: {rows:?}");
    let found = invoices(&rows);
    assert_eq!(found.len(), INVOICES.len(), "{rows:?}");
    for (name, line) in &found {
        for word in ["[Invoice]", "[number]", "[2048]"] {
            assert!(line.contains(word), "{name}: {line}");
        }
    }
    // A phrase in quotes.
    let (rows, _) = client.search("\"Invoice number 2048\"");
    let found = invoices(&rows);
    assert_eq!(found.len(), INVOICES.len(), "{rows:?}");
    for (name, line) in &found {
        assert!(line.contains("[Invoice number 2048]"), "{name}: {line}");
    }
    assert!(invoices(&client.search("\"number Invoice 2048\"").0).is_empty());
    // A filter limits files found by their text.
    let (rows, _) = client.search("\"Invoice number 2048\" ext:pdf");
    println!("with ext:pdf: {:?}", names(&rows));
    assert_eq!(names(&rows), ["both.pdf", "scans.pdf", "text.pdf"]);
    // case: upper and lower case count.
    assert_eq!(
        invoices(&client.search("case:\"Invoice number 2048\"").0).len(),
        INVOICES.len()
    );
    assert!(invoices(&client.search("case:\"invoice number 2048\"").0).is_empty());
    // An accent the PDF holds as a character of its own.
    for term in ["recu 77", "\"reçu no. 77\"", "case:\"reçu no. 77\""] {
        let (rows, _) = client.search(term);
        println!("{term}: {rows:?}");
        let line = rows
            .iter()
            .find(|r| r.0 == "accents.pdf")
            .and_then(|r| r.1.as_deref());
        let marked = if term.starts_with("recu") {
            "[reçu] no. [77] of June 2025"
        } else {
            "[reçu no. 77] of June 2025"
        };
        assert_eq!(line, Some(marked), "{term}");
    }
    // By name as before, in the same list.
    let (rows, _) = client.search("text-0");
    assert_eq!(rows, [("text-0.png".to_owned(), None)]);

    // Locked: nothing is found by text; unlocked: again.
    client.command(|id| TrayRequest::LockImages { id }).unwrap();
    assert!(client.search("invoice number 2048").0.is_empty());
    client
        .command(|id| TrayRequest::UnlockImages {
            id,
            password: Password(PASSWORD.into()),
        })
        .unwrap();
    let (rows, _) = client.search("invoice number 2048");
    assert_eq!(invoices(&rows).len(), INVOICES.len(), "{rows:?}");
    println!("searches: passed");
}

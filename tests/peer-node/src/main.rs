//! Another machine for the tests. Announces itself on the network under
//! `--name` and answers the machines paired with it with those of its
//! five made-up rows whose names hold the search text. Its key and paired
//! machines are kept in the folder `peer-node-data` beside the program.
//! `--code` makes it show that pairing code, for three attempts. Runs until
//! it is ended. `--computers` makes it that many machines, named `NAME-1`
//! and so on, each with a folder and a port of its own, whose files differ
//! in size and date.

use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use core_protocol::message::{PeerReply, PeerRequest, ResultRow, RowOpen, Timestamp};
use net_peer::{Config, Node};

/// Not the service's port: both run on one test machine.
const PORT: u16 = 47471;

/// How long the code given with `--code` shows: long enough for a check
/// on screen.
const CODE_TIME: Duration = Duration::from_secs(3600);

/// The rows of the machine `number`.
fn rows(text: &str, number: u16) -> Vec<ResultRow> {
    let text = text.to_lowercase();
    let number = u64::from(number);
    (1..=5)
        .map(|i| (i, format!("peer-node-file-{i}.txt")))
        .filter(|(_, name)| name.contains(&text))
        .map(|(i, name)| ResultRow {
            name,
            folder: "/peer-node".into(),
            size: 1 + number * 1000 * i,
            modified: Timestamp((number * 86_400 * i) as i64),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: RowOpen::Nothing,
            line: None,
        })
        .collect()
}

fn start(name: String, folder: PathBuf, number: u16) -> io::Result<Node> {
    std::fs::create_dir_all(&folder)?;
    Node::start(Config {
        name,
        folder,
        bind: Ipv4Addr::UNSPECIFIED.into(),
        port: PORT + number,
        announce: true,
        idle: net_peer::IDLE,
        check: Some(net_peer::CHECK),
        most: 32,
        answer: Arc::new(move |_, req| {
            let PeerRequest::Search { id, text, .. } = req else {
                return None;
            };
            let rows = rows(text, number);
            Some(PeerReply::Rows {
                id: *id,
                total: rows.len() as u64,
                rows,
                text: false,
                files: false,
            })
        }),
    })
}

fn main() -> std::process::ExitCode {
    let mut name = "peer-node".to_owned();
    let mut code = None;
    let mut computers = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match (a.as_str(), args.next()) {
            ("--name", Some(v)) => name = v,
            ("--code", Some(v)) => code = Some(v),
            ("--computers", Some(v)) if v.parse::<u16>().is_ok_and(|n| (1..=32).contains(&n)) => {
                computers = v.parse().ok();
            }
            _ => {
                eprintln!("usage: peer-node [--name NAME] [--code CODE] [--computers 1 to 32]");
                return 2.into();
            }
        }
    }
    let folder = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name("peer-node-data"),
        Err(e) => {
            eprintln!("peer-node: {e}");
            return 1.into();
        }
    };
    let nodes: io::Result<Vec<Node>> = match computers {
        None => start(name, folder, 0).map(|node| vec![node]),
        Some(computers) => (1..=computers)
            .map(|i| start(format!("{name}-{i}"), folder.join(i.to_string()), i))
            .collect(),
    };
    let nodes = match nodes {
        Ok(nodes) => nodes,
        Err(e) => {
            eprintln!("peer-node: {e}");
            return 1.into();
        }
    };
    for node in &nodes {
        println!("peer-node: {} listens on port {}", node.name(), node.port());
        if let Some(code) = &code {
            let plain = net_peer::plain_code(code).unwrap_or_default();
            if !node.offer_code(&plain, CODE_TIME) {
                eprintln!("peer-node: a code is 8 digits");
                return 2.into();
            }
            println!("peer-node: shows its code for three attempts");
        }
    }
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

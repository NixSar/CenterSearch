//! Another machine for the tests. Announces itself on the network under
//! `--name` and answers the machines paired with it with those of its
//! five made-up rows whose names hold the search text. Its key and paired
//! machines are kept in the folder `peer-node-data` beside the program.
//! `--code` makes it show that pairing code, for three attempts. Runs until
//! it is ended.

use std::net::Ipv4Addr;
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

fn rows(text: &str) -> Vec<ResultRow> {
    let text = text.to_lowercase();
    (1..=5)
        .map(|i| format!("peer-node-file-{i}.txt"))
        .filter(|name| name.contains(&text))
        .map(|name| ResultRow {
            name,
            folder: "/peer-node".into(),
            size: 1,
            modified: Timestamp(0),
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

fn main() -> std::process::ExitCode {
    let mut name = "peer-node".to_owned();
    let mut code = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match (a.as_str(), args.next()) {
            ("--name", Some(v)) => name = v,
            ("--code", Some(v)) => code = Some(v),
            _ => {
                eprintln!("usage: peer-node [--name NAME] [--code CODE]");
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
    let node = std::fs::create_dir_all(&folder).and_then(|()| {
        Node::start(Config {
            name,
            folder,
            bind: Ipv4Addr::UNSPECIFIED.into(),
            port: PORT,
            announce: true,
            idle: net_peer::IDLE,
            answer: Arc::new(|_, req| {
                let PeerRequest::Search { id, text, .. } = req else {
                    return None;
                };
                let rows = rows(text);
                Some(PeerReply::Rows {
                    id: *id,
                    total: rows.len() as u64,
                    rows,
                    text: false,
                })
            }),
        })
    });
    match node {
        Ok(node) => {
            println!("peer-node: {} listens on port {}", node.name(), node.port());
            if let Some(code) = code {
                let plain = net_peer::plain_code(&code).unwrap_or_default();
                if !node.offer_code(&plain, CODE_TIME) {
                    eprintln!("peer-node: a code is 8 digits");
                    return 2.into();
                }
                println!("peer-node: shows its code for three attempts");
            }
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        Err(e) => {
            eprintln!("peer-node: {e}");
            1.into()
        }
    }
}

//! One question to the installed service at a time, for trials with several
//! users and computers. Passwords come on the standard input, never as an
//! argument, and are not shown.
//!
//! ```text
//! index                     both switches: every fixed drive; waits until read
//! folder <path>             one folder; waits until read
//! find <text>               the names found here, then those of paired computers
//! wait <text>               until it is found, at most 90 seconds
//! gone <text>               until it is not found any more
//! documents                 a password, then the Documents plugin on
//! plugins                   what each plugin does, and whether text is locked
//! sources                   every source with its state
//! share <path> <user>       a network folder; the password on the input
//! sign-in <user>            the network source that needs one, the same way
//! remove <path>             the source with this path
//! peers-on                  "Share search with paired computers"
//! peers                     the computers seen, one a line
//! code                      shows a pairing code
//! pair <computer>           pairs with it; the code on the input
//! ```

use std::io::Read;
use std::time::{Duration, Instant};

use centersearch_tests::ocr_flow::{self, Client};
use core_protocol::images::{Password, Protection};
use core_protocol::message::{ShareSignIn, SourceState, TrayRequest};

const READ: Duration = Duration::from_secs(300);
const NOTICED: Duration = Duration::from_secs(90);

/// The whole standard input, a password or a code.
fn input() -> String {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .expect("the standard input");
    text.trim().to_owned()
}

fn sources(client: &mut Client) {
    for s in client.status().sources {
        println!(
            "{} {} {:?} entries {} skipped {}",
            s.root, s.kind, s.state, s.entries, s.skipped
        );
    }
}

/// Waits until no source is being read any more.
fn wait_until_read(client: &mut Client) {
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = client.status().sources;
        let ready = |s: &core_protocol::message::SourceStatus| {
            s.replaces.is_empty()
                // Online and empty: just added, not begun yet.
                && (s.state == SourceState::Online && s.entries > 0
                    || matches!(s.state, SourceState::Offline { .. }))
        };
        if !now.is_empty() && now.iter().all(ready) {
            println!("read after {:.1} s", start.elapsed().as_secs_f32());
            return sources(client);
        }
        if start.elapsed() > READ {
            sources(client);
            panic!("still being read");
        }
    }
}

/// Searches until `there` holds for the answer.
fn until(client: &mut Client, text: &str, there: bool) -> Result<(), String> {
    let start = Instant::now();
    while client.search(text).0.is_empty() == there {
        if start.elapsed() > NOTICED {
            return Err(format!("{text}: not after {} s", NOTICED.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    println!("{text}: after {:.1} s", start.elapsed().as_secs_f32());
    Ok(())
}

pub fn ask(client: &mut Client, args: &[&str]) -> Result<(), String> {
    match args {
        ["index"] => {
            client.command(|id| TrayRequest::SetIndexing {
                id,
                fixed_drives: true,
                add_new_fixed_drives: true,
            })?;
            wait_until_read(client);
        }
        ["folder", path] => {
            client.command(|id| TrayRequest::AddFolder {
                id,
                path: (*path).into(),
            })?;
            wait_until_read(client);
        }
        ["find", text] => {
            let (own, theirs) = client.search(text);
            for (rows, whose) in [(own, "here"), (theirs, "paired")] {
                println!("{whose}: {}", rows.len());
                rows.iter().for_each(|(name, _)| println!("  {name}"));
            }
        }
        ["documents"] => {
            client.command(|id| TrayRequest::SetImageProtection {
                id,
                kind: Protection::Password,
                password: Password(ocr_flow::PASSWORD.into()),
                key_file: String::new(),
                old_password: Password::default(),
            })?;
            client.command(|id| TrayRequest::SetPluginOn {
                id,
                plugin: ocr_flow::DOCUMENTS.into(),
                on: true,
            })?;
        }
        ["plugins"] => {
            let now = client.status();
            for p in now.plugins {
                println!("{} on {}: {} {}", p.folder, p.on, p.activity, p.reason);
            }
            println!("locked {} {:?}", now.images.locked, now.images.notices);
        }
        ["wait", text] => until(client, text, true)?,
        ["gone", text] => until(client, text, false)?,
        ["sources"] => sources(client),
        ["share", path, user] => {
            let sign_in = sign_in(user);
            client.command(|id| TrayRequest::AddNetworkFolder {
                id,
                path: (*path).into(),
                sign_in,
            })?;
            wait_until_read(client);
        }
        ["sign-in", user] => {
            let waiting = client
                .status()
                .sources
                .into_iter()
                .find(|s| s.network && s.sign_in_needed)
                .ok_or("no source needs a sign-in")?;
            let sign_in = sign_in(user);
            client.command(|id| TrayRequest::SignInToNetworkFolder {
                id,
                volume: waiting.volume,
                sign_in,
            })?;
        }
        ["remove", path] => {
            let there = client
                .status()
                .sources
                .into_iter()
                .find(|s| s.root == *path);
            let volume = there.ok_or("no such source")?.volume;
            client.command(|id| TrayRequest::RemoveSource { id, volume })?;
        }
        ["peers-on"] => client.command(|id| TrayRequest::SetPeersOn { id, on: true })?,
        ["peers"] => {
            let peers = client.status().peers;
            println!("this computer: {}", peers.name);
            for m in peers.machines {
                println!("{} paired {} online {}", m.name, m.paired, m.online);
            }
        }
        ["code"] => {
            client.command(|id| TrayRequest::ShowPairingCode { id })?;
            println!("{}", client.status().peers.code);
        }
        ["pair", machine] => {
            let code = input();
            client.command(|id| TrayRequest::PairWith {
                id,
                machine: (*machine).into(),
                code,
            })?;
        }
        _ => return Err("unknown question".into()),
    }
    Ok(())
}

/// The share's account; `-` for none, as the system has it (Windows).
fn sign_in(user: &str) -> Option<ShareSignIn> {
    (user != "-").then(|| ShareSignIn {
        user: user.to_owned(),
        password: Password(input()),
        remember: true,
    })
}

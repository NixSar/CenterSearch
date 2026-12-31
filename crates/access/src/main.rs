//! The program `centersearch-access`:
//!
//! - `serve` answers (started by the system);
//! - `install <user>` and `remove <user>` are run by an administrator for
//!   the user with that number (Linux) or security id (Windows), where the
//!   path of the user's `centersearch-service.exe` follows `install <user>`;
//!   with `--replace-older` a CenterSearch installed for the whole computer
//!   is removed first;
//! - `older` says whether there is one (exit code 0 yes, 3 no), and
//!   `remove-older` removes it;
//! - `user` says who runs it;
//! - `allow-network <user> <path>` only lets paired computers through
//!   Windows' firewall, and `allows-network <user>` says whether there is
//!   any rule for them that `remove <user>` takes away (exit code 0 yes, 3
//!   no);
//! - `runs` says whether the service is installed and runs (Windows; exit
//!   code 0 yes, 3 no);
//! - `version` says which version this is.

use std::process::ExitCode;

const USAGE: &str = if cfg!(windows) {
    "centersearch-access serve | install <user> <path> [--replace-older] | remove <user> | allow-network <user> <path> | allows-network <user> | runs | older | remove-older | user | version"
} else {
    "centersearch-access serve | install <user> [--replace-older] | remove <user> | older | remove-older | user | version"
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["version"] => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ["serve"] => linux::serve(),
        #[cfg(target_os = "linux")]
        ["install", user] => access::install::install(user, false),
        #[cfg(target_os = "linux")]
        ["install", user, "--replace-older"] => access::install::install(user, true),
        #[cfg(windows)]
        ["serve"] => access::install::serve(),
        #[cfg(windows)]
        ["install", user, path] => access::install::install(user, path.as_ref(), false),
        #[cfg(windows)]
        ["install", user, path, "--replace-older"] => {
            access::install::install(user, path.as_ref(), true)
        }
        #[cfg(windows)]
        ["runs"] => return yes(access::install::runs()),
        #[cfg(windows)]
        ["allows-network", user] => return yes(access::firewall::has_rules(user)),
        #[cfg(windows)]
        ["allow-network", user, path] => access::firewall::allow(user, path.as_ref()),
        #[cfg(any(windows, target_os = "linux"))]
        ["older"] => return yes(access::older::is_there()),
        #[cfg(any(windows, target_os = "linux"))]
        ["remove-older"] => access::older::remove(),
        ["user"] => channel::current_user().map(|user| println!("{user}")),
        #[cfg(any(windows, target_os = "linux"))]
        ["remove", user] => access::install::remove(user),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("centersearch-access: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The answer to a question, for a script.
#[cfg(any(windows, target_os = "linux"))]
fn yes(answer: bool) -> ExitCode {
    ExitCode::from(if answer { 0 } else { 3 })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::path::PathBuf;
    use std::sync::Arc;

    use access::NAME;
    use access::install::{USERS, handed_key};
    use access::key::OwnKey;
    use access::list::List;
    use access::server::Server;
    use channel::{Callers, Listener};

    /// Answers until the system ends the program; nothing is left to put
    /// away then.
    pub fn serve() -> io::Result<()> {
        let vault = Box::new(OwnKey::new(&handed_key()?)?);
        let listener = Listener::bind(NAME, Callers::AnyAccount)?;
        let users = List::new(USERS);
        let server = Server {
            system: PathBuf::from("/"),
            allows: Box::new(move |user| users.allows(user)),
            vault,
            // systemd starts them.
            start: Box::new(|_| Err(io::ErrorKind::Unsupported.into())),
            // A program's session makes no difference here.
            plugin: Box::new(|_, _, _| Err(io::ErrorKind::Unsupported.into())),
            stop: Arc::default(),
        };
        server.run(&listener)
    }
}

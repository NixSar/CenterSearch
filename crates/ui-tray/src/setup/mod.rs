//! Linux: what the installer `centersearch-setup` does for the account that
//! runs it. CenterSearch goes into the home folder; an administrator is
//! asked only for the access service and for removing a CenterSearch
//! installed for the whole computer.

mod files;
mod found;
mod run;
mod texts;

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::folders;
use run::{SYSTEMD_RUN, as_administrator, end_windows, output, window};

pub use found::Found;
pub use texts::{ADMINISTRATOR_RIGHTS, AS_ROOT, QUESTION, USER_RIGHTS, WARNING, missing};

const SERVICE: &str = "centersearch-service";
const TRAY: &str = "centersearch-tray";
const SETUP: &str = "centersearch-setup";
const ACCESS: &str = "centersearch-access";
/// The access service's program, where it is installed.
const ACCESS_THERE: &str = "/opt/centersearch-access/centersearch-access";

fn choice(administrator_rights: bool) -> &'static str {
    match administrator_rights {
        true => "--administrator-rights",
        false => "--user-rights",
    }
}

/// The folders the installer works with.
pub struct Setup {
    home: PathBuf,
    /// Where the files to install are; the installed ones when it was
    /// started from there.
    files: PathBuf,
    user: String,
}

impl Setup {
    pub fn here() -> Result<Self, String> {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let folder = program.parent().unwrap_or(Path::new("/"));
        let packed = folder.join("files");
        let files = match packed.join(SERVICE).is_file() {
            true => packed,
            false => folder.to_path_buf(),
        };
        if !files.join(SERVICE).is_file() {
            return Err(texts::NO_FILES.into());
        }
        Ok(Self {
            home: folders::home().map_err(|e| e.to_string())?,
            files,
            user: channel::current_user().map_err(|e| e.to_string())?,
        })
    }

    pub fn found(&self) -> Found {
        let choice = output(&self.files.join(SERVICE), &["choice"]);
        Found {
            installed: files::app(&self.home).join(SERVICE).is_file(),
            administrator_rights: match choice.as_deref().unwrap_or_default() {
                "administrator-rights" => Some(true),
                "user-rights" => Some(false),
                _ => None,
            },
            damaged: choice.is_err(),
            older: access::older::is_there(),
            allowed: access::list::List::new(access::install::USERS).allows(&self.user),
            current: output(Path::new(ACCESS_THERE), &["version"]).as_deref()
                == Ok(env!("CARGO_PKG_VERSION")),
        }
    }

    /// What removing keeps unless it is deleted too, with sizes.
    pub fn kept(&self) -> String {
        output(&self.files.join(SERVICE), &["kept"]).unwrap_or_else(|_| "the index".into())
    }

    /// Installs CenterSearch, or brings it up to date. The user has agreed
    /// to lose the index where [`Found::index_goes`]. `say` is told each
    /// step.
    pub fn install(&self, administrator_rights: bool, say: &dyn Fn(&str)) -> Result<(), String> {
        let found = self.found();
        let steps = found.for_installing(administrator_rights, &self.user);
        self.by_administrator(&steps, say)?;
        let app = files::app(&self.home);
        if found.installed {
            say("Closing CenterSearch…");
            end_windows(&app);
            output(&self.files.join(SERVICE), &["uninstall"])?;
        }
        say("Copying the files…");
        if let Err(e) = files::put_files(&self.files, &self.home) {
            // What was there goes on.
            if let Some(before) = found.administrator_rights.filter(|_| found.installed) {
                let _ = output(&app.join(SERVICE), &["install", choice(before)]);
            }
            return Err(format!(
                "The files could not be copied to {}: {e}. Check the free space there, then try again.",
                app.display()
            ));
        }
        say("Starting CenterSearch…");
        let mut args = vec!["install", choice(administrator_rights)];
        if found.index_goes(administrator_rights) {
            args.push("--delete-index");
        }
        output(&app.join(SERVICE), &args).map(drop)
    }

    /// Removes the account's CenterSearch, with `all` its index and settings
    /// too. Without one, a CenterSearch installed for the whole computer is
    /// removed.
    pub fn remove(&self, all: bool, say: &dyn Fn(&str)) -> Result<(), String> {
        let found = self.found();
        if !found.installed && found.older {
            return self.by_administrator(&[vec!["remove-older".into()]], say);
        }
        let service = self.files.join(SERVICE);
        if found.allowed {
            if !all {
                output(&service, &["own-keys"]).map_err(|e| texts::keys_stay(&e))?;
            }
            self.by_administrator(&[vec!["remove".into(), self.user.clone()]], say)?;
        }
        say("Removing CenterSearch…");
        end_windows(&files::app(&self.home));
        // While this fails it still starts at the sign-in: its files stay.
        output(&service, &["uninstall"])?;
        let done = match all {
            true => output(&service, &["uninstall", "--all"]).map(drop),
            false => Ok(()),
        };
        files::delete_files(&self.home).map_err(|e| {
            format!(
                "The files in {} could not be deleted: {e}. Close CenterSearch, then try again.",
                files::app(&self.home).display()
            )
        })?;
        done
    }

    /// Opens the search window.
    pub fn open(&self) -> io::Result<()> {
        let tray = files::app(&self.home).join(TRAY);
        // systemd-run would start and only then miss it.
        tray.metadata()?;
        window(&tray, Path::new(SYSTEMD_RUN))
            .stdin(Stdio::null())
            .spawn()
            .map(drop)
    }

    fn by_administrator(&self, steps: &[Vec<String>], say: &dyn Fn(&str)) -> Result<(), String> {
        // The installed one belongs to root: no other program of the account
        // can have changed it.
        let installed = Path::new(ACCESS_THERE);
        for args in steps {
            say("Waiting for an administrator to confirm…");
            let program = match args[0] == "remove" && installed.exists() {
                true => installed.to_path_buf(),
                false => self.files.join(ACCESS),
            };
            as_administrator(&program, args)?;
        }
        Ok(())
    }
}

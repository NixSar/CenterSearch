//! The users an administrator allowed: a file only an administrator can
//! change, one user id on each line.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The list in the file `path`.
#[derive(Debug, Clone)]
pub struct List {
    path: PathBuf,
}

/// Whether `user` can be a user's id: a number on Linux, a security id on
/// Windows. The system's own accounts are never on the list.
pub fn is_user(user: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit());
    if cfg!(windows) {
        user.len() <= 184
            && user
                .strip_prefix("S-1-")
                .is_some_and(|rest| rest.split('-').count() > 4 && rest.split('-').all(number))
    } else {
        number(user) && !user.starts_with('0')
    }
}

impl List {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Those allowed; none when there is no list.
    pub fn users(&self) -> io::Result<Vec<String>> {
        let text = match fs::read_to_string(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            text => text?,
        };
        let lines = text.lines().map(str::trim);
        Ok(lines.filter(|l| is_user(l)).map(str::to_owned).collect())
    }

    /// Whether `user` is allowed. Nobody is while the list cannot be read.
    pub fn allows(&self, user: &str) -> bool {
        self.users().is_ok_and(|all| all.iter().any(|u| u == user))
    }

    pub fn add(&self, user: &str) -> io::Result<()> {
        if !is_user(user) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a user"));
        }
        let mut all = self.users()?;
        if !all.iter().any(|u| u == user) {
            all.push(user.to_owned());
            self.write(&all)?;
        }
        Ok(())
    }

    /// Takes `user` off the list; how many are left.
    pub fn remove(&self, user: &str) -> io::Result<usize> {
        let mut all = self.users()?;
        all.retain(|u| u != user);
        self.write(&all)?;
        Ok(all.len())
    }

    /// Written beside the list first, so a list is always whole.
    fn write(&self, users: &[String]) -> io::Result<()> {
        let new = self.path.with_extension("new");
        write_whole(&new, &(users.join("\n") + "\n"))?;
        fs::rename(&new, &self.path)
    }
}

fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANNE: &str = if cfg!(windows) {
        "S-1-5-21-1-2-3-1001"
    } else {
        "1001"
    };
    const BERT: &str = if cfg!(windows) {
        "S-1-5-21-1-2-3-1002"
    } else {
        "1002"
    };

    #[test]
    fn users_are_added_once_and_removed() {
        let program = std::env::current_exe().unwrap();
        let path = program.with_file_name(format!("access-users-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let list = List::new(&path);
        assert!(!list.allows(ANNE));
        list.add(ANNE).unwrap();
        list.add(BERT).unwrap();
        list.add(ANNE).unwrap();
        assert_eq!(list.users().unwrap(), [ANNE, BERT]);
        assert!(list.allows(ANNE) && list.allows(BERT));
        assert_eq!(list.remove(ANNE).unwrap(), 1);
        assert!(!list.allows(ANNE) && list.allows(BERT));
        assert_eq!(list.remove(BERT).unwrap(), 0);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_systems_accounts_and_anything_else_are_no_users() {
        for odd in [
            "",
            "0",
            "root",
            "10 01",
            "-1",
            "1001\n0",
            "S-1-5-18",
            "S-1-5-21-",
        ] {
            assert!(!is_user(odd), "{odd:?}");
        }
        assert!(is_user(ANNE));
    }
}

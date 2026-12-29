//! What is on this computer already, and what follows from it for each
//! choice of the installation.

/// What is on this computer already.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    /// CenterSearch is installed for this account.
    pub installed: bool,
    /// The choice kept in its settings, also of one removed since.
    pub administrator_rights: Option<bool>,
    /// Its settings cannot be read.
    pub damaged: bool,
    /// One installed for the whole computer.
    pub older: bool,
    /// The access service is there for this account.
    pub allowed: bool,
    /// The access service is of this version.
    pub current: bool,
}

impl Found {
    /// Whether the index goes when CenterSearch is installed with this
    /// choice.
    pub fn index_goes(&self, administrator_rights: bool) -> bool {
        self.older
            || self.damaged
            || self
                .administrator_rights
                .is_some_and(|there| there != administrator_rights)
    }

    /// What an administrator has to run to install this choice.
    pub(super) fn for_installing(
        &self,
        administrator_rights: bool,
        user: &str,
    ) -> Vec<Vec<String>> {
        let args = |args: &[&str]| args.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
        let mut steps = Vec::new();
        if administrator_rights {
            if self.older {
                steps.push(args(&["install", user, "--replace-older"]));
            } else if !self.allowed || !self.current {
                steps.push(args(&["install", user]));
            }
            return steps;
        }
        if self.older {
            steps.push(args(&["remove-older"]));
        }
        if self.allowed {
            steps.push(args(&["remove", user]));
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found() -> Found {
        Found {
            installed: true,
            administrator_rights: Some(true),
            allowed: true,
            current: true,
            ..Found::default()
        }
    }

    #[test]
    fn the_index_goes_with_another_choice_and_with_an_older_installation() {
        assert!(!Found::default().index_goes(true), "a first one");
        assert!(!found().index_goes(true), "an update");
        assert!(found().index_goes(false));
        let older = Found {
            older: true,
            ..Found::default()
        };
        assert!(older.index_goes(true) && older.index_goes(false));
        let damaged = Found {
            damaged: true,
            ..Found::default()
        };
        assert!(damaged.index_goes(false));
    }

    #[test]
    fn an_administrator_is_asked_only_for_what_needs_one() {
        let steps = |found: Found, administrator| {
            let steps = found.for_installing(administrator, "1000");
            steps.iter().map(|s| s.join(" ")).collect::<Vec<_>>()
        };
        assert_eq!(steps(Found::default(), false), [""; 0]);
        assert_eq!(steps(Found::default(), true), ["install 1000"]);
        assert_eq!(steps(found(), true), [""; 0], "an update of the same");
        let old = Found {
            current: false,
            ..found()
        };
        assert_eq!(steps(old, true), ["install 1000"]);
        assert_eq!(steps(found(), false), ["remove 1000"]);
        let older = Found {
            older: true,
            ..Found::default()
        };
        assert_eq!(steps(older.clone(), true), ["install 1000 --replace-older"]);
        assert_eq!(steps(older, false), ["remove-older"]);
    }
}

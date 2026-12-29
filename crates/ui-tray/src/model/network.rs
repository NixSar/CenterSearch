//! Adding a network folder and signing in to one: the service opens the
//! folder first and asks for a username and password when the share wants
//! them. On Windows the system's own dialog asks for them; on Linux
//! Settings > Indexing does.

use core_protocol::images::Password;
use core_protocol::message::{ServiceReply, ShareSignIn, TrayRequest};

use super::Model;

const NO_ANSWER: &str = "The connection to the service ended. Try again.";
const REFUSED: &str = "The username or password is wrong.";

/// The folder that is being opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// To be added: its path.
    New(String),
    /// Indexed already: its section of the index and its path.
    Source(u32, String),
}

impl Opened {
    pub fn path(&self) -> &str {
        match self {
            Self::New(path) | Self::Source(_, path) => path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Idle,
    /// The service is opening it.
    Checking(Opened),
    /// It wants a username and password; what was wrong with the last ones,
    /// or empty.
    SignIn(Opened, String),
}

pub(super) struct Network {
    step: Step,
    asked: Option<u64>,
    /// The system asks for the username and password (Windows).
    system: bool,
    /// The system's dialog was opened for this folder.
    system_asked: bool,
    added: bool,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            step: Step::Idle,
            asked: None,
            system: cfg!(windows),
            system_asked: false,
            added: false,
        }
    }
}

impl Model {
    pub fn network_step(&self) -> &Step {
        &self.network.step
    }

    /// "Add network folder": the path as typed (on Windows a mapped drive's
    /// path already turned into its share's, see [`crate::network_path`]).
    pub fn add_network_folder(&mut self, path: String) {
        self.clear_messages();
        let path = path.trim().to_owned();
        if path.is_empty() {
            self.message = Some("Type the network folder's path first.".into());
            return;
        }
        self.network.system_asked = false;
        self.open_network(Opened::New(path), None);
    }

    /// "Sign in…" at a source.
    pub fn sign_in_to(&mut self, volume: u32, path: &str) {
        self.clear_messages();
        self.network.system_asked = false;
        self.network.step = Step::SignIn(Opened::Source(volume, path.to_owned()), String::new());
    }

    /// "Sign in" with what was typed (Linux).
    pub fn send_sign_in(&mut self, user: &str, password: &str, remember: bool) {
        let Step::SignIn(folder, _) = &self.network.step else {
            return;
        };
        let sign_in = ShareSignIn {
            user: user.trim().to_owned(),
            password: Password(password.to_owned()),
            remember,
        };
        self.open_network(folder.clone(), Some(sign_in));
    }

    pub fn cancel_sign_in(&mut self) {
        if matches!(self.network.step, Step::SignIn(..)) {
            self.network.step = Step::Idle;
        }
    }

    /// The share the system's sign-in dialog is to be opened for now
    /// (Windows); told once.
    pub fn system_sign_in(&mut self) -> Option<String> {
        let Step::SignIn(folder, _) = &self.network.step else {
            return None;
        };
        if !self.network.system || self.network.system_asked {
            return None;
        }
        self.network.system_asked = true;
        Some(share_of(folder.path()))
    }

    /// The system's dialog closed: signed in, cancelled (`false`), or why it
    /// did not work.
    pub fn system_signed_in(&mut self, done: Result<bool, String>) {
        let Step::SignIn(folder, _) = std::mem::take(&mut self.network.step) else {
            return;
        };
        match done {
            Ok(true) => self.open_network(folder, None),
            Ok(false) => {}
            Err(why) => self.message = Some(why),
        }
    }

    /// Whether a folder was added since this was last asked.
    pub fn take_network_added(&mut self) -> bool {
        std::mem::take(&mut self.network.added)
    }

    fn open_network(&mut self, folder: Opened, sign_in: Option<ShareSignIn>) {
        let id = self.id();
        self.network.asked = Some(id);
        self.outbox.push(match &folder {
            Opened::New(path) => TrayRequest::AddNetworkFolder {
                id,
                path: path.clone(),
                sign_in,
            },
            Opened::Source(volume, _) => TrayRequest::SignInToNetworkFolder {
                id,
                volume: *volume,
                sign_in,
            },
        });
        self.network.step = Step::Checking(folder);
    }

    /// Takes note of an answer about the folder being opened. The messages
    /// are the caller's.
    pub(super) fn network_reply(&mut self, reply: &ServiceReply) {
        let (ServiceReply::Done { id }
        | ServiceReply::Refused { id, .. }
        | ServiceReply::SignInNeeded { id, .. }) = reply
        else {
            return;
        };
        if self.network.asked != Some(*id) {
            return;
        }
        self.network.asked = None;
        let Step::Checking(folder) = std::mem::take(&mut self.network.step) else {
            return;
        };
        match reply {
            ServiceReply::Done { .. } => {
                self.network.added = matches!(folder, Opened::New(_));
            }
            ServiceReply::SignInNeeded { message, .. } => {
                if self.network.system && self.network.system_asked {
                    // Signed in, and refused still.
                    let why = if message.is_empty() { REFUSED } else { message };
                    self.message = Some(why.to_owned());
                } else {
                    self.network.step = Step::SignIn(folder, message.clone());
                }
            }
            _ => {}
        }
    }

    /// The connection to the service ended or began anew: a folder being
    /// opened over the one before gets no answer.
    pub(super) fn network_unanswered(&mut self) {
        if self.network.asked.take().is_some() {
            self.network.step = Step::Idle;
            self.message = Some(NO_ANSWER.into());
        }
    }
}

/// `\\server\share` of a share path.
fn share_of(path: &str) -> String {
    let parts: Vec<&str> = path
        .split(['\\', '/'])
        .filter(|p| !p.is_empty())
        .take(2)
        .collect();
    format!(r"\\{}", parts.join(r"\"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::Event;

    const PATH: &str = r"\\nas\photos\2026";

    fn adding(system: bool) -> Model {
        let mut m = Model::new();
        m.on_event(Event::Connected);
        m.take_outbox();
        m.network.system = system;
        m.add_network_folder(format!(" {PATH} "));
        assert_eq!(m.network_step(), &Step::Checking(Opened::New(PATH.into())));
        m
    }

    fn sent(m: &mut Model) -> TrayRequest {
        let sent = m.take_outbox();
        let mut opens = sent.into_iter().filter(|r| {
            matches!(
                r,
                TrayRequest::AddNetworkFolder { .. } | TrayRequest::SignInToNetworkFolder { .. }
            )
        });
        let one = opens.next().expect("a request to open a folder");
        assert!(opens.next().is_none());
        one
    }

    fn needed(m: &mut Model, message: &str) {
        let id = m.network.asked.unwrap();
        m.on_event(Event::Reply(ServiceReply::SignInNeeded {
            id,
            message: message.into(),
        }));
    }

    fn done(m: &mut Model) {
        let id = m.network.asked.unwrap();
        m.on_event(Event::Reply(ServiceReply::Done { id }));
    }

    #[test]
    fn a_folder_that_opens_is_added_and_a_refused_one_keeps_its_row() {
        let mut m = adding(false);
        done(&mut m);
        assert_eq!(m.network_step(), &Step::Idle);
        assert!(m.take_network_added());
        assert!(!m.take_network_added(), "told once");

        let mut m = adding(false);
        let id = m.network.asked.unwrap();
        m.on_event(Event::Reply(ServiceReply::Refused {
            id,
            message: "That folder does not exist on the server.".into(),
        }));
        assert_eq!(m.network_step(), &Step::Idle);
        assert!(!m.take_network_added());
        assert!(m.message.as_deref().unwrap().contains("does not exist"));
    }

    #[test]
    fn on_linux_the_window_asks_until_the_sign_in_is_right() {
        let mut m = adding(false);
        m.take_outbox();
        needed(&mut m, "");
        let asks = |why: &str| Step::SignIn(Opened::New(PATH.into()), why.into());
        assert_eq!(m.network_step(), &asks(""));
        assert_eq!(m.system_sign_in(), None);
        m.send_sign_in(" anna ", "wrong", true);
        let TrayRequest::AddNetworkFolder { path, sign_in, .. } = sent(&mut m) else {
            panic!("not an add");
        };
        assert_eq!(path, PATH);
        let sign_in = sign_in.unwrap();
        assert_eq!((sign_in.user.as_str(), sign_in.remember), ("anna", true));
        needed(&mut m, REFUSED);
        assert_eq!(m.network_step(), &asks(REFUSED));
        m.send_sign_in("anna", "right", false);
        done(&mut m);
        assert!(m.take_network_added());
    }

    #[test]
    fn on_windows_the_system_asks_once() {
        let mut m = adding(true);
        m.take_outbox();
        needed(&mut m, "");
        assert_eq!(m.system_sign_in().as_deref(), Some(r"\\nas\photos"));
        assert_eq!(m.system_sign_in(), None, "one dialog");
        m.system_signed_in(Ok(true));
        assert!(matches!(
            sent(&mut m),
            TrayRequest::AddNetworkFolder { sign_in: None, .. }
        ));
        // Refused still: told, not asked for ever.
        needed(&mut m, "");
        assert_eq!(m.network_step(), &Step::Idle);
        assert_eq!(m.message.as_deref(), Some(REFUSED));

        let mut m = adding(true);
        needed(&mut m, "");
        m.system_sign_in();
        m.system_signed_in(Ok(false));
        assert_eq!((m.network_step(), &m.message), (&Step::Idle, &None));
        m.add_network_folder(PATH.into());
        needed(&mut m, "");
        assert!(m.system_sign_in().is_some(), "asked again when added again");
    }

    #[test]
    fn a_source_is_signed_in_to_again() {
        let mut m = adding(false);
        done(&mut m);
        m.take_network_added();
        m.take_outbox();
        m.sign_in_to(7, PATH);
        m.send_sign_in("anna", "p", false);
        assert!(matches!(
            sent(&mut m),
            TrayRequest::SignInToNetworkFolder { volume: 7, .. }
        ));
        done(&mut m);
        assert!(!m.take_network_added(), "nothing new");
        m.sign_in_to(7, PATH);
        m.cancel_sign_in();
        assert_eq!(m.network_step(), &Step::Idle);
    }

    #[test]
    fn a_lost_connection_ends_the_check() {
        let mut m = adding(false);
        m.on_event(Event::Connected);
        assert_eq!(m.network_step(), &Step::Idle);
        assert_eq!(m.message.as_deref(), Some(NO_ANSWER));
    }
}

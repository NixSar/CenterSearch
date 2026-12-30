//! The window's connection to the service, on a thread of its own, so the
//! window never waits for it.
//!
//! The thread connects, says hello, then passes requests from the window
//! to the service and answers back. When the service is not there, or goes
//! away, it tries again every [`RETRY`] until the window closes.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use channel::Framed;
use core_protocol::handshake::{Hello, HelloReply, Role};
use core_protocol::message::{RequestId, ServiceReply, TrayRequest};

/// Wait between tries to reach the service.
pub const RETRY: Duration = Duration::from_millis(500);
/// How long the hello may take.
const HELLO_WAIT: Duration = Duration::from_secs(10);
/// How often the thread looks for answers while connected, and how often
/// once nothing was said for [`QUIET_AFTER`]. A request ends the wait.
const LOOK: Duration = Duration::from_millis(5);
const LOOK_QUIET: Duration = Duration::from_millis(100);
const QUIET_AFTER: Duration = Duration::from_secs(2);
/// The id of the "stop the service" request. The window numbers its own
/// requests upward from 1, so it never reaches this one.
const STOP_ID: RequestId = RequestId::MAX;

/// The name the window gives itself in its hello, and in messages.
pub const PART: &str = "The search window";

/// What the connection thread tells the window.
#[derive(Debug, Clone, PartialEq)]
// A reply is far larger than the rest; events are few, handled one at a
// time and never stored.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// The service took the hello: requests may be sent.
    Connected,
    /// Not connected, with the reason for the user. Sent when the reason
    /// changes, not on every retry.
    NotConnected(String),
    /// An answer or notice from the service.
    Reply(ServiceReply),
}

enum Command {
    Send(TrayRequest),
    /// Ask the service to stop; answer whether it agreed.
    StopService(Sender<bool>),
    Quit,
}

/// The connection thread. Dropping it ends the thread.
pub struct Link {
    commands: Sender<Command>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// Starts the thread for the service at `channel_name`. `wake` is called
    /// whenever an event is ready, so the window redraws.
    pub fn start(channel_name: String, wake: impl Fn() + Send + 'static) -> Self {
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("service-link".into())
            .spawn(move || {
                Worker {
                    name: channel_name,
                    commands: command_rx,
                    events: event_tx,
                    wake: Box::new(wake),
                    said: None,
                }
                .run();
            })
            .ok();
        Self {
            commands,
            events,
            thread,
        }
    }

    /// Sends a request. Dropped when not connected: the window asks again
    /// once [`Event::Connected`] arrives.
    pub fn send(&self, request: TrayRequest) {
        let _ = self.commands.send(Command::Send(request));
    }

    /// Events that arrived since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    /// Asks the service to stop and waits up to `limit` for its answer.
    /// `true` when the service agreed; `false` when it refused (the
    /// installed service does), was not connected, or did not answer.
    pub fn stop_service(&self, limit: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if self.commands.send(Command::StopService(tx)).is_err() {
            return false;
        }
        rx.recv_timeout(limit).unwrap_or(false)
    }
}

impl Drop for Link {
    /// Tells the thread to end, without waiting for it: a try to connect
    /// can take up to 2 seconds, and closing the window does not wait.
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        self.thread.take();
    }
}

struct Worker {
    name: String,
    commands: Receiver<Command>,
    events: Sender<Event>,
    wake: Box<dyn Fn() + Send>,
    /// The last "not connected" reason sent, so it is not sent again.
    said: Option<String>,
}

/// Why the connected part ended.
enum End {
    Quit,
    Lost,
}

impl Worker {
    fn run(mut self) {
        loop {
            match connect(&self.name) {
                Ok(link) => {
                    self.said = None;
                    self.emit(Event::Connected);
                    match self.serve(link) {
                        End::Quit => return,
                        End::Lost => self.not_connected(
                            "The connection to the CenterSearch service was lost. \
                             Trying again."
                                .into(),
                        ),
                    }
                }
                Err(why) => self.not_connected(why),
            }
            if self.idle(RETRY) {
                return;
            }
        }
    }

    fn emit(&self, e: Event) {
        if self.events.send(e).is_ok() {
            (self.wake)();
        }
    }

    fn not_connected(&mut self, why: String) {
        if self.said.as_deref() != Some(why.as_str()) {
            self.said = Some(why.clone());
            self.emit(Event::NotConnected(why));
        }
    }

    /// Waits while not connected, answering commands. `true`: quit.
    fn idle(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.commands.recv_timeout(left) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => return true,
                Ok(Command::StopService(answer)) => {
                    let _ = answer.send(false);
                }
                Ok(Command::Send(_)) => {}
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }

    fn serve(&self, mut link: Framed<ServiceReply>) -> End {
        let mut stop_answer: Option<Sender<bool>> = None;
        let mut said = Instant::now();
        loop {
            let command = self.commands.recv_timeout(look_after(said.elapsed()));
            if command.is_ok() {
                said = Instant::now();
            }
            match command {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => return End::Quit,
                Ok(Command::Send(r)) => {
                    if link.send(&r).is_err() {
                        return End::Lost;
                    }
                }
                Ok(Command::StopService(answer)) => {
                    if link
                        .send(&TrayRequest::StopService { id: STOP_ID })
                        .is_err()
                    {
                        let _ = answer.send(false);
                        return End::Lost;
                    }
                    stop_answer = Some(answer);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            loop {
                match link.poll() {
                    Ok(Some(ServiceReply::Done { id: STOP_ID })) => {
                        if let Some(a) = stop_answer.take() {
                            let _ = a.send(true);
                        }
                    }
                    Ok(Some(ServiceReply::Refused { id: STOP_ID, .. })) => {
                        if let Some(a) = stop_answer.take() {
                            let _ = a.send(false);
                        }
                    }
                    Ok(Some(r)) => {
                        said = Instant::now();
                        self.emit(Event::Reply(r));
                    }
                    Ok(None) => break,
                    Err(_) => return End::Lost,
                }
            }
            if link.is_closed() {
                return End::Lost;
            }
        }
    }
}

fn look_after(quiet: Duration) -> Duration {
    if quiet < QUIET_AFTER {
        LOOK
    } else {
        LOOK_QUIET
    }
}

/// Where this account's service listens. Without a name nothing answers, and
/// the window says that the service is not running.
pub fn service_name() -> String {
    channel::default_name().unwrap_or_default()
}

/// Shown while the service is not running.
pub const NOT_RUNNING: &str = "The CenterSearch service is not running. Waiting for it to start. If it does not start, restart the computer.";

/// Connects, checks who answers, and says hello. The error is the reason
/// for the user: the service not running, the connection refused by the
/// system, or the service refusing this window are told apart.
pub(crate) fn connect(name: &str) -> Result<Framed<ServiceReply>, String> {
    use std::io::ErrorKind;
    let conn = channel::connect(name).map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => NOT_RUNNING.to_owned(),
        ErrorKind::PermissionDenied => "The CenterSearch service is running, but does not let this account connect. Restart the computer. If that does not help, install CenterSearch again."
            .to_owned(),
        _ => format!("The search window cannot connect to the CenterSearch service: {e}. Trying again."),
    })?;
    // Search terms go only to this account's own service: another account's
    // program listening under its name gets nothing.
    let owner = conn.user().map_err(|e| {
        format!(
            "The search window cannot tell who runs the CenterSearch service: {e}. Trying again."
        )
    })?;
    let me = channel::current_user().map_err(|e| {
        format!("The search window cannot tell which account it runs as: {e}. Trying again.")
    })?;
    if owner != me {
        return Err(
            "The program that answers as the CenterSearch service runs under another account, so the search window does not connect to it. Restart the computer."
                .into(),
        );
    }
    let mut link: Framed<HelloReply> = Framed::new(conn);
    let lost = |_| "The CenterSearch service did not answer. Trying again.".to_owned();
    link.send(&Hello::new(Role::Tray, PART)).map_err(lost)?;
    match link.wait(HELLO_WAIT).map_err(lost)? {
        HelloReply::Accepted => link.switch().map_err(lost),
        HelloReply::Refused(r) => Err(r.user_message(PART)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thread_looks_less_often_when_nothing_is_said() {
        assert_eq!(look_after(Duration::ZERO), LOOK);
        assert_eq!(look_after(QUIET_AFTER), LOOK_QUIET);
    }
}

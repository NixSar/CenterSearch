//! Asks the access service.

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use channel::Framed;
use core_protocol::ProtocolError;
use fs_generic::{Names, Place, Report, Scan, Seen, Watching};
use fs_ntfs::{JournalNow, Now, Opener, Position, Read, Source, Table};

use crate::proto::{Answer, Ask, MOST_RECORDS, Plugin, Secret, VERSION};

/// How long an answer that is no long one may take. Switching on a change
/// journal can take a minute.
const LIMIT: Duration = Duration::from_secs(90);
/// How long the service may take to let go of a drive.
const LET_GO: Duration = Duration::from_secs(5);
/// How often a long answer is asked whether it is still wanted.
const STEP: Duration = Duration::from_millis(20);
/// Connections kept for short questions.
const KEPT: usize = 4;

/// The access service of this computer.
#[derive(Debug)]
pub struct Access {
    name: String,
    /// Who the service runs as, checked on every connection: another
    /// program at its place is not believed. `None`: [`owner_here`].
    owner: Option<String>,
    /// Connections for short questions, open between them.
    idle: Mutex<Vec<Link>>,
    /// How long an answer that is no long one may take.
    limit: Duration,
}

fn broken(e: ProtocolError) -> io::Error {
    match e {
        ProtocolError::Io(e) => e,
        e => io::Error::new(io::ErrorKind::BrokenPipe, format!("access service: {e}")),
    }
}

fn unexpected() -> io::Error {
    io::Error::other("the access service gave an unexpected answer")
}

struct Link {
    framed: Framed<Answer>,
    /// How long an answer that is no long one may take.
    limit: Duration,
    /// An answer did not come in time. It could still come, and be taken
    /// for that to a later question: nothing more is asked here.
    lost: bool,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Link")
    }
}

impl Link {
    fn ask(&mut self, ask: &Ask) -> io::Result<()> {
        if self.lost {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.framed.send(ask).map_err(broken)
    }

    /// The next answer; an error the service gave is an error here.
    fn answer(&mut self) -> io::Result<Answer> {
        let answer = self.framed.wait_brisk(self.limit);
        self.lost = answer.is_err();
        checked(answer.map_err(broken)?)
    }

    fn asked(&mut self, ask: &Ask) -> io::Result<Answer> {
        self.ask(ask)?;
        self.answer()
    }

    /// The next piece of a long answer. Once `stopped` says so the answer is
    /// ended, and that is `ErrorKind::Interrupted`.
    fn piece(&mut self, stopped: &dyn Fn() -> bool) -> io::Result<Answer> {
        loop {
            if stopped() {
                self.end()?;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
            }
            match self.framed.wait_brisk(STEP) {
                Ok(answer) => return checked(answer),
                Err(ProtocolError::Io(e)) if e.kind() == io::ErrorKind::TimedOut => {}
                Err(e) => return Err(broken(e)),
            }
        }
    }

    /// Ends the answer under way and waits until the service has let go of
    /// the drive.
    fn end(&mut self) -> io::Result<()> {
        self.ask(&Ask::Stop)?;
        let start = Instant::now();
        while start.elapsed() < LET_GO {
            match self.framed.wait_brisk(LET_GO) {
                Ok(Answer::Done) => return Ok(()),
                Ok(_) => {}
                Err(e) => return Err(broken(e)),
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

fn checked(answer: Answer) -> io::Result<Answer> {
    match answer {
        Answer::Failed(f) => Err(f.into()),
        Answer::NotAllowed => Err(not_allowed()),
        answer => Ok(answer),
    }
}

/// Who this computer's access service runs as. On Linux it is the account
/// its folder in `/run` belongs to, where only root makes folders.
fn owner_here() -> io::Result<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let folder = Path::new(crate::NAME).parent();
        let folder = folder.ok_or(io::ErrorKind::NotFound)?;
        Ok(std::fs::symlink_metadata(folder)?.uid().to_string())
    }
    #[cfg(not(target_os = "linux"))]
    Ok(channel::SYSTEM_USER.to_owned())
}

fn not_allowed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the access service does not answer this user",
    )
}

impl Access {
    /// The service listening at `name`, which runs as the user `owner`.
    pub fn new(name: impl Into<String>, owner: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            owner: Some(owner.into()),
            idle: Mutex::default(),
            limit: LIMIT,
        }
    }

    /// The access service of this computer, looked for when it is asked.
    pub fn here() -> Self {
        Self {
            name: crate::NAME.into(),
            owner: None,
            idle: Mutex::default(),
            limit: LIMIT,
        }
    }

    fn connect(&self) -> io::Result<Link> {
        let conn = channel::connect(&self.name)?;
        let owner = self.owner.clone().map_or_else(owner_here, Ok)?;
        if conn.user()? != owner {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another program runs in place of the access service",
            ));
        }
        let mut link = Link {
            framed: Framed::new(conn),
            limit: self.limit,
            lost: false,
        };
        match link.asked(&Ask::Hello { version: VERSION })? {
            Answer::Hello { version: VERSION } => Ok(link),
            Answer::Hello { .. } => Err(io::Error::other(
                "the access service is from another version of CenterSearch; install CenterSearch again",
            )),
            _ => Err(unexpected()),
        }
    }

    /// Whether the service answers this user; the error says why not.
    pub fn check(&self) -> io::Result<()> {
        self.connect().map(drop)
    }

    /// One short question.
    fn ask(&self, ask: &Ask) -> io::Result<Answer> {
        let idle = || self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = idle().pop();
        let (mut link, answer) = match kept.map(|mut link| (link.asked(ask), link)) {
            // The service was started again since.
            Some((Err(e), _)) if e.kind() == io::ErrorKind::BrokenPipe => {
                let mut link = self.connect()?;
                let answer = link.asked(ask);
                (link, answer)
            }
            Some((answer, link)) => (link, answer),
            None => {
                let mut link = self.connect()?;
                let answer = link.asked(ask);
                (link, answer)
            }
        };
        let whole =
            !link.lost && matches!(link.framed.poll(), Ok(None)) && !link.framed.is_closed();
        let mut idle = idle();
        if whole && idle.len() < KEPT {
            idle.push(link);
        }
        answer
    }

    /// Has the service start this user's CenterSearch, unless it runs, so
    /// that it goes on after the user signs out (Windows).
    pub fn start(&self) -> io::Result<()> {
        match self.ask(&Ask::Start)? {
            Answer::Done => Ok(()),
            _ => Err(unexpected()),
        }
    }

    /// Has the service start a plugin in the session this user is signed in
    /// to, and gives its process as a handle of this program; `None`: the
    /// user is not signed in (Windows).
    pub fn plugin(&self, plugin: Plugin) -> io::Result<Option<u64>> {
        match self.ask(&Ask::Plugin(plugin))? {
            Answer::Process(process) => Ok(Some(process)),
            Answer::NotSignedIn => Ok(None),
            _ => Err(unexpected()),
        }
    }

    /// Seals `secret` so that only this user gets it back.
    pub fn seal(&self, secret: &[u8]) -> io::Result<Vec<u8>> {
        match self.ask(&Ask::Seal(Secret(secret.to_vec())))? {
            Answer::Sealed(sealed) => Ok(sealed),
            _ => Err(unexpected()),
        }
    }

    /// What [`Access::seal`] sealed for this user.
    pub fn unseal(&self, sealed: &[u8]) -> io::Result<Secret> {
        match self.ask(&Ask::Unseal(sealed.to_vec()))? {
            Answer::Secret(secret) => Ok(secret),
            _ => Err(unexpected()),
        }
    }
}

impl Names for Access {
    fn list(
        &self,
        place: &Place,
        dir: &Path,
        found: &dyn Fn(u64),
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<Scan> {
        let mut link = self.connect()?;
        link.ask(&Ask::List {
            place: place.clone(),
            dir: dir.to_path_buf(),
        })?;
        let mut scan = Scan::default();
        loop {
            match link.piece(stopped)? {
                Answer::Found(n) => found(n),
                Answer::Entries(more) => scan.entries.extend(more),
                Answer::Unread(more) => scan.unread.extend(more),
                Answer::Listed {
                    skipped,
                    unnamed,
                    lost,
                } => {
                    return Ok(Scan {
                        skipped,
                        unnamed,
                        lost,
                        ..scan
                    });
                }
                _ => return Err(unexpected()),
            }
        }
    }

    fn look(&self, place: &Place, path: &Path) -> io::Result<Seen> {
        let (place, path) = (place.clone(), path.to_path_buf());
        match self.ask(&Ask::Look { place, path })? {
            Answer::Seen(seen) => Ok(seen),
            _ => Err(unexpected()),
        }
    }

    fn readable(&self, dir: &Path) -> bool {
        let dir = dir.to_path_buf();
        matches!(self.ask(&Ask::Readable { dir }), Ok(Answer::Readable(true)))
    }

    fn watch(
        &self,
        place: &Place,
        how: &Watching,
        tell: &mut dyn FnMut(Report),
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let mut link = self.connect()?;
        let (place, how) = (place.clone(), how.clone());
        link.ask(&Ask::Watch { place, how })?;
        loop {
            match link.piece(stopped) {
                Ok(Answer::Reports(reports)) => reports.into_iter().for_each(&mut *tell),
                Ok(Answer::Done) => return Ok(()),
                Ok(_) => return Err(unexpected()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

/// An NTFS drive the service has open; closed there when this is dropped.
struct Drive(Mutex<Link>);

impl Opener for Access {
    fn open(&self, root: &Path) -> io::Result<Box<dyn Source>> {
        let mut link = self.connect()?;
        let root = root.to_path_buf();
        match link.asked(&Ask::Open { root })? {
            Answer::Done => Ok(Box::new(Drive(Mutex::new(link)))),
            _ => Err(unexpected()),
        }
    }
}

impl Drive {
    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        let _ = self.link().end();
    }
}

impl Source for Drive {
    fn files(&self) -> io::Result<u64> {
        match self.link().asked(&Ask::Files)? {
            Answer::Number(n) => Ok(n),
            _ => Err(unexpected()),
        }
    }

    fn number(&self, folder: &Path) -> io::Result<u64> {
        let folder = folder.to_path_buf();
        match self.link().asked(&Ask::Number { folder })? {
            Answer::Number(n) => Ok(n),
            _ => Err(unexpected()),
        }
    }

    fn journal(&self) -> io::Result<(JournalNow, bool)> {
        match self.link().asked(&Ask::Journal)? {
            Answer::Journal(now, new) => Ok((now, new)),
            _ => Err(unexpected()),
        }
    }

    fn changes(&self, at: Position) -> io::Result<Read> {
        match self.link().asked(&Ask::Changes { at })? {
            Answer::Changes(read) => Ok(read),
            _ => Err(unexpected()),
        }
    }

    fn records(&self, numbers: &[u64]) -> io::Result<Vec<Now>> {
        let mut link = self.link();
        let mut all = Vec::with_capacity(numbers.len());
        for some in numbers.chunks(MOST_RECORDS) {
            let numbers = some.to_vec();
            link.ask(&Ask::Records { numbers })?;
            loop {
                match link.answer()? {
                    Answer::Records(more) => all.extend(more),
                    Answer::Done => break,
                    _ => return Err(unexpected()),
                }
            }
        }
        match all.len() == numbers.len() {
            true => Ok(all),
            false => Err(unexpected()),
        }
    }

    fn folders(&self, stopped: &dyn Fn() -> bool) -> io::Result<Vec<(u64, u64)>> {
        let mut link = self.link();
        link.ask(&Ask::Folders)?;
        let mut all = Vec::new();
        loop {
            match link.piece(stopped)? {
                Answer::Pairs(more) => all.extend(more),
                Answer::Done => return Ok(all),
                _ => return Err(unexpected()),
            }
        }
    }

    fn table(&self, stopped: &dyn Fn() -> bool) -> io::Result<Table> {
        let mut link = self.link();
        link.ask(&Ask::Table)?;
        let mut all = Vec::new();
        loop {
            match link.piece(stopped)? {
                Answer::Table(more) => all.extend(more),
                Answer::Damaged(n) => return Ok(Table::new(all, n)),
                _ => return Err(unexpected()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use channel::{Callers, Connection, Listener};

    fn greeted(conn: Connection) -> Framed<Ask> {
        let mut framed = Framed::new(conn);
        assert!(matches!(
            framed.wait_brisk(LET_GO).unwrap(),
            Ask::Hello { .. }
        ));
        framed.send(&Answer::Hello { version: VERSION }).unwrap();
        framed
    }

    #[test]
    fn an_answer_that_comes_too_late_is_not_taken_for_the_next_one() {
        let name = format!("cs-late-{}", std::process::id());
        let name = match cfg!(windows) {
            true => format!(r"\\.\pipe\{name}"),
            false => std::env::temp_dir().join(name).display().to_string(),
        };
        let listener = Listener::bind(&name, Callers::OwnAccount).unwrap();
        let service = std::thread::spawn(move || {
            let mut slow = greeted(listener.accept().unwrap());
            slow.wait_brisk(LET_GO).unwrap();
            std::thread::sleep(Duration::from_millis(400));
            let _ = slow.send(&Answer::Readable(true));
            // The next question comes on the same connection or on a new one.
            let mut asked = slow;
            if asked.wait_brisk(Duration::from_secs(1)).is_err() {
                asked = greeted(listener.accept().unwrap());
                asked.wait_brisk(LET_GO).unwrap();
            }
            asked.send(&Answer::Readable(false)).unwrap();
            // Kept open until the client is done.
            let _ = asked.wait_brisk(LET_GO);
        });
        let mut access = Access::new(name, channel::current_user().unwrap());
        access.limit = Duration::from_millis(200);
        assert!(!access.readable(Path::new("slow")), "no answer in time");
        std::thread::sleep(Duration::from_millis(300));
        access.limit = LET_GO;
        assert!(!access.readable(Path::new("other")), "the late answer");
        drop(access);
        service.join().unwrap();
    }
}

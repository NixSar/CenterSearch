//! Refusals counted for the log.

use std::time::{Duration, Instant};

use crate::Shared;

/// They are logged at most this often, with a count.
const LOGGED_EVERY: Duration = Duration::from_secs(60);

/// Counts what is refused and logs it now and then, so a flood of it does
/// not flood the log.
pub(crate) struct Refusals {
    what: &'static str,
    count: u64,
    last_logged: Option<Instant>,
}

impl Refusals {
    pub fn of(what: &'static str) -> Self {
        Self {
            what,
            count: 0,
            last_logged: None,
        }
    }

    pub fn note(&mut self, shared: &Shared, why: &str) {
        if let Some(line) = self.line(why) {
            shared.log.warn(line);
        }
    }

    /// What is logged now, if anything is.
    fn line(&mut self, why: &str) -> Option<String> {
        self.count += 1;
        let quiet = |t: Instant| t.elapsed() < LOGGED_EVERY;
        if self.last_logged.is_some_and(quiet) {
            return None;
        }
        self.last_logged = Some(Instant::now());
        let count = std::mem::take(&mut self.count);
        Some(format!("{count} {} refused, the last: {why}", self.what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_refusals_is_counted_in_one_line() {
        let mut copies = Refusals::of("copies");
        let first = copies.line("not allowed");
        assert_eq!(
            first.as_deref(),
            Some("1 copies refused, the last: not allowed")
        );
        assert!((0..500).all(|_| copies.line("not allowed").is_none()));
        copies.last_logged = Instant::now().checked_sub(LOGGED_EVERY);
        let next = copies.line("interrupted");
        assert_eq!(
            next.as_deref(),
            Some("501 copies refused, the last: interrupted")
        );
    }
}

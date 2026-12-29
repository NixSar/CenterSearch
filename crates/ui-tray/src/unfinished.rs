//! Work that runs to its end when the window goes away: deleting, and
//! custom actions. The program ends once it is done; the window, the tray
//! icon and the single copy are gone by then.

use std::sync::{Condvar, Mutex, PoisonError};

static RUNNING: Mutex<usize> = Mutex::new(0);
static ENDED: Condvar = Condvar::new();

/// One piece of work, for as long as this is kept.
pub struct Work(());

/// Work starts.
pub fn begin() -> Work {
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    Work(())
}

impl Drop for Work {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        ENDED.notify_all();
    }
}

/// Whether work is running.
pub fn any() -> bool {
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) > 0
}

/// Waits until no work is running.
pub fn wait() {
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    while *running > 0 {
        running = ENDED.wait(running).unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn waits_for_the_work_to_end() {
        static DONE: AtomicBool = AtomicBool::new(false);
        wait();
        let work = begin();
        assert!(any());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            DONE.store(true, Ordering::SeqCst);
            drop(work);
        });
        wait();
        assert!(DONE.load(Ordering::SeqCst));
        assert!(!any());
    }
}

//! The sound of a video, played on the system's chosen device by a thread
//! of its own.

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod device;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use device::Device;

use crate::player::{Sounds, StartSounds};

/// Samples a second, left and right.
const RATE: u32 = 48_000;
/// Samples given to the device at once: 20 ms.
const BLOCK: usize = 960;
/// Blocks the device holds, at most: what is heard after a pause.
const BLOCKS: usize = 5;
/// What `heard` holds when there is no device.
const NO_DEVICE: u64 = u64::MAX;

#[derive(Default)]
struct State {
    waiting: VecDeque<u8>,
    paused: bool,
    volume: f32,
    over: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    heard: AtomicU64,
    gone: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// There is no device: nothing is kept for it.
    fn give_up(&self) {
        let mut state = self.lock();
        self.heard.store(NO_DEVICE, Ordering::Relaxed);
        state.waiting = VecDeque::new();
    }

    /// The device went away. One that never played counts as none.
    fn lose(&self) {
        if self.heard.load(Ordering::Relaxed) == 0 {
            return self.give_up();
        }
        let mut state = self.lock();
        self.gone.store(true, Ordering::Relaxed);
        state.waiting = VecDeque::new();
    }

    /// `false` when the device is gone.
    fn note(&self, heard: Option<u64>) -> bool {
        if let Some(heard) = heard {
            self.heard.store(heard, Ordering::Relaxed);
        }
        heard.is_some()
    }
}

struct Speaker(Arc<Shared>);

/// Starts the device for each place played from.
pub fn speakers() -> StartSounds {
    Box::new(|| {
        let shared = Arc::new(Shared::default());
        let of_thread = Arc::clone(&shared);
        let started = thread::Builder::new()
            .name("sound".into())
            .spawn(move || run(&of_thread));
        if started.is_err() {
            shared.give_up();
        }
        Box::new(Speaker(shared))
    })
}

fn run(shared: &Shared) {
    let Some(mut device) = Device::open() else {
        shared.give_up();
        return;
    };
    loop {
        let (mut block, volume) = {
            let mut state = shared.lock();
            if state.over {
                break;
            }
            if state.paused || state.waiting.is_empty() {
                let wait = shared
                    .changed
                    .wait_timeout(state, Duration::from_millis(10));
                drop(wait);
                if !shared.note(device.heard()) {
                    shared.lose();
                    break;
                }
                continue;
            }
            let size = state.waiting.len().min(BLOCK * 4);
            let block: Vec<u8> = state.waiting.drain(..size).collect();
            (block, state.volume)
        };
        louder(&mut block, volume);
        if !device.play(&block, || shared.lock().over) || !shared.note(device.heard()) {
            shared.lose();
            break;
        }
    }
    // Dropping the device silences it.
}

/// The samples at this volume. The ear takes loudness as steps, not as
/// amounts: half on the bar is a quarter.
fn louder(samples: &mut [u8], volume: f32) {
    let by = volume.clamp(0.0, 1.0).powi(2);
    for s in samples.as_chunks_mut::<2>().0 {
        *s = ((f32::from(i16::from_le_bytes(*s)) * by) as i16).to_le_bytes();
    }
}

impl Sounds for Speaker {
    fn add(&mut self, samples: Vec<u8>) {
        let mut state = self.0.lock();
        if self.heard().is_none() || self.gone() {
            return;
        }
        state.waiting.extend(samples);
        drop(state);
        self.0.changed.notify_one();
    }

    fn pause(&mut self, paused: bool) {
        self.0.lock().paused = paused;
        self.0.changed.notify_one();
    }

    fn volume(&mut self, volume: f32) {
        self.0.lock().volume = volume;
    }

    fn heard(&self) -> Option<u64> {
        Some(self.0.heard.load(Ordering::Relaxed)).filter(|n| *n != NO_DEVICE)
    }

    fn gone(&self) -> bool {
        self.0.gone.load(Ordering::Relaxed)
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.0.lock().over = true;
        self.0.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_device_no_sound_is_kept() {
        let shared = Arc::new(Shared::default());
        let mut speaker = Speaker(Arc::clone(&shared));
        speaker.add(vec![1; 8]);
        assert_eq!(shared.lock().waiting.len(), 8);
        shared.give_up();
        speaker.add(vec![1; 8]);
        assert!(shared.lock().waiting.is_empty() && speaker.heard().is_none());
    }

    #[test]
    fn a_device_that_goes_away_keeps_the_place_and_no_sound() {
        let shared = Arc::new(Shared::default());
        let mut speaker = Speaker(Arc::clone(&shared));
        assert!(shared.note(Some(4800)));
        speaker.add(vec![1; 8]);
        assert!(!shared.note(None));
        shared.lose();
        speaker.add(vec![1; 8]);
        assert!(shared.lock().waiting.is_empty() && speaker.gone());
        assert_eq!(speaker.heard(), Some(4800));
        // One that never played is no device.
        let shared = Arc::new(Shared::default());
        shared.lose();
        let speaker = Speaker(shared);
        assert!(!speaker.gone() && speaker.heard().is_none());
    }

    /// Silent: the volume is 0.
    #[test]
    #[ignore = "opens the sound device"]
    fn the_device_tells_how_much_was_heard() {
        let mut sounds = speakers()();
        sounds.volume(0.0);
        // A second and a half, as the end of a video is sent.
        sounds.add(vec![1; 192_000 + 96_000]);
        let since = std::time::Instant::now();
        loop {
            match sounds.heard() {
                Some(heard) if heard < 48_000 => {}
                Some(_) => break,
                None => {
                    println!("no device");
                    return;
                }
            }
            assert!(
                since.elapsed() < Duration::from_secs(4),
                "{:?}",
                sounds.heard()
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(since.elapsed() > Duration::from_millis(900));
        sounds.pause(true);
        thread::sleep(Duration::from_millis(300));
        let heard = sounds.heard();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(sounds.heard(), heard, "paused");
    }

    #[test]
    fn the_volume_changes_the_samples() {
        let mut samples = Vec::new();
        for s in [1000i16, -1000, i16::MIN] {
            samples.extend(s.to_le_bytes());
        }
        let at = |volume| {
            let mut samples = samples.clone();
            louder(&mut samples, volume);
            let pairs = samples.as_chunks::<2>().0;
            pairs
                .iter()
                .map(|s| i16::from_le_bytes(*s))
                .collect::<Vec<_>>()
        };
        assert_eq!(at(1.0), [1000, -1000, i16::MIN]);
        assert_eq!(at(0.5), [250, -250, i16::MIN / 4]);
        assert_eq!(at(0.0), [0, 0, 0]);
    }
}

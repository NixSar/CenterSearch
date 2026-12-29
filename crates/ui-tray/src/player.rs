//! A video as the preview pane plays it, without the drawing and the sound
//! device, so it can be tested without either.
//!
//! The program that reads the file makes pictures and sound a little ahead,
//! as they are asked for. What is heard is the clock; without sound, the
//! time that passes is.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use preview::Ask;

use crate::preview_pane::Picture;

/// Asked for this far ahead, in milliseconds, a step at a time.
const AHEAD: u64 = 300;
const STEP: u64 = 150;
/// Not drawn for this long, the window was hidden or stood still: the video
/// is paused.
const AWAY: Duration = Duration::from_secs(1);
/// Looked at again this soon while it plays and nothing is due.
const SOON: Duration = Duration::from_millis(30);

/// Where the sound goes. Dropped, it is silent at once.
pub trait Sounds {
    /// More to play: 48,000 samples a second of 16 bits, left and right in
    /// turn.
    fn add(&mut self, samples: Vec<u8>);
    fn pause(&mut self, paused: bool);
    /// From 0 to 1.
    fn volume(&mut self, volume: f32);
    /// How many samples were heard; `None` when there is no device.
    fn heard(&self) -> Option<u64>;
    /// The device went away after it had played.
    fn gone(&self) -> bool;
}

pub type StartSounds = Box<dyn Fn() -> Box<dyn Sounds>>;

/// The time without sound.
#[derive(Default)]
struct Watch {
    /// Milliseconds that passed before `since`.
    before: f64,
    since: Option<Instant>,
}

impl Watch {
    fn passed(&self, now: Instant) -> f64 {
        let on = self
            .since
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
        self.before + on * 1000.0
    }

    fn set(&mut self, passed: f64, on: bool, now: Instant) {
        self.before = passed;
        self.since = on.then_some(now);
    }
}

pub struct Player {
    sounds: Option<Box<dyn Sounds>>,
    volume: f32,
    /// Counts the places gone to: what was made for an earlier one is
    /// passed over.
    run: u32,
    /// Where the run began, in milliseconds.
    from: u64,
    playing: bool,
    watch: Watch,
    /// Pictures and sound are here up to this time; `None` before the first
    /// picture of the run.
    here: Option<u64>,
    asked: bool,
    over: Option<u64>,
    pictures: VecDeque<(u64, Picture)>,
    room: (u32, u32),
    last: Option<Instant>,
}

impl Player {
    pub fn new(volume: f32) -> Self {
        Self {
            sounds: None,
            volume,
            run: 0,
            from: 0,
            playing: false,
            watch: Watch::default(),
            here: None,
            asked: false,
            over: None,
            pictures: VecDeque::new(),
            room: (1, 1),
            last: None,
        }
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// It stopped because the sound device went away.
    pub fn sound_gone(&self) -> bool {
        self.sounds.as_ref().is_some_and(|s| s.gone())
    }

    /// The place shown, in milliseconds.
    pub fn at(&self, now: Instant) -> u64 {
        let Some(here) = self.here else {
            return self.from;
        };
        let heard = self.sounds.as_ref().and_then(|s| s.heard());
        let passed = heard.map_or_else(|| self.watch.passed(now) as u64, |n| n / 48);
        (self.from + passed).min(self.over.unwrap_or(here))
    }

    /// The end is shown.
    pub fn ended(&self, now: Instant) -> bool {
        self.over.is_some_and(|over| self.at(now) >= over)
    }

    /// Goes to a place.
    pub fn go(&mut self, at: u64, room: (u32, u32), now: Instant) -> Ask {
        self.run += 1;
        self.from = at;
        self.here = None;
        self.asked = true;
        self.over = None;
        self.pictures.clear();
        self.sounds = None;
        self.watch.set(0.0, false, now);
        self.room = room;
        Ask::Go {
            run: self.run,
            at,
            width: room.0,
            height: room.1,
        }
    }

    /// Plays or pauses. At the end it begins anew, and where the sound
    /// device went away it goes on with the one there is now: then there is
    /// something to ask for.
    pub fn play(&mut self, on: bool, now: Instant) -> Option<Ask> {
        self.playing = on;
        self.last = Some(now);
        if on && self.ended(now) {
            return Some(self.go(0, self.room, now));
        }
        if on && self.sound_gone() {
            return Some(self.go(self.at(now), self.room, now));
        }
        self.run_clock(now);
        None
    }

    fn run_clock(&mut self, now: Instant) {
        let on = self.playing && self.here.is_some();
        self.watch.set(self.watch.passed(now), on, now);
        if let Some(sounds) = &mut self.sounds {
            sounds.pause(!on);
        }
    }

    pub fn volume(&mut self, volume: f32) {
        self.volume = volume;
        if let Some(sounds) = &mut self.sounds {
            sounds.volume(volume);
        }
    }

    pub fn on_picture(&mut self, run: u32, at: u64, picture: Picture) {
        if run == self.run {
            self.pictures.push_back((at, picture));
        }
    }

    pub fn on_sound(&mut self, run: u32, samples: Vec<u8>, start: &StartSounds) {
        if run != self.run {
            return;
        }
        let (playing, volume) = (self.playing, self.volume);
        let sounds = self.sounds.get_or_insert_with(|| {
            let mut sounds = start();
            sounds.volume(volume);
            sounds.pause(!playing);
            sounds
        });
        sounds.add(samples);
    }

    /// Everything up to `until` is here; `over`: the video ends there.
    pub fn on_ready(&mut self, run: u32, until: u64, over: bool, now: Instant) {
        if run != self.run {
            return;
        }
        let first = self.here.is_none();
        self.asked = false;
        self.here = Some(until);
        if over {
            self.over = Some(until);
        }
        if first {
            self.run_clock(now);
        }
    }

    /// Called every frame: what to ask for, the picture that is due, and
    /// when to call again.
    pub fn frame(
        &mut self,
        room: (u32, u32),
        now: Instant,
    ) -> (Option<Ask>, Option<Picture>, Option<Duration>) {
        self.room = room;
        let last = self.last.replace(now);
        if self.playing && last.is_some_and(|t| now.saturating_duration_since(t) > AWAY) {
            // The time away does not count.
            let here = self.here.unwrap_or(self.from);
            let passed = self.watch.passed(last.unwrap_or(now));
            self.watch.before = passed.min((here - self.from.min(here)) as f64);
            self.watch.since = None;
            self.playing = false;
            self.run_clock(now);
        }
        let at = self.at(now);
        // Waiting for the next pictures stops the time.
        if self.playing && self.over.is_none() && self.here == Some(at) {
            self.watch.set((at - self.from) as f64, true, now);
        }
        if self.playing && (self.ended(now) || self.sound_gone()) {
            self.playing = false;
            self.run_clock(now);
        }
        let mut due = None;
        while self.pictures.front().is_some_and(|(t, _)| *t <= at) {
            due = self.pictures.pop_front();
        }
        // The first one of a run is shown at once.
        if due.is_none() && at == self.from && self.pictures.len() == 1 && self.here.is_some() {
            due = self.pictures.pop_front();
        }
        let mut ask = None;
        if let Some(here) = self.here
            && self.playing
            && !self.asked
            && self.over.is_none()
            && here < at + AHEAD
        {
            self.asked = true;
            ask = Some(Ask::More {
                run: self.run,
                now: at,
                until: here.max(at) + STEP,
                width: room.0,
                height: room.1,
            });
        }
        let again = self.playing.then(|| {
            let next = self.pictures.front().map(|(t, _)| t.saturating_sub(at));
            next.map_or(SOON, |ms| Duration::from_millis(ms).min(SOON))
        });
        (ask, due.map(|(_, picture)| picture), again)
    }
}

#[cfg(test)]
#[path = "player_tests.rs"]
mod tests;

use std::cell::RefCell;
use std::rc::Rc;

use super::*;

#[derive(Default)]
struct Heard {
    /// `None`: no device.
    samples: Option<u64>,
    added: usize,
    paused: bool,
    volume: f32,
    ended: bool,
    gone: bool,
}

struct FakeSounds(Rc<RefCell<Heard>>);

impl Sounds for FakeSounds {
    fn add(&mut self, samples: Vec<u8>) {
        self.0.borrow_mut().added += samples.len();
    }
    fn pause(&mut self, paused: bool) {
        self.0.borrow_mut().paused = paused;
    }
    fn volume(&mut self, volume: f32) {
        self.0.borrow_mut().volume = volume;
    }
    fn heard(&self) -> Option<u64> {
        self.0.borrow().samples
    }
    fn gone(&self) -> bool {
        self.0.borrow().gone
    }
}

impl Drop for FakeSounds {
    fn drop(&mut self) {
        self.0.borrow_mut().ended = true;
    }
}

const ROOM: (u32, u32) = (10, 10);

fn picture(number: u64) -> Picture {
    Picture {
        number,
        width: 1,
        height: 1,
        pixels: vec![0; 3],
    }
}

struct Test {
    player: Player,
    now: Instant,
    shown: Vec<u64>,
    asks: Vec<Ask>,
}

impl Test {
    /// Played from `at`, its first picture here.
    fn playing(at: u64) -> Self {
        let now = Instant::now();
        let mut player = Player::new(0.5);
        player.go(at, ROOM, now);
        player.on_picture(1, at, picture(at));
        player.on_ready(1, at, false, now);
        player.play(true, now);
        Self {
            player,
            now,
            shown: Vec::new(),
            asks: Vec::new(),
        }
    }

    fn frame(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        let (ask, due, _) = self.player.frame(ROOM, self.now);
        self.asks.extend(ask);
        self.shown.extend(due.map(|p| p.number));
    }

    /// Pictures each 50 ms up to `until`.
    fn made(&mut self, run: u32, from: u64, until: u64) {
        for at in (from..until).step_by(50) {
            self.player.on_picture(run, at, picture(at));
        }
        self.player.on_ready(run, until, false, self.now);
    }

    fn at(&self) -> u64 {
        self.player.at(self.now)
    }
}

fn more(run: u32, now: u64, until: u64) -> Ask {
    let (width, height) = ROOM;
    Ask::More {
        run,
        now,
        until,
        width,
        height,
    }
}

#[test]
fn pictures_are_shown_at_their_time_and_more_is_asked_for_ahead() {
    let mut t = Test::playing(1000);
    t.frame(0);
    assert_eq!(t.shown, [1000]);
    assert_eq!(t.asks, [more(1, 1000, 1150)]);
    t.made(1, 1000, 1150);
    t.frame(60);
    assert_eq!((t.shown.last(), t.at()), (Some(&1050), 1060));
    assert_eq!(
        t.asks.last(),
        Some(&more(1, 1060, 1300)),
        "from what is here"
    );
    // Not again before that is here; the time waits for it.
    t.frame(200);
    assert_eq!((t.asks.len(), t.at()), (2, 1150));
    t.made(1, 1150, 1300);
    t.frame(10);
    assert_eq!(t.at(), 1160);
    // Paused, it stays.
    t.player.play(false, t.now);
    t.frame(100);
    t.frame(100);
    assert_eq!(t.at(), 1160);
}

#[test]
fn what_is_heard_is_the_clock_and_another_place_is_silent_at_once() {
    let heard = Rc::new(RefCell::new(Heard {
        samples: Some(0),
        ..Heard::default()
    }));
    let given = Rc::clone(&heard);
    let start: StartSounds = Box::new(move || Box::new(FakeSounds(Rc::clone(&given))));
    let mut t = Test::playing(1000);
    t.frame(0);
    t.player.on_sound(1, vec![0; 28_800], &start);
    t.made(1, 1000, 1150);
    assert!(!heard.borrow().paused && heard.borrow().volume == 0.5);
    t.frame(500);
    assert_eq!(t.at(), 1000, "nothing was heard yet");
    heard.borrow_mut().samples = Some(4800);
    t.frame(1);
    assert_eq!((t.at(), t.shown.last()), (1100, Some(&1100)));
    t.player.volume(0.2);
    assert_eq!(heard.borrow().volume, 0.2);
    t.player.play(false, t.now);
    assert!(heard.borrow().paused);
    t.player.go(5000, ROOM, t.now);
    assert!(heard.borrow().ended);
    assert_eq!(t.at(), 5000);
    // What was made for the place before is passed over.
    t.player.on_sound(1, vec![0; 8], &start);
    t.made(1, 1150, 1300);
    t.frame(1);
    assert_eq!((heard.borrow().added, t.at()), (28_800, 5000));
}

#[test]
fn without_a_device_the_time_that_passes_is_the_clock() {
    let heard = Rc::new(RefCell::new(Heard::default()));
    let start: StartSounds = Box::new(move || Box::new(FakeSounds(Rc::clone(&heard))));
    let mut t = Test::playing(0);
    t.player.on_sound(1, vec![0; 28_800], &start);
    t.made(1, 0, 150);
    t.frame(70);
    assert_eq!(t.at(), 70);
}

#[test]
fn it_stops_at_the_end_and_then_begins_anew() {
    let mut t = Test::playing(900);
    t.player.on_ready(1, 1000, true, t.now);
    t.frame(300);
    assert!(!t.player.playing());
    assert_eq!((t.at(), t.asks.len()), (1000, 0));
    let ask = t.player.play(true, t.now);
    assert!(matches!(ask, Some(Ask::Go { run: 2, at: 0, .. })));
    assert!(t.player.playing());
}

#[test]
fn a_window_that_was_hidden_shows_it_paused_where_it_was() {
    let mut t = Test::playing(0);
    t.made(1, 0, 150);
    t.frame(100);
    t.frame(5000);
    assert!(!t.player.playing());
    assert_eq!(t.at(), 100);
}

#[test]
fn it_stops_when_the_sound_device_goes_away_and_goes_on_from_there() {
    let mut t = Test::playing(1000);
    let heard = Rc::new(RefCell::new(Heard {
        samples: Some(0),
        ..Heard::default()
    }));
    let device = Rc::clone(&heard);
    let start: StartSounds = Box::new(move || Box::new(FakeSounds(Rc::clone(&device))));
    t.player.on_sound(1, vec![0; 8], &start);
    t.made(1, 1000, 1300);
    heard.borrow_mut().samples = Some(4800);
    t.frame(100);
    assert!(t.player.playing() && !t.player.sound_gone());
    heard.borrow_mut().gone = true;
    t.frame(100);
    assert!(!t.player.playing() && t.player.sound_gone());
    assert_eq!(t.at(), 1100);
    let ask = t.player.play(true, t.now);
    assert!(
        matches!(
            ask,
            Some(Ask::Go {
                run: 2,
                at: 1100,
                ..
            })
        ),
        "{ask:?}"
    );
    assert!(t.player.playing() && !t.player.sound_gone());
}

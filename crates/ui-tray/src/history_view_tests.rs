use super::*;
use crate::history::Watch;
use std::time::Instant;

/// 2026-12-23 12:00 UTC.
const NOW: i64 = 1_798_027_200;
const DAY: i64 = 86_400;

fn history() -> History {
    let now = Instant::now();
    let mut h = History::default();
    for (t, at) in [
        ("old", NOW - 9 * DAY),
        ("tax", NOW - DAY),
        ("invoice", NOW - 3600),
    ] {
        let mut w = Watch::new(now);
        w.see(&mut h, t, true, now, at);
        w.used(&mut h, at);
    }
    h
}

fn saved(text: &str) -> bool {
    text == "tax"
}

struct Screen {
    ctx: egui::Context,
    pane: Pane,
    history: History,
    /// The pane, or the list under the search box.
    in_pane: bool,
}

impl Screen {
    fn new(in_pane: bool) -> Self {
        let mut s = Self {
            ctx: egui::Context::default(),
            pane: Pane::default(),
            history: history(),
            in_pane,
        };
        s.pane.open();
        s.frame(vec![]);
        s.frame(vec![]);
        s
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (Option<Did>, Vec<(String, Rect)>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))),
            events,
            ..egui::RawInput::default()
        };
        let mut did = None;
        let output = self.ctx.clone().run_ui(input, |ui| {
            did = if self.in_pane {
                let clock = Clock {
                    now: NOW,
                    offset_at: &|_| 0,
                };
                self.pane.show(ui, &self.history, &clock, &saved)
            } else {
                let at = pos2(4.0, 30.0);
                list(ui.ctx(), at, 280.0, &self.history, 10, Some(0), &saved)
            };
        });
        let drawn = output.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect())),
            _ => None,
        });
        (did, drawn.collect())
    }

    fn texts(&mut self) -> Vec<String> {
        self.frame(vec![]).1.into_iter().map(|(t, _)| t).collect()
    }

    /// Where a text is drawn.
    fn place(&mut self, text: &str) -> Rect {
        let drawn = self.frame(vec![]).1;
        let found = drawn.iter().find(|(t, _)| t == text);
        found.unwrap_or_else(|| panic!("{text}: {drawn:?}")).1
    }

    fn click(&mut self, pos: Pos2, button: egui::PointerButton) -> Option<Did> {
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        self.frame(vec![press(true)]);
        self.frame(vec![press(false)]).0
    }

    fn key(&mut self, key: Key) -> Option<Did> {
        let down = egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![down]).0
    }
}

const LEFT: egui::PointerButton = egui::PointerButton::Primary;
const RIGHT: egui::PointerButton = egui::PointerButton::Secondary;

#[test]
fn the_pane_groups_the_searches_by_day_with_their_times() {
    let texts = Screen::new(true).texts();
    let at = |t: &str| {
        let found = texts.iter().position(|x| x == t);
        found.unwrap_or_else(|| panic!("{t}: {texts:?}"))
    };
    let order = ["Today", "invoice", "Yesterday", "tax", "2026-12-14", "old"];
    assert!(order.map(at).is_sorted(), "{texts:?}");
    at("11:00");
    at("12:00");
}

#[test]
fn the_filter_narrows_and_the_keys_run_and_leave() {
    let mut s = Screen::new(true);
    assert!(s.pane.has_focus());
    assert_eq!(s.key(Key::Enter), None, "nothing picked");
    s.key(Key::ArrowDown);
    s.key(Key::ArrowDown);
    assert_eq!(s.key(Key::Enter), Some(Did::Run("tax".into())));
    assert!(s.pane.has_focus(), "it keeps the keyboard");
    s.frame(vec![egui::Event::Text("OL".into())]);
    let texts = s.texts();
    assert!(texts.contains(&"old".into()) && !texts.contains(&"tax".into()));
    s.key(Key::ArrowDown);
    assert_eq!(s.key(Key::Enter), Some(Did::Run("old".into())));
    assert_eq!(s.key(Key::Escape), Some(Did::Leave));
    assert!(!s.pane.has_focus());
}

#[test]
fn the_picked_line_stays_on_its_search_when_the_lines_move() {
    let mut s = Screen::new(true);
    s.key(Key::ArrowDown);
    s.key(Key::ArrowDown);
    // "tax" moves to the top, as a search made again does.
    let now = Instant::now();
    let mut w = Watch::new(now);
    w.see(&mut s.history, "tax", true, now, NOW);
    w.used(&mut s.history, NOW);
    assert_eq!(s.key(Key::Enter), Some(Did::Run("tax".into())));
    s.history.remove("tax");
    s.frame(vec![]);
    assert_eq!(s.key(Key::Enter), None);
}

#[test]
fn past_the_filter_field_the_keyboard_is_still_the_pane_s() {
    let mut s = Screen::new(true);
    s.key(Key::Tab);
    s.frame(vec![]);
    assert!(!s.pane.typing && s.pane.has_focus());
    assert_eq!(s.key(Key::Enter), Some(Did::Run("invoice".into())));
    assert_eq!(s.key(Key::Escape), Some(Did::Leave));
}

#[test]
fn escape_closes_an_open_menu_first() {
    let mut s = Screen::new(true);
    let line = s.place("invoice").center();
    s.click(line, RIGHT);
    s.place("Save search…");
    assert_eq!(s.key(Key::Escape), None);
    s.frame(vec![]);
    assert!(!s.texts().contains(&"Save search…".into()));
}

#[test]
fn a_line_runs_saves_and_is_removed() {
    let mut s = Screen::new(true);
    let line = s.place("invoice").center();
    let remove = pos2(300.0 - 8.0 - 2.0 - ICON_ROOM / 2.0, line.y);
    let star = remove - vec2(ICON_ROOM, 0.0);
    assert_eq!(s.click(line, LEFT), Some(Did::Run("invoice".into())));
    assert!(!s.pane.has_focus(), "a click gives the keyboard back");
    assert_eq!(s.click(star, LEFT), Some(Did::Save("invoice".into())));
    assert_eq!(s.click(remove, LEFT), Some(Did::Remove("invoice".into())));
    let clear = s.place("Clear history").center();
    assert_eq!(s.click(clear, LEFT), Some(Did::Clear));
}

#[test]
fn a_right_click_offers_to_save_or_to_edit_and_runs_nothing() {
    for in_pane in [true, false] {
        for (text, menu) in [("invoice", "Save search…"), ("tax", "Edit saved search…")] {
            let mut s = Screen::new(in_pane);
            let line = s.place(text).center();
            assert_eq!(s.click(line, RIGHT), None);
            s.frame(vec![]);
            let entry = s.place(menu).center();
            assert_eq!(s.click(entry, LEFT), Some(Did::Save(text.into())));
        }
    }
}

#[test]
fn the_list_runs_a_search_and_opens_the_pane() {
    let mut s = Screen::new(false);
    let line = s.place("old").center();
    assert_eq!(s.click(line, LEFT), Some(Did::Run("old".into())));
    let all = s.place("Show all history").center();
    assert_eq!(s.click(all, LEFT), Some(Did::ShowAll));
}

#[test]
fn an_empty_history_and_one_turned_off_say_so() {
    let mut s = Screen::new(true);
    s.history.clear();
    assert!(s.texts().contains(&"No searches yet.".into()));
    s.history.set_keep(false);
    let texts = s.texts();
    assert!(texts.contains(&"Search history is turned off.".into()));
    assert!(!s.pane.has_focus());
}

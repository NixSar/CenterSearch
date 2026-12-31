use super::*;
use crate::history::Watch;
use std::time::Instant;

fn history(newest_first: &[&str]) -> History {
    let now = Instant::now();
    let mut h = History::default();
    for t in newest_first.iter().rev() {
        let mut w = Watch::new(now);
        w.see(&mut h, t, true, now, 1);
        w.used(&mut h, 1);
    }
    h
}

/// The search box alone in a window that exists only in memory.
struct Screen {
    ctx: egui::Context,
    search_box: SearchBox,
    history: History,
    text: String,
    lit: bool,
    /// The mouse cursor, and where the row goes on after the box's icons.
    cursor: egui::CursorIcon,
    next: Rect,
    /// Something is open under the box, as the list is.
    list: bool,
    window_focused: bool,
}

/// Where that is.
const LIST: Rect = Rect::from_min_max(egui::pos2(20.0, 100.0), egui::pos2(220.0, 160.0));

impl Screen {
    fn new(newest_first: &[&str]) -> Self {
        let mut s = Self {
            ctx: egui::Context::default(),
            search_box: SearchBox::default(),
            history: history(newest_first),
            text: String::new(),
            lit: false,
            cursor: egui::CursorIcon::Default,
            next: Rect::NOTHING,
            list: false,
            window_focused: true,
        };
        s.frame(vec![], Some(Focus::End));
        s.frame(vec![], None);
        s
    }

    fn frame(&mut self, events: Vec<egui::Event>, focus: Option<Focus>) -> (Shown, String) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 200.0))),
            modifiers: events.iter().fold(Modifiers::NONE, |m, e| match e {
                egui::Event::Key { modifiers, .. } => *modifiers,
                _ => m,
            }),
            events,
            focused: self.window_focused,
            ..egui::RawInput::default()
        };
        let mut shown = None;
        let output = self.ctx.clone().run_ui(input, |ui| {
            ui.horizontal(|ui| {
                shown = Some(self.search_box.show(
                    ui,
                    400.0,
                    &self.text,
                    &self.history,
                    self.lit,
                    false,
                    focus,
                ));
                // Something else Tab could go to.
                self.next = ui.button("other").rect;
            });
            if self.list {
                egui::Area::new(Id::new("list"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(LIST.min)
                    .show(ui.ctx(), |ui| ui.allocate_space(LIST.size()));
            }
        });
        self.cursor = output.platform_output.cursor_icon;
        let shown = shown.unwrap();
        if let Some(t) = &shown.changed {
            self.text.clone_from(t);
        }
        let mut drawn = String::new();
        for s in &output.shapes {
            if let egui::Shape::Text(t) = &s.shape {
                drawn.push_str(t.galley.text());
                drawn.push('\n');
            }
        }
        (shown, drawn)
    }

    fn typed(&mut self, text: &str) -> String {
        self.frame(vec![egui::Event::Text(text.into())], None);
        self.frame(vec![], None).1
    }

    fn key(&mut self, key: Key) {
        self.frame(vec![down(key)], None);
    }

    /// Points at the middle of the box, its star, its "?" or the list.
    fn point(&mut self, at: At) -> egui::Pos2 {
        let rect = self.frame(vec![], None).0.rect;
        let step = icons::BUTTON + self.ctx.global_style().spacing.item_spacing.x;
        let first = rect.right() + step - icons::BUTTON / 2.0;
        let x = match at {
            At::Text => rect.center().x,
            At::Star => first,
            At::Help => first + step,
            At::List => LIST.center().x,
        };
        let y = match at {
            At::List => LIST.center().y,
            _ => rect.center().y,
        };
        let pos = egui::pos2(x, y);
        self.frame(vec![egui::Event::PointerMoved(pos)], None);
        self.frame(vec![], None);
        pos
    }

    fn click(&mut self, at: At) -> Shown {
        let pos = self.point(at);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![button(true)], None);
        self.frame(vec![button(false)], None).0
    }

    fn focused(&self) -> bool {
        self.ctx.memory(|m| m.has_focus(id()))
    }
}

#[derive(Debug, Clone, Copy)]
enum At {
    Text,
    Star,
    Help,
    List,
}

fn down(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn tab_and_the_right_arrow_take_the_grey_completion() {
    for key in [Key::Tab, Key::ArrowRight] {
        let mut s = Screen::new(&["invoice 2048", "invoice"]);
        assert!(s.typed("inv").contains("oice 2048\n"));
        s.key(key);
        assert_eq!(s.text, "invoice 2048", "{key:?}");
        s.typed("!");
        assert_eq!(s.text, "invoice 2048!", "the cursor is at the end");
        assert!(s.focused());
    }
}

#[test]
fn shift_and_tab_goes_back_and_takes_nothing() {
    let mut s = Screen::new(&["invoice"]);
    s.typed("inv");
    let mut back = down(Key::Tab);
    if let egui::Event::Key { modifiers, .. } = &mut back {
        *modifiers = Modifiers::SHIFT;
    }
    s.frame(vec![back], None);
    assert_eq!(s.text, "inv");
}

#[test]
fn inside_the_text_the_arrow_moves_and_nothing_is_completed() {
    let mut s = Screen::new(&["invoice 2048"]);
    s.typed("inv");
    s.key(Key::ArrowLeft);
    assert!(!s.frame(vec![], None).1.contains("oice"));
    s.key(Key::ArrowRight);
    assert_eq!(s.text, "inv");
    s.key(Key::ArrowRight);
    assert_eq!(s.text, "invoice 2048", "at the end again");
}

#[test]
fn without_a_completion_tab_goes_on() {
    let mut s = Screen::new(&["invoice"]);
    s.typed("x");
    s.key(Key::Tab);
    s.frame(vec![], None);
    assert!(!s.focused());
    assert_eq!(s.text, "x");
}

#[test]
fn the_star_is_there_with_a_search_and_can_be_clicked() {
    let mut s = Screen::new(&[]);
    assert!(!s.click(At::Star).star, "nothing to save");
    // The window gives the box the keyboard back.
    s.frame(vec![], Some(Focus::End));
    s.typed("tax");
    assert!(s.click(At::Star).star);
}

#[test]
fn the_star_and_the_question_mark_are_not_part_of_the_text() {
    use egui::CursorIcon::{Default, Text};
    let mut s = Screen::new(&[]);
    let places = (s.frame(vec![], None).0.rect, s.next);
    assert_eq!(places.0.width(), 400.0);
    for text in ["", "tax"] {
        s.typed(text);
        for (at, cursor) in [(At::Text, Text), (At::Star, Default), (At::Help, Default)] {
            s.point(at);
            assert_eq!(s.cursor, cursor, "{at:?} with {text:?}");
        }
        // Nothing moves when the star comes.
        assert_eq!((s.frame(vec![], None).0.rect, s.next), places);
    }
    let help = s.point(At::Help);
    assert!(help.x + icons::BUTTON / 2.0 < places.1.left());
}

#[test]
fn the_row_ends_at_the_edge_of_the_smallest_window() {
    let [wide, high] = crate::window_file::MIN_SIZE;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(wide, high))),
        ..egui::RawInput::default()
    };
    let (mut search_box, history) = (SearchBox::default(), History::default());
    let _ = egui::Context::default().run_ui(input, |ui| {
        let edge = ui.max_rect().right();
        ui.horizontal(|ui| {
            let width = SearchBox::width(ui, 4);
            let shown = search_box.show(ui, width, "tax", &history, false, false, None);
            assert!(shown.rect.width() > 200.0);
            let last = (0..4).map(|_| icons::button(ui, Icon::Settings, "", false));
            let last = last.last().unwrap().rect;
            assert!((last.right() - edge).abs() < 1.0, "{last} {edge}");
        });
    });
}

#[test]
fn arrows_and_enter_pick_from_the_list_and_escape_closes_it() {
    let h = history(&["a", "b"]);
    let mut b = SearchBox {
        opened: true,
        ..SearchBox::default()
    };
    assert!(b.list_open(" ", &h) && !b.list_open("a", &h));
    assert!(!b.list_open("", &History::default()));
    let press = |b: &mut SearchBox, k| b.press(k, "", None, 2, &h);
    assert_eq!(press(&mut b, Press::Enter), Outcome::Results);
    for at in [0, 1, 1] {
        assert_eq!(press(&mut b, Press::Down), Outcome::Nothing);
        assert_eq!(b.picked(), Some(at));
    }
    assert_eq!(press(&mut b, Press::Up), Outcome::Nothing);
    assert_eq!(press(&mut b, Press::Enter), Outcome::Run("a".into()));
    assert_eq!(press(&mut b, Press::Escape), Outcome::Nothing);
    assert!(!b.list_open("", &h));
    assert_eq!(b.press(Press::Escape, "", None, 0, &h), Outcome::Hide);
}

#[test]
fn the_list_opens_at_a_click_in_the_box_and_closes_at_one_outside() {
    let mut s = Screen::new(&["invoice", "tax"]);
    let open = |s: &Screen| s.search_box.list_open(&s.text, &s.history);
    assert!(s.focused() && !open(&s), "the cursor alone opens nothing");
    s.click(At::Text);
    assert!(open(&s));
    s.click(At::Help);
    assert!(!open(&s));
    s.frame(vec![], Some(Focus::End));
    assert!(!open(&s), "it stays closed");
    s.click(At::Text);
    assert!(open(&s));
    // Typed and deleted again.
    s.typed("x");
    s.key(Key::Backspace);
    s.frame(vec![], None);
    assert!(s.text.is_empty() && !open(&s));
    s.click(At::Text);
    // The window is shown anew.
    s.search_box.reset();
    s.frame(vec![], Some(Focus::All));
    assert!(s.focused() && !open(&s));
}

#[test]
fn a_click_on_the_list_does_not_close_it() {
    let mut s = Screen::new(&["invoice"]);
    s.list = true;
    s.click(At::Text);
    s.frame(vec![], None);
    s.click(At::List);
    assert!(s.search_box.list_open(&s.text, &s.history));
    s.list = false;
    s.frame(vec![], None);
    s.click(At::List);
    assert!(!s.search_box.list_open(&s.text, &s.history));
}

#[test]
fn another_window_in_front_closes_the_list() {
    let mut s = Screen::new(&["invoice"]);
    s.click(At::Text);
    s.window_focused = false;
    s.frame(vec![], None);
    s.window_focused = true;
    s.frame(vec![], None);
    assert!(!s.search_box.list_open(&s.text, &s.history));
}

#[test]
fn up_and_down_step_through_the_history_until_a_result_is_selected() {
    let h = history(&["b", "a"]);
    let mut b = SearchBox::default();
    let put = |t: &str| Outcome::Put(t.into());
    let press = |b: &mut SearchBox, k, t: &str, row| b.press(k, t, row, 0, &h);
    assert_eq!(press(&mut b, Press::Up, "x", None), put("b"));
    assert_eq!(press(&mut b, Press::Up, "b", None), put("a"));
    assert_eq!(press(&mut b, Press::Down, "a", None), put("b"));
    assert_eq!(press(&mut b, Press::Down, "b", None), put("x"));
    assert_eq!(press(&mut b, Press::Down, "x", None), Outcome::Results);
    // Enter ends the stepping: Down goes to the results.
    press(&mut b, Press::Up, "x", None);
    assert_eq!(press(&mut b, Press::Enter, "b", None), Outcome::Results);
    assert_eq!(press(&mut b, Press::Down, "b", None), Outcome::Results);
    assert_eq!(press(&mut b, Press::Up, "b", Some(3)), Outcome::Results);
}

#[test]
fn up_on_the_first_result_stays_with_the_results() {
    let h = history(&["b", "a"]);
    let mut b = SearchBox::default();
    for key in [Press::Up, Press::Up, Press::HeldUp, Press::HeldUp] {
        assert_eq!(b.press(key, "x", Some(0), 0, &h), Outcome::Results);
    }
}

#[test]
fn up_held_down_does_not_begin_the_history() {
    let h = history(&["b", "a"]);
    let mut b = SearchBox::default();
    let put = |t: &str| Outcome::Put(t.into());
    let press = |b: &mut SearchBox, k, t: &str, row| b.press(k, t, row, 0, &h);
    assert_eq!(press(&mut b, Press::HeldUp, "x", Some(1)), Outcome::Results);
    // The results are gone while the key is down.
    assert_eq!(press(&mut b, Press::HeldUp, "x", None), Outcome::Nothing);
    // Pressed anew it steps through the history, also held down.
    assert_eq!(press(&mut b, Press::Up, "x", None), put("b"));
    assert_eq!(press(&mut b, Press::HeldUp, "b", None), put("a"));
    // A result picked meanwhile ends that.
    assert_eq!(press(&mut b, Press::HeldUp, "a", Some(0)), Outcome::Results);
    assert_eq!(press(&mut b, Press::HeldUp, "a", None), Outcome::Nothing);
    // In the list under the empty box it goes up to the box.
    let mut b = SearchBox::default();
    b.press(Press::Down, "", None, 2, &h);
    b.press(Press::Down, "", None, 2, &h);
    for picked in [Some(0), None, None] {
        assert_eq!(b.press(Press::HeldUp, "", None, 2, &h), Outcome::Nothing);
        assert_eq!(b.picked(), picked);
    }
}

#[test]
fn the_question_mark_can_be_clicked_and_a_typed_one_is_text() {
    for text in ["", "invoice"] {
        let mut s = Screen::new(&["other"]);
        s.typed(text);
        let shown = s.click(At::Help);
        assert!(shown.help && !shown.star && shown.changed.is_none());
    }
    let mut s = Screen::new(&[]);
    assert!(!s.frame(vec![egui::Event::Text("?".into())], None).0.help);
    assert_eq!(s.text, "?");
}

#[test]
fn the_x_clears_the_box_and_the_typing_goes_on() {
    let mut s = Screen::new(&[]);
    let x = Id::new(CLEAR);
    s.frame(vec![], None);
    assert!(s.ctx.read_response(x).is_none(), "nothing to clear");
    let empty = s.frame(vec![], None).0.rect;
    s.typed("photo");
    let shown = s.frame(vec![], None).0;
    assert_eq!(shown.rect, empty, "the box stays as wide");
    let at = s.ctx.read_response(x).unwrap().rect.center();
    assert!(shown.rect.contains(at));
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    s.frame(vec![egui::Event::PointerMoved(at)], None);
    s.frame(vec![], None);
    assert_eq!(s.cursor, egui::CursorIcon::Default);
    s.frame(vec![button(true)], None);
    let (shown, _) = s.frame(vec![button(false)], None);
    assert_eq!(shown.changed.as_deref(), Some(""));
    s.frame(vec![], None);
    s.frame(vec![], None);
    assert!(s.ctx.read_response(x).is_none());
    s.typed("new");
    assert_eq!(s.text, "new");
}

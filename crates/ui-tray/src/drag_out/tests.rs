// Lists holding one range are meant here.
#![allow(clippy::single_range_in_vec_init)]

use super::*;
use core_protocol::message::{RowOpen, Timestamp};
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Sense, TouchPhase, pos2, vec2};
use std::time::Duration;

/// Takes the paths that do not hold "gone".
#[derive(Default)]
struct Fake {
    started: Vec<Vec<PathBuf>>,
    fails: bool,
    let_go: bool,
}

impl Start for Fake {
    type Files = Vec<PathBuf>;
    fn find(paths: Vec<PathBuf>) -> io::Result<Option<Self::Files>> {
        let there: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| !p.to_string_lossy().contains("gone"))
            .collect();
        Ok((!there.is_empty()).then_some(there))
    }
    fn start(&mut self, files: Self::Files) -> io::Result<bool> {
        if self.fails {
            return Err(io::Error::other("no"));
        }
        if self.let_go {
            return Ok(false);
        }
        self.started.push(files);
        Ok(true)
    }
}

fn row(name: &str) -> ResultRow {
    ResultRow {
        name: name.into(),
        folder: if cfg!(windows) { r"C:\a" } else { "/a" }.into(),
        size: 0,
        modified: Timestamp(0),
        created: Timestamp(0),
        is_dir: false,
        hidden: false,
        system: false,
        cut: false,
        offline: false,
        open: RowOpen::Own,
        line: None,
    }
}

fn path(name: &str) -> PathBuf {
    Path::new(&row(name).folder).join(name)
}

/// Pulls these rows with the button held until something comes of it.
fn pull(d: &mut DragOut<Fake>, rows: Vec<ResultRow>) -> Step {
    d.begin(std::iter::once(0..rows.len() as u32).collect(), 1);
    let (wake, woken) = mpsc::channel();
    let first = d.step(
        true,
        1,
        |_| Gathered::All(rows),
        move || wake.send(()).unwrap(),
    );
    if first != Step::Nothing {
        return first;
    }
    woken.recv_timeout(Duration::from_secs(10)).unwrap();
    d.step(true, 1, |_| panic!("gathered again"), || ())
}

#[test]
fn every_pulled_file_is_handed_over_once() {
    let mut d = DragOut::new(Fake::default());
    assert_eq!(pull(&mut d, vec![row("one"), row("two")]), Step::Started);
    assert_eq!(d.starter.started, [vec![path("one"), path("two")]]);
    // The same press starts no second drag.
    assert!(d.is_on());
    assert_eq!(d.step(true, 1, |_| Gathered::Gone, || ()), Step::Nothing);
    assert_eq!(d.step(false, 1, |_| Gathered::Gone, || ()), Step::Nothing);
    assert!(!d.is_on());
}

#[test]
fn files_that_cannot_be_used_are_left_out() {
    let mut d = DragOut::new(Fake::default());
    let mut offline = row("offline");
    offline.offline = true;
    let mut cut = row("cut");
    cut.cut = true;
    let rows = vec![offline.clone(), cut.clone(), row("gone"), row("here")];
    assert_eq!(pull(&mut d, rows), Step::Started);
    assert_eq!(d.starter.started, [vec![path("here")]]);
    assert_eq!(
        pull(&mut d, vec![offline, cut]),
        Step::Refused(NONE_USABLE.into())
    );
    assert_eq!(
        pull(&mut d, vec![row("gone")]),
        Step::Refused(NONE_THERE.into())
    );
    assert_eq!(d.starter.started.len(), 1);
}

#[test]
fn letting_go_before_the_files_are_in_drags_nothing() {
    let mut d = DragOut::new(Fake::default());
    d.begin(vec![0..1], 1);
    assert_eq!(d.step(true, 1, |_| Gathered::Waiting, || ()), Step::Nothing);
    assert!(d.is_on());
    assert_eq!(
        d.step(false, 1, |_| Gathered::Waiting, || ()),
        Step::Nothing
    );
    assert!(!d.is_on());
    assert_eq!(
        d.step(true, 1, |_| panic!("gathered"), || ()),
        Step::Nothing
    );
    assert!(d.starter.started.is_empty());
}

#[test]
fn letting_go_as_the_drag_starts_is_no_fault() {
    let mut d = DragOut::new(Fake::default());
    d.starter.let_go = true;
    assert_eq!(pull(&mut d, vec![row("one")]), Step::Nothing);
    assert!(d.starter.started.is_empty());
}

#[test]
fn a_changed_list_and_a_failed_start_are_said_once() {
    let mut d = DragOut::new(Fake::default());
    d.begin(vec![0..1], 1);
    let other = d.step(true, 2, |_| panic!("gathered"), || ());
    assert_eq!(other, Step::ListChanged);
    assert_eq!(d.step(true, 2, |_| Gathered::Gone, || ()), Step::Nothing);
    d.starter.fails = true;
    assert_eq!(
        pull(&mut d, vec![row("one")]),
        Step::Failed("The files could not be dragged: no.".into())
    );
    assert_eq!(d.step(true, 1, |_| Gathered::Gone, || ()), Step::Nothing);
}

/// A row in a list, as the results are drawn: what the frames made of the
/// events, the rows (pulled, clicked).
fn on_a_row(frames: Vec<Vec<Event>>) -> (Pull, Option<u32>) {
    in_list(1, None, frames)
}

/// The same with the list at `generation` by the time of the pull; the
/// press is on list 1. `found`: where the pressed file is then.
fn in_list(generation: u64, found: Option<u32>, frames: Vec<Vec<Event>>) -> (Pull, Option<u32>) {
    let ctx = egui::Context::default();
    let mut drag = DragOut::new(Fake::default());
    let mut seen = (Pull::No, None);
    for events in std::iter::once(vec![]).chain(frames) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            if seen.0 == Pull::No {
                seen.0 = drag.pulled(ui.ctx(), generation, |f| {
                    assert_eq!(f, Path::new("2.txt"));
                    found
                });
            }
            egui::ScrollArea::vertical().show_rows(ui, 20.0, 100, |ui, rows| {
                for i in rows {
                    let (_, r) = ui.allocate_exact_size(vec2(300.0, 20.0), Sense::CLICK);
                    if pressed(ui, &r) {
                        drag.press(i as u32, 1, Some(format!("{i}.txt").into()));
                    }
                    if r.clicked() {
                        seen.1 = Some(i as u32);
                    }
                }
            });
        });
    }
    seen
}

fn button(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn a_pull_is_told_from_a_click() {
    use PointerButton::{Primary, Secondary};
    let (at, near, far) = (pos2(50.0, 50.0), pos2(53.0, 50.0), pos2(80.0, 55.0));
    let press = |b| vec![Event::PointerMoved(at), button(at, b, true)];
    let to = |p| vec![Event::PointerMoved(p)];
    let release = |p, b| vec![button(p, b, false)];
    let left = |p| on_a_row(vec![press(Primary), to(p), release(p, Primary)]);
    assert_eq!(left(near), (Pull::No, Some(2)));
    assert_eq!(left(far), (Pull::Row(2), None));
    let right = vec![press(Secondary), to(far), release(far, Secondary)];
    assert_eq!(on_a_row(right).0, Pull::No);
    // Over the rows with no button.
    assert_eq!(on_a_row(vec![to(at), to(far)]), (Pull::No, None));
    // The list was refreshed since the press: the file is dragged from its
    // new row, or nothing is.
    let frames = || vec![press(Primary), to(far)];
    assert_eq!(in_list(2, Some(3), frames()), (Pull::Row(3), None));
    assert_eq!(in_list(2, None, frames()), (Pull::ListChanged, None));
}

#[test]
fn files_of_paired_computers_are_told_once_when_they_are_pulled() {
    let ctx = egui::Context::default();
    let mut drag = DragOut::new(Fake::default());
    let (at, near, far) = (pos2(50.0, 50.0), pos2(53.0, 50.0), pos2(80.0, 55.0));
    let mut told = Vec::new();
    for (i, to) in [at, near, far, far].into_iter().enumerate() {
        let mut events = vec![Event::PointerMoved(to)];
        if i == 0 {
            events.push(button(at, PointerButton::Primary, true));
            drag.press_paired(vec![Item::of("laptop", &row("plan.txt"))]);
        }
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            let items = drag.pulled_paired(ui.ctx());
            told.push(items.map(|items| items.len()));
        });
    }
    assert_eq!(told, [None, None, Some(1), None]);
    let (wake, woken) = mpsc::channel();
    let begun = drag.begin_with(
        || Ok(Some(vec!["a".into()])),
        move || wake.send(()).unwrap(),
    );
    assert_eq!(begun, Step::Nothing);
    woken.recv_timeout(Duration::from_secs(10)).unwrap();
    let step = drag.step(true, 9, |_| panic!("gathered"), || ());
    assert_eq!(step, Step::Started);
    assert_eq!(drag.starter.started, [vec![PathBuf::from("a")]]);
}

#[test]
fn a_finger_scrolls_and_drags_nothing() {
    let (at, far) = (pos2(50.0, 80.0), pos2(50.0, 20.0));
    let touch = |phase, pos| Event::Touch {
        device_id: egui::TouchDeviceId(1),
        id: egui::TouchId(1),
        phase,
        pos,
        force: None,
    };
    let frames = vec![
        vec![
            touch(TouchPhase::Start, at),
            Event::PointerMoved(at),
            button(at, PointerButton::Primary, true),
        ],
        vec![touch(TouchPhase::Move, far), Event::PointerMoved(far)],
    ];
    assert_eq!(on_a_row(frames), (Pull::No, None));
}

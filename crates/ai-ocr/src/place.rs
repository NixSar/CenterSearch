//! What OCR runs on: the first of NPU, GPU and CPU that can be used, and
//! back to a better one as soon as that can be used again.

use std::time::{Duration, Instant};

/// How often a better place is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);

const NO_MODEL: &str = "No model file is loaded.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Npu,
    Gpu,
    Cpu,
}

/// The places in the order they are tried, by the settings "Prefer NPU" and
/// "Prefer GPU". One that is not ticked is never used.
pub fn order(npu: bool, gpu: bool) -> Vec<Place> {
    [
        npu.then_some(Place::Npu),
        gpu.then_some(Place::Gpu),
        Some(Place::Cpu),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The models, loaded at the first of the places that takes them.
pub struct Placed<E> {
    order: Vec<Place>,
    at: usize,
    engine: Option<E>,
    looked: Instant,
}

impl<E> Placed<E> {
    pub fn new(order: Vec<Place>) -> Self {
        Self {
            order,
            at: 0,
            engine: None,
            looked: Instant::now(),
        }
    }

    pub fn engine(&self) -> Result<&E, String> {
        self.engine.as_ref().ok_or(NO_MODEL.into())
    }

    /// Where the models are loaded.
    pub fn place(&self) -> Option<Place> {
        self.engine.as_ref().map(|_| self.order[self.at])
    }

    /// Takes another order. `true`: the models are to be loaded again, as
    /// they are not loaded or a place up to theirs is another one.
    pub fn reorder(&mut self, order: Vec<Place>) -> bool {
        let same = self.order.iter().take(self.at + 1);
        let stays = same.eq(order.iter().take(self.at + 1));
        self.order = order;
        !stays || self.engine.is_none()
    }

    /// Loads the models at the first place that takes them.
    pub fn load(&mut self, load: &dyn Fn(Place) -> Result<E, String>) -> Result<(), String> {
        self.load_from(0, load)
    }

    /// The same from the place number `from` on. The error is the last
    /// place's.
    fn load_from(
        &mut self,
        from: usize,
        load: &dyn Fn(Place) -> Result<E, String>,
    ) -> Result<(), String> {
        self.engine = None;
        self.looked = Instant::now();
        let mut why = NO_MODEL.to_owned();
        for at in from..self.order.len() {
            match load(self.order[at]) {
                Ok(engine) => {
                    self.at = at;
                    self.engine = Some(engine);
                    return Ok(());
                }
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    /// Goes back to a better place when one takes the models again.
    pub fn look_again(&mut self, now: Instant, load: &dyn Fn(Place) -> Result<E, String>) {
        if self.engine.is_none() || now.saturating_duration_since(self.looked) < LOOK_EVERY {
            return;
        }
        self.looked = now;
        for at in 0..self.at {
            if let Ok(engine) = load(self.order[at]) {
                self.at = at;
                self.engine = Some(engine);
                return;
            }
        }
    }

    /// Does the work with the models. After a fault they are loaded again,
    /// once, and after a second one at the next place. An error is a fault
    /// that stays at the last one.
    pub fn run<T>(
        &mut self,
        load: &dyn Fn(Place) -> Result<E, String>,
        mut work: impl FnMut(&E) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut anew = true;
        loop {
            let why = match work(self.engine()?) {
                Ok(done) => return Ok(done),
                Err(why) => why,
            };
            let was = self.at;
            let from = if anew { was } else { was + 1 };
            if from == self.order.len() {
                return Err(why);
            }
            self.load_from(from, load)?;
            anew = self.at != was;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::Place::{Cpu, Gpu, Npu};
    use super::*;

    /// Places that take the models or do not, and what was tried.
    #[derive(Default)]
    struct Computer {
        missing: RefCell<Vec<Place>>,
        tried: RefCell<Vec<Place>>,
    }

    impl Computer {
        fn without(missing: &[Place]) -> Self {
            let computer = Self::default();
            computer.lose(missing);
            computer
        }

        fn lose(&self, missing: &[Place]) {
            *self.missing.borrow_mut() = missing.to_vec();
        }

        fn load(&self, place: Place) -> Result<Place, String> {
            self.tried.borrow_mut().push(place);
            match self.missing.borrow().contains(&place) {
                true => Err(format!("no {place:?}")),
                false => Ok(place),
            }
        }

        fn tried(&self) -> Vec<Place> {
            self.tried.take()
        }
    }

    fn placed(npu: bool, gpu: bool) -> Placed<Place> {
        Placed::new(order(npu, gpu))
    }

    #[test]
    fn only_what_is_ticked_is_tried_and_the_cpu_is_always_last() {
        assert_eq!(order(true, true), [Npu, Gpu, Cpu]);
        assert_eq!(order(false, true), [Gpu, Cpu]);
        assert_eq!(order(true, false), [Npu, Cpu]);
        assert_eq!(order(false, false), [Cpu]);
    }

    #[test]
    fn the_first_place_that_can_be_used_takes_the_models() {
        for (missing, takes) in [(&[][..], Npu), (&[Npu], Gpu), (&[Npu, Gpu], Cpu)] {
            let computer = Computer::without(missing);
            let mut placed = placed(true, true);
            assert_eq!(placed.place(), None);
            placed.load(&|p| computer.load(p)).unwrap();
            assert_eq!(placed.place(), Some(takes), "without {missing:?}");
        }
        let computer = Computer::without(&[Gpu, Cpu]);
        let mut placed = placed(false, true);
        let why = placed.load(&|p| computer.load(p)).unwrap_err();
        assert_eq!((why.as_str(), placed.place()), ("no Cpu", None));
    }

    #[test]
    fn a_fault_is_tried_once_more_and_then_the_next_place_goes_on() {
        let computer = Computer::default();
        let mut placed = placed(true, true);
        placed.load(&|p| computer.load(p)).unwrap();
        computer.tried();

        // It passes when the models are loaded anew.
        let mut faults = 1;
        let read = placed.run(&|p| computer.load(p), |on| match faults {
            0 => Ok(*on),
            _ => {
                faults -= 1;
                Err("fault".into())
            }
        });
        assert_eq!((read, computer.tried()), (Ok(Npu), vec![Npu]));

        // It stays: the picture is read further down.
        let read = placed.run(&|p| computer.load(p), |on| match on {
            Cpu => Ok(*on),
            _ => Err("fault".into()),
        });
        assert_eq!(read, Ok(Cpu));
        assert_eq!(computer.tried(), [Npu, Gpu, Gpu, Cpu]);
        assert_eq!(placed.place(), Some(Cpu));

        let read: Result<(), _> = placed.run(&|p| computer.load(p), |_| Err("fault".into()));
        assert_eq!((read, computer.tried()), (Err("fault".into()), vec![Cpu]));
    }

    #[test]
    fn a_place_that_goes_away_leaves_the_work_to_the_next() {
        let computer = Computer::default();
        let mut placed = placed(false, true);
        placed.load(&|p| computer.load(p)).unwrap();
        computer.lose(&[Gpu]);
        let read = placed.run(&|p| computer.load(p), |on| match on {
            Cpu => Ok(()),
            _ => Err("fault".into()),
        });
        assert_eq!((read, placed.place()), (Ok(()), Some(Cpu)));
    }

    #[test]
    fn a_better_place_is_looked_for_every_five_minutes() {
        let computer = Computer::without(&[Npu, Gpu]);
        let mut placed = placed(true, true);
        placed.load(&|p| computer.load(p)).unwrap();
        computer.tried();
        let start = Instant::now();
        let minutes = |n: u64| start + Duration::from_secs(n * 60 + 1);

        computer.lose(&[Npu]);
        placed.look_again(minutes(4), &|p| computer.load(p));
        assert_eq!((placed.place(), computer.tried()), (Some(Cpu), vec![]));
        placed.look_again(minutes(5), &|p| computer.load(p));
        assert_eq!(placed.place(), Some(Gpu));
        assert_eq!(computer.tried(), [Npu, Gpu]);

        // Still missing: what works stays loaded.
        placed.look_again(minutes(10), &|p| computer.load(p));
        assert_eq!((placed.place(), computer.tried()), (Some(Gpu), vec![Npu]));
        computer.lose(&[]);
        placed.look_again(minutes(15), &|p| computer.load(p));
        assert_eq!(placed.place(), Some(Npu));
        computer.tried();
        placed.look_again(minutes(60), &|p| computer.load(p));
        assert_eq!(computer.tried(), [], "there is no better one");
    }

    #[test]
    fn a_setting_moves_the_models_only_when_it_changes_their_place() {
        let computer = Computer::default();
        let mut placed = placed(true, true);
        assert!(placed.reorder(order(true, true)), "not loaded yet");
        placed.load(&|p| computer.load(p)).unwrap();
        assert!(!placed.reorder(order(true, false)), "the NPU reads on");
        assert!(!placed.reorder(order(true, true)));
        assert!(placed.reorder(order(false, true)));
        placed.load(&|p| computer.load(p)).unwrap();
        assert!(!placed.reorder(order(false, true)));
        assert!(placed.reorder(order(false, false)));
    }
}

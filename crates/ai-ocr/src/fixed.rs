//! Models that take inputs of one fixed size only, as the NPU runs them: an
//! input is filled up to that size, and what the model says of the filling
//! is cut off. A model is loaded when it is first needed, as loading one
//! takes seconds.

use std::sync::{Arc, OnceLock};

use crate::lines::MODEL_SIDE;
use crate::read::LINE_HEIGHT;
use crate::sys::ncnn::{Net, Tensor};

/// A loaded model. Several threads may run it at the same time.
pub trait Model: Send + Sync {
    fn run(&self, input: &Tensor) -> Result<Tensor, String>;

    /// Loads what the first run would load, so that the work can be ended
    /// between two loads.
    fn prepare(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Model for Net {
    fn run(&self, input: &Tensor) -> Result<Tensor, String> {
        Net::run(self, input)
    }
}

/// Loads a model from its file's contents for inputs of one width and
/// height.
pub type Load = Arc<dyn Fn(&[u8], usize, usize) -> Result<Box<dyn Model>, String> + Send + Sync>;

/// The size of the text-line model's input, and of a reading model's:
/// width and height. One size for each model keeps the time short in which
/// a first picture loads them all.
pub const FINDER_SIZE: (usize, usize) = (MODEL_SIDE as usize, MODEL_SIDE as usize);
pub const READER_SIZE: (usize, usize) = (WIDEST, LINE_HEIGHT as usize);
/// The widest input of a reading model.
pub const WIDEST: usize = 1536;

/// What a model's answer is.
#[derive(Clone, Copy, PartialEq)]
pub enum Answer {
    /// One number for each pixel of the input.
    Map,
    /// Rows for the steps from left to right over the input.
    Steps,
}

/// A model in its one size.
pub struct Fixed {
    bytes: Vec<u8>,
    size: (usize, usize),
    answer: Answer,
    load: Load,
    /// The model once it is loaded, or why it could not be. It is not tried
    /// again: that takes seconds, and a picture may ask for every line.
    model: OnceLock<Result<Box<dyn Model>, String>>,
}

impl Fixed {
    pub fn new(bytes: &[u8], size: (usize, usize), answer: Answer, load: Load) -> Self {
        Self {
            bytes: bytes.to_vec(),
            size,
            answer,
            load,
            model: OnceLock::new(),
        }
    }

    fn model(&self) -> Result<&dyn Model, String> {
        self.model
            .get_or_init(|| (self.load)(&self.bytes, self.size.0, self.size.1))
            .as_deref()
            .map_err(Clone::clone)
    }
}

impl Model for Fixed {
    fn run(&self, input: &Tensor) -> Result<Tensor, String> {
        let (width, height) = self.size;
        let filled = filled(input, width, height)?;
        let answer = self.model()?.run(&filled)?;
        match self.answer {
            Answer::Map => corner(&answer, input.width, input.height),
            Answer::Steps => {
                let steps = (input.width * answer.height).div_ceil(width);
                corner(&answer, answer.width, steps)
            }
        }
    }

    fn prepare(&self) -> Result<(), String> {
        self.model().map(|_| ())
    }
}

/// The input in the top left corner of a larger one; the rest is 0: an even
/// mid grey, for the text-line model and the reading models alike.
fn filled(input: &Tensor, width: usize, height: usize) -> Result<Tensor, String> {
    if input.width > width || input.height > height {
        return Err("The model's input is too large.".into());
    }
    let plane = input.width * input.height;
    if plane == 0 || input.data.len() != plane * input.channels {
        return Err("The model's input has the wrong size.".into());
    }
    let mut data = vec![0.0f32; width * height * input.channels];
    for (from, to) in input
        .data
        .chunks(plane)
        .zip(data.chunks_mut(width * height))
    {
        for (from, to) in from.chunks(input.width).zip(to.chunks_mut(width)) {
            to[..input.width].copy_from_slice(from);
        }
    }
    Ok(Tensor {
        width,
        height,
        channels: input.channels,
        data,
    })
}

/// The top left corner of an answer.
fn corner(answer: &Tensor, width: usize, height: usize) -> Result<Tensor, String> {
    let plane = answer.width * answer.height;
    if width == 0
        || height == 0
        || width > answer.width
        || height > answer.height
        || answer.data.len() != plane * answer.channels
    {
        return Err("The model's answer has the wrong size.".into());
    }
    let mut data = Vec::with_capacity(width * height * answer.channels);
    for plane in answer.data.chunks(plane) {
        for row in plane.chunks(answer.width).take(height) {
            data.extend_from_slice(&row[..width]);
        }
    }
    Ok(Tensor {
        width,
        height,
        channels: answer.channels,
        data,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn tensor(width: usize, height: usize, channels: usize) -> Tensor {
        Tensor {
            width,
            height,
            channels,
            data: (1..=width * height * channels).map(|n| n as f32).collect(),
        }
    }

    /// Answers a map with its input, and a reading with one step for every
    /// 8 pixels of the input and two numbers in each.
    struct Fake(Answer);

    impl Model for Fake {
        fn run(&self, input: &Tensor) -> Result<Tensor, String> {
            Ok(match self.0 {
                Answer::Map => input.clone(),
                Answer::Steps => tensor(2, input.width / 8, 1),
            })
        }
    }

    fn fixed(answer: Answer, size: (usize, usize)) -> (Fixed, Arc<AtomicUsize>) {
        let loads = Arc::new(AtomicUsize::new(0));
        let count = loads.clone();
        let load: Load = Arc::new(move |bytes, width, _| {
            assert_eq!(bytes, b"model");
            count.fetch_add(1, Ordering::Relaxed);
            // Long enough for other threads to ask for it meanwhile.
            std::thread::sleep(std::time::Duration::from_millis(50));
            if width == 13 {
                return Err("It does not load.".into());
            }
            Ok(Box::new(Fake(answer)))
        });
        (Fixed::new(b"model", size, answer, load), loads)
    }

    #[test]
    fn a_map_comes_back_in_the_inputs_own_size() {
        let (model, _) = fixed(Answer::Map, (8, 6));
        for input in [tensor(3, 2, 3), tensor(8, 6, 1)] {
            assert_eq!(model.run(&input).unwrap(), input);
        }
    }

    #[test]
    fn the_steps_over_the_filling_are_cut_off() {
        let (model, _) = fixed(Answer::Steps, (64, 48));
        let answer = model.run(&tensor(20, 48, 3)).unwrap();
        // 20 pixels are 2.5 steps.
        assert_eq!((answer.width, answer.height), (2, 3));
        assert_eq!(answer.data, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(model.run(&tensor(64, 48, 3)).unwrap().height, 8);
    }

    #[test]
    fn a_model_is_loaded_once_when_it_is_first_needed() {
        let (model, loads) = fixed(Answer::Map, (8, 4));
        assert_eq!(loads.load(Ordering::Relaxed), 0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| model.run(&tensor(2, 2, 1)).unwrap());
            }
        });
        model.prepare().unwrap();
        model.run(&tensor(8, 1, 1)).unwrap();
        assert_eq!(loads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_model_that_does_not_load_is_not_tried_again() {
        let (model, loads) = fixed(Answer::Map, (13, 4));
        assert_eq!(model.prepare().unwrap_err(), "It does not load.");
        for _ in 0..3 {
            let error = model.run(&tensor(2, 2, 1)).unwrap_err();
            assert_eq!(error, "It does not load.");
        }
        assert_eq!(loads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_filling_is_zero() {
        let filled = filled(&tensor(2, 1, 2), 3, 2).unwrap();
        assert_eq!((filled.width, filled.height, filled.channels), (3, 2, 2));
        assert_eq!(
            filled.data,
            [1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn an_input_of_a_wrong_size_is_an_error_and_loads_nothing() {
        let (model, loads) = fixed(Answer::Map, (8, 4));
        for large in [tensor(9, 4, 1), tensor(8, 5, 1)] {
            let error = model.run(&large).unwrap_err();
            assert_eq!(error, "The model's input is too large.");
        }
        let mut short = tensor(4, 4, 1);
        short.data.pop();
        for wrong in [tensor(0, 0, 1), short] {
            let error = model.run(&wrong).unwrap_err();
            assert_eq!(error, "The model's input has the wrong size.");
        }
        assert_eq!(loads.load(Ordering::Relaxed), 0);
        assert!(corner(&tensor(2, 2, 1), 3, 1).is_err());
    }
}

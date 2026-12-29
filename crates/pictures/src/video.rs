//! A video for the preview pane: its picture from 10% into it, and played,
//! its pictures and sound a little ahead of what is shown. A file with sound
//! alone is music: its cover, and played.

use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use image::RgbImage;
use preview::{Ask, Told};

use crate::ffmpeg::{Film, Library, Next, RATE};
use crate::{Asks, Bytes, fit, fitted, music, show, tell};

/// The way from the place that can be read from to the 10% ends after this
/// long: the picture is then one from between.
const PATIENCE: Duration = Duration::from_millis(400);
/// A picture is drawn at least this often, also when all are late.
const LATE: Duration = Duration::from_millis(250);
/// Sound that is this little off its time is put on as it comes, in samples.
const LOOSE: i64 = RATE as i64 / 25;
/// Pixels of a picture while it is played, at most.
const MAX_PLAYED: u32 = 1920 * 1080;
/// Of sound given out at once, at most, in samples: a minute.
const MAX_SOUND: i64 = RATE as i64 * 60;
/// Of silence after the end, in microseconds: the sound is the clock, and a
/// device is told to have played only what lies before its own delay.
const AFTER: i64 = 500_000;
/// The way to a place gone to ends after this long.
const MAX_WAY: Duration = Duration::from_secs(3);
/// Pictures closer to each other than this are passed over: no screen needs
/// them. In microseconds.
const CLOSE: i64 = 15_000;

/// Whether the start of a file is that of an MPEG transport stream: packets
/// of one size that begin with the same byte. Text has no zeros.
pub fn is_stream(start: &[u8]) -> bool {
    start.contains(&0)
        && [(0, 188), (4, 192), (0, 204)].iter().any(|(first, size)| {
            let mut begins = start.iter().skip(*first).step_by(*size).take(5);
            begins.len() == 5 && begins.all(|b| *b == 0x47)
        })
}

/// One time it is played, from where it was gone to.
#[derive(Default)]
struct Run {
    number: u32,
    /// Where it began, in microseconds.
    from: i64,
    /// Pictures and sound were made up to here.
    until: i64,
    /// The kept picture is still to be drawn: it is of this time.
    next: Option<i64>,
    pictures_over: bool,
    sound_over: bool,
    /// Samples given out.
    given: i64,
    /// Samples decoded and not given out.
    ready: Vec<i16>,
    /// Sound decoded that begins later, at this sample.
    later: Option<(i64, Vec<i16>)>,
    drawn: Option<Instant>,
    /// The time of the picture drawn last.
    drawn_at: i64,
    /// Where the last picture ends, and the last sound.
    end: i64,
    sound_end: i64,
}

impl Run {
    /// The sound of the file is here up to the last sample.
    fn heard_to(&mut self) {
        let have = self.given + (self.ready.len() / 2) as i64;
        self.sound_end = self.from + have * 1_000_000 / i64::from(RATE);
    }
}

fn samples(time: i64) -> i64 {
    time.saturating_mul(i64::from(RATE)) / 1_000_000
}

fn milliseconds(time: i64) -> u64 {
    time.max(0) as u64 / 1000
}

pub fn run(file: Box<dyn Bytes>, ending: &str, asks: &Asks) -> Result<(), String> {
    let library = Library::beside_the_program()?;
    let mut film = Film::open(&library, file, ending)?;
    let mut cover = None;
    match film.facts {
        Some(facts) => {
            let sound = film.has_sound();
            tell(&Told::Video { facts, sound }, &[]);
        }
        None => {
            // One without anything that can be heard is told at once.
            if !matches!(film.next_sound(&mut Vec::new()), Next::At(..)) {
                return Err(film.why_none());
            }
            cover = music::cover(&film);
            let told = Told::Music {
                facts: music::facts(&film),
                cover: cover.is_some(),
            };
            tell(&told, &[]);
        }
    }
    let mut run = Run::default();
    let mut following = None;
    loop {
        let ask = match following.take() {
            Some(ask) => ask,
            None => match asks.recv() {
                Ok((ask, _)) => ask,
                Err(_) => return Ok(()),
            },
        };
        match ask {
            Ask::Show {
                width,
                height,
                as_jpeg,
                ..
            } => {
                if film.facts.is_none() {
                    if let Some(cover) = &cover {
                        show(0, &fitted(cover, width, height), Vec::new(), as_jpeg)?;
                    }
                    continue;
                }
                if !film.has_picture() {
                    first_picture(&mut film)?;
                }
                let picture = drawn(&mut film, (width, height), u32::MAX)?;
                show(0, &picture, Vec::new(), as_jpeg)?;
            }
            Ask::Go {
                run: number,
                at,
                width,
                height,
            } => {
                // The bar is dragged: only the last place counts.
                match asks.try_recv() {
                    Ok((ask @ Ask::Go { .. }, _)) => {
                        following = Some(ask);
                        continue;
                    }
                    Ok((ask, _)) => following = Some(ask),
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
                }
                let at = i64::try_from(at).unwrap_or(0).saturating_mul(1000);
                run = go(&mut film, number, at)?;
                if film.facts.is_some() {
                    picture(&mut film, &mut run, at, (width, height))?;
                }
                tell(
                    &Told::Ready {
                        run: number,
                        until: milliseconds(at),
                    },
                    &[],
                );
            }
            Ask::More {
                run: number,
                now,
                until,
                width,
                height,
            } if number == run.number => {
                let now = i64::try_from(now).unwrap_or(0).saturating_mul(1000);
                let until = i64::try_from(until).unwrap_or(0).saturating_mul(1000);
                more(&mut film, &mut run, now, until, (width, height))?;
            }
            _ => {}
        }
    }
}

fn drawn(film: &mut Film, room: (u32, u32), most: u32) -> Result<RgbImage, String> {
    let facts = film.facts.ok_or(preview::STOPPED)?;
    let (mut width, mut height) = fit(facts.width, facts.height, room);
    let pixels = f64::from(width) * f64::from(height);
    if pixels > f64::from(most) {
        let smaller = (f64::from(most) / pixels).sqrt();
        width = ((f64::from(width) * smaller) as u32).max(1);
        height = ((f64::from(height) * smaller) as u32).max(1);
    }
    film.draw(width, height, most != u32::MAX)
        .ok_or_else(|| preview::STOPPED.to_owned())
}

fn picture(film: &mut Film, run: &mut Run, at: i64, room: (u32, u32)) -> Result<(), String> {
    let picture = drawn(film, room, MAX_PLAYED)?;
    let told = Told::Frame {
        run: run.number,
        at: milliseconds(at),
        width: picture.width(),
        height: picture.height(),
    };
    tell(&told, picture.as_raw());
    run.drawn = Some(Instant::now());
    run.drawn_at = at;
    Ok(())
}

/// Keeps the picture from 10% into the video, or the nearest to it there is.
fn first_picture(film: &mut Film) -> Result<(), String> {
    let to = i64::try_from(film.length / 10).unwrap_or(0) * 1000;
    if to > 0 {
        film.seek(to);
    }
    let since = Instant::now();
    loop {
        match film.next_picture() {
            Next::At(_, end) if end <= to && since.elapsed() < PATIENCE => {}
            Next::At(..) => return Ok(()),
            _ => break,
        }
    }
    // Nothing from there on: an incomplete file may have its beginning.
    if !film.has_picture() {
        film.seek(0);
        film.next_picture();
    }
    if film.has_picture() {
        Ok(())
    } else {
        Err(film.why_none())
    }
}

/// Goes to a place: the picture shown then is kept.
fn go(film: &mut Film, number: u32, at: i64) -> Result<Run, String> {
    let gone = film.seek(at);
    let since = Instant::now();
    let mut run = Run {
        number,
        from: at,
        until: at,
        sound_over: !film.has_sound(),
        end: at,
        ..Run::default()
    };
    if film.facts.is_none() {
        run.pictures_over = true;
        return Ok(run);
    }
    loop {
        match film.next_picture() {
            // A file that cannot be gone about in is read on from where it is.
            Next::At(_, end) if end <= at && gone && since.elapsed() < MAX_WAY => {}
            Next::At(time, end) if end <= at => {
                // The times of the file do not lead there.
                film.is_at(at);
                run.end = at + (end - time);
                break;
            }
            Next::At(_, end) => {
                run.end = end;
                break;
            }
            Next::End => {
                run.pictures_over = true;
                break;
            }
            Next::NotNear => break,
        }
    }
    if film.has_picture() {
        Ok(run)
    } else {
        Err(film.why_none())
    }
}

/// Makes the pictures and the sound up to `until`; `now` is what is shown
/// and heard at this moment.
fn more(
    film: &mut Film,
    run: &mut Run,
    now: i64,
    until: i64,
    room: (u32, u32),
) -> Result<(), String> {
    let asked = Instant::now();
    if film.has_sound() {
        sound(film, run, until);
    }
    while !run.pictures_over {
        let at = match run.next.take() {
            Some(at) => at,
            None => match film.next_picture() {
                Next::At(at, end) => {
                    run.end = end;
                    at
                }
                Next::End => {
                    run.pictures_over = true;
                    break;
                }
                Next::NotNear => break,
            },
        };
        if at >= until {
            run.next = Some(at);
            break;
        }
        // One whose time is over is passed over.
        let late = at < now + asked.elapsed().as_micros() as i64;
        let close = (0..CLOSE).contains(&(at - run.drawn_at));
        if !late && !close || run.drawn.is_none_or(|then| then.elapsed() >= LATE) {
            picture(film, run, at, room)?;
        }
    }
    run.until = until;
    if run.pictures_over && run.sound_over {
        let end = run.end.max(run.sound_end);
        if end <= until {
            if film.has_sound() {
                sound(film, run, end.saturating_add(AFTER));
            }
            tell(
                &Told::Over {
                    run: run.number,
                    at: milliseconds(end),
                },
                &[],
            );
            return Ok(());
        }
    }
    tell(
        &Told::Ready {
            run: run.number,
            until: milliseconds(until),
        },
        &[],
    );
    Ok(())
}

/// Gives out the sound up to `until` without a gap: silence where the file
/// has none.
fn sound(film: &mut Film, run: &mut Run, until: i64) {
    let wanted = samples(until - run.from) - run.given;
    let wanted = wanted.clamp(0, MAX_SOUND) as usize * 2;
    while !run.sound_over && run.ready.len() < wanted {
        if let Some((from, mut piece)) = run.later.take() {
            let to = (from - run.given).max(0) as usize * 2;
            if to > wanted {
                run.later = Some((from, piece));
                break;
            }
            run.ready.resize(to, 0);
            run.ready.append(&mut piece);
            run.heard_to();
            continue;
        }
        let mut piece = Vec::new();
        match film.next_sound(&mut piece) {
            Next::At(at, _) => {
                let have = run.given + (run.ready.len() / 2) as i64;
                let off = samples(at - run.from) - have;
                if off < -LOOSE || run.given == 0 && run.ready.is_empty() && off < 0 {
                    // From before the place gone to.
                    let cut = (off.unsigned_abs() as usize * 2).min(piece.len());
                    piece.drain(..cut);
                } else if off > LOOSE {
                    run.later = Some((have + off, piece));
                    continue;
                }
                run.ready.append(&mut piece);
                run.heard_to();
            }
            Next::End => run.sound_over = true,
            Next::NotNear => break,
        }
    }
    // Silence goes on under the last pictures.
    if run.ready.len() < wanted {
        run.ready.resize(wanted, 0);
    }
    let rest = run.ready.split_off(wanted.min(run.ready.len()));
    let now = std::mem::replace(&mut run.ready, rest);
    if now.is_empty() {
        return;
    }
    run.given += (now.len() / 2) as i64;
    let bytes: Vec<u8> = now.iter().flat_map(|s| s.to_le_bytes()).collect();
    tell(&Told::Sound { run: run.number }, &bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_stream_is_told_from_text() {
        let mut stream = vec![0u8; 1024];
        for at in (0..1024).step_by(188) {
            stream[at] = 0x47;
        }
        assert!(is_stream(&stream));
        let blu_ray: Vec<u8> = (0..1024)
            .map(|i| if i % 192 == 4 { 0x47 } else { 0 })
            .collect();
        assert!(is_stream(&blu_ray));
        assert!(!is_stream(b"export const a = 1;\n".repeat(60).as_slice()));
        assert!(!is_stream(&[b'G'; 1024]) && !is_stream(&stream[..300]));
    }
}

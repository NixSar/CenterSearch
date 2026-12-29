//! The slow-worker flag.
//!
//! A worker is flagged as slow when more than a set share of its recent
//! tasks took far longer than its normal time, or when its average time
//! rose above twice its normal time (below half speed). The flag is a
//! notice: a flagged worker keeps running, and no task is ended for it. It
//! clears once speed recovers.
//!
//! All starting values live in [`HealthConfig`] and can be changed.

use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct HealthConfig {
    /// A task over this many times the normal time counts as late.
    pub late_factor: u32,
    /// Tasks measured before one can be late.
    pub min_samples: usize,
    /// How many recent tasks the flag looks at. The worker's normal time is
    /// the average of its first this-many tasks.
    pub window: usize,
    /// Flag when more than this share of recent tasks were late.
    pub max_late_share: f64,
    /// Flag when the recent average time is more than this many times the
    /// normal time.
    pub slowdown_factor: u32,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            late_factor: 5,
            min_samples: 5,
            window: 50,
            max_late_share: 0.2,
            slowdown_factor: 2,
        }
    }
}

impl HealthConfig {
    pub fn check(&self) -> Result<(), &'static str> {
        if self.late_factor < 1 || self.slowdown_factor < 1 {
            return Err("factors must be at least 1");
        }
        if self.window == 0 || self.min_samples == 0 || self.min_samples > self.window {
            return Err("sample counts must be at least 1, and no more than the window");
        }
        if !(0.0..=1.0).contains(&self.max_late_share) {
            return Err("share must be between 0 and 1");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FlagChange {
    /// The worker just became consistently slow. Speeds are tasks per minute.
    Raised {
        now_per_min: f32,
        normal_per_min: Option<f32>,
    },
    /// The worker is back to normal speed.
    Cleared,
}

#[derive(Debug, Clone, Copy)]
struct Record {
    took: Duration,
    late: bool,
}

/// Speed bookkeeping for one worker.
#[derive(Debug, Clone)]
pub struct WorkerHealth {
    config: HealthConfig,
    recent: VecDeque<Record>,
    early_sum: Duration,
    early_count: usize,
    normal: Option<Duration>,
    flagged: bool,
}

impl WorkerHealth {
    pub fn new(config: HealthConfig) -> Result<Self, &'static str> {
        config.check()?;
        Ok(Self {
            recent: VecDeque::with_capacity(config.window),
            config,
            early_sum: Duration::ZERO,
            early_count: 0,
            normal: None,
            flagged: false,
        })
    }

    /// Forget everything measured, for example after the worker's model
    /// changed. Clears the flag without reporting it.
    pub fn reset(&mut self) {
        self.recent.clear();
        self.early_sum = Duration::ZERO;
        self.early_count = 0;
        self.normal = None;
        self.flagged = false;
    }

    pub fn is_flagged(&self) -> bool {
        self.flagged
    }

    /// The worker's normal time per task, once its first `window` tasks have
    /// been measured.
    pub fn normal_time(&self) -> Option<Duration> {
        self.normal
    }

    /// Records how long a task took.
    ///
    /// Returns a change of the slow flag, if this task caused one.
    pub fn record_work(&mut self, took: Duration) -> Option<FlagChange> {
        let late = self
            .reference_time()
            .is_some_and(|normal| took > normal * self.config.late_factor);
        if self.recent.len() == self.config.window {
            self.recent.pop_front();
        }
        self.recent.push_back(Record { took, late });

        if self.normal.is_none() {
            self.early_sum += took;
            self.early_count += 1;
            if self.early_count == self.config.window {
                self.normal = Some(self.early_sum / self.early_count as u32);
            }
        }

        match (self.flagged, self.is_slow_now()) {
            (false, true) => {
                self.flagged = true;
                Some(FlagChange::Raised {
                    now_per_min: per_minute(self.recent_average()),
                    normal_per_min: self.normal.map(per_minute),
                })
            }
            (true, false) => {
                self.flagged = false;
                Some(FlagChange::Cleared)
            }
            _ => None,
        }
    }

    /// Normal time if known, else the average so far once there are enough
    /// samples.
    fn reference_time(&self) -> Option<Duration> {
        self.normal.or_else(|| {
            (self.early_count >= self.config.min_samples)
                .then(|| self.early_sum / self.early_count as u32)
        })
    }

    fn recent_average(&self) -> Duration {
        let n = self.recent.len().max(1) as u32;
        self.recent.iter().map(|r| r.took).sum::<Duration>() / n
    }

    fn is_slow_now(&self) -> bool {
        let late = self.recent.iter().filter(|r| r.late).count();
        if late as f64 > self.config.max_late_share * self.config.window as f64 {
            return true;
        }
        match self.normal {
            Some(normal) if self.recent.len() == self.config.window => {
                self.recent_average() > normal * self.config.slowdown_factor
            }
            _ => false,
        }
    }
}

fn per_minute(t: Duration) -> f32 {
    let secs = t.as_secs_f64().max(1e-6);
    (60.0 / secs) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn health() -> WorkerHealth {
        WorkerHealth::new(HealthConfig::default()).unwrap()
    }

    #[test]
    fn the_first_tasks_are_never_late() {
        let mut h = health();
        for took in [1, 60_000, 1, 600_000, 1] {
            assert_eq!(h.record_work(ms(took)), None);
        }
        assert!(h.recent.iter().all(|r| !r.late));
        for _ in 0..5 {
            h.record_work(ms(1));
        }
        h.record_work(ms(3_600_000));
        assert!(h.recent.back().unwrap().late);
    }

    #[test]
    fn normal_time_fixed_after_window() {
        let mut h = health();
        for _ in 0..49 {
            h.record_work(ms(1000));
        }
        assert_eq!(h.normal_time(), None);
        h.record_work(ms(1000));
        assert_eq!(h.normal_time(), Some(ms(1000)));
    }

    #[test]
    fn exactly_half_speed_is_not_flagged() {
        let mut h = health();
        for _ in 0..50 {
            h.record_work(ms(1000));
        }
        for _ in 0..50 {
            assert_eq!(h.record_work(ms(2000)), None);
        }
    }

    #[test]
    fn bad_settings_refused() {
        let good = HealthConfig::default;
        let bad = [
            HealthConfig {
                window: 0,
                ..good()
            },
            HealthConfig {
                min_samples: 0,
                ..good()
            },
            HealthConfig {
                min_samples: 51,
                ..good()
            },
            HealthConfig {
                max_late_share: f64::NAN,
                ..good()
            },
            HealthConfig {
                max_late_share: -0.1,
                ..good()
            },
            HealthConfig {
                late_factor: 0,
                ..good()
            },
        ];
        for c in bad {
            assert!(WorkerHealth::new(c.clone()).is_err(), "{c:?}");
        }
    }
}

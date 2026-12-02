//! Opt-in wall-clock measurement of completed updates and returned flips.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_INTERVALS: usize = 8192;

pub(crate) enum Event {
    Update,
    FlipReturn,
}

#[derive(Debug, Default)]
pub(crate) struct Pacing {
    active: AtomicBool,
    window: Mutex<Option<Window>>,
}

impl Pacing {
    pub(crate) fn start(&self, real: bool) -> Result<&'static str, &'static str> {
        let mut window = self.window.lock().map_err(|_| "pacing lock poisoned")?;
        if window.is_some() {
            return Err("pacing already started");
        }
        let mode = if real { "real" } else { "virtual" };
        *window = Some(Window::new(mode, Instant::now()));
        self.active.store(true, Ordering::Release);
        Ok(mode)
    }

    pub(crate) fn record(&self, event: Event) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        if let Ok(mut window) = self.window.lock()
            && let Some(window) = window.as_mut()
            && now >= window.start
        {
            window.record(event, now);
        }
    }

    pub(crate) fn stop(&self) -> Result<String, &'static str> {
        let (window, end) = {
            let mut window = self.window.lock().map_err(|_| "pacing lock poisoned")?;
            let window = window.take().ok_or("pacing has not started")?;
            self.active.store(false, Ordering::Release);
            (window, Instant::now())
        };
        Ok(window.report(end))
    }
}

#[derive(Debug)]
struct Window {
    mode: &'static str,
    start: Instant,
    updates: usize,
    flip_returns: usize,
    last_flip: Option<Instant>,
    intervals: Vec<Duration>,
}

impl Window {
    fn new(mode: &'static str, start: Instant) -> Self {
        Self {
            mode,
            start,
            updates: 0,
            flip_returns: 0,
            last_flip: None,
            intervals: Vec::with_capacity(MAX_INTERVALS),
        }
    }

    fn record(&mut self, event: Event, now: Instant) {
        match event {
            Event::Update => self.updates += 1,
            Event::FlipReturn => {
                self.flip_returns += 1;
                if let Some(last) = self.last_flip.replace(now)
                    && self.intervals.len() < MAX_INTERVALS
                {
                    self.intervals.push(now.duration_since(last));
                }
            }
        }
    }

    #[allow(clippy::cast_precision_loss)] // counts fit exactly in f64 in any practical window
    fn report(mut self, end: Instant) -> String {
        let seconds = end.duration_since(self.start).as_secs_f64();
        let rate = |n: f64| if seconds > 0.0 { n / seconds } else { 0.0 };
        let samples = self.intervals.len();
        let dropped = self.flip_returns.saturating_sub(1 + samples);
        self.intervals.sort_unstable();
        // the intervals past twice the median: the frames that missed their
        // budget by a whole frame (a first-use hitch, a stall)
        let median = self
            .intervals
            .get(samples.div_ceil(2).saturating_sub(1))
            .copied();
        let over2x = median.map_or(0, |m| self.intervals.iter().filter(|i| **i > m * 2).count());
        let max_ms = self.intervals.last().map_or(0.0, |m| m.as_secs_f64() * 1e3);
        let [p50, p95, p99] = [50, 95, 99].map(|p| {
            if samples == 0 {
                return "n/a".to_owned();
            }
            let ms = self.intervals[(p * samples).div_ceil(100) - 1].as_secs_f64() * 1e3;
            format!("{ms:.3}")
        });
        format!(
            "clock {} wall_ms {:.3} updates {} updates_per_s {:.3} \
             flip_returns {} flip_returns_per_s {:.3} flip_intervals {} dropped_intervals {} \
             flip_p50_ms {p50} flip_p95_ms {p95} flip_p99_ms {p99} flip_max_ms {max_ms:.3} flip_over_2x_p50 {over2x}",
            self.mode,
            seconds * 1e3,
            self.updates,
            rate(self.updates as f64),
            self.flip_returns,
            rate(self.flip_returns as f64),
            samples,
            dropped,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_wall_time_and_nearest_rank_flip_intervals() {
        let start = Instant::now();
        let mut window = Window::new("virtual", start);
        let mut now = start;
        window.record(Event::FlipReturn, now);
        for ms in (1..=100).rev() {
            now += Duration::from_millis(ms);
            window.record(Event::FlipReturn, now);
            window.record(Event::Update, now);
        }
        let report = window.report(start + Duration::from_secs(10));
        assert_eq!(
            report,
            "clock virtual wall_ms 10000.000 updates 100 updates_per_s 10.000 \
             flip_returns 101 flip_returns_per_s 10.100 flip_intervals 100 dropped_intervals 0 \
             flip_p50_ms 50.000 flip_p95_ms 95.000 flip_p99_ms 99.000 flip_max_ms 100.000 flip_over_2x_p50 0"
        );
    }

    #[test]
    fn counts_the_intervals_past_twice_the_median() {
        let start = Instant::now();
        let mut window = Window::new("real", start);
        let mut now = start;
        window.record(Event::FlipReturn, now);
        // 98 frames of 7 ms, one of 13 ms (under twice), two of 40 ms
        for ms in std::iter::repeat_n(7, 98).chain([13, 40, 40]) {
            now += Duration::from_millis(ms);
            window.record(Event::FlipReturn, now);
        }
        let report = window.report(now);
        assert!(
            report.ends_with("flip_max_ms 40.000 flip_over_2x_p50 2"),
            "{report}"
        );
    }

    #[test]
    fn reports_when_the_interval_limit_drops_samples() {
        let start = Instant::now();
        let mut window = Window::new("real", start);
        for i in 0..MAX_INTERVALS + 3 {
            let now = start + Duration::from_millis(u64::try_from(i).unwrap());
            window.record(Event::FlipReturn, now);
        }
        let report = window.report(start + Duration::from_secs(10));
        assert!(report.contains(&format!(
            "flip_intervals {MAX_INTERVALS} dropped_intervals 2"
        )));
        assert!(report.contains("flip_p50_ms 1.000 flip_p95_ms 1.000 flip_p99_ms 1.000"));
    }

    #[test]
    fn windows_are_explicit_and_do_not_share_intervals() {
        let pacing = Pacing::default();
        assert!(pacing.stop().is_err());
        assert_eq!(pacing.start(true), Ok("real"));
        assert!(pacing.start(false).is_err());
        pacing.record(Event::FlipReturn);
        assert!(pacing.stop().unwrap().contains("flip_returns 1 "));

        pacing.record(Event::FlipReturn);
        assert_eq!(pacing.start(false), Ok("virtual"));
        pacing.record(Event::FlipReturn);
        let report = pacing.stop().unwrap();
        assert!(report.starts_with("clock virtual "));
        assert!(report.contains("flip_returns 1 "));
        assert!(report.contains("flip_intervals 0 dropped_intervals 0"));
        assert!(report.contains("flip_p50_ms n/a flip_p95_ms n/a flip_p99_ms n/a"));
        assert!(report.ends_with("flip_max_ms 0.000 flip_over_2x_p50 0"));
    }
}

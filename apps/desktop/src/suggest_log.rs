//! With `QD_SUGGEST_LOG=1`, how long suggestions take goes to the log: from the edit (or `Cmd+I`)
//! to the frame that draws the menu, one line a menu. While names are still being read, the menu
//! shows what it has and the time keeps running: the line with `loading=false` is the time to the
//! full list. Numbers only.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const VARIABLE: &str = "QD_SUGGEST_LOG";

static ON: OnceLock<bool> = OnceLock::new();
static TIMING: Mutex<Timing> = Mutex::new(Timing::new());

pub fn on() -> bool {
    *ON.get_or_init(|| std::env::var_os(VARIABLE).is_some_and(|value| value == "1"))
}

/// The text changed, or `Cmd+I` asked: a menu may follow.
pub fn edited() {
    if on() {
        TIMING.lock().unwrap().edited(Instant::now());
    }
}

/// The menu was built and waits for its frame.
pub fn built(built: Built) {
    if on() {
        TIMING.lock().unwrap().built(built);
    }
}

/// A frame draws the menu.
pub fn drawn() {
    if !on() {
        return;
    }
    let line = TIMING.lock().unwrap().drawn(Instant::now());
    if let Some(line) = line {
        line.log();
    }
}

pub fn closed() {
    if on() {
        TIMING.lock().unwrap().closed();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Built {
    /// Working out what to offer, off the main thread.
    pub find: Duration,
    pub items: usize,
    /// Names are still being read.
    pub loading: bool,
}

struct Timing {
    since: Option<Instant>,
    built: Option<Built>,
}

impl Timing {
    const fn new() -> Self {
        Self {
            since: None,
            built: None,
        }
    }

    fn edited(&mut self, now: Instant) {
        self.since = Some(now);
        self.built = None;
    }

    fn built(&mut self, built: Built) {
        if self.since.is_some() {
            self.built = Some(built);
        }
    }

    fn drawn(&mut self, now: Instant) -> Option<Line> {
        let built = self.built.take()?;
        let since = if built.loading {
            self.since?
        } else {
            self.since.take()?
        };
        Some(Line {
            took: now.duration_since(since),
            built,
        })
    }

    fn closed(&mut self) {
        self.since = None;
        self.built = None;
    }
}

#[derive(Debug, PartialEq)]
struct Line {
    took: Duration,
    built: Built,
}

impl Line {
    fn log(&self) {
        let ms = |time: Duration| format!("{:.1}", time.as_secs_f64() * 1000.);
        tracing::info!(
            ms = ms(self.took),
            find_ms = ms(self.built.find),
            items = self.built.items,
            loading = self.built.loading,
            "suggest"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(items: usize, loading: bool) -> Built {
        Built {
            find: Duration::from_millis(1),
            items,
            loading,
        }
    }

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn one_line_a_menu_from_the_edit_to_its_frame() {
        let start = Instant::now();
        let mut timing = Timing::new();
        timing.edited(start);
        assert_eq!(timing.drawn(at(start, 2)), None);
        timing.built(built(12, false));
        let line = timing.drawn(at(start, 5)).unwrap();
        assert_eq!(line.took, Duration::from_millis(5));
        assert_eq!(line.built, built(12, false));
        // The frames after it draw the same menu.
        assert_eq!(timing.drawn(at(start, 21)), None);
    }

    #[test]
    fn the_time_runs_until_the_names_are_read() {
        let start = Instant::now();
        let mut timing = Timing::new();
        timing.edited(start);
        timing.built(built(3, true));
        assert_eq!(timing.drawn(at(start, 4)).unwrap().took.as_millis(), 4);
        assert_eq!(timing.drawn(at(start, 20)), None);
        timing.built(built(40, false));
        let full = timing.drawn(at(start, 60)).unwrap();
        assert_eq!((full.took.as_millis(), full.built.items), (60, 40));
        timing.built(built(40, false));
        assert_eq!(timing.drawn(at(start, 80)), None);
    }

    #[test]
    fn each_key_starts_again() {
        let start = Instant::now();
        let mut timing = Timing::new();
        timing.edited(start);
        timing.built(built(3, true));
        timing.edited(at(start, 30));
        assert_eq!(timing.drawn(at(start, 31)), None);
        timing.built(built(2, false));
        assert_eq!(timing.drawn(at(start, 33)).unwrap().took.as_millis(), 3);
    }

    #[test]
    fn a_closed_menu_says_nothing() {
        let start = Instant::now();
        let mut timing = Timing::new();
        timing.edited(start);
        timing.built(built(3, true));
        timing.closed();
        assert_eq!(timing.drawn(at(start, 5)), None);
        // A read that ends after the menu closed builds nothing to time.
        timing.built(built(3, false));
        assert_eq!(timing.drawn(at(start, 9)), None);
    }
}

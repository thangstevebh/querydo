//! With `QD_FRAME_LOG=1`, the gaps between the frames the main window draws go to the log, one line
//! a burst of drawing. It tells how smoothly a grid scrolls. Numbers only.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::App;

const VARIABLE: &str = "QD_FRAME_LOG";
/// A pause this long ends a burst: the user stopped scrolling.
const PAUSE: Duration = Duration::from_millis(250);
/// Fewer frames than this are a click or a key, not a scroll.
const MIN_FRAMES: usize = 30;
/// A frame comes every 16.7 ms at 60 Hz: a longer gap than this missed at least one.
const LATE_MS: f64 = 25.;

static ON: OnceLock<bool> = OnceLock::new();
static BURST: Mutex<Burst> = Mutex::new(Burst::new());

pub fn on() -> bool {
    *ON.get_or_init(|| std::env::var_os(VARIABLE).is_some_and(|value| value == "1"))
}

/// The main window is drawing a frame.
pub fn drawn() {
    if !on() {
        return;
    }
    let ended = BURST.lock().unwrap().frame(Instant::now());
    if let Some(summary) = ended {
        summary.log();
    }
}

/// Writes a burst out once the drawing pauses.
pub fn start(cx: &mut App) {
    if !on() {
        return;
    }
    tracing::info!("frame log on");
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(PAUSE).await;
            let ended = BURST.lock().unwrap().end_if_paused(Instant::now());
            if let Some(summary) = ended {
                summary.log();
            }
        }
    })
    .detach();
}

struct Burst {
    last: Option<Instant>,
    gaps_ms: Vec<f64>,
}

impl Burst {
    const fn new() -> Self {
        Self {
            last: None,
            gaps_ms: Vec::new(),
        }
    }

    fn frame(&mut self, now: Instant) -> Option<Summary> {
        let ended = match self.last {
            Some(last) if now.duration_since(last) <= PAUSE => {
                self.gaps_ms
                    .push(now.duration_since(last).as_secs_f64() * 1000.);
                None
            }
            _ => self.take(),
        };
        self.last = Some(now);
        ended
    }

    fn end_if_paused(&mut self, now: Instant) -> Option<Summary> {
        let paused = self
            .last
            .is_some_and(|last| now.duration_since(last) > PAUSE);
        if paused { self.take() } else { None }
    }

    fn take(&mut self) -> Option<Summary> {
        Summary::of(std::mem::take(&mut self.gaps_ms))
    }
}

#[derive(Debug, PartialEq)]
struct Summary {
    frames: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    late: usize,
}

impl Summary {
    fn of(mut gaps_ms: Vec<f64>) -> Option<Self> {
        if gaps_ms.len() + 1 < MIN_FRAMES {
            return None;
        }
        gaps_ms.sort_by(f64::total_cmp);
        let rank =
            |share: f64| gaps_ms[((share * gaps_ms.len() as f64).ceil() as usize).max(1) - 1];
        Some(Self {
            frames: gaps_ms.len() + 1,
            p50_ms: rank(0.5),
            p95_ms: rank(0.95),
            max_ms: gaps_ms[gaps_ms.len() - 1],
            late: gaps_ms.iter().filter(|gap| **gap > LATE_MS).count(),
        })
    }

    fn log(&self) {
        let tenth = |ms: f64| (ms * 10.).round() / 10.;
        tracing::info!(
            frames = self.frames,
            p50_ms = tenth(self.p50_ms),
            p95_ms = tenth(self.p95_ms),
            max_ms = tenth(self.max_ms),
            late = self.late,
            "frames"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_burst_ends_at_a_pause_and_short_ones_say_nothing() {
        let start = Instant::now();
        let mut burst = Burst::new();
        let mut ms = 0;
        for frame in 0..40 {
            ms += if frame == 20 { 50 } else { 16 };
            assert_eq!(burst.frame(at(start, ms)), None);
        }
        assert_eq!(burst.end_if_paused(at(start, ms + 100)), None);
        let summary = burst.end_if_paused(at(start, ms + 300)).unwrap();
        assert_eq!(summary.frames, 40);
        assert_eq!(summary.late, 1);
        assert_eq!((summary.p50_ms, summary.max_ms), (16., 50.));
        assert_eq!(burst.end_if_paused(at(start, ms + 600)), None);

        for frame in 0..5 {
            burst.frame(at(start, 10_000 + frame * 16));
        }
        assert_eq!(burst.end_if_paused(at(start, 11_000)), None);
    }

    #[test]
    fn the_percentiles_are_by_rank() {
        let gaps: Vec<f64> = (1..=100).map(f64::from).collect();
        let summary = Summary::of(gaps).unwrap();
        assert_eq!(summary.frames, 101);
        assert_eq!(
            (summary.p50_ms, summary.p95_ms, summary.max_ms),
            (50., 95., 100.)
        );
        assert_eq!(summary.late, 75);
    }
}

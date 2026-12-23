//! Logs the main thread being busy for long: a task on the main thread beats every 50 ms, and a
//! thread of its own notices when the beats stop. M0 saw frames stall for 1.3 and 4.5 s without
//! knowing why.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui_kit::App;

const BEAT: Duration = Duration::from_millis(50);
const CHECK: Duration = Duration::from_millis(25);
/// Past this without a beat, the main thread has been busy for more than about 100 ms.
const LIMIT_MS: u64 = 150;

const UNLABELED: &str = "unlabeled";

const NO_BEAT: u64 = u64::MAX;

static START: OnceLock<Instant> = OnceLock::new();
static LAST_BEAT_MS: AtomicU64 = AtomicU64::new(NO_BEAT);
/// macOS slows the timers of an app none of whose windows it presents (App Nap), so late beats
/// then say nothing about the main thread.
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);
/// What the main thread is doing, by a fixed label: never SQL or a value of the user's.
static DOING: Mutex<&str> = Mutex::new(UNLABELED);

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Starts the watching thread. It watches from the first [`beat`]: until the app runs, the
/// first frame's log line tells how long startup took.
pub fn start() {
    START.get_or_init(Instant::now);
    let spawned = thread::Builder::new().name("qd-watchdog".into()).spawn(|| {
        let mut watch = Watch::default();
        loop {
            thread::sleep(CHECK);
            let beat = LAST_BEAT_MS.load(Ordering::Relaxed);
            if beat == NO_BEAT {
                continue;
            }
            let visible = WINDOW_VISIBLE.load(Ordering::Relaxed);
            if let Some(busy) = watch.check(now_ms(), beat, visible, label) {
                tracing::warn!(
                    gap_ms = busy.gap_ms,
                    doing = busy.doing,
                    "the main thread did not beat for {} ms",
                    busy.gap_ms
                );
            }
        }
    });
    if let Err(error) = spawned {
        tracing::error!("cannot start the main-thread watchdog: {error}");
    }
}

pub fn beat(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(BEAT).await;
            LAST_BEAT_MS.store(now_ms(), Ordering::Relaxed);
        }
    })
    .detach();
}

/// Whether the platform presents the main window: hidden is fully covered, minimized, on another
/// Space, or on a sleeping display.
pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::Relaxed);
}

pub fn is_window_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::Relaxed)
}

/// Labels the main thread's work until the guard drops. Call it around large work only: building
/// the window, splitting a script, reading the workspace.
pub fn doing(label: &'static str) -> Doing {
    let previous = std::mem::replace(&mut *DOING.lock().unwrap(), label);
    Doing { previous }
}

#[must_use]
pub struct Doing {
    previous: &'static str,
}

impl Drop for Doing {
    fn drop(&mut self) {
        *DOING.lock().unwrap() = self.previous;
    }
}

fn label() -> &'static str {
    *DOING.lock().unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Busy {
    /// Between the last beat before the stall and the first after it; one beat interval of it
    /// is the wait between beats.
    gap_ms: u64,
    /// Taken when the stall is noticed, not when it ends: by then the work is over.
    doing: &'static str,
}

#[derive(Debug, Default)]
struct Watch {
    stall: Option<(u64, &'static str)>,
    hidden: bool,
    /// When the window was last shown again: a beat from before then is not a stall.
    shown_at: u64,
}

impl Watch {
    fn check(
        &mut self,
        now: u64,
        beat: u64,
        visible: bool,
        doing: impl FnOnce() -> &'static str,
    ) -> Option<Busy> {
        if !visible {
            self.hidden = true;
            self.stall = None;
            return None;
        }
        if self.hidden {
            self.hidden = false;
            self.shown_at = now;
        }
        let since = beat.max(self.shown_at);
        if now.saturating_sub(since) > LIMIT_MS {
            if self.stall.is_none() {
                self.stall = Some((since, doing()));
            }
            return None;
        }
        let (since, doing) = self.stall.take()?;
        Some(Busy {
            gap_ms: beat.saturating_sub(since),
            doing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_is_reported_once_the_beats_come_back() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(1_040, 1_000, true, || "a"), None);
        assert_eq!(watch.check(1_151, 1_000, true, || "render"), None);
        assert_eq!(watch.check(1_300, 1_000, true, || "later"), None);
        assert_eq!(
            watch.check(1_420, 1_410, true, || "after"),
            Some(Busy {
                gap_ms: 410,
                doing: "render"
            })
        );
        assert_eq!(watch.check(1_440, 1_410, true, || "after"), None);
    }

    #[test]
    fn beats_within_the_limit_are_quiet() {
        let mut watch = Watch::default();
        for now in (1_000..2_000).step_by(25) {
            assert_eq!(watch.check(now, now - now % 50, true, || "a"), None);
        }
        assert_eq!(watch.check(2_150, 2_000, true, || "a"), None);
    }

    /// App Nap: while the window is hidden, beats come late and sparse.
    #[test]
    fn nothing_is_reported_while_the_window_is_hidden() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(1_000, 1_000, true, || "a"), None);
        for now in (1_025..40_000).step_by(25) {
            let beat = now - now % 9_000;
            assert_eq!(watch.check(now, beat.max(1_000), false, || "a"), None);
        }
    }

    /// The last beat before hiding is old when the window comes back; the beats start again
    /// within the limit.
    #[test]
    fn an_old_beat_after_showing_again_is_not_a_stall() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(1_000, 1_000, true, || "a"), None);
        assert_eq!(watch.check(1_025, 1_000, false, || "a"), None);
        assert_eq!(watch.check(30_000, 1_000, true, || "a"), None);
        assert_eq!(watch.check(30_100, 1_000, true, || "a"), None);
        assert_eq!(watch.check(30_125, 30_110, true, || "a"), None);
        assert_eq!(watch.check(30_150, 30_110, true, || "a"), None);
    }

    /// Measured from the moment the window came back, not from the old beat.
    #[test]
    fn a_stall_after_showing_again_is_reported() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(1_000, 1_000, false, || "a"), None);
        assert_eq!(watch.check(30_000, 1_000, true, || "a"), None);
        assert_eq!(watch.check(30_175, 1_000, true, || "render"), None);
        assert_eq!(
            watch.check(30_400, 30_390, true, || "after"),
            Some(Busy {
                gap_ms: 390,
                doing: "render"
            })
        );
    }

    /// A stall that began before the window was hidden ends hidden: the gap would be App Nap's.
    #[test]
    fn a_stall_cut_by_hiding_is_dropped() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(1_000, 1_000, true, || "a"), None);
        assert_eq!(watch.check(1_200, 1_000, true, || "render"), None);
        assert_eq!(watch.check(1_225, 1_000, false, || "a"), None);
        assert_eq!(watch.check(9_000, 8_990, true, || "a"), None);
        assert_eq!(watch.check(9_025, 9_010, true, || "a"), None);
    }

    #[test]
    fn labels_nest() {
        assert_eq!(label(), UNLABELED);
        {
            let _outer = doing("outer");
            {
                let _inner = doing("inner");
                assert_eq!(label(), "inner");
            }
            assert_eq!(label(), "outer");
        }
        assert_eq!(label(), UNLABELED);
    }
}

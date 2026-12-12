//! App state types: input mode, focus timer, toast, playback display.

#[allow(unused_imports)]
use crate::*;
#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[allow(unused_imports)]
use std::rc::Rc;
#[allow(unused_imports)]
use std::time::{Duration, Instant};
#[allow(unused_imports)]
use velqu_view::{Asset, AssetRequest, AssetResolver, DocumentSource, ReactiveValue, StylesheetSource, VelquView, Viewport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputMode {
    Collapsed,
    Expanded,
    Tucked,
}

// ---------------------------------------------------------------------------
// Focus timer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct FocusTimer {
    /// Remaining seconds in the current phase.
    pub(crate) left: u64,
    /// Phase length in seconds (25 min focus / 5 min break).
    pub(crate) total: u64,
    pub(crate) running: bool,
    /// `true` during focus, `false` during a break.
    pub(crate) mode_focus: bool,
    /// Completed focus sessions today.
    pub(crate) sessions: u32,
}

impl Default for FocusTimer {
    fn default() -> Self {
        Self { left: FOCUS_SECONDS, total: FOCUS_SECONDS, running: false, mode_focus: true, sessions: 0 }
    }
}

impl FocusTimer {
    pub(crate) fn clock(&self) -> String {
        format!("{:02}:{:02}", self.left / 60, self.left % 60)
    }

    pub(crate) fn pct(&self) -> u64 {
        if self.total == 0 {
            return 0;
        }
        // Progress fills as time elapses.
        ((self.total - self.left) * 100 / self.total).min(100)
    }

    pub(crate) fn reset(&mut self) {
        self.total = if self.mode_focus { FOCUS_SECONDS } else { BREAK_SECONDS };
        self.left = self.total;
        self.running = false;
    }

    pub(crate) fn tick(&mut self) -> Option<FocusPhase> {
        if !self.running || self.left == 0 {
            return None;
        }
        self.left -= 1;
        if self.left == 0 {
            // Phase finished: auto-switch, pause, and report.
            let finished = if self.mode_focus {
                self.sessions += 1;
                self.mode_focus = false;
                FocusPhase::FocusDone
            } else {
                self.mode_focus = true;
                FocusPhase::BreakDone
            };
            self.total = if self.mode_focus { FOCUS_SECONDS } else { BREAK_SECONDS };
            self.left = self.total;
            self.running = false;
            return Some(finished);
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusPhase {
    FocusDone,
    BreakDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToastAction {
    /// Primary button just dismisses.
    Dismiss,
    /// Mark the to-do at this index done (nudge toast).
    TodoDone(usize),
    /// Restart the focus timer (break-over toast).
    FocusStart,
}

/// A Monday-first mini-calendar month: 42 cells (0 = blank) plus the
/// Raw playback position in microseconds (the interpolation core).
pub(crate) fn pos_us_now(pos_us: i64, dur_us: i64, playing: bool, rate: f64, stamped: Instant, now: Instant) -> i64 {
    let mut pos = pos_us;
    if playing && rate > 0.0 {
        pos += (now.duration_since(stamped).as_secs_f64() * rate * 1_000_000.0) as i64;
    }
    if dur_us > 0 {
        pos.clamp(0, dur_us)
    } else {
        pos.max(0)
    }
}

/// Formats microseconds as `m:ss`.
pub(crate) fn fmt_us(us: i64) -> String {
    let secs = (us / 1_000_000).max(0);
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Current playback display triple: `(elapsed "m:ss", remaining "-m:ss",
/// progress percent)`. While playing, the snapshot position advances by
/// `rate * elapsed-since-stamp`, clamped to the duration.
pub(crate) fn playback_display(
    pos_us: i64,
    dur_us: i64,
    playing: bool,
    rate: f64,
    stamped: Instant,
    now: Instant,
) -> (String, String, f64) {
    let mut pos = pos_us;
    if playing && rate > 0.0 {
        pos += (now.duration_since(stamped).as_secs_f64() * rate * 1_000_000.0) as i64;
    }
    if dur_us > 0 {
        pos = pos.clamp(0, dur_us);
    } else {
        pos = pos.max(0);
    }
    let pct = if dur_us > 0 { (pos as f64 / dur_us as f64 * 100.0).min(100.0) } else { 0.0 };
    let left = if dur_us > 0 { dur_us - pos } else { 0 };
    (fmt_us(pos), format!("-{}", fmt_us(left)), pct)
}

pub(crate) fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}\u{2026}")
}


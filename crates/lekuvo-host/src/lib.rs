//! lekuvo-host — the X11 overlay window for the Lekuvo notch.
//!
//! VelquView is window-agnostic (`render(viewport) -> Frame` RGBA8), so
//! this crate owns everything `velqu-shell` cannot do for a notch bar:
//! a depth-32 ARGB window with per-pixel transparency, no decorations,
//! always-on-top, XShape input regions for click-through, and a
//! low-CPU poll loop that waits on the X socket instead of spinning.
//!
//! The overlay lessons come from the Layzee GTK port: a
//! `_NET_WM_WINDOW_TYPE_DOCK` window is exempt from Mutter's
//! workarea/maximize heuristic (which silently denies client restacks
//! for maximized windows) and stays on the desktop when the WM shows
//! the desktop (GNOME's Super+D / Windows+D — the earlier
//! `_NET_WM_WINDOW_TYPE_NOTIFICATION` window was hidden by it), and a
//! periodic re-assert of `_NET_WM_STATE_ABOVE` recovers the top
//! position from later-raised keep-above windows. No `_NET_WM_STRUT` is
//! set: the bar floats over the desktop without reserving space.



mod headless;
mod x11;

pub use headless::HeadlessHost;
pub use x11::NotchWindow;

use std::os::unix::io::RawFd;

/// Errors surfaced by the host window.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// No X server connection could be established.
    #[error("cannot connect to the X server: {0}")]
    Connect(String),
    /// The X protocol rejected a request.
    #[error("X request failed: {0}")]
    X11(String),
    /// The frame does not match the window size.
    #[error("frame of {given} bytes does not match the {expected}-byte window")]
    FrameSize {
        /// Actual byte count.
        given: usize,
        /// Expected byte count for the current window size.
        expected: usize,
    },
}

/// Window geometry in root coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// Root-relative x.
    pub x: i16,
    /// Root-relative y.
    pub y: i16,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

/// Keyboard modifiers at key-event time (Gemini fix 4 contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

/// Events the host surfaces to the app. Coordinates are window-relative
/// physical pixels, matching `VelquView`'s pointer input space.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// Pointer moved over the window.
    Motion {
        /// Window-relative x.
        x: f32,
        /// Window-relative y.
        y: f32,
        /// Root x (drag math must use this: window-relative coordinates
        /// lag behind the window's own moves).
        rx: f32,
        /// Root y.
        ry: f32,
    },
    /// Left button pressed.
    LeftPress {
        /// Window-relative x.
        x: f32,
        /// Window-relative y.
        y: f32,
        /// Root x at press.
        rx: f32,
        /// Root y at press.
        ry: f32,
    },
    /// Left button released.
    LeftRelease {
        /// Window-relative x.
        x: f32,
        /// Window-relative y.
        y: f32,
    },
    /// Vertical wheel scroll (positive = content moves down).
    Wheel {
        /// Window-relative x.
        x: f32,
        /// Window-relative y.
        y: f32,
        /// Browser-signed delta in device pixels.
        dy: f32,
    },
    /// Pointer entered the window.
    Enter {
        /// Window-relative x.
        x: f32,
        /// Window-relative y.
        y: f32,
    },
    /// Pointer left the window.
    Leave,
    /// The window (or a region of it) needs repainting.
    Expose,
    /// The window's geometry changed.
    Configure(Box<Geometry>),
    /// Stacking order changed (another window may now cover the
    /// overlay); the app re-asserts keep-above, debounced (C4).
    StackingChanged,
    /// Keyboard focus entered/left the overlay.
    FocusChanged(bool),
    /// Key pressed. `keysym` is the backend keysym (X11 keysym on
    /// X11; 0 when unmapped). `text` is the UTF-8 text the key
    /// produces for simple printable keysyms, `None` for special
    /// keys (Return 0xff0d, BackSpace 0xff08, Escape 0xff1b,
    /// arrows 0xff51..0xff54, ...). Honest scope: no IME/dead-key
    /// composition yet — that is a phase-2 XIM decision, consumers
    /// must not assume `text` covers composed input.
    KeyPress {
        keycode: u8,
        keysym: u32,
        text: Option<String>,
        modifiers: Modifiers,
    },
    /// Key released.
    KeyRelease {
        keycode: u8,
        keysym: u32,
        modifiers: Modifiers,
    },
    /// The window was destroyed.
    Destroyed,
}

/// Configuration for the overlay window.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Initial width in pixels.
    pub width: u16,
    /// Initial height in pixels.
    pub height: u16,
    /// Initial root x position.
    pub x: i16,
    /// Initial root y position.
    pub y: i16,
}

/// One live shared-memory segment used for frame presentation. The
/// segment is already marked destroyed (`IPC_RMID`) at attach time, so
/// Axis-aligned rectangle in window/root coordinates (host-owned
/// type; the X11 backend converts to its protocol rectangle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// The overlay-host seam (C2): everything the app needs from a
/// display backend, so a Wayland layer-shell backend (or the
/// headless test/bench host) can replace X11 without app changes.
/// Signatures adapt the pre-existing `NotchWindow` API; errors use
/// the crate's existing `HostError` (no anyhow in this workspace).
pub trait OverlayHost {
    /// Usable screen region (workarea) in root coordinates.
    fn screen_geometry(&self) -> Geometry;
    /// Display refresh rate when the backend can report it.
    fn refresh_rate_hz(&self) -> Option<f64>;
    /// Moves/resizes the overlay window.
    fn set_bounds(&mut self, bounds: Rect) -> Result<(), HostError>;
    /// Click-through mask: only these rects receive pointer input.
    fn set_input_region(&mut self, rects: &[Rect]) -> Result<(), HostError>;
    /// Asserts (or releases) always-on-top.
    fn set_keep_above(&mut self, above: bool) -> Result<(), HostError>;
    /// Presents one RGBA8 frame, optionally only `damage` of it.
    fn present_rgba(
        &mut self,
        frame: &[u8],
        damage: Option<(i16, i16, u16, u16)>,
    ) -> Result<(), HostError>;
    /// Waits up to `timeout_ms`, drains pending events.
    fn poll_events(&mut self, timeout_ms: i32) -> Result<Vec<HostEvent>, HostError>;
    /// Pollable fd for the backend connection, when one exists.
    fn wake_fd(&self) -> Option<RawFd>;
    /// Requests/releases keyboard focus for text input (Todo/search
    /// panels). Contract: `true` requests focus for the overlay;
    /// `false` MUST actually release it if the overlay holds it
    /// (X11: hand off to PointerRoot, verified via GetInputFocus so
    /// a release never steals focus from another window) — a
    /// silent no-op release is a contract violation (Dot PR#3).
    /// Default backend: unsupported, no-op Ok — callers must check
    /// `FocusChanged`/key events, not assume focus. Grabbing focus
    /// from the user's app is a product decision for phase 2.
    fn set_keyboard_focus(&mut self, _focus: bool) -> Result<(), HostError> {
        Ok(())
    }
}


/// Debounces keep-above re-asserts (C4): the first stacking event
/// raises immediately; bursts within `window` coalesce into one
/// trailing raise once the window since the last raise elapses.
/// Pure logic with injected time so it is unit-testable headless.
#[derive(Debug)]
pub struct KeepAboveDebouncer {
    window: std::time::Duration,
    last_raise: Option<std::time::Instant>,
    pending: bool,
}

impl KeepAboveDebouncer {
    pub fn new(window: std::time::Duration) -> Self {
        Self { window, last_raise: None, pending: false }
    }

    /// Records a stacking event; returns true when the caller should
    /// raise now.
    pub fn on_event(&mut self, now: std::time::Instant) -> bool {
        match self.last_raise {
            None => {
                self.last_raise = Some(now);
                true
            }
            Some(last) if now.duration_since(last) >= self.window => {
                self.last_raise = Some(now);
                self.pending = false;
                true
            }
            Some(_) => {
                self.pending = true;
                false
            }
        }
    }

    /// Returns true once when a coalesced trailing raise is due.
    pub fn poll_due(&mut self, now: std::time::Instant) -> bool {
        if self.pending
            && self
                .last_raise
                .is_some_and(|last| now.duration_since(last) >= self.window)
        {
            self.pending = false;
            self.last_raise = Some(now);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod keep_above_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn ten_events_in_50ms_one_raise_then_trailing() {
        let mut d = KeepAboveDebouncer::new(Duration::from_millis(100));
        let t0 = Instant::now();
        let mut raises = 0;
        for i in 0..10 {
            if d.on_event(t0 + Duration::from_millis(i * 5)) {
                raises += 1;
            }
        }
        assert_eq!(raises, 1);
        assert!(!d.poll_due(t0 + Duration::from_millis(99)));
        assert!(d.poll_due(t0 + Duration::from_millis(100)));
        assert!(!d.poll_due(t0 + Duration::from_millis(200)));
        // A fresh event after the window raises immediately again.
        assert!(d.on_event(t0 + Duration::from_millis(250)));
    }
}

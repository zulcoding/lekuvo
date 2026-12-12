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
}


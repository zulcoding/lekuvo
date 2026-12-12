//! lekuvo — a notch bar for Linux, rendered natively by VelquView.
//!
//! The process owns four pieces: the X11 overlay window (lekuvo-host),
//! the VelquView document (`app/`), the MPRIS media worker
//! (lekuvo-media), and the Lekuvo mascot (lekuvo-mascot) whose baked
//! frames are composited onto the rendered frame. External state flows
//! into the document through `VelquView::write_state` (ADR 0025); user
//! events flow back through `take_events` Click ids and reactive
//! `@click` handlers.
//!
//! Module map (C1 split of the former 3110-line main.rs, pure refactor):
//! - `config`: constants, settings, resource discovery, placement.
//! - `state`: input mode, focus timer, toast, playback display helpers.
//! - `ui`: VelquView document writes, pointer/input geometry.
//! - `anim`: settled-card and damage-region geometry helpers.
//! - `perf`: headless snapshots and morph/drag/tab benchmarks.
//! - `app`: the main event loop (`run`).
//! - `collectors` / `extras` / `noise`: sidecar workers (see `ipc`).
//! - `ipc`: bounded worker-channel conventions (C3).

mod anim;
mod app;
mod collectors;
mod config;
mod extras;
mod ipc;
mod noise;
mod perf;
mod state;
mod ui;

#[allow(unused_imports)]
pub(crate) use anim::*;
#[allow(unused_imports)]
pub(crate) use config::*;
#[allow(unused_imports)]
pub(crate) use perf::*;
#[allow(unused_imports)]
pub(crate) use state::*;
#[allow(unused_imports)]
pub(crate) use ui::*;

#[allow(unused_imports)]
pub(crate) use collectors::CollectorCmd;
#[allow(unused_imports)]
pub(crate) use lekuvo_host::{Geometry, HostConfig, HostEvent, NotchWindow, OverlayHost, Rect};
#[allow(unused_imports)]
pub(crate) use lekuvo_mascot::{MoodController, SpriteStore, composite};

fn main() {
    app::run();
}


//! lekuvo-mascot — the Lekuvo chameleon: mood state machine and baked
//! sprite player.
//!
//! The controller is a faithful port of the mascot kit's
//! `state-machine.js` (deterministic, DOM-independent): persistent
//! activity channels with priorities, one expiring temporary reaction,
//! and priority-aware resolution. The kit's JS timers become a `tick`
//! the host drives from its own monotonic clock (never reset).
//!
//! The artwork itself is baked at build time from the reference
//! mascot (a faithful port of the develop site's inline SVG, see
//! `tools/mascot-bake`) into per-mood PNG frame strips at 3x; this
//! crate decodes them once and composites frames onto the rendered
//! notch frame with source-over blending and an area-average
//! minification so the 3x source stays crisp at slot size. Each strip
//! carries its authored cycle duration so native playback preserves
//! the original pacing.

pub mod motion;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The twelve moods, named exactly as the kit defines them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mood {
    /// Relaxed default with sleepy eyes.
    Lazy,
    /// Available and attentive.
    Awake,
    /// A short greeting or acknowledgement.
    Wave,
    /// A listening activity is active.
    Listening,
    /// Media is playing.
    Dance,
    /// An explicit sleep state.
    Sleep,
    /// An unexpected event or error.
    Surprised,
    /// A playful reaction.
    Dizzy,
    /// A focus session is active.
    Focus,
    /// A task is running.
    Thinking,
    /// A task completed successfully.
    Success,
    /// A reminder needs attention.
    Alert,
}

impl Mood {
    /// The kit's mood names (`lazy`, `dance`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Mood::Lazy => "lazy",
            Mood::Awake => "awake",
            Mood::Wave => "wave",
            Mood::Listening => "listening",
            Mood::Dance => "dance",
            Mood::Sleep => "sleep",
            Mood::Surprised => "surprised",
            Mood::Dizzy => "dizzy",
            Mood::Focus => "focus",
            Mood::Thinking => "thinking",
            Mood::Success => "success",
            Mood::Alert => "alert",
        }
    }

    /// Parses a kit mood name; unknown names fall back to `Lazy`
    /// (mirroring the component's invalid-attribute behavior).
    pub fn parse(name: &str) -> Mood {
        match name {
            "awake" => Mood::Awake,
            "wave" => Mood::Wave,
            "listening" => Mood::Listening,
            "dance" => Mood::Dance,
            "sleep" => Mood::Sleep,
            "surprised" => Mood::Surprised,
            "dizzy" => Mood::Dizzy,
            "focus" => Mood::Focus,
            "thinking" => Mood::Thinking,
            "success" => Mood::Success,
            "alert" => Mood::Alert,
            _ => Mood::Lazy,
        }
    }

    /// All moods in the kit's canonical order.
    pub const ALL: [Mood; 12] = [
        Mood::Lazy,
        Mood::Awake,
        Mood::Wave,
        Mood::Listening,
        Mood::Dance,
        Mood::Sleep,
        Mood::Surprised,
        Mood::Dizzy,
        Mood::Focus,
        Mood::Thinking,
        Mood::Success,
        Mood::Alert,
    ];
}

/// The seventeen application events the kit defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEvent {
    /// Set the fallback to `lazy`.
    Idle,
    /// Set the fallback to `awake`.
    Active,
    /// Start the persistent `focus` activity.
    FocusStart,
    /// End the persistent `focus` activity.
    FocusEnd,
    /// Start the persistent `listening` activity.
    ListeningStart,
    /// End the persistent `listening` activity.
    ListeningEnd,
    /// Start the persistent `dance` (media) activity.
    MediaPlay,
    /// End the persistent `dance` activity.
    MediaPause,
    /// Start the persistent `thinking` activity.
    Busy,
    /// End the persistent `thinking` activity.
    Ready,
    /// Enter persistent `sleep` and clear the temporary reaction.
    Sleep,
    /// Leave sleep, wave briefly, then resolve remaining activities.
    Wake,
    /// Temporary `wave` (priority 80).
    PointerWave,
    /// Temporary `success` (priority 80).
    TaskCompleted,
    /// Temporary `alert` (priority 85).
    ReminderDue,
    /// Temporary `surprised` (priority 90, higher than a reminder).
    Error,
    /// Temporary `dizzy` (priority 80).
    Dizzy,
}

/// Default durations (ms) per reaction, mirroring the kit.
const DURATIONS: &[(AppEvent, u64)] = &[
    (AppEvent::PointerWave, 1500),
    (AppEvent::TaskCompleted, 1800),
    (AppEvent::ReminderDue, 2600),
    (AppEvent::Error, 1600),
    (AppEvent::Dizzy, 1800),
];

fn default_duration(event: AppEvent) -> u64 {
    DURATIONS
        .iter()
        .find(|(e, _)| *e == event)
        .map(|(_, d)| *d)
        .unwrap_or(1500)
}

/// Default priorities per reaction, mirroring the kit exactly:
/// wave/success/dizzy = 80, reminder = 85, error = 90.
fn default_priority(event: AppEvent) -> u32 {
    match event {
        AppEvent::ReminderDue => 85,
        AppEvent::Error => 90,
        _ => 80,
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    mood: Mood,
    priority: u32,
    sequence: u64,
}

#[derive(Debug, Clone, Copy)]
struct Temporary {
    entry: Entry,
    /// Deadline on the controller clock, in milliseconds.
    deadline_ms: u64,
}

/// Priority-aware activity resolver, ported from the kit's
/// `MoodController`.
#[derive(Debug, Clone)]
pub struct MoodController {
    base: Mood,
    channels: Vec<(&'static str, Entry)>,
    temporary: Option<Temporary>,
    sequence: u64,
    current: Mood,
    /// Monotonic controller clock in ms; the host MUST advance it with
    /// an always-increasing value and never reset it.
    clock_ms: u64,
    /// Set when the resolved mood changed; the host clears it.
    pub changed: bool,
}

impl Default for MoodController {
    fn default() -> Self {
        Self::new()
    }
}

impl MoodController {
    /// A controller resting in `lazy`.
    pub fn new() -> Self {
        Self {
            base: Mood::Lazy,
            channels: Vec::new(),
            temporary: None,
            sequence: 0,
            current: Mood::Lazy,
            clock_ms: 0,
            changed: false,
        }
    }

    /// The currently resolved mood.
    pub fn mood(&self) -> Mood {
        self.current
    }

    /// Whether a temporary reaction (wave, alert, …) is still running.
    /// Hosts use this to keep sprite playback alive while a one-shot
    /// mood plays out, even when the ambient loop is gated off.
    pub fn reacting(&self) -> bool {
        self.temporary.is_some()
    }

    /// The controller clock (ms since launch).
    pub fn clock_ms(&self) -> u64 {
        self.clock_ms
    }

    fn resolve(&self) -> Entry {
        let mut result = Entry {
            mood: self.base,
            priority: 0,
            sequence: 0,
        };
        for (_, candidate) in &self.channels {
            if candidate.priority > result.priority
                || (candidate.priority == result.priority && candidate.sequence > result.sequence)
            {
                result = *candidate;
            }
        }
        if let Some(temp) = &self.temporary
            && (temp.entry.priority > result.priority
                || (temp.entry.priority == result.priority
                    && temp.entry.sequence > result.sequence))
        {
            result = temp.entry;
        }
        result
    }

    fn publish(&mut self) {
        let next = self.resolve().mood;
        if next != self.current {
            self.current = next;
            self.changed = true;
        }
    }

    /// Changes only the fallback mood; channels and the temporary
    /// reaction stay intact.
    pub fn set_base(&mut self, mood: Mood) {
        self.base = mood;
        self.publish();
    }

    /// A manual selection. Without a duration it clears channels and
    /// the temporary and keeps `mood`; with a duration it is a
    /// priority-aware temporary reaction at the given priority.
    /// Returns whether a temporary request was accepted.
    pub fn set_mood_with(&mut self, mood: Mood, duration_ms: u64, priority: u32) -> bool {
        if priority < self.resolve().priority {
            return false;
        }
        self.sequence += 1;
        self.temporary = Some(Temporary {
            entry: Entry {
                mood,
                priority,
                sequence: self.sequence,
            },
            deadline_ms: self.clock_ms.saturating_add(duration_ms),
        });
        self.publish();
        true
    }

    /// A manual selection without a duration: clears all activity and
    /// keeps `mood` as the base.
    pub fn set_mood(&mut self, mood: Mood) {
        self.temporary = None;
        self.channels.clear();
        self.base = mood;
        self.publish();
    }

    fn channel(&mut self, key: &'static str, mood: Mood, priority: u32) {
        self.sequence += 1;
        let entry = Entry {
            mood,
            priority,
            sequence: self.sequence,
        };
        match self.channels.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = entry,
            None => self.channels.push((key, entry)),
        }
        self.publish();
    }

    fn remove_channel(&mut self, key: &str) {
        self.channels.retain(|(k, _)| *k != key);
        self.publish();
    }

    /// Handles one application event. The controller clock must be
    /// advanced (via [`tick`](Self::tick)) before events so deadlines
    /// are computed against the current time.
    pub fn trigger(&mut self, event: AppEvent) -> bool {
        match event {
            AppEvent::Idle => self.set_base(Mood::Lazy),
            AppEvent::Active => self.set_base(Mood::Awake),
            AppEvent::FocusStart => self.channel("focus", Mood::Focus, 35),
            AppEvent::FocusEnd => self.remove_channel("focus"),
            AppEvent::ListeningStart => self.channel("listening", Mood::Listening, 70),
            AppEvent::ListeningEnd => self.remove_channel("listening"),
            AppEvent::MediaPlay => self.channel("media", Mood::Dance, 30),
            AppEvent::MediaPause => self.remove_channel("media"),
            AppEvent::Busy => self.channel("busy", Mood::Thinking, 45),
            AppEvent::Ready => self.remove_channel("busy"),
            AppEvent::Sleep => {
                self.temporary = None;
                self.channel("sleep", Mood::Sleep, 100);
            }
            AppEvent::Wake => {
                self.channels.retain(|(k, _)| *k != "sleep");
                self.base = Mood::Awake;
                self.set_mood_with(Mood::Wave, 1500, 80);
                self.publish();
            }
            // Temporary reactions: kit-priority-aware, expiring.
            AppEvent::PointerWave
            | AppEvent::TaskCompleted
            | AppEvent::ReminderDue
            | AppEvent::Error
            | AppEvent::Dizzy => {
                let mood = match event {
                    AppEvent::PointerWave => Mood::Wave,
                    AppEvent::TaskCompleted => Mood::Success,
                    AppEvent::ReminderDue => Mood::Alert,
                    AppEvent::Error => Mood::Surprised,
                    _ => Mood::Dizzy,
                };
                self.set_mood_with(mood, default_duration(event), default_priority(event));
            }
        }
        true
    }

    /// Advances the controller clock (an absolute, always-increasing
    /// millisecond counter the host owns, e.g. time since launch) and
    /// expires the temporary reaction when its deadline passes — the
    /// Rust form of the kit's `setTimeout`. Never reset this value.
    pub fn tick(&mut self, now_ms: u64) {
        // Defensive monotonic clamp: a host bug must not extend
        // deadlines by rewinding the clock.
        self.clock_ms = self.clock_ms.max(now_ms);
        if let Some(temp) = &self.temporary
            && self.clock_ms >= temp.deadline_ms
        {
            self.temporary = None;
            self.publish();
        }
    }

    /// Clears all activity and returns to `lazy`.
    pub fn reset(&mut self) {
        self.temporary = None;
        self.channels.clear();
        self.base = Mood::Lazy;
        self.publish();
    }
}

// ---------------------------------------------------------------------------
// Sprite store: baked PNG frames + source-over compositing.
// ---------------------------------------------------------------------------

/// One mood variant's animation strip: decoded RGBA frames plus the
/// authored cycle duration (ms) and whether the animation loops.
#[derive(Clone)]
struct Strip {
    width: u32,
    height: u32,
    frames: Vec<Vec<u8>>,
    duration_ms: u64,
    looping: bool,
}

/// Duration of one frame in a cycle of `count` frames.
fn frame_ms(count: usize, duration_ms: u64) -> u64 {
    if count == 0 {
        return u64::MAX;
    }
    (duration_ms / count as u64).max(1)
}

fn frame_index(count: usize, duration_ms: u64, looping: bool, elapsed_ms: u64) -> usize {
    if count <= 1 {
        return 0;
    }
    if !looping && elapsed_ms >= duration_ms {
        return count - 1;
    }
    ((elapsed_ms / frame_ms(count, duration_ms)) % count as u64) as usize
}

/// Milliseconds until the next frame boundary from `elapsed_ms`
/// (used for redraw scheduling). A finished one-shot holds its
/// final frame forever, so it owes no further redraws.
fn ms_to_next_frame(count: usize, duration_ms: u64, looping: bool, elapsed_ms: u64) -> u64 {
    let frame_ms = frame_ms(count, duration_ms);
    if frame_ms == u64::MAX {
        return u64::MAX;
    }
    if !looping && elapsed_ms >= duration_ms {
        return u64::MAX;
    }
    frame_ms - (elapsed_ms % frame_ms)
}

impl Strip {
    fn frame_index(&self, elapsed_ms: u64) -> usize {
        frame_index(
            self.frames.len(),
            self.duration_ms,
            self.looping,
            elapsed_ms,
        )
    }

    fn ms_to_next_frame(&self, elapsed_ms: u64) -> u64 {
        ms_to_next_frame(
            self.frames.len(),
            self.duration_ms,
            self.looping,
            elapsed_ms,
        )
    }
}

/// A `full`-variant strip that is decoded lazily on first use.
///
/// The full frames (288px, 12 moods x 8 frames) are only shown when
/// the card is open, so decoding them at startup wastes memory and
/// launch time for a pill that may never expand. One cell per skin:
/// a skin's strip is decoded and tinted the first time that skin
/// actually displays the full variant, and `set_skin` never has to
/// re-tint (or even decode) a strip nobody is looking at.
///
/// Retention is bounded to ONE palette: there is a single cell, and
/// `set_skin` evicts it, so decoded full strips for inactive skins
/// (~30 MiB per palette across all moods) are dropped instead of
/// accumulating for the whole session. Switching back re-decodes.
struct LazyStrip {
    dir: PathBuf,
    mood_name: String,
    frame_count: u32,
    duration_ms: u64,
    looping: bool,
    /// Decoded strip for the store's current skin only; reset by
    /// `set_skin` on every skin change.
    cell: OnceLock<Option<Strip>>,
}

impl LazyStrip {
    fn strip(&self, skin: Skin) -> Option<&Strip> {
        self.cell
            .get_or_init(|| {
                let mut strip = decode_strip(
                    &self.dir,
                    &self.mood_name,
                    "full",
                    self.frame_count,
                    self.duration_ms,
                    self.looping,
                )
                .map_err(|e| {
                    eprintln!(
                        "lekuvo-mascot: lazy full decode failed for {}: {e}",
                        self.mood_name
                    );
                    e
                })
                .ok()?;
                let delta = skin.hue_delta();
                if delta != 0.0 {
                    for frame in &mut strip.frames {
                        tint_frame(frame, delta);
                    }
                }
                Some(strip)
            })
            .as_ref()
    }
}

/// The decoded `assets/mascot` directory. Compact strips decode
/// eagerly at load (the pill is always visible); full strips decode
/// lazily on first expanded use (see [`LazyStrip`]).
pub struct SpriteStore {
    strips: HashMap<(Mood, &'static str), Strip>,
    /// Untinted copies of the compact strips; `set_skin` recolors
    /// from these so switching skins is repeatable (no drift).
    base: HashMap<(Mood, &'static str), Strip>,
    full: HashMap<Mood, LazyStrip>,
    skin: Skin,
}

/// Chameleon color skins, matching the reference palettes. The baked
/// sprites ship in classic blues; other skins hue-shift the blue body
/// regions at load time (belly, tongue, and eye colors are untouched).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skin {
    Classic,
    Meadow,
    Sunset,
    Dusk,
}

impl Skin {
    /// Parses a skin name (`classic` default).
    pub fn parse(name: &str) -> Skin {
        match name {
            "meadow" => Skin::Meadow,
            "sunset" => Skin::Sunset,
            "dusk" => Skin::Dusk,
            _ => Skin::Classic,
        }
    }

    /// Hue rotation applied to blue body pixels (degrees). The classic
    /// body hues cluster around 229°; the targets are each skin's
    /// `main` color hue (meadow 158°, sunset 0°, dusk 251°).
    fn hue_delta(self) -> f32 {
        match self {
            Skin::Classic => 0.0,
            Skin::Meadow => -71.0,
            Skin::Sunset => 131.0,
            Skin::Dusk => 22.0,
        }
    }
}

/// RGB -> HSV (h in degrees 0..360, s/v 0..1).
fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let v = max;
    let d = max - min;
    let s = if max <= 0.0 { 0.0 } else { d / max };
    let h = if d <= 0.0 {
        0.0
    } else if max == rf {
        60.0 * (((gf - bf) / d) % 6.0)
    } else if max == gf {
        60.0 * (((bf - rf) / d) + 2.0)
    } else {
        60.0 * (((rf - gf) / d) + 4.0)
    };
    (h.rem_euclid(360.0), s, v)
}

/// HSV -> RGB (expects h in degrees, s/v 0..1).
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let i = h.floor() as i32 % 6;
    let f = h - h.floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    (
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Recolors one RGBA frame in place: blue-hued pixels (the body) are
/// hue-rotated by `delta`; everything else (belly, tongue, eye ink,
/// highlights) passes through untouched.
fn tint_frame(frame: &mut [u8], delta: f32) {
    for pixel in frame.as_chunks_mut::<4>().0 {
        if pixel[3] == 0 {
            continue;
        }
        let (h, s, v) = rgb_to_hsv(pixel[0], pixel[1], pixel[2]);
        // Blue body band. Near-zero saturation (whites/highlights) is
        // unaffected by hue anyway; keep them out of the branch.
        if (185.0..=265.0).contains(&h) && s > 0.08 {
            let (r, g, b) = hsv_to_rgb(h + delta, s, v);
            pixel[0] = r;
            pixel[1] = g;
            pixel[2] = b;
        }
    }
}

#[derive(serde::Deserialize)]
struct ManifestEntry {
    frames: u32,
    #[serde(default = "default_duration_ms")]
    duration_ms: u64,
    #[serde(default = "default_looping", rename = "loop")]
    loops: bool,
}

fn default_duration_ms() -> u64 {
    1800
}

fn default_looping() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct Manifest {
    /// `"dance": {"full": {frames, duration_ms, loop}, ...}`.
    moods: HashMap<String, HashMap<String, ManifestEntry>>,
}

/// Decodes one strip's `{mood}-{variant}-{NN}.png` frames from `dir`.
fn decode_strip(
    dir: &Path,
    mood_name: &str,
    variant: &str,
    frame_count: u32,
    duration_ms: u64,
    looping: bool,
) -> Result<Strip, String> {
    let mut frames = Vec::with_capacity(frame_count as usize);
    let (mut width, mut height) = (0u32, 0u32);
    for index in 0..frame_count {
        let path = dir.join(format!("{mood_name}-{variant}-{index:02}.png"));
        let decoded = image::open(&path)
            .map_err(|e| format!("decode {}: {e}", path.display()))?
            .to_rgba8();
        width = decoded.width();
        height = decoded.height();
        frames.push(decoded.into_raw());
    }
    if frames.is_empty() {
        return Err(format!("no frames for {mood_name}-{variant}"));
    }
    Ok(Strip {
        width,
        height,
        frames,
        duration_ms,
        looping,
    })
}

impl SpriteStore {
    /// Loads the strips described by `manifest.json` in `dir`.
    /// Files are named `{mood}-{variant}-{NN}.png`. Compact strips
    /// decode now; full strips decode lazily on first use.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let manifest_path = dir.join("manifest.json");
        let manifest: Manifest = serde_json::from_str(
            &std::fs::read_to_string(&manifest_path)
                .map_err(|e| format!("read {}: {e}", manifest_path.display()))?,
        )
        .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
        let mut strips = HashMap::new();
        let mut full = HashMap::new();
        for (mood_name, variants) in &manifest.moods {
            let mood = Mood::parse(mood_name);
            for (variant, entry) in variants {
                match variant.as_str() {
                    "compact" => {
                        let strip = decode_strip(
                            dir,
                            mood_name,
                            variant,
                            entry.frames,
                            entry.duration_ms,
                            entry.loops,
                        )?;
                        strips.insert((mood, "compact"), strip);
                    }
                    "full" => {
                        full.insert(
                            mood,
                            LazyStrip {
                                dir: dir.to_path_buf(),
                                mood_name: mood_name.clone(),
                                frame_count: entry.frames,
                                duration_ms: entry.duration_ms,
                                looping: entry.loops,
                                cell: OnceLock::new(),
                            },
                        );
                    }
                    _ => continue,
                }
            }
        }
        Ok(Self {
            base: strips.clone(),
            strips,
            full,
            skin: Skin::Classic,
        })
    }

    /// The skin the strips are currently tinted with.
    pub fn skin(&self) -> Skin {
        self.skin
    }

    /// Re-tints the compact strips to `skin`. Frames are recolored
    /// from the untouched base copies, so repeated switches are
    /// stable. Full strips are evicted (single-cell cache, see
    /// [`LazyStrip`]): the new skin's strip decodes already tinted
    /// on first use, and the old palette's memory is released.
    pub fn set_skin(&mut self, skin: Skin) {
        if skin == self.skin {
            return;
        }
        for lazy in self.full.values_mut() {
            lazy.cell = OnceLock::new();
        }
        let delta = skin.hue_delta();
        for (key, base) in &self.base {
            if let Some(live) = self.strips.get_mut(key) {
                for (frame, base_frame) in live.frames.iter_mut().zip(&base.frames) {
                    frame.copy_from_slice(base_frame);
                    if delta != 0.0 {
                        tint_frame(frame, delta);
                    }
                }
            }
        }
        self.skin = skin;
    }

    fn strip(&self, mood: Mood, variant: &str) -> Option<&Strip> {
        match variant {
            // First full-variant access decodes (and tints) the strip.
            "full" => self.full.get(&mood)?.strip(self.skin),
            _ => self.strips.get(&(mood, "compact")),
        }
    }

    /// The frame for `mood`/`variant` at `elapsed_ms` of the animation
    /// playback clock, honoring the authored cycle duration. One-shot
    /// strips hold their final frame. Returns `(rgba, width, height)`.
    pub fn frame(&self, mood: Mood, variant: &str, elapsed_ms: u64) -> Option<(&[u8], u32, u32)> {
        let strip = self.strip(mood, variant)?;
        let index = strip.frame_index(elapsed_ms);
        Some((strip.frames[index].as_slice(), strip.width, strip.height))
    }

    /// Whether the mood has more than one frame in this variant.
    /// Answered from manifest metadata for `full`, without decoding it.
    pub fn is_animated(&self, mood: Mood, variant: &str) -> bool {
        match variant {
            "full" => self.full.get(&mood).is_some_and(|s| s.frame_count > 1),
            _ => self
                .strips
                .get(&(mood, "compact"))
                .is_some_and(|s| s.frames.len() > 1),
        }
    }

    /// Milliseconds until the next frame change across the given
    /// variants, for redraw scheduling. Returns `u64::MAX` when no
    /// visible variant animates. Timing for `full` comes from
    /// manifest metadata, so scheduling never forces a decode.
    pub fn ms_to_next_frame(&self, mood: Mood, variants: &[&str], elapsed_ms: u64) -> u64 {
        variants
            .iter()
            .filter_map(|v| match *v {
                "full" => self.full.get(&mood).and_then(|s| {
                    (s.frame_count > 1).then(|| {
                        ms_to_next_frame(
                            s.frame_count as usize,
                            s.duration_ms,
                            s.looping,
                            elapsed_ms,
                        )
                    })
                }),
                _ => self
                    .strips
                    .get(&(mood, "compact"))
                    .and_then(|s| (s.frames.len() > 1).then(|| s.ms_to_next_frame(elapsed_ms))),
            })
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Whether `mood`'s full strip is currently retained for `skin`.
    /// Only the active skin can be retained (single-cell cache).
    #[cfg(test)]
    fn full_decoded(&self, mood: Mood, skin: Skin) -> bool {
        skin == self.skin && self.full.get(&mood).is_some_and(|s| s.cell.get().is_some())
    }
}


/// sRGB byte -> linear-light (IEC 61966-2-1), LUT. Mascot blit
/// blends in linear light (Gemini phase-1 review fix 1): averaging
/// or over-blending sRGB-encoded bytes darkens edges.
fn srgb_to_linear(byte: u8) -> f64 {
    use std::sync::OnceLock;
    static LUT: OnceLock<[f64; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0f64; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let c = i as f64 / 255.0;
            *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        }
        t
    })[byte as usize]
}

/// Linear-light value -> sRGB byte.
fn linear_to_srgb(lin: f64) -> u8 {
    let c = lin.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Composites one RGBA sprite onto an RGBA destination buffer
/// (source-over), scaling to `rect`.
///
/// Scaling is an area average (box filter): every destination pixel
/// averages the source pixels its rectangle covers, weighted by
/// overlap. The baked frames are 3x rasterizations of vector art, so
/// they are always minified into the notch's ~44-92px slots; an area
/// average keeps that downscale crisp (nearest-neighbor would drop
/// ~85% of the source samples at 288->44 and alias the outlines).
/// Accumulation and over-blending are in linear light; input and
/// output are straight-alpha sRGB (host premultiplies at present).
pub fn composite(
    dst: &mut [u8],
    dst_width: u32,
    rect: (u32, u32, u32, u32),
    sprite: &[u8],
    sprite_width: u32,
    sprite_height: u32,
) {
    let (rx, ry, rw, rh) = rect;
    if rw == 0 || rh == 0 || sprite_width == 0 || sprite_height == 0 {
        return;
    }
    let dst_h = (dst.len() / (dst_width as usize * 4)) as u32;
    for y in 0..rh {
        let dy = ry + y;
        if dy >= dst_h {
            break;
        }
        // Continuous source rows this destination row covers.
        let sy0 = y as f64 * sprite_height as f64 / rh as f64;
        let sy1 = (y + 1) as f64 * sprite_height as f64 / rh as f64;
        for x in 0..rw {
            let dx = rx + x;
            if dx >= dst_width {
                break;
            }
            let sx0 = x as f64 * sprite_width as f64 / rw as f64;
            let sx1 = (x + 1) as f64 * sprite_width as f64 / rw as f64;
            // Coverage-weighted premultiplied average of the covered
            // source pixels.
            let (mut acc_a, mut acc_r, mut acc_g, mut acc_b, mut acc_w) =
                (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
            let row_start = sy0.floor().max(0.0) as u32;
            let row_end = (sy1.ceil() as u32).min(sprite_height);
            let col_start = sx0.floor().max(0.0) as u32;
            let col_end = (sx1.ceil() as u32).min(sprite_width);
            for sy in row_start..row_end {
                let wy = overlap(sy as f64, sy as f64 + 1.0, sy0, sy1);
                if wy <= 0.0 {
                    continue;
                }
                for sx in col_start..col_end {
                    let wx = overlap(sx as f64, sx as f64 + 1.0, sx0, sx1);
                    if wx <= 0.0 {
                        continue;
                    }
                    let s = (sy * sprite_width + sx) as usize * 4;
                    let Some(sr) = sprite.get(s..s + 4) else {
                        continue;
                    };
                    let w = wx * wy;
                    let a = sr[3] as f64;
                    acc_a += a * w;
                    acc_r += srgb_to_linear(sr[0]) * a * w;
                    acc_g += srgb_to_linear(sr[1]) * a * w;
                    acc_b += srgb_to_linear(sr[2]) * a * w;
                    acc_w += w;
                }
            }
            if acc_w <= 0.0 || acc_a <= 0.0 {
                continue;
            }
            let sa = (acc_a / acc_w).round().clamp(0.0, 255.0) as u32;
            if sa == 0 {
                continue;
            }
            let d = (dy * dst_width + dx) as usize * 4;
            let Some(dr) = dst.get_mut(d..d + 4) else {
                continue;
            };
            if sa == 255 {
                // acc_*/acc_a is the alpha-weighted linear average.
                dr[0] = linear_to_srgb(acc_r / acc_a);
                dr[1] = linear_to_srgb(acc_g / acc_a);
                dr[2] = linear_to_srgb(acc_b / acc_a);
                dr[3] = 255;
                continue;
            }
            // Linear-light premultiplied over, out straight sRGB.
            let sa_f = acc_a / (255.0 * acc_w);
            let da_f = dr[3] as f64 / 255.0;
            let out_a = sa_f + da_f * (1.0 - sa_f);
            for (c, acc) in dr.iter_mut().take(3).zip([acc_r, acc_g, acc_b]) {
                let src_lin = acc / (255.0 * acc_w);
                let dst_lin = srgb_to_linear(*c) * da_f;
                *c = linear_to_srgb((src_lin + dst_lin * (1.0 - sa_f)) / out_a);
            }
            dr[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Overlap length of intervals `[a0, a1)` and `[b0, b1)`.
fn overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_channels_and_temporary_reactions_resolve() {
        let mut moods = MoodController::new();
        moods.tick(0);
        moods.trigger(AppEvent::MediaPlay);
        assert_eq!(moods.mood(), Mood::Dance);
        moods.trigger(AppEvent::TaskCompleted);
        assert_eq!(moods.mood(), Mood::Success, "temporary outranks media");
        moods.tick(1800);
        assert_eq!(
            moods.mood(),
            Mood::Dance,
            "expired reaction returns to media"
        );
        moods.trigger(AppEvent::MediaPause);
        assert_eq!(moods.mood(), Mood::Lazy);
    }

    #[test]
    fn listening_outranks_music_and_focus() {
        let mut moods = MoodController::new();
        moods.tick(0);
        moods.trigger(AppEvent::FocusStart);
        assert_eq!(moods.mood(), Mood::Focus);
        moods.trigger(AppEvent::MediaPlay);
        assert_eq!(moods.mood(), Mood::Focus, "focus (35) outranks media (30)");
        moods.trigger(AppEvent::ListeningStart);
        assert_eq!(moods.mood(), Mood::Listening);
        moods.trigger(AppEvent::ListeningEnd);
        assert_eq!(moods.mood(), Mood::Focus);
    }

    #[test]
    fn sleep_wins_and_wake_waves() {
        let mut moods = MoodController::new();
        moods.tick(0);
        moods.trigger(AppEvent::MediaPlay);
        moods.trigger(AppEvent::Sleep);
        assert_eq!(moods.mood(), Mood::Sleep);
        moods.trigger(AppEvent::Wake);
        assert_eq!(moods.mood(), Mood::Wave);
        moods.tick(1500);
        assert_eq!(moods.mood(), Mood::Dance, "media survives the wake wave");
    }

    #[test]
    fn error_outranks_wave_and_reminder() {
        // Kit contract: error (90) > reminder (85) > wave/success (80).
        let mut moods = MoodController::new();
        moods.tick(0);
        moods.trigger(AppEvent::Error);
        assert_eq!(moods.mood(), Mood::Surprised);
        moods.trigger(AppEvent::PointerWave);
        assert_eq!(
            moods.mood(),
            Mood::Surprised,
            "a later wave (80) cannot replace an error (90)"
        );
        moods.trigger(AppEvent::ReminderDue);
        assert_eq!(
            moods.mood(),
            Mood::Surprised,
            "a reminder (85) cannot replace an error (90)"
        );

        let mut reminder = MoodController::new();
        reminder.tick(0);
        reminder.trigger(AppEvent::ReminderDue);
        assert_eq!(reminder.mood(), Mood::Alert);
        reminder.trigger(AppEvent::TaskCompleted);
        assert_eq!(
            reminder.mood(),
            Mood::Alert,
            "a success reaction (80) cannot replace a reminder (85)"
        );
    }

    #[test]
    fn reaction_expires_correctly_after_long_uptime() {
        // Regression: a host that resets the animation clock must not
        // extend reaction deadlines (the controller clock never resets).
        let mut moods = MoodController::new();
        moods.tick(60_000);
        moods.trigger(AppEvent::PointerWave);
        assert_eq!(moods.mood(), Mood::Wave);
        // Host resets its *playback* clock; controller keeps its own.
        moods.tick(1_000);
        assert_eq!(
            moods.mood(),
            Mood::Wave,
            "controller clock is monotonic, not reset"
        );
        moods.tick(61_499);
        assert_eq!(moods.mood(), Mood::Wave);
        moods.tick(61_500);
        assert_eq!(moods.mood(), Mood::Lazy, "wave expires at its deadline");
    }

    #[test]
    fn frame_selection_honors_authored_duration() {
        // lazy: 8 frames over 9000ms => 1125ms per frame.
        let strips = HashMap::from([(
            (Mood::Lazy, "compact"),
            Strip {
                width: 28,
                height: 28,
                frames: vec![vec![0; 28 * 28 * 4]; 8],
                duration_ms: 9000,
                looping: true,
            },
        )]);
        let store = SpriteStore {
            base: strips.clone(),
            strips,
            full: HashMap::new(),
            skin: Skin::Classic,
        };
        let (frame, _, _) = store.frame(Mood::Lazy, "compact", 0).unwrap();
        assert_eq!(frame.len(), 28 * 28 * 4);
        // At 1124ms still frame 0; at 1125ms frame 1; at 9000ms frame 0 (loop).
        assert_eq!(index_for(&store, Mood::Lazy, "compact", 1124), 0);
        assert_eq!(index_for(&store, Mood::Lazy, "compact", 1125), 1);
        assert_eq!(index_for(&store, Mood::Lazy, "compact", 9000), 0);
    }

    fn index_for(store: &SpriteStore, mood: Mood, variant: &str, elapsed: u64) -> usize {
        let strip = store.strip(mood, variant).unwrap();
        strip.frame_index(elapsed)
    }

    #[test]
    fn finished_one_shot_owes_no_redraw() {
        // A completed non-looping strip holds its last frame; scheduling
        // must report "no next frame" instead of ticking forever (the
        // idle frame pump slept only when ms_to_next_frame said MAX).
        let strip = Strip {
            width: 4,
            height: 4,
            frames: vec![vec![0; 4 * 4 * 4]; 4],
            duration_ms: 480,
            looping: false,
        };
        assert!(strip.ms_to_next_frame(100) <= 120);
        assert_eq!(strip.ms_to_next_frame(479), 1);
        assert_eq!(strip.ms_to_next_frame(480), u64::MAX);
        assert_eq!(strip.ms_to_next_frame(60_000), u64::MAX);

        // Looping strips never stop owing frames.
        let looping = Strip {
            looping: true,
            ..strip
        };
        assert!(looping.ms_to_next_frame(60_000) != u64::MAX);
    }

    #[test]
    fn one_shot_strips_hold_final_frame() {
        let strips = HashMap::from([(
            (Mood::Surprised, "compact"),
            Strip {
                width: 28,
                height: 28,
                frames: vec![vec![0; 28 * 28 * 4]; 4],
                duration_ms: 480,
                looping: false,
            },
        )]);
        let store = SpriteStore {
            base: strips.clone(),
            strips,
            full: HashMap::new(),
            skin: Skin::Classic,
        };
        assert_eq!(index_for(&store, Mood::Surprised, "compact", 100), 0);
        assert_eq!(index_for(&store, Mood::Surprised, "compact", 470), 3);
        // After the one-shot completes, hold the last frame.
        assert_eq!(index_for(&store, Mood::Surprised, "compact", 10_000), 3);
    }

    #[test]
    fn full_variant_decodes_lazily_per_skin() {
        // Build a tiny mascot dir: 2 compact + 2 full frames of lazy.
        let dir =
            std::env::temp_dir().join(format!("lekuvo-mascot-lazy-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"moods":{"lazy":{
                "compact":{"frames":2,"duration_ms":1000,"loop":true},
                "full":{"frames":2,"duration_ms":1000,"loop":true}}}}"#,
        )
        .unwrap();
        // Blue body pixel so skin tinting is observable.
        let px = image::Rgba([30u8, 80, 220, 255]);
        for variant in ["compact", "full"] {
            for i in 0..2 {
                image::RgbaImage::from_pixel(4, 4, px)
                    .save(dir.join(format!("lazy-{variant}-{i:02}.png")))
                    .unwrap();
            }
        }

        let mut store = SpriteStore::load(&dir).unwrap();
        // Scheduling/animation queries must not force a full decode.
        assert!(store.is_animated(Mood::Lazy, "full"));
        assert!(store.ms_to_next_frame(Mood::Lazy, &["full"], 0) <= 500);
        assert!(
            !store.full_decoded(Mood::Lazy, Skin::Classic),
            "full strip must not decode at load or for scheduling"
        );
        // Compact is eager and works immediately.
        assert!(store.frame(Mood::Lazy, "compact", 0).is_some());
        assert!(!store.full_decoded(Mood::Lazy, Skin::Classic));

        // First full access decodes the classic cell.
        let (rgba, w, h) = store.frame(Mood::Lazy, "full", 0).unwrap();
        assert_eq!((w, h), (4, 4));
        assert_eq!(&rgba[0..4], &[30, 80, 220, 255], "classic = untinted");
        assert!(store.full_decoded(Mood::Lazy, Skin::Classic));
        assert!(!store.full_decoded(Mood::Lazy, Skin::Meadow));

        // A skin switch evicts the old palette immediately, then
        // decodes+tints the new one on demand.
        store.set_skin(Skin::Meadow);
        assert!(
            !store.full_decoded(Mood::Lazy, Skin::Classic),
            "classic palette must be evicted on skin change"
        );
        assert!(!store.full_decoded(Mood::Lazy, Skin::Meadow));
        let (rgba, _, _) = store.frame(Mood::Lazy, "full", 0).unwrap();
        assert_ne!(&rgba[0..4], &[30, 80, 220, 255], "meadow tints full");
        assert!(store.full_decoded(Mood::Lazy, Skin::Meadow));

        // Retention stays bounded to the active palette no matter
        // how many skins are visited in a session.
        for skin in [Skin::Sunset, Skin::Dusk, Skin::Classic] {
            store.set_skin(skin);
            assert!(store.frame(Mood::Lazy, "full", 0).is_some());
            let retained = [Skin::Classic, Skin::Meadow, Skin::Sunset, Skin::Dusk]
                .iter()
                .filter(|&&s| store.full_decoded(Mood::Lazy, s))
                .count();
            assert_eq!(retained, 1, "only the active palette is retained");
            assert!(store.full_decoded(Mood::Lazy, skin));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositing_blends_and_replaces() {
        // 2x2 red dst, 1x1 half-transparent blue sprite scaled to 2x2.
        let mut dst = [255u8, 0, 0, 255].repeat(4);
        let sprite = vec![0u8, 0, 255, 128];
        composite(&mut dst, 2, (0, 0, 2, 2), &sprite, 1, 1);
        // Gamma-correct: 50% blue over red in linear light is
        // (187,0,188,255) — linear ~0.5 encodes to sRGB ~188, not
        // the sRGB-space 128 (alpha 128/255 is slightly over half).
        assert_eq!(&dst[0..4], &[187, 0, 188, 255]);
        let opaque = vec![0u8, 0, 255, 255];
        composite(&mut dst, 2, (0, 0, 2, 2), &opaque, 1, 1);
        assert_eq!(&dst[0..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn compositing_minifies_with_area_average() {
        // A 2x2 sprite minified to 1x1 averages its four pixels.
        let mut dst = [0u8, 0, 0, 0];
        let sprite: Vec<u8> = [
            [255, 0, 0, 255],   // red
            [0, 255, 0, 255],   // green
            [0, 0, 255, 255],   // blue
            [255, 255, 0, 255], // yellow
        ]
        .concat();
        composite(&mut dst, 1, (0, 0, 1, 1), &sprite, 2, 2);
        // Linear-light average: r/g linear 0.5 -> sRGB 188,
        // b linear 0.25 -> sRGB 137 (not sRGB-space 128/128/64).
        assert_eq!(dst, [188, 188, 137, 255]);

        // Premultiplied box filter: a 3x1 sprite that is opaque only in
        // its middle pixel covers one third of the destination pixel,
        // so it minifies to white at one-third coverage — color
        // undiluted, opacity diluted by area, exactly like a
        // high-quality downscaler.
        let mut dst2 = [0u8, 0, 0, 0];
        let sprite2: Vec<u8> = [[0, 0, 0, 0], [255, 255, 255, 255], [0, 0, 0, 0]].concat();
        composite(&mut dst2, 1, (0, 0, 1, 1), &sprite2, 3, 1);
        assert_eq!(&dst2[0..4], &[255, 255, 255, 85]);
    }
}

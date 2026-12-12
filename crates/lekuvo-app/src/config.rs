//! Configuration, settings, resource discovery, placement.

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

/// Window size: the pill plus the fully expanded card (reference stage:
/// pill 240-276 wide, card 600x392, hanging mascot included), so
/// expanding never resizes the window (presenting stays a fixed-size
/// blit and the silhouette morphs via CSS width/height transitions).
pub(crate) const WIN_W: u16 = 760;
pub(crate) const WIN_H: u16 = 560;
/// The expanded card's full height (the `index.html` card's settled
/// `392px`); the sprite-compositing guard allows a few px of spring
/// overshoot/settle tolerance around it.
pub(crate) const CARD_FULL_H: f32 = 392.0;
/// Input rectangles grow by this much so edges are not hairline targets.
pub(crate) const INPUT_PAD: i16 = 6;
/// Keep-above re-assert cadence (the Layzee-proven value).
pub(crate) const ABOVE_TICK: Duration = Duration::from_secs(2);
/// Clock refresh cadence.
pub(crate) const CLOCK_TICK: Duration = Duration::from_secs(1);
/// Collapse the card after this idle time.
pub(crate) const COLLAPSE_AFTER: Duration = Duration::from_secs(8);
/// Collapse the card this long after the pointer leaves the overlay.
pub(crate) const HOVER_COLLAPSE_AFTER: Duration = Duration::from_millis(1500);
/// Tuck the pill after this idle time (unless media is playing).
pub(crate) const TUCK_AFTER: Duration = Duration::from_secs(12);
/// Drag threshold before a press becomes a window drag.
pub(crate) const DRAG_THRESHOLD: f32 = 5.0;
/// Cap on poll sleep so channels and timers stay responsive.
pub(crate) const POLL_CAP: Duration = Duration::from_millis(100);
/// Pomodoro session / break lengths.
pub(crate) const FOCUS_SECONDS: u64 = 25 * 60;
pub(crate) const BREAK_SECONDS: u64 = 5 * 60;
/// How often the compact pill rotates between live activities.
pub(crate) const LIVE_ROTATE: Duration = Duration::from_millis(3800);
/// A toast shows for this long before auto-dismissing.
pub(crate) const TOAST_LINGER: Duration = Duration::from_secs(6);
/// AI quota collector cadence (the develop UI polls every 30s; the
/// collector shells out to python, so this build polls less eagerly).
pub(crate) const AI_POLL: Duration = Duration::from_secs(60);
/// Google Home collector cadence.
pub(crate) const GHOME_POLL: Duration = Duration::from_secs(60);
/// Calendar month names (local-time mini calendar).
pub(crate) const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
];

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Settings {
    /// Window x the bar was dropped at (root coordinates). The bar
    /// moves freely: this is the exact release position, restored
    /// as-is at startup. `None` until the first placement.
    pub(crate) island_x: Option<i32>,
    /// Window y the bar was dropped at (root coordinates).
    pub(crate) island_y: Option<i32>,
    /// Legacy zone id (`tl`..`br`) from builds that snapped to zones:
    /// honored once when no exact position has been saved yet, then
    /// replaced by exact coordinates on the first save.
    pub(crate) island_pos: Option<String>,
    /// Whether the pill automatically tucks/hides when idle.
    pub(crate) auto_hide: bool,
    /// Color theme: `classic` | `meadow` | `sunset` | `dusk`.
    pub(crate) theme: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            island_x: None,
            island_y: None,
            island_pos: Some("tc".to_owned()),
            auto_hide: false,
            theme: "classic".to_owned(),
        }
    }
}

/// Theme names in picker order.
pub(crate) const THEMES: [&str; 4] = ["classic", "meadow", "sunset", "dusk"];

/// The album-art slot file inside the user's cache dir.
pub(crate) fn settings_art_cache() -> PathBuf {
    let mut path = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"));
    path.push("lekuvo");
    std::fs::create_dir_all(&path).ok();
    path.join("art.png")
}

pub(crate) fn settings_path() -> PathBuf {
    let mut path = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    path.push("lekuvo");
    std::fs::create_dir_all(&path).ok();
    path.join("settings.json")
}

pub(crate) fn load_settings() -> Settings {
    let Ok(raw) = std::fs::read_to_string(settings_path()) else {
        return Settings::default();
    };
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let object = value.as_object();
    Settings {
        island_x: object
            .and_then(|o| o.get("island_x"))
            .and_then(|v| v.as_i64())
            .map(|v| v as i32),
        island_y: object
            .and_then(|o| o.get("island_y"))
            .and_then(|v| v.as_i64())
            .map(|v| v as i32),
        // Legacy zone-only files keep working until the first drag
        // save replaces them with exact coordinates. Files saved by
        // the free-placement builds carry no island_pos at all.
        island_pos: object
            .and_then(|o| o.get("island_pos"))
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        auto_hide: object
            .and_then(|o| o.get("auto_hide"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        theme: object
            .and_then(|o| o.get("theme"))
            .and_then(|v| v.as_str())
            .filter(|name| THEMES.contains(name))
            .unwrap_or("classic")
            .to_owned(),
    }
}

pub(crate) fn save_settings(settings: &Settings) {
    let json = serde_json::json!({
        "island_x": settings.island_x,
        "island_y": settings.island_y,
        "auto_hide": settings.auto_hide,
        "theme": settings.theme,
    });
    if let Err(error) = std::fs::write(settings_path(), serde_json::to_string_pretty(&json).unwrap()) {
        eprintln!("lekuvo: cannot save settings: {error}");
    }
}

// ---------------------------------------------------------------------------
// App assets
// ---------------------------------------------------------------------------

/// Sandboxed file resolver for the app directory (the velqu-lab pattern),
/// plus one host-managed slot: `art/current.png` serves the album-art
/// file the app rewrites on every track change (paired with
/// `VelquView::clear_images()` so the same `src` re-decodes).
pub(crate) struct DirAssets {
    pub(crate) root: PathBuf,
    pub(crate) art_path: PathBuf,
}

impl AssetResolver for DirAssets {
    fn resolve(&self, request: AssetRequest<'_>) -> Option<Asset> {
        let rel = request.path.trim_start_matches("./");
        if rel.starts_with('/') || rel.split(['/', '\\']).any(|segment| segment == "..") {
            return None;
        }
        if rel == "art/current.png" {
            let bytes = std::fs::read(&self.art_path).ok()?;
            return Some(Asset {
                id: velqu_view::SourceId::new(rel),
                bytes,
            });
        }
        let bytes = std::fs::read(self.root.join(rel)).ok()?;
        Some(Asset {
            id: velqu_view::SourceId::new(rel),
            bytes,
        })
    }
}

pub(crate) fn resolve_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|path| path.exists()).cloned()
}

/// Resource roots, in priority order:
/// 1. `LEKUVO_APP` / `LEKUVO_MASCOT` environment overrides.
/// 2. An installed data dir: `$XDG_DATA_HOME/lekuvo` or
///    `~/.local/share/lekuvo` (relative to the executable for
///    system-wide installs: `<exe>/../share/lekuvo`).
/// 3. The development checkout, relative to the executable or cwd.
pub(crate) fn discover_resources() -> (PathBuf, PathBuf) {
    let exe = std::env::current_exe().ok();
    let mut app_candidates: Vec<PathBuf> = Vec::new();
    let mut mascot_candidates: Vec<PathBuf> = Vec::new();

    if let Some(dir) = std::env::var_os("LEKUVO_APP") {
        app_candidates.push(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("LEKUVO_MASCOT") {
        mascot_candidates.push(PathBuf::from(dir));
    }

    // Installed layout: <prefix>/bin/lekuvo + <prefix>/share/lekuvo/{app,assets}
    let xdg_data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
        });
    let installed = xdg_data.join("lekuvo");
    app_candidates.push(installed.join("app"));
    mascot_candidates.push(installed.join("assets/mascot"));
    if let Some(exe) = exe.as_deref() {
        let exe = exe.to_path_buf();
        if let Some(bin) = exe.parent()
            && let Some(prefix) = bin.parent()
        {
            let share = prefix.join("share/lekuvo");
            app_candidates.push(share.join("app"));
            mascot_candidates.push(share.join("assets/mascot"));
            // Development checkout: <repo>/target/(debug|release)/lekuvo
            if let Some(target) = bin.parent()
                && let Some(repo) = target.parent()
            {
                app_candidates.push(repo.join("app"));
                mascot_candidates.push(repo.join("assets/mascot"));
            }
        }
    }
    // Last resort: cwd-relative (cargo run from the crate).
    app_candidates.push(PathBuf::from("app"));
    mascot_candidates.push(PathBuf::from("assets/mascot"));

    let app = resolve_dir(&app_candidates)
        .unwrap_or_else(|| panic!(
            "cannot find the lekuvo app/ document directory; set LEKUVO_APP or install with `./install.sh`"
        ));
    // The mascot is optional (the notch runs without it); pick the first
    // existing candidate or the last one for the warning message.
    let mascot = resolve_dir(&mascot_candidates)
        .unwrap_or_else(|| mascot_candidates.last().cloned().unwrap_or_default());
    (app, mascot)
}

// ---------------------------------------------------------------------------
// Zone placement
// ---------------------------------------------------------------------------

/// Root coordinates for the window given a zone and the workarea. Top
/// and bottom zones hug the workarea edge exactly (the reference notch
/// flush against the screen edge — no margin gap above/below the pill).
pub(crate) fn zone_geometry(zone: &str, workarea: Geometry) -> (i16, i16) {
    let margin = 8i16;
    let mut chars = zone.chars();
    let vertical = chars.next().unwrap_or('t');
    let horizontal = chars.next().unwrap_or('c');
    let x = match horizontal {
        'l' => workarea.x + margin,
        'r' => workarea.x + workarea.width.saturating_sub(WIN_W) as i16 - margin,
        _ => workarea.x + (workarea.width.saturating_sub(WIN_W) / 2) as i16,
    };
    let y = match vertical {
        // Middle zones center the pill row (46px), not the window, so
        // the card still has room to open downward inside the window.
        'm' => workarea.y + (workarea.height.saturating_sub(46) / 2) as i16,
        'b' => workarea.y + workarea.height.saturating_sub(WIN_H) as i16,
        // Top zones: flush — the pill's top edge IS the window's top
        // edge, and the window sits at the workarea's top edge.
        _ => workarea.y,
    };
    (x.max(workarea.x), y.max(workarea.y))
}

/// The zone a window dropped at `x,y` belongs to (thirds of the workarea).
pub(crate) fn zone_of(x: i16, y: i16, workarea: Geometry) -> String {
    let cx = x as i32 + WIN_W as i32 / 2;
    let cy = y as i32 + WIN_H as i32 / 2;
    let third_x = workarea.width as i32 / 3;
    let third_y = workarea.height as i32 / 3;
    let wx = (cx - workarea.x as i32).clamp(0, workarea.width as i32 - 1);
    let wy = (cy - workarea.y as i32).clamp(0, workarea.height as i32 - 1);
    let vertical = ['t', 'm', 'b'][(wy / third_y).clamp(0, 2) as usize];
    let horizontal = ['l', 'c', 'r'][(wx / third_x).clamp(0, 2) as usize];
    format!("{vertical}{horizontal}")
}

pub(crate) fn clamp_free(x: i16, y: i16, workarea: Geometry) -> (i16, i16) {
    let max_x = workarea.x + workarea.width.saturating_sub(WIN_W) as i16;
    let max_y = workarea.y + workarea.height.saturating_sub(WIN_H) as i16;
    (
        x.clamp(workarea.x, max_x.max(workarea.x)),
        y.clamp(workarea.y, max_y.max(workarea.y)),
    )
}

/// Whether a window at `x,y` shows no pixel inside the workarea.
pub(crate) fn fully_off_workarea(x: i16, y: i16, workarea: Geometry) -> bool {
    let (wx, wy) = (i32::from(x), i32::from(y));
    let (ax, ay, aw, ah) = (
        i32::from(workarea.x),
        i32::from(workarea.y),
        i32::from(workarea.width),
        i32::from(workarea.height),
    );
    wx + i32::from(WIN_W) <= ax || wx >= ax + aw || wy + i32::from(WIN_H) <= ay || wy >= ay + ah
}

/// Whether `zone` is one of the nine real zone ids (legacy saves could
/// carry `free` or garbage).
pub(crate) fn is_zone_id(zone: &str) -> bool {
    matches!(
        zone,
        "tl" | "tc" | "tr" | "ml" | "mc" | "mr" | "bl" | "bc" | "br"
    )
}

/// The window's startup placement: position plus the zone id that feeds
/// the document's layout orientation. The bar moves freely, so an exact
/// saved x,y restores as dropped and its zone derives from the restored
/// position (`zone_of`); a legacy zone-only file keeps its zone id and
/// converts through `zone_geometry`; a first run defaults to the flush
/// top-center reference spot. The one clamp lives here and only at
/// startup: a position that would show no pixel inside the workarea is
/// pulled back in. Restores never clamp a partially visible window.
pub(crate) fn restore_position(settings: &Settings, workarea: Geometry) -> ((i16, i16), String) {
    match (settings.island_x, settings.island_y) {
        (Some(x), Some(y)) => {
            let x = x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let y = y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let (x, y) = if fully_off_workarea(x, y, workarea) {
                clamp_free(x, y, workarea)
            } else {
                (x, y)
            };
            ((x, y), zone_of(x, y, workarea))
        }
        _ => {
            let zone = settings
                .island_pos
                .as_deref()
                .filter(|zone| is_zone_id(zone))
                .unwrap_or("tc")
                .to_owned();
            (zone_geometry(&zone, workarea), zone)
        }
    }
}

// ---------------------------------------------------------------------------
// Clock (local time via libc; no chrono dependency)
// ---------------------------------------------------------------------------

pub(crate) fn local_hhmm() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

// ---------------------------------------------------------------------------
// Main loop
// ---------------------------------------------------------------------------


#[cfg(test)]
mod placement_tests {
    use super::*;

    fn settings_at(x: Option<i32>, y: Option<i32>, zone: Option<&str>) -> Settings {
        Settings {
            island_x: x,
            island_y: y,
            island_pos: zone.map(str::to_owned),
            auto_hide: false,
            theme: "classic".to_owned(),
        }
    }

    #[test]
    fn top_and_bottom_zones_sit_flush_at_the_workarea_edge() {
        let workarea = Geometry { x: 0, y: 27, width: 1920, height: 1040 };
        assert_eq!(zone_geometry("tc", workarea).1, workarea.y, "top zone: flush, no margin gap");
        assert_eq!(
            zone_geometry("bc", workarea).1,
            workarea.y + workarea.height as i16 - WIN_H as i16,
            "bottom zone: flush, no margin gap"
        );
        // The pill row (46px) still centers for middle zones.
        assert_eq!(zone_geometry("mc", workarea).1, workarea.y + (1040 - 46) / 2);
    }

    #[test]
    fn exact_position_restores_untouched() {
        let workarea = Geometry { x: 0, y: 0, width: 1920, height: 1080 };
        // The bar moves freely: the saved drop position restores as-is.
        // Even a partially off-screen window is not clamped — the one
        // clamp only fires when NO pixel would show.
        let ((x, y), _) = restore_position(&settings_at(Some(-400), Some(500), None), workarea);
        assert_eq!((x, y), (-400, 500));
        let ((x, y), _) = restore_position(&settings_at(Some(1800), Some(900), None), workarea);
        assert_eq!((x, y), (1800, 900));
    }

    #[test]
    fn fully_off_screen_position_is_pulled_back_at_startup_only() {
        let workarea = Geometry { x: 0, y: 0, width: 1920, height: 1080 };
        let ((x, y), _) = restore_position(&settings_at(Some(5000), Some(2000), None), workarea);
        assert!(
            x + WIN_W as i16 <= workarea.x + workarea.width as i16
                && y + WIN_H as i16 <= workarea.y + workarea.height as i16
        );
        let ((x, y), _) = restore_position(&settings_at(Some(-2000), Some(-2000), None), workarea);
        assert!(x >= workarea.x && y >= workarea.y);
    }

    #[test]
    fn legacy_zone_file_converts_and_keeps_its_orientation_zone() {
        let workarea = Geometry { x: 0, y: 0, width: 1920, height: 1080 };
        let ((x, y), zone) = restore_position(&settings_at(None, None, Some("tc")), workarea);
        assert_eq!(((x, y), zone.as_str()), (zone_geometry("tc", workarea), "tc"));
        // Middle zones keep their zone id: the window-center heuristic
        // (zone_of) would misread a vertically centered pill row as a
        // bottom zone and flip the layout orientation.
        let ((_, _), zone) = restore_position(&settings_at(None, None, Some("mc")), workarea);
        assert_eq!(zone, "mc");
        // A legacy `free` (or garbage) id falls back to the top-center default.
        let ((x, y), zone) = restore_position(&settings_at(None, None, Some("free")), workarea);
        assert_eq!(((x, y), zone.as_str()), (zone_geometry("tc", workarea), "tc"));
    }

    #[test]
    fn exact_restore_derives_the_zone_from_the_position() {
        let workarea = Geometry { x: 0, y: 0, width: 1920, height: 1080 };
        let ((_, _), zone) = restore_position(&settings_at(Some(100), Some(980), None), workarea);
        assert_eq!(zone, zone_of(100, 980, workarea));
    }
}


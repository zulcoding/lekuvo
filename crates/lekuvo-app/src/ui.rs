//! VelquView document writes and pointer/input geometry.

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

/// Push the whole focus sub-state into the document in one write.
pub(crate) fn write_focus(view: &mut VelquView, focus: &FocusTimer) {
    let _ = view.write_state(
        "focus",
        ReactiveValue::Object(vec![
            ("clock".to_owned(), ReactiveValue::String(focus.clock())),
            ("pct".to_owned(), ReactiveValue::Number(focus.pct() as f64)),
            ("running".to_owned(), ReactiveValue::Bool(focus.running)),
            (
                "mode".to_owned(),
                ReactiveValue::String(
                    if focus.mode_focus { "focus" } else { "break" }.to_owned(),
                ),
            ),
            ("sessions".to_owned(), ReactiveValue::Number(focus.sessions as f64)),
        ]),
    );
}

/// Show a toast with the given copy; resets the linger deadline.
pub(crate) fn show_toast(view: &mut VelquView, title: &str, sub: &str) {
    show_toast_with_actions(view, title, sub, &[]);
}

/// Show a toast with up to two action buttons (`label`, `primary`);
/// the event loop dispatches their ids `toast-act-0` / `toast-act-1`.
pub(crate) fn show_toast_with_actions(view: &mut VelquView, title: &str, sub: &str, actions: &[(&str, bool)]) {
    let mut fields = vec![
        ("visible".to_owned(), ReactiveValue::Bool(true)),
        ("title".to_owned(), ReactiveValue::String(title.to_owned())),
        ("sub".to_owned(), ReactiveValue::String(sub.to_owned())),
    ];
    for (slot, path_prefix) in [(0, "has0"), (1, "has1")] {
        if let Some((label, primary)) = actions.get(slot) {
            fields.push((path_prefix.to_owned(), ReactiveValue::Bool(true)));
            fields.push((
                format!("label{slot}"),
                ReactiveValue::String((*label).to_owned()),
            ));
            fields.push((format!("primary{slot}"), ReactiveValue::Bool(*primary)));
        } else {
            fields.push((path_prefix.to_owned(), ReactiveValue::Bool(false)));
            fields.push((format!("label{slot}"), ReactiveValue::String(String::new())));
            fields.push((format!("primary{slot}"), ReactiveValue::Bool(false)));
        }
    }
    let _ = view.write_state("toast", ReactiveValue::Object(fields));
}

pub(crate) fn hide_toast(view: &mut VelquView) {
    let _ = view.write_state("toast.visible", ReactiveValue::Bool(false));
}

/// What the toast's action buttons do when clicked.
/// index of today's cell when viewing the current month.
pub(crate) fn write_calendar(view: &mut VelquView, month_offset: i32) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let mut year = tm.tm_year + 1900;
        let mut month0 = tm.tm_mon + month_offset;
        year += month0.div_euclid(12);
        month0 = month0.rem_euclid(12);

        let days_in_month: i64 = match month0 {
            0 | 2 | 4 | 6 | 7 | 9 | 11 => 31,
            3 | 5 | 8 | 10 => 30,
            // Gregorian leap rule.
            1 => {
                let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
                if leap {
                    29
                } else {
                    28
                }
            }
            _ => 30,
        };

        // Weekday of the 1st: mktime normalizes the placeholder day out.
        let mut first: libc::tm = std::mem::zeroed();
        first.tm_year = year - 1900;
        first.tm_mon = month0;
        first.tm_mday = 1;
        first.tm_hour = 12;
        let stamp = libc::mktime(&mut first);
        let mut wd: libc::tm = std::mem::zeroed();
        libc::localtime_r(&stamp, &mut wd);
        let lead = (wd.tm_wday + 6) % 7; // Monday = 0

        let mut cells: Vec<ReactiveValue> = Vec::with_capacity(42);
        for _ in 0..lead {
            cells.push(ReactiveValue::Number(0.0));
        }
        for day in 1..=days_in_month {
            cells.push(ReactiveValue::Number(day as f64));
        }
        while cells.len() < 42 {
            cells.push(ReactiveValue::Number(0.0));
        }
        // Today's cell only highlights on the real month.
        let today: f64 = if month_offset == 0 {
            (lead + tm.tm_mday as i32 - 1) as f64
        } else {
            -1.0
        };

        let _ = view.write_state(
            "cal.month",
            ReactiveValue::String(format!("{} {}", MONTHS[month0 as usize], year)),
        );
        let _ = view.write_state("cal.days", ReactiveValue::Array(cells));
        let _ = view.write_state("cal.today", ReactiveValue::Number(today));
    }
}

/// Pushes collector AI results into the document (up to 4 quota rows).
pub(crate) fn write_ai_state(view: &mut VelquView, raw: &serde_json::Value) {
    let accounts = collectors::ai_accounts(raw);
    let write = |view: &mut VelquView, slot: usize, account: Option<&collectors::AiAccount>| {
        let (name, short, pct, color, reset) = match account {
            Some(a) => (
                a.name.clone(),
                a.short.clone(),
                a.used_pct.round(),
                collectors::used_color(a.used_pct).to_owned(),
                a.reset.clone().unwrap_or_else(|| "no reset window".to_owned()),
            ),
            None => (
                String::new(),
                String::new(),
                0.0,
                "#86E3C3".to_owned(),
                String::new(),
            ),
        };
        let _ = view.write_state(&format!("ai.a{slot}.name"), ReactiveValue::String(name));
        let _ = view.write_state(&format!("ai.a{slot}.short"), ReactiveValue::String(short));
        let _ = view.write_state(&format!("ai.a{slot}.pct"), ReactiveValue::Number(pct));
        let _ = view.write_state(&format!("ai.a{slot}.color"), ReactiveValue::String(color));
        let _ = view.write_state(&format!("ai.a{slot}.reset"), ReactiveValue::String(reset));
    };
    let _ = view.write_state("ai.has", ReactiveValue::Bool(true));
    let _ = view.write_state(
        "ai.text",
        ReactiveValue::String(collectors::ai_summary(raw)),
    );
    let _ = view.write_state("ai.error", ReactiveValue::String(String::new()));
    let _ = view.write_state(
        "ai.count",
        ReactiveValue::Number(accounts.len() as f64),
    );
    for slot in 0..4usize {
        write(view, slot, accounts.get(slot));
    }
}

/// Collector failure: surface it in the AI panel, keep old rows hidden.
pub(crate) fn write_ai_error(view: &mut VelquView, error: &str) {
    let _ = view.write_state("ai.has", ReactiveValue::Bool(false));
    let _ = view.write_state("ai.error", ReactiveValue::String(error.to_owned()));
}

/// Pushes ghome status into the document (up to 8 device rows).
pub(crate) fn write_ghome_state(view: &mut VelquView, raw: &serde_json::Value) {
    let status = collectors::ghome_status(raw);
    let _ = view.write_state("home.has", ReactiveValue::Bool(true));
    let _ = view.write_state("home.error", ReactiveValue::String(String::new()));
    let _ = view.write_state("home.live", ReactiveValue::Bool(status.live));
    let _ = view.write_state("home.active", ReactiveValue::Number(status.active as f64));
    let _ = view.write_state("home.total", ReactiveValue::Number(status.total as f64));
    for slot in 0..8usize {
        let (id, name, room, kind, on, offline) = match status.devices.get(slot) {
            Some(d) => (
                d.id.clone(),
                d.name.clone(),
                d.room.clone(),
                d.kind.clone(),
                d.on,
                d.offline,
            ),
            None => (
                String::new(),
                String::new(),
                String::new(),
                "switch".to_owned(),
                false,
                false,
            ),
        };
        let _ = view.write_state(&format!("home.d{slot}.id"), ReactiveValue::String(id));
        let _ = view.write_state(&format!("home.d{slot}.name"), ReactiveValue::String(name));
        let _ = view.write_state(&format!("home.d{slot}.room"), ReactiveValue::String(room));
        let _ = view.write_state(&format!("home.d{slot}.kind"), ReactiveValue::String(kind));
        let _ = view.write_state(&format!("home.d{slot}.on"), ReactiveValue::Bool(on));
        let _ = view.write_state(&format!("home.d{slot}.offline"), ReactiveValue::Bool(offline));
    }
}

/// Disarms the exit confirmation (card closed or collapsed).
pub(crate) fn disarm_exit(view: &mut VelquView, armed: &mut bool) {
    if *armed {
        *armed = false;
        let _ = view.write_state("exit.armed", ReactiveValue::Bool(false));
    }
}

/// Flips a boolean state path (system chips) and marks the frame dirty.
pub(crate) fn toggle_state(view: &mut VelquView, path: &str, dirty: &mut bool) {
    let next = view
        .reactive_state()
        .map(|state| !state.get_path(path).truthy())
        .unwrap_or(true);
    let _ = view.write_state(path, ReactiveValue::Bool(next));
    *dirty = true;
}

/// All-on / all-off: ONE batch command for all known device rows
/// (Dot PR#2: per-device sends silently applied partially when the
/// bounded queue filled). Failure is surfaced in the Home panel.
pub(crate) fn send_ghome_all(view: &mut VelquView, collectors: &collectors::Collectors, action: &str) {
    if !collectors.available {
        return;
    }
    let mut ids = Vec::new();
    if let Some(state) = view.reactive_state() {
        for slot in 0..8usize {
            if let ReactiveValue::String(device_id) = state.get_path(&format!("home.d{slot}.id"))
                && !device_id.is_empty()
            {
                ids.push(device_id);
            }
        }
    }
    if ids.is_empty() {
        return;
    }
    if let Err(error) = collectors::enqueue_ghome_all(&collectors.cmd_tx, action, ids) {
        write_ghome_error(view, &error);
    }
}

/// Collector failure: surface it in the Home panel.
pub(crate) fn write_ghome_error(view: &mut VelquView, error: &str) {
    let _ = view.write_state("home.error", ReactiveValue::String(error.to_owned()));
}

/// Registers the bundled UI fonts (SIL OFL 1.1, see app/fonts/). Outfit
/// carries display text (clock, titles, timers); Nunito is the body face.
/// Missing files or bad data are non-fatal: the renderer falls back to its
/// bundled DejaVu faces per family lookup.
pub(crate) fn register_fonts(view: &mut VelquView, app_dir: &Path) {
    let load = |name: &str| -> Option<Vec<u8>> {
        std::fs::read(app_dir.join("fonts").join(format!("{name}.ttf"))).ok()
    };
    let register = |view: &mut VelquView, family: &str, regular: &str, bold: &str| {
        let (Some(regular), Some(bold)) = (load(regular), load(bold)) else {
            eprintln!("lekuvo: fonts missing; {family} falls back to DejaVu");
            return;
        };
        if let Err(error) = view.register_font(family, regular, Some(bold)) {
            eprintln!("lekuvo: font {family}: {error}");
        }
    };
    register(view, "Outfit", "Outfit-400", "Outfit-700");
    register(view, "Nunito", "Nunito-400", "Nunito-800");
}

/// Applies the settings' color theme end to end: swaps the `theme`
/// stylesheet (VelquView replaces a sheet by id and re-layouts), tells
/// the document (picker selection ring), and re-tints the mascot.
pub(crate) fn apply_theme(
    view: &mut VelquView,
    sprites: &mut Option<SpriteStore>,
    app_dir: &Path,
    name: &str,
) -> Result<(), String> {
    if !THEMES.contains(&name) {
        return Err(format!("unknown theme {name:?}"));
    }
    let path = app_dir.join(format!("theme-{name}.css"));
    let css = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    // Validate before changing the active sheet or picker. The renderer's
    // stylesheet loader accepts nonempty but malformed CSS with diagnostics.
    let mut probe = VelquView::new();
    probe.load_stylesheet(StylesheetSource::new("theme", css.clone()))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let diagnostics = probe.css_diagnostics();
    if !diagnostics.is_empty() {
        return Err(format!("{}: {}", path.display(), diagnostics.join("; ")));
    }
    view.write_state("theme", ReactiveValue::String(name.to_owned()))
        .map_err(|error| format!("theme state: {error}"))?;
    // Loading the same nonempty CSS has already succeeded in the probe.
    view.load_stylesheet(StylesheetSource::new("theme", css))
        .map_err(|error| format!("theme stylesheet: {error}"))?;
    if let Some(sprites) = sprites.as_mut() {
        sprites.set_skin(lekuvo_mascot::Skin::parse(name));
    }
    Ok(())
}

/// Builds the VelquView document exactly like the live loop: reactive
/// tailwind, the sandboxed asset resolver, `index.html`, every
/// non-theme stylesheet (sorted, like the loader in `main`), and the
/// bundled fonts. Shared by the offline snapshot and bench modes.
pub(crate) fn build_app_view(app_dir: &Path) -> VelquView {
    let mut view = VelquView::new();
    view.enable_tailwind();
    view.enable_reactive();
    view.set_asset_resolver(Rc::new(DirAssets {
        root: app_dir.to_path_buf(),
        art_path: settings_art_cache(),
    }));
    let html = std::fs::read_to_string(app_dir.join("index.html"))
        .unwrap_or_else(|error| panic!("read {}: {error}", app_dir.join("index.html").display()));
    view.load_document(
        DocumentSource::new("lekuvo", html).with_base(app_dir.to_string_lossy().to_string()),
    )
    .expect("document loads");
    let mut stylesheets: Vec<PathBuf> = std::fs::read_dir(app_dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "css"))
        .filter(|path| {
            !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("theme-"))
        })
        .collect();
    stylesheets.sort();
    for path in &stylesheets {
        let css = std::fs::read_to_string(path).unwrap_or_default();
        let _ = view.load_stylesheet(StylesheetSource::new(
            path.file_name().unwrap_or_default().to_string_lossy().to_string(),
            css,
        ));
    }
    for diagnostic in view.css_diagnostics() {
        eprintln!("lekuvo: css: {diagnostic}");
    }
    for diagnostic in view.tailwind_diagnostics() {
        eprintln!("lekuvo: tailwind: {diagnostic}");
    }
    for diagnostic in view.reactive_diagnostics() {
        eprintln!("lekuvo: reactive: {diagnostic}");
    }
    register_fonts(&mut view, app_dir);
    view
}

/// Offline scene capture: renders the canonical UI states to PNGs
/// without creating any window. Enabled with
/// `LEKUVO_SNAPSHOT_HEADLESS=<out-dir>`; writes `pill.png`, `music.png`,
/// `system.png`, and `dusk.png`, then exits. Mascot frames composite the
pub(crate) fn wake(view: &mut VelquView, last_activity: &mut Instant, now: Instant) {
    *last_activity = now;
    let tucked = view
        .reactive_state()
        .map(|s| s.get_path("tucked").truthy())
        .unwrap_or(false);
    if tucked {
        let _ = view.write_state("tucked", ReactiveValue::Bool(false));
    }
}

/// Drag end under free placement: the window stays exactly where the
/// pointer released it (the last drag motion already moved it there —
/// no snap, no clamp, no corrective move). The exact dropped position
/// is persisted for the next startup, and the document's zone state
/// (layout orientation: top/bottom-flush pill styling) is re-derived
/// from where the bar landed.
pub(crate) fn finish_drag(
    win: &mut dyn OverlayHost,
    view: &mut VelquView,
    settings: &mut Settings,
    window_at: (i16, i16),
) {
    let zone = zone_of(window_at.0, window_at.1, win.screen_geometry());
    let _ = view.write_state("zone", ReactiveValue::String(zone.clone()));
    settings.island_pos = None;
    settings.island_x = Some(i32::from(window_at.0));
    settings.island_y = Some(i32::from(window_at.1));
    if std::env::var_os("LEKUVO_DEBUG").is_some() {
        eprintln!(
            "lekuvo: drag end at ({},{}) zone {zone}",
            window_at.0, window_at.1
        );
    }
    save_settings(settings);
}


/// Whether the expanded card is settled open: its layout fact stands at
/// (nearly) the full card height. In-card sprite slots — the hanging
/// mascot and the mirror frame — may only composite while this holds:
/// the card's height transition springs from 0, and during the morph
/// the slots' facts ride over the collapsed pill (a screenshot mid-morph
/// shows him dangling below it), while a collapsed card leaves them laid
/// out below the pill entirely (the renderer neither clips overflow nor
/// the pill's last-known rect via the always-laid-out pill row).
pub(crate) fn input_rects(view: &mut VelquView, viewport: Viewport, mode: InputMode) -> Vec<Rect> {
    let Ok(facts) = view.layout_facts(viewport) else {
        return Vec::new();
    };
    let pad = INPUT_PAD;
    let fact_rect = |fixture: &str| -> Option<Rect> {
        facts
            .nodes
            .iter()
            .find(|fact| fact.fixture_id == fixture)
            .map(|fact| Rect {
                x: fact.x as i16 - pad,
                y: fact.y as i16 - pad,
                width: fact.width as u16 + (pad as u16) * 2,
                height: fact.height as u16 + (pad as u16) * 2,
            })
            // The morphing card collapses to height 0; a zero-area fixture
            // is invisible and must not catch pointer input.
            .filter(|rect| rect.width > (pad as u16) * 2 && rect.height > (pad as u16) * 2)
    };
    // Hidden `vx-show` elements leave no layout facts, so the toast only
    // contributes a rectangle while it is actually visible.
    let toast_rect = fact_rect("toast");
    match mode {
        InputMode::Expanded => {
            let mut rects = Vec::new();
            if let Some(card) = fact_rect("card") {
                rects.push(card);
            }
            if let Some(pill) = fact_rect("pill") {
                rects.push(pill);
            }
            // The hanging mascot overhangs the card (reference behavior:
            // the hit area includes him), and the mirror frame hosts a
            // sprite slot too.
            for fixture in ["mascot-full", "mascot-mirror"] {
                if let Some(rect) = fact_rect(fixture) {
                    rects.push(rect);
                }
            }
            rects.extend(toast_rect);
            rects
        }
        InputMode::Collapsed => fact_rect("pill").into_iter().chain(toast_rect).collect(),
        // The tucked pill keeps opacity (it is display-laid-out, merely
        // transparent), so the sensor strip is the pill's own rect.
        InputMode::Tucked => fact_rect("pill").into_iter().collect(),
    }
}

/// Whether the window-relative point sits inside `rect` grown by
/// `pad` on every side.
pub(crate) fn rect_contains(rect: Rect, x: f32, y: f32, pad: f32) -> bool {
    let (rx, ry, rw, rh) = (
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    );
    x >= rx - pad && x <= rx + rw + pad && y >= ry - pad && y <= ry + rh + pad
}


#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn bundled_themes_render_and_failed_switch_preserves_current_theme() {
        let app_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app");
        let mut view = VelquView::new();
        view.enable_tailwind();
        view.enable_reactive();
        view.load_document(DocumentSource::new(
            "lekuvo",
            std::fs::read_to_string(app_dir.join("index.html")).unwrap(),
        )).unwrap();
        view.load_stylesheet(StylesheetSource::new(
            "base",
            std::fs::read_to_string(app_dir.join("01-notch.css")).unwrap(),
        )).unwrap();
        let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).unwrap();
        view.render(viewport).unwrap();
        view.pump_reactive(&[]);
        let mut sprites = None;
        let mut frames = Vec::new();
        for name in THEMES {
            apply_theme(&mut view, &mut sprites, &app_dir, name).unwrap();
            assert_eq!(view.reactive_state().unwrap().get_path("theme"), ReactiveValue::String(name.to_owned()));
            frames.push(view.render(viewport).unwrap().frame.pixels().to_vec());
            assert_eq!(view.stylesheets().iter().filter(|sheet| sheet.id.as_str() == "theme").count(), 1);
        }
        assert!(frames.windows(2).all(|pair| pair[0] != pair[1]));
        let sheet = view.stylesheets().last().unwrap().css.clone();
        assert!(apply_theme(&mut view, &mut sprites, &app_dir.join("missing"), "meadow").is_err());
        assert!(apply_theme(&mut view, &mut sprites, &app_dir, "../other").is_err());
        assert_eq!(view.stylesheets().last().unwrap().css, sheet);
        assert_eq!(view.reactive_state().unwrap().get_path("theme"), ReactiveValue::String("dusk".to_owned()));
        apply_theme(&mut view, &mut sprites, &app_dir, "classic").unwrap();
        assert_eq!(view.render(viewport).unwrap().frame.pixels(), frames[0]);
    }
}


/// The mascot-slot gating regression: the in-card sprite slots (hanging
/// mascot, mirror frame) must exist only in the settled-open card —
/// collapsed states leave no slot to composite, and the collapsed pill
/// sits flush at the window's top edge.
#[cfg(test)]
mod mascot_gating_tests {
    use super::*;

    fn app_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app")
    }

    fn settle(view: &mut VelquView, viewport: Viewport) {
        for _ in 0..48 {
            view.step_animations_by(Duration::from_millis(33));
            let _ = view.render(viewport);
            if !view.has_active_animations() {
                break;
            }
        }
        view.pump_reactive(&[]);
    }

    fn find<'a>(
        facts: &'a velqu_view::LayoutFacts,
        fixture: &str,
    ) -> Option<&'a velqu_view::LayoutNodeFact> {
        facts.nodes.iter().find(|fact| fact.fixture_id == fixture)
    }

    #[test]
    fn collapsed_pill_has_no_in_card_mascot_slots_and_sits_flush() {
        let mut view = build_app_view(&app_dir());
        let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).unwrap();
        let _ = view.render(viewport);
        view.pump_reactive(&[]);
        settle(&mut view, viewport);

        let facts = view.layout_facts(viewport).unwrap();
        let pill = find(&facts, "pill").expect("pill is laid out");
        assert!(
            pill.y <= 2.0,
            "collapsed pill sits flush at the window top edge (y={})",
            pill.y
        );
        assert!(
            find(&facts, "mascot-full").is_none(),
            "collapsed state must leave no hanging-mascot slot"
        );
        assert!(
            find(&facts, "mascot-mirror").is_none(),
            "collapsed state must leave no mirror sprite slot"
        );
        assert!(!card_settled_open(&facts), "collapsed card fails the sprite guard");

        // The persistent leak: a collapsed card whose last tab was the
        // mirror kept a laid-out sprite slot below the pill.
        let _ = view.write_state("tab", ReactiveValue::String("mirror".to_owned()));
        view.pump_reactive(&[]);
        settle(&mut view, viewport);
        let facts = view.layout_facts(viewport).unwrap();
        assert!(
            find(&facts, "mascot-mirror").is_none(),
            "collapsed card on the mirror tab must expose no sprite slot"
        );
    }

    #[test]
    fn settled_open_card_hangs_the_mascot_below_the_pill() {
        let mut view = build_app_view(&app_dir());
        let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).unwrap();
        let _ = view.render(viewport);
        view.pump_reactive(&[]);
        let _ = view.write_state("expanded", ReactiveValue::Bool(true));
        view.pump_reactive(&[]);
        settle(&mut view, viewport);

        let facts = view.layout_facts(viewport).unwrap();
        let card = find(&facts, "card").expect("card is laid out");
        assert!(
            card_settled_open(&facts),
            "settled card passes the sprite guard (height={})",
            card.height
        );
        let pill = find(&facts, "pill").expect("pill is laid out");
        let mascot = find(&facts, "mascot-full").expect("hanging mascot slot is laid out");
        assert!(
            mascot.y >= pill.y + pill.height,
            "hanging mascot hangs below the pill (mascot.y={} pill.bottom={})",
            mascot.y,
            pill.y + pill.height
        );
    }

    #[test]
    fn collapsed_pill_scene_paints_no_mascot_pixels_below_the_pill() {
        let app_dir = app_dir();
        let mascot_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/mascot");
        let mut view = build_app_view(&app_dir);
        let sprites = match SpriteStore::load(&mascot_dir) {
            Ok(sprites) => sprites,
            Err(error) => panic!("mascot sprites load for the pixel check: {error}"),
        };
        let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).unwrap();
        let _ = view.render(viewport);
        view.pump_reactive(&[]);
        settle(&mut view, viewport);

        let result = view.render(viewport).unwrap();
        let mut frame: Vec<u8> = result.frame.pixels().to_vec();
        // Composite exactly like the live loop / snapshot capture
        // (guard included): whatever the host would put on screen.
        if let Ok(facts) = view.layout_facts(viewport) {
            let card_open = card_settled_open(&facts);
            let moods = MoodController::new();
            for fact in &facts.nodes {
                let variant = match fact.fixture_id.as_str() {
                    "mascot-compact" | "mascot-toast" => "compact",
                    "mascot-full" | "mascot-mirror" if card_open => "full",
                    _ => continue,
                };
                if let Some((rgba, sw, sh)) = sprites.frame(moods.mood(), variant, 0) {
                    composite(
                        &mut frame,
                        WIN_W as u32,
                        (
                            fact.x as u32,
                            fact.y as u32,
                            fact.width as u32,
                            fact.height as u32,
                        ),
                        rgba,
                        sw,
                        sh,
                    );
                }
            }
        }

        // Scan below the pill (y 50..200, left half where he would hang):
        // no butter (#F8D77B) or chameleon-green (#86E3C3) pixels.
        let stride = WIN_W as usize * 4;
        let mut mascot_pixels = 0usize;
        for y in 50..200usize {
            for x in 0..400usize {
                let (r, g, b) = {
                    let px = &frame[y * stride + x * 4..y * stride + x * 4 + 3];
                    (px[0], px[1], px[2])
                };
                let close = |c: u8, t: u8| (i32::from(c) - i32::from(t)).abs() <= 28;
                if (close(r, 0xF8) && close(g, 0xD7) && close(b, 0x7B))
                    || (close(r, 0x86) && close(g, 0xE3) && close(b, 0xC3))
                {
                    mascot_pixels += 1;
                }
            }
        }
        assert_eq!(
            mascot_pixels, 0,
            "mascot-colored pixels must not appear below the collapsed pill"
        );
    }
}


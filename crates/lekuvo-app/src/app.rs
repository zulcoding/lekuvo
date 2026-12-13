//! Main event loop (orchestrated from main.rs).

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

pub(crate) fn run() {
    let (app_dir, mascot_dir) = discover_resources();
    let mut settings = load_settings();

    // Offline capture mode: render the canonical scenes and exit before
    // any window exists (CI / design-diff tooling).
    if let Some(out_dir) = std::env::var_os("LEKUVO_SNAPSHOT_HEADLESS") {
        run_headless_snapshots(&app_dir, &mascot_dir, &settings, Path::new(&out_dir));
    }

    // Offline tab-switch benchmark (debug timing); exits before any window.
    if let Some(rounds) = std::env::var_os("LEKUVO_BENCH_TABS") {
        let rounds = rounds
            .to_string_lossy()
            .parse::<usize>()
            .unwrap_or(50)
            .clamp(1, 10_000);
        run_tab_bench(&app_dir, &settings, rounds);
    }

    // Offline morph benchmark (frame smoothness); exits before any window
    // unless LEKUVO_BENCH_MORPH_PRESENT=1 opens a present target.
    if let Some(rounds) = std::env::var_os("LEKUVO_BENCH_MORPH") {
        let rounds = rounds
            .to_string_lossy()
            .parse::<usize>()
            .unwrap_or(20)
            .clamp(1, 10_000);
        run_morph_bench(&app_dir, &settings, rounds);
    }

    // Offline drag benchmark; needs a DISPLAY (Xvfb works).
    if let Some(moves) = std::env::var_os("LEKUVO_BENCH_DRAG") {
        let moves = moves
            .to_string_lossy()
            .parse::<usize>()
            .unwrap_or(120)
            .clamp(1, 100_000);
        run_drag_bench(&app_dir, &settings, moves);
    }

    // --- VelquView document ------------------------------------------------
    let mut view = build_app_view(&app_dir);
    let art_path = settings_art_cache();

    let sprites = SpriteStore::load(&mascot_dir)
        .map_err(|e| eprintln!("lekuvo: {e}"))
        .ok();
    if sprites.is_none() {
        eprintln!("lekuvo: mascot sprites not found; running without the chameleon");
    }
    let mut sprites = sprites;

    let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).expect("viewport");
    view.render(viewport).expect("first render");
    view.pump_reactive(&[]);

    // --- Media + collectors + mascot ---------------------------------------
    let media = lekuvo_media::spawn();
    let (art_tx, art_rx) = extras::spawn_art();
    let (lyrics_tx, lyrics_rx) = extras::spawn_lyrics();
    // AI quota + Google Home collectors (python sidecars, off-thread).
    let mut collectors = collectors::spawn(&app_dir);
    if !collectors.available {
        eprintln!("lekuvo: collectors not found; AI and Home panels stay empty");
    }
    let mut last_ai_poll = Instant::now() - AI_POLL;
    let mut last_ghome_poll = Instant::now() - GHOME_POLL;
    let mut moods = MoodController::new();
    moods.trigger(lekuvo_mascot::AppEvent::PointerWave);

    // --- Window ------------------------------------------------------------
    let mut win: Box<dyn OverlayHost> = Box::new(
        NotchWindow::create(&HostConfig {
            width: WIN_W,
            height: WIN_H,
            x: 0,
            y: 0,
        })
        .expect("X11 overlay window"),
    );
    let workarea = win.screen_geometry();
    let ((start_x, start_y), startup_zone) = restore_position(&settings, workarea);
    win.set_bounds(Rect { x: start_x, y: start_y, width: WIN_W, height: WIN_H }).expect("place window");

    // Initial host-owned state: clock, zone alignment, media placeholder.
    let _ = view.write_state("clock", ReactiveValue::String(local_hhmm()));
    if let Err(error) = apply_theme(&mut view, &mut sprites, &app_dir, &settings.theme) {
        eprintln!("lekuvo: cannot apply theme: {error}");
        // Keep the saved preference on disk so restored resources can be retried.
        settings.theme = "classic".to_owned();
    }
    if std::env::var_os("LEKUVO_DEBUG").is_some() {
        let _ = view.render(viewport);
        if let Some(state) = view.reactive_state() {
            for path in ["todos[0].done", "todos[1].done", "todos[2].done", "tab", "live"] {
                eprintln!("lekuvo: state {path} = {:?}", state.get_path(path));
            }
        }
        if let Ok(facts) = view.layout_facts(viewport) {
            for fact in &facts.nodes {
                eprintln!(
                    "lekuvo: fact {} {} at ({:.0},{:.0}) {}x{}",
                    fact.fixture_id, fact.tag, fact.x, fact.y, fact.width, fact.height
                );
            }
            if let Some(pill) = facts.nodes.iter().find(|f| f.fixture_id == "pill") {
                let gx = pill.x + pill.width - 14.0;
                let hy = pill.y + pill.height / 2.0;
                for dx in [-4.0, 0.0, 4.0] {
                    let hit = view.hit_test(viewport, gx + dx, hy)
                        .and_then(|t| t.element_id)
                        .unwrap_or_else(|| "-".into());
                    eprintln!("lekuvo: grip probe ({:.0},{:.0}) -> {hit}", gx + dx, hy);
                }
            }
        }
    }
    let _ = view.write_state("zone", ReactiveValue::String(startup_zone));
    let mut window_at = (start_x, start_y);

    // --- Loop state --------------------------------------------------------
    let mut dirty = true;
    let mut input_key_applied: Option<Vec<(i16, i16, u16, u16)>> = None;
    let mut frame_buffer: Vec<u8> = Vec::new();
    let mut press_anchor: Option<(f32, f32, i16, i16)> = None; // (px, py, win_x, win_y)
    let mut dragging = false;
    let mut noise = noise::NoisePlayer::new();
    // Hover-expansion (reference behavior): the pill expands while the
    // pointer is over it; leaving the overlay schedules a collapse.
    // `pinned` (pill click) overrides the leave-collapse.
    let mut pinned = false;
    let mut hover_deadline: Option<Instant> = None;
    let mut pill_rect: Option<Rect> = None;
    let mut overlay_rects: Vec<Rect> = Vec::new();
    let mut drift_seen_at: Option<Instant> = None;
    let mut last_activity = Instant::now();
    // C4: event-driven keep-above (StackingChanged, 100ms debounce).
    // Emergency fallback only when LEKUVO_KEEP_ABOVE_POLL_MS is set.
    let mut keep_above = lekuvo_host::KeepAboveDebouncer::new(Duration::from_millis(100));
    let keep_above_poll = std::env::var("LEKUVO_KEEP_ABOVE_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis);
    let mut last_above_poll = Instant::now();
    let mut last_clock = Instant::now() - CLOCK_TICK;
    // The clock text last pushed into the document (HH:MM flips once a
    // minute; the tick compares against it to skip no-op writes).
    let mut clock_text = local_hhmm();
    let mut last_anim_step = Instant::now();
    let mut last_present = Instant::now() - Duration::from_millis(1000);
    // Controller clock: ms since launch, NEVER reset — reaction deadlines
    // depend on it staying monotonic.
    let launched_at = Instant::now();
    // Playback clock: restarts when the visible mood changes so each
    // animation starts from its first frame.
    let mut mascot_playback = Instant::now();
    let mut media_playing = false;
    // Playback position interpolation base: the snapshot's position and
    // the instant it arrived; display position advances by rate * elapsed
    // while playing and freezes otherwise.
    let mut media_pos_us: i64 = 0;
    let mut media_dur_us: i64 = 0;
    let mut media_rate: f64 = 1.0;
    let mut media_stamped = Instant::now();
    let mut has_media_state = false;
    // Album art + synced lyrics state (keyed by track).
    let mut track_key = String::new();
    let mut lyric_lines: Vec<(i64, String)> = Vec::new();
    let mut running = true;
    let mut focus = FocusTimer::default();
    let mut toast_deadline: Option<Instant> = None;
    let mut toast_action: Option<ToastAction> = None;
    let mut last_live_rotate = Instant::now();
    let mut live_tick: usize = 0;
    let mut live: &'static str = "idle";
    let mut exit_armed = false;
    let mut cal_offset: i32 = 0;
    // LEKUVO_PERF loop counters: drag/render coupling made visible. One
    // stderr line per second — motion events received, XMoveWindow calls
    // issued (the drag branch), full renders and presents performed, and
    // how many renders happened while the drag was in flight.
    let perf_on = std::env::var_os("LEKUVO_PERF").is_some_and(|v| v != "0");
    let mut perf = PerfCounters::default();
    let mut last_perf_log = Instant::now();
    // Partial-damage presentation: sprite rects composited over the last
    // PRESENTED frame (they are not part of the renderer's damage diff, so
    // each present unions them in — both frames' rects, since the sprite
    // can move or disappear). An Expose invalidates the screen's copy and
    // forces one full present.
    let mut last_sprite_rects: Vec<Rect> = Vec::new();
    let mut full_present_needed = true;
    write_focus(&mut view, &focus);
    write_calendar(&mut view, cal_offset);
    let debug_mode = std::env::var_os("LEKUVO_DEBUG").is_some();
    let mut debug_events: Vec<String> = Vec::new();

    while running {
        let now = Instant::now();

        // Poll deadline: the nearest future timer, capped for channel
        // latency. Elapsed timers saturate to zero and must be skipped,
        // or the poll spins at 100% CPU.
        let mut deadline = POLL_CAP;
        for timer in [
            CLOCK_TICK.saturating_sub(now.duration_since(last_clock)),
            COLLAPSE_AFTER.saturating_sub(now.duration_since(last_activity)),
            TUCK_AFTER.saturating_sub(now.duration_since(last_activity)),
        ] {
            if !timer.is_zero() {
                deadline = deadline.min(timer);
            }
        }
        if view.has_active_animations() {
            // Two-tier animation cadence: width/height transitions (the
            // pill↔card morph) reshape the silhouette every tick and run
            // at the ~60fps tier; paint-only loops (pulses, fades, mascot
            // sprites are host-driven anyway) are slow-moving and stay at
            // the ambient 30fps, halving their idle cost.
            let cadence = if view.has_layout_animation() {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(33)
            };
            deadline = deadline.min(cadence);
        }
        // Sub-millisecond deadlines must not truncate to zero: a
        // zero-timeout poll returns immediately and spins the loop.
        let timeout_ms = deadline.as_millis().clamp(1, i32::MAX as u128) as i32;

        let polled = win.poll_events(timeout_ms);
        let events = match polled {
            Ok(events) => events,
            Err(error) => {
                // A dead connection must not become a silent zombie:
                // log it and exit so the failure is visible.
                eprintln!("lekuvo: X connection error: {error}");
                save_settings(&settings);
                std::process::exit(1);
            }
        };
        for event in events {
            debug_events.push(format!("{:?}", event));
            match event {
                HostEvent::Motion { x, y, rx, ry } => {
                    perf.motions += 1;
                    perf.drag_motions += u32::from(dragging);
                    if let Some((axr, ayr, _, _)) = press_anchor
                        && !dragging
                        && (rx - axr).abs() + (ry - ayr).abs() > DRAG_THRESHOLD
                    {
                        dragging = true;
                    }
                    if let (true, Some((axr, ayr, wx, wy))) = (dragging, press_anchor) {
                        // Root-coordinate math: window-relative coordinates
                        // lag the window's own configure requests.
                        let nx = wx + (rx - axr) as i16;
                        let ny = wy + (ry - ayr) as i16;
                        let _ = win.set_bounds(Rect { x: nx, y: ny, width: WIN_W, height: WIN_H });
                        perf.moves += 1;
                        window_at = (nx, ny);
                    } else {
                        let changed = view.pointer_move(viewport, x, y);
                        dirty |= changed;
                        wake(&mut view, &mut last_activity, now);
                        // Hover-expand: entering the pill opens the card.
                        let over_pill = pill_rect
                            .is_some_and(|r| rect_contains(r, x, y, INPUT_PAD as f32 + 4.0));
                        if over_pill {
                            let tucked = view
                                .reactive_state()
                                .map(|st| st.get_path("tucked").truthy())
                                .unwrap_or(false);
                            let expanded = view
                                .reactive_state()
                                .map(|st| st.get_path("expanded").truthy())
                                .unwrap_or(false);
                            if !expanded && !tucked && !dragging {
                                let _ = view.write_state("expanded", ReactiveValue::Bool(true));
                                hover_deadline = None;
                                dirty = true;
                            }
                        }
                        // Leaving every overlay rect schedules a collapse;
                        // entering any of them cancels it.
                        let over_any = overlay_rects
                            .iter()
                            .any(|r| rect_contains(*r, x, y, INPUT_PAD as f32 + 4.0));
                        if over_any {
                            hover_deadline = None;
                        } else if hover_deadline.is_none() {
                            hover_deadline = Some(now + HOVER_COLLAPSE_AFTER);
                        }
                    }
                }
                HostEvent::Enter { x, y } => {
                    let changed = view.pointer_move(viewport, x, y);
                    dirty |= changed;
                    wake(&mut view, &mut last_activity, now);
                }
                HostEvent::Leave => {
                    if !dragging {
                        view.pointer_exit();
                        if hover_deadline.is_none() {
                            hover_deadline = Some(now + HOVER_COLLAPSE_AFTER);
                        }
                        dirty = true;
                    }
                }
                HostEvent::LeftPress { x, y, rx, ry } => {
                    last_activity = now;
                    let hit = view.hit_test(viewport, x, y);
                    if std::env::var_os("LEKUVO_DEBUG").is_some() {
                        eprintln!(
                            "lekuvo: press at ({x:.0},{y:.0}) -> {:?}",
                            hit.as_ref().and_then(|t| t.element_id.clone())
                        );
                    }
                    let grip = hit
                        .is_some_and(|target| target.element_id.as_deref() == Some("grip"));
                    if grip {
                        press_anchor = Some((rx, ry, window_at.0, window_at.1));
                    } else {
                        press_anchor = None;
                        dirty |= view.pointer_press(viewport, x, y);
                    }
                }
                HostEvent::LeftRelease { x, y } => {
                    last_activity = now;
                    if std::env::var_os("LEKUVO_DEBUG").is_some() {
                        eprintln!("lekuvo: release at ({x:.0},{y:.0}) dragging={dragging} anchor={}", press_anchor.is_some());
                    }
                    if dragging {
                        dragging = false;
                        press_anchor = None;
                        // Free placement: the window stays exactly where
                        // dropped — no snap, no clamp. The dropped
                        // position is already adopted in `window_at` by
                        // the drag motions, so the echo ConfigureNotify
                        // matches and the drift guard stays quiet.
                        finish_drag(&mut *win, &mut view, &mut settings, window_at);
                    } else if press_anchor.is_some() {
                        // A grip click that never crossed the drag
                        // threshold: synthesize the pair so the pill's
                        // @click still toggles the card.
                        dirty |= view.pointer_press(viewport, x, y);
                        dirty |= view.pointer_release(viewport, x, y);
                        press_anchor = None;
                    } else {
                        dirty |= view.pointer_release(viewport, x, y);
                    }
                }
                HostEvent::Wheel { x, y, dy } => {
                    dirty = true;
                    view.wheel(viewport, x, y, 0.0, dy);
                }
                HostEvent::Expose => {
                    dirty = true;
                    // The screen's pixels outside the compositor's report
                    // are unknown: the next present must ship the whole
                    // surface.
                    full_present_needed = true;
                }
                HostEvent::Configure(geometry) => {
                    // Geometry drift guard: a hostile WM move is undone.
                    // Debounced: Mutter echoes the PRE-move geometry right
                    // after every move; restoring on that echo starts a
                    // move -> echo -> restore fight. Only restore when the
                    // mismatch persists past the debounce window.
                    if (geometry.x, geometry.y) != window_at && !dragging {
                        if drift_seen_at.is_none_or(|seen| now.duration_since(seen) >= Duration::from_millis(300)) {
                            drift_seen_at = Some(now);
                            if std::env::var_os("LEKUVO_DEBUG").is_some() {
                                eprintln!(
                                    "lekuvo: drift guard restore {:?} -> {:?}",
                                    (geometry.x, geometry.y),
                                    window_at
                                );
                            }
                            let _ = win.set_bounds(Rect { x: window_at.0, y: window_at.1, width: WIN_W, height: WIN_H });
                        }
                    } else {
                        drift_seen_at = None;
                    }
                    dirty = true;
                }
                HostEvent::StackingChanged => {
                    if !dragging && keep_above.on_event(Instant::now()) {
                        let _ = win.set_keep_above(true);
                    }
                }
                HostEvent::FocusChanged(_) => {}
                // Key contract (Gemini fix 4): no consumer until
                // egui Todo/search panels port in phase 2.
                HostEvent::KeyPress { .. } | HostEvent::KeyRelease { .. } => {}
                HostEvent::Destroyed => running = false,
            }
        }

        // Media updates: push into the document, notify the mascot.
        while let Ok(update) = media.updates.try_recv() {
            match update {
                Some(snapshot) => {
                    let title = truncate(&snapshot.title, 34);
                    let artist = truncate(&snapshot.artist, 40);
                    media_pos_us = snapshot.pos_us;
                    media_dur_us = snapshot.dur_us;
                    media_rate = if snapshot.playing && snapshot.rate > 0.0 { snapshot.rate } else { 1.0 };
                    media_stamped = now;
                    let (pos, left, pct) = playback_display(media_pos_us, media_dur_us, snapshot.playing, media_rate, media_stamped, now);
                    let _ = view.write_state(
                        "media",
                        ReactiveValue::Object(vec![
                            ("playing".to_owned(), ReactiveValue::Bool(snapshot.playing)),
                            ("title".to_owned(), ReactiveValue::String(title.clone())),
                            ("artist".to_owned(), ReactiveValue::String(artist.clone())),
                            ("pos".to_owned(), ReactiveValue::String(pos)),
                            ("left".to_owned(), ReactiveValue::String(left)),
                            ("pct".to_owned(), ReactiveValue::Number(pct)),
                            ("dur".to_owned(), ReactiveValue::Number(media_dur_us as f64)),
                        ]),
                    );
                    let _ = view.write_state("hasMedia", ReactiveValue::Bool(true));
                    has_media_state = true;
                    // New track (key changed): fetch its art and lyrics.
                    let key = format!("{}|{}", title, artist);
                    if key != track_key {
                        track_key = key.clone();
                        let _ = art_tx.try_send((key.clone(), snapshot.art_url.clone()));
                        let _ = lyrics_tx.try_send((
                            key.clone(),
                            title.clone(),
                            artist.clone(),
                        ));
                        lyric_lines = Vec::new();
                        let _ = view.write_state("lyrics.has", ReactiveValue::Bool(false));
                    }
                    if snapshot.playing != media_playing {
                        media_playing = snapshot.playing;
                        moods.trigger(if media_playing {
                            lekuvo_mascot::AppEvent::MediaPlay
                        } else {
                            lekuvo_mascot::AppEvent::MediaPause
                        });
                    }
                    dirty = true;
                }
                None => {
                    // Full empty state: title/artist/playing must not keep
                    // stale values from the closed player.
                    media_pos_us = 0;
                    media_dur_us = 0;
                    let _ = view.write_state(
                        "media",
                        ReactiveValue::Object(vec![
                            ("playing".to_owned(), ReactiveValue::Bool(false)),
                            ("title".to_owned(), ReactiveValue::String("Nothing playing".to_owned())),
                            ("artist".to_owned(), ReactiveValue::String(String::new())),
                            ("pos".to_owned(), ReactiveValue::String("0:00".to_owned())),
                            ("left".to_owned(), ReactiveValue::String("-0:00".to_owned())),
                            ("pct".to_owned(), ReactiveValue::Number(0.0)),
                            ("dur".to_owned(), ReactiveValue::Number(0.0)),
                        ]),
                    );
                    let _ = view.write_state("hasMedia", ReactiveValue::Bool(false));
                    has_media_state = false;
                    track_key = String::new();
                    lyric_lines = Vec::new();
                    let _ = view.write_state("lyrics.has", ReactiveValue::Bool(false));
                    let _ = view.write_state("hasArt", ReactiveValue::Bool(false));
                    std::fs::remove_file(&art_path).ok();
                    if media_playing {
                        media_playing = false;
                        moods.trigger(lekuvo_mascot::AppEvent::MediaPause);
                    }
                    dirty = true;
                }
            }
        }

        // Album-art results: write the slot file, invalidate decodes.
        while let Ok((key, bytes)) = art_rx.try_recv() {
            if key != track_key {
                continue; // stale fetch for a previous track
            }
            let has_art = !bytes.is_empty();
            if has_art {
                std::fs::write(&art_path, &bytes).ok();
            } else {
                std::fs::remove_file(&art_path).ok();
            }
            view.clear_images();
            let _ = view.write_state("hasArt", ReactiveValue::Bool(has_art));
            dirty = true;
        }

        // Lyrics results: keep the lines for the window builder.
        while let Ok((key, lyrics)) = lyrics_rx.try_recv() {
            if key != track_key {
                continue;
            }
            lyric_lines = lyrics.lines;
            let has = !lyric_lines.is_empty();
            let _ = view.write_state("lyrics.has", ReactiveValue::Bool(has));
            dirty = true;
        }

        // Clock + focus tick. Every write here used to mark the frame
        // dirty unconditionally, which forced a full-window repaint per
        // second even with the card closed and nothing running; the
        // gates below keep the 1 Hz wakeup but only repaint when some
        // visible pixel actually changes (the clock text flips once a
        // minute; media position only advances while playing or shown).
        if now.duration_since(last_clock) >= CLOCK_TICK {
            last_clock = now;
            let expanded = view
                .reactive_state()
                .map(|s| s.get_path("expanded").truthy())
                .unwrap_or(false);
            let hhmm = local_hhmm();
            if hhmm != clock_text {
                clock_text = hhmm.clone();
                let _ = view.write_state("clock", ReactiveValue::String(hhmm));
                dirty = true;
            }
            if debug_mode {
                let anims = view.active_animations_debug();
                eprintln!("lekuvo: active anims: {anims:?}");
            }
            let mut focus_changed = false;
            if let Some(phase) = focus.tick() {
                focus_changed = true;
                match phase {
                    FocusPhase::FocusDone => {
                        show_toast(
                            &mut view,
                            "Session done! Take 5 🎉",
                            "Lekuvo says: stretch those legs.",
                        );
                        toast_action = Some(ToastAction::Dismiss);
                    }
                    FocusPhase::BreakDone => {
                        show_toast_with_actions(
                            &mut view,
                            "Break over. Ready for round 2?",
                            "Press Start when you are.",
                            &[("Start round 2", true)],
                        );
                        toast_action = Some(ToastAction::FocusStart);
                    }
                }
                toast_deadline = Some(now + TOAST_LINGER);
                moods.trigger(lekuvo_mascot::AppEvent::PointerWave);
            }
            // The focus clock only advances while running; a paused
            // timer re-writing identical state every second is pure cost.
            if focus.running || focus_changed {
                write_focus(&mut view, &focus);
                dirty = true;
            }
            // Advancing playback position (1 Hz re-stamp of the media
            // interpolation base into the document): the pill shows it
            // while music plays, the card while it is open. Paused and
            // collapsed, the triple is frozen — skip the writes.
            if has_media_state && (expanded || media_playing) {
                let (pos, left, pct) = playback_display(
                    media_pos_us,
                    media_dur_us,
                    media_playing,
                    media_rate,
                    media_stamped,
                    now,
                );
                let _ = view.write_state("media.pos", ReactiveValue::String(pos));
                let _ = view.write_state("media.left", ReactiveValue::String(left));
                let _ = view.write_state("media.pct", ReactiveValue::Number(pct));
                dirty = true;
                // Synced-lyrics window: five slots around the current
                // line (rendered only inside the expanded music tab).
                if expanded && !lyric_lines.is_empty() {
                    let pos_now = pos_us_now(media_pos_us, media_dur_us, media_playing, media_rate, media_stamped, now);
                    let current = lyric_lines
                        .iter()
                        .rposition(|(time, _)| *time <= pos_now)
                        .map(|index| index as i64)
                        .unwrap_or(-1);
                    for slot in -2i64..=2i64 {
                        let index = current + slot;
                        let (text, is_cur) = match lyric_lines.get(index.max(0) as usize) {
                            Some((_, text)) if index >= 0 && (index < lyric_lines.len() as i64) => {
                                (text.clone(), slot == 0)
                            }
                            _ => (String::new(), false),
                        };
                        let _ = view.write_state(
                            &format!("lyrics.l{}", slot + 2),
                            ReactiveValue::String(text),
                        );
                        let _ = view.write_state(
                            &format!("lyrics.c{}", slot + 2),
                            ReactiveValue::Bool(is_cur),
                        );
                    }
                }
            }
            if debug_mode {
                eprintln!(
                    "lekuvo: frames={} events={} tail={:?}",
                    view.frames_rendered(),
                    debug_events.len(),
                    debug_events.iter().rev().take(4).collect::<Vec<_>>()
                );
                debug_events.clear();
            }
        }

        // Live-activity rotation: alternate music/focus in the pill when
        // several activities compete for attention.
        if now.duration_since(last_live_rotate) >= LIVE_ROTATE {
            last_live_rotate = now;
            let activities: &[&str] = if media_playing && focus.running {
                &["music", "focus"]
            } else if media_playing {
                &["music"]
            } else if focus.running {
                &["focus"]
            } else {
                &["idle"]
            };
            live_tick = live_tick.wrapping_add(1);
            let next = activities[live_tick % activities.len()];
            if next != live {
                live = next;
                let _ = view.write_state("live", ReactiveValue::String(live.to_owned()));
                dirty = true;
            }
        }

        // Toast lifecycle.
        if let Some(deadline) = toast_deadline
            && now >= deadline
        {
            toast_deadline = None;
            hide_toast(&mut view);
            dirty = true;
        }

        // Collector cadence + results: AI quotas and Google Home devices.
        if collectors.available {
            if now.duration_since(last_ai_poll) >= AI_POLL {
                last_ai_poll = now;
                let _ = collectors.cmd_tx.try_send(CollectorCmd::Ai);
            }
            if now.duration_since(last_ghome_poll) >= GHOME_POLL {
                last_ghome_poll = now;
                let _ = collectors.cmd_tx.try_send(CollectorCmd::Ghome { action: None, id: None });
                let _ = view.write_state("home.busy", ReactiveValue::Bool(true));
            }
            while let Ok(message) = collectors.msg_rx.try_recv() {
                match message {
                    collectors::CollectorMsg::Ai(Ok(raw)) => write_ai_state(&mut view, &raw),
                    collectors::CollectorMsg::Ai(Err(error)) => write_ai_error(&mut view, &error),
                    collectors::CollectorMsg::Ghome(Ok(raw)) => {
                        write_ghome_state(&mut view, &raw);
                        let _ = view.write_state("home.busy", ReactiveValue::Bool(false));
                    }
                    collectors::CollectorMsg::Ghome(Err(error)) => {
                        write_ghome_error(&mut view, &error);
                        let _ = view.write_state("home.busy", ReactiveValue::Bool(false));
                    }
                }
                dirty = true;
            }
        }

        // Auto-hide: collapse the card, then tuck the pill.
        let state = view.reactive_state();
        let expanded = state
            .map(|s| s.get_path("expanded").truthy())
            .unwrap_or(false);
        let tucked = state.map(|s| s.get_path("tucked").truthy()).unwrap_or(false);
        let pinned_now = pinned
            || view
                .reactive_state()
                .map(|st| st.get_path("pinned").truthy())
                .unwrap_or(false);
        if hover_deadline.is_some_and(|deadline| now >= deadline) && !pinned_now {
            hover_deadline = None;
            let _ = view.write_state("expanded", ReactiveValue::Bool(false));
            disarm_exit(&mut view, &mut exit_armed);
            dirty = true;
        }
        if expanded && !pinned_now && now.duration_since(last_activity) >= COLLAPSE_AFTER {
            let _ = view.write_state("expanded", ReactiveValue::Bool(false));
            disarm_exit(&mut view, &mut exit_armed);
            dirty = true;
        }
        if settings.auto_hide
            && !expanded
            && !tucked
            && !media_playing
            && now.duration_since(last_activity) >= TUCK_AFTER
        {
            let _ = view.write_state("tucked", ReactiveValue::Bool(true));
            dirty = true;
        }

        // C4: trailing debounced raise + optional env poll fallback.
        if !dragging && keep_above.poll_due(now) {
            let _ = win.set_keep_above(true);
        }
        if let Some(poll) = keep_above_poll
            && !dragging
            && now.duration_since(last_above_poll) >= poll
        {
            last_above_poll = now;
            let _ = win.set_keep_above(true);
        }

        // Reactive events: host actions by element id, then the pump.
        let batch = view.take_events();
        for event in &batch {
            if let velqu_view::Event::Click { target } = event {
                match target.id.as_deref() {
                    Some("btn-play") => {
                        let _ = media.commands.try_send(lekuvo_media::MediaCommand::PlayPause);
                    }
                    Some("btn-next") => {
                        let _ = media.commands.try_send(lekuvo_media::MediaCommand::Next);
                    }
                    Some("btn-prev") => {
                        let _ = media.commands.try_send(lekuvo_media::MediaCommand::Previous);
                    }
                    Some(id) if id.starts_with("noise-") => {
                        let sound = id.trim_start_matches("noise-").to_owned();
                        if noise::SOUNDS.contains(&sound.as_str()) {
                            let playing = noise.toggle(&sound);
                            let _ = view.write_state(
                                &format!("noise.{sound}"),
                                ReactiveValue::Bool(playing),
                            );
                            dirty = true;
                        }
                    }
                    Some(id) if id.starts_with("seek-") => {
                        // Click-to-seek: segment i targets (i+0.5)/10.
                        if let Ok(segment) = id.trim_start_matches("seek-").parse::<usize>() {
                            let fraction = (segment as f64 + 0.5) / 10.0;
                            let _ = media.commands.try_send(lekuvo_media::MediaCommand::Seek(fraction));
                            // Re-stamp from the new position immediately.
                            media_stamped = now;
                            media_pos_us =
                                (media_dur_us as f64 * fraction) as i64;
                        }
                    }
                    Some("btn-focus-toggle") => {
                        focus.running = !focus.running;
                        if focus.running && focus.left == 0 {
                            focus.reset();
                        }
                        write_focus(&mut view, &focus);
                        moods.trigger(if focus.running {
                            lekuvo_mascot::AppEvent::FocusStart
                        } else {
                            lekuvo_mascot::AppEvent::FocusEnd
                        });
                        dirty = true;
                    }
                    Some("btn-focus-reset") => {
                        focus.reset();
                        write_focus(&mut view, &focus);
                        dirty = true;
                    }
                    Some("btn-focus-skip") => {
                        // Demo jump: land on the last 3 seconds, running.
                        focus.left = 3;
                        focus.running = true;
                        write_focus(&mut view, &focus);
                        dirty = true;
                    }
                    Some("btn-focus-mode-focus") => {
                        focus.mode_focus = true;
                        focus.reset();
                        write_focus(&mut view, &focus);
                        dirty = true;
                    }
                    Some("btn-focus-mode-break") => {
                        focus.mode_focus = false;
                        focus.reset();
                        write_focus(&mut view, &focus);
                        dirty = true;
                    }
                    Some(id) if id.starts_with("nudge-") => {
                        // Todo nudge: a toast with Done / Snooze actions.
                        if let Ok(index) = id.trim_start_matches("nudge-").parse::<usize>()
                            && index < 3
                            && let Some(state) = view.reactive_state()
                            && let ReactiveValue::Array(items) = state.get_path("todos")
                            && index < items.len()
                            && let ReactiveValue::Object(fields) = &items[index]
                            && let Some(ReactiveValue::String(text)) =
                                fields.iter().find(|(key, _)| key == "text").map(|(_, v)| v)
                        {
                            let text = text.clone();
                            show_toast_with_actions(
                                &mut view,
                                &text,
                                "Due right now. Lekuvo is poking you.",
                                &[("Done", true), ("Snooze", false)],
                            );
                            toast_action = Some(ToastAction::TodoDone(index));
                            toast_deadline = Some(now + TOAST_LINGER);
                            moods.trigger(lekuvo_mascot::AppEvent::PointerWave);
                            dirty = true;
                        }
                    }
                    Some("toast-act-0") | Some("toast-act-1") => {
                        let primary = target.id.as_deref() == Some("toast-act-0");
                        match (primary, toast_action) {
                            // "Done" on a nudge toast: check the todo off.
                            (true, Some(ToastAction::TodoDone(index))) => {
                                if let Some(state) = view.reactive_state()
                                    && let velqu_view::ReactiveValue::Array(items) =
                                        state.get_path("todos")
                                    && index < items.len()
                                {
                                    let mut next = items.to_vec();
                                    if let ReactiveValue::Object(fields) = &mut next[index] {
                                        for (key, value) in fields.iter_mut() {
                                            if key == "done" {
                                                *value = ReactiveValue::Bool(true);
                                            }
                                        }
                                    }
                                    let _ =
                                        view.write_state("todos", ReactiveValue::Array(next));
                                }
                                show_toast(
                                    &mut view,
                                    "Checked off. Nice!",
                                    "Lekuvo approves.",
                                );
                                toast_deadline = Some(now + TOAST_LINGER);
                            }
                            // "Start round 2" on the break-over toast.
                            (true, Some(ToastAction::FocusStart)) => {
                                focus.mode_focus = true;
                                focus.reset();
                                focus.running = true;
                                write_focus(&mut view, &focus);
                                moods.trigger(lekuvo_mascot::AppEvent::FocusStart);
                            }
                            // "Done"/"Start round 2" with nothing armed, or
                            // any secondary ("Snooze") click: just dismiss.
                            _ => {
                                toast_action = None;
                                toast_deadline = None;
                                hide_toast(&mut view);
                            }
                        }
                        dirty = true;
                    }
                    Some("toast") => {
                        // Clicking a toast dismisses it.
                        toast_action = None;
                        toast_deadline = None;
                        hide_toast(&mut view);
                        dirty = true;
                    }
                    Some("btn-exit") => {
                        // Confirm-to-quit: the first click arms the button,
                        // the second leaves (settings saved below).
                        if exit_armed {
                            save_settings(&settings);
                            running = false;
                        } else {
                            exit_armed = true;
                            let _ =
                                view.write_state("exit.armed", ReactiveValue::Bool(true));
                            dirty = true;
                        }
                    }
                    Some("btn-close") => {
                        disarm_exit(&mut view, &mut exit_armed);
                    }
                    Some("chip-wifi") => {
                        toggle_state(&mut view, "sys.wifi", &mut dirty);
                    }
                    Some("chip-bt") => {
                        toggle_state(&mut view, "sys.bt", &mut dirty);
                    }
                    Some("chip-dnd") => {
                        toggle_state(&mut view, "sys.dnd", &mut dirty);
                    }
                    Some("chip-dark") => {
                        toggle_state(&mut view, "sys.dark", &mut dirty);
                    }
                    Some("cal-prev") => {
                        cal_offset -= 1;
                        write_calendar(&mut view, cal_offset);
                        dirty = true;
                    }
                    Some("cal-next") => {
                        cal_offset += 1;
                        write_calendar(&mut view, cal_offset);
                        dirty = true;
                    }
                    Some("tab-ai") | Some("btn-ai-refresh") => {
                        if collectors.available {
                            let _ = collectors.cmd_tx.try_send(CollectorCmd::Ai);
                            last_ai_poll = now;
                        }
                    }
                    Some("tab-home") | Some("btn-ghome-refresh") => {
                        if collectors.available {
                            let _ = collectors
                                .cmd_tx
                                .try_send(CollectorCmd::Ghome { action: None, id: None });
                            let _ = view.write_state("home.busy", ReactiveValue::Bool(true));
                            last_ghome_poll = now;
                        }
                    }
                    Some(id) if id.starts_with("ghome-") => {
                        // Row toggles: index selects the flattened device;
                        // ids ride along in state at home.dN.id.
                        if let Ok(index) = id.trim_start_matches("ghome-").parse::<usize>()
                            && index < 8
                            && collectors.available
                            && let Some(state) = view.reactive_state()
                            && let ReactiveValue::String(device_id) =
                                state.get_path(&format!("home.d{index}.id"))
                            && !device_id.is_empty()
                        {
                            let _ = collectors.cmd_tx.try_send(CollectorCmd::Ghome {
                                action: Some("toggle".to_owned()),
                                id: Some(device_id),
                            });
                        }
                    }
                    Some("btn-ghome-all-on") => {
                        send_ghome_all(&mut view, &collectors, "on");
                    }
                    Some("btn-ghome-all-off") => {
                        send_ghome_all(&mut view, &collectors, "off");
                    }
                    Some("btn-mirror") => {
                        show_toast(
                            &mut view,
                            "Camera check",
                            "Mirror needs camera access — coming soon.",
                        );
                        toast_action = Some(ToastAction::Dismiss);
                        toast_deadline = Some(now + TOAST_LINGER);
                        moods.trigger(lekuvo_mascot::AppEvent::PointerWave);
                        dirty = true;
                    }
                    Some("btn-board-clear") => {
                        show_toast(&mut view, "Board is empty", "Nothing to clear yet.");
                        toast_action = Some(ToastAction::Dismiss);
                        toast_deadline = Some(now + TOAST_LINGER);
                        dirty = true;
                    }
                    Some(id) if id.starts_with("theme-") => {
                        let name = id.trim_start_matches("theme-");
                        if THEMES.contains(&name) && settings.theme != name {
                            match apply_theme(&mut view, &mut sprites, &app_dir, name) {
                                Ok(()) => {
                                    settings.theme = name.to_owned();
                                    save_settings(&settings);
                                    dirty = true;
                                }
                                Err(error) => eprintln!("lekuvo: cannot apply theme: {error}"),
                            }
                        }
                    }
                    Some(id) if id.starts_with("todo-") => {
                        // Toggle a to-do item: rewrite the whole array so
                        // every list binding re-evaluates atomically.
                        if let Ok(index) = id.trim_start_matches("todo-").parse::<usize>()
                            && let Some(state) = view.reactive_state()
                            && let velqu_view::ReactiveValue::Array(items) = state.get_path("todos")
                            && index < items.len()
                        {
                            let mut next = items.to_vec();
                            if let ReactiveValue::Object(fields) = &mut next[index] {
                                for (key, value) in fields.iter_mut() {
                                    if key == "done" {
                                        *value = ReactiveValue::Bool(!value.truthy());
                                    }
                                }
                            }
                            let _ = view.write_state("todos", ReactiveValue::Array(next));
                            dirty = true;
                        }
                    }
                    Some("pill") => {
                        // Pin toggle: a pinned card ignores hover-leave
                        // and the idle collapse until closed.
                        pinned = !pinned;
                        let _ = view.write_state("pinned", ReactiveValue::Bool(pinned));
                        moods.trigger(lekuvo_mascot::AppEvent::PointerWave);
                    }
                    _ => {}
                }
            }
        }
        view.pump_reactive(&batch);

        // Controller clock (monotonic, never reset): expire reactions.
        moods.tick(now.duration_since(launched_at).as_millis() as u64);
        // A resolved-mood change restarts visual playback from frame 0
        // and requests an immediate repaint.
        if moods.changed {
            moods.changed = false;
            mascot_playback = now;
            dirty = true;
        }

        // Render decision: dirty UI, active document transitions, or an
        // upcoming mascot frame in ANY visible variant (compact pill
        // mascot and/or the full card mascot).
        let is_tucked = view
            .reactive_state()
            .map(|s| s.get_path("tucked").truthy())
            .unwrap_or(false);
        let mascot_elapsed = now.duration_since(mascot_playback).as_millis() as u64;
        let mascot_frame_due = sprites.is_some() && !is_tucked && {
            let expanded = view
                .reactive_state()
                .map(|s| s.get_path("expanded").truthy())
                .unwrap_or(false);
            // Ambient gating: a closed pill with no live activity is the
            // napping state ("Lekuvo is napping…") — the lazy/sleep loops
            // are slow breathing cycles that cost a full-window repaint
            // per frame for a 44px sprite, so the mascot holds a static
            // frame there. Live activities (music, focus) and temporary
            // reactions (wave, alert, …) still animate, as does any
            // expanded card.
            let ambient = !expanded && live == "idle" && !media_playing && !focus.running;
            if ambient && !moods.reacting() {
                false
            } else {
                // Both variants animate while expanded; only compact otherwise.
                let variants: &[&str] = if expanded {
                    &["compact", "full"]
                } else {
                    &["compact"]
                };
                let next = sprites
                    .as_ref()
                    .map(|s| s.ms_to_next_frame(moods.mood(), variants, mascot_elapsed))
                    .unwrap_or(u64::MAX);
                next != u64::MAX
                    && next <= now.duration_since(last_present).as_millis() as u64 + 1
            }
        };
        if (dirty || view.has_active_animations() || mascot_frame_due) && !dragging {
            perf.renders += 1;
            let dt = now.duration_since(last_anim_step);
            last_anim_step = now;
            view.step_animations_by(dt);
            if let Ok(result) = view.render(viewport) {
                frame_buffer.clear();
                frame_buffer.extend_from_slice(result.frame.pixels());
                // Sprite rects composited this frame — they ride outside
                // the renderer's document damage, so the present unions
                // them (and the previous frame's, for moved/disappeared
                // sprites) into the update region.
                let mut sprite_rects: Vec<Rect> = Vec::new();
                if let Some(sprites) = sprites.as_ref()
                    && !is_tucked
                    && let Ok(facts) = view.layout_facts(viewport)
                {
                    // In-card slots composite only once the card is
                    // settled open (see card_settled_open): mid-morph
                    // their facts ride over the collapsed pill, and a
                    // collapsed card leaves them laid out below it.
                    let card_open = card_settled_open(&facts);
                    for fact in &facts.nodes {
                        let variant = match fact.fixture_id.as_str() {
                            "mascot-compact" | "mascot-toast" => "compact",
                            "mascot-full" | "mascot-mirror" if card_open => "full",
                            _ => continue,
                        };
                        if let Some((rgba, sw, sh)) =
                            sprites.frame(moods.mood(), variant, mascot_elapsed)
                        {
                            composite(
                                &mut frame_buffer,
                                WIN_W as u32,
                                (fact.x as u32, fact.y as u32, fact.width as u32, fact.height as u32),
                                rgba,
                                sw,
                                sh,
                            );
                            sprite_rects.push(Rect {
                                x: fact.x as i16,
                                y: fact.y as i16,
                                width: fact.width as u16,
                                height: fact.height as u16,
                            });
                        }
                    }
                }
                // Debug escape hatch: dump the fully composited frame
                // (document + mascot sprites) to PNG. A path ending in
                // `/` writes numbered frames (frame_0000.png, ...) so
                // animation motion can be diffed across renders.
                if let Some(path) = std::env::var_os("LEKUVO_SNAPSHOT") {
                    let path = std::path::PathBuf::from(path);
                    if path.is_dir() {
                        let file = path.join(format!("frame_{:04}.png", view.frames_rendered()));
                        let _ = image::save_buffer(
                            &file,
                            &frame_buffer,
                            WIN_W as u32,
                            WIN_H as u32,
                            image::ColorType::Rgba8,
                        );
                    } else {
                        if let Err(error) = image::save_buffer(
                            &path,
                            &frame_buffer,
                            WIN_W as u32,
                            WIN_H as u32,
                            image::ColorType::Rgba8,
                        ) {
                            eprintln!("lekuvo: snapshot write failed: {error}");
                        }
                    }
                }
                // Present the bounding union of the renderer's damage
                // window and both frames' sprite rects; an Expose
                // invalidates the screen's copy, so it forces one full
                // present.
                let present_damage = if full_present_needed {
                    None
                } else {
                    damage_rect_union(result.stats.damage, &sprite_rects, &last_sprite_rects)
                };
                last_sprite_rects = sprite_rects;
                if win
                    .present_rgba(&frame_buffer, present_damage)
                    .is_err()
                {
                    running = false;
                }
                full_present_needed = false;
                perf.presents += 1;
                last_present = now;
            }
            dirty = false;

            // Input region follows live layout facts, so zone flips that
            // move the pill inside the window are picked up too.
            let state = view.reactive_state();
            let expanded = state.map(|s| s.get_path("expanded").truthy()).unwrap_or(false);
            let tucked = state.map(|s| s.get_path("tucked").truthy()).unwrap_or(false);
            let mode = if tucked {
                InputMode::Tucked
            } else if expanded {
                InputMode::Expanded
            } else {
                InputMode::Collapsed
            };
            let rects = input_rects(&mut view, viewport, mode);
            // Cache the overlay geometry for hover decisions (cheap
            // point-in-rect on Motion; no layout pass per mouse move).
            if let Ok(facts) = view.layout_facts(viewport) {
                let fact_rect = |fixture: &str| {
                    facts.nodes.iter().find(|f| f.fixture_id == fixture).map(|f| Rect {
                        x: f.x as i16,
                        y: f.y as i16,
                        width: f.width as u16,
                        height: f.height as u16,
                    }).filter(|r| r.width > 0 && r.height > 0)
                };
                pill_rect = fact_rect("pill");
                overlay_rects = ["pill", "card", "toast"]
                    .iter()
                    .filter_map(|name| fact_rect(name))
                    .collect();
            }
            let key: Vec<(i16, i16, u16, u16)> = rects
                .iter()
                .map(|r| (r.x, r.y, r.width, r.height))
                .collect();
            if input_key_applied.as_ref() != Some(&key) {
                input_key_applied = Some(key);
                let _ = win.set_input_region(&rects);
            }
        }

        if perf_on && now.duration_since(last_perf_log) >= Duration::from_secs(1) {
            eprintln!(
                "lekuvo-perf: motions={} drag_motions={} moves={} renders={} (during drag {}) presents={} frames_total={}",
                perf.motions,
                perf.drag_motions,
                perf.moves,
                perf.renders,
                perf.renders_during_drag,
                perf.presents,
                view.frames_rendered(),
            );
            perf = PerfCounters::default();
            last_perf_log = now;
        }
    }

    if std::env::var_os("LEKUVO_DEBUG").is_some() {
        eprintln!(
            "lekuvo: dropped worker events media={} collectors={}",
            media.dropped_events(),
            collectors.dropped_events()
        );
    }
    collectors.shutdown();
    save_settings(&settings);
}


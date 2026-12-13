//! Headless snapshots and benchmarks (morph/drag/tab).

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

/// same way the live loop does, so the captures match the real UI.
pub(crate) fn run_headless_snapshots(
    app_dir: &Path,
    mascot_dir: &Path,
    settings: &Settings,
    out_dir: &Path,
) -> ! {
    std::fs::create_dir_all(out_dir).expect("snapshot output dir");
    let mut view = build_app_view(app_dir);
    let mut sprites = SpriteStore::load(mascot_dir)
        .map_err(|e| eprintln!("lekuvo: {e}"))
        .ok();
    let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).expect("viewport");
    let moods = MoodController::new();

    let _ = view.write_state("clock", ReactiveValue::String(local_hhmm()));
    write_calendar(&mut view, 0);
    if let Err(error) = apply_theme(&mut view, &mut sprites, app_dir, &settings.theme) {
        eprintln!("lekuvo: cannot apply theme: {error}");
    }

    let capture = |view: &mut VelquView,
                   sprites: &Option<SpriteStore>,
                   moods: &MoodController,
                   name: &str| {
        view.pump_reactive(&[]);
        // Settle finite transitions before capturing: the tab buttons
        // swap their fill via `transition-colors`, so a render right
        // after the state change would still paint the previous tab.
        // Transitions only progress when a render recomputes styles, so
        // settle like the live loop (small steps, render between) rather
        // than one large clock jump. Infinite keyframes just advance.
        for _ in 0..24 {
            view.step_animations_by(Duration::from_millis(50));
            let _ = view.render(viewport);
        }
        let Ok(result) = view.render(viewport) else {
            eprintln!("lekuvo: snapshot {name}: render failed");
            return;
        };
        let mut frame: Vec<u8> = result.frame.pixels().to_vec();
        if let Some(sprites) = sprites.as_ref()
            && let Ok(facts) = view.layout_facts(viewport)
        {
            // In-card slots composite only once the card is settled open
            // (see card_settled_open): mid-morph their facts ride over
            // the collapsed pill.
            let card_open = card_settled_open(&facts);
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
        let path = out_dir.join(format!("{name}.png"));
        match image::save_buffer(&path, &frame, WIN_W as u32, WIN_H as u32, image::ColorType::Rgba8)
        {
            Ok(()) => println!("lekuvo: snapshot {}", path.display()),
            Err(error) => eprintln!("lekuvo: snapshot {name}: {error}"),
        }
        if std::env::var_os("LEKUVO_SNAPSHOT_DEBUG").is_some()
            && let Ok(facts) = view.layout_facts(viewport)
        {
            for fact in &facts.nodes {
                if !fact.fixture_id.is_empty() {
                    eprintln!(
                        "lekuvo: fact {} {} at ({:.0},{:.0}) {}x{} pad={:?} mar={:?} disp={}",
                        fact.fixture_id,
                        fact.tag,
                        fact.x,
                        fact.y,
                        fact.width,
                        fact.height,
                        fact.padding,
                        fact.margin,
                        fact.display
                    );
                }
            }
        }
    };

    // Scene: default idle pill.
    capture(&mut view, &sprites, &moods, "pill");

    // Scene: expanded music tab with a playing track.
    let _ = view.write_state("expanded", ReactiveValue::Bool(true));
    let _ = view.write_state("tab", ReactiveValue::String("music".to_owned()));
    let _ = view.write_state("hasMedia", ReactiveValue::Bool(true));
    let _ = view.write_state(
        "media",
        ReactiveValue::Object(vec![
            ("playing".to_owned(), ReactiveValue::Bool(true)),
            ("title".to_owned(), ReactiveValue::String("Neon Bubblegum".to_owned())),
            ("artist".to_owned(), ReactiveValue::String("Lola Waves".to_owned())),
            ("pos".to_owned(), ReactiveValue::String("02:37".to_owned())),
            ("left".to_owned(), ReactiveValue::String("-0:35".to_owned())),
            ("pct".to_owned(), ReactiveValue::Number(82.0)),
            ("dur".to_owned(), ReactiveValue::Number(192_000_000.0)),
        ]),
    );
    // Lyric window at t=157s (02:37) of the reference demo song — the
    // exact state the reference capture shows (develop SONGS[0]: abs =
    // t/4 = 39, so slots 0..4 carry lyrics[37..41] % 6 with the current
    // line centered at slot 2, matching the develop five-line window).
    let lyric_lines = [
        ("Bubblegum skies, I'm chasing you", false),
        ("Windows down, volume loud", false),
        ("Dancing on a neon cloud", true),
        ("Say my name like a melody", false),
        ("Stay a little, stay with me", false),
    ];
    let _ = view.write_state("lyrics.has", ReactiveValue::Bool(true));
    for (slot, (text, current)) in lyric_lines.iter().enumerate() {
        let _ = view.write_state(
            &format!("lyrics.l{slot}"),
            ReactiveValue::String((*text).to_owned()),
        );
        let _ = view.write_state(
            &format!("lyrics.c{slot}"),
            ReactiveValue::Bool(*current),
        );
    }
    capture(&mut view, &sprites, &moods, "music");

    // Scene: expanded system tab (with the mini calendar).
    let _ = view.write_state("tab", ReactiveValue::String("system".to_owned()));
    write_calendar(&mut view, 0);
    capture(&mut view, &sprites, &moods, "system");

    // Scene: dusk theme over the expanded music tab.
    match apply_theme(&mut view, &mut sprites, app_dir, "dusk") {
        Ok(()) => {
            let _ = view.write_state("tab", ReactiveValue::String("music".to_owned()));
            capture(&mut view, &sprites, &moods, "dusk");
        }
        Err(error) => eprintln!("lekuvo: snapshot dusk: {error}"),
    }
    std::process::exit(0);
}

/// Loop counters behind `LEKUVO_PERF` (see the render/drag coupling log).
#[derive(Default)]
pub(crate) struct PerfCounters {
    pub(crate) motions: u32,
    pub(crate) drag_motions: u32,
    pub(crate) moves: u32,
    pub(crate) renders: u32,
    pub(crate) renders_during_drag: u32,
    pub(crate) presents: u32,
}

/// the live loop's per-frame sequence (`step_animations_by` → `render` →
/// the loop's `layout_facts` reads) — timing each frame. Enabled with
/// `LEKUVO_BENCH_MORPH=<rounds>`; prints per-phase microsecond statistics
/// and the frame-interval percentiles the 45fps gate needs, then exits.
/// Needs a display only for the present phase; run under Xvfb with
/// `LEKUVO_BENCH_MORPH_PRESENT=1` to include `win.present` in the frame.
pub(crate) fn run_morph_bench(app_dir: &Path, settings: &Settings, rounds: usize) -> ! {
    const FRAME: Duration = Duration::from_millis(16);
    // How many `layout_facts` calls the live loop performs per rendered
    // frame (mascot compositing + input rects + overlay rects). Kept in
    // sync with the loop body.
    const FACTS_PER_FRAME: usize = 3;
    let mut view = build_app_view(app_dir);
    let mut sprites = None;
    let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).expect("viewport");
    let _ = view.write_state("clock", ReactiveValue::String(local_hhmm()));
    write_calendar(&mut view, 0);
    if let Err(error) = apply_theme(&mut view, &mut sprites, app_dir, &settings.theme) {
        eprintln!("lekuvo: cannot apply theme: {error}");
    }

    // Optional present-inclusive mode: a real window on the current DISPLAY.
    let mut present_win = if std::env::var_os("LEKUVO_BENCH_MORPH_PRESENT").is_some() {
        Some(NotchWindow::create(&HostConfig { width: WIN_W, height: WIN_H, x: 0, y: 0 }).expect("X11 window for present bench"))
    } else {
        None
    };
    let mut frame_buffer: Vec<u8> = Vec::new();

    let settle = |view: &mut VelquView| -> u32 {
        let mut frames = 0u32;
        while frames < 128 {
            view.step_animations_by(Duration::from_millis(33));
            let active = view.has_active_animations();
            let _ = view.render(viewport);
            frames += 1;
            if !active && frames >= 2 {
                break;
            }
        }
        frames
    };

    // Start collapsed, settled.
    let _ = view.render(viewport);
    view.pump_reactive(&[]);
    let _ = settle(&mut view);

    // Warm-up: two full expand/collapse cycles (write → pump → settle,
    // the snapshot harness's proven order).
    for _ in 0..2 {
        let _ = view.write_state("expanded", ReactiveValue::Bool(true));
        view.pump_reactive(&[]);
        let _ = settle(&mut view);
        let _ = view.write_state("expanded", ReactiveValue::Bool(false));
        view.pump_reactive(&[]);
        let _ = settle(&mut view);
    }

    let mut render_us = Vec::<u128>::new();
    let mut facts_us: Vec<u128> = Vec::new();
    let mut frame_us: Vec<u128> = Vec::new(); // step + render + facts (+ present)
    let mut interval_us: Vec<u128> = Vec::new(); // max(FRAME, frame cost)
    let mut frames_per_morph: Vec<u32> = Vec::new();
    let mut morph_ms: Vec<u128> = Vec::new();
    let mut expanded = false;
    for _ in 0..rounds {
        expanded = !expanded;
        let t0 = Instant::now();
        let _ = view.write_state("expanded", ReactiveValue::Bool(expanded));
        view.pump_reactive(&[]);
        let _ = view.render(viewport);
        if std::env::var_os("LEKUVO_DEBUG").is_some() {
            eprintln!("morph bench: expanded={expanded} anims after swap render: {:?}", view.active_animations_debug());
        }
        let mut frames = 0u32;
        // Drive the transition at the 16ms cadence for at most 800ms (the
        // card's width/height transitions are ~400ms; delays may extend).
        while t0.elapsed() < Duration::from_millis(800) {
            let step_started = Instant::now();
            view.step_animations_by(FRAME);
            let active = view.has_active_animations();
            let r0 = Instant::now();
            let result = view.render(viewport).expect("render");
            let r1 = Instant::now();
            for _ in 0..FACTS_PER_FRAME {
                let _ = view.layout_facts(viewport);
            }
            let f1 = Instant::now();
            if let Some(win) = present_win.as_mut() {
                frame_buffer.clear();
                frame_buffer.extend_from_slice(result.frame.pixels());
                win.present(&frame_buffer).expect("present");
            }
            let done = Instant::now();
            render_us.push(r1.duration_since(r0).as_micros());
            facts_us.push(f1.duration_since(r1).as_micros());
            frame_us.push(done.duration_since(step_started).as_micros());
            interval_us.push(done.duration_since(step_started).max(FRAME).as_micros());
            frames += 1;
            if std::env::var_os("LEKUVO_DEBUG").is_some() {
                eprintln!("morph bench frame {frames}: active={active} anims={:?}", view.active_animations_debug());
            }
            if !active && frames >= 2 {
                break;
            }
        }
        frames_per_morph.push(frames);
        morph_ms.push(t0.elapsed().as_millis());
    }

    let pct = |values: &[u128], q: f64| -> u128 {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted[((sorted.len() as f64 - 1.0) * q).round() as usize]
    };
    let mean = |values: &[u128]| values.iter().sum::<u128>() / values.len().max(1) as u128;
    let fps_of = |interval_ms: u128| 1000.0 / interval_ms as f64;
    println!(
        "lekuvo: morph bench: {rounds} expand/collapse morphs (release build, {WIN_W}x{WIN_H}, {} facts/frame{}, {} fps cadence)",
        FACTS_PER_FRAME,
        if present_win.is_some() { ", present included" } else { "" },
        (1000.0 / FRAME.as_millis() as f64) as u32,
    );
    println!(
        "  morph wall   : mean {:>6} ms   p95 {:>6} ms   frames/morph mean {:.1}",
        mean(&morph_ms),
        pct(&morph_ms, 0.95),
        frames_per_morph.iter().sum::<u32>() as f64 / frames_per_morph.len().max(1) as f64,
    );
    println!(
        "  render       : mean {:>6} us   p50 {:>6} us   p95 {:>6} us   max {:>7} us",
        mean(&render_us),
        pct(&render_us, 0.50),
        pct(&render_us, 0.95),
        render_us.iter().max().copied().unwrap_or(0),
    );
    println!(
        "  facts x{FACTS_PER_FRAME}    : mean {:>6} us   p50 {:>6} us   p95 {:>6} us",
        mean(&facts_us),
        pct(&facts_us, 0.50),
        pct(&facts_us, 0.95),
    );
    println!(
        "  frame        : mean {:>6} us   p50 {:>6} us   p95 {:>6} us   max {:>7} us",
        mean(&frame_us),
        pct(&frame_us, 0.50),
        pct(&frame_us, 0.95),
        frame_us.iter().max().copied().unwrap_or(0),
    );
    let p95_interval = pct(&interval_us, 0.95);
    let max_interval = interval_us.iter().max().copied().unwrap_or(0);
    println!(
        "  interval     : p50 {:>6} us   p95 {:>6} us   max {:>7} us   -> sustained ~{:.0} fps (p95), gate: p95 <= 22000 us",
        pct(&interval_us, 0.50),
        p95_interval,
        max_interval,
        fps_of(p95_interval),
    );
    std::process::exit(0);
}

/// Offline drag benchmark (bar-drag lag complaint): against a real X
/// window (run under Xvfb), measures the three components of the drag
/// path — `move_window` per motion event, the full render+present the
/// Configure-echo path performed per move, and present alone. Enabled
/// with `LEKUVO_BENCH_DRAG=<moves>`; requires DISPLAY. Reports the
/// implied repaint rate during a 60Hz drag for both loop shapes.
pub(crate) fn run_drag_bench(app_dir: &Path, settings: &Settings, moves: usize) -> ! {
    const FRAME: Duration = Duration::from_nanos(16_666_667); // 60Hz motion
    let mut view = build_app_view(app_dir);
    let mut sprites = None;
    let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).expect("viewport");
    let _ = view.write_state("clock", ReactiveValue::String(local_hhmm()));
    if let Err(error) = apply_theme(&mut view, &mut sprites, app_dir, &settings.theme) {
        eprintln!("lekuvo: cannot apply theme: {error}");
    }
    let _ = view.render(viewport);
    view.pump_reactive(&[]);
    let mut win = NotchWindow::create(&HostConfig { width: WIN_W, height: WIN_H, x: 0, y: 0 })
        .expect("X11 overlay window");
    let mut frame_buffer: Vec<u8> = Vec::new();
    let result = view.render(viewport).expect("render");
    frame_buffer.extend_from_slice(result.frame.pixels());
    win.present(&frame_buffer).expect("first present");

    let pct = |values: &[u128], q: f64| -> u128 {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted[((sorted.len() as f64 - 1.0) * q).round() as usize]
    };
    let mean = |values: &[u128]| values.iter().sum::<u128>() / values.len().max(1) as u128;

    // Phase A: move only (the drag fix — content static, no repaints).
    let mut move_us: Vec<u128> = Vec::new();
    let started = Instant::now();
    for i in 0..moves {
        let target = started + FRAME * (i as u32 + 1);
        let now = Instant::now();
        if now < target {
            std::thread::sleep(target - now);
        }
        let m0 = Instant::now();
        let _ = win.move_window(100 + (i % 40) as i16, 100 + (i % 20) as i16);
        move_us.push(m0.elapsed().as_micros());
    }
    let move_wall = started.elapsed();

    // Phase B: move + render + present (the pre-fix Configure-echo path:
    // every WM echo marked the frame dirty and ran the whole pipeline).
    let mut echo_us = Vec::<u128>::new();
    let mut render_us = Vec::<u128>::new();
    let mut present_us = Vec::<u128>::new();
    let started = Instant::now();
    for i in 0..moves {
        let target = started + FRAME * (i as u32 + 1);
        let now = Instant::now();
        if now < target {
            std::thread::sleep(target - now);
        }
        let e0 = Instant::now();
        let _ = win.move_window(200 + (i % 40) as i16, 120 + (i % 20) as i16);
        let r0 = Instant::now();
        let result = view.render(viewport).expect("render");
        let p0 = Instant::now();
        frame_buffer.clear();
        frame_buffer.extend_from_slice(result.frame.pixels());
        win.present(&frame_buffer).expect("present");
        let p1 = Instant::now();
        render_us.push(p0.duration_since(r0).as_micros());
        present_us.push(p1.duration_since(p0).as_micros());
        echo_us.push(e0.elapsed().as_micros());
    }
    let echo_wall = started.elapsed();

    // Phase C: present alone at 60Hz (static content, full-frame put).
    let mut put_us: Vec<u128> = Vec::new();
    let started = Instant::now();
    for i in 0..moves {
        let target = started + FRAME * (i as u32 + 1);
        let now = Instant::now();
        if now < target {
            std::thread::sleep(target - now);
        }
        let p0 = Instant::now();
        win.present(&frame_buffer).expect("present");
        put_us.push(p0.elapsed().as_micros());
    }
    let put_wall = started.elapsed();

    let secs = |d: Duration| d.as_secs_f64();
    println!("lekuvo: drag bench: {moves} moves at 60Hz under the current DISPLAY");
    println!(
        "  move only          : mean {:>6} us   p95 {:>6} us   wall {:.2}s ({:.0} moves/s)",
        mean(&move_us),
        pct(&move_us, 0.95),
        secs(move_wall),
        moves as f64 / secs(move_wall),
    );
    println!(
        "  move+render+present: mean {:>6} us   p95 {:>6} us   max {:>7} us   wall {:.2}s ({:.0}/s)  [render mean {} us, present mean {} us]",
        mean(&echo_us),
        pct(&echo_us, 0.95),
        echo_us.iter().max().copied().unwrap_or(0),
        secs(echo_wall),
        moves as f64 / secs(echo_wall),
        mean(&render_us),
        mean(&present_us),
    );
    println!(
        "  present only       : mean {:>6} us   p95 {:>6} us   wall {:.2}s",
        mean(&put_us),
        pct(&put_us, 0.95),
        secs(put_wall),
    );
    println!(
        "  implied drag repaints/s: echo-coupled loop {:.0}, static-content loop 0",
        moves as f64 / secs(echo_wall),
    );
    std::process::exit(0);
}


/// Offline tab-switch benchmark (debug timing for the "too slow" complaint):
/// expands the card, then cycles the tab state through all ten panels N
/// times, timing each switch the way the live loop performs it — one
/// `tab` state write, one reactive pump, the swap render, then the
/// settle renders until the document runs out of active transitions.
/// Enabled with `LEKUVO_BENCH_TABS=<rounds>`; prints per-phase
/// microsecond statistics, then exits. The mascot is not composited
/// (its cadence is host-driven and measured separately by idle CPU).
pub(crate) fn run_tab_bench(app_dir: &Path, settings: &Settings, rounds: usize) -> ! {
    const TABS: [&str; 10] = [
        "music", "focus", "todo", "board", "mixer", "noise", "mirror", "system", "ai", "home",
    ];
    let mut view = build_app_view(app_dir);
    let mut sprites = None; // theme application wants the slot; no compositing here
    let viewport = Viewport::try_new(WIN_W as u32, WIN_H as u32, 1.0).expect("viewport");
    let _ = view.write_state("clock", ReactiveValue::String(local_hhmm()));
    write_calendar(&mut view, 0);
    if let Err(error) = apply_theme(&mut view, &mut sprites, app_dir, &settings.theme) {
        eprintln!("lekuvo: cannot apply theme: {error}");
    }

    let settle = |view: &mut VelquView| -> u32 {
        let mut frames = 0u32;
        // Mirrors the live loop's order: step_animations_by runs BEFORE
        // the render decision, and vx-transition phase machines only
        // advance inside that step — so the two warm-up steps exist to
        // carry pending EnterStart/LeaveStart phases into their spawned
        // animations before has_active_animations() can see them.
        while frames < 128 {
            view.step_animations_by(Duration::from_millis(33));
            let active = view.has_active_animations();
            let _ = view.render(viewport);
            frames += 1;
            if !active && frames >= 2 {
                break;
            }
        }
        frames
    };

    // Expanded card on the music tab, fully settled.
    let _ = view.write_state("expanded", ReactiveValue::Bool(true));
    let _ = view.write_state("tab", ReactiveValue::String("music".to_owned()));
    let _ = view.render(viewport);
    view.pump_reactive(&[]);
    let _ = settle(&mut view);

    // Warm-up: two full cycles so caches and style paths are hot.
    for round in 0..(2 * TABS.len()) {
        let tab = TABS[round % TABS.len()];
        let _ = view.write_state("tab", ReactiveValue::String(tab.to_owned()));
        let _ = view.render(viewport);
        view.pump_reactive(&[]);
        let _ = settle(&mut view);
    }

    #[derive(Default)]
    struct Stats {
        write: Vec<u128>,
        pump: Vec<u128>,
        swap: Vec<u128>,
        settle: Vec<u128>,
        frames: Vec<u32>,
    }
    let mut stats = Stats::default();
    let mut idle_render: Vec<u128> = Vec::new();
    let mut per_tab: Vec<(String, u128, u32)> = Vec::new();
    for round in 0..rounds {
        let tab = TABS[round % TABS.len()];
        let t0 = Instant::now();
        let _ = view.write_state("tab", ReactiveValue::String(tab.to_owned()));
        let t1 = Instant::now();
        view.pump_reactive(&[]);
        let t2 = Instant::now();
        let _ = view.render(viewport);
        let t3 = Instant::now();
        let frames = settle(&mut view);
        let t4 = Instant::now();
        // A render with no state change behind it (the loop's idle cost).
        let t5 = Instant::now();
        let _ = view.render(viewport);
        let t6 = Instant::now();
        stats.write.push(t1.duration_since(t0).as_micros());
        stats.pump.push(t2.duration_since(t1).as_micros());
        stats.swap.push(t3.duration_since(t2).as_micros());
        stats.settle.push(t4.duration_since(t3).as_micros());
        stats.frames.push(frames);
        idle_render.push(t6.duration_since(t5).as_micros());
        per_tab.push((tab.to_owned(), t4.duration_since(t0).as_micros(), frames));
    }
    for (tab, total, frames) in &per_tab[..per_tab.len().min(TABS.len())] {
        println!("  switch to {tab:<7}: total {total:>8} us, {frames} settle frames");
    }

    let pct = |values: &[u128], q: f64| -> u128 {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted[((sorted.len() as f64 - 1.0) * q).round() as usize]
    };
    let mean = |values: &[u128]| -> u128 {
        values.iter().sum::<u128>() / values.len().max(1) as u128
    };
    println!("lekuvo: tab bench: {rounds} switches (release build, {WIN_W}x{WIN_H})");
    println!(
        "  state write : mean {:>6} us   p50 {:>6} us   p95 {:>6} us",
        mean(&stats.write),
        pct(&stats.write, 0.50),
        pct(&stats.write, 0.95),
    );
    println!(
        "  pump        : mean {:>6} us   p50 {:>6} us   p95 {:>6} us",
        mean(&stats.pump),
        pct(&stats.pump, 0.50),
        pct(&stats.pump, 0.95),
    );
    println!(
        "  swap render : mean {:>6} us   p50 {:>6} us   p95 {:>6} us",
        mean(&stats.swap),
        pct(&stats.swap, 0.50),
        pct(&stats.swap, 0.95),
    );
    println!(
        "  settle      : mean {:>6} us   p50 {:>6} us   p95 {:>6} us   frames mean {:.1}",
        mean(&stats.settle),
        pct(&stats.settle, 0.50),
        pct(&stats.settle, 0.95),
        stats.frames.iter().sum::<u32>() as f64 / stats.frames.len().max(1) as f64,
    );
    let totals: Vec<u128> = stats
        .write
        .iter()
        .zip(&stats.pump)
        .zip(&stats.swap)
        .zip(&stats.settle)
        .map(|(((w, p), s), e)| w + p + s + e)
        .collect();
    println!(
        "  TOTAL       : mean {:>6} us   p50 {:>6} us   p95 {:>6} us",
        mean(&totals),
        pct(&totals, 0.50),
        pct(&totals, 0.95),
    );
    println!(
        "  idle render : mean {:>6} us   p50 {:>6} us",
        mean(&idle_render),
        pct(&idle_render, 0.50),
    );
    std::process::exit(0);
}


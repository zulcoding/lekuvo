//! Headless egui shell bench: 60 expand / 60 collapse / 60 idle
//! frames, cpu-time (CLOCK_THREAD_CPUTIME_ID) like Stream B.
//! Gate: overall cpu p95 <= 8ms (target <= 6.5). Exit 0 PASS, 2 FAIL.
use std::path::PathBuf;
use lekuvo_egui::{blit_rgba_1to1, Shell, STAGE_H, STAGE_W};
use lekuvo_mascot::{Mood, SpriteStore, composite};

fn cpu_ms() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
        return 0.0;
    }
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1_000_000.0
}

fn stats(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| v[(((v.len() - 1) as f64) * q).round() as usize];
    (p(0.5), p(0.95), *v.last().unwrap())
}

fn main() {
    let mascot_dir = std::env::var_os("LEKUVO_MASCOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/mascot"));
    let sprites = SpriteStore::load(&mascot_dir).ok();
    let mut shell = Shell::new();
    let mut rgba = vec![0u8; (STAGE_W * STAGE_H * 4) as usize];
    let dt = 1.0 / 60.0;
    // Warmup: font atlas + sprite decode.
    for expanded in [true, false] {
        shell.set_expanded(expanded);
        for _ in 0..40 {
            shell.render(dt, &mut rgba);
        }
    }
    let mut all = Vec::new();
    let mut phases = Vec::new();
    for (phase, expanded) in [("expand", true), ("collapse", false), ("idle", false)] {
        shell.set_expanded(expanded);
        let mut cpu = Vec::new();
        for frame in 0..60u64 {
            let c0 = cpu_ms();
            // Idle freeze: settled shell skips raster+blit (~0 CPU).
            let rendered = shell.render_if_needed(dt, &mut rgba);
            if rendered
                && let Some(store) = &sprites
                && let Some((sprite, sw, sh)) = store.frame(Mood::Lazy, "compact", frame * 16)
                {
                    let rect = shell
                        .mascot_transform
                        .apply_to_rect(shell.mascot_rect());
                    let x = rect.0.max(0) as u32;
                    let y = rect.1.max(0) as u32;
                    composite(&mut rgba, STAGE_W, (x, y, rect.2, rect.3), sprite, sw, sh);
                }
            cpu.push(cpu_ms() - c0);
        }
        let (p50, p95, max) = stats(cpu.clone());
        phases.push(format!(
            "{{\"phase\":\"{phase}\",\"cpu_p50_ms\":{p50:.3},\"cpu_p95_ms\":{p95:.3},\"cpu_max_ms\":{max:.3}}}"
        ));
        all.extend(cpu);
    }
    // Micro-measure: 64x64 album-art 1:1 blit, 2000 iterations.
    let art: Vec<u8> = (0..64 * 64)
        .flat_map(|i| [(i % 256) as u8, 128, 200, if i % 7 == 0 { 128 } else { 255 }])
        .collect();
    let c0 = cpu_ms();
    for _ in 0..2000 {
        blit_rgba_1to1(&mut rgba, STAGE_W, 100, 100, &art, 64, 64);
    }
    let blit_us = (cpu_ms() - c0) * 1000.0 / 2000.0;
    let (p50, p95, max) = stats(all);
    let pass = p95 <= 8.0;
    println!(
        "{{\"bench\":\"egui-shell\",\"mascot\":{},\"phases\":[{}],\"overall\":{{\"cpu_p50_ms\":{p50:.3},\"cpu_p95_ms\":{p95:.3},\"cpu_max_ms\":{max:.3}}},\"blit_64x64_us\":{blit_us:.1},\"gate_p95_ms\":8.0,\"target_p95_ms\":6.5,\"verdict\":\"{}\"}}",
        sprites.is_some(),
        phases.join(","),
        if pass { "PASS" } else { "FAIL" }
    );
    std::process::exit(if pass { 0 } else { 2 });
}

//! Lekuvo egui shell — phase 1 spike (Rizky decision 2026-12-12:
//! tetap egui, overriding option B).
//!
//! Rendering route: egui layout/paint -> `epaint` tessellation ->
//! software triangle rasterizer into an RGBA buffer ->
//! `OverlayHost::present_rgba` unchanged. No wgpu/glow surface, no
//! GPU driver dependency, fully headless-benchable. The notch surface
//! is small (760x560 stage, card far smaller), so CPU raster is the
//! simple best-practice fit; if the bench gate fails, egui-wgpu on a
//! host surface is the fallback (host work, phase 2 decision).
//!
//! Strangler: VelquView app remains the live binary; this crate is
//! exercised via the `egui_bench` example until panels port over.

pub mod frame_pacing;

use egui::{Color32, Context, FontId, Pos2, RawInput, Rect, Shape, Stroke, Vec2};
use lekuvo_mascot::motion::{MascotImpulse, MascotMotion, MascotTransform};

pub const STAGE_W: u32 = 760;
pub const STAGE_H: u32 = 560;
const PILL: (f32, f32) = (220.0, 44.0);
const CARD: (f32, f32) = (420.0, 300.0);

/// Critically-damped-ish spring for the pill<->card morph.
/// Expand k=320 c=24, collapse k=420 c=36 (Stream B B1 values).
#[derive(Clone, Copy)]
struct Spring {
    x: f32,
    v: f32,
    target: f32,
    k: f32,
    c: f32,
}

impl Spring {
    fn new(x: f32) -> Self {
        Self { x, v: 0.0, target: x, k: 320.0, c: 24.0 }
    }
    fn set_target(&mut self, target: f32, expand: bool) {
        self.target = target;
        if expand {
            self.k = 320.0;
            self.c = 24.0;
        } else {
            self.k = 420.0;
            self.c = 36.0;
        }
    }
    fn step(&mut self, dt: f32) {
        // Semi-implicit Euler, dt clamped like MascotMotion.
        let dt = dt.min(0.05);
        let a = -self.k * (self.x - self.target) - self.c * self.v;
        self.v += a * dt;
        self.x += self.v * dt;
        if (self.x - self.target).abs() < 0.001 && self.v.abs() < 0.001 {
            self.x = self.target;
            self.v = 0.0;
        }
    }
    fn settled(&self) -> bool {
        self.x == self.target && self.v == 0.0
    }
}

pub struct Shell {
    ctx: Context,
    morph: Spring, // 0 = pill, 1 = card
    expanded: bool,
    pub motion: MascotMotion,
    pending_impulse: Option<MascotImpulse>,
    pub mascot_transform: MascotTransform,
    pub clock: String,
    dirty: bool,
    egui_wants_repaint: bool,
    rendered_clock: String,
    font_tex: Vec<u8>,
    font_w: usize,
    font_h: usize,
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

impl Shell {
    pub fn new() -> Self {
        Self {
            ctx: Context::default(),
            morph: Spring::new(0.0),
            expanded: false,
            motion: MascotMotion::default(),
            pending_impulse: None,
            mascot_transform: MascotTransform::IDENTITY,
            clock: "12:00".to_owned(),
            dirty: true,
            egui_wants_repaint: false,
            rendered_clock: String::new(),
            font_tex: Vec::new(),
            font_w: 0,
            font_h: 0,
        }
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        if expanded != self.expanded {
            self.dirty = true;
            self.expanded = expanded;
            self.morph.set_target(if expanded { 1.0 } else { 0.0 }, expanded);
            self.pending_impulse = Some(if expanded {
                MascotImpulse::OnExpand
            } else {
                MascotImpulse::OnCollapse
            });
        }
    }

    pub fn animating(&self) -> bool {
        !self.morph.settled()
    }

    /// Marks the shell dirty (state change outside egui: clock tick,
    /// mascot frame advance, media update...). The live loop calls
    /// this instead of rendering unconditionally.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Idle freeze (Gemini fix 2): a frame is needed only when
    /// something can change pixels — explicit dirty, morph spring
    /// or mascot motion active, pending impulse, clock text changed
    /// since last render, or egui itself requested repaint
    /// (`repaint_delay == 0` in the last `FullOutput`).
    pub fn needs_frame(&self) -> bool {
        self.dirty
            || self.animating()
            || self.motion.is_active()
            || self.pending_impulse.is_some()
            || self.egui_wants_repaint
            || self.clock != self.rendered_clock
    }

    /// Renders only when [`Shell::needs_frame`]; returns whether a
    /// frame was produced. When it returns false the caller skips
    /// raster, mascot blit and `present_rgba` entirely (~0 CPU).
    pub fn render_if_needed(&mut self, dt: f32, rgba: &mut [u8]) -> bool {
        if !self.needs_frame() {
            return false;
        }
        self.render(dt, rgba);
        true
    }

    /// Current card rect (centered top of stage).
    pub fn card_rect(&self) -> Rect {
        let t = self.morph.x.clamp(-0.05, 1.05);
        let w = PILL.0 + (CARD.0 - PILL.0) * t;
        let h = PILL.1 + (CARD.1 - PILL.1) * t;
        let x = (STAGE_W as f32 - w) / 2.0;
        Rect::from_min_size(Pos2::new(x, 8.0), Vec2::new(w, h))
    }

    /// Mascot slot rect inside the card (bottom-center anchored blit).
    pub fn mascot_rect(&self) -> (i32, i32, u32, u32) {
        let r = self.card_rect();
        let size = 40.0 + 52.0 * self.morph.x.clamp(0.0, 1.0);
        let x = r.center().x - size / 2.0;
        let y = r.bottom() - size - 6.0;
        (x as i32, y as i32, size as u32, size as u32)
    }

    /// One frame: step springs, build egui UI, rasterize into `rgba`
    /// (STAGE_W x STAGE_H x 4, cleared transparent). Mascot blit is
    /// the caller's job (sprite store lives in the app), applied to
    /// `mascot_rect()` transformed by `motion`.
    pub fn render(&mut self, dt: f32, rgba: &mut [u8]) {
        self.morph.step(dt);
        self.mascot_transform = self.motion.update(dt * 1000.0, self.pending_impulse.take());
        let card = self.card_rect();
        let t = self.morph.x.clamp(0.0, 1.0);
        let clock = self.clock.clone();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(STAGE_W as f32, STAGE_H as f32),
            )),
            ..Default::default()
        };
        let out = self.ctx.run(input, |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            let radius = 22.0 - 6.0 * t;
            painter.add(Shape::rect_filled(
                card,
                egui::CornerRadius::same(radius as u8),
                Color32::from_rgb(17, 24, 39),
            ));
            painter.add(Shape::rect_stroke(
                card,
                egui::CornerRadius::same(radius as u8),
                Stroke::new(1.0_f32, Color32::from_rgb(55, 65, 81)),
                egui::StrokeKind::Inside,
            ));
            // Clock: pill center when collapsed, card header when open.
            let clock_pos = Pos2::new(card.center().x, card.top() + 22.0);
            painter.text(
                clock_pos,
                egui::Align2::CENTER_CENTER,
                &clock,
                FontId::proportional(20.0 + 14.0 * t),
                Color32::WHITE,
            );
            if t > 0.5 {
                // Content staging: fade in after morph midpoint.
                let a = ((t - 0.5) * 2.0 * 255.0) as u8;
                let tabs = ["Music", "AI", "Home", "Noise", "Focus", "Board"];
                for (i, tab) in tabs.iter().enumerate() {
                    let x = card.left() + 36.0 + i as f32 * 62.0;
                    painter.text(
                        Pos2::new(x, card.top() + 64.0),
                        egui::Align2::CENTER_CENTER,
                        tab,
                        FontId::proportional(13.0),
                        Color32::from_rgba_unmultiplied(209, 213, 219, a),
                    );
                }
                painter.text(
                    Pos2::new(card.center().x, card.top() + 120.0),
                    egui::Align2::CENTER_CENTER,
                    "Lekuvo egui shell",
                    FontId::proportional(16.0),
                    Color32::from_rgba_unmultiplied(156, 163, 175, a),
                );
            }
        });
        // Apply font texture updates.
        for (id, delta) in &out.textures_delta.set {
            if *id == egui::TextureId::default() {
                let [w, h] = delta.image.size();
                if let egui::ImageData::Font(font) = &delta.image {
                    if let Some([px, py]) = delta.pos {
                        for row in 0..h {
                            for col in 0..w {
                                let v = font.pixels[row * w + col];
                                let idx = (py + row) * self.font_w + (px + col);
                                if idx < self.font_tex.len() {
                                    self.font_tex[idx] = (v * 255.0) as u8;
                                }
                            }
                        }
                    } else {
                        self.font_w = w;
                        self.font_h = h;
                        self.font_tex =
                            font.pixels.iter().map(|v| (v * 255.0) as u8).collect();
                    }
                }
            }
        }
        self.egui_wants_repaint = out
            .viewport_output
            .values()
            .any(|v| v.repaint_delay == std::time::Duration::ZERO);
        let prims = self.ctx.tessellate(out.shapes, 1.0);
        rasterize(&prims, &self.font_tex, self.font_w, self.font_h, rgba);
        self.dirty = false;
        self.rendered_clock = clock;
    }
}


/// sRGB byte -> linear-light value (IEC 61966-2-1 EOTF), LUT.
fn srgb_to_linear(byte: u8) -> f32 {
    use std::sync::OnceLock;
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0f32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        }
        t
    })[byte as usize]
}

/// Linear-light value -> sRGB byte, 4096-entry LUT.
fn linear_to_srgb(lin: f32) -> u8 {
    use std::sync::OnceLock;
    static LUT: OnceLock<[u8; 4096]> = OnceLock::new();
    let lut = LUT.get_or_init(|| {
        let mut t = [0u8; 4096];
        for (i, v) in t.iter_mut().enumerate() {
            let c = i as f32 / 4095.0;
            let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
            *v = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        t
    });
    lut[(lin.clamp(0.0, 1.0) * 4095.0).round() as usize]
}

/// Gamma-correct premultiplied "over" (Gemini phase-1 review fix 1).
///
/// Audit finding: the framebuffer is *straight*-alpha sRGB RGBA
/// (the X11 host premultiplies in `present_rgba`), but the phase-1
/// rasterizer blended in sRGB-encoded space and wrote premultiplied
/// values into it — semi-transparent pixels over transparency were
/// premultiplied twice (too dark) and mid-alpha edges (font atlas
/// coverage) blended non-linearly (thin/dark text fringes).
///
/// `src` is premultiplied sRGB in byte scale (egui `Color32`
/// convention; font coverage already multiplied in). Blending is
/// done in linear light: unpremultiply, decode, over, re-encode to
/// straight sRGB. Known value: 50% white over opaque black is
/// sRGB 188 (linear 0.5), not 128.
fn blend_over(dst: &mut [u8], src: [f32; 4]) {
    let sa = (src[3] / 255.0).clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    if sa >= 1.0 {
        dst[0] = src[0].clamp(0.0, 255.0) as u8;
        dst[1] = src[1].clamp(0.0, 255.0) as u8;
        dst[2] = src[2].clamp(0.0, 255.0) as u8;
        dst[3] = 255;
        return;
    }
    if dst[3] == 0 {
        // Over transparency: straight color is the unpremultiplied src.
        for ch in 0..3 {
            dst[ch] = (src[ch] * 255.0 / src[3]).clamp(0.0, 255.0).round() as u8;
        }
        dst[3] = src[3].round().clamp(0.0, 255.0) as u8;
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    for ch in 0..3 {
        let src_lin = srgb_to_linear((src[ch] * 255.0 / src[3]).clamp(0.0, 255.0).round() as u8) * sa;
        let dst_lin = srgb_to_linear(dst[ch]) * da;
        let out_lin = (src_lin + dst_lin * (1.0 - sa)) / out_a;
        dst[ch] = linear_to_srgb(out_lin);
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}


/// Fast-path 1:1 image blit for album art (Gemini fix 3).
///
/// Contract: the worker decodes+resizes art to the exact display
/// size (e.g. 64x64, rounded mask pre-applied) once; per frame this
/// is a straight copy/blend with no scaling. Opaque rows are
/// memcpy'd, transparent pixels skipped, semi-transparent pixels go
/// through gamma-correct [`blend_over`]. `src`/`dst` are
/// straight-alpha sRGB RGBA; clipping to the destination bounds.
pub fn blit_rgba_1to1(
    dst: &mut [u8],
    dst_w: u32,
    x: i32,
    y: i32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
) {
    if dst_w == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    let dst_h = (dst.len() / (dst_w as usize * 4)) as i32;
    for row in 0..src_h as i32 {
        let dy = y + row;
        if dy < 0 || dy >= dst_h {
            continue;
        }
        for col in 0..src_w as i32 {
            let dx = x + col;
            if dx < 0 || dx >= dst_w as i32 {
                continue;
            }
            let si = (row as usize * src_w as usize + col as usize) * 4;
            let Some(px) = src.get(si..si + 4) else { continue };
            if px[3] == 0 {
                continue;
            }
            let di = (dy as usize * dst_w as usize + dx as usize) * 4;
            if px[3] == 255 {
                dst[di..di + 4].copy_from_slice(px);
            } else {
                let a = px[3] as f32;
                blend_over(
                    &mut dst[di..di + 4],
                    [
                        px[0] as f32 * a / 255.0,
                        px[1] as f32 * a / 255.0,
                        px[2] as f32 * a / 255.0,
                        a,
                    ],
                );
            }
        }
    }
}

/// Software rasterizer for epaint meshes: scanline fill with
/// incremental barycentric weights, vertex-color interpolation and
/// font-atlas alpha sampling. Gamma-correct premultiplied "over"
/// via [`blend_over`] into straight-alpha sRGB. Only the union of
/// clip rects is cleared.
fn rasterize(
    prims: &[egui::ClippedPrimitive],
    font_tex: &[u8],
    font_w: usize,
    font_h: usize,
    rgba: &mut [u8],
) {
    // Clear only rows touched by primitives (card area, not stage).
    let mut clear_y0 = STAGE_H as i32;
    let mut clear_y1 = 0i32;
    for prim in prims {
        clear_y0 = clear_y0.min(prim.clip_rect.top().floor() as i32);
        clear_y1 = clear_y1.max(prim.clip_rect.bottom().ceil() as i32);
    }
    let y0 = clear_y0.clamp(0, STAGE_H as i32) as usize;
    let y1 = clear_y1.clamp(0, STAGE_H as i32) as usize;
    if y1 > y0 {
        rgba[y0 * STAGE_W as usize * 4..y1 * STAGE_W as usize * 4].fill(0);
    }
    for prim in prims {
        let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
            continue;
        };
        let clip = prim.clip_rect;
        for tri in mesh.indices.as_chunks::<3>().0 {
            let v = [
                &mesh.vertices[tri[0] as usize],
                &mesh.vertices[tri[1] as usize],
                &mesh.vertices[tri[2] as usize],
            ];
            let (x0, y0) = (v[0].pos.x, v[0].pos.y);
            let (x1, y1) = (v[1].pos.x, v[1].pos.y);
            let (x2, y2) = (v[2].pos.x, v[2].pos.y);
            let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
            if area.abs() < f32::EPSILON {
                continue;
            }
            let inv_area = 1.0 / area;
            // Barycentric weights as linear functions: w = a*fx + b*fy + c
            let wa = ((y1 - y2) * inv_area, (x2 - x1) * inv_area);
            let wb = ((y2 - y0) * inv_area, (x0 - x2) * inv_area);
            // Rows whose center lies in [clip.top, clip.bottom).
            let min_y = y0.min(y1).min(y2).floor().max((clip.top() - 0.5).ceil()).max(0.0) as i32;
            let max_y = y0.max(y1).max(y2).ceil().min((clip.bottom() - 0.5).ceil())
                .min(STAGE_H as f32) as i32;
            let solid = v[0].color == v[1].color && v[1].color == v[2].color
                && v.iter().all(|vert| vert.uv.x == 0.0 && vert.uv.y == 0.0);
            for py in min_y..max_y {
                let fy = py as f32 + 0.5;
                // X span of triangle at this row via edge intersections.
                let mut xs = [f32::MAX, f32::MIN];
                for (ax, ay, bx, by) in [(x0, y0, x1, y1), (x1, y1, x2, y2), (x2, y2, x0, y0)] {
                    if (ay <= fy && by > fy) || (by <= fy && ay > fy) {
                        let x = ax + (fy - ay) / (by - ay) * (bx - ax);
                        xs[0] = xs[0].min(x);
                        xs[1] = xs[1].max(x);
                    }
                }
                if xs[0] > xs[1] {
                    continue;
                }
                // Half-open pixel-center coverage, identical for the
                // solid and interpolated paths: a pixel is covered
                // iff its center lies in [xs[0], xs[1]) on this row
                // (row selection above is likewise [top, bottom) at
                // the center). A center exactly on a shared diagonal
                // is the right edge of one triangle (excluded) and
                // the left edge of its neighbour (included), so
                // translucent quads blend once, never twice (Dot
                // PR#3 seam finding).
                let min_x = ((xs[0] - 0.5).ceil().max((clip.left() - 0.5).ceil()).max(0.0)) as i32;
                let max_x = ((xs[1] - 0.5).ceil().min((clip.right() - 0.5).ceil()))
                    .min(STAGE_W as f32) as i32;
                let row = (py as u32 * STAGE_W) as usize * 4;
                if solid {
                    let c = v[0].color;
                    let src = [c.r() as f32, c.g() as f32, c.b() as f32, c.a() as f32];
                    for px in min_x..max_x {
                        let idx = row + px as usize * 4;
                        blend_over(&mut rgba[idx..idx + 4], src);
                    }
                    continue;
                }
                for px in min_x..max_x {
                    let fx = px as f32 + 0.5;
                    let w0 = wa.0 * (fx - x0) + wa.1 * (fy - y0) + 1.0;
                    let w1 = wb.0 * (fx - x1) + wb.1 * (fy - y1) + 1.0;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                        continue;
                    }
                    let mut col = [0f32; 4];
                    for (i, vert) in v.iter().enumerate() {
                        let w = [w0, w1, w2][i];
                        let c = vert.color;
                        col[0] += w * c.r() as f32;
                        col[1] += w * c.g() as f32;
                        col[2] += w * c.b() as f32;
                        col[3] += w * c.a() as f32;
                    }
                    let uv_u = w0 * v[0].uv.x + w1 * v[1].uv.x + w2 * v[2].uv.x;
                    let uv_v = w0 * v[0].uv.y + w1 * v[1].uv.y + w2 * v[2].uv.y;
                    if font_w > 0 && (uv_u > 0.0 || uv_v > 0.0) {
                        let tx = ((uv_u * font_w as f32) as usize).min(font_w - 1);
                        let ty = ((uv_v * font_h as f32) as usize).min(font_h - 1);
                        let a = font_tex[ty * font_w + tx] as f32 / 255.0;
                        col[0] *= a;
                        col[1] *= a;
                        col[2] *= a;
                        col[3] *= a;
                    }
                    let idx = row + px as usize * 4;
                    blend_over(&mut rgba[idx..idx + 4], col);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_over_is_gamma_correct() {
        // 50% white (premultiplied 128) over opaque black:
        // linear 0.502 -> sRGB 188, NOT the sRGB-space 128.
        let mut dst = [0, 0, 0, 255];
        blend_over(&mut dst, [128.0, 128.0, 128.0, 128.0]);
        assert_eq!(dst, [188, 188, 188, 255]);
        // 50% black over opaque white: linear 127/255 -> sRGB 187
        // (alpha byte 128/255 is slightly over half).
        let mut dst = [255, 255, 255, 255];
        blend_over(&mut dst, [0.0, 0.0, 0.0, 128.0]);
        assert_eq!(dst, [187, 187, 187, 255]);
        // Font-coverage case: white vertex, coverage 0.5 already
        // multiplied into premultiplied color, over dark card.
        let mut dst = [17, 24, 39, 255];
        blend_over(&mut dst, [127.5, 127.5, 127.5, 127.5]);
        assert!(dst[0] > 150, "gamma-correct fringe, got {dst:?}");
    }

    #[test]
    fn blend_over_transparent_stays_straight_alpha() {
        // Regression: premultiplied values must not be written into
        // the straight-alpha framebuffer (host premultiplies again).
        let mut dst = [0, 0, 0, 0];
        blend_over(&mut dst, [64.0, 32.0, 16.0, 128.0]);
        assert_eq!(dst, [128, 64, 32, 128]);
        // Opaque src replaces; zero-alpha src is a no-op.
        let mut dst = [1, 2, 3, 4];
        blend_over(&mut dst, [10.0, 20.0, 30.0, 255.0]);
        assert_eq!(dst, [10, 20, 30, 255]);
        blend_over(&mut dst, [200.0, 200.0, 200.0, 0.0]);
        assert_eq!(dst, [10, 20, 30, 255]);
    }

    #[test]
    fn idle_freeze_skips_frames_until_dirty() {
        let mut shell = Shell::new();
        let mut rgba = vec![0u8; (STAGE_W * STAGE_H * 4) as usize];
        shell.set_expanded(true);
        for _ in 0..180 {
            shell.render_if_needed(1.0 / 60.0, &mut rgba);
        }
        assert!(!shell.needs_frame(), "settled shell must freeze");
        let snapshot = rgba.clone();
        assert!(!shell.render_if_needed(1.0 / 60.0, &mut rgba));
        assert_eq!(rgba, snapshot, "skipped frame must not touch buffer");
        // Clock change wakes it; then it freezes again.
        shell.clock = "12:01".to_owned();
        assert!(shell.render_if_needed(1.0 / 60.0, &mut rgba));
        for _ in 0..10 {
            shell.render_if_needed(1.0 / 60.0, &mut rgba);
        }
        assert!(!shell.needs_frame());
        // Explicit dirty (mascot frame / media) wakes it.
        shell.mark_dirty();
        assert!(shell.render_if_needed(1.0 / 60.0, &mut rgba));
    }

    #[test]
    fn blit_1to1_copies_blends_and_clips() {
        // 2x2 art onto opaque black 4x4 at (1,1): opaque copy,
        // transparent skip, 50% white gamma-blends to 188.
        let mut dst = vec![0u8; 4 * 4 * 4];
        for px in dst.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let art: Vec<u8> = [
            [255, 0, 0, 255],
            [0, 255, 0, 0],
            [255, 255, 255, 128],
            [0, 0, 255, 255],
        ]
        .concat();
        blit_rgba_1to1(&mut dst, 4, 1, 1, &art, 2, 2);
        let at = |dst: &[u8], x: usize, y: usize| dst[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].to_vec();
        assert_eq!(at(&dst, 1, 1), vec![255, 0, 0, 255]);
        assert_eq!(at(&dst, 2, 1), vec![0, 0, 0, 255], "transparent skipped");
        assert_eq!(at(&dst, 1, 2), vec![188, 188, 188, 255]);
        assert_eq!(at(&dst, 2, 2), vec![0, 0, 255, 255]);
        assert_eq!(at(&dst, 0, 0), vec![0, 0, 0, 255], "outside untouched");
        // Negative origin clips instead of panicking/wrapping.
        blit_rgba_1to1(&mut dst, 4, -1, -1, &art, 2, 2);
        assert_eq!(at(&dst, 0, 0), vec![0, 0, 255, 255]);
    }

    #[test]
    fn translucent_quad_shared_diagonal_blends_once() {
        // Dot PR#3: two triangles sharing a diagonal through pixel
        // centers must not double-blend the seam. Quad corners on
        // pixel centers (10.5..30.5) put the diagonal exactly
        // through centers; interior alpha must be uniform in both
        // the solid and interpolated (gradient) paths.
        use egui::epaint::{Mesh, Primitive, Vertex};
        for gradient in [false, true] {
            let c = |r: u8| Color32::from_rgba_unmultiplied(r, 255, 255, 128);
            let verts = [
                (10.5, 10.5, c(255)),
                (30.5, 10.5, c(if gradient { 0 } else { 255 })),
                (30.5, 30.5, c(255)),
                (10.5, 30.5, c(if gradient { 0 } else { 255 })),
            ];
            let mesh = Mesh {
                vertices: verts
                    .iter()
                    .map(|&(x, y, color)| Vertex { pos: Pos2::new(x, y), uv: Pos2::ZERO, color })
                    .collect(),
                indices: vec![0, 1, 2, 0, 2, 3],
                ..Default::default()
            };
            let prims = vec![egui::ClippedPrimitive {
                clip_rect: Rect::from_min_max(Pos2::ZERO, Pos2::new(100.0, 100.0)),
                primitive: Primitive::Mesh(mesh),
            }];
            let mut rgba = vec![0u8; (STAGE_W * STAGE_H * 4) as usize];
            rasterize(&prims, &[], 0, 0, &mut rgba);
            for py in 12..29u32 {
                for px in 12..29u32 {
                    let a = rgba[((py * STAGE_W + px) * 4 + 3) as usize];
                    assert_eq!(a, 128, "gradient={gradient} seam/double-blend at {px},{py}");
                }
            }
        }
    }

    #[test]
    fn morph_settles_and_renders() {
        let mut shell = Shell::new();
        let mut rgba = vec![0u8; (STAGE_W * STAGE_H * 4) as usize];
        shell.set_expanded(true);
        for _ in 0..120 {
            shell.render(1.0 / 60.0, &mut rgba);
        }
        assert!(!shell.animating());
        let r = shell.card_rect();
        assert!((r.width() - CARD.0).abs() < 1.0);
        // Card center pixel is opaque dark.
        let idx = ((100 * STAGE_W + STAGE_W / 2) * 4) as usize;
        assert_eq!(rgba[idx + 3], 255);
        shell.set_expanded(false);
        for _ in 0..120 {
            shell.render(1.0 / 60.0, &mut rgba);
        }
        assert!(!shell.animating());
        assert!((shell.card_rect().width() - PILL.0).abs() < 1.0);
    }
}

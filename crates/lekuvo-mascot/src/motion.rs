//! Procedural squash-and-stretch for the mascot (Neon spec B2).
//!
//! The baked sprite loops are 8 discrete frames per mood; on their own
//! they read choppy next to the pill↔card morph. This module adds a
//! cheap spring-driven scale/translate impulse on top of the sprite
//! blit: expand/collapse/mood-change/beat events kick the mascot into
//! a volume-preserving squash that springs back to identity.
//!
//! Pure math, no I/O: the host feeds `dt` and impulses, gets a
//! [`MascotTransform`], and applies it to the composite destination
//! rect (the mascot is blitted, not a DOM node — verified in
//! lekuvo-app's render block), anchored at bottom-center so the
//! chameleon squashes against his perch instead of floating.
//!
//! Idle cost is zero: with no active impulse the transform is identity
//! plus an optional ±1px breathing bob the host only samples on frames
//! it was already rendering.

/// Events that kick a squash-stretch impulse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotImpulse {
    /// Card expanding: stretch tall, lift slightly.
    OnExpand,
    /// Card collapsing: squash wide, settle down.
    OnCollapse,
    /// Resolved mood changed: small wide squash + hop.
    OnMoodChange,
    /// Music beat pulse: subtle wide squash.
    OnBeat,
}

impl MascotImpulse {
    /// Peak (scale_x, scale_y, translate_y px) the impulse starts at;
    /// the spring then decays it back to identity (1, 1, 0).
    /// Peaks preserve area: |sx*sy - 1| <= 0.01 for every impulse.
    fn peak(self) -> (f32, f32, f32) {
        match self {
            MascotImpulse::OnExpand => (0.88, 1.14, -3.0),
            MascotImpulse::OnCollapse => (1.12, 0.89, 2.0),
            MascotImpulse::OnMoodChange => (1.08, 0.93, -1.5),
            MascotImpulse::OnBeat => (1.04, 0.97, -1.0),
        }
    }
}

/// One frame's mascot transform: scale about bottom-center plus a
/// vertical offset in px (negative = up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MascotTransform {
    pub scale_x: f32,
    pub scale_y: f32,
    pub translate_y: f32,
}

impl MascotTransform {
    pub const IDENTITY: Self = Self {
        scale_x: 1.0,
        scale_y: 1.0,
        translate_y: 0.0,
    };

    /// Applies the transform to a destination rect `(x, y, w, h)`,
    /// anchored at bottom-center (transform-origin 50% 85% would sit
    /// slightly above the base; bottom-center keeps the perch contact
    /// exact for a blit). Returns signed coords: a squash can push x
    /// left of the slot, and the caller clips to the frame.
    pub fn apply_to_rect(self, rect: (i32, i32, u32, u32)) -> (i32, i32, u32, u32) {
        let (x, y, w, h) = rect;
        let new_w = (w as f32 * self.scale_x).round().max(1.0) as u32;
        let new_h = (h as f32 * self.scale_y).round().max(1.0) as u32;
        let cx = x + w as i32 / 2;
        let new_x = cx - new_w as i32 / 2;
        let new_y = y + h as i32 - new_h as i32 + self.translate_y.round() as i32;
        (new_x, new_y, new_w, new_h)
    }
}

/// Spring constants. Neon spec proposed k=260, d=18 (~220ms settle),
/// but simulating that spring shows |scale_x - 1| stays >= 0.005 until
/// ~335ms — it fails the spec's own settle test (<=300ms). k=360,
/// d=26 (zeta ~0.69) settles by ~264ms with a visible overshoot, so
/// that is what ships; deviation recorded in the task record.
const STIFFNESS: f32 = 360.0;
const DAMPING: f32 = 26.0;
/// Frame dt clamp: a long stall must not explode the integrator.
const MAX_DT_MS: f32 = 50.0;
/// Integrator substep cap for accuracy at large dt.
const MAX_SUBSTEP_MS: f32 = 4.0;
/// Below these, the impulse is done and snaps to identity.
const SETTLE_POS: f32 = 0.002;
const SETTLE_VEL: f32 = 0.05;

/// Squash-stretch spring state. One scalar spring per channel
/// (offset_x, offset_y, translate_y), all sharing k/d so the shape
/// decays proportionally and area stays preserved through the motion.
#[derive(Debug, Clone)]
pub struct MascotMotion {
    pos: [f32; 3],
    vel: [f32; 3],
    active: bool,
    /// Seconds accumulated while idle, for the breathing bob.
    idle_secs: f32,
}

impl Default for MascotMotion {
    fn default() -> Self {
        Self::new()
    }
}

impl MascotMotion {
    pub fn new() -> Self {
        Self {
            pos: [0.0; 3],
            vel: [0.0; 3],
            active: false,
            idle_secs: 0.0,
        }
    }

    /// Whether an impulse is still settling. The host keeps rendering
    /// while this is true (the sprite rect changes every frame even
    /// when the document is static).
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Advances the motion by `dt_ms`, optionally kicking a new
    /// impulse first (a fresh impulse replaces the current offset but
    /// keeps velocity, so mid-settle retriggers stay continuous).
    /// Returns the transform to apply this frame.
    pub fn update(&mut self, dt_ms: f32, impulse: Option<MascotImpulse>) -> MascotTransform {
        if let Some(impulse) = impulse {
            let (sx, sy, ty) = impulse.peak();
            self.pos = [sx - 1.0, sy - 1.0, ty];
            self.active = true;
            self.idle_secs = 0.0;
        }
        let dt_ms = if dt_ms.is_finite() {
            dt_ms.clamp(0.0, MAX_DT_MS)
        } else {
            0.0
        };
        if self.active {
            self.integrate(dt_ms / 1000.0);
            if self.pos.iter().all(|p| p.abs() < SETTLE_POS)
                && self.vel.iter().all(|v| v.abs() < SETTLE_VEL)
            {
                self.pos = [0.0; 3];
                self.vel = [0.0; 3];
                self.active = false;
            }
            return MascotTransform {
                scale_x: 1.0 + self.pos[0],
                scale_y: 1.0 + self.pos[1],
                translate_y: self.pos[2],
            };
        }
        // Idle breathing bob: sin(t * 2.2) * 1px, sampled only on
        // frames the host renders anyway (zero idle wakeups).
        self.idle_secs += dt_ms / 1000.0;
        MascotTransform {
            translate_y: (self.idle_secs * 2.2).sin(),
            ..MascotTransform::IDENTITY
        }
    }

    /// Semi-implicit Euler with substeps; stable and deterministic
    /// for the clamped dt range.
    fn integrate(&mut self, dt_secs: f32) {
        let mut remaining_ms = dt_secs * 1000.0;
        while remaining_ms > 0.0 {
            let step_ms = remaining_ms.min(MAX_SUBSTEP_MS);
            let dt = step_ms / 1000.0;
            for i in 0..3 {
                let accel = -STIFFNESS * self.pos[i] - DAMPING * self.vel[i];
                self.vel[i] += accel * dt;
                self.pos[i] += self.vel[i] * dt;
            }
            remaining_ms -= step_ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMPULSES: [MascotImpulse; 4] = [
        MascotImpulse::OnExpand,
        MascotImpulse::OnCollapse,
        MascotImpulse::OnMoodChange,
        MascotImpulse::OnBeat,
    ];

    #[test]
    fn peaks_preserve_area() {
        for impulse in IMPULSES {
            let mut motion = MascotMotion::new();
            let t = motion.update(0.0, Some(impulse));
            assert!(
                (t.scale_x * t.scale_y - 1.0).abs() < 0.03,
                "{impulse:?} peak area {}",
                t.scale_x * t.scale_y
            );
        }
    }

    #[test]
    fn area_preserved_through_settle() {
        for impulse in IMPULSES {
            let mut motion = MascotMotion::new();
            motion.update(0.0, Some(impulse));
            for _ in 0..30 {
                let t = motion.update(16.667, None);
                assert!(
                    (t.scale_x * t.scale_y - 1.0).abs() < 0.03,
                    "{impulse:?} mid-settle area {}",
                    t.scale_x * t.scale_y
                );
            }
        }
    }

    #[test]
    fn settles_within_300ms() {
        for impulse in IMPULSES {
            let mut motion = MascotMotion::new();
            motion.update(0.0, Some(impulse));
            let mut elapsed = 0.0;
            let mut settled_at = None;
            while elapsed < 600.0 {
                let t = motion.update(16.667, None);
                elapsed += 16.667;
                if (t.scale_x - 1.0).abs() < 0.005 && settled_at.is_none() {
                    // Must stay settled, not just cross zero mid-swing:
                    // check the remaining tail too.
                    let mut tail_ok = true;
                    let mut probe = motion.clone();
                    for _ in 0..10 {
                        let tt = probe.update(16.667, None);
                        if (tt.scale_x - 1.0).abs() >= 0.005 {
                            tail_ok = false;
                        }
                    }
                    if tail_ok {
                        settled_at = Some(elapsed);
                        break;
                    }
                }
            }
            let settled = settled_at.expect("must settle");
            assert!(settled <= 300.0, "{impulse:?} settled at {settled}ms");
        }
    }

    #[test]
    fn dt_zero_and_huge_dt_are_safe() {
        let mut motion = MascotMotion::new();
        let t = motion.update(0.0, Some(MascotImpulse::OnExpand));
        assert!(t.scale_x.is_finite() && t.scale_y.is_finite() && t.translate_y.is_finite());
        for dt in [0.0, 500.0, 10_000.0, f32::NAN] {
            let t = motion.update(dt, None);
            assert!(
                t.scale_x.is_finite() && t.scale_y.is_finite() && t.translate_y.is_finite(),
                "dt {dt} produced {t:?}"
            );
            assert!(t.scale_x > 0.5 && t.scale_x < 1.5, "dt {dt} scale {t:?}");
        }
    }

    #[test]
    fn idle_bob_is_bounded_and_inactive() {
        let mut motion = MascotMotion::new();
        for _ in 0..120 {
            let t = motion.update(16.667, None);
            assert_eq!(t.scale_x, 1.0);
            assert_eq!(t.scale_y, 1.0);
            assert!(t.translate_y.abs() <= 1.0);
            assert!(!motion.is_active());
        }
    }

    #[test]
    fn rect_application_anchors_bottom_center() {
        let t = MascotTransform {
            scale_x: 0.88,
            scale_y: 1.14,
            translate_y: -3.0,
        };
        let (x, y, w, h) = t.apply_to_rect((100, 100, 44, 44));
        assert_eq!(w, 39); // 44 * 0.88 = 38.72
        assert_eq!(h, 50); // 44 * 1.14 = 50.16
        assert_eq!(x + w as i32 / 2, 100 + 22); // center preserved
        assert_eq!(y + h as i32, 100 + 44 - 3); // bottom + translate
        let identity = MascotTransform::IDENTITY.apply_to_rect((10, 20, 44, 44));
        assert_eq!(identity, (10, 20, 44, 44));
    }
}

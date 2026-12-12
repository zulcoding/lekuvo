//! Animation-adjacent geometry helpers (settled card, damage union).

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

/// removes hidden subtrees — velqu-view worklist item 11).
pub(crate) fn card_settled_open(facts: &velqu_view::LayoutFacts) -> bool {
    facts
        .nodes
        .iter()
        .find(|fact| fact.fixture_id == "card")
        .is_some_and(|card| card.height >= CARD_FULL_H - 12.0)
}

/// Click-through rectangles for each visibility mode, from live layout
/// facts (hidden `vx-show` elements leave no facts, so tucked mode uses
/// The present region for one frame: the renderer's damage window unioned
/// with both frames' mascot sprite rects (sprites live outside the
/// renderer's diff). `None` = present the whole surface. When the union
/// covers most of the window the sub-rect is not worth its branching.
pub(crate) fn damage_rect_union(
    damage: Option<(u16, u16, u16, u16)>,
    sprite_rects: &[Rectangle],
    previous_sprite_rects: &[Rectangle],
) -> Option<(i16, i16, u16, u16)> {
    let (x, y, w, h) = damage?;
    // Bounding union in i32 (mixed i16/u16 rect fields, window-clamped).
    let (mut x0, mut y0) = (i32::from(x), i32::from(y));
    let (mut x1, mut y1) = (x0 + i32::from(w), y0 + i32::from(h));
    for rect in sprite_rects.iter().chain(previous_sprite_rects.iter()) {
        let (rx, ry) = (i32::from(rect.x), i32::from(rect.y));
        x0 = x0.min(rx);
        y0 = y0.min(ry);
        x1 = x1.max(rx + i32::from(rect.width));
        y1 = y1.max(ry + i32::from(rect.height));
    }
    let (ux0, uy0) = (x0.clamp(0, i32::from(WIN_W)) as i16, y0.clamp(0, i32::from(WIN_H)) as i16);
    let uw = (x1 - x0).clamp(0, i32::from(WIN_W)) as u16;
    let uh = (y1 - y0).clamp(0, i32::from(WIN_H)) as u16;
    let area = u32::from(uw) * u32::from(uh);
    let total = u32::from(WIN_W) * u32::from(WIN_H);
    if area * 5 >= total * 4 {
        // 80% of the surface or more: the full put is cheaper than the
        // per-row bookkeeping.
        None
    } else {
        Some((ux0, uy0, uw, uh))
    }
}

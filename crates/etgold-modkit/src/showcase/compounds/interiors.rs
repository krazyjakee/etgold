//! Data-driven interior furnishing for enterable `.glb` buildings.
//!
//! Interiors are furnished from the building models' own `col_*` hulls: floors (`col_*floor*`)
//! become rooms, full-height hulls become walls, gaps in the walls at floor level become doors
//! that stay clear, and stair hulls keep a landing free. That works for any enterable `.glb`
//! building, so re-authored buildings stay furnished without layout tables.
//!
//! On top of the furniture every room gets non-solid dressing on its walls, ceiling, tabletops
//! and floor (pictures, clocks, maps, lamps, rugs, debris), and each building plot picks a story
//! (family home, billet, company HQ, aid post) that decides the military layer. Solid additions
//! only ever go against a wall through `RoomFiller::against_wall`, so the walkable floor, the
//! doorways, the window bays and the stairs stay exactly as clear as before
//! (`maps/ironvalley/props/INTERIOR_DRESSING.md`).

mod filler;
mod hull_analyze;
mod recipes;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use etgold_bsp::EgwInstance;
use glam::Vec2;

use self::filler::{Fit, Placed, Story, rot};
use self::hull_analyze::{Room, analyze};
use self::recipes::furnish_room;
use super::super::props::PropKind;
use super::super::terrain::{Plot, Terrain};
use super::decor::Decor;
use crate::noise::SplitMix64;

fn instance(model_path: String, p: Vec2, z: f32, yaw_deg: f32) -> EgwInstance {
    let r1 = |v: f32| (v * 10.0).round() / 10.0;
    EgwInstance {
        model_path,
        origin: [r1(p.x), r1(p.y), r1(z)],
        angles_deg: [0.0, r1(yaw_deg.rem_euclid(360.0)), 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    }
}

/// Furnish every enterable building plot from its model's `col_*` hulls.
pub(in crate::showcase) fn furnish_interiors(
    t: &Terrain,
    prop_glbs: &[(String, Vec<u8>)],
    avail: &BTreeSet<Decor>,
) -> Vec<EgwInstance> {
    let mut rooms_by_kind: BTreeMap<PropKind, Vec<Room>> = BTreeMap::new();
    let mut out = Vec::new();
    for (pi, plot) in t.plots.iter().enumerate() {
        if !plot.kind.is_building() {
            continue;
        }
        let rooms = rooms_by_kind.entry(plot.kind).or_insert_with(|| {
            let path = plot.kind.path();
            prop_glbs
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| analyze(bytes))
                .unwrap_or_default()
        });
        let mut rng =
            SplitMix64::new(0x00f0_7a1e ^ (pi as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let story = Story::pick(plot, &mut rng);
        // One upper room of a billeted house becomes a sniper's nest.
        let mut sniper = story == Story::Billet && rng.next_f32() < 0.6;
        for room in rooms.iter() {
            let this_sniper = sniper && room.upper;
            sniper &= !this_sniper;
            let placed = furnish_room(plot, room, story, this_sniper, avail, &mut rng);
            tracing::debug!(
                kind = ?plot.kind,
                ?story,
                upper = room.upper,
                windows = room.openings.iter().filter(|o| o.window).count(),
                ceilings = room.ceilings.len(),
                doors = room.doors.len(),
                items = ?placed.iter().map(|p| p.fit.label()).collect::<Vec<_>>(),
                "furnished room"
            );
            out.extend(placed.iter().map(|p| world_instance(plot, p)));
        }
    }
    tracing::info!(pieces = out.len(), "ironvalley furnished interiors");
    out
}

fn world_instance(plot: &Plot, placed: &Placed) -> EgwInstance {
    let p = plot.center + rot(placed.p, plot.yaw_deg);
    let yaw = plot.yaw_deg + placed.yaw_deg;
    let z = plot.z + placed.z;
    match placed.fit {
        Fit::Gen(g) => instance(g.path(), p, z, yaw),
        Fit::Decor(d) => instance(d.path(), p, z, yaw),
        Fit::Stock(m) => instance(m.path.to_owned(), p, z + m.ground_offset, yaw),
        Fit::Prop(k) => {
            let mut inst = instance(k.path(), p, z, yaw);
            if let Some(lod1) = k.lod1_path() {
                inst.lod_models = vec![
                    etgold_bsp::EgwLodEntry {
                        max_distance: 1_800.0,
                        model_path: k.path(),
                    },
                    etgold_bsp::EgwLodEntry {
                        max_distance: 40_000.0,
                        model_path: lod1,
                    },
                ];
            }
            inst
        }
    }
}

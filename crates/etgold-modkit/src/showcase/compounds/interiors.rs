//! Data-driven interior furnishing for enterable `.glb` buildings.
//!
//! Interiors are furnished from the building models' own `col_*` hulls: floors (`col_*floor*`)
//! become rooms, full-height hulls become walls, gaps in the walls at floor level become doors
//! that stay clear, and stair hulls keep a landing free. That works for any enterable `.glb`
//! building, so re-authored buildings stay furnished without layout tables.

use std::collections::BTreeMap;

use etgold_bsp::EgwInstance;
use glam::{Vec2, Vec3};

use super::super::props::PropKind;
use super::super::stock::{self, StockModel};
use super::super::terrain::{Plot, Terrain};
use super::furniture::Gen;
use crate::noise::SplitMix64;
use crate::prop_collision::collision_hulls_from_glb;

#[derive(Debug, Clone, Copy)]
struct Rect {
    lo: Vec2,
    hi: Vec2,
}

impl Rect {
    fn contains(&self, p: Vec2) -> bool {
        p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y
    }

    fn overlaps(&self, o: &Self, margin: f32) -> bool {
        self.lo.x < o.hi.x + margin
            && o.lo.x < self.hi.x + margin
            && self.lo.y < o.hi.y + margin
            && o.lo.y < self.hi.y + margin
    }

    fn size(&self) -> Vec2 {
        self.hi - self.lo
    }
}

/// Model-space hull box (XY rect + Z range) with its role.
#[derive(Debug, Clone)]
struct HullBox {
    rect: Rect,
    z0: f32,
    z1: f32,
    stairs: bool,
}

/// One walkable floor of a building model.
#[derive(Debug, Clone)]
struct Room {
    /// Free interior (floor rect shrunk to the inner wall faces).
    inner: Rect,
    z: f32,
    /// Hulls intruding into the furniture band above this floor.
    blockers: Vec<Rect>,
    /// Stair hulls (kept clear with a wide margin).
    stairs: Vec<Rect>,
    /// Points just outside the inner rect where the wall is open at floor level.
    doors: Vec<Vec2>,
    /// Full-height wall hulls inside the room (partitions) that furniture can back onto.
    walls: Vec<Rect>,
    upper: bool,
}

fn analyze(bytes: &[u8]) -> Vec<Room> {
    let Ok(hulls) = collision_hulls_from_glb(bytes) else {
        return Vec::new();
    };
    let boxes: Vec<(String, HullBox)> = hulls
        .iter()
        .filter(|h| !h.vertices.is_empty())
        .map(|h| {
            let lo = h.vertices.iter().copied().fold(Vec3::INFINITY, Vec3::min);
            let hi = h
                .vertices
                .iter()
                .copied()
                .fold(Vec3::NEG_INFINITY, Vec3::max);
            let name = h.name.to_ascii_lowercase();
            (
                name.clone(),
                HullBox {
                    rect: Rect {
                        lo: lo.truncate(),
                        hi: hi.truncate(),
                    },
                    z0: lo.z,
                    z1: hi.z,
                    stairs: name.contains("stair") || name.contains("ladder"),
                },
            )
        })
        .collect();
    let floors: Vec<&HullBox> = boxes
        .iter()
        .filter(|(n, b)| {
            n.contains("floor") && b.rect.size().x >= 120.0 && b.rect.size().y >= 120.0
        })
        .map(|(_, b)| b)
        .collect();
    let ground_z = floors.iter().map(|f| f.z1).fold(f32::INFINITY, f32::min);
    let mut rooms = Vec::new();
    for floor in &floors {
        let z = floor.z1;
        let band = |b: &HullBox| b.z0 < z + 72.0 && b.z1 > z + 4.0;
        let wall_at = |q: Vec2| {
            boxes.iter().any(|(_, b)| {
                !b.stairs && b.z0 <= z + 8.0 && b.z1 >= z + 64.0 && b.rect.contains(q)
            })
        };
        // Shrink each side of the floor rect to the inner wall face.
        let mut inner = floor.rect;
        for _ in 0..40 {
            let (lo, hi) = (inner.lo, inner.hi);
            let any_wall = |a: Vec2, b: Vec2| {
                [0.25f32, 0.5, 0.75]
                    .iter()
                    .any(|&f| wall_at(a + (b - a) * f))
            };
            let mut moved = false;
            if any_wall(Vec2::new(lo.x + 2.0, lo.y), Vec2::new(lo.x + 2.0, hi.y)) {
                inner.lo.x += 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(hi.x - 2.0, lo.y), Vec2::new(hi.x - 2.0, hi.y)) {
                inner.hi.x -= 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(lo.x, lo.y + 2.0), Vec2::new(hi.x, lo.y + 2.0)) {
                inner.lo.y += 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(lo.x, hi.y - 2.0), Vec2::new(hi.x, hi.y - 2.0)) {
                inner.hi.y -= 4.0;
                moved = true;
            }
            if !moved || inner.size().x < 64.0 || inner.size().y < 64.0 {
                break;
            }
        }
        if inner.size().x < 96.0 || inner.size().y < 96.0 {
            continue;
        }
        let blockers: Vec<Rect> = boxes
            .iter()
            .filter(|(_, b)| band(b) && !b.stairs && b.rect.overlaps(&inner, -2.0))
            .map(|(_, b)| b.rect)
            .collect();
        let stairs: Vec<Rect> = boxes
            .iter()
            .filter(|(_, b)| b.stairs && b.z1 > z - 24.0 && b.z0 < z + 72.0)
            .map(|(_, b)| b.rect)
            .collect();
        let mut doors = Vec::new();
        let (lo, hi) = (inner.lo - Vec2::splat(10.0), inner.hi + Vec2::splat(10.0));
        let mut push_edge = |a: Vec2, b: Vec2| {
            let n = ((b - a).length() / 12.0).ceil().max(1.0) as usize;
            for k in 0..=n {
                let q = a + (b - a) * (k as f32 / n as f32);
                if !wall_at(q) {
                    doors.push(q);
                }
            }
        };
        push_edge(Vec2::new(lo.x, lo.y), Vec2::new(hi.x, lo.y));
        push_edge(Vec2::new(hi.x, lo.y), Vec2::new(hi.x, hi.y));
        push_edge(Vec2::new(hi.x, hi.y), Vec2::new(lo.x, hi.y));
        push_edge(Vec2::new(lo.x, hi.y), Vec2::new(lo.x, lo.y));
        rooms.push(Room {
            inner,
            z,
            blockers,
            stairs,
            doors,
            walls: boxes
                .iter()
                .filter(|(_, b)| {
                    !b.stairs
                        && b.z0 <= z + 8.0
                        && b.z1 >= z + 64.0
                        && b.rect.overlaps(&inner, -8.0)
                })
                .map(|(_, b)| b.rect)
                .collect(),
            upper: z > ground_z + 48.0,
        });
    }
    rooms
}

/// Something placed inside a building (model space).
#[derive(Debug, Clone, Copy)]
enum Fit {
    Gen(Gen),
    Stock(StockModel),
    Prop(PropKind),
}

impl Fit {
    fn half(self) -> Vec2 {
        match self {
            Self::Gen(g) => g.half(),
            Self::Prop(k) => k.half_footprint(),
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(lo[0].abs().max(hi[0].abs()), lo[1].abs().max(hi[1].abs()))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Placed {
    fit: Fit,
    p: Vec2,
    z: f32,
    yaw_deg: f32,
}

struct RoomFiller<'a> {
    room: &'a Room,
    /// Already-furnished or keep-clear rects (barn drive lane, mill door lane, ...).
    taken: Vec<Rect>,
    out: Vec<Placed>,
}

fn rot(v: Vec2, yaw_deg: f32) -> Vec2 {
    Vec2::from_angle(yaw_deg.to_radians()).rotate(v)
}

/// Axis-aligned bounds of a footprint `half` rotated by a multiple of 90 degrees.
fn aabb(p: Vec2, half: Vec2, yaw_deg: f32) -> Rect {
    let h = if ((yaw_deg / 90.0).round() as i32).rem_euclid(2) == 1 {
        Vec2::new(half.y, half.x)
    } else {
        half
    };
    Rect {
        lo: p - h,
        hi: p + h,
    }
}

impl RoomFiller<'_> {
    fn free(&self, r: &Rect, door_clear: f32) -> bool {
        let room = self.room;
        let shrunk = Rect {
            lo: room.inner.lo + Vec2::splat(2.0),
            hi: room.inner.hi - Vec2::splat(2.0),
        };
        if r.lo.x < shrunk.lo.x
            || r.lo.y < shrunk.lo.y
            || r.hi.x > shrunk.hi.x
            || r.hi.y > shrunk.hi.y
        {
            return false;
        }
        if room.blockers.iter().any(|b| b.overlaps(r, 4.0))
            || room.stairs.iter().any(|s| s.overlaps(r, 72.0))
            || self.taken.iter().any(|t| t.overlaps(r, 18.0))
        {
            return false;
        }
        let grown = Rect {
            lo: r.lo - Vec2::splat(door_clear),
            hi: r.hi + Vec2::splat(door_clear),
        };
        !room.doors.iter().any(|&d| grown.contains(d))
    }

    fn put(&mut self, fit: Fit, p: Vec2, yaw_deg: f32, r: Rect) {
        self.taken.push(r);
        self.out.push(Placed {
            fit,
            p,
            z: self.room.z,
            yaw_deg,
        });
    }

    /// Place `fit` with its back against a wall (scanning all four sides from `start`).
    fn against_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
        let half = fit.half();
        let inner = self.room.inner;
        // Faces `(start, along, length, inward normal)`: the room perimeter plus every side of
        // the partition walls standing inside it.
        let mut faces: Vec<(Vec2, Vec2, f32, Vec2)> = vec![
            (inner.lo, Vec2::X, inner.size().x, Vec2::Y),
            (
                Vec2::new(inner.hi.x, inner.lo.y),
                Vec2::Y,
                inner.size().y,
                Vec2::NEG_X,
            ),
            (
                Vec2::new(inner.lo.x, inner.hi.y),
                Vec2::X,
                inner.size().x,
                Vec2::NEG_Y,
            ),
            (inner.lo, Vec2::Y, inner.size().y, Vec2::X),
        ];
        for w in &self.room.walls {
            let (lo, hi) = (w.lo.max(inner.lo), w.hi.min(inner.hi));
            if hi.x - lo.x < 1.0 && hi.y - lo.y < 1.0 {
                continue;
            }
            faces.push((Vec2::new(lo.x, w.lo.y), Vec2::X, hi.x - lo.x, Vec2::NEG_Y));
            faces.push((Vec2::new(lo.x, w.hi.y), Vec2::X, hi.x - lo.x, Vec2::Y));
            faces.push((Vec2::new(w.lo.x, lo.y), Vec2::Y, hi.y - lo.y, Vec2::NEG_X));
            faces.push((Vec2::new(w.hi.x, lo.y), Vec2::Y, hi.y - lo.y, Vec2::X));
        }
        let first = (rng.next_u64() % faces.len() as u64) as usize;
        for k in 0..faces.len() {
            let (base, along, len, inward) = faces[(first + k) % faces.len()];
            // Front (local -Y) faces `inward`.
            let yaw = inward.x.atan2(-inward.y).to_degrees();
            let steps = ((len - 2.0 * half.x - 16.0) / 24.0).floor();
            if steps < 0.0 {
                continue;
            }
            let n = steps as i32 + 1;
            let off = (rng.next_u64() % n as u64) as i32;
            for j in 0..n {
                let t = 8.0 + half.x + ((j + off) % n) as f32 * 24.0;
                let p = base + along * t + inward * (half.y + 6.0);
                let r = aabb(p, half, yaw);
                // The whole back must rest on a wall (or the room perimeter).
                let backed = [-0.8f32, 0.0, 0.8].iter().all(|&f| {
                    let q = p - inward * (half.y + 12.0) + along * (half.x * f);
                    !self.room.inner.contains(q) || self.room.walls.iter().any(|w| w.contains(q))
                });
                if backed && self.free(&r, 64.0) {
                    self.put(fit, p, yaw, r);
                    return Some((p, yaw));
                }
            }
        }
        None
    }

    /// Place `fit` free-standing near the room centre (`yaw` multiple of 90).
    fn centred(&mut self, fit: Fit, yaw_deg: f32) -> Option<Vec2> {
        let inner = self.room.inner;
        let c = (inner.lo + inner.hi) * 0.5;
        // Scan a 24u grid, nearest to the room centre first.
        let mut cands = Vec::new();
        let (nx, ny) = (
            (inner.size().x / 24.0) as i32 / 2,
            (inner.size().y / 24.0) as i32 / 2,
        );
        for iy in -ny..=ny {
            for ix in -nx..=nx {
                cands.push(c + Vec2::new(ix as f32 * 24.0, iy as f32 * 24.0));
            }
        }
        cands.sort_by(|a, b| {
            (*a - c)
                .length_squared()
                .total_cmp(&(*b - c).length_squared())
        });
        for p in cands {
            let r = aabb(p, fit.half() + Vec2::splat(22.0), yaw_deg);
            if self.free(&r, 40.0) {
                self.put(fit, p, yaw_deg, aabb(p, fit.half(), yaw_deg));
                return Some(p);
            }
        }
        None
    }

    /// Dining table with chairs on its long sides (and a lamp or books on top).
    fn table_set(&mut self, rng: &mut SplitMix64) {
        let yaw = if self.room.inner.size().x >= self.room.inner.size().y {
            0.0
        } else {
            90.0
        };
        let table = Gen::Table.half();
        let Some(p) = self.centred(Fit::Gen(Gen::Table), yaw) else {
            return;
        };
        let u = rot(Vec2::X, yaw);
        let v = rot(Vec2::Y, yaw);
        let chair = if rng.next_f32() < 0.5 {
            stock::CHAIR_SIDE
        } else {
            stock::CHAIR_HIBACK
        };
        for (along, side) in [(-18.0f32, -1.0f32), (18.0, 1.0), (16.0, -1.0)] {
            let cp = p + u * along + v * side * (table.y + 16.0);
            // Chairs face the table (model +X forward).
            let face = -v * side;
            let r = Rect {
                lo: cp - Vec2::splat(12.0),
                hi: cp + Vec2::splat(12.0),
            };
            if self.room.blockers.iter().any(|b| b.overlaps(&r, 2.0)) {
                continue;
            }
            self.out.push(Placed {
                fit: Fit::Stock(chair),
                p: cp,
                z: self.room.z,
                yaw_deg: face.y.atan2(face.x).to_degrees() + rng.range(-12.0, 12.0),
            });
        }
        let top = if rng.next_f32() < 0.5 {
            stock::DESK_LAMP
        } else {
            stock::BOOKS
        };
        self.out.push(Placed {
            fit: Fit::Stock(top),
            p: p + u * rng.range(-14.0, 14.0),
            z: self.room.z + 30.0,
            yaw_deg: rng.range(0.0, 360.0),
        });
    }

    fn wall_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.against_wall(fit, rng);
        }
    }

    /// Church nave: altar at the end away from the doors, pews in rows facing it.
    fn nave(&mut self) {
        let inner = self.room.inner;
        let size = inner.size();
        let long_x = size.x >= size.y;
        let (axis, across) = if long_x {
            (Vec2::X, Vec2::Y)
        } else {
            (Vec2::Y, Vec2::X)
        };
        let c = (inner.lo + inner.hi) * 0.5;
        let half_len = if long_x { size.x } else { size.y } * 0.5;
        let half_w = if long_x { size.y } else { size.x } * 0.5;
        let door_c = if self.room.doors.is_empty() {
            c
        } else {
            self.room.doors.iter().copied().sum::<Vec2>() / self.room.doors.len() as f32
        };
        // Altar end: opposite the doors along the nave axis.
        let dir = if (door_c - c).dot(axis) > 0.0 {
            -axis
        } else {
            axis
        };
        let altar_p = c + dir * (half_len - 40.0);
        let face = -dir;
        let altar_yaw = face.x.atan2(-face.y).to_degrees();
        let r = aabb(altar_p, Gen::Altar.half(), altar_yaw);
        if self.free(&r, 24.0) {
            self.put(Fit::Gen(Gen::Altar), altar_p, altar_yaw, r);
        }
        // Pews face the altar: their front (-Y) points along `dir`.
        let pew_yaw = dir.x.atan2(-dir.y).to_degrees();
        let pew = Gen::Pew.half();
        let lateral = (half_w - 36.0 - pew.x).min(pew.x + 40.0);
        if lateral < pew.x + 20.0 {
            return;
        }
        let mut d = half_len - 150.0;
        while d > -half_len + 110.0 {
            for side in [-1.0f32, 1.0] {
                let p = c + dir * d + across * side * lateral;
                let r = aabb(p, pew, pew_yaw);
                if self.free(&r, 48.0) {
                    self.taken.push(r);
                    self.out.push(Placed {
                        fit: Fit::Gen(Gen::Pew),
                        p,
                        z: self.room.z,
                        yaw_deg: pew_yaw,
                    });
                }
            }
            d -= 64.0;
        }
    }
}

/// Interior programme for one room of a building `kind`.
fn furnish_room(kind: PropKind, room: &Room, rng: &mut SplitMix64) -> Vec<Placed> {
    // Keep-clear lanes known per building (model space).
    let lanes: Vec<Rect> = match kind {
        // Barn drive-through lane between the gable doors.
        PropKind::Barn => vec![Rect {
            lo: Vec2::new(-400.0, -104.0),
            hi: Vec2::new(400.0, 104.0),
        }],
        // Mill door lane, shaft and pit wheel.
        PropKind::Watermill => vec![
            Rect {
                lo: Vec2::new(-176.0, -300.0),
                hi: Vec2::new(-64.0, 300.0),
            },
            Rect {
                lo: Vec2::new(20.0, -64.0),
                hi: Vec2::new(400.0, 64.0),
            },
        ],
        _ => Vec::new(),
    };
    let mut f = RoomFiller {
        room,
        taken: lanes,
        out: Vec::new(),
    };
    use Fit::{Gen as G, Prop as P, Stock as S};
    match kind {
        PropKind::Church => {
            f.nave();
            f.wall_items(&[S(stock::VASE), G(Gen::Bench)], rng);
        }
        PropKind::House | PropKind::Farmhouse | PropKind::Cottage if room.upper => {
            f.wall_items(
                &[G(Gen::Bed), G(Gen::Wardrobe), G(Gen::Bed), G(Gen::Dresser)],
                rng,
            );
            let _ = f.against_wall(S(stock::CHAIR_HIBACK), rng);
        }
        PropKind::Cottage => {
            f.table_set(rng);
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bed),
                    G(Gen::Dresser),
                    S(stock::BARREL),
                ],
                rng,
            );
        }
        PropKind::House | PropKind::Farmhouse => {
            f.table_set(rng);
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bookshelf),
                    G(Gen::Dresser),
                    G(Gen::Bench),
                    S(stock::VASE),
                    S(stock::BARREL),
                ],
                rng,
            );
        }
        PropKind::Barn => {
            f.wall_items(
                &[
                    P(PropKind::Haystack),
                    G(Gen::Workbench),
                    P(PropKind::TimberLogPile),
                    P(PropKind::SupplyCrate),
                    S(stock::BARREL),
                    S(stock::BARREL),
                    P(PropKind::Haystack),
                    S(stock::BASKET),
                ],
                rng,
            );
        }
        PropKind::Warehouse => {
            f.wall_items(
                &[
                    G(Gen::Rack),
                    G(Gen::Rack),
                    P(PropKind::TarpCargoStack),
                    G(Gen::Rack),
                    G(Gen::Workbench),
                    P(PropKind::SupplyCrate),
                    P(PropKind::FuelDrum),
                    P(PropKind::FuelDrum),
                    P(PropKind::SupplyCrate),
                ],
                rng,
            );
        }
        PropKind::Watermill if !room.upper => {
            f.wall_items(
                &[
                    P(PropKind::SupplyCrate),
                    G(Gen::Workbench),
                    S(stock::BASKET),
                    P(PropKind::SupplyCrate),
                    G(Gen::Bench),
                ],
                rng,
            );
        }
        PropKind::Watermill => {
            f.wall_items(&[G(Gen::Rack), P(PropKind::SupplyCrate), G(Gen::Bed)], rng);
        }
        PropKind::Bunker => {
            f.wall_items(
                &[G(Gen::Bench), P(PropKind::SupplyCrate), G(Gen::Table)],
                rng,
            );
        }
        PropKind::HqGarage => {
            f.wall_items(&[G(Gen::Workbench), G(Gen::Rack)], rng);
        }
        _ => {}
    }
    f.out
}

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
        for room in rooms.iter() {
            for placed in furnish_room(plot.kind, room, &mut rng) {
                out.push(world_instance(plot, &placed));
            }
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

#[cfg(test)]
mod tests {
    use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};

    use super::*;

    fn inside(h: &crate::prop_collision::CollisionHull, p: Vec3) -> bool {
        h.faces.iter().all(|f| f.normal.dot(p) <= f.dist)
    }

    #[test]
    fn see_through_furniture_keeps_movement_clip_and_shootable_gaps() {
        for g in Gen::ALL {
            let hulls = collision_hulls_from_glb(&g.build().expect("glb")).expect("hulls");
            assert!(
                hulls.iter().any(|h| h.contents == CONTENTS_SOLID),
                "{}: every model keeps solid pieces",
                g.stem()
            );
        }
        // Under a table top: blocked for walking, open for bullets and sight.
        let table = collision_hulls_from_glb(&Gen::Table.build().expect("glb")).expect("hulls");
        let under = Vec3::new(0.0, 0.0, 12.0);
        assert!(
            table
                .iter()
                .any(|h| h.contents == CONTENTS_PLAYERCLIP && inside(h, under))
        );
        assert!(
            !table
                .iter()
                .any(|h| h.contents == CONTENTS_SOLID && inside(h, under))
        );
        let top = Vec3::new(0.0, 0.0, 28.5);
        assert!(
            table
                .iter()
                .any(|h| h.contents == CONTENTS_SOLID && inside(h, top))
        );
    }
}

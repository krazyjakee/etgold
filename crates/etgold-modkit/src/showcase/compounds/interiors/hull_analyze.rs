//! Analyze enterable building `.glb` `col_*` collision hulls into walkable [`Room`] geometry
//! (inner bounds, wall partitions, doorways, window bays, stairs, and overhead ceiling slabs).

use glam::{Vec2, Vec3};

use crate::prop_collision::collision_hulls_from_glb;

#[derive(Debug, Clone, Copy)]
pub(super) struct Rect {
    pub(super) lo: Vec2,
    pub(super) hi: Vec2,
}

impl Rect {
    pub(super) fn contains(&self, p: Vec2) -> bool {
        p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y
    }

    pub(super) fn overlaps(&self, o: &Self, margin: f32) -> bool {
        self.lo.x < o.hi.x + margin
            && o.lo.x < self.hi.x + margin
            && self.lo.y < o.hi.y + margin
            && o.lo.y < self.hi.y + margin
    }

    pub(super) fn size(&self) -> Vec2 {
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

/// A gap in a room's perimeter wall: points `a..b` (10 u outside the inner rect).
#[derive(Debug, Clone, Copy)]
pub(super) struct Opening {
    pub(super) a: Vec2,
    pub(super) b: Vec2,
    /// Unit normal pointing into the room.
    pub(super) inward: Vec2,
    /// A window bay (wall below a sill) rather than a doorway.
    pub(super) window: bool,
}

/// One walkable floor of a building model.
#[derive(Debug, Clone)]
pub(super) struct Room {
    /// Free interior (floor rect shrunk to the inner wall faces).
    pub(super) inner: Rect,
    pub(super) z: f32,
    /// Hulls intruding into the furniture band above this floor.
    pub(super) blockers: Vec<Rect>,
    /// Stair hulls (kept clear with a wide margin).
    pub(super) stairs: Vec<Rect>,
    /// Points just outside the inner rect where the wall is open at floor level (doorways).
    pub(super) doors: Vec<Vec2>,
    /// Open points of window bays (wall below a sill): kept clear in front, not 64 u around.
    pub(super) windows: Vec<Vec2>,
    /// Contiguous runs of `doors` along the perimeter (doorways and window bays).
    pub(super) openings: Vec<Opening>,
    /// Overhead slabs (upper floors, decks, attic ceilings): XY rect and underside height.
    pub(super) ceilings: Vec<(Rect, f32)>,
    /// Every non-stair hull: XY rect and `z0..z1` (to check a wall is solid behind dressing).
    pub(super) hulls: Vec<(Rect, f32, f32)>,
    /// Full-height wall hulls inside the room (partitions) that furniture can back onto.
    pub(super) walls: Vec<Rect>,
    pub(super) upper: bool,
}

pub(super) fn analyze(bytes: &[u8]) -> Vec<Room> {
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
        let mut windows = Vec::new();
        let mut openings = Vec::new();
        // Wall below a window sill: a low hull rising from the floor, under full-wall height.
        let sill_at = |q: Vec2| {
            boxes.iter().any(|(_, b)| {
                !b.stairs
                    && b.z0 <= z + 8.0
                    && b.z1 > z + 12.0
                    && b.z1 < z + 64.0
                    && b.rect.contains(q)
            })
        };
        let (lo, hi) = (inner.lo - Vec2::splat(10.0), inner.hi + Vec2::splat(10.0));
        let mut push_edge = |a: Vec2, b: Vec2, inward: Vec2| {
            let n = ((b - a).length() / 12.0).ceil().max(1.0) as usize;
            // Current run of open points and how many of them sit over a sill.
            let mut run: Vec<Vec2> = Vec::new();
            let mut sills = 0usize;
            let mut close = |run: &mut Vec<Vec2>, sills: &mut usize| {
                let (Some(&ra), Some(&rb)) = (run.first(), run.last()) else {
                    return;
                };
                let window = *sills * 2 > run.len();
                if window {
                    windows.append(run);
                } else {
                    doors.append(run);
                }
                *sills = 0;
                openings.push(Opening {
                    a: ra,
                    b: rb,
                    inward,
                    window,
                });
            };
            for k in 0..=n {
                let q = a + (b - a) * (k as f32 / n as f32);
                if wall_at(q) {
                    close(&mut run, &mut sills);
                } else {
                    sills += usize::from(sill_at(q));
                    run.push(q);
                }
            }
            close(&mut run, &mut sills);
        };
        push_edge(Vec2::new(lo.x, lo.y), Vec2::new(hi.x, lo.y), Vec2::Y);
        push_edge(Vec2::new(hi.x, lo.y), Vec2::new(hi.x, hi.y), Vec2::NEG_X);
        push_edge(Vec2::new(hi.x, hi.y), Vec2::new(lo.x, hi.y), Vec2::NEG_Y);
        push_edge(Vec2::new(lo.x, hi.y), Vec2::new(lo.x, lo.y), Vec2::X);
        let ceilings = boxes
            .iter()
            .filter(|(n, b)| {
                ["floor", "roof", "ceil", "deck", "slab"]
                    .iter()
                    .any(|k| n.contains(k))
                    && b.z0 > z + 88.0
                    && b.z0 < z + 240.0
                    && b.rect.overlaps(&inner, -8.0)
            })
            .map(|(_, b)| (b.rect, b.z0))
            .collect();
        rooms.push(Room {
            inner,
            z,
            blockers,
            stairs,
            doors,
            windows,
            openings,
            ceilings,
            hulls: boxes
                .iter()
                .filter(|(_, b)| !b.stairs)
                .map(|(_, b)| (b.rect, b.z0, b.z1))
                .collect(),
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
